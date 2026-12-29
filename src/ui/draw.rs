//! What everything looks like.
//!
//! Windows says which part of the window has to be drawn again. Everything outside of it is
//! skipped, so moving the mouse over the list costs two lines and not a whole window.

use super::{
    App,
    edit::Kind,
    layout::{Crumb, Hit, SCROLL},
};
use crate::{
    format,
    gfx::{Align, Canvas, Color, Font, Rect},
    icons::Icons,
    loc::{Key, t, tf},
    places::Drive,
    sort::Column,
};
use windows::Win32::{Graphics::Gdi::HDC, UI::WindowsAndMessaging::IsZoomed};

/// Numbers of the signs in the icon font.
mod sign {
    pub const CLOSE: u16 = 0xE8BB;
    pub const MINIMISE: u16 = 0xE921;
    pub const MAXIMISE: u16 = 0xE922;
    pub const RESTORE: u16 = 0xE923;
    pub const ADD: u16 = 0xE710;
    pub const BACK: u16 = 0xE72B;
    pub const FORWARD: u16 = 0xE72A;
    pub const UP: u16 = 0xE74A;
    pub const CHEVRON: u16 = 0xE76C;
    pub const SEARCH: u16 = 0xE721;
    pub const MORE: u16 = 0xE712;
    pub const BIN: u16 = 0xE74D;
    pub const DISK: u16 = 0xEDA2;
    pub const STICK: u16 = 0xE88E;
    pub const NETWORK: u16 = 0xE8CE;
    pub const DISC: u16 = 0xE958;
    pub const ASCENDING: u16 = 0xE70E;
    pub const DESCENDING: u16 = 0xE70D;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

impl App {
    pub fn paint(&mut self, target: HDC, dirty: Rect) {
        self.arrange();
        // Drawing needs the canvas and everything else at the same time.
        let Some(mut canvas) = self.canvas.take() else {
            return;
        };
        canvas.paint(target, self.layout.width, dirty, |canvas| self.draw(canvas));
        self.canvas = Some(canvas);
        let list = self.layout.list;
        self.icons.finish_frame(dirty.and(list) == list);
        self.place_edit();
    }

    fn draw(&mut self, c: &mut Canvas) {
        let theme = self.theme;
        let l = &self.layout;
        if c.sees(l.title) {
            c.fill(l.title, theme.frame);
            self.draw_title(c);
        }
        if c.sees(self.layout.bar) {
            c.fill(self.layout.bar, theme.page);
            self.draw_bar(c);
        }
        if c.sees(self.layout.side) {
            c.fill(self.layout.side, theme.page);
            self.draw_side(c);
        }
        let l = &self.layout;
        for area in [l.header, l.list, l.status] {
            c.fill(area, theme.page);
        }
        if c.sees(l.header) {
            self.draw_header(c);
        }
        if c.sees(self.layout.list) {
            c.within(self.layout.list, |c| self.draw_list(c));
        }
        if c.sees(self.layout.status) {
            self.draw_status(c);
        }
    }

    /// Lights up what the mouse is on.
    fn glow(&self, c: &mut Canvas, hit: Hit, area: Rect) {
        if self.is_hot(hit) {
            c.round(area, self.px(5), self.theme.hover);
        }
    }

    fn is_hot(&self, hit: Hit) -> bool {
        self.hot == Some(hit)
    }

