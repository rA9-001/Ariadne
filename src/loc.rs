//! Every piece of text Ariadne shows, in both languages side by side. A missing translation or a
//! mistyped key does not compile.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Language {
    English,
    German,
}

static GERMAN: AtomicBool = AtomicBool::new(false);

pub fn language() -> Language {
    if GERMAN.load(Relaxed) {
        Language::German
    } else {
        Language::English
    }
}

pub fn set_language(language: Language) {
    GERMAN.store(language == Language::German, Relaxed);
}

/// The language Windows itself is in.
pub fn of_windows() -> Language {
    const GERMAN: u16 = 0x07;
    let language = unsafe { GetUserDefaultUILanguage() };
    if language & 0x3FF == GERMAN {
        Language::German
    } else {
        Language::English
    }
}

macro_rules! texts {
    ($($key:ident: $english:expr, $german:expr;)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum Key { $($key),* }

        impl Key {
            #[cfg(test)]
            const ALL: &'static [Key] = &[$(Key::$key),*];

            const fn both(self) -> (&'static str, &'static str) {
                match self { $(Key::$key => ($english, $german)),* }
            }
        }
    };
}

/// The text for a key in the current language.
pub fn t(key: Key) -> &'static str {
    let (english, german) = key.both();
    if language() == Language::German {
        german
    } else {
        english
    }
}

/// The text with `{0}`, `{1}` … replaced.
pub fn tf(key: Key, args: &[&str]) -> String {
    let mut text = t(key).to_owned();
    for (i, arg) in args.iter().enumerate() {
        text = text.replace(&format!("{{{i}}}"), arg);
    }
    text
}

