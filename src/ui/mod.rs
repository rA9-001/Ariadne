//! The window: what it consists of, and what it does with messages and events.

mod draw;
mod edit;
mod frame;
mod input;
mod layout;
mod modal;
mod tab;
mod view;

use crate::{
    Start, archive, as_before, clipboard, drag,
    event::{self, Event, Post, WM_EVENT},
    folder::Folder,
    gfx::{Canvas, Rect},
    icons::Icons,
    listing::Listing,
    loc::{Key, t, tf},
    mark,
    ops::{self, Deleted, History, Job, Name, Numbered, Step},
    places::{self, Drive, Known, Place},
    search::Search,
    settings::{Settings, Tabs},
    shell,
    takeover::Takeover,
    theme::Theme,
    update::{self, News, Release},
};
use edit::{Edit, Kind};
use input::Press;
use layout::{Hit, Layout};
use modal::Later;
use std::{
    cell::RefCell,
    collections::HashSet,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{Receiver, channel},
    },
    thread,
    time::{Duration, Instant},
};
use tab::Tab;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Ole::*},
        UI::{Controls::WM_MOUSELEAVE, HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
    core::{HSTRING, PCWSTR, w},
};

/// What is being deleted from the recycle bin for good. Nobody has to watch that, so it is not
/// shown any more.
#[derive(Default)]
struct Going {
    jobs: usize,
    all: bool,
    places: HashSet<PathBuf>,
}

pub struct App {
    window: HWND,
    /// What the taskbar calls the window: the folder in front.
    title: String,
    dpi: u32,
    theme: Theme,
    /// Taken out while it is drawn on.
    canvas: Option<Canvas>,
    layout: Layout,
    settings: Settings,
    icons: Icons,
    post: Post,
    events: Receiver<Event>,

    tabs: Vec<Tab>,
    active: usize,
    /// Tabs that were closed, and where they were. The latest is the last.
    closed: Vec<(usize, Tab)>,
    known: Vec<Known>,
    drives: Vec<Drive>,
    /// How many lines of the sidebar are scrolled away.
    side_top: usize,
    /// Nobody asked this window for a certain folder, so its tabs are the ones to remember.
    is_main: bool,

    /// What can be undone, the latest last.
    undo: Vec<Vec<Step>>,
    /// What was undone, and can be done again.
    redo: Vec<Vec<Step>>,
    /// Files that were cut, and the state of the clipboard this belongs to.
    cut: (HashSet<PathBuf>, u32),
    /// Copying and the like that is still going on.
    jobs: usize,
    going: Going,
    /// The window is closed, but the jobs have to be finished.
    closing: bool,
    /// Somebody asked for a newer version, and there is no answer yet.
    updating: bool,
    /// The shell may just have made a new file here, which wants a name.
    expecting: Option<Instant>,
    /// Something new that gets a name as soon as it is in the list.
    unnamed: Option<PathBuf>,

