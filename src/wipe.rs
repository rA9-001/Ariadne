//! Deletes for good what is in the recycle bin, as fast as the drive can.
//!
//! Windows takes milliseconds for each file, because it prepares for everything that might come
//! up. Nearly always, nothing does: these files are the user's own, and nobody uses them any more.
//! So they are simply deleted, by several threads. The file system opens files for all of them at
//! the same time, but takes names out of a folder one after the other, which is the limit. What
//! cannot be deleted like this is left for Windows.

use crate::{listing::verbatim, recycle::note_of};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread,
};

/// More threads than this only wait for each other.
const THREADS: usize = 8;
/// So many files are deleted before looking for other work.
const PART: usize = 64;

/// A folder that is deleted as soon as nothing is in it any more: everything in it holds on to it.
struct Folder {
    path: PathBuf,
    within: Within,
}

enum Within {
    Folder(Arc<Folder>),
    /// It is in the recycle bin itself, at this place.
    Bin(PathBuf),
}

enum Task {
    /// Files and folders in the recycle bin.
    Places(Vec<PathBuf>),
    Folder(Arc<Folder>),
    /// Files in a folder.
    Files(Arc<Folder>, Vec<OsString>),
}

#[derive(Default)]
struct Shared {
    tasks: Vec<Task>,
    /// Threads that have work and may still find more.
    busy: usize,
    gone: HashSet<PathBuf>,
}

#[derive(Default)]
struct Wipe {
    shared: Mutex<Shared>,
    more: Condvar,
}

/// Deletes files and folders in the recycle bin together with their notes. Returns those that are
/// gone. Links are deleted, and not what they lead to.
pub fn wipe(places: Vec<PathBuf>) -> HashSet<PathBuf> {
    // One slow drive does not keep the others waiting.
    let mut drives: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for place in places {
        let bin = place.parent().unwrap_or(Path::new(""));
        match drives.get_mut(bin) {
            Some(places) => places.push(place),
            None => drop(drives.insert(bin.into(), vec![place])),
        }
    }
    let wipes: Vec<Wipe> = drives
        .into_values()
        .map(|places| {
            let parts = places.chunks(PART).map(|part| Task::Places(part.to_vec()));
            let wipe = Wipe::default();
            // The last one is the first to be taken.
            wipe.shared.lock().unwrap().tasks = parts.rev().collect();
            wipe
        })
        .collect();
    thread::scope(|scope| {
        for wipe in &wipes {
            for _ in 0..THREADS {
                scope.spawn(|| wipe.work());
            }
        }
    });
    let gone = wipes
        .into_iter()
        .flat_map(|wipe| wipe.shared.into_inner().unwrap().gone);
    gone.collect()
}

impl Wipe {
    fn work(&self) {
        let mut shared = self.shared.lock().unwrap();
        loop {
            if let Some(task) = shared.tasks.pop() {
                shared.busy += 1;
                drop(shared);
                self.run(task);
                shared = self.shared.lock().unwrap();
                shared.busy -= 1;
            } else if shared.busy == 0 {
                self.more.notify_all();
                return;
            } else {
                shared = self.more.wait(shared).unwrap();
            }
        }
    }

    fn add(&self, task: Task) {
        self.shared.lock().unwrap().tasks.push(task);
        self.more.notify_one();
    }

    fn run(&self, task: Task) {
        match task {
            Task::Places(places) => places.into_iter().for_each(|place| self.place(place)),
            Task::Folder(folder) => {
                self.folder(&folder);
                self.leave(folder);
            }
            Task::Files(folder, names) => {
                for name in names {
                    // If one stays, its folder does as well, and so nothing goes unnoticed.
                    let _ = fs::remove_file(folder.path.join(name));
                }
                self.leave(folder);
            }
        }
    }

    fn place(&self, place: PathBuf) {
        let path = PathBuf::from(verbatim(&place).to_os_string());
        // Most are files, so nobody asks before.
        if gone(fs::remove_file(&path)) {
            return self.done(place);
        }
        match fs::symlink_metadata(&path) {
            Ok(what) if what.is_dir() => self.add(Task::Folder(Arc::new(Folder {
                path,
                within: Within::Bin(place),
            }))),
            // A link to a folder.
            Ok(what) if what.is_symlink() && gone(fs::remove_dir(&path)) => self.done(place),
            _ => {}
        }
    }

