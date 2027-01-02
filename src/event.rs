//! What the threads in the background tell the window.

use crate::{icons, listing::Listing, ops, places::Drive, update};
use std::{
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicIsize, Ordering::*},
        mpsc::Sender,
    },
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

/// Tells the window to look at its events.
pub const WM_EVENT: u32 = WM_APP + 1;

pub enum Event {
    /// A folder was read. Its entries are in the order of their names.
    Listed {
        turn: u64,
        result: io::Result<Listing>,
    },
    /// The search found something, or is done.
    Found {
        turn: u64,
        batch: Listing,
        done: bool,
        /// This is everything, and what is on display was only right some time ago.
        replace: bool,
    },
    /// How much is in each folder of the one on display, in the order in which they were asked for.
    Sizes {
        turn: u64,
        sizes: Vec<u64>,
        done: bool,
    },
    Icon(icons::Loaded),
    Drives(Vec<Drive>),
    /// Copying, moving, deleting or renaming is over.
    Finished(ops::Outcome),
    /// Files were handed to their programs, or this went wrong before. Or another job is over that
    /// nothing else has to be said about.
    Opened(Option<String>),
    /// A link turned out to lead to a folder, or there was a ZIP file in another one.
    Go(PathBuf),
    /// Another program wants these files in the folder to be selected.
    Mark(Vec<PathBuf>),
    /// What came of looking for a newer version, or of installing it.
    Update(update::News),
}

/// The window, once there is one. The first folder is read before that.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

pub fn set_window(window: HWND) {
    WINDOW.store(window.0 as isize, SeqCst);
    wake();
}

pub fn window() -> Option<HWND> {
    let window = WINDOW.load(SeqCst);
    (window != 0).then_some(HWND(window as _))
}

fn wake() {
    let window = window();
    if window.is_some() {
        let _ = unsafe { PostMessageW(window, WM_EVENT, WPARAM(0), LPARAM(0)) };
    }
}

/// The way to the window. Any thread can have one.
#[derive(Clone)]
pub struct Post(pub Sender<Event>);

impl Post {
    pub fn send(&self, event: Event) {
        // The window closed in the meantime, and nobody needs the answer any more.
        if self.0.send(event).is_ok() {
            wake();
        }
    }
}
