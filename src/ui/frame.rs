//! The frame of the window: Windows still moves, resizes and arranges it, but the title bar is
//! drawn here, because the tabs are in it.

use super::{App, CLASS, layout::Hit, module, procedure, with};
use crate::gfx::colorref;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::{BOOL, PCWSTR, w},
};

pub fn create(app: &App) -> Option<HWND> {
    unsafe {
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(procedure),
            hInstance: module(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // What a window shows that is being enlarged, before it is drawn.
            hbrBackground: CreateSolidBrush(colorref(app.theme.page)),
            lpszClassName: CLASS,
            ..Default::default()
        };
        // Asked before there is a window of this program.
        let other = FindWindowW(CLASS, None).ok();
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("Ariadne"),
            // Children are left out when the window draws itself.
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(module()),
            None,
        )
        .ok()?;
        place(window, app, other);
        Some(window)
    }
}

/// Gives the window the icon that is embedded at build time. Windows takes a while to unpack it,
/// which it can do while the window is made.
pub fn load_icon() -> isize {
    let icon = unsafe { LoadIconW(Some(module()), PCWSTR(1 as _)) };
    icon.map_or(0, |icon| icon.0 as isize)
}

pub fn set_icon(window: HWND, icon: isize) {
    unsafe { SetClassLongPtrW(window, GCLP_HICON, icon) };
}

/// Puts the window where the last one was. If that is off the screen now, Windows moves it.
fn place(window: HWND, app: &App, other: Option<HWND>) {
    let settings = &app.settings;
    let dpi = unsafe { GetDpiForWindow(window) } as i32;
    let mut area = RECT::default();
    match settings.window {
        Some([left, top, width, height]) => {
            // Two windows in the same place look like one.
            let shift = if other.is_some() { 28 * dpi / 96 } else { 0 };
            let (left, top) = (left + shift, top + shift);
            area = RECT {
                left,
                top,
                right: left + width,
                bottom: top + height,
            };
        }
        None => unsafe {
            let _ = GetWindowRect(window, &mut area);
            (area.right, area.bottom) = (area.left + 1040 * dpi / 96, area.top + 680 * dpi / 96);
        },
    }
    let placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        showCmd: SW_HIDE.0 as u32,
        rcNormalPosition: area,
        ..Default::default()
    };
    let _ = unsafe { SetWindowPlacement(window, &placement) };
}

/// Position and size when not maximised, and whether the window is.
pub fn placement(window: HWND) -> ([i32; 4], bool) {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GetWindowPlacement(window, &mut placement) };
    let area = placement.rcNormalPosition;
    let maximised = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
        || placement.flags.contains(WPF_RESTORETOMAXIMIZED);
    (
        [
            area.left,
            area.top,
            area.right - area.left,
            area.bottom - area.top,
        ],
        maximised,
    )
}

/// Shows the window once it is complete, instead of an empty one that is then filled.
pub fn show(window: HWND) {
    let cloak = |on: bool| {
        let on = BOOL::from(on);
        let _ = unsafe { DwmSetWindowAttribute(window, DWMWA_CLOAK, (&raw const on).cast(), 4) };
    };
    let maximised = with(|app| app.settings.maximized) == Some(true);
    cloak(true);
    unsafe {
        let _ = ShowWindow(
            window,
            if maximised {
                SW_SHOWMAXIMIZED
            } else {
                SW_SHOWNORMAL
            },
        );
        let _ = UpdateWindow(window);
    }
    cloak(false);
}

/// Takes the title bar away from Windows and leaves the borders to it.
pub fn client_area(window: HWND, lparam: LPARAM) -> LRESULT {
    unsafe {
        let area = &mut (*(lparam.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
        let top = area.top;
        DefWindowProcW(window, WM_NCCALCSIZE, WPARAM(1), lparam);
        area.top = top;
        // A maximised window is larger than the screen by its borders.
        if IsZoomed(window).as_bool() {
            area.top += border(window);
        }
        LRESULT(0)
    }
}

fn border(window: HWND) -> i32 {
    unsafe {
        let dpi = GetDpiForWindow(window);
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

pub fn hit_test(window: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let result = unsafe { DefWindowProcW(window, WM_NCHITTEST, wparam, lparam) };
    if result.0 != HTCLIENT as isize {
        return result;
    }
    let mut point = POINT {
        x: lparam.0 as i16 as i32,
        y: (lparam.0 >> 16) as i16 as i32,
    };
    let zoomed = unsafe {
        let _ = ScreenToClient(window, &mut point);
        IsZoomed(window).as_bool()
    };
    // The upper border went away together with the title bar.
    if !zoomed && point.y < border(window) / 2 {
        return LRESULT(HTTOP as isize);
    }
    let hit = with(|app| app.hit(point.x, point.y)).flatten();
    LRESULT(match hit {
        Some(Hit::Title) => HTCAPTION,
        Some(Hit::Maximise) => HTMAXBUTTON,
        _ => HTCLIENT,
    } as isize)
}

pub fn toggle_maximised(window: HWND) {
    unsafe {
        let how = if IsZoomed(window).as_bool() {
            SW_RESTORE
        } else {
            SW_MAXIMIZE
        };
        let _ = ShowWindow(window, how);
    }
}
