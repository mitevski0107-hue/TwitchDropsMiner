//! Self-update from the newest GitHub release.
//!
//! Trust model, stated plainly: the release list comes from api.github.com over
//! HTTPS, the file must live under this repository's release downloads, and
//! its SHA-256 must match `SHA256SUMS.txt` of the same release. That catches
//! corrupt or swapped downloads; it does not protect against someone who can
//! publish releases to the repository (no signing key is pinned for exes yet).

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};

use crate::error::RuntimeError;
use crate::miner::Command;

pub const REPO: &str = "mitevski0107-hue/TwitchDropsMiner";
const MAX_DOWNLOAD: u64 = 120 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(tag = "state", content = "message", rename_all = "snake_case")]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    Downloading,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct UpdateStatus {
    pub current: String,
    pub latest: Option<String>,
    pub available: bool,
    pub notes_url: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
    pub state: UpdateState,
    /// Install new versions by itself.
    pub auto: bool,
    /// False for builds that cannot replace themselves (no matching download,
    /// or a read-only folder).
    pub supported: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// "v0.1.10" -> [0, 1, 10]. Anything non numeric makes the version unusable.
pub fn parse_version(text: &str) -> Option<Vec<u64>> {
    let core = text.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (parse_version(latest), parse_version(current)) else {
        return false;
    };
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

/// The release file for this platform.
pub fn platform_asset() -> Option<&'static str> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some("tdm-windows-x64.exe")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("tdm-macos-arm64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("tdm-linux-x64")
    } else {
        None
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut s, b| {
            s.push_str(&format!("{b:02x}"));
            s
        })
}

/// Finds `name` in a `sha256sum` style listing.
fn expected_hash(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.to_lowercase())
    })
}

/// Replaces `current` with `new_file`, keeping the old file as `<name>.old`.
/// A running exe can be renamed on Windows but not overwritten, hence the dance.
pub fn swap(current: &Path, new_file: &Path) -> std::io::Result<()> {
    let old = old_path(current);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(current, &old)?;
    if let Err(e) = std::fs::rename(new_file, current) {
        let _ = std::fs::rename(&old, current); // put the working one back
        return Err(e);
    }
    Ok(())
}

pub fn old_path(exe: &Path) -> PathBuf {
    let mut name = exe
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".old");
    exe.with_file_name(name)
}

/// Removes the leftover of a previous update. Call once at startup.
pub fn cleanup_old(exe: &Path) {
    let _ = std::fs::remove_file(old_path(exe));
}

pub struct Updater {
    http: reqwest::Client,
    api_url: String,
    /// Downloads must start with this (this repository's releases).
    download_prefix: String,
    asset: Option<String>,
    exe: PathBuf,
    status: watch::Sender<UpdateStatus>,
    prefs: Box<dyn Fn(bool) + Send + Sync>,
}

impl Updater {
    pub fn new(
        http: reqwest::Client,
        current_version: &str,
        exe: PathBuf,
        auto: bool,
        save_auto: impl Fn(bool) + Send + Sync + 'static,
    ) -> Self {
        let asset = platform_asset().map(str::to_owned);
        let writable = exe.parent().is_some_and(|dir| {
            let probe = dir.join(".tdm-update-probe");
            let ok = std::fs::File::create(&probe).is_ok();
            let _ = std::fs::remove_file(&probe);
            ok
        });
        let (status, _) = watch::channel(UpdateStatus {
            current: current_version.to_owned(),
            auto,
            supported: asset.is_some() && writable,
            ..UpdateStatus::default()
        });
        Self {
            http,
            api_url: format!("https://api.github.com/repos/{REPO}/releases/latest"),
            download_prefix: format!("https://github.com/{REPO}/releases/download/"),
            asset,
            exe,
            status,
            prefs: Box::new(save_auto),
        }
    }

