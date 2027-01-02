//! What the mouse and the keyboard do.

use super::{
    App,
    edit::Kind,
    layout::{Hit, SCROLL},
    modal::Later,
    view::How,
    with,
};
use crate::{
    archive,
    gfx::{Font, Rect},
    places::{self, Place},
    settings::Settings,
    sort::Column,
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    System::SystemServices::MK_LBUTTON,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

/// What the pressed mouse button is doing.
pub enum Press {
    /// Something that acts when the button is released on it.
    Button(Hit),
    Tab(usize),
    /// A folder the user put into the sidebar, and whether it is somewhere else now.
    Pin(usize, bool),
    /// Files that will be dragged if the mouse moves. If it does not, only `alone` stays selected.
    Items {
        at: (i32, i32),
        alone: Option<usize>,
    },
    /// A box around files. Both corners are in the list, not in the window, so that it can scroll.
    Band {
        from: (i32, i32),
        to: (i32, i32),
        before: Vec<bool>,
    },
    /// The handle of the scroll bar, held this far from its upper end.
    Scroll(i32),
}

/// Typing pauses this long before a new name is looked for.
const TYPING: Duration = Duration::from_millis(900);
const SCROLL_TIMER: usize = 1;

pub fn is_held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(key.0 as i32) < 0 }
}

/// Asks to be told when the mouse leaves the window.
pub fn track(window: HWND, frame: bool) {
    let mut track = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: if frame {
            TME_LEAVE | TME_NONCLIENT
        } else {
            TME_LEAVE
        },
        hwndTrack: window,
        dwHoverTime: 0,
    };
    let _ = unsafe { TrackMouseEvent(&mut track) };
}

/// Keys that mean something else than letters while the input field has the keyboard. Returns
/// whether the message is dealt with.
pub fn for_edit(message: &MSG) -> bool {
    matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN)
        && with(|app| match &app.edit {
            Some(edit) if edit.window == message.hwnd => app.edit_key(message.wParam.0 as u16),
            _ => false,
        }) == Some(true)
}

impl App {
    // ---------- Mouse ----------

    pub fn set_hot(&mut self, hit: Option<Hit>) {
        // The empty part of the list and of the title bar do not light up.
        let hit = hit.filter(|hit| !matches!(hit, Hit::Space | Hit::Title));
        if self.hot != hit {
            let old = std::mem::replace(&mut self.hot, hit);
            for hit in [old, hit].into_iter().flatten() {
                // A tab and the cross in it light up together.
                let hit = if let Hit::CloseTab(i) = hit {
                    Hit::Tab(i)
                } else {
                    hit
                };
                self.redraw(self.area(hit));
            }
        }
    }

    pub fn mouse_moved(&mut self, x: i32, y: i32, buttons: WPARAM) {
        track(self.window, false);
        let Some(press) = &mut self.press else {
            return self.set_hot(self.hit(x, y));
        };
        if buttons.0 & MK_LBUTTON.0 as usize == 0 {
            // The button was released where nobody told this window.
            return self.press_lost();
        }
        match press {
            Press::Button(hit) => {
                let hit = *hit;
                self.set_hot(self.hit(x, y).filter(|&other| other == hit));
            }
            // Drives stay where they are, and what was deleted is restored first.
            Press::Items { .. } if !self.tabs[self.active].can_be_copied() => {}
            Press::Items { at, .. } => {
                let (dx, dy) = (x - at.0, y - at.1);
                if dx.abs().max(dy.abs()) > self.px(4) {
                    self.press = None;
                    let _ = unsafe { ReleaseCapture() };
                    self.later.push(Later::Drag(self.tab().selection()));
                }
            }
            Press::Tab(from) => {
                let from = *from;
                if let Some(Hit::Tab(to) | Hit::CloseTab(to)) = self.hit(x, self.layout.title.b - 1)
                    && to != from
                {
                    self.tabs.swap(from, to);
                    self.active = to;
                    self.press = Some(Press::Tab(to));
                    self.redraw(self.layout.title);
                }
            }
            Press::Pin(from, _) => {
                let from = *from;
                if let Some(Hit::Pin(to)) = self.hit(x, y)
                    && to != from
                {
                    let pin = self.settings.pins.remove(from);
                    self.settings.pins.insert(to, pin);
                    self.press = Some(Press::Pin(to, true));
                    self.redraw(self.layout.side);
                }
            }
            Press::Scroll(grab) => {
                let track = self.layout.list;
                let offset = y - track.t - *grab;
                let (row, least) = (self.row(), self.px(super::layout::HANDLE));
                self.tab_mut()
                    .view
                    .drag(offset, row, track.h(), track.h(), least);
                self.redraw_list();
            }
            Press::Band { .. } => self.stretch_band(x, y),
        }
    }

