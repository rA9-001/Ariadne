//! What the search box means, and which names it fits.

use crate::listing::Listing;
use std::arch::x86_64::*;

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
struct Places<'a, T> {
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
    fn new(text: &'a [T], part: &'a [u8]) -> Self {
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
    fn next(&mut self, from: usize) -> Option<usize> {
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
}

impl Query {
    pub fn new(text: &str) -> Self {
        let term = |word: &str| {
            let letters: Vec<u16> = word.encode_utf16().map(lower).collect();
            if word.contains(['*', '?']) {
                Term::Pattern(letters)
            } else if word.is_ascii() {
                Term::Plain(word.to_ascii_lowercase().into_bytes())
            } else {
                Term::Part(letters)
            }
        };
        let pieces = text.split(|c: char| c.is_whitespace() || !c.is_ascii() || "*?".contains(c));
        let mut literals: Vec<Vec<u8>> = pieces
            .filter(|piece| !piece.is_empty())
            .map(|piece| piece.to_ascii_lowercase().into_bytes())
            .collect();
        literals.sort_by_key(|piece| std::cmp::Reverse(piece.len()));
        Self {
            terms: text.split_whitespace().map(term).collect(),
            literals,
            foreign: !text.is_ascii(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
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
        let Some(rarest) = self.rarest(listing) else {
            let all = 0..listing.entries.len() as u32;
            let name = |&entry: &u32| listing.name(&listing.entries[entry as usize]);
            return all.filter(|entry| self.matches(name(entry))).collect();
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
            if within && (is_all || self.matches(name)) {
                found.push(entry);
            }
            entry += 1;
            from = end;
        }
        found
    }
}

fn contains(name: &[u16], part: &[u16]) -> bool {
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
        ] {
            let query = Query::new(text);
            let fits = |&i: &u32| query.matches(listing.name(&listing.entries[i as usize]));
            let slow: Vec<u32> = (0..count as u32).filter(fits).collect();
            assert_eq!(query.filter(&listing), slow, "{text}");
        }
    }
}
