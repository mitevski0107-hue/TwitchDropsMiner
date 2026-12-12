//! HTTP access to Twitch: the GQL endpoint with retries, plus plain GETs.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use tdm_protocol::ProtocolConfig;

use crate::error::RuntimeError;
use crate::store::Session;

/// Base URLs, overridable so tests can point everything at a mock server.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub id: String,
    pub usher: String,
    pub pubsub: String,
    /// Overrides `ProtocolConfig::gql_url` when set.
    pub gql: Option<String>,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            id: "https://id.twitch.tv".to_owned(),
            usher: "https://usher.ttvnw.net".to_owned(),
            pubsub: tdm_protocol::pubsub::PUBSUB_URL.to_owned(),
            gql: None,
        }
    }
}

/// Errors Twitch uses to say "try again", as seen in upstream's handling.
const TRANSIENT: [&str; 4] = [
    "service timeout",
    "request cancelled",
    "service unavailable",
    "context deadline exceeded",
];

#[derive(Clone)]
pub struct Twitch {
    http: reqwest::Client,
    pub endpoints: Endpoints,
    config: Arc<RwLock<ProtocolConfig>>,
    session: Arc<RwLock<Option<Session>>>,
    /// Delay between GQL retries. Short in tests.
    pub retry_delay: Duration,
    pub max_attempts: u32,
}

impl Twitch {
    pub fn new(config: ProtocolConfig, endpoints: Endpoints) -> Result<Self, RuntimeError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            http,
            endpoints,
            config: Arc::new(RwLock::new(config)),
            session: Arc::new(RwLock::new(None)),
            retry_delay: Duration::from_secs(5),
            max_attempts: 4,
        })
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub fn config(&self) -> ProtocolConfig {
        self.config
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|p| p.into_inner().clone())
    }

    /// Replace the protocol config (a newer, verified one).
    pub fn set_config(&self, config: ProtocolConfig) {
        match self.config.write() {
            Ok(mut guard) => *guard = config,
            Err(poisoned) => *poisoned.into_inner() = config,
        }
    }

    pub fn session(&self) -> Option<Session> {
        self.session
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|p| p.into_inner().clone())
    }

    pub fn set_session(&self, session: Option<Session>) {
        match self.session.write() {
            Ok(mut guard) => *guard = session,
            Err(poisoned) => *poisoned.into_inner() = session,
        }
    }

    fn headers(&self, config: &ProtocolConfig, session: Option<&Session>) -> HeaderMap {
        let mut map = HeaderMap::new();
        let mut put = |name: &'static str, value: &str| {
            if let Ok(v) = HeaderValue::from_str(value) {
                map.insert(HeaderName::from_static(name), v);
            }
        };
        put("client-id", &config.client_id);
        put("user-agent", &config.user_agent);
        put("origin", &config.client_url);
        put("referer", &config.client_url);
        put("accept-language", "en-US");
        if let Some(s) = session {
            put("authorization", &format!("OAuth {}", s.access_token));
            put("x-device-id", &s.device_id);
        }
        map
    }

    /// One GQL request, or a batch when `body` is an array. Transient Twitch
    /// errors are retried; anything else is returned as `RuntimeError::Gql`.
    pub async fn gql(&self, body: &Value) -> Result<Value, RuntimeError> {
        let config = self.config();
        let session = self.session().ok_or(RuntimeError::NotLoggedIn)?;
        let url = self
            .endpoints
            .gql
            .clone()
            .unwrap_or_else(|| config.gql_url.clone());
        let mut persisted_retry_used = false;
        let mut last = String::new();
        for attempt in 0..self.max_attempts {
            if attempt > 0 {
                tokio::time::sleep(self.retry_delay * attempt).await;
            }
            let response = self
                .http
                .post(&url)
                .headers(self.headers(&config, Some(&session)))
                .json(body)
                .send()
                .await?;
            let status = response.status();
            if status == reqwest::StatusCode::UNAUTHORIZED {
                return Err(RuntimeError::NotLoggedIn);
            }
            if status.is_server_error() {
                last = format!("HTTP {status}");
                continue;
            }
            let value: Value = response.json().await?;
            match classify(&value) {
                Outcome::Ok => return Ok(value),
                Outcome::Transient(reason) => last = reason,
                Outcome::PersistedQuery(reason) => {
                    if persisted_retry_used {
                        return Err(RuntimeError::Gql(reason));
                    }
                    persisted_retry_used = true;
                    last = reason;
                }
                Outcome::Fatal(reason) => return Err(RuntimeError::Gql(reason)),
            }
        }
        Err(RuntimeError::Gql(format!("gave up after retries: {last}")))
    }

    pub async fn op(&self, key: &str, variables: Value) -> Result<Value, RuntimeError> {
        let body = self.config().request(key, variables)?;
        self.gql(&body).await
    }

    /// GET returning the body text. Non 2xx is an error carrying the body,
    /// since Twitch puts useful JSON errors there.
    pub async fn get_text(&self, url: &str) -> Result<(u16, String), RuntimeError> {
        let config = self.config();
        let response = self
            .http
            .get(url)
            .header("user-agent", &config.user_agent)
            .header("connection", "close")
            .send()
            .await?;
        let status = response.status().as_u16();
        Ok((status, response.text().await?))
    }

    pub async fn head_ok(&self, url: &str) -> Result<bool, RuntimeError> {
        let config = self.config();
        let response = self
            .http
            .head(url)
            .header("user-agent", &config.user_agent)
            .send()
            .await?;
        Ok(response.status() == reqwest::StatusCode::OK)
    }

    pub fn gql_batch(&self, bodies: Vec<Value>) -> Value {
        Value::Array(bodies)
    }

    pub fn new_device_id() -> String {
        use rand::RngExt;
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let mut rng = rand::rng();
        (0..32)
            .map(|_| char::from(ALPHABET[rng.random_range(0..ALPHABET.len())]))
            .collect()
    }
}

