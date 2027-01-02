//! The order of a listing.
//!
//! Windows can turn a name into a sort key: bytes whose plain comparison gives the order of the
//! user's language, with numbers by value, so that "file 9" comes before "file 10". Building the
//! keys once and comparing bytes is far cheaper than asking Windows for every pair of names.
//!
//! The entries of a listing are put into this order right after reading, in the background. From
//! then on their place in the listing says which name comes first, and the keys are gone.

use crate::{
    listing::{Entry, Listing},
    query::lower,
};
use std::{
    cmp::Ordering,
    collections::HashMap,
    hash::{BuildHasherDefault, Hasher},
    thread,
};
use windows::{
    Win32::{Foundation::LPARAM, Globalization::*},
    core::PCWSTR,
};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Column {
    #[default]
    Name,
    Modified,
    Created,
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

/// The sort keys of some names, with all their bytes in one place.
#[derive(Default)]
struct Keys {
    bytes: Vec<u8>,
    keys: Vec<Key>,
}

/// From here on, a second thread is worth starting.
const PART: usize = 4096;

/// Names to sort, in parts of the same size.
struct Names<'a> {
    listing: &'a Listing,
    size: usize,
}

impl Names<'_> {
    /// The keys of one part in order.
    fn part(&self, part: usize) -> Keys {
        let first = part * self.size;
        let entries = &self.listing.entries[first..];
        let entries = &entries[..self.size.min(entries.len())];
        let mut all = Keys::default();
        all.keys.reserve_exact(entries.len());
        let mut room = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let start = all.bytes.len();
            write_key(self.listing.name(entry), &mut room, &mut all.bytes);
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
        let Keys { bytes, keys } = &mut all;
        keys.sort_unstable_by(|a, b| self.compare(|_| bytes, a, b));
        all
    }

    /// `bytes` returns those of a part.
    fn compare<'b>(&self, bytes: impl Fn(usize) -> &'b [u8], a: &Key, b: &Key) -> Ordering {
        let whole = |key: &Key| {
            let bytes = bytes(key.entry as usize / self.size);
            &bytes[key.start as usize..][..key.length as usize]
        };
        let name = |key: &Key| self.listing.name(&self.listing.entries[key.entry as usize]);
        a.head
            .cmp(&b.head)
            .then_with(|| whole(a).cmp(whole(b)))
            // Names that differ only in upper and lower case.
            .then_with(|| name(a).cmp(name(b)))
            .then(a.entry.cmp(&b.entry))
    }

    /// Where to cut each part, so that everything in front of a cut is less than everything behind
    /// it. What is between two cuts can be merged without the rest.
    fn cuts(&self, parts: &[Keys]) -> Vec<Vec<usize>> {
        let compare = |a: &Key, b: &Key| self.compare(|part| &parts[part].bytes, a, b);
        // Some of the keys say well enough how all of them are distributed.
        let some = |part: &'_ Keys| part.keys.len().div_ceil(16);
        let mut some: Vec<&Key> = parts
            .iter()
            .flat_map(|part| part.keys.iter().step_by(some(part)))
            .collect();
        some.sort_unstable_by(|a, b| compare(a, b));
        let place = |part: &Keys, cut: usize| {
            let first = some.get(cut * some.len() / parts.len());
            first.map_or(part.keys.len(), |first| {
                part.keys.partition_point(|key| compare(key, first).is_lt())
            })
        };
        let cut = |cut| parts.iter().map(|part| place(part, cut)).collect();
        let mut cuts: Vec<Vec<usize>> = (0..=parts.len()).map(cut).collect();
        // The first of some is not the first of all.
        cuts[0].fill(0);
        cuts
    }
}

/// Puts the entries of a listing in the order of their names. Returns where each one was before.
pub fn by_name(listing: &mut Listing) -> Vec<u32> {
    let count = listing.entries.len();
    let threads = thread::available_parallelism().map_or(4, |n| n.get());
    let size = count.div_ceil(threads).max(PART);
    let names = &Names { listing, size };
    let before: Vec<u32> = if count <= size {
        names.part(0).keys.iter().map(|key| key.entry).collect()
    } else {
        let parts = &in_parallel(count.div_ceil(size), |part| names.part(part));
        let cuts = names.cuts(parts);
        in_parallel(parts.len(), |piece| {
            let between = cuts[piece].iter().zip(&cuts[piece + 1]);
            let mut keys: Vec<&Key> = parts
                .iter()
                .zip(between)
                .flat_map(|(part, (&from, &to))| &part.keys[from..to])
                .collect();
            // This kind of sorting notices what is in order already, and only merges it.
            keys.sort_by(|a, b| names.compare(|part| &parts[part].bytes, a, b));
            keys.iter().map(|key| key.entry).collect::<Vec<u32>>()
        })
        .concat()
    };
    listing.arrange(before.iter().copied());
    before
}

