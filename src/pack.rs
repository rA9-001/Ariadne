//! Makes ZIP files.
//!
//! Every file is cut into blocks that are packed on their own, so several threads can work on one
//! large file just as well as on many small ones. They are written in the order of the files, and
//! nobody packs so far ahead that much has to wait in memory.

use crate::{
    archive::{self, crc},
    listing::{self, verbatim},
    loc::Key,
    ops::Outcome,
    unpack::{self, Progress},
};
use miniz_oxide::deflate::core::{
    CompressorOxide, TDEFLFlush, TDEFLStatus, compress, create_comp_flags_from_zip_params,
};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    fs::{self, File},
    io,
    os::windows::{
        ffi::OsStringExt,
        fs::{FileExt, MetadataExt},
    },
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};
use windows::Win32::{
    Foundation::FILETIME,
    Storage::FileSystem::*,
    System::{Time::*, WindowsProgramming::FileTimeToDosDateTime},
};

/// How much is packed at once. Larger blocks would hardly make the file smaller.
const BLOCK: usize = 1 << 20;
/// Few files are small enough for more threads than this to be of use.
const THREADS: usize = 16;
/// How many blocks may be finished before the one that is written next.
const AHEAD: usize = 2 * THREADS;
/// Opening a file takes as long as reading this much of it.
const EACH: u64 = 64 * 1024;
/// How well: 1 is fast, 9 is small.
const LEVEL: i32 = 6;
/// From here on, a size needs more than 32 bits. Packing can make a file a little larger.
const LARGE: u64 = 0xFF00_0000;
/// The largest number of 32 bits says that the real one is somewhere else.
const ELSEWHERE: u32 = u32::MAX;

/// A file or folder that goes into the ZIP file.
struct Source {
    path: PathBuf,
    /// What it is called in there. Folders end with a slash.
    name: String,
    size: u64,
    modified: i64,
    attributes: u32,
    /// Whether packing would not make it smaller. Only found out for large files.
    is_dense: OnceLock<bool>,
}

impl Source {
    fn is_folder(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    }

    fn blocks(&self) -> u64 {
        self.size.div_ceil(BLOCK as u64).max(1)
    }

    fn is_large(&self) -> bool {
        self.size >= LARGE
    }
}

/// Puts these files and folders into a new ZIP file in the folder `to`.
pub fn pack(from: Vec<PathBuf>, to: &Path) -> Outcome {
    let name = name(&from, to);
    let direct = unpack::can_write(to);
    let folder = if direct {
        Ok(to.to_path_buf())
    } else {
        archive::temporary()
    };
    let folder = match folder {
        Ok(folder) => folder,
        Err(error) => return unpack::failed(error),
    };
    let file = free(&folder, &name);
    let mut progress = Progress::new(Key::Packing, format!("{name}.zip"));
    let result = write(&from, &file, |done, all| progress.report(done, all));
    drop(progress);
    let new = match result {
        Ok(true) => vec![file],
        Ok(false) => Vec::new(),
        Err((path, error)) => {
            let name = path.file_name().unwrap_or(path.as_os_str());
            let text = format!("{}: {}", name.to_string_lossy(), crate::explain(&error));
            return Outcome {
                error: Some(text),
                ..Default::default()
            };
        }
    };
    if direct {
        return Outcome {
            rename: true,
            ..Outcome::created(new)
        };
    }
    // Windows asks for the rights to put it there.
    let outcome = unpack::hand_over(new, to);
    let _ = fs::remove_dir_all(folder);
    outcome
}

/// What to call it, without the ending: like what is in it, or like the folder around that.
fn name(from: &[PathBuf], to: &Path) -> String {
    let own = from.first().map(|path| {
        let name = path.file_stem().filter(|_| !path.is_dir());
        name.or(path.file_name()).unwrap_or_default()
    });
    let around = to.file_name().filter(|_| from.len() > 1);
    let name = around.or(own).unwrap_or_default();
    name.to_string_lossy().into_owned()
}

