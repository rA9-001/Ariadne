//! What was in the folders that were searched before.
//!
//! Opening sixty thousand folders takes Windows a second, no matter how it is asked. So a search
//! leaves behind what it saw, one file per drive. NTFS keeps a journal that names the folder of
//! every change, and everybody may read that. The next search asks it which folders changed since
//! then, and reads only those again. Nothing has to run in between.
//!
//! The file is a cache. If it is missing, damaged or too old, the search reads the folders.
//!
//! It begins with a `Header`. Then there is a block for each folder: an `Item` for each entry, the
//! folders to go on with in front, and behind them the names. The table at the end has a `Folder`
//! for each block. All folders within the same one are next to each other in it, in the order of
//! their items.

use crate::listing::{self, Raw};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Seek, Write},
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::{IO::DeviceIoControl, Ioctl::*, Memory::*},
    },
    core::Owned,
};

/// Another number for every change of the format.
const MAGIC: u64 = u64::from_le_bytes(*b"Ariadne1");
/// Not in the metadata of Windows. It leaves out the names, which nobody needs here, and in
/// return works without the rights of an administrator.
const FSCTL_READ_UNPRIVILEGED_USN_JOURNAL: u32 = 0x000903AB;
/// The folder could not be read completely, so it counts as changed.
const AGAIN: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    magic: u64,
    journal: u64,
    /// Everything up to here in the journal is in the file.
    usn: i64,
    table: u64,
    folders: u64,
    tops: u64,
    /// How many folders have to be read again.
    again: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Folder {
    pub id: u64,
    /// The folder's own word on this. What the one above says is often late.
    pub modified: i64,
    block: u64,
    pub parent: u32,
    /// The first folder in it, and how many there are.
    pub first: u32,
    pub children: u32,
    items: u32,
    names: u32,
    state: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Item {
    pub size: u64,
    pub modified: i64,
    pub attributes: u32,
    /// Where its name begins.
    pub name: u32,
}

/// Types that consist of nothing but numbers.
///
/// # Safety
///
/// There must be no gaps between them, and every number has to be allowed.
unsafe trait Plain: Copy {}
unsafe impl Plain for Header {}
unsafe impl Plain for Folder {}
unsafe impl Plain for Item {}
unsafe impl Plain for u32 {}

fn bytes<T: Plain>(of: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(of.as_ptr().cast(), size_of_val(of)) }
}

/// Damaged files must not do more than give wrong names, so everything is checked here.
fn view<T: Plain>(bytes: &[u8], at: u64, count: u64) -> Option<&[T]> {
    let length = (count as usize).checked_mul(size_of::<T>())?;
    let part = bytes.get(at as usize..)?.get(..length)?;
    let start = part.as_ptr().cast::<T>();
    start
        .is_aligned()
        .then(|| unsafe { std::slice::from_raw_parts(start, count as usize) })
}

/// Names take one byte per letter wherever that is enough, and end with a zero.
fn encode(name: &[u16], out: &mut Vec<u8>) {
    for &c in name {
        match c {
            0..0x80 => out.push(c as u8),
            0x80..0x800 => out.extend([0xC0 | (c >> 6) as u8, 0x80 | (c & 63) as u8]),
            _ => out.extend([
                0xE0 | (c >> 12) as u8,
                0x80 | (c >> 6 & 63) as u8,
                0x80 | (c & 63) as u8,
            ]),
        }
    }
    out.push(0);
}

fn decode(bytes: &[u8], out: &mut Vec<u16>) {
    out.clear();
    let mut bytes = bytes.iter().map(|&byte| byte as u16);
    while let Some(first) = bytes.next().filter(|&byte| byte != 0) {
        let mut more = || bytes.next().unwrap_or(0) & 63;
        out.push(match first {
            0..0x80 => first,
            0x80..0xE0 => (first & 31) << 6 | more(),
            _ => (first & 15) << 12 | more() << 6 | more(),
        });
    }
}

// ---------- The drive ----------

/// An NTFS drive, by way of one of its folders.
pub struct Volume {
    folder: Owned<HANDLE>,
    /// The number of that folder.
    pub id: u64,
    serial: u32,
    journal: USN_JOURNAL_DATA_V0,
}

