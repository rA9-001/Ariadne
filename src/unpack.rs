//! Takes files out of ZIP files: into a folder, or for another program.
//!
//! Usually Ariadne writes them itself. Where Windows has to ask something, because a name is taken
//! or a folder needs administrator rights, they are unpacked elsewhere and Windows moves them.

use crate::{
    archive::{self, Archive},
    listing::verbatim,
    loc::{Key, t},
    ops::{self, Job, Outcome, Step},
};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process,
    sync::Arc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{Storage::FileSystem::*, System::Com::*, UI::Shell::*},
    core::{HSTRING, IUnknown, Result},
};

/// Shows how far it is, once it takes long enough that somebody wonders.
pub struct Progress {
    title: Key,
    name: String,
    started: Instant,
    dialog: Option<IProgressDialog>,
}

/// Before that, and for what is done almost at once after that, there is no dialog.
const PATIENCE: Duration = Duration::from_millis(700);

impl Progress {
    pub fn new(title: Key, name: String) -> Self {
        Self {
            title,
            name,
            started: Instant::now(),
            dialog: None,
        }
    }

    /// Returns whether to go on.
    pub fn report(&mut self, done: u64, all: u64) -> bool {
        let so_far = self.started.elapsed();
        let part = done as f64 / all.max(1) as f64;
        let left = so_far.as_secs_f64() * (1.0 - part) / part.max(0.001);
        if self.dialog.is_none() && so_far > PATIENCE && left > PATIENCE.as_secs_f64() {
            self.dialog = self.show().ok();
        }
        let Some(dialog) = &self.dialog else {
            return true;
        };
        unsafe {
            let _ = dialog.SetProgress64(done, all);
            !dialog.HasUserCancelled().as_bool()
        }
    }

    fn show(&self) -> Result<IProgressDialog> {
        unsafe {
            let dialog: IProgressDialog =
                CoCreateInstance(&CLSID_ProgressDialog, None, CLSCTX_ALL)?;
            dialog.SetTitle(&HSTRING::from(t(self.title)))?;
            dialog.SetLine(1, &HSTRING::from(self.name.as_str()), true, None)?;
            dialog.StartProgressDialog(None, None::<&IUnknown>, PROGDLG_AUTOTIME, None)?;
            Ok(dialog)
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if let Some(dialog) = &self.dialog {
            let _ = unsafe { dialog.StopProgressDialog() };
        }
    }
}

pub fn failed(error: io::Error) -> Outcome {
    Outcome {
        error: Some(crate::explain(&error)),
        ..Default::default()
    }
}

/// Unpacks all of a ZIP file into a new folder next to it.
pub fn all(file: &Path) -> Outcome {
    let archive = match Archive::of(file) {
        Ok(archive) => archive,
        Err(error) => return failed(error),
    };
    // If everything is in one folder already, that one is enough.
    let top: Vec<u32> = archive.inside(0).take(2).collect();
    let (number, name) = match top[..] {
        [only] if archive.is_folder(only) => (only, archive.file_name(only)),
        _ => (0, archive::folder_name(file)),
    };
    let to = archive::beside(file);
    let folder = ops::free_name(&to, &name.to_string_lossy());
    let name = folder.file_name().unwrap_or_default().to_owned();
    Outcome {
        archive: Some(file.into()),
        ..into(&archive, vec![(number, name)], &to)
    }
}

/// Unpacks files and folders from a ZIP file into a folder.
pub fn some(archive: &Archive, numbers: &[u32], to: &Path) -> Outcome {
    into(archive, names(archive, numbers), to)
}

/// What each of them is called outside. Search results can have the same name, or be in each other.
fn names(archive: &Archive, numbers: &[u32]) -> Vec<(u32, OsString)> {
    let all: HashSet<u32> = numbers.iter().copied().collect();
    let mut taken = HashSet::new();
    let alone = numbers
        .iter()
        .filter(|&&number| !archive.is_below(number, &all));
    alone
        .map(|&number| {
            let name = archive.file_name(number);
            (number, free(&name, &mut taken))
        })
        .collect()
}

/// The first of "name.txt", "name (2).txt", "name (3).txt" that is not `taken`, and now is.
pub fn free(name: &OsStr, taken: &mut HashSet<OsString>) -> OsString {
    let path = Path::new(name);
    let numbered = (2..).map(|i| {
        let mut new = path.file_stem().unwrap_or_default().to_owned();
        new.push(format!(" ({i})"));
        if let Some(extension) = path.extension() {
            new.push(".");
            new.push(extension);
        }
        new
    });
    let mut names = std::iter::once(name.to_owned()).chain(numbered);
    let free = names.find(|name| taken.insert(name.to_ascii_lowercase()));
    free.unwrap_or_default()
}

fn is_there(path: &Path) -> bool {
    fs::symlink_metadata(verbatim(path).to_os_string()).is_ok()
}

/// Whether files can be made in a folder without asking for more rights.
pub fn can_write(folder: &Path) -> bool {
    let path = folder.join(format!("~ariadne {}", process::id()));
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    options.custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0);
    let file = options.open(verbatim(&path).to_os_string());
    !file.is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
}