fn free(folder: &Path, name: &str) -> PathBuf {
    let numbered = (2..).map(|i| format!("{name} ({i}).zip"));
    let mut names = std::iter::once(format!("{name}.zip")).chain(numbered);
    let is_free = |path: &PathBuf| fs::symlink_metadata(verbatim(path).to_os_string()).is_err();
    names
        .by_ref()
        .map(|name| folder.join(name))
        .find(is_free)
        .unwrap_or_default()
}

/// Finds everything that belongs into it, each folder in front of what is in it.
fn sources(from: &[PathBuf]) -> Result<Vec<Source>, (PathBuf, io::Error)> {
    let all: HashSet<&Path> = from.iter().map(PathBuf::as_path).collect();
    let is_inside = |path: &&PathBuf| !path.ancestors().skip(1).any(|at| all.contains(at));
    let (mut sources, mut taken, mut buffer) = (Vec::new(), HashSet::new(), listing::buffer());
    for path in from.iter().filter(is_inside) {
        let data = fs::metadata(verbatim(path).to_os_string());
        let data = data.map_err(|error| (path.clone(), error))?;
        let name = path.file_name().unwrap_or(path.as_os_str());
        let name = unpack::free(name, &mut taken);
        let first = sources.len();
        sources.push(Source {
            path: path.clone(),
            name: name.to_string_lossy().into_owned(),
            size: if data.is_dir() { 0 } else { data.len() },
            modified: data.last_write_time() as i64,
            attributes: data.file_attributes(),
            is_dense: OnceLock::new(),
        });
        // What is found in a folder is put at the end, and looked at later.
        let mut at = first;
        while at < sources.len() {
            if sources[at].is_folder() {
                sources[at].name.push('/');
                let (folder, name) = (sources[at].path.clone(), sources[at].name.clone());
                let mut each = |raw: &listing::Raw| {
                    // A link to another folder could lead back to this one.
                    if raw.is_dots() || raw.is_link() && raw.is_folder() {
                        return;
                    }
                    let own = OsString::from_wide(raw.name);
                    let path = folder.join(&own);
                    let mut size = if raw.is_folder() { 0 } else { raw.size };
                    if raw.is_link() {
                        let data = fs::metadata(verbatim(&path).to_os_string());
                        size = data.map_or(0, |data| data.len());
                    }
                    sources.push(Source {
                        name: format!("{name}{}", own.to_string_lossy()),
                        path,
                        size,
                        modified: raw.modified,
                        attributes: raw.attributes,
                        is_dense: OnceLock::new(),
                    });
                };
                listing::open(&folder)
                    .and_then(|open| listing::read(&open, false, &mut buffer, &mut each))
                    .map_err(|error| (folder.clone(), error))?;
            }
            at += 1;
        }
    }
    Ok(sources)
}

/// Returns whether nobody stopped it. If it did not work out, there is no file, and the error comes
/// with the path that caused it.
fn write(
    from: &[PathBuf],
    to: &Path,
    mut watch: impl FnMut(u64, u64) -> bool,
) -> Result<bool, (PathBuf, io::Error)> {
    let sources = sources(from)?;
    let whole = |error| (to.to_path_buf(), error);
    let verbatim_to = verbatim(to).to_os_string();
    let mut options = File::options();
    // Nobody can read it before it is complete, but the list can show it.
    let file = options.read(true).write(true).create_new(true);
    let file = file.open(&verbatim_to).map_err(whole)?;

    let blocks = sources.iter().zip(0..).flat_map(|(source, number)| {
        let blocks = 0..source.blocks();
        blocks.map(move |block| (number, block as u32))
    });
    let blocks: Vec<(u32, u32)> = blocks.collect();
    let sizes = sources.iter().map(|source| source.size + EACH);
    let all = sizes.fold(0, u64::saturating_add);
    let cores = thread::available_parallelism().map_or(4, |cores| cores.get());
    let threads = cores.min(THREADS).min(blocks.len()).max(1);
    let work = Work {
        sources,
        blocks,
        next: AtomicUsize::new(0),
        done: AtomicU64::new(0),
        stop: AtomicBool::new(false),
        to: to.into(),
        out: Mutex::new(Out::new(file)),
        written: Condvar::new(),
        error: Mutex::new(None),
    };
    let running = AtomicUsize::new(threads);
    let (me, mut stopped) = (thread::current(), false);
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
            if !stopped && !watch(work.done.load(Relaxed), all) {
                stopped = true;
                work.end();
            }
        }
    });
    let mut out = work.out.into_inner().unwrap();
    let error = work.error.into_inner().unwrap();
    let error = error.or_else(|| {
        let end = (!stopped).then(|| out.finish())?;
        end.err().map(whole)
    });
    drop(out);
    if stopped || error.is_some() {
        let _ = fs::remove_file(verbatim_to);
    }
    error.map_or(Ok(!stopped), Err)
}