    fn stretch_band(&mut self, x: i32, y: i32) {
        let (list, row, scroll) = (self.layout.list, self.row(), self.px(SCROLL));
        // Beyond the edge, the list follows, the faster the further away.
        let beyond = (y - list.b).max(0) - (list.t - y).max(0);
        if beyond != 0 {
            self.tab_mut()
                .view
                .scroll(beyond.clamp(-row * 2, row * 2) / 2, row, list.h());
            unsafe { SetTimer(Some(self.window), SCROLL_TIMER, 16, None) };
        }
        let top = self.tab().view.top;
        let (x, y) = (
            x.clamp(list.l, list.r - 1),
            y.clamp(list.t, list.b - 1) - list.t + top,
        );
        let Some(Press::Band { from, to, before }) = &mut self.press else {
            return;
        };
        *to = (x, y);
        let (first, last) = (from.1.min(y) / row, from.1.max(y) / row + 1);
        let view = &mut self.tabs[self.active].view;
        let across = view.across.max(1);
        let width = ((list.w() - scroll) / across as i32).max(1);
        let (left, right) = (from.0.min(x) - list.l, from.0.max(x) - list.l);
        let (left, right) = ((left / width) as usize, (right / width) as usize);
        view.band(before, |line, column| {
            (first as usize..last as usize).contains(&line)
                && (across == 1 || (left..=right).contains(&column))
        });
        self.redraw_list();
    }

    /// The box that is being drawn, in the coordinates of the window.
    pub fn band(&self) -> Option<Rect> {
        let Some(Press::Band { from, to, .. }) = &self.press else {
            return None;
        };
        if (from.0 - to.0).abs().max((from.1 - to.1).abs()) <= self.px(3) {
            return None;
        }
        let shift = self.layout.list.t - self.tab().view.top;
        let (l, r) = (from.0.min(to.0), from.0.max(to.0));
        Some(Rect::new(
            l,
            from.1.min(to.1) + shift,
            r,
            from.1.max(to.1) + shift,
        ))
    }

    pub fn is_scrolling(&self) -> bool {
        matches!(self.press, Some(Press::Scroll(_)))
    }

    /// While a box is drawn beyond the edge, the list keeps moving under a mouse that does not.
    pub fn keep_scrolling(&mut self) {
        let _ = unsafe { KillTimer(Some(self.window), SCROLL_TIMER) };
        if let Some(Press::Band { .. }) = self.press {
            let (x, y) = self.pointer();
            self.stretch_band(x, y);
        }
    }

