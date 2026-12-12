use tdm_protocol::ProtocolError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("{0}")]
    Protocol(#[from] ProtocolError),
    #[error("Twitch GQL error: {0}")]
    Gql(String),
    #[error("not logged in")]
    NotLoggedIn,
    #[error("login rejected by Twitch: {0}")]
    LoginRejected(String),
    #[error("login code expired")]
    LoginExpired,
    #[error("storage error: {0}")]
    Storage(String),
    #[error("websocket error: {0}")]
    Socket(String),
}

impl From<std::io::Error> for RuntimeError {
    fn from(e: std::io::Error) -> Self {
        Self::Storage(e.to_string())
    }
}

impl From<serde_json::Error> for RuntimeError {
    fn from(e: serde_json::Error) -> Self {
        Self::Storage(e.to_string())
    }
}