// Windows allows using a handle from several threads.
unsafe impl Sync for Volume {}

impl Volume {
    /// `None` where there is no journal: on network drives and most USB sticks.
    pub fn of(path: &Path) -> Option<Self> {
        let folder = listing::open(path).ok()?;
        let mut about = BY_HANDLE_FILE_INFORMATION::default();
        let mut system = [0; 16];
        let mut journal = USN_JOURNAL_DATA_V0::default();
        unsafe {
            GetFileInformationByHandle(*folder, &mut about).ok()?;
            GetVolumeInformationByHandleW(*folder, None, None, None, None, Some(&mut system))
                .ok()?;
            // Others have a journal of another kind.
            if !system.starts_with(&[78, 84, 70, 83, 0]) {
                return None;
            }
            DeviceIoControl(
                *folder,
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some((&raw mut journal).cast()),
                size_of_val(&journal) as u32,
                Some(&mut 0),
                None,
            )
            .ok()?;
        }
        Some(Self {
            folder,
            id: (about.nFileIndexHigh as u64) << 32 | about.nFileIndexLow as u64,
            serial: about.dwVolumeSerialNumber,
            journal,
        })
    }

    pub fn open(&self, id: u64) -> io::Result<Owned<HANDLE>> {
        let what = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id as i64 },
        };
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let (access, flags) = (FILE_LIST_DIRECTORY.0, FILE_FLAG_BACKUP_SEMANTICS);
        unsafe {
            let folder = OpenFileById(*self.folder, &what, access, share, None, flags)?;
            Ok(Owned::new(folder))
        }
    }

    /// When something in a folder was last created, renamed or deleted.
    pub fn modified(&self, id: u64) -> Option<i64> {
        let folder = self.open(id).ok()?;
        let mut about = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(*folder, &mut about) }.ok()?;
        let time = about.ftLastWriteTime;
        Some((time.dwHighDateTime as i64) << 32 | time.dwLowDateTime as i64)
    }

    /// The numbers of all folders with a change since `usn`, in order. `None` if the journal does
    /// not go back that far.
    fn changes(&self, usn: i64) -> Option<Vec<u64>> {
        if usn < self.journal.FirstUsn || usn > self.journal.NextUsn {
            return None;
        }
        let mut from = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: usn,
            ReasonMask: u32::MAX,
            UsnJournalID: self.journal.UsnJournalID,
            ..Default::default()
        };
        let mut buffer = vec![0u64; 256 * 1024 / 8];
        let mut changed = Vec::new();
        loop {
            let mut length = 0;
            unsafe {
                DeviceIoControl(
                    *self.folder,
                    FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                    Some((&raw const from).cast()),
                    size_of_val(&from) as u32,
                    Some(buffer.as_mut_ptr().cast()),
                    size_of_val(buffer.as_slice()) as u32,
                    Some(&mut length),
                    None,
                )
            }
            .ok()?;
            let start = buffer.as_ptr().cast::<u8>();
            // Where to go on comes first, and then the records.
            let (mut at, end) = (8, length as usize);
            if end <= at {
                break;
            }
            from.StartUsn = buffer[0] as i64;
            while at < end {
                let record = unsafe { &*start.add(at).cast::<USN_RECORD_V2>() };
                if record.MajorVersion != 2 || record.RecordLength == 0 {
                    return None;
                }
                // Most changes come several times in a row.
                if changed.last() != Some(&record.ParentFileReferenceNumber) {
                    changed.push(record.ParentFileReferenceNumber);
                }
                // It may be possible to read a folder now, or not any more.
                if record.Reason & USN_REASON_SECURITY_CHANGE != 0 {
                    changed.push(record.FileReferenceNumber);
                }
                at += record.RecordLength as usize;
            }
        }
        changed.sort_unstable();
        changed.dedup();
        Some(changed)
    }
}

