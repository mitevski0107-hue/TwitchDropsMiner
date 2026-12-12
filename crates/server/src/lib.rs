//! Local web API and dashboard for the miner.
//!
//! Security stance: loopback only by default. Binding any other address needs
//! a password. Without a password the `Host` header must be a loopback name
//! (blocks DNS rebinding), and every write needs the custom `x-tdm` header
//! (blocks cross-site form posts).
#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::field_reassign_with_default
    )
)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;
use tdm_engine::Settings;
use tdm_protocol::ClientKind;
use tdm_runtime::miner::{Command, MinerHandle};
use tdm_runtime::update::Updater;

const INDEX: &str = include_str!("../ui/index.html");
const FAVICON: &[u8] = include_bytes!("../ui/favicon.ico");
const ICON_PNG: &[u8] = include_bytes!("../ui/icon-192.png");
const MAX_LIST: usize = 500;
const MAX_NAME: usize = 200;

#[derive(Clone, Default)]
pub struct Config {
    /// When set, every request except `/api/health` needs this password
    /// (HTTP Basic, any user name).
    pub password: Option<String>,
    /// Enables the update endpoints.
    pub updater: Option<Arc<Updater>>,
}

struct App {
    handle: MinerHandle,
    config: Config,
}

type Shared = Arc<App>;

pub fn router(handle: MinerHandle, config: Config) -> Router {
    let app = Arc::new(App { handle, config });
    Router::new()
        .route("/", get(index))
        .route(
            "/favicon.ico",
            get(|| async { asset("image/x-icon", FAVICON) }),
        )
        .route("/icon.png", get(|| async { asset("image/png", ICON_PNG) }))
        .route("/api/health", get(health))
        .route("/api/state", get(state))
        .route("/api/events", get(events))
        .route(
            "/api/login",
            post(|s: State<Shared>| command(s, Command::StartLogin)),
        )
        .route(
            "/api/login/cancel",
            post(|s: State<Shared>| command(s, Command::CancelLogin)),
        )
        .route(
            "/api/logout",
            post(|s: State<Shared>| command(s, Command::Logout)),
        )
        .route(
            "/api/reload",
            post(|s: State<Shared>| command(s, Command::Reload)),
        )
        .route("/api/settings", put(set_settings))
        .route("/api/client", put(set_client))
        .route("/api/update", get(update_status))
        .route("/api/update/check", post(update_check))
        .route("/api/update/install", post(update_install))
        .route("/api/update/auto", put(update_auto))
        .route("/api/notifications", put(set_notifications))
        .route(
            "/api/notifications/test",
            post(|s: State<Shared>| command(s, Command::TestNotification)),
        )
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

/// Starts the server. Refuses a non-loopback address without a password.
pub async fn serve(handle: MinerHandle, addr: SocketAddr, config: Config) -> std::io::Result<()> {
    if !addr.ip().is_loopback() && config.password.is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to listen on a non-loopback address without a password",
        ));
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("dashboard on http://{}", listener.local_addr()?);
    axum::serve(listener, router(handle, config)).await
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

fn password_ok(headers: &HeaderMap, expected: &str) -> bool {
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let Some(encoded) = value.strip_prefix("Basic ") else {
        return false;
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else {
        return false;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return false;
    };
    let supplied = text.split_once(':').map_or(text.as_str(), |(_, pass)| pass);
    constant_time_eq(supplied.as_bytes(), expected.as_bytes())
}

fn host_name(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split_once(']').map_or(rest, |(h, _)| h);
    }
    host.rsplit_once(':').map_or(host, |(h, _)| h)
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host_name(host), "localhost" | "127.0.0.1" | "::1")
}

async fn guard(State(app): State<Shared>, request: Request<Body>, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    if path != "/api/health" {
        match &app.config.password {
            Some(expected) => {
                if !password_ok(request.headers(), expected) {
                    return (
                        StatusCode::UNAUTHORIZED,
                        [(
                            header::WWW_AUTHENTICATE,
                            "Basic realm=\"Twitch Drops Miner\"",
                        )],
                        "password required",
                    )
                        .into_response();
                }
            }
            None => {
                let host = request
                    .headers()
                    .get(header::HOST)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if !is_loopback_host(host) {
                    return (StatusCode::FORBIDDEN, "unexpected Host header").into_response();
                }
            }
        }
    }
    let writes = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    if writes && !request.headers().contains_key("x-tdm") {
        return (StatusCode::FORBIDDEN, "missing x-tdm header").into_response();
    }
    next.run(request).await
}

