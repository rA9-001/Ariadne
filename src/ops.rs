//! Copying, moving, deleting and renaming.
//!
//! Windows does the work, with the same engine as its own Explorer: it asks before it replaces
//! something, shows progress, and asks for administrator rights when a folder needs them. Every
//! job has its own thread, so the window never waits. What was done is written down, which is
//! what undo goes by.

use crate::{
    archive,
    event::{Event, Post},
    listing::{long, verbatim},
    pack,
    query::lower,
    recycle, unpack,
    wipe::wipe,
};
use std::{
    cell::RefCell,
    collections::HashSet,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    thread,
};
use windows::{
    Win32::{Foundation::*, Storage::FileSystem::*, System::Com::*, UI::Shell::*},
    core::{HRESULT, HSTRING, PCWSTR, Ref, Result},
};
use windows_core::implement;

/// One thing that was done, and can be undone.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Created(PathBuf),
    Moved {
        from: PathBuf,
        to: PathBuf,
    },
    /// `place` is where the file is now, in the recycle bin.
    Recycled {
        from: PathBuf,
        place: PathBuf,
    },
}

pub enum Job {
    Copy {
        from: Vec<PathBuf>,
        to: PathBuf,
    },
    Move {
        from: Vec<PathBuf>,
        to: PathBuf,
    },
    Recycle(Vec<PathBuf>),
    /// Without the recycle bin. Windows asks first.
    Delete(Vec<PathBuf>),
    /// Out of the recycle bin, and gone. Nobody asks any more.
    Purge(Vec<PathBuf>),
    /// The same with everything in it.
    Empty,
    /// Out of the recycle bin, each to where it was.
    Restore(Vec<Deleted>),
    Rename {
        path: PathBuf,
        name: String,
    },
    /// All of these get the same name, and a number behind it.
    Number(Arc<[Numbered]>, Name),
    NewFolder {
        path: PathBuf,
    },
    /// Everything in a ZIP file, into a new folder next to it.
    Unpack(PathBuf),
    /// All of these into a new ZIP file in a folder.
    Pack {
        from: Vec<PathBuf>,
        to: PathBuf,
    },
    /// Each of these to a new path. Nobody else has seen those yet.
    CopyAs(Vec<(PathBuf, PathBuf)>),
    Undo(Vec<Step>),
    /// Undoes what an undo did.
    Redo(Vec<Step>),
}

/// One of several files that get a new name together.
#[derive(Clone, PartialEq, Debug)]
pub struct Numbered {
    pub path: PathBuf,
    /// The extension with its dot. Folders have none.
    pub ending: OsString,
}

/// What several files are to be called.
#[derive(Clone, PartialEq, Debug)]
pub struct Name {
    pub stem: String,
    /// Only if it is meant for all of them. Otherwise each keeps its own.
    pub ending: Option<String>,
}

impl Name {
    /// What somebody made of the name of one file, which had this `ending`.
    pub fn new(text: &str, ending: &str) -> Self {
        let own = text.strip_suffix(ending).filter(|stem| !stem.is_empty());
        let dot = text.rfind('.').filter(|&at| at > 0 && own.is_none());
        let (stem, ending) = dot.map_or((own.unwrap_or(text), None), |at| {
            (&text[..at], Some(text[at..].to_owned()))
        });
        let stem = stem.trim_end().to_owned();
        Self { stem, ending }
    }
}

/// A file in the recycle bin.
pub struct Deleted {
    pub from: PathBuf,
    pub place: PathBuf,
}

/// What the steps of a job are good for.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum History {
    /// They can be undone, and what was undone before cannot be done again.
    #[default]
    New,
    Undone,
    Redone,
}

#[derive(Default)]
pub struct Outcome {
    /// Undoing these goes back to how it was. After an undo, that means to do it again.
    pub steps: Vec<Step>,
    pub history: History,
    /// What is new in the folder and gets selected.
    pub new: Vec<PathBuf>,
    /// The new folder wants a name.
    pub rename: bool,
    pub error: Option<String>,
    /// What is gone from the recycle bin for good, if that was the job.
    pub purged: Option<HashSet<PathBuf>>,
    /// The ZIP file, if the job was to unpack all of it.
    pub archive: Option<PathBuf>,
}