/// Programs that were started by an app from the Store see its private files mixed into `AppData`.
/// The number of such a folder leads to the private ones alone, and the journal says nothing about
/// the mixture. Whoever sees one must not use an index.
pub fn sees_mixtures() -> bool {
    let name = |folder: &HANDLE| {
        let mut name = [0; 512];
        let length = unsafe { GetFinalPathNameByHandleW(*folder, &mut name, Default::default()) };
        name[..name.len().min(length as usize)].to_vec()
    };
    let Some(path) = std::env::var_os("LOCALAPPDATA") else {
        return false;
    };
    // Where there is no journal, there is no index either.
    let Some(volume) = Volume::of(Path::new(&path)) else {
        return false;
    };
    let same = volume.open(volume.id);
    !same.is_ok_and(|same| name(&same) == name(&volume.folder))
}

/// Where the file for a drive is. An administrator can read more folders than others, so what one
/// of them has seen is kept apart.
fn file(place: &Path, volume: &Volume) -> PathBuf {
    let admin = unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool();
    let kind = if admin { "-admin" } else { "" };
    place.join(format!("{:08x}{kind}.index", volume.serial))
}

// ---------- Reading ----------

/// A file as memory. Windows loads only the parts that are used, and needs no memory of its own
/// for them.
struct Map(MEMORY_MAPPED_VIEW_ADDRESS, usize);

// Nobody writes into it.
unsafe impl Send for Map {}
unsafe impl Sync for Map {}

impl Map {
    fn new(path: &Path) -> io::Result<Self> {
        // While it is open, others can replace it but not write into it.
        let share = FILE_SHARE_READ | FILE_SHARE_DELETE;
        let file = File::options().read(true).share_mode(share.0).open(path)?;
        let length = file.metadata()?.len() as usize;
        unsafe {
            let file = HANDLE(file.as_raw_handle());
            let mapping = Owned::new(CreateFileMappingW(file, None, PAGE_READONLY, 0, 0, None)?);
            let view = MapViewOfFile(*mapping, FILE_MAP_READ, 0, 0, 0);
            if view.Value.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(view, length))
        }
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.0.Value.cast(), self.1) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        let _ = unsafe { UnmapViewOfFile(self.0) };
    }
}

/// A folder in the index that was reached, and the path that led there.
pub struct Top {
    pub at: u32,
    pub path: PathBuf,
}

pub struct Index {
    map: Map,
    header: Header,
    /// One bit for each folder that has to be read again.
    changed: Vec<u64>,
    /// Whether the journal says what changed since then. If not, everything may have.
    pub current: bool,
}

impl Index {
    /// What earlier searches on this drive have left behind.
    pub fn open(place: &Path, volume: &Volume) -> Option<Self> {
        let map = Map::new(&file(place, volume)).ok()?;
        let header = *view::<Header>(map.bytes(), 0, 1)?.first()?;
        let mut index = Self {
            map,
            header,
            changed: vec![0; (header.folders as usize).div_ceil(64)],
            current: false,
        };
        if header.magic != MAGIC || !index.is_whole() {
            return None;
        }
        if header.journal == volume.journal.UsnJournalID
            && let Some(changed) = volume.changes(header.usn)
        {
            index.current = true;
            let known = changed.iter().filter_map(|&id| index.find(id));
            for at in known.collect::<Vec<_>>() {
                index.mark(at);
            }
        }
        if header.again > 0 {
            for at in 0..header.folders as u32 {
                if index.folder(at).state & AGAIN != 0 {
                    index.mark(at);
                }
            }
        }
        Some(index)
    }

    fn mark(&mut self, at: u32) {
        let (word, bit) = (at as usize / 64, 1 << (at % 64));
        self.changed[word] |= bit;
    }

    fn is_whole(&self) -> bool {
        let Header {
            table,
            folders,
            tops,
            ..
        } = self.header;
        let rest = folders * size_of::<Folder>() as u64 + (folders + tops) * 4;
        folders < u32::MAX as u64 && table.checked_add(rest) == Some(self.map.1 as u64)
    }

    fn folders(&self) -> &[Folder] {
        view(self.map.bytes(), self.header.table, self.header.folders).unwrap_or_default()
    }

    /// The numbers of all folders, in the order of their ids. Then those of the `tops`.
    fn numbers(&self) -> (&[u32], &[u32]) {
        let Header {
            table,
            folders,
            tops,
            ..
        } = self.header;
        let start = table + folders * size_of::<Folder>() as u64;
        let all = view(self.map.bytes(), start, folders + tops).unwrap_or_default();
        all.split_at(all.len().min(folders as usize))
    }

