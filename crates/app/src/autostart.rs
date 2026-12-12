//! "Start with Windows": a value under the current user's Run key.
//! No admin rights, easy to undo from Task Manager > Startup.

#[cfg(windows)]
mod imp {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "TwitchDropsMiner";

    fn command() -> Result<String, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        Ok(format!("\"{}\"", exe.display()))
    }

    pub fn is_enabled() -> bool {
        let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(KEY, KEY_READ)
        else {
            return false;
        };
        let stored: Result<String, _> = key.get_value(NAME);
        // a moved exe leaves a stale entry: report "off" so the toggle repairs it
        matches!((stored, command()), (Ok(a), Ok(b)) if a == b)
    }

    pub fn set(enabled: bool) -> Result<(), String> {
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(KEY, KEY_READ | KEY_WRITE)
            .map_err(|e| e.to_string())?;
        if enabled {
            key.set_value(NAME, &command()?).map_err(|e| e.to_string())
        } else {
            match key.delete_value(NAME) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn is_enabled() -> bool {
        false
    }
    pub fn set(_enabled: bool) -> Result<(), String> {
        Err("start-with-login is only available on Windows".into())
    }
}

pub use imp::{is_enabled, set};
