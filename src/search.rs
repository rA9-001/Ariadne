//! Looks for names in everything below a folder.
//!
//! Where there is an index, only what changed since the last search is read. A folder that is not
//! in it is read completely, and is in it from then on.

use crate::{
    archive::{self, Archive},
    event::{Event, Post},
    index::{self, Index, Top, Volume, Writer},
    listing::{Listing, Raw},
    query::Query,
    settings, sort,
    walk::{Nobody, Visit, Walk},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

/// A search that runs in the background until it is dropped.
pub struct Search {
    stop: Arc<AtomicBool>,
    /// Folders looked at so far.
    pub folders: Arc<AtomicU64>,
    pub running: bool,
}

/// How often results are handed over. More often would only sort the list again.
const EVERY: Duration = Duration::from_millis(80);

/// With this many changed folders to read, the index is written on the way and not afterwards.
const MANY: usize = 5000;
/// From here on, it is worth writing it again at all.
const SOME: usize = 500;
/// The same, for how much of the journal has gone by since, in percent.
const OLD: i64 = 25;

impl Search {
    /// Looks below each of these folders, one after the other.
    pub fn start(roots: Vec<PathBuf>, text: &str, turn: u64, post: Post) -> Self {
        let search = Self {
            stop: Arc::default(),
            folders: Arc::default(),
            running: true,
        };
        let task = Task {
            root: PathBuf::new(),
            first: true,
            last: false,
            query: Query::new(text),
            place: settings::cache().filter(|_| !index::sees_mixtures()),
            turn,
            post,
            stop: search.stop.clone(),
            folders: search.folders.clone(),
        };
        thread::spawn(move || task.run_all(roots));
        search
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

struct Task {
    root: PathBuf,
    /// Nothing was found yet in another folder.
    first: bool,
    /// There is no other folder after this one.
    last: bool,
    query: Query,
    /// Where the index is.
    place: Option<PathBuf>,
    turn: u64,
    post: Post,
    stop: Arc<AtomicBool>,
    folders: Arc<AtomicU64>,
}

impl Task {
    fn run_all(mut self, roots: Vec<PathBuf>) {
        let count = roots.len();
        for (i, root) in roots.into_iter().enumerate() {
            if self.stop.load(Relaxed) {
                return;
            }
            (self.root, self.first, self.last) = (root, i == 0, i + 1 == count);
            self.run();
        }
    }

    fn run(&self) {
        if let Some((file, inner)) = archive::split(&self.root) {
            let archive = Archive::of(&file).ok();
            let found = archive.map(|archive| archive.search(&inner, &self.query));
            return self.post.send(Event::Found {
                turn: self.turn,
                batch: found.unwrap_or_default(),
                done: true,
                replace: false,
            });
        }
        // What an old index says is on display, and is being checked.
        let mut early = false;
        loop {
            let place = self.place.as_deref();
            let Some((place, volume)) = place.zip(Volume::of(&self.root)) else {
                let walk = self.walk(None, None, None);
                let results = Results::new(self, early);
                walk.below(&self.root, 0, 0, || results.finder(None));
                results.send(true);
                return;
            };
            let volume = &volume;
            let mut index = Index::open(place, volume);
            let mut at = index.as_ref().and_then(|index| index.find(volume.id));

            if let (Some(known), Some(folder)) = (&index, at) {
                let walk = self.walk(Some(volume), Some(known), None);
                let changes = |most| known.changes(folder, most);
                if known.current && changes(MANY) < MANY {
                    let results = Results::new(self, early);
                    walk.below(&self.root, volume.id, 0, || results.finder(Some(volume)));
                    results.send(true);
                    if (changes(SOME) == SOME || known.age(volume) > OLD)
                        && let Claim::Mine(lock) = Lock::claim(&self.stop)
                        && let Some(mut writer) = Writer::new(place, volume)
                    {
                        lock.end();
                        walk.renew(&mut writer, Some((folder, &self.root)), || Nobody);
                        writer.finish(volume, index);
                    }
                    return;
                }
                // Replacing it would also take away what was found before.
                if !known.current && !early && self.first {
                    let results = Results::new(self, false);
                    walk.below(&self.root, volume.id, 0, || results.finder(None));
                    early = results.send(false) > 0;
                }
            }

            let lock = match Lock::claim(&self.stop) {
                Claim::Mine(lock) => Some(lock),
                Claim::Taken => None,
                // There may be an index now.
                Claim::Waited => continue,
            };
            if index.as_ref().is_some_and(|index| !index.current) {
                (index, at) = (None, None);
            }
            let mut writer = lock.as_ref().and_then(|_| Writer::new(place, volume));
            let results = Results::new(self, early);
            let new = || results.finder(Some(volume));
            if let (Some(folder), Some(writer)) = (at, &mut writer) {
                let walk = self.walk(Some(volume), index.as_ref(), None);
                walk.renew(writer, Some((folder, &self.root)), new);
                results.send(true);
            } else {
                let number = writer.as_mut().map_or(0, Writer::top);
                let walk = self.walk(Some(volume), index.as_ref(), writer.as_ref());
                walk.below(&self.root, volume.id, number, new);
                results.send(true);
                if let Some(writer) = &mut writer {
                    let walk = self.walk(Some(volume), index.as_ref(), None);
                    walk.renew(writer, None, || Nobody);
                }
            }
            if let (Some(writer), Some(lock)) = (writer, lock) {
                lock.end();
                writer.finish(volume, index);
            }
            return;
        }
    }

    fn walk<'a>(
        &'a self,
        volume: Option<&'a Volume>,
        index: Option<&'a Index>,
        writer: Option<&'a Writer>,
    ) -> Walk<'a> {
        Walk {
            volume,
            index,
            writer,
            stop: &self.stop,
            folders: &self.folders,
        }
    }
}

/// What the threads of one walk have found.
struct Results<'a> {
    task: &'a Task,
    /// Everything comes at once, and takes the place of what is on display.
    check: bool,
    found: Mutex<(Listing, Instant)>,
}

