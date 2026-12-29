#![windows_subsystem = "windows"]

mod archive;
mod clipboard;
mod content;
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
mod walk;
mod wipe;

use places::Place;
use std::{
    io,
    path::{Path, PathBuf},
};
use windows::{Win32::System::Environment::ExpandEnvironmentStringsW, core::HSTRING};

fn main() {
    let settings = settings::Settings::load();
    loc::set_language(settings.language);
    let argument = std::env::args().nth(1).unwrap_or_default();
    let takeover = takeover::Takeover::default();
    match argument.as_str() {
        // Without a window, for setting up a PC with a script. The menu does the same.
        "--set-default" => std::process::exit(takeover.turn_on().is_err() as i32),
        "--remove" => return takeover.turn_off(),
        _ => {}
    }
    ui::run(target(&argument), settings);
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
    fn variables_are_replaced() {
        let windows = std::env::var("SystemRoot").unwrap();
        assert_eq!(expand(r"%SystemRoot%\x"), format!(r"{windows}\x"));
    }
}
