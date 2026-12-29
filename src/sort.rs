//! The order of a listing.
//!
//! Windows can turn a name into a sort key: bytes whose plain comparison gives the order of the
//! user's language, with numbers by value, so that "file 9" comes before "file 10". Building the
//! keys once and comparing bytes is far cheaper than asking Windows for every pair of names.
//!
//! The entries of a listing are put into this order right after reading, in the background. From
//! then on their place in the listing says which name comes first, and the keys are gone.

use crate::listing::{Entry, Listing};
use std::{cmp::Ordering, collections::HashMap, thread};
use windows::{
    Win32::{Foundation::LPARAM, Globalization::*},
    core::PCWSTR,
};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Column {
    #[default]
    Name,
    Modified,
    /// The type, or the folder in search results.
    Kind,
    Size,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Sort {
    pub by: Column,
    pub descending: bool,
}

struct Key {
    /// The first bytes of the key, which decide most comparisons without touching the rest.
    head: u64,
    start: u32,
    length: u32,
    entry: u32,
}

/// The sort keys of names, with all their bytes in one place.
#[derive(Default)]
struct Keys {
    bytes: Vec<u8>,
    keys: Vec<Key>,
}

/// From here on, a second thread is worth starting.
const PART: usize = 4096;

impl Keys {
    /// The keys of some entries in order. The first of them has the number `first`.
    fn sorted(listing: &Listing, entries: &[Entry], first: usize) -> Self {
        let mut all = Self::default();
        all.keys.reserve_exact(entries.len());
        let mut room = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let start = all.bytes.len();
            write_key(listing.name(entry), &mut room, &mut all.bytes);
            let key = &all.bytes[start..];
            let mut head = [0; 8];
            let known = key.len().min(8);
            head[..known].copy_from_slice(&key[..known]);
            all.keys.push(Key {
                head: u64::from_be_bytes(head),
                start: start as u32,
                length: key.len() as u32,
                entry: (first + i) as u32,
            });
        }
        let Self { bytes, keys } = &mut all;
        keys.sort_unstable_by(|a, b| compare(listing, bytes, a, b));
        all
    }
}

fn compare(listing: &Listing, bytes: &[u8], a: &Key, b: &Key) -> Ordering {
    let whole = |key: &Key| &bytes[key.start as usize..][..key.length as usize];
    let name = |key: &Key| listing.name(&listing.entries[key.entry as usize]);
    a.head
        .cmp(&b.head)
        .then_with(|| whole(a).cmp(whole(b)))
        // Names that differ only in upper and lower case.
        .then_with(|| name(a).cmp(name(b)))
        .then(a.entry.cmp(&b.entry))
}

/// Puts the entries of a listing in the order of their names. Returns where each one was before.
pub fn by_name(listing: &mut Listing) -> Vec<u32> {
    let threads = thread::available_parallelism().map_or(4, |n| n.get());
    let size = listing.entries.len().div_ceil(threads).max(PART);
    let all = if listing.entries.len() <= size {
        Keys::sorted(listing, &listing.entries, 0)
    } else {
        let listing = &*listing;
        let parts: Vec<Keys> = thread::scope(|scope| {
            let parts = listing.entries.chunks(size).enumerate();
            let started: Vec<_> = parts
                .map(|(i, part)| scope.spawn(move || Keys::sorted(listing, part, i * size)))
                .collect();
            let done = started.into_iter().map(|part| part.join().unwrap());
            done.collect()
        });
        let mut all = Keys {
            bytes: Vec::with_capacity(parts.iter().map(|part| part.bytes.len()).sum()),
            keys: Vec::with_capacity(listing.entries.len()),
        };
        for part in parts {
            let shift = all.bytes.len() as u32;
            all.bytes.extend(part.bytes);
            all.keys.extend(part.keys.into_iter().map(|key| Key {
                start: key.start + shift,
                ..key
            }));
        }
        let Keys { bytes, keys } = &mut all;
        // This kind of sorting notices the parts that are in order already, and only merges them.
        keys.sort_by(|a, b| compare(listing, bytes, a, b));
        all
    };
    let before: Vec<u32> = all.keys.iter().map(|key| key.entry).collect();
    let entry = |&entry: &u32| listing.entries[entry as usize];
    listing.entries = before.iter().map(entry).collect();
    before
}

fn write_key(name: &[u16], room: &mut Vec<u16>, out: &mut Vec<u8>) {
    let flags = LCMAP_SORTKEY | NORM_IGNORECASE.0 | SORT_DIGITSASNUMBERS.0;
    let mut length = name.len() * 6 + 32;
    // Windows says 0 when the key does not fit.
    for _ in 0..4 {
        room.resize(room.len().max(length), 0);
        let here = PCWSTR::null();
        let written =
            unsafe { LCMapStringEx(here, flags, name, Some(room), None, None, LPARAM(0)) };
        if written > 0 {
            // A sort key consists of bytes, and Windows counts them as such.
            let key = room.as_ptr().cast::<u8>();
            return out.extend(unsafe { std::slice::from_raw_parts(key, written as usize) });
        }
        length *= 4;
    }
}

/// Puts entries in order that are given by their index and still in the order of their names.
/// Folders are always in front.
pub fn sort(listing: &Listing, order: &mut [u32], sort: Sort) {
    let entry = |index: u32| &listing.entries[index as usize];
    let kinds = if sort.by == Column::Kind {
        kinds(listing)
    } else {
        Vec::new()
    };
    // Sorting is stable, so names decide wherever the column does not. In the order of the names
    // this only goes through the list once and puts the folders in front.
    order.sort_by(|&a, &b| {
        let (x, y) = (entry(a), entry(b));
        let by_column = match sort.by {
            Column::Name => a.cmp(&b),
            Column::Modified => x.modified.cmp(&y.modified),
            Column::Size => x.size.cmp(&y.size),
            Column::Kind => kinds[a as usize].cmp(&kinds[b as usize]),
        };
        let folders = y.is_folder().cmp(&x.is_folder());
        folders.then(if sort.descending {
            by_column.reverse()
        } else {
            by_column
        })
    });
}

