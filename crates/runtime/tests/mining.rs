#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::field_reassign_with_default
)]
//! End to end: the whole miner against a mock Twitch.

use std::time::Duration;

use serde_json::{Value, json};
use tdm_engine::Settings;
use tdm_protocol::ProtocolConfig;
use tdm_runtime::miner::{Command, MinerHandle, Snapshot, Status};
use tdm_runtime::{Endpoints, Miner, Session, Store, Timing, Twitch};
use wiremock::matchers::{body_partial_json, body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn timing() -> Timing {
    Timing {
        watch_interval: Duration::from_millis(120),
        progress_delay: Duration::from_millis(30),
        refresh_interval: Duration::from_secs(3600),
        idle_retry: Duration::from_millis(200),
        idle_rescan: Duration::from_millis(200),
        stall_after: Duration::from_secs(300),
        login_poll: Some(Duration::from_millis(10)),
    }
}

fn session() -> Session {
    Session {
        client_id: "c".into(),
        user_id: 1,
        login: "me".into(),
        device_id: "dev".into(),
        access_token: "tok".into(),
        refresh_token: None,
        expires_at: None,
    }
}

fn inventory(drop_self: Value) -> Value {
    json!({"data":{"currentUser":{"inventory":{
        "dropCampaignsInProgress":[{
            "id":"c1","name":"Spring Drops","status":"ACTIVE",
            "game":{"id":"1001","displayName":"Game One","slug":"game-one"},
            "startAt":"2020-01-01T00:00:00Z","endAt":"2099-01-01T00:00:00Z",
            "self":{"isAccountConnected":true},
            "allow":{"isEnabled":true,"channels":[{"id":"55","name":"streamer","displayName":"Streamer"}]},
            "timeBasedDrops":[{"id":"d1","name":"Hat","startAt":"2020-01-01T00:00:00Z","endAt":"2099-01-01T00:00:00Z",
                "requiredMinutesWatched":60,"benefitEdges":[{"benefit":{"id":"b1","name":"Hat","imageAssetURL":null}}],
                "self": drop_self,"preconditionDrops":null}]}],
        "gameEventDrops":[]}}}})
}

async fn op(server: &MockServer, name: &str, body: Value) {
    Mock::given(method("POST"))
        .and(path("/gql"))
        .and(body_partial_json(json!({"operationName": name})))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn mount_world(server: &MockServer, drop_self: Value) {
    op(server, "Inventory", inventory(drop_self)).await;
    op(
        server,
        "ViewerDropsDashboard",
        json!({"data":{"currentUser":{"dropCampaigns":null}}}),
    )
    .await;
    op(server, "DirectoryPage_Game", json!({"data":{"game":null}})).await;
    op(
        server,
        "VideoPlayerStreamInfoOverlayChannel",
        json!({"data":{"user":{
        "id":"55","displayName":"Streamer",
        "stream":{"id":"900","viewersCount":10,"game":{"id":"1001","displayName":"Game One"}},
        "broadcastSettings":{"title":"live"}}}}),
    )
    .await;
    op(
        server,
        "PlaybackAccessToken",
        json!({"data":{"streamPlaybackAccessToken":{"value":"v","signature":"s"}}}),
    )
    .await;
    op(
        server,
        "DropCurrentSessionContext",
        json!({"data":{"currentUser":{"dropCurrentSession":
        {"dropID":"d1","currentMinutesWatched":31}}}}),
    )
    .await;
    let addr = server.address();
    Mock::given(method("GET"))
        .and(path("/api/channel/hls/streamer.m3u8"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!("#EXTM3U\nhttp://{addr}/low.m3u8\n")),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/low.m3u8"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(format!("#EXTM3U\nhttp://{addr}/seg1.ts\n")),
        )
        .mount(server)
        .await;
}

struct Rig {
    handle: MinerHandle,
    task: tokio::task::JoinHandle<()>,
    store: Store,
    _dir: tempfile::TempDir,
}

fn rig(server: &MockServer, logged_in: bool) -> Rig {
    rig_with_session(server, logged_in.then(session))
}

fn rig_with_session(server: &MockServer, saved: Option<Session>) -> Rig {
    rig_full(server, saved, None)
}

fn rig_full(
    server: &MockServer,
    saved: Option<Session>,
    notify: Option<tdm_runtime::notify::NotifyConfig>,
) -> Rig {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path()).expect("store");
    let mut settings = Settings::default();
    settings.priority = vec!["Game One".into()];
    store.save_settings(&settings).expect("settings");
    if let Some(saved) = saved {
        store.save_session(&saved).expect("session");
    }
    if let Some(notify) = notify {
        store.save_notify(&notify).expect("notify");
    }
    let endpoints = Endpoints {
        id: server.uri(),
        usher: server.uri(),
        gql: Some(format!("{}/gql", server.uri())),
        ..Endpoints::default()
    };
    let mut twitch = Twitch::new(ProtocolConfig::builtin(), endpoints).expect("twitch");
    twitch.retry_delay = Duration::from_millis(1);
    let (miner, handle) = Miner::new(twitch, store.clone(), timing(), false);
    let miner = miner.with_telegram_base(server.uri());
    Rig {
        handle,
        task: tokio::spawn(miner.run()),
        store,
        _dir: dir,
    }
}

async fn until(handle: &mut MinerHandle, what: &str, ok: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let wait = async {
        loop {
            {
                let snap = handle.snapshot.borrow_and_update();
                if ok(&snap) {
                    return snap.clone();
                }
            }
            if handle.snapshot.changed().await.is_err() {
                panic!("miner stopped while waiting for: {what}");
            }
        }
    };
    match tokio::time::timeout(Duration::from_secs(10), wait).await {
        Ok(snap) => snap,
        Err(_) => {
            let last = handle.snapshot.borrow().clone();
            panic!(
                "timed out waiting for: {what}\nstatus: {:?}\nreason: {}\nlog: {:#?}",
                last.status, last.reason, last.log
            );
        }
    }
}

async fn stop(rig: Rig) {
    let _ = rig.handle.commands.send(Command::Shutdown).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), rig.task).await;
}

