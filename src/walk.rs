//! Goes through everything below a folder with several processor cores.
//!
//! What the index knows is taken from there. Only folders that changed since, or that it has never
//! seen, are read.

use crate::{
    index::{Index, Part, Top, Volume, Writer},
    listing::{self, Raw},
};
use std::{
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    thread,
};

/// Gets to see everything. Each thread has one of its own.
pub trait Visit: Send {
    /// An entry of a folder that was read.
    fn read(&mut self, folder: &Path, raw: &Raw);
    /// A folder the index knows, with all that is in it.
    fn known(&mut self, index: &Index, at: u32, top: &Top);
    /// Called again and again, for passing on what was found.
    fn pause(&mut self) {}
}

/// For going through folders only for the sake of the index.
pub struct Nobody;

impl Visit for Nobody {
    fn read(&mut self, _: &Path, _: &Raw) {}
    fn known(&mut self, _: &Index, _: u32, _: &Top) {}
}

enum Place {
    /// A folder to read. It has an id where there is an index, and may be in there as it was.
    Read {
        id: u64,
        modified: i64,
        path: PathBuf,
        old: Option<u32>,
    },
    /// Folders in the index that are next to each other.
    Known {
        first: u32,
        count: u32,
        top: Arc<Top>,
    },
}

struct Job {
    place: Place,
    /// The number of the first folder in the new index, and of the one they are in.
    number: u32,
    parent: u32,
    /// Everything else is only kept for the new index.
    wanted: bool,
}

struct Shared {
    jobs: Vec<Job>,
    /// Threads that have work and may still find more.
    busy: usize,
}

pub struct Walk<'a> {
    pub volume: Option<&'a Volume>,
    pub index: Option<&'a Index>,
    /// Writes down everything that is visited.
    pub writer: Option<&'a Writer>,
    /// Ends it early. What has not been read by then is marked as such for the writer.
    pub stop: &'a AtomicBool,
    /// How many folders were visited so far.
    pub folders: &'a AtomicU64,
}

/// How many known folders are looked at before asking whether another thread has nothing to do.
const STEP: u32 = 64;

