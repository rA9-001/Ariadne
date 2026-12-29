//! Icons and small pictures of what is in files, fetched from Windows in the background.
//!
//! Every frame collects what it would have liked to show. That list replaces the one before it, so
//! after fast scrolling nobody loads icons that are long out of sight.

use crate::{
    event::{Event, Post},
    gfx::Image,
    listing::{Entry, Listing},
    loc,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, Once},
    thread,
};
use windows::{
    Win32::{
        Foundation::SIZE,
        Graphics::Gdi::*,
        Storage::FileSystem::*,
        System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        },
        UI::{Controls::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{Error, HSTRING, Result},
};

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Folder,
    /// All files with this extension, in lower case.
    Extension(Vec<u16>),
    /// A program, a link or a folder with an icon of its own.
    File(PathBuf),
    /// A drive, in twice the size.
    Drive(PathBuf),
    /// The network, in twice the size.
    Network,
    Server,
    Share,
    /// The icon of one of the first three, in three times the size.
    Large(Box<Key>),
    /// What a picture or a video looks like, and when it was changed. If the file is `away`, only
    /// a picture that is here already counts.
    Preview {
        path: PathBuf,
        modified: i64,
        away: bool,
    },
}

/// Files with something to see in them.
const PICTURES: [&str; 40] = [
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "webp", "heic", "heif", "avif", "tif",
    "tiff", "jxl", "jxr", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf", "psd", "mp4",
    "m4v", "mov", "mkv", "avi", "wmv", "webm", "mpg", "mpeg", "3gp", "mts", "m2ts", "ts", "flv",
    "ogv", "vob",
];

/// The largest preview, for a small icon of 16 pixels.
pub const PREVIEW: (i32, i32) = (136, 100);

/// Whether an entry is a picture or a video, going by its name.
pub fn is_picture(listing: &Listing, entry: &Entry) -> bool {
    let ending = listing.extension(entry);
    !entry.is_folder()
        && PICTURES.iter().any(|known| {
            let letters = ending.iter().map(|&letter| crate::query::lower(letter));
            known.len() == ending.len() && letters.eq(known.encode_utf16())
        })
}

pub struct Loaded {
    pub key: Key,
    pub image: Option<Image>,
    /// What Windows calls this type of file.
    pub kind: Vec<u16>,
    size: i32,
}

struct Slot {
    image: Option<Image>,
    kind: Vec<u16>,
    /// The frame that used it last.
    used: u32,
}

#[derive(Default)]
struct Queue {
    wanted: Vec<Key>,
    /// Being loaded, or loaded but not in the window yet.
    busy: HashSet<Key>,
    threads: usize,
    idle: usize,
    size: i32,
}

pub struct Icons {
    slots: HashMap<Key, Slot>,
    missing: Vec<Key>,
    frame: u32,
    /// The last frame that showed the whole list.
    whole: u32,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    post: Post,
}

/// Icons are small, and two threads bring a window full of them within a frame or two.
const THREADS: usize = 2;
/// Previews take longer, and most of that is work for the processor.
const MANY: usize = 8;
/// Icons kept in memory. One has about 1 KB.
const KEEP: usize = 512;
/// How much memory all of them together may take, if that is not less than what is on display.
const ROOM: usize = 16 << 20;

impl Icons {
    /// The first thread starts right away. Windows needs longer to get ready for its first icon
    /// than for all the others, and can do that while the window is made.
    pub fn new(post: Post) -> Self {
        let icons = Self {
            slots: HashMap::new(),
            missing: Vec::new(),
            frame: 0,
            whole: 0,
            queue: Arc::default(),
            post,
        };
        icons.start_thread(&mut icons.queue.0.lock().unwrap());
        icons
    }

    fn start_thread(&self, queue: &mut Queue) {
        queue.threads += 1;
        let (queue, post) = (self.queue.clone(), self.post.clone());
        thread::spawn(move || work(&queue, post));
    }

    /// Size in pixels. Everything loaded in another size is thrown away.
    pub fn resize(&mut self, size: i32) {
        let mut queue = self.queue.0.lock().unwrap();
        if queue.size != size {
            queue.size = size;
            self.slots.clear();
        }
    }

