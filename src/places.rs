//! The drives, the user's own folders, and the places that are not a folder on a disk.

use crate::{
    archive,
    event::{Event, Post},
    listing::{Listing, Raw},
    loc::{Key, t},
    network,
    sort::{Column, Sort},
};
use std::{
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{OnceLock, mpsc::channel},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Storage::FileSystem::*,
        System::{Com::CoTaskMemFree, WindowsProgramming::*},
        UI::Shell::*,
    },
    core::{GUID, HSTRING},
};

/// "This PC", which shows the drives. This is the name the shell has for it.
pub const COMPUTER: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
/// The same for the recycle bin.
pub const RECYCLE_BIN: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";

/// The computers in the network.
pub const NETWORK: &str = "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}";

/// What a path leads to.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum Place {
    /// A folder on a disk, or on the network.
    #[default]
    Folder,
    Computer,
    RecycleBin,
    Network,
    /// A computer with folders that it shares.
    Server,
    /// A ZIP file, or a folder in one.
    Archive,
}

impl Place {
    /// Asks the disk if there is something in the path that is called like a ZIP file.
    pub fn of(path: &Path) -> Self {
        match Self::by_name(path) {
            Self::Folder if archive::split(path).is_some() => Self::Archive,
            place => place,
        }
    }

    /// The same without looking whether a folder is one.
    fn by_name(path: &Path) -> Self {
        match path.as_os_str() {
            path if path == COMPUTER => Self::Computer,
            path if path == RECYCLE_BIN => Self::RecycleBin,
            path if path == NETWORK => Self::Network,
            _ if network::server(path).is_some() => Self::Server,
            _ => Self::Folder,
        }
    }
}

/// Whether two paths are the same, however somebody wrote them.
pub fn is_same(one: &Path, other: &Path) -> bool {
    // This leaves out a separator at the end.
    let (one, other) = (one.components().as_path(), other.components().as_path());
    one.as_os_str().eq_ignore_ascii_case(other)
}

/// Where browsers put what they download. Asking Windows takes some milliseconds the first time.
fn downloads() -> Option<&'static Path> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| known_path(&FOLDERID_Downloads))
        .as_deref()
}

pub fn is_downloads(path: &Path) -> bool {
    downloads().is_some_and(|downloads| is_same(downloads, path))
}

/// The order of a place that nobody has sorted yet.
pub fn order(path: &Path) -> Sort {
    let by = match Place::by_name(path) {
        // What was deleted by mistake was usually deleted just now.
        Place::RecycleBin => Column::Modified,
        // And what somebody looks for here usually came just now.
        Place::Folder if is_downloads(path) => Column::Created,
        _ => return Sort::default(),
    };
    Sort {
        by,
        descending: true,
    }
}

/// The path of a place that is not a folder, if that is what somebody wrote.
pub fn special(text: &str) -> Option<PathBuf> {
    let names = [
        (COMPUTER, [COMPUTER, "shell:MyComputerFolder"]),
        (RECYCLE_BIN, [RECYCLE_BIN, "shell:RecycleBinFolder"]),
        (NETWORK, [NETWORK, "shell:NetworkPlacesFolder"]),
    ];
    let is = |name: &str| name.eq_ignore_ascii_case(text);
    let mut all = names.iter();
    all.find(|(_, names)| names.iter().any(|name| is(name)))
        .map(|(path, _)| path.into())
}

/// The way up. Above the drives and the network is the place that shows them all.
pub fn parent(path: &Path) -> Option<PathBuf> {
    match (Place::by_name(path), path.parent()) {
        (Place::Computer, _) => None,
        (Place::Folder, Some(parent)) => Some(parent.into()),
        (Place::Folder, None) => Some(network::above(path).unwrap_or(COMPUTER.into())),
        (Place::Server, _) => Some(NETWORK.into()),
        _ => Some(COMPUTER.into()),
    }
}

/// What a place is called: the last part of its path, or its name in the current language.
pub fn title(path: &Path) -> String {
    match Place::by_name(path) {
        Place::Computer => t(Key::Computer).into(),
        Place::RecycleBin => t(Key::RecycleBin).into(),
        Place::Network => t(Key::Network).into(),
        _ => {
            let name = path.file_name().unwrap_or(path.as_os_str());
            let name = name.to_string_lossy();
            let name = name.trim_end_matches('\\');
            // A computer, or a folder it shares.
            let start = name.strip_prefix(r"\\").and_then(|name| name.rfind('\\'));
            let start = start.map_or(0, |at| at + 3);
            name[start..].trim_start_matches('\\').to_owned()
        }
    }
}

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

