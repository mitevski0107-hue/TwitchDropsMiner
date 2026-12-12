//! "Watching" a stream without downloading it: fetch the playlist, then send
//! HEAD requests for the listed segments. Twitch counts that as presence.

use serde_json::json;
use tdm_protocol::{hls, parse};

use crate::error::RuntimeError;
use crate::net::Twitch;

/// Result of one watch pulse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pulse {
    Sent,
    /// Offline, or playlist unavailable.
    Offline(String),
}

/// Caches the stream URL for a channel; it stays valid for a while.
#[derive(Debug, Default)]
pub struct Watcher {
    login: String,
    stream_url: Option<String>,
}

impl Watcher {
    pub fn new(login: impl Into<String>) -> Self {
        Self {
            login: login.into(),
            stream_url: None,
        }
    }

    pub fn login(&self) -> &str {
        &self.login
    }

    async fn resolve(&mut self, t: &Twitch) -> Result<Result<String, String>, RuntimeError> {
        if let Some(url) = &self.stream_url {
            return Ok(Ok(url.clone()));
        }
        let token_response = t
            .op("PlaybackAccessToken", json!({"login": self.login}))
            .await?;
        let token = parse::playback_token(&token_response)?;
        let url = format!(
            "{}/api/channel/hls/{}.m3u8?sig={}&token={}",
            t.endpoints.usher, self.login, token.signature, token.value
        );
        let (_, master) = t.get_text(&url).await?;
        match hls::lowest_quality_url(&master) {
            Ok(stream) => {
                self.stream_url = Some(stream.clone());
                Ok(Ok(stream))
            }
            Err(tdm_protocol::ProtocolError::Api(message)) => Ok(Err(message)),
            Err(other) => Err(other.into()),
        }
    }

    /// One pulse. Call about every 20 seconds.
    pub async fn pulse(&mut self, t: &Twitch) -> Result<Pulse, RuntimeError> {
        let stream_url = match self.resolve(t).await? {
            Ok(url) => url,
            Err(reason) => return Ok(Pulse::Offline(reason)),
        };
        let (status, media) = t.get_text(&stream_url).await?;
        if status >= 400 {
            // stale url or channel went offline: resolve again next time
            self.stream_url = None;
            return Ok(Pulse::Offline(format!("playlist HTTP {status}")));
        }
        let segments = match hls::segment_urls(&media) {
            Ok(s) => s,
            Err(tdm_protocol::ProtocolError::Api(message)) => {
                self.stream_url = None;
                return Ok(Pulse::Offline(message));
            }
            Err(other) => return Err(other.into()),
        };
        for segment in &segments {
            if !t.head_ok(segment).await? {
                return Ok(Pulse::Offline("segment request failed".into()));
            }
        }
        Ok(Pulse::Sent)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tdm_protocol::ProtocolConfig;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::net::Endpoints;
    use crate::store::Session;

    fn twitch(server: &MockServer) -> Twitch {
        let endpoints = Endpoints {
            usher: server.uri(),
            gql: Some(format!("{}/gql", server.uri())),
            ..Endpoints::default()
        };
        let mut t = Twitch::new(ProtocolConfig::builtin(), endpoints).expect("client");
        t.retry_delay = Duration::from_millis(1);
        t.set_session(Some(Session {
            client_id: "c".into(),
            user_id: 1,
            login: "me".into(),
            device_id: "d".into(),
            access_token: "t".into(),
            refresh_token: None,
            expires_at: None,
        }));
        t
    }

    async fn mount_stream(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/gql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"data":{"streamPlaybackAccessToken":{"value":"v","signature":"s"}}}),
            ))
            .mount(server)
            .await;
        let master = format!(
            "#EXTM3U\nhttp://{0}/best.m3u8\nhttp://{0}/low.m3u8\n",
            server.address()
        );
        Mock::given(method("GET"))
            .and(path("/api/channel/hls/streamer.m3u8"))
            .respond_with(ResponseTemplate::new(200).set_body_string(master))
            .mount(server)
            .await;
        let media = format!(
            "#EXTM3U\nhttp://{0}/seg1.ts\nhttp://{0}/seg2.ts\n",
            server.address()
        );
        Mock::given(method("GET"))
            .and(path("/low.m3u8"))
            .respond_with(ResponseTemplate::new(200).set_body_string(media))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn pulse_heads_every_segment_of_the_lowest_quality() {
        let server = MockServer::start().await;
        mount_stream(&server).await;
        Mock::given(method("HEAD"))
            .and(path("/seg1.ts"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("HEAD"))
            .and(path("/seg2.ts"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let t = twitch(&server);
        let mut w = Watcher::new("streamer");
        assert_eq!(w.pulse(&t).await.expect("pulse"), Pulse::Sent);
    }

    #[tokio::test]
    async fn offline_channel_is_reported_not_an_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/gql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"data":{"streamPlaybackAccessToken":{"value":"v","signature":"s"}}}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/channel/hls/streamer.m3u8"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"[{"error":"transcode does not exist"}]"#),
            )
            .mount(&server)
            .await;
        let t = twitch(&server);
        let mut w = Watcher::new("streamer");
        assert!(
            matches!(w.pulse(&t).await.expect("pulse"), Pulse::Offline(m) if m.contains("transcode"))
        );
    }

    #[tokio::test]
    async fn failing_segment_head_is_reported() {
        let server = MockServer::start().await;
        mount_stream(&server).await;
        Mock::given(method("HEAD"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let t = twitch(&server);
        let mut w = Watcher::new("streamer");
        assert!(matches!(
            w.pulse(&t).await.expect("pulse"),
            Pulse::Offline(_)
        ));
    }

    #[tokio::test]
    async fn stale_playlist_forces_a_fresh_lookup_next_time() {
        let server = MockServer::start().await;
        mount_stream(&server).await;
        Mock::given(method("HEAD"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let t = twitch(&server);
        let mut w = Watcher::new("streamer");
        assert_eq!(w.pulse(&t).await.expect("first"), Pulse::Sent);
        assert!(w.stream_url.is_some(), "url cached");
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/low.m3u8"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        assert!(matches!(
            w.pulse(&t).await.expect("second"),
            Pulse::Offline(_)
        ));
        assert!(w.stream_url.is_none(), "cache dropped after 404");
    }
}
