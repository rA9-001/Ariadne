//! Finds words inside files: in everything that is plain text, whatever its encoding, and in the
//! documents of Office and its relatives, which are ZIP files with text in them.

use crate::{
    archive::{self, Archive},
    listing::{Raw, verbatim},
    query::{self, Places},
};
use std::{
    fs::File,
    io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};
use windows::{
    Win32::{Globalization::*, Storage::FileSystem::*},
    core::PCSTR,
};

/// How much of a file is looked at together.
const BLOCK: usize = 1 << 20;
/// No text in a document is larger than this. A few bytes can be packed that would fill the memory.
const MOST: usize = 64 << 20;

/// ZIP files with text in them.
const DOCUMENTS: [&str; 14] = [
    "docx", "docm", "dotx", "xlsx", "xlsm", "xltx", "pptx", "pptm", "ppsx", "odt", "ods", "odp",
    "odg", "epub",
];

/// What certainly has no text in it that could be found, so that it need not be opened.
const OTHERS: [&str; 62] = [
    "exe", "dll", "sys", "mui", "ocx", "drv", "pyd", "pyc", "so", "lib", "obj", "o", "a", "pdb",
    "rlib", "rmeta", "class", "jar", "msi", "cab", "cat", "zip", "7z", "rar", "gz", "xz", "zst",
    "iso", "vhdx", "jpg", "jpeg", "png", "gif", "bmp", "ico", "webp", "heic", "avif", "tif",
    "tiff", "psd", "dds", "mp3", "m4a", "aac", "ogg", "opus", "wav", "flac", "wma", "mp4", "m4v",
    "mkv", "avi", "mov", "wmv", "webm", "ttf", "otf", "woff", "woff2", "pdf",
];

fn is_one_of(name: &[u16], endings: &[&str]) -> bool {
    let Some(dot) = name.iter().rposition(|&c| c == b'.' as u16) else {
        return false;
    };
    let ending = &name[dot + 1..];
    endings.iter().any(|other| {
        let letters = ending.iter().map(|&letter| query::lower(letter));
        other.len() == ending.len() && letters.eq(other.encode_utf16())
    })
}

/// Whether it can have any text in it, as far as that can be told from outside.
pub fn is_worth_it(raw: &Raw) -> bool {
    // Reading one that is only in the cloud would download it.
    let away = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    let is_here = raw.attributes & away.0 == 0;
    is_here && !raw.is_folder() && raw.size > 0 && !is_one_of(raw.name, &OTHERS)
}

/// Something that is looked for, in upper or lower case.
pub struct Words {
    letters: Vec<u16>,
    /// The ways in which each character can be written in a file.
    ways: Vec<Vec<Vec<u8>>>,
    /// The longest part in plain letters, which is found fast, and how many characters are in front.
    plain: Vec<u8>,
    before: usize,
}

impl Words {
    pub fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let (mut plain, mut before, mut start) = (Vec::new(), 0, 0);
        for part in chars.split_inclusive(|c| !c.is_ascii()) {
            let own = part.iter().filter(|c| c.is_ascii());
            let own: Vec<u8> = own.map(|c| c.to_ascii_lowercase() as u8).collect();
            if own.len() > plain.len() {
                (plain, before) = (own, start);
            }
            start += part.len();
        }
        Self {
            letters: text.encode_utf16().map(query::lower).collect(),
            ways: chars.into_iter().map(ways).collect(),
            plain,
            before,
        }
    }

    /// The most bytes this can take in a file.
    fn longest(&self) -> usize {
        let longest = |ways: &Vec<Vec<u8>>| ways.iter().map(Vec::len).max();
        let bytes: usize = self.ways.iter().filter_map(longest).sum();
        bytes.max(self.letters.len() * 2)
    }

    /// In a text with one byte for each plain letter.
    fn is_in(&self, text: &[u8]) -> bool {
        if self.plain.is_empty() {
            return (0..text.len()).any(|at| follows(&self.ways, &text[at..]));
        }
        let (before, after) = self.ways.split_at(self.before);
        let after = &after[self.plain.len()..];
        let (mut places, mut from) = (Places::new(text, &self.plain), 0);
        while let Some(place) = places.next(from) {
            if follows(after, &text[place + self.plain.len()..]) && precedes(before, &text[..place])
            {
                return true;
            }
            from = place + 1;
        }
        false
    }

    /// In a text with two bytes for each letter.
    fn is_in_wide(&self, text: &[u16]) -> bool {
        if self.plain.len() == self.letters.len() {
            return Places::new(text, &self.plain).next(0).is_some();
        }
        query::contains(text, &self.letters)
    }
}

