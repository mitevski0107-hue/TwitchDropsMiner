//! PubSub wire messages (`wss://pubsub-edge.twitch.tv/v1`).

use serde::Deserialize;
use serde_json::{Value, json};

pub const PUBSUB_URL: &str = "wss://pubsub-edge.twitch.tv/v1";
/// Twitch allows 50 topics per connection.
pub const TOPICS_PER_SOCKET: usize = 50;

pub fn drops_topic(user_id: u64) -> String {
    format!("user-drop-events.{user_id}")
}

pub fn notifications_topic(user_id: u64) -> String {
    format!("onsite-notifications.{user_id}")
}

pub fn playback_topic(channel_id: u64) -> String {
    format!("video-playback-by-id.{channel_id}")
}

pub fn listen(topics: &[String], token: &str, nonce: &str) -> Value {
    json!({
        "type": "LISTEN",
        "nonce": nonce,
        "data": {"topics": topics, "auth_token": token},
    })
}

pub fn ping() -> Value {
    json!({"type": "PING"})
}

/// What a frame from Twitch means to us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Pong,
    /// Twitch asks us to reconnect.
    Reconnect,
    /// Reply to LISTEN; `error` is empty on success.
    Response {
        nonce: String,
        error: String,
    },
    Message {
        topic: String,
        event: Event,
    },
    /// A frame we do not understand. Kept so callers can log it.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    DropProgress {
        drop_id: String,
        current_minutes: u32,
        required_minutes: u32,
    },
    DropClaim {
        drop_id: String,
        claim_id: String,
    },
    StreamUp,
    StreamDown,
    ViewCount(u64),
    /// Anything else on a known topic (commercials, notifications, ...).
    Other(String),
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    nonce: String,
    #[serde(default)]
    error: String,
    data: Option<MessageData>,
}

#[derive(Deserialize)]
struct MessageData {
    topic: String,
    message: String,
}

#[derive(Deserialize)]
struct Inner {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    data: Value,
    viewers: Option<u64>,
}

pub fn parse_frame(text: &str) -> Frame {
    let Ok(envelope) = serde_json::from_str::<Envelope>(text) else {
        return Frame::Unknown(text.to_owned());
    };
    match envelope.kind.as_str() {
        "PONG" => Frame::Pong,
        "RECONNECT" => Frame::Reconnect,
        "RESPONSE" => Frame::Response {
            nonce: envelope.nonce,
            error: envelope.error,
        },
        "MESSAGE" => match envelope.data {
            Some(d) => match serde_json::from_str::<Inner>(&d.message) {
                Ok(inner) => Frame::Message {
                    topic: d.topic,
                    event: event(inner),
                },
                Err(_) => Frame::Unknown(text.to_owned()),
            },
            None => Frame::Unknown(text.to_owned()),
        },
        _ => Frame::Unknown(text.to_owned()),
    }
}

fn event(inner: Inner) -> Event {
    let text = |key: &str| {
        inner
            .data
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let number = |key: &str| {
        inner
            .data
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    match inner.kind.as_str() {
        "drop-progress" => match (
            text("drop_id"),
            number("current_progress_min"),
            number("required_progress_min"),
        ) {
            (Some(drop_id), Some(current_minutes), Some(required_minutes)) => Event::DropProgress {
                drop_id,
                current_minutes,
                required_minutes,
            },
            _ => Event::Other(inner.kind),
        },
        "drop-claim" => match (text("drop_id"), text("drop_instance_id")) {
            (Some(drop_id), Some(claim_id)) => Event::DropClaim { drop_id, claim_id },
            _ => Event::Other(inner.kind),
        },
        "stream-up" => Event::StreamUp,
        "stream-down" => Event::StreamDown,
        "viewcount" => Event::ViewCount(inner.viewers.unwrap_or(0)),
        _ => Event::Other(inner.kind),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(topic: &str, inner: &str) -> String {
        json!({"type": "MESSAGE", "data": {"topic": topic, "message": inner}}).to_string()
    }

    #[test]
    fn parses_drop_progress() {
        let inner = r#"{"type":"drop-progress","data":{"drop_id":"d1","current_progress_min":3,"required_progress_min":10}}"#;
        assert_eq!(
            parse_frame(&message("user-drop-events.1", inner)),
            Frame::Message {
                topic: "user-drop-events.1".into(),
                event: Event::DropProgress {
                    drop_id: "d1".into(),
                    current_minutes: 3,
                    required_minutes: 10
                }
            }
        );
    }

    #[test]
    fn parses_drop_claim_and_stream_state() {
        let claim = r#"{"type":"drop-claim","data":{"drop_id":"d1","drop_instance_id":"c9"}}"#;
        assert!(matches!(
            parse_frame(&message("t", claim)),
            Frame::Message {
                event: Event::DropClaim { .. },
                ..
            }
        ));
        let view = r#"{"type":"viewcount","viewers":42}"#;
        assert!(matches!(
            parse_frame(&message("t", view)),
            Frame::Message {
                event: Event::ViewCount(42),
                ..
            }
        ));
        assert!(matches!(
            parse_frame(&message("t", r#"{"type":"stream-down"}"#)),
            Frame::Message {
                event: Event::StreamDown,
                ..
            }
        ));
    }

    #[test]
    fn parses_control_frames() {
        assert_eq!(parse_frame(r#"{"type":"PONG"}"#), Frame::Pong);
        assert_eq!(parse_frame(r#"{"type":"RECONNECT"}"#), Frame::Reconnect);
        assert_eq!(
            parse_frame(r#"{"type":"RESPONSE","nonce":"n","error":"ERR_BADAUTH"}"#),
            Frame::Response {
                nonce: "n".into(),
                error: "ERR_BADAUTH".into()
            }
        );
        assert!(matches!(parse_frame("not json"), Frame::Unknown(_)));
    }

    #[test]
    fn malformed_progress_is_other_not_a_panic() {
        let inner = r#"{"type":"drop-progress","data":{"drop_id":"d1"}}"#;
        assert!(matches!(
            parse_frame(&message("t", inner)),
            Frame::Message {
                event: Event::Other(_),
                ..
            }
        ));
    }

    #[test]
    fn listen_frame_shape() {
        let frame = listen(&[drops_topic(7)], "tok", "n1");
        assert_eq!(frame["data"]["topics"][0], "user-drop-events.7");
        assert_eq!(frame["data"]["auth_token"], "tok");
    }
}
