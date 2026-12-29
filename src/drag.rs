//! Dragging files out of the window, and dropping files into it.

use crate::{clipboard, ops::Job, shell, ui, unpack::Loan};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::ScreenToClient,
        System::{Com::*, Ole::*, SystemServices::*},
        UI::Shell::{
            CLSID_DragDropHelper, HDROP, IDropTargetHelper, SHCreateDataObject, SHDoDragDrop,
        },
    },
    core::{BOOL, HRESULT, Ref, Result},
};
use windows_core::implement;

thread_local! {
    /// The files that are being dragged started in this window.
    static OWN: Cell<bool> = const { Cell::new(false) };
}

/// Drags files until the mouse button is released. Other programs see ordinary files.
pub fn start(window: HWND, paths: &[PathBuf]) {
    if crate::places::Place::of(&paths[0]) == crate::places::Place::Archive {
        return start_packed(window, paths);
    }
    let Ok(data) = shell::data_object(paths) else {
        return;
    };
    OWN.set(true);
    let effects = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    // Windows adds the picture under the mouse.
    let _ = unsafe { SHDoDragDrop(Some(window), &data, None, effects) };
    OWN.set(false);
}

/// The same for files in a ZIP file. Other programs are told where the files will be, and those are
/// unpacked in the moment the mouse button is released.
fn start_packed(window: HWND, paths: &[PathBuf]) {
    let Ok(loan) = Loan::new(paths) else {
        return;
    };
    let Ok(data) = packed_object(paths, &loan) else {
        return loan.cancel();
    };
    let source: IDropSource = Source {
        loan,
        effect: Cell::default(),
        is_own_window: ui::is_under_mouse,
    }
    .into();
    let _ = unsafe { SHDoDragDrop(Some(window), &data, &source, DROPEFFECT_COPY) };
}

fn packed_object(paths: &[PathBuf], loan: &Loan) -> Result<IDataObject> {
    let data = unsafe { SHCreateDataObject(None, None, None::<&IDataObject>)? };
    put(&data, clipboard::packed_format() as u16, paths)?;
    put(&data, CF_HDROP.0, &loan.paths())?;
    Ok(data)
}

fn put(data: &IDataObject, format: u16, paths: &[PathBuf]) -> Result<()> {
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 {
            hGlobal: clipboard::memory(&clipboard::drop_files(paths))?,
        },
        ..Default::default()
    };
    let format = FORMATETC {
        cfFormat: format,
        ..FILES
    };
    // The memory belongs to the object from here on.
    unsafe { data.SetData(&format, &medium, true) }
}

/// Decides when a drag of packed files is over.
#[implement(IDropSource)]
struct Source {
    loan: Loan,
    /// What dropping would do where the mouse is.
    effect: Cell<DROPEFFECT>,
    is_own_window: fn() -> bool,
}

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        let held = keys.0 & (MK_LBUTTON.0 | MK_RBUTTON.0) != 0;
        if !escape.as_bool() && held {
            return S_OK;
        }
        let wanted = !escape.as_bool() && self.effect.get() != DROPEFFECT_NONE;
        // Ariadne takes them out of the ZIP file itself.
        let own = wanted && (self.is_own_window)();
        if wanted && !own {
            match self.loan.unpack() {
                Ok(()) => return DRAGDROP_S_DROP,
                Err(error) => error.iter().for_each(|error| ui::complain(error)),
            }
        }
        self.loan.cancel();
        if own {
            DRAGDROP_S_DROP
        } else {
            DRAGDROP_S_CANCEL
        }
    }

    fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
        self.effect.set(effect);
        DRAGDROP_S_USEDEFAULTCURSORS
    }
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
    let packed = FORMATETC {
        cfFormat: clipboard::packed_format() as u16,
        ..FILES
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&packed).or_else(|_| data.GetData(&FILES)) else {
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

    #[test]
    fn packed_files_can_be_dropped_into_other_programs() {
        let _ = unsafe { OleInitialize(None) };
        let root = crate::listing::long(std::env::temp_dir()).join("ariadne-drag");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("to")).unwrap();
        let file = root.join("x.zip");
        let zip = crate::archive::tests::zip(&[("a.txt", "a"), ("sub/b.txt", "b")]);
        std::fs::write(&file, zip).unwrap();
        let paths = [file.join("a.txt"), file.join("sub")];

        let drag = |escape: bool| {
            let loan = Loan::new(&paths).unwrap();
            let there = loan.paths();
            let data = packed_object(&paths, &loan).unwrap();
            // Ariadne sees where they really are.
            assert_eq!(files(&data), paths);
            let source: IDropSource = Source {
                loan,
                effect: Cell::default(),
                is_own_window: || false,
            }
            .into();
            // The Windows Explorer is the other program.
            let to = shell::folder(&root.join("to")).unwrap();
            let at = POINTL::default();
            let mut effect = DROPEFFECT_COPY;
            unsafe {
                let target: IDropTarget = to.CreateViewObject(HWND::default()).unwrap();
                target
                    .DragEnter(&data, MK_LBUTTON, at, &mut effect)
                    .unwrap();
                assert_eq!(effect, DROPEFFECT_COPY);
                assert_eq!(source.GiveFeedback(effect), DRAGDROP_S_USEDEFAULTCURSORS);
                assert_eq!(source.QueryContinueDrag(false, MK_LBUTTON), S_OK);
                assert!(!there[0].exists());
                let answer = source.QueryContinueDrag(escape, MODIFIERKEYS_FLAGS(0));
                if escape {
                    assert_eq!(answer, DRAGDROP_S_CANCEL);
                    target.DragLeave().unwrap();
                    assert!(!there[0].parent().unwrap().exists());
                } else {
                    assert_eq!(answer, DRAGDROP_S_DROP);
                    let mut effect = DROPEFFECT_COPY;
                    let none = MODIFIERKEYS_FLAGS(0);
                    target.Drop(&data, none, at, &mut effect).unwrap();
                }
            }
            there
        };
        drag(true);
        assert_eq!(std::fs::read_dir(root.join("to")).unwrap().count(), 0);
        let there = drag(false);
        let copy = root.join("to").join("sub").join("b.txt");
        // The Explorer may do it in the background, with messages to this thread.
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !copy.exists() && std::time::Instant::now() < end {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let mut message = MSG::default();
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(std::fs::read_to_string(copy).unwrap(), "b");
        assert_eq!(std::fs::read_to_string(root.join("to/a.txt")).unwrap(), "a");
        std::fs::remove_dir_all(there[0].parent().unwrap()).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