/// A block that is ready to be written.
struct Packed {
    bytes: Vec<u8>,
    /// Packed at all, and not only copied.
    is_packed: bool,
    crc: u32,
    size: u64,
}

/// What the threads share.
struct Work {
    sources: Vec<Source>,
    /// A source, and which part of it.
    blocks: Vec<(u32, u32)>,
    next: AtomicUsize,
    done: AtomicU64,
    stop: AtomicBool,
    /// The ZIP file.
    to: PathBuf,
    out: Mutex<Out>,
    written: Condvar,
    error: Mutex<Option<(PathBuf, io::Error)>>,
}

/// What each thread has for itself.
struct Tools {
    /// The file that was read last. The next block is often in there as well.
    file: Option<(u32, File)>,
    input: Vec<u8>,
    state: Box<CompressorOxide>,
}

impl Work {
    fn end(&self) {
        self.stop.store(true, Relaxed);
        // Whoever waits holds this while looking whether it is over.
        drop(self.out.lock());
        self.written.notify_all();
    }

    fn failed(&self, path: &Path, error: io::Error) {
        let mut first = self.error.lock().unwrap();
        first.get_or_insert((path.into(), error));
        drop(first);
        self.end();
    }

    fn run(&self) {
        let flags = create_comp_flags_from_zip_params(LEVEL, 0, 0);
        let mut tools = Tools {
            file: None,
            input: Vec::new(),
            state: Box::new(CompressorOxide::new(flags)),
        };
        loop {
            let number = self.next.fetch_add(1, Relaxed);
            let Some(&(source, block)) = self.blocks.get(number) else {
                return;
            };
            let mut out = self.out.lock().unwrap();
            while number >= out.next + AHEAD && !self.stop.load(Relaxed) {
                out = self.written.wait(out).unwrap();
            }
            drop(out);
            if self.stop.load(Relaxed) {
                return;
            }
            let about = &self.sources[source as usize];
            let packed = match tools.pack(about, source, block) {
                Ok(packed) => packed,
                Err(error) => return self.failed(&about.path, error),
            };
            let size = packed.size + if block == 0 { EACH } else { 0 };
            let mut out = self.out.lock().unwrap();
            out.waiting.insert(number, packed);
            // Whoever has the next one writes all that can be written now.
            while let Some(packed) = out.ready() {
                let (source, block) = self.blocks[out.next];
                let about = &self.sources[source as usize];
                if let Err(error) = out.add(about, block as u64, packed) {
                    drop(out);
                    return self.failed(&self.to, error);
                }
                out.next += 1;
            }
            drop(out);
            self.written.notify_all();
            self.done.fetch_add(size, Relaxed);
        }
    }
}

