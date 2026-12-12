//! PubSub client: real-time drop progress, claims and stream up/down.
//!
//! Twitch allows 50 topics per socket, so topics are split into shards, one
//! task and one socket each. A shard reconnects by itself with backoff.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tdm_protocol::pubsub::{self, Event, Frame, TOPICS_PER_SOCKET};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    Event {
        topic: String,
        event: Event,
    },
    /// Twitch refused our token; the user has to log in again.
    BadAuth,
}

#[derive(Debug, Clone)]
pub struct Options {
    pub url: String,
    pub ping_every: Duration,
    pub reconnect_base: Duration,
}

impl Options {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ping_every: Duration::from_secs(240),
            reconnect_base: Duration::from_secs(2),
        }
    }
}

pub struct PubSub {
    topics: watch::Sender<Vec<String>>,
    manager: JoinHandle<()>,
}

impl PubSub {
    pub fn start(options: Options, token: String) -> (Self, mpsc::Receiver<Incoming>) {
        let (events_tx, events_rx) = mpsc::channel(256);
        let (topics_tx, topics_rx) = watch::channel(Vec::new());
        let manager = tokio::spawn(manage(options, token, topics_rx, events_tx));
        (
            Self {
                topics: topics_tx,
                manager,
            },
            events_rx,
        )
    }

    /// Replaces the full topic list. Unchanged shards keep their socket.
    pub fn set_topics(&self, mut topics: Vec<String>) {
        topics.sort();
        topics.dedup();
        self.topics.send_replace(topics);
    }
}

impl Drop for PubSub {
    fn drop(&mut self) {
        self.manager.abort();
    }
}

async fn manage(
    options: Options,
    token: String,
    mut topics: watch::Receiver<Vec<String>>,
    events: mpsc::Sender<Incoming>,
) {
    // The JoinSet owns the shard tasks: when the manager is aborted or dropped,
    // the set is dropped with it and every socket task is aborted too.
    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut shards: HashMap<usize, (Vec<String>, AbortHandle)> = HashMap::new();
    loop {
        let wanted: Vec<Vec<String>> = topics
            .borrow_and_update()
            .chunks(TOPICS_PER_SOCKET)
            .map(<[String]>::to_vec)
            .collect();
        for (index, chunk) in wanted.iter().enumerate() {
            let unchanged = shards.get(&index).is_some_and(|(have, _)| have == chunk);
            if !unchanged {
                if let Some((_, handle)) = shards.remove(&index) {
                    handle.abort();
                }
                let handle = tasks.spawn(shard(
                    options.clone(),
                    token.clone(),
                    chunk.clone(),
                    events.clone(),
                ));
                shards.insert(index, (chunk.clone(), handle));
            }
        }
        let stale: Vec<usize> = shards
            .keys()
            .copied()
            .filter(|i| *i >= wanted.len())
            .collect();
        for index in stale {
            if let Some((_, handle)) = shards.remove(&index) {
                handle.abort();
            }
        }
        // reap finished/aborted tasks so the set does not grow
        while tasks.try_join_next().is_some() {}
        if topics.changed().await.is_err() {
            break;
        }
    }
}

async fn shard(
    options: Options,
    token: String,
    topics: Vec<String>,
    events: mpsc::Sender<Incoming>,
) {
    let mut failures: u32 = 0;
    loop {
        match run_socket(&options, &token, &topics, &events).await {
            Ok(Exit::Closed) => failures = 0,
            Ok(Exit::ReceiverGone) => return,
            Err(_) => failures = failures.saturating_add(1),
        }
        let delay = options.reconnect_base * 2u32.saturating_pow(failures.min(5));
        tokio::time::sleep(delay.min(Duration::from_secs(60))).await;
    }
}

enum Exit {
    /// Twitch asked us to reconnect or the socket closed cleanly.
    Closed,
    ReceiverGone,
}