    /// Points the updater somewhere else. For tests.
    #[must_use]
    pub fn with_endpoints(mut self, api_url: String, download_prefix: String, asset: &str) -> Self {
        self.api_url = api_url;
        self.download_prefix = download_prefix;
        self.asset = Some(asset.to_owned());
        self.status.send_modify(|s| s.supported = true);
        self
    }

    pub fn subscribe(&self) -> watch::Receiver<UpdateStatus> {
        self.status.subscribe()
    }

    pub fn status(&self) -> UpdateStatus {
        self.status.borrow().clone()
    }

    pub fn set_auto(&self, enabled: bool) {
        (self.prefs)(enabled);
        self.status.send_modify(|s| s.auto = enabled);
    }

    fn set_state(&self, state: UpdateState) {
        self.status.send_modify(|s| s.state = state);
    }

    /// Looks for a newer release. Updates the status either way.
    pub async fn check(&self) -> Result<bool, RuntimeError> {
        self.set_state(UpdateState::Checking);
        match self.latest().await {
            Ok(release) => {
                let current = self.status().current;
                let available = is_newer(&release.tag_name, &current);
                self.status.send_modify(|s| {
                    s.latest = Some(release.tag_name.trim_start_matches('v').to_owned());
                    s.available = available;
                    s.notes_url = Some(release.html_url.clone());
                    s.checked_at = Some(Utc::now());
                    s.state = UpdateState::Idle;
                });
                Ok(available)
            }
            Err(e) => {
                self.set_state(UpdateState::Failed(format!("could not check: {e}")));
                Err(e)
            }
        }
    }

    async fn latest(&self) -> Result<Release, RuntimeError> {
        let response = self
            .http
            .get(&self.api_url)
            .header("accept", "application/vnd.github+json")
            .header(
                "user-agent",
                format!("twitch-drops-miner/{}", self.status().current),
            )
            .timeout(Duration::from_secs(20))
            .send()
            .await?
            .error_for_status()?;
        Ok(response.json().await?)
    }

    async fn download(&self, url: &str) -> Result<Vec<u8>, RuntimeError> {
        if !url.starts_with(&self.download_prefix) {
            return Err(RuntimeError::Storage(
                "download address is not from this project's releases".into(),
            ));
        }
        let response = self
            .http
            .get(url)
            .header(
                "user-agent",
                format!("twitch-drops-miner/{}", self.status().current),
            )
            .timeout(Duration::from_secs(300))
            .send()
            .await?
            .error_for_status()?;
        if response.content_length().is_some_and(|n| n > MAX_DOWNLOAD) {
            return Err(RuntimeError::Storage(
                "download is unexpectedly large".into(),
            ));
        }
        let bytes = response.bytes().await?;
        if bytes.len() as u64 > MAX_DOWNLOAD {
            return Err(RuntimeError::Storage(
                "download is unexpectedly large".into(),
            ));
        }
        Ok(bytes.to_vec())
    }

    /// Downloads, verifies and swaps in the newest release. Does not restart.
    pub async fn install(&self) -> Result<String, RuntimeError> {
        let result = self.install_inner().await;
        match &result {
            Ok(_) => self.set_state(UpdateState::Idle),
            Err(e) => self.set_state(UpdateState::Failed(e.to_string())),
        }
        result
    }