    /// Something worth saying in the status bar until the next click or key.
    notice: Option<String>,
    hot: Option<Hit>,
    press: Option<Press>,
    /// Where files would be dropped.
    drop: Option<Hit>,
    edit: Option<Edit>,
    /// The beginning of a name, typed in the list.
    typed: (Vec<u16>, Option<Instant>),
    wheel: i32,
    /// The window is in front.
    focused: bool,
    /// Counts the questions asked in the background, so that late answers are recognised.
    turn: u64,
    later: Vec<Later>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Does something with the window. Afterwards, whatever opens a menu or a dialog gets its turn:
/// those handle messages of their own, and must not find the window in the middle of something.
/// `None` if that is the case already.
pub fn with<R>(act: impl FnOnce(&mut App) -> R) -> Option<R> {
    let (result, later) = APP.with(|app| {
        let mut app = app.try_borrow_mut().ok()?;
        let app = app.as_mut()?;
        let result = act(app);
        Some((result, std::mem::take(&mut app.later)))
    })?;
    later.into_iter().for_each(modal::run);
    Some(result)
}

/// Says what went wrong while Windows has the mouse.
pub fn complain(error: &str) {
    with(|app| app.say(tf(Key::Failed, &[error])));
}

/// Whether the mouse is over a window of Ariadne, this one or another.
pub fn is_under_mouse() -> bool {
    let mut point = POINT::default();
    let mut name = [0; 32];
    let length = unsafe {
        let _ = GetCursorPos(&mut point);
        let window = GetAncestor(WindowFromPoint(point), GA_ROOT);
        GetClassNameW(window, &mut name)
    };
    name[..length.max(0) as usize] == *unsafe { CLASS.as_wide() }
}

/// The same for when there is no result.
fn act(act: impl FnOnce(&mut App)) {
    with(act);
}

/// How long the window waits for its first folder. A window that appears complete feels faster
/// than one that appears empty and is filled a moment later.
const FIRST: Duration = Duration::from_millis(150);
/// The same for every other folder.
const NEXT: Duration = Duration::from_millis(60);

/// Shows the window until it is closed.
pub fn run(start: Start, settings: Settings) {
    let (sender, events) = channel();
    let post = Post(sender);
    let is_main = matches!(start, Start::Main | Start::Again(_, true));
    // Only a folder by itself may be missing the file that somebody wants to show in it.
    let asked = match &start {
        Start::Folder(folder, None) if folder.is_absolute() => Some((folder.clone(), post.clone())),
        _ => None,
    };
    let mut notice = None;
    let (Tabs { mut paths, active }, select) = match start {
        Start::Main => (settings.tabs.clone().unwrap_or_default(), None),
        Start::Folder(folder, file) => {
            let paths = vec![folder];
            (Tabs { paths, active: 0 }, file)
        }
        Start::Again(tabs, _) => {
            notice = Some(tf(Key::Updated, &[env!("CARGO_PKG_VERSION")]));
            (tabs, None)
        }
    };
    if paths.is_empty() {
        paths.push(places::COMPUTER.into());
    }
    let order = settings.sort.unwrap_or_default();
    let tabs = paths.into_iter().map(|path| Tab::new(path, order));
    let mut tabs: Vec<Tab> = tabs.collect();
    let active = active.min(tabs.len() - 1);
    tabs[active].wanted.extend(select);
    let mut app = App {
        window: HWND::default(),
        title: String::new(),
        dpi: 96,
        theme: Theme::of_windows(),
        canvas: None,
        layout: Layout::default(),
        settings,
        icons: Icons::new(post.clone()),
        post,
        events,
        tabs,
        active,
        closed: Vec::new(),
        known: Vec::new(),
        drives: Vec::new(),
        side_top: 0,
        is_main,
        undo: Vec::new(),
        redo: Vec::new(),
        cut: Default::default(),
        jobs: 0,
        going: Going::default(),
        closing: false,
        updating: false,
        expecting: None,
        unnamed: None,
        notice,
        hot: None,
        press: None,
        drop: None,
        edit: None,
        typed: Default::default(),
        wheel: 0,
        focused: true,
        turn: 0,
        later: Vec::new(),
    };
    // The disk, the shell and the window need time, and not each other.
    app.read();
    if !app.tab().shows_drives() {
        app.load_drives();
    }
    let known = thread::spawn(places::known);
    let icon = thread::spawn(frame::load_icon);
    let Some(window) = frame::create(&app) else {
        return;
    };
    app.window = window;
    app.scale(unsafe { GetDpiForWindow(window) });
    app.known = known.join().unwrap_or_default();
    frame::set_icon(window, icon.join().unwrap_or_default());
    app.await_folder(FIRST);
    APP.set(Some(app));
    event::set_window(window);
    with(|app| app.theme.apply(window));
    frame::show(window);

    // None of this is needed for the first picture.
    let _ = unsafe { OleInitialize(None) };
    drag::register(window);
    thread::spawn(move || {
        let takeover = Takeover::default();
        takeover.repair();
        if let Some((folder, post)) = asked
            // So that it can be tried without changing what opens folders on this PC.
            && (takeover.is_on() || cfg!(debug_assertions))
        {
            // This may take seconds, and tidying up should not wait for that.
            thread::spawn(move || {
                if let Some(window) = event::window() {
                    mark::offer(window, &folder, &post);
                }
            });
        }
        archive::tidy_up();
        update::tidy_up();
    });

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        if !input::for_edit(&message) {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    APP.take();
    mark::withdraw();
}

impl Going {
    fn without(&mut self, mut listing: Listing) -> Listing {
        if self.all {
            return Listing::default();
        }
        let before = listing.entries.len();
        listing.leave_out(&self.places);
        if self.jobs == 0 && listing.entries.len() == before {
            // This list is from afterwards. New files may get the same names.
            self.places = HashSet::new();
        }
        listing
    }
}

impl App {
    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// Fonts and icons for a display with this many dots per inch.
    fn scale(&mut self, dpi: u32) {
        self.dpi = dpi;
        self.edit = None;
        match &mut self.canvas {
            Some(canvas) => canvas.scale(dpi),
            None => self.canvas = Some(Canvas::new(dpi)),
        }
        self.icons.resize(self.px(16));
        self.redraw_all();
    }

    // ---------- Drawing again ----------

    fn redraw(&self, area: Rect) {
        let area = RECT {
            left: area.l,
            top: area.t,
            right: area.r,
            bottom: area.b,
        };
        let _ = unsafe { InvalidateRect(Some(self.window), Some(&area), false) };
    }

    fn redraw_all(&mut self) {
        let title = self.tab().title();
        if self.title != title {
            let _ = unsafe { SetWindowTextW(self.window, &HSTRING::from(&title)) };
            self.title = title;
        }
        let _ = unsafe { InvalidateRect(Some(self.window), None, false) };
    }

    /// The list and what is said about it.
    fn redraw_list(&self) {
        self.redraw(self.layout.tools);
        self.redraw(self.layout.list);
        self.redraw(self.layout.status);
    }

    // ---------- Folders ----------

    /// Starts to read the folder of the active tab, and to watch it.
    fn read(&mut self) {
        self.turn += 1;
        let (turn, post) = (self.turn, self.post.clone());
        let created = self.settings.created;
        self.forget_archive();
        let tab = self.tab_mut();
        tab.turn = turn;
        if tab.shows_drives() {
            self.show_drives();
            self.load_drives();
        } else {
            tab.folder = Some(Folder::open(tab.path.clone(), created, turn, post));
        }
    }

    /// What is known about a ZIP file only takes up room when nobody looks at it.
    fn forget_archive(&self) {
        if !self.tab().shows_archive() {
            archive::forget();
        }
    }

    fn load_drives(&self) {
        places::load_drives(self.drives.clone(), self.post.clone());
    }

    /// Puts the drives into the tab, if it shows them and any are known yet.
    fn show_drives(&mut self) {
        if self.tab().shows_drives() && !self.drives.is_empty() {
            let listing = places::listing(&self.drives);
            let tab = self.tab_mut();
            tab.loading = false;
            tab.fill(listing, false);
            self.redraw_all();
        }
    }

    /// Most folders are there within a few milliseconds. Waiting for them saves showing an empty
    /// list in between.
    fn await_folder(&mut self, longest: Duration) {
        let end = Instant::now() + longest;
        while self.tab().loading {
            let left = end.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(event) => self.on_event(event),
                Err(_) => break,
            }
        }
    }

    fn arrived(&mut self) {
        self.read();
        self.await_folder(NEXT);
        self.typed.0.clear();
        self.notice = None;
        self.hot = None;
        self.press = None;
        self.redraw_all();
    }

    /// Shows a folder in the active tab.
    pub fn go(&mut self, path: PathBuf) {
        self.edit = None;
        if path == self.tab().path && self.tab().search.is_none() {
            return self.refresh();
        }
        self.tab_mut().go(path);
        self.arrived();
    }

    fn step(&mut self, back: bool) {
        self.edit = None;
        if self.tab_mut().step(back) {
            self.arrived();
        }
    }

    fn up(&mut self) {
        if let Some(parent) = places::parent(&self.tab().path) {
            self.go(parent);
        }
    }

    /// Reads the folder and the drives again, and selects `wanted` if that is not empty.
    fn refresh_and_select(&mut self, wanted: Vec<PathBuf>) {
        self.load_drives();
        let tab = self.tab_mut();
        if tab.search.is_some() || tab.shows_drives() {
            return;
        }
        tab.wanted = wanted;
        match &tab.folder {
            Some(folder) => folder.refresh(),
            None => self.read(),
        }
    }

    fn refresh(&mut self) {
        self.icons.forget_files();
        self.tab_mut().measure = None;
        self.refresh_and_select(Vec::new());
        self.redraw_all();
    }

    fn open_tab(&mut self, path: PathBuf, show: bool) {
        let order = self.settings.sort.unwrap_or_default();
        self.tabs.insert(self.active + 1, Tab::new(path, order));
        if show {
            self.show_tab(self.active + 1)
        } else {
            self.redraw_all()
        }
    }

    fn show_tab(&mut self, index: usize) {
        self.edit = None;
        // Nobody looks at the other tabs, so nothing has to keep them up to date.
        let tab = self.tab_mut();
        (tab.folder, tab.measure) = (None, None);
        self.active = index;
        self.shown();
    }

    /// Brings the tab up to date that is in front now.
    fn shown(&mut self) {
        if self.tab().search.is_none() {
            self.read();
            self.await_folder(NEXT);
        }
        self.notice = None;
        self.hot = None;
        self.redraw_all();
    }

    fn close_tab(&mut self, index: usize) {
        if self.tabs.len() == 1 {
            return self.later.push(Later::Close);
        }
        self.edit = None;
        let mut tab = self.tabs.remove(index);
        tab.rest();
        self.closed.push((index, tab));
        if index < self.active {
            self.active -= 1;
        } else if index == self.active {
            self.active = index.min(self.tabs.len() - 1);
            self.shown();
        }
        self.hot = None;
        self.redraw_all();
    }

    /// Brings back the tab that was closed last.
    fn reopen_tab(&mut self) {
        if let Some((index, tab)) = self.closed.pop() {
            let index = index.min(self.tabs.len());
            self.tabs.insert(index, tab);
            self.active += (index <= self.active) as usize;
            self.show_tab(index);
        }
    }

    // ---------- Search ----------

    /// While somebody types, the list shows what matches in this folder.
    fn filter(&mut self, text: String) {
        let hidden = self.settings.hidden;
        let tab = self.tab_mut();
        if tab.query == text {
            return;
        }
        tab.query = text;
        if tab.search.take().is_some() {
            tab.loading = true;
            tab.listing = Default::default();
            tab.view = Default::default();
            self.read();
            self.await_folder(NEXT);
        } else {
            tab.arrange(hidden);
            tab.view.top = 0;
        }
        self.redraw_all();
    }

    /// Looks in everything below the folder.
    fn search(&mut self) {
        let roots = match self.tab().place() {
            Place::Folder | Place::Archive => vec![self.tab().path.clone()],
            Place::Computer => places::searchable(&self.drives),
            // Nothing is below it.
            Place::RecycleBin | Place::Network | Place::Server => return,
        };
        if self.tab().query.trim().is_empty() || roots.is_empty() {
            return;
        }
        self.turn += 1;
        let (turn, post) = (self.turn, self.post.clone());
        let tab = self.tab_mut();
        let search = Search::start(roots, &tab.query, turn, post);
        tab.turn = turn;
        tab.start_search(search);
        self.redraw_all();
    }

    /// Adds something to what is looked for, with the part selected that can be changed.
    fn add_condition(&mut self, text: &str) {
        let mut query = self.tab().query.trim_end().to_string();
        if !query.is_empty() {
            query.push(' ');
        }
        let value = text.find(['>', ':']).map_or(0, |at| at + 1);
        // Between the quotation marks there is nothing yet.
        let value = value + text[value..].starts_with('"') as usize;
        let start = query.encode_utf16().count() as i32 + value as i32;
        let end = start + text[value..].trim_end_matches('"').len() as i32;
        query.push_str(text);
        self.edit = None;
        self.filter(query.clone());
        self.begin_edit(Kind::Search, &query, (start, end));
    }

    fn clear_search(&mut self) {
        self.edit = None;
        self.filter(String::new());
    }

    // ---------- Files ----------

    pub fn start(&mut self, job: Job) {
        self.jobs += 1;
        ops::start(job, self.post.clone());
    }

    /// Deletes this from the recycle bin for good, or everything in it.
    pub fn purge(&mut self, places: Option<Vec<PathBuf>>) {
        self.going.jobs += 1;
        match places {
            Some(places) => {
                self.going.places.extend(places.iter().cloned());
                self.start(Job::Purge(places));
            }
            None => {
                self.going.all = true;
                self.start(Job::Empty);
            }
        }
        for tab in self.tabs.iter_mut().filter(|tab| tab.shows_bin()) {
            let listing = self.going.without(tab.listing.clone());
            tab.fill(listing, self.settings.hidden);
        }
        self.hot = None;
        self.redraw_all();
    }

    fn open_files(&mut self, paths: Vec<PathBuf>) {
        self.jobs += 1;
        // The program that opens may come to the front.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        shell::open(paths, self.post.clone());
    }

    /// Opens what is selected: a folder here, everything else in its program.
    fn open(&mut self) {
        let tab = self.tab();
        if tab.shows_bin() {
            if tab.view.count() > 0 {
                self.say(t(Key::RestoreFirst).into());
            }
            return;
        }
        let (folders, files): (Vec<_>, Vec<_>) = tab
            .view
            .selection()
            .partition(|&entry| tab.opens_here(entry));
        let paths = |entries: Vec<usize>| -> Vec<PathBuf> {
            entries
                .into_iter()
                .map(|entry| tab.listing.path(entry))
                .collect()
        };
        let (mut folders, files) = (paths(folders), paths(files));
        if !files.is_empty() {
            self.open_files(files);
        }
        if folders.len() == 1 {
            self.go(folders.remove(0));
        } else {
            folders
                .into_iter()
                .rev()
                .for_each(|folder| self.open_tab(folder, false));
        }
    }

    fn focused_path(&self) -> Option<PathBuf> {
        let tab = self.tab();
        tab.view
            .focus
            .map(|focus| tab.listing.path(tab.view.entry(focus)))
    }

    fn copy(&mut self, cut: bool) {
        let paths = self.tab().selection();
        if paths.is_empty() || !self.tab().can_be_copied() || cut && self.is_only_to_read() {
            return;
        }
        let copied = if self.tab().shows_archive() {
            clipboard::set_packed(self.window, &paths)
        } else {
            clipboard::set_files(self.window, &paths, cut)
        };
        match copied {
            Ok(()) => {
                let paths = if cut {
                    paths.into_iter().collect()
                } else {
                    HashSet::new()
                };
                self.cut = (paths, clipboard::version());
            }
            Err(e) => self.notice = Some(tf(Key::Failed, &[&e.message()])),
        }
        self.redraw_list();
    }

    /// Says so if nothing can be changed here.
    fn is_only_to_read(&mut self) -> bool {
        let packed = self.tab().shows_archive();
        if packed {
            self.say(t(Key::OnlyToRead).into());
        }
        packed
    }

    /// Unpacks the ZIP file on display.
    fn unpack(&mut self) {
        if let Some((file, _)) = archive::split(&self.tab().path) {
            self.start(Job::Unpack(file));
        }
    }

    /// Packs these into a new ZIP file, in the folder on display.
    fn pack(&mut self, from: Vec<PathBuf>) {
        let around = || from.first()?.parent();
        if let Some(to) = self.tab().target().or_else(around) {
            let to = to.into();
            self.start(Job::Pack { from, to });
        }
    }

    fn is_cut(&self, position: usize) -> bool {
        let (files, version) = &self.cut;
        if files.is_empty() || *version != clipboard::version() {
            return false;
        }
        let tab = self.tab();
        files.contains(&tab.listing.path(tab.view.entry(position)))
    }

    fn paste(&mut self) {
        if self.is_only_to_read() {
            return;
        }
        let Some(to) = self.tab().target().map(PathBuf::from) else {
            return;
        };
        match clipboard::files(self.window) {
            Some((from, true)) => {
                clipboard::clear(self.window);
                self.start(Job::Move { from, to });
            }
            Some((from, false)) => self.start(Job::Copy { from, to }),
            // Not files, but maybe something the shell can turn into some.
            None => self.later.push(Later::ShellPaste(to)),
        }
    }

    fn delete(&mut self, forever: bool) {
        if self.is_only_to_read() {
            return;
        }
        let tab = self.tab();
        let paths = tab.selection();
        if paths.is_empty() {
            return;
        }
        if tab.shows_bin() {
            let names = tab.origins();
            self.later.push(Later::Purge(paths, names));
        } else if tab.has_files() {
            self.start(if forever {
                Job::Delete(paths)
            } else {
                Job::Recycle(paths)
            });
        }
    }

    /// Puts back what is selected in the recycle bin.
    fn restore(&mut self) {
        let tab = self.tab();
        let both = tab.origins().into_iter().zip(tab.selection());
        let files: Vec<_> = both.map(|(from, place)| Deleted { from, place }).collect();
        if tab.shows_bin() && !files.is_empty() {
            self.start(Job::Restore(files));
        }
    }

    fn undo(&mut self) {
        match self.undo.pop() {
            Some(steps) => self.start(Job::Undo(steps)),
            None => self.say(t(Key::NothingToUndo).into()),
        }
    }

    fn redo(&mut self) {
        match self.redo.pop() {
            Some(steps) => self.start(Job::Redo(steps)),
            None => self.say(t(Key::NothingToRedo).into()),
        }
    }

    fn new_folder(&mut self) {
        if self.is_only_to_read() {
            return;
        }
        if let Some(folder) = self.tab().target() {
            let path = ops::free_name(folder, t(Key::NewFolder));
            self.start(Job::NewFolder { path });
        }
    }

    fn copy_paths(&mut self, paths: &[PathBuf]) {
        let lines: Vec<_> = paths.iter().map(|path| path.to_string_lossy()).collect();
        if !lines.is_empty() && clipboard::set_text(self.window, &lines.join("\r\n")).is_ok() {
            self.say(t(Key::PathCopied).into());
        }
    }

    fn rename(&mut self) {
        if self.is_only_to_read() {
            return;
        }
        let tab = self.tab();
        let view = &tab.view;
        // After Ctrl+A, the focus can be nowhere.
        let focus = view.focus.filter(|&focus| view.is_selected(focus));
        let first = || (0..view.len()).find(|&position| view.is_selected(position));
        let focus = focus.or_else(first).or(view.focus);
        let Some(focus) = focus.filter(|_| tab.has_files()) else {
            return;
        };
        let file = |index| {
            let entry = &tab.listing.entries[index];
            let ending = &tab.listing.name(entry)[tab.listing.stem(entry)..];
            Numbered {
                path: tab.listing.path(index),
                ending: OsString::from_wide(ending),
            }
        };
        let several = view.count() > 1;
        let all: Arc<[Numbered]> = if several {
            view.selection().map(file).collect()
        } else {
            Arc::default()
        };
        let index = view.entry(focus);
        let entry = &tab.listing.entries[index];
        let name = String::from_utf16_lossy(tab.listing.name(entry));
        let (path, stem) = (tab.listing.path(index), tab.listing.stem(entry) as i32);
        self.reveal(focus);
        if several {
            self.tab_mut().view.look_at(focus);
        } else {
            self.tab_mut().view.select(focus, view::How::Alone);
        }
        let count = all.len();
        self.begin_edit(Kind::Rename(path, all), &name, (0, stem));
        if several {
            self.say(tf(Key::NumberAll, &[&crate::format::count(count)]));
        }
    }

    /// Takes over what was typed into the field.
    fn finish_edit(&mut self) {
        let Some((kind, text)) = self.end_edit() else {
            return;
        };
        if let Kind::Rename(path, all) = kind {
            // Windows cuts these off as well.
            let name = text.trim().trim_end_matches('.').to_owned();
            if name.is_empty() || path.file_name().is_some_and(|old| old == name.as_str()) {
                return;
            }
            if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
                return self.say(t(Key::BadName).into());
            }
            if all.is_empty() {
                return self.start(Job::Rename { path, name });
            }
            let ending = all.iter().find(|file| file.path == path);
            let ending = ending.map(|file| file.ending.to_string_lossy());
            let name = Name::new(&name, &ending.unwrap_or_default());
            self.start(Job::Number(all, name));
        }
    }

