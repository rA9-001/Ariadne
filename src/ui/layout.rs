//! Where everything is. Worked out before every frame, and what the mouse is compared with.

use super::App;
use crate::{
    gfx::{Font, Rect},
    icons::PREVIEW,
    loc::{Key, t},
    places::{self, Place},
    sort::Column,
};
use std::path::PathBuf;
use windows::Win32::{Foundation::RECT, UI::WindowsAndMessaging::GetClientRect};

/// Something the mouse can point at.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Tab(usize),
    CloseTab(usize),
    NewTab,
    /// The empty part of the title bar, which moves the window.
    Title,
    Minimise,
    Maximise,
    Close,
    Back,
    Forward,
    Up,
    Crumb(usize),
    Path,
    Search,
    ClearSearch,
    /// What else than a name can be looked for.
    Conditions,
    Menu,
    Computer,
    Known(usize),
    /// A folder the user put into the sidebar.
    Pin(usize),
    Drive(usize),
    RecycleBin,
    /// Puts back what is selected in the recycle bin.
    Restore,
    EmptyBin,
    /// Unpacks the ZIP file on display.
    Unpack,
    Column(Column),
    /// A line of the list, by its position.
    Item(usize),
    /// The list where no line is.
    Space,
    Scroll,
}

/// One part of the path.
pub struct Crumb {
    pub path: PathBuf,
    pub text: Vec<u16>,
    pub area: Rect,
}

#[derive(Default)]
pub struct Layout {
    pub width: i32,
    pub title: Rect,
    pub bar: Rect,
    pub side: Rect,
    /// How many lines of the sidebar have to be scrolled away to see its end.
    pub side_last: usize,
    /// What can be done with the recycle bin or a ZIP file. Empty everywhere else.
    pub tools: Rect,
    /// Empty above the drives, which have no columns.
    pub header: Rect,
    pub list: Rect,
    pub status: Rect,
    pub path: Rect,
    pub search: Rect,
    pub crumbs: Vec<Crumb>,
    /// Parts of the path at the front for which there is no room.
    pub hidden_crumbs: usize,
    /// Left and right edge of each column. Those without room are empty.
    pub columns: [(Column, Rect); 5],
    /// Everything that can be clicked, except the lines of the list.
    pub spots: Vec<(Hit, Rect)>,
}

pub const ROW: i32 = 28;
const TITLE: i32 = 40;
const BAR: i32 = 46;
const SIDE: i32 = 196;
const TOOLS: i32 = 40;
const HEADER: i32 = 30;
const STATUS: i32 = 28;
const BUTTON: i32 = 32;
/// Least width and height of a drive, with the space around it.
const TILE: (i32, i32) = (280, 84);
/// The same for a picture with its name.
const PICTURE: (i32, i32) = (PREVIEW.0 + 24, PREVIEW.1 + 48);
/// Width of the scroll bar and the least height of its handle.
pub const SCROLL: i32 = 12;
pub const HANDLE: i32 = 32;

impl App {
    /// Turns a length for a display at 100 % into pixels of this one.
    pub fn px(&self, length: i32) -> i32 {
        (length * self.dpi as i32 + 48) / 96
    }

    /// The height of a line, which consists of one file or of several drives.
    pub fn row(&self) -> i32 {
        self.px(match self.tab() {
            tab if tab.shows_drives() => TILE.1,
            tab if tab.previews => PICTURE.1,
            _ => ROW,
        })
    }

