//! What survives a restart, in `%AppData%\Ariadne\settings.txt`: one `name = value` per line.

use crate::{
    loc::{self, Language},
    places,
    sort::{Column, Sort},
};
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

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
    /// The folders that somebody has sorted, and how. The latest is the last.
    pub orders: Vec<(PathBuf, Sort)>,
    /// That is to be remembered after the window is closed.
    pub keep_orders: bool,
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
            orders: Vec::new(),
            keep_orders: false,
            tabs: None,
        }
    }
}

/// Of so many folders, the order is known.
const ORDERS: usize = 300;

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

    /// The order of what is in a folder.
    pub fn order(&self, folder: &Path) -> Sort {
        let mut orders = self.orders.iter();
        let own = orders.find(|(path, _)| places::is_same(path, folder));
        own.map_or_else(|| places::order(folder), |(_, order)| *order)
    }

    pub fn set_order(&mut self, folder: &Path, order: Sort) {
        self.orders
            .retain(|(path, _)| !places::is_same(path, folder));
        if order != places::order(folder) {
            self.orders.push((folder.into(), order));
            let too_many = self.orders.len().saturating_sub(ORDERS);
            self.orders.drain(..too_many);
        }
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
                // Up to 0.4.1, this was one order for all folders.
                "sort" => s.keep_orders = true,
                "order" => s.orders.extend(Self::parse_order(value)),
                "tabs" => s.tabs.get_or_insert_default().active = value.parse().unwrap_or(0),
                "tab" => s.tabs.get_or_insert_default().paths.push(value.into()),
                _ => {}
            }
        }
        s
    }

    /// "Size down C:\\folder"
    fn parse_order(text: &str) -> Option<(PathBuf, Sort)> {
        let (by, rest) = text.split_once(' ')?;
        let (way, path) = rest.split_once(' ')?;
        let mut columns = COLUMNS.into_iter();
        let by = columns.find(|column| format!("{column:?}") == by)?;
        let descending = way == "down";
        Some((path.into(), Sort { by, descending }))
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
        if self.keep_orders {
            line("sort", "by folder".into());
            for (path, Sort { by, descending }) in &self.orders {
                let way = if *descending { "down" } else { "up" };
                line("order", format!("{by:?} {way} {}", path.display()));
            }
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

    const SIZE: Sort = Sort {
        by: Column::Size,
        descending: true,
    };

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
            orders: vec![
                (r"C:\a = b\c d".into(), SIZE),
                (crate::places::RECYCLE_BIN.into(), Sort::default()),
            ],
            keep_orders: true,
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
        let odd = Settings::parse("order = Colour up C:\\x\norder = Size\ntabs = many\n");
        assert_eq!(odd.orders, []);
        assert_eq!(odd.tabs, Some(Tabs::default()));
    }

    #[test]
    fn nothing_is_remembered_unless_somebody_wants_it() {
        let mut settings = Settings::default();
        settings.set_order(Path::new(r"C:\a"), SIZE);
        let text = settings.to_text();
        assert!(!text.contains("sort") && !text.contains("order"));
        assert!(!text.contains("tab") && !text.contains("pin"));
    }

    #[test]
    fn every_folder_has_its_own_order() {
        let mut settings = Settings::default();
        let (a, b) = (Path::new(r"C:\a"), Path::new(r"C:\b"));
        settings.set_order(a, SIZE);
        assert_eq!(
            (settings.order(a), settings.order(b)),
            (SIZE, Sort::default())
        );
        // What is in a folder is not sorted like the folder.
        assert_eq!(settings.order(Path::new(r"C:\a\x")), Sort::default());
        // It does not matter how somebody writes it.
        assert_eq!(settings.order(Path::new(r"c:\A\")), SIZE);
        settings.set_order(a, Sort::default());
        assert_eq!(settings.orders, []);
        for i in 0..ORDERS + 5 {
            settings.set_order(&a.join(i.to_string()), SIZE);
        }
        assert_eq!(settings.orders.len(), ORDERS);
        assert_eq!(settings.orders[0].0, a.join("5"));
    }

    #[test]
    fn downloads_and_the_recycle_bin_begin_with_the_latest() {
        let latest = |by| Sort {
            by,
            descending: true,
        };
        let mut settings = Settings::default();
        let bin = Path::new(places::RECYCLE_BIN);
        assert_eq!(settings.order(bin), latest(Column::Modified));
        let id = windows::Win32::UI::Shell::FOLDERID_Downloads;
        let downloads = places::known_path(&id).unwrap();
        assert_eq!(settings.order(&downloads), latest(Column::Created));
        assert_eq!(settings.order(&downloads.join("x")), Sort::default());
        // Somebody can want it otherwise.
        settings.set_order(&downloads, Sort::default());
        assert_eq!(settings.order(&downloads), Sort::default());
        assert_eq!(settings.orders.len(), 1);
    }

    #[test]
    fn what_an_older_version_remembered_is_understood() {
        let settings = Settings::parse("sort = Size down\n");
        assert!(settings.keep_orders && settings.orders.is_empty());
    }
}