/// How a character can be written: large or small, in UTF-8 or the way Windows did before that.
fn ways(c: char) -> Vec<Vec<u8>> {
    let only = |mut other: Box<dyn Iterator<Item = char>>| {
        let first = other.next();
        first.filter(|_| other.next().is_none())
    };
    let small = only(Box::new(c.to_lowercase()));
    let large = only(Box::new(c.to_uppercase()));
    let mut ways: Vec<Vec<u8>> = Vec::new();
    for c in [Some(c), small, large].into_iter().flatten() {
        for way in [Some(c.to_string().into_bytes()), old(c)]
            .into_iter()
            .flatten()
        {
            if !ways.contains(&way) {
                ways.push(way);
            }
        }
    }
    ways
}

/// The way of the region that is set in Windows, if it knows this character.
fn old(c: char) -> Option<Vec<u8>> {
    let (mut wide, mut bytes, mut lost) = ([0; 2], [0; 8], Default::default());
    if unsafe { GetACP() } == CP_UTF8 {
        return None;
    }
    let wide = c.encode_utf16(&mut wide);
    let (flags, none, lost_at) = (WC_NO_BEST_FIT_CHARS, PCSTR::null(), Some(&raw mut lost));
    let length =
        unsafe { WideCharToMultiByte(CP_ACP, flags, wide, Some(&mut bytes), none, lost_at) };
    (length > 0 && !lost.as_bool()).then(|| bytes[..length as usize].to_vec())
}

fn follows(ways: &[Vec<Vec<u8>>], mut text: &[u8]) -> bool {
    ways.iter().all(|ways| {
        let rest = ways.iter().find_map(|way| text.strip_prefix(&way[..]));
        rest.map(|rest| text = rest).is_some()
    })
}

fn precedes(ways: &[Vec<Vec<u8>>], mut text: &[u8]) -> bool {
    ways.iter().rev().all(|ways| {
        let rest = ways.iter().find_map(|way| text.strip_suffix(&way[..]));
        rest.map(|rest| text = rest).is_some()
    })
}

/// How text is written in a file.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Narrow,
    Wide,
    /// The same, with the bytes the other way round.
    Swapped,
    /// Documents of Word from before 2007 and mails of Outlook have text of both kinds.
    Both,
}

impl Kind {
    /// `None` is for a file that is not text.
    fn of(start: &[u8]) -> Option<Self> {
        let start = &start[..start.len().min(4096)];
        match start {
            [0xFF, 0xFE, ..] => return Some(Self::Wide),
            [0xFE, 0xFF, ..] => return Some(Self::Swapped),
            [0xD0, 0xCF, 0x11, 0xE0, ..] => return Some(Self::Both),
            _ => {}
        }
        if !start.contains(&0) {
            return Some(Self::Narrow);
        }
        // Text in plain letters, without a mark in front that would say so.
        let (pairs, _) = start.as_chunks::<2>();
        let pairs = &pairs[..pairs.len().min(16)];
        let is_plain = |pair: &[u8; 2]| matches!(pair, [9..=126, 0]);
        (pairs.len() > 3 && pairs.iter().all(is_plain)).then_some(Self::Wide)
    }
}

/// Looks into files, one after the other.
pub struct Reader<'a> {
    words: &'a [Words],
    missing: Vec<&'a Words>,
    stop: &'a AtomicBool,
    room: Vec<u8>,
    wide: Vec<u16>,
}

impl<'a> Reader<'a> {
    pub fn new(words: &'a [Words], stop: &'a AtomicBool) -> Self {
        Self {
            words,
            missing: Vec::new(),
            stop,
            room: Vec::new(),
            wide: Vec::new(),
        }
    }

