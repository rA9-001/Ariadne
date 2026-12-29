//! Makes Windows open folders in Ariadne instead of its own Explorer, and puts everything back.
//!
//! Only keys of the current user are written. Folders and drives get a verb of Ariadne's own,
//! which becomes the default one; `Win+E` is a class of the shell whose command is replaced for
//! this user. Special places such as the control panel stay with the Windows Explorer.

use crate::{
    loc::{Key as Text, t},
    registry::{Key, USER, read},
};
use std::path::PathBuf;
use windows::{Win32::UI::Shell::*, core::Result};

const CLASSES: &str = r"Software\Classes";
const VERB: &str = "ariadne";
const OPENED: [&str; 2] = ["Directory", "Drive"];
/// "This PC" as a program: what `Win+E` starts.
const WIN_E: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
const WIN_E_COMMAND: &str =
    r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command";
/// Remembers the default verb that was there before.
const BEFORE: &str = "Before";

/// The place in the registry, which the tests replace with one of their own.
pub struct Takeover {
    classes: String,
}

impl Default for Takeover {
    fn default() -> Self {
        Self {
            classes: CLASSES.into(),
        }
    }
}

fn exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

fn changed() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

impl Takeover {
    fn command(&self) -> Option<String> {
        let command = format!(r"{}\Directory\shell\{VERB}\command", self.classes);
        read(USER, &command, "")
    }

    pub fn is_on(&self) -> bool {
        self.command().is_some()
    }

    pub fn turn_on(&self) -> Result<()> {
        let exe = exe().unwrap_or_default();
        let exe = exe.display();
        for class in OPENED {
            let shell = Key::create(USER, &format!(r"{}\{class}\shell", self.classes))?;
            let verb = Key::create(USER, &format!(r"{}\{class}\shell\{VERB}", self.classes))?;
            match shell.get("") {
                Some(before) if before != VERB => verb.set(BEFORE, &before)?,
                _ => {}
            }
            verb.set("", t(Text::OpenInAriadne))?;
            verb.set("Icon", &format!("\"{exe}\",0"))?;
            let command = format!(r"{}\{class}\shell\{VERB}\command", self.classes);
            Key::create(USER, &command)?.set("", &format!("\"{exe}\" \"%1\""))?;
            shell.set("", VERB)?;
        }
        let win_e = Key::create(USER, &format!(r"{}\{WIN_E_COMMAND}", self.classes))?;
        win_e.set("", &format!("\"{exe}\""))?;
        // Empty, or Windows would keep asking its own class instead of running the command.
        win_e.set("DelegateExecute", "")?;
        changed();
        Ok(())
    }

    pub fn turn_off(&self) {
        for class in OPENED {
            let path = format!(r"{}\{class}\shell", self.classes);
            let Some(shell) = Key::open_writable(USER, &path) else {
                continue;
            };
            // Another program may have become the default since.
            if shell.get("").as_deref() == Some(VERB) {
                match read(USER, &format!(r"{path}\{VERB}"), BEFORE) {
                    Some(before) => drop(shell.set("", &before)),
                    None => shell.delete_value(""),
                }
            }
            shell.delete_tree(VERB);
        }
        if let Some(classes) = Key::open_writable(USER, &self.classes) {
            classes.delete_tree(WIN_E);
        }
        changed();
    }

    /// The exe was moved, and folders would no longer open: this one takes its place.
    pub fn repair(&self) {
        let Some(command) = self.command() else {
            return;
        };
        let registered = PathBuf::from(command.split('"').nth(1).unwrap_or_default());
        if exe().is_some_and(|exe| exe != registered) && !registered.exists() {
            let _ = self.turn_on();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turning_it_off_leaves_everything_as_it_was() {
        const ROOT: &str = r"Software\Ariadne Test";
        let takeover = Takeover {
            classes: format!(r"{ROOT}\Classes"),
        };
        let default = |class| read(USER, &format!(r"{ROOT}\Classes\{class}\shell"), "");
        let shell = format!(r"{ROOT}\Classes\Drive\shell");
        Key::create(USER, &shell).unwrap().set("", "other").unwrap();

        assert!(!takeover.is_on());
        takeover.turn_on().unwrap();
        // A second time must not mistake Ariadne for what was there before.
        takeover.turn_on().unwrap();
        assert!(takeover.is_on());
        assert_eq!(default("Directory").as_deref(), Some(VERB));
        assert_eq!(default("Drive").as_deref(), Some(VERB));
        let win_e = format!(r"{ROOT}\Classes\{WIN_E_COMMAND}");
        assert_eq!(read(USER, &win_e, "DelegateExecute").as_deref(), Some(""));

        takeover.turn_off();
        assert!(!takeover.is_on());
        assert_eq!(default("Directory"), None);
        assert_eq!(default("Drive").as_deref(), Some("other"));
        assert_eq!(read(USER, &win_e, ""), None);
        Key::open_writable(USER, "Software")
            .unwrap()
            .delete_tree("Ariadne Test");
    }
}
