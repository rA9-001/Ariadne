//! What the search box means, and which files it fits.
//!
//! Besides words of the name, it can say how large a file is (`>10mb`), when it was changed
//! (`date:today`) and what is in it (`content:"..."`). None of these can be meant as a name, because
//! no name has a `<`, `>`, `:` or `"` in it.

use crate::{
    content::{self, Words},
    listing::{Entry, Listing, Raw},
};
use std::{arch::x86_64::*, ops::Range};
use windows::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY,
    System::{SystemInformation::GetLocalTime, Time::*},
};

/// Lower case, for comparing. Letters that become several are left alone.
pub fn lower(c: u16) -> u16 {
    match c {
        65..=90 => c + 32,
        0..=127 => c,
        _ => {
            let mut small = match char::from_u32(c as u32) {
                Some(c) => c.to_lowercase(),
                // Half of a character beyond the first 65536.
                None => return c,
            };
            match (small.next(), small.next()) {
                // The sign for Kelvin would become a plain "k". Then `find` could not rely on
                // plain letters being written as such.
                (Some(only), None) if !only.is_ascii() => only as u32 as u16,
                _ => c,
            }
        }
    }
}

/// A letter of a name, as Windows has it or as the index has it.
pub trait Letter: Copy {
    fn code(self) -> u16;
    /// The next 16 as bytes. What does not fit into one becomes something that is not a letter.
    unsafe fn sixteen(at: *const Self) -> __m128i;
}

impl Letter for u8 {
    fn code(self) -> u16 {
        self as u16
    }

    unsafe fn sixteen(at: *const Self) -> __m128i {
        unsafe { _mm_loadu_si128(at.cast()) }
    }
}

impl Letter for u16 {
    fn code(self) -> u16 {
        self
    }

    unsafe fn sixteen(at: *const Self) -> __m128i {
        unsafe {
            let (a, b) = (
                _mm_loadu_si128(at.cast()),
                _mm_loadu_si128(at.add(8).cast()),
            );
            _mm_packus_epi16(a, b)
        }
    }
}

/// Looks for a part in a text, in upper or lower case. The part is lower case, ASCII and not empty.
///
/// Looks at 16 places at a time, and only at the first and the last letter of the part. Both are
/// right by chance so rarely that comparing the rest hardly matters.
pub struct Places<'a, T> {
    text: &'a [T],
    part: &'a [u8],
    /// The bits in which upper and lower case differ, and the letter, 16 times each. That is for
    /// the first and for the last letter of the part.
    ends: [(__m128i, __m128i); 2],
    /// How many places there are where it could begin.
    count: usize,
    /// The 16 places that were looked at last, and a bit for each one that may be right.
    at: usize,
    found: u32,
}

impl<'a, T: Letter> Places<'a, T> {
    pub fn new(text: &'a [T], part: &'a [u8]) -> Self {
        let count = (text.len() + 1).saturating_sub(part.len());
        let (at, found) = (0, 0);
        let end = |letter: u8| {
            let case = if letter.is_ascii_lowercase() { 32 } else { 0 };
            unsafe { (_mm_set1_epi8(case), _mm_set1_epi8(letter as i8)) }
        };
        let ends = [end(part[0]), end(part[part.len() - 1])];
        let mut places = Self {
            text,
            part,
            ends,
            count,
            at,
            found,
        };
        if count >= 16 {
            places.found = places.look(0);
        }
        places
    }

    /// Returns a bit for each of the 16 places from there on.
    #[inline(always)]
    fn look(&self, at: usize) -> u32 {
        debug_assert!(at + 16 <= self.count);
        // Every load stays within the text, because its length is `count` and the rest of the part.
        unsafe {
            let same = |start: usize, (case, letter): (__m128i, __m128i)| {
                let letters = T::sixteen(self.text.as_ptr().add(start));
                _mm_cmpeq_epi8(_mm_or_si128(letters, case), letter)
            };
            let first = same(at, self.ends[0]);
            let last = same(at + self.part.len() - 1, self.ends[1]);
            _mm_movemask_epi8(_mm_and_si128(first, last)) as u32
        }
    }