#[tokio::test]
async fn mines_an_acl_campaign_and_reports_progress() {
    let server = MockServer::start().await;
    mount_world(
        &server,
        json!({"currentMinutesWatched":30,"dropInstanceID":null,"isClaimed":false}),
    )
    .await;
    Mock::given(method("HEAD"))
        .and(path("/seg1.ts"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut rig = rig(&server, true);

    let snap = until(
        &mut rig.handle,
        "mining with progress from CurrentDrop",
        |s| s.status == Status::Mining && s.watching.as_ref().is_some_and(|w| w.minutes == 31),
    )
    .await;
    let w = snap.watching.expect("watching");
    assert_eq!(
        (w.channel.as_str(), w.campaign.as_str(), w.required_minutes),
        ("streamer", "Spring Drops", 60)
    );
    assert!(snap.reason.starts_with("Mining"), "{}", snap.reason);
    let heads = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.method.as_str() == "HEAD")
        .count();
    assert!(heads >= 1, "segments were requested");
    stop(rig).await;
}

#[tokio::test]
async fn claims_a_finished_drop_exactly_once_and_records_it() {
    let server = MockServer::start().await;
    // first inventory: earned, claim id present. later ones: already claimed.
    Mock::given(method("POST"))
        .and(path("/gql"))
        .and(body_partial_json(json!({"operationName": "Inventory"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(inventory(
            json!({"currentMinutesWatched":60,"dropInstanceID":"inst1","isClaimed":false}),
        )))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_world(
        &server,
        json!({"currentMinutesWatched":60,"dropInstanceID":"inst1","isClaimed":true}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/gql"))
        .and(body_partial_json(
            json!({"operationName": "DropsPage_ClaimDropRewards",
            "variables": {"input": {"dropInstanceID": "inst1"}}}),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let mut rig = rig(&server, true);

    let snap = until(&mut rig.handle, "claim recorded", |s| !s.claims.is_empty()).await;
    assert_eq!(snap.claims[0].drop_name, "Hat");
    assert_eq!(rig.store.claims(10).len(), 1);
    tokio::time::sleep(Duration::from_millis(600)).await; // would double claim if buggy
    stop(rig).await; // wiremock verifies `expect(1)` when the server drops
}

#[tokio::test]
async fn without_a_session_it_asks_for_login_and_makes_no_requests() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, false);
    let snap = until(&mut rig.handle, "need login", |s| {
        s.status == Status::NeedLogin
    })
    .await;
    assert!(snap.reason.contains("Not logged in"));
    assert!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
    stop(rig).await;
}

#[tokio::test]
async fn login_command_runs_the_device_flow_and_saves_the_session() {
    let server = MockServer::start().await;
    mount_world(
        &server,
        json!({"currentMinutesWatched":0,"dropInstanceID":null,"isClaimed":false}),
    )
    .await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/oauth2/device")).respond_with(ResponseTemplate::new(200).set_body_json(
        json!({"device_code":"dc","user_code":"WXYZ1234","verification_uri":"https://example.invalid/activate","expires_in":600,"interval":1})))
        .mount(&server).await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token":"AT"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/oauth2/validate"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"client_id":"c","login":"newuser","user_id":"7"})),
        )
        .mount(&server)
        .await;
    let mut rig = rig(&server, false);

    until(&mut rig.handle, "need login", |s| {
        s.status == Status::NeedLogin
    })
    .await;
    rig.handle
        .commands
        .send(Command::StartLogin)
        .await
        .expect("send");
    let snap = until(&mut rig.handle, "logged in", |s| {
        s.user.as_deref() == Some("newuser")
    })
    .await;
    assert!(snap.login.is_none(), "prompt cleared after login");
    let saved = rig.store.load_session().expect("load").expect("saved");
    assert_eq!((saved.login.as_str(), saved.user_id), ("newuser", 7));
    stop(rig).await;
}

