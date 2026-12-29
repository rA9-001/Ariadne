//! Selects the file when another program says "show in folder".
//!
//! Such a program has Windows open the folder, which starts Ariadne if it is the default. Then it
//! looks for the window of that folder in a list the shell keeps, and asks for the file to be
//! selected there. So a new window is on that list for a moment, and understands this one wish.

use crate::event::{Event, Post};
use std::{
    cell::RefCell,
    ffi::c_void,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering::SeqCst},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        System::{Com::*, Ole::*, Threading::GetCurrentThreadId, Variant::*},
        UI::{Controls::*, Shell::Common::ITEMIDLIST, Shell::*, WindowsAndMessaging::*},
    },
    core::{
        BOOL, BSTR, GUID, HRESULT, HSTRING, IUnknownImpl, Interface, PCWSTR, Ref, Result, implement,
    },
};

/// How long somebody may take to ask.
const PATIENCE: Duration = Duration::from_secs(10);
/// Several files are named one after another. After this long, that was all of them.
const PAUSE: Duration = Duration::from_millis(40);

/// The thread that is waiting, as long as there is one.
static WAITING: AtomicU32 = AtomicU32::new(0);

/// The window is closed. If it still is on the list, it would stay there until Windows ends.
pub fn withdraw() {
    let thread = WAITING.load(SeqCst);
    if thread == 0 || unsafe { PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_err()
    {
        return;
    }
    let end = Instant::now() + Duration::from_millis(500);
    while WAITING.load(SeqCst) != 0 && Instant::now() < end {
        thread::sleep(Duration::from_millis(1));
    }
}

/// A place in the way the shell writes them.
struct Place(*mut ITEMIDLIST);

impl Place {
    fn of(path: &Path) -> Result<Self> {
        let mut place = std::ptr::null_mut();
        unsafe { SHParseDisplayName(&HSTRING::from(path), None, &mut place, 0, None)? };
        Ok(Self(place))
    }

    fn within(&self, child: *const ITEMIDLIST) -> Self {
        Self(unsafe { ILCombine(Some(self.0), Some(child)) })
    }

    fn path(&self) -> Result<PathBuf> {
        unsafe {
            let name = SHGetNameFromIDList(self.0, SIGDN_FILESYSPATH)?;
            let path = name.to_hstring();
            CoTaskMemFree(Some(name.0.cast()));
            Ok(path.to_os_string().into())
        }
    }

    fn as_variant(&self) -> Result<VARIANT> {
        unsafe { InitVariantFromBuffer(self.0.cast(), ILGetSize(Some(self.0))) }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

/// What the list has instead of a window of the Windows Explorer. Everybody who calls it has to
/// come to the thread it is on.
#[implement(IWebBrowserApp, IServiceProvider, IShellView, Agile = false)]
struct Entry {
    window: HWND,
    folder: Place,
    wanted: RefCell<Vec<PathBuf>>,
}

/// Methods that a window of the Windows Explorer has, and nobody needs for this.
macro_rules! refuse {
    ($($name:ident($($kind:ty),*) -> $result:ty;)*) => {
        $(fn $name(&self, $(_: $kind),*) -> Result<$result> {
            Err(E_NOTIMPL.into())
        })*
    };
}

impl IServiceProvider_Impl for Entry_Impl {
    fn QueryService(&self, _: *const GUID, what: *const GUID, to: *mut *mut c_void) -> Result<()> {
        unsafe { self.QueryInterface(what, to) }.ok()
    }
}

impl IShellView_Impl for Entry_Impl {
    fn SelectItem(&self, item: *const ITEMIDLIST, how: u32) -> Result<()> {
        if item.is_null() || how & SVSI_SELECT.0 as u32 == 0 {
            return Ok(());
        }
        let path = self.folder.within(item).path()?;
        let mut wanted = self.wanted.borrow_mut();
        if how & SVSI_DESELECTOTHERS.0 as u32 != 0 {
            wanted.clear();
        }
        wanted.push(path);
        // This was called from within the waiting below, which would not notice by itself.
        unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0)) }
    }
    fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT {
        E_NOTIMPL
    }
    refuse! {
        EnableModeless(BOOL) -> ();
        UIActivate(u32) -> ();
        Refresh() -> ();
        CreateViewWindow(
            Ref<IShellView>, *const FOLDERSETTINGS, Ref<IShellBrowser>, *const RECT
        ) -> HWND;
        DestroyViewWindow() -> ();
        GetCurrentInfo() -> FOLDERSETTINGS;
        AddPropertySheetPages(u32, LPFNSVADDPROPSHEETPAGE, LPARAM) -> ();
        SaveViewState() -> ();
        GetItemObject(&_SVGIO, *const GUID, *mut *mut c_void) -> ();
    }
}