    fn fits(&self, at: usize) -> bool {
        let letters = self.text[at..].iter().zip(self.part);
        letters.fold(true, |fits, (letter, &wanted)| {
            fits && lower(letter.code()) == wanted as u16
        })
    }

    /// The first place that is not before `from`. That must never be less than the time before.
    pub fn next(&mut self, from: usize) -> Option<usize> {
        if self.count < 16 {
            return (from..self.count).find(|&at| self.fits(at));
        }
        if from >= self.count {
            return None;
        }
        let (mut at, mut found) = (self.at, self.found);
        let last = self.count - 16;
        if from >= at + 16 {
            at = from.min(last);
            found = self.look(at);
        }
        loop {
            while found != 0 {
                let place = at + found.trailing_zeros() as usize;
                // Some of these places may have been passed already.
                if place >= from && self.fits(place) {
                    (self.at, self.found) = (at, found);
                    return Some(place);
                }
                found &= found - 1;
            }
            if at == last {
                (self.at, self.found) = (at, 0);
                return None;
            }
            // The last step overlaps the one before.
            at = (at + 16).min(last);
            found = self.look(at);
        }
    }
}

/// Where `part` begins. See `Places`.
fn find<T: Letter>(text: &[T], part: &[u8]) -> Option<usize> {
    Places::new(text, part).next(0)
}

enum Term {
    /// Somewhere in the name.
    Part(Vec<u16>),
    /// The same, but only plain letters.
    Plain(Vec<u8>),
    /// The whole name, with `*` and `?`.
    Pattern(Vec<u16>),
}

/// Words that all have to be in a name, in any order.
pub struct Query {
    terms: Vec<Term>,
    /// Pieces that are in every name it fits, for looking through many names at once. The longest
    /// one is in front.
    literals: Vec<Vec<u8>>,
    /// There is something else than plain letters in every name it fits.
    foreign: bool,
    /// How large it is. Folders have no size.
    size: Option<Range<u64>>,
    /// When it was changed, in units of `FILETIME`.
    time: Option<Range<i64>>,
    /// What is in it.
    contents: Vec<Words>,
}

/// The words, without the quotation marks that hold some of them together.
fn words(text: &str) -> Vec<String> {
    let (mut words, mut quoted) = (vec![String::new()], false);
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            _ if c.is_whitespace() && !quoted => words.push(String::new()),
            _ => words.last_mut().unwrap().push(c),
        }
    }
    words
}

/// Puts together what belongs together, because people write `> 10 MB` as well as `>10mb`.
fn conditions(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for word in words(text).into_iter().filter(|word| !word.is_empty()) {
        let is_unit = || UNITS.contains(&word.to_lowercase().as_str());
        match parts.last_mut() {
            Some(last)
                if last.ends_with([':', '<', '>', '='])
                    || last.contains(['<', '>'])
                        && last.ends_with(|c: char| c.is_ascii_digit())
                        && is_unit() =>
            {
                last.push_str(&word);
            }
            _ => parts.push(word),
        }
    }
    parts
}

const UNITS: [&str; 9] = ["b", "k", "kb", "m", "mb", "g", "gb", "t", "tb"];

/// What a condition says.
enum Says<T> {
    /// It is still being typed.
    Nothing,
    Between(Range<T>),
    /// Nobody can tell what is meant.
    Nonsense,
}

/// Splits `>=10` and the like. The last part is whether it goes up to there.
fn compared(text: &str) -> (Option<char>, bool, &str) {
    let rest = text.trim_start_matches(['<', '>']);
    let sign = text.chars().next().filter(|c| "<>".contains(*c));
    let number = rest.trim_start_matches('=');
    (sign, number.len() < rest.len(), number)
}