    /// Goes to what was typed as a path, or runs it, as in the Windows Explorer.
    fn enter_path(&mut self, text: &str) {
        let text = text.trim().trim_matches('"');
        if text.is_empty() {
            return;
        }
        let here = self.tab().address().map(PathBuf::from).unwrap_or_default();
        let path = crate::clean(&here, &crate::expand(text));
        if Place::of(&path) != Place::Folder || shell::is_folder(&path) {
            self.go(path);
        } else if path.exists() {
            self.reveal_file(path);
        } else {
            self.later.push(Later::Run(text.into(), here));
        }
    }

    /// Shows the folder a file is in, with the file selected.
    fn reveal_file(&mut self, path: PathBuf) {
        let Some(folder) = path.parent() else {
            return;
        };
        self.tab_mut().go(folder.to_path_buf());
        self.tab_mut().wanted = vec![path];
        self.arrived();
    }

    fn say(&mut self, text: String) {
        self.notice = Some(text);
        self.redraw(self.layout.status);
    }

    /// Scrolls so that a line can be seen.
    fn reveal(&mut self, position: usize) {
        let (row, height) = (self.row(), self.layout.list.h());
        self.tab_mut().view.reveal(position, row, height);
    }

    // ---------- Events ----------

    fn on_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.on_event(event);
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Listed { turn, result } => self.listed(turn, result),
            Event::Found {
                turn,
                batch,
                done,
                replace,
            } => {
                let Some(tab) = self.tabs.iter_mut().find(|tab| tab.turn == turn) else {
                    return;
                };
                tab.found(batch, done, replace, self.settings.hidden);
                self.redraw_list();
            }
            Event::Sizes { turn, sizes, done } => {
                let Some(tab) = self.tabs.iter_mut().find(|tab| tab.turn == turn) else {
                    return;
                };
                tab.measured(sizes, done, self.settings.hidden);
                if done {
                    // Something may have changed in the meantime.
                    tab.measure(&self.post);
                }
                self.redraw_list();
            }
            Event::Icon(icon) => {
                self.icons.insert(icon);
                self.redraw(self.layout.list);
            }
            Event::Drives(drives) => {
                if drives != self.drives {
                    self.drives = drives;
                    self.show_drives();
                    self.redraw(self.layout.side);
                    self.redraw(self.layout.status);
                }
            }
            Event::Finished(outcome) => self.finished(outcome),
            Event::Opened(error) => {
                if let Some(error) = error {
                    self.say(tf(Key::Failed, &[&error]));
                }
                self.job_done();
            }
            Event::Go(path) => self.go(path),
            Event::Mark(paths) => {
                // Unless the user went somewhere else in the meantime.
                if paths[0].parent() == Some(&self.tab().path) {
                    self.refresh_and_select(paths);
                }
            }
            Event::Update(news) => self.updated(news),
        }
    }

    // ---------- A newer version ----------

    fn look_for_update(&mut self) {
        if !std::mem::replace(&mut self.updating, true) {
            self.say(t(Key::LookingForUpdate).into());
            let post = self.post.clone();
            thread::spawn(move || post.send(Event::Update(update::Source::default().look())));
        }
    }

    fn update(&mut self, release: Release) {
        self.updating = true;
        self.say(tf(Key::Updating, &[&update::text(release.version)]));
        // Closing the window must not end this in the middle.
        self.jobs += 1;
        let post = self.post.clone();
        thread::spawn(move || {
            let news = update::Source::default().install(&release);
            post.send(Event::Update(news));
            post.send(Event::Opened(None));
        });
    }

    fn updated(&mut self, news: News) {
        self.updating = false;
        match news {
            News::Latest => self.say(tf(Key::UpToDate, &[env!("CARGO_PKG_VERSION")])),
            News::Newer(release) => self.later.push(Later::Update(release)),
            News::Installed if self.closing => {}
            News::Installed => {
                self.remember();
                let arguments = as_before(&self.open_tabs(), self.is_main);
                self.later.push(Later::Restart(arguments));
            }
            News::Failed(error) => self.say(tf(Key::Failed, &[&error])),
        }
    }

    fn listed(&mut self, turn: u64, result: std::io::Result<Listing>) {
        let hidden = self.settings.hidden;
        let Some(index) = self.tabs.iter().position(|tab| tab.turn == turn) else {
            return;
        };
        let tab = &mut self.tabs[index];
        // The list may have become one of search results in the meantime.
        if tab.search.is_some() {
            return;
        }
        let new = std::mem::take(&mut tab.loading);
        match result {
            Ok(mut listing) => {
                if tab.shows_bin() {
                    listing = self.going.without(listing);
                }
                let expecting = self.expecting.filter(|since| since.elapsed().as_secs() < 5);
                if !new && expecting.is_some() {
                    let known: HashSet<&[u16]> = tab
                        .listing
                        .entries
                        .iter()
                        .map(|entry| tab.listing.name(entry))
                        .collect();
                    let is_new = |i: &usize| !known.contains(listing.name(&listing.entries[*i]));
                    let fresh: Vec<usize> = (0..listing.entries.len()).filter(is_new).collect();
                    if let [only] = fresh[..] {
                        let path = listing.path(only);
                        tab.wanted = vec![path.clone()];
                        self.unnamed = Some(path);
                        self.expecting = None;
                    }
                }
                let wanted = !tab.wanted.is_empty();
                let measures = self.settings.sizes && tab.target().is_some();
                if measures {
                    listing.remember_sizes(&tab.listing);
                }
                tab.error = None;
                tab.fill(listing, hidden);
                tab.choose_previews(self.settings.previews);
                if measures {
                    tab.measure(&self.post);
                }
                if index == self.active {
                    if let Some(focus) = self.tab().view.focus.filter(|_| wanted) {
                        self.arrange();
                        self.reveal(focus);
                    }
                    if self.unnamed.is_some() && self.unnamed == self.focused_path() {
                        self.unnamed = None;
                        self.later.push(Later::Rename);
                    }
                }
            }
            Err(error) => {
                tab.fill(Listing::default(), hidden);
                tab.error = Some(crate::explain(&error));
            }
        }
        // The file that was being renamed may be gone.
        if self
            .edit
            .as_ref()
            .is_some_and(|edit| matches!(edit.kind, Kind::Rename(..)))
            && self.renaming().is_none()
        {
            self.edit = None;
        }
        if index == self.active {
            self.hot = None;
            self.redraw_all();
        }
    }

    fn finished(&mut self, outcome: ops::Outcome) {
        self.follow(&outcome.steps);
        if !outcome.steps.is_empty() {
            match outcome.history {
                History::New => {
                    self.redo.clear();
                    self.undo.push(outcome.steps);
                }
                History::Undone => self.redo.push(outcome.steps),
                History::Redone => self.undo.push(outcome.steps),
            }
        }
        if let Some(file) = &outcome.archive
            && let [folder] = &outcome.new[..]
            && self.tab().shows_archive()
            && self.tab().path.starts_with(file)
        {
            // Whoever unpacks what they look at wants to go on with the files.
            self.go(folder.clone());
        }
        if let Some(error) = &outcome.error {
            self.say(tf(Key::Failed, &[error]));
        }
        if let Some(places) = outcome.purged {
            self.going.jobs -= 1;
            if self.going.jobs == 0 {
                // A list from a moment ago may still arrive. What could not be deleted is shown.
                self.going = Going {
                    places,
                    ..Default::default()
                };
            }
        }
        self.cut.0.clear();
        let here = |path: &PathBuf| path.parent() == Some(&self.tab().path);
        let new: Vec<PathBuf> = outcome.new.into_iter().filter(here).collect();
        self.unnamed = new.first().filter(|_| outcome.rename).cloned();
        self.refresh_and_select(new);
        self.job_done();
    }

    // ---------- The sidebar ----------

    /// Whether a folder can be put into the sidebar, or taken out of it again.
    fn pinning(&self, path: &Path) -> Option<Key> {
        let is_there = self.known.iter().any(|known| known.path == path)
            || self.drives.iter().any(|drive| drive.root == path);
        if self.settings.pins.iter().any(|pin| pin == path) {
            Some(Key::Unpin)
        } else {
            let place = Place::of(path);
            (!is_there && matches!(place, Place::Folder | Place::Server)).then_some(Key::Pin)
        }
    }

    fn pin(&mut self, path: PathBuf, on: bool) {
        self.settings.change(|settings| {
            settings.pins.retain(|pin| *pin != path);
            if on {
                settings.pins.push(path.clone());
            }
        });
        self.redraw_all();
    }

    /// Folders in the sidebar that were moved or have another name are still the same folders.
    fn follow(&mut self, steps: &[Step]) {
        let moved = |pin: &PathBuf| {
            steps.iter().find_map(|step| match step {
                Step::Moved { from, to } if pin == from => Some(to.clone()),
                Step::Moved { from, to } => Some(to.join(pin.strip_prefix(from).ok()?)),
                _ => None,
            })
        };
        if self.settings.pins.iter().any(|pin| moved(pin).is_some()) {
            self.settings.change(|settings| {
                for pin in &mut settings.pins {
                    *pin = moved(pin).unwrap_or_else(|| std::mem::take(pin));
                }
            });
        }
    }

    fn job_done(&mut self) {
        self.jobs -= 1;
        self.forget_archive();
        if self.closing && self.jobs == 0 {
            self.later.push(Later::Close);
        }
    }

    // ---------- Dragging over the window ----------

    /// Where files would go that are dropped at this point.
    pub fn drag_over(&mut self, x: i32, y: i32) -> Option<drag::Place> {
        let hit = self.hit(x, y);
        let folder = |path: &Path| match Place::of(path) {
            Place::Folder => Some(drag::Place::Folder(path.to_path_buf())),
            Place::RecycleBin => Some(drag::Place::RecycleBin),
            Place::Computer | Place::Archive | Place::Network | Place::Server => None,
        };
        let tab = self.tab();
        let inside = |hit| {
            let results = tab.search.is_some();
            (hit, if results { None } else { folder(&tab.path) })
        };
        let (mark, place) = match hit {
            Some(Hit::Item(position)) => {
                let index = tab.view.entry(position);
                if tab.listing.entries[index].is_folder() && !tab.shows_bin() {
                    (hit, folder(&tab.listing.path(index)))
                } else {
                    inside(None)
                }
            }
            Some(Hit::Space | Hit::Scroll) => inside(None),
            Some(Hit::Known(i)) => (hit, folder(&self.known[i].path)),
            Some(Hit::Pin(i)) => (hit, folder(&self.settings.pins[i])),
            Some(Hit::Drive(i)) => (hit, folder(&self.drives[i].root)),
            Some(Hit::Crumb(i)) => (hit, folder(&self.layout.crumbs[i].path)),
            Some(Hit::Tab(i) | Hit::CloseTab(i)) => (Some(Hit::Tab(i)), folder(&self.tabs[i].path)),
            Some(Hit::RecycleBin) => (hit, Some(drag::Place::RecycleBin)),
            _ => (None, None),
        };
        self.mark_drop(mark.filter(|_| place.is_some()));
        place
    }

    pub fn drag_ended(&mut self) {
        self.mark_drop(None);
    }

    fn mark_drop(&mut self, hit: Option<Hit>) {
        if self.drop != hit {
            let old = std::mem::replace(&mut self.drop, hit);
            [old, hit]
                .into_iter()
                .flatten()
                .for_each(|hit| self.redraw(self.area(hit)));
        }
    }

    // ---------- The end ----------

    /// Writes down what the next window needs to know.
    fn open_tabs(&self) -> Tabs {
        Tabs {
            paths: self.tabs.iter().map(|tab| tab.path.clone()).collect(),
            active: self.active,
        }
    }

    fn remember(&mut self) {
        let (window, maximized) = frame::placement(self.window);
        let tabs = self.open_tabs();
        let is_main = self.is_main;
        self.settings.change(|settings| {
            (settings.window, settings.maximized) = (Some(window), maximized);
            if let Some(old) = settings.tabs.as_mut().filter(|_| is_main) {
                *old = tabs.clone();
            }
        });
    }

    /// Whether the window can go now.
    fn close(&mut self) -> bool {
        self.remember();
        // Ending the program would also end what is being copied.
        self.closing = self.jobs > 0;
        !self.closing
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let default = || unsafe { DefWindowProcW(window, message, wparam, lparam) };
    let low = |value: isize| value as i16 as i32;
    let point = (low(lparam.0), low(lparam.0 >> 16));
    match message {
        WM_NCCALCSIZE if wparam.0 != 0 => return frame::client_area(window, lparam),
        WM_NCHITTEST => return frame::hit_test(window, wparam, lparam),
        // Everything is drawn in WM_PAINT.
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint);
            let r = paint.rcPaint;
            with(|app| app.paint(dc, Rect::new(r.left, r.top, r.right, r.bottom)));
            let _ = EndPaint(window, &paint);
        },
        WM_SIZE => {
            let _ = unsafe { InvalidateRect(Some(window), None, false) };
        }
        WM_EVENT => act(App::on_events),

        WM_MOUSEMOVE => act(|app| app.mouse_moved(point.0, point.1, wparam)),
        WM_MOUSELEAVE | WM_NCMOUSELEAVE => act(|app| app.set_hot(None)),
        WM_LBUTTONDOWN => act(|app| app.mouse_down(point.0, point.1, wparam)),
        WM_LBUTTONDBLCLK => act(|app| app.double_click(point.0, point.1, wparam)),
        WM_LBUTTONUP => act(|app| app.mouse_up(point.0, point.1)),
        WM_MBUTTONDOWN => act(|app| app.middle_click(point.0, point.1)),
        WM_RBUTTONDOWN => act(|app| app.right_down(point.0, point.1, wparam)),
        WM_RBUTTONUP => act(|app| app.right_click(point.0, point.1)),
        WM_XBUTTONUP => {
            with(|app| app.step(wparam.0 >> 16 == 1));
            return LRESULT(1);
        }
        WM_MOUSEWHEEL => act(|app| app.wheel(low(wparam.0 as isize >> 16))),
        WM_CAPTURECHANGED => act(App::press_lost),
        WM_TIMER => act(App::keep_scrolling),
        // The button that enlarges the window belongs to Windows, which shows its layouts there.
        WM_NCMOUSEMOVE if wparam.0 == HTMAXBUTTON as usize => {
            input::track(window, true);
            with(|app| app.set_hot(Some(Hit::Maximise)));
        }
        WM_NCMOUSEMOVE => {
            with(|app| app.set_hot(None));
            return default();
        }
        WM_NCLBUTTONDOWN if wparam.0 == HTMAXBUTTON as usize => {}
        WM_NCLBUTTONUP if wparam.0 == HTMAXBUTTON as usize => frame::toggle_maximised(window),
        WM_NCLBUTTONDOWN => {
            with(App::finish_edit);
            return default();
        }

        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if with(|app| app.key(wparam.0 as u16)) != Some(true) {
                return default();
            }
        }
        WM_CHAR => act(|app| app.typed(wparam.0 as u16)),
        WM_CONTEXTMENU if lparam.0 == -1 => act(App::menu_by_key),
        WM_CTLCOLOREDIT => return edit::color(HDC(wparam.0 as _)),
        WM_COMMAND if lparam.0 != 0 => {
            act(|app| app.edit_message(HWND(lparam.0 as _), wparam.0 >> 16));
        }
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
            return shell::menu_message(message, wparam, lparam).unwrap_or_else(default);
        }

        WM_ACTIVATE => {
            with(|app| app.activated(wparam.0 & 0xFFFF != WA_INACTIVE as usize));
            return default();
        }
        WM_SETTINGCHANGE => act(|app| {
            let theme = Theme::of_windows();
            if app.theme != theme {
                app.theme = theme;
                app.edit = None;
                theme.apply(window);
                app.redraw_all();
            }
        }),
        WM_DPICHANGED => unsafe {
            with(|app| app.scale(wparam.0 as u32 & 0xFFFF));
            let r = &*(lparam.0 as *const RECT);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(window, None, r.left, r.top, w, h, flags);
        },
        WM_DEVICECHANGE => {
            const ARRIVED: usize = 0x8000;
            const REMOVED: usize = 0x8004;
            if matches!(wparam.0, ARRIVED | REMOVED) {
                with(App::refresh);
            }
            return LRESULT(1);
        }
        WM_GETMINMAXINFO => {
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            let dpi = unsafe { GetDpiForWindow(window) } as i32;
            info.ptMinTrackSize = POINT {
                x: 420 * dpi / 96,
                y: 260 * dpi / 96,
            };
        }
        WM_CLOSE => match with(App::close) {
            Some(false) => drop(unsafe { ShowWindow(window, SW_HIDE) }),
            _ => drop(unsafe { DestroyWindow(window) }),
        },
        WM_RENDERFORMAT => clipboard::unpack(),
        WM_RENDERALLFORMATS => clipboard::unpack_for_good(window),
        // The PC is about to be turned off, and nobody closes the window before that.
        WM_ENDSESSION if wparam.0 != 0 => act(App::remember),
        WM_DESTROY => unsafe {
            let _ = RevokeDragDrop(window);
            PostQuitMessage(0);
        },
        _ => return default(),
    }
    LRESULT(0)
}

const CLASS: PCWSTR = w!("Ariadne");

fn module() -> HINSTANCE {
    unsafe { GetModuleHandleW(None) }.unwrap_or_default().into()
}
