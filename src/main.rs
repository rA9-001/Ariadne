#![windows_subsystem = "windows"]

mod archive;
mod clipboard;
mod content;
mod days;
mod drag;
mod event;
mod folder;
mod format;
mod gfx;
mod icons;
mod index;
mod listing;
mod loc;
mod mark;
mod measure;
mod network;
mod ops;
mod pack;
mod places;
mod query;
mod recycle;
mod registry;
mod search;
mod settings;
mod shell;
mod sort;
#[cfg(test)]
mod speed;
mod takeover;
mod theme;
mod ui;
mod unpack;
mod update;
mod walk;
mod wipe;

use places::Place;
use settings::Tabs;
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};
use windows::{Win32::System::Environment::ExpandEnvironmentStringsW, core::HSTRING};

fn main() {
    let settings = settings::Settings::load();
    loc::set_language(settings.language);
    let mut arguments = std::env::args_os().skip(1);
    let argument = arguments.next().unwrap_or_default();
    let argument = argument.to_string_lossy();
    let takeover = takeover::Takeover::default();
    match &*argument {
        // Without a window, for setting up a PC with a script. The menu does the same.
        "--set-default" => std::process::exit(takeover.turn_on().is_err() as i32),
        "--remove" => return takeover.turn_off(),
        _ => {}
    }
    let start = again(&argument, arguments).unwrap_or_else(|| {
        target(&argument).map_or(Start::Main, |(folder, file)| Start::Folder(folder, file))
    });
    ui::run(start, settings);
}

/// What a window begins with.
enum Start {
    /// Where the last window was, or else all drives.
    Main,
    /// A folder that somebody asked for, and maybe what to select in it.
    Folder(PathBuf, Option<PathBuf>),
    /// The tabs of a window that had to end for an update, and whether it was the main one.
    Again(Tabs, bool),
}

/// How a window says that another one takes its place: its tabs, and which one is in front.
const AGAIN: &str = "--tabs";
const AGAIN_MAIN: &str = "--main-tabs";

fn again(word: &str, mut rest: impl Iterator<Item = OsString>) -> Option<Start> {
    if ![AGAIN, AGAIN_MAIN].contains(&word) {
        return None;
    }
    let active = rest.next()?.to_str()?.parse().ok()?;
    let paths: Vec<_> = rest
        .map(|path| clean(Path::new(""), &path.to_string_lossy()))
        .collect();
    (!paths.is_empty()).then_some(Start::Again(Tabs { paths, active }, word == AGAIN_MAIN))
}

/// The other direction: the arguments for a new window with these tabs.
fn as_before(tabs: &Tabs, is_main: bool) -> String {
    let word = if is_main { AGAIN_MAIN } else { AGAIN };
    let mut line = format!("{word} {}", tabs.active);
    for path in &tabs.paths {
        let path = path.to_string_lossy();
        // A single one before the quote would be part of the path.
        let end = if path.ends_with('\\') { "\\" } else { "" };
        line.push_str(&format!(" \"{path}{end}\""));
    }
    line
}

/// The folder to open, and what to select in it.
fn target(argument: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    // The Windows Explorer takes "/select,C:\file", and other programs expect that.
    let select = argument
        .get(..8)
        .is_some_and(|start| start.eq_ignore_ascii_case("/select,"));
    let path = if select { &argument[8..] } else { argument };
    // Windows writes a drive as "C:\", and the last two characters of that become one quote.
    let path = path.trim_matches('"');
    if path.is_empty() {
        return None;
    }
    let path = clean(&std::env::current_dir().unwrap_or_default(), path);
    if !select && (!path.is_file() || Place::of(&path) == Place::Archive) {
        return Some((path, None));
    }
    Some((path.parent()?.to_path_buf(), Some(path)))
}

/// A complete path without "." and "..", as it was meant from within `base`.
fn clean(base: &Path, text: &str) -> PathBuf {
    if let Some(place) = places::special(text) {
        return place;
    }
    let text = text.replace('/', "\\");
    if let Some(name) = network::server(Path::new(&text)) {
        return format!(r"\\{name}").into();
    }
    // "C:" alone would be whatever folder was last used on that drive.
    let is_drive = text.len() == 2 && text.ends_with(':');
    let path = if is_drive {
        format!("{text}\\").into()
    } else {
        base.join(&text)
    };
    let path = std::path::absolute(&path).unwrap_or(path);
    // Without this, "C:\Users\" and "C:\Users" would be two folders.
    listing::long(path.components().collect())
}

