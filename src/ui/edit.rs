//! The one input field there is at a time: for a new name, for the path or for the search.
//!
//! It is the input field of Windows itself, so that input methods, the clipboard and everything
//! people are used to work in it.

use super::{App, layout::Hit};
use crate::{
    gfx::{Font, Rect, colorref},
    listing::Listing,
    ops::Numbered,
};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    sync::Arc,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, w},
};

#[derive(Clone, PartialEq, Debug)]
pub enum Kind {
    /// A new name for this file, and for all of these if there are any.
    Rename(PathBuf, Arc<[Numbered]>),
    Path,
    Search,
}

pub struct Edit {
    pub window: HWND,
    pub kind: Kind,
    /// What was typed before Tab completed it, and which of the completions is shown.
    typed: Option<(String, isize)>,
}

thread_local! {
    /// Text, background and brush. Windows asks for them while the field is still being made.
    static COLORS: Cell<(COLORREF, COLORREF, HBRUSH)> = Cell::default();
}

/// The answer to `WM_CTLCOLOREDIT`.
pub fn color(dc: HDC) -> LRESULT {
    let (text, back, brush) = COLORS.get();
    unsafe {
        SetTextColor(dc, text);
        SetBkColor(dc, back);
    }
    LRESULT(brush.0 as isize)
}

impl Drop for Edit {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.window) };
    }
}

impl Edit {
    pub fn text(&self) -> String {
        unsafe {
            let mut buffer = vec![0u16; GetWindowTextLengthW(self.window) as usize + 1];
            let length = GetWindowTextW(self.window, &mut buffer);
            String::from_utf16_lossy(&buffer[..length as usize])
        }
    }

    pub fn set_text(&self, text: &str) {
        let _ = unsafe { SetWindowTextW(self.window, &HSTRING::from(text)) };
        let end = text.encode_utf16().count() as i32;
        self.select(end, end);
    }

    pub fn select(&self, from: i32, to: i32) {
        let (from, to) = (Some(WPARAM(from as usize)), Some(LPARAM(to as isize)));
        unsafe { SendMessageW(self.window, EM_SETSEL, from, to) };
    }

    /// `Ctrl+Backspace`, which the field of Windows does not know by itself.
    pub fn delete_word(&self) {
        let mut end = 0u32;
        let end_at = Some(LPARAM(&raw mut end as isize));
        unsafe { SendMessageW(self.window, EM_GETSEL, None, end_at) };
        let text: Vec<u16> = self.text().encode_utf16().collect();
        let before = &text[..(end as usize).min(text.len())];
        let is_break = |&c: &u16| matches!(c, 32 | 45 | 46 | 47 | 92 | 95);
        let word_end = before
            .iter()
            .rposition(|c| !is_break(c))
            .map_or(0, |at| at + 1);
        let start = before[..word_end]
            .iter()
            .rposition(is_break)
            .map_or(0, |at| at + 1);
        self.select(start as i32, end as i32);
        let nothing = w!("");
        let nothing = Some(LPARAM(nothing.as_ptr() as isize));
        unsafe { SendMessageW(self.window, EM_REPLACESEL, Some(WPARAM(1)), nothing) };
    }

    /// Completes the last part of a path to the next folder that begins with it.
    pub fn complete(&mut self, base: &Path, back: bool) {
        let before_first = if back { 0 } else { -1 };
        let (typed, last) = self
            .typed
            .take()
            .unwrap_or_else(|| (self.text(), before_first));
        let split = typed.rfind(['\\', '/']).map_or(0, |at| at + 1);
        let (folder, start) = typed.split_at(split);
        let Ok(listing) = Listing::read(&base.join(folder), false) else {
            return;
        };
        let start: Vec<u16> = start.encode_utf16().map(crate::query::lower).collect();
        let mut names: Vec<String> = listing
            .entries
            .iter()
            .filter(|entry| entry.is_folder())
            .map(|entry| listing.name(entry))
            .filter(|name| {
                let name = name.iter().map(|&c| crate::query::lower(c));
                name.take(start.len()).eq(start.iter().copied())
            })
            .map(String::from_utf16_lossy)
            .collect();
        if names.is_empty() {
            return;
        }
        names.sort_by_key(|name| name.to_lowercase());
        let next = (last + if back { -1 } else { 1 }).rem_euclid(names.len() as isize);
        self.set_text(&format!("{folder}{}", names[next as usize]));
        self.typed = Some((typed, next));
    }

    /// Something else was typed, so the next Tab starts over.
    pub fn changed(&mut self) {
        self.typed = None;
    }
}

