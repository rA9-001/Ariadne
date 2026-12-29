//! ZIP files, which are shown like folders and unpacked without the help of Windows.
//!
//! At the end of a ZIP file is a list of everything in it, so showing it does not mean unpacking
//! it. Every file in there is packed on its own, so several threads can unpack them at the same
//! time, each reading and writing its own files.
//!
//! What such a file says about itself can be wrong, or meant to do harm. No name leads out of the
//! folder that is unpacked into, and no file becomes larger than the list says.

use crate::{
    listing::{Listing, Raw, long, verbatim},
    loc::{Key, t, tf},
    places,
    query::{Query, lower},
    sort,
};
use miniz_oxide::inflate::{
    TINFLStatus,
    core::{DecompressorOxide, decompress, inflate_flags::TINFL_FLAG_HAS_MORE_INPUT},
    decompress_to_vec_with_limit,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    os::windows::{
        ffi::OsStringExt,
        fs::{FileExt, MetadataExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf},
    process,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, SystemTime},
};
use windows::Win32::{
    Foundation::*,
    Globalization::*,
    Storage::FileSystem::*,
    System::{Time::*, WindowsProgramming::DosDateTimeToFileTime},
    UI::Shell::FOLDERID_Downloads,
};

/// Whether something with this name is shown like a folder.
pub fn has_ending(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

/// The ZIP file on the way to `path`, and what comes after it. Only asks the disk if there is
/// something on the way that is called like one.
pub fn split(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let is_archive = |at: &&Path| {
        let is_file = |at: &Path| fs::metadata(verbatim(at).to_os_string());
        has_ending(at) && is_file(at).is_ok_and(|data| data.is_file())
    };
    // There can be folders that are called like that as well.
    let file = path.ancestors().find(is_archive)?;
    Some((file.into(), path.strip_prefix(file).ok()?.into()))
}

/// The same for something in a ZIP file, but not for the file itself.
fn inner(path: &Path) -> Option<(PathBuf, PathBuf)> {
    split(path).filter(|(_, inner)| !inner.as_os_str().is_empty())
}

/// The archive these are in, and their numbers there. `None` if they are ordinary files.
pub fn packed(paths: &[PathBuf]) -> Option<io::Result<(Arc<Archive>, Vec<u32>)>> {
    let (file, _) = inner(paths.first()?)?;
    let find = |archive: Arc<Archive>| {
        let number = |path: &PathBuf| archive.find(path.strip_prefix(&file).ok()?);
        let numbers: Option<Vec<u32>> = paths.iter().map(number).collect();
        Ok((archive, numbers.ok_or_else(gone)?))
    };
    Some(Archive::of(&file).and_then(find))
}

/// One file or folder in it.
struct Item {
    /// The folder it is in. That one always comes earlier.
    parent: u32,
    /// Where its name is.
    name: u32,
    length: u16,
    method: u16,
    /// Needs a password.
    locked: bool,
    attributes: u32,
    crc: u32,
    packed: u64,
    size: u64,
    offset: u64,
    /// As a `FILETIME`. Anything below 2^32 is day and time the way DOS wrote them.
    time: i64,
}

impl Item {
    fn is_folder(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    }

    fn modified(&self) -> i64 {
        if self.time >> 32 != 0 {
            return self.time;
        }
        let (mut time, mut local, mut utc) = Default::default();
        unsafe {
            // Without a time zone, so it is taken to be the one of this PC.
            let _ = DosDateTimeToFileTime((self.time >> 16) as u16, self.time as u16, &mut time);
            let _ = FileTimeToSystemTime(&time, &mut local);
            let _ = TzSpecificLocalTimeToSystemTime(None, &local, &mut utc);
            let _ = SystemTimeToFileTime(&utc, &mut time);
        }
        (time.dwHighDateTime as i64) << 32 | time.dwLowDateTime as i64
    }
}

pub struct Archive {
    path: PathBuf,
    /// Size and time of the file when it was read.
    stamp: (u64, u64),
    /// The first one stands for the file itself.
    items: Vec<Item>,
    names: Vec<u16>,
    /// The note of Windows that the file came from the internet.
    zone: Option<Vec<u8>>,
}

/// The one that was looked at last. Going from folder to folder in it does not read it again.
static LAST: Mutex<Option<Arc<Archive>>> = Mutex::new(None);

/// Lets go of it. Nobody looks at it any more.
pub fn forget() {
    if let Ok(mut last) = LAST.try_lock() {
        last.take();
    }
}

fn damaged() -> io::Error {
    io::Error::other(t(Key::BadArchive))
}

fn gone() -> io::Error {
    io::Error::from_raw_os_error(ERROR_PATH_NOT_FOUND.0 as i32)
}

/// A number of `N` bytes.
fn number<const N: usize>(bytes: &[u8], at: usize) -> Option<u64> {
    let mut all = [0; 8];
    all[..N].copy_from_slice(bytes.get(at..at + N)?);
    Some(u64::from_le_bytes(all))
}

/// Reads until `room` is full or the file ends.
pub fn read_at(file: &File, room: &mut [u8], at: u64) -> io::Result<usize> {
    let mut done = 0;
    while done < room.len() {
        match file.seek_read(&mut room[done..], at + done as u64)? {
            0 => break,
            more => done += more,
        }
    }
    Ok(done)
}

fn read_exactly(file: &File, length: u64, at: u64) -> io::Result<Vec<u8>> {
    let mut room = vec![0; length as usize];
    let done = read_at(file, &mut room, at)?;
    if done < room.len() {
        return Err(damaged());
    }
    Ok(room)
}

/// The list at the end of a ZIP file, and how much there is in front of its first byte that does
/// not belong to it.
fn contents(file: &File) -> io::Result<(Vec<u8>, u64)> {
    const END: usize = 22;
    let length = file.metadata()?.len();
    // A remark of up to 64 KB can come after it.
    let tail = length.min(END as u64 + 0xFFFF);
    let start = length - tail;
    let tail = read_exactly(file, tail, start)?;
    let ends = (0..(tail.len() + 1).saturating_sub(END)).rev();
    let ends = ends.filter(|&at| tail[at..].starts_with(b"PK\x05\x06"));
    let fits = |&at: &usize| Some((tail.len() - at - END) as u64) == number::<2>(&tail, at + 20);
    let end = ends.clone().find(fits).or(ends.clone().next());
    let end = end.ok_or_else(damaged)?;
    let field = |at| number::<4>(&tail, end + at).unwrap_or(0);
    let (mut size, mut offset, mut place) = (field(12), field(16), start + end as u64);
    // The numbers of large files do not fit in there, and are in a place of their own.
    if let Some(at) = end.checked_sub(20)
        && tail[at..].starts_with(b"PK\x06\x07")
    {
        let written = number::<8>(&tail, at + 8).unwrap_or(0);
        let before = (start + at as u64).saturating_sub(56);
        for at in [written, before] {
            if let Ok(record) = read_exactly(file, 56, at)
                && record.starts_with(b"PK\x06\x06")
            {
                size = number::<8>(&record, 40).unwrap_or(0);
                offset = number::<8>(&record, 48).unwrap_or(0);
                place = at;
                break;
            }
        }
    }
    if size == 0 {
        return Ok((Vec::new(), 0));
    }
    // A program that unpacks itself has the program in front, which its numbers know nothing of.
    let list = place.checked_sub(size).ok_or_else(damaged)?;
    let found = read_exactly(file, size, list)?;
    if found.starts_with(b"PK\x01\x02") && list >= offset {
        return Ok((found, list - offset));
    }
    if offset.checked_add(size).is_some_and(|end| end <= length) {
        let found = read_exactly(file, size, offset)?;
        if found.starts_with(b"PK\x01\x02") {
            return Ok((found, 0));
        }
    }
    Err(damaged())
}

/// Names from before there was Unicode in ZIP files are in the letters of DOS. Many programs write
/// Unicode without saying so.
fn text(bytes: &[u8], is_unicode: bool) -> String {
    match str::from_utf8(bytes) {
        Ok(text) => text.into(),
        Err(_) if is_unicode => String::from_utf8_lossy(bytes).into(),
        Err(_) => unsafe {
            let mut wide = vec![0; bytes.len()];
            let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
            let length = MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut wide));
            String::from_utf16_lossy(&wide[..length.max(0) as usize])
        },
    }
}