    /// The key under which the small icon of an entry is found. Of something that is `packed`,
    /// only the name says what it is.
    pub fn key(listing: &Listing, index: usize, packed: bool) -> Key {
        let entry = &listing.entries[index];
        if entry.is_folder() {
            let own = entry.is_customised();
            return if own {
                Key::File(listing.path(index))
            } else {
                Key::Folder
            };
        }
        let extension: Vec<u16> = listing
            .extension(entry)
            .iter()
            .map(|&c| crate::query::lower(c))
            .collect();
        const OWN: [&str; 10] = [
            "exe",
            "lnk",
            "ico",
            "url",
            "cur",
            "ani",
            "scr",
            "msc",
            "cpl",
            "appref-ms",
        ];
        if !packed
            && OWN
                .iter()
                .any(|own| own.encode_utf16().eq(extension.iter().copied()))
        {
            Key::File(listing.path(index))
        } else {
            Key::Extension(extension)
        }
    }

    /// The icon, if it is there already. If not, it is loaded after this frame.
    pub fn image(&mut self, key: &Key) -> Option<&Image> {
        self.slot(key)?.image.as_ref()
    }

    /// What Windows calls a type of file, such as "PNG File".
    pub fn kind(&mut self, key: &Key) -> Option<&[u16]> {
        Some(&self.slot(key)?.kind)
    }

    fn slot(&mut self, key: &Key) -> Option<&Slot> {
        match self.slots.get_mut(key) {
            Some(slot) => {
                slot.used = self.frame;
                Some(slot)
            }
            None => {
                if !self.missing.contains(key) {
                    self.missing.push(key.clone());
                }
                None
            }
        }
    }

    pub fn insert(&mut self, loaded: Loaded) {
        let Loaded {
            key,
            image,
            kind,
            size,
        } = loaded;
        let mut queue = self.queue.0.lock().unwrap();
        queue.busy.remove(&key);
        // The window moved to another display in the meantime.
        if size != queue.size {
            return;
        }
        drop(queue);
        self.slots.insert(
            key,
            Slot {
                image,
                kind,
                used: self.frame,
            },
        );
    }

    /// Files that changed may look different now.
    pub fn forget_files(&mut self) {
        self.slots
            .retain(|key, _| !matches!(key, Key::File(_) | Key::Drive(_) | Key::Large(_)));
    }

    /// Loads what the frame that was just drawn is missing. If it was only a part of the list, the
    /// rest is still wanted as well.
    pub fn finish_frame(&mut self, whole: bool) {
        if whole {
            self.whole = self.frame;
            // Going back to them is fast, because Windows keeps them on the disk.
            let (slots, now) = (&mut self.slots, self.frame);
            let is_preview = |key: &Key| matches!(key, Key::Preview { .. });
            if !slots
                .iter()
                .any(|(key, slot)| slot.used == now && is_preview(key))
            {
                slots.retain(|key, _| !is_preview(key));
            }
        }
        self.frame += 1;
        let size = |slot: &Slot| {
            slot.image
                .as_ref()
                .map_or(0, |image| image.pixels.len() * 4)
        };
        let bytes: usize = self.slots.values().map(size).sum();
        if self.slots.len() > KEEP * 2 || bytes > ROOM * 2 {
            let mut used: Vec<(u32, usize)> = Vec::with_capacity(self.slots.len());
            used.extend(self.slots.values().map(|slot| (slot.used, size(slot))));
            used.sort_unstable_by(|a, b| b.cmp(a));
            let mut room = ROOM;
            let fits = used.iter().take(KEEP).take_while(|(_, size)| {
                let rest = room.checked_sub(*size);
                room = rest.unwrap_or(0);
                rest.is_some()
            });
            let oldest = fits.last().map_or(0, |(used, _)| *used).min(self.whole);
            self.slots
                .retain(|key, slot| slot.used >= oldest || matches!(key, Key::Folder));
        }
        let mut missing = std::mem::take(&mut self.missing);
        // The threads take from the end, and what is further up is looked at first.
        missing.reverse();
        let (lock, more) = &*self.queue;
        let mut queue = lock.lock().unwrap();
        missing.retain(|key| !queue.busy.contains(key));
        if whole {
            queue.wanted = missing;
        } else {
            missing.retain(|key| !queue.wanted.contains(key));
            queue.wanted.append(&mut missing);
        }
        let wanted = queue.wanted.len();
        let is_preview = |key: &Key| matches!(key, Key::Preview { .. });
        let most = if queue.wanted.iter().any(is_preview) {
            thread::available_parallelism().map_or(THREADS, |n| (n.get() / 2).clamp(THREADS, MANY))
        } else {
            THREADS
        };
        for _ in queue.idle..wanted.min(most) {
            if queue.threads >= most {
                break;
            }
            self.start_thread(&mut queue);
        }
        if wanted > 0 {
            more.notify_all();
        }
    }
}