    fn draw_title(&self, c: &mut Canvas) {
        let theme = self.theme;
        for (i, tab) in self.tabs.iter().enumerate() {
            let area = self.area(Hit::Tab(i));
            let hot = self.is_hot(Hit::Tab(i)) || self.is_hot(Hit::CloseTab(i));
            let active = i == self.active;
            if active || hot || self.drop == Some(Hit::Tab(i)) {
                let color = if active { theme.page } else { theme.field };
                // Round at the top only: the rest is outside of the title bar.
                let shape = Rect {
                    r: area.r - self.px(2),
                    b: area.b + self.px(8),
                    ..area
                };
                c.within(self.layout.title, |c| c.round(shape, self.px(8), color));
            }
            let cross = self.area(Hit::CloseTab(i));
            let text = Rect {
                l: area.l + self.px(12),
                r: if cross.is_empty() {
                    area.r - self.px(6)
                } else {
                    cross.l - self.px(4)
                },
                ..area
            };
            let color = if active { theme.text } else { theme.dim };
            c.text(Font::Body, &wide(&tab.title()), text, color, Align::Left);
            if !cross.is_empty() && (active || hot) {
                self.glow(c, Hit::CloseTab(i), cross);
                c.glyph(Font::SmallIcon, sign::CLOSE, cross, theme.dim);
            }
        }
        let plus = self.area(Hit::NewTab);
        self.glow(c, Hit::NewTab, plus);
        c.glyph(Font::SmallIcon, sign::ADD, plus, theme.dim);

        let maximise = if unsafe { IsZoomed(self.window) }.as_bool() {
            sign::RESTORE
        } else {
            sign::MAXIMISE
        };
        for (hit, glyph) in [
            (Hit::Minimise, sign::MINIMISE),
            (Hit::Maximise, maximise),
            (Hit::Close, sign::CLOSE),
        ] {
            let area = self.area(hit);
            let mut color = theme.dim;
            if self.is_hot(hit) {
                let red = hit == Hit::Close;
                c.fill(area, if red { 0xFFC4_2B1C } else { theme.field });
                color = if red { 0xFFFF_FFFF } else { theme.text };
            }
            c.glyph(Font::SmallIcon, glyph, area, color);
        }
    }

    fn draw_bar(&self, c: &mut Canvas) {
        let theme = self.theme;
        let tab = self.tab();
        for (hit, glyph, usable) in [
            (Hit::Back, sign::BACK, !tab.back.is_empty()),
            (Hit::Forward, sign::FORWARD, !tab.forward.is_empty()),
            (Hit::Up, sign::UP, tab.path.parent().is_some()),
            (Hit::Menu, sign::MORE, true),
        ] {
            let area = self.area(hit);
            if usable {
                self.glow(c, hit, area);
            }
            c.glyph(
                Font::Icon,
                glyph,
                area,
                if usable { theme.text } else { theme.faint },
            );
        }
        self.draw_path(c);
        self.draw_search(c);
    }

    /// The path is Ariadne's thread: it leads back to where you came in.
    fn draw_path(&self, c: &mut Canvas) {
        let theme = self.theme;
        let field = self.layout.path;
        c.round(field, self.px(6), theme.field);
        if self.edits(&Kind::Path) {
            c.outline(field, self.px(6), self.px(1), theme.thread);
            return;
        }
        let shown = self.layout.hidden_crumbs;
        let crumbs = &self.layout.crumbs;
        c.within(field, |c| {
            if shown > 0 {
                let dots = &crumbs[shown - 1];
                self.draw_crumb(c, shown - 1, dots, &[0x2026], theme.dim);
            }
            for (i, crumb) in crumbs.iter().enumerate().skip(shown) {
                if i > 0 {
                    let gap = Rect {
                        l: crumb.area.l - self.px(14),
                        r: crumb.area.l,
                        ..crumb.area
                    };
                    c.glyph(Font::SmallIcon, sign::CHEVRON, gap, theme.faint);
                }
                let last = i + 1 == crumbs.len();
                self.draw_crumb(
                    c,
                    i,
                    crumb,
                    &crumb.text,
                    if last { theme.text } else { theme.dim },
                );
            }
            if let Some(last) = crumbs.last() {
                let end = last.area.r - self.px(6);
                let y = field.b - self.px(3);
                let start = field.l + self.px(14);
                c.fill(
                    Rect::new(start, y, end, y + self.px(1).max(1)),
                    theme.thread,
                );
                let knot = self.px(5) | 1;
                let middle = y + self.px(1) / 2;
                let ball = Rect::sized(end - knot / 2, middle - knot / 2, knot, knot);
                c.round(ball, knot, theme.thread);
            }
        });
    }