/// A part of a path as Windows can have it, or nothing if it leads nowhere or up.
fn part(name: &str) -> Option<Vec<u16>> {
    if matches!(name, "" | "." | "..") {
        return None;
    }
    let is_bad = |c: char| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*');
    let mut name = name.replace(is_bad, "_");
    name.truncate(name.trim_end_matches([' ', '.']).len());
    let stem = name.split('.').next().unwrap_or("").trim_end();
    // These are devices, whatever folder they are in and whatever comes after a dot.
    let is_device = matches!(
        stem.to_ascii_uppercase().as_bytes(),
        b"CON"
            | b"PRN"
            | b"AUX"
            | b"NUL"
            | [b'C', b'O', b'M', b'0'..=b'9']
            | [b'L', b'P', b'T', b'0'..=b'9']
    );
    if name.is_empty() || is_device {
        name.insert(0, '_');
    }
    Some(name.encode_utf16().collect())
}

/// Folders within folders beyond this are not worth looking at.
const DEEP: usize = 256;

/// Puts the items into their folders while they are read.
struct Tree {
    items: Vec<Item>,
    names: Vec<u16>,
    /// Every name by its folder and in lower case.
    known: HashMap<(u32, Vec<u16>), u32>,
}

impl Tree {
    fn new() -> Self {
        let mut tree = Self {
            items: Vec::new(),
            names: Vec::new(),
            known: HashMap::new(),
        };
        tree.add(u32::MAX, &[], true);
        tree
    }

