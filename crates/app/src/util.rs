use std::fs::{self, File};
use std::path::Path;
use std::sync::Mutex;

/// Opens a web address in the default browser. Only http(s) is allowed, so
/// nothing a remote party influences can start a program.
pub fn open_url(url: &str) {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        tracing::warn!("refusing to open a non-web address");
        return;
    }
    #[cfg(windows)]
    let spawned = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let spawned = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let spawned = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(e) = spawned {
        tracing::warn!("could not open a browser: {e}");
    }
}

/// Opens a folder in the file manager.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn open_folder(path: &Path) {
    #[cfg(windows)]
    let spawned = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let spawned = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let spawned = std::process::Command::new("xdg-open").arg(path).spawn();
    if let Err(e) = spawned {
        tracing::warn!("could not open the folder: {e}");
    }
}

/// Logging for the silent tray app: a file in the data folder, trimmed at
/// start so it never grows without bound.
pub fn init_file_logging(dir: &Path) {
    let path = dir.join("tdm.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > 2 * 1024 * 1024) {
        let _ = fs::rename(&path, dir.join("tdm.old.log"));
    }
    let Ok(file) = File::options().create(true).append(true).open(&path) else {
        return;
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter())
        .with_ansi(false)
        .with_writer(Mutex::new(file))
        .try_init();
}

pub fn init_console_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter())
        .try_init();
}

fn filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "tdm=info,tdm_runtime=info,tdm_server=info".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_is_rotated_when_large() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("tdm.log"), vec![b'x'; 3 * 1024 * 1024]).expect("write");
        init_file_logging(dir.path());
        assert!(dir.path().join("tdm.old.log").exists());
        assert!(
            fs::metadata(dir.path().join("tdm.log"))
                .expect("meta")
                .len()
                < 1024 * 1024
        );
    }
}