    fn draw_crumb(&self, c: &mut Canvas, i: usize, crumb: &Crumb, text: &[u16], color: Color) {
        if self.drop == Some(Hit::Crumb(i)) {
            c.round(crumb.area, self.px(4), self.theme.selected);
        } else if self.is_hot(Hit::Crumb(i)) {
            c.round(crumb.area, self.px(4), self.theme.line);
        }
        let area = crumb.area.inset(self.px(6), 0);
        c.text(Font::Body, text, area, color, Align::Left);
    }

    fn draw_search(&self, c: &mut Canvas) {
        let theme = self.theme;
        let mut field = self.layout.search;
        c.round(field, self.px(6), theme.field);
        let editing = self.edits(&Kind::Search);
        if editing || !self.tab().query.is_empty() {
            c.outline(field, self.px(6), self.px(1), theme.thread);
        }
        let glyph = field.cut_left(self.px(30));
        c.glyph(Font::Icon, sign::SEARCH, glyph, theme.dim);
        if !self.tab().query.is_empty() {
            let cross = self.area(Hit::ClearSearch);
            c.round(
                cross,
                self.px(4),
                if self.is_hot(Hit::ClearSearch) {
                    theme.line
                } else {
                    0
                },
            );
            c.glyph(Font::SmallIcon, sign::CLOSE, cross, theme.dim);
            field.r = cross.l;
        }
        if !editing {
            let query = &self.tab().query;
            let (text, color) = match query.as_str() {
                "" => (t(Key::SearchHint), theme.faint),
                query => (query, theme.text),
            };
            field.r -= self.px(6);
            c.text(Font::Body, &wide(text), field, color, Align::Left);
        }
    }

    fn draw_side(&self, c: &mut Canvas) {
        for (i, known) in self.known.iter().enumerate() {
            self.draw_place(c, Hit::Known(i), known.glyph, t(known.name), &known.path);
        }
        for (i, drive) in self.drives.iter().enumerate() {
            use windows::Win32::System::WindowsProgramming::*;
            let glyph = match drive.kind {
                DRIVE_REMOVABLE => sign::STICK,
                DRIVE_REMOTE => sign::NETWORK,
                DRIVE_CDROM => sign::DISC,
                _ => sign::DISK,
            };
            self.draw_place(c, Hit::Drive(i), glyph, &drive.title(), &drive.root);
            self.draw_space(c, self.area(Hit::Drive(i)), drive);
        }
        let area = self.area(Hit::RecycleBin);
        if !area.is_empty() {
            let nowhere = std::path::Path::new("");
            self.draw_place(c, Hit::RecycleBin, sign::BIN, t(Key::RecycleBin), nowhere);
        }
    }

    fn draw_place(&self, c: &mut Canvas, hit: Hit, glyph: u16, name: &str, path: &std::path::Path) {
        let theme = self.theme;
        let mut area = self.area(hit);
        if !c.sees(area) {
            return;
        }
        let here = self.tab().path == path;
        if self.drop == Some(hit) || here {
            c.round(area.inset(0, self.px(1)), self.px(5), theme.selected);
        } else {
            self.glow(c, hit, area.inset(0, self.px(1)));
        }
        let icon = area.cut_left(self.px(34));
        let color = if here { theme.thread } else { theme.dim };
        c.glyph(Font::Icon, glyph, icon, color);
        area.r -= self.px(6);
        c.text(Font::Body, &wide(name), area, theme.text, Align::Left);
    }

    /// A thin line below the name of a drive shows how full it is.
    fn draw_space(&self, c: &mut Canvas, area: Rect, drive: &Drive) {
        if drive.total == 0 || area.is_empty() {
            return;
        }
        let (left, right) = (area.l + self.px(34), area.r - self.px(10));
        let track = Rect::sized(left, area.b - self.px(5), right - left, self.px(2));
        c.fill(track, self.theme.line);
        let used = drive.used();
        let full = Rect {
            r: track.l + (track.w() as f32 * used) as i32,
            ..track
        };
        c.fill(
            full,
            if used > 0.9 {
                self.theme.warning
            } else {
                self.theme.faint
            },
        );
    }