    pub fn folder(&self, at: u32) -> Folder {
        let mut folder = self.folders().get(at as usize).copied().unwrap_or_default();
        // What is in a folder always comes after it. Otherwise, a damaged file could send a search
        // in circles.
        let end = folder.first as u64 + folder.children as u64;
        if folder.first <= at || end > self.header.folders {
            folder.children = 0;
        }
        folder
    }

    /// Folders that are not in another one of the index.
    pub fn tops(&self) -> &[u32] {
        self.numbers().1
    }

    pub fn find(&self, id: u64) -> Option<u32> {
        let (numbers, _) = self.numbers();
        let place = numbers.partition_point(|&at| self.folder(at).id < id);
        let at = *numbers.get(place)?;
        (self.folder(at).id == id).then_some(at)
    }

    pub fn is_changed(&self, at: u32) -> bool {
        self.changed
            .get(at as usize / 64)
            .is_none_or(|word| word >> (at % 64) & 1 != 0)
    }

    /// How many folders below this one have to be read again. Does not count further than `most`.
    pub fn changes(&self, below: u32, most: usize) -> usize {
        let is_below = |&at: &u32| {
            let mut at = at;
            // A folder always has a higher number than the one it is in.
            while at > below {
                let parent = self.folder(at).parent;
                if parent >= at {
                    return false;
                }
                at = parent;
            }
            at == below
        };
        let words = self
            .changed
            .iter()
            .enumerate()
            .filter(|(_, word)| **word != 0);
        let bits = words.flat_map(|(i, word)| {
            let set = move |bit: &u32| word >> bit & 1 != 0;
            (0..64).filter(set).map(move |bit| i as u32 * 64 + bit)
        });
        bits.filter(is_below).take(most).count()
    }

    /// How much of the journal has been written since, in percent. After that, it is of no use.
    pub fn age(&self, volume: &Volume) -> i64 {
        (volume.journal.NextUsn - self.header.usn) * 100 / volume.journal.MaximumSize.max(1) as i64
    }

    fn block(&self, folder: &Folder) -> Option<&[u8]> {
        let length = folder.items as usize * size_of::<Item>() + folder.names as usize;
        let start = folder.block as usize;
        self.map.bytes().get(start..start.checked_add(length)?)
    }

    pub fn items(&self, folder: &Folder) -> &[Item] {
        view(self.map.bytes(), folder.block, folder.items as u64).unwrap_or_default()
    }

    /// The names of all items one after the other, each with a zero behind it.
    pub fn names(&self, folder: &Folder) -> &[u8] {
        let items = folder.items as usize * size_of::<Item>();
        let block = self.block(folder).unwrap_or_default();
        block.get(items..).unwrap_or_default()
    }

    pub fn name(&self, folder: &Folder, item: &Item, out: &mut Vec<u16>) {
        let names = self.names(folder).get(item.name as usize..);
        decode(names.unwrap_or_default(), out);
    }

    pub fn path(&self, at: u32, top: &Top) -> PathBuf {
        let parent = self.folder(at).parent;
        // A folder always has a higher number than the one it is in.
        if at <= top.at || parent >= at {
            return top.path.clone();
        }
        self.path(parent, top).join(self.own_name(at))
    }

    /// What a folder is called in the one it is in.
    pub fn own_name(&self, at: u32) -> OsString {
        let folder = self.folder(self.folder(at).parent);
        let item = at.wrapping_sub(folder.first) as usize;
        let mut name = Vec::new();
        if let Some(item) = self.items(&folder).get(item) {
            self.name(&folder, item, &mut name);
        }
        OsString::from_wide(&name)
    }
}

/// Which item the letter at `place` in the names belongs to.
pub fn owner(items: &[Item], place: usize) -> usize {
    let after = items.partition_point(|item| item.name as usize <= place);
    after.saturating_sub(1)
}

// ---------- Writing ----------

struct Output {
    file: File,
    length: u64,
    /// The table, in pieces of the same size. In one piece, it would be there twice while growing.
    folders: Vec<Box<[Folder]>>,
    failed: bool,
}

/// How many folders are in one piece of the table.
const TABLE: usize = 4096;