impl Outcome {
    /// These are there now, and were not before.
    pub fn created(new: Vec<PathBuf>) -> Self {
        Self {
            steps: new.iter().cloned().map(Step::Created).collect(),
            new,
            ..Default::default()
        }
    }
}

pub fn start(job: Job, post: Post) {
    thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        post.send(Event::Finished(run(job)));
    });
}

pub fn run(job: Job) -> Outcome {
    let history = match &job {
        Job::Undo(_) => History::Undone,
        Job::Redo(_) => History::Redone,
        _ => History::New,
    };
    Outcome {
        history,
        ..work(job)
    }
}

fn work(job: Job) -> Outcome {
    let rename = matches!(job, Job::NewFolder { .. });
    // A folder nobody has to give permission for is made without the detour.
    if let Job::NewFolder { path } = &job
        && std::fs::create_dir(path).is_ok()
    {
        let (steps, new) = (vec![Step::Created(path.clone())], vec![path.clone()]);
        return Outcome {
            steps,
            new,
            rename,
            ..Default::default()
        };
    }
    let job = match job {
        Job::Purge(places) => return purge(places),
        Job::Empty => return purge(recycle::Bin::new().places()),
        Job::Number(files, name) => return give_names(numbered(&files, &name)),
        Job::Unpack(file) => return unpack::all(&file),
        Job::Pack { from, to } => return pack::pack(from, &to),
        Job::Copy { from, to } => match archive::packed(&from) {
            Some(Ok((archive, numbers))) => return unpack::some(&archive, &numbers, &to),
            Some(Err(error)) => {
                return Outcome {
                    error: Some(crate::explain(&error)),
                    ..Default::default()
                };
            }
            None => Job::Copy { from, to },
        },
        Job::Undo(steps) | Job::Redo(steps) if are_names(&steps) => {
            let back = steps.into_iter().filter_map(|step| match step {
                Step::Moved { from, to } => Some((to, from)),
                _ => None,
            });
            return give_names(back.collect());
        }
        job => job,
    };
    // What may be gone from the recycle bin afterwards.
    let left: Vec<PathBuf> = match &job {
        Job::Restore(files) => files.iter().map(|file| file.place.clone()).collect(),
        Job::Undo(steps) | Job::Redo(steps) => {
            let places = steps.iter().filter_map(|step| match step {
                Step::Recycled { place, .. } => Some(place.clone()),
                _ => None,
            });
            places.collect()
        }
        _ => Vec::new(),
    };
    let mut outcome = perform_all(job);
    let places: HashSet<_> = left.iter().map(|place| identity(place)).collect();
    for step in &mut outcome.steps {
        // Undoing that means to delete it again, and not to put it where it was in the bin.
        if let Step::Moved { from, to } = step
            && places.contains(&identity(from))
        {
            *step = Step::Created(std::mem::take(to));
        }
    }
    recycle::left(left.into_iter());
    outcome.rename = rename && outcome.error.is_none();
    outcome
}

/// Leaves a job to Windows, which can ask for administrator rights and says which program uses a
/// file.
pub fn perform_all(job: Job) -> Outcome {
    let done = Rc::new(RefCell::new(Done::default()));
    let error = unsafe { perform(job, done.clone()) }.err();
    let done = done.take();
    Outcome {
        steps: done.steps,
        new: done.new,
        error: error.and_then(explain),
        ..Default::default()
    }
}

/// Whether nothing but the names of several files was changed.
fn are_names(steps: &[Step]) -> bool {
    let is_name =
        |step: &Step| matches!(step, Step::Moved { from, to } if from.parent() == to.parent());
    steps.len() > 1 && steps.iter().all(is_name)
}

