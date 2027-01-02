//! Menus, dialogs and dragging: everything that keeps the user busy while the window goes on
//! handling messages.

use super::{input::is_held, with};
use crate::{
    archive, clipboard, drag, format,
    loc::{self, Key, Language, t, tf},
    ops::Job,
    places::{self, Place},
    settings::{Settings, Tabs},
    shell::{self, Chosen, Entry, Target},
    takeover::Takeover,
    update::{self, Release},
};
use std::path::PathBuf;
use windows::{
    Win32::{
        Foundation::*,
        UI::{Input::KeyboardAndMouse::VK_SHIFT, WindowsAndMessaging::*},
    },
    core::HSTRING,
};

pub enum Later {
    /// The menu for what is selected.
    FileMenu(POINT),
    /// The menu for the folder itself.
    FolderMenu(POINT),
    /// The menu for a drive, or for a folder that is not in the list.
    PlaceMenu(PathBuf, POINT),
    AppMenu(POINT),
    /// What else than a name can be looked for.
    Conditions(POINT),
    /// The menu for the recycle bin as a place.
    BinMenu(POINT),
    /// The menu for what is in it.
    DeletedMenu(POINT),
    /// The menu for what is in a ZIP file.
    PackedMenu(POINT),
    EmptyBin,
    /// Asks before these files in the recycle bin are gone for good. The second list says where
    /// they were.
    Purge(Vec<PathBuf>, Vec<PathBuf>),
    Drag(Vec<PathBuf>),
    Properties(Vec<PathBuf>),
    ShellPaste(PathBuf),
    /// Something from the path field that is not a path.
    Run(String, PathBuf),
    NewWindow(PathBuf),
    /// Asks whether this version is to be installed.
    Update(Release),
    /// Opens a window with these arguments instead of this one.
    Restart(String),
    Minimise,
    /// Gives the focused file a name.
    Rename,
    Close,
}

pub fn run(later: Later) {
    let Some(window) = with(|app| app.window) else {
        return;
    };
    let result = match later {
        Later::FileMenu(at) => file_menu(window, at),
        Later::FolderMenu(at) => folder_menu(window, at),
        Later::PlaceMenu(path, at) => place_menu(window, path, at),
        Later::AppMenu(at) => {
            app_menu(window, at);
            Ok(())
        }
        Later::Conditions(at) => {
            conditions_menu(window, at);
            Ok(())
        }
        Later::BinMenu(at) => {
            let entries = [Entry::new(t(Key::Open)), Entry::new(t(Key::EmptyBin))];
            match shell::own_menu(window, at, &entries) {
                Some(0) => drop(with(|app| app.go(places::RECYCLE_BIN.into()))),
                Some(_) => empty_bin(window),
                None => {}
            }
            Ok(())
        }
        Later::DeletedMenu(at) => {
            deleted_menu(window, at);
            Ok(())
        }
        Later::PackedMenu(at) => {
            packed_menu(window, at);
            Ok(())
        }
        Later::EmptyBin => {
            empty_bin(window);
            Ok(())
        }
        Later::Purge(places, names) => {
            purge(window, places, &names);
            Ok(())
        }
        Later::Drag(paths) => {
            drag::start(window, &paths);
            Ok(())
        }
        Later::Properties(paths) => shell::invoke(window, Target::Files(paths), "properties"),
        Later::ShellPaste(path) => shell::invoke(window, Target::Inside(path), "paste"),
        Later::Run(what, folder) => shell::run(&HSTRING::from(what), None, Some(&folder)),
        Later::NewWindow(path) => match std::env::current_exe() {
            Ok(exe) => {
                let path = format!("\"{}\"", path.display());
                shell::run(&HSTRING::from(exe.as_path()), Some(&path), None)
            }
            Err(_) => Ok(()),
        },
        Later::Update(release) => {
            offer(window, release);
            Ok(())
        }
        Later::Restart(arguments) => {
            let exe = std::env::current_exe().unwrap_or_default();
            let started = shell::run(&HSTRING::from(exe.as_path()), Some(&arguments), None);
            if started.is_ok() {
                with(|app| app.later.push(Later::Close));
            }
            started
        }
        Later::Minimise => {
            let _ = unsafe { ShowWindow(window, SW_MINIMIZE) };
            Ok(())
        }
        Later::Rename => {
            with(|app| app.rename());
            Ok(())
        }
        Later::Close => unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) },
    };
    if let Err(error) = result
        && error.code() != ERROR_CANCELLED.to_hresult()
    {
        with(|app| app.say(tf(Key::Failed, &[&error.message()])));
    }
}

