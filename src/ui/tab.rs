//! One tab: a folder, how it is shown, and where the user came from.

use super::view::View;
use crate::{
    folder::Folder,
    listing::Listing,
    places::{self, Place},
    query::Query,
    search::Search,
    sort::{self, Column, Sort},
};
use std::path::{Path, PathBuf};

/// A folder to come back to.
pub struct Visit {
    pub path: PathBuf,
    top: i32,
    focus: Option<PathBuf>,
}

#[derive(Default)]
pub struct Tab {
    pub path: PathBuf,
    pub listing: Listing,
    pub view: View,
    sort: Sort,
    /// The recycle bin has an order of its own.
    bin_sort: Sort,
    pub back: Vec<Visit>,
    pub forward: Vec<Visit>,

    /// What is in the search box.
    pub query: String,
    /// Set while the list shows what a search found, not what is in the folder.
    pub search: Option<Search>,

    /// Reads the folder and watches it, while the tab is in front.
    pub folder: Option<Folder>,
    /// Marks the answers that are meant for what the tab shows now.
    pub turn: u64,
    /// The folder has not been read yet.
    pub loading: bool,
    /// Why the folder cannot be shown.
    pub error: Option<String>,
    /// What to select once the folder has been read.
    pub wanted: Vec<PathBuf>,
    /// Where to scroll to then.
    wanted_top: Option<i32>,
}

