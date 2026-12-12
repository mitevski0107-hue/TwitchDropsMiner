//! Property tests: whatever Twitch and the user throw at us, `choose` must
//! never pick something that cannot earn, never pick an excluded game, and
//! be deterministic.

use proptest::prelude::*;

use crate::choose::testkit::*;
use crate::choose::{can_earn, choose};
use crate::settings::{PriorityMode, Settings};

fn mode() -> impl Strategy<Value = PriorityMode> {
    prop_oneof![
        Just(PriorityMode::PriorityOnly),
        Just(PriorityMode::EndingSoonest),
        Just(PriorityMode::LowAvailabilityFirst),
    ]
}

proptest! {
    #[test]
    fn choice_is_always_valid(
        n_games in 1usize..4,
        // (game index, days left, minutes done, linked)
        camps in prop::collection::vec((0usize..4, 1i64..20, 0u32..120, any::<bool>()), 0..8),
        // (game index, viewers, drops_enabled)
        streams in prop::collection::vec((0usize..4, 0u64..1000, any::<bool>()), 0..8),
        prio_len in 0usize..4,
        excluded in prop::option::of(0usize..4),
        mine_unlinked in any::<bool>(),
        mode in mode(),
        current in prop::option::of(0u64..8),
    ) {
        let games: Vec<_> = (0..n_games).map(|i| game(i as u64 + 1, &format!("G{i}"))).collect();
        let campaigns: Vec<_> = camps.iter().enumerate().map(|(i, (g, days, done, linked))| {
            let mut c = campaign(&format!("c{i}"), games[g % n_games].clone(), *days,
                vec![drop(&format!("d{i}"), 120, *done)]);
            c.linked = *linked;
            c
        }).collect();
        let candidates: Vec<_> = streams.iter().enumerate().map(|(i, (g, v, de))| {
            live(i as u64, &games[g % n_games], *v, *de)
        }).collect();
        let mut settings = Settings {
            priority: (0..prio_len.min(n_games)).map(|i| format!("g{i}")).collect(),
            mode,
            mine_unlinked,
            ..Settings::default()
        };
        if let Some(e) = excluded {
            settings.exclude.insert(format!("G{}", e % n_games));
        }

        let first = choose(&campaigns, &candidates, &settings, current, now());
        let again = choose(&campaigns, &candidates, &settings, current, now());
        prop_assert_eq!(&first, &again, "deterministic");

        if let Some(pick) = first {
            let camp = campaigns.iter().find(|c| c.id == pick.campaign_id);
            prop_assert!(camp.is_some());
            let camp = camp.unwrap_or(&campaigns[0]);
            prop_assert!(!settings.is_excluded(&camp.game.name));
            prop_assert!(camp.linked || settings.mine_unlinked);
            let stream = candidates.iter().find(|c| c.stream.channel_id == pick.channel_id);
            prop_assert!(stream.is_some());
            if let Some(s) = stream {
                prop_assert!(can_earn(camp, &s.stream));
            }
        }
    }
}