impl Output {
    fn put(&mut self, number: u32, folder: Folder) {
        let (piece, place) = (number as usize / TABLE, number as usize % TABLE);
        while self.folders.len() <= piece {
            let empty = vec![Folder::default(); TABLE];
            self.folders.push(empty.into_boxed_slice());
        }
        self.folders[piece][place] = folder;
    }
}

/// Whether Windows deletes a file as soon as nobody has it open any more, for whatever reason.
fn vanishes(file: &File, yes: bool) -> io::Result<()> {
    let about = FILE_DISPOSITION_INFO { DeleteFile: yes };
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const about).cast(),
            size_of_val(&about) as u32,
        )?;
    }
    Ok(())
}

/// A new index. It takes the place of the old one when it is complete.
pub struct Writer {
    output: Mutex<Output>,
    next: AtomicU32,
    tops: Vec<u32>,
    file: PathBuf,
}

impl Writer {
    /// `None` if another window is writing one already.
    pub fn new(place: &Path, volume: &Volume) -> Option<Self> {
        let path = file(place, volume);
        fs::create_dir_all(place).ok()?;
        let mut file = File::options()
            .write(true)
            .access_mode(GENERIC_WRITE.0 | DELETE.0)
            .create(true)
            .truncate(true)
            .share_mode(FILE_SHARE_DELETE.0)
            .open(path.with_extension("new"))
            .ok()?;
        // The window may be closed at any time, and nothing should be left behind then.
        vanishes(&file, true).ok()?;
        // The real one is written last.
        file.write_all(bytes(&[Header::default()])).ok()?;
        Some(Self {
            output: Mutex::new(Output {
                file,
                length: size_of::<Header>() as u64,
                folders: Vec::new(),
                failed: false,
            }),
            next: AtomicU32::new(0),
            tops: Vec::new(),
            file: path,
        })
    }

    /// Makes room for that many folders, which all belong into the same one.
    fn reserve(&self, folders: usize) -> u32 {
        self.next.fetch_add(folders as u32, Relaxed)
    }

    /// Whether a folder is in the new index already.
    pub fn has(&self, id: u64) -> bool {
        let output = self.output.lock().unwrap();
        let mut folders = output.folders.iter().flatten();
        folders.any(|folder| folder.id == id)
    }

    pub fn top(&mut self) -> u32 {
        let number = self.reserve(1);
        self.tops.push(number);
        number
    }

    /// Puts the new index in the place of the old one. Only losing time comes of not being able to.
    pub fn finish(self, volume: &Volume, old: Option<Index>) {
        let (file, new) = (self.file.clone(), self.file.with_extension("new"));
        if self.write(volume).is_err() {
            return;
        }
        // It cannot be replaced while it is in use.
        drop(old);
        if fs::rename(&new, file).is_err() {
            let _ = fs::remove_file(new);
        }
    }

    fn write(mut self, volume: &Volume) -> io::Result<()> {
        let mut output = self.output.into_inner().unwrap();
        if output.failed {
            return Err(io::ErrorKind::WriteZero.into());
        }
        let count = self.next.load(Relaxed);
        if let Some(last) = count.checked_sub(1) {
            // The last ones may never have come.
            let last_piece = last as usize / TABLE;
            if output.folders.len() <= last_piece {
                output.put(last, Folder::default());
            }
        }
        let folders = &output.folders;
        let folder = |at: u32| &folders[at as usize / TABLE][at as usize % TABLE];
        let mut numbers: Vec<u32> = (0..count).collect();
        // A folder can be there twice after it was moved. The one that is up to date is first.
        numbers.sort_unstable_by_key(|&at| (folder(at).id, folder(at).state));
        // What is within another folder by now need not be kept for its own sake any more.
        self.tops.retain(|&top| {
            let id = folder(top).id;
            let first = numbers.partition_point(|&at| folder(at).id < id);
            let same = numbers[first..].iter();
            let mut same = same.take_while(|&&at| folder(at).id == id);
            same.all(|&at| folder(at).parent == at)
        });
        let again = numbers.iter().filter(|&&at| folder(at).state & AGAIN != 0);
        let header = Header {
            magic: MAGIC,
            journal: volume.journal.UsnJournalID,
            usn: volume.journal.NextUsn,
            table: output.length,
            folders: count as u64,
            tops: self.tops.len() as u64,
            again: again.count() as u64,
        };
        let file = &mut output.file;
        let mut left = count as usize;
        for piece in folders {
            file.write_all(bytes(&piece[..left.min(TABLE)]))?;
            left = left.saturating_sub(TABLE);
        }
        file.write_all(bytes(&numbers))?;
        file.write_all(bytes(&self.tops))?;
        // It must not look complete before it is.
        file.sync_data()?;
        file.rewind()?;
        file.write_all(bytes(&[header]))?;
        vanishes(file, false)
    }
}

