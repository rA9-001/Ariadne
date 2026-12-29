//! Everything that belongs to the shell of Windows: opening files and its context menus.

use crate::{
    archive,
    event::{Event, Post},
    places::Place,
    unpack::Loan,
};
use std::{
    cell::RefCell,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    thread,
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::Com::*,
        UI::{
            Shell::{Common::ITEMIDLIST, *},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, PCSTR, PCWSTR, PSTR, Result},
};

/// The shell's own name for a file, freed when it is no longer needed.
struct Id(*mut ITEMIDLIST);

impl Id {
    fn new(path: &Path) -> Result<Self> {
        let mut id = std::ptr::null_mut();
        unsafe { SHParseDisplayName(&HSTRING::from(path), None::<&IBindCtx>, &mut id, 0, None)? };
        Ok(Self(id))
    }
}

impl Drop for Id {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

fn items(paths: &[PathBuf]) -> Result<IShellItemArray> {
    // What disappeared in the meantime is left out.
    let ids: Vec<Id> = paths.iter().filter_map(|path| Id::new(path).ok()).collect();
    let raw: Vec<_> = ids.iter().map(|id| id.0.cast_const()).collect();
    unsafe { SHCreateShellItemArrayFromIDLists(&raw) }
}

/// The files as an object that can be dragged into other programs.
pub fn data_object(paths: &[PathBuf]) -> Result<IDataObject> {
    unsafe { items(paths)?.BindToHandler(None::<&IBindCtx>, &BHID_DataObject) }
}

pub fn folder(path: &Path) -> Result<IShellFolder> {
    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from(path), None::<&IBindCtx>)?;
        item.BindToHandler(None::<&IBindCtx>, &BHID_SFObject)
    }
}

/// Opens files with the programs that belong to them. What Ariadne can show itself, such as the
/// folder behind a link, comes back as an event.
pub fn open(paths: Vec<PathBuf>, post: Post) {
    thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let mut error = None;
        for mut path in paths {
            let is_packed = Place::of(&path) == Place::Archive;
            if is_packed {
                match lend(&path) {
                    Ok(file) => path = file,
                    Err(what) => {
                        error = error.or(what);
                        continue;
                    }
                }
            }
            let is_link = path
                .extension()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("lnk"));
            let shown = |target: &PathBuf| target.is_dir() || archive::split(target).is_some();
            let target = is_link.then(|| link_target(&path)).flatten();
            let target = target.or_else(|| is_packed.then(|| path.clone()));
            match target.filter(shown) {
                Some(target) => post.send(Event::Go(target)),
                None => drop(run(&HSTRING::from(path.as_path()), None, path.parent())),
            }
        }
        post.send(Event::Opened(error));
    });
}

/// Unpacks a file so that its program can open it. Whatever is changed in there would be lost, so
/// it cannot be changed.
fn lend(path: &PathBuf) -> std::result::Result<PathBuf, Option<String>> {
    let loan = Loan::new(std::slice::from_ref(path));
    let loan = loan.map_err(|error| Some(crate::explain(&error)))?;
    loan.unpack()?;
    let file = loan.paths().remove(0);
    let _ = unsafe { SetFileAttributesW(&HSTRING::from(file.as_path()), FILE_ATTRIBUTE_READONLY) };
    Ok(file)
}

/// Starts whatever Windows makes of a text: a program, a document, an address.
pub fn run(what: &HSTRING, arguments: Option<&str>, folder: Option<&Path>) -> Result<()> {
    let arguments = arguments.map(HSTRING::from).unwrap_or_default();
    let folder = folder.map(HSTRING::from).unwrap_or_default();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpFile: PCWSTR(what.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        lpDirectory: PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
}

fn link_target(link: &Path) -> Option<PathBuf> {
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        shell
            .cast::<IPersistFile>()
            .ok()?
            .Load(&HSTRING::from(link), STGM_READ)
            .ok()?;
        let mut target = [0u16; 1024];
        shell.GetPath(&mut target, std::ptr::null_mut(), 0).ok()?;
        let end = target.iter().position(|&c| c == 0)?;
        (end > 0).then(|| OsString::from_wide(&target[..end]).into())
    }
}