/// The entries for these texts.
fn entries(keys: &[Key]) -> Vec<Entry<'static>> {
    keys.iter().map(|&key| Entry::new(t(key))).collect()
}

fn file_menu(window: HWND, at: POINT) -> windows::core::Result<()> {
    let Some((paths, keys)) = with(|app| {
        let tab = app.tab();
        let paths = tab.selection();
        let mut keys = Vec::new();
        let selected = |test: &dyn Fn(usize) -> bool| tab.view.selection().all(test);
        if paths.len() == 1 && selected(&|i| tab.opens_here(i)) {
            keys.push(Key::OpenInNewTab);
            keys.extend(app.pinning(&paths[0]));
        }
        let is_archive = |i: usize| {
            !tab.listing.entries[i].is_folder() && archive::has_ending(&tab.listing.path(i))
        };
        keys.extend(selected(&is_archive).then_some(Key::Unpack));
        keys.extend(tab.has_files().then_some(Key::Pack));
        keys.extend(tab.search.is_some().then_some(Key::OpenContaining));
        keys.push(Key::CopyPath);
        (paths, keys)
    }) else {
        return Ok(());
    };
    if paths.is_empty() {
        return Ok(());
    }
    let chosen = shell::menu(window, at, Target::Files(paths.clone()), &entries(&keys))?;
    let first = paths[0].clone();
    with(|app| match chosen {
        Chosen::Own(i) => match keys[i] {
            Key::OpenInNewTab => app.open_tab(first, true),
            Key::OpenContaining => app.reveal_file(first),
            Key::Unpack => paths
                .into_iter()
                .map(Job::Unpack)
                .for_each(|job| app.start(job)),
            Key::Pack => app.pack(paths),
            key @ (Key::Pin | Key::Unpin) => app.pin(first, key == Key::Pin),
            _ => app.copy_paths(&paths),
        },
        Chosen::Verb(verb) => match verb.as_str() {
            "open" => app.open(),
            "opennewwindow" => app.later.push(Later::NewWindow(first)),
            "rename" => app.rename(),
            "cut" => app.copy(true),
            "copy" => app.copy(false),
            "delete" => app.delete(is_held(VK_SHIFT)),
            // Into the folder that was clicked, not into the one it is in.
            _ => app.later.push(Later::ShellPaste(first)),
        },
        Chosen::Done | Chosen::Nothing => {}
    });
    Ok(())
}

fn packed_menu(window: HWND, at: POINT) {
    let Some((paths, keys)) = with(|app| {
        let tab = app.tab();
        let paths = tab.selection();
        let keys = if paths.is_empty() {
            vec![Key::UnpackAll, Key::CopyPath]
        } else {
            let mut keys = vec![Key::Open];
            let mut selected = tab.view.selection();
            if paths.len() == 1 && selected.all(|i| tab.opens_here(i)) {
                keys.push(Key::OpenInNewTab);
            }
            keys.extend(tab.search.is_some().then_some(Key::OpenContaining));
            keys.extend([Key::Copy, Key::CopyPath]);
            keys
        };
        (paths, keys)
    }) else {
        return;
    };
    let chosen = shell::own_menu(window, at, &entries(&keys));
    with(|app| {
        let first = || paths[0].clone();
        match chosen.map(|i| keys[i]) {
            Some(Key::UnpackAll) => app.unpack(),
            Some(Key::Open) => app.open(),
            Some(Key::OpenInNewTab) => app.open_tab(first(), true),
            Some(Key::OpenContaining) => app.reveal_file(first()),
            Some(Key::Copy) => app.copy(false),
            Some(_) if paths.is_empty() => app.copy_paths(&[app.tab().path.clone()]),
            Some(_) => app.copy_paths(&paths),
            None => {}
        }
    });
}

fn empty_bin(window: HWND) {
    if sure(window, Key::EmptyBin, t(Key::DeleteAll).into()) {
        with(|app| app.purge(None));
    }
}

/// Asks before something is gone for good.
fn sure(window: HWND, title: Key, text: String) -> bool {
    let (text, title) = (HSTRING::from(text), HSTRING::from(t(title)));
    let style = MB_OKCANCEL | MB_ICONWARNING;
    unsafe { MessageBoxW(Some(window), &text, &title, style) == IDOK }
}

