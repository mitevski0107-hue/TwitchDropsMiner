use thiserror::Error;

/// Every parse failure names the place it happened, so a Twitch shape change
/// reads "Inventory: missing field `game`", not a stack trace.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("{context}: {source}")]
    Json {
        context: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("{context}: missing {what}")]
    Missing {
        context: &'static str,
        what: &'static str,
    },
    #[error("unknown GQL operation `{0}`")]
    UnknownOperation(String),
    #[error("Twitch returned an error: {0}")]
    Api(String),
}

impl ProtocolError {
    pub(crate) fn json(context: &'static str) -> impl FnOnce(serde_json::Error) -> Self {
        move |source| Self::Json { context, source }
    }

    pub(crate) fn missing(context: &'static str, what: &'static str) -> Self {
        Self::Missing { context, what }
    }
}
