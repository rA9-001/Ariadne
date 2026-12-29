//! The computers in the network, and the folders they share.
//!
//! Nothing here runs before somebody opens the network. Then Windows is asked which devices it sees,
//! and which ones it is connected to already. Those are there even where a network counts as public
//! and Windows does not look for others.

use crate::{
    event,
    listing::{Listing, Raw},
};
use std::{
    ffi::OsString,
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::*,
        NetworkManagement::{NetManagement::NetApiBufferFree, WNet::*},
        Storage::FileSystem::*,
        System::Com::*,
        UI::Shell::*,
    },
    core::{HSTRING, PCWSTR, PWSTR},
};

/// The name of a computer, if this path is only that: `\\nas`.
pub fn server(path: &Path) -> Option<&str> {
    let name = path.to_str()?.strip_prefix(r"\\")?.trim_end_matches('\\');
    (!name.is_empty() && !name.contains(['\\', '?', '/']) && name != ".").then_some(name)
}

/// The computer a shared folder is on: `\\nas` for `\\nas\films`, but not for what is in there.
pub fn above(share: &Path) -> Option<PathBuf> {
    let (name, share) = share.to_str()?.strip_prefix(r"\\")?.split_once('\\')?;
    let is_share = !share.is_empty() && !share.trim_end_matches('\\').contains('\\');
    (is_share && !name.is_empty() && name != "?" && name != ".")
        .then(|| format!(r"\\{name}").into())
}

/// Text of Windows that ends with a zero.
unsafe fn text(text: PWSTR) -> OsString {
    if text.is_null() {
        return OsString::new();
    }
    OsString::from_wide(unsafe { text.as_wide() })
}

/// All computers that are known right now. Asking takes a while.
pub fn computers() -> Listing {
    let mut found: Vec<PathBuf> = Vec::new();
    let names = devices().unwrap_or_default();
    for path in names.into_iter().chain(connected()) {
        let is_same = |other: &PathBuf| other.as_os_str().eq_ignore_ascii_case(&path);
        if !found.iter().any(is_same) {
            found.push(path);
        }
    }
    let mut listing = Listing::default();
    for path in found {
        let name = server(&path).unwrap_or_default();
        let name: Vec<u16> = name.encode_utf16().collect();
        let raw = Raw::new(&name, FILE_ATTRIBUTE_DIRECTORY.0, 0, 0);
        listing.push_placed(&path, Path::new(""), &raw);
    }
    listing
}

/// What the Windows Explorer shows as well, except for devices without files.
fn devices() -> windows::core::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mut look = || -> windows::core::Result<()> {
            let flags = KF_FLAG_DEFAULT;
            let network: IShellItem = SHGetKnownFolderItem(&FOLDERID_NetworkFolder, flags, None)?;
            let items: IEnumShellItems = network.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut item = [None];
                if items.Next(&mut item, None).is_err() {
                    return Ok(());
                }
                let [Some(item)] = item else {
                    return Ok(());
                };
                let Ok(name) = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) else {
                    continue;
                };
                let path = PathBuf::from(text(name));
                CoTaskMemFree(Some(name.0.cast()));
                found.extend(server(&path).map(|name| PathBuf::from(format!(r"\\{name}"))));
            }
        };
        let result = look();
        if com.is_ok() {
            CoUninitialize();
        }
        result?;
    }
    Ok(found)
}

/// Computers with a folder that is open here, or has a letter as a drive.
fn connected() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for scope in [RESOURCE_CONNECTED, RESOURCE_REMEMBERED] {
        let mut all = HANDLE::default();
        let usage = WNET_OPEN_ENUM_USAGE(0);
        let error = unsafe { WNetOpenEnumW(scope, RESOURCETYPE_DISK, usage, None, &mut all) };
        if error != NO_ERROR {
            continue;
        }
        // Aligned the way the entries need it.
        let mut room = vec![0u64; 2048];
        loop {
            let (mut count, mut bytes) = (u32::MAX, room.len() as u32 * 8);
            let at = room.as_mut_ptr();
            let error = unsafe { WNetEnumResourceW(all, &mut count, at.cast(), &mut bytes) };
            if error != NO_ERROR {
                break;
            }
            let entries: &[NETRESOURCEW] =
                unsafe { std::slice::from_raw_parts(at.cast(), count as usize) };
            for entry in entries {
                let path = PathBuf::from(unsafe { text(entry.lpRemoteName) });
                found.extend(above(&path));
            }
        }
        let _ = unsafe { WNetCloseEnum(all) };
    }
    found
}

