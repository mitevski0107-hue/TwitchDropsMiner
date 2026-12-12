//! Everything that touches the outside world: HTTP, websockets, disk.
#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::field_reassign_with_default
    )
)]

pub mod config_update;
pub mod error;
pub mod login;
pub mod miner;
pub mod net;
pub mod notify;
pub mod pubsub;
pub mod scan;
pub mod store;
pub mod update;
pub mod watch;

pub use error::RuntimeError;
pub use miner::{Command, Miner, MinerHandle, Snapshot, Timing};
pub use net::{Endpoints, Twitch};
pub use store::{AppPrefs, LinkRecord, Session, Store};