/// Has to come first on every thread that asks for icons.
unsafe fn get_ready() {
    // The shell and its extensions insist on it.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    // In a program that has not used icons before, Windows has none to give until somebody asks for
    // the list they are in.
    static LIST: Once = Once::new();
    LIST.call_once(|| unsafe {
        let (name, folder) = (HSTRING::from("folder"), FILE_ATTRIBUTE_DIRECTORY);
        let mut info = SHFILEINFOW::default();
        let bytes = size_of_val(&info) as u32;
        let flags = SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES;
        SHGetFileInfoW(&name, folder, Some(&mut info), bytes, flags);
    });
}

fn work(queue: &(Mutex<Queue>, Condvar), post: Post) {
    unsafe { get_ready() };
    let (lock, more) = queue;
    let mut guard = lock.lock().unwrap();
    loop {
        let Some(key) = guard.wanted.pop() else {
            if guard.threads > THREADS {
                guard.threads -= 1;
                drop(guard);
                return unsafe { CoUninitialize() };
            }
            guard.idle += 1;
            guard = more.wait(guard).unwrap();
            guard.idle -= 1;
            continue;
        };
        guard.busy.insert(key.clone());
        let size = guard.size;
        drop(guard);
        post.send(Event::Icon(unsafe { icon(key, size) }));
        guard = lock.lock().unwrap();
    }
}

/// `size` is the one of a small icon.
unsafe fn icon(key: Key, size: i32) -> Loaded {
    let (image, kind) = match &key {
        Key::Preview { path, away, .. } => (unsafe { preview(path, *away, size) }.ok(), Vec::new()),
        Key::Large(key) => (unsafe { large(key, size) }.ok(), Vec::new()),
        _ => return unsafe { small(key, size) },
    };
    Loaded {
        key,
        image,
        kind,
        size,
    }
}

/// Windows keeps all previews it ever made, so it only has to look at new files.
unsafe fn preview(path: &Path, away: bool, size: i32) -> Result<Image> {
    let room = SIZE {
        cx: PREVIEW.0 * size / 16,
        cy: PREVIEW.1 * size / 16,
    };
    unsafe {
        let file = HSTRING::from(path);
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&file, None)?;
        let mut flags = SIIGBF_THUMBNAILONLY | SIIGBF_RESIZETOFIT;
        if away {
            flags |= SIIGBF_INCACHEONLY;
        }
        let bitmap = factory.GetImage(room, flags)?;
        let image = pixels(bitmap);
        let _ = DeleteObject(bitmap.into());
        let image = image.ok_or_else(Error::empty)?;
        // Windows only sees to it that the longer side is not longer than the longer one here.
        let (width, height) = (image.width, image.height);
        let largest = width.max(height);
        Ok(image.fit((largest * room.cx / width).min(largest * room.cy / height)))
    }
}

/// The pixels of a bitmap of any kind.
unsafe fn pixels(bitmap: HBITMAP) -> Option<Image> {
    let mut about = BITMAP::default();
    let bytes = size_of::<BITMAP>() as i32;
    unsafe { GetObjectW(bitmap.into(), bytes, Some((&raw mut about).cast())) };
    let (width, height) = (about.bmWidth, about.bmHeight.abs());
    // Nothing that large was asked for.
    if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
        return None;
    }
    let mut info = head(width, height);
    let mut pixels = vec![0u32; (width * height) as usize];
    let lines = unsafe {
        let dc = CreateCompatibleDC(None);
        let (room, all) = (Some(pixels.as_mut_ptr().cast()), height as u32);
        let lines = GetDIBits(dc, bitmap, 0, all, room, &mut info, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        lines
    };
    // Without any alpha, nobody has thought of it.
    if pixels.iter().all(|pixel| pixel >> 24 == 0) {
        pixels.iter_mut().for_each(|pixel| *pixel |= 0xFF00_0000);
    }
    (lines == height).then_some(Image {
        width,
        height,
        pixels,
    })
}

/// An icon from the list in which Windows has the large ones.
unsafe fn large(key: &Key, size: i32) -> Result<Image> {
    let mut info = SHFILEINFOW::default();
    let (name, attributes, mut flags) = name(key);
    flags |= SHGFI_SYSICONINDEX;
    let bytes = size_of_val(&info) as u32;
    unsafe {
        SHGetFileInfoW(&name, attributes, Some(&mut info), bytes, flags);
        let list: IImageList = SHGetImageList(SHIL_EXTRALARGE as i32)?;
        let icon = list.GetIcon(info.iIcon, ILD_TRANSPARENT.0)?;
        let image = from_icon(icon).fit(size * 3);
        let _ = DestroyIcon(icon);
        Ok(image)
    }
}

