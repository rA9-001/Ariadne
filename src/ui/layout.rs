//! Where everything is. Worked out before every frame, and what the mouse is compared with.

use super::App;
use crate::{
    gfx::{Font, Rect},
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
    Menu,
    Known(usize),
    Drive(usize),
    RecycleBin,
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
    pub header: Rect,
    pub list: Rect,
    pub status: Rect,
    pub path: Rect,
    pub search: Rect,
    pub crumbs: Vec<Crumb>,
    /// Parts of the path at the front for which there is no room.
    pub hidden_crumbs: usize,
    /// Left and right edge of each column. Those without room are empty.
    pub columns: [(Column, Rect); 4],
    /// Everything that can be clicked, except the lines of the list.
    pub spots: Vec<(Hit, Rect)>,
}

pub const ROW: i32 = 28;
const TITLE: i32 = 40;
const BAR: i32 = 46;
const SIDE: i32 = 196;
const HEADER: i32 = 30;
const STATUS: i32 = 28;
const BUTTON: i32 = 32;
/// Width of the scroll bar and the least height of its handle.
pub const SCROLL: i32 = 12;
pub const HANDLE: i32 = 32;

impl App {
    /// Turns a length for a display at 100 % into pixels of this one.
    pub fn px(&self, length: i32) -> i32 {
        (length * self.dpi as i32 + 48) / 96
    }

    pub fn row(&self) -> i32 {
        self.px(ROW)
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
        l.header = all.cut_top(self.px(HEADER));
        l.list = all;
        self.arrange_bar(&mut l);
        self.arrange_columns(&mut l);
        let bar = Rect {
            l: l.list.r - self.px(SCROLL),
            ..l.list
        };
        l.spots.push((Hit::Scroll, bar));
        self.layout = l;
        let (row, height) = (self.row(), self.layout.list.h());
        self.tab_mut().view.scroll(0, row, height);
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
        if !self.tab().query.is_empty() {
            let cross = Rect {
                l: l.search.r - self.px(28),
                ..l.search
            };
            l.spots
                .push((Hit::ClearSearch, cross.middle(self.px(20), self.px(20))));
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
        let mut parts: Vec<PathBuf> = path
            .ancestors()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .collect();
        parts.reverse();
        let (pad, gap) = (self.px(6), self.px(14));
        let Some(canvas) = &mut self.canvas else {
            return;
        };
        let mut crumbs: Vec<Crumb> = parts
            .into_iter()
            .map(|path| {
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                let text: Vec<u16> = name.trim_end_matches('\\').encode_utf16().collect();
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

    fn arrange_side(&self, l: &mut Layout) {
        let mut rows = l.side.inset(self.px(8), self.px(6));
        let height = self.px(30);
        let mut place = |hit, rows: &mut Rect| {
            if rows.h() >= height {
                l.spots.push((hit, rows.cut_top(height)));
            }
        };
        (0..self.known.len()).for_each(|i| place(Hit::Known(i), &mut rows));
        rows.cut_top(self.px(13));
        (0..self.drives.len()).for_each(|i| place(Hit::Drive(i), &mut rows));
        rows.cut_top(self.px(13));
        place(Hit::RecycleBin, &mut rows);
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
        let size = column(92, 160);
        // In search results, this column says where a file is.
        let kind = column(
            if self.tab().search.is_some() {
                260
            } else {
                150
            },
            300,
        );
        let modified = column(140, 200);
        l.columns = [
            (Column::Name, row),
            (Column::Modified, modified),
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
        let width = list.w() - self.px(SCROLL);
        Rect::sized(
            list.l,
            list.t + position as i32 * row - self.tab().view.top,
            width,
            row,
        )
    }

    /// The position a point is at, which may be past the end.
    pub fn position(&self, y: i32) -> usize {
        ((y - self.layout.list.t + self.tab().view.top).max(0) / self.row()) as usize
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
        self.layout.list.contains(x, y).then(|| {
            let position = self.position(y);
            if position < self.tab().view.len() {
                Hit::Item(position)
            } else {
                Hit::Space
            }
        })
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
