//! One tab: a folder, how it is shown, and where the user came from.

use super::view::View;
use crate::{
    archive,
    days::Steps,
    event::Post,
    folder::Folder,
    icons::is_picture,
    listing::Listing,
    places::{self, Place},
    query::Query,
    search::Search,
    sort::{self, Column, Sort},
};
use std::{
    collections::HashMap,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

/// A folder to come back to.
pub struct Visit {
    pub path: PathBuf,
    top: i32,
    focus: Option<PathBuf>,
}

#[derive(Default)]
pub struct Tab {
    pub path: PathBuf,
    /// What that path leads to.
    place: Place,
    pub listing: Listing,
    pub view: View,
    /// The order of the folder. What the tab shows can have another one: see `sort`.
    pub order: Sort,
    pub back: Vec<Visit>,
    pub forward: Vec<Visit>,

    /// What is in the search box.
    pub query: String,
    /// Set while the list shows what a search found, not what is in the folder.
    pub search: Option<Search>,

    /// Finds out how large the folders are, or has done so. Only if somebody wants to know.
    pub measure: Option<Search>,
    /// What the folders looked like then.
    measured: Vec<(OsString, i64)>,

    /// Reads the folder and watches it, while the tab is in front.
    pub folder: Option<Folder>,
    /// Marks the answers that are meant for what the tab shows now.
    pub turn: u64,
    /// It has pictures, and shows them.
    pub previews: bool,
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
            place: Place::of(&path),
            path,
            loading: true,
            ..Self::default()
        }
    }

    pub fn place(&self) -> Place {
        self.place
    }

    /// The folder in which something can be created.
    pub fn target(&self) -> Option<&Path> {
        (self.place == Place::Folder).then_some(&self.path)
    }

    /// The path, if it is one that people write.
    pub fn address(&self) -> Option<&Path> {
        matches!(self.place, Place::Folder | Place::Archive | Place::Server).then_some(&self.path)
    }

    /// Whether the list shows files where they really are, and not drives, deleted or packed files.
    pub fn has_files(&self) -> bool {
        match self.place {
            Place::Folder => true,
            Place::Computer => self.search.is_some(),
            Place::RecycleBin | Place::Archive | Place::Network | Place::Server => false,
        }
    }

    /// Whether what is selected can be copied or dragged somewhere else.
    pub fn can_be_copied(&self) -> bool {
        self.has_files() || self.shows_archive()
    }

    pub fn shows_drives(&self) -> bool {
        self.place == Place::Computer && self.search.is_none()
    }

    pub fn shows_bin(&self) -> bool {
        self.place == Place::RecycleBin
    }

    /// Whether it shows computers, or what one of them shares.
    pub fn shows_network(&self) -> bool {
        matches!(self.place, Place::Network | Place::Server)
    }

    /// Whether there is something below what it shows that can be searched.
    pub fn can_be_searched(&self) -> bool {
        !self.shows_bin() && !self.shows_network()
    }

    pub fn shows_archive(&self) -> bool {
        self.place == Place::Archive
    }

    /// Whether an entry is something that Ariadne shows itself.
    pub fn opens_here(&self, index: usize) -> bool {
        let entry = &self.listing.entries[index];
        // A ZIP file in another one has to be unpacked before.
        let archive = || self.has_files() && archive::has_ending(&self.listing.path(index));
        !self.shows_bin() && (entry.is_folder() || archive())
    }

    /// Whether it shows what was downloaded, and when.
    pub fn is_downloads(&self) -> bool {
        self.search.is_none() && places::is_downloads(&self.path)
    }

    fn is_by_arrival(&self) -> bool {
        self.order.by == Column::Created && self.is_downloads()
    }

    pub fn sort(&self) -> Sort {
        match self.order.by {
            // The drives have their letters.
            _ if self.shows_drives() => Sort::default(),
            // A search does not find out when something was created.
            Column::Created if self.search.is_some() => Sort {
                by: Column::Modified,
                ..self.order
            },
            _ => self.order,
        }
    }

    /// Sorts by a column, or the other way round if it does so already.
    pub fn sort_by(&mut self, column: Column) {
        let now = self.sort();
        // What is new and what is large is what people look for first.
        use Column::*;
        let descending = match column {
            _ if now.by == column => !now.descending,
            Modified | Created | Size => true,
            Name | Kind => false,
        };
        self.order = Sort {
            by: column,
            descending,
        };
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
        self.come_back(visit);
        true
    }

    fn come_back(&mut self, visit: Visit) {
        self.enter(visit.path);
        self.wanted = visit.focus.into_iter().collect();
        self.wanted_top = Some(visit.top);
    }

    /// Lets go of everything that can be read again, for as long as the tab is closed.
    pub fn rest(&mut self) {
        self.come_back(self.visit());
    }

    fn enter(&mut self, path: PathBuf) {
        self.place = Place::of(&path);
        self.path = path;
        // Every folder has an order of its own.
        self.order = Sort::default();
        self.loading = true;
        self.query.clear();
        self.search = None;
        self.folder = None;
        self.measure = None;
        self.previews = false;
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
        self.measure = None;
        self.previews = false;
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
        if !self.can_be_searched() && !query.contents().is_empty() {
            // Nobody looks into deleted files.
            order.clear();
        }
        // Emptying the recycle bin takes everything with it, so everything is shown.
        if !hidden && self.search.is_none() && !self.shows_bin() {
            order.retain(|&index| !listing.entries[index as usize].is_hidden());
        }
        if self.is_by_arrival() {
            sort::by_arrival(listing, &mut order, self.order.descending);
        } else {
            sort::sort(listing, &mut order, self.sort());
        }
        self.view.show(order, self.listing.entries.len());
        self.divide();
    }

    /// Writes above what was downloaded how long ago that was. There is no room for that between
    /// pictures.
    pub fn divide(&mut self) {
        let listing = &self.listing;
        self.view.headings = if self.is_by_arrival() && !self.previews {
            let arrived = |&entry: &u32| listing.created(entry as usize);
            Steps::now().divide(&self.view.order, arrived)
        } else {
            Vec::new()
        };
    }

    /// Decides how to show the folder. `wanted` says whether pictures are to be shown at all.
    pub fn choose_previews(&mut self, wanted: bool) {
        let listing = &self.listing;
        let has_pictures = || {
            let mut entries = listing.entries.iter();
            entries.any(|entry| is_picture(listing, entry))
        };
        let is_folder = self.target().is_some() && self.search.is_none();
        self.previews = wanted && is_folder && has_pictures();
        self.divide();
    }

    /// Whether the entries are next to each other as well as below each other.
    pub fn has_tiles(&self) -> bool {
        self.previews || self.shows_drives()
    }

    /// Whether it is known how large the folders are, or at least that they are larger than that.
    pub fn knows_sizes(&self) -> bool {
        self.measure.is_some() || self.shows_bin()
    }

    pub fn is_measuring(&self) -> bool {
        self.measure.as_ref().is_some_and(|measure| measure.running)
    }

    /// Finds out how large the folders are, if that is not known already.
    pub fn measure(&mut self, post: &Post) {
        // Only something new in them can have changed that. It does not matter what else happens
        // in the folder around them.
        let folders = self
            .listing
            .entries
            .iter()
            .filter(|entry| entry.is_folder());
        let folders = folders.map(|entry| {
            let name = OsString::from_wide(self.listing.name(entry));
            (name, entry.modified)
        });
        let folders: Vec<_> = folders.collect();
        if self.is_measuring() || self.measure.is_some() && self.measured == folders {
            return;
        }
        let names: Vec<OsString> = folders.iter().map(|(name, _)| name.clone()).collect();
        self.measured = folders;
        self.measure = (!names.is_empty())
            .then(|| Search::measure(self.path.clone(), names, self.turn, post.clone()));
    }

    /// Takes over how large they are, in the order of `measured`.
    pub fn measured(&mut self, sizes: Vec<u64>, done: bool, hidden: bool) {
        let Some(measure) = &mut self.measure else {
            return;
        };
        measure.running = !done;
        let names = self
            .measured
            .iter()
            .map(|(name, _)| name.encode_wide().collect());
        let sizes: HashMap<Vec<u16>, u64> = names.zip(sizes).collect();
        self.listing
            .set_sizes(|name, before| match sizes.get(name) {
                // Until all of it is counted, what was known before is closer to it.
                Some(&size) if !done => size.max(before),
                Some(&size) => size,
                None => before,
            });
        if done && self.sort().by == Column::Size {
            self.arrange(hidden);
        }
    }

    /// Only a search looks into the files, and it was not started yet.
    pub fn waits_for_enter(&self) -> bool {
        self.search.is_none()
            && self.can_be_searched()
            && !Query::new(&self.query).contents().is_empty()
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
    fn a_closed_tab_comes_back_the_way_it_was() {
        let mut tab = tab(&["x", "y", "z"]);
        tab.go(PathBuf::from(r"C:\a\b\c"));
        fill(&mut tab, &["1", "2", "3"]);
        tab.view.select(1, super::super::view::How::Alone);
        tab.view.top = 5;
        tab.rest();
        assert!(tab.loading && tab.listing.entries.is_empty());
        fill(&mut tab, &["1", "2", "3"]);
        assert_eq!((focused(&tab).as_str(), tab.view.top), ("2", 5));
        assert!(tab.step(true));
        assert_eq!(tab.path, PathBuf::from(r"C:\a\b"));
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
        assert_eq!(tab.view.order, [0, 1, 2]);
        assert_eq!(focused(&tab), "Ant (D:)");
        assert_eq!(tab.selection(), [PathBuf::from(r"D:\")]);
        assert_eq!(places::parent(&tab.path), None);
        assert_eq!(tab.sort(), Sort::default());
    }

    #[test]
    fn the_recycle_bin_shows_hidden_files_and_begins_with_the_latest() {
        let mut tab = Tab::new(places::RECYCLE_BIN.into());
        tab.order = places::order(&tab.path);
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
    fn downloads_begin_with_what_came_last_and_say_when() {
        use crate::loc::Key;
        use std::{fs, os::windows::fs::FileTimesExt, time::*};
        // The file system makes the dates, in a folder that stands for the real one.
        let folder = std::env::temp_dir().join("ariadne-downloads");
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("zebra")).unwrap();
        let days = |days: u64| SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
        let file = |name: &str, created, modified| {
            let file = fs::File::create(folder.join(name)).unwrap();
            let times = fs::FileTimes::new().set_modified(modified);
            file.set_times(times.set_created(created)).unwrap();
        };
        // Downloaded long ago and changed just now, and the other way round.
        file("a.txt", days(900), days(0));
        file("b.zip", days(800), days(1));
        file("c.pdf", days(0), days(2000));
        let fill = |tab: &mut Tab| {
            let mut listing = Listing::read(&folder, true).unwrap();
            sort::by_name(&mut listing);
            tab.fill(listing, false);
        };
        let names = |tab: &Tab| -> Vec<String> {
            let entries = (0..tab.view.len()).map(|i| &tab.listing.entries[tab.view.entry(i)]);
            entries
                .map(|entry| String::from_utf16_lossy(tab.listing.name(entry)))
                .collect()
        };
        let id = windows::Win32::UI::Shell::FOLDERID_Downloads;
        let mut tab = Tab::new(places::known_path(&id).unwrap());
        tab.order = places::order(&tab.path);
        fill(&mut tab);
        // A folder is not in front of a file that came later.
        assert_eq!(names(&tab), ["c.pdf", "zebra", "b.zip", "a.txt"]);
        let steps = |tab: &Tab| tab.view.headings.clone();
        assert_eq!(steps(&tab), [(0, Key::Today), (2, Key::LongAgo)]);
        tab.query = "b".into();
        tab.arrange(false);
        assert_eq!(steps(&tab), [(0, Key::Today), (1, Key::LongAgo)]);
        tab.query.clear();
        // The other way round, and by name, which is like everywhere else.
        tab.sort_by(Column::Created);
        tab.arrange(false);
        assert_eq!(names(&tab), ["a.txt", "b.zip", "zebra", "c.pdf"]);
        assert_eq!(steps(&tab), [(0, Key::LongAgo), (2, Key::Today)]);
        tab.sort_by(Column::Name);
        tab.arrange(false);
        assert_eq!(names(&tab), ["zebra", "a.txt", "b.zip", "c.pdf"]);
        assert_eq!(steps(&tab), []);
        // In any other folder, folders are in front even if it is in the same order.
        tab.go(r"C:\a".into());
        tab.sort_by(Column::Created);
        fill(&mut tab);
        assert_eq!(names(&tab), ["zebra", "c.pdf", "b.zip", "a.txt"]);
        assert_eq!(steps(&tab), []);
        fs::remove_dir_all(&folder).unwrap();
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
