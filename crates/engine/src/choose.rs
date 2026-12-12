use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use tdm_protocol::models::{Campaign, Stream, TimedDrop};

use crate::settings::{PriorityMode, Settings};

/// A live channel that might be worth watching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub stream: Stream,
}

/// What to watch next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub campaign_id: String,
    pub drop_id: String,
    pub channel_id: u64,
    pub login: String,
}

/// Can this live stream earn this campaign's drops?
pub fn can_earn(campaign: &Campaign, stream: &Stream) -> bool {
    // special-event campaigns are earned on any listed channel, whatever it plays
    let right_game =
        campaign.game.is_special() || stream.game.as_ref().map(|g| g.id) == Some(campaign.game.id);
    if !right_game {
        return false;
    }
    if campaign.channels.is_empty() {
        stream.drops_enabled
    } else {
        campaign.channels.iter().any(|c| c.id == stream.channel_id)
    }
}

/// The drop that should be progressing now: first one with its preconditions
/// claimed that can still finish before it expires. Complete-but-unclaimed
/// drops are handled by `claimable`, not here.
pub fn next_drop(campaign: &Campaign, now: DateTime<Utc>) -> Option<&TimedDrop> {
    let claimed: HashSet<&str> = campaign
        .drops
        .iter()
        .filter(|d| d.is_claimed)
        .map(|d| d.id.as_str())
        .collect();
    campaign
        .drops
        .iter()
        .filter(|d| d.is_active(now) && !d.is_complete())
        .filter(|d| d.preconditions.iter().all(|p| claimed.contains(p.as_str())))
        // upstream #1202: skip drops that cannot finish in time
        .filter(|d| now + Duration::minutes(i64::from(d.minutes_left())) <= d.ends_at)
        .min_by_key(|d| (d.minutes_left(), d.id.as_str()))
}

/// Why a campaign is not worth mining, if it is not.
pub(crate) fn skip_reason(
    campaign: &Campaign,
    settings: &Settings,
    now: DateTime<Utc>,
) -> Option<crate::explain::Skip> {
    use crate::explain::Skip;
    if settings.is_excluded(&campaign.game.name) {
        return Some(Skip::Excluded);
    }
    if settings.mode == PriorityMode::PriorityOnly
        && settings.priority_index(&campaign.game.name).is_none()
    {
        return Some(Skip::NotInPriority);
    }
    if !campaign.is_active(now) {
        return Some(if now < campaign.starts_at {
            Skip::NotStarted
        } else {
            Skip::Expired
        });
    }
    if !campaign.linked && !settings.mine_unlinked {
        return Some(Skip::NotLinked);
    }
    if next_drop(campaign, now).is_none() {
        return Some(Skip::NothingEarnable);
    }
    None
}

/// Campaigns worth mining, best first.
pub fn ranked<'a>(
    campaigns: &'a [Campaign],
    settings: &Settings,
    now: DateTime<Utc>,
) -> Vec<&'a Campaign> {
    let mut eligible: Vec<&Campaign> = campaigns
        .iter()
        .filter(|c| skip_reason(c, settings, now).is_none())
        .collect();
    let mut per_game: HashMap<u64, usize> = HashMap::new();
    for c in &eligible {
        *per_game.entry(c.game.id).or_default() += 1;
    }
    eligible.sort_by_key(|c| {
        let prio = settings.priority_index(&c.game.name);
        let tail = match settings.mode {
            PriorityMode::PriorityOnly | PriorityMode::EndingSoonest => 0,
            PriorityMode::LowAvailabilityFirst => per_game.get(&c.game.id).copied().unwrap_or(0),
        };
        (
            prio.unwrap_or(usize::MAX),
            // proven games first: no time is lost probing guesses while a sure thing waits
            !c.link_verified,
            tail,
            c.ends_at,
            c.id.clone(),
        )
    });
    eligible
}