    fn add(&mut self, parent: u32, name: &[u16], folder: bool) -> u32 {
        let (start, number) = (self.names.len() as u32, self.items.len() as u32);
        self.names.extend_from_slice(name);
        let kind = if folder {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        self.items.push(Item {
            parent,
            name: start,
            length: name.len() as u16,
            method: 0,
            locked: false,
            attributes: kind.0,
            crc: 0,
            packed: 0,
            size: 0,
            offset: 0,
            time: 0,
        });
        number
    }

    /// The folder with this name, which may not have been mentioned before, or a new file. If the
    /// name is taken, it gets a number, because Windows cannot have two of them.
    fn enter(&mut self, parent: u32, name: &[u16], folder: bool) -> Option<u32> {
        for number in 1..100 {
            let mut name = name.to_vec();
            if number > 1 {
                name.extend(format!(" ({number})").encode_utf16());
            }
            let key = (parent, name.iter().map(|&letter| lower(letter)).collect());
            match self.known.get(&key) {
                Some(&there) if folder && self.items[there as usize].is_folder() => {
                    return Some(there);
                }
                Some(_) => {}
                None => {
                    let new = self.add(parent, &name, folder);
                    self.known.insert(key, new);
                    return Some(new);
                }
            }
        }
        None
    }

    /// Takes over what the list says about one thing. Returns how much of the list that was.
    fn read(&mut self, list: &[u8], base: u64, last: &mut (Vec<u8>, u32)) -> Option<usize> {
        let short = |at| number::<2>(list, at);
        let long = |at| number::<4>(list, at);
        let (name, extra) = (46, 46 + short(28)? as usize);
        let end = extra + short(30)? as usize;
        let (mut packed, mut size, mut offset) = (long(20)?, long(24)?, long(42)?);
        let mut time = long(12)? as i64;
        let (flags, made_by) = (short(8)?, short(4)? >> 8);
        let (bytes, extras) = (list.get(name..extra)?, list.get(extra..end)?);
        let mut path = None;

        let mut at = 0;
        while let (Some(kind), Some(length)) =
            (number::<2>(extras, at), number::<2>(extras, at + 2))
        {
            let Some(field) = extras.get(at + 4..at + 4 + length as usize) else {
                break;
            };
            at += 4 + length as usize;
            match kind {
                // The numbers that did not fit, in this order.
                1 => {
                    let mut place = 0;
                    for value in [&mut size, &mut packed, &mut offset] {
                        if *value == 0xFFFF_FFFF
                            && let Some(real) = number::<8>(field, place)
                        {
                            (*value, place) = (real, place + 8);
                        }
                    }
                }
                // Seconds since 1970, or the time as Windows has it.
                0x5455 if field.first().is_some_and(|which| which & 1 != 0) => {
                    if let Some(seconds) = number::<4>(field, 1) {
                        time = (seconds as u32 as i32 as i64 + 11_644_473_600) * 10_000_000;
                    }
                }
                0x000A if number::<4>(field, 4) == Some(0x0018_0001) => {
                    let real = number::<8>(field, 8).map(|real| real as i64);
                    time = real.filter(|real| real >> 32 > 0).unwrap_or(time);
                }
                // The name in Unicode, if it belongs to the other one.
                0x7075 if number::<4>(field, 1) == Some(crc(0, bytes) as u64) => {
                    path = Some(text(&field[5..], true));
                }
                _ => {}
            }
        }

        let next = Some(end + short(32)? as usize);
        let attributes = if matches!(made_by, 0 | 10 | 11) {
            long(38)? as u32
        } else {
            0
        };
        // Most files are in the same folder as the one before.
        let folder = bytes.iter().rposition(|&byte| byte == b'/');
        let folder = &bytes[..folder.map_or(0, |at| at + 1)];
        let same = path.is_none() && !bytes.contains(&b'\\') && !folder.is_empty();
        let same = same && last.0 == folder && folder.len() < bytes.len();
        let path = match path {
            Some(path) => path,
            None if same => text(&bytes[folder.len()..], flags & 0x800 != 0),
            None => text(bytes, flags & 0x800 != 0),
        };
        let is_folder = path.ends_with(['/', '\\']) || attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        let mut parts: Vec<_> = path.split(['/', '\\']).filter_map(part).collect();
        let Some(name) = parts.pop().filter(|_| parts.len() < DEEP) else {
            return next;
        };
        let mut parent = if same { last.1 } else { 0 };
        for part in parts {
            match self.enter(parent, &part, true) {
                Some(folder) => parent = folder,
                None => return next,
            }
        }
        if !same && !is_folder && !bytes.contains(&b'\\') {
            *last = (folder.to_vec(), parent);
        }
        let Some(item) = self.enter(parent, &name, is_folder) else {
            return next;
        };
        let item = &mut self.items[item as usize];
        item.time = time;
        item.attributes |= attributes & FILE_ATTRIBUTE_HIDDEN.0;
        if !is_folder {
            item.locked = flags & 1 != 0;
            item.method = short(10)? as u16;
            item.crc = long(16)? as u32;
            (item.packed, item.size) = (packed, size);
            item.offset = offset.wrapping_add(base);
        }
        next
    }
}

/// What came of unpacking.
#[derive(Default)]
pub struct Unpacked {
    /// The first thing that went wrong.
    pub error: Option<io::Error>,
    /// Somebody wanted it to stop.
    pub stopped: bool,
    /// Files with a password, or packed in a way that is rare: what they are, and where they
    /// belong.
    pub left: Vec<(PathBuf, PathBuf)>,
}

impl Archive {
    /// The archive at `path`, as it is now.
    pub fn of(path: &Path) -> io::Result<Arc<Self>> {
        let data = fs::metadata(verbatim(path).to_os_string())?;
        let stamp = (data.file_size(), data.last_write_time());
        let mut last = LAST.lock().unwrap();
        if let Some(last) = &*last
            && last.path == path
            && last.stamp == stamp
        {
            return Ok(last.clone());
        }
        let new = Arc::new(Self::read(path, stamp)?);
        *last = Some(new.clone());
        Ok(new)
    }

    /// The same for one that nobody will ask for again soon.
    pub fn once(path: &Path) -> io::Result<Self> {
        Self::read(path, (0, 0))
    }

    /// The number of something with this whole path.
    pub fn number_of(&self, path: &Path) -> Option<u32> {
        self.find(path.strip_prefix(&self.path).ok()?)
    }

    /// All files in it with text somebody wrote, if it is a document.
    pub fn texts(&self) -> impl Iterator<Item = u32> + '_ {
        let is_text = |item: &Item| {
            let name = String::from_utf16_lossy(self.name(item)).to_ascii_lowercase();
            let endings = [".xml", ".xhtml", ".html", ".htm"];
            !item.is_folder() && endings.iter().any(|ending| name.ends_with(ending))
        };
        let items = self.items.iter().zip(0..);
        items.filter_map(move |(item, number)| is_text(item).then_some(number))
    }

