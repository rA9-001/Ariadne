//! Files on the clipboard, in the form every program on Windows understands.

use crate::unpack::Loan;
use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
    sync::Mutex,
};
use windows::{
    Win32::{
        Foundation::*,
        System::{DataExchange::*, Memory::*, Ole::*},
        UI::Shell::{DROPFILES, DragQueryFileW, HDROP},
    },
    core::{Result, w},
};

struct Open;

impl Open {
    fn new(window: HWND) -> Result<Self> {
        // Another program may be looking at the clipboard right now.
        for _ in 0..10 {
            if unsafe { OpenClipboard(Some(window)) }.is_ok() {
                return Ok(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Err(windows::core::Error::from_thread())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

/// Memory in the way other programs can have it.
pub fn memory(bytes: &[u8]) -> Result<HGLOBAL> {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), GlobalLock(memory).cast(), bytes.len());
        let _ = GlobalUnlock(memory);
        Ok(memory)
    }
}

fn put(format: u32, bytes: &[u8]) -> Result<()> {
    let memory = memory(bytes)?;
    // From here on, it belongs to the clipboard.
    unsafe { SetClipboardData(format, Some(HANDLE(memory.0))) }.map(drop)
}

fn effect_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

/// The file list as Windows wants it: a header, the paths, and an empty one at the end.
pub fn drop_files(paths: &[PathBuf]) -> Vec<u8> {
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        fWide: true.into(),
        ..Default::default()
    };
    let header = (&raw const header).cast::<u8>();
    let mut bytes = unsafe { std::slice::from_raw_parts(header, size_of::<DROPFILES>()) }.to_vec();
    for path in paths {
        bytes.extend(
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .flat_map(u16::to_le_bytes),
        );
    }
    bytes.extend([0, 0]);
    bytes
}

/// For files in a ZIP file, which only Ariadne knows how to find.
pub fn packed_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("Ariadne Packed Files")) }
}

/// What was put on the clipboard and is still packed.
static PACKED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Puts files in a ZIP file on the clipboard. For other programs, they are unpacked as soon as one
/// of them asks.
pub fn set_packed(window: HWND, paths: &[PathBuf]) -> Result<()> {
    let _open = Open::new(window)?;
    unsafe { EmptyClipboard()? };
    *PACKED.lock().unwrap() = paths.to_vec();
    put(packed_format(), &drop_files(paths))?;
    put(effect_format(), &DROPEFFECT_COPY.0.to_le_bytes())?;
    // Windows returns the missing data, which looks like an error.
    let _ = unsafe { SetClipboardData(CF_HDROP.0 as u32, None) };
    Ok(())
}

/// Another program asks for them now. It has opened the clipboard for that.
pub fn unpack() {
    let packed = PACKED.lock().unwrap().clone();
    if let Ok(loan) = Loan::new(&packed)
        && loan.unpack().is_ok()
    {
        let _ = put(CF_HDROP.0 as u32, &drop_files(&loan.paths()));
    }
}

/// Nobody can ask any more, because the window closes.
pub fn unpack_for_good(window: HWND) {
    if let Ok(_open) = Open::new(window)
        && unsafe { GetClipboardOwner() }.is_ok_and(|owner| owner == window)
    {
        unpack();
    }
}

/// Puts files on the clipboard, to be copied or to be moved.
pub fn set_files(window: HWND, paths: &[PathBuf], cut: bool) -> Result<()> {
    let _open = Open::new(window)?;
    unsafe { EmptyClipboard()? };
    put(CF_HDROP.0 as u32, &drop_files(paths))?;
    let effect = if cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    };
    put(effect_format(), &effect.0.to_le_bytes())
}

pub fn set_text(window: HWND, text: &str) -> Result<()> {
    let _open = Open::new(window)?;
    unsafe { EmptyClipboard()? };
    let bytes: Vec<u8> = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    put(CF_UNICODETEXT.0 as u32, &bytes)
}

/// The files on the clipboard, and whether they are meant to be moved.
pub fn files(window: HWND) -> Option<(Vec<PathBuf>, bool)> {
    let _open = Open::new(window).ok()?;
    unsafe {
        if let Ok(packed) = GetClipboardData(packed_format()) {
            return Some((paths(HDROP(packed.0)), false));
        }
        let paths = paths(HDROP(GetClipboardData(CF_HDROP.0 as u32).ok()?.0));
        let cut = GetClipboardData(effect_format()).is_ok_and(|data| {
            let memory = HGLOBAL(data.0);
            let effect = GlobalLock(memory).cast::<u32>();
            let cut = !effect.is_null() && *effect & DROPEFFECT_MOVE.0 != 0;
            let _ = GlobalUnlock(memory);
            cut
        });
        (!paths.is_empty()).then_some((paths, cut))
    }
}

pub fn paths(list: HDROP) -> Vec<PathBuf> {
    let count = unsafe { DragQueryFileW(list, u32::MAX, None) };
    let path = |i| {
        let mut buffer = vec![0u16; unsafe { DragQueryFileW(list, i, None) } as usize + 1];
        let length = unsafe { DragQueryFileW(list, i, Some(&mut buffer)) };
        OsString::from_wide(&buffer[..length as usize]).into()
    };
    (0..count).map(path).collect()
}

/// After the files were moved, there is nothing left to paste a second time.
pub fn clear(window: HWND) {
    if Open::new(window).is_ok() {
        let _ = unsafe { EmptyClipboard() };
    }
}

/// Changes whenever anything is put on the clipboard.
pub fn version() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}
