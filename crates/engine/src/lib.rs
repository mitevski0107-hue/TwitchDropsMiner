//! Pure mining policy. No network, no clock: callers pass `now`.
//!
//! Given what Twitch reported (campaigns, live channels) and the user's
//! settings, decide what to watch, what to claim, and why nothing is
//! happening when nothing is.
#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::field_reassign_with_default
    )
)]

pub mod choose;
pub mod explain;
pub mod settings;
pub mod stall;

pub use choose::{Candidate, Choice, can_earn, choose, claimable, next_drop, ranked};
pub use explain::{Reason, explain};
pub use settings::{PriorityMode, Settings};
pub use stall::{Health, StallDetector};

#[cfg(test)]
mod props;