    /// What is in one of its files, if that is not more than `most`.
    pub fn load(&self, wanted: u32, most: usize) -> io::Result<Vec<u8>> {
        let item = &self.items[wanted as usize];
        if item.is_folder() || item.locked || item.size.max(item.packed) > most as u64 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let file = File::open(verbatim(&self.path).to_os_string())?;
        let head = read_exactly(&file, 30, item.offset)?;
        let lengths = number::<2>(&head, 26).zip(number::<2>(&head, 28));
        let (name, notes) = lengths.ok_or_else(damaged)?;
        let bytes = read_exactly(&file, item.packed, item.offset + 30 + name + notes)?;
        match item.method {
            0 => Ok(bytes),
            8 => decompress_to_vec_with_limit(&bytes, most).map_err(|_| damaged()),
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    fn read(path: &Path, stamp: (u64, u64)) -> io::Result<Self> {
        let file = File::open(verbatim(path).to_os_string())?;
        let (list, base) = contents(&file)?;
        let mut tree = Tree::new();
        let (mut rest, mut last) = (&list[..], Default::default());
        while rest.starts_with(b"PK\x01\x02") {
            let length = tree.read(rest, base, &mut last).ok_or_else(damaged)?;
            rest = rest.get(length..).ok_or_else(damaged)?;
        }
        // Only a signature can come after that. A part of the list would look like all of it.
        if !rest.is_empty() && !rest.starts_with(b"PK\x05\x05") {
            return Err(damaged());
        }
        let mut zone = verbatim(path).to_os_string();
        zone.push(ZONE);
        tree.names.shrink_to_fit();
        tree.items.shrink_to_fit();
        Ok(Self {
            path: path.into(),
            stamp,
            items: tree.items,
            names: tree.names,
            zone: fs::read(zone).ok(),
        })
    }

    fn name(&self, item: &Item) -> &[u16] {
        &self.names[item.name as usize..][..item.length as usize]
    }

    /// The number of what is at this path in the archive.
    pub fn find(&self, inner: &Path) -> Option<u32> {
        let mut found = 0;
        for part in inner.components() {
            let Component::Normal(part) = part else {
                return None;
            };
            let part: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(part)
                .map(lower)
                .collect();
            let is_it = |item: &Item| {
                let name = self.name(item).iter().map(|&letter| lower(letter));
                item.parent == found && name.eq(part.iter().copied())
            };
            found = self.items.iter().position(is_it)? as u32;
        }
        Some(found)
    }

    /// Everything directly in a folder of the archive.
    pub fn inside(&self, folder: u32) -> impl Iterator<Item = u32> + '_ {
        let all = self.items.iter().zip(0..);
        all.filter(move |(item, _)| item.parent == folder)
            .map(|(_, number)| number)
    }

    pub fn is_folder(&self, number: u32) -> bool {
        self.items[number as usize].is_folder()
    }

    pub fn file_name(&self, number: u32) -> OsString {
        OsString::from_wide(self.name(&self.items[number as usize]))
    }

    /// What the file itself is called.
    pub fn name_of_file(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    /// Whether something is in one of these folders, however deep.
    pub fn is_below(&self, number: u32, folders: &HashSet<u32>) -> bool {
        let parent = |&at: &u32| (at != 0).then(|| self.items[at as usize].parent);
        let mut above = std::iter::successors(parent(&number), parent);
        above.any(|at| folders.contains(&at))
    }

    fn raw(&self, item: &Item) -> Raw<'_> {
        Raw::new(self.name(item), item.attributes, item.size, item.modified())
    }

    /// What is in a folder of the archive.
    pub fn list(&self, inner: &Path) -> io::Result<Listing> {
        let folder = self.find(inner).filter(|&folder| self.is_folder(folder));
        let mut listing = Listing::new(self.path.join(inner));
        for item in self.inside(folder.ok_or_else(gone)?) {
            listing.push(&self.raw(&self.items[item as usize]));
        }
        Ok(listing)
    }

    /// Everything below a folder of the archive with a name that fits, in the order of the names.
    pub fn search(&self, inner: &Path, query: &Query) -> Listing {
        let mut found = Listing::default();
        let Some(top) = self.find(inner) else {
            return found;
        };
        let mut folders = HashMap::from([(top, self.path.join(inner))]);
        for (item, number) in self.items.iter().zip(0..) {
            let Some(folder) = folders.get(&item.parent) else {
                continue;
            };
            if query.takes(&self.raw(item)) {
                found.enter(folder);
                found.push(&self.raw(item));
            }
            if item.is_folder() {
                let path = folder.join(self.file_name(number));
                folders.insert(number, path);
            }
        }
        sort::by_name(&mut found);
        found
    }

    /// Unpacks each of these to its new path, with everything in it. Nothing there may exist yet.
    /// `watch` is told how much is done and how much there is, and says whether to go on.
    pub fn unpack(
        &self,
        wanted: Vec<(u32, PathBuf)>,
        mut watch: impl FnMut(u64, u64) -> bool,
    ) -> Unpacked {
        let mut result = Unpacked::default();
        let mut files: Vec<(&Item, PathBuf)> = Vec::new();
        let mut folders: HashMap<u32, PathBuf> = HashMap::new();
        let mut wanted: HashMap<u32, PathBuf> = wanted.into_iter().collect();
        for (item, number) in self.items.iter().zip(0..) {
            let inside = || Some(folders.get(&item.parent)?.join(self.file_name(number)));
            let Some(to) = wanted.remove(&number).or_else(inside) else {
                continue;
            };
            if item.is_folder() {
                if let Err(error) = fs::create_dir(verbatim(&to).to_os_string()) {
                    result.error = Some(error);
                    return result;
                }
                folders.insert(number, to);
            } else if item.locked || !matches!(item.method, 0 | 8) {
                result.left.push((self.whole_path(number), to));
            } else {
                files.push((item, to));
            }
        }

        let sizes = files.iter().map(|(item, _)| item.size);
        let all = sizes.fold(0, |all: u64, size| {
            all.saturating_add(size).saturating_add(EACH)
        });
        let work = Work {
            archive: self,
            files,
            next: AtomicUsize::new(0),
            done: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            error: Mutex::new(None),
        };
        let cores = thread::available_parallelism().map_or(4, |cores| cores.get());
        let threads = cores.min(THREADS).min(work.files.len());
        let running = AtomicUsize::new(threads);
        let me = thread::current();
        thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    work.run();
                    running.fetch_sub(1, Relaxed);
                    me.unpark();
                });
            }
            while running.load(Relaxed) > 0 {
                thread::park_timeout(Duration::from_millis(50));
                if !watch(work.done.load(Relaxed), all) {
                    result.stopped = true;
                    work.stop.store(true, Relaxed);
                }
            }
        });
        result.error = work.error.into_inner().unwrap();
        result
    }

    /// Where something is, with the path of the archive in front.
    fn whole_path(&self, number: u32) -> PathBuf {
        let mut parts = Vec::new();
        let mut at = number;
        while at != 0 {
            parts.push(self.file_name(at));
            at = self.items[at as usize].parent;
        }
        let parts = parts.iter().rev();
        parts.fold(self.path.clone(), |path, part| path.join(part))
    }
}

/// More threads than this only wait for the drive.
const THREADS: usize = 8;
/// Making a file takes as long as writing this much into it.
const EACH: u64 = 64 * 1024;
/// How much each thread reads and writes at once. A power of two, for the unpacking.
const ROOM: usize = 512 * 1024;
/// Behind the name of a file, this is where Windows notes that it came from the internet.
const ZONE: &str = ":Zone.Identifier";

/// What the threads share while they unpack.
struct Work<'a> {
    archive: &'a Archive,
    files: Vec<(&'a Item, PathBuf)>,
    next: AtomicUsize,
    done: AtomicU64,
    stop: AtomicBool,
    error: Mutex<Option<io::Error>>,
}

/// What each thread has for itself.
struct Tools {
    file: File,
    input: Vec<u8>,
    output: Vec<u8>,
    state: Box<DecompressorOxide>,
}