impl IOleWindow_Impl for Entry_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(self.window)
    }
    refuse! {
        ContextSensitiveHelp(BOOL) -> ();
    }
}

impl IWebBrowserApp_Impl for Entry_Impl {
    fn HWND(&self) -> Result<SHANDLE_PTR> {
        Ok(SHANDLE_PTR(self.window.0 as isize))
    }
    fn Visible(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    refuse! {
        Quit() -> ();
        ClientToWindow(*mut i32, *mut i32) -> ();
        PutProperty(&BSTR, &VARIANT) -> ();
        GetProperty(&BSTR) -> VARIANT;
        Name() -> BSTR;
        FullName() -> BSTR;
        Path() -> BSTR;
        SetVisible(VARIANT_BOOL) -> ();
        StatusBar() -> VARIANT_BOOL;
        SetStatusBar(VARIANT_BOOL) -> ();
        StatusText() -> BSTR;
        SetStatusText(&BSTR) -> ();
        ToolBar() -> i32;
        SetToolBar(i32) -> ();
        MenuBar() -> VARIANT_BOOL;
        SetMenuBar(VARIANT_BOOL) -> ();
        FullScreen() -> VARIANT_BOOL;
        SetFullScreen(VARIANT_BOOL) -> ();
    }
}

impl IWebBrowser_Impl for Entry_Impl {
    /// What the window shows. The next thing asked for is the view of it, which is this as well.
    fn Document(&self) -> Result<IDispatch> {
        self.to_interface::<IWebBrowserApp>().cast()
    }
    fn Busy(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    refuse! {
        GoBack() -> ();
        GoForward() -> ();
        GoHome() -> ();
        GoSearch() -> ();
        Navigate(&BSTR, *const VARIANT, *const VARIANT, *const VARIANT, *const VARIANT) -> ();
        Refresh() -> ();
        Refresh2(*const VARIANT) -> ();
        Stop() -> ();
        Application() -> IDispatch;
        Parent() -> IDispatch;
        Container() -> IDispatch;
        TopLevelContainer() -> VARIANT_BOOL;
        Type() -> BSTR;
        Left() -> i32;
        SetLeft(i32) -> ();
        Top() -> i32;
        SetTop(i32) -> ();
        Width() -> i32;
        SetWidth(i32) -> ();
        Height() -> i32;
        SetHeight(i32) -> ();
        LocationName() -> BSTR;
        LocationURL() -> BSTR;
    }
}

impl IDispatch_Impl for Entry_Impl {
    refuse! {
        GetTypeInfoCount() -> u32;
        GetTypeInfo(u32, u32) -> ITypeInfo;
        GetIDsOfNames(*const GUID, *const PCWSTR, u32, u32, *mut i32) -> ();
        Invoke(
            i32, *const GUID, u32, DISPATCH_FLAGS, *const DISPPARAMS, *mut VARIANT,
            *mut EXCEPINFO, *mut u32
        ) -> ();
    }
}

/// Waits a moment for somebody who wants something in this folder to be selected. Needs a thread
/// that has not done anything with COM yet.
pub fn offer(window: HWND, folder: &Path, post: &Post) {
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() {
            let mut message = MSG::default();
            // From here on, this thread can be sent messages.
            let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            WAITING.store(GetCurrentThreadId(), SeqCst);
            let wanted = wait(window, folder);
            WAITING.store(0, SeqCst);
            if let Ok(wanted) = wanted
                && !wanted.is_empty()
            {
                post.send(Event::Mark(wanted));
            }
            CoUninitialize();
        }
    }
}

unsafe fn wait(window: HWND, folder: &Path) -> Result<Vec<PathBuf>> {
    unsafe {
        let folder = Place::of(folder)?;
        let place = folder.as_variant()?;
        let entry = Entry {
            window,
            folder,
            wanted: Default::default(),
        };
        let entry = windows::core::ComObject::new(entry);
        let list: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let itself: IWebBrowserApp = entry.to_interface();
        let window = window.0 as i32;
        let number = list.Register(&itself, window, SWC_BROWSER)?;
        let there = list.OnNavigate(number, &place);
        // Whoever is waiting looks at the list when something is added to it. The first time, the
        // folder was not known yet.
        if let Ok(again) = list.Register(&itself, window, SWC_BROWSER) {
            let _ = list.Revoke(again);
        }

        let end = Instant::now() + PATIENCE;
        'waiting: while there.is_ok() {
            let some = !entry.wanted.borrow().is_empty();
            let left = end.saturating_duration_since(Instant::now());
            let left = if some { PAUSE } else { left };
            let left = left.as_millis() as u32;
            if MsgWaitForMultipleObjects(None, false, left, QS_ALLINPUT) == WAIT_TIMEOUT {
                break;
            }
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_QUIT {
                    break 'waiting;
                }
                DispatchMessageW(&message);
            }
        }
        let _ = list.Revoke(number);
        Ok(entry.wanted.take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    /// Offers a folder with three files in it, and has `ask` do something with that.
    fn offered(name: &str, ask: impl FnOnce(&Path)) -> Option<Vec<PathBuf>> {
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        for file in ["a.txt", "b ü.txt", "c.txt"] {
            std::fs::write(folder.join(file), file).unwrap();
        }
        let (sender, events) = channel();
        let (ready, is_ready) = channel();
        let place = folder.clone();
        let offering = thread::spawn(move || unsafe {
            // Never shown.
            let (class, style) = (windows::core::w!("STATIC"), WINDOW_STYLE::default());
            let size = (0, 0, 10, 10);
            let window = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                None,
                style,
                size.0,
                size.1,
                size.2,
                size.3,
                None,
                None,
                None,
                None,
            );
            ready.send(()).unwrap();
            offer(window.unwrap(), &place, &Post(sender));
        });
        is_ready.recv().unwrap();
        ask(&folder);
        offering.join().unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        match events.try_recv() {
            Ok(Event::Mark(wanted)) => Some(wanted),
            _ => None,
        }
    }