/// `>10mb`. Without a unit, it means megabytes, and without a sign, at least so much.
fn sizes(text: &str) -> Says<u64> {
    let (sign, with, text) = compared(text);
    let text = text.to_lowercase().replace(',', ".");
    let digits = text.trim_end_matches(|c: char| c.is_alphabetic());
    if digits.is_empty() && text.is_empty() {
        return Says::Nothing;
    }
    let unit = &text[digits.len()..];
    let unit = match UNITS.iter().position(|other| *other == unit) {
        Some(at) => (at as i32 + 1) / 2,
        None if unit.is_empty() => 2,
        None => return Says::Nonsense,
    };
    let Ok(number) = digits.parse::<f64>() else {
        return Says::Nonsense;
    };
    let size = (number * 1024f64.powi(unit)).round() as u64;
    Says::Between(match sign {
        Some('<') => 0..size.saturating_add(with as u64),
        _ => size..u64::MAX,
    })
}

pub const DAY: i64 = 24 * 60 * 60 * 10_000_000;
/// Days that have a name, and how many there are up to the end of today.
const DAYS: [(&str, i64); 10] = [
    ("today", 1),
    ("heute", 1),
    ("yesterday", 2),
    ("gestern", 2),
    ("week", 7),
    ("woche", 7),
    ("month", 30),
    ("monat", 30),
    ("year", 365),
    ("jahr", 365),
];

/// Midnight at the beginning of a day, on the clock of this PC.
pub fn midnight(year: u16, month: u16, day: u16) -> Option<i64> {
    let day = SYSTEMTIME {
        wYear: year,
        wMonth: month,
        wDay: day,
        ..Default::default()
    };
    let mut time = FILETIME::default();
    unsafe { SystemTimeToFileTime(&day, &mut time) }.ok()?;
    Some((time.dwHighDateTime as i64) << 32 | time.dwLowDateTime as i64)
}

/// The same moment without a time zone, the way files have it.
pub fn everywhere(time: i64) -> i64 {
    let here = FILETIME {
        dwLowDateTime: time as u32,
        dwHighDateTime: (time >> 32) as u32,
    };
    let (mut local, mut utc, mut out) = Default::default();
    let result = unsafe {
        FileTimeToSystemTime(&here, &mut local)
            .and_then(|()| TzSpecificLocalTimeToSystemTime(None, &local, &mut utc))
            .and_then(|()| SystemTimeToFileTime(&utc, &mut out))
    };
    let out = (out.dwHighDateTime as i64) << 32 | out.dwLowDateTime as i64;
    result.map_or(time, |()| out)
}

/// `2025`, `2025-06`, `24.12.2025`, `today`, `week` and so on, also with a sign in front: `<` means
/// before that began, and `>` since then.
fn times(text: &str, today: SYSTEMTIME) -> Says<i64> {
    let (sign, with, text) = compared(text);
    let text = text.to_lowercase();
    let parts: Vec<&str> = text.split(['.', '-', '/']).collect();
    let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    let is_number = parts.iter().all(|part| part.parse::<u16>().is_ok());
    let named = |(name, _): &&(&str, i64)| *name == text;
    let span = if let Some(&(name, days)) = DAYS.iter().find(named) {
        midnight(today.wYear, today.wMonth, today.wDay).map(|start| {
            let end = start + DAY;
            let is_past = matches!(name, "yesterday" | "gestern");
            end - days * DAY..if is_past { start } else { end }
        })
    } else if DAYS.iter().any(|(name, _)| name.starts_with(&text)) {
        return Says::Nothing;
    } else if let ([part], true) = (&parts[..], is_number)
        && part.len() < 4
    {
        return Says::Nothing;
    } else if is_number {
        let number = |at: usize| parts[at].parse::<u16>().unwrap_or(0);
        let is_year = |at: usize| parts.get(at).is_some_and(|part| part.len() == 4);
        let american = text.contains('/');
        let day = |year, a, b| {
            let (day, month) = if american { (b, a) } else { (a, b) };
            (year, Some(month), Some(day))
        };
        let (year, month, day) = match parts.len() {
            1 => (number(0), None, None),
            2 if is_year(0) => (number(0), Some(number(1)), None),
            2 if is_year(1) => (number(1), Some(number(0)), None),
            2 => day(today.wYear, number(0), number(1)),
            3 if is_year(0) => (number(0), Some(number(1)), Some(number(2))),
            3 if is_year(2) => day(number(2), number(0), number(1)),
            3 => day(2000 + number(2), number(0), number(1)),
            _ => (0, None, None),
        };
        let start = midnight(year, month.unwrap_or(1), day.unwrap_or(1));
        let end = match (month, day) {
            (Some(_), Some(_)) => start.map(|start| start + DAY),
            (Some(month @ ..12), _) => midnight(year, month + 1, 1),
            _ => midnight(year + 1, 1, 1),
        };
        start.zip(end).map(|(start, end)| start..end)
    } else {
        None
    };
    let Some(span) = span else {
        return Says::Nonsense;
    };
    let (start, end) = (everywhere(span.start), everywhere(span.end));
    Says::Between(match sign {
        Some('<') => i64::MIN..if with { end } else { start },
        Some(_) => start..i64::MAX,
        None => start..end,
    })
}

