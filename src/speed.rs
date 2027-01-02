//! How long the work behind a folder takes, step by step. Not a test of anything, so it only runs
//! when asked for:
//!
//! ```text
//! cargo test --release speed -- --ignored --nocapture
//! ```
//!
//! `ARIADNE_FOLDER` names the folder to read. Without it, that is `System32`.

use crate::{
    days::Steps,
    event::{Event, Post},
    folder,
    listing::Listing,
    query::Query,
    recycle,
    search::Search,
    sort::{self, Column, Sort},
    wipe,
};
use std::{
    hint::black_box,
    path::{Path, PathBuf},
    sync::{atomic::Ordering::Relaxed, mpsc::channel},
    time::Instant,
};

const RUNS: usize = 31;

/// Prints the median of several runs, in milliseconds.
fn time<T>(what: &str, runs: usize, mut work: impl FnMut() -> T) {
    let mut times: Vec<f64> = (0..runs)
        .map(|_| {
            let start = Instant::now();
            let result = black_box(work());
            let took = start.elapsed().as_secs_f64() * 1000.0;
            drop(result);
            took
        })
        .collect();
    times.sort_unstable_by(f64::total_cmp);
    println!(
        "{what:34} {:8.2} ms   (fastest {:.2})",
        times[times.len() / 2],
        times[0]
    );
}

#[test]
#[ignore = "measures, and does not test"]
fn speed() {
    let folder = std::env::var_os("ARIADNE_FOLDER")
        .map_or_else(|| PathBuf::from(r"C:\Windows\System32"), PathBuf::from);
    let raw = Listing::read(&folder, false).unwrap();
    let mut listing = Listing::read(&folder, false).unwrap();
    sort::by_name(&mut listing);
    let all: Vec<u32> = (0..listing.entries.len() as u32).collect();
    println!("\n{} entries in {}", all.len(), folder.display());

    time("read", RUNS, || Listing::read(&folder, false).unwrap());
    let mut copies: Vec<Listing> = (0..RUNS).map(|_| raw.clone()).collect();
    time("sort by name, from scratch", RUNS, || {
        let mut listing = copies.pop().unwrap();
        sort::by_name(&mut listing);
        listing
    });
    time("compare with what was there", RUNS, || {
        folder::fingerprint(&listing)
    });
    for by in [Column::Name, Column::Modified, Column::Size, Column::Kind] {
        for descending in [false, true] {
            let arrow = if descending { "down" } else { "up" };
            time(&format!("show by {by:?}, {arrow}"), RUNS, || {
                let mut order = all.clone();
                sort::sort(&listing, &mut order, Sort { by, descending });
                order
            });
        }
    }
    let mut listing = Listing::read(&folder, true).unwrap();
    sort::by_name(&mut listing);
    time("show like the downloads, with headings", RUNS, || {
        let mut order = all.clone();
        sort::by_arrival(&listing, &mut order, true);
        let created = |&entry: &u32| listing.created(entry as usize);
        Steps::now().divide(&order, created)
    });
    for text in ["m", "many 77 rs", "77", "*.rs", "nothing"] {
        let query = Query::new(text);
        time(&format!("filter by {text}"), RUNS, || {
            query.filter(&listing)
        });
    }
}

/// Everything a search finds, and how many folders it went through.
fn find(folder: &Path, text: &str) -> (Listing, u64) {
    let (post, events) = channel();
    let search = Search::start(vec![folder.to_path_buf()], text, 0, Post(post));
    let mut all = Listing::default();
    for event in events {
        if let Event::Found { batch, replace, .. } = event {
            if replace {
                all = Listing::default();
            }
            all.append(batch);
        }
    }
    (all, search.folders.load(Relaxed))
}

/// `ARIADNE_PROFILE` has to name a folder for the index.
#[test]
#[ignore = "measures, and does not test"]
fn speed_of_search() {
    assert!(std::env::var_os("ARIADNE_PROFILE").is_some());
    let folder = std::env::var_os("ARIADNE_FOLDER")
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    println!("\nin everything below {}", folder.display());
    time("the first search", 1, || find(&folder, "notepad"));
    for text in [
        "notepad",
        "*.dll",
        "dll",
        "ä",
        ">100mb",
        "date:week",
        "*.log date:week",
    ] {
        time(&format!("{text}, again"), 9, || find(&folder, text));
        let (all, folders) = find(&folder, text);
        println!("  {} found in {folders} folders", all.entries.len());
    }
}

