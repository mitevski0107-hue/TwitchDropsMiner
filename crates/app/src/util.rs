use std::fs::{self, File};
use std::path::{Path, PathBuf};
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

/// Files the app keeps. Used to move an older install's data next to the exe.
const DATA_FILES: [&str; 10] = [
    "prefs.json",
    "session.json",
    "settings.json",
    "claims.jsonl",
    "links.json",
    "notifications.json",
    "protocol.json",
    "protocol.json.sig",
    "tdm.log",
    "tdm.old.log",
];

fn writable(dir: &Path) -> bool {
    let probe = dir.join(".tdm-write-test");
    let ok = File::create(&probe).is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

/// Portable by default: everything lives in the folder of the exe, so the
/// app can be moved or deleted as one piece. Falls back to the per-user
/// folder when the exe's folder is read-only (for example Program Files).
pub fn default_data_dir(exe_dir: Option<PathBuf>, per_user: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = exe_dir.filter(|d| writable(d)) {
        if let Some(old) = &per_user {
            migrate(old, &dir);
        }
        return dir;
    }
    per_user.unwrap_or_else(|| PathBuf::from("tdm-data"))
}

/// Moves files from an older location into `to`, never overwriting, then
/// removes the old folders if nothing else is left in them.
pub fn migrate(from: &Path, to: &Path) {
    if from == to || !from.is_dir() {
        return;
    }
    for name in DATA_FILES {
        let (src, dst) = (from.join(name), to.join(name));
        if !src.is_file() || dst.exists() {
            continue;
        }
        let moved = fs::rename(&src, &dst).is_ok()
            || (fs::copy(&src, &dst).is_ok() && fs::remove_file(&src).is_ok());
        if !moved {
            tracing::warn!("could not move {name} out of the old data folder");
        }
    }
    // only empty folders go; anything unexpected stays untouched
    if fs::remove_dir(from).is_ok()
        && let Some(parent) = from.parent()
    {
        let _ = fs::remove_dir(parent);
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
    fn data_moves_next_to_the_exe_without_overwriting() {
        let root = tempfile::tempdir().expect("tempdir");
        let old = root
            .path()
            .join("AppData")
            .join("twitch-drops-miner")
            .join("data");
        let exe_dir = root.path().join("Downloads");
        fs::create_dir_all(&old).expect("old");
        fs::create_dir_all(&exe_dir).expect("exe dir");
        fs::write(old.join("session.json"), "OLD-SESSION").expect("w");
        fs::write(old.join("settings.json"), "OLD-SETTINGS").expect("w");
        fs::write(exe_dir.join("settings.json"), "NEW-SETTINGS").expect("w");
        fs::write(old.join("unrelated.txt"), "keep me").expect("w");

        let dir = default_data_dir(Some(exe_dir.clone()), Some(old.clone()));
        assert_eq!(dir, exe_dir);
        assert_eq!(
            fs::read_to_string(exe_dir.join("session.json")).expect("r"),
            "OLD-SESSION"
        );
        assert_eq!(
            fs::read_to_string(exe_dir.join("settings.json")).expect("r"),
            "NEW-SETTINGS"
        );
        assert!(!old.join("session.json").exists(), "moved, not copied");
        assert!(
            old.join("unrelated.txt").exists(),
            "unknown files are never touched"
        );
        assert!(old.exists(), "a folder that still holds something stays");
    }

    #[test]
    fn empty_old_folders_are_removed_after_the_move() {
        let root = tempfile::tempdir().expect("tempdir");
        let old = root.path().join("twitch-drops-miner").join("data");
        let exe_dir = root.path().join("exe");
        fs::create_dir_all(&old).expect("old");
        fs::create_dir_all(&exe_dir).expect("exe dir");
        fs::write(old.join("session.json"), "S").expect("w");
        migrate(&old, &exe_dir);
        assert!(exe_dir.join("session.json").exists());
        assert!(!root.path().join("twitch-drops-miner").exists());
    }

    #[test]
    fn a_read_only_exe_folder_falls_back_to_the_per_user_folder() {
        let root = tempfile::tempdir().expect("tempdir");
        let missing = root.path().join("does-not-exist");
        let per_user = root.path().join("per-user");
        assert_eq!(
            default_data_dir(Some(missing), Some(per_user.clone())),
            per_user
        );
    }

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