impl<'a> Results<'a> {
    fn new(task: &'a Task, check: bool) -> Self {
        Self {
            task,
            check,
            found: Mutex::new((Listing::default(), Instant::now())),
        }
    }

    fn finder(&'a self, volume: Option<&'a Volume>) -> Finder<'a> {
        Finder {
            results: self,
            volume,
            own: Listing::default(),
            last: Instant::now(),
            name: Vec::new(),
            around: None,
        }
    }

    fn post(&self, mut batch: Listing, done: bool) {
        sort::by_name(&mut batch);
        self.task.post.send(Event::Found {
            turn: self.task.turn,
            batch,
            done: done && self.task.last,
            replace: done && self.check,
        });
    }

    /// Hands over what is left. Returns how many that were.
    fn send(self, done: bool) -> usize {
        let batch = std::mem::take(&mut self.found.lock().unwrap().0);
        let count = batch.entries.len();
        if done || count > 0 {
            self.post(batch, done);
        }
        count
    }
}

/// Compares names, for one thread.
struct Finder<'a> {
    results: &'a Results<'a>,
    volume: Option<&'a Volume>,
    own: Listing,
    last: Instant,
    name: Vec<u16>,
    /// The folder around the last one with something in it. The next one is often there as well.
    around: Option<(u32, PathBuf)>,
}

impl Finder<'_> {
    fn path(&mut self, index: &Index, at: u32, top: &Top) -> PathBuf {
        if at == top.at {
            return top.path.clone();
        }
        let parent = index.folder(at).parent;
        if self
            .around
            .as_ref()
            .is_none_or(|(around, _)| *around != parent)
        {
            self.around = Some((parent, index.path(parent, top)));
        }
        let around = self.around.as_ref().map(|(_, path)| path);
        around.map_or_else(PathBuf::new, |path| path.join(index.own_name(at)))
    }

    fn pass_on(&mut self) {
        self.last = Instant::now();
        if self.own.entries.is_empty() {
            return;
        }
        let mut found = self.results.found.lock().unwrap();
        found.0.append(std::mem::take(&mut self.own));
        if !self.results.check && found.1.elapsed() > EVERY {
            found.1 = Instant::now();
            let batch = std::mem::take(&mut found.0);
            drop(found);
            self.results.post(batch, false);
        }
    }
}