fn deleted_menu(window: HWND, at: POINT) {
    let Some((selected, any, undo, redo)) = with(|app| {
        let view = &app.tab().view;
        let (undo, redo) = (!app.undo.is_empty(), !app.redo.is_empty());
        (view.count() > 0, view.len() > 0, undo, redo)
    }) else {
        return;
    };
    let entry = |key, enabled, apart| Entry {
        enabled,
        apart,
        ..Entry::new(t(key))
    };
    let entries = [
        entry(Key::Restore, selected, false),
        entry(Key::DeleteForever, selected, false),
        entry(Key::EmptyBin, any, true),
        entry(Key::Undo, undo, false),
        entry(Key::Redo, redo, false),
    ];
    let chosen = shell::own_menu(window, at, &entries);
    with(|app| match chosen {
        Some(0) => app.restore(),
        Some(1) => app.delete(true),
        Some(2) => app.later.push(Later::EmptyBin),
        Some(3) => app.undo(),
        Some(_) => app.redo(),
        None => {}
    });
}

fn purge(window: HWND, places: Vec<PathBuf>, names: &[PathBuf]) {
    let text = match names {
        [only] => {
            let name = only.file_name().unwrap_or_default().to_string_lossy();
            tf(Key::DeleteOne, &[&name])
        }
        _ => tf(Key::DeleteMany, &[&format::count(names.len())]),
    };
    if sure(window, Key::DeleteForever, text) {
        with(|app| app.purge(Some(places)));
    }
}

fn folder_menu(window: HWND, at: POINT) -> windows::core::Result<()> {
    let Some((path, keys, usable)) = with(|app| {
        let path = app.tab().path.clone();
        let mut keys = vec![Key::NewFolder, Key::CopyPath];
        keys.extend(app.pinning(&path));
        keys.extend([Key::Undo, Key::Redo]);
        let (undo, redo) = (!app.undo.is_empty(), !app.redo.is_empty());
        let usable = move |key: Key| (key != Key::Undo || undo) && (key != Key::Redo || redo);
        (path, keys, usable)
    }) else {
        return Ok(());
    };
    let mut entries = entries(&keys);
    for (entry, &key) in entries.iter_mut().zip(&keys) {
        entry.enabled = usable(key);
    }
    let chosen = shell::menu(window, at, Target::Inside(path.clone()), &entries)?;
    with(|app| match chosen {
        Chosen::Own(i) => match keys[i] {
            Key::NewFolder => app.new_folder(),
            Key::Undo => app.undo(),
            Key::Redo => app.redo(),
            key @ (Key::Pin | Key::Unpin) => app.pin(path, key == Key::Pin),
            _ => app.copy_paths(&[path]),
        },
        Chosen::Verb(verb) if verb == "paste" => app.paste(),
        // Maybe it was "New", and then there is a file that wants a name.
        Chosen::Done => app.expecting = Some(std::time::Instant::now()),
        _ => {}
    });
    Ok(())
}

fn place_menu(window: HWND, path: PathBuf, at: POINT) -> windows::core::Result<()> {
    let Some(pinning) = with(|app| app.pinning(&path)) else {
        return Ok(());
    };
    let mut keys = vec![Key::OpenInNewTab, Key::CopyPath];
    keys.extend(pinning);
    let entries = entries(&keys);
    let is_own = |place| matches!(place, Place::Archive | Place::Network | Place::Server);
    let chosen = if is_own(Place::of(&path)) {
        Err(windows::core::Error::empty())
    } else {
        shell::menu(window, at, Target::Place(path.clone()), &entries)
    };
    // The shell has no menu for a folder in a ZIP file, and would look for a computer first. A folder that is gone, or on a drive that is
    // not there right now, can still be taken out of the sidebar.
    let alone = || shell::own_menu(window, at, &entries).map_or(Chosen::Nothing, Chosen::Own);
    let chosen = chosen.unwrap_or_else(|_| alone());
    with(|app| match chosen {
        Chosen::Own(i) => match keys[i] {
            Key::OpenInNewTab => app.open_tab(path, true),
            key @ (Key::Pin | Key::Unpin) => app.pin(path, key == Key::Pin),
            _ => app.copy_paths(&[path]),
        },
        Chosen::Verb(verb) => match verb.as_str() {
            "open" => app.go(path),
            "opennewwindow" => app.later.push(Later::NewWindow(path)),
            "paste" => app.later.push(Later::ShellPaste(path)),
            "delete" => app.start(Job::Recycle(vec![path])),
            "copy" | "cut" => drop(clipboard::set_files(window, &[path], verb == "cut")),
            _ => {}
        },
        Chosen::Done | Chosen::Nothing => {}
    });
    Ok(())
}