fn into(archive: &Archive, wanted: Vec<(u32, OsString)>, to: &Path) -> Outcome {
    let is_free = !wanted.iter().any(|(_, name)| is_there(&to.join(name)));
    if is_free && can_write(to) {
        let (new, error, _) = write(archive, wanted, to);
        return Outcome {
            error,
            ..Outcome::created(new)
        };
    }
    let folder = match archive::temporary() {
        Ok(folder) => folder,
        Err(error) => return failed(error),
    };
    let (new, error, stopped) = write(archive, wanted, &folder);
    let mut outcome = Outcome::default();
    if !stopped {
        outcome = hand_over(new, to);
    }
    outcome.error = error.or(outcome.error);
    let _ = fs::remove_dir_all(folder);
    outcome
}

/// Lets Windows put new files where they belong, which can ask for whatever that needs.
pub fn hand_over(new: Vec<PathBuf>, to: &Path) -> Outcome {
    if new.is_empty() {
        return Outcome::default();
    }
    let mut outcome = ops::perform_all(Job::Move {
        from: new,
        to: to.into(),
    });
    for step in &mut outcome.steps {
        // Undoing that means to delete it, and not to put it where nobody ever saw it.
        if let Step::Moved { to, .. } = step {
            *step = Step::Created(std::mem::take(to));
        }
    }
    outcome
}

/// Writes them into a folder where none of the names is taken. Returns what is there now, what
/// went wrong, and whether somebody stopped it.
fn write(
    archive: &Archive,
    wanted: Vec<(u32, OsString)>,
    to: &Path,
) -> (Vec<PathBuf>, Option<String>, bool) {
    let wanted = wanted.into_iter();
    let wanted: Vec<_> = wanted
        .map(|(number, name)| (number, to.join(name)))
        .collect();
    let mut new: Vec<PathBuf> = wanted.iter().map(|(_, path)| path.clone()).collect();
    let mut progress = Progress::new(Key::Unpacking, archive.name_of_file());
    let result = archive.unpack(wanted, |done, all| progress.report(done, all));
    drop(progress);
    let mut error = result.error.map(|error| crate::explain(&error));
    let complete = error.is_none() && result.left.is_empty();
    if !result.left.is_empty() && !result.stopped {
        // Windows knows more ways to pack, and asks for a password.
        let outcome = ops::perform_all(Job::CopyAs(result.left));
        error = error.or(outcome.error);
    }
    // Without the right password, there can be a folder with nothing in it.
    new.retain(|path| (complete || fs::remove_dir(path).is_err()) && is_there(path));
    (new, error, result.stopped)
}

/// Files in a ZIP file that another program gets. They are only unpacked when it wants them, but
/// where they will be is known before.
pub struct Loan {
    archive: Arc<Archive>,
    wanted: Vec<(u32, OsString)>,
    folder: PathBuf,
}

impl Loan {
    pub fn new(paths: &[PathBuf]) -> io::Result<Self> {
        let packed = archive::packed(paths);
        let (archive, numbers) = packed.ok_or(io::ErrorKind::NotFound)??;
        Ok(Self {
            wanted: names(&archive, &numbers),
            archive,
            folder: archive::temporary()?,
        })
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        let names = self.wanted.iter().map(|(_, name)| name);
        names.map(|name| self.folder.join(name)).collect()
    }