/// `ARIADNE_TEXT` is what to look for in all files, `ARIADNE_PROFILE` as above.
#[test]
#[ignore = "measures, and does not test"]
fn speed_of_looking_into_files() {
    let folder = std::env::var_os("ARIADNE_FOLDER")
        .map_or_else(|| PathBuf::from(r"C:\Windows\INF"), PathBuf::from);
    let text = std::env::var("ARIADNE_TEXT").unwrap_or_else(|_| "keyboard".into());
    println!("\nfiles below {} with “{text}” in them", folder.display());
    let query = format!("content:\"{text}\"");
    time("all of them", 5, || find(&folder, &query));
    println!("  {} found", find(&folder, &query).0.entries.len());
}

/// How large each folder in `ARIADNE_FOLDER` is, with everything in it.
#[test]
#[ignore = "measures, and does not test"]
fn speed_of_folder_sizes() {
    let folder = std::env::var_os("ARIADNE_FOLDER")
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let entries = std::fs::read_dir(&folder).unwrap().flatten();
    let folders = entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    let names: Vec<_> = folders.map(|entry| entry.file_name()).collect();
    let measure = || {
        let (sender, events) = channel();
        let _search = Search::measure(folder.clone(), names.clone(), 1, Post(sender));
        events.iter().find_map(|event| match event {
            Event::Sizes { sizes, done, .. } => done.then(|| sizes.iter().sum::<u64>()),
            _ => None,
        })
    };
    println!("\n{} folders in {}", names.len(), folder.display());
    time("the first time", 1, measure);
    time("again", 9, measure);
    println!("  {} bytes", measure().unwrap_or_default());
}

/// A recycle bin with a lot in it, made for this and not the real one.
#[test]
#[ignore = "measures, and does not test"]
fn speed_of_the_recycle_bin() {
    const FILES: u64 = 10_000;
    let folder = std::env::temp_dir().join("ariadne-speed-bin");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    for i in 0..FILES {
        let from = format!(r"C:\some folder\{}\file {i}.txt", i % 100);
        recycle::tests::put(&folder, &format!("{i:06}.txt"), &from, i, i as i64, 2);
    }
    let bin = || recycle::Bin::of([folder.clone()].into_iter());
    println!("\n{FILES} files in the recycle bin");
    time("read for the first time", 10, || bin().read().unwrap());
    let mut bin = bin();
    assert_eq!(bin.read().unwrap().entries.len() as u64, FILES);
    time("read again after a change", RUNS, || bin.read().unwrap());
    std::fs::remove_dir_all(folder).unwrap();
}

/// The same, for deleting everything in it for good. `ARIADNE_FOLDER` names a folder to do that
/// in, because Windows is slower in some than in others.
#[test]
#[ignore = "measures, and does not test"]
fn speed_of_emptying_the_recycle_bin() {
    let base = std::env::var_os("ARIADNE_FOLDER").map_or_else(std::env::temp_dir, PathBuf::from);
    let folder = base.join("ariadne-speed-empty");
    let fill = |files: u64| {
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        for i in 0..files {
            let from = format!(r"C:\some folder\{i}.txt");
            recycle::tests::put(&folder, &format!("{i:06}.txt"), &from, i, i as i64, 2);
        }
        // New files are still being looked at by the virus scanner.
        std::thread::sleep(std::time::Duration::from_secs(2));
    };
    println!();
    for files in [10, 100, 1000, 10_000] {
        let mut times: Vec<f64> = (0..3)
            .map(|_| {
                fill(files);
                let started = Instant::now();
                let places = recycle::Bin::of([folder.clone()].into_iter()).places();
                assert_eq!(wipe::wipe(places).len() as u64, files);
                started.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!(
            "  {files:6} deleted files are gone after {:8.1} ms",
            times[1]
        );
    }
    std::fs::remove_dir_all(folder).unwrap();
}