/// A number for each entry that is higher the later its folder and its extension come. There are
/// few of either, so comparing them once is a lot less work than doing it for every pair of files.
fn kinds(listing: &Listing) -> Vec<u64> {
    let mut known: HashMap<Vec<u16>, usize> = HashMap::new();
    let mut extension = Vec::new();
    let mut number = |entry| {
        extension.clear();
        let letters = listing.extension(entry).iter();
        extension.extend(letters.map(|&letter| crate::search::lower(letter)));
        let next = known.len();
        let number = known.get(&extension).copied();
        number.unwrap_or_else(|| *known.entry(extension.clone()).or_insert(next))
    };
    let numbers: Vec<usize> = listing.entries.iter().map(&mut number).collect();
    let mut extensions = vec![Vec::new(); known.len()];
    known
        .into_iter()
        .for_each(|(extension, i)| extensions[i] = extension);
    let (extensions, folders) = (ranks(&extensions), ranks(listing.folders()));
    let both = |(entry, extension): (&Entry, usize)| {
        (folders[entry.folder()] as u64) << 32 | extensions[extension] as u64
    };
    listing.entries.iter().zip(numbers).map(both).collect()
}

/// How many different things come before each of these.
fn ranks<T: Ord>(things: &[T]) -> Vec<u32> {
    let mut order: Vec<usize> = (0..things.len()).collect();
    order.sort_unstable_by_key(|&i| &things[i]);
    let mut ranks = vec![0; things.len()];
    for pair in order.windows(2) {
        ranks[pair[1]] = ranks[pair[0]] + (things[pair[0]] != things[pair[1]]) as u32;
    }
    ranks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use windows::Win32::UI::Shell::StrCmpLogicalW;
    use windows::core::HSTRING;

    fn sorted(names: &[&str], by: Sort) -> Vec<String> {
        let mut listing = Listing::new(PathBuf::new());
        names
            .iter()
            .for_each(|name| listing.push_folder(Path::new(name)));
        by_name(&mut listing);
        let mut order: Vec<u32> = (0..names.len() as u32).collect();
        sort(&listing, &mut order, by);
        order
            .iter()
            .map(|&i| String::from_utf16_lossy(listing.name(&listing.entries[i as usize])))
            .collect()
    }

    #[test]
    fn names_are_in_the_order_people_expect() {
        let names = [
            "file 10", "File 9", "apfel", "Äpfel", "Zebra", "apfel 2", "file 100",
        ];
        let order = sorted(&names, Sort::default());
        assert_eq!(
            order,
            [
                "apfel", "Äpfel", "apfel 2", "File 9", "file 10", "file 100", "Zebra"
            ]
        );
        let down = sorted(
            &["a", "c", "b"],
            Sort {
                by: Column::Name,
                descending: true,
            },
        );
        assert_eq!(down, ["c", "b", "a"]);
    }

    #[test]
    fn the_order_is_the_one_of_the_windows_explorer() {
        let names = [
            "a", "A1", "a 1", "a-1", "a_1", "a.1", "a(1)", "ab", "a10", "a2", "Ärger", "arm",
            "zoo", "_x", "-x", "1", "02", "10", "3", "[b]", "#c", "ß", "ss", "straße", "strasse",
        ];
        let order = sorted(&names, Sort::default());
        for pair in order.windows(2) {
            let (a, b) = (HSTRING::from(&pair[0]), HSTRING::from(&pair[1]));
            assert!(
                unsafe { StrCmpLogicalW(&a, &b) } <= 0,
                "{} before {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn kinds_come_together_and_are_in_order_within() {
        let mut listing = Listing::new(PathBuf::from("x"));
        let names = ["b.txt", "a.TXT", "c.md", "none", "a.md"];
        names.iter().for_each(|name| listing.push_file(name));
        listing.enter(Path::new("a"));
        listing.push_file("z.zip");
        by_name(&mut listing);
        let mut order: Vec<u32> = (0..6).collect();
        let (by, descending) = (Column::Kind, false);
        sort(&listing, &mut order, Sort { by, descending });
        let name = |&i: &u32| listing.path(i as usize).to_string_lossy().into_owned();
        let names: Vec<String> = order.iter().map(name).collect();
        let expected = [
            "a\\z.zip", "x\\none", "x\\a.md", "x\\c.md", "x\\a.TXT", "x\\b.txt",
        ];
        assert_eq!(names, expected);
    }

    #[test]
    fn many_names_are_sorted_like_few() {
        let mut listing = Listing::new(PathBuf::new());
        for i in 0..3 * PART as u32 {
            listing.push_folder(Path::new(&format!("name {}", i * 7919 % 12_289)));
        }
        let old = listing.entries.clone();
        let before = by_name(&mut listing);
        let number = |entry| String::from_utf16_lossy(&listing.name(entry)[5..]);
        let numbers = listing
            .entries
            .iter()
            .map(|entry| number(entry).parse::<u32>());
        assert!(numbers.map(Result::unwrap).is_sorted());
        for (now, &before) in listing.entries.iter().zip(&before) {
            assert_eq!(listing.name(now), listing.name(&old[before as usize]));
        }
    }
}
