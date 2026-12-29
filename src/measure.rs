//! Adds up what is in folders.

use crate::{
    index::{Index, Top},
    listing::Raw,
};
use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

/// Folders in the same one, whose sizes are wanted.
#[derive(Default)]
pub struct Folders {
    around: PathBuf,
    numbers: HashMap<OsString, u32>,
}

impl Folders {
    pub fn new(around: PathBuf, names: Vec<OsString>) -> Self {
        Self {
            around,
            numbers: names.into_iter().zip(0..).collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.numbers.len()
    }

    /// Which of them this path is in, or is itself.
    fn number(&self, path: &Path) -> Option<u32> {
        let below = path.strip_prefix(&self.around).ok()?;
        self.numbers
            .get(below.components().next()?.as_os_str())
            .copied()
    }
}

/// What one thread has added up.
pub struct Sums<'a> {
    folders: &'a Folders,
    /// All threads together.
    totals: &'a [AtomicU64],
    own: HashMap<u32, u64>,
    /// The folder that was looked at last, and which one it belongs to.
    read: (PathBuf, Option<u32>),
    /// The same in the index, for the folder around the last one.
    known: Option<(u32, Option<u32>)>,
}

impl<'a> Sums<'a> {
    pub fn new(folders: &'a Folders, totals: &'a [AtomicU64]) -> Self {
        Self {
            folders,
            totals,
            own: HashMap::new(),
            read: Default::default(),
            known: None,
        }
    }

    pub fn read(&mut self, folder: &Path, raw: &Raw) {
        if self.read.0 != folder {
            self.read = (folder.into(), self.folders.number(folder));
        }
        if let Some(number) = self.read.1
            && !raw.is_folder()
        {
            *self.own.entry(number).or_default() += raw.size;
        }
    }

    pub fn known(&mut self, index: &Index, at: u32, top: &Top) {
        let folder = index.folder(at);
        let files = index.items(&folder).iter().skip(folder.children as usize);
        let size: u64 = files.map(|file| file.size).sum();
        if size > 0
            && let Some(number) = self.number(index, at, top)
        {
            *self.own.entry(number).or_default() += size;
        }
    }

    /// Which one a folder of the index belongs to.
    fn number(&mut self, index: &Index, at: u32, top: &Top) -> Option<u32> {
        if at == top.at {
            return self.folders.number(&top.path);
        }
        let around = index.folder(at).parent;
        if let Some((last, number)) = self.known
            && last == around
            && last != top.at
        {
            return number;
        }
        // Only the names right below the wanted folder matter.
        let mut below = at;
        while below != top.at && index.folder(below).parent != top.at {
            below = index.folder(below).parent;
        }
        let number = if top.path == self.folders.around {
            self.folders.numbers.get(&index.own_name(below)).copied()
        } else {
            self.folders.number(&top.path)
        };
        self.known = Some((around, number));
        number
    }

    pub fn pass_on(&mut self) {
        for (number, size) in self.own.drain() {
            self.totals[number as usize].fetch_add(size, Relaxed);
        }
    }
}
