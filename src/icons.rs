//! Icons, fetched from Windows in the background.
//!
//! Every frame collects what it would have liked to show. That list replaces the one before it, so
//! after fast scrolling nobody loads icons that are long out of sight.

use crate::{
    event::{Event, Post},
    gfx::Image,
    listing::Listing,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, Once},
    thread,
};
use windows::{
    Win32::{
        Graphics::Gdi::*,
        Storage::FileSystem::*,
        System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::HSTRING,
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
    queue: Arc<(Mutex<Queue>, Condvar)>,
    post: Post,
}

/// Icons are small, and two threads bring a window full of them within a frame or two.
const THREADS: usize = 2;
/// Icons kept in memory. One has about 1 KB.
const KEEP: usize = 512;

impl Icons {
    /// The first thread starts right away. Windows needs longer to get ready for its first icon
    /// than for all the others, and can do that while the window is made.
    pub fn new(post: Post) -> Self {
        let icons = Self {
            slots: HashMap::new(),
            missing: Vec::new(),
            frame: 0,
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
            .retain(|key, _| !matches!(key, Key::File(_) | Key::Drive(_)));
    }

    /// Loads what the frame that was just drawn is missing. If it was only a part of the list, the
    /// rest is still wanted as well.
    pub fn finish_frame(&mut self, whole: bool) {
        self.frame += 1;
        if self.slots.len() > KEEP * 2 {
            let mut used: Vec<u32> = self.slots.values().map(|slot| slot.used).collect();
            used.sort_unstable_by(|a, b| b.cmp(a));
            let oldest = used[KEEP];
            self.slots
                .retain(|key, slot| slot.used > oldest || matches!(key, Key::Folder));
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
        for _ in queue.idle..wanted.min(THREADS) {
            if queue.threads == THREADS {
                break;
            }
            self.start_thread(&mut queue);
        }
        if wanted > 0 {
            more.notify_all();
        }
    }
}

fn work(queue: &(Mutex<Queue>, Condvar), post: Post) {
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
    let (lock, more) = queue;
    let mut guard = lock.lock().unwrap();
    loop {
        let Some(key) = guard.wanted.pop() else {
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
    let mut info = SHFILEINFOW::default();
    let own = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let room = if matches!(key, Key::Drive(_)) {
        size * 2
    } else {
        size
    };
    let which = if room <= own {
        SHGFI_SMALLICON
    } else {
        SHGFI_LARGEICON
    };
    let mut flags = SHGFI_ICON | SHGFI_TYPENAME | which;
    let (name, attributes) = match &key {
        Key::Folder => (HSTRING::from("folder"), FILE_ATTRIBUTE_DIRECTORY),
        Key::Extension(extension) => {
            let name: Vec<u16> = "file."
                .encode_utf16()
                .chain(extension.iter().copied())
                .collect();
            (HSTRING::from_wide(&name), FILE_ATTRIBUTE_NORMAL)
        }
        Key::File(path) | Key::Drive(path) => {
            (HSTRING::from(path.as_path()), FILE_FLAGS_AND_ATTRIBUTES(0))
        }
    };
    if matches!(key, Key::File(_) | Key::Drive(_)) {
        flags |= SHGFI_ADDOVERLAYS;
    } else {
        // No such file is looked for: the name alone says enough.
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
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

/// A bitmap of 32 bits per pixel, first line on top, whose pixels can be written directly.
pub unsafe fn section(width: i32, height: i32) -> (HBITMAP, *mut u32) {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) };
    (bitmap.expect("out of memory"), bits.cast())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_has_an_icon_and_a_name_for_every_type() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let program = Key::File(r"C:\Windows\explorer.exe".into());
        let text = Key::Extension("txt".encode_utf16().collect());
        let drive = Key::Drive(r"C:\".into());
        for key in [Key::Folder, text, program, drive] {
            for size in [16, 20, 32] {
                let loaded = unsafe { icon(key.clone(), size) };
                assert!(!loaded.kind.is_empty());
                let image = loaded.image.expect("no icon");
                let room = if matches!(key, Key::Drive(_)) { 2 } else { 1 };
                assert!(image.width.max(image.height) <= size * room);
                assert!(image.pixels.iter().any(|pixel| pixel >> 24 == 255));
                assert!(image.pixels.iter().any(|pixel| pixel >> 24 == 0));
            }
        }
    }
}