/// Both conditions have to be right.
fn narrow<T: Ord + Copy + Default>(range: &mut Option<Range<T>>, says: Says<T>) {
    let new = match says {
        Says::Nothing => return,
        Says::Between(new) => new,
        // Nothing is in there.
        Says::Nonsense => T::default()..T::default(),
    };
    *range = Some(match range.take() {
        Some(old) => old.start.max(new.start)..old.end.min(new.end),
        None => new,
    });
}

impl Query {
    pub fn new(text: &str) -> Self {
        let today = unsafe { GetLocalTime() };
        let (mut size, mut time, mut contents, mut names) = (None, None, Vec::new(), Vec::new());
        for word in conditions(text) {
            let (key, value) = match word.split_once(':') {
                Some((key, value)) => (key.to_lowercase(), value),
                None if word.starts_with(['<', '>']) => ("size".into(), word.as_str()),
                None => {
                    names.push(word);
                    continue;
                }
            };
            match key.as_str() {
                "size" | "größe" | "groesse" => narrow(&mut size, sizes(value)),
                "date" | "datum" => narrow(&mut time, times(value, today)),
                "content" | "inhalt" if value.is_empty() => {}
                "content" | "inhalt" => contents.push(Words::new(value)),
                // It fits no name, just as it says.
                _ => names.push(word),
            }
        }
        let term = |word: &String| {
            let letters: Vec<u16> = word.encode_utf16().map(lower).collect();
            if word.contains(['*', '?']) {
                Term::Pattern(letters)
            } else if word.is_ascii() {
                Term::Plain(word.to_ascii_lowercase().into_bytes())
            } else {
                Term::Part(letters)
            }
        };
        let pieces = names
            .iter()
            .flat_map(|name| name.split(|c: char| !c.is_ascii() || "*?".contains(c)));
        let mut literals: Vec<Vec<u8>> = pieces
            .filter(|piece| !piece.is_empty())
            .map(|piece| piece.to_ascii_lowercase().into_bytes())
            .collect();
        literals.sort_by_key(|piece| std::cmp::Reverse(piece.len()));
        Self {
            terms: names.iter().map(term).collect(),
            literals,
            foreign: names.iter().any(|name| !name.is_ascii()),
            size,
            time,
            contents,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.contents.is_empty() && !self.has_limits()
    }

    /// What has to be in a file. Only a search looks into them.
    pub fn contents(&self) -> &[Words] {
        &self.contents
    }

    fn has_limits(&self) -> bool {
        self.size.is_some() || self.time.is_some()
    }

    /// Whether this can be right at all, without knowing the name.
    pub fn may_take(&self, attributes: u32, size: u64, modified: i64) -> bool {
        let is_file = attributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0;
        let own = &self.size;
        let has_size = own
            .as_ref()
            .is_none_or(|own| is_file && own.contains(&size));
        has_size
            && self
                .time
                .as_ref()
                .is_none_or(|time| time.contains(&modified))
    }

    /// Whether everything is right that can be seen from outside.
    pub fn takes(&self, raw: &Raw) -> bool {
        self.may_take(raw.attributes, raw.size, raw.modified)
            && self.matches(raw.name)
            && (self.contents.is_empty() || content::is_worth_it(raw))
    }

    pub fn matches(&self, name: &[u16]) -> bool {
        self.terms.iter().all(|term| match term {
            Term::Part(part) => contains(name, part),
            Term::Plain(part) => find(name, part).is_some(),
            Term::Pattern(pattern) => fits(name, pattern),
        })
    }

    /// The first place in many names, one after the other, where one that fits may be. `None` if
    /// there is none.
    pub fn skip<T: Letter>(&self, names: &[T]) -> Option<usize> {
        match self.literals.first() {
            Some(literal) => find(names, literal),
            None if self.foreign => names.iter().position(|letter| letter.code() > 127),
            None => Some(0),
        }
    }

    /// The piece that is in the fewest of some names, in place of the longest.
    fn rarest(&self, listing: &Listing) -> Option<&Vec<u8>> {
        if self.literals.len() < 2 {
            return self.literals.first();
        }
        let some = listing
            .entries
            .iter()
            .step_by(listing.entries.len() / 128 + 1);
        let some: Vec<&[u16]> = some.map(|entry| listing.name(entry)).collect();
        let count = |piece: &&Vec<u8>| {
            some.iter()
                .filter(|name| find(name, piece).is_some())
                .count()
        };
        self.literals.iter().min_by_key(count)
    }

    /// The numbers of all entries that fit. They have to be in the order of their names, as
    /// `sort::by_name` leaves them.
    pub fn filter(&self, listing: &Listing) -> Vec<u32> {
        let (text, mut found) = (listing.text(), Vec::new());
        let fits = |about: &Entry| self.may_take(about.attributes, about.size, about.modified);
        let Some(rarest) = self.rarest(listing) else {
            let all = listing.entries.iter().zip(0..);
            let fits = all.filter(|(about, _)| fits(about) && self.matches(listing.name(about)));
            return fits.map(|(_, entry)| entry).collect();
        };
        // All names are one text. Most of it is passed over without knowing where a name ends.
        let mut places = Places::new(text, rarest);
        let is_all = matches!(self.terms.as_slice(), [Term::Plain(_)]);
        let (mut from, mut entry) = (0, 0);
        while let Some(place) = places.next(from) {
            entry = listing.entry_at(place, entry);
            let about = &listing.entries[entry as usize];
            let name = listing.name(about);
            let end = listing.start(about) + name.len();
            // It could begin in one name and end in the next.
            let within = place + rarest.len() <= end;
            if within && fits(about) && (is_all || self.matches(name)) {
                found.push(entry);
            }
            entry += 1;
            from = end;
        }
        found
    }
}

pub fn contains(name: &[u16], part: &[u16]) -> bool {
    let Some((&first, rest)) = part.split_first() else {
        return true;
    };
    (0..(name.len() + 1).saturating_sub(part.len())).any(|at| {
        lower(name[at]) == first
            && name[at + 1..]
                .iter()
                .zip(rest)
                .all(|(&letter, &wanted)| lower(letter) == wanted)
    })
}

fn fits(name: &[u16], pattern: &[u16]) -> bool {
    const ANY: u16 = b'*' as u16;
    const ONE: u16 = b'?' as u16;
    let (mut n, mut p) = (0, 0);
    // Where to go on when what follows the last star did not fit.
    let mut retry = None;
    while n < name.len() {
        match pattern.get(p) {
            Some(&ANY) => {
                retry = Some((n, p + 1));
                p += 1;
            }
            Some(&letter) if letter == ONE || letter == lower(name[n]) => {
                n += 1;
                p += 1;
            }
            _ => match retry {
                Some((from, after)) => {
                    retry = Some((from + 1, after));
                    n = from + 1;
                    p = after;
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&letter| letter == ANY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(query: &str, name: &str) -> bool {
        Query::new(query).matches(&name.encode_utf16().collect::<Vec<_>>())
    }

    #[test]
    fn every_word_has_to_be_there_in_any_order() {
        assert!(matches("2026 rechnung", "Rechnung März 2026.pdf"));
        assert!(!matches("2025 rechnung", "Rechnung März 2026.pdf"));
        assert!(matches("MÄRZ", "Rechnung März 2026.pdf"));
        assert!(matches("aab", "aaab"));
        assert!(!matches("abc", "ab"));
        assert!(Query::new("  ").is_empty());
        assert!(matches("\"märz 2026\"", "Rechnung März 2026.pdf"));
        assert!(!matches("\"rechnung 2026\"", "Rechnung März 2026.pdf"));
    }

    #[test]
    fn sizes_can_be_written_in_many_ways() {
        let is = |query: &str, size: u64| Query::new(query).may_take(0, size, 0);
        let mega = 1 << 20;
        for query in [
            ">10mb",
            "> 10 MB",
            ">=10m",
            "size:>10",
            "größe: 10mb",
            ">10240 kb",
        ] {
            assert!(is(query, 10 * mega) && !is(query, 10 * mega - 1), "{query}");
        }
        assert!(is("<1,5kb", 1535) && !is("<1.5kb", 1536) && is("<=1.5kb", 1536));
        assert!(is(">1mb <2mb", mega) && !is(">1mb <2mb", 2 * mega));
        // Folders have no size.
        assert!(!Query::new("<1gb").may_take(16, 0, 0));
        for unfinished in [
            ">",
            "<",
            "size:",
            "größe:>",
            "inhalt:",
            "date:",
            "datum:he",
            "datum:20",
        ] {
            assert!(Query::new(unfinished).is_empty(), "{unfinished}");
        }
        for wrong in [
            ">abc",
            ">10xb",
            "datum:morgen",
            "date:2025-13",
            "date:30.2.2025",
        ] {
            assert!(!is(wrong, mega), "{wrong}");
        }
        // The rest is still a name.
        let query = Query::new("> 1 kb photo");
        assert!(query.matches(&"photo".encode_utf16().collect::<Vec<_>>()));
        assert!(!query.matches(&"kb".encode_utf16().collect::<Vec<_>>()));
    }

    #[test]
    fn days_begin_at_midnight() {
        let today = unsafe { GetLocalTime() };
        let now = midnight(today.wYear, today.wMonth, today.wDay).unwrap() + DAY / 2;
        let is = |query: &str, time: i64| Query::new(query).may_take(0, 0, everywhere(time));
        for (query, first, last) in [
            ("datum:heute", 0, 0),
            ("date:yesterday", -1, -1),
            ("date:week", -6, 0),
            ("datum:monat", -29, 0),
            ("date:>yesterday", -1, 5000),
            ("date:<today", -5000, -1),
        ] {
            for day in [first, last] {
                assert!(is(query, now + day * DAY), "{query} {day}");
            }
            for day in [first - 1, last + 1] {
                assert_eq!(
                    is(query, now + day * DAY),
                    !(-5000..=5000).contains(&day),
                    "{query} {day}"
                );
            }
        }
        let day = |year, month, day| midnight(year, month, day).unwrap();
        for (query, first, last) in [
            ("date:2024", day(2024, 1, 1), day(2024, 12, 31)),
            ("date:2024-02", day(2024, 2, 1), day(2024, 2, 29)),
            ("datum:12.2024", day(2024, 12, 1), day(2024, 12, 31)),
            ("datum:24.12.2024", day(2024, 12, 24), day(2024, 12, 24)),
            ("datum:24.12.24", day(2024, 12, 24), day(2024, 12, 24)),
            ("date:12/24/2024", day(2024, 12, 24), day(2024, 12, 24)),
            ("date:2024-12-24", day(2024, 12, 24), day(2024, 12, 24)),
            (
                "date:>2024-02 date:<=2024-05",
                day(2024, 2, 1),
                day(2024, 5, 31),
            ),
        ] {
            assert!(is(query, first) && !is(query, first - 1), "{query}");
            assert!(
                is(query, last + DAY - 1) && !is(query, last + DAY),
                "{query}"
            );
        }
    }

    #[test]
    fn stars_and_question_marks_describe_the_whole_name() {
        assert!(matches("*.png", "Photo.PNG"));
        assert!(!matches("*.png", "photo.png.txt"));
        assert!(matches("a*b*c", "aXXbXbXc"));
        assert!(!matches("a*b*c", "aXXbXbX"));
        assert!(matches("?.txt", "1.txt"));
        assert!(!matches("?.txt", "12.txt"));
        assert!(matches("*", ""));
    }

    #[test]
    fn looking_at_sixteen_letters_at_once_finds_the_same() {
        let slow = |text: &[u16], part: &str| {
            let part: Vec<u16> = part.encode_utf16().collect();
            (0..(text.len() + 1).saturating_sub(part.len()))
                .find(|&at| text[at..].iter().zip(&part).all(|(&a, &b)| lower(a) == b))
        };
        let letters: Vec<u16> = "aAbB1-[{@`\u{212A}\u{161}ä日".encode_utf16().collect();
        let mut state = 1u64;
        for length in 0..200 {
            let text: Vec<u16> = (0..length)
                .map(|_| {
                    state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
                    letters[(state >> 40) as usize % letters.len()]
                })
                .collect();
            for part in [
                "a",
                "b",
                "1",
                "ab",
                "a1",
                "aba",
                "bb-",
                "[",
                "{",
                "`",
                "@a",
                "aaaaaaaaaaaaaaaaaaaa",
            ] {
                let mut places = Places::new(&text, part.as_bytes());
                let mut from = 0;
                while let Some(place) = slow(&text[from..], part) {
                    assert_eq!(places.next(from), Some(from + place), "{part}");
                    from += place + 1;
                }
                assert_eq!(places.next(from), None, "{part}");
                let plain: Vec<u8> = text.iter().map(|&c| c as u8 & 127).collect();
                let wide: Vec<u16> = plain.iter().map(|&c| c as u16).collect();
                assert_eq!(find(&plain, part.as_bytes()), slow(&wide, part), "{part}");
            }
        }
    }

    #[test]
    fn the_filter_finds_what_comparing_every_name_finds() {
        for count in (0..60).chain([3000]) {
            the_filter_finds_all_of(count);
        }
    }

    fn the_filter_finds_all_of(count: usize) {
        let mut listing = Listing::new(std::path::PathBuf::new());
        for i in 0..count {
            listing.push_file(&format!(
                "{} Many Files {}.{}",
                i % 7,
                i * 31,
                ["rs", "TXT", "日本"][i % 3]
            ));
        }
        crate::sort::by_name(&mut listing);
        for text in [
            "",
            "many",
            "rs",
            "77 many RS",
            "*.txt",
            "3*9*.rs",
            "日",
            "日本 1",
            "file files",
            "s1",
            "zzz",
            "?*",
            ">0b",
            "<1b many",
        ] {
            let query = Query::new(text);
            let fits = |&i: &u32| {
                let about = &listing.entries[i as usize];
                query.may_take(about.attributes, about.size, about.modified)
                    && query.matches(listing.name(about))
            };
            let slow: Vec<u32> = (0..count as u32).filter(fits).collect();
            assert_eq!(query.filter(&listing), slow, "{text}");
        }
    }
}