    fn draw_header(&self, c: &mut Canvas) {
        let theme = self.theme;
        let header = self.layout.header;
        c.fill(
            Rect {
                t: header.b - 1,
                ..header
            },
            theme.line,
        );
        let sort = self.tab().sort;
        for (column, area) in self.layout.columns {
            if area.is_empty() {
                continue;
            }
            let hit = Hit::Column(column);
            if self.is_hot(hit) {
                c.fill(
                    Rect {
                        b: area.b - 1,
                        ..area
                    },
                    theme.hover,
                );
            }
            let searching = self.tab().search.is_some();
            let name = t(match column {
                Column::Name => Key::ColumnName,
                Column::Modified => Key::ColumnModified,
                Column::Kind if searching => Key::ColumnFolder,
                Column::Kind => Key::ColumnKind,
                Column::Size => Key::ColumnSize,
            });
            let (color, sorted) = (theme.dim, sort.by == column);
            let text = area.inset(self.px(12), 0);
            let arrow = if sort.descending {
                sign::DESCENDING
            } else {
                sign::ASCENDING
            };
            let mark = |x: i32| Rect {
                l: x,
                r: x + self.px(16),
                ..area
            };
            if column == Column::Size {
                c.text(Font::Small, &wide(name), text, color, Align::Right);
                if sorted {
                    let start = text.r - c.measure(Font::Small, &wide(name)) - self.px(18);
                    c.glyph(Font::SmallIcon, arrow, mark(start), theme.thread);
                }
            } else {
                let end = c.text(Font::Small, &wide(name), text, color, Align::Left);
                if sorted {
                    c.glyph(Font::SmallIcon, arrow, mark(end + self.px(2)), theme.thread);
                }
            }
        }
    }

    fn draw_list(&mut self, c: &mut Canvas) {
        let theme = self.theme;
        let list = self.layout.list;
        let row = self.row();
        let count = self.tab().view.len();
        let first = self.tab().view.top / row;
        let last = (first + list.h() / row + 2).min(count as i32);
        let mut date = Vec::new();
        for position in first..last {
            if c.sees(self.line(position as usize)) {
                self.draw_line(c, position as usize, &mut date);
            }
        }
        if count == 0 && !self.tab().loading {
            self.draw_nothing(c);
        }
        if let Some(band) = self.band() {
            c.fill(band, theme.band);
            c.outline(band, 0, 1, theme.band | 0x9000_0000);
        }
        if let Some(handle) = self.handle() {
            let wide = self.is_hot(Hit::Scroll) || self.is_scrolling();
            let side = self.px(if wide { 2 } else { 4 });
            let color = if wide { theme.dim } else { theme.faint };
            c.round(handle.inset(side, self.px(2)), self.px(SCROLL), color);
        }
    }

