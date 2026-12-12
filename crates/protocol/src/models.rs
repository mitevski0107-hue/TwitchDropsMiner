//! Clean domain types. Raw Twitch JSON is converted into these by `parse`.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Game {
    pub id: u64,
    pub name: String,
    pub slug: Option<String>,
}

impl Game {
    /// "Special Events" and "IRL" campaigns can be earned on any channel that
    /// has drops enabled, whatever it is playing.
    pub fn is_special(&self) -> bool {
        matches!(self.id, 509_663 | 509_672)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Benefit {
    pub id: String,
    pub name: String,
    pub image_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedDrop {
    pub id: String,
    pub name: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub required_minutes: u32,
    pub current_minutes: u32,
    /// Set once Twitch hands out a claim id (drop earned, not yet claimed).
    pub claim_id: Option<String>,
    pub is_claimed: bool,
    pub benefits: Vec<Benefit>,
    /// Drops that must be claimed before this one starts counting.
    pub preconditions: Vec<String>,
}

impl TimedDrop {
    pub fn is_complete(&self) -> bool {
        self.current_minutes >= self.required_minutes
    }

    pub fn minutes_left(&self) -> u32 {
        self.required_minutes.saturating_sub(self.current_minutes)
    }

    /// True while this drop can still progress at `now`.
    pub fn is_active(&self, now: DateTime<Utc>) -> bool {
        !self.is_claimed && self.starts_at <= now && now < self.ends_at
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AclChannel {
    pub id: u64,
    pub login: String,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Campaign {
    pub id: String,
    pub name: String,
    pub game: Game,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    /// Is the account linked to the game, so drops are really earned.
    pub linked: bool,
    /// `linked` is a fact (Twitch said so, or progress was seen) and not a
    /// guess. Campaigns found through live channels start as a guess.
    #[serde(default)]
    pub link_verified: bool,
    pub link_url: Option<String>,
    /// Empty means any channel streaming the game with drops enabled.
    pub channels: Vec<AclChannel>,
    pub drops: Vec<TimedDrop>,
}

impl Campaign {
    pub fn is_active(&self, now: DateTime<Utc>) -> bool {
        self.starts_at <= now && now < self.ends_at
    }

    /// Copies progress (minutes, claim ids) from the same campaign as seen in
    /// the inventory, which is the only place Twitch reports it.
    pub fn absorb_progress(&mut self, from: &Campaign) {
        for drop in &mut self.drops {
            if let Some(other) = from.drops.iter().find(|d| d.id == drop.id) {
                drop.current_minutes = drop.current_minutes.max(other.current_minutes);
                drop.is_claimed |= other.is_claimed;
                if drop.claim_id.is_none() {
                    drop.claim_id.clone_from(&other.claim_id);
                }
            }
        }
        // the inventory states the link status as a fact; a guess must yield to it
        if from.link_verified {
            self.linked = from.linked;
            self.link_verified = true;
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub campaigns: Vec<Campaign>,
    /// Benefit id -> when it was last awarded. Benefits, not drops.
    pub claimed_benefits: HashMap<String, DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stream {
    pub channel_id: u64,
    pub login: String,
    pub display_name: Option<String>,
    pub broadcast_id: Option<String>,
    pub viewers: u64,
    pub title: Option<String>,
    pub game: Option<Game>,
    pub drops_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackToken {
    pub value: String,
    pub signature: String,
}

/// What `DropCurrentSessionContext` reports for the channel being watched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentDrop {
    pub drop_id: String,
    pub minutes: u32,
}