#[tokio::test]
async fn rejected_token_logs_out_and_removes_the_saved_session() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/gql"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let mut rig = rig(&server, true);
    until(&mut rig.handle, "need login after 401", |s| {
        s.status == Status::NeedLogin
    })
    .await;
    assert!(
        rig.store.load_session().expect("load").is_none(),
        "stale token removed"
    );
    stop(rig).await;
}

#[tokio::test]
async fn nothing_eligible_is_explained_in_words() {
    let server = MockServer::start().await;
    mount_world(
        &server,
        json!({"currentMinutesWatched":0,"dropInstanceID":null,"isClaimed":false}),
    )
    .await;
    let mut rig = rig(&server, true);
    // exclude the only game: the miner must say why it is idle
    let mut settings = Settings::default();
    settings.priority = vec!["Game One".into()];
    settings.exclude.insert("game one".into());
    rig.handle
        .commands
        .send(Command::SetSettings(settings))
        .await
        .expect("send");
    let snap = until(&mut rig.handle, "explained idle", |s| {
        s.reason.contains("exclude list")
    })
    .await;
    assert_eq!(snap.status, Status::Idle);
    stop(rig).await;
}

/// The default Smart TV path: the dashboard says nothing, so the only way to
/// find a campaign is asking live channels (batched GQL), and Twitch gives no
/// link info for what it returns.
#[tokio::test]
async fn discovers_and_mines_a_campaign_the_dashboard_hides() {
    let server = MockServer::start().await;
    op(
        &server,
        "Inventory",
        json!({"data":{"currentUser":{"inventory":{
        "dropCampaignsInProgress":[],"gameEventDrops":[]}}}}),
    )
    .await;
    op(
        &server,
        "ViewerDropsDashboard",
        json!({"data":{"currentUser":{"dropCampaigns":null}}}),
    )
    .await;
    op(
        &server,
        "DirectoryGameRedirect",
        json!({"data":{"game":{"id":"1001","slug":"game-one","displayName":"Game One"}}}),
    )
    .await;
    // the directory query must still carry the default `sort` option (deep merge)
    Mock::given(method("POST")).and(path("/gql"))
        .and(body_partial_json(json!({"operationName":"DirectoryPage_Game",
            "variables":{"slug":"game-one","options":{"sort":"RELEVANCE","systemFilters":["DROPS_ENABLED"]}}})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"game":{"streams":{"edges":[
            {"node":{"id":"900","title":"live","viewersCount":10,
              "broadcaster":{"id":"55","login":"streamer","displayName":"Streamer"},
              "game":{"id":"1001","displayName":"Game One","slug":"game-one"}}}]}}}})))
        .mount(&server).await;
    // batched: the body is a JSON array, so match on text
    Mock::given(method("POST")).and(path("/gql"))
        .and(body_string_contains("DropsHighlightService_AvailableDrops"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"data":{"channel":{"viewerDropCampaigns":[{
            "id":"found1","name":"Discovered","game":{"id":"1001","displayName":"Game One","slug":"game-one"},
            "endAt":"2099-01-01T00:00:00Z",
            "timeBasedDrops":[{"id":"dx","name":"Pin","startAt":"2020-01-01T00:00:00Z","endAt":"2099-01-01T00:00:00Z",
                "requiredMinutesWatched":30,"benefitEdges":[{"benefit":{"id":"bx","name":"Pin","imageAssetURL":null}}]}]}]}}}])))
        .mount(&server).await;
    op(&server, "VideoPlayerStreamInfoOverlayChannel", json!({"data":{"user":{"id":"55","displayName":"Streamer",
        "stream":{"id":"900","viewersCount":10,"game":{"id":"1001","displayName":"Game One"}},"broadcastSettings":{"title":"x"}}}})).await;
    op(
        &server,
        "PlaybackAccessToken",
        json!({"data":{"streamPlaybackAccessToken":{"value":"v","signature":"s"}}}),
    )
    .await;
    op(
        &server,
        "DropCurrentSessionContext",
        json!({"data":{"currentUser":{"dropCurrentSession":null}}}),
    )
    .await;
    let addr = server.address();
    Mock::given(method("GET"))
        .and(path("/api/channel/hls/streamer.m3u8"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!("#EXTM3U\nhttp://{addr}/low.m3u8\n")),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/low.m3u8"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(format!("#EXTM3U\nhttp://{addr}/seg1.ts\n")),
        )
        .mount(&server)
        .await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut rig = rig(&server, true);
    let snap = until(&mut rig.handle, "mining the discovered campaign", |s| {
        s.status == Status::Mining
    })
    .await;
    let w = snap.watching.expect("watching");
    assert_eq!(
        (w.channel.as_str(), w.campaign.as_str()),
        ("streamer", "Discovered")
    );
    assert!(
        snap.campaigns.iter().any(|c| c.id == "found1" && c.linked),
        "linked inferred for a new game"
    );
    stop(rig).await;
}