/// What one thread has for the writer. It is handed over in large pieces.
pub struct Part<'a> {
    writer: &'a Writer,
    bytes: Vec<u8>,
    folders: Vec<(u32, Folder)>,
    /// The folder being read: first what is a folder itself, then the rest.
    items: [Vec<Item>; 2],
    names: [Vec<u8>; 2],
}

const PIECE: usize = 256 * 1024;

/// Empties it. After something unusually large, the memory is given back.
fn clear<T>(list: &mut Vec<T>) {
    list.clear();
    list.shrink_to(PIECE / size_of::<T>());
}

impl<'a> Part<'a> {
    pub fn new(writer: &'a Writer) -> Self {
        Self {
            writer,
            bytes: Vec::with_capacity(PIECE),
            folders: Vec::new(),
            items: Default::default(),
            names: Default::default(),
        }
    }

    /// Where the next block begins. There is room for that many bytes.
    fn start(&mut self, bytes: usize) -> u64 {
        if self.bytes.len() + bytes + 8 > PIECE {
            self.flush();
        }
        self.bytes.len() as u64
    }

    fn put(&mut self, number: u32, mut folder: Folder) -> u32 {
        folder.first = self.writer.reserve(folder.children as usize);
        self.bytes.resize(self.bytes.len().next_multiple_of(8), 0);
        self.folders.push((number, folder));
        folder.first
    }

    /// Takes over a folder as it was. Returns the number of the first one in it.
    pub fn copy(&mut self, old: &Index, at: u32, number: u32, parent: u32) -> u32 {
        let folder = old.folder(at);
        let whole = old.block(&folder).unwrap_or_default();
        let block = self.start(whole.len());
        self.bytes.extend_from_slice(whole);
        self.put(
            number,
            Folder {
                block,
                parent,
                state: if old.is_changed(at) { AGAIN } else { 0 },
                ..folder
            },
        )
    }

    /// Adds an entry of the folder being read.
    pub fn add(&mut self, raw: &Raw, follow: bool) {
        let kind = !follow as usize;
        self.items[kind].push(Item {
            size: raw.size,
            modified: raw.modified,
            attributes: raw.attributes,
            name: self.names[kind].len() as u32,
        });
        encode(raw.name, &mut self.names[kind]);
    }

    /// The folder is complete. Returns the number of the first one in it.
    pub fn end(&mut self, number: u32, parent: u32, id: u64, modified: i64, whole: bool) -> u32 {
        let items = self.items[0].len() + self.items[1].len();
        let names = self.names[0].len() + self.names[1].len();
        let block = self.start(items * size_of::<Item>() + names);
        let folder = Folder {
            id,
            modified,
            block,
            parent,
            first: 0,
            children: self.items[0].len() as u32,
            items: items as u32,
            names: names as u32,
            state: if whole { 0 } else { AGAIN },
        };
        let before = self.names[0].len() as u32;
        self.items[1]
            .iter_mut()
            .for_each(|item| item.name += before);
        self.items
            .iter()
            .for_each(|items| self.bytes.extend(bytes(items)));
        self.names.iter().for_each(|names| self.bytes.extend(names));
        self.items.iter_mut().for_each(clear);
        self.names.iter_mut().for_each(clear);
        self.put(number, folder)
    }

    pub fn flush(&mut self) {
        let mut output = self.writer.output.lock().unwrap();
        let start = output.length;
        output.failed |= output.file.write_all(&self.bytes).is_err();
        output.length += self.bytes.len() as u64;
        for (number, folder) in self.folders.drain(..) {
            let block = folder.block + start;
            output.put(number, Folder { block, ..folder });
        }
        clear(&mut self.bytes);
    }
}
