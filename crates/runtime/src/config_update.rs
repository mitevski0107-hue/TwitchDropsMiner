//! Signed hotfixes for protocol data (GQL hashes, client identities).
//!
//! The data is JSON, never code. A new config is accepted only if its
//! ed25519 signature verifies against a key compiled into the binary, and
//! only if its revision is newer. The previous config is kept for rollback.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use tdm_protocol::ProtocolConfig;

use crate::error::RuntimeError;
use crate::net::Twitch;
use crate::store::Store;

/// Base64 of the maintainer's 32 byte public key. `None` disables updates
/// entirely, which is the safe default until a key is set.
/// Create one with `tdm config keygen`.
pub const PINNED_PUBLIC_KEY: Option<&str> = None;

const CONFIG_FILE: &str = "protocol.json";
const SIG_FILE: &str = "protocol.json.sig";
const PREV_FILE: &str = "protocol.prev.json";
const PREV_SIG_FILE: &str = "protocol.prev.json.sig";

pub fn public_key(b64: &str) -> Result<VerifyingKey, RuntimeError> {
    let bytes = B64
        .decode(b64.trim())
        .map_err(|e| RuntimeError::Storage(format!("bad public key: {e}")))?;
    let array: [u8; 32] = bytes
        .try_into()
        .map_err(|_| RuntimeError::Storage("public key must be 32 bytes".into()))?;
    VerifyingKey::from_bytes(&array)
        .map_err(|e| RuntimeError::Storage(format!("bad public key: {e}")))
}

/// Returns `(secret_b64, public_b64)`. Keep the secret offline.
pub fn generate_keypair() -> (String, String) {
    use rand::Rng;
    let mut seed = [0u8; 32];
    rand::rng().fill_bytes(&mut seed);
    let key = SigningKey::from_bytes(&seed);
    (B64.encode(seed), B64.encode(key.verifying_key().to_bytes()))
}

pub fn sign(secret_b64: &str, bytes: &[u8]) -> Result<String, RuntimeError> {
    let seed: [u8; 32] = B64
        .decode(secret_b64.trim())
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| RuntimeError::Storage("secret key must be 32 base64 bytes".into()))?;
    Ok(B64.encode(SigningKey::from_bytes(&seed).sign(bytes).to_bytes()))
}

/// Checks the signature, then parses. Parsing never happens on unsigned data.
pub fn verify(
    bytes: &[u8],
    sig_b64: &str,
    key: &VerifyingKey,
) -> Result<ProtocolConfig, RuntimeError> {
    let sig_bytes: [u8; 64] = B64
        .decode(sig_b64.trim())
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| RuntimeError::Storage("malformed signature".into()))?;
    key.verify(bytes, &Signature::from_bytes(&sig_bytes))
        .map_err(|_| RuntimeError::Storage("signature does not match".into()))?;
    Ok(serde_json::from_slice(bytes)?)
}

/// The saved config, if it still verifies. Called at startup.
pub fn load_saved(store: &Store, key: &VerifyingKey) -> Option<ProtocolConfig> {
    let bytes = std::fs::read(store.dir().join(CONFIG_FILE)).ok()?;
    let sig = std::fs::read_to_string(store.dir().join(SIG_FILE)).ok()?;
    verify(&bytes, &sig, key).ok()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    UpToDate,
    Updated { from: u64, to: u64 },
}

/// Installs a verified config if it is newer than the one in use.
pub fn install(
    t: &Twitch,
    store: &Store,
    bytes: &[u8],
    sig_b64: &str,
    key: &VerifyingKey,
) -> Result<Outcome, RuntimeError> {
    let new = verify(bytes, sig_b64, key)?;
    let current = t.config();
    if new.revision <= current.revision {
        return Ok(Outcome::UpToDate);
    }
    // keep the previous signed config for rollback
    let dir = store.dir();
    let _ = std::fs::copy(dir.join(CONFIG_FILE), dir.join(PREV_FILE));
    let _ = std::fs::copy(dir.join(SIG_FILE), dir.join(PREV_SIG_FILE));
    std::fs::write(dir.join(CONFIG_FILE), bytes)?;
    std::fs::write(dir.join(SIG_FILE), sig_b64)?;
    let kind = current.client_kind().unwrap_or_default();
    let (from, to) = (current.revision, new.revision);
    t.set_config(new.with_client(kind));
    Ok(Outcome::Updated { from, to })
}

