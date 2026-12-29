//! The recycle bin, read directly from the drives.
//!
//! Every drive has a folder for what each user deleted there. A deleted file is renamed to
//! something like "$RA1B2C3.txt", and "$IA1B2C3.txt" next to it notes what it was called, where it
//! was, how large it is and when it was deleted.

use crate::{
    listing::{Buffer, Listing, Raw, buffer, open, read},
    places,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs, io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::OnceLock,
    thread,
    time::{Duration, SystemTime},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HLOCAL, LocalFree},
        Security::{Authorization::ConvertSidToStringSidW, *},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    core::{Owned, PWSTR},
};

windows_core::link!("shell32.dll" "system" fn SHUpdateRecycleBinIcon());

/// What is noted about a deleted file.
#[derive(Clone, Debug, PartialEq)]
struct Note {
    /// Where it was.
    from: PathBuf,
    /// Of a folder, this is everything in it.
    size: u64,
    /// As a `FILETIME`.
    deleted: i64,
}

impl Note {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let number = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
        // Since Windows 10, the path has the length it needs, which is noted in front of it.
        let start = match number(0)? {
            1 => 24,
            2 => 28,
            _ => return None,
        };
        let (letters, _) = bytes.get(start..)?.as_chunks::<2>();
        let path: Vec<u16> = letters
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .take_while(|&letter| letter != 0)
            .collect();
        let from = PathBuf::from(OsString::from_wide(&path));
        from.file_name()?;
        Some(Self {
            from,
            size: number(8)?,
            deleted: number(16)? as i64,
        })
    }
}

/// Reads the recycle bin again and again. A note never changes, so it is read only once.
pub struct Bin {
    folders: Vec<PathBuf>,
    notes: HashMap<PathBuf, Note>,
    buffer: Buffer,
}

/// With this many new notes, reading them is shared.
const MANY: usize = 200;
const THREADS: usize = 8;

impl Bin {
    pub fn new() -> Self {
        Self::of(places::disks().iter().filter_map(|root| folder(root)))
    }

    pub fn of(folders: impl Iterator<Item = PathBuf>) -> Self {
        Self {
            folders: folders.collect(),
            notes: HashMap::new(),
            buffer: buffer(),
        }
    }

    /// Where the deleted files are. Drives on which nothing was ever deleted have no such folder.
    pub fn folders(&self) -> &[PathBuf] {
        &self.folders
    }

    /// Everything there is, also what nobody can restore because its note is missing, and notes
    /// that nothing belongs to any more.
    pub fn places(&mut self) -> Vec<PathBuf> {
        let mut places = Vec::new();
        for folder in &self.folders {
            let (mut files, mut notes) = (HashSet::new(), Vec::new());
            let each = |raw: &Raw| match raw.name {
                [36, 82, id @ ..] => {
                    files.insert(id.to_vec());
                    places.push(folder.join(OsString::from_wide(raw.name)));
                }
                [36, 73, id @ ..] => notes.push((id.to_vec(), raw.modified)),
                _ => {}
            };
            // What cannot be read cannot be deleted either.
            let _ = open(folder).and_then(|handle| read(&handle, false, &mut self.buffer, each));
            // Windows writes the note first, so a new one may still get its file.
            let old = filetime(SystemTime::now() - Duration::from_secs(60));
            for (id, written) in notes {
                if written < old && !files.contains(&id) {
                    let name = [&[36, 73], id.as_slice()].concat();
                    places.push(folder.join(OsString::from_wide(&name)));
                }
            }
        }
        places
    }

    /// Everything that can be restored. Each entry has the name it had, and its path is the one of
    /// the deleted file.
    pub fn read(&mut self) -> io::Result<Listing> {
        let mut found = Vec::new();
        let mut error = None;
        for folder in &self.folders {
            let each = |raw: &Raw| {
                // "$R", and not the "$I" that belongs to it.
                if let [36, 82, ..] = raw.name {
                    let name = OsString::from_wide(raw.name);
                    found.push((folder.join(name), raw.attributes));
                }
            };
            match open(folder).and_then(|handle| read(&handle, false, &mut self.buffer, each)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => error = Some(e),
                _ => {}
            }
        }
        // One drive that cannot be read does not hide the others.
        if let (Some(error), true) = (error, found.is_empty()) {
            return Err(error);
        }

        let mut before = std::mem::take(&mut self.notes);
        let mut new = Vec::new();
        for (place, _) in &found {
            match before.remove(place) {
                Some(note) => drop(self.notes.insert(place.clone(), note)),
                None => new.push(place),
            }
        }
        self.notes.extend(notes(&new));

        let mut listing = Listing::default();
        for (place, attributes) in &found {
            // Without a note, nobody knows what it was. Windows does not show it either.
            if let Some(Note {
                from,
                size,
                deleted,
            }) = self.notes.get(place)
                && let (Some(folder), Some(name)) = (from.parent(), from.file_name())
            {
                let name: Vec<u16> = name.encode_wide().collect();
                let raw = Raw::new(&name, *attributes, *size, *deleted);
                listing.push_placed(place, folder, &raw);
            }
        }
        Ok(listing)
    }
}