impl Visit for Finder<'_> {
    fn read(&mut self, folder: &Path, raw: &Raw) {
        if self.results.task.query.matches(raw.name) {
            self.own.enter(folder);
            self.own.push(raw);
        }
    }

    fn known(&mut self, index: &Index, at: u32, top: &Top) {
        let query = &self.results.task.query;
        let folder = index.folder(at);
        let (items, names) = (index.items(&folder), index.names(&folder));
        let mut entered = false;
        let mut next = 0;
        while let Some(item) = items.get(next) {
            // All names of a folder are one text. Most are passed over without looking at them one
            // by one.
            let start = item.name as usize;
            match query.skip(names.get(start..).unwrap_or_default()) {
                Some(place) => next = index::owner(items, start + place).max(next),
                None => return,
            }
            let item = &items[next];
            index.name(&folder, item, &mut self.name);
            if query.matches(&self.name) {
                let mut modified = item.modified;
                if next < folder.children as usize {
                    let child = folder.first + next as u32;
                    let known = index.folder(child);
                    let now = self.volume.filter(|_| index.is_changed(child));
                    modified = now
                        .and_then(|volume| volume.modified(known.id))
                        .unwrap_or(known.modified);
                }
                if !entered {
                    let path = self.path(index, at, top);
                    self.own.enter(&path);
                    entered = true;
                }
                let raw = Raw::new(&self.name, item.attributes, item.size, modified);
                self.own.push(&raw);
            }
            next += 1;
        }
    }

    fn pause(&mut self) {
        if self.last.elapsed() > EVERY / 4 {
            self.pass_on();
        }
    }
}

impl Drop for Finder<'_> {
    fn drop(&mut self) {
        self.pass_on();
    }
}

/// Who writes the index. In one window, there is only one search at a time that does.
static WRITER: Mutex<Option<[Arc<AtomicBool>; 2]>> = Mutex::new(None);
static FREE: Condvar = Condvar::new();

struct Lock(Arc<AtomicBool>);

enum Claim {
    Mine(Lock),
    /// Another search is still busy with it.
    Taken,
    /// Another one was about to finish it, and has done so.
    Waited,
}

impl Lock {
    fn claim(stop: &Arc<AtomicBool>) -> Claim {
        let mut waited = false;
        let mut writer = WRITER.lock().unwrap();
        while let Some(ends) = &*writer {
            if !ends.iter().any(|end| end.load(Relaxed)) {
                return Claim::Taken;
            }
            waited = true;
            writer = FREE.wait(writer).unwrap();
        }
        if waited {
            return Claim::Waited;
        }
        let end = Arc::new(AtomicBool::new(false));
        *writer = Some([stop.clone(), end.clone()]);
        Claim::Mine(Self(end))
    }

    /// All results are there. It is worth waiting for the rest.
    fn end(&self) {
        self.0.store(true, Relaxed);
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        *WRITER.lock().unwrap() = None;
        FREE.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::BTreeMap,
        fs,
        os::windows::fs::MetadataExt,
        sync::{
            PoisonError,
            mpsc::{Receiver, channel},
        },
    };

    /// What there is to know about each file: attributes, size, and when it was changed.
    type Files = BTreeMap<PathBuf, (u32, u64, u64)>;

    fn task(root: &Path, place: &Path, text: &str) -> (Task, Receiver<Event>) {
        let (post, events) = channel();
        let task = Task {
            root: root.to_path_buf(),
            first: true,
            last: true,
            query: Query::new(text),
            place: Some(place.to_path_buf()),
            turn: 1,
            post: Post(post),
            stop: Arc::default(),
            folders: Arc::default(),
        };
        (task, events)
    }