/// Each entry shows how to type it.
fn conditions_menu(window: HWND, at: POINT) {
    let mut keys = vec![
        (Key::BySize, Key::InsertSize),
        (Key::ByDate, Key::InsertDate),
        (Key::ByContent, Key::InsertContent),
    ];
    // Nobody looks into deleted files.
    if with(|app| !app.tab().can_be_searched()).unwrap_or(false) {
        keys.pop();
    }
    let entries: Vec<Entry> = keys.iter().map(|(key, _)| Entry::new(t(*key))).collect();
    if let Some(chosen) = shell::own_menu(window, at, &entries) {
        with(|app| app.add_condition(t(keys[chosen].1)));
    }
}

fn offer(window: HWND, release: Release) {
    let title = HSTRING::from(tf(Key::UpdateTitle, &[&update::text(release.version)]));
    let text = HSTRING::from(tf(Key::Update, &[env!("CARGO_PKG_VERSION")]));
    let style = MB_OKCANCEL | MB_ICONQUESTION;
    if unsafe { MessageBoxW(Some(window), &text, &title, style) } == IDOK {
        with(|app| app.update(release));
    }
}

fn app_menu(window: HWND, at: POINT) {
    let Some(settings) = with(|app| app.settings.clone()) else {
        return;
    };
    let takeover = Takeover::default();
    let is_on = takeover.is_on();
    let about = tf(Key::About, &[env!("CARGO_PKG_VERSION")]);
    let german = settings.language == Language::German;
    let entry = |text, checked, apart| Entry {
        checked,
        apart,
        ..Entry::new(text)
    };
    let entries = [
        entry(t(Key::ShowHidden), settings.hidden, false),
        entry(t(Key::ShowCreated), settings.created, false),
        entry(t(Key::ShowSizes), settings.sizes, false),
        entry(t(Key::ShowPreviews), settings.previews, false),
        entry(t(Key::KeepSort), settings.keep_orders, false),
        entry(t(Key::KeepTabs), settings.tabs.is_some(), false),
        entry(t(Key::Default), is_on, true),
        entry("English", !german, true),
        entry("Deutsch", german, false),
        entry(t(Key::LookForUpdate), false, true),
        entry(&about, false, false),
    ];
    let change = |change: &dyn Fn(&mut Settings)| {
        with(|app| {
            app.settings.change(change);
            app.redraw_all();
        });
    };
    match shell::own_menu(window, at, &entries) {
        Some(0) => drop(with(|app| app.toggle_hidden())),
        Some(1) => drop(with(|app| app.toggle_created())),
        Some(2) => drop(with(|app| app.toggle_sizes())),
        Some(3) => drop(with(|app| app.toggle_previews())),
        Some(4) => {
            // Turned on, it begins with what this window knows.
            let orders = &settings.orders;
            let keep = !settings.keep_orders;
            change(&|settings| {
                settings.keep_orders = keep;
                settings.orders = orders.clone();
            });
        }
        Some(5) => {
            let on = settings.tabs.is_none();
            change(&|settings| settings.tabs = on.then(Tabs::default));
        }
        Some(6) if is_on => takeover.turn_off(),
        Some(6) => {
            let (text, title) = (
                HSTRING::from(t(Key::TakeOver)),
                HSTRING::from(t(Key::TakeOverTitle)),
            );
            let style = MB_OKCANCEL | MB_ICONQUESTION;
            let answer = unsafe { MessageBoxW(Some(window), &text, &title, style) };
            if answer == IDOK
                && let Err(error) = takeover.turn_on()
            {
                with(|app| app.say(tf(Key::Failed, &[&error.message()])));
            }
        }
        Some(language @ (7 | 8)) => {
            let language = if language == 7 {
                Language::English
            } else {
                Language::German
            };
            loc::set_language(language);
            change(&|settings| settings.language = language);
        }
        Some(9) => drop(with(|app| app.look_for_update())),
        Some(_) => drop(shell::run(
            &HSTRING::from(env!("CARGO_PKG_REPOSITORY")),
            None,
            None,
        )),
        None => {}
    }
}