fn notes(places: &[&PathBuf]) -> Vec<(PathBuf, Note)> {
    let read = |places: &[&PathBuf]| -> Vec<(PathBuf, Note)> {
        let note = |place: &&PathBuf| Note::parse(&fs::read(note_of(place)?).ok()?);
        let known = places
            .iter()
            .filter_map(|place| Some((place.to_path_buf(), note(place)?)));
        known.collect()
    };
    if places.len() < MANY {
        return read(places);
    }
    thread::scope(|scope| {
        let parts = places.chunks(places.len().div_ceil(THREADS));
        let threads: Vec<_> = parts.map(|part| scope.spawn(move || read(part))).collect();
        let notes = threads.into_iter().map(|thread| thread.join().unwrap());
        notes.flatten().collect()
    })
}

/// The note that belongs to a deleted file, if it is one.
pub fn note_of(place: &Path) -> Option<PathBuf> {
    let name = place.file_name()?.to_str()?;
    Some(place.with_file_name(format!("$I{}", name.strip_prefix("$R")?)))
}

/// Something may have left the recycle bin. Its note goes as well, or it would stay forever.
pub fn left(places: impl Iterator<Item = PathBuf>) {
    let mut any = false;
    for place in places {
        // Not finding it is the only answer that says it is gone.
        let gone = fs::symlink_metadata(&place)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
        if let Some(note) = note_of(&place).filter(|_| gone) {
            let _ = fs::remove_file(note);
            any = true;
        }
    }
    if any {
        changed();
    }
}

/// The one on the desktop looks different when it is empty.
pub fn changed() {
    unsafe { SHUpdateRecycleBinIcon() };
}

fn filetime(time: SystemTime) -> i64 {
    let since = time.duration_since(SystemTime::UNIX_EPOCH);
    // From 1601 to 1970, in steps of 100 ns.
    116_444_736_000_000_000 + (since.unwrap_or_default().as_nanos() / 100) as i64
}

fn folder(root: &Path) -> Option<PathBuf> {
    static USER: OnceLock<Option<String>> = OnceLock::new();
    let user = USER.get_or_init(|| unsafe { user() }).as_ref()?;
    Some(root.join("$Recycle.Bin").join(user))
}

