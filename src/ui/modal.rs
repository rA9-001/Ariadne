//! Menus, dialogs and dragging: everything that keeps the user busy while the window goes on
//! handling messages.

use super::{input::is_held, with};
use crate::{
    clipboard, drag,
    loc::{self, Key, Language, t, tf},
    ops::Job,
    shell::{self, Chosen, Entry, Target},
    takeover::Takeover,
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
    /// The menu for a folder that is not in the list.
    PlaceMenu(PathBuf, POINT),
    AppMenu(POINT),
    BinMenu(POINT),
    Drag(Vec<PathBuf>),
    Properties(Vec<PathBuf>),
    ShellPaste(PathBuf),
    /// Something from the path field that is not a path.
    Run(String, PathBuf),
    OpenBin,
    NewWindow(PathBuf),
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
        Later::BinMenu(at) => {
            let entries = [Entry::new(t(Key::Open)), Entry::new(t(Key::EmptyBin))];
            match shell::own_menu(window, at, &entries) {
                Some(0) => shell::open_recycle_bin(),
                Some(_) => shell::empty_recycle_bin(window),
                None => {}
            }
            Ok(())
        }
        Later::Drag(paths) => {
            drag::start(window, &paths);
            Ok(())
        }
        Later::Properties(paths) => shell::invoke(window, Target::Files(paths), "properties"),
        Later::ShellPaste(path) => shell::invoke(window, Target::Inside(path), "paste"),
        Later::Run(what, folder) => shell::run(&HSTRING::from(what), None, Some(&folder)),
        Later::OpenBin => {
            shell::open_recycle_bin();
            Ok(())
        }
        Later::NewWindow(path) => match std::env::current_exe() {
            Ok(exe) => {
                let path = format!("\"{}\"", path.display());
                shell::run(&HSTRING::from(exe.as_path()), Some(&path), None)
            }
            Err(_) => Ok(()),
        },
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

fn file_menu(window: HWND, at: POINT) -> windows::core::Result<()> {
    let Some((paths, folder, results)) = with(|app| {
        let tab = app.tab();
        let mut entries = tab
            .view
            .selection()
            .map(|entry| &tab.listing.entries[entry]);
        let folder = tab.view.count() == 1 && entries.all(|entry| entry.is_folder());
        (tab.selection(), folder, tab.search.is_some())
    }) else {
        return Ok(());
    };
    if paths.is_empty() {
        return Ok(());
    }
    let (new_tab, containing) = (t(Key::OpenInNewTab), t(Key::OpenContaining));
    let mut entries = vec![Entry::new(t(Key::CopyPath))];
    if results {
        entries.insert(0, Entry::new(containing));
    }
    if folder {
        entries.insert(0, Entry::new(new_tab));
    }
    let chosen = shell::menu(window, at, Target::Files(paths.clone()), &entries)?;
    let text = if let Chosen::Own(i) = &chosen {
        entries[*i].text
    } else {
        ""
    };
    with(|app| match chosen {
        Chosen::Own(_) if text == new_tab => app.open_tab(paths[0].clone(), true),
        Chosen::Own(_) if text == containing => app.reveal_file(paths[0].clone()),
        Chosen::Own(_) => app.copy_paths(&paths),
        Chosen::Verb(verb) => match verb.as_str() {
            "open" => app.open(),
            "opennewwindow" => app.later.push(Later::NewWindow(paths[0].clone())),
            "rename" => app.rename(),
            "cut" => app.copy(true),
            "copy" => app.copy(false),
            "delete" => app.delete(is_held(VK_SHIFT)),
            // Into the folder that was clicked, not into the one it is in.
            _ => app.later.push(Later::ShellPaste(paths[0].clone())),
        },
        Chosen::Done | Chosen::Nothing => {}
    });
    Ok(())
}

fn folder_menu(window: HWND, at: POINT) -> windows::core::Result<()> {
    let Some((path, undo)) = with(|app| (app.tab().path.clone(), !app.undo.is_empty())) else {
        return Ok(());
    };
    let entries = [
        Entry::new(t(Key::NewFolder)),
        Entry::new(t(Key::CopyPath)),
        Entry {
            enabled: undo,
            ..Entry::new(t(Key::Undo))
        },
    ];
    let chosen = shell::menu(window, at, Target::Inside(path.clone()), &entries)?;
    with(|app| match chosen {
        Chosen::Own(0) => app.new_folder(),
        Chosen::Own(1) => app.copy_paths(&[path]),
        Chosen::Own(_) => app.undo(),
        Chosen::Verb(verb) if verb == "paste" => app.paste(),
        // Maybe it was "New", and then there is a file that wants a name.
        Chosen::Done => app.expecting = Some(std::time::Instant::now()),
        _ => {}
    });
    Ok(())
}

fn place_menu(window: HWND, path: PathBuf, at: POINT) -> windows::core::Result<()> {
    let entries = [
        Entry::new(t(Key::OpenInNewTab)),
        Entry::new(t(Key::CopyPath)),
    ];
    let chosen = shell::menu(window, at, Target::Place(path.clone()), &entries)?;
    with(|app| match chosen {
        Chosen::Own(0) => app.open_tab(path, true),
        Chosen::Own(_) => app.copy_paths(&[path]),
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

fn app_menu(window: HWND, at: POINT) {
    let Some(settings) = with(|app| app.settings.clone()) else {
        return;
    };
    let takeover = Takeover::default();
    let is_on = takeover.is_on();
    let about = tf(Key::About, &[env!("CARGO_PKG_VERSION")]);
    let german = settings.language == Language::German;
    let entries = [
        Entry {
            checked: settings.hidden,
            ..Entry::new(t(Key::ShowHidden))
        },
        Entry {
            checked: is_on,
            ..Entry::new(t(Key::Default))
        },
        Entry {
            checked: !german,
            apart: true,
            ..Entry::new("English")
        },
        Entry {
            checked: german,
            ..Entry::new("Deutsch")
        },
        Entry {
            apart: true,
            ..Entry::new(&about)
        },
    ];
    match shell::own_menu(window, at, &entries) {
        Some(0) => drop(with(|app| app.toggle_hidden())),
        Some(1) if is_on => takeover.turn_off(),
        Some(1) => {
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
        Some(language @ (2 | 3)) => {
            let language = if language == 2 {
                Language::English
            } else {
                Language::German
            };
            loc::set_language(language);
            with(|app| {
                app.settings.language = language;
                app.settings.save();
                app.redraw_all();
            });
        }
        Some(_) => drop(shell::run(
            &HSTRING::from(env!("CARGO_PKG_REPOSITORY")),
            None,
            None,
        )),
        None => {}
    }
}