impl Tab {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            loading: true,
            // What was deleted by mistake was usually deleted just now.
            bin_sort: Sort {
                by: Column::Modified,
                descending: true,
            },
            ..Self::default()
        }
    }

    pub fn place(&self) -> Place {
        Place::of(&self.path)
    }

    /// The folder in which something can be created.
    pub fn target(&self) -> Option<&Path> {
        (self.place() == Place::Folder).then_some(&self.path)
    }

    /// Whether the list shows files where they really are, and not drives or deleted files.
    pub fn has_files(&self) -> bool {
        self.place() == Place::Folder || self.search.is_some()
    }

    pub fn shows_drives(&self) -> bool {
        self.place() == Place::Computer && self.search.is_none()
    }

    pub fn shows_bin(&self) -> bool {
        self.place() == Place::RecycleBin
    }

    pub fn sort(&self) -> Sort {
        match self.place() {
            Place::RecycleBin => self.bin_sort,
            // The drives have their letters.
            Place::Computer if self.search.is_none() => Sort::default(),
            _ => self.sort,
        }
    }

    /// Sorts by a column, or the other way round if it does so already.
    pub fn sort_by(&mut self, column: Column) {
        let sort = if self.shows_bin() {
            &mut self.bin_sort
        } else {
            &mut self.sort
        };
        // What is new and what is large is what people look for first.
        let descending = matches!(column, Column::Modified | Column::Size);
        sort.descending = if sort.by == column {
            !sort.descending
        } else {
            descending
        };
        sort.by = column;
    }

    /// What the tab is called.
    pub fn title(&self) -> String {
        places::title(&self.path)
    }

    pub fn is_searching(&self) -> bool {
        self.search.as_ref().is_some_and(|search| search.running)
    }

    fn visit(&self) -> Visit {
        let focus = self
            .view
            .focus
            .map(|focus| self.listing.path(self.view.entry(focus)));
        Visit {
            path: self.path.clone(),
            top: self.view.top,
            focus,
        }
    }

    /// Goes to another folder. The next listing is the one of that folder.
    pub fn go(&mut self, path: PathBuf) {
        // Going up, the folder just left is selected.
        let mut ancestors = self.path.ancestors();
        self.wanted = ancestors
            .find(|at| places::parent(at).as_ref() == Some(&path))
            .map_or_else(Vec::new, |at| vec![at.to_path_buf()]);
        self.back.push(self.visit());
        self.forward.clear();
        self.enter(path);
    }

    /// Goes one step through the history.
    pub fn step(&mut self, back: bool) -> bool {
        let now = self.visit();
        let (from, to) = if back {
            (&mut self.back, &mut self.forward)
        } else {
            (&mut self.forward, &mut self.back)
        };
        let Some(visit) = from.pop() else {
            return false;
        };
        to.push(now);
        self.enter(visit.path);
        self.wanted = visit.focus.into_iter().collect();
        self.wanted_top = Some(visit.top);
        true
    }

    fn enter(&mut self, path: PathBuf) {
        self.path = path;
        self.loading = true;
        self.query.clear();
        self.search = None;
        self.folder = None;
        self.error = None;
        self.wanted_top = None;
        self.view = View::default();
        self.listing = Listing::default();
    }

    /// Takes over what is in the folder. Selection and focus stay with the files they were on.
    pub fn fill(&mut self, listing: Listing, hidden: bool) {
        let mut selected = std::mem::take(&mut self.wanted);
        let mut focus = None;
        if selected.is_empty() {
            selected = self.selection();
            focus = self
                .view
                .focus
                .map(|focus| self.listing.path(self.view.entry(focus)));
        }
        self.listing = listing;
        let top = self.wanted_top.take().unwrap_or(self.view.top);
        let across = self.view.across;
        self.view = View::default();
        (self.view.top, self.view.across) = (top, across);
        self.arrange(hidden);
        // Looking for each file is only slow if there are many of both.
        let position = |tab: &Self, path: &Path| {
            let entry = tab.listing.find(path)? as u32;
            tab.view.order.iter().position(|&other| other == entry)
        };
        for path in selected.iter().take(1000) {
            if let Some(position) = position(self, path) {
                self.view.add(position);
            }
        }
        if let Some(position) = focus.and_then(|focus| position(self, &focus)) {
            self.view.look_at(position);
        }
    }

    /// Takes over what a search found, which is in the order of the names.
    pub fn found(&mut self, batch: Listing, done: bool, replace: bool, hidden: bool) {
        if let Some(search) = &mut self.search {
            search.running = !done;
        }
        if replace {
            return self.fill(batch, hidden);
        }
        if self.listing.entries.is_empty() {
            self.listing = batch;
            return self.arrange(hidden);
        }
        let first = self.listing.entries.len() as u32;
        self.listing.append(batch);
        // New results are put at the end, so that nothing moves away under the mouse.
        let all = self.listing.entries.len() as u32;
        let mut new: Vec<u32> = (first..all).collect();
        sort::sort(&self.listing, &mut new, self.sort());
        let order = self.view.order.iter().copied().chain(new).collect();
        self.view.show(order, all as usize);
        if done {
            // Nothing is added any more, so everything can take its place.
            self.view.renumber(&sort::by_name(&mut self.listing));
            self.arrange(hidden);
        }
    }

    /// Makes room for the results of a search.
    pub fn start_search(&mut self, search: Search) {
        self.search = Some(search);
        self.folder = None;
        self.error = None;
        self.view = View::default();
        self.listing = Listing::default();
    }

    /// Filters and sorts what is already there.
    pub fn arrange(&mut self, hidden: bool) {
        let query = Query::new(&self.query);
        let listing = &self.listing;
        // The results of a search match already.
        let mut order = if self.search.is_some() || query.is_empty() {
            (0..listing.entries.len() as u32).collect()
        } else {
            query.filter(listing)
        };
        // Emptying the recycle bin takes everything with it, so everything is shown.
        if !hidden && self.search.is_none() && !self.shows_bin() {
            order.retain(|&index| !listing.entries[index as usize].is_hidden());
        }
        sort::sort(listing, &mut order, self.sort());
        self.view.show(order, self.listing.entries.len());
    }

    /// The paths of everything that is selected.
    pub fn selection(&self) -> Vec<PathBuf> {
        self.view
            .selection()
            .map(|entry| self.listing.path(entry))
            .collect()
    }

    /// The same for the recycle bin: where everything was.
    pub fn origins(&self) -> Vec<PathBuf> {
        self.view
            .selection()
            .map(|entry| self.listing.origin(entry))
            .collect()
    }

    pub fn selected_bytes(&self) -> u64 {
        self.view
            .selection()
            .map(|entry| &self.listing.entries[entry])
            .map(|entry| entry.size)
            .sum()
    }

    /// The next entry whose name begins with `start`, from the focus on. While somebody is still
    /// typing the same word, the current one may stay.
    pub fn find(&self, start: &[u16], stay: bool) -> Option<usize> {
        let count = self.view.len();
        let first = self
            .view
            .focus
            .map_or(0, |focus| if stay { focus } else { focus + 1 });
        let lower = crate::query::lower;
        (0..count).map(|i| (first + i) % count).find(|&position| {
            let name = self
                .listing
                .name(&self.listing.entries[self.view.entry(position)]);
            name.len() >= start.len()
                && name
                    .iter()
                    .zip(start)
                    .all(|(&letter, &wanted)| lower(letter) == wanted)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(names: &[&str]) -> Tab {
        let mut tab = Tab::new(PathBuf::from(r"C:\a\b"));
        fill(&mut tab, names);
        tab
    }

    fn fill(tab: &mut Tab, names: &[&str]) {
        let mut listing = Listing::new(tab.path.clone());
        names
            .iter()
            .for_each(|name| listing.push_folder(Path::new(name)));
        sort::by_name(&mut listing);
        tab.fill(listing, false);
    }

    fn focused(tab: &Tab) -> String {
        let entry = tab.view.entry(tab.view.focus.unwrap());
        String::from_utf16_lossy(tab.listing.name(&tab.listing.entries[entry]))
    }

    #[test]
    fn a_new_file_does_not_move_the_selection() {
        let mut tab = tab(&["b", "c", "d"]);
        tab.view.select(1, super::super::view::How::Alone);
        fill(&mut tab, &["d", "a", "c", "b"]);
        assert_eq!(focused(&tab), "c");
        assert_eq!(tab.selection(), [PathBuf::from(r"C:\a\b\c")]);
        fill(&mut tab, &["a", "b"]);
        assert_eq!((tab.view.focus, tab.view.count()), (None, 0));
    }

    #[test]
    fn going_up_selects_where_you_came_from_and_back_restores_the_place() {
        let mut tab = tab(&["x", "y", "z"]);
        tab.view.select(2, super::super::view::How::Alone);
        tab.view.top = 7;
        tab.go(PathBuf::from(r"C:\a"));
        fill(&mut tab, &["a", "b", "c"]);
        assert_eq!(focused(&tab), "b");
        assert!(tab.step(true));
        fill(&mut tab, &["x", "y", "z"]);
        assert_eq!((focused(&tab).as_str(), tab.view.top), ("z", 7));
        assert!(!tab.step(true));
        assert!(tab.step(false));
        assert_eq!(tab.path, PathBuf::from(r"C:\a"));
    }

    #[test]
    fn above_a_drive_are_all_drives_and_the_one_you_came_from_is_selected() {
        let drive = |root: &str, name: &str| places::Drive {
            root: root.into(),
            name: name.into(),
            kind: 3,
            free: 1,
            total: 2,
        };
        let drives = [drive(r"C:\", "Zebra"), drive(r"D:\", "Ant")];
        let mut tab = Tab::new(PathBuf::from(r"D:\"));
        assert!(tab.has_files() && tab.target().is_some());
        tab.sort_by(Column::Size);
        tab.go(places::parent(&tab.path).unwrap());
        assert!(tab.shows_drives() && !tab.has_files() && tab.target().is_none());
        tab.fill(places::listing(&drives), false);
        // In the order of their letters, whatever the folders are sorted by.
        assert_eq!(tab.view.order, [0, 1]);
        assert_eq!(focused(&tab), "Ant (D:)");
        assert_eq!(tab.selection(), [PathBuf::from(r"D:\")]);
        assert_eq!(places::parent(&tab.path), None);
        assert_eq!(tab.sort(), Sort::default());
        assert!(tab.step(true));
        assert_eq!(tab.sort().by, Column::Size);
    }

    #[test]
    fn the_recycle_bin_shows_hidden_files_and_begins_with_the_latest() {
        let mut tab = Tab::new(places::RECYCLE_BIN.into());
        let mut listing = Listing::default();
        for (i, name) in ["old", "new", "old"].iter().enumerate() {
            let name: Vec<u16> = name.encode_utf16().collect();
            let raw = crate::listing::Raw::new(&name, 2, 1, i as i64);
            let place = PathBuf::from(format!(r"C:\bin\$R{i}"));
            listing.push_placed(&place, Path::new(r"C:\x"), &raw);
        }
        tab.fill(listing, false);
        assert_eq!(tab.view.order, [2, 1, 0]);
        // Two files with the same name from the same folder are still two files.
        tab.view.select(2, super::super::view::How::Alone);
        assert_eq!(tab.selection(), [PathBuf::from(r"C:\bin\$R0")]);
        assert_eq!(tab.origins(), [PathBuf::from(r"C:\x\old")]);
        let again = tab.listing.clone();
        tab.fill(again, false);
        assert_eq!(tab.selection(), [PathBuf::from(r"C:\bin\$R0")]);
    }

    #[test]
    fn typing_finds_the_next_name() {
        let mut tab = tab(&["alpha", "beta", "beach", "gamma"]);
        let find =
            |tab: &Tab, text: &str, stay| tab.find(&text.encode_utf16().collect::<Vec<_>>(), stay);
        // Sorted: alpha, beach, beta, gamma.
        assert_eq!(find(&tab, "b", false), Some(1));
        tab.view.look_at(1);
        assert_eq!(find(&tab, "b", false), Some(2));
        assert_eq!(find(&tab, "be", true), Some(1));
        assert_eq!(find(&tab, "bet", true), Some(2));
        assert_eq!(find(&tab, "x", true), None);
    }

    #[test]
    fn results_come_bit_by_bit_and_the_selection_stays() {
        let results = |names: &[&str]| {
            let mut batch = Listing::new(PathBuf::from("x"));
            names.iter().for_each(|name| batch.push_file(name));
            batch
        };
        let names = |tab: &Tab| -> Vec<String> {
            let entries = (0..tab.view.len()).map(|i| &tab.listing.entries[tab.view.entry(i)]);
            entries
                .map(|entry| String::from_utf16_lossy(tab.listing.name(entry)))
                .collect()
        };
        let mut tab = tab(&["old"]);
        tab.listing = Listing::default();
        tab.view = View::default();
        tab.found(results(&["d", "f"]), false, false, false);
        tab.view.select(1, super::super::view::How::Alone);
        tab.found(results(&["a", "e"]), false, false, false);
        assert_eq!(names(&tab), ["d", "f", "a", "e"]);
        tab.found(results(&["b"]), true, false, false);
        assert_eq!(names(&tab), ["a", "b", "d", "e", "f"]);
        assert_eq!((focused(&tab).as_str(), tab.view.count()), ("f", 1));
        // What an old index said is replaced by what there is.
        tab.found(results(&["c", "f", "g"]), true, true, false);
        assert_eq!(names(&tab), ["c", "f", "g"]);
        assert_eq!((focused(&tab).as_str(), tab.view.count()), ("f", 1));
        tab.found(results(&["c"]), true, true, false);
        assert_eq!((tab.view.focus, tab.view.count()), (None, 0));
    }

    #[test]
    fn the_filter_leaves_only_what_matches() {
        let mut tab = tab(&["one.txt", "two.txt", "three.md"]);
        tab.query = "*.txt".into();
        tab.arrange(false);
        assert_eq!(tab.view.len(), 2);
        tab.query.clear();
        tab.arrange(false);
        assert_eq!(tab.view.len(), 3);
    }
}