    fn draw_line(&mut self, c: &mut Canvas, position: usize, date: &mut Vec<u16>) {
        let theme = self.theme;
        let line = self.line(position);
        let (small, gap) = (self.px(16), self.px(12));
        let hit = Hit::Item(position);
        let (hot, dropping) = (self.is_hot(hit), self.drop == Some(hit));
        let columns = self.layout.columns;
        let cell = |column: usize| {
            let area = columns[column].1;
            Rect {
                t: line.t,
                b: line.b,
                ..area
            }
            .inset(if area.is_empty() { 0 } else { gap }, 0)
        };
        let corner = self.px(5);
        let focused = self.focused;
        let renaming = self.renaming() == Some(position);
        let cut = self.is_cut(position);

        // From here on, the parts of the window are needed one by one.
        let icons = &mut self.icons;
        let tab = &self.tabs[self.active];
        let index = tab.view.entry(position);
        let entry = &tab.listing.entries[index];
        let back = line.inset(self.dpi as i32 * 4 / 96, 1);
        if tab.view.is_selected(position) || dropping {
            let color = if focused || dropping {
                theme.selected
            } else {
                theme.resting
            };
            c.round(back, corner, color);
        } else if hot {
            c.round(back, corner, theme.hover);
        }
        if tab.view.focus == Some(position) && focused {
            c.outline(back, corner, 1, theme.faint);
        }

        // Hidden files and files that are about to be moved are pale.
        let pale = cut || entry.is_hidden();
        let mut name = cell(0);
        let picture = name.cut_left(small).middle(small, small);
        let key = Icons::key(&tab.listing, index);
        if let Some(image) = icons.image(&key) {
            c.image(image, picture.l, picture.t, if pale { 110 } else { 255 });
        }
        name.cut_left(gap * 2 / 3);
        if !renaming {
            let color = if pale { theme.dim } else { theme.text };
            c.text(
                Font::Body,
                tab.listing.name(entry),
                name,
                color,
                Align::Left,
            );
        }

        let small = |c: &mut Canvas, text: &[u16], area: Rect, align| {
            if !area.is_empty() {
                c.text(Font::Small, text, area, theme.dim, align);
            }
        };
        if !columns[1].1.is_empty() {
            format::date(entry.modified, date);
            small(c, date, cell(1), Align::Left);
        }
        if tab.search.is_some() {
            let folder = tab.listing.folder(entry);
            let below = folder.strip_prefix(&tab.path).unwrap_or(folder);
            small(c, &wide(&below.to_string_lossy()), cell(2), Align::Left);
        } else if let Some(kind) = icons.kind(&key) {
            small(c, kind, cell(2), Align::Left);
        }
        if !entry.is_folder() {
            small(c, &wide(&format::size(entry.size)), cell(3), Align::Right);
        }
    }

    fn draw_nothing(&self, c: &mut Canvas) {
        let tab = self.tab();
        let text = match &tab.error {
            Some(error) => error.as_str(),
            None if tab.is_searching() => return,
            None if tab.search.is_some() || !tab.query.is_empty() => t(Key::NoMatches),
            None => t(Key::Empty),
        };
        let mut area = self.layout.list.inset(self.px(20), 0);
        let area = area.cut_top(self.px(120));
        c.text(Font::Body, &wide(text), area, self.theme.dim, Align::Centre);
    }

    fn draw_status(&self, c: &mut Canvas) {
        let theme = self.theme;
        let status = self.layout.status;
        c.fill(
            Rect {
                b: status.t + 1,
                ..status
            },
            theme.line,
        );
        let mut area = status.inset(self.px(12), 0);

        let root = self.tab().path.ancestors().last();
        if let Some(drive) = self
            .drives
            .iter()
            .find(|drive| Some(drive.root.as_path()) == root)
        {
            let free = wide(&tf(Key::Free, &[&format::size(drive.free)]));
            let width = c.measure(Font::Small, &free);
            let place = area.cut_right(width);
            c.text(Font::Small, &free, place, theme.dim, Align::Right);
            area.cut_right(self.px(16));
        }
        let color = if self.notice.is_some() {
            theme.text
        } else {
            theme.dim
        };
        c.text(Font::Small, &wide(&self.status()), area, color, Align::Left);
    }

    fn status(&self) -> String {
        if let Some(notice) = &self.notice {
            return notice.clone();
        }
        let tab = self.tab();
        let all = format::count(tab.view.len());
        let selected = tab.view.count();
        if selected > 0 {
            let mut text = tf(Key::Selected, &[&format::count(selected), &all]);
            let bytes = tab.selected_bytes();
            if bytes > 0 {
                text += &format!("  ·  {}", format::size(bytes));
            }
            return text;
        }
        match &tab.search {
            Some(search) if search.running => {
                let folders = search.folders.load(std::sync::atomic::Ordering::Relaxed);
                tf(Key::Searching, &[&format::count(folders as usize), &all])
            }
            Some(_) => tf(Key::Found, &[&all]),
            None if tab.view.len() == 1 => t(Key::OneItem).into(),
            None => tf(Key::Items, &[&all]),
        }
    }
}