/// The drives as entries of a listing, and behind them the way into the network.
pub fn listing(drives: &[Drive]) -> Listing {
    let mut listing = Listing::default();
    for drive in drives {
        let title: Vec<u16> = drive.title().encode_utf16().collect();
        let raw = Raw::new(&title, FILE_ATTRIBUTE_DIRECTORY.0, 0, 0);
        listing.push_placed(&drive.root, Path::new(""), &raw);
    }
    let title: Vec<u16> = t(Key::Network).encode_utf16().collect();
    let raw = Raw::new(&title, FILE_ATTRIBUTE_DIRECTORY.0, 0, 0);
    listing.push_placed(Path::new(NETWORK), Path::new(""), &raw);
    listing
}

/// The drives on which looking at everything does not take forever.
pub fn searchable(drives: &[Drive]) -> Vec<PathBuf> {
    let local = |drive: &&Drive| matches!(drive.kind, DRIVE_FIXED | DRIVE_REMOVABLE);
    let drives = drives.iter().filter(local).filter(|drive| drive.total > 0);
    drives.map(|drive| drive.root.clone()).collect()
}

/// All drives there are, without looking at any of them.
fn roots() -> impl Iterator<Item = PathBuf> {
    let letters = unsafe { GetLogicalDrives() };
    let present = (0..26u8).filter(move |i| letters & 1 << i != 0);
    present.map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char)))
}

/// The drives that are built in, or behave like it.
pub fn disks() -> Vec<PathBuf> {
    roots().filter(|root| kind(root) == DRIVE_FIXED).collect()
}

/// Asks a drive about itself, which takes seconds if it sleeps or is not reachable.
fn ask(drive: &mut Drive) {
    let path = HSTRING::from(drive.root.as_path());
    let mut name = [0u16; 64];
    let (mut free, mut total) = (0, 0);
    unsafe {
        // Both fail for a drive without a disc in it, which is then shown as empty.
        let _ = GetVolumeInformationW(&path, Some(&mut name), None, None, None, None);
        let _ = GetDiskFreeSpaceExW(&path, Some(&mut free), Some(&mut total), None);
    }
    let end = name.iter().position(|&c| c == 0).unwrap_or(0);
    drive.name = String::from_utf16_lossy(&name[..end]);
    (drive.free, drive.total) = (free, total);
}

/// Nobody waits longer than this for a drive before seeing the others.
const PATIENCE: Duration = Duration::from_millis(100);

/// Looks at every drive on a thread of its own. Those that do not answer in time are shown the way
/// they were `before`, and once more when they do.
pub fn load_drives(before: Vec<Drive>, post: Post) {
    thread::spawn(move || {
        let drive = |root: PathBuf| {
            let kind = kind(&root);
            let known = before.iter().find(|drive| drive.root == root);
            known
                .filter(|drive| drive.kind == kind)
                .cloned()
                .unwrap_or(Drive {
                    root,
                    name: String::new(),
                    kind,
                    free: 0,
                    total: 0,
                })
        };
        let mut drives: Vec<Drive> = roots().map(drive).collect();
        let (sender, answers) = channel();
        for (i, drive) in drives.iter().enumerate() {
            let (mut drive, sender) = (drive.clone(), sender.clone());
            thread::spawn(move || {
                ask(&mut drive);
                let _ = sender.send((i, drive));
            });
        }
        drop(sender);
        let end = Instant::now() + PATIENCE;
        let mut left = drives.len();
        while left > 0 {
            let wait = end.saturating_duration_since(Instant::now());
            let Ok((i, drive)) = answers.recv_timeout(wait) else {
                break;
            };
            drives[i] = drive;
            left -= 1;
        }
        post.send(Event::Drives(drives.clone()));
        for (i, drive) in answers.iter().take(left) {
            drives[i] = drive;
            post.send(Event::Drives(drives.clone()));
        }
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
            path: if *id == FOLDERID_Downloads {
                downloads()?.into()
            } else {
                known_path(id)?
            },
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

pub fn known_path(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let result = std::ffi::OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        Some(result.into())
    }
}
