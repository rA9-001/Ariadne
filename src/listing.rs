//! What is in a folder, read as fast as Windows hands it out.
//!
//! One call returns as many entries as fit into the buffer, each with size, times and attributes.
//! Nothing is opened or asked for a second time. All names share one allocation, so a folder with
//! a hundred thousand files costs a hundred thousand small records and not as many strings.

use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::SystemServices::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK},
    },
    core::{HSTRING, Owned},
};

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    name: u32,
    length: u16,
    /// Where the extension begins within the name, or its length if there is none.
    extension: u16,
    /// Index into the folders of the listing. Always 0 except for search results.
    folder: u32,
    pub attributes: u32,
    pub size: u64,
    /// As a `FILETIME`.
    pub modified: i64,
}

impl Entry {
    pub fn is_folder(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    }

    /// Being part of the system is not enough: folders with an icon of their own are, too.
    pub fn is_hidden(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_HIDDEN.0 != 0
    }

    /// Which of the listing's folders it is in.
    pub fn folder(&self) -> usize {
        self.folder as usize
    }

    /// Whether it is only in the cloud, so that reading it would download it.
    pub fn is_away(&self) -> bool {
        let away = FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        self.attributes & away.0 != 0
    }

    /// Folders with an icon of their own carry one of these; everything else in them is ignored.
    pub fn is_customised(&self) -> bool {
        self.attributes & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0
    }
}

/// An entry as Windows returns it.
pub struct Raw<'a> {
    pub name: &'a [u16],
    pub attributes: u32,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
    /// The number of the file on its drive. Only there if it was asked for.
    pub id: u64,
    tag: u32,
}

impl<'a> Raw<'a> {
    pub fn new(name: &'a [u16], attributes: u32, size: u64, modified: i64) -> Self {
        Self {
            name,
            attributes,
            size,
            modified,
            created: 0,
            id: 0,
            tag: 0,
        }
    }

    /// The folder itself, or the one it is in.
    pub fn is_dots(&self) -> bool {
        matches!(self.name, [46] | [46, 46])
    }

    pub fn is_folder(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    }

    /// Junctions and links lead somewhere else, possibly back up. Following them would count files
    /// twice or never end. A folder in OneDrive is a reparse point as well, but not a link.
    pub fn is_link(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            && matches!(
                self.tag,
                IO_REPARSE_TAG_MOUNT_POINT | IO_REPARSE_TAG_SYMLINK
            )
    }
}

/// A path without the limit of 260 characters, taken literally by Windows.
pub fn verbatim(path: &Path) -> HSTRING {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let prefix = match wide.as_slice() {
        [92, 92, 63 | 46, ..] => "",
        [92, 92, ..] => r"\\?\UNC",
        [_, 58, 92, ..] => r"\\?\",
        _ => "",
    };
    let rest = if prefix.ends_with('C') {
        &wide[1..]
    } else {
        &wide[..]
    };
    HSTRING::from_wide(
        &prefix
            .encode_utf16()
            .chain(rest.iter().copied())
            .collect::<Vec<_>>(),
    )
}

/// The path with its real names instead of old short ones like "PROGRA~1", which some programs
/// still hand over. There must not be two paths for one folder.
pub fn long(path: PathBuf) -> PathBuf {
    if !path.as_os_str().encode_wide().any(|letter| letter == 126) {
        return path;
    }
    let mut room = vec![0; 32_768];
    match unsafe { GetLongPathNameW(&HSTRING::from(path.as_path()), Some(&mut room)) } as usize {
        // There is no such file.
        0 => path,
        length => OsString::from_wide(&room[..length.min(room.len())]).into(),
    }
}

/// Aligned for the records Windows puts into it.
pub type Buffer = Vec<u64>;

pub fn buffer() -> Buffer {
    vec![0; 64 * 1024 / 8]
}

pub fn open(path: &Path) -> io::Result<Owned<HANDLE>> {
    unsafe {
        Ok(Owned::new(CreateFileW(
            &verbatim(path),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )?))
    }
}