/// The old and the new name of each file. Numbers that are taken by other files are left out.
fn numbered(files: &[Numbered], name: &Name) -> Vec<(PathBuf, PathBuf)> {
    let own: HashSet<_> = files.iter().map(|file| identity(&file.path)).collect();
    let mut numbers = 1..;
    let mut next = |file: &Numbered| {
        let names = numbers.by_ref().map(|number: usize| {
            let mut full = OsString::from(format!("{} ({number})", name.stem));
            match &name.ending {
                Some(ending) => full.push(ending),
                None => full.push(&file.ending),
            }
            file.path.with_file_name(full)
        });
        let is_free = |path: &PathBuf| {
            own.contains(&identity(path)) || std::fs::symlink_metadata(path).is_err()
        };
        let free = { names }.find(is_free).unwrap();
        (file.path.clone(), free)
    };
    files.iter().map(&mut next).collect()
}

/// Moves a file within its drive. Never replaces another one.
fn put(from: &Path, to: &Path) -> bool {
    unsafe { MoveFileExW(&verbatim(from), &verbatim(to), MOVE_FILE_FLAGS(0)) }.is_ok()
}

/// Gives files new names in the folders they are in. The new name of one can be the old name of
/// another.
fn give_names(names: Vec<(PathBuf, PathBuf)>) -> Outcome {
    let new: HashSet<_> = names.iter().map(|(_, to)| identity(to)).collect();
    // Whoever has a name that another one gets steps aside first.
    let aside = |(i, (from, to)): (usize, &(PathBuf, PathBuf))| {
        let own = identity(from);
        let aside = from.with_file_name(format!("~ariadne {} {i}", std::process::id()));
        let moved = own != identity(to) && new.contains(&own) && put(from, &aside);
        if moved { aside } else { from.clone() }
    };
    let now: Vec<PathBuf> = names.iter().enumerate().map(aside).collect();
    let mut done = Done::default();
    let mut left = Vec::new();
    for (now, (from, to)) in now.into_iter().zip(names) {
        if now == to {
            continue;
        }
        if put(&now, &to) {
            done.new.push(to.clone());
            done.steps.push(Step::Moved { from, to });
        } else {
            let back = now == from || put(&now, &from);
            let now = if back { from } else { now };
            left.push(Step::Moved { from: to, to: now });
        }
    }
    let mut error = None;
    if !left.is_empty() {
        let rest = perform_all(Job::Undo(left));
        error = rest.error;
        done.steps.extend(rest.steps);
        done.new.extend(rest.new);
    }
    Outcome {
        steps: done.steps,
        new: done.new,
        error,
        ..Default::default()
    }
}

fn purge(places: Vec<PathBuf>) -> Outcome {
    let mut gone = wipe(places.clone());
    let mut left: Vec<PathBuf> = places.into_iter().filter(|p| !gone.contains(p)).collect();
    let mut error = None;
    if !left.is_empty() {
        error = perform_all(Job::Purge(left.clone())).error;
        recycle::left(left.iter().cloned());
        left.retain(|place| std::fs::symlink_metadata(place).is_err());
        gone.extend(left);
    }
    recycle::changed();
    Outcome {
        error,
        purged: Some(gone),
        ..Default::default()
    }
}

/// What to tell the user about it.
fn explain(error: windows::core::Error) -> Option<String> {
    // They changed their mind, and know.
    let known = error.code() == E_ABORT || error.code() == CANCELLED;
    (!known).then(|| error.message())
}

/// `COPYENGINE_E_USER_CANCELLED`.
const CANCELLED: HRESULT = HRESULT(0x8027_0000_u32 as i32);

