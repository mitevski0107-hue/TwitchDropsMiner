//! Files on disk. Writes are atomic (temp file + rename) so a crash never
//! leaves half a settings file. Secrets are written with owner-only
//! permissions where the OS supports it.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tdm_engine::Settings;

use crate::error::RuntimeError;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    pub client_id: String,
    pub user_id: u64,
    pub login: String,
    pub device_id: String,
    pub access_token: String,
    /// Lets the miner renew the login instead of asking the user again.
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// When the access token stops working, if Twitch said.
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

// Never print the token, even through `{:?}` in a log line.
impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("login", &self.login)
            .field("user_id", &self.user_id)
            .field("access_token", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClaimRecord {
    pub at: DateTime<Utc>,
    pub drop_id: String,
    pub drop_name: String,
    pub campaign: String,
    pub game: String,
}

/// What was learned about whether the account is linked to a game, by
/// watching: progress seen means linked, none means probably not.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinkRecord {
    pub linked: bool,
    pub at: DateTime<Utc>,
}

/// Small app choices that are not about mining.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppPrefs {
    /// Install new releases without asking.
    pub auto_update: bool,
}

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

fn write_atomic(path: &Path, bytes: &[u8], private: bool) -> Result<(), RuntimeError> {
    let tmp = path.with_extension("tmp");
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = private;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, RuntimeError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl Store {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, RuntimeError> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn load_session(&self) -> Result<Option<Session>, RuntimeError> {
        read_json(&self.dir.join("session.json"))
    }

    pub fn save_session(&self, session: &Session) -> Result<(), RuntimeError> {
        write_atomic(
            &self.dir.join("session.json"),
            &serde_json::to_vec_pretty(session)?,
            true,
        )
    }

    pub fn clear_session(&self) -> Result<(), RuntimeError> {
        match fs::remove_file(self.dir.join("session.json")) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn load_prefs(&self) -> AppPrefs {
        read_json(&self.dir.join("prefs.json"))
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn save_prefs(&self, prefs: &AppPrefs) -> Result<(), RuntimeError> {
        write_atomic(
            &self.dir.join("prefs.json"),
            &serde_json::to_vec(prefs)?,
            false,
        )
    }

    pub fn load_links(&self) -> std::collections::HashMap<u64, LinkRecord> {
        read_json(&self.dir.join("links.json"))
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn save_links(
        &self,
        links: &std::collections::HashMap<u64, LinkRecord>,
    ) -> Result<(), RuntimeError> {
        write_atomic(
            &self.dir.join("links.json"),
            &serde_json::to_vec(links)?,
            false,
        )
    }

    pub fn load_notify(&self) -> crate::notify::NotifyConfig {
        read_json(&self.dir.join("notifications.json"))
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn save_notify(&self, config: &crate::notify::NotifyConfig) -> Result<(), RuntimeError> {
        write_atomic(
            &self.dir.join("notifications.json"),
            &serde_json::to_vec_pretty(config)?,
            true,
        )
    }

    /// A corrupt settings file is moved aside, not deleted, and defaults are used.
    pub fn load_settings(&self) -> Settings {
        let path = self.dir.join("settings.json");
        match read_json::<Settings>(&path) {
            Ok(Some(settings)) => settings,
            Ok(None) => Settings::first_run(),
            Err(_) => {
                let _ = fs::rename(&path, self.dir.join("settings.corrupt.json"));
                Settings::first_run()
            }
        }
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), RuntimeError> {
        write_atomic(
            &self.dir.join("settings.json"),
            &serde_json::to_vec_pretty(settings)?,
            false,
        )
    }

    pub fn append_claim(&self, record: &ClaimRecord) -> Result<(), RuntimeError> {
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("claims.jsonl"))?;
        file.write_all(&line)?;
        Ok(())
    }

    /// Newest first. Lines that fail to parse are skipped.
    pub fn claims(&self, limit: usize) -> Vec<ClaimRecord> {
        let Ok(text) = fs::read_to_string(self.dir.join("claims.jsonl")) else {
            return Vec::new();
        };
        let mut out: Vec<ClaimRecord> = text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        out.reverse();
        out.truncate(limit);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        Session {
            client_id: "c".into(),
            user_id: 7,
            login: "me".into(),
            device_id: "d".into(),
            access_token: "SECRET".into(),
            refresh_token: Some("REFRESHSECRET".into()),
            expires_at: None,
        }
    }

    #[test]
    fn session_round_trip_and_debug_hides_token() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path()).expect("open");
        assert!(store.load_session().expect("load").is_none());
        store.save_session(&session()).expect("save");
        assert_eq!(store.load_session().expect("load"), Some(session()));
        assert!(!format!("{:?}", session()).contains("SECRET"));
        assert!(!format!("{:?}", session()).contains("REFRESHSECRET"));
        store.clear_session().expect("clear");
        assert!(store.load_session().expect("load").is_none());
        store.clear_session().expect("clearing twice is fine");
    }

    #[test]
    fn corrupt_settings_are_moved_aside() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path()).expect("open");
        fs::write(dir.path().join("settings.json"), b"{not json").expect("write");
        assert_eq!(store.load_settings(), Settings::first_run());
        assert!(dir.path().join("settings.corrupt.json").exists());
    }

    #[test]
    fn a_new_install_mines_whatever_is_linked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path()).expect("open");
        let s = store.load_settings();
        assert_eq!(s.mode, tdm_engine::PriorityMode::EndingSoonest);
        assert!(s.priority.is_empty());
    }

    #[test]
    fn settings_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path()).expect("open");
        let mut s = Settings::default();
        s.priority = vec!["Alpha".into()];
        store.save_settings(&s).expect("save");
        assert_eq!(store.load_settings(), s);
    }

    #[test]
    fn claims_are_newest_first_and_bad_lines_skipped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(dir.path()).expect("open");
        for i in 0..3 {
            store
                .append_claim(&ClaimRecord {
                    at: Utc::now(),
                    drop_id: format!("d{i}"),
                    drop_name: "x".into(),
                    campaign: "c".into(),
                    game: "g".into(),
                })
                .expect("append");
        }
        fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("claims.jsonl"))
            .and_then(|mut f| f.write_all(b"garbage\n"))
            .expect("garbage");
        let got = store.claims(2);
        assert_eq!(
            got.iter().map(|c| c.drop_id.as_str()).collect::<Vec<_>>(),
            ["d2", "d1"]
        );
    }
}