    fn pointer(&self) -> (i32, i32) {
        let mut point = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut point);
            let _ = ScreenToClient(self.window, &mut point);
        }
        (point.x, point.y)
    }

    fn how(&self) -> How {
        match (is_held(VK_SHIFT), is_held(VK_CONTROL)) {
            (true, _) => How::UpTo,
            (_, true) => How::Also,
            _ => How::Alone,
        }
    }

    /// Whether a point is on the icon or the name of a file, and not behind it.
    fn is_on_name(&mut self, position: usize, x: i32) -> bool {
        let tab = &self.tabs[self.active];
        let name = tab
            .listing
            .name(&tab.listing.entries[tab.view.entry(position)]);
        let width = self
            .canvas
            .as_mut()
            .map_or(0, |canvas| canvas.measure(Font::Body, name));
        x < self.layout.list.l + self.px(12 + 16 + 8 + 6) + width
    }

    pub fn mouse_down(&mut self, x: i32, y: i32, _: WPARAM) {
        self.finish_edit();
        if self.notice.take().is_some() {
            self.redraw(self.layout.status);
        }
        let Some(hit) = self.hit(x, y) else {
            return;
        };
        unsafe { SetCapture(self.window) };
        let top = self.tab().view.top;
        let in_list = (x, y - self.layout.list.t + top);
        let how = self.how();
        self.press = Some(match hit {
            Hit::Tab(i) => {
                if i != self.active {
                    self.show_tab(i);
                }
                Press::Tab(i)
            }
            Hit::Pin(i) => Press::Pin(i, false),
            Hit::Item(position) => {
                let selected = self.tab().view.is_selected(position);
                let on_name = self.tab().has_tiles() || self.is_on_name(position, x);
                let view = &mut self.tab_mut().view;
                let plain = how == How::Alone;
                if !(plain && selected) {
                    view.select(position, how);
                }
                self.redraw_list();
                if plain && !selected && !on_name {
                    let before = vec![false; self.tab().listing.entries.len()];
                    Press::Band {
                        from: in_list,
                        to: in_list,
                        before,
                    }
                } else {
                    let alone = (plain && selected).then_some(position);
                    Press::Items { at: (x, y), alone }
                }
            }
            Hit::Space => {
                let view = &mut self.tab_mut().view;
                if how == How::Alone {
                    view.clear();
                }
                let before = view.marks();
                self.redraw_list();
                if self.tab().shows_drives() {
                    Press::Button(hit)
                } else {
                    Press::Band {
                        from: in_list,
                        to: in_list,
                        before,
                    }
                }
            }
            Hit::Scroll => match self.handle() {
                Some(handle) if y >= handle.t && y < handle.b => Press::Scroll(y - handle.t),
                Some(handle) => {
                    let (row, height) = (self.row(), self.layout.list.h());
                    let by = if y < handle.t {
                        row - height
                    } else {
                        height - row
                    };
                    self.tab_mut().view.scroll(by, row, height);
                    self.redraw_list();
                    Press::Button(hit)
                }
                None => Press::Button(hit),
            },
            _ => Press::Button(hit),
        });
    }

    pub fn mouse_up(&mut self, x: i32, y: i32) {
        let press = self.press.take();
        let _ = unsafe { ReleaseCapture() };
        match press {
            Some(Press::Button(hit)) if self.hit(x, y) == Some(hit) => self.click(hit),
            Some(Press::Pin(i, false)) if self.hit(x, y) == Some(Hit::Pin(i)) => {
                self.click(Hit::Pin(i));
            }
            Some(Press::Pin(_, true)) => {
                let pins = self.settings.pins.clone();
                let sorted = |settings: &mut Settings| settings.pins = pins.clone();
                self.settings.change(sorted);
            }
            Some(Press::Items {
                alone: Some(position),
                ..
            }) => {
                self.tab_mut().view.select(position, How::Alone);
                self.redraw_list();
            }
            Some(Press::Band { .. } | Press::Scroll(_)) => self.redraw_list(),
            _ => {}
        }
        self.set_hot(self.hit(x, y));
    }

    /// Another window took the mouse away.
    pub fn press_lost(&mut self) {
        if self.press.take().is_some() {
            self.redraw_list();
        }
    }

    fn click(&mut self, hit: Hit) {
        match hit {
            Hit::CloseTab(i) => self.close_tab(i),
            Hit::NewTab => self.new_tab(),
            Hit::Minimise => self.later.push(Later::Minimise),
            Hit::Close => self.later.push(Later::Close),
            Hit::Back => self.step(true),
            Hit::Forward => self.step(false),
            Hit::Up => self.up(),
            Hit::Path => self.edit_path(),
            Hit::Search => self.edit_search(),
            Hit::ClearSearch => self.clear_search(),
            Hit::Conditions => {
                let area = self.area(hit);
                self.later
                    .push(Later::Conditions(self.on_screen(area.l, area.b)));
            }
            Hit::Column(column) => self.sort_by(column),
            Hit::Restore => self.restore(),
            Hit::Unpack if self.tab().error.is_none() => self.unpack(),
            Hit::EmptyBin if self.tab().view.len() > 0 => self.later.push(Later::EmptyBin),
            Hit::Menu => {
                let area = self.area(hit);
                self.later
                    .push(Later::AppMenu(self.on_screen(area.l, area.b)));
            }
            _ => {
                if let Some(path) = self.place(hit) {
                    self.go(path);
                }
            }
        }
    }

    /// The folder behind something that is not in the list.
    fn place(&self, hit: Hit) -> Option<PathBuf> {
        Some(match hit {
            Hit::Computer => places::COMPUTER.into(),
            Hit::RecycleBin => places::RECYCLE_BIN.into(),
            Hit::Known(i) => self.known.get(i)?.path.clone(),
            Hit::Pin(i) => self.settings.pins.get(i)?.clone(),
            Hit::Drive(i) => self.drives.get(i)?.root.clone(),
            Hit::Crumb(i) => self.layout.crumbs.get(i)?.path.clone(),
            _ => return None,
        })
    }

    pub fn double_click(&mut self, x: i32, y: i32, buttons: WPARAM) {
        match self.hit(x, y) {
            Some(Hit::Item(_)) if self.how() == How::Alone => self.open(),
            _ => self.mouse_down(x, y, buttons),
        }
    }

    pub fn middle_click(&mut self, x: i32, y: i32) {
        self.finish_edit();
        match self.hit(x, y) {
            Some(Hit::Tab(i) | Hit::CloseTab(i)) => self.close_tab(i),
            Some(Hit::Item(position)) => {
                let tab = self.tab();
                let index = tab.view.entry(position);
                if tab.opens_here(index) {
                    self.open_tab(tab.listing.path(index), false);
                }
            }
            Some(hit) => {
                if let Some(path) = self.place(hit) {
                    self.open_tab(path, false);
                }
            }
            None => {}
        }
    }

    pub fn right_down(&mut self, x: i32, y: i32, _: WPARAM) {
        self.finish_edit();
        match self.hit(x, y) {
            Some(Hit::Item(position)) if !self.tab().view.is_selected(position) => {
                self.tab_mut().view.select(position, How::Alone);
            }
            Some(Hit::Item(position)) => self.tab_mut().view.look_at(position),
            Some(Hit::Space) => self.tab_mut().view.clear(),
            _ => return,
        }
        self.redraw_list();
    }

    pub fn right_click(&mut self, x: i32, y: i32) {
        let at = self.on_screen(x, y);
        let hit = self.hit(x, y);
        match hit {
            Some(Hit::Item(_)) => self.list_menu(true, at),
            Some(Hit::Space) => self.list_menu(false, at),
            Some(Hit::RecycleBin) => self.later.push(Later::BinMenu(at)),
            _ => {
                let path = hit.and_then(|hit| self.place(hit));
                let has_menu =
                    |path: &PathBuf| matches!(Place::of(path), Place::Folder | Place::Archive);
                if let Some(path) = path.filter(has_menu) {
                    self.later.push(Later::PlaceMenu(path, at));
                }
            }
        }
    }

    /// The menu for what is selected, or for the place itself.
    fn list_menu(&mut self, selected: bool, at: POINT) {
        let tab = self.tab();
        let menu = match (tab.place(), selected) {
            (Place::Archive, _) => Some(Later::PackedMenu(at)),
            _ if tab.search.is_some() => selected.then_some(Later::FileMenu(at)),
            (Place::Folder, true) => Some(Later::FileMenu(at)),
            (Place::Folder, false) => Some(Later::FolderMenu(at)),
            (Place::Computer | Place::Network | Place::Server, true) => {
                self.focused_path().map(|path| Later::PlaceMenu(path, at))
            }
            (Place::Computer | Place::Network | Place::Server, false) => None,
            (Place::RecycleBin, _) => Some(Later::DeletedMenu(at)),
        };
        self.later.extend(menu);
    }

    pub fn menu_by_key(&mut self) {
        let list = self.layout.list;
        let focus = self
            .tab()
            .view
            .focus
            .filter(|_| self.tab().view.count() > 0);
        match focus {
            Some(focus) => {
                self.reveal(focus);
                let line = self.line(focus);
                self.list_menu(true, self.on_screen(line.l + self.px(40), line.b));
            }
            None => self.list_menu(false, self.on_screen(list.l, list.t)),
        }
    }

    fn on_screen(&self, x: i32, y: i32) -> POINT {
        let mut point = POINT { x, y };
        let _ = unsafe { ClientToScreen(self.window, &mut point) };
        point
    }

    pub fn wheel(&mut self, turned: i32) {
        let mut lines = 3u32;
        let place = Some((&raw mut lines).cast());
        let no_flags = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
        let _ = unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, place, no_flags) };
        let (row, height) = (self.row(), self.layout.list.h());
        // Windows says "a whole page" with the largest number there is.
        let notch = (lines as i64 * row as i64).min(height as i64) as i32;
        let (x, y) = self.pointer();
        // The sidebar goes line by line, and only if there is no room for all of them.
        let side = self.layout.side_last > 0 && self.layout.side.contains(x, y);
        // A touchpad sends parts of a notch, which add up.
        self.wheel += turned * if side { 3 } else { notch };
        let by = self.wheel / 120;
        self.wheel -= by * 120;
        if side {
            self.side_top = self.side_top.saturating_add_signed(-by as isize);
            return self.redraw(self.layout.side);
        }
        let before = self.tab().view.top;
        self.tab_mut().view.scroll(-by, row, height);
        if self.tab().view.top != before {
            self.hot = self.hit(x, y).filter(|hit| *hit != Hit::Space);
            self.redraw_list();
        }
    }

    // ---------- Keyboard ----------

    fn new_tab(&mut self) {
        self.open_tab(places::COMPUTER.into(), true);
    }

    fn edit_path(&mut self) {
        let path = self.tab().address().unwrap_or(Path::new(""));
        let path = path.to_string_lossy().into_owned();
        self.begin_edit(Kind::Path, &path, (0, -1));
    }

    fn edit_search(&mut self) {
        let query = self.tab().query.clone();
        self.begin_edit(Kind::Search, &query, (0, -1));
    }

    fn sort_by(&mut self, column: Column) {
        let hidden = self.settings.hidden;
        let tab = self.tab_mut();
        tab.sort_by(column);
        tab.arrange(hidden);
        // What a search found is only in an order for as long as it is there.
        if tab.search.is_none() {
            let (path, order) = (tab.path.clone(), tab.order);
            let change = |settings: &mut Settings| settings.set_order(&path, order);
            if self.settings.keep_orders {
                self.settings.change(change);
            } else {
                change(&mut self.settings);
            }
        }
        self.redraw_all();
    }

    /// Shows when the files were created, or not any more.
    pub fn toggle_created(&mut self) {
        let created = !self.settings.created;
        self.settings.change(|settings| {
            settings.created = created;
            // Without the column, nobody could see what the order is.
            settings.orders.retain(|(path, order)| {
                created || order.by != Column::Created || places::is_downloads(path)
            });
        });
        let tab = self.tab();
        if tab.target().is_some() && tab.search.is_none() {
            self.read();
        }
        self.redraw_all();
    }

    /// Shows what pictures and videos look like, or not any more.
    pub fn toggle_previews(&mut self) {
        let previews = !self.settings.previews;
        self.settings
            .change(|settings| settings.previews = previews);
        for tab in &mut self.tabs {
            tab.choose_previews(previews);
        }
        self.arrange();
        if let Some(focus) = self.tab().view.focus {
            self.reveal(focus);
        }
        self.redraw_all();
    }

    /// Finds out how large folders are, or not any more.
    pub fn toggle_sizes(&mut self) {
        let sizes = !self.settings.sizes;
        self.settings.change(|settings| settings.sizes = sizes);
        let tab = self.tab_mut();
        tab.measure = None;
        if tab.target().is_some() && tab.search.is_none() {
            tab.listing.set_sizes(|_, _| 0);
            self.read();
        }
        self.redraw_all();
    }

    pub fn toggle_hidden(&mut self) {
        let hidden = !self.settings.hidden;
        self.settings.change(|settings| settings.hidden = hidden);
        self.tabs.iter_mut().for_each(|tab| tab.arrange(hidden));
        self.redraw_all();
    }

    /// Returns whether the key means anything here.
    pub fn key(&mut self, key: u16) -> bool {
        let (ctrl, shift, alt) = (is_held(VK_CONTROL), is_held(VK_SHIFT), is_held(VK_MENU));
        if self.notice.take().is_some() {
            self.redraw(self.layout.status);
        }
        let letter = char::from_u32(key as u32).filter(char::is_ascii_alphanumeric);
        if alt {
            match (VIRTUAL_KEY(key), letter) {
                (VK_LEFT, _) => self.step(true),
                (VK_RIGHT, _) => self.step(false),
                (VK_UP, _) => self.up(),
                (VK_RETURN, _) => {
                    let tab = self.tab();
                    let mut paths = tab.selection();
                    // What the shell says about a deleted file is not what it was.
                    if paths.is_empty() || tab.shows_bin() {
                        paths = vec![tab.path.clone()];
                    }
                    if let Some((file, _)) = archive::split(&tab.path) {
                        paths = vec![file];
                    }
                    self.later.push(Later::Properties(paths));
                }
                (_, Some('D')) => self.edit_path(),
                _ => return false,
            }
            return true;
        }
        if ctrl {
            match (VIRTUAL_KEY(key), letter) {
                (VK_TAB, _) => {
                    let count = self.tabs.len();
                    let next = self.active + if shift { count - 1 } else { 1 };
                    self.show_tab(next % count);
                }
                (_, Some(number @ '1'..='9')) => {
                    // Ctrl+9 is the last tab, as in browsers.
                    let last = self.tabs.len() - 1;
                    let index = if number == '9' {
                        last
                    } else {
                        number as usize - '1' as usize
                    };
                    if index <= last {
                        self.show_tab(index);
                    }
                }
                (_, Some('A')) => {
                    self.tab_mut().view.select_all();
                    self.redraw_list();
                }
                (_, Some('C')) if shift => {
                    let tab = self.tab();
                    let mut paths = if tab.shows_bin() {
                        tab.origins()
                    } else {
                        tab.selection()
                    };
                    if paths.is_empty() {
                        paths.extend(tab.address().map(PathBuf::from));
                    }
                    self.copy_paths(&paths);
                }
                (_, Some('C')) => self.copy(false),
                (_, Some('X')) => self.copy(true),
                (_, Some('V')) => self.paste(),
                (_, Some('Z')) if shift => self.redo(),
                (_, Some('Z')) => self.undo(),
                (_, Some('Y')) => self.redo(),
                (_, Some('T')) if shift => self.reopen_tab(),
                (_, Some('T')) => self.new_tab(),
                (_, Some('W')) => self.close_tab(self.active),
                (_, Some('N')) if shift => self.new_folder(),
                (_, Some('N')) => self.later.push(Later::NewWindow(self.tab().path.clone())),
                (_, Some('L')) => self.edit_path(),
                (_, Some('F')) => self.edit_search(),
                (_, Some('H')) => self.toggle_hidden(),
                (_, Some('R')) => self.refresh(),
                (VK_SPACE, _) => {
                    if let Some(focus) = self.tab().view.focus {
                        self.tab_mut().view.select(focus, How::Also);
                        self.redraw_list();
                    }
                }
                _ => return self.move_focus(key, shift, true),
            }
            return true;
        }
        match VIRTUAL_KEY(key) {
            VK_RETURN => self.open(),
            VK_BACK => self.up(),
            VK_BROWSER_BACK => self.step(true),
            VK_BROWSER_FORWARD => self.step(false),
            VK_F2 => self.rename(),
            VK_F3 => self.edit_search(),
            VK_F4 => self.edit_path(),
            VK_F5 => self.refresh(),
            VK_DELETE => self.delete(shift),
            VK_ESCAPE if !self.tab().query.is_empty() => self.clear_search(),
            VK_ESCAPE => {
                self.cut.0.clear();
                self.tab_mut().view.clear();
                self.redraw_list();
            }
            _ => return self.move_focus(key, shift, false),
        }
        true
    }

    fn move_focus(&mut self, key: u16, shift: bool, ctrl: bool) -> bool {
        let across = self.tab().view.across.max(1) as isize;
        let page = (self.layout.list.h() / self.row() - 1).max(1) as isize * across;
        let by = match VIRTUAL_KEY(key) {
            VK_UP => -across,
            VK_DOWN => across,
            VK_LEFT if across > 1 => -1,
            VK_RIGHT if across > 1 => 1,
            VK_PRIOR => -page,
            VK_NEXT => page,
            VK_HOME | VK_END => 0,
            _ => return false,
        };
        let view = &mut self.tab_mut().view;
        let target = match (VIRTUAL_KEY(key), view.len()) {
            (_, 0) => return true,
            (VK_HOME, _) => 0,
            (VK_END, count) => count - 1,
            _ => view.near_focus(by).unwrap_or(0),
        };
        match (shift, ctrl) {
            (true, _) => view.select(target, How::UpTo),
            (_, true) => view.look_at(target),
            _ => view.select(target, How::Alone),
        }
        self.reveal(target);
        self.redraw_list();
        true
    }

    /// Jumps to the file whose name begins with what is typed.
    pub fn typed(&mut self, letter: u16) {
        // Control characters, and a space that does not continue a name.
        if letter < 32 || letter == 127 {
            return;
        }
        let (text, last) = &mut self.typed;
        if last.is_none_or(|last| last.elapsed() > TYPING) {
            text.clear();
        }
        if letter == 32 && text.is_empty() {
            return;
        }
        let letter = crate::query::lower(letter);
        // The same letter again goes to the next name with it.
        let repeated = text.len() == 1 && text[0] == letter;
        if !repeated {
            text.push(letter);
        }
        *last = Some(Instant::now());
        let stay = self.typed.0.len() > 1;
        if let Some(position) = self.tab().find(&self.typed.0, stay) {
            self.tab_mut().view.select(position, How::Alone);
            self.reveal(position);
            self.redraw_list();
        }
    }

    // ---------- The input field ----------

    fn edit_key(&mut self, key: u16) -> bool {
        let (ctrl, shift, alt) = (is_held(VK_CONTROL), is_held(VK_SHIFT), is_held(VK_MENU));
        let here = self.tab().address().map(PathBuf::from).unwrap_or_default();
        let Some(edit) = &mut self.edit else {
            return false;
        };
        let kind = edit.kind.clone();
        match VIRTUAL_KEY(key) {
            VK_ESCAPE if kind == Kind::Search => self.clear_search_and_focus(),
            VK_ESCAPE => drop(self.end_edit()),
            VK_RETURN => match kind {
                Kind::Rename(..) => self.finish_edit(),
                Kind::Path => {
                    if let Some((_, text)) = self.end_edit() {
                        self.enter_path(&text);
                    }
                }
                Kind::Search => {
                    self.end_edit();
                    self.search();
                }
            },
            VK_DOWN | VK_UP if kind == Kind::Search => {
                self.end_edit();
                let position = self.tab().view.focus.unwrap_or(0);
                if position < self.tab().view.len() {
                    self.tab_mut().view.select(position, How::Alone);
                    self.reveal(position);
                }
                self.redraw_list();
            }
            VK_TAB if ctrl => {
                self.finish_edit();
                return self.key(key);
            }
            VK_TAB if kind == Kind::Path => edit.complete(&here, shift),
            VK_TAB => {}
            VK_BACK if ctrl => edit.delete_word(),
            VK_F4 if alt => return false,
            _ => {
                // What belongs to the window as a whole works from here as well.
                let letter = char::from_u32(key as u32).unwrap_or(' ');
                if ctrl && matches!(letter, 'T' | 'W' | 'N' | 'L' | 'F') || alt && letter == 'D' {
                    self.finish_edit();
                    return self.key(key);
                }
                return false;
            }
        }
        true
    }

    fn clear_search_and_focus(&mut self) {
        self.end_edit();
        self.clear_search();
    }

    /// The field says that its text changed, or that it lost the keyboard.
    pub fn edit_message(&mut self, window: HWND, what: usize) {
        let Some(edit) = self.edit.as_mut().filter(|edit| edit.window == window) else {
            return;
        };
        match what as u32 {
            EN_CHANGE => {
                edit.changed();
                if edit.kind == Kind::Search {
                    let text = edit.text();
                    self.filter(text);
                }
            }
            EN_KILLFOCUS => self.finish_edit(),
            _ => {}
        }
    }

    pub fn activated(&mut self, active: bool) {
        self.focused = active;
        if active {
            // Another window may have changed these.
            let saved = Settings::load();
            self.settings.pins = saved.pins;
            self.settings.keep_orders = saved.keep_orders;
            if saved.keep_orders {
                self.settings.orders = saved.orders;
            }
            // It may be another day.
            self.tab_mut().divide();
        }
        // Drives that can be ejected are not watched, so this is the moment to look again.
        // The same goes for how much is on a drive, which only matters where it is shown.
        let tab = self.tab();
        let on_drive = tab.address().filter(|_| !tab.shows_network());
        let look = tab.shows_drives() || on_drive.is_some_and(places::is_removable);
        if active && !tab.loading && look {
            self.refresh_and_select(Vec::new());
        }
        self.redraw_all();
    }
}
