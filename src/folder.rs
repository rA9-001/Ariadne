//! Reads the folder on display, and reads it again when something in it changes.
//!
//! One thread does both. It starts watching before it reads, so nothing that happens in between
//! is missed, and while nothing changes it sleeps in Windows and costs nothing.

use crate::{
    archive::{self, Archive},
    event::{Event, Post},
    listing::{Listing, verbatim},
    network,
    places::{self, Place},
    recycle::Bin,
    sort,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::{IO::*, Threading::*},
    },
    core::Owned,
};

/// An event of Windows, which threads can wait for.
struct Signal(HANDLE);

// Events are made to be used from several threads.
unsafe impl Send for Signal {}
unsafe impl Sync for Signal {}

impl Signal {
    fn new() -> Self {
        // This fails only when Windows has no memory left at all.
        Self(unsafe { CreateEventW(None, false, false, None) }.expect("out of memory"))
    }

    fn set(&self) {
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for Signal {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Signals {
    stop: Signal,
    refresh: Signal,
}

/// What is read.
enum Source {
    Folder {
        path: PathBuf,
        created: bool,
    },
    /// A folder in a ZIP file, which is in the folder `around`.
    Archive {
        file: PathBuf,
        inner: PathBuf,
        around: PathBuf,
    },
    /// Consists of several folders, one on each drive.
    Bin(Bin),
    Network,
    Server(PathBuf),
}

impl Source {
    fn read(&mut self) -> io::Result<Listing> {
        match self {
            Self::Folder { path, created } => {
                let mut listing = Listing::read(path, true)?;
                // When the window opens, Windows needs some milliseconds to say where downloads
                // go. By now, the answer is there.
                if !*created && !places::is_downloads(path) {
                    listing.forget_created();
                }
                Ok(listing)
            }
            Self::Network => Ok(network::computers()),
            Self::Server(name) => network::shares(name),
            Self::Archive { file, inner, .. } => Archive::of(file)?.list(inner),
            Self::Bin(bin) => bin.read(),
        }
    }

    /// Where something changes when what is read does.
    fn watched(&self) -> &[PathBuf] {
        match self {
            // A watched drive cannot be ejected.
            Self::Folder { path, .. } if places::is_removable(path) => &[],
            Self::Folder { path, .. } => std::slice::from_ref(path),
            Self::Archive { around, .. } if places::is_removable(around) => &[],
            Self::Archive { around, .. } => std::slice::from_ref(around),
            Self::Bin(bin) => bin.folders(),
            Self::Network | Self::Server(_) => &[],
        }
    }

    /// Where a password can help.
    fn on_network(&self) -> Option<&Path> {
        match self {
            Self::Folder { path, .. }
                if path.as_os_str().as_encoded_bytes().starts_with(br"\\") =>
            {
                path.ancestors().last()
            }
            Self::Server(name) => Some(name),
            _ => None,
        }
    }
}

/// Keeps the window up to date about one folder, or the recycle bin, until it is dropped.
pub struct Folder(Arc<Signals>);

impl Folder {
    /// Everything it reports carries `turn`. `created` says whether it matters when the files were
    /// created.
    pub fn open(path: PathBuf, created: bool, turn: u64, post: Post) -> Self {
        let signals = Arc::new(Signals {
            stop: Signal::new(),
            refresh: Signal::new(),
        });
        let folder = Self(signals.clone());
        thread::spawn(move || {
            let place = Place::of(&path);
            let source = if place == Place::RecycleBin {
                Source::Bin(Bin::new())
            } else if place == Place::Network {
                Source::Network
            } else if place == Place::Server {
                Source::Server(path)
            } else if let Some((file, inner)) = archive::split(&path) {
                let around = file.parent().unwrap_or(&file).into();
                Source::Archive {
                    file,
                    inner,
                    around,
                }
            } else {
                Source::Folder { path, created }
            };
            follow(source, turn, &signals, &post)
        });
        folder
    }

    pub fn refresh(&self) {
        self.0.refresh.set();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        self.0.stop.set();
    }
}

/// Changes rarely come alone. This is how long the thread waits for the rest of them.
const PAUSE: Duration = Duration::from_millis(60);

fn follow(mut source: Source, turn: u64, signals: &Signals, post: &Post) {
    let mut watches: Vec<Watch> = source
        .watched()
        .iter()
        .filter_map(|path| Watch::new(path))
        .collect();
    let mut last = 0;
    let (mut asked, mut is_first) = (true, true);
    loop {
        let started = Instant::now();
        let mut result = source.read();
        if let Err(error) = &result
            && std::mem::take(&mut is_first)
            && network::wants_a_password(error)
            && source.on_network().is_some_and(network::sign_in)
        {
            result = source.read();
        }
        let result = result.map(|mut listing| {
            sort::by_name(&mut listing);
            listing
        });
        let took = started.elapsed();
        let now = result.as_ref().map_or(0, fingerprint);
        // Most changes are of no consequence for the list, such as a file that was opened.
        if asked || now != last {
            post.send(Event::Listed { turn, result });
        }
        last = now;

        let mut handles = vec![signals.stop.0, signals.refresh.0];
        handles.extend(watches.iter().map(|watch| *watch.changed));
        match unsafe { WaitForMultipleObjects(&handles, false, INFINITE) }.0 as usize {
            1 => asked = true,
            which if (2..handles.len()).contains(&which) => {
                asked = false;
                // A folder that takes long to read is not read all the time, unless somebody asks.
                let pause = PAUSE.max(took * 10).as_millis() as u32;
                match unsafe { WaitForMultipleObjects(&handles[..2], false, pause) } {
                    WAIT_TIMEOUT => {}
                    WAIT_OBJECT_0 => return,
                    _ => asked = true,
                }
                // Watch again before reading again.
                if !watches[which - 2].next() {
                    watches.remove(which - 2);
                }
            }
            _ => return,
        }
    }
}

/// A number that is another one as soon as anything in the listing is. It only has to tell apart
/// what was there from what is there now, so it can do without a hash that resists attacks.
pub fn fingerprint(listing: &Listing) -> u64 {
    let mut hash = 0u64;
    let mut add = |value: u64| {
        hash = (hash.rotate_left(5) ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    };
    for entry in &listing.entries {
        for part in listing.name(entry).chunks(4) {
            add(part
                .iter()
                .fold(0, |all, &letter| all << 16 | letter as u64));
        }
        add(entry.size);
        add(entry.modified as u64);
        add(entry.attributes as u64);
    }
    hash
}

struct Watch {
    folder: Owned<HANDLE>,
    changed: Owned<HANDLE>,
    /// Windows writes into both of these whenever something changes, so they must not move.
    overlapped: Box<OVERLAPPED>,
    buffer: Vec<u64>,
    waiting: bool,
}

impl Watch {
    fn new(path: &Path) -> Option<Self> {
        let mut watch = unsafe {
            Self {
                folder: Owned::new(
                    CreateFileW(
                        &verbatim(path),
                        FILE_LIST_DIRECTORY.0,
                        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                        None,
                        OPEN_EXISTING,
                        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                        None,
                    )
                    .ok()?,
                ),
                changed: Owned::new(CreateEventW(None, false, false, None).ok()?),
                overlapped: Box::default(),
                // What exactly changed does not matter, because the folder is read again anyway.
                buffer: vec![0; 128],
                waiting: false,
            }
        };
        watch.next().then_some(watch)
    }

    /// Asks Windows to report the next change.
    fn next(&mut self) -> bool {
        const WHAT: FILE_NOTIFY_CHANGE = FILE_NOTIFY_CHANGE(
            FILE_NOTIFY_CHANGE_FILE_NAME.0
                | FILE_NOTIFY_CHANGE_DIR_NAME.0
                | FILE_NOTIFY_CHANGE_ATTRIBUTES.0
                | FILE_NOTIFY_CHANGE_SIZE.0
                | FILE_NOTIFY_CHANGE_LAST_WRITE.0,
        );
        *self.overlapped = OVERLAPPED {
            hEvent: *self.changed,
            ..Default::default()
        };
        let start = self.buffer.as_mut_ptr().cast();
        let bytes = size_of_val(self.buffer.as_slice()) as u32;
        let asked = Some(&raw mut *self.overlapped);
        self.waiting = unsafe {
            ReadDirectoryChangesW(*self.folder, start, bytes, false, WHAT, None, asked, None)
        }
        .is_ok();
        self.waiting
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.waiting {
            // The buffer can only go away once Windows has let go of it.
            unsafe {
                let _ = CancelIoEx(*self.folder, Some(&*self.overlapped));
                let _ = GetOverlappedResult(*self.folder, &*self.overlapped, &mut 0, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::mpsc::{Receiver, channel},
    };

    fn names(events: &Receiver<Event>) -> Vec<String> {
        let Ok(Event::Listed {
            turn: 7,
            result: Ok(listing),
        }) = events.recv_timeout(Duration::from_secs(5))
        else {
            panic!("no listing");
        };
        let name = |entry| String::from_utf16_lossy(listing.name(entry));
        let mut names: Vec<_> = listing.entries.iter().map(name).collect();
        names.sort();
        names
    }

    #[test]
    fn changes_are_reported_until_it_is_dropped() {
        let path = std::env::temp_dir().join("ariadne-folder");
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        let (post, events) = channel();
        let folder = Folder::open(path.clone(), false, 7, Post(post));
        assert!(names(&events).is_empty());
        fs::write(path.join("a"), "").unwrap();
        assert_eq!(names(&events), ["a"]);
        fs::rename(path.join("a"), path.join("b")).unwrap();
        assert_eq!(names(&events), ["b"]);
        // Nothing changed, but somebody wants to know.
        folder.refresh();
        assert_eq!(names(&events), ["b"]);
        drop(folder);
        // The thread is gone, and with it the sender.
        assert!(events.recv_timeout(Duration::from_secs(5)).is_err());
        fs::remove_dir_all(&path).unwrap();
        assert!(!path.exists());
    }
}