enum Outcome {
    Ok,
    Transient(String),
    PersistedQuery(String),
    Fatal(String),
}

fn messages(value: &Value) -> Vec<String> {
    value
        .get("errors")
        .and_then(Value::as_array)
        .map(|errors| {
            errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn classify(value: &Value) -> Outcome {
    let items: Vec<&Value> = match value {
        Value::Array(list) => list.iter().collect(),
        other => vec![other],
    };
    let mut result = Outcome::Ok;
    for item in items {
        let errors = messages(item);
        if errors.is_empty() {
            if let Some(error) = item.get("error").and_then(Value::as_str) {
                let message = item.get("message").and_then(Value::as_str).unwrap_or("");
                return Outcome::Fatal(format!("{error}: {message}"));
            }
            continue;
        }
        for message in &errors {
            if message == "PersistedQueryNotFound" || message == "service error" {
                return Outcome::PersistedQuery(message.clone());
            }
            if TRANSIENT.contains(&message.as_str()) {
                result = Outcome::Transient(message.clone());
            } else if message == "server error" {
                // partial failure: Twitch nulls the field itself; callers treat null as absent
            } else if matches!(result, Outcome::Ok) {
                result = Outcome::Fatal(errors.join("; "));
            }
        }
    }
    result
}

/// Convenience for building a one element GQL batch body in tests and tools.
pub fn single(value: Value) -> Value {
    json!([value])
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn session() -> Session {
        Session {
            client_id: "cid".into(),
            user_id: 1,
            login: "me".into(),
            device_id: "dev".into(),
            access_token: "tok".into(),
            refresh_token: None,
            expires_at: None,
        }
    }

    async fn client(server: &MockServer) -> Twitch {
        let endpoints = Endpoints {
            gql: Some(format!("{}/gql", server.uri())),
            ..Endpoints::default()
        };
        let mut t = Twitch::new(ProtocolConfig::builtin(), endpoints).expect("client");
        t.retry_delay = Duration::from_millis(1);
        t.set_session(Some(session()));
        t
    }

    #[tokio::test]
    async fn sends_auth_headers_and_returns_data() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/gql"))
            .and(header("authorization", "OAuth tok"))
            .and(header("x-device-id", "dev"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"ok": 1}})))
            .expect(1)
            .mount(&server)
            .await;
        let t = client(&server).await;
        let out = t.op("Inventory", json!({})).await.expect("gql");
        assert_eq!(out["data"]["ok"], 1);
    }

    #[tokio::test]
    async fn retries_transient_errors_then_succeeds() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"errors": [{"message": "service timeout"}]})),
            )
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"ok": 2}})))
            .mount(&server)
            .await;
        let t = client(&server).await;
        let out = t.op("Inventory", json!({})).await.expect("gql");
        assert_eq!(out["data"]["ok"], 2);
    }

    #[tokio::test]
    async fn persisted_query_error_is_retried_only_once() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"errors": [{"message": "PersistedQueryNotFound"}]})),
            )
            .expect(2)
            .mount(&server)
            .await;
        let t = client(&server).await;
        let err = t.op("Inventory", json!({})).await.expect_err("must fail");
        assert!(err.to_string().contains("PersistedQueryNotFound"), "{err}");
    }

    #[tokio::test]
    async fn unknown_error_fails_immediately() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"errors": [{"message": "failed integrity check"}]})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let t = client(&server).await;
        let err = t.op("Inventory", json!({})).await.expect_err("must fail");
        assert!(err.to_string().contains("integrity"), "{err}");
    }

    #[tokio::test]
    async fn unauthorized_means_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let t = client(&server).await;
        assert!(matches!(
            t.op("Inventory", json!({})).await,
            Err(RuntimeError::NotLoggedIn)
        ));
    }

    #[tokio::test]
    async fn no_session_means_not_logged_in_without_a_request() {
        let server = MockServer::start().await;
        let t = client(&server).await;
        t.set_session(None);
        assert!(matches!(
            t.op("Inventory", json!({})).await,
            Err(RuntimeError::NotLoggedIn)
        ));
    }

    #[test]
    fn device_ids_are_32_alphanumerics() {
        let id = Twitch::new_device_id();
        assert_eq!(id.len(), 32);
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric()));
    }
}
