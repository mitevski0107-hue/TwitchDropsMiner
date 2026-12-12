#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::field_reassign_with_default
)]
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tdm_protocol::parse;

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

const INVENTORY: &str = include_str!("fixtures/inventory.json");
const AVAILABLE: &str = include_str!("fixtures/available_drops.json");
const DIRECTORY: &str = include_str!("fixtures/directory.json");
const CURRENT: &str = include_str!("fixtures/current_drop.json");

#[test]
fn inventory_parses_progress_and_skips_unusable_campaigns() {
    let inv = parse::inventory(&fixture(INVENTORY)).map_err(|e| e.to_string());
    let inv = inv.unwrap_or_default();
    assert_eq!(inv.campaigns.len(), 1, "campaign without a game is dropped");
    let c = &inv.campaigns[0];
    assert_eq!(c.game.id, 1001);
    assert_eq!(c.game.slug.as_deref(), Some("game-one"));
    assert!(c.linked && c.link_verified, "the inventory states it");
    assert_eq!(c.channels.len(), 1);
    assert_eq!(c.channels[0].id, 55);
    assert_eq!(c.drops[0].current_minutes, 30);
    assert_eq!(c.drops[0].minutes_left(), 30);
    assert_eq!(c.drops[1].claim_id.as_deref(), Some("inst9"));
    assert!(c.drops[1].is_complete());
    assert_eq!(c.drops[1].preconditions, vec!["d1".to_string()]);
    assert!(inv.claimed_benefits.contains_key("b9"));
}

#[test]
fn available_drops_builds_campaign_without_start_or_link_info() {
    let list = parse::available_drops(&fixture(AVAILABLE)).unwrap_or_default();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].game.name, "Game Two");
    assert!(!list[0].linked);
    assert_eq!(
        list[0].starts_at,
        Utc.with_ymd_and_hms(2026, 12, 5, 0, 0, 0)
            .single()
            .unwrap_or_default()
    );
}

#[test]
fn available_drops_null_channel_is_empty_not_error() {
    let list = parse::available_drops(&json!({"data": {"channel": null}}));
    assert_eq!(list.map(|l| l.len()).ok(), Some(0));
}

#[test]
fn directory_skips_streams_without_broadcaster() {
    let streams = parse::directory(&fixture(DIRECTORY), true).unwrap_or_default();
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].login, "streamer");
    assert!(streams[0].drops_enabled);
    assert_eq!(streams[0].viewers, 120);
}

#[test]
fn current_drop_and_null_session() {
    let cur = parse::current_drop(&fixture(CURRENT)).ok().flatten();
    assert_eq!(
        cur.map(|c| (c.drop_id, c.minutes)),
        Some(("d1".to_string(), 31))
    );
    let none = parse::current_drop(&json!({"data":{"currentUser":{"dropCurrentSession":null}}}));
    assert!(matches!(none, Ok(None)));
}

#[test]
fn missing_field_error_names_the_place() {
    let err = parse::inventory(&json!({"data": {}}));
    let text = err.map(|_| String::new()).unwrap_or_else(|e| e.to_string());
    assert!(text.starts_with("Inventory: missing"), "got: {text}");
}

#[test]
fn merge_keeps_inventory_only_campaigns_and_marks_claimed_benefits() {
    let inv = parse::inventory(&fixture(INVENTORY)).unwrap_or_default();
    let avail = parse::available_drops(&fixture(AVAILABLE)).unwrap_or_default();
    let merged = parse::merge(avail, &inv);
    assert_eq!(merged.len(), 2);
    // sorted by end date: c2 (12-20) before c1 (12-31)
    assert_eq!(merged[0].id, "c2");
    assert_eq!(merged[1].drops[0].current_minutes, 30);
}

#[test]
fn claim_result_accepts_already_claimed_and_rejects_errors() {
    let ok = json!({"data": {"claimDropRewards": {"status": "DROP_INSTANCE_ALREADY_CLAIMED"}}});
    assert!(parse::claim_result(&ok).is_ok());
    let bad = json!({"data": {"claimDropRewards": {"status": "NOPE"}}});
    assert!(parse::claim_result(&bad).is_err());
    let errs = json!({"data": {"errors": [{"message": "x"}], "claimDropRewards": null}});
    assert!(parse::claim_result(&errs).is_err());
}

#[test]
fn playback_token_parses() {
    let t = parse::playback_token(
        &json!({"data":{"streamPlaybackAccessToken":{"value":"v","signature":"s"}}}),
    );
    assert_eq!(
        t.map(|t| (t.value, t.signature)).ok(),
        Some(("v".to_string(), "s".to_string()))
    );
}