async fn run_socket(
    options: &Options,
    token: &str,
    topics: &[String],
    events: &mpsc::Sender<Incoming>,
) -> Result<Exit, String> {
    let (mut socket, _) = tokio_tungstenite::connect_async(options.url.as_str())
        .await
        .map_err(|e| e.to_string())?;
    let listen = pubsub::listen(topics, token, "tdm-listen").to_string();
    socket
        .send(Message::text(listen))
        .await
        .map_err(|e| e.to_string())?;
    let mut ping = tokio::time::interval(options.ping_every);
    ping.tick().await; // first tick is immediate
    loop {
        tokio::select! {
            _ = ping.tick() => {
                socket.send(Message::text(pubsub::ping().to_string()))
                    .await.map_err(|e| e.to_string())?;
            }
            frame = socket.next() => {
                let Some(frame) = frame else { return Ok(Exit::Closed) };
                match frame.map_err(|e| e.to_string())? {
                    Message::Text(text) => match pubsub::parse_frame(&text) {
                        Frame::Message { topic, event } => {
                            if events.send(Incoming::Event { topic, event }).await.is_err() {
                                return Ok(Exit::ReceiverGone);
                            }
                        }
                        Frame::Reconnect => return Ok(Exit::Closed),
                        Frame::Response { error, .. } if error == "ERR_BADAUTH" => {
                            if events.send(Incoming::BadAuth).await.is_err() {
                                return Ok(Exit::ReceiverGone);
                            }
                        }
                        Frame::Response { .. } | Frame::Pong | Frame::Unknown(_) => {}
                    },
                    Message::Close(_) => return Ok(Exit::Closed),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::net::TcpListener;

    use super::*;

    async fn fake_twitch(frames: Vec<String>) -> (String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("handshake");
            let mut received = Vec::new();
            if let Some(Ok(Message::Text(first))) = ws.next().await {
                received.push(first.to_string());
            }
            for frame in frames {
                ws.send(Message::text(frame)).await.expect("send");
            }
            // keep the socket open until the client goes away
            while let Some(Ok(_)) = ws.next().await {}
            received
        });
        (url, handle)
    }

    fn message(topic: &str, inner: serde_json::Value) -> String {
        json!({"type":"MESSAGE","data":{"topic":topic,"message":inner.to_string()}}).to_string()
    }

    #[tokio::test]
    async fn listens_then_forwards_events() {
        let frames = vec![
            json!({"type":"RESPONSE","nonce":"tdm-listen","error":""}).to_string(),
            message(
                "user-drop-events.1",
                json!({"type":"drop-progress","data":{"drop_id":"d","current_progress_min":4,"required_progress_min":9}}),
            ),
        ];
        let (url, server) = fake_twitch(frames).await;
        let (pubsub, mut rx) = PubSub::start(Options::new(url), "TOKEN".into());
        pubsub.set_topics(vec!["user-drop-events.1".into()]);
        let got = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timeout")
            .expect("event");
        assert_eq!(
            got,
            Incoming::Event {
                topic: "user-drop-events.1".into(),
                event: Event::DropProgress {
                    drop_id: "d".into(),
                    current_minutes: 4,
                    required_minutes: 9
                },
            }
        );
        drop(pubsub);
        let received = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("timeout")
            .expect("join");
        assert!(received[0].contains("LISTEN") && received[0].contains("user-drop-events.1"));
    }

    #[tokio::test]
    async fn bad_auth_is_surfaced() {
        let frames = vec![json!({"type":"RESPONSE","nonce":"n","error":"ERR_BADAUTH"}).to_string()];
        let (url, _server) = fake_twitch(frames).await;
        let (pubsub, mut rx) = PubSub::start(Options::new(url), "T".into());
        pubsub.set_topics(vec!["t.1".into()]);
        let got = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timeout");
        assert_eq!(got, Some(Incoming::BadAuth));
    }

    #[tokio::test]
    async fn reconnects_after_reconnect_frame() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            // first connection: ask to reconnect; second: send an event
            for round in 0..2 {
                let (stream, _) = listener.accept().await.expect("accept");
                let mut ws = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("handshake");
                let _ = ws.next().await; // LISTEN
                let frame = if round == 0 {
                    json!({"type":"RECONNECT"}).to_string()
                } else {
                    message("t.1", json!({"type":"stream-down"}))
                };
                ws.send(Message::text(frame)).await.expect("send");
                while let Some(Ok(_)) = ws.next().await {}
            }
        });
        let mut options = Options::new(url);
        options.reconnect_base = Duration::from_millis(5);
        let (pubsub, mut rx) = PubSub::start(options, "T".into());
        pubsub.set_topics(vec!["t.1".into()]);
        let got = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timeout");
        assert_eq!(
            got,
            Some(Incoming::Event {
                topic: "t.1".into(),
                event: Event::StreamDown
            })
        );
    }
}
