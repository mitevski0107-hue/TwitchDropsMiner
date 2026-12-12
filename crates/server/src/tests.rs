use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use std::sync::Arc;
use tdm_runtime::miner::{Command, MinerHandle, Snapshot};
use tdm_runtime::update::Updater;
use tokio::sync::{mpsc, watch};
use tower::ServiceExt;

use super::*;

fn rig(config: Config) -> (Router, mpsc::Receiver<Command>, watch::Sender<Snapshot>) {
    let (snap_tx, snap_rx) = watch::channel(Snapshot::default());
    let (cmd_tx, cmd_rx) = mpsc::channel(8);
    (
        router(
            MinerHandle {
                snapshot: snap_rx,
                commands: cmd_tx,
            },
            config,
        ),
        cmd_rx,
        snap_tx,
    )
}

fn get(uri: &str, host: &str) -> Request<Body> {
    Request::get(uri)
        .header(header::HOST, host)
        .body(Body::empty())
        .expect("request")
}

fn post(uri: &str, host: &str, tdm: bool) -> Request<Body> {
    let mut b = Request::post(uri).header(header::HOST, host);
    if tdm {
        b = b.header("x-tdm", "1");
    }
    b.body(Body::empty()).expect("request")
}

#[tokio::test]
async fn serves_index_and_state_on_loopback() {
    let (app, _rx, _tx) = rig(Config::default());
    let page = app
        .clone()
        .oneshot(get("/", "localhost:8080"))
        .await
        .expect("index");
    assert_eq!(page.status(), StatusCode::OK);
    let state = app
        .oneshot(get("/api/state", "127.0.0.1:8080"))
        .await
        .expect("state");
    assert_eq!(state.status(), StatusCode::OK);
    let body = state.into_body().collect().await.expect("body").to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(v["status"]["state"], "starting");
}

#[tokio::test]
async fn foreign_host_header_is_refused_without_a_password() {
    let (app, _rx, _tx) = rig(Config::default());
    let res = app
        .oneshot(get("/api/state", "evil.example:8080"))
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "dns rebinding blocked");
}

#[tokio::test]
async fn writes_need_the_custom_header_and_reach_the_miner() {
    let (app, mut rx, _tx) = rig(Config::default());
    let no = app
        .clone()
        .oneshot(post("/api/reload", "localhost", false))
        .await
        .expect("res");
    assert_eq!(no.status(), StatusCode::FORBIDDEN);
    assert!(rx.try_recv().is_err(), "nothing was sent");
    let yes = app
        .oneshot(post("/api/reload", "localhost", true))
        .await
        .expect("res");
    assert_eq!(yes.status(), StatusCode::ACCEPTED);
    assert!(matches!(rx.recv().await, Some(Command::Reload)));
}

