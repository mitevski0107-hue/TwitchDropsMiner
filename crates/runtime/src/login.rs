//! Device-code login: the user types a short code at twitch.tv/activate.
//! Nothing here handles passwords; Twitch's own page does the signing in.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use tokio::time::sleep;

use crate::error::RuntimeError;
use crate::net::Twitch;
use crate::store::Session;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    Pending,
    Token(Tokens),
    Expired,
}

#[derive(Deserialize)]
struct Validate {
    client_id: String,
    login: String,
    user_id: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

fn expiry(seconds: Option<u64>) -> Option<chrono::DateTime<chrono::Utc>> {
    // Twitch reports 0 for tokens that do not expire
    let seconds = i64::try_from(seconds?).ok().filter(|s| *s > 0)?;
    Some(chrono::Utc::now() + chrono::Duration::seconds(seconds))
}

fn login_headers(t: &Twitch, device_id: &str) -> HeaderMap {
    let config = t.config();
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
    put("x-device-id", device_id);
    map
}

/// Step 1: ask Twitch for a code to show the user.
pub async fn start(t: &Twitch, device_id: &str) -> Result<DeviceCode, RuntimeError> {
    let config = t.config();
    let response = t
        .http()
        .post(format!("{}/oauth2/device", t.endpoints.id))
        .headers(login_headers(t, device_id))
        .form(&[("client_id", config.client_id.as_str()), ("scopes", "")])
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    // Twitch answers {"status":400,"message":"invalid client"} when it has
    // switched off the client id; surface that instead of a parse error.
    serde_json::from_str::<DeviceCode>(&text).map_err(|_| {
        RuntimeError::LoginRejected(format!(
            "HTTP {status}: {}",
            text.chars().take(200).collect::<String>()
        ))
    })
}

/// Step 2: ask once whether the user has entered the code yet.
pub async fn poll(t: &Twitch, device_id: &str, code: &DeviceCode) -> Result<Poll, RuntimeError> {
    let config = t.config();
    let response = t
        .http()
        .post(format!("{}/oauth2/token", t.endpoints.id))
        .headers(login_headers(t, device_id))
        .form(&[
            ("client_id", config.client_id.as_str()),
            ("device_code", code.device_code.as_str()),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ])
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    if status.is_success() {
        let tokens: Tokens = serde_json::from_str(&text)
            .map_err(|e| RuntimeError::LoginRejected(format!("bad token response: {e}")))?;
        return Ok(Poll::Token(tokens));
    }
    if text.contains("authorization_pending") || text.contains("slow_down") {
        return Ok(Poll::Pending);
    }
    if text.contains("expired") || text.contains("invalid device code") {
        return Ok(Poll::Expired);
    }
    // Plain 400 with no known message also means "not yet" in Twitch's flow.
    if status.as_u16() == 400 {
        return Ok(Poll::Pending);
    }
    Err(RuntimeError::LoginRejected(format!("HTTP {status}")))
}

/// Step 3: turn a token into a session by asking Twitch who it belongs to.
pub async fn validate(t: &Twitch, token: &str, device_id: &str) -> Result<Session, RuntimeError> {
    let response = t
        .http()
        .get(format!("{}/oauth2/validate", t.endpoints.id))
        .header("authorization", format!("OAuth {token}"))
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(RuntimeError::NotLoggedIn);
    }
    let v: Validate = response.json().await?;
    let user_id = v
        .user_id
        .parse()
        .map_err(|_| RuntimeError::LoginRejected("non-numeric user id".into()))?;
    Ok(Session {
        client_id: v.client_id,
        user_id,
        login: v.login,
        device_id: device_id.to_owned(),
        access_token: token.to_owned(),
        refresh_token: None,
        expires_at: expiry(v.expires_in),
    })
}

