//! What the user sees of a listing: which entries, in what order, and which are selected.

use crate::loc::Key;

/// Which entries a click or a key affects.
#[derive(Clone, Copy, PartialEq)]
pub enum How {
    /// Only this one.
    Alone,
    /// This one in addition (`Ctrl`).
    Also,
    /// Everything from the last one to this one (`Shift`).
    UpTo,
}

#[derive(Default)]
pub struct View {
    /// Indices of the entries on display. A position is an index into this.
    pub order: Vec<u32>,
    /// What stands above some of the positions. Each of these takes up a line, and there are none
    /// if entries are next to each other.
    pub headings: Vec<(usize, Key)>,
    /// By entry, so that sorting does not change the selection.
    marked: Vec<bool>,
    count: usize,
    pub focus: Option<usize>,
    /// Where a selection with `Shift` begins.
    anchor: usize,
    /// How far the list is scrolled down, in pixels.
    pub top: i32,
    /// How many entries are next to each other. 0 means the same as 1.
    pub across: usize,
}

impl View {
    /// Shows these entries of a listing with `entries` in all. What is no longer shown is no
    /// longer selected either, so nothing invisible is ever deleted.
    pub fn show(&mut self, order: Vec<u32>, entries: usize) {
        let place = |view: &Self, position: usize| view.order.get(position).copied();
        let focus = self.focus.and_then(|focus| place(self, focus));
        let anchor = place(self, self.anchor);
        let find = |entry: Option<u32>| order.iter().position(|&other| Some(other) == entry);
        self.focus = focus.and_then(|_| find(focus));
        self.anchor = anchor
            .and_then(|_| find(anchor))
            .or(self.focus)
            .unwrap_or(0);
        let mut marked = vec![false; entries];
        self.count = 0;
        for &entry in &order {
            if self.marked.get(entry as usize) == Some(&true) {
                marked[entry as usize] = true;
                self.count += 1;
            }
        }
        self.marked = marked;
        self.order = order;
        self.headings.clear();
    }

    /// The entries were put in another order. `before` says which number each one had.
    pub fn renumber(&mut self, before: &[u32]) {
        let mut now = vec![0; before.len()];
        for (entry, &old) in before.iter().enumerate() {
            now[old as usize] = entry as u32;
        }
        self.marked = before
            .iter()
            .map(|&old| self.marked[old as usize])
            .collect();
        let order = self.order.iter_mut();
        order.for_each(|entry| *entry = now[*entry as usize]);
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn entry(&self, position: usize) -> usize {
        self.order[position] as usize
    }

    pub fn is_selected(&self, position: usize) -> bool {
        self.marked[self.entry(position)]
    }

    /// How many entries are selected.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Indices of the selected entries, in the order of the list.
    pub fn selection(&self) -> impl Iterator<Item = usize> + '_ {
        self.order
            .iter()
            .map(|&entry| entry as usize)
            .filter(|&entry| self.marked[entry])
    }

    fn mark(&mut self, position: usize, on: bool) {
        let marked = &mut self.marked[self.order[position] as usize];
        if *marked != on {
            *marked = on;
            self.count = if on { self.count + 1 } else { self.count - 1 };
        }
    }

    pub fn clear(&mut self) {
        if self.count > 0 {
            self.marked.fill(false);
            self.count = 0;
        }
    }

    pub fn select_all(&mut self) {
        (0..self.len()).for_each(|position| self.mark(position, true));
    }

    pub fn select(&mut self, position: usize, how: How) {
        self.focus = Some(position);
        match how {
            How::Alone => {
                self.clear();
                self.mark(position, true);
                self.anchor = position;
            }
            How::Also => {
                self.mark(position, !self.is_selected(position));
                self.anchor = position;
            }
            How::UpTo => {
                self.clear();
                let anchor = self.anchor.min(self.len() - 1);
                for between in anchor.min(position)..=anchor.max(position) {
                    self.mark(between, true);
                }
            }
        }
    }

    /// Adds one without losing the others.
    pub fn add(&mut self, position: usize) {
        self.mark(position, true);
        self.focus = Some(position);
        self.anchor = position;
    }

    /// Moves the focus with `Ctrl`, which leaves the selection alone.
    pub fn look_at(&mut self, position: usize) {
        self.focus = Some(position);
    }