/// The folders a computer shares. The ones Windows shares by itself, and all others whose name ends
/// with `$`, count as hidden.
pub fn shares(computer: &Path) -> io::Result<Listing> {
    let (name, mut listing) = (HSTRING::from(computer), Listing::default());
    let (mut bytes, mut count, mut total) = (std::ptr::null_mut(), 0, 0);
    let most = u32::MAX;
    let error = unsafe { NetShareEnum(&name, 1, &mut bytes, most, &mut count, &mut total, None) };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let shares: &[SHARE_INFO_1] = match bytes.is_null() {
        true => &[],
        false => unsafe { std::slice::from_raw_parts(bytes.cast(), count as usize) },
    };
    for share in shares {
        let name = unsafe { text(share.shi1_netname) };
        // The others are printers, and ways for programs to talk to each other.
        if share.shi1_type.0 & 0xFF != STYPE_DISKTREE.0 {
            continue;
        }
        let letters: Vec<u16> = name.encode_wide().collect();
        let mut attributes = FILE_ATTRIBUTE_DIRECTORY;
        if letters.last() == Some(&(b'$' as u16)) {
            attributes |= FILE_ATTRIBUTE_HIDDEN;
        }
        let raw = Raw::new(&letters, attributes.0, 0, 0);
        listing.push_placed(&computer.join(&name), Path::new(""), &raw);
    }
    unsafe { NetApiBufferFree(Some(bytes.cast())) };
    Ok(listing)
}

/// Whether somebody has to say who they are before a computer shows anything.
pub fn wants_a_password(error: &io::Error) -> bool {
    let errors = [
        ERROR_ACCESS_DENIED,
        ERROR_INVALID_PASSWORD,
        ERROR_LOGON_FAILURE,
        ERROR_ACCOUNT_RESTRICTION,
        ERROR_NO_SUCH_USER,
    ];
    let code = error.raw_os_error();
    errors.iter().any(|known| code == Some(known.0 as i32))
}

/// Lets Windows ask for a name and a password. It keeps them for as long as the user is signed in,
/// or for good if the user wants that. Returns whether they were right.
pub fn sign_in(path: &Path) -> bool {
    let computer = server(path).map(|name| format!(r"\\{name}\IPC$"));
    let share = computer.map_or_else(|| HSTRING::from(path), HSTRING::from);
    let place = NETRESOURCEW {
        dwType: RESOURCETYPE_ANY,
        lpRemoteName: PWSTR(share.as_ptr().cast_mut()),
        ..Default::default()
    };
    let (window, none) = (event::window(), PCWSTR::null());
    let error = unsafe { WNetAddConnection3W(window, &place, none, none, CONNECT_INTERACTIVE) };
    error == NO_ERROR
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computers_and_their_folders_are_told_apart() {
        let name = |path: &'static str| server(Path::new(path));
        assert_eq!(name(r"\\nas"), Some("nas"));
        assert_eq!(name(r"\\nas\"), Some("nas"));
        for path in [
            r"\\nas\films",
            r"C:\",
            r"\\?\C:\x",
            r"\\",
            r"\\.\pipe",
            "nas",
            r"\\?",
            "",
        ] {
            assert_eq!(name(path), None, "{path}");
        }
        let above = |path: &str| above(Path::new(path));
        assert_eq!(above(r"\\nas\films"), Some(r"\\nas".into()));
        assert_eq!(above(r"\\nas\films\"), Some(r"\\nas".into()));
        for path in [
            r"\\nas\films\new",
            r"\\nas",
            r"C:\x",
            r"\\?\C:",
            r"\\.\pipe",
        ] {
            assert_eq!(above(path), None, "{path}");
        }
    }

    #[test]
    fn this_computer_has_its_drives_as_hidden_shares() {
        // Every Windows shares them, unless somebody turned the service off.
        let Ok(listing) = shares(Path::new(r"\\localhost")) else {
            return;
        };
        for (i, entry) in listing.entries.iter().enumerate() {
            let name = String::from_utf16_lossy(listing.name(entry));
            assert!(entry.is_folder());
            assert_eq!(entry.is_hidden(), name.ends_with('$'));
            assert_eq!(listing.path(i), Path::new(r"\\localhost").join(name));
        }
        assert!(sign_in(Path::new(r"\\localhost")));
    }

    #[test]
    fn a_computer_that_is_not_there_is_an_error() {
        let error = shares(Path::new(r"\\127.255.255.254.invalid"))
            .err()
            .unwrap();
        assert!(!wants_a_password(&error), "{error}");
        assert!(!crate::explain(&error).is_empty());
    }

    #[test]
    fn asking_for_devices_works_without_any() {
        // What is found depends on where this runs.
        for (i, entry) in computers().entries.iter().enumerate() {
            let listing = computers();
            assert!(server(&listing.path(i)).is_some() && entry.is_folder());
        }
        assert!(devices().is_ok());
    }
}