    async fn install_inner(&self) -> Result<String, RuntimeError> {
        let wanted = self
            .asset
            .clone()
            .ok_or_else(|| RuntimeError::Storage("no download exists for this system".into()))?;
        if !self.status().supported {
            return Err(RuntimeError::Storage(
                "this copy cannot replace itself (read-only folder?)".into(),
            ));
        }
        self.set_state(UpdateState::Downloading);
        let release = self.latest().await?;
        if !is_newer(&release.tag_name, &self.status().current) {
            return Err(RuntimeError::Storage("already up to date".into()));
        }
        let find = |name: &str| release.assets.iter().find(|a| a.name == name);
        let file = find(&wanted)
            .ok_or_else(|| RuntimeError::Storage(format!("release has no {wanted}")))?;
        let sums = find("SHA256SUMS.txt")
            .ok_or_else(|| RuntimeError::Storage("release has no SHA256SUMS.txt".into()))?;
        if file.size > MAX_DOWNLOAD {
            return Err(RuntimeError::Storage(
                "download is unexpectedly large".into(),
            ));
        }
        let sums_text =
            String::from_utf8_lossy(&self.download(&sums.browser_download_url).await?).into_owned();
        let expected = expected_hash(&sums_text, &wanted)
            .ok_or_else(|| RuntimeError::Storage("checksum for this file is missing".into()))?;
        let bytes = self.download(&file.browser_download_url).await?;
        if sha256_hex(&bytes) != expected {
            return Err(RuntimeError::Storage(
                "the download does not match its checksum; not installing".into(),
            ));
        }

        let mut staged = self.exe.clone().into_os_string();
        staged.push(".new");
        let staged = PathBuf::from(staged);
        std::fs::write(&staged, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
        }
        if let Err(e) = swap(&self.exe, &staged) {
            let _ = std::fs::remove_file(&staged);
            return Err(e.into());
        }
        Ok(release.tag_name)
    }

