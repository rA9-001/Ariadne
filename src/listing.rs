//! What is in a folder, read as fast as Windows hands it out.
//!
//! One call returns as many entries as fit into the buffer, each with size, times and attributes.
//! Nothing is opened or asked for a second time. All names share one allocation, so a folder with
//! a hundred thousand files costs a hundred thousand small records and not as many strings.

use std::{
    ffi::OsString,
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
    tag: u32,
}

impl Raw<'_> {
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

/// Calls `each` for everything in a folder, in the order of the file system.
pub fn read(path: &Path, buffer: &mut Buffer, mut each: impl FnMut(&Raw)) -> io::Result<()> {
    let handle = unsafe {
        Owned::new(CreateFileW(
            &verbatim(path),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )?)
    };
    loop {
        let bytes = size_of_val(buffer.as_slice()) as u32;
        let start = buffer.as_mut_ptr().cast();
        let more =
            unsafe { GetFileInformationByHandleEx(*handle, FileFullDirectoryInfo, start, bytes) };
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
                std::slice::from_raw_parts(
                    (&raw const info.FileName).cast::<u16>(),
                    info.FileNameLength as usize / 2,
                )
            };
            if !matches!(name, [46] | [46, 46]) {
                each(&Raw {
                    name,
                    attributes: info.FileAttributes,
                    size: info.EndOfFile as u64,
                    modified: info.LastWriteTime,
                    tag: info.EaSize,
                });
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            at = unsafe { at.add(info.NextEntryOffset as usize) };
        }
    }
}

#[derive(Clone, Default)]
pub struct Listing {
    folders: Vec<PathBuf>,
    names: Vec<u16>,
    pub entries: Vec<Entry>,
}

impl Listing {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folders: vec![folder],
            ..Self::default()
        }
    }

    pub fn read(folder: &Path) -> io::Result<Self> {
        let mut listing = Self::new(folder.to_path_buf());
        read(folder, &mut buffer(), |raw| listing.push(raw))?;
        // Room for twice as many was made on the way.
        listing.names.shrink_to_fit();
        Ok(listing)
    }

    /// Everything pushed from here on is in this folder.
    pub fn enter(&mut self, folder: &Path) {
        if self.folders.last().is_none_or(|last| last != folder) {
            self.folders.push(folder.to_path_buf());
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
        self.push(&Raw {
            name: &name,
            attributes,
            size: 0,
            modified: 0,
            tag: 0,
        });
    }

    /// Adds the entries of another listing behind the ones already here.
    pub fn append(&mut self, other: Listing) {
        let (folders, names) = (self.folders.len() as u32, self.names.len() as u32);
        self.folders.extend(other.folders);
        self.names.extend(other.names);
        self.entries
            .extend(other.entries.into_iter().map(|entry| Entry {
                name: entry.name + names,
                folder: entry.folder + folders,
                ..entry
            }));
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

    /// Everything that `Entry::folder` counts.
    pub fn folders(&self) -> &[PathBuf] {
        &self.folders
    }

    pub fn folder(&self, entry: &Entry) -> &Path {
        &self.folders[entry.folder as usize]
    }

    pub fn path(&self, index: usize) -> PathBuf {
        let entry = &self.entries[index];
        self.folder(entry)
            .join(OsString::from_wide(self.name(entry)))
    }

    pub fn find(&self, path: &Path) -> Option<usize> {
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
        let listing = Listing::read(&folder).unwrap();
        assert_eq!(listing.entries.len(), 2002);
        for (index, entry) in listing.entries.iter().enumerate() {
            let real = fs::metadata(listing.path(index)).unwrap();
            assert_eq!(entry.is_folder(), real.is_dir());
            assert!(real.is_dir() || entry.size == real.len());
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
        assert!(Listing::read(&folder).is_err());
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