    /// Fails without a text if somebody stopped it.
    pub fn unpack(&self) -> std::result::Result<(), Option<String>> {
        match write(&self.archive, self.wanted.clone(), &self.folder) {
            (_, None, false) => Ok(()),
            (_, error, _) => Err(error),
        }
    }

    /// Nobody wanted them.
    pub fn cancel(&self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{archive::tests::zip, ops::run};

    fn folder(name: &str) -> PathBuf {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let folder = crate::listing::long(std::env::temp_dir());
        let folder = folder.join(format!("ariadne-unpack-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("to")).unwrap();
        folder
    }

    fn text(path: PathBuf) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn everything_goes_into_one_new_folder() {
        let root = folder("all");
        let many = root.join("many.zip");
        fs::write(&many, zip(&[("a.txt", "a"), ("sub/b.txt", "b")])).unwrap();
        let outcome = run(Job::Unpack(many.clone()));
        assert_eq!(
            (outcome.error, outcome.new),
            (None, vec![root.join("many")])
        );
        assert_eq!(outcome.steps, [Step::Created(root.join("many"))]);
        assert_eq!(outcome.archive, Some(many.clone()));
        assert_eq!(
            text(root.join(r"many\a.txt")) + &text(root.join(r"many\sub\b.txt")),
            "ab"
        );
        // Once more, beside it.
        assert_eq!(run(Job::Unpack(many)).new, [root.join("many (2)")]);

        // This one has a folder of its own already.
        let one = root.join("one.zip");
        fs::write(&one, zip(&[("inner/a.txt", "a"), ("inner/b.txt", "b")])).unwrap();
        assert_eq!(run(Job::Unpack(one)).new, [root.join("inner")]);
        assert_eq!(text(root.join(r"inner\b.txt")), "b");

        let bad = root.join("bad.zip");
        fs::write(&bad, "This is not a ZIP file.").unwrap();
        let outcome = run(Job::Unpack(bad));
        assert_eq!(outcome.error.as_deref(), Some(t(Key::BadArchive)));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copying_from_a_zip_file_unpacks() {
        let root = folder("some");
        let file = root.join("x.zip");
        let files = [("a.txt", "a"), ("sub/a.txt", "b"), ("sub/deep/c.txt", "c")];
        fs::write(&file, zip(&files)).unwrap();
        let to = root.join("to");
        let copy = |names: &[&str]| {
            let from = names.iter().map(|name| file.join(name)).collect();
            run(Job::Copy {
                from,
                to: to.clone(),
            })
        };
        // What is in a folder that is copied as well is not copied twice.
        let outcome = copy(&["a.txt", r"sub\a.txt", "sub", r"sub\deep\c.txt"]);
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.new, [to.join("a.txt"), to.join("sub")]);
        assert_eq!(text(to.join(r"sub\deep\c.txt")), "c");
        assert_eq!(text(to.join("a.txt")), "a");
        fs::remove_dir_all(&to).unwrap();
        fs::create_dir(&to).unwrap();
        // The same name twice.
        let outcome = copy(&["a.txt", r"sub\a.txt"]);
        assert_eq!(outcome.new, [to.join("a.txt"), to.join("a (2).txt")]);
        assert_eq!(text(to.join("a (2).txt")), "b");
        assert!(copy(&["gone.txt"]).error.is_some());

        // The ZIP file itself is a file like any other.
        let outcome = copy(&[""]);
        assert_eq!((outcome.error, outcome.new), (None, vec![to.join("x.zip")]));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn another_program_gets_files_of_its_own() {
        let root = folder("loan");
        let file = root.join("x.zip");
        fs::write(&file, zip(&[("a.txt", "a"), ("sub/b.txt", "b")])).unwrap();
        let loan = Loan::new(&[file.join("a.txt"), file.join("sub")]).unwrap();
        let paths = loan.paths();
        assert!(!paths[0].exists());
        loan.unpack().unwrap();
        assert_eq!(text(paths[0].clone()) + &text(paths[1].join("b.txt")), "ab");
        assert!(archive::is_temporary(&paths[0]) && !archive::is_temporary(&file));
        loan.cancel();
        assert!(!paths[0].parent().unwrap().exists());
        assert!(Loan::new(&[root.join("to")]).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
