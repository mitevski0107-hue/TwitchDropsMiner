//! Stall detection, the high-water-mark idea from the Go fork: repeated
//! notifications and successful requests do not count as progress, only a
//! higher minute count does.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Healthy,
    /// No new minute for longer than the threshold.
    Stalled {
        seconds: u64,
    },
}

#[derive(Debug, Clone)]
pub struct StallDetector {
    threshold_secs: u64,
    drop_id: Option<String>,
    high_water: u32,
    last_progress_at: u64,
}

impl StallDetector {
    pub fn new(threshold_secs: u64) -> Self {
        Self {
            threshold_secs,
            drop_id: None,
            high_water: 0,
            last_progress_at: 0,
        }
    }

    /// Start of a watch session (new channel, restart): the clock restarts.
    pub fn reset(&mut self, now_secs: u64) {
        self.drop_id = None;
        self.high_water = 0;
        self.last_progress_at = now_secs;
    }

    /// Feed the minutes Twitch reports for a drop.
    pub fn observe(&mut self, drop_id: &str, minutes: u32, now_secs: u64) {
        if self.drop_id.as_deref() != Some(drop_id) {
            self.drop_id = Some(drop_id.to_owned());
            self.high_water = minutes;
            self.last_progress_at = now_secs;
        } else if minutes > self.high_water {
            self.high_water = minutes;
            self.last_progress_at = now_secs;
        }
    }

    pub fn health(&self, now_secs: u64) -> Health {
        let idle = now_secs.saturating_sub(self.last_progress_at);
        if idle > self.threshold_secs {
            Health::Stalled { seconds: idle }
        } else {
            Health::Healthy
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalls_without_new_minutes_even_with_repeated_reports() {
        let mut d = StallDetector::new(300);
        d.reset(0);
        d.observe("a", 5, 10);
        d.observe("a", 5, 100); // same minutes again: not progress
        d.observe("a", 4, 200); // going backwards: not progress
        assert_eq!(d.health(250), Health::Healthy);
        assert_eq!(d.health(311), Health::Stalled { seconds: 301 });
    }

    #[test]
    fn real_progress_clears_the_stall() {
        let mut d = StallDetector::new(300);
        d.reset(0);
        d.observe("a", 5, 10);
        assert!(matches!(d.health(400), Health::Stalled { .. }));
        d.observe("a", 6, 400);
        assert_eq!(d.health(401), Health::Healthy);
    }

    #[test]
    fn switching_drops_restarts_the_clock() {
        let mut d = StallDetector::new(300);
        d.observe("a", 50, 0);
        d.observe("b", 1, 290);
        assert_eq!(d.health(500), Health::Healthy);
    }
}
