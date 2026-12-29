//! Dragging files out of the window, and dropping files into it.

use crate::{clipboard, ops::Job, shell, ui};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::ScreenToClient,
        System::{Com::*, Ole::*, SystemServices::*},
        UI::Shell::{CLSID_DragDropHelper, HDROP, IDropTargetHelper, SHDoDragDrop},
    },
    core::{Ref, Result},
};
use windows_core::implement;

thread_local! {
    /// The files that are being dragged started in this window.
    static OWN: Cell<bool> = const { Cell::new(false) };
}

/// Drags files until the mouse button is released. Other programs see ordinary files.
pub fn start(window: HWND, paths: &[PathBuf]) {
    let Ok(data) = shell::data_object(paths) else {
        return;
    };
    OWN.set(true);
    let effects = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    // Windows adds the picture under the mouse.
    let _ = unsafe { SHDoDragDrop(Some(window), &data, None, effects) };
    OWN.set(false);
}

/// Where files can be dropped.
#[derive(Clone, PartialEq, Debug)]
pub enum Place {
    Folder(PathBuf),
    RecycleBin,
}

pub fn register(window: HWND) {
    let target: IDropTarget = Target {
        window,
        helper: unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok(),
        files: RefCell::default(),
        data: RefCell::default(),
    }
    .into();
    let _ = unsafe { RegisterDragDrop(window, &target) };
}

#[implement(IDropTarget)]
struct Target {
    window: HWND,
    /// Draws the picture of the files while they are over this window.
    helper: Option<IDropTargetHelper>,
    /// Empty for things that are not files, such as an attachment from a mail.
    files: RefCell<Vec<PathBuf>>,
    data: RefCell<Option<IDataObject>>,
}

const FILES: FORMATETC = FORMATETC {
    cfFormat: CF_HDROP.0,
    ptd: std::ptr::null_mut(),
    dwAspect: DVASPECT_CONTENT.0,
    lindex: -1,
    tymed: TYMED_HGLOBAL.0 as u32,
};

fn files(data: &IDataObject) -> Vec<PathBuf> {
    unsafe {
        let Ok(mut medium) = data.GetData(&FILES) else {
            return Vec::new();
        };
        let paths = clipboard::paths(HDROP(medium.u.hGlobal.0));
        ReleaseStgMedium(&mut medium);
        paths
    }
}

/// What dropping does: keys decide, and without one files are moved within a drive and copied to
/// another one, as everywhere in Windows.
fn effect(
    files: &[PathBuf],
    keys: MODIFIERKEYS_FLAGS,
    to: &Path,
    allowed: DROPEFFECT,
) -> DROPEFFECT {
    let held = |key: MODIFIERKEYS_FLAGS| keys.0 & key.0 != 0;
    let drive = |path: &Path| {
        path.components()
            .next()
            .map(|c| c.as_os_str().to_ascii_lowercase())
    };
    let wanted = if held(MK_CONTROL) && held(MK_SHIFT) || held(MODIFIERKEYS_FLAGS(MK_ALT)) {
        DROPEFFECT_LINK
    } else if held(MK_CONTROL) {
        DROPEFFECT_COPY
    } else if held(MK_SHIFT) || files.iter().all(|file| drive(file) == drive(to)) {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };
    if allowed & wanted == wanted {
        wanted
    } else {
        allowed & DROPEFFECT_COPY
    }
}

const MK_ALT: u32 = 0x20;

impl Target {
    fn point(&self, at: &POINTL) -> POINT {
        let mut point = POINT { x: at.x, y: at.y };
        let _ = unsafe { ScreenToClient(self.window, &mut point) };
        point
    }