/// Trades the refresh token for a new access token. Twitch may rotate the
/// refresh token, so the new one replaces the old.
pub async fn refresh(t: &Twitch, session: &Session) -> Result<Session, RuntimeError> {
    let Some(refresh_token) = &session.refresh_token else {
        return Err(RuntimeError::NotLoggedIn);
    };
    let config = t.config();
    let response = t
        .http()
        .post(format!("{}/oauth2/token", t.endpoints.id))
        .headers(login_headers(t, &session.device_id))
        .form(&[
            ("client_id", config.client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
        ])
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(RuntimeError::NotLoggedIn);
    }
    let tokens: Tokens = response.json().await?;
    let mut renewed = validate(t, &tokens.access_token, &session.device_id).await?;
    renewed.refresh_token = tokens
        .refresh_token
        .or_else(|| session.refresh_token.clone());
    renewed.expires_at = expiry(tokens.expires_in).or(renewed.expires_at);
    Ok(renewed)
}

/// Runs steps 2 and 3 until the user finishes or the code expires.
pub async fn wait_for_token(
    t: &Twitch,
    device_id: &str,
    code: &DeviceCode,
    tick: Duration,
) -> Result<Session, RuntimeError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(code.expires_in);
    loop {
        sleep(tick).await;
        if tokio::time::Instant::now() >= deadline {
            return Err(RuntimeError::LoginExpired);
        }
        match poll(t, device_id, code).await? {
            Poll::Pending => {}
            Poll::Expired => return Err(RuntimeError::LoginExpired),
            Poll::Token(tokens) => {
                let mut session = validate(t, &tokens.access_token, device_id).await?;
                session.refresh_token = tokens.refresh_token;
                session.expires_at = expiry(tokens.expires_in).or(session.expires_at);
                return Ok(session);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tdm_protocol::ProtocolConfig;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::net::Endpoints;

    fn twitch(server: &MockServer) -> Twitch {
        let endpoints = Endpoints {
            id: server.uri(),
            ..Endpoints::default()
        };
        Twitch::new(ProtocolConfig::builtin(), endpoints).expect("client")
    }

    fn device() -> serde_json::Value {
        json!({"device_code":"dc","user_code":"ABCDEFGH","verification_uri":"https://www.twitch.tv/activate?device-code=ABCDEFGH","expires_in":1800,"interval":5})
    }

    #[tokio::test]
    async fn full_flow_pending_then_token_then_session() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth2/device"))
            .respond_with(ResponseTemplate::new(200).set_body_json(device()))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({"status":400,"message":"authorization_pending"})),
            )
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .and(body_string_contains("device_code=dc"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token":"AT","refresh_token":"RT"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/oauth2/validate"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"client_id":"c","login":"me","user_id":"42"})),
            )
            .mount(&server)
            .await;

        let t = twitch(&server);
        let code = start(&t, "dev").await.expect("start");
        assert_eq!(code.user_code, "ABCDEFGH");
        let session = wait_for_token(&t, "dev", &code, Duration::from_millis(1))
            .await
            .expect("login");
        assert_eq!((session.user_id, session.login.as_str()), (42, "me"));
    }

    #[tokio::test]
    async fn disabled_client_is_reported_clearly() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth2/device"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({"status":400,"message":"invalid client"})),
            )
            .mount(&server)
            .await;
        let err = start(&twitch(&server), "dev").await.expect_err("must fail");
        assert!(
            matches!(&err, RuntimeError::LoginRejected(m) if m.contains("invalid client")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn expired_code_stops_the_wait() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({"status":400,"message":"invalid device code"})),
            )
            .mount(&server)
            .await;
        let code = DeviceCode {
            device_code: "x".into(),
            user_code: "U".into(),
            verification_uri: "u".into(),
            expires_in: 60,
            interval: 1,
        };
        let err = wait_for_token(&twitch(&server), "d", &code, Duration::from_millis(1))
            .await
            .expect_err("expired");
        assert!(matches!(err, RuntimeError::LoginExpired));
    }

    #[tokio::test]
    async fn rejected_token_is_not_logged_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/oauth2/validate"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        assert!(matches!(
            validate(&twitch(&server), "bad", "d").await,
            Err(RuntimeError::NotLoggedIn)
        ));
    }
}