/// Replaces `%NAME%` with the value of that variable.
fn expand(text: &str) -> String {
    let text = HSTRING::from(text);
    let mut buffer = vec![0u16; 32_768];
    let length = unsafe { ExpandEnvironmentStringsW(&text, Some(&mut buffer)) } as usize;
    String::from_utf16_lossy(&buffer[..length.saturating_sub(1).min(buffer.len())])
}

/// What Windows says about an error, without the number Rust adds.
fn explain(error: &io::Error) -> String {
    let Some(code) = error.raw_os_error() else {
        return error.to_string();
    };
    let known = windows::Win32::Foundation::WIN32_ERROR(code as u32)
        .to_hresult()
        .message();
    if known.is_empty() {
        error.to_string()
    } else {
        known
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_understood_the_way_they_are_written() {
        let base = Path::new(r"C:\Windows");
        assert_eq!(clean(base, "System32"), Path::new(r"C:\Windows\System32"));
        assert_eq!(clean(base, r"..\Users\"), Path::new(r"C:\Users"));
        assert_eq!(clean(base, "C:"), Path::new(r"C:\"));
        assert_eq!(clean(base, "c:/users/x"), Path::new(r"c:\users\x"));
        assert_eq!(
            clean(base, r"\\nas\films\new\"),
            Path::new(r"\\nas\films\new")
        );
        assert_eq!(clean(base, "C:/Users/").as_os_str(), r"C:\Users");
        assert_eq!(clean(base, r"\\nas\").as_os_str(), r"\\nas");
        assert_eq!(clean(base, "//nas").as_os_str(), r"\\nas");
        let films = clean(base, r"\\nas\films\");
        assert_eq!(places::parent(&films), Some(r"\\nas".into()));
        let bin = Path::new(places::RECYCLE_BIN);
        assert_eq!(clean(base, "shell:recyclebinfolder"), bin);
        assert_eq!(clean(base, places::RECYCLE_BIN), bin);
    }

    #[test]
    fn windows_passes_drives_and_files_in_its_own_way() {
        assert_eq!(target(""), None);
        assert_eq!(target("C:\""), Some((r"C:\".into(), None)));
        assert_eq!(target(r"C:\Windows"), Some((r"C:\Windows".into(), None)));
        let file = PathBuf::from(r"C:\Windows\explorer.exe");
        let expected = Some((r"C:\Windows".into(), Some(file.clone())));
        assert_eq!(target(r"C:\Windows\explorer.exe"), expected);
        assert_eq!(target(r"/select,C:\Windows\explorer.exe"), expected);
        assert_eq!(target(r#"/select,"C:\Windows\explorer.exe""#), expected);
    }

    #[test]
    fn tabs_come_back_after_an_update() {
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::{Foundation::*, UI::Shell::CommandLineToArgvW};
        let paths = [
            r"C:\",
            r"C:\Two words\ä 日本",
            r"\\nas\films",
            r"\\nas",
            r"C:\a.zip\in it",
            places::COMPUTER,
            places::RECYCLE_BIN,
        ];
        let paths = paths.map(PathBuf::from).to_vec();
        let tabs = Tabs { paths, active: 3 };
        for is_main in [true, false] {
            let line = HSTRING::from(format!("ariadne.exe {}", as_before(&tabs, is_main)));
            let mut arguments = Vec::new();
            unsafe {
                let mut count = 0;
                let all = CommandLineToArgvW(&line, &mut count);
                for i in 1..count as usize {
                    arguments.push(OsString::from_wide((*all.add(i)).as_wide()));
                }
                LocalFree(Some(HLOCAL(all.cast())));
            }
            let mut arguments = arguments.into_iter();
            let word = arguments.next().unwrap().into_string().unwrap();
            let Some(Start::Again(again, was_main)) = again(&word, arguments) else {
                panic!("{line}");
            };
            assert_eq!((again, was_main), (tabs.clone(), is_main));
        }
        // Without any, it starts like always.
        assert!(again(AGAIN, ["0".into()].into_iter()).is_none());
        assert!(again(AGAIN, ["x".into(), r"C:\".into()].into_iter()).is_none());
        assert!(again(r"C:\", std::iter::empty()).is_none());
    }

    #[test]
    fn variables_are_replaced() {
        let windows = std::env::var("SystemRoot").unwrap();
        assert_eq!(expand(r"%SystemRoot%\x"), format!(r"{windows}\x"));
    }
}
