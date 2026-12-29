//! What survives a restart, in `%AppData%\Ariadne\settings.txt`: one `name = value` per line.

use crate::{
    loc::{self, Language},
    sort::{Column, Sort},
};
use std::{fmt::Write, fs, path::PathBuf};

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub language: Language,
    /// The normal, not maximised, window in pixels: left, top, width, height.
    pub window: Option<[i32; 4]>,
    pub maximized: bool,
    pub hidden: bool,
    /// There is a column that says when a file was created.
    pub created: bool,
    /// It also says how large folders are.
    pub sizes: bool,
    /// Folders with pictures show what they look like.
    pub previews: bool,
    /// Folders the user put into the sidebar.
    pub pins: Vec<PathBuf>,
    /// The order of the files the last time, if that is to be remembered.
    pub sort: Option<Sort>,
    pub tabs: Option<Tabs>,
}

/// The tabs of the window that was closed last, if they are to be remembered.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Tabs {
    pub paths: Vec<PathBuf>,
    pub active: usize,
}

const COLUMNS: [Column; 5] = [
    Column::Name,
    Column::Modified,
    Column::Created,
    Column::Kind,
    Column::Size,
];

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: loc::of_windows(),
            window: None,
            maximized: false,
            hidden: false,
            created: false,
            sizes: false,
            previews: false,
            pins: Vec::new(),
            sort: None,
            tabs: None,
        }
    }
}

/// `ARIADNE_PROFILE` names a folder to use instead of the real one, to try a build without
/// disturbing the installed one.
fn folder(real: &str) -> Option<PathBuf> {
    let profile = std::env::var_os("ARIADNE_PROFILE").map(PathBuf::from);
    profile.or_else(|| Some(PathBuf::from(std::env::var_os(real)?).join("Ariadne")))
}

fn file() -> Option<PathBuf> {
    Some(folder("APPDATA")?.join("settings.txt"))
}

/// Where to keep what can be found out again.
pub fn cache() -> Option<PathBuf> {
    folder("LOCALAPPDATA")
}

impl Settings {
    /// A missing or damaged file means defaults. It must never keep the window from opening.
    pub fn load() -> Self {
        let text = file().and_then(|file| fs::read_to_string(file).ok());
        text.map(|text| Self::parse(&text)).unwrap_or_default()
    }

    /// Changes something for good. Another window may have changed something else in the meantime,
    /// and that stays as it is.
    pub fn change(&mut self, change: impl Fn(&mut Self)) {
        let mut saved = Self::load();
        change(&mut saved);
        saved.save();
        change(self);
    }

    /// Losing preferences is not worth an error message.
    fn save(&self) {
        if let Some(file) = file() {
            let _ = file.parent().map(fs::create_dir_all);
            // Whatever happens, there is always a complete file.
            let new = file.with_extension("new");
            if fs::write(&new, self.to_text()).is_ok() {
                let _ = fs::rename(new, file);
            }
        }
    }

    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for (name, value) in text.lines().filter_map(|line| line.split_once(" = ")) {
            match name {
                "language" if value == "German" => s.language = Language::German,
                "language" => s.language = Language::English,
                "window" => {
                    let numbers = value.split(' ').map_while(|number| number.parse().ok());
                    s.window = numbers.collect::<Vec<i32>>().try_into().ok();
                }
                "maximized" => s.maximized = value == "true",
                "hidden" => s.hidden = value == "true",
                "created" => s.created = value == "true",
                "sizes" => s.sizes = value == "true",
                "previews" => s.previews = value == "true",
                "pin" => s.pins.push(value.into()),
                "sort" => {
                    let (by, way) = value.split_once(' ').unwrap_or((value, ""));
                    let by = COLUMNS
                        .into_iter()
                        .find(|column| format!("{column:?}") == by);
                    s.sort = Some(Sort {
                        by: by.unwrap_or_default(),
                        descending: way == "down",
                    });
                }
                "tabs" => s.tabs.get_or_insert_default().active = value.parse().unwrap_or(0),
                "tab" => s.tabs.get_or_insert_default().paths.push(value.into()),
                _ => {}
            }
        }
        s
    }

    fn to_text(&self) -> String {
        let mut out = String::new();
        let mut line = |name: &str, value: String| {
            let _ = writeln!(out, "{name} = {value}");
        };
        line("language", format!("{:?}", self.language));
        if let Some(window) = self.window {
            line("window", window.map(|number| number.to_string()).join(" "));
        }
        line("maximized", self.maximized.to_string());
        line("hidden", self.hidden.to_string());
        line("created", self.created.to_string());
        line("sizes", self.sizes.to_string());
        line("previews", self.previews.to_string());
        for pin in &self.pins {
            line("pin", pin.display().to_string());
        }
        if let Some(Sort { by, descending }) = self.sort {
            let way = if descending { "down" } else { "up" };
            line("sort", format!("{by:?} {way}"));
        }
        if let Some(tabs) = &self.tabs {
            line("tabs", tabs.active.to_string());
            for path in &tabs.paths {
                line("tab", path.display().to_string());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_again() {
        let settings = Settings {
            language: Language::German,
            window: Some([-1200, 10, 900, 600]),
            maximized: true,
            hidden: true,
            created: true,
            sizes: true,
            previews: true,
            pins: vec![r"C:\a = b".into(), r"\\nas\films".into()],
            sort: Some(Sort {
                by: Column::Size,
                descending: true,
            }),
            tabs: Some(Tabs {
                paths: vec![r"C:\".into(), crate::places::COMPUTER.into()],
                active: 1,
            }),
        };
        assert_eq!(Settings::parse(&settings.to_text()), settings);
    }

    #[test]
    fn nonsense_falls_back_to_the_defaults() {
        let text = "window = 1 2 x\nhidden = maybe\nnothing\n = \n";
        assert_eq!(Settings::parse(text), Settings::default());
        let odd = Settings::parse("sort = Colour up\ntabs = many\n");
        assert_eq!(odd.sort, Some(Sort::default()));
        assert_eq!(odd.tabs, Some(Tabs::default()));
    }

    #[test]
    fn nothing_is_remembered_unless_somebody_wants_it() {
        let text = Settings::default().to_text();
        assert!(!text.contains("sort") && !text.contains("tab") && !text.contains("pin"));
    }
}