unsafe fn perform(job: Job, done: Rc<RefCell<Done>>) -> Result<()> {
    unsafe {
        let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        let sink: IFileOperationProgressSink = Sink(done).into();
        let mut flags = FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR | FOFX_ADDUNDORECORD;
        match job {
            Job::Copy { from, to } => {
                // Copying something to where it is makes a second one next to it.
                if from.iter().any(|path| path.parent() == Some(&to)) {
                    flags |= FOF_RENAMEONCOLLISION;
                }
                let to = item(&to)?;
                for path in from {
                    operation.CopyItem(&item(&path)?, &to, None, None)?;
                }
            }
            Job::Move { from, to } => {
                let target = item(&to)?;
                for path in from.iter().filter(|path| path.parent() != Some(&to)) {
                    operation.MoveItem(&item(path)?, &target, None, None)?;
                }
            }
            Job::Recycle(paths) => {
                // The warning is for what does not fit into the recycle bin.
                flags |= FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING;
                for path in paths {
                    operation.DeleteItem(&item(&path)?, None)?;
                }
            }
            Job::Delete(paths) => {
                flags = FILEOPERATION_FLAGS(0);
                for path in paths {
                    operation.DeleteItem(&item(&path)?, None)?;
                }
            }
            Job::Purge(places) => {
                flags = FOF_NOCONFIRMATION;
                for place in places {
                    operation.DeleteItem(&item(&place)?, None)?;
                }
            }
            Job::Restore(files) => {
                for Deleted { from, place } in files {
                    restore(&operation, &place, &from)?;
                }
            }
            Job::Rename { path, name } => {
                operation.RenameItem(&item(&path)?, &HSTRING::from(name), None)?;
            }
            Job::NewFolder { path } => {
                let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                    return Err(ERROR_INVALID_NAME.into());
                };
                let (parent, name) = (item(parent)?, HSTRING::from(name));
                let none = PCWSTR::null();
                operation.NewItem(&parent, FILE_ATTRIBUTE_DIRECTORY.0, &name, none, None)?;
            }
            Job::CopyAs(files) => {
                for (from, to) in files {
                    if let (Some(folder), Some(name)) = (to.parent(), to.file_name()) {
                        let (folder, name) = (item(folder)?, HSTRING::from(name));
                        operation.CopyItem(&item(&from)?, &folder, &name, None)?;
                    }
                }
            }
            // These find out first what there is.
            Job::Empty | Job::Number(..) | Job::Unpack(_) | Job::Pack { .. } => return Ok(()),
            Job::Undo(steps) | Job::Redo(steps) => {
                for step in steps.iter().rev() {
                    match step {
                        Step::Created(path) => {
                            flags |= FOFX_RECYCLEONDELETE;
                            operation.DeleteItem(&item(path)?, None)?;
                        }
                        Step::Moved { from, to } => restore(&operation, to, from)?,
                        Step::Recycled { from, place } => restore(&operation, place, from)?,
                    }
                }
            }
        }
        operation.SetOperationFlags(flags)?;
        operation.Advise(&sink)?;
        operation.PerformOperations()
    }
}

/// Puts something back where it was. The folder around it may be gone in the meantime.
unsafe fn restore(operation: &IFileOperation, now: &Path, before: &Path) -> Result<()> {
    let (Some(folder), Some(name)) = (before.parent(), before.file_name()) else {
        return Ok(());
    };
    let name = HSTRING::from(name);
    if now.parent() == Some(folder) {
        return unsafe { operation.RenameItem(&item(now)?, &name, None) };
    }
    // If that fails, the next line says why.
    let _ = std::fs::create_dir_all(folder);
    unsafe { operation.MoveItem(&item(now)?, &item(folder)?, &name, None) }
}

unsafe fn item(path: &Path) -> Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path), None::<&IBindCtx>) }
}

fn path_of(item: Ref<IShellItem>) -> Option<PathBuf> {
    unsafe {
        let name = item.as_ref()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = OsString::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0.cast()));
        Some(path.into())
    }
}

#[derive(Default)]
struct Done {
    steps: Vec<Step>,
    new: Vec<PathBuf>,
    /// Was there before, so undoing must not take it away.
    existed: HashSet<Vec<u16>>,
}

/// The same for all ways to write the path of a file.
fn identity(path: &Path) -> Vec<u16> {
    let path = long(path.to_path_buf());
    path.as_os_str().encode_wide().map(lower).collect()
}