/// Does what the entry of a context menu with this name would do.
pub fn invoke(window: HWND, target: Target, verb: &str) -> Result<()> {
    unsafe {
        let menu = target.menu(window)?;
        let native = Menu(CreatePopupMenu()?);
        menu.QueryContextMenu(native.0, 0, FIRST, LAST, CMF_NORMAL)
            .ok()?;
        let verb: Vec<u8> = verb.bytes().chain([0]).collect();
        let command = CMINVOKECOMMANDINFO {
            cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
            hwnd: window,
            lpVerb: PCSTR(verb.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        menu.InvokeCommand(&command)
    }
}

// ----------------------------------------------------------------------
//  Context menus
// ----------------------------------------------------------------------

/// Numbers of the entries that come from the shell. Below are Ariadne's own.
const FIRST: u32 = 100;
const LAST: u32 = 0x7FFF;

/// What was chosen in a menu.
pub enum Chosen {
    /// One of the entries passed in, by its position.
    Own(usize),
    /// An entry of the shell that Ariadne does itself, such as "rename".
    Verb(String),
    /// The shell took care of it.
    Done,
    Nothing,
}

thread_local! {
    /// The shell draws some entries itself and fills some submenus when they open. While a menu is
    /// open, the window passes on the messages about that.
    static MENU: RefCell<Option<IContextMenu2>> = const { RefCell::new(None) };
}

/// Returns the answer to a menu message, if a menu of the shell is open.
pub fn menu_message(message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let menu = MENU.with(|menu| menu.try_borrow().ok()?.clone())?;
    unsafe {
        if let Ok(menu) = menu.cast::<IContextMenu3>() {
            let mut result = LRESULT(0);
            menu.HandleMenuMsg2(message, wparam, lparam, Some(&mut result))
                .ok()?;
            return Some(result);
        }
        menu.HandleMenuMsg(message, wparam, lparam).ok()?;
        Some(LRESULT(if message == WM_MENUCHAR { 0 } else { 1 }))
    }
}

pub struct Entry<'a> {
    pub text: &'a str,
    pub enabled: bool,
    pub checked: bool,
    /// A line in front of it.
    pub apart: bool,
}

impl<'a> Entry<'a> {
    pub fn new(text: &'a str) -> Self {
        Self {
            text,
            enabled: true,
            checked: false,
            apart: false,
        }
    }
}

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

impl Menu {
    fn new(entries: &[Entry]) -> Result<Self> {
        let menu = Self(unsafe { CreatePopupMenu()? });
        for (i, entry) in entries.iter().enumerate() {
            let mut flags = MF_STRING;
            if !entry.enabled {
                flags |= MF_GRAYED;
            }
            if entry.checked {
                flags |= MF_CHECKED;
            }
            unsafe {
                if entry.apart {
                    AppendMenuW(menu.0, MF_SEPARATOR, 0, None)?;
                }
                // A single "&" would underline the next letter.
                let text = HSTRING::from(entry.text.replace('&', "&&"));
                AppendMenuW(menu.0, flags, i + 1, &text)?;
            }
        }
        Ok(menu)
    }

    fn show(&self, window: HWND, at: POINT) -> u32 {
        let flags = TPM_RETURNCMD | TPM_RIGHTBUTTON;
        unsafe { TrackPopupMenuEx(self.0, flags.0, at.x, at.y, window, None).0 as u32 }
    }
}

/// A menu with only Ariadne's own entries.
pub fn own_menu(window: HWND, at: POINT, entries: &[Entry]) -> Option<usize> {
    let chosen = Menu::new(entries).ok()?.show(window, at);
    (chosen as usize).checked_sub(1)
}

/// The menu of the shell for files, or for the inside of a folder, below Ariadne's own entries.
pub fn menu(window: HWND, at: POINT, target: Target, entries: &[Entry]) -> Result<Chosen> {
    let extended = unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
        GetKeyState(VK_SHIFT.0 as i32) < 0
    };
    let own = Menu::new(entries)?;
    let shell = target.menu(window)?;
    let mut flags = match target {
        Target::Files(_) => CMF_CANRENAME | CMF_ITEMMENU,
        Target::Place(_) => CMF_ITEMMENU,
        Target::Inside(_) => CMF_NODEFAULT,
    };
    if extended {
        flags |= CMF_EXTENDEDVERBS;
    }
    unsafe {
        if !entries.is_empty() {
            AppendMenuW(own.0, MF_SEPARATOR, 0, None)?;
        }
        let position = GetMenuItemCount(Some(own.0)).max(0) as u32;
        shell
            .QueryContextMenu(own.0, position, FIRST, LAST, flags)
            .ok()?;
        MENU.set(shell.cast().ok());
        let chosen = own.show(window, at);
        MENU.set(None);
        match chosen {
            0 => Ok(Chosen::Nothing),
            1..FIRST => Ok(Chosen::Own(chosen as usize - 1)),
            _ => {
                let offset = (chosen - FIRST) as usize;
                let mut verb = [0u8; 128];
                let text = PSTR(verb.as_mut_ptr());
                // Not every entry has a name.
                let _ = shell.GetCommandString(offset, GCS_VERBA, None, text, verb.len() as u32);
                let end = verb.iter().position(|&c| c == 0).unwrap_or(0);
                let verb = String::from_utf8_lossy(&verb[..end]).to_ascii_lowercase();
                if matches!(
                    verb.as_str(),
                    "rename" | "cut" | "copy" | "paste" | "delete" | "open" | "opennewwindow"
                ) {
                    return Ok(Chosen::Verb(verb));
                }
                let folder = match &target {
                    Target::Files(paths) => paths[0].parent().map(HSTRING::from),
                    Target::Place(path) | Target::Inside(path) => {
                        Some(HSTRING::from(path.as_path()))
                    }
                };
                let folder = folder.unwrap_or_default();
                let command = CMINVOKECOMMANDINFOEX {
                    cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                    fMask: SEE_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                    hwnd: window,
                    // A small number in place of a pointer stands for the position in the menu.
                    lpVerb: PCSTR(offset as *const u8),
                    lpVerbW: PCWSTR(offset as *const u16),
                    lpDirectoryW: PCWSTR(folder.as_ptr()),
                    nShow: SW_SHOWNORMAL.0,
                    ptInvoke: at,
                    ..Default::default()
                };
                shell.InvokeCommand((&raw const command).cast())?;
                Ok(Chosen::Done)
            }
        }
    }
}

/// What a menu is about.
pub enum Target {
    Files(Vec<PathBuf>),
    /// A folder outside of the list, which cannot be renamed there.
    Place(PathBuf),
    /// The empty space in a folder.
    Inside(PathBuf),
}

impl Target {
    fn menu(&self, window: HWND) -> Result<IContextMenu> {
        unsafe {
            match self {
                Self::Files(paths) => {
                    items(paths)?.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject)
                }
                Self::Place(path) => {
                    let paths = std::slice::from_ref(path);
                    items(paths)?.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject)
                }
                Self::Inside(path) => folder(path)?.CreateViewObject(window),
            }
        }
    }
}

/// Whether a path leads to a folder. Asks the disk, or the network.
pub fn is_folder(path: &Path) -> bool {
    let attributes = unsafe { GetFileAttributesW(&crate::listing::verbatim(path)) };
    attributes != INVALID_FILE_ATTRIBUTES && attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
}
