//! The release exe on Windows has no console window, so it stays silent when
//! started from the Start menu or at login. When it is started from a
//! terminal with a command (`tdm doctor`), this reconnects it to that
//! terminal so the output is visible.

#[cfg(windows)]
#[allow(unsafe_code)] // three Win32 calls, nothing else in the app uses unsafe
pub fn attach_to_parent() {
    use std::fs::OpenOptions;
    use std::os::windows::io::IntoRawHandle;

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };

    // SAFETY: plain Win32 calls with valid constants; handles from `File`
    // are leaked on purpose so they stay valid for the life of the process.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if !out.is_null() && out != INVALID_HANDLE_VALUE {
            return; // output is already redirected or attached
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return; // started without a terminal: stay silent
        }
        for id in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if let Ok(file) = OpenOptions::new().write(true).open("CONOUT$") {
                SetStdHandle(id, file.into_raw_handle().cast());
            }
        }
    }
}

#[cfg(not(windows))]
pub fn attach_to_parent() {}