/// Windows reports here what it does.
#[implement(IFileOperationProgressSink)]
struct Sink(Rc<RefCell<Done>>);

impl Sink {
    fn before(&self, item: Ref<IShellItem>, folder: Ref<IShellItem>, name: &PCWSTR) {
        let own_name = || Some(path_of(item)?.file_name()?.to_owned());
        let name = if name.is_null() || unsafe { name.as_wide() }.is_empty() {
            own_name()
        } else {
            Some(OsString::from_wide(unsafe { name.as_wide() }))
        };
        if let (Some(folder), Some(name)) = (path_of(folder), name) {
            let target = folder.join(name);
            if target.exists() {
                self.0.borrow_mut().existed.insert(identity(&target));
            }
        }
    }

    /// `from` is empty for something new. Skipped items have no `new`.
    fn after(&self, from: Option<PathBuf>, new: Ref<IShellItem>) {
        let Some(new) = path_of(new) else {
            return;
        };
        let mut done = self.0.borrow_mut();
        let within = |path: &PathBuf| new.starts_with(path);
        // Windows also reports what is inside of a folder. The folder is enough.
        if done.new.iter().any(within) {
            return;
        }
        if !done.existed.contains(&identity(&new)) {
            done.steps.push(match from {
                Some(from) => Step::Moved {
                    from,
                    to: new.clone(),
                },
                None => Step::Created(new.clone()),
            });
        }
        done.new.push(new);
    }
}

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn PreCopyItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        folder: Ref<IShellItem>,
        name: &PCWSTR,
    ) -> Result<()> {
        self.before(item, folder, name);
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.after(None, new);
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        folder: Ref<IShellItem>,
        name: &PCWSTR,
    ) -> Result<()> {
        self.before(item, folder, name);
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.after(path_of(item), new);
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.after(path_of(item), new);
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: HRESULT,
        recycled: Ref<IShellItem>,
    ) -> Result<()> {
        // Nothing new means that the file is gone for good.
        if let (Some(from), Some(place)) = (path_of(item), path_of(recycled)) {
            let step = Step::Recycled { from, place };
            self.0.borrow_mut().steps.push(step);
        }
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.after(None, new);
        Ok(())
    }
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