    pub fn arrange(&mut self) {
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(self.window, &mut client) };
        let mut all = Rect::new(0, 0, client.right, client.bottom);
        let mut l = Layout {
            width: all.w(),
            ..Layout::default()
        };
        l.title = all.cut_top(self.px(TITLE));
        self.arrange_title(&mut l);
        l.bar = all.cut_top(self.px(BAR));
        if all.w() > self.px(560) {
            l.side = all.cut_left(self.px(SIDE));
            self.arrange_side(&mut l);
        }
        l.status = all.cut_bottom(self.px(STATUS));
        self.arrange_bar(&mut l);
        if self.tab().shows_bin() || self.tab().shows_archive() {
            l.tools = all.cut_top(self.px(TOOLS));
            self.arrange_tools(&mut l);
        }
        let fit = |width| ((all.w() - self.px(SCROLL)) / self.px(width)).max(1) as usize;
        let across = match self.tab() {
            tab if tab.shows_drives() => fit(TILE.0),
            tab if tab.previews => fit(PICTURE.0),
            _ => 1,
        };
        if !self.tab().shows_drives() {
            l.header = all.cut_top(self.px(HEADER));
            self.arrange_columns(&mut l);
        }
        l.list = all;
        let bar = Rect {
            l: l.list.r - self.px(SCROLL),
            ..l.list
        };
        l.spots.push((Hit::Scroll, bar));
        self.layout = l;
        let (row, height) = (self.row(), self.layout.list.h());
        let view = &mut self.tab_mut().view;
        view.across = across;
        view.scroll(0, row, height);
    }

    fn arrange_tools(&mut self, l: &mut Layout) {
        let mut row = l.tools.inset(self.px(12), self.px(5));
        let (more, gap) = (self.px(46), self.px(8));
        let Some(canvas) = &mut self.canvas else {
            return;
        };
        let bin = [(Hit::Restore, Key::Restore), (Hit::EmptyBin, Key::EmptyBin)];
        let archive = [(Hit::Unpack, Key::UnpackAll)];
        let is_bin = self.tabs[self.active].shows_bin();
        for &(hit, name) in if is_bin { &bin[..] } else { &archive } {
            let text: Vec<u16> = t(name).encode_utf16().collect();
            let width = canvas.measure(Font::Body, &text) + more;
            l.spots.push((hit, row.cut_left(width)));
            row.cut_left(gap);
        }
    }

    fn arrange_title(&self, l: &mut Layout) {
        let mut row = l.title;
        for button in [Hit::Close, Hit::Maximise, Hit::Minimise] {
            l.spots.push((button, row.cut_right(self.px(46))));
        }
        row.cut_left(self.px(8));
        row.cut_top(self.px(7));
        // Something to hold the window by is always left.
        let room = row.w() - self.px(BUTTON + 60);
        let width = (room / self.tabs.len() as i32).clamp(self.px(44), self.px(210));
        for i in 0..self.tabs.len() {
            let tab = row.cut_left(width);
            // In a narrow tab, there is only room for the name.
            if width > self.px(80) || i == self.active {
                let cross = Rect {
                    l: tab.r - self.px(28),
                    ..tab
                };
                l.spots
                    .push((Hit::CloseTab(i), cross.middle(self.px(20), self.px(20))));
            }
            l.spots.push((Hit::Tab(i), tab));
        }
        let plus = row.cut_left(self.px(BUTTON + 4));
        l.spots
            .push((Hit::NewTab, plus.middle(self.px(26), self.px(26))));
        l.spots.push((Hit::Title, l.title));
    }

    fn arrange_bar(&mut self, l: &mut Layout) {
        let mut row = l.bar.inset(self.px(8), self.px(7));
        for button in [Hit::Back, Hit::Forward, Hit::Up] {
            l.spots.push((button, row.cut_left(self.px(BUTTON))));
        }
        row.cut_left(self.px(6));
        l.spots.push((Hit::Menu, row.cut_right(self.px(BUTTON))));
        row.cut_right(self.px(6));
        let search = self.px(230).min(row.w() * 2 / 5);
        l.search = row.cut_right(search);
        let mut field = l.search;
        field.cut_right(self.px(4));
        let mut button = || {
            field
                .cut_right(self.px(24))
                .middle(self.px(20), self.px(20))
        };
        l.spots.push((Hit::Conditions, button()));
        if !self.tab().query.is_empty() {
            l.spots.push((Hit::ClearSearch, button()));
        }
        l.spots.push((Hit::Search, l.search));
        row.cut_right(self.px(8));
        l.path = row;
        self.arrange_crumbs(l);
        l.spots.push((Hit::Path, l.path));
    }

    /// The last parts of the path are the ones that matter, so the first ones make room.
    fn arrange_crumbs(&mut self, l: &mut Layout) {
        let path = &self.tab().path;
        let mut parts = vec![path.clone()];
        if !matches!(self.tab().place(), Place::Computer | Place::RecycleBin) {
            while let Some(parent) = places::parent(&parts[parts.len() - 1]) {
                parts.push(parent);
            }
        }
        parts.reverse();
        let (pad, gap) = (self.px(6), self.px(14));
        let Some(canvas) = &mut self.canvas else {
            return;
        };
        let mut crumbs: Vec<Crumb> = parts
            .into_iter()
            .map(|path| {
                let text: Vec<u16> = places::title(&path).encode_utf16().collect();
                let width = canvas.measure(Font::Body, &text) + pad * 2;
                Crumb {
                    path,
                    text,
                    area: Rect::sized(0, 0, width, 0),
                }
            })
            .collect();
        let whole = l.path.w() - self.px(20);
        let mut left = whole - gap - pad * 2;
        let fitting = crumbs.iter().rev().take_while(|crumb| {
            left -= crumb.area.r + gap;
            left >= 0
        });
        let all: i32 = crumbs.iter().map(|crumb| crumb.area.r + gap).sum();
        let shown = if all <= whole {
            crumbs.len()
        } else {
            fitting.count().max(1)
        };
        l.hidden_crumbs = crumbs.len() - shown;
        let inner = l.path.inset(0, self.px(3));
        let mut x = l.path.l + self.px(8);
        if l.hidden_crumbs > 0 {
            // The sign in front of the rest leads to the folder that is just out of sight.
            let dots = Rect::sized(x, inner.t, gap + pad * 2, inner.h());
            l.spots.push((Hit::Crumb(l.hidden_crumbs - 1), dots));
            crumbs[l.hidden_crumbs - 1].area = dots;
            x = dots.r + gap;
        }
        for (i, crumb) in crumbs.iter_mut().enumerate().skip(l.hidden_crumbs) {
            let width = crumb.area.r.min(l.path.r - self.px(12) - x);
            crumb.area = Rect::sized(x, inner.t, width, inner.h());
            l.spots.push((Hit::Crumb(i), crumb.area));
            x += width + gap;
        }
        l.crumbs = crumbs;
    }

    fn arrange_side(&mut self, l: &mut Layout) {
        let mut area = l.side.inset(self.px(8), self.px(6));
        // Nothing stands for a gap.
        let mut lines = vec![Some(Hit::Computer)];
        lines.extend((0..self.known.len()).map(|i| Some(Hit::Known(i))));
        if !self.settings.pins.is_empty() {
            lines.push(None);
            lines.extend((0..self.settings.pins.len()).map(|i| Some(Hit::Pin(i))));
        }
        lines.push(None);
        lines.extend((0..self.drives.len()).map(|i| Some(Hit::Drive(i))));
        lines.extend([None, Some(Hit::RecycleBin)]);
        let height = |line: &Option<Hit>| self.px(if line.is_some() { 30 } else { 13 });
        let mut left: i32 = lines.iter().map(height).sum();
        let too_much = |line: &&Option<Hit>| {
            let is_too_much = left > area.h();
            left -= height(line);
            is_too_much
        };
        l.side_last = lines.iter().take_while(too_much).count();
        let top = self.side_top.min(l.side_last);
        for line in &lines[top..] {
            if area.h() < height(line) {
                break;
            }
            let area = area.cut_top(height(line));
            l.spots.extend(line.map(|hit| (hit, area)));
        }
        self.side_top = top;
    }

    fn arrange_columns(&self, l: &mut Layout) {
        let mut row = Rect {
            r: l.header.r - self.px(SCROLL),
            ..l.header
        };
        let mut column = |width: i32, least: i32| {
            let fits = row.w() >= self.px(width + least);
            if fits {
                row.cut_right(self.px(width))
            } else {
                Rect::default()
            }
        };
        // Nothing is known about computers but their names.
        let is_network = self.tab().shows_network();
        let mut size = column(92, 160);
        // In search results, this column says where a file is, and in the recycle bin where it was.
        let tab = self.tab();
        let folder = tab.search.is_some() || tab.shows_bin();
        let kind = column(if folder { 260 } else { 150 }, 300);
        let (is_downloads, both) = (tab.is_downloads(), self.settings.created);
        let created = if is_downloads {
            column(140, 200)
        } else if both && !folder && tab.target().is_some() {
            column(140, 340)
        } else {
            Rect::default()
        };
        // Hardly anything is changed after it was downloaded, so this would say the same again.
        let mut modified = if is_downloads && !both {
            Rect::default()
        } else {
            column(140, 200)
        };
        if is_network {
            (size, modified) = Default::default();
        }
        l.columns = [
            (Column::Name, row),
            (Column::Modified, modified),
            (Column::Created, created),
            (Column::Kind, kind),
            (Column::Size, size),
        ];
        let headers = l.columns.iter().filter(|(_, area)| !area.is_empty());
        l.spots
            .extend(headers.map(|&(column, area)| (Hit::Column(column), area)));
    }

    // ---------- What is where ----------

    pub fn line(&self, position: usize) -> Rect {
        let (list, row) = (self.layout.list, self.row());
        let view = &self.tab().view;
        let across = view.across.max(1);
        let mut width = (list.w() - self.px(SCROLL)) / across as i32;
        if self.tab().shows_drives() {
            // A few drives in a wide window do not become wider and wider.
            width = width.min(self.px(TILE.0 * 5 / 4));
        }
        let (line, column) = (view.line(position) as i32, (position % across) as i32);
        Rect::sized(
            list.l + column * width,
            list.t + line * row - view.top,
            width,
            row,
        )
    }

    /// Where a tile has its picture, and the name below.
    pub fn picture(&self, position: usize) -> (Rect, Rect) {
        let mut area = self.line(position).inset(self.px(12), self.px(12));
        let name = area.cut_bottom(self.px(22));
        area.cut_bottom(self.px(2));
        (area, name)
    }

    /// The entry a point is on.
    fn position(&self, x: i32, y: i32) -> Option<usize> {
        let view = &self.tab().view;
        let across = view.across.max(1);
        let line = (y - self.layout.list.t + view.top).max(0) / self.row();
        let first = view.at(line as usize).ok()?;
        // Between two pictures there is room for beginning to draw a box.
        let gap = if self.tab().previews { self.px(5) } else { 0 };
        let mut line = first..view.len().min(first + across);
        line.find(|&position| self.line(position).inset(gap, gap).contains(x, y))
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        let spot = self
            .layout
            .spots
            .iter()
            .find(|(_, area)| area.contains(x, y));
        if let Some(&(hit, _)) = spot {
            return Some(hit);
        }
        self.layout
            .list
            .contains(x, y)
            .then(|| self.position(x, y).map_or(Hit::Space, Hit::Item))
    }

    pub fn area(&self, hit: Hit) -> Rect {
        match hit {
            Hit::Item(position) => self.line(position).and(self.layout.list),
            Hit::Space => self.layout.list,
            _ => {
                let spot = self.layout.spots.iter().find(|(other, _)| *other == hit);
                spot.map_or(Rect::default(), |spot| spot.1)
            }
        }
    }

    /// The handle of the scroll bar.
    pub fn handle(&self) -> Option<Rect> {
        let track = self.area(Hit::Scroll);
        let (list, least) = (self.layout.list.h(), self.px(HANDLE));
        let (offset, length) = self.tab().view.handle(self.row(), list, track.h(), least)?;
        Some(Rect::sized(track.l, track.t + offset, track.w(), length))
    }
}