/// The number Windows knows the user by, such as "S-1-5-21-…-1001".
unsafe fn user() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let token = Owned::new(token);
        // Aligned for the pointer in it, and large enough for the longest there is.
        let mut room = [0u64; 32];
        let (bytes, mut length) = (size_of_val(&room) as u32, 0);
        let start = Some(room.as_mut_ptr().cast());
        GetTokenInformation(*token, TokenUser, start, bytes, &mut length).ok()?;
        let sid = (*room.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut text).ok()?;
        let user = text.to_string().ok();
        LocalFree(Some(HLOCAL(text.0.cast())));
        user
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A deleted file and its note, the way Windows writes them.
    pub fn put(folder: &Path, id: &str, from: &str, size: u64, deleted: i64, version: u64) {
        let mut path: Vec<u16> = Path::new(from).as_os_str().encode_wide().collect();
        path.push(0);
        let mut note = Vec::new();
        note.extend(version.to_le_bytes());
        note.extend(size.to_le_bytes());
        note.extend(deleted.to_le_bytes());
        if version == 2 {
            note.extend((path.len() as u32).to_le_bytes());
        } else {
            path.resize(260, 0);
        }
        note.extend(path.iter().flat_map(|letter| letter.to_le_bytes()));
        fs::write(folder.join(format!("$I{id}")), note).unwrap();
        fs::write(folder.join(format!("$R{id}")), "x").unwrap();
    }

    fn bin(name: &str) -> (PathBuf, Bin) {
        let folder = std::env::temp_dir().join(format!("ariadne-bin-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let bin = Bin::of([folder.clone(), folder.join("missing")].into_iter());
        (folder, bin)
    }

    #[test]
    fn deleted_files_have_the_names_they_had() {
        let (folder, mut bin) = bin("names");
        put(&folder, "AAAAAA.txt", r"C:\one\ä b.txt", 5, 10, 1);
        put(&folder, "BBBBBB.txt", r"D:\two\c.txt", 6, 20, 2);
        fs::create_dir(folder.join("$RCCCCCC")).unwrap();
        fs::write(folder.join("$RDDDDDD"), "no note").unwrap();
        fs::write(folder.join("$REEEEEE"), "").unwrap();
        fs::write(folder.join("$IEEEEEE"), "damaged").unwrap();
        fs::write(folder.join("$IFFFFFF"), "nothing belongs to it").unwrap();
        fs::write(folder.join("desktop.ini"), "").unwrap();
        for _ in 0..2 {
            let listing = bin.read().unwrap();
            let mut all: Vec<_> = (0..listing.entries.len())
                .map(|i| {
                    let entry = &listing.entries[i];
                    (
                        listing.origin(i),
                        entry.size,
                        entry.modified,
                        listing.path(i),
                    )
                })
                .collect();
            all.sort();
            let expected = [
                (r"C:\one\ä b.txt".into(), 5, 10, folder.join("$RAAAAAA.txt")),
                (r"D:\two\c.txt".into(), 6, 20, folder.join("$RBBBBBB.txt")),
            ];
            assert_eq!(all, expected);
            let index = listing.find(&folder.join("$RBBBBBB.txt")).unwrap();
            assert_eq!(listing.origin(index), Path::new(r"D:\two\c.txt"));
        }
        // The note only goes when what it belongs to is gone.
        let (a, b) = (folder.join("$RAAAAAA.txt"), folder.join("$RBBBBBB.txt"));
        fs::remove_file(&a).unwrap();
        left([a, b, folder.join("desktop.ini")].into_iter());
        assert!(!folder.join("$IAAAAAA.txt").exists());
        assert!(folder.join("$IBBBBBB.txt").exists() && folder.join("desktop.ini").exists());
        assert_eq!(bin.read().unwrap().entries.len(), 1);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn emptying_takes_everything_but_what_arrives_just_now() {
        let (folder, mut bin) = bin("places");
        put(&folder, "AAAAAA.txt", r"C:\one\a.txt", 5, 10, 2);
        fs::write(folder.join("$RBBBBBB"), "no note").unwrap();
        fs::write(folder.join("$ICCCCCC"), "its file was gone long ago").unwrap();
        fs::write(folder.join("$IDDDDDD"), "its file is not there yet").unwrap();
        fs::write(folder.join("desktop.ini"), "").unwrap();
        let old = fs::File::options()
            .write(true)
            .open(folder.join("$ICCCCCC"));
        let time = SystemTime::now() - Duration::from_secs(100);
        old.unwrap().set_modified(time).unwrap();
        let mut places = bin.places();
        places.sort();
        let expected = ["$ICCCCCC", "$RAAAAAA.txt", "$RBBBBBB"].map(|name| folder.join(name));
        assert_eq!(places, expected);
        // What is being deleted is not shown any more, but everything else is.
        put(&folder, "EEEEEE.txt", r"C:\one\e.txt", 5, 10, 2);
        let mut listing = bin.read().unwrap();
        listing.leave_out(&places.into_iter().collect());
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.origin(0), Path::new(r"C:\one\e.txt"));
        assert_eq!(listing.path(0), folder.join("$REEEEEE.txt"));
        assert_eq!(listing.find(&folder.join("$RAAAAAA.txt")), None);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn many_deleted_files_are_all_there() {
        let (folder, mut bin) = bin("many");
        for i in 0..1000 {
            put(&folder, &format!("{i:06}"), &format!(r"C:\x\{i}"), i, 1, 2);
        }
        let listing = bin.read().unwrap();
        assert_eq!(listing.entries.len(), 1000);
        let mut sizes: Vec<u64> = listing.entries.iter().map(|entry| entry.size).collect();
        sizes.sort();
        assert!(sizes.into_iter().eq(0..1000));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn there_is_a_recycle_bin_on_the_drive_of_windows() {
        let bin = Bin::new();
        let user = bin.folders()[0].file_name().unwrap().to_string_lossy();
        assert!(user.starts_with("S-1-"), "{user}");
        assert!(bin.folders()[0].starts_with(r"C:\$Recycle.Bin"));
    }
}