texts! {
    // ---------- Places ----------
    Computer: "This PC", "Dieser PC";
    Profile: "Home", "Benutzerordner";
    Desktop: "Desktop", "Desktop";
    Downloads: "Downloads", "Downloads";
    Documents: "Documents", "Dokumente";
    Pictures: "Pictures", "Bilder";
    Music: "Music", "Musik";
    Videos: "Videos", "Videos";
    OneDrive: "OneDrive", "OneDrive";
    RecycleBin: "Recycle Bin", "Papierkorb";
    DriveLocal: "Local Disk", "Lokaler Datenträger";
    DriveRemovable: "Removable Disk", "Wechseldatenträger";
    DriveNetwork: "Network Drive", "Netzlaufwerk";
    DriveDisc: "Disc Drive", "CD-Laufwerk";
    Free: "{0} free", "{0} frei";
    Used: "{0} of {1} used", "{0} von {1} belegt";

    // ---------- List ----------
    ColumnName: "Name", "Name";
    ColumnModified: "Modified", "Geändert";
    ColumnCreated: "Created", "Erstellt";
    ColumnDownloaded: "Downloaded", "Heruntergeladen";
    ColumnDeleted: "Deleted", "Gelöscht";
    ColumnKind: "Type", "Typ";
    ColumnFolder: "Folder", "Ordner";
    ColumnSize: "Size", "Größe";

    // ---------- When something was downloaded ----------
    Today: "Today", "Heute";
    Yesterday: "Yesterday", "Gestern";
    ThisWeek: "Earlier this week", "Anfang dieser Woche";
    LastWeek: "Last week", "Letzte Woche";
    ThisMonth: "Earlier this month", "Anfang dieses Monats";
    LastMonth: "Last month", "Letzter Monat";
    ThisYear: "Earlier this year", "Anfang dieses Jahres";
    LongAgo: "A long time ago", "Vor langer Zeit";
    Empty: "This folder is empty", "Dieser Ordner ist leer";
    BinIsEmpty: "The recycle bin is empty", "Der Papierkorb ist leer";
    NoMatches: "Nothing here matches", "Hier passt nichts";

    // ---------- Bars ----------
    SearchHint: "Filter — Enter goes deeper", "Filtern — Enter sucht tiefer";
    FilterHint: "Filter", "Filtern";
    Items: "{0} items", "{0} Elemente";
    OneItem: "1 item", "1 Element";
    Selected: "{0} of {1} selected", "{0} von {1} ausgewählt";
    Searching: "Searching … {0} folders, {1} found", "Suche … {0} Ordner, {1} gefunden";
    LookingInside: "Searching … {0} of {1} files, {2} found", "Suche … {0} von {1} Dateien, {2} gefunden";
    Measuring: "measuring folders …", "Ordnergrößen werden berechnet …";
    Network: "Network", "Netzwerk";
    NetworkHint: "Computers and shared folders", "Computer und freigegebene Ordner";
    LookingAround: "Looking around in the network …", "Suche im Netzwerk …";
    NoComputers:
        "No computers found\n\
         Windows only shows them if this network is set to private.\n\
         A computer you know opens if you type \\\\name at the top.",
        "Keine Computer gefunden\n\
         Windows zeigt sie nur, wenn dieses Netzwerk als privat eingestellt ist.\n\
         Einen Computer, den du kennst, öffnest du oben mit \\\\name.";
    NothingShared: "This computer shares no folders", "Dieser Computer gibt keine Ordner frei";
    KindServer: "Computer", "Computer";
    KindShare: "Shared folder", "Freigegebener Ordner";
    EnterToLook: "Press Enter to look into the files", "Enter drücken, um in den Dateien zu suchen";
    BySize: "By size, like >10mb", "Nach Größe, wie >10mb";
    ByDate: "By date, like date:week", "Nach Datum, wie datum:woche";
    ByContent: "By content, like content:\"invoice\"", "Nach Inhalt, wie inhalt:\"rechnung\"";
    InsertSize: ">10mb", ">10mb";
    InsertDate: "date:week", "datum:woche";
    InsertContent: "content:\"\"", "inhalt:\"\"";
    Found: "{0} found", "{0} gefunden";

    // ---------- Menus ----------
    OpenInNewTab: "Open in new tab", "In neuem Tab öffnen";
    OpenContaining: "Open the folder it is in", "Übergeordneten Ordner öffnen";
    Copy: "Copy", "Kopieren";
    CopyPath: "Copy path", "Pfad kopieren";
    Unpack: "Unpack", "Entpacken";
    Pack: "Pack into a ZIP file", "In eine ZIP-Datei packen";
    UnpackAll: "Unpack everything", "Alles entpacken";
    Pin: "Pin to the sidebar", "An die Seitenleiste anheften";
    Unpin: "Unpin from the sidebar", "Von der Seitenleiste lösen";
    NewFolder: "New folder", "Neuer Ordner";
    Undo: "Undo", "Rückgängig";
    Redo: "Redo", "Wiederholen";
    ShowHidden: "Hidden files", "Versteckte Dateien";
    ShowCreated: "Date created", "Erstelldatum";
    ShowSizes: "Folder sizes", "Ordnergrößen";
    ShowPreviews: "Thumbnails", "Vorschaubilder";
    KeepSort: "Remember the sorting", "Sortierung merken";
    KeepTabs: "Remember the tabs", "Tabs merken";
    EmptyBin: "Empty the recycle bin", "Papierkorb leeren";
    Restore: "Restore", "Wiederherstellen";
    DeleteForever: "Delete permanently", "Endgültig löschen";
    Open: "Open", "Öffnen";
    Default: "Set as default", "Als Standard festlegen";
    OpenInAriadne: "Open in Ariadne", "In Ariadne öffnen";
    LookForUpdate: "Check for updates", "Nach Updates suchen";
    About: "Ariadne {0} on GitHub", "Ariadne {0} auf GitHub";

    // ---------- Messages ----------
    TakeOverTitle: "Set Ariadne as default?", "Ariadne als Standard festlegen?";
    TakeOver:
        "Folders, drives and Win+E will open in Ariadne instead of the Windows Explorer, and so \
         will “Show in folder” in most other programs. The desktop and the taskbar stay as they \
         are.\n\n\
         The same menu entry turns it off again. Do that before you delete Ariadne.",
        "Ordner, Laufwerke und Win+E öffnen sich dann in Ariadne statt im Windows Explorer, \
         ebenso „Im Ordner anzeigen“ in den meisten anderen Programmen. Desktop und Taskleiste \
         bleiben, wie sie sind.\n\n\
         Derselbe Menüpunkt schaltet das wieder aus. Mach das, bevor du Ariadne löschst.";
    LookingForUpdate: "Checking for updates …", "Suche nach Updates …";
    UpToDate: "Ariadne {0} is the latest version", "Ariadne {0} ist die neueste Version";
    UpdateTitle: "Ariadne {0} is available", "Ariadne {0} ist verfügbar";
    Update:
        "You have version {0}. Update now?\n\n\
         Ariadne restarts after that, with the same tabs.",
        "Du hast Version {0}. Jetzt aktualisieren?\n\n\
         Danach startet Ariadne neu, mit denselben Tabs.";
    Updating: "Installing Ariadne {0} …", "Ariadne {0} wird installiert …";
    Updated: "Ariadne is now version {0}", "Ariadne ist jetzt Version {0}";
    NoAnswer: "GitHub cannot be reached", "GitHub ist nicht erreichbar";
    OddAnswer: "GitHub answered with error {0}", "GitHub antwortet mit Fehler {0}";
    BadDownload:
        "What GitHub sent is damaged. Nothing was changed",
        "Was GitHub geschickt hat, ist beschädigt. Es wurde nichts geändert";
    Packing: "Packing", "Packen";
    Unpacking: "Unpacking", "Entpacken";
    OnlyToRead:
        "Nothing can be changed inside a ZIP file. Unpack it first.",
        "In einer ZIP-Datei lässt sich nichts ändern. Erst entpacken.";
    Failed: "That did not work: {0}", "Das hat nicht geklappt: {0}";
    BadArchive:
        "This ZIP file is damaged, or something else",
        "Diese ZIP-Datei ist beschädigt oder etwas anderes";
    BadFile:
        "“{0}” is damaged in the ZIP file",
        "„{0}“ ist in der ZIP-Datei beschädigt";
    BadName:
        "A name cannot contain any of these: \\ / : * ? \" < > |",
        "Diese Zeichen gehen in Namen nicht: \\ / : * ? \" < > |";
    DeleteOne:
        "Delete “{0}” permanently?\n\nIt cannot be restored after that.",
        "„{0}“ endgültig löschen?\n\nDas lässt sich danach nicht wiederherstellen.";
    DeleteMany:
        "Delete {0} items permanently?\n\nThey cannot be restored after that.",
        "{0} Elemente endgültig löschen?\n\nSie lassen sich danach nicht wiederherstellen.";
    DeleteAll:
        "Delete everything in the recycle bin permanently?\n\nIt cannot be restored after that.",
        "Alles im Papierkorb endgültig löschen?\n\nDas lässt sich danach nicht wiederherstellen.";
    RestoreFirst:
        "To open it, restore it first",
        "Zum Öffnen erst wiederherstellen";
    NothingToUndo: "There is nothing to undo", "Es gibt nichts rückgängig zu machen";
    NothingToRedo: "There is nothing to redo", "Es gibt nichts zu wiederholen";
    NumberAll:
        "{0} items get this name, and a number each",
        "{0} Elemente bekommen diesen Namen und je eine Nummer";
    PathCopied: "Path copied", "Pfad kopiert";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_have_the_same_gaps_to_fill() {
        for key in Key::ALL {
            let (english, german) = key.both();
            assert!(!english.is_empty() && !german.is_empty());
            for gap in ["{0}", "{1}", "{2}"] {
                assert_eq!(english.contains(gap), german.contains(gap), "{key:?}");
            }
        }
        assert_eq!(tf(Key::Selected, &["1", "2"]), "1 of 2 selected");
    }
}