/// Picks what to watch. Stays on `current` while it can still earn the best
/// campaign, so the miner does not hop between equal channels.
pub fn choose(
    campaigns: &[Campaign],
    candidates: &[Candidate],
    settings: &Settings,
    current: Option<u64>,
    now: DateTime<Utc>,
) -> Option<Choice> {
    for campaign in ranked(campaigns, settings, now) {
        let Some(drop) = next_drop(campaign, now) else {
            continue;
        };
        let mut able: Vec<&Candidate> = candidates
            .iter()
            .filter(|c| can_earn(campaign, &c.stream))
            .collect();
        if able.is_empty() {
            continue;
        }
        // channels named by the campaign first, then the most watched
        able.sort_by_key(|c| {
            (
                Reverse(c.stream.channel_id == current.unwrap_or(0)),
                !campaign
                    .channels
                    .iter()
                    .any(|a| a.id == c.stream.channel_id),
                Reverse(c.stream.viewers),
                c.stream.channel_id,
            )
        });
        let pick = &able[0].stream;
        return Some(Choice {
            campaign_id: campaign.id.clone(),
            drop_id: drop.id.clone(),
            channel_id: pick.channel_id,
            login: pick.login.clone(),
        });
    }
    None
}

/// Drops that were earned and carry a claim id.
pub fn claimable(campaigns: &[Campaign]) -> Vec<(&str, &str)> {
    campaigns
        .iter()
        .flat_map(|c| &c.drops)
        .filter(|d| !d.is_claimed && d.is_complete())
        .filter_map(|d| d.claim_id.as_deref().map(|claim| (d.id.as_str(), claim)))
        .collect()
}

#[cfg(test)]
pub(crate) mod testkit {
    use chrono::TimeZone;
    use tdm_protocol::models::{AclChannel, Game};

    use super::*;