    /// Where `by` lines from the focus is.
    pub fn near_focus(&self, by: isize) -> Option<usize> {
        let last = self.len().checked_sub(1)?;
        Some(match self.focus {
            Some(focus) => focus.saturating_add_signed(by).min(last),
            None if by < 0 => last,
            None => 0,
        })
    }

    /// The selection as it is, to come back to while the mouse draws a box.
    pub fn marks(&self) -> Vec<bool> {
        self.marked.clone()
    }

    /// Selects what is in these lines and columns in addition to an earlier selection.
    pub fn band(&mut self, before: &[bool], is_in: impl Fn(usize, usize) -> bool) {
        for position in 0..self.len() {
            let was = before.get(self.entry(position)) == Some(&true);
            let column = position % self.across.max(1);
            self.mark(position, was || is_in(self.line(position), column));
        }
    }

    // ---------- Lines ----------

    /// The line a position is in.
    pub fn line(&self, position: usize) -> usize {
        let above = self.headings.iter().filter(|(at, _)| *at <= position);
        position / self.across.max(1) + above.count()
    }

    /// What stands in a line: a heading, or entries from this position on.
    pub fn at(&self, line: usize) -> Result<usize, Key> {
        let mut above = 0;
        for &(at, name) in &self.headings {
            match at + above {
                heading if heading == line => return Err(name),
                heading if heading > line => break,
                _ => above += 1,
            }
        }
        Ok((line - above) * self.across.max(1))
    }

    // ---------- Scrolling ----------

    fn last_top(&self, row: i32, height: i32) -> i32 {
        let lines = self.len().div_ceil(self.across.max(1)) + self.headings.len();
        (lines as i32 * row - height).max(0)
    }

    pub fn scroll(&mut self, by: i32, row: i32, height: i32) {
        self.top = (self.top + by).clamp(0, self.last_top(row, height));
    }

    /// Scrolls just far enough to see this position, and the heading right above it.
    pub fn reveal(&mut self, position: usize, row: i32, height: i32) {
        let line = self.line(position) as i32;
        let heading = self.headings.iter().any(|(at, _)| *at == position);
        let top = (line - heading as i32) * row;
        self.top = self.top.min(top).max((line + 1) * row - height);
        self.scroll(0, row, height);
    }

    /// Offset and length of the scroll bar's handle within a track, if there is anything to scroll.
    pub fn handle(&self, row: i32, height: i32, track: i32, least: i32) -> Option<(i32, i32)> {
        let last = self.last_top(row, height);
        if last == 0 || track <= least {
            return None;
        }
        let all = (last + height) as i64;
        let length = ((track as i64 * height as i64 / all) as i32).max(least);
        Some((
            (self.top as i64 * (track - length) as i64 / last as i64) as i32,
            length,
        ))
    }

