//! Per-user shell associations. Never write HKLM or Explorer's UserChoice keys.

#[cfg(any(windows, test))]
mod classes {
    use std::path::Path;

    pub const EXTENSION: &str = ".torrent";
    pub const TORRENT: &str = "PurrDL.Torrent";
    pub const MAGNET: &str = "magnet";

    pub fn key(class: &str) -> String {
        format!(r"Software\Classes\{class}")
    }

    pub fn command_key(class: &str) -> String {
        format!(r"{}\shell\open\command", key(class))
    }

    pub fn handler(class: &str, exe: &Path) -> [(String, String); 2] {
        let exe = exe.display();
        [
            (
                format!(r"{}\DefaultIcon", key(class)),
                format!(r#""{exe}",0"#),
            ),
            (command_key(class), format!(r#""{exe}" "%1""#)),
        ]
    }

    pub fn owns_torrent(value: Option<&str>) -> bool {
        value == Some(TORRENT)
    }

    pub fn owns_magnet(command: Option<&str>) -> bool {
        let Some(command) = command.map(str::trim_start) else {
            return false;
        };
        // Match the executable, not an argument or a suffix like OtherPurrDL.exe.
        let exe = if let Some(quoted) = command.strip_prefix('"') {
            quoted.split_once('"').map(|(path, _)| path)
        } else {
            command.split_whitespace().next()
        };
        exe.and_then(|path| path.rsplit(['\\', '/']).next())
            .is_some_and(|name| name.eq_ignore_ascii_case("purrdl.exe"))
    }
}

#[cfg(windows)]
mod registry {
    use super::classes::*;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    const HKCU: *mut c_void = 0x8000_0001u32 as i32 as isize as *mut c_void;
    const REG_SZ: u32 = 1;
    const RRF_RT_REG_SZ: u32 = 2;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PATH_NOT_FOUND: i32 = 3;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegSetKeyValueW(
            key: *mut c_void,
            subkey: *const u16,
            name: *const u16,
            kind: u32,
            data: *const c_void,
            len: u32,
        ) -> i32;
        fn RegGetValueW(
            key: *mut c_void,
            subkey: *const u16,
            name: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            len: *mut u32,
        ) -> i32;
        fn RegDeleteKeyValueW(key: *mut c_void, subkey: *const u16, name: *const u16) -> i32;
        fn RegDeleteTreeW(key: *mut c_void, subkey: *const u16) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHChangeNotify(event: i32, flags: u32, item1: *const c_void, item2: *const c_void);
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn check(status: i32, path: &str) -> Result<(), String> {
        match status {
            0 => Ok(()),
            _ => Err(format!(
                "HKCU\\{path}: {}",
                std::io::Error::from_raw_os_error(status)
            )),
        }
    }

    fn set(path: &str, name: &str, text: &str) -> Result<(), String> {
        let data = wide(text);
        let status = unsafe {
            RegSetKeyValueW(
                HKCU,
                wide(path).as_ptr(),
                wide(name).as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                std::mem::size_of_val(data.as_slice()) as u32,
            )
        };
        check(status, path)
    }

    pub fn default_value(path: &str) -> Result<Option<String>, String> {
        let subkey = wide(path);
        let mut bytes = 0;
        let status = unsafe {
            RegGetValueW(
                HKCU,
                subkey.as_ptr(),
                null(),
                RRF_RT_REG_SZ,
                null_mut(),
                null_mut(),
                &mut bytes,
            )
        };
        if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
            return Ok(None);
        }
        check(status, path)?;
        let mut buf = vec![0u16; bytes.div_ceil(2) as usize];
        let status = unsafe {
            RegGetValueW(
                HKCU,
                subkey.as_ptr(),
                null(),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        check(status, path)?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(Some(String::from_utf16_lossy(&buf[..end])))
    }

    fn remove(path: &str, entire_tree: bool) -> Result<(), String> {
        let subkey = wide(path);
        let status = unsafe {
            if entire_tree {
                RegDeleteTreeW(HKCU, subkey.as_ptr())
            } else {
                RegDeleteKeyValueW(HKCU, subkey.as_ptr(), null())
            }
        };
        match status {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            _ => check(status, path),
        }
    }

    pub fn sync(class: &str, enabled: bool) -> Result<(), String> {
        if enabled {
            let exe = std::env::current_exe().map_err(|err| err.to_string())?;
            for (path, value) in handler(class, &exe) {
                set(&path, "", &value)?;
            }
            if class == TORRENT {
                set(&key(TORRENT), "", "BitTorrent Seed File (PurrDL)")?;
                set(&key(EXTENSION), "", TORRENT)?;
            } else {
                set(&key(MAGNET), "", "URL:Magnet Protocol")?;
                set(&key(MAGNET), "URL Protocol", "")?;
            }
        } else if class == TORRENT {
            if owns_torrent(default_value(&key(EXTENSION))?.as_deref()) {
                remove(&key(EXTENSION), false)?;
            }
            remove(&key(TORRENT), true)?;
        } else if owns_magnet(default_value(&command_key(MAGNET))?.as_deref()) {
            remove(&key(MAGNET), true)?;
        }
        const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
        const SHCNF_IDLIST: u32 = 0;
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, null(), null()) };
        Ok(())
    }
}

#[cfg(windows)]
pub fn sync_torrent_association(enabled: bool) -> Result<(), String> {
    registry::sync(classes::TORRENT, enabled)
}

#[cfg(windows)]
pub fn sync_magnet_association(enabled: bool) -> Result<(), String> {
    registry::sync(classes::MAGNET, enabled)
}

#[cfg(windows)]
pub fn is_torrent_associated() -> bool {
    use classes::*;
    owns_torrent(
        registry::default_value(&key(EXTENSION))
            .ok()
            .flatten()
            .as_deref(),
    )
}

#[cfg(windows)]
pub fn is_magnet_associated() -> bool {
    use classes::*;
    owns_magnet(
        registry::default_value(&command_key(MAGNET))
            .ok()
            .flatten()
            .as_deref(),
    )
}

#[cfg(not(windows))]
pub fn sync_torrent_association(_: bool) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub fn sync_magnet_association(_: bool) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub fn is_torrent_associated() -> bool {
    false
}
#[cfg(not(windows))]
pub fn is_magnet_associated() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::classes::*;
    use std::path::Path;

    #[test]
    fn paths_and_values_quote_executable_and_argument() {
        let exe = Path::new(r"C:\Program Files\猫\purrdl.exe");
        assert_eq!(key(EXTENSION), r"Software\Classes\.torrent");
        for class in [MAGNET, TORRENT] {
            let [(icon, icon_value), (command, command_value)] = handler(class, exe);
            assert_eq!(icon, format!(r"Software\Classes\{class}\DefaultIcon"));
            assert_eq!(icon_value, r#""C:\Program Files\猫\purrdl.exe",0"#);
            assert_eq!(
                command,
                format!(r"Software\Classes\{class}\shell\open\command")
            );
            assert_eq!(command_value, r#""C:\Program Files\猫\purrdl.exe" "%1""#);
            assert!(owns_magnet(Some(&command_value)));
        }
    }

    #[test]
    fn unregister_only_our_associations() {
        assert!(owns_torrent(Some("PurrDL.Torrent")));
        assert!(!owns_torrent(Some("Other.Torrent")));
        assert!(!owns_torrent(None));
        assert!(owns_magnet(Some(r#" "C:\bin\PURRDL.EXE" "%1""#)));
        assert!(owns_magnet(Some(r#"purrdl.exe "%1""#)));
        for other in [
            None,
            Some(""),
            Some("otherpurrdl.exe"),
            Some(r#""other.exe" "purrdl.exe""#),
            Some("purrdl.exe.old"),
        ] {
            assert!(!owns_magnet(other));
        }
    }
}