#[tokio::test]
async fn an_expired_token_is_renewed_with_the_refresh_token() {
    let server = MockServer::start().await;
    // the old token is refused everywhere; the new one is not matched here
    Mock::given(method("POST"))
        .and(path("/gql"))
        .and(header("authorization", "OAuth tok"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=R1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"access_token":"NEWTOK","refresh_token":"R2","expires_in":3600}),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/oauth2/validate"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"client_id":"c","login":"me","user_id":"1","expires_in":3600}),
            ),
        )
        .mount(&server)
        .await;
    mount_world(
        &server,
        json!({"currentMinutesWatched":0,"dropInstanceID":null,"isClaimed":false}),
    )
    .await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut saved = session();
    saved.refresh_token = Some("R1".into());
    let mut rig = rig_with_session(&server, Some(saved));
    until(&mut rig.handle, "mining after renewal", |s| {
        s.status == Status::Mining
    })
    .await;
    let now_saved = rig
        .store
        .load_session()
        .expect("load")
        .expect("still logged in");
    assert_eq!(now_saved.access_token, "NEWTOK");
    assert_eq!(now_saved.refresh_token.as_deref(), Some("R2"));
    assert!(now_saved.expires_at.is_some());
    stop(rig).await;
}

#[tokio::test]
async fn idle_scanning_is_slow_not_a_request_storm() {
    let server = MockServer::start().await;
    mount_world(
        &server,
        json!({"currentMinutesWatched":0,"dropInstanceID":null,"isClaimed":false}),
    )
    .await;
    let mut rig = rig(&server, true);
    let mut settings = Settings::default();
    settings.priority = vec!["Game One".into()];
    settings.exclude.insert("game one".into()); // nothing to mine, so the miner idles
    rig.handle
        .commands
        .send(Command::SetSettings(settings))
        .await
        .expect("send");
    until(&mut rig.handle, "idle", |s| {
        s.reason.contains("exclude list")
    })
    .await;
    let before = server.received_requests().await.unwrap_or_default().len();
    tokio::time::sleep(Duration::from_millis(1000)).await; // 5 rescans at 200 ms in this test
    let after = server.received_requests().await.unwrap_or_default().len();
    let per_rescan = (after - before) / 5 + 1;
    assert!(
        per_rescan <= 6,
        "a rescan with nothing to scan costs few requests, got ~{per_rescan}"
    );
    stop(rig).await;
}