    /// Installs, then stops the miner and starts the new version.
    pub async fn install_and_restart(
        &self,
        commands: &mpsc::Sender<Command>,
    ) -> Result<(), RuntimeError> {
        let tag = self.install().await?;
        tracing::info!("updated to {tag}; restarting");
        let _ = commands.send(Command::Shutdown).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        std::process::Command::new(&self.exe)
            .args(args)
            .env("TDM_RESTARTED", "1")
            .spawn()?;
        std::process::exit(0);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(is_newer("v0.10.0", "0.9.9"), "10 is more than 9");
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("garbage", "0.1.0") && !is_newer("v0.2.0", "garbage"));
        assert!(
            !is_newer("v0.1.0", "0.1.0.0"),
            "missing parts count as zero"
        );
        assert_eq!(parse_version("v1.2.3-beta+5"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn checksum_lines_are_found_by_file_name() {
        let sums = "AAA111  tdm-linux-x64\nBBB222 *tdm-windows-x64.exe\n";
        assert_eq!(
            expected_hash(sums, "tdm-windows-x64.exe").as_deref(),
            Some("bbb222")
        );
        assert_eq!(expected_hash(sums, "nope"), None);
    }

    #[test]
    fn swap_keeps_the_old_file_and_restores_on_failure() {
        let dir = tempfile::tempdir().expect("dir");
        let exe = dir.path().join("tdm.exe");
        let new = dir.path().join("tdm.exe.new");
        std::fs::write(&exe, "OLD").expect("w");
        std::fs::write(&new, "NEW").expect("w");
        swap(&exe, &new).expect("swap");
        assert_eq!(std::fs::read_to_string(&exe).expect("r"), "NEW");
        assert_eq!(std::fs::read_to_string(old_path(&exe)).expect("r"), "OLD");
        cleanup_old(&exe);
        assert!(!old_path(&exe).exists());
        // the staged file is missing: the working exe must come back
        let missing = dir.path().join("missing");
        assert!(swap(&exe, &missing).is_err());
        assert_eq!(std::fs::read_to_string(&exe).expect("r"), "NEW");
    }

    async fn release_server(files: &[(&str, &[u8])], tag: &str) -> MockServer {
        let server = MockServer::start().await;
        let assets: Vec<_> = files
            .iter()
            .map(|(name, bytes)| {
                json!({"name": name, "size": bytes.len(),
                "browser_download_url": format!("{}/dl/{name}", server.uri())})
            })
            .collect();
        Mock::given(method("GET"))
            .and(path("/latest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tag_name": tag, "html_url": "https://example.invalid/notes", "assets": assets})))
            .mount(&server)
            .await;
        for (name, bytes) in files {
            Mock::given(method("GET"))
                .and(path(format!("/dl/{name}")))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.to_vec()))
                .mount(&server)
                .await;
        }
        server
    }

    fn updater(server: &MockServer, exe: PathBuf) -> Updater {
        Updater::new(reqwest::Client::new(), "0.1.0", exe, false, |_| {}).with_endpoints(
            format!("{}/latest", server.uri()),
            format!("{}/dl/", server.uri()),
            "tdm-test",
        )
    }

    #[tokio::test]
    async fn check_reports_a_newer_release_and_its_notes() {
        let server = release_server(&[], "v0.2.0").await;
        let dir = tempfile::tempdir().expect("dir");
        let u = updater(&server, dir.path().join("tdm.exe"));
        assert!(u.check().await.expect("check"));
        let s = u.status();
        assert_eq!((s.latest.as_deref(), s.available), (Some("0.2.0"), true));
        assert_eq!(
            s.notes_url.as_deref(),
            Some("https://example.invalid/notes")
        );
        let same = release_server(&[], "v0.1.0").await;
        assert!(
            !updater(&same, dir.path().join("tdm.exe"))
                .check()
                .await
                .expect("check")
        );
    }

    #[tokio::test]
    async fn install_verifies_the_checksum_then_swaps_the_file() {
        let new_exe = b"NEW EXE BYTES".to_vec();
        let sums = format!("{}  tdm-test\n", sha256_hex(&new_exe));
        let server = release_server(
            &[("tdm-test", &new_exe), ("SHA256SUMS.txt", sums.as_bytes())],
            "v0.2.0",
        )
        .await;
        let dir = tempfile::tempdir().expect("dir");
        let exe = dir.path().join("tdm.exe");
        std::fs::write(&exe, "OLD").expect("w");
        let u = updater(&server, exe.clone());
        assert_eq!(u.install().await.expect("install"), "v0.2.0");
        assert_eq!(std::fs::read(&exe).expect("r"), new_exe);
        assert_eq!(std::fs::read_to_string(old_path(&exe)).expect("r"), "OLD");
    }

    #[tokio::test]
    async fn a_download_that_does_not_match_its_checksum_is_never_installed() {
        let sums = format!("{}  tdm-test\n", sha256_hex(b"what was promised"));
        let server = release_server(
            &[
                ("tdm-test", b"something else"),
                ("SHA256SUMS.txt", sums.as_bytes()),
            ],
            "v0.2.0",
        )
        .await;
        let dir = tempfile::tempdir().expect("dir");
        let exe = dir.path().join("tdm.exe");
        std::fs::write(&exe, "OLD").expect("w");
        let u = updater(&server, exe.clone());
        let err = u.install().await.expect_err("must refuse");
        assert!(err.to_string().contains("checksum"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&exe).expect("r"),
            "OLD",
            "untouched"
        );
        assert!(!dir.path().join("tdm.exe.new").exists());
        assert!(matches!(u.status().state, UpdateState::Failed(_)));
    }

    #[tokio::test]
    async fn downloads_from_other_places_and_missing_checksums_are_refused() {
        let new_exe = b"X".to_vec();
        let dir = tempfile::tempdir().expect("dir");
        let exe = dir.path().join("tdm.exe");
        std::fs::write(&exe, "OLD").expect("w");
        // no SHA256SUMS in the release
        let server = release_server(&[("tdm-test", &new_exe)], "v0.2.0").await;
        assert!(updater(&server, exe.clone()).install().await.is_err());
        // right files, but the updater only trusts another address
        let sums = format!("{}  tdm-test\n", sha256_hex(&new_exe));
        let server = release_server(
            &[("tdm-test", &new_exe), ("SHA256SUMS.txt", sums.as_bytes())],
            "v0.2.0",
        )
        .await;
        let mut u = updater(&server, exe.clone());
        u.download_prefix = "https://github.com/someone-else/".into();
        assert!(
            u.install()
                .await
                .expect_err("refused")
                .to_string()
                .contains("not from this project")
        );
        assert_eq!(std::fs::read_to_string(&exe).expect("r"), "OLD");
        // already up to date: nothing to do
        let current = release_server(&[], "v0.1.0").await;
        assert!(updater(&current, exe).install().await.is_err());
    }
}
