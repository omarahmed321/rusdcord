//! "Open rusdcord when you sign in", like Discord's "Open Discord" setting.
//! It starts with `--minimized`, so it waits in the tray instead of putting
//! a window in your face at login.
//!
//! Linux uses the XDG autostart folder every desktop reads; Windows uses the
//! per-user Run key in the registry. Both need no admin rights and are
//! undone by unticking the box.

/// The flag the login entry passes: start in the tray.
pub const MINIMIZED: &str = "--minimized";

/// Whether this system has a place for login items we know how to write.
pub fn supported() -> bool {
    cfg!(any(target_os = "linux", windows))
}

#[cfg(target_os = "linux")]
mod imp {
    use std::path::PathBuf;

    fn entry() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("autostart").join("rusdcord.desktop"))
    }

    pub fn enabled() -> bool {
        entry().is_some_and(|p| p.exists())
    }

    pub fn set(on: bool) -> Result<(), String> {
        let path = entry().ok_or("no config folder")?;
        if !on {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        // Exec quoting per the Desktop Entry spec: the path in double quotes,
        // with ", `, $ and \ escaped.
        let quoted: String =
            exe.to_string_lossy().chars().flat_map(|c| if "\"`$\\".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
        let body = format!(
            "[Desktop Entry]\nType=Application\nName=rusdcord\nComment=Discord client\nExec=\"{quoted}\" {}\nIcon=rusdcord\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            super::MINIMIZED
        );
        std::fs::create_dir_all(path.parent().ok_or("bad path")?).map_err(|e| e.to_string())?;
        std::fs::write(&path, body).map_err(|e| e.to_string())
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };

    const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const NAME: &str = "rusdcord";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn enabled() -> bool {
        let (key, name) = (wide(KEY), wide(NAME));
        // SAFETY: both strings are NUL-terminated and outlive the call; no
        // data buffer is passed, so it only reports whether the value exists.
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) == ERROR_SUCCESS
        }
    }

    pub fn set(on: bool) -> Result<(), String> {
        let (key, name) = (wide(KEY), wide(NAME));
        let status = if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let command = wide(&format!("\"{}\" {}", exe.display(), super::MINIMIZED));
            // SAFETY: the strings are NUL-terminated and live across the call;
            // the byte length includes the terminator, as REG_SZ wants.
            unsafe {
                RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, command.as_ptr().cast(), (command.len() * 2) as u32)
            }
        } else {
            // SAFETY: NUL-terminated strings that outlive the call.
            let s = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
            if s == windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND { ERROR_SUCCESS } else { s }
        };
        if status == ERROR_SUCCESS { Ok(()) } else { Err(format!("the registry said no (error {status})")) }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    pub fn enabled() -> bool {
        false
    }

    pub fn set(_: bool) -> Result<(), String> {
        Err("not supported on this system".into())
    }
}

pub use imp::{enabled, set};
