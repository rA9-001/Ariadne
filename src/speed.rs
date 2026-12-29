//! How long the work behind a folder takes, step by step. Not a test of anything, so it only runs
//! when asked for:
//!
//! ```text
//! cargo test --release speed -- --ignored --nocapture
//! ```
//!
//! `ARIADNE_FOLDER` names the folder to read. Without it, that is `System32`.

use crate::{
    folder,
    listing::Listing,
    search::Query,
    sort::{self, Column, Sort},
    walk::walk,
};
use std::{
    hint::black_box,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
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
    let raw = Listing::read(&folder).unwrap();
    let mut listing = Listing::read(&folder).unwrap();
    sort::by_name(&mut listing);
    let all: Vec<u32> = (0..listing.entries.len() as u32).collect();
    println!("\n{} entries in {}", all.len(), folder.display());

    time("read", RUNS, || Listing::read(&folder).unwrap());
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
    let query = Query::new("many 77 rs");
    time("filter by three words", RUNS, || {
        let matches =
            |&&entry: &&u32| query.matches(listing.name(&listing.entries[entry as usize]));
        all.iter().filter(matches).count()
    });

    let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let (folders, names) = (AtomicU64::new(0), AtomicU64::new(0));
    let query = Query::new("notepad");
    time("search everything in Windows", 5, || {
        folders.store(0, Relaxed);
        names.store(0, Relaxed);
        walk(&windows, &AtomicBool::new(false), &folders, &|_, raw| {
            names.fetch_add(1, Relaxed);
            black_box(query.matches(raw.name));
        });
    });
    println!("  {names:?} names in {folders:?} folders");
}