#[tokio::test]
async fn a_claim_sends_a_telegram_message() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/gql"))
        .and(body_partial_json(json!({"operationName": "Inventory"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(inventory(
            json!({"currentMinutesWatched":60,"dropInstanceID":"inst1","isClaimed":false}),
        )))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_world(
        &server,
        json!({"currentMinutesWatched":60,"dropInstanceID":"inst1","isClaimed":true}),
    )
    .await;
    op(
        &server,
        "DropsPage_ClaimDropRewards",
        json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/bot123:ABC/sendMessage"))
        .and(body_partial_json(json!({"chat_id": "42"})))
        .and(body_string_contains("Claimed"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let notify = tdm_runtime::notify::NotifyConfig {
        telegram_token: Some("123:ABC".into()),
        telegram_chat: Some("42".into()),
        ..Default::default()
    };
    let mut rig = rig_full(&server, Some(session()), Some(notify));
    let snap = until(&mut rig.handle, "claim and notification setting", |s| {
        !s.claims.is_empty() && s.notifications.telegram
    })
    .await;
    assert!(!snap.notifications.discord);
    tokio::time::sleep(Duration::from_millis(500)).await; // the send is a background task
    stop(rig).await; // expect(1) is checked when the server drops
}

#[tokio::test]
async fn recovers_by_itself_after_twitch_errors() {
    let server = MockServer::start().await;
    // four 500s exhaust one GQL call's retries, so the first refresh fails
    Mock::given(method("POST"))
        .and(path("/gql"))
        .and(body_partial_json(json!({"operationName": "Inventory"})))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(4)
        .mount(&server)
        .await;
    mount_world(
        &server,
        json!({"currentMinutesWatched":30,"dropInstanceID":null,"isClaimed":false}),
    )
    .await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut rig = rig(&server, true);
    let failed = until(&mut rig.handle, "error shown", |s| {
        matches!(s.status, Status::Error(_))
    })
    .await;
    assert!(
        failed.log.iter().any(|l| l.level == "error"),
        "the failure is logged"
    );
    let ok = until(&mut rig.handle, "mining again", |s| {
        s.status == Status::Mining
    })
    .await;
    assert!(
        ok.user.is_some(),
        "still logged in: an outage must not log the user out"
    );
    stop(rig).await;
}

#[tokio::test]
async fn switches_to_another_channel_when_the_first_goes_offline() {
    let server = MockServer::start().await;
    let campaign = |channels: Value| {
        json!({"data":{"currentUser":{"inventory":{"dropCampaignsInProgress":[{
        "id":"c1","name":"Two Channels","game":{"id":"1001","displayName":"Game One","slug":"game-one"},
        "startAt":"2020-01-01T00:00:00Z","endAt":"2099-01-01T00:00:00Z","self":{"isAccountConnected":true},
        "allow":{"isEnabled":true,"channels":channels},
        "timeBasedDrops":[{"id":"d1","name":"Hat","startAt":"2020-01-01T00:00:00Z","endAt":"2099-01-01T00:00:00Z",
            "requiredMinutesWatched":60,"benefitEdges":[],"self":{"currentMinutesWatched":5,"dropInstanceID":null,"isClaimed":false}}]}],
        "gameEventDrops":[]}}}})
    };
    op(
        &server,
        "Inventory",
        campaign(json!([{"id":"55","name":"streamer"},{"id":"56","name":"other"}])),
    )
    .await;
    op(
        &server,
        "ViewerDropsDashboard",
        json!({"data":{"currentUser":{"dropCampaigns":null}}}),
    )
    .await;
    op(&server, "DirectoryPage_Game", json!({"data":{"game":null}})).await;
    op(
        &server,
        "DropCurrentSessionContext",
        json!({"data":{"currentUser":{"dropCurrentSession":null}}}),
    )
    .await;
    for (login, id, viewers) in [("streamer", "55", 10), ("other", "56", 5)] {
        Mock::given(method("POST")).and(path("/gql"))
            .and(body_partial_json(json!({"operationName":"VideoPlayerStreamInfoOverlayChannel","variables":{"channel":login}})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"user":{"id":id,"displayName":login,
                "stream":{"id":"900","viewersCount":viewers,"game":{"id":"1001","displayName":"Game One"}},
                "broadcastSettings":{"title":"x"}}}}))).mount(&server).await;
        Mock::given(method("POST"))
            .and(path("/gql"))
            .and(body_partial_json(
                json!({"operationName":"PlaybackAccessToken","variables":{"login":login}}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"data":{"streamPlaybackAccessToken":{"value":"v","signature":"s"}}}),
            ))
            .mount(&server)
            .await;
    }
    let addr = server.address();
    // the better channel's playlist says it is offline; the other one works
    Mock::given(method("GET"))
        .and(path("/api/channel/hls/streamer.m3u8"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"[{"error":"transcode does not exist"}]"#),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/channel/hls/other.m3u8"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!("#EXTM3U\nhttp://{addr}/low.m3u8\n")),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/low.m3u8"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(format!("#EXTM3U\nhttp://{addr}/seg1.ts\n")),
        )
        .mount(&server)
        .await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut rig = rig(&server, true);
    let snap = until(&mut rig.handle, "watching the second channel", |s| {
        s.watching.as_ref().is_some_and(|w| w.channel == "other") && s.status == Status::Mining
    })
    .await;
    assert!(
        snap.log
            .iter()
            .any(|l| l.text.contains("streamer is not usable")),
        "the first one was dropped, and said so"
    );
    stop(rig).await;
}

#[tokio::test]
async fn pause_stops_watching_and_resume_continues() {
    let server = MockServer::start().await;
    mount_world(
        &server,
        json!({"currentMinutesWatched":30,"dropInstanceID":null,"isClaimed":false}),
    )
    .await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut rig = rig(&server, true);
    until(&mut rig.handle, "mining", |s| s.status == Status::Mining).await;

    rig.handle
        .commands
        .send(Command::SetPaused(true))
        .await
        .expect("send");
    let paused = until(&mut rig.handle, "paused", |s| {
        s.paused && s.status == Status::Idle
    })
    .await;
    assert!(paused.watching.is_none());
    assert!(paused.reason.starts_with("Paused"), "{}", paused.reason);
    tokio::time::sleep(Duration::from_millis(300)).await; // let a pulse in flight finish
    let heads =
        |reqs: &[wiremock::Request]| reqs.iter().filter(|r| r.method.as_str() == "HEAD").count();
    let before = heads(&server.received_requests().await.unwrap_or_default());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after = heads(&server.received_requests().await.unwrap_or_default());
    assert_eq!(before, after, "no watch requests while paused");

    rig.handle
        .commands
        .send(Command::SetPaused(false))
        .await
        .expect("send");
    until(&mut rig.handle, "mining again", |s| {
        !s.paused && s.status == Status::Mining
    })
    .await;
    stop(rig).await;
}
