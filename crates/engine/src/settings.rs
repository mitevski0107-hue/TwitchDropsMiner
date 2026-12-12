use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// How games outside (or inside) the priority list are ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriorityMode {
    /// Only games in the priority list are mined, in list order.
    #[default]
    PriorityOnly,
    /// Priority list first, then everything else by campaign end date.
    EndingSoonest,
    /// Priority list first, then games with the fewest available campaigns.
    LowAvailabilityFirst,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Game names, most wanted first. Matching ignores case.
    pub priority: Vec<String>,
    /// Game names never mined.
    pub exclude: HashSet<String>,
    pub mode: PriorityMode,
    /// Mine campaigns of games whose account is not linked (no reward).
    pub mine_unlinked: bool,
}

pub(crate) fn norm(name: &str) -> String {
    name.trim().to_lowercase()
}

impl Settings {
    /// What a brand new install starts with: mine whatever is linked, ending
    /// soonest first. (`default()` stays "priority only" for people who
    /// saved an empty list on purpose.)
    pub fn first_run() -> Self {
        Self {
            mode: PriorityMode::EndingSoonest,
            ..Self::default()
        }
    }

    pub fn is_excluded(&self, game: &str) -> bool {
        let g = norm(game);
        self.exclude.iter().any(|e| norm(e) == g)
    }

    /// Position in the priority list, if present.
    pub fn priority_index(&self, game: &str) -> Option<usize> {
        let g = norm(game);
        self.priority.iter().position(|p| norm(p) == g)
    }
}
