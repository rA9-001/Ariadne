//! What the search box means, and looking for it in everything below a folder.

use crate::{
    event::{Event, Post},
    listing::Listing,
    sort, walk,
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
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
                (Some(only), None) => only as u32 as u16,
                _ => c,
            }
        }
    }
}

enum Term {
    /// Somewhere in the name.
    Part(Vec<u16>),
    /// The whole name, with `*` and `?`.
    Pattern(Vec<u16>),
}

/// Words that all have to be in a name, in any order.
pub struct Query(Vec<Term>);

impl Query {
    pub fn new(text: &str) -> Self {
        let term = |word: &str| {
            let letters = word.encode_utf16().map(lower).collect();
            if word.contains(['*', '?']) {
                Term::Pattern(letters)
            } else {
                Term::Part(letters)
            }
        };
        Self(text.split_whitespace().map(term).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn matches(&self, name: &[u16]) -> bool {
        self.0.iter().all(|term| match term {
            Term::Part(part) => contains(name, part),
            Term::Pattern(pattern) => fits(name, pattern),
        })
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

/// A search that runs in the background until it is dropped.
pub struct Search {
    stop: Arc<AtomicBool>,
    /// Folders looked at so far.
    pub folders: Arc<AtomicU64>,
    pub running: bool,
}

/// How often results are handed over. More often would only sort the list again.
const EVERY: Duration = Duration::from_millis(80);

impl Search {
    pub fn start(root: PathBuf, text: &str, turn: u64, post: Post) -> Self {
        let search = Self {
            stop: Arc::default(),
            folders: Arc::default(),
            running: true,
        };
        let (stop, folders) = (search.stop.clone(), search.folders.clone());
        let query = Query::new(text);
        thread::spawn(move || {
            let found = Mutex::new((Listing::default(), Instant::now()));
            walk::walk(&root, &stop, &folders, &|folder, raw| {
                if !query.matches(raw.name) {
                    return;
                }
                let mut found = found.lock().unwrap();
                found.0.enter(folder);
                found.0.push(raw);
                if found.1.elapsed() > EVERY {
                    let mut batch = std::mem::take(&mut found.0);
                    found.1 = Instant::now();
                    drop(found);
                    sort::by_name(&mut batch);
                    post.send(Event::Found {
                        turn,
                        batch,
                        done: false,
                    });
                }
            });
            let batch = found.into_inner().unwrap().0;
            post.send(Event::Found {
                turn,
                batch,
                done: true,
            });
        });
        search
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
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
}