    /// What is on display in the end, and how often it was replaced.
    fn result(events: &Receiver<Event>) -> (Files, usize) {
        let (mut files, mut replaced) = (Files::new(), 0);
        for event in events.try_iter() {
            let Event::Found { batch, replace, .. } = event else {
                panic!("something else");
            };
            if replace {
                files.clear();
                replaced += 1;
            }
            for (i, entry) in batch.entries.iter().enumerate() {
                let modified = if entry.is_folder() { 0 } else { entry.modified };
                let about = (entry.attributes, entry.size, modified as u64);
                let twice = files.insert(batch.path(i), about);
                assert_eq!(twice, None, "{:?} twice", batch.path(i));
            }
        }
        (files, replaced)
    }

    fn search(root: &Path, place: &Path, text: &str) -> Files {
        let (task, events) = task(root, place, text);
        task.run();
        result(&events).0
    }

    /// Files with several names. What a folder says about their size can be out of date, because
    /// Windows only corrects it for the name that was used.
    fn is_linked(file: &Path) -> bool {
        use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};
        let file = fs::File::open(file).unwrap();
        let mut about = BY_HANDLE_FILE_INFORMATION::default();
        let handle = HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&file));
        unsafe { GetFileInformationByHandle(handle, &mut about) }.unwrap();
        about.nNumberOfLinks > 1
    }

    fn compare(mut found: Files, mut real: Files, what: &str) {
        assert!(found.keys().eq(real.keys()), "{what}: other names");
        for (file, about) in &mut real {
            if about.0 & 16 == 0 && is_linked(file) {
                found.insert(file.clone(), *about);
            }
        }
        assert_eq!(found, real, "{what}");
    }

    /// The same without any of the code above.
    fn truth(folder: &Path, files: &mut Files) {
        for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
            let about = entry.metadata().unwrap();
            let (size, modified) = if about.is_dir() {
                (0, 0)
            } else {
                (about.file_size(), about.last_write_time())
            };
            files.insert(entry.path(), (about.file_attributes(), size, modified));
            if about.is_dir() {
                truth(&entry.path(), files);
            }
        }
    }

    fn everything(folder: &Path) -> Files {
        let mut files = Files::new();
        truth(folder, &mut files);
        files
    }

    fn folders(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = crate::listing::long(std::env::temp_dir()).join(format!("ariadne-{name}"));
        let _ = fs::remove_dir_all(&base);
        let (root, place) = (base.join("root"), base.join("index"));
        fs::create_dir_all(&root).unwrap();
        (base, root, place)
    }

    /// The tests share one lock, just as the searches of a window do.
    static ALONE: Mutex<()> = Mutex::new(());

    fn index(root: &Path, place: &Path) -> Option<Index> {
        Index::open(place, &Volume::of(root)?)
    }

    #[test]
    fn whatever_happens_to_files_the_next_search_knows() {
        let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let (base, root, place) = folders("search");
        let mut state = 7u64;
        let mut random = |below: usize| {
            state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
            (state >> 33) as usize % below
        };
        let mut count = 0;
        for round in 0..60 {
            let known = everything(&root);
            let (inside, files): (Vec<_>, Vec<_>) = known.keys().partition(|path| path.is_dir());
            let mut all = vec![&root];
            all.extend(inside);
            for _ in 0..random(12) {
                count += 1;
                let folder = all[random(all.len())];
                let new = folder.join(
                    ["Ä", "b", "日本", "x.tar", "Read Me"][random(5)].to_owned()
                        + &count.to_string(),
                );
                let file = (!files.is_empty()).then(|| files[random(files.len())]);
                let other = all[random(all.len())];
                // Some of this fails, for example moving a folder into itself. That is fine.
                let _ = match (random(10), file) {
                    (0..3, _) => fs::create_dir(new),
                    (3, Some(file)) => fs::remove_file(file),
                    (4, Some(file)) => fs::rename(file, new),
                    (5, Some(file)) => fs::write(file, vec![0; count]),
                    (6, Some(file)) => fs::hard_link(file, new),
                    (7, _) if other != &root => fs::rename(other, new),
                    (8, _) if other != &root && random(4) == 0 => fs::remove_dir_all(other),
                    (9, Some(file)) => file.metadata().and_then(|about| {
                        let mut rights = about.permissions();
                        rights.set_readonly(!rights.readonly());
                        fs::set_permissions(file, rights)
                    }),
                    _ => fs::write(new, "x"),
                };
            }
            let now = everything(&root);
            compare(search(&root, &place, "*"), now.clone(), &round.to_string());
            // From a folder within, and by a part of the name.
            let folder = now.keys().filter(|path| path.is_dir()).nth(random(9));
            if let Some(folder) = folder {
                compare(search(folder, &place, "*"), everything(folder), "within");
            }
            let name = |path: &Path| path.file_name().unwrap().to_string_lossy().to_lowercase();
            let mut some = now;
            some.retain(|path, _| name(path).contains("read") && name(path).contains('1'));
            compare(search(&root, &place, "1 READ"), some, "by name");
        }
        assert!(index(&root, &place).is_some_and(|index| index.current));
        for file in everything(&root).keys().filter(|path| path.is_file()) {
            let mut rights = file.metadata().unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            rights.set_readonly(false);
            fs::set_permissions(file, rights).unwrap();
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_search_that_was_stopped_is_continued_by_the_next_one() {
        let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let (base, root, place) = folders("stopped");
        for i in 0..300 {
            let folder = root.join(format!("{}", i % 7)).join(format!("{i}"));
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("file"), "x").unwrap();
        }
        // Stopped before it began, and then somewhere on the way.
        for pause in [0, 1, 2, 4] {
            let (task, _events) = task(&root, &place, "file");
            let stop = task.stop.clone();
            thread::scope(|scope| {
                scope.spawn(move || {
                    thread::sleep(Duration::from_millis(pause));
                    stop.store(true, Relaxed);
                });
                task.run();
            });
        }
        let index = index(&root, &place).unwrap();
        assert!(index.current && index.find(Volume::of(&root).unwrap().id).is_some());
        drop(index);
        assert_eq!(search(&root, &place, "*"), everything(&root));
        assert_eq!(search(&root, &place, "file").len(), 300);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn folders_searched_one_after_the_other_end_up_in_one_index() {
        let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let (base, root, place) = folders("several");
        for name in ["a", "b\\c", "b\\d", "e"] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("file"), "x").unwrap();
        }
        // Next to each other, one within another, around all of them, and a new one within.
        let steps = [
            ("a", 1),
            ("e", 2),
            ("b\\c", 3),
            ("b", 3),
            ("", 1),
            ("b\\d", 1),
            ("b\\new", 2),
        ];
        for (name, tops) in steps {
            let folder = root.join(name);
            fs::create_dir_all(&folder).unwrap();
            assert_eq!(search(&folder, &place, "*"), everything(&folder), "{name}");
            let index = index(&root, &place).unwrap();
            assert!(index.find(Volume::of(&folder).unwrap().id).is_some());
            assert_eq!(index.tops().len(), tops, "{name}");
        }
        // Once the folder around it was read again, the new one is a part of that.
        let volume = Volume::of(&root).unwrap();
        for _ in 0..2 {
            let old = index(&root, &place).unwrap();
            let (task, _events) = task(&root, &place, "");
            let mut writer = Writer::new(&place, &volume).unwrap();
            let walk = task.walk(Some(&volume), Some(&old), None);
            let at = old.find(volume.id).unwrap();
            walk.renew(&mut writer, Some((at, &root)), || Nobody);
            writer.finish(&volume, Some(old));
        }
        assert_eq!(index(&root, &place).unwrap().tops().len(), 1);
        assert_eq!(search(&root, &place, "*"), everything(&root));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn several_folders_are_searched_as_if_they_were_one() {
        let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let (base, root, place) = folders("together");
        let roots: Vec<_> = ["a", "b", "c"].map(|name| root.join(name)).into();
        for folder in &roots {
            fs::create_dir_all(folder.join("deep")).unwrap();
            fs::write(folder.join("deep").join("file"), "x").unwrap();
        }
        for round in 0..3 {
            let (task, events) = task(&root, &place, "file");
            task.run_all(roots.clone());
            let mut ends = Vec::new();
            let mut files = Vec::new();
            for event in events.try_iter() {
                if let Event::Found { batch, done, .. } = event {
                    files.extend((0..batch.entries.len()).map(|i| batch.path(i)));
                    ends.push(done);
                }
            }
            files.sort();
            let expected: Vec<_> = roots.iter().map(|root| root.join("deep\\file")).collect();
            assert_eq!(files, expected, "{round}");
            // Only the last one says that nothing more will come.
            let end = ends.iter().position(|&done| done);
            assert_eq!(end, Some(ends.len() - 1), "{round}");
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn an_index_that_is_too_old_is_shown_and_then_checked() {
        let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let (base, root, place) = folders("old");
        fs::write(root.join("one"), "x").unwrap();
        assert_eq!(search(&root, &place, "*").len(), 1);
        let file = fs::read_dir(&place)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut bytes = fs::read(&file).unwrap();
        // It belongs to another journal now.
        bytes[8] ^= 1;
        fs::write(&file, bytes).unwrap();
        fs::write(root.join("two"), "x").unwrap();
        let (task, events) = task(&root, &place, "*");
        task.run();
        let first = events.try_recv();
        let Ok(Event::Found { batch, done, .. }) = first else {
            panic!("nothing found")
        };
        assert_eq!((batch.entries.len(), done), (1, false));
        assert_eq!(result(&events), (everything(&root), 1));
        assert!(index(&root, &place).unwrap().current);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_damaged_index_does_no_harm() {
        let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let (base, root, place) = folders("damaged");
        for i in 0..40 {
            fs::create_dir_all(root.join(format!("{i}\\x"))).unwrap();
        }
        search(&root, &place, "*");
        let file = fs::read_dir(&place)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let whole = fs::read(&file).unwrap();
        for length in [0, 7, 60, whole.len() / 2, whole.len() - 1] {
            fs::write(&file, &whole[..length]).unwrap();
            assert_eq!(search(&root, &place, "*"), everything(&root));
        }
        // Wrong numbers may lead to wrong names, but not to a crash or an endless search.
        for i in (56..whole.len()).step_by(whole.len() / 150) {
            let mut bytes = whole.clone();
            bytes[i] ^= 0x55;
            fs::write(&file, &bytes).unwrap();
            let (task, _events) = task(&root, &place, "x");
            task.run();
        }
        // Every folder in turn says that what is in it begins with the folder around all of them.
        let (all, each) = (1 + 2 * 40, size_of::<index::Folder>());
        let table = whole.len() - all * each - (all + 1) * size_of::<u32>();
        for i in 0..all {
            let mut bytes = whole.clone();
            let first = table + i * each + std::mem::offset_of!(index::Folder, first);
            bytes[first..first + 4].fill(0);
            fs::write(&file, &bytes).unwrap();
            let (task, _events) = task(&root, &place, "x");
            task.run();
        }
        fs::remove_dir_all(base).unwrap();
    }

    /// `ARIADNE_FOLDER` names a folder to search with and without an index, and `ARIADNE_TEXT` what
    /// to look for, with commas in between.
    #[test]
    #[ignore = "takes long, and other programs may change something in between"]
    fn a_real_folder_is_the_same_with_and_without_an_index() {
        let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let root = std::env::var_os("ARIADNE_FOLDER")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let (base, _, place) = folders("real");
        search(&root, &place, "nothing is called like that");
        let texts = std::env::var("ARIADNE_TEXT").unwrap_or_else(|_| "*,dll,ä,*.t?t".into());
        for text in texts.split(',') {
            let known = search(&root, &place, text);
            let (mut live, events) = task(&root, &place, text);
            live.place = None;
            live.run();
            let live = result(&events).0;
            let only = |a: &Files, b: &Files| {
                let new = a.iter().filter(|(path, about)| b.get(*path) != Some(about));
                let new: Vec<_> = new.map(|(path, about)| (path.clone(), *about)).collect();
                (new.len(), new.into_iter().take(5).collect::<Vec<_>>())
            };
            println!("{text}: {} found", known.len());
            println!("  only with an index: {:?}", only(&known, &live));
            println!("  only without: {:?}", only(&live, &known));
        }
        fs::remove_dir_all(base).unwrap();
    }
}