    /// The entry on the list for a folder, as other programs look for it.
    unsafe fn find(folder: &Path, tries: usize) -> Option<IDispatch> {
        let list: IShellWindows =
            unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER) }.ok()?;
        let place = Place::of(folder).ok()?.as_variant().ok()?;
        let how = ShellWindowFindWindowOptions(SWFO_NEEDDISPATCH.0 | SWFO_INCLUDEPENDING.0);
        let (none, mut window) = (VARIANT::default(), 0);
        (0..tries).find_map(|_| {
            thread::sleep(Duration::from_millis(20));
            unsafe { list.FindWindowSW(&place, &none, SWC_BROWSER, &mut window, how) }.ok()
        })
    }

    fn names(wanted: Option<Vec<PathBuf>>) -> Vec<String> {
        let name = |path: &PathBuf| path.file_name().unwrap().to_string_lossy().into_owned();
        wanted.unwrap_or_default().iter().map(name).collect()
    }

    #[test]
    #[ignore = "needs the shell of a user who is logged in"]
    fn other_programs_find_the_window_and_select_files_in_it() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap() };
        let mut place = PathBuf::new();
        let wanted = offered("ariadne-mark", |folder| unsafe {
            place = folder.into();
            let found = find(folder, 200).expect("not on the list");
            let window: IWebBrowserApp = found.cast().unwrap();
            let view: IShellView = window.Document().unwrap().cast().unwrap();
            let select = |name: &str, how: i32| {
                let item = Place::of(&folder.join(name)).unwrap();
                view.SelectItem(ILFindLastID(item.0), how as u32).unwrap();
            };
            select("c.txt", SVSI_SELECT.0);
            select("a.txt", SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0);
            select("b ü.txt", SVSI_SELECT.0);
        });
        assert_eq!(names(wanted), ["a.txt", "b ü.txt"]);
        // Nothing of it stays on the list.
        std::fs::create_dir_all(&place).unwrap();
        assert!(unsafe { find(&place, 1) }.is_none());
        std::fs::remove_dir_all(place).unwrap();
    }
}
