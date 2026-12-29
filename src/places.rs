//! The drives and the user's own folders.

use crate::{
    event::{Event, Post},
    loc::{Key, t},
};
use std::{
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    thread,
};
use windows::{
    Win32::{
        Storage::FileSystem::*,
        System::{Com::CoTaskMemFree, WindowsProgramming::*},
        UI::Shell::*,
    },
    core::{GUID, HSTRING},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    pub root: PathBuf,
    pub name: String,
    pub kind: u32,
    pub free: u64,
    /// 0 for a drive without a disc or card in it.
    pub total: u64,
}

impl Drive {
    /// "Windows (C:)", like everywhere else in Windows.
    pub fn title(&self) -> String {
        let letter = self.root.to_string_lossy();
        let name = match self.kind {
            _ if !self.name.is_empty() => &self.name,
            DRIVE_REMOVABLE => t(Key::DriveRemovable),
            DRIVE_REMOTE => t(Key::DriveNetwork),
            DRIVE_CDROM => t(Key::DriveDisc),
            _ => t(Key::DriveLocal),
        };
        format!("{name} ({})", letter.trim_end_matches('\\'))
    }

    /// Used part of the drive, from 0 to 1.
    pub fn used(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            1.0 - self.free as f32 / self.total as f32
        }
    }
}

fn kind(root: &Path) -> u32 {
    unsafe { GetDriveTypeW(&HSTRING::from(root)) }
}

/// Watching such a drive would keep Windows from ejecting it.
pub fn is_removable(path: &Path) -> bool {
    path.ancestors()
        .last()
        .is_some_and(|root| matches!(kind(root), DRIVE_REMOVABLE | DRIVE_CDROM))
}

fn drive(letter: u8) -> Option<Drive> {
    let root = PathBuf::from(format!("{}:\\", letter as char));
    let kind = kind(&root);
    if matches!(kind, DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR) {
        return None;
    }
    let path = HSTRING::from(root.as_path());
    let mut name = [0u16; 64];
    let (mut free, mut total) = (0, 0);
    unsafe {
        // Both fail for a drive without a disc in it, which is then shown as empty.
        let _ = GetVolumeInformationW(&path, Some(&mut name), None, None, None, None);
        let _ = GetDiskFreeSpaceExW(&path, Some(&mut free), Some(&mut total), None);
    }
    let end = name.iter().position(|&c| c == 0).unwrap_or(0);
    let name = String::from_utf16_lossy(&name[..end]);
    Some(Drive {
        root,
        name,
        kind,
        free,
        total,
    })
}

/// Looks at every drive on a thread of its own: one that sleeps or is not reachable takes seconds.
pub fn load_drives(post: Post) {
    thread::spawn(move || {
        let letters = unsafe { GetLogicalDrives() };
        let present = (0..26u8).filter(|i| letters & 1 << i != 0);
        let drives: Vec<_> = present
            .map(|i| thread::spawn(move || drive(b'A' + i)))
            .collect();
        let drives = drives
            .into_iter()
            .filter_map(|drive| drive.join().ok().flatten())
            .collect();
        post.send(Event::Drives(drives));
    });
}

/// A folder of the user, with its name and its sign in the icon font.
#[derive(Clone, Debug)]
pub struct Known {
    pub path: PathBuf,
    pub name: Key,
    pub glyph: u16,
}

pub fn known() -> Vec<Known> {
    const FOLDERS: [(GUID, Key, u16); 7] = [
        (FOLDERID_Profile, Key::Profile, 0xE77B),
        (FOLDERID_Desktop, Key::Desktop, 0xE7F4),
        (FOLDERID_Downloads, Key::Downloads, 0xE896),
        (FOLDERID_Documents, Key::Documents, 0xE8A5),
        (FOLDERID_Pictures, Key::Pictures, 0xE8B9),
        (FOLDERID_Music, Key::Music, 0xE8D6),
        (FOLDERID_Videos, Key::Videos, 0xE714),
    ];
    let folders = FOLDERS.iter().filter_map(|(id, name, glyph)| {
        Some(Known {
            path: known_path(id)?,
            name: *name,
            glyph: *glyph,
        })
    });
    let cloud = std::env::var_os("OneDrive")
        .map(PathBuf::from)
        .filter(|path| path.is_dir());
    folders
        .chain(cloud.map(|path| Known {
            path,
            name: Key::OneDrive,
            glyph: 0xE753,
        }))
        .collect()
}

fn known_path(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let result = std::ffi::OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        Some(result.into())
    }
}