    /// Whether everything that is looked for is in this file.
    pub fn file(&mut self, path: &Path, name: &[u16]) -> io::Result<bool> {
        self.missing = self.words.iter().collect();
        if is_one_of(name, &DOCUMENTS) {
            let archive = Archive::once(path)?;
            for number in archive.texts() {
                if self.missing.is_empty() || self.stop.load(Relaxed) {
                    break;
                }
                let text = plain(&archive.load(number, MOST)?);
                self.look(&text, Kind::Narrow);
            }
            return Ok(self.missing.is_empty());
        }
        let file = File::open(verbatim(path).to_os_string())?;
        // Words can begin in one block and end in the next.
        let more = self.words.iter().map(Words::longest).max().unwrap_or(0) * 2;
        let mut room = std::mem::take(&mut self.room);
        room.resize(BLOCK + more, 0);
        let (mut at, mut kept, mut kind) = (0, 0, None);
        while !self.missing.is_empty() && !self.stop.load(Relaxed) {
            let read = archive::read_at(&file, &mut room[kept..], at)?;
            at += read as u64;
            let text = &room[..kept + read];
            kind = kind.or_else(|| Kind::of(text));
            let Some(kind) = kind else {
                break;
            };
            self.look(text, kind);
            let is_all = kept + read < room.len();
            if is_all {
                break;
            }
            room.copy_within(BLOCK.., 0);
            kept = more;
        }
        self.room = room;
        Ok(self.missing.is_empty())
    }

    /// The same for one that is packed.
    pub fn packed(&mut self, archive: &Archive, number: u32) -> io::Result<bool> {
        self.missing = self.words.iter().collect();
        let text = archive.load(number, MOST)?;
        if let Some(kind) = Kind::of(&text) {
            self.look(&text, kind);
        }
        Ok(self.missing.is_empty())
    }

    /// Crosses out what is in this text.
    fn look(&mut self, text: &[u8], kind: Kind) {
        if kind != Kind::Wide && kind != Kind::Swapped {
            self.missing.retain(|words| !words.is_in(text));
        }
        if kind != Kind::Narrow {
            let letter = match kind {
                Kind::Swapped => u16::from_be_bytes,
                _ => u16::from_le_bytes,
            };
            self.wide.clear();
            let (pairs, _) = text.as_chunks::<2>();
            self.wide.extend(pairs.iter().map(|&pair| letter(pair)));
            self.missing.retain(|words| !words.is_in_wide(&self.wide));
        }
    }
}

/// Paragraphs, cells and the like, in the languages of Microsoft, of LibreOffice and of the web.
const BREAKS: [&[u8]; 24] = [
    b"p",
    b"h",
    b"h1",
    b"h2",
    b"h3",
    b"h4",
    b"h5",
    b"h6",
    b"br",
    b"cr",
    b"tab",
    b"s",
    b"c",
    b"si",
    b"row",
    b"tr",
    b"td",
    b"th",
    b"li",
    b"div",
    b"title",
    b"dt",
    b"dd",
    b"line-break",
];