fn in_parallel<T: Send>(count: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let work = &work;
    thread::scope(|scope| {
        let started: Vec<_> = (1..count).map(|i| scope.spawn(move || work(i))).collect();
        let first = work(0);
        let rest = started.into_iter().map(|thread| thread.join().unwrap());
        std::iter::once(first).chain(rest).collect()
    })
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
    let files: Vec<u32> = {
        let files = order.iter().copied().filter(|&i| !entry(i).is_folder());
        files.collect()
    };
    let mut folders = 0;
    for i in 0..order.len() {
        if entry(order[i]).is_folder() {
            order[folders] = order[i];
            folders += 1;
        }
    }
    order[folders..].copy_from_slice(&files);
    sort_parts(listing, order, folders, sort);
}

/// Puts entries in the order in which they came. Folders are not in front here, so that what was
/// unpacked is next to the file it came in.
pub fn by_arrival(listing: &Listing, order: &mut [u32], descending: bool) {
    let by = Column::Created;
    sort_parts(listing, order, 0, Sort { by, descending });
}

/// Sorts the first entries, and then the others.
fn sort_parts(listing: &Listing, order: &mut [u32], first: usize, sort: Sort) {
    let entry = |index: u32| &listing.entries[index as usize];
    let kinds = if sort.by == Column::Kind {
        kinds(listing)
    } else {
        Vec::new()
    };
    let (first, others) = order.split_at_mut(first);
    for part in [first, others] {
        let value = |index: u32| match sort.by {
            Column::Name => index as u64,
            // Negative times do not exist, but nothing goes wrong with them either.
            Column::Modified => entry(index).modified as u64 ^ 1 << 63,
            Column::Created => listing.created(index as usize) as u64 ^ 1 << 63,
            Column::Size => entry(index).size,
            Column::Kind => kinds[index as usize],
        };
        match sort.by {
            Column::Name if sort.descending => part.reverse(),
            Column::Name => {}
            _ => by_value(part, sort.descending, value),
        }
    }
}

/// How many bits of a value one pass looks at.
const DIGIT: u32 = 11;

/// Sorts by a number. Where it is the same, the order stays as it is.
///
/// No two values are ever compared: each pass deals everything out by one digit, from the last to
/// the first. Only as many digits are looked at as there are differences.
fn by_value(order: &mut [u32], descending: bool, value: impl Fn(u32) -> u64) {
    let (mut least, mut most, mut highest) = (u64::MAX, 0, 0);
    for &index in &*order {
        let value = value(index);
        (least, most) = (least.min(value), most.max(value));
        highest = highest.max(index);
    }
    let bits = u64::BITS - most.saturating_sub(least).leading_zeros();
    if bits == 0 {
        return;
    }
    let value = |index| {
        if descending {
            most - value(index)
        } else {
            value(index) - least
        }
    };
    if order.len() < 500 {
        return order.sort_by_key(|&index| value(index));
    }
    // An index and as many digits as there is room for share one number. New memory is what takes
    // most of the time here, so there should be little of it.
    let place = u32::BITS - highest.leading_zeros();
    let digits = (u64::BITS - place) / DIGIT;
    let mut from = vec![0; order.len()];
    let mut to = vec![0; order.len()];
    for done in (0..bits).step_by((digits * DIGIT) as usize) {
        for (both, &index) in from.iter_mut().zip(&*order) {
            *both = value(index) >> done << place | index as u64;
        }
        let end = place + (bits - done).min(digits * DIGIT);
        for shift in (place..end).step_by(DIGIT as usize) {
            deal(&from, &mut to, shift);
            std::mem::swap(&mut from, &mut to);
        }
        for (index, both) in order.iter_mut().zip(&from) {
            *index = (both & ((1 << place) - 1)) as u32;
        }
    }
}

fn deal(from: &[u64], to: &mut [u64], shift: u32) {
    let digit = |both: u64| (both >> shift) as usize & ((1 << DIGIT) - 1);
    let mut starts = [0u32; 1 << DIGIT];
    from.iter().for_each(|&both| starts[digit(both)] += 1);
    let mut sum = 0;
    for start in &mut starts {
        sum += std::mem::replace(start, sum);
    }
    for &both in from {
        let start = &mut starts[digit(both)];
        to[*start as usize] = both;
        *start += 1;
    }
}