#[test]
fn stream_info_offline_is_none() {
    let offline = json!({"data":{"user":{"id":"5","displayName":"X","stream":null}}});
    assert!(matches!(parse::stream_info(&offline, "x"), Ok(None)));
    let live = json!({"data":{"user":{"id":"5","displayName":"X",
        "stream":{"id":"77","viewersCount":3,"game":{"id":"1001","displayName":"Game One"}},
        "broadcastSettings":{"title":"hi"}}}});
    let s = parse::stream_info(&live, "x").ok().flatten();
    assert_eq!(s.as_ref().map(|s| s.channel_id), Some(5));
    assert_eq!(s.and_then(|s| s.title), Some("hi".to_string()));
}

#[test]
fn dashboard_null_is_empty_and_filters_expired() {
    let none = parse::dashboard_ids(&json!({"data":{"currentUser":{"dropCampaigns":null}}}));
    assert_eq!(none.map(|v| v.len()).ok(), Some(0));
    let mixed = json!({"data":{"currentUser":{"dropCampaigns":[
        {"id":"a","status":"ACTIVE"},{"id":"b","status":"EXPIRED"},{"id":"c","status":"UPCOMING"}]}}});
    assert_eq!(
        parse::dashboard_ids(&mixed).ok(),
        Some(vec!["a".to_string(), "c".to_string()])
    );
}

#[test]
fn campaign_details_and_hidden_campaign() {
    let body = json!({"data":{"user":{"dropCampaign": fixture(AVAILABLE)["data"]["channel"]["viewerDropCampaigns"][0].clone()}}});
    let got = parse::campaign_details(&body).ok().flatten();
    assert_eq!(got.map(|c| c.id), Some("c2".to_string()));
    let hidden = json!({"data":{"user":{"dropCampaign":null}}});
    assert!(matches!(parse::campaign_details(&hidden), Ok(None)));
}

#[test]
fn slug_redirect_parses_game() {
    let body = json!({"data":{"game":{"id":"7","slug":"game-seven","displayName":"Game Seven"}}});
    let g = parse::slug_redirect(&body).ok().flatten();
    assert_eq!(g.and_then(|g| g.slug), Some("game-seven".to_string()));
    assert!(matches!(
        parse::slug_redirect(&json!({"data":{"game":null}})),
        Ok(None)
    ));
}

#[test]
fn discovered_campaigns_inherit_link_state_or_assume_linked() {
    let mut found = parse::available_drops(&fixture(AVAILABLE)).unwrap_or_default();
    assert!(!found[0].linked, "the raw parse has no link info");
    // new game: assume linked
    let none = std::collections::HashMap::new();
    parse::infer_linked(&mut found, &[], &none);
    assert!(
        found[0].linked && !found[0].link_verified,
        "a guess, not a fact"
    );
    // known game, not linked: stay not linked
    let inv = parse::inventory(&fixture(INVENTORY)).unwrap_or_default();
    let mut other_game = inv.campaigns[0].clone();
    other_game.game.id = found[0].game.id;
    other_game.linked = false;
    other_game.link_verified = true;
    parse::infer_linked(&mut found, &[other_game], &none);
    assert!(!found[0].linked && found[0].link_verified);
    // earlier findings win over everything
    let remembered = std::collections::HashMap::from([(found[0].game.id, true)]);
    parse::infer_linked(&mut found, &[], &remembered);
    assert!(found[0].linked && found[0].link_verified);
}

#[test]
fn drop_streams_page_parses_and_skips_unusable_nodes() {
    let body = json!({"data":{"streams":{"pageInfo":{"hasNextPage":true},"edges":[
        {"cursor":"c1","node":{"id":"9","viewersCount":5,"title":"t",
          "game":{"id":"1","displayName":"G","slug":"g"},"broadcaster":{"id":"7","login":"l","displayName":"L"}}},
        {"cursor":"c2","node":{"id":"10","viewersCount":1,"game":null,"broadcaster":{"id":"8","login":"m"}}},
        {"cursor":"c3","node":null}]}}});
    let page = parse::drop_streams(&body).expect("page");
    assert_eq!(page.streams.len(), 1);
    assert_eq!(page.streams[0].login, "l");
    assert!(page.streams[0].drops_enabled);
    assert_eq!(
        page.cursor.as_deref(),
        Some("c3"),
        "cursor is the last edge, used or not"
    );
    assert!(page.has_next);
    let none = parse::drop_streams(&json!({"data":{"streams":null}})).expect("empty");
    assert!(none.streams.is_empty() && !none.has_next);
    assert!(parse::drop_streams(&json!({"errors":[{"message":"nope"}]})).is_err());
}

#[test]
fn special_games_are_recognised() {
    let special = tdm_protocol::models::Game {
        id: 509_663,
        name: "Special Events".into(),
        slug: None,
    };
    let normal = tdm_protocol::models::Game {
        id: 1,
        name: "G".into(),
        slug: None,
    };
    assert!(special.is_special() && !normal.is_special());
}