/// The first of "name", "name (2)", "name (3)" that is still free.
pub fn free_name(folder: &Path, name: &str) -> PathBuf {
    let path = folder.join(name);
    if !path.exists() {
        return path;
    }
    let numbered = (2..).map(|i| folder.join(format!("{name} ({i})")));
    numbered.into_iter().find(|path| !path.exists()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn folder(name: &str) -> PathBuf {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let folder = long(std::env::temp_dir()).join(format!("ariadne-ops-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("to")).unwrap();
        fs::write(folder.join("a.txt"), "a").unwrap();
        fs::write(folder.join("b.txt"), "b").unwrap();
        folder
    }

    fn done(job: Job) -> Outcome {
        let outcome = run(job);
        assert_eq!(outcome.error, None);
        outcome
    }

    #[test]
    fn what_was_moved_comes_back() {
        let root = folder("move");
        let (a, b, to) = (root.join("a.txt"), root.join("b.txt"), root.join("to"));
        let outcome = done(Job::Move {
            from: vec![a.clone(), b.clone()],
            to: to.clone(),
        });
        assert!(!a.exists() && !b.exists() && to.join("a.txt").exists());
        assert_eq!(outcome.new, [to.join("a.txt"), to.join("b.txt")]);
        let undone = done(Job::Undo(outcome.steps));
        assert_eq!(undone.history, History::Undone);
        assert!(a.exists() && b.exists() && !to.join("a.txt").exists());

        // And there again, and back again.
        let redone = done(Job::Redo(undone.steps));
        assert_eq!(redone.history, History::Redone);
        assert!(!a.exists() && !b.exists() && to.join("a.txt").exists());
        done(Job::Undo(redone.steps));
        assert!(a.exists() && b.exists() && !to.join("a.txt").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_was_deleted_comes_back_from_the_recycle_bin() {
        let root = folder("recycle");
        let a = root.join("a.txt");
        let outcome = done(Job::Recycle(vec![a.clone()]));
        assert!(!a.exists());
        assert_eq!(outcome.steps.len(), 1);
        let [Step::Recycled { place, .. }] = &outcome.steps[..] else {
            panic!("{:?}", outcome.steps);
        };
        let name = place.file_name().unwrap().to_string_lossy();
        let note = place.with_file_name(name.replace("$R", "$I"));
        assert!(note.exists());
        let undone = done(Job::Undo(outcome.steps));
        assert_eq!(fs::read_to_string(&a).unwrap(), "a");
        assert!(!note.exists());

        // Doing it again deletes the file again, wherever it ends up in the bin this time.
        assert_eq!(undone.steps, [Step::Created(a.clone())]);
        let redone = done(Job::Redo(undone.steps));
        assert!(!a.exists());
        assert!(matches!(&redone.steps[..], [Step::Recycled { from, .. }] if *from == a));
        done(Job::Undo(redone.steps));
        assert_eq!(fs::read_to_string(&a).unwrap(), "a");
        fs::remove_dir_all(root).unwrap();
    }

    /// Deletes a file and returns where it is then, and where the note about it is.
    fn recycled(path: &Path) -> (Deleted, PathBuf) {
        let outcome = done(Job::Recycle(vec![path.into()]));
        let [Step::Recycled { from, place }] = &outcome.steps[..] else {
            panic!("{:?}", outcome.steps);
        };
        assert_eq!(from, path);
        let name = place.file_name().unwrap().to_string_lossy();
        let note = place.with_file_name(name.replace("$R", "$I"));
        assert!(place.exists() && note.exists(), "{place:?}");
        let (from, place) = (from.clone(), place.clone());
        (Deleted { from, place }, note)
    }

    #[test]
    fn a_deleted_file_is_in_the_bin_and_can_be_restored_from_there() {
        let root = folder("restore");
        let sub = root.join("to").join("deep");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("a.txt"), "deep").unwrap();
        let file = sub.join("a.txt");
        let (deleted, note) = recycled(&file);
        let place = deleted.place.clone();
        let listing = recycle::Bin::new().read().unwrap();
        let index = listing.find(&place).expect("not in the bin");
        assert_eq!(
            (listing.origin(index), listing.entries[index].size),
            (file.clone(), 4)
        );

        // Its folder is gone as well, and comes back with it.
        fs::remove_dir_all(root.join("to")).unwrap();
        let outcome = done(Job::Restore(vec![deleted]));
        assert_eq!(fs::read_to_string(&file).unwrap(), "deep");
        assert!(!place.exists() && !note.exists());

        // Undoing that deletes it again, so that it can be restored once more.
        assert_eq!(outcome.steps, [Step::Created(file.clone())]);
        done(Job::Undo(outcome.steps));
        assert!(!file.exists());
        let listing = recycle::Bin::new().read().unwrap();
        let mut all = 0..listing.entries.len();
        let again = all.find(|&i| listing.origin(i) == file).unwrap();
        // Tests leave nothing behind in the recycle bin.
        done(Job::Restore(vec![Deleted {
            from: file.clone(),
            place: listing.path(again),
        }]));
        assert!(file.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_is_purged_is_gone_together_with_its_note() {
        // Not the real recycle bin: nothing in there is any business of a test.
        let root = folder("purge");
        recycle::tests::put(&root, "AAAAAA.txt", r"C:\x\a.txt", 1, 1, 2);
        recycle::tests::put(&root, "BBBBBB.txt", r"C:\x\b.txt", 1, 1, 2);
        let name = |name: &str| root.join(name);
        fs::create_dir(name("$RCCCCCC")).unwrap();
        fs::write(name("$RCCCCCC").join("inside"), "x").unwrap();
        fs::write(name("$ICCCCCC"), "note").unwrap();
        let outcome = done(Job::Purge(vec![name("$RAAAAAA.txt"), name("$RCCCCCC")]));
        assert_eq!(outcome.steps, []);
        for gone in ["$RAAAAAA.txt", "$IAAAAAA.txt", "$RCCCCCC", "$ICCCCCC"] {
            assert!(!name(gone).exists(), "{gone}");
        }
        for left in ["$RBBBBBB.txt", "$IBBBBBB.txt", "b.txt"] {
            assert!(name(left).exists(), "{left}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_copy_in_the_same_folder_gets_a_name_of_its_own() {
        let root = folder("copy");
        let a = root.join("a.txt");
        let outcome = done(Job::Copy {
            from: vec![a.clone()],
            to: root.clone(),
        });
        assert_eq!(outcome.new.len(), 1);
        assert_ne!(outcome.new[0], a);
        assert_eq!(fs::read_to_string(&outcome.new[0]).unwrap(), "a");
        done(Job::Undo(outcome.steps));
        assert!(a.exists() && !outcome.new[0].exists());
        let listing = recycle::Bin::new().read().unwrap();
        let mut all = 0..listing.entries.len();
        let entry = all.find(|&i| listing.origin(i) == outcome.new[0]).unwrap();
        done(Job::Restore(vec![Deleted {
            from: outcome.new[0].clone(),
            place: listing.path(entry),
        }]));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_renamed_file_gets_its_old_name_back() {
        let root = folder("rename");
        let a = root.join("a.txt");
        let outcome = done(Job::Rename {
            path: a.clone(),
            name: "c.md".into(),
        });
        assert_eq!(outcome.new, [root.join("c.md")]);
        let undone = done(Job::Undo(outcome.steps));
        assert!(a.exists() && !root.join("c.md").exists());
        done(Job::Redo(undone.steps));
        assert!(!a.exists() && root.join("c.md").exists());
        fs::remove_dir_all(root).unwrap();
    }

    fn names_in(folder: &Path) -> Vec<String> {
        let names = fs::read_dir(folder).unwrap();
        let mut names: Vec<String> = names
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn upper_and_lower_case_can_be_changed_undone_and_done_again() {
        let root = folder("case");
        let outcome = done(Job::Rename {
            path: root.join("a.txt"),
            name: "A.txt".into(),
        });
        assert_eq!(names_in(&root), ["A.txt", "b.txt", "to"]);
        let undone = done(Job::Undo(outcome.steps));
        assert_eq!(names_in(&root), ["a.txt", "b.txt", "to"]);
        done(Job::Redo(undone.steps));
        assert_eq!(names_in(&root), ["A.txt", "b.txt", "to"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_name_for_several_files_can_have_an_extension_for_all_of_them() {
        let name = |text, ending| {
            let Name { stem, ending } = Name::new(text, ending);
            (stem, ending)
        };
        let plain = |stem: &str| (stem.to_owned(), None);
        assert_eq!(name("Trip.jpg", ".jpg"), plain("Trip"));
        assert_eq!(name("Trip", ".jpg"), plain("Trip"));
        assert_eq!(name("Trip 2.0.jpg", ".jpg"), plain("Trip 2.0"));
        assert_eq!(
            name("Trip.png", ".jpg"),
            ("Trip".into(), Some(".png".into()))
        );
        // The one that was edited is a folder.
        assert_eq!(name("Trip 2.0", ""), plain("Trip 2.0"));
        assert_eq!(name(".jpg", ".jpg"), plain(".jpg"));
    }

    #[test]
    fn several_files_get_one_name_with_numbers() {
        let root = folder("number");
        for name in ["c.md", "Trip (2).txt"] {
            fs::write(root.join(name), name).unwrap();
        }
        let file = |name: &str| Numbered {
            path: root.join(name),
            ending: name.find('.').map_or("", |dot| &name[dot..]).into(),
        };
        let files: Arc<[Numbered]> = ["b.txt", "a.txt", "to", "c.md"].map(file).into();
        let outcome = done(Job::Number(files, Name::new("Trip.txt", ".txt")));
        let expected = [
            "Trip (1).txt",
            "Trip (2).txt",
            "Trip (3).txt",
            "Trip (4)",
            "Trip (5).md",
        ];
        assert_eq!(names_in(&root), expected);
        let read = |name: &str| fs::read_to_string(root.join(name)).unwrap();
        // The one that was there before keeps its name.
        assert_eq!(read("Trip (2).txt"), "Trip (2).txt");
        assert_eq!(
            (read("Trip (1).txt"), read("Trip (3).txt")),
            ("b".into(), "a".into())
        );
        let undone = done(Job::Undo(outcome.steps));
        let before = ["Trip (2).txt", "a.txt", "b.txt", "c.md", "to"];
        assert_eq!(names_in(&root), before);
        let redone = done(Job::Redo(undone.steps));
        assert_eq!(names_in(&root), expected);
        done(Job::Undo(redone.steps));
        assert_eq!(names_in(&root), before);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn files_can_swap_their_numbers() {
        let root = folder("swap");
        let path = |i: usize| root.join(format!("x ({i}).txt"));
        for i in 1..=5 {
            fs::write(path(i), i.to_string()).unwrap();
        }
        let files: Vec<Numbered> = (1..=5)
            .rev()
            .map(|i| Numbered {
                path: path(i),
                ending: ".txt".into(),
            })
            .collect();
        let content = || {
            let read = |i| fs::read_to_string(path(i)).unwrap();
            (1..=5).map(read).collect::<String>()
        };
        let outcome = done(Job::Number(files.into(), Name::new("x", ".txt")));
        // The one in the middle keeps its name, and nothing is left behind.
        assert_eq!((content().as_str(), outcome.steps.len()), ("54321", 4));
        assert_eq!(names_in(&root).len(), 5 + 3);
        done(Job::Undo(outcome.steps));
        assert_eq!(content(), "12345");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_name_never_replaces_a_file() {
        let root = folder("taken");
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        assert!(!put(&a, &b) && !put(&b, &a));
        assert_eq!(names_in(&root), ["a.txt", "b.txt", "to"]);
        // Each gets the name of the other one.
        let outcome = give_names(vec![(a.clone(), b.clone()), (b.clone(), a.clone())]);
        assert_eq!((outcome.steps.len(), outcome.error), (2, None));
        assert_eq!(fs::read_to_string(&a).unwrap(), "b");
        assert_eq!(names_in(&root), ["a.txt", "b.txt", "to"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn undoing_a_copy_leaves_a_folder_alone_that_was_there_before() {
        let root = folder("merge");
        // Names that differ only in upper and lower case are the same folder.
        let (from, to) = (root.join("from").join("DATA"), root.join("to"));
        fs::create_dir_all(&from).unwrap();
        fs::write(from.join("new.txt"), "new").unwrap();
        fs::create_dir_all(to.join("data")).unwrap();
        fs::write(to.join("data").join("old.txt"), "old").unwrap();
        let done = Rc::new(RefCell::new(Done::default()));
        // What Windows reports when it merges the two, without the question it asks first.
        let sink = Sink(done.clone());
        let item = |path: &Path| Some(unsafe { item(path) }.unwrap());
        let (copied, folder, merged) = (item(&from), item(&to), item(&to.join("data")));
        sink.before(Ref::from(&copied), Ref::from(&folder), &PCWSTR::null());
        sink.after(None, Ref::from(&merged));
        assert_eq!(done.borrow().steps, []);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn new_folders_count_up() {
        let root = folder("names");
        assert_eq!(free_name(&root, "x"), root.join("x"));
        assert_eq!(free_name(&root, "to"), root.join("to (2)"));
        let outcome = done(Job::NewFolder {
            path: root.join("to (2)"),
        });
        assert!(outcome.rename && root.join("to (2)").is_dir());
        assert_eq!(free_name(&root, "to"), root.join("to (3)"));
        fs::remove_dir_all(root).unwrap();
    }
}