/// Calls `each` for everything in a folder, in the order of the file system. That includes "." and
/// "..". Not every drive has `ids`.
pub fn read(
    folder: &Owned<HANDLE>,
    ids: bool,
    buffer: &mut Buffer,
    mut each: impl FnMut(&Raw),
) -> io::Result<()> {
    // Both kinds of records begin with the same fields.
    let (class, name_at) = if ids {
        let name_at = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
        (FileIdBothDirectoryInfo, name_at)
    } else {
        let name_at = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
        (FileFullDirectoryInfo, name_at)
    };
    loop {
        let bytes = size_of_val(buffer.as_slice()) as u32;
        let start = buffer.as_mut_ptr().cast();
        let more = unsafe { GetFileInformationByHandleEx(**folder, class, start, bytes) };
        match more {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(()),
            // An empty drive has not even the entries "." and "..".
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        let mut at = buffer.as_ptr().cast::<u8>();
        loop {
            // The records are aligned to 8 bytes and lie within the buffer.
            let info = unsafe { &*at.cast::<FILE_FULL_DIR_INFO>() };
            let name = unsafe {
                let length = info.FileNameLength as usize / 2;
                std::slice::from_raw_parts(at.add(name_at).cast::<u16>(), length)
            };
            let id = if ids {
                unsafe { (*at.cast::<FILE_ID_BOTH_DIR_INFO>()).FileId as u64 }
            } else {
                0
            };
            each(&Raw {
                name,
                attributes: info.FileAttributes,
                size: info.EndOfFile as u64,
                modified: info.LastWriteTime,
                created: info.CreationTime,
                id,
                tag: info.EaSize,
            });
            if info.NextEntryOffset == 0 {
                break;
            }
            at = unsafe { at.add(info.NextEntryOffset as usize) };
        }
    }
}

/// Many paths in one piece of memory. A search can find something in tens of thousands of folders.
#[derive(Clone, Default)]
pub struct Paths {
    bytes: Vec<u8>,
    ends: Vec<u32>,
}

impl Paths {
    fn push(&mut self, path: &Path) {
        let bytes = path.as_os_str().as_encoded_bytes();
        self.bytes.extend_from_slice(bytes);
        self.ends.push(self.bytes.len() as u32);
    }

    fn append(&mut self, other: Self) {
        let before = self.bytes.len() as u32;
        self.bytes.extend(other.bytes);
        self.ends.extend(other.ends.iter().map(|end| end + before));
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    fn iter(&self) -> impl Iterator<Item = &Path> {
        (0..self.len()).map(|i| self.get(i))
    }

    pub fn get(&self, index: usize) -> &Path {
        let start = index.checked_sub(1).map_or(0, |before| self.ends[before]);
        let bytes = &self.bytes[start as usize..self.ends[index] as usize];
        // These are exactly the bytes of a path that was added.
        Path::new(unsafe { OsStr::from_encoded_bytes_unchecked(bytes) })
    }
}

#[derive(Clone, Default)]
pub struct Listing {
    folders: Paths,
    /// Where each folder's only entry really is, if that is not what its name says: a file in the
    /// recycle bin, or a drive with a name of its own. Empty in every other listing.
    places: Paths,
    names: Vec<u16>,
    pub entries: Vec<Entry>,
    /// When each entry was created, if anybody wants to know.
    created: Vec<i64>,
}

impl Listing {
    pub fn new(folder: PathBuf) -> Self {
        let mut listing = Self::default();
        listing.folders.push(&folder);
        listing
    }

    /// `created` says whether it matters when the files were created.
    pub fn read(folder: &Path, created: bool) -> io::Result<Self> {
        let mut listing = Self::new(folder.to_path_buf());
        read(&open(folder)?, false, &mut buffer(), |raw| {
            if !raw.is_dots() {
                listing.push(raw);
                if created {
                    listing.created.push(raw.created);
                }
            }
        })?;
        // Room for twice as many was made on the way.
        listing.names.shrink_to_fit();
        listing.created.shrink_to_fit();
        Ok(listing)
    }

    /// Everything pushed from here on is in this folder.
    pub fn enter(&mut self, folder: &Path) {
        let last = self.folders.len().checked_sub(1);
        if last.is_none_or(|last| self.folders.get(last).as_os_str() != folder.as_os_str()) {
            self.folders.push(folder);
        }
    }

    pub fn push(&mut self, raw: &Raw) {
        let length = raw.name.len();
        let dot = if raw.is_folder() {
            None
        } else {
            raw.name.iter().rposition(|&c| c == 46)
        };
        self.entries.push(Entry {
            name: self.names.len() as u32,
            length: length as u16,
            extension: dot.unwrap_or(length) as u16,
            folder: self.folders.len() as u32 - 1,
            attributes: raw.attributes,
            size: raw.size,
            modified: raw.modified,
        });
        self.names.extend_from_slice(raw.name);
    }

    /// Adds something that is called after `from`, but is at `place`. Either all entries of a
    /// listing are added like this, or none.
    pub fn push_placed(&mut self, place: &Path, from: &Path, raw: &Raw) {
        self.folders.push(from);
        self.places.push(place);
        self.push(raw);
    }

    #[cfg(test)]
    pub fn push_folder(&mut self, name: &Path) {
        self.push_test(&name.to_string_lossy(), FILE_ATTRIBUTE_DIRECTORY.0);
    }

    #[cfg(test)]
    pub fn push_file(&mut self, name: &str) {
        self.push_test(name, FILE_ATTRIBUTE_NORMAL.0);
    }

    #[cfg(test)]
    fn push_test(&mut self, name: &str, attributes: u32) {
        let name: Vec<u16> = name.encode_utf16().collect();
        self.push(&Raw::new(&name, attributes, 0, 0));
    }

    /// Adds the entries of another listing behind the ones already here.
    pub fn append(&mut self, other: Listing) {
        let (folders, names) = (self.folders.len() as u32, self.names.len() as u32);
        self.folders.append(other.folders);
        self.names.extend(other.names);
        self.entries
            .extend(other.entries.into_iter().map(|entry| Entry {
                name: entry.name + names,
                folder: entry.folder + folders,
                ..entry
            }));
    }

    /// All names, one after the other.
    pub fn text(&self) -> &[u16] {
        &self.names
    }

    /// Where a name begins in the text.
    pub fn start(&self, entry: &Entry) -> usize {
        entry.name as usize
    }

    /// Puts the entries in another order, and their names as well. That way, going through the
    /// list means going through memory from the front to the back.
    pub fn arrange(&mut self, order: impl ExactSizeIterator<Item = u32>) {
        let mut names = Vec::with_capacity(self.names.len());
        let mut entries = Vec::with_capacity(order.len());
        let mut created = Vec::with_capacity(self.created.len());
        for index in order {
            created.extend(self.created.get(index as usize));
            let entry = self.entries[index as usize];
            let name = names.len() as u32;
            names.extend_from_slice(self.name(&entry));
            entries.push(Entry { name, ..entry });
        }
        (self.names, self.entries, self.created) = (names, entries, created);
    }

    /// Nobody wants to know when the entries were created.
    pub fn forget_created(&mut self) {
        self.created = Vec::new();
    }

    /// When an entry was created, or 0 if nobody asked.
    pub fn created(&self, index: usize) -> i64 {
        self.created.get(index).copied().unwrap_or(0)
    }

    /// Takes over how large the folders were the last time, as long as nobody knows better.
    pub fn remember_sizes(&mut self, before: &Listing) {
        let folders = before.entries.iter().filter(|entry| entry.is_folder());
        let sizes: HashMap<&[u16], u64> = folders
            .map(|entry| (before.name(entry), entry.size))
            .collect();
        self.set_sizes(|name, _| sizes.get(name).copied().unwrap_or(0));
    }

    /// Says how large each folder is, given its name and what was known before.
    pub fn set_sizes(&mut self, size: impl Fn(&[u16], u64) -> u64) {
        let names = &self.names;
        for entry in self.entries.iter_mut().filter(|entry| entry.is_folder()) {
            let name = &names[entry.name as usize..][..entry.length as usize];
            entry.size = size(name, entry.size);
        }
    }

    /// Which entry the letter at `place` of the text belongs to. That is not one before `first`.
    pub fn entry_at(&self, place: usize, first: u32) -> u32 {
        let entries = &self.entries[first as usize..];
        // Most of the time it is not far away.
        let mut far = 1;
        while entries
            .get(far)
            .is_some_and(|entry| self.start(entry) <= place)
        {
            far *= 2;
        }
        let near = &entries[far / 2..far.min(entries.len())];
        let before = near.partition_point(|entry| self.start(entry) <= place);
        first + (far / 2 + before) as u32 - 1
    }

    pub fn name(&self, entry: &Entry) -> &[u16] {
        &self.names[entry.name as usize..][..entry.length as usize]
    }

    /// Without the dot, as it is written in the name.
    pub fn extension(&self, entry: &Entry) -> &[u16] {
        self.name(entry)
            .get(entry.extension as usize + 1..)
            .unwrap_or_default()
    }

    /// Length of the name in front of the extension: what renaming selects.
    pub fn stem(&self, entry: &Entry) -> usize {
        // A name like ".gitignore" is all extension.
        if entry.extension == 0 {
            entry.length as usize
        } else {
            entry.extension as usize
        }
    }

    /// Takes out what is at these places in the recycle bin.
    pub fn leave_out(&mut self, places: &HashSet<PathBuf>) {
        if !places.is_empty() && self.places.len() > 0 {
            let all = &self.places;
            self.entries
                .retain(|entry| !places.contains(all.get(entry.folder())));
        }
    }

    /// Everything that `Entry::folder` counts.
    pub fn folders(&self) -> &Paths {
        &self.folders
    }

    pub fn folder(&self, entry: &Entry) -> &Path {
        self.folders.get(entry.folder as usize)
    }

    /// Where an entry is.
    pub fn path(&self, index: usize) -> PathBuf {
        if self.places.len() == 0 {
            self.origin(index)
        } else {
            self.places.get(self.entries[index].folder()).into()
        }
    }

    /// Where an entry is according to its name. A file in the recycle bin was there.
    pub fn origin(&self, index: usize) -> PathBuf {
        let entry = &self.entries[index];
        self.folder(entry)
            .join(OsString::from_wide(self.name(entry)))
    }

    pub fn find(&self, path: &Path) -> Option<usize> {
        if let Some(place) = self.places.iter().position(|place| place == path) {
            return self
                .entries
                .iter()
                .position(|entry| entry.folder() == place);
        }
        let (folder, name) = (path.parent()?, path.file_name()?);
        let name: Vec<u16> = name.encode_wide().collect();
        self.entries
            .iter()
            .position(|entry| self.name(entry) == name && self.folder(entry) == folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_listing_has_what_the_standard_library_sees() {
        let folder = std::env::temp_dir().join("ariadne-listing");
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("sub.d")).unwrap();
        // Enough to fill the buffer several times.
        for i in 0..2000 {
            fs::write(
                folder.join(format!("file number {i}.tar.gz")),
                vec![0; i % 7],
            )
            .unwrap();
        }
        fs::write(folder.join(".gitignore"), "x").unwrap();
        let mut listing = Listing::read(&folder, true).unwrap();
        crate::sort::by_name(&mut listing);
        assert_eq!(listing.entries.len(), 2002);
        assert_eq!(Listing::read(&folder, false).unwrap().created(0), 0);
        for (index, entry) in listing.entries.iter().enumerate() {
            let real = fs::metadata(listing.path(index)).unwrap();
            assert_eq!(entry.is_folder(), real.is_dir());
            assert!(real.is_dir() || entry.size == real.len());
            use std::os::windows::fs::MetadataExt;
            assert_eq!(listing.created(index) as u64, real.creation_time());
            assert_eq!(listing.find(&listing.path(index)), Some(index));
        }
        let index = listing.find(&folder.join("file number 3.tar.gz")).unwrap();
        let entry = &listing.entries[index];
        assert_eq!(String::from_utf16_lossy(listing.extension(entry)), "gz");
        assert_eq!(listing.stem(entry), "file number 3.tar".len());
        let folder_entry = &listing.entries[listing.find(&folder.join("sub.d")).unwrap()];
        assert!(listing.extension(folder_entry).is_empty());
        let dotted = &listing.entries[listing.find(&folder.join(".gitignore")).unwrap()];
        assert_eq!(listing.stem(dotted), ".gitignore".len());
        fs::remove_dir_all(&folder).unwrap();
        assert!(Listing::read(&folder, false).is_err());
    }

    #[test]
    fn short_names_are_replaced_by_the_real_ones() {
        let real = PathBuf::from(r"C:\Program Files");
        // Windows can be told not to make short names.
        if Path::new(r"C:\PROGRA~1").exists() {
            assert_eq!(long(r"C:\PROGRA~1".into()), real);
        }
        assert_eq!(long(real.clone()), real);
        let missing = PathBuf::from(r"C:\no such~1\file");
        assert_eq!(long(missing.clone()), missing);
    }

    #[test]
    fn long_paths_and_shares_are_taken_literally() {
        assert_eq!(verbatim(Path::new(r"C:\a")).to_string(), r"\\?\C:\a");
        assert_eq!(
            verbatim(Path::new(r"\\nas\films\a")).to_string(),
            r"\\?\UNC\nas\films\a"
        );
        assert_eq!(verbatim(Path::new(r"\\?\C:\a")).to_string(), r"\\?\C:\a");
    }
}