    pub fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
            .single()
            .unwrap_or_default()
    }

    pub fn game(id: u64, name: &str) -> Game {
        Game {
            id,
            name: name.to_owned(),
            slug: None,
        }
    }

    pub fn drop(id: &str, required: u32, current: u32) -> TimedDrop {
        TimedDrop {
            id: id.to_owned(),
            name: id.to_owned(),
            starts_at: now() - Duration::days(1),
            ends_at: now() + Duration::days(5),
            required_minutes: required,
            current_minutes: current,
            claim_id: None,
            is_claimed: false,
            benefits: vec![],
            preconditions: vec![],
        }
    }

    pub fn campaign(id: &str, g: Game, days_left: i64, drops: Vec<TimedDrop>) -> Campaign {
        Campaign {
            id: id.to_owned(),
            name: id.to_owned(),
            game: g,
            starts_at: now() - Duration::days(2),
            ends_at: now() + Duration::days(days_left),
            linked: true,
            link_verified: true,
            link_url: None,
            channels: vec![],
            drops,
        }
    }

    pub fn acl(id: u64) -> AclChannel {
        AclChannel {
            id,
            login: format!("ch{id}"),
            display_name: None,
        }
    }

    pub fn live(channel_id: u64, g: &Game, viewers: u64, drops_enabled: bool) -> Candidate {
        Candidate {
            stream: Stream {
                channel_id,
                login: format!("ch{channel_id}"),
                display_name: None,
                broadcast_id: Some("b".into()),
                viewers,
                title: None,
                game: Some(g.clone()),
                drops_enabled,
            },
        }
    }

    pub fn prio(names: &[&str]) -> Settings {
        Settings {
            priority: names.iter().map(|n| (*n).to_owned()).collect(),
            ..Settings::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::*;
    use super::*;

    #[test]
    fn priority_order_beats_end_date() {
        let (a, b) = (game(1, "Alpha"), game(2, "Beta"));
        let camps = vec![
            campaign("beta", b.clone(), 1, vec![drop("d1", 60, 0)]),
            campaign("alpha", a.clone(), 9, vec![drop("d2", 60, 0)]),
        ];
        let cands = vec![live(10, &a, 5, true), live(20, &b, 50, true)];
        let got = choose(&camps, &cands, &prio(&["Alpha", "Beta"]), None, now());
        assert_eq!(got.map(|c| c.campaign_id), Some("alpha".to_string()));
    }

    #[test]
    fn priority_only_ignores_other_games() {
        let a = game(1, "Alpha");
        let camps = vec![campaign("alpha", a.clone(), 3, vec![drop("d", 60, 0)])];
        let cands = vec![live(10, &a, 5, true)];
        assert!(choose(&camps, &cands, &Settings::default(), None, now()).is_none());
        let mut open = Settings::default();
        open.mode = PriorityMode::EndingSoonest;
        assert!(choose(&camps, &cands, &open, None, now()).is_some());
    }

    #[test]
    fn ending_soonest_orders_the_rest() {
        let (a, b) = (game(1, "Alpha"), game(2, "Beta"));
        let camps = vec![
            campaign("late", a.clone(), 9, vec![drop("d1", 60, 0)]),
            campaign("soon", b.clone(), 2, vec![drop("d2", 60, 0)]),
        ];
        let cands = vec![live(10, &a, 5, true), live(20, &b, 5, true)];
        let s = Settings {
            mode: PriorityMode::EndingSoonest,
            ..Settings::default()
        };
        assert_eq!(
            choose(&camps, &cands, &s, None, now()).map(|c| c.campaign_id),
            Some("soon".into())
        );
    }

    #[test]
    fn excluded_game_is_never_chosen_even_if_in_priority() {
        let a = game(1, "Alpha");
        let camps = vec![campaign("alpha", a.clone(), 3, vec![drop("d", 60, 0)])];
        let cands = vec![live(10, &a, 5, true)];
        let mut s = prio(&["alpha"]);
        s.exclude.insert("ALPHA".into());
        assert!(choose(&camps, &cands, &s, None, now()).is_none());
    }

    #[test]
    fn unlinked_needs_opt_in() {
        let a = game(1, "Alpha");
        let mut c = campaign("alpha", a.clone(), 3, vec![drop("d", 60, 0)]);
        c.linked = false;
        let cands = vec![live(10, &a, 5, true)];
        let mut s = prio(&["Alpha"]);
        assert!(choose(&[c.clone()], &cands, &s, None, now()).is_none());
        s.mine_unlinked = true;
        assert!(choose(&[c], &cands, &s, None, now()).is_some());
    }

    #[test]
    fn channel_must_have_drops_enabled_or_be_in_acl() {
        let a = game(1, "Alpha");
        let open = campaign("open", a.clone(), 3, vec![drop("d", 60, 0)]);
        assert!(
            choose(
                std::slice::from_ref(&open),
                &[live(10, &a, 5, false)],
                &prio(&["Alpha"]),
                None,
                now()
            )
            .is_none()
        );
        let mut acl_only = open;
        acl_only.channels = vec![acl(77)];
        let cands = vec![live(10, &a, 999, true), live(77, &a, 1, false)];
        let got = choose(&[acl_only], &cands, &prio(&["Alpha"]), None, now());
        assert_eq!(
            got.map(|c| c.channel_id),
            Some(77),
            "ACL channel wins and drops_enabled is irrelevant"
        );
    }

    #[test]
    fn special_event_campaigns_are_earned_on_any_listed_channel() {
        let special = game(509_663, "Special Events");
        let chatting = game(509_658, "Just Chatting");
        let mut camp = campaign("sp", special, 3, vec![drop("d", 60, 0)]);
        camp.channels = vec![acl(10)];
        let mut s = prio(&["Special Events"]);
        s.mode = PriorityMode::EndingSoonest;
        let got = choose(
            &[camp.clone()],
            &[live(10, &chatting, 5, true)],
            &s,
            None,
            now(),
        );
        assert_eq!(got.map(|c| c.channel_id), Some(10));
        let other = choose(&[camp], &[live(11, &chatting, 5, true)], &s, None, now());
        assert!(
            other.is_none(),
            "channels not named by the campaign still do not count"
        );
    }

    #[test]
    fn proven_games_are_mined_before_guesses_of_equal_priority() {
        let (a, b) = (game(1, "Alpha"), game(2, "Beta"));
        let mut guess = campaign("guess", a.clone(), 1, vec![drop("d1", 60, 0)]);
        guess.link_verified = false; // ends sooner but nobody knows if it is linked
        let proven = campaign("proven", b.clone(), 9, vec![drop("d2", 60, 0)]);
        let cands = vec![live(1, &a, 1, true), live(2, &b, 1, true)];
        let s = Settings {
            mode: PriorityMode::EndingSoonest,
            ..Settings::default()
        };
        let got = choose(&[guess.clone(), proven.clone()], &cands, &s, None, now());
        assert_eq!(got.map(|c| c.campaign_id), Some("proven".into()));
        // but an explicit priority still wins over proof
        let mut s2 = s.clone();
        s2.priority = vec!["Alpha".into()];
        let got = choose(&[guess, proven], &cands, &s2, None, now());
        assert_eq!(got.map(|c| c.campaign_id), Some("guess".into()));
    }

    #[test]
    fn wrong_game_stream_is_rejected() {
        let (a, b) = (game(1, "Alpha"), game(2, "Beta"));
        let camps = vec![campaign("alpha", a, 3, vec![drop("d", 60, 0)])];
        assert!(
            choose(
                &camps,
                &[live(10, &b, 5, true)],
                &prio(&["Alpha"]),
                None,
                now()
            )
            .is_none()
        );
    }

    #[test]
    fn sticks_to_current_channel_when_still_valid() {
        let a = game(1, "Alpha");
        let camps = vec![campaign("alpha", a.clone(), 3, vec![drop("d", 60, 0)])];
        let cands = vec![live(10, &a, 5, true), live(20, &a, 500, true)];
        assert_eq!(
            choose(&camps, &cands, &prio(&["Alpha"]), None, now()).map(|c| c.channel_id),
            Some(20)
        );
        assert_eq!(
            choose(&camps, &cands, &prio(&["Alpha"]), Some(10), now()).map(|c| c.channel_id),
            Some(10)
        );
    }

    #[test]
    fn preconditions_gate_the_next_drop() {
        let a = game(1, "Alpha");
        let mut second = drop("second", 30, 0);
        second.preconditions = vec!["first".into()];
        let camp = campaign("c", a, 3, vec![drop("first", 60, 10), second]);
        assert_eq!(
            next_drop(&camp, now()).map(|d| d.id.as_str()),
            Some("first")
        );
    }

    #[test]
    fn skips_drop_that_cannot_finish_before_it_ends() {
        let a = game(1, "Alpha");
        let mut d = drop("d", 600, 0);
        d.ends_at = now() + Duration::minutes(30);
        let camp = campaign("c", a, 3, vec![d]);
        assert!(next_drop(&camp, now()).is_none());
    }

    #[test]
    fn claimable_needs_complete_and_claim_id() {
        let a = game(1, "Alpha");
        let mut done = drop("done", 60, 60);
        done.claim_id = Some("inst".into());
        let waiting = drop("waiting", 60, 60); // complete but no claim id yet
        let camp = campaign("c", a, 3, vec![done, waiting]);
        assert_eq!(claimable(&[camp]), vec![("done", "inst")]);
    }

    #[test]
    fn low_availability_first_prefers_games_with_fewer_campaigns() {
        let (a, b) = (game(1, "Alpha"), game(2, "Beta"));
        let camps = vec![
            campaign("a1", a.clone(), 1, vec![drop("d1", 60, 0)]),
            campaign("a2", a.clone(), 2, vec![drop("d2", 60, 0)]),
            campaign("b1", b.clone(), 9, vec![drop("d3", 60, 0)]),
        ];
        let cands = vec![live(1, &a, 1, true), live(2, &b, 1, true)];
        let s = Settings {
            mode: PriorityMode::LowAvailabilityFirst,
            ..Settings::default()
        };
        assert_eq!(
            choose(&camps, &cands, &s, None, now()).map(|c| c.campaign_id),
            Some("b1".into())
        );
    }
}