/// Downloads `<base_url>/protocol.json` and its `.sig`, then installs.
pub async fn check(
    t: &Twitch,
    store: &Store,
    base_url: &str,
    key: &VerifyingKey,
) -> Result<Outcome, RuntimeError> {
    let base = base_url.trim_end_matches('/');
    let get = |name: &'static str| {
        let url = format!("{base}/{name}");
        async move {
            let response = t.http().get(&url).send().await?.error_for_status()?;
            response.bytes().await.map_err(RuntimeError::from)
        }
    };
    let body = get(CONFIG_FILE).await?;
    let sig = get(SIG_FILE).await?;
    let sig = String::from_utf8_lossy(&sig).into_owned();
    install(t, store, &body, &sig, key)
}

/// Applies the saved config at startup, if one verifies.
pub fn apply_saved(t: &Twitch, store: &Store, key: &VerifyingKey) -> bool {
    match load_saved(store, key) {
        Some(saved) if saved.revision > t.config().revision => {
            let kind = t.config().client_kind().unwrap_or_default();
            t.set_config(saved.with_client(kind));
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::net::Endpoints;

    fn twitch() -> Twitch {
        Twitch::new(ProtocolConfig::builtin(), Endpoints::default()).expect("twitch")
    }

    fn signed(revision: u64, secret: &str) -> (Vec<u8>, String) {
        let mut config = ProtocolConfig::builtin();
        config.revision = revision;
        if let Some(op) = config.operations.get_mut("Inventory") {
            op.sha256 = format!("{revision:064x}");
        }
        let bytes = serde_json::to_vec(&config).expect("json");
        let sig = sign(secret, &bytes).expect("sign");
        (bytes, sig)
    }

    #[test]
    fn valid_signature_installs_and_persists() {
        let (secret, public) = generate_keypair();
        let key = public_key(&public).expect("key");
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).expect("store");
        let t = twitch();
        let (bytes, sig) = signed(2, &secret);
        assert_eq!(
            install(&t, &store, &bytes, &sig, &key).expect("install"),
            Outcome::Updated { from: 1, to: 2 }
        );
        assert_eq!(t.config().revision, 2);
        assert!(t.config().operations["Inventory"].sha256.ends_with('2'));
        // a restart picks it up again, after re-verifying
        let fresh = twitch();
        assert!(apply_saved(&fresh, &store, &key));
        assert_eq!(fresh.config().revision, 2);
    }

    #[test]
    fn tampered_or_foreign_data_is_rejected() {
        let (secret, public) = generate_keypair();
        let (other_secret, _) = generate_keypair();
        let key = public_key(&public).expect("key");
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).expect("store");
        let t = twitch();
        let (mut bytes, sig) = signed(2, &secret);
        bytes.push(b' '); // one changed byte
        assert!(install(&t, &store, &bytes, &sig, &key).is_err());
        let (bytes, foreign_sig) = signed(2, &other_secret);
        assert!(install(&t, &store, &bytes, &foreign_sig, &key).is_err());
        assert!(install(&t, &store, &bytes, "not base64!!", &key).is_err());
        assert_eq!(t.config().revision, 1, "nothing was applied");
        assert!(!dir.path().join(CONFIG_FILE).exists(), "nothing was saved");
    }

    #[test]
    fn older_or_equal_revisions_are_ignored() {
        let (secret, public) = generate_keypair();
        let key = public_key(&public).expect("key");
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).expect("store");
        let t = twitch();
        let (bytes, sig) = signed(1, &secret);
        assert_eq!(
            install(&t, &store, &bytes, &sig, &key).expect("install"),
            Outcome::UpToDate
        );
    }

    #[test]
    fn update_keeps_the_users_client_choice_but_takes_new_ids() {
        let (secret, public) = generate_keypair();
        let key = public_key(&public).expect("key");
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).expect("store");
        let t = twitch();
        t.set_config(t.config().with_client(tdm_protocol::ClientKind::Web));
        let mut config = ProtocolConfig::builtin();
        config.revision = 5;
        if let Some(p) = config.clients.get_mut("web") {
            p.client_id = "NEWWEBID".into();
        }
        let bytes = serde_json::to_vec(&config).expect("json");
        let sig = sign(&secret, &bytes).expect("sign");
        install(&t, &store, &bytes, &sig, &key).expect("install");
        assert_eq!(
            t.config().client_id,
            "NEWWEBID",
            "user stayed on Web, with its updated id"
        );
    }

    #[tokio::test]
    async fn check_downloads_both_files() {
        let (secret, public) = generate_keypair();
        let key = public_key(&public).expect("key");
        let (bytes, sig) = signed(3, &secret);
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/protocol.json"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/protocol.json.sig"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sig))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).expect("store");
        let t = twitch();
        let got = check(&t, &store, &server.uri(), &key).await.expect("check");
        assert_eq!(got, Outcome::Updated { from: 1, to: 3 });
    }
}