impl Work<'_> {
    fn run(&self) {
        let mut tools = match File::open(verbatim(&self.archive.path).to_os_string()) {
            Ok(file) => Tools {
                file,
                input: vec![0; ROOM],
                output: vec![0; ROOM],
                state: Box::default(),
            },
            Err(error) => return self.failed(error),
        };
        while !self.stop.load(Relaxed)
            && let Some((item, to)) = self.files.get(self.next.fetch_add(1, Relaxed))
        {
            match self.file(&mut tools, item, to) {
                Ok(()) => drop(self.done.fetch_add(EACH, Relaxed)),
                Err(error) => self.failed(error),
            }
        }
    }

    /// The other files in a damaged archive can be fine, but a full drive stays full.
    fn failed(&self, error: io::Error) {
        if error.raw_os_error().is_some() {
            self.stop.store(true, Relaxed);
        }
        self.error.lock().unwrap().get_or_insert(error);
    }

    fn file(&self, tools: &mut Tools, item: &Item, to: &Path) -> io::Result<()> {
        let bad = || {
            let name = to.file_name().unwrap_or_default().to_string_lossy();
            io::Error::other(tf(Key::BadFile, &[&name]))
        };
        let Tools {
            file,
            input,
            output,
            state,
        } = tools;
        // Name and notes are repeated in front of the file. Their length is not known yet, but one
        // read is enough for most small files.
        const HEAD: u64 = 30;
        let guess = (HEAD + item.length as u64 * 3 + 128).saturating_add(item.packed);
        let read = read_at(
            file,
            &mut input[..guess.min(ROOM as u64) as usize],
            item.offset,
        )?;
        let lengths = (number::<2>(input, 26), number::<2>(input, 28));
        let (Some(name), Some(notes), true) = (
            lengths.0,
            lengths.1,
            input[..read].starts_with(b"PK\x03\x04"),
        ) else {
            return Err(bad());
        };
        let start = HEAD + name + notes;
        // What is in `input` and not used yet, and how much of the file is not in there.
        let first = (start as usize).min(read);
        let mut here = first..read.min(start.saturating_add(item.packed) as usize);
        let mut ahead = item.packed - here.len() as u64;
        let mut at = item.offset.wrapping_add(start + here.len() as u64);

        let place = verbatim(to).to_os_string();
        let mut new = File::create_new(&place)?;
        let mut unpack = || {
            state.init();
            let (mut position, mut size, mut sum) = (0, 0, 0);
            let mut is_done = item.packed == 0 && item.size == 0;
            while !is_done {
                if self.stop.load(Relaxed) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if here.is_empty() && ahead > 0 {
                    let length = ahead.min(ROOM as u64);
                    if read_at(file, &mut input[..length as usize], at)? < length as usize {
                        return Err(bad());
                    }
                    (here, ahead, at) = (0..length as usize, ahead - length, at + length);
                }
                let bytes = if item.method == 0 {
                    let bytes = &input[here.clone()];
                    here = 0..0;
                    is_done = ahead == 0;
                    bytes
                } else {
                    let more = ahead > 0;
                    let flags = if more { TINFL_FLAG_HAS_MORE_INPUT } else { 0 };
                    let source = &input[here.clone()];
                    let (status, used, made) = decompress(state, source, output, position, flags);
                    here.start += used;
                    match status {
                        TINFLStatus::Done => is_done = true,
                        TINFLStatus::HasMoreOutput => {}
                        TINFLStatus::NeedsMoreInput if more => {}
                        _ => return Err(bad()),
                    }
                    let bytes = &output[position..position + made];
                    // The next bytes may refer to the ones before, which stay where they are.
                    position = (position + made) % ROOM;
                    bytes
                };
                size += bytes.len() as u64;
                if size > item.size {
                    return Err(bad());
                }
                sum = crc(sum, bytes);
                new.write_all(bytes)?;
                self.done.fetch_add(bytes.len() as u64, Relaxed);
            }
            if size == item.size && sum == item.crc {
                Ok(())
            } else {
                Err(bad())
            }
        };
        let result = unpack();
        if result.is_err() {
            drop(new);
            let _ = fs::remove_file(&place);
            return result.or_else(|error| {
                let stopped = error.kind() == io::ErrorKind::Interrupted;
                if stopped { Ok(()) } else { Err(error) }
            });
        }
        if let Some(zone) = &self.archive.zone {
            // Otherwise Windows would not warn about a program from the internet any more.
            let mut note = place.clone();
            note.push(ZONE);
            let _ = fs::write(note, zone);
        }
        let time = item.modified();
        let time = FILETIME {
            dwLowDateTime: time as u32,
            dwHighDateTime: (time >> 32) as u32,
        };
        // Last of all, because writing changes it.
        let _ = unsafe { SetFileTime(HANDLE(new.as_raw_handle()), None, None, Some(&time)) };
        drop(new);
        if item.attributes & FILE_ATTRIBUTE_HIDDEN.0 != 0 {
            let _ = unsafe { SetFileAttributesW(&verbatim(to), FILE_ATTRIBUTE_HIDDEN) };
        }
        Ok(())
    }
}

/// The folder where everything goes that is only needed for a moment.
fn temporary_folders() -> PathBuf {
    long(std::env::temp_dir()).join("Ariadne")
}

pub fn is_temporary(path: &Path) -> bool {
    path.starts_with(temporary_folders())
}

/// The folder in which the contents of a ZIP file are put. If that file came out of another one and
/// is only there for a moment, its contents are not to be.
pub fn beside(file: &Path) -> PathBuf {
    let own = file.parent().filter(|_| !is_temporary(file));
    let downloads = || places::known_path(&FOLDERID_Downloads);
    let own = own.map(PathBuf::from).or_else(downloads);
    own.unwrap_or_else(std::env::temp_dir)
}

/// What the folder for all that is in a ZIP file is called.
pub fn folder_name(file: &Path) -> OsString {
    let name = file.file_stem().unwrap_or_default().to_string_lossy();
    part(&name).map_or_else(|| "ZIP".into(), |name| OsString::from_wide(&name))
}

/// A new, empty folder for files that are only needed for a moment.
pub fn temporary() -> io::Result<PathBuf> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let all = temporary_folders();
    fs::create_dir_all(&all)?;
    loop {
        let number = NEXT.fetch_add(1, Relaxed);
        let folder = all.join(format!("{}-{number}", process::id()));
        match fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// Deletes such folders that are older than a day. A program may still use what is in the others.
pub fn tidy_up() {
    let Ok(all) = fs::read_dir(temporary_folders()) else {
        return;
    };
    for folder in all.flatten() {
        // Only what `temporary` made.
        let name = folder.file_name();
        let name = name.to_string_lossy();
        let is_ours = |(process, number): (&str, &str)| {
            process.parse::<u32>().is_ok() && number.parse::<usize>().is_ok()
        };
        if !name.split_once('-').is_some_and(is_ours) {
            continue;
        }
        let made = folder.metadata().and_then(|data| data.created());
        let age = made.map(|made| SystemTime::now().duration_since(made).unwrap_or_default());
        if age.is_ok_and(|age| age > Duration::from_secs(24 * 60 * 60)) {
            let _ = fs::remove_dir_all(folder.path());
        }
    }
}

/// What a byte does to the checksum when this many others come after it.
const TABLES: [[u32; 256]; 16] = {
    let mut tables = [[0; 256]; 16];
    let mut byte = 0;
    while byte < 256 {
        let mut sum = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            sum = (sum >> 1) ^ ((sum & 1) * 0xEDB8_8320);
            bit += 1;
        }
        tables[0][byte] = sum;
        byte += 1;
    }
    let mut table = 1;
    while table < 16 {
        let mut byte = 0;
        while byte < 256 {
            let before: u32 = tables[table - 1][byte];
            tables[table][byte] = before >> 8 ^ tables[0][(before & 0xFF) as usize];
            byte += 1;
        }
        table += 1;
    }
    tables
};