    fn folder(&self, folder: &Arc<Folder>) {
        let mut names = Vec::new();
        for entry in fs::read_dir(&folder.path).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => self.add(Task::Folder(Arc::new(Folder {
                    path: entry.path(),
                    within: Within::Folder(folder.clone()),
                }))),
                Ok(kind) if kind.is_symlink() => {
                    let path = entry.path();
                    let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir(&path));
                }
                _ => names.push(entry.file_name()),
            }
            if names.len() == PART {
                self.add(Task::Files(folder.clone(), std::mem::take(&mut names)));
            }
        }
        if !names.is_empty() {
            self.add(Task::Files(folder.clone(), names));
        }
    }

    /// Whoever leaves a folder last deletes it, and with that leaves the one around it.
    fn leave(&self, mut folder: Arc<Folder>) {
        while let Some(empty) = Arc::into_inner(folder) {
            let gone = gone(fs::remove_dir(&empty.path));
            match empty.within {
                Within::Folder(around) => folder = around,
                Within::Bin(place) => {
                    if gone {
                        self.done(place);
                    }
                    return;
                }
            }
        }
    }

    /// The note goes last. If something ends this too early, the rest is still in the recycle bin.
    fn done(&self, place: PathBuf) {
        if let Some(note) = note_of(&place) {
            let _ = fs::remove_file(note);
        }
        self.shared.lock().unwrap().gone.insert(place);
    }
}

fn gone(result: io::Result<()>) -> bool {
    result.map_or_else(|error| error.kind() == io::ErrorKind::NotFound, |()| true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recycle::tests::put;
    use std::os::windows::fs::OpenOptionsExt;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("ariadne-wipe-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn names(folder: &Path) -> Vec<String> {
        let name = |entry: io::Result<fs::DirEntry>| entry.unwrap().file_name();
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| name(entry).into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn whatever_is_in_a_folder_goes_with_it() {
        let bin = folder("all");
        // Nobody may follow a link from the recycle bin to files that were never deleted.
        let outside = folder("outside");
        fs::write(outside.join("precious"), "x").unwrap();
        put(&bin, "AAAAAA.txt", r"C:\x\a.txt", 1, 1, 2);
        put(&bin, "BBBBBB.txt", r"C:\x\b.txt", 1, 1, 2);
        let top = PathBuf::from(verbatim(&bin.join("$RCCCCCC")).to_os_string());
        fs::write(bin.join("$ICCCCCC"), "note").unwrap();
        let mut deep = top.clone();
        for level in 0..30 {
            deep.push(format!("folder {level}"));
            fs::create_dir_all(&deep).unwrap();
            fs::write(deep.join("file"), "x").unwrap();
        }
        assert!(deep.as_os_str().len() > 300);
        fs::create_dir(top.join("many")).unwrap();
        for i in 0..PART * 3 + 1 {
            fs::write(top.join("many").join(i.to_string()), "x").unwrap();
        }
        fs::write(top.join("ends with a dot."), "x").unwrap();
        fs::create_dir(top.join("empty")).unwrap();
        let protected = top.join("protected");
        fs::write(&protected, "x").unwrap();
        let mut rights = fs::metadata(&protected).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(&protected, rights).unwrap();
        for link in [bin.join("$RCCCCCC").join("link"), bin.join("$RDDDDDD")] {
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/j"])
                .args([&link, &outside])
                .output();
            assert!(made.unwrap().status.success());
        }
        let place = |name: &str| bin.join(name);
        let places = ["$RAAAAAA.txt", "$RCCCCCC", "$RDDDDDD", "$REEEEEE"].map(place);
        // The last one was gone already, which is just as good.
        assert_eq!(wipe(places.to_vec()), places.into_iter().collect());
        assert_eq!(names(&bin), ["$IBBBBBB.txt", "$RBBBBBB.txt"]);
        assert_eq!(names(&outside), ["precious"]);
        assert!(wipe(Vec::new()).is_empty());
        fs::remove_dir_all(bin).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn what_is_in_use_stays_in_the_recycle_bin() {
        let bin = folder("use");
        put(&bin, "AAAAAA.txt", r"C:\x\a.txt", 1, 1, 2);
        put(&bin, "BBBBBB.txt", r"C:\x\b.txt", 1, 1, 2);
        let inner = bin.join("$RCCCCCC").join("inner");
        fs::create_dir_all(&inner).unwrap();
        fs::write(bin.join("$ICCCCCC"), "note").unwrap();
        for name in ["used", "free"] {
            fs::write(inner.join(name), "x").unwrap();
        }
        let hold = |path: &Path| fs::File::options().read(true).share_mode(0).open(path);
        let held = [bin.join("$RAAAAAA.txt"), inner.join("used")].map(|path| hold(&path).unwrap());
        let places = ["$RAAAAAA.txt", "$RBBBBBB.txt", "$RCCCCCC"].map(|name| bin.join(name));
        assert_eq!(wipe(places.to_vec()), HashSet::from([places[1].clone()]));
        let left = ["$IAAAAAA.txt", "$ICCCCCC", "$RAAAAAA.txt", "$RCCCCCC"];
        assert_eq!(names(&bin), left);
        assert_eq!(names(&inner), ["used"]);
        drop(held);
        assert_eq!(wipe(places.to_vec()).len(), 3);
        assert!(names(&bin).is_empty());
        fs::remove_dir_all(bin).unwrap();
    }
}