/// What somebody reads of XML or HTML.
fn plain(mut text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() / 4);
    // A cell of Excel can have the number of a text in place of the text.
    let mut is_number = false;
    while let Some(&first) = text.first() {
        let end = match first {
            b'<' => text.iter().position(|&c| c == b'>').map(|at| at + 1),
            b'&' => text
                .iter()
                .take(12)
                .position(|&c| c == b';')
                .map(|at| at + 1),
            _ => text.iter().position(|c| b"<&".contains(c)),
        };
        // Without an end, it is what it looks like.
        let (piece, rest) = text.split_at(end.unwrap_or(text.len()));
        text = rest;
        match (first, end) {
            (b'<', Some(_)) => {
                let mut name = piece[1..].split(|c| b" />\t\r\n".contains(c));
                let name = name.find(|part| !part.is_empty());
                let name = name.unwrap_or_default();
                let own = name.rsplit(|&c| c == b':').next().unwrap_or_default();
                if own == b"c" {
                    is_number = piece.windows(6).any(|part| part == b" t=\"s\"");
                }
                // A word can go on behind everything else.
                if BREAKS.contains(&own) && out.last().is_some_and(|&last| last != b' ') {
                    out.push(b' ');
                }
            }
            (b'&', Some(_)) => {
                let name = str::from_utf8(&piece[1..piece.len() - 1]).unwrap_or_default();
                let number = || match name.strip_prefix('#')?.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => name[1..].parse().ok(),
                };
                let letter = match name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    _ => number().and_then(char::from_u32),
                };
                let mut room = [0; 4];
                let letter = letter.map(|c| c.encode_utf8(&mut room).as_bytes());
                out.extend_from_slice(letter.unwrap_or(piece));
            }
            _ if is_number => {}
            _ => out.extend_from_slice(piece),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn is_in(text: &[u8], words: &[&str]) -> bool {
        let folder = std::env::temp_dir().join("ariadne-content");
        fs::create_dir_all(&folder).unwrap();
        let name = format!("{:?}.txt", std::thread::current().id()).replace(['(', ')'], "");
        let path = folder.join(name);
        fs::write(&path, text).unwrap();
        let words: Vec<Words> = words.iter().map(|word| Words::new(word)).collect();
        let stop = AtomicBool::new(false);
        let found = Reader::new(&words, &stop).file(&path, &[]).unwrap();
        fs::remove_file(path).unwrap();
        found
    }

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn text_is_found_however_it_is_written() {
        let text = "Die Größe der Äpfel in Übersee – 日本 Rechnung";
        let old = b"Die Gr\xF6\xDFe der \xC4pfel in \xDCbersee";
        let marked = [&[0xFF, 0xFE][..], &wide(text)].concat();
        let swapped: Vec<u8> = marked.chunks(2).flat_map(|c| [c[1], c[0]]).collect();
        for word in [
            "größe", "GRÖSSE", "äpfel", "Äpfel", "in ü", "ö", "rechnung", "日本 r",
        ] {
            let there = word != "GRÖSSE";
            assert_eq!(is_in(text.as_bytes(), &[word]), there, "{word}");
            assert_eq!(is_in(&marked, &[word]), there, "{word}");
            assert_eq!(is_in(&swapped, &[word]), there, "{word}");
            if !word.contains(['日', 'r']) {
                assert_eq!(is_in(old, &[word]), there, "{word}");
            }
        }
        assert!(is_in(&wide("no mark in front"), &["mark IN"]));
        assert!(is_in(text.as_bytes(), &["rechnung", "die"]));
        assert!(!is_in(text.as_bytes(), &["rechnung", "das"]));
        assert!(!is_in(b"", &["a"]));
        // What is not text is passed over, except for old documents.
        assert!(!is_in(b"\x01\0\0\0\x02Rechnung", &["rechnung"]));
        let document = [b"\xD0\xCF\x11\xE0\0\0\0\0Rechnung", &wide("Müller")[..]].concat();
        assert!(is_in(&document, &["rechnung", "müller"]));
    }

    #[test]
    fn nothing_is_missed_between_two_blocks() {
        for word in ["needle", "nädel", "日本語"] {
            for shift in -12..12isize {
                let at = (BLOCK as isize + shift) as usize;
                let text = [&vec![b'.'; at][..], word.as_bytes(), b"..."].concat();
                assert!(is_in(&text, &[word]), "{word} {shift}");
                let text = [".".repeat(at / 2).as_str(), word, "..."].concat();
                assert!(is_in(&wide(&text), &[word]), "{word} {shift}");
            }
            // The first of the overlapping parts is at the end of a block, but not alone.
            let text = [&vec![b'.'; BLOCK * 3][..], word.as_bytes()].concat();
            assert!(is_in(&text, &[word]));
        }
    }

    #[test]
    fn documents_are_read_the_way_people_see_them() {
        let text = |xml: &str| String::from_utf8(plain(xml.as_bytes())).unwrap();
        assert_eq!(
            text(
                r#"<w:p a="no"><w:r><w:t>Rech</w:t></w:r><w:r><w:rPr/><w:t>nung</w:t></w:r></w:p><w:p>2</w:p>"#
            ),
            "Rechnung 2 "
        );
        assert_eq!(text("a &amp; b &#228;&#xE4; &what; &"), "a & b ää &what; &");
        assert_eq!(
            text(r#"<c r="A1" t="s"><v>4711</v></c><c r="A2"><v>12</v></c>"#).trim(),
            "12"
        );
        assert_eq!(text("a < b"), "a < b");
    }

    #[test]
    fn what_cannot_be_read_is_not_opened() {
        let is = |name: &str, attributes, size| {
            let name: Vec<u16> = name.encode_utf16().collect();
            is_worth_it(&Raw::new(&name, attributes, size, 0))
        };
        assert!(is("a.txt", 0, 1) && is("a", 0, 1) && is("exe", 0, 1) && is("a.docx", 0, 1));
        assert!(!is("a.EXE", 0, 1) && !is("a.txt", 0, 0) && !is("a.txt", 16, 1));
        // It would be downloaded.
        assert!(!is("a.txt", FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0, 1));
    }
}
