//! The colours, dark or light as set in Windows.

use crate::{gfx::Color, registry};
use windows::Win32::{Foundation::HWND, Graphics::Dwm::*, System::LibraryLoader::*};
use windows::core::{BOOL, PCSTR, w};

#[derive(Clone, Copy, PartialEq)]
pub struct Theme {
    pub dark: bool,
    /// Behind the tabs and the sidebar.
    pub frame: Color,
    /// Behind the list.
    pub page: Color,
    /// Input fields and cards.
    pub field: Color,
    pub line: Color,
    pub hover: Color,
    pub selected: Color,
    /// The selection while another window is in front.
    pub resting: Color,
    pub text: Color,
    pub dim: Color,
    pub faint: Color,
    /// Ariadne's thread, and everything that belongs to it.
    pub thread: Color,
    pub warning: Color,
    /// The box that is drawn around files with the mouse.
    pub band: Color,
}

const DARK: Theme = Theme {
    dark: true,
    frame: 0xFF0B_0C10,
    page: 0xFF12_1318,
    field: 0xFF1B_1D24,
    line: 0xFF23_252E,
    hover: 0xFF1D_1F27,
    selected: 0xFF2C_3140,
    resting: 0xFF23_262F,
    text: 0xFFEC_EDF1,
    dim: 0xFF9C_A1AE,
    faint: 0xFF66_6B79,
    thread: 0xFFE0_3A48,
    warning: 0xFFE8_A33D,
    band: 0x306C_8CD0,
};

const LIGHT: Theme = Theme {
    dark: false,
    frame: 0xFFEE_EFF3,
    page: 0xFFFD_FDFE,
    field: 0xFFF4_F5F8,
    line: 0xFFDF_E1E8,
    hover: 0xFFEF_F1F5,
    selected: 0xFFD8_E1F3,
    resting: 0xFFE4_E6EC,
    text: 0xFF1A_1C22,
    dim: 0xFF5C_6270,
    faint: 0xFF94_9AA8,
    thread: 0xFFCC_2636,
    warning: 0xFFB8_7410,
    band: 0x3040_70C0,
};

impl Theme {
    pub fn of_windows() -> Self {
        const PLACE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
        let light = registry::number(registry::USER, PLACE, "AppsUseLightTheme");
        if light == Some(0) { DARK } else { LIGHT }
    }

    /// Title bar shadow, menus and dialogs come from Windows and have to be told.
    pub fn apply(&self, window: HWND) {
        let dark = BOOL::from(self.dark);
        let _ = unsafe {
            let value = (&raw const dark).cast();
            DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, value, 4)
        };
        dark_menus(self.dark);
    }
}

/// Dark menus have existed since Windows 10 1903, without a name but with a number that has stayed
/// the same ever since. If it is missing, menus are light.
fn dark_menus(dark: bool) {
    unsafe {
        let Ok(uxtheme) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
        else {
            return;
        };
        const SET_PREFERRED_APP_MODE: usize = 135;
        const FLUSH_MENU_THEMES: usize = 136;
        let ordinal = |number: usize| GetProcAddress(uxtheme, PCSTR(number as *const u8));
        if let (Some(set), Some(flush)) =
            (ordinal(SET_PREFERRED_APP_MODE), ordinal(FLUSH_MENU_THEMES))
        {
            const FORCE_DARK: i32 = 2;
            const FORCE_LIGHT: i32 = 3;
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            set(if dark { FORCE_DARK } else { FORCE_LIGHT });
            flush();
        }
    }
}
