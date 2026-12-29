//! Goes through everything below a folder with several processor cores.

use crate::listing::{self, Raw};
use std::{
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread,
};

struct Work {
    folders: Vec<PathBuf>,
    /// Threads that are reading a folder and may still find more.
    busy: usize,
}

/// Calls `visit` with the folder and the entry for everything below `root`, from several threads.
/// Links are visited but not followed, and what cannot be read is left out.
pub fn walk(
    root: &Path,
    stop: &AtomicBool,
    folders: &AtomicU64,
    visit: &(dyn Fn(&Path, &Raw) + Sync),
) {
    let work = Mutex::new(Work {
        folders: vec![root.to_path_buf()],
        busy: 0,
    });
    let changed = Condvar::new();
    let run = || {
        let mut buffer = listing::buffer();
        // The newest folder first: that keeps the list of open folders short.
        let mut own: Vec<PathBuf> = Vec::new();
        let mut guard = work.lock().unwrap();
        loop {
            if stop.load(Relaxed) {
                changed.notify_all();
                return;
            }
            let Some(folder) = guard.folders.pop() else {
                if guard.busy == 0 {
                    changed.notify_all();
                    return;
                }
                guard = changed.wait(guard).unwrap();
                continue;
            };
            guard.busy += 1;
            drop(guard);
            let _ = listing::read(&folder, &mut buffer, |raw| {
                visit(&folder, raw);
                if raw.is_folder() && !raw.is_link() {
                    own.push(folder.join(std::ffi::OsString::from_wide(raw.name)));
                }
            });
            folders.fetch_add(1, Relaxed);
            guard = work.lock().unwrap();
            guard.busy -= 1;
            if own.len() > 1 {
                changed.notify_all();
            }
            guard.folders.append(&mut own);
        }
    };
    // Opening a folder is mostly work for the file system, which has locks of its own. Two threads
    // on the same core only wait for each other there: measured, half as many are faster.
    let threads = thread::available_parallelism().map_or(4, |n| (n.get() / 2).max(4));
    thread::scope(|scope| (0..threads).for_each(|_| drop(scope.spawn(run))));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn everything_is_visited_once_and_links_are_not_followed() {
        let root = std::env::temp_dir().join("ariadne-walk");
        let _ = fs::remove_dir_all(&root);
        for i in 0..60 {
            let folder = root.join(format!("{}\\{}\\{i}", i % 3, i % 5));
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("file"), [0; 10]).unwrap();
        }
        // A junction back to the top: whoever follows it never comes back.
        let link = root.join("0").join("again");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/j"])
            .args([&link, &root])
            .output()
            .unwrap();
        assert!(made.status.success());
        let (files, bytes) = (AtomicU64::new(0), AtomicU64::new(0));
        let folders = AtomicU64::new(0);
        walk(&root, &AtomicBool::new(false), &folders, &|_, raw| {
            if !raw.is_folder() {
                files.fetch_add(1, Relaxed);
                bytes.fetch_add(raw.size, Relaxed);
            }
        });
        assert_eq!((files.into_inner(), bytes.into_inner()), (60, 600));
        assert_eq!(folders.into_inner(), 1 + 3 + 15 + 60);
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }
}