impl Tools {
    fn pack(&mut self, source: &Source, number: u32, block: u32) -> io::Result<Packed> {
        let mut packed = Packed {
            bytes: Vec::new(),
            is_packed: false,
            crc: 0,
            size: 0,
        };
        if source.is_folder() {
            return Ok(packed);
        }
        if self.file.as_ref().is_none_or(|(open, _)| *open != number) {
            let file = File::open(verbatim(&source.path).to_os_string())?;
            self.file = Some((number, file));
        }
        if source.size == 0 {
            return Ok(packed);
        }
        let several = source.blocks() > 1;
        if several && source.is_dense.get().is_none() {
            // The beginning alone is often unlike the rest.
            self.read(source.size / 2, EACH as usize)?;
            let small = self.squeeze(true).len();
            // Another thread may have found out the same.
            let _ = source.is_dense.set(small * 100 > self.input.len() * 98);
        }
        let at = block as u64 * BLOCK as u64;
        // If the file grows in the meantime, only what was there counts.
        self.read(at, (source.size - at).min(BLOCK as u64) as usize)?;
        packed.crc = crc(0, &self.input);
        packed.size = self.input.len() as u64;
        if source.is_dense.get() != Some(&true) {
            packed.bytes = self.squeeze(block as u64 + 1 == source.blocks());
            // All blocks of a file have to be of the same kind.
            packed.is_packed = several || packed.bytes.len() < self.input.len();
        }
        if !packed.is_packed {
            packed.bytes = self.input.clone();
        }
        Ok(packed)
    }

    /// Reads so much, or up to the end of the file.
    fn read(&mut self, at: u64, length: usize) -> io::Result<()> {
        let Some((_, file)) = &self.file else {
            return Ok(());
        };
        self.input.resize(length, 0);
        let count = archive::read_at(file, &mut self.input, at)?;
        self.input.truncate(count);
        Ok(())
    }

    /// Packs what was read. Only behind the `last` block nothing can follow.
    fn squeeze(&mut self, last: bool) -> Vec<u8> {
        let flush = if last {
            TDEFLFlush::Finish
        } else {
            TDEFLFlush::Sync
        };
        self.state.reset();
        let mut bytes = vec![0; self.input.len() / 2 + 256];
        let (mut from, mut to) = (0, 0);
        loop {
            let input = &self.input[from..];
            let (status, read, written) = compress(&mut self.state, input, &mut bytes[to..], flush);
            (from, to) = (from + read, to + written);
            // With room to spare, there was nothing more to write.
            let is_done = match status {
                TDEFLStatus::Okay => from == self.input.len() && to < bytes.len(),
                _ => true,
            };
            if is_done {
                break;
            }
            bytes.resize(bytes.len() * 2, 0);
        }
        bytes.truncate(to);
        bytes.shrink_to_fit();
        bytes
    }
}

/// The ZIP file, as far as it is written.
struct Out {
    file: File,
    /// What is not in the file yet, and where it belongs.
    buffer: Vec<u8>,
    start: u64,
    /// The number of the next block.
    next: usize,
    waiting: BTreeMap<usize, Packed>,
    /// The list of everything in it, which comes at the end.
    list: Vec<u8>,
    count: u64,
    /// The file that is being written: where it begins, and what is known about it so far.
    offset: u64,
    crc: u32,
    packed: u64,
    size: u64,
}

impl Out {
    fn new(file: File) -> Self {
        Self {
            file,
            buffer: Vec::new(),
            start: 0,
            next: 0,
            waiting: BTreeMap::new(),
            list: Vec::new(),
            count: 0,
            offset: 0,
            crc: 0,
            packed: 0,
            size: 0,
        }
    }