impl App {
    pub fn edits(&self, kind: &Kind) -> bool {
        self.edit.as_ref().is_some_and(|edit| edit.kind == *kind)
    }

    /// The position of the file that is being renamed.
    pub fn renaming(&self) -> Option<usize> {
        match &self.edit.as_ref()?.kind {
            // Usually the one with the focus. The list may have changed in the meantime.
            Kind::Rename(path, _) if self.focused_path().as_ref() == Some(path) => {
                self.tab().view.focus
            }
            Kind::Rename(path, _) => {
                let tab = self.tab();
                let entry = tab.listing.find(path)? as u32;
                tab.view.order.iter().position(|&other| other == entry)
            }
            _ => None,
        }
    }

    pub fn begin_edit(&mut self, kind: Kind, text: &str, select: (i32, i32)) {
        self.edit = None;
        let theme = self.theme;
        let brush = unsafe { CreateSolidBrush(colorref(theme.field)) };
        let old = COLORS.replace((colorref(theme.text), colorref(theme.field), brush));
        let _ = unsafe { DeleteObject(old.2.into()) };
        let style = WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                &HSTRING::from(text),
                style,
                0,
                0,
                0,
                0,
                Some(self.window),
                None,
                GetModuleHandleW(None).ok().map(Into::into),
                None,
            )
        };
        let (Ok(window), Some(canvas)) = (window, &self.canvas) else {
            return;
        };
        let font = WPARAM(canvas.handle(Font::Body).0 as usize);
        unsafe {
            SendMessageW(window, WM_SETFONT, Some(font), None);
            // Longer than any path or name can be.
            SendMessageW(window, EM_SETLIMITTEXT, Some(WPARAM(32_767)), None);
            let none = WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize);
            SendMessageW(window, EM_SETMARGINS, Some(none), Some(LPARAM(0)));
        }
        self.edit = Some(Edit {
            window,
            kind,
            typed: None,
        });
        self.arrange();
        self.place_edit();
        let _ = unsafe { ShowWindow(window, SW_SHOWNA) };
        let _ = unsafe { SetFocus(Some(window)) };
        if let Some(edit) = &self.edit {
            edit.select(select.0, select.1);
        }
        self.redraw_all();
    }

    /// Keeps the field where it belongs when the window or the list moves.
    pub fn place_edit(&mut self) {
        let (Some(edit), Some(canvas)) = (&self.edit, &self.canvas) else {
            return;
        };
        let area = match &edit.kind {
            Kind::Path => self.layout.path.inset(self.px(10), 0),
            Kind::Search => {
                let mut area = self.layout.search;
                area.cut_left(self.px(30));
                let cross = self.area(Hit::ClearSearch);
                let next = [cross, self.area(Hit::Conditions)];
                let next = next.into_iter().find(|button| !button.is_empty());
                area.r = next.map_or(area.r, |button| button.l) - self.px(2);
                area
            }
            Kind::Rename(..) => match self.renaming() {
                Some(position) if self.tab().previews => self.picture(position).1,
                Some(position) => {
                    let mut line = self.line(position);
                    line.r = self.layout.columns[0].1.r - self.px(6);
                    line.cut_left(self.px(12 + 16 + 8));
                    line
                }
                None => Rect::default(),
            },
        };
        let height = canvas.line(Font::Body);
        let place = Rect::sized(area.l, area.t + (area.h() - height) / 2, area.w(), height);
        // A field that is scrolled out of the list would lie on top of the header.
        let hidden = matches!(edit.kind, Kind::Rename(..)) && place.and(self.layout.list) != place;
        let place = if hidden { Rect::default() } else { place };
        let mut now = RECT::default();
        unsafe {
            let _ = GetWindowRect(edit.window, &mut now);
            let mut corner = POINT {
                x: now.left,
                y: now.top,
            };
            let _ = ScreenToClient(self.window, &mut corner);
            let now = Rect::sized(
                corner.x,
                corner.y,
                now.right - now.left,
                now.bottom - now.top,
            );
            if now != place {
                let _ = MoveWindow(edit.window, place.l, place.t, place.w(), place.h(), true);
            }
        }
    }

    /// Closes the field and gives the keyboard back to the list.
    pub fn end_edit(&mut self) -> Option<(Kind, String)> {
        let edit = self.edit.take()?;
        let result = (edit.kind.clone(), edit.text());
        drop(edit);
        let _ = unsafe { SetFocus(Some(self.window)) };
        // It said what the name is for.
        self.notice = None;
        self.redraw_all();
        Some(result)
    }
}