    /// Finds out what is under the mouse, and what dropping there would do.
    fn over(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, allowed: DROPEFFECT) -> DROPEFFECT {
        let point = self.point(at);
        let place = ui::with(|app| app.drag_over(point.x, point.y)).flatten();
        let files = self.files.borrow();
        match place {
            Some(Place::Folder(to)) if files.is_empty() => {
                // Only the shell knows what to do with this, and it does so when it is dropped.
                let _ = to;
                if allowed.contains(DROPEFFECT_COPY) {
                    DROPEFFECT_COPY
                } else {
                    allowed
                }
            }
            // A folder cannot be dropped into itself.
            Some(Place::Folder(to)) if files.iter().any(|file| to.starts_with(file)) => {
                DROPEFFECT_NONE
            }
            Some(Place::Folder(to)) => {
                let effect = effect(&files, keys, &to, allowed);
                let here = files.iter().all(|file| file.parent() == Some(&to));
                if here && effect == DROPEFFECT_MOVE {
                    DROPEFFECT_NONE
                } else {
                    effect
                }
            }
            Some(Place::RecycleBin) if !files.is_empty() => allowed & DROPEFFECT_MOVE,
            _ => DROPEFFECT_NONE,
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        result: *mut DROPEFFECT,
    ) -> Result<()> {
        let data = data.ok()?;
        self.files.replace(files(data));
        self.data.replace(Some(data.clone()));
        unsafe {
            *result = self.over(keys, at, *result);
            if let Some(helper) = &self.helper {
                let _ = helper.DragEnter(self.window, data, &POINT { x: at.x, y: at.y }, *result);
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        result: *mut DROPEFFECT,
    ) -> Result<()> {
        unsafe {
            *result = self.over(keys, at, *result);
            if let Some(helper) = &self.helper {
                let _ = helper.DragOver(&POINT { x: at.x, y: at.y }, *result);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        ui::with(|app| app.drag_ended());
        self.data.replace(None);
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.DragLeave() };
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        result: *mut DROPEFFECT,
    ) -> Result<()> {
        let data = data.ok()?;
        self.data.replace(None);
        let point = self.point(at);
        let allowed = unsafe { *result };
        let effect = self.over(keys, at, allowed);
        let place = ui::with(|app| {
            let place = app.drag_over(point.x, point.y);
            app.drag_ended();
            place
        });
        unsafe {
            *result = effect;
            if let Some(helper) = &self.helper {
                let _ = helper.Drop(data, &POINT { x: at.x, y: at.y }, effect);
            }
        }
        let from = self.files.take();
        match place.flatten() {
            _ if effect == DROPEFFECT_NONE => {}
            Some(Place::RecycleBin) => start_job(Job::Recycle(from)),
            Some(Place::Folder(to)) if !from.is_empty() && effect == DROPEFFECT_MOVE => {
                start_job(Job::Move { from, to });
                // The files are moved here, so the program they come from must not delete them.
                if !OWN.get() {
                    unsafe { *result = DROPEFFECT_COPY };
                }
            }
            Some(Place::Folder(to)) if !from.is_empty() && effect == DROPEFFECT_COPY => {
                start_job(Job::Copy { from, to })
            }
            Some(Place::Folder(to)) => unsafe {
                // Links, and everything that is not a file yet: the shell knows how.
                let target: IDropTarget = shell::folder(&to)?.CreateViewObject(self.window)?;
                let at = POINTL { x: at.x, y: at.y };
                *result = allowed;
                target.DragEnter(data, keys, at, result)?;
                *result = allowed;
                target.Drop(data, keys, at, result)?;
            },
            None => {}
        }
        Ok(())
    }
}

fn start_job(job: Job) {
    ui::with(|app| app.start(job));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_moved_within_a_drive_and_copied_to_another() {
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let files = [PathBuf::from(r"C:\a\b.txt")];
        let none = MODIFIERKEYS_FLAGS(0);
        let to = |path: &str, keys| effect(&files, keys, Path::new(path), all);
        assert_eq!(to(r"c:\x", none), DROPEFFECT_MOVE);
        assert_eq!(to(r"D:\x", none), DROPEFFECT_COPY);
        assert_eq!(to(r"\\nas\x", none), DROPEFFECT_COPY);
        assert_eq!(to(r"C:\x", MK_CONTROL), DROPEFFECT_COPY);
        assert_eq!(to(r"D:\x", MK_SHIFT), DROPEFFECT_MOVE);
        assert_eq!(to(r"C:\x", MK_CONTROL | MK_SHIFT), DROPEFFECT_LINK);
        let only_copy = effect(&files, none, Path::new(r"C:\x"), DROPEFFECT_COPY);
        assert_eq!(only_copy, DROPEFFECT_COPY);
    }
}