    /// The next block, if it is finished.
    fn ready(&mut self) -> Option<Packed> {
        self.waiting.remove(&self.next)
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() >= BLOCK {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        write_at(&self.file, &self.buffer, self.start)?;
        self.start += self.buffer.len() as u64;
        self.buffer.clear();
        Ok(())
    }

    /// Writes over something that was a placeholder until now.
    fn correct(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
        // Either all of the beginning of a file is still here, or nothing.
        match at.checked_sub(self.start) {
            Some(at) => self.buffer[at as usize..][..bytes.len()].copy_from_slice(bytes),
            None => write_at(&self.file, bytes, at)?,
        }
        Ok(())
    }

    fn add(&mut self, source: &Source, block: u64, packed: Packed) -> io::Result<()> {
        let method = if packed.is_packed { 8 } else { 0 };
        if block == 0 {
            self.offset = self.start + self.buffer.len() as u64;
            (self.crc, self.packed, self.size) = (0, 0, 0);
            let mut begin = b"PK\x03\x04".to_vec();
            begin.extend(self.about(source, method));
            begin.extend(extra(source, source.is_large().then_some([0; 2]), None));
            begin.splice(28..28, {
                let length = (begin.len() - 28 - source.name.len()) as u16;
                length.to_le_bytes()
            });
            self.put(&begin)?;
        }
        self.crc = join(self.crc, packed.crc, packed.size);
        self.packed += packed.bytes.len() as u64;
        self.size += packed.size;
        self.put(&packed.bytes)?;
        if block + 1 < source.blocks() {
            return Ok(());
        }

        let about = self.about(source, method);
        self.correct(self.offset + 4, &about[..22])?;
        if source.is_large() {
            let sizes = [self.size.to_le_bytes(), self.packed.to_le_bytes()].concat();
            let at = self.offset + 30 + source.name.len() as u64 + 4;
            self.correct(at, &sizes)?;
        }
        let far = (self.offset >= ELSEWHERE as u64).then_some(self.offset);
        let sizes = source.is_large().then_some([self.size, self.packed]);
        let extra = extra(source, sizes, far);
        let list = &mut self.list;
        // Made by: DOS, whose attributes these are.
        list.extend(b"PK\x01\x02\x2D\x00");
        list.extend(&about[..24]);
        list.extend((extra.len() as u16).to_le_bytes());
        list.extend([0; 6]);
        list.extend((source.attributes & 0x37).to_le_bytes());
        let offset = far.map_or(self.offset as u32, |_| ELSEWHERE);
        list.extend(offset.to_le_bytes());
        list.extend(source.name.as_bytes());
        list.extend(extra);
        self.count += 1;
        Ok(())
    }

    /// What is said about a file in front of it, and in the list again.
    fn about(&self, source: &Source, method: u16) -> Vec<u8> {
        let (day, time) = dos(source.modified);
        let size = |size: u64| {
            if source.is_large() {
                ELSEWHERE
            } else {
                size as u32
            }
        };
        let needs: u16 = if source.is_large() { 45 } else { 20 };
        let mut about = Vec::new();
        // The name is in UTF-8.
        for number in [needs, 0x800, method, time, day] {
            about.extend(number.to_le_bytes());
        }
        for number in [self.crc, size(self.packed), size(self.size)] {
            about.extend(number.to_le_bytes());
        }
        about.extend((source.name.len() as u16).to_le_bytes());
        about.extend(source.name.as_bytes());
        about
    }

    fn finish(&mut self) -> io::Result<()> {
        let (start, list) = (
            self.start + self.buffer.len() as u64,
            std::mem::take(&mut self.list),
        );
        self.put(&list)?;
        let (length, count) = (list.len() as u64, self.count);
        let is_large = count >= 0xFFFF || start + length >= ELSEWHERE as u64;
        let mut end = Vec::new();
        if is_large {
            end.extend(b"PK\x06\x06");
            end.extend(44u64.to_le_bytes());
            end.extend([45, 0, 45, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            for number in [count, count, length, start, start + length] {
                // The last one belongs to the note that says where all this is.
                if end.len() == 56 {
                    end.extend(b"PK\x06\x07\0\0\0\0");
                }
                end.extend(number.to_le_bytes());
            }
            end.extend(1u32.to_le_bytes());
        }
        end.extend(b"PK\x05\x06\0\0\0\0");
        let count = (count.min(0xFFFF) as u16).to_le_bytes();
        end.extend([count, count].concat());
        for number in [length, start] {
            let number = if is_large { ELSEWHERE } else { number as u32 };
            end.extend(number.to_le_bytes());
        }
        end.extend([0; 2]);
        self.put(&end)?;
        self.flush()
    }
}

/// What does not fit into the fixed part: large numbers, and the time in seconds since 1970, which
/// is right in every time zone.
fn extra(source: &Source, sizes: Option<[u64; 2]>, offset: Option<u64>) -> Vec<u8> {
    let mut extra = Vec::new();
    let numbers = sizes.iter().flatten().chain(&offset);
    let numbers: Vec<u8> = numbers.flat_map(|number| number.to_le_bytes()).collect();
    if !numbers.is_empty() {
        extra.extend(1u16.to_le_bytes());
        extra.extend((numbers.len() as u16).to_le_bytes());
        extra.extend(numbers);
    }
    let seconds = source.modified / 10_000_000 - 11_644_473_600;
    if let Ok(seconds) = i32::try_from(seconds) {
        extra.extend([0x55, 0x54, 5, 0, 1]);
        extra.extend(seconds.to_le_bytes());
    }
    extra
}

/// Day and time the way DOS wrote them, in the time zone of this PC.
fn dos(time: i64) -> (u16, u16) {
    let time = FILETIME {
        dwLowDateTime: time as u32,
        dwHighDateTime: (time >> 32) as u32,
    };
    let (mut utc, mut here, mut local) = Default::default();
    let (mut day, mut clock) = (0, 0);
    let all = unsafe {
        FileTimeToSystemTime(&time, &mut utc)
            .and_then(|()| SystemTimeToTzSpecificLocalTime(None, &utc, &mut here))
            .and_then(|()| SystemTimeToFileTime(&here, &mut local))
            .and_then(|()| FileTimeToDosDateTime(&local, &mut day, &mut clock))
    };
    // DOS knows nothing before 1980.
    all.map_or((0x21, 0), |()| (day, clock))
}

fn write_at(file: &File, mut bytes: &[u8], mut at: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let count = file.seek_write(bytes, at)?;
        if count == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        (bytes, at) = (&bytes[count..], at + count as u64);
    }
    Ok(())
}

/// The checksum of two pieces one after the other. `length` is the one of the second.
fn join(first: u32, second: u32, length: u64) -> u32 {
    // Checksums are polynomials, and each bit that follows multiplies the first one by x.
    let times = |a: u32, mut b: u32| {
        let mut product = 0;
        for bit in (0..32).rev() {
            product ^= b * (a >> bit & 1);
            b = (b >> 1) ^ ((b & 1) * 0xEDB8_8320);
        }
        product
    };
    let (mut shifted, mut power) = (first, 1 << 30);
    let mut bits = length * 8;
    while bits > 0 {
        if bits & 1 != 0 {
            shifted = times(shifted, power);
        }
        power = times(power, power);
        bits >>= 1;
    }
    shifted ^ second
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::Archive;

    fn folder(name: &str) -> PathBuf {
        let folder = listing::long(std::env::temp_dir()).join(format!("ariadne-pack-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Text that can be packed, and is different everywhere.
    fn text(length: usize) -> Vec<u8> {
        let words = (0u32..).map(|i| format!("{} ", i.wrapping_mul(2_654_435_761) >> 12));
        words.flat_map(String::into_bytes).take(length).collect()
    }

    /// Nothing that could be packed.
    fn noise(length: usize) -> Vec<u8> {
        let mut state = 1u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        };
        (0..length).map(|_| next()).collect()
    }

    fn unpack(file: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        let archive = Archive::of(file).unwrap();
        let all = archive.inside(0);
        let all = all.map(|number| (number, to.join(archive.file_name(number))));
        let result = archive.unpack(all.collect(), |_, _| true);
        assert!(result.error.is_none() && result.left.is_empty());
    }

    fn compare(a: &Path, b: &Path) {
        let names = |folder: &Path| {
            let names = fs::read_dir(folder).unwrap();
            let mut names: Vec<_> = names.map(|entry| entry.unwrap().file_name()).collect();
            names.sort();
            names
        };
        assert_eq!(names(a), names(b));
        for name in names(a) {
            let (a, b) = (a.join(&name), b.join(&name));
            if a.is_dir() {
                compare(&a, &b);
                continue;
            }
            assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{a:?}");
            let time = |path: &Path| fs::metadata(path).unwrap().last_write_time() / 10_000_000;
            assert_eq!(time(&a), time(&b), "{a:?}");
        }
    }

    /// Some of everything, and what is special about a block of a file.
    fn fill(folder: &Path) {
        fs::create_dir_all(folder.join("sub").join("empty")).unwrap();
        for (name, content) in [
            ("empty.txt", Vec::new()),
            ("small – 日本.txt", b"Hello".to_vec()),
            ("one block.txt", text(BLOCK)),
            ("one more.txt", text(BLOCK + 1)),
            ("large.txt", text(BLOCK * 5 + 12_345)),
            ("dense.jpg", noise(BLOCK * 3 + 7)),
            ("dense and small", noise(5000)),
        ] {
            fs::write(folder.join(name), &content).unwrap();
            fs::write(folder.join("sub").join(name), &content).unwrap();
        }
        // Not dense in the middle, but at the end.
        let mixed = [text(BLOCK * 2), noise(BLOCK * 2)].concat();
        fs::write(folder.join("mixed"), mixed).unwrap();
    }

    #[test]
    fn everything_comes_out_as_it_went_in() {
        let root = folder("all");
        let from = root.join("from");
        fill(&from);
        for i in 0..500 {
            fs::write(from.join("sub").join(format!("{i}.txt")), text(i * 7)).unwrap();
        }
        let outcome = pack(vec![from.clone()], &root);
        let file = root.join("from.zip");
        assert_eq!((outcome.error, &outcome.new), (None, &vec![file.clone()]));
        assert!(outcome.rename);
        unpack(&file, &root.join("own"));
        compare(&from, &root.join("own").join("from"));

        // Windows can read it as well.
        let to = root.join("windows");
        fs::create_dir(&to).unwrap();
        let tar = std::process::Command::new(r"C:\Windows\System32\tar.exe")
            .args([std::ffi::OsStr::new("-xf"), file.as_os_str()])
            .args([std::ffi::OsStr::new("-C"), to.as_os_str()])
            .output();
        // It complains about names in Japanese, but goes on.
        tar.unwrap();
        for name in ["large.txt", "dense.jpg", "mixed", "one more.txt"] {
            let real = fs::read(from.join(name)).unwrap();
            assert!(fs::read(to.join("from").join(name)).unwrap() == real);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn several_files_are_called_like_their_folder_and_never_replace_anything() {
        let root = folder("several");
        let there = root.join("ariadne-pack-several.zip");
        fs::write(&there, "x").unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        for name in ["a.txt", "b.tar.gz", r"sub\a.txt", r"sub\c.txt"] {
            fs::write(root.join(name), name).unwrap();
        }
        let from = ["a.txt", "b.tar.gz", "sub", r"sub\c.txt"].map(|name| root.join(name));
        let outcome = pack(from.to_vec(), &root);
        assert_eq!(outcome.new, [root.join("ariadne-pack-several (2).zip")]);
        let archive = Archive::of(&outcome.new[0]).unwrap();
        // What is in a folder that is packed anyway is not packed twice.
        assert_eq!(archive.inside(0).count(), 3);

        // Search results can have the same name.
        let from = ["a.txt", r"sub\a.txt"].map(|name| root.join(name));
        let outcome = pack(from.to_vec(), &root.join("sub"));
        assert_eq!(outcome.new, [root.join(r"sub\sub.zip")]);
        let archive = Archive::of(&outcome.new[0]).unwrap();
        let names: Vec<_> = archive.inside(0).map(|i| archive.file_name(i)).collect();
        assert_eq!(names, ["a.txt", "a (2).txt"]);

        assert_eq!(name(&[root.join("b.tar.gz")], &root), "b.tar");
        assert_eq!(name(&[r"C:\a.b".into()], Path::new(r"C:\")), "a");
        assert_eq!(fs::read(&there).unwrap(), b"x");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nothing_is_left_when_it_is_stopped_or_goes_wrong() {
        let root = folder("stop");
        let (from, to) = (root.join("from"), root.join("x.zip"));
        fill(&from);
        assert!(matches!(
            write(std::slice::from_ref(&from), &to, |_, _| false),
            Ok(false)
        ));
        assert!(!to.exists());

        // Another program does not share this one.
        let mut options = File::options();
        let options = std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
        let busy = from.join("large.txt");
        let lock = options.read(true).open(&busy).unwrap();
        let outcome = pack(vec![from.clone()], &root);
        assert!(outcome.error.unwrap().starts_with("large.txt: "));
        assert!(outcome.new.is_empty() && !root.join("from.zip").exists());
        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_link_does_not_lead_in_circles() {
        let root = folder("link");
        let from = root.join("from");
        fs::create_dir(&from).unwrap();
        fs::write(from.join("a.txt"), "a").unwrap();
        let link = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([from.join("again"), from.clone()])
            .output();
        assert!(link.unwrap().status.success());
        let outcome = pack(vec![from.clone()], &root);
        let archive = Archive::of(&outcome.new[0]).unwrap();
        let folder = archive.find(Path::new("from")).unwrap();
        assert_eq!(archive.inside(folder).count(), 1);
        fs::remove_dir(from.join("again")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn large_numbers_are_where_they_belong() {
        let root = folder("large");
        let path = root.join("a.zip");
        let mut out = Out::new(File::create_new(&path).unwrap());
        let source = |name: &str, size| Source {
            path: PathBuf::new(),
            name: name.into(),
            size,
            modified: 133_000_000_000_000_000,
            attributes: 0,
            is_dense: OnceLock::new(),
        };
        let block = |bytes: &[u8]| Packed {
            bytes: bytes.to_vec(),
            is_packed: false,
            crc: crc(0, bytes),
            size: bytes.len() as u64,
        };
        // It says it is large, and then it is not. That way, nothing large has to be written.
        let large = source("large", LARGE);
        for i in 0..large.blocks() {
            out.add(&large, i, block(if i < 2 { b"abc" } else { b"" }))
                .unwrap();
        }
        // The second one begins behind 4 GB, where the file has a hole.
        out.flush().unwrap();
        use std::os::windows::io::AsRawHandle;
        let handle = windows::Win32::Foundation::HANDLE(out.file.as_raw_handle());
        let sparse = windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;
        let control = windows::Win32::System::IO::DeviceIoControl;
        unsafe { control(handle, sparse, None, 0, None, 0, Some(&mut 0), None) }.unwrap();
        out.start = 5 << 30;
        out.add(&source("far", 2), 0, block(b"xy")).unwrap();
        out.finish().unwrap();
        drop(out);
        unpack(&path, &root.join("to"));
        assert_eq!(fs::read(root.join("to").join("large")).unwrap(), b"abcabc");
        assert_eq!(fs::read(root.join("to").join("far")).unwrap(), b"xy");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checksums_can_be_joined() {
        let all = noise(70_000);
        for cut in [0, 1, 2, 255, 256, 4097, 65_536, 69_999, 70_000] {
            let (a, b) = all.split_at(cut);
            assert_eq!(join(crc(0, a), crc(0, b), b.len() as u64), crc(0, &all));
        }
    }

    /// Packs what `ARIADNE_FOLDER` names, and says how long it takes.
    #[test]
    #[ignore]
    fn speed_of_packing() {
        let from = PathBuf::from(std::env::var_os("ARIADNE_FOLDER").expect("no folder"));
        let to = folder("speed").join("x.zip");
        for _ in 0..5 {
            let started = std::time::Instant::now();
            assert!(matches!(
                write(std::slice::from_ref(&from), &to, |_, _| true),
                Ok(true)
            ));
            let took = started.elapsed().as_secs_f64();
            println!("{took:.3} s, {} bytes", fs::metadata(&to).unwrap().len());
            fs::remove_file(&to).unwrap();
        }
        fs::remove_dir_all(to.parent().unwrap()).unwrap();
    }
}