/// What to ask Windows for: a file, or only its name and what else it needs to know.
fn name(key: &Key) -> (HSTRING, FILE_FLAGS_AND_ATTRIBUTES, SHGFI_FLAGS) {
    // No such file is looked for: the name alone says enough.
    let alone = SHGFI_USEFILEATTRIBUTES;
    match key {
        Key::Extension(extension) => {
            let name = "file.".encode_utf16().chain(extension.iter().copied());
            let name: Vec<u16> = name.collect();
            (HSTRING::from_wide(&name), FILE_ATTRIBUTE_NORMAL, alone)
        }
        Key::File(path) | Key::Drive(path) => {
            let name = HSTRING::from(path.as_path());
            (name, FILE_FLAGS_AND_ATTRIBUTES(0), SHGFI_FLAGS(0))
        }
        _ => (HSTRING::from("folder"), FILE_ATTRIBUTE_DIRECTORY, alone),
    }
}

unsafe fn small(key: Key, size: i32) -> Loaded {
    let mut info = SHFILEINFOW::default();
    let own = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let room = if matches!(key, Key::Drive(_) | Key::Network) {
        size * 2
    } else {
        size
    };
    let which = if room <= own {
        SHGFI_SMALLICON
    } else {
        SHGFI_LARGEICON
    };
    let stock = match key {
        Key::Network => Some((SIID_MYNETWORK, loc::Key::Network)),
        Key::Server => Some((SIID_SERVER, loc::Key::KindServer)),
        Key::Share => Some((SIID_SERVERSHARE, loc::Key::KindShare)),
        _ => None,
    };
    if let Some((stock, kind)) = stock {
        let mut info = SHSTOCKICONINFO {
            cbSize: size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        let flags = SHGSI_ICON | SHGSI_FLAGS(which.0);
        let image = unsafe { SHGetStockIconInfo(stock, flags, &mut info) }.ok();
        let image = image.map(|()| unsafe {
            let image = from_icon(info.hIcon).fit(room);
            let _ = DestroyIcon(info.hIcon);
            image
        });
        let kind = loc::t(kind).encode_utf16().collect();
        return Loaded {
            key,
            image,
            kind,
            size,
        };
    }
    let (name, attributes, mut flags) = name(&key);
    if flags != SHGFI_USEFILEATTRIBUTES {
        flags |= SHGFI_ADDOVERLAYS;
    }
    flags |= SHGFI_ICON | SHGFI_TYPENAME | which;
    unsafe {
        SHGetFileInfoW(
            &name,
            attributes,
            Some(&mut info),
            size_of_val(&info) as u32,
            flags,
        );
        let end = info.szTypeName.iter().position(|&c| c == 0).unwrap_or(0);
        let kind = info.szTypeName[..end].to_vec();
        let image = (!info.hIcon.is_invalid()).then(|| from_icon(info.hIcon).fit(room));
        let _ = DestroyIcon(info.hIcon);
        Loaded {
            key,
            image,
            kind,
            size,
        }
    }
}

/// Icons come with or without transparency, as masks or as pixels. Drawn on black and on white,
/// they all tell the same way what they cover.
unsafe fn from_icon(icon: HICON) -> Image {
    unsafe {
        let mut parts = ICONINFO::default();
        let mut bitmap = BITMAP::default();
        if GetIconInfo(icon, &mut parts).is_ok() {
            let bytes = size_of::<BITMAP>() as i32;
            GetObjectW(parts.hbmMask.into(), bytes, Some((&raw mut bitmap).cast()));
            let _ = DeleteObject(parts.hbmMask.into());
            let _ = DeleteObject(parts.hbmColor.into());
        }
        let size = bitmap.bmWidth.clamp(16, 256);
        let dc = CreateCompatibleDC(None);
        let draw = |background: u32| {
            let (bitmap, bits) = section(size, size);
            let old = SelectObject(dc, bitmap.into());
            let pixels = std::slice::from_raw_parts_mut(bits, (size * size) as usize);
            pixels.fill(background);
            let _ = DrawIconEx(dc, 0, 0, icon, size, size, 0, None, DI_NORMAL);
            let _ = GdiFlush();
            let copy = pixels.to_vec();
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            copy
        };
        let (black, white) = (draw(0), draw(0xFF_FFFF));
        let _ = DeleteDC(dc);
        let pixels = black.iter().zip(&white).map(|(&black, &white)| {
            // The green channel stands for all three.
            let alpha = 255 - (white >> 8 & 0xFF).saturating_sub(black >> 8 & 0xFF);
            alpha << 24 | black & 0xFF_FFFF
        });
        Image {
            width: size,
            height: size,
            pixels: pixels.collect(),
        }
    }
}

/// 32 bits per pixel, first line on top.
fn head(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A bitmap whose pixels can be written directly.
pub unsafe fn section(width: i32, height: i32) -> (HBITMAP, *mut u32) {
    let info = head(width, height);
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) };
    (bitmap.expect("out of memory"), bits.cast())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_and_large_icons_come_in_the_right_size() {
        unsafe { get_ready() };
        let folder = std::env::temp_dir().join("ariadne-preview");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("picture.bmp");
        // Red on top and blue below, 400 x 200.
        let mut bytes = b"BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
        for number in [400, 200, 0x18_0001, 0, 0, 0, 0, 0, 0] {
            bytes.extend(i32::to_le_bytes(number));
        }
        for line in 0..200 {
            let color: [u8; 3] = if line < 100 { [255, 0, 0] } else { [0, 0, 255] };
            bytes.extend(color.repeat(400));
        }
        std::fs::write(&path, bytes).unwrap();
        for size in [16, 32] {
            let image = unsafe { preview(&path, false, size) }.unwrap();
            assert_eq!(
                (image.width, image.height),
                (136 * size / 16, 68 * size / 16)
            );
            let at = |x: i32, y: i32| image.pixels[(y * image.width + x) as usize];
            assert_eq!(at(5, 5), 0xFFFF_0000);
            assert_eq!(at(5, image.height - 5), 0xFF00_00FF);
        }
        // The other way round, the height is what counts.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[18..26].copy_from_slice(&[200, 0, 0, 0, 144, 1, 0, 0]);
        let high = folder.join("high.bmp");
        std::fs::write(&high, bytes).unwrap();
        let image = unsafe { preview(&high, false, 16) }.unwrap();
        assert_eq!((image.width, image.height), (50, 100));

        let text = path.with_extension("txt");
        std::fs::write(&text, "no picture").unwrap();
        assert!(unsafe { preview(&text, false, 16) }.is_err());
        std::fs::remove_dir_all(folder).unwrap();

        let program = Key::File(r"C:\Windows\explorer.exe".into());
        for key in [Key::Folder, Key::Extension(vec![b'x' as u16]), program] {
            let image = unsafe { icon(Key::Large(key.into()), 16) }.image.unwrap();
            assert!(image.width > 32 && image.width <= 48, "{}", image.width);
            assert!(image.pixels.iter().any(|pixel| pixel >> 24 == 255));
        }
    }

    #[test]
    fn previews_do_not_fill_the_memory() {
        let (sender, _events) = std::sync::mpsc::channel();
        let mut icons = Icons::new(Post(sender));
        icons.resize(16);
        let key = |i: i64| Key::Preview {
            path: PathBuf::new(),
            modified: i,
            away: false,
        };
        let mut show = |range: std::ops::Range<i64>, whole: bool| {
            for i in range {
                if icons.image(&key(i)).is_none() {
                    // Nobody loads anything here.
                    icons.missing.clear();
                    let image = Some(Image {
                        width: 1024,
                        height: 256,
                        pixels: vec![0; 1 << 18],
                    });
                    let (kind, size) = (Vec::new(), 16);
                    icons.insert(Loaded {
                        key: key(i),
                        image,
                        kind,
                        size,
                    });
                }
            }
            icons.finish_frame(whole);
            icons.slots.len()
        };
        for i in 0..100 {
            assert!(show(i * 4..i * 4 + 10, true) <= 33);
        }
        // What is on display stays, however much that is.
        for _ in 0..5 {
            assert_eq!(show(1000..1100, true), 100);
            assert_eq!(show(1003..1004, false), 100);
        }
        assert_eq!(show(0..0, true), 0);
    }

    #[test]
    fn windows_has_an_icon_and_a_name_for_every_type() {
        unsafe { get_ready() };
        let program = Key::File(r"C:\Windows\explorer.exe".into());
        let text = Key::Extension("txt".encode_utf16().collect());
        let drive = Key::Drive(r"C:\".into());
        let network = [Key::Network, Key::Server, Key::Share];
        for key in [Key::Folder, text, program, drive]
            .into_iter()
            .chain(network)
        {
            for size in [16, 20, 32] {
                let loaded = unsafe { icon(key.clone(), size) };
                assert!(!loaded.kind.is_empty());
                let image = loaded.image.expect("no icon");
                let is_large = matches!(key, Key::Drive(_) | Key::Network);
                let room = if is_large { 2 } else { 1 };
                assert!(image.width.max(image.height) <= size * room);
                assert!(image.pixels.iter().any(|pixel| pixel >> 24 == 255));
                assert!(image.pixels.iter().any(|pixel| pixel >> 24 == 0));
            }
        }
    }
}