/// The checksum of ZIP files, CRC-32, of what came before and these bytes.
pub fn crc(before: u32, bytes: &[u8]) -> u32 {
    let mut sum = !before;
    let (blocks, rest) = bytes.as_chunks::<16>();
    for block in blocks {
        let mut block = *block;
        for (byte, sum) in block.iter_mut().zip(sum.to_le_bytes()) {
            *byte ^= sum;
        }
        sum = 0;
        for (i, &byte) in block.iter().enumerate() {
            sum ^= TABLES[15 - i][byte as usize];
        }
    }
    for &byte in rest {
        sum = sum >> 8 ^ TABLES[0][(sum as u8 ^ byte) as usize];
    }
    !sum
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use miniz_oxide::deflate::compress_to_vec;

    /// Makes ZIP files, also ones that nobody should make.
    #[derive(Default)]
    struct Zip {
        bytes: Vec<u8>,
        list: Vec<u8>,
        count: u16,
    }

    struct File<'a> {
        name: &'a [u8],
        content: &'a [u8],
        method: u16,
        flags: u16,
        attributes: u32,
        extra: &'a [u8],
        /// What the list says about the size, if it lies.
        size: Option<u32>,
        crc: Option<u32>,
    }

    fn file<'a>(name: &'a str, content: &'a [u8]) -> File<'a> {
        File {
            name: name.as_bytes(),
            content,
            method: 8,
            flags: 0,
            attributes: 0,
            extra: &[],
            size: None,
            crc: None,
        }
    }

    impl Zip {
        fn add(&mut self, file: File) -> &mut Self {
            let packed = match file.method {
                8 => compress_to_vec(file.content, 6),
                _ => file.content.to_vec(),
            };
            let offset = self.bytes.len() as u32;
            let mut both = Vec::new();
            both.extend(20u16.to_le_bytes());
            both.extend(file.flags.to_le_bytes());
            both.extend(file.method.to_le_bytes());
            // The 5th of March 2024, 13:45:30.
            both.extend((13u16 << 11 | 45 << 5 | 15).to_le_bytes());
            both.extend((44u16 << 9 | 3 << 5 | 5).to_le_bytes());
            both.extend(file.crc.unwrap_or(crc(0, file.content)).to_le_bytes());
            both.extend((packed.len() as u32).to_le_bytes());
            let size = file.size.unwrap_or(file.content.len() as u32);
            both.extend(size.to_le_bytes());
            both.extend((file.name.len() as u16).to_le_bytes());

            self.bytes.extend(b"PK\x03\x04");
            self.bytes.extend(&both);
            self.bytes.extend(3u16.to_le_bytes());
            self.bytes.extend(file.name);
            self.bytes.extend(b"xyz");
            self.bytes.extend(packed);

            self.list.extend(b"PK\x01\x02\x14\x00");
            self.list.extend(both);
            self.list.extend((file.extra.len() as u16).to_le_bytes());
            self.list.extend([0; 6]);
            self.list.extend(file.attributes.to_le_bytes());
            self.list.extend(offset.to_le_bytes());
            self.list.extend(file.name);
            self.list.extend(file.extra);
            self.count += 1;
            self
        }

        /// The whole file, with something in front and a remark at the end.
        fn finish(&self, before: &[u8], remark: &[u8]) -> Vec<u8> {
            let mut all = [before, &self.bytes, &self.list].concat();
            all.extend(b"PK\x05\x06\0\0\0\0");
            all.extend([self.count.to_le_bytes(), self.count.to_le_bytes()].concat());
            all.extend((self.list.len() as u32).to_le_bytes());
            all.extend((self.bytes.len() as u32).to_le_bytes());
            all.extend((remark.len() as u16).to_le_bytes());
            all.extend(remark);
            all
        }
    }

    /// A ZIP file with these names and contents.
    pub fn zip(files: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = Zip::default();
        for (name, content) in files {
            zip.add(file(name, content.as_bytes()));
        }
        zip.finish(b"", b"")
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("ariadne-zip-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn open(folder: &Path, bytes: &[u8]) -> io::Result<Archive> {
        let path = folder.join("a.zip");
        fs::write(&path, bytes)?;
        Archive::read(&path, (0, 0))
    }

    /// All paths in it.
    fn paths(archive: &Archive) -> Vec<String> {
        let name = |number| {
            let path = archive.whole_path(number);
            let inner = path.strip_prefix(&archive.path).unwrap();
            inner.to_string_lossy().into_owned()
        };
        (1..archive.items.len() as u32).map(name).collect()
    }

    fn unpack(archive: &Archive, to: &Path) -> Unpacked {
        fs::create_dir_all(to).unwrap();
        let all = archive.inside(0);
        let all = all.map(|number| (number, to.join(archive.file_name(number))));
        archive.unpack(all.collect(), |_, _| true)
    }

    #[test]
    fn everything_comes_out_as_it_went_in() {
        let folder = folder("all");
        // More than one thread reads or writes at once, and hard to pack or easy to pack.
        let mut random = 1u32;
        let mut noise = || {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (random >> 24) as u8
        };
        let noise: Vec<u8> = (0..ROOM * 3 + 77).map(|_| noise()).collect();
        let text = b"Ariadne gave him a thread. ".repeat(80_000);
        let exact = vec![7; ROOM];
        let mut zip = Zip::default();
        zip.add(file("docs/", b""))
            .add(file("docs/text.txt", &text))
            .add(file("docs/deep/er/noise.bin", &noise))
            .add(File {
                method: 0,
                ..file("stored.bin", &noise)
            })
            .add(file("exact", &exact))
            .add(File {
                method: 0,
                ..file("empty", b"")
            })
            .add(file("empty too", b""));
        for (i, before) in [&b""[..], b"MZ this is a program"].into_iter().enumerate() {
            let archive = open(
                &folder,
                &zip.finish(before, b"a remark PK\x05\x06 with a trap"),
            );
            let archive = archive.unwrap();
            assert_eq!(paths(&archive).len(), 9);
            let to = folder.join(i.to_string());
            let mut last = (0, 0);
            fs::create_dir(&to).unwrap();
            let all = archive.inside(0);
            let all = all.map(|number| (number, to.join(archive.file_name(number))));
            let result = archive.unpack(all.collect(), |done, all| {
                assert!(done >= last.0 && done <= all);
                last = (done, all);
                true
            });
            assert!(result.error.is_none() && result.left.is_empty());
            for (name, content) in [
                ("docs/text.txt", &text[..]),
                ("docs/deep/er/noise.bin", &noise),
                ("stored.bin", &noise),
                ("exact", &exact),
                ("empty", b""),
                ("empty too", b""),
            ] {
                assert!(fs::read(to.join(name)).unwrap() == content, "{name}");
            }
        }
        // Only a part of it, under another name.
        let archive = Archive::read(&folder.join("a.zip"), (0, 0)).unwrap();
        let deep = archive.find(Path::new(r"DOCS\deep")).unwrap();
        let to = folder.join("part");
        assert!(
            archive
                .unpack(vec![(deep, to.clone())], |_, _| true)
                .error
                .is_none()
        );
        assert_eq!(fs::read_dir(&to).unwrap().count(), 1);
        assert!(fs::read(to.join("er/noise.bin")).unwrap() == noise);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn no_name_leads_out_of_the_folder() {
        let folder = folder("names");
        let mut zip = Zip::default();
        for name in [
            "../../up.txt",
            r"..\..\back.txt",
            "/root.txt",
            r"C:\Windows\drive.txt",
            r"\\server\share\net.txt",
            "a/../../b.txt",
            "stream.txt:hidden",
            "NUL",
            "com1.txt",
            "dots...",
            "  ",
            "..",
            "a?b*c.txt",
        ] {
            zip.add(file(name, name.as_bytes()));
        }
        let archive = open(&folder, &zip.finish(b"", b"")).unwrap();
        let names = paths(&archive);
        for name in [
            "up.txt",
            "back.txt",
            "root.txt",
            r"C_\Windows\drive.txt",
            r"server\share\net.txt",
            r"a\b.txt",
            "stream.txt_hidden",
            "_NUL",
            "_com1.txt",
            "dots",
            "_",
            "a_b_c.txt",
        ] {
            assert!(
                names.iter().any(|there| there == name),
                "{name} in {names:?}"
            );
        }
        let to = folder.join("x").join("to");
        let result = unpack(&archive, &to);
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(fs::read(to.join("up.txt")).unwrap(), b"../../up.txt");
        // Nothing is beside it, only the file itself and the folder.
        assert_eq!(fs::read_dir(folder.join("x")).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn names_that_windows_cannot_tell_apart_get_a_number() {
        let folder = folder("same");
        let mut zip = Zip::default();
        zip.add(file("Read.me", b"1"))
            .add(file("read.ME", b"2"))
            .add(file("data", b"3"))
            .add(file("data/x", b"4"))
            .add(file("DATA/y", b"5"));
        let archive = open(&folder, &zip.finish(b"", b"")).unwrap();
        let names = ["Read.me", "read.ME (2)", "data", "data (2)", r"data (2)\x"];
        assert_eq!(paths(&archive)[..5], names);
        assert!(unpack(&archive, &folder.join("to")).error.is_none());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn names_in_all_kinds_of_letters() {
        let folder = folder("letters");
        let unicode = "Übergröße 日本.txt";
        let mut extra = b"up\x00\x00\x01".to_vec();
        extra.extend(crc(0, b"plain.txt").to_le_bytes());
        extra.extend("Straße.txt".as_bytes());
        extra[2] = extra.len() as u8 - 4;
        let mut zip = Zip::default();
        zip.add(File {
            flags: 0x800,
            ..file(unicode, b"")
        })
        // The same without saying that it is Unicode.
        .add(file("ä.txt", b""))
        .add(File {
            extra: &extra,
            ..file("plain.txt", b"")
        })
        // As DOS wrote it, in the letters of this PC.
        .add(File {
            name: b"\x81ber.txt",
            ..file("", b"")
        });
        let archive = open(&folder, &zip.finish(b"", b"")).unwrap();
        let names = paths(&archive);
        assert_eq!(names[..3], [unicode, "ä.txt", "Straße.txt"]);
        assert!(names[3].ends_with("ber.txt") && names[3].chars().count() == 8);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn times_attributes_and_where_it_came_from() {
        let folder = folder("times");
        // 2001-09-09 01:46:40, as seconds since 1970.
        let extra = b"UT\x05\x00\x01\x00\xCA\x9A\x3B";
        let mut zip = Zip::default();
        zip.add(File {
            attributes: 2,
            ..file("dos.txt", b"1")
        })
        .add(File {
            extra,
            ..file("unix.txt", b"2")
        });
        let path = folder.join("a.zip");
        fs::write(&path, zip.finish(b"", b"")).unwrap();
        let note = b"[ZoneTransfer]\r\nZoneId=3\r\n";
        fs::write(folder.join("a.zip:Zone.Identifier"), note).unwrap();
        let archive = Archive::read(&path, (0, 0)).unwrap();
        let listing = archive.list(Path::new("")).unwrap();
        let mut date = Vec::new();
        crate::format::date(listing.entries[0].modified, &mut date);
        let date = String::from_utf16_lossy(&date);
        assert!(date.contains("13:45") || date.contains("1:45"), "{date}");
        assert!(listing.entries[0].is_hidden() && !listing.entries[1].is_hidden());

        let to = folder.join("to");
        assert!(unpack(&archive, &to).error.is_none());
        for (i, name) in ["dos.txt", "unix.txt"].into_iter().enumerate() {
            let data = fs::metadata(to.join(name)).unwrap();
            assert_eq!(data.last_write_time() as i64, listing.entries[i].modified);
            assert_eq!(data.file_attributes() & 2 != 0, i == 0);
            let zone = fs::read(to.join(format!("{name}:Zone.Identifier"))).unwrap();
            assert_eq!(zone, note);
        }
        let unix = fs::metadata(to.join("unix.txt"))
            .unwrap()
            .modified()
            .unwrap();
        let seconds = unix
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(seconds, 1_000_000_000);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_damaged_file_does_not_stay() {
        let folder = folder("bad");
        let text = b"All is well. ".repeat(1000);
        let mut zip = Zip::default();
        zip.add(File {
            crc: Some(1),
            ..file("sum", &text)
        })
        .add(File {
            size: Some(10),
            ..file("more", &text)
        })
        .add(File {
            size: Some(99_999),
            ..file("less", &text)
        })
        .add(file("good", &text))
        .add(File {
            flags: 1,
            ..file("secret", &text)
        })
        .add(File {
            method: 14,
            ..file("rare", &text)
        });
        let archive = open(&folder, &zip.finish(b"", b"")).unwrap();
        let to = folder.join("to");
        let result = unpack(&archive, &to);
        assert!(result.error.is_some());
        let left: Vec<_> = result
            .left
            .iter()
            .map(|(_, to)| to.file_name().unwrap())
            .collect();
        assert_eq!(left, ["secret", "rare"]);
        assert_eq!(result.left[0].0, folder.join(r"a.zip\secret"));
        let there: Vec<_> = fs::read_dir(&to)
            .unwrap()
            .map(|file| file.unwrap().file_name())
            .collect();
        assert_eq!(there, ["good"]);

        // What is there stays as it is.
        let result = archive.unpack(vec![(4, to.join("good"))], |_, _| true);
        assert!(result.error.is_some());
        assert!(fs::read(to.join("good")).unwrap() == text);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn whatever_is_in_a_file_nothing_breaks() {
        let folder = folder("junk");
        let text = b"Round and round it goes. ".repeat(50);
        let extra = b"\x01\x00\x08\x00\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF";
        let mut zip = Zip::default();
        zip.add(file("a/b.txt", &text))
            .add(File {
                method: 0,
                ..file("c.txt", &text)
            })
            .add(File {
                size: Some(u32::MAX),
                extra,
                ..file("huge", b"x")
            });
        let good = zip.finish(b"", b"");
        for bad in [
            &b""[..],
            b"PK\x05\x06",
            b"This is a text.",
            &good[..good.len() - 30],
        ] {
            assert!(open(&folder, bad).is_err());
        }
        assert!(paths(&open(&folder, &Zip::default().finish(b"", b"")).unwrap()).is_empty());
        let mut random = 1u64;
        for round in 0..1500 {
            let mut bytes = good.clone();
            for _ in 0..round % 4 + 1 {
                random = random
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695);
                let at = (random >> 33) as usize % bytes.len();
                let kinds = [0, 0xFF, (random >> 25) as u8];
                bytes[at] = kinds[(random >> 20) as usize % 3];
            }
            if let Ok(archive) = open(&folder, &bytes)
                && round % 5 == 0
            {
                let to = folder.join("to");
                unpack(&archive, &to);
                fs::remove_dir_all(to).unwrap();
            }
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn it_can_be_stopped() {
        let folder = folder("stop");
        let zeros = vec![0; 40_000_000];
        let mut zip = Zip::default();
        zip.add(file("zeros", &zeros));
        let archive = open(&folder, &zip.finish(b"", b"")).unwrap();
        let to = folder.join("zeros");
        let result = archive.unpack(vec![(1, to.clone())], |_, _| false);
        assert!(result.stopped && result.error.is_none());
        // Either it was done already, or nothing is left of it.
        assert!(fs::metadata(&to).map_or(true, |data| data.len() == zeros.len() as u64));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn looking_for_a_name_and_for_a_path() {
        let folder = folder("find");
        let mut zip = Zip::default();
        zip.add(file("one/apple.txt", b""))
            .add(file("one/two/Apples/pear", b""))
            .add(file("three/apple", b""));
        let archive = open(&folder, &zip.finish(b"", b"")).unwrap();
        let count = |inner: &str| {
            let found = archive.search(Path::new(inner), &Query::new("apple"));
            found.entries.len()
        };
        assert_eq!(
            (count(""), count("one"), count("three"), count("no")),
            (3, 2, 1, 0)
        );
        assert_eq!(archive.list(Path::new("ONE")).unwrap().entries.len(), 2);
        assert!(archive.list(Path::new("one/apple.txt")).is_err());
        assert!(archive.list(Path::new("four")).is_err());

        let path = folder.join("a.zip");
        assert_eq!(split(&path.join("one")), Some((path.clone(), "one".into())));
        assert_eq!(split(&path), Some((path, "".into())));
        fs::create_dir(folder.join("b.zip")).unwrap();
        assert_eq!(split(&folder.join("b.zip").join("one")), None);
        assert_eq!(split(&folder), None);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn what_is_only_there_for_a_moment_goes_after_a_day() {
        let (old, new) = (temporary().unwrap(), temporary().unwrap());
        for folder in [&old, &new] {
            fs::create_dir(folder.join("sub")).unwrap();
            // Nobody can change these, but they still go.
            let file = folder.join("sub").join("a.txt");
            fs::write(&file, "a").unwrap();
            let mut rights = fs::metadata(&file).unwrap().permissions();
            rights.set_readonly(true);
            fs::set_permissions(&file, rights).unwrap();
        }
        let yesterday = SystemTime::now() - Duration::from_secs(25 * 60 * 60);
        let times = fs::FileTimes::new();
        let times = std::os::windows::fs::FileTimesExt::set_created(times, yesterday);
        let mut options = fs::OpenOptions::new();
        std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0200_0000);
        options
            .write(true)
            .open(&old)
            .unwrap()
            .set_times(times)
            .unwrap();
        let other = temporary_folders().join("something else");
        fs::create_dir_all(&other).unwrap();
        tidy_up();
        assert!(!old.exists() && new.exists() && other.exists());
        fs::remove_dir_all(new).unwrap();
        fs::remove_dir(other).unwrap();
    }

    #[test]
    fn the_checksum_is_the_one_everybody_uses() {
        assert_eq!(crc(0, b"123456789"), 0xCBF4_3926);
        let text = b"The quick brown fox jumps over the lazy dog";
        assert_eq!(crc(0, text), 0x414F_A339);
        for at in 0..text.len() {
            assert_eq!(crc(crc(0, &text[..at]), &text[at..]), 0x414F_A339);
        }
    }
}