    /// Scrolls so that the handle begins at `offset`.
    pub fn drag(&mut self, offset: i32, row: i32, height: i32, track: i32, least: i32) {
        if let Some((_, length)) = self.handle(row, height, track, least) {
            let last = self.last_top(row, height) as i64;
            self.top = (offset as i64 * last / (track - length).max(1) as i64) as i32;
            self.scroll(0, row, height);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(entries: usize) -> View {
        let mut view = View::default();
        view.show((0..entries as u32).collect(), entries);
        view
    }

    fn selected(view: &View) -> Vec<usize> {
        view.selection().collect()
    }

    #[test]
    fn clicks_select_like_everywhere_in_windows() {
        let mut view = view(10);
        view.select(3, How::Alone);
        view.select(6, How::UpTo);
        assert_eq!(selected(&view), [3, 4, 5, 6]);
        // The range starts at the first click, not at the last one.
        view.select(1, How::UpTo);
        assert_eq!(selected(&view), [1, 2, 3]);
        view.select(8, How::Also);
        view.select(2, How::Also);
        assert_eq!(selected(&view), [1, 3, 8]);
        assert_eq!(view.count(), 3);
        view.select(5, How::Alone);
        assert_eq!(selected(&view), [5]);
    }

    #[test]
    fn sorting_keeps_the_selection_and_filtering_drops_what_is_hidden() {
        let mut view = view(5);
        view.select(1, How::Alone);
        view.select(3, How::Also);
        view.show(vec![4, 3, 2, 1, 0], 5);
        assert_eq!(selected(&view), [3, 1]);
        assert_eq!(view.focus, Some(1));
        view.show(vec![1, 0], 5);
        assert_eq!(
            (selected(&view), view.count(), view.focus),
            (vec![1], 1, None)
        );
        view.show(vec![0, 1, 2, 3], 5);
        assert_eq!(selected(&view), [1]);
    }

    #[test]
    fn new_numbers_do_not_change_the_selection() {
        let mut view = view(4);
        view.show(vec![3, 1, 2, 0], 4);
        view.select(1, How::Alone);
        // What was entry 1 is entry 2 from now on.
        view.renumber(&[3, 0, 1, 2]);
        assert_eq!(view.order, [0, 2, 3, 1]);
        assert_eq!((selected(&view), view.focus), (vec![2], Some(1)));
    }

    #[test]
    fn a_box_adds_to_what_was_selected_before() {
        let mut view = view(6);
        view.select(0, How::Alone);
        let before = view.marks();
        view.band(&before, |line, _| (2..5).contains(&line));
        assert_eq!(selected(&view), [0, 2, 3, 4]);
        view.band(&before, |line, _| (2..3).contains(&line));
        assert_eq!((selected(&view), view.count()), (vec![0, 2], 2));
    }

    #[test]
    fn scrolling_stops_at_both_ends() {
        let mut view = view(100);
        view.scroll(-50, 10, 200);
        assert_eq!(view.top, 0);
        view.scroll(5000, 10, 200);
        assert_eq!(view.top, 800);
        view.reveal(3, 10, 200);
        assert_eq!(view.top, 30);
        view.reveal(30, 10, 200);
        assert_eq!(view.top, 110);
        let (offset, length) = view.handle(10, 200, 180, 20).unwrap();
        view.drag(offset, 10, 200, 180, 20);
        assert!((view.top - 110).abs() <= 6, "{}", view.top);
        view.drag(1000, 10, 200, 180, 20);
        assert_eq!(view.top, 800);
        assert_eq!(view.handle(10, 200, 180, 20), Some((180 - length, length)));
        view.show(vec![0], 100);
        view.scroll(0, 10, 200);
        assert_eq!((view.top, view.handle(10, 200, 180, 20)), (0, None));
    }

    #[test]
    fn entries_next_to_each_other_share_a_line() {
        let mut view = view(7);
        view.across = 3;
        view.scroll(1000, 10, 20);
        assert_eq!(view.top, 10);
        view.reveal(2, 10, 20);
        assert_eq!(view.top, 0);
        view.reveal(6, 10, 20);
        assert_eq!(view.top, 10);
    }

    #[test]
    fn an_empty_list_has_nothing_to_go_to() {
        let mut view = view(0);
        assert_eq!(view.near_focus(1), None);
        view.select_all();
        view.scroll(10, 10, 100);
        assert_eq!((view.count(), view.top), (0, 0));
    }

    #[test]
    fn headings_take_up_lines_of_their_own() {
        let mut view = view(5);
        view.headings = vec![(0, Key::Today), (2, Key::LastWeek), (3, Key::LongAgo)];
        let lines: Vec<_> = (0..9).map(|line| view.at(line)).collect();
        let (today, week, ago) = (Err(Key::Today), Err(Key::LastWeek), Err(Key::LongAgo));
        // Behind the last line there is nothing, which is where a position is that does not exist.
        let expected = [today, Ok(0), Ok(1), week, Ok(2), ago, Ok(3), Ok(4), Ok(5)];
        assert_eq!(lines, expected);
        for position in 0..5 {
            assert_eq!(view.at(view.line(position)), Ok(position));
        }
        // All eight lines can be seen, and the first entry with its heading.
        view.scroll(1000, 10, 30);
        assert_eq!(view.top, 50);
        view.reveal(2, 10, 30);
        assert_eq!(view.top, 30);
        view.reveal(1, 10, 30);
        assert_eq!(view.top, 20);
        view.reveal(4, 10, 30);
        assert_eq!(view.top, 50);
        // A box around the third and fourth line has one entry in it.
        view.band(&[], |line, _| (2..4).contains(&line));
        assert_eq!(selected(&view), [1]);
        // Another order has other headings, or none.
        view.show(vec![4, 3], 5);
        assert_eq!((view.at(0), view.line(1)), (Ok(0), 1));
    }
}