/// A number for each entry that is higher the later its folder and its extension come. There are
/// few of either, so comparing them once is a lot less work than doing it for every pair of files.
fn kinds(listing: &Listing) -> Vec<u64> {
    // Most extensions are so short that their letters fit into one number.
    let mut short: HashMap<u64, usize, BuildHasherDefault<Quick>> = HashMap::default();
    let mut long: HashMap<Vec<u16>, usize> = HashMap::new();
    let mut extensions: Vec<Vec<u16>> = Vec::new();
    let mut last = (u64::MAX, 0);
    let mut number = |entry| {
        let extension = listing.extension(entry);
        let letters = extension.iter().map(|&letter| lower(letter));
        let mut new = || {
            extensions.push(letters.clone().collect());
            extensions.len() - 1
        };
        if extension.len() > 4 {
            let number = long.get(&letters.clone().collect::<Vec<u16>>()).copied();
            return number
                .unwrap_or_else(|| *long.entry(letters.clone().collect()).or_insert_with(new));
        }
        let all = letters
            .clone()
            .fold(0, |all, letter| all << 16 | letter as u64);
        // Often, the one before has the same.
        if last.0 != all {
            last = (all, *short.entry(all).or_insert_with(&mut new));
        }
        last.1
    };
    let numbers: Vec<usize> = listing.entries.iter().map(&mut number).collect();
    let all = listing.folders();
    let folders = ranks(all.len(), |i| all.get(i));
    let extensions = ranks(extensions.len(), |i| &extensions[i]);
    let both = |(entry, extension): (&Entry, usize)| {
        (folders[entry.folder()] as u64) << 32 | extensions[extension] as u64
    };
    listing.entries.iter().zip(numbers).map(both).collect()
}

/// For numbers that nobody chooses in order to do harm.
#[derive(Default)]
struct Quick(u64);

impl Hasher for Quick {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _: &[u8]) {}

    fn write_u64(&mut self, number: u64) {
        let mixed = number.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = mixed ^ mixed >> 32;
    }
}

/// How many different things come before each of these.
fn ranks<T: Ord>(count: usize, thing: impl Fn(usize) -> T) -> Vec<u32> {
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_unstable_by_key(|&i| thing(i));
    let mut ranks = vec![0; count];
    for pair in order.windows(2) {
        ranks[pair[1]] = ranks[pair[0]] + (thing(pair[0]) != thing(pair[1])) as u32;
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
        let old = listing.clone();
        let before = by_name(&mut listing);
        let number = |entry| String::from_utf16_lossy(&listing.name(entry)[5..]);
        let numbers = listing
            .entries
            .iter()
            .map(|entry| number(entry).parse::<u32>());
        assert!(numbers.map(Result::unwrap).is_sorted());
        for (now, &before) in listing.entries.iter().zip(&before) {
            assert_eq!(listing.name(now), old.name(&old.entries[before as usize]));
        }
    }

    #[test]
    fn dealing_out_digits_gives_the_same_order_as_comparing() {
        let mut state = 3u64;
        for count in [0, 1, 2, 499, 500, 5000] {
            for bits in [0, 1, 11, 12, 40, 63] {
                let mut next = || {
                    state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
                    state >> 1 >> (63 - bits)
                };
                let values: Vec<u64> = (0..count).map(|_| next()).collect();
                for descending in [false, true] {
                    let mut expected: Vec<u32> = (0..count).collect();
                    let mut order = expected.clone();
                    expected.sort_by(|&a, &b| {
                        let by = values[a as usize].cmp(&values[b as usize]);
                        if descending { by.reverse() } else { by }
                    });
                    by_value(&mut order, descending, |i| values[i as usize]);
                    assert_eq!(order, expected, "{count} values of {bits} bits");
                }
            }
        }
    }

    #[test]
    fn folders_are_in_front_whatever_the_order() {
        let mut listing = Listing::new(PathBuf::new());
        for i in 0..50 {
            listing.push_file(&format!("file {i}.{}", ["a", "longer", "B"][i % 3]));
            listing.push_folder(Path::new(&format!("folder {i}")));
        }
        by_name(&mut listing);
        use Column::*;
        for by in [Name, Modified, Created, Kind, Size] {
            for descending in [false, true] {
                let mut order: Vec<u32> = (0..100).collect();
                sort(&listing, &mut order, Sort { by, descending });
                let folder = |&i: &u32| listing.entries[i as usize].is_folder();
                assert!(order[..50].iter().all(folder) && !order[50..].iter().any(folder));
                let mut all = order.clone();
                all.sort();
                assert!(all.into_iter().eq(0..100));
            }
        }
    }
}
