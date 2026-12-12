//! "Why isn't it mining?" One plain reason per situation, with a fix.

use chrono::{DateTime, Utc};
use serde::Serialize;
use tdm_protocol::models::Campaign;

use crate::choose::{Candidate, can_earn, next_drop, ranked, skip_reason};
use crate::settings::Settings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Skip {
    Excluded,
    NotInPriority,
    NotStarted,
    Expired,
    NotLinked,
    NothingEarnable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    /// Everything is fine and a channel is being watched.
    Mining { campaign: String, channel: String },
    /// Twitch reports no campaigns at all.
    NoCampaigns,
    /// Campaigns exist but none pass the filters; `details` says why per game.
    NothingEligible { details: Vec<String> },
    /// An eligible campaign exists but no live channel can earn it.
    NoLiveChannel { campaign: String, game: String },
}

impl Reason {
    /// One sentence for a human, including what to do about it.
    pub fn text(&self) -> String {
        match self {
            Self::Mining { campaign, channel } => {
                format!("Mining \"{campaign}\" on {channel}.")
            }
            Self::NoCampaigns => "Twitch returned no drop campaigns. Check that you are logged in \
                and that the campaign list loaded; try Reload."
                .to_owned(),
            Self::NothingEligible { details } => format!(
                "Campaigns exist, but none can be mined: {}",
                details.join("; ")
            ),
            Self::NoLiveChannel { campaign, game } => format!(
                "\"{campaign}\" is waiting: no live {game} channel with drops enabled was found. \
                 It starts as soon as one goes live."
            ),
        }
    }
}

fn skip_text(c: &Campaign, skip: Skip) -> String {
    let game = &c.game.name;
    match skip {
        Skip::Excluded => format!("{game} is on your exclude list"),
        Skip::NotInPriority => format!("{game} is not in your priority list"),
        Skip::NotStarted => format!("{game} campaign \"{}\" has not started yet", c.name),
        Skip::Expired => format!("{game} campaign \"{}\" has ended", c.name),
        Skip::NotLinked => format!("your account is not linked to {game}"),
        Skip::NothingEarnable => {
            format!(
                "{game} campaign \"{}\" has no drop left that can still be earned",
                c.name
            )
        }
    }
}

/// Explains the current state. `watching` is the login of the channel being
/// watched, if any.
pub fn explain(
    campaigns: &[Campaign],
    candidates: &[Candidate],
    settings: &Settings,
    watching: Option<&str>,
    now: DateTime<Utc>,
) -> Reason {
    if campaigns.is_empty() {
        return Reason::NoCampaigns;
    }
    let order = ranked(campaigns, settings, now);
    if order.is_empty() {
        let mut details: Vec<String> = campaigns
            .iter()
            .filter_map(|c| skip_reason(c, settings, now).map(|s| skip_text(c, s)))
            .collect();
        details.sort();
        details.dedup();
        return Reason::NothingEligible { details };
    }
    for campaign in &order {
        if next_drop(campaign, now).is_none() {
            continue;
        }
        if let Some(channel) = candidates
            .iter()
            .find(|c| can_earn(campaign, &c.stream) && Some(c.stream.login.as_str()) == watching)
        {
            return Reason::Mining {
                campaign: campaign.name.clone(),
                channel: channel.stream.login.clone(),
            };
        }
    }
    let first = order[0];
    Reason::NoLiveChannel {
        campaign: first.name.clone(),
        game: first.game.name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::choose::testkit::*;

    #[test]
    fn no_campaigns() {
        assert_eq!(
            explain(&[], &[], &Settings::default(), None, now()),
            Reason::NoCampaigns
        );
    }

    #[test]
    fn explains_why_each_game_is_skipped() {
        let a = game(1, "Alpha");
        let mut unlinked = campaign("c", a, 3, vec![drop("d", 60, 0)]);
        unlinked.linked = false;
        let reason = explain(&[unlinked], &[], &prio(&["Alpha"]), None, now());
        assert!(
            reason.text().contains("not linked to Alpha"),
            "{}",
            reason.text()
        );
    }

    #[test]
    fn waiting_for_a_channel() {
        let a = game(1, "Alpha");
        let camp = campaign("c", a, 3, vec![drop("d", 60, 0)]);
        let reason = explain(&[camp], &[], &prio(&["Alpha"]), None, now());
        assert!(matches!(reason, Reason::NoLiveChannel { .. }));
    }

    #[test]
    fn mining_when_watching_a_valid_channel() {
        let a = game(1, "Alpha");
        let camp = campaign("c", a.clone(), 3, vec![drop("d", 60, 0)]);
        let cands = vec![live(10, &a, 5, true)];
        let reason = explain(&[camp], &cands, &prio(&["Alpha"]), Some("ch10"), now());
        assert!(matches!(reason, Reason::Mining { .. }));
    }
}