#[tokio::test]
async fn settings_are_validated_and_forwarded() {
    let (app, mut rx, _tx) = rig(Config::default());
    let ok = Request::put("/api/settings")
        .header(header::HOST, "localhost")
        .header("x-tdm", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"priority":["Alpha"],"mode":"ending_soonest"}"#,
        ))
        .expect("req");
    assert_eq!(
        app.clone().oneshot(ok).await.expect("res").status(),
        StatusCode::ACCEPTED
    );
    match rx.recv().await {
        Some(Command::SetSettings(s)) => {
            assert_eq!(s.priority, vec!["Alpha".to_string()]);
            assert_eq!(s.mode, tdm_engine::PriorityMode::EndingSoonest);
        }
        other => panic!("unexpected {other:?}"),
    }
    let long = "x".repeat(300);
    let bad = Request::put("/api/settings")
        .header(header::HOST, "localhost")
        .header("x-tdm", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(format!(r#"{{"priority":["{long}"]}}"#)))
        .expect("req");
    assert_eq!(
        app.oneshot(bad).await.expect("res").status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn client_switch_parses_kind() {
    let (app, mut rx, _tx) = rig(Config::default());
    let req = Request::put("/api/client")
        .header(header::HOST, "localhost")
        .header("x-tdm", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"kind":"smartbox"}"#))
        .expect("req");
    assert_eq!(
        app.oneshot(req).await.expect("res").status(),
        StatusCode::ACCEPTED
    );
    assert!(matches!(
        rx.recv().await,
        Some(Command::SetClient(ClientKind::Smartbox))
    ));
}

#[tokio::test]
async fn update_endpoints_need_an_updater_and_report_its_status() {
    let (app, _rx, _tx) = rig(Config::default());
    let none = app
        .oneshot(get("/api/update", "localhost"))
        .await
        .expect("res");
    assert_eq!(none.status(), StatusCode::NOT_FOUND);

    let updater = Arc::new(Updater::new(
        reqwest_client(),
        "0.1.0",
        std::env::temp_dir().join("tdm-test.exe"),
        false,
        |_| {},
    ));
    let (snap_tx, snap_rx) = watch::channel(Snapshot::default());
    let (cmd_tx, _cmd_rx) = mpsc::channel(8);
    let _keep = snap_tx;
    let app = router(
        MinerHandle {
            snapshot: snap_rx,
            commands: cmd_tx,
        },
        Config {
            password: None,
            updater: Some(updater.clone()),
        },
    );
    let res = app
        .clone()
        .oneshot(get("/api/update", "localhost"))
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.expect("body").to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(v["current"], "0.1.0");
    assert_eq!(v["available"], false);

    let put = Request::put("/api/update/auto")
        .header(header::HOST, "localhost")
        .header("x-tdm", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"enabled":true}"#))
        .expect("req");
    assert_eq!(
        app.oneshot(put).await.expect("res").status(),
        StatusCode::NO_CONTENT
    );
    assert!(updater.status().auto, "the choice is applied");
}

fn reqwest_client() -> reqwest::Client {
    reqwest::Client::new()
}

fn basic(pass: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("user:{pass}"))
    )
}

#[tokio::test]
async fn password_protects_everything_except_health() {
    let (app, _rx, _tx) = rig(Config {
        password: Some("s3cret".into()),
        updater: None,
    });
    let host = "192.168.1.5:8080";
    let none = app
        .clone()
        .oneshot(get("/api/state", host))
        .await
        .expect("res");
    assert_eq!(none.status(), StatusCode::UNAUTHORIZED);
    assert!(none.headers().contains_key(header::WWW_AUTHENTICATE));
    let wrong = Request::get("/api/state")
        .header(header::HOST, host)
        .header(header::AUTHORIZATION, basic("nope"))
        .body(Body::empty())
        .expect("req");
    assert_eq!(
        app.clone().oneshot(wrong).await.expect("res").status(),
        StatusCode::UNAUTHORIZED
    );
    let right = Request::get("/api/state")
        .header(header::HOST, host)
        .header(header::AUTHORIZATION, basic("s3cret"))
        .body(Body::empty())
        .expect("req");
    assert_eq!(
        app.clone().oneshot(right).await.expect("res").status(),
        StatusCode::OK
    );
    assert_eq!(
        app.oneshot(get("/api/health", host))
            .await
            .expect("res")
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn refuses_to_listen_publicly_without_a_password() {
    let (snap_tx, snap_rx) = watch::channel(Snapshot::default());
    let (cmd_tx, _cmd_rx) = mpsc::channel(1);
    let _keep = snap_tx;
    let handle = MinerHandle {
        snapshot: snap_rx,
        commands: cmd_tx,
    };
    let err = serve(
        handle,
        "0.0.0.0:0".parse().expect("addr"),
        Config::default(),
    )
    .await;
    assert!(err.is_err());
}

#[test]
fn constant_time_compare_and_host_parsing() {
    assert!(constant_time_eq(b"abc", b"abc"));
    assert!(!constant_time_eq(b"abc", b"abd"));
    assert!(!constant_time_eq(b"abc", b"abcd"));
    assert!(
        is_loopback_host("[::1]:80")
            && is_loopback_host("localhost")
            && !is_loopback_host("10.0.0.1:80")
    );
}

#[tokio::test]
async fn notification_settings_are_validated_before_reaching_the_miner() {
    let (app, mut rx, _tx) = rig(Config::default());
    let put = |body: &str| {
        Request::put("/api/notifications")
            .header(header::HOST, "localhost")
            .header("x-tdm", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_owned()))
            .expect("req")
    };
    let bad = put(r#"{"discord_webhook":"https://evil.example/api/webhooks/1/a"}"#);
    assert_eq!(
        app.clone().oneshot(bad).await.expect("res").status(),
        StatusCode::BAD_REQUEST
    );
    assert!(rx.try_recv().is_err());
    let good = put(r#"{"discord_webhook":"https://discord.com/api/webhooks/1/a"}"#);
    assert_eq!(
        app.oneshot(good).await.expect("res").status(),
        StatusCode::ACCEPTED
    );
    assert!(matches!(
        rx.recv().await,
        Some(Command::SetNotifications(_))
    ));
}

#[tokio::test]
async fn serves_the_favicon_and_icon() {
    let (app, _rx, _tx) = rig(Config::default());
    for (path, kind) in [("/favicon.ico", "image/x-icon"), ("/icon.png", "image/png")] {
        let res = app
            .clone()
            .oneshot(get(path, "localhost:1"))
            .await
            .expect("res");
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        assert_eq!(res.headers()[header::CONTENT_TYPE], kind);
        let body = res.into_body().collect().await.expect("body").to_bytes();
        assert!(body.len() > 1000, "{path} is a real image");
    }
}
