//! Typed Twitch protocol: GQL operations, response parsing, PubSub, HLS.
//!
//! No network and no policy live here. Everything is a pure function of its
//! input, so it can be tested against recorded responses.
#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::field_reassign_with_default
    )
)]

pub mod config;
pub mod error;
pub mod hls;
pub mod models;
pub mod parse;
pub mod pubsub;

pub use config::{ClientKind, Operation, ProtocolConfig};
pub use error::ProtocolError;