impl Walk<'_> {
    /// Visits everything below a folder. Links are visited but not followed, and what cannot be
    /// read is left out. `number` is the one the writer has given to that folder.
    pub fn below<V: Visit>(&self, path: &Path, id: u64, number: u32, new: impl Fn() -> V + Sync) {
        let job = self.job(path.into(), id, 0, number, number);
        self.run(vec![job], self.writer, None, &new);
    }

    /// Goes through the whole index for the writer, but reads and visits only what is below the
    /// `folder` with that path. The rest stays as it is, and remembers what has changed.
    pub fn renew<V: Visit>(
        &self,
        writer: &mut Writer,
        folder: Option<(u32, &Path)>,
        new: impl Fn() -> V + Sync,
    ) {
        let Some(index) = self.index else { return };
        let mut jobs = Vec::new();
        for &first in index.tops() {
            // A folder above may have been searched in the meantime, or it was deleted.
            let id = index.folder(first).id;
            if writer.has(id) || self.volume.is_none_or(|volume| volume.open(id).is_err()) {
                continue;
            }
            let (count, path) = (1, PathBuf::new());
            let top = Arc::new(Top { at: first, path });
            let number = writer.top();
            jobs.push(Job {
                place: Place::Known { first, count, top },
                number,
                parent: number,
                wanted: false,
            });
        }
        let focus = folder.map(|(at, path)| {
            let path = path.to_path_buf();
            Arc::new(Top { at, path })
        });
        self.run(jobs, Some(writer), focus, &new);
    }

    /// From the `focus` on, everything is wanted.
    fn run<V: Visit>(
        &self,
        jobs: Vec<Job>,
        writer: Option<&Writer>,
        focus: Option<Arc<Top>>,
        new: &(impl Fn() -> V + Sync),
    ) {
        let shared = Mutex::new(Shared { jobs, busy: 0 });
        let (changed, waiting) = (Condvar::new(), AtomicUsize::new(0));
        let run = || {
            let mut visit = new();
            let mut hand = Hand {
                buffer: listing::buffer(),
                part: writer.map(Part::new),
                focus: focus.clone(),
            };
            // The newest folder first: that keeps the list of open folders short.
            let mut own: Vec<Job> = Vec::new();
            let mut guard = shared.lock().unwrap();
            loop {
                let Some(job) = guard.jobs.pop() else {
                    if guard.busy == 0 {
                        changed.notify_all();
                        drop(guard);
                        if let Some(part) = &mut hand.part {
                            part.flush();
                        }
                        return;
                    }
                    waiting.fetch_add(1, Relaxed);
                    guard = changed.wait(guard).unwrap();
                    waiting.fetch_sub(1, Relaxed);
                    continue;
                };
                guard.busy += 1;
                drop(guard);
                own.push(job);
                while let Some(job) = own.pop() {
                    if writer.is_none() && self.stop.load(Relaxed) {
                        own.clear();
                        break;
                    }
                    self.step(job, &mut own, &mut hand, &mut visit);
                    visit.pause();
                    // The oldest have the most below them.
                    if own.len() > 1 && waiting.load(Relaxed) > 0 {
                        let older = own.len() / 2;
                        shared.lock().unwrap().jobs.extend(own.drain(..older));
                        changed.notify_all();
                    }
                }
                guard = shared.lock().unwrap();
                guard.busy -= 1;
            }
        };
        // Opening a folder is mostly work for the file system, which has locks of its own. Two
        // threads on the same core only wait for each other there: measured, half as many are
        // faster.
        let threads = thread::available_parallelism().map_or(4, |n| (n.get() / 2).max(4));
        thread::scope(|scope| (0..threads).for_each(|_| drop(scope.spawn(run))));
    }

    fn job(&self, path: PathBuf, id: u64, modified: i64, number: u32, parent: u32) -> Job {
        let known = self.index.and_then(|index| Some((index.find(id)?, index)));
        let place = match known {
            Some((first, index)) if !index.is_changed(first) => Place::Known {
                first,
                count: 1,
                top: Arc::new(Top { at: first, path }),
            },
            _ => Place::Read {
                id,
                modified,
                path,
                old: known.map(|(at, _)| at),
            },
        };
        Job {
            place,
            number,
            parent,
            wanted: true,
        }
    }

    /// Keeps a folder for the new index as it was, and everything in it.
    fn keep(&self, at: u32, job: &Job, own: &mut Vec<Job>, hand: &mut Hand, top: &Arc<Top>) {
        let (Some(index), Some(part)) = (self.index, &mut hand.part) else {
            return;
        };
        let folder = index.folder(at);
        let new = part.copy(index, at, job.number, job.parent);
        if folder.children > 0 {
            own.push(Job {
                place: Place::Known {
                    first: folder.first,
                    count: folder.children,
                    top: top.clone(),
                },
                number: new,
                parent: job.number,
                wanted: false,
            });
        }
    }

    fn step<V: Visit>(&self, job: Job, own: &mut Vec<Job>, hand: &mut Hand, visit: &mut V) {
        let (first, count, top) = match &job.place {
            Place::Read { .. } => return self.read(job, own, hand, visit),
            Place::Known { first, count, top } => (*first, *count, top),
        };
        let Some(index) = self.index else { return };
        // In halves, so that there is something worth sharing with another thread.
        let mut here = count;
        while here > STEP {
            let half = here / 2;
            own.push(Job {
                place: Place::Known {
                    first: first + half,
                    count: here - half,
                    top: top.clone(),
                },
                number: job.number + half,
                ..job
            });
            here = half;
        }
        let count = here;
        if job.wanted {
            self.folders.fetch_add(count as u64, Relaxed);
        }
        for i in 0..count {
            let (at, number) = (first + i, job.number + i);
            let (wanted, top) = match &hand.focus {
                Some(focus) if focus.at == at => (true, &focus.clone()),
                _ => (job.wanted, top),
            };
            let folder = index.folder(at);
            if !wanted || index.is_changed(at) {
                let place = Place::Read {
                    id: folder.id,
                    modified: folder.modified,
                    path: if wanted {
                        index.path(at, top)
                    } else {
                        PathBuf::new()
                    },
                    old: Some(at),
                };
                let job = Job {
                    place,
                    number,
                    wanted,
                    ..job
                };
                if wanted {
                    own.push(job);
                } else {
                    self.keep(at, &job, own, hand, top);
                }
                continue;
            }
            visit.known(index, at, top);
            let part = hand.part.as_mut();
            let new = part.map_or(0, |part| part.copy(index, at, number, job.parent));
            if folder.children > 0 {
                own.push(Job {
                    place: Place::Known {
                        first: folder.first,
                        count: folder.children,
                        top: top.clone(),
                    },
                    number: new,
                    parent: number,
                    wanted,
                });
            }
        }
    }

    fn read<V: Visit>(&self, job: Job, own: &mut Vec<Job>, hand: &mut Hand, visit: &mut V) {
        let Place::Read {
            id,
            mut modified,
            ref path,
            old,
        } = job.place
        else {
            return;
        };
        let (number, parent) = (job.number, job.parent);
        if self.stop.load(Relaxed) {
            // The next search can go on from here.
            if let Some(at) = old {
                let path = PathBuf::new();
                self.keep(at, &job, own, hand, &Arc::new(Top { at, path }));
            } else if let Some(part) = &mut hand.part {
                part.end(number, parent, id, modified, false);
            }
            return;
        }
        self.folders.fetch_add(1, Relaxed);
        let Hand { buffer, part, .. } = hand;
        let folder = match self.volume {
            Some(volume) => volume.open(id),
            None => listing::open(path),
        };
        let mut inside: Vec<(PathBuf, u64, i64)> = Vec::new();
        let result = folder.and_then(|folder| {
            listing::read(&folder, self.volume.is_some(), buffer, |raw| {
                if raw.is_dots() {
                    if raw.name.len() == 1 {
                        modified = raw.modified;
                    }
                    return;
                }
                visit.read(path, raw);
                let follow = raw.is_folder() && !raw.is_link();
                if follow {
                    let path = path.join(OsString::from_wide(raw.name));
                    inside.push((path, raw.id, raw.modified));
                }
                if let Some(part) = part {
                    part.add(raw, follow);
                }
            })
        });
        // Not being allowed to is an answer, and stays the same until somebody changes it.
        let whole = match result {
            Ok(()) => true,
            Err(error) => {
                let kind = error.kind();
                kind == io::ErrorKind::PermissionDenied || kind == io::ErrorKind::NotFound
            }
        };
        let first = part
            .as_mut()
            .map_or(0, |part| part.end(number, parent, id, modified, whole));
        for (i, (path, id, modified)) in inside.into_iter().enumerate() {
            own.push(self.job(path, id, modified, first + i as u32, number));
        }
    }
}

struct Hand<'a> {
    buffer: listing::Buffer,
    part: Option<Part<'a>>,
    focus: Option<Arc<Top>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Count<'a>(&'a AtomicU64, &'a AtomicU64);

    impl Visit for Count<'_> {
        fn read(&mut self, _: &Path, raw: &Raw) {
            if !raw.is_folder() {
                self.0.fetch_add(1, Relaxed);
                self.1.fetch_add(raw.size, Relaxed);
            }
        }

        fn known(&mut self, _: &Index, _: u32, _: &Top) {}
    }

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
        let walk = Walk {
            volume: None,
            index: None,
            writer: None,
            stop: &AtomicBool::new(false),
            folders: &folders,
        };
        walk.below(&root, 0, 0, || Count(&files, &bytes));
        assert_eq!((files.into_inner(), bytes.into_inner()), (60, 600));
        assert_eq!(folders.into_inner(), 1 + 3 + 15 + 60);
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }
}