fn asset(kind: &'static str, bytes: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        bytes,
    )
        .into_response()
}

async fn index() -> Html<&'static str> {
    Html(INDEX)
}

async fn health(State(app): State<Shared>) -> Json<serde_json::Value> {
    let snap = app.handle.snapshot.borrow();
    Json(json!({"ok": true, "status": snap.status}))
}

async fn state(State(app): State<Shared>) -> Response {
    let snapshot = app.handle.snapshot.borrow().clone();
    Json(snapshot).into_response()
}

async fn command(State(app): State<Shared>, cmd: Command) -> StatusCode {
    match app.handle.commands.send(cmd).await {
        Ok(()) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn valid_settings(s: &Settings) -> Result<(), &'static str> {
    if s.priority.len() > MAX_LIST || s.exclude.len() > MAX_LIST {
        return Err("too many entries");
    }
    if s.priority
        .iter()
        .chain(s.exclude.iter())
        .any(|n| n.len() > MAX_NAME)
    {
        return Err("name too long");
    }
    Ok(())
}

async fn set_settings(State(app): State<Shared>, Json(settings): Json<Settings>) -> Response {
    if let Err(why) = valid_settings(&settings) {
        return (StatusCode::BAD_REQUEST, why).into_response();
    }
    command(State(app), Command::SetSettings(settings))
        .await
        .into_response()
}

async fn update_status(State(app): State<Shared>) -> Response {
    match &app.config.updater {
        Some(u) => Json(u.status()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn update_check(State(app): State<Shared>) -> StatusCode {
    let Some(updater) = app.config.updater.clone() else {
        return StatusCode::NOT_FOUND;
    };
    tokio::spawn(async move {
        let _ = updater.check().await;
    });
    StatusCode::ACCEPTED
}

/// Installs the newest release and restarts. The outcome shows in the status.
async fn update_install(State(app): State<Shared>) -> StatusCode {
    let Some(updater) = app.config.updater.clone() else {
        return StatusCode::NOT_FOUND;
    };
    let commands = app.handle.commands.clone();
    tokio::spawn(async move {
        if let Err(e) = updater.install_and_restart(&commands).await {
            tracing::warn!("update failed: {e}");
        }
    });
    StatusCode::ACCEPTED
}

#[derive(Deserialize)]
struct AutoBody {
    enabled: bool,
}

async fn update_auto(State(app): State<Shared>, Json(body): Json<AutoBody>) -> StatusCode {
    match &app.config.updater {
        Some(u) => {
            u.set_auto(body.enabled);
            StatusCode::NO_CONTENT
        }
        None => StatusCode::NOT_FOUND,
    }
}

async fn set_notifications(
    State(app): State<Shared>,
    Json(config): Json<tdm_runtime::notify::NotifyConfig>,
) -> Response {
    match config.validated() {
        Ok(config) => command(State(app), Command::SetNotifications(config))
            .await
            .into_response(),
        Err(why) => (StatusCode::BAD_REQUEST, why).into_response(),
    }
}

#[derive(Deserialize)]
struct ClientBody {
    kind: ClientKind,
}

async fn set_client(State(app): State<Shared>, Json(body): Json<ClientBody>) -> StatusCode {
    command(State(app), Command::SetClient(body.kind)).await
}

async fn events(State(app): State<Shared>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    // Cross-site WebSocket hijacking: a browser always sends Origin; it must match Host.
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let origin_host = origin.split_once("://").map_or(origin, |(_, rest)| rest);
        if origin_host != host {
            return (StatusCode::FORBIDDEN, "cross-origin websocket refused").into_response();
        }
    }
    ws.on_upgrade(move |socket| push_snapshots(socket, app))
}

async fn push_snapshots(mut socket: WebSocket, app: Shared) {
    let mut rx = app.handle.snapshot.clone();
    loop {
        let text = match serde_json::to_string(&*rx.borrow_and_update()) {
            Ok(t) => t,
            Err(_) => return,
        };
        if socket.send(Message::text(text)).await.is_err() {
            return;
        }
        tokio::select! {
            changed = rx.changed() => if changed.is_err() { return },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
        }
    }
}

#[cfg(test)]
mod tests;
