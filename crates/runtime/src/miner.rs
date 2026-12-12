//! The mining loop: log in, find campaigns, pick a channel, keep it watched,
//! claim what is earned, and publish a snapshot the UI can show.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use tdm_engine::{
    Candidate, Choice, Health, Settings, StallDetector, choose, claimable, explain, ranked,
};
use tdm_protocol::models::{AclChannel, Campaign, Game, Stream};
use tdm_protocol::pubsub::{self as wire, Event};
use tdm_protocol::{ClientKind, parse};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::error::RuntimeError;
use crate::login;
use crate::net::Twitch;
use crate::notify::{Notifier, NotifyConfig, NotifyStatus};
use crate::pubsub::{Incoming, Options as PubSubOptions, PubSub};
use crate::store::{ClaimRecord, LinkRecord, Store};
use crate::watch::{Pulse, Watcher};

const LOG_LINES: usize = 200;
const MAX_SCAN_GAMES: usize = 12;
const MAX_SCAN_PAGES: usize = 10;
const BAD_CHANNEL_FOR: Duration = Duration::from_secs(30 * 60);
const SKIP_CAMPAIGN_FOR: Duration = Duration::from_secs(6 * 3600);
/// A game that showed no progress is tried again after this long.
const UNLINKED_RETRY: chrono::Duration = chrono::Duration::hours(6);
const CHANNELS_PER_GAME: usize = 3;
const MAX_TOPICS: usize = 190;

#[derive(Debug, Clone)]
pub struct Timing {
    /// How often a watch pulse is sent.
    pub watch_interval: Duration,
    /// How long after a pulse Twitch is asked for the drop's progress.
    pub progress_delay: Duration,
    /// How often campaigns and channels are re-scanned.
    pub refresh_interval: Duration,
    /// How long to wait before retrying after an error.
    pub idle_retry: Duration,
    /// How often to re-scan while nothing can be mined. PubSub `stream-up`
    /// and the Reload button cut the wait short.
    pub idle_rescan: Duration,
    /// No new drop minute for this long means "stalled".
    pub stall_after: Duration,
    /// A channel that shows no sign of earning this long after we start
    /// watching it is dropped, and a campaign that fails on two channels is
    /// skipped for hours (usually: the account is not linked to the game).
    pub no_progress_after: Duration,
    /// After progress is first seen in a game, Twitch's inventory is read
    /// again this soon: it is the only place that states whether the account
    /// is linked to the game.
    pub link_check_after: Duration,
    /// Overrides Twitch's suggested login polling interval.
    pub login_poll: Option<Duration>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            watch_interval: Duration::from_secs(20),
            progress_delay: Duration::from_secs(15),
            refresh_interval: Duration::from_secs(3600),
            idle_retry: Duration::from_secs(60),
            idle_rescan: Duration::from_secs(300),
            stall_after: Duration::from_secs(300),
            no_progress_after: Duration::from_secs(240),
            link_check_after: Duration::from_secs(45),
            login_poll: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(tag = "state", content = "message", rename_all = "snake_case")]
pub enum Status {
    #[default]
    Starting,
    NeedLogin,
    Idle,
    Mining,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoginPrompt {
    pub user_code: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Watching {
    pub channel: String,
    pub campaign: String,
    pub game: String,
    pub drop_id: String,
    pub drop_name: String,
    pub minutes: u32,
    pub required_minutes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    pub at: DateTime<Utc>,
    pub level: &'static str,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedCampaign {
    /// `not_linked` (Twitch says so) or `no_progress` (two channels showed none).
    pub reason: &'static str,
    pub campaign: String,
    pub game: String,
    pub link_url: Option<String>,
    pub minutes_left: u64,
}

/// What the last look at Twitch found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub struct ScanInfo {
    pub channels: usize,
    pub games: usize,
    pub campaigns: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Snapshot {
    pub status: Status,
    pub user: Option<String>,
    pub login: Option<LoginPrompt>,
    pub watching: Option<Watching>,
    pub stalled: bool,
    pub reason: String,
    pub campaigns: Vec<Campaign>,
    pub settings: Settings,
    pub claims: Vec<ClaimRecord>,
    pub log: Vec<LogLine>,
    pub refreshed_at: Option<DateTime<Utc>>,
    pub notifications: NotifyStatus,
    pub paused: bool,
    /// True while campaigns and channels are being looked up.
    pub scanning: bool,
    pub scan: ScanInfo,
    pub skipped: Vec<SkippedCampaign>,
}

#[derive(Debug, Clone)]
pub enum Command {
    SetPaused(bool),
    SetNotifications(NotifyConfig),
    TestNotification,
    Reload,
    StartLogin,
    CancelLogin,
    Logout,
    SetSettings(Settings),
    SetClient(ClientKind),
    Shutdown,
}

#[derive(Clone)]
pub struct MinerHandle {
    pub snapshot: watch::Receiver<Snapshot>,
    pub commands: mpsc::Sender<Command>,
}

pub struct Miner {
    twitch: Twitch,
    store: Store,
    timing: Timing,
    pubsub_enabled: bool,
    settings: Settings,
    campaigns: Vec<Campaign>,
    candidates: Vec<Candidate>,
    choice: Option<Choice>,
    watcher: Option<Watcher>,
    stall: StallDetector,
    pubsub: Option<PubSub>,
    pubsub_rx: Option<mpsc::Receiver<Incoming>>,
    cmd_rx: mpsc::Receiver<Command>,
    snap_tx: watch::Sender<Snapshot>,
    log: VecDeque<LogLine>,
    started: Instant,
    refresh_due: Instant,
    slugs: HashMap<String, Option<Game>>,
    last_error: Option<String>,
    refreshed_at: Option<DateTime<Utc>>,
    login_prompt: Option<LoginPrompt>,
    interrupt: bool,
    shutdown: bool,
    want_login: bool,
    /// Twitch refused the token; fixed by a refresh or a new login.
    auth_failed: bool,
    notify_config: NotifyConfig,
    notifier: Option<Notifier>,
    telegram_base: Option<String>,
    stall_notified: bool,
    paused: bool,
    scanning: bool,
    scan: ScanInfo,
    bad_channels: HashMap<u64, Instant>,
    strikes: HashMap<String, u32>,
    skipped: HashMap<String, (Instant, SkippedCampaign)>,
    progress_seen: bool,
    watch_started: Instant,
    links: HashMap<u64, LinkRecord>,
    /// Campaigns whose link status was already scheduled for checking.
    link_checks: HashSet<String>,
}

async fn next_event(rx: &mut Option<mpsc::Receiver<Incoming>>) -> Option<Incoming> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

impl Miner {
    pub fn new(
        twitch: Twitch,
        store: Store,
        timing: Timing,
        pubsub_enabled: bool,
    ) -> (Self, MinerHandle) {
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let (snap_tx, snap_rx) = watch::channel(Snapshot::default());
        let stall = StallDetector::new(timing.stall_after.as_secs());
        let miner = Self {
            twitch,
            store,
            timing,
            pubsub_enabled,
            settings: Settings::default(),
            campaigns: Vec::new(),
            candidates: Vec::new(),
            choice: None,
            watcher: None,
            stall,
            pubsub: None,
            pubsub_rx: None,
            cmd_rx,
            snap_tx,
            log: VecDeque::new(),
            started: Instant::now(),
            refresh_due: Instant::now(),
            slugs: HashMap::new(),
            last_error: None,
            refreshed_at: None,
            login_prompt: None,
            interrupt: false,
            shutdown: false,
            want_login: false,
            auth_failed: false,
            notify_config: NotifyConfig::default(),
            notifier: None,
            telegram_base: None,
            stall_notified: false,
            paused: false,
            scanning: false,
            scan: ScanInfo::default(),
            bad_channels: HashMap::new(),
            strikes: HashMap::new(),
            skipped: HashMap::new(),
            progress_seen: false,
            watch_started: Instant::now(),
            links: HashMap::new(),
            link_checks: HashSet::new(),
        };
        (
            miner,
            MinerHandle {
                snapshot: snap_rx,
                commands: cmd_tx,
            },
        )
    }

    /// Sends Telegram messages to another base URL. For tests.
    #[must_use]
    pub fn with_telegram_base(mut self, base: impl Into<String>) -> Self {
        self.telegram_base = Some(base.into());
        self
    }

    fn set_notifications(&mut self, config: NotifyConfig) {
        self.notifier = match &self.telegram_base {
            Some(base) => Notifier::with_telegram_base(config.clone(), base.clone()),
            None => Notifier::new(config.clone()),
        };
        self.notify_config = config;
    }

    /// Fire and forget: a slow or broken webhook must never stall mining.
    fn notify(&self, text: impl Into<String>) {
        if let Some(notifier) = self.notifier.clone() {
            let text = text.into();
            tokio::spawn(async move {
                for error in notifier.send(&text).await {
                    tracing::warn!("notification failed: {error}");
                }
            });
        }
    }

    fn secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    fn log(&mut self, level: &'static str, text: impl Into<String>) {
        let text = text.into();
        match level {
            "error" => tracing::error!("{text}"),
            "warn" => tracing::warn!("{text}"),
            _ => tracing::info!("{text}"),
        }
        if self.log.len() == LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(LogLine {
            at: Utc::now(),
            level,
            text,
        });
    }

    // ---------------------------------------------------------------- run

    pub async fn run(mut self) {
        self.settings = self.store.load_settings();
        self.links = self.store.load_links();
        let saved_notify = self.store.load_notify();
        self.set_notifications(saved_notify);
        match self.store.load_session() {
            Ok(Some(session)) => self.twitch.set_session(Some(session)),
            Ok(None) => {}
            Err(e) => self.log("warn", format!("saved login unreadable: {e}")),
        }
        self.publish();
        while !self.shutdown {
            if self.twitch.session().is_none() {
                self.need_login().await;
            } else if self.auth_failed {
                self.recover_auth().await;
            } else {
                self.cycle().await;
            }
        }
        self.pubsub = None;
        self.publish();
    }

    async fn need_login(&mut self) {
        self.stop_pubsub();
        self.watcher = None;
        self.choice = None;
        self.publish();
        while self.twitch.session().is_none() && !self.shutdown {
            if self.want_login {
                self.want_login = false;
                self.do_login().await;
                self.publish();
                continue;
            }
            match self.cmd_rx.recv().await {
                Some(cmd) => self.on_command(cmd),
                None => self.shutdown = true,
            }
            self.publish();
        }
    }

    async fn do_login(&mut self) {
        let device_id = Twitch::new_device_id();
        let code = match login::start(&self.twitch, &device_id).await {
            Ok(code) => code,
            Err(e) => {
                self.last_error = Some(e.to_string());
                self.log("error", format!("login could not start: {e}"));
                return;
            }
        };
        self.last_error = None;
        self.login_prompt = Some(LoginPrompt {
            user_code: code.user_code.clone(),
            url: code.verification_uri.clone(),
        });
        self.log(
            "info",
            format!("Enter code {} at {}", code.user_code, code.verification_uri),
        );
        self.publish();
        let tick = self
            .timing
            .login_poll
            .unwrap_or(Duration::from_secs(code.interval.max(1)));
        let twitch = self.twitch.clone();
        let wait = login::wait_for_token(&twitch, &device_id, &code, tick);
        tokio::pin!(wait);
        let result = loop {
            tokio::select! {
                result = &mut wait => break Some(result),
                cmd = self.cmd_rx.recv() => match cmd {
                    Some(Command::CancelLogin) | None => break None,
                    Some(Command::Shutdown) => { self.shutdown = true; break None; }
                    Some(_) => {}
                },
            }
        };
        self.login_prompt = None;
        match result {
            Some(Ok(session)) => {
                if let Err(e) = self.store.save_session(&session) {
                    self.log("warn", format!("could not save login: {e}"));
                }
                self.log("info", format!("Logged in as {}", session.login));
                self.twitch.set_session(Some(session));
                self.refresh_due = Instant::now();
            }
            Some(Err(e)) => {
                self.last_error = Some(e.to_string());
                self.log("error", format!("login failed: {e}"));
            }
            None => self.log("info", "login cancelled"),
        }
    }

    /// The token was refused. Try the refresh token once; if that fails the
    /// user has to log in again.
    async fn recover_auth(&mut self) {
        self.auth_failed = false;
        let Some(session) = self.twitch.session() else {
            return;
        };
        match login::refresh(&self.twitch, &session).await {
            Ok(renewed) => {
                if let Err(e) = self.store.save_session(&renewed) {
                    self.log("warn", format!("could not save renewed login: {e}"));
                }
                self.twitch.set_session(Some(renewed));
                self.stop_pubsub(); // sockets hold the old token
                self.refresh_due = Instant::now();
                self.log("info", "Login renewed automatically");
            }
            Err(_) => {
                self.drop_session("Twitch rejected the login; please log in again");
                self.notify("Twitch login expired: open the dashboard and log in again");
            }
        }
    }

    async fn cycle(&mut self) {
        if Instant::now() >= self.refresh_due {
            self.refresh().await;
            if self.twitch.session().is_none() || self.auth_failed {
                return;
            }
        }
        self.decide();
        self.claim_ready().await;
        self.publish();
        if self.watcher.is_some() {
            self.watch_step().await;
        } else {
            self.wait(self.timing.idle_rescan).await;
            if !self.interrupt {
                self.refresh_due = Instant::now();
            }
        }
    }

    // ------------------------------------------------------------ commands

    fn on_command(&mut self, cmd: Command) {
        match cmd {
            Command::Reload => {
                // "I linked the game, try again": forget every "no progress" verdict
                self.links.retain(|_, r| r.linked);
                self.save_links();
                self.skipped.clear();
                self.bad_channels.clear();
                self.strikes.clear();
                self.refresh_due = Instant::now();
                self.interrupt = true;
            }
            Command::StartLogin => self.want_login = true,
            Command::SetPaused(paused) => {
                self.paused = paused;
                self.log("info", if paused { "Paused" } else { "Resumed" });
                self.interrupt = true;
            }
            Command::SetNotifications(config) => match config.validated() {
                Ok(config) => {
                    if let Err(e) = self.store.save_notify(&config) {
                        self.log("warn", format!("could not save notification settings: {e}"));
                    }
                    self.set_notifications(config);
                    self.log("info", "Notification settings saved");
                }
                Err(why) => self.log("warn", format!("notification settings rejected: {why}")),
            },
            Command::TestNotification => {
                if self.notifier.is_some() {
                    self.notify("Test message from Twitch Drops Miner");
                } else {
                    self.log("warn", "no notification channel is set up");
                }
            }
            Command::CancelLogin => {}
            Command::Logout => {
                self.drop_session("logged out");
                self.interrupt = true;
            }
            Command::SetSettings(settings) => {
                if let Err(e) = self.store.save_settings(&settings) {
                    self.log("warn", format!("could not save settings: {e}"));
                }
                self.settings = settings;
                self.refresh_due = Instant::now();
                self.interrupt = true;
            }
            Command::SetClient(kind) => {
                let config = self.twitch.config().with_client(kind);
                self.twitch.set_config(config);
                self.drop_session("client changed: log in again");
                self.interrupt = true;
            }
            Command::Shutdown => {
                self.shutdown = true;
                self.interrupt = true;
            }
        }
    }

    fn drop_session(&mut self, why: &str) {
        if let Err(e) = self.store.clear_session() {
            self.log("warn", format!("could not remove saved login: {e}"));
        }
        self.twitch.set_session(None);
        self.stop_pubsub();
        self.watcher = None;
        self.choice = None;
        self.log("info", why.to_owned());
    }

    fn on_error(&mut self, what: &str, error: RuntimeError) {
        if matches!(error, RuntimeError::NotLoggedIn) {
            self.auth_failed = true;
            self.interrupt = true;
            return;
        }
        self.last_error = Some(format!("{what}: {error}"));
        self.log("error", format!("{what}: {error}"));
    }

    // ------------------------------------------------------------- waiting

    /// Sleeps up to `dur` while still handling PubSub events and commands.
    async fn wait(&mut self, dur: Duration) {
        let deadline = Instant::now() + dur;
        self.interrupt = false;
        loop {
            if self.interrupt || self.shutdown {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => return,
                event = next_event(&mut self.pubsub_rx) => match event {
                    Some(event) => self.on_pubsub(event),
                    None => self.pubsub_rx = None,
                },
                cmd = self.cmd_rx.recv() => match cmd {
                    Some(cmd) => self.on_command(cmd),
                    None => self.shutdown = true,
                },
            }
            self.publish();
        }
    }

    fn on_pubsub(&mut self, incoming: Incoming) {
        let Incoming::Event { topic, event } = incoming else {
            self.on_error("pubsub", RuntimeError::NotLoggedIn);
            return;
        };
        match event {
            Event::DropProgress {
                drop_id,
                current_minutes,
                ..
            } => {
                self.saw_progress();
                self.apply_minutes(&drop_id, current_minutes);
            }
            Event::DropClaim { drop_id, claim_id } => {
                for campaign in &mut self.campaigns {
                    for drop in campaign.drops.iter_mut().filter(|d| d.id == drop_id) {
                        drop.claim_id = Some(claim_id.clone());
                        drop.current_minutes = drop.current_minutes.max(drop.required_minutes);
                    }
                }
                self.interrupt = true; // claim right away
            }
            Event::StreamDown => {
                let watched = self
                    .choice
                    .as_ref()
                    .map(|c| wire::playback_topic(c.channel_id));
                if watched.as_deref() == Some(topic.as_str()) {
                    self.mark_offline("stream went offline");
                    self.interrupt = true;
                }
            }
            Event::StreamUp => {
                if self.watcher.is_none() {
                    self.refresh_due = Instant::now();
                    self.interrupt = true;
                }
            }
            Event::ViewCount(_) | Event::Other(_) => {}
        }
    }

    fn apply_minutes(&mut self, drop_id: &str, minutes: u32) {
        let mut complete_without_claim = false;
        for campaign in &mut self.campaigns {
            for drop in campaign.drops.iter_mut().filter(|d| d.id == drop_id) {
                if minutes > drop.current_minutes {
                    drop.current_minutes = minutes;
                }
                complete_without_claim |= drop.is_complete() && drop.claim_id.is_none();
            }
        }
        let now = self.secs();
        self.stall.observe(drop_id, minutes, now);
        if complete_without_claim {
            // the claim id only appears in the inventory (or a PubSub claim event)
            self.refresh_due = Instant::now() + Duration::from_secs(5).min(self.timing.idle_retry);
        }
    }

    // ----------------------------------------------------------- decisions

    fn decide(&mut self) {
        let current = self.choice.as_ref().map(|c| c.channel_id);
        let now = Instant::now();
        self.bad_channels.retain(|_, until| *until > now);
        self.skipped.retain(|_, (until, _)| *until > now);
        let next = if self.paused {
            None
        } else {
            let campaigns: Vec<Campaign> = self
                .campaigns
                .iter()
                .filter(|c| !self.skipped.contains_key(&c.id))
                .cloned()
                .collect();
            let candidates: Vec<Candidate> = self
                .candidates
                .iter()
                .filter(|c| !self.bad_channels.contains_key(&c.stream.channel_id))
                .cloned()
                .collect();
            choose(&campaigns, &candidates, &self.settings, current, Utc::now())
        };
        let same = match (&self.choice, &next) {
            (Some(a), Some(b)) => a.channel_id == b.channel_id,
            (None, None) => true,
            _ => false,
        };
        if same {
            self.choice = next;
            return;
        }
        match &next {
            Some(choice) => {
                let campaign = self
                    .campaigns
                    .iter()
                    .find(|c| c.id == choice.campaign_id)
                    .map_or("?", |c| c.name.as_str())
                    .to_owned();
                self.log(
                    "info",
                    format!("Watching {} for \"{campaign}\"", choice.login),
                );
                self.watcher = Some(Watcher::new(choice.login.clone()));
                let now = self.secs();
                self.stall.reset(now);
                self.progress_seen = false;
                self.watch_started = Instant::now();
            }
            None => {
                if !self.paused {
                    self.log("info", "Nothing to watch right now");
                }
                self.watcher = None;
            }
        }
        self.choice = next;
    }

    fn mark_offline(&mut self, why: &str) {
        if let Some(choice) = self.choice.take() {
            self.log("info", format!("{} is not usable ({why})", choice.login));
            self.candidates
                .retain(|c| c.stream.channel_id != choice.channel_id);
        }
        self.watcher = None;
    }

    /// Twitch showed a sign that this channel is earning.
    fn saw_progress(&mut self) {
        self.progress_seen = true;
        let Some(choice) = self.choice.clone() else {
            return;
        };
        self.strikes.remove(&choice.campaign_id);
        let unverified = self
            .campaigns
            .iter()
            .find(|c| c.id == choice.campaign_id)
            .is_some_and(|c| !c.link_verified);
        if unverified && self.link_checks.insert(choice.campaign_id) {
            // Twitch's inventory now lists this campaign and says whether the
            // account is linked to its game: read it soon.
            let soon = Instant::now() + self.timing.link_check_after;
            if soon < self.refresh_due {
                self.refresh_due = soon;
            }
        }
    }

    /// Twitch's own statements about linking (inventory, campaign list) are
    /// kept, so a game seen once is known the next time it shows up.
    fn learn_links(&mut self) {
        let mut changed = false;
        for c in self.campaigns.iter().filter(|c| c.link_verified) {
            let known = self.links.get(&c.game.id).map(|r| r.linked);
            if known != Some(c.linked) {
                self.links.insert(
                    c.game.id,
                    LinkRecord {
                        linked: c.linked,
                        at: Utc::now(),
                    },
                );
                changed = true;
            }
        }
        if changed {
            self.save_links();
        }
    }

    fn save_links(&mut self) {
        if let Err(e) = self.store.save_links(&self.links) {
            self.log("warn", format!("could not save link findings: {e}"));
        }
    }

    /// Findings that still count: "linked" for good, "not linked" for a while.
    fn remembered_links(&self) -> HashMap<u64, bool> {
        let now = Utc::now();
        self.links
            .iter()
            .filter(|(_, r)| r.linked || now - r.at < UNLINKED_RETRY)
            .map(|(id, r)| (*id, r.linked))
            .collect()
    }

    /// Called after every watch step. A channel that never shows progress is
    /// dropped; a campaign that fails on two channels is skipped for hours.
    fn check_no_progress(&mut self) {
        if self.progress_seen || self.watcher.is_none() {
            return;
        }
        if self.watch_started.elapsed() < self.timing.no_progress_after {
            return;
        }
        let Some(choice) = self.choice.take() else {
            return;
        };
        self.watcher = None;
        self.bad_channels
            .insert(choice.channel_id, Instant::now() + BAD_CHANNEL_FOR);
        let strikes = self.strikes.entry(choice.campaign_id.clone()).or_default();
        *strikes += 1;
        let campaign = self.campaigns.iter().find(|c| c.id == choice.campaign_id);
        let (name, game, link) = campaign.map_or(("?".to_owned(), "?".to_owned(), None), |c| {
            (c.name.clone(), c.game.name.clone(), c.link_url.clone())
        });
        if *strikes >= 2 {
            self.strikes.remove(&choice.campaign_id);
            self.skipped.insert(
                choice.campaign_id.clone(),
                (
                    Instant::now() + SKIP_CAMPAIGN_FOR,
                    SkippedCampaign {
                        reason: "no_progress",
                        campaign: name.clone(),
                        game: game.clone(),
                        link_url: link,
                        minutes_left: 0,
                    },
                ),
            );
            self.log(
                "warn",
                format!(
                    "Skipping \"{name}\" for a few hours: no progress on two channels. \
                     Is your account linked to {game}?"
                ),
            );
            self.notify(format!(
                "No progress for \"{name}\" ({game}). Link your account to the game, then press Reload."
            ));
        } else {
            self.log(
                "warn",
                format!(
                    "No progress on {} after a few minutes; trying another channel",
                    choice.login
                ),
            );
        }
    }

    async fn claim_ready(&mut self) {
        let todo: Vec<(String, String)> = claimable(&self.campaigns)
            .into_iter()
            .map(|(d, c)| (d.to_owned(), c.to_owned()))
            .collect();
        for (drop_id, claim_id) in todo {
            let response = self
                .twitch
                .op("ClaimDrop", json!({"input": {"dropInstanceID": claim_id}}))
                .await;
            match response.and_then(|v| parse::claim_result(&v).map_err(RuntimeError::from)) {
                Ok(()) => self.record_claim(&drop_id),
                Err(RuntimeError::NotLoggedIn) => {
                    self.on_error("claim", RuntimeError::NotLoggedIn);
                    return;
                }
                Err(e) => self.log("warn", format!("claim of {drop_id} failed: {e}")),
            }
        }
    }

    fn record_claim(&mut self, drop_id: &str) {
        let mut record = None;
        for campaign in &mut self.campaigns {
            for drop in campaign.drops.iter_mut().filter(|d| d.id == drop_id) {
                drop.is_claimed = true;
                record = Some(ClaimRecord {
                    at: Utc::now(),
                    drop_id: drop.id.clone(),
                    drop_name: drop.name.clone(),
                    campaign: campaign.name.clone(),
                    game: campaign.game.name.clone(),
                });
            }
        }
        if let Some(record) = record {
            self.log(
                "info",
                format!("Claimed \"{}\" ({})", record.drop_name, record.game),
            );
            self.notify(format!(
                "Claimed \"{}\" ({})",
                record.drop_name, record.game
            ));
            if let Err(e) = self.store.append_claim(&record) {
                self.log("warn", format!("could not record claim: {e}"));
            }
            // next drop of the campaign may have just become available
            self.refresh_due = Instant::now() + Duration::from_secs(4).min(self.timing.idle_retry);
        }
    }

    // ------------------------------------------------------------ watching

    async fn watch_step(&mut self) {
        let started = Instant::now();
        let Some(mut watcher) = self.watcher.take() else {
            return;
        };
        let pulse = watcher.pulse(&self.twitch).await;
        self.watcher = Some(watcher);
        match pulse {
            Ok(Pulse::Sent) => {}
            Ok(Pulse::Offline(why)) => {
                self.mark_offline(&why);
                self.publish();
                return;
            }
            Err(e) => {
                self.on_error("watching", e);
                self.wait(self.timing.idle_retry.min(Duration::from_secs(10)))
                    .await;
                return;
            }
        }
        self.wait(self.timing.progress_delay).await;
        self.poll_current_drop().await;
        self.check_no_progress();
        let rest = self.timing.watch_interval.saturating_sub(started.elapsed());
        self.wait(rest).await;
    }

    async fn poll_current_drop(&mut self) {
        let Some(choice) = self.choice.clone() else {
            return;
        };
        let response = self
            .twitch
            .op(
                "CurrentDrop",
                json!({"channelID": choice.channel_id.to_string()}),
            )
            .await;
        match response.and_then(|v| parse::current_drop(&v).map_err(RuntimeError::from)) {
            Ok(Some(current)) => {
                // Twitch only reports a session when it counts our watching
                self.saw_progress();
                self.apply_minutes(&current.drop_id, current.minutes);
            }
            Ok(None) => {}
            Err(RuntimeError::NotLoggedIn) => self.on_error("progress", RuntimeError::NotLoggedIn),
            Err(e) => self.log("warn", format!("progress query failed: {e}")),
        }
    }

    // ------------------------------------------------------------- refresh

    async fn refresh(&mut self) {
        self.log("info", "Refreshing campaigns");
        self.scanning = true;
        self.publish();
        let result = self.fetch_state().await;
        self.scanning = false;
        match result {
            Ok((campaigns, candidates)) => {
                let games: HashSet<u64> = candidates
                    .iter()
                    .filter_map(|c| c.stream.game.as_ref().map(|g| g.id))
                    .collect();
                self.scan = ScanInfo {
                    channels: candidates.len(),
                    games: games.len(),
                    campaigns: campaigns.len(),
                };
                self.campaigns = campaigns;
                self.candidates = candidates;
                self.learn_links();
                self.refreshed_at = Some(Utc::now());
                self.last_error = None;
                self.refresh_due = Instant::now() + self.timing.refresh_interval;
                self.update_topics();
            }
            Err(e) => {
                self.on_error("refresh", e);
                self.refresh_due = Instant::now() + self.timing.idle_retry;
            }
        }
    }

    async fn fetch_state(&mut self) -> Result<(Vec<Campaign>, Vec<Candidate>), RuntimeError> {
        let user_id = self
            .twitch
            .session()
            .ok_or(RuntimeError::NotLoggedIn)?
            .user_id;
        let inventory = parse::inventory(&self.twitch.op("Inventory", json!({})).await?)?;
        let mut known = match self.fetch_dashboard(user_id).await {
            Ok(list) => list,
            Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
            Err(e) => {
                self.log(
                    "warn",
                    format!("campaign list unavailable ({e}); using channel discovery"),
                );
                Vec::new()
            }
        };
        let mut campaigns = parse::merge(known.clone(), &inventory);

        let games = self.games_to_scan(&campaigns).await?;
        let mut streams: Vec<Stream> = Vec::new();
        for game in &games {
            let Some(slug) = &game.slug else { continue };
            let vars = json!({"slug": slug, "limit": 30, "options": {
                "includeRestricted": ["SUB_ONLY_LIVE"], "systemFilters": ["DROPS_ENABLED"]}});
            match self.twitch.op("GameDirectory", vars).await {
                Ok(v) => streams.extend(parse::directory(&v, true)?),
                Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
                Err(e) => self.log("warn", format!("directory for {} failed: {e}", game.name)),
            }
        }

        if known.is_empty() {
            // Twitch gave this login no campaign list: look at every live
            // channel that has drops enabled and ask each game's channels.
            streams.extend(self.scan_live_streams().await?);
        }

        let discovered = self.discover(&streams, &campaigns).await?;
        if !discovered.is_empty() {
            self.log(
                "info",
                format!(
                    "Discovered {} campaign(s) through live channels",
                    discovered.len()
                ),
            );
            known.extend(discovered);
            campaigns = parse::merge(known, &inventory);
        }

        let mut candidates: Vec<Candidate> = streams
            .into_iter()
            .map(|stream| Candidate { stream })
            .collect();
        candidates.extend(self.acl_candidates(&campaigns).await?);
        let mut seen = HashSet::new();
        candidates.retain(|c| seen.insert(c.stream.channel_id));
        Ok((campaigns, candidates))
    }

    async fn fetch_dashboard(&mut self, user_id: u64) -> Result<Vec<Campaign>, RuntimeError> {
        let ids = parse::dashboard_ids(&self.twitch.op("Campaigns", json!({})).await?)?;
        let config = self.twitch.config();
        let mut out = Vec::new();
        for chunk in ids.chunks(20) {
            let bodies = chunk
                .iter()
                .map(|id| {
                    config.request(
                        "CampaignDetails",
                        json!({
                    "channelLogin": user_id.to_string(), "dropID": id}),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            let response = self.twitch.gql(&Value::Array(bodies)).await?;
            let items = response
                .as_array()
                .ok_or_else(|| RuntimeError::Gql("batch answer was not a list".into()))?;
            for item in items {
                if let Some(campaign) = parse::campaign_details(item)? {
                    out.push(campaign);
                }
            }
        }
        Ok(out)
    }

    /// Games whose live channels are worth listing, with their slugs.
    async fn games_to_scan(&mut self, campaigns: &[Campaign]) -> Result<Vec<Game>, RuntimeError> {
        let mut names: Vec<String> = self.settings.priority.clone();
        if self.settings.mode != tdm_engine::PriorityMode::PriorityOnly {
            names.extend(
                campaigns
                    .iter()
                    .filter(|c| c.linked || self.settings.mine_unlinked)
                    .map(|c| c.game.name.clone()),
            );
        }
        let mut seen = HashSet::new();
        names.retain(|n| !self.settings.is_excluded(n) && seen.insert(n.trim().to_lowercase()));
        names.truncate(MAX_SCAN_GAMES);

        let mut out = Vec::new();
        for name in names {
            let key = name.trim().to_lowercase();
            let known = campaigns
                .iter()
                .find(|c| c.game.name.trim().to_lowercase() == key && c.game.slug.is_some())
                .map(|c| c.game.clone());
            let game = match known {
                Some(g) => Some(g),
                None => match self.slugs.get(&key) {
                    Some(cached) => cached.clone(),
                    None => {
                        let found =
                            match self.twitch.op("SlugRedirect", json!({"name": name})).await {
                                Ok(v) => parse::slug_redirect(&v)?,
                                Err(RuntimeError::NotLoggedIn) => {
                                    return Err(RuntimeError::NotLoggedIn);
                                }
                                Err(e) => {
                                    self.log("warn", format!("could not look up game {name}: {e}"));
                                    None
                                }
                            };
                        self.slugs.insert(key, found.clone());
                        found
                    }
                },
            };
            out.extend(game);
        }
        Ok(out)
    }

    /// Pages through live channels that have drops enabled, any game.
    async fn scan_live_streams(&mut self) -> Result<Vec<Stream>, RuntimeError> {
        let config = self.twitch.config();
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_SCAN_PAGES {
            let body = config.raw_request("DropsStreams", json!({"after": after}))?;
            let page = match self.twitch.gql(&body).await {
                Ok(v) => parse::drop_streams(&v)?,
                Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
                Err(e) => {
                    self.log("warn", format!("scan of live channels stopped: {e}"));
                    break;
                }
            };
            out.extend(page.streams);
            if !page.has_next {
                break;
            }
            after = page.cursor;
        }
        Ok(out)
    }

    /// Asks a few live channels per game which campaigns they can earn.
    /// Finds campaigns Twitch's dashboard no longer lists (upstream #1174).
    async fn discover(
        &mut self,
        streams: &[Stream],
        known: &[Campaign],
    ) -> Result<Vec<Campaign>, RuntimeError> {
        let mut per_game: HashMap<u64, usize> = HashMap::new();
        let mut picked: Vec<&Stream> = Vec::new();
        for s in streams {
            let Some(game) = &s.game else { continue };
            let wanted = !self.settings.is_excluded(&game.name)
                && (self.settings.mode != tdm_engine::PriorityMode::PriorityOnly
                    || self.settings.priority_index(&game.name).is_some());
            if !wanted {
                continue;
            }
            let n = per_game.entry(game.id).or_default();
            if *n < CHANNELS_PER_GAME {
                *n += 1;
                picked.push(s);
            }
        }
        let known_ids: HashSet<&str> = known.iter().map(|c| c.id.as_str()).collect();
        let remembered = self.remembered_links();
        let mut found: Vec<Campaign> = Vec::new();
        let config = self.twitch.config();
        for chunk in picked.chunks(20) {
            let bodies = chunk
                .iter()
                .map(|s| {
                    config.request(
                        "AvailableDrops",
                        json!({"channelID": s.channel_id.to_string()}),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            let response = match self.twitch.gql(&Value::Array(bodies)).await {
                Ok(v) => v,
                Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
                Err(e) => {
                    self.log("warn", format!("channel discovery failed: {e}"));
                    continue;
                }
            };
            let Some(items) = response.as_array() else {
                continue;
            };
            for (stream, item) in chunk.iter().zip(items) {
                let mut listed = parse::available_drops(item)?;
                parse::infer_linked(&mut listed, known, &remembered);
                for mut campaign in listed {
                    if known_ids.contains(campaign.id.as_str()) {
                        continue;
                    }
                    let channel = AclChannel {
                        id: stream.channel_id,
                        login: stream.login.clone(),
                        display_name: stream.display_name.clone(),
                    };
                    match found.iter_mut().find(|c| c.id == campaign.id) {
                        Some(existing) => existing.channels.push(channel),
                        None => {
                            campaign.channels = vec![channel];
                            found.push(campaign);
                        }
                    }
                }
            }
        }
        Ok(found)
    }

    /// Live status of channels named by a campaign's allow list.
    async fn acl_candidates(
        &mut self,
        campaigns: &[Campaign],
    ) -> Result<Vec<Candidate>, RuntimeError> {
        let mut out = Vec::new();
        let mut checked = HashSet::new();
        for campaign in ranked(campaigns, &self.settings, Utc::now())
            .into_iter()
            .take(5)
        {
            for channel in campaign.channels.iter().take(20) {
                if !checked.insert(channel.id) {
                    continue;
                }
                let response = self
                    .twitch
                    .op("GetStreamInfo", json!({"channel": channel.login}))
                    .await;
                match response {
                    Ok(v) => {
                        if let Some(mut stream) = parse::stream_info(&v, &channel.login)? {
                            stream.channel_id = channel.id;
                            out.push(Candidate { stream });
                        }
                    }
                    Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
                    Err(e) => self.log("warn", format!("status of {} unknown: {e}", channel.login)),
                }
            }
        }
        Ok(out)
    }

    // -------------------------------------------------------------- pubsub

    fn update_topics(&mut self) {
        if !self.pubsub_enabled {
            return;
        }
        let Some(session) = self.twitch.session() else {
            return;
        };
        if self.pubsub.is_none() {
            let options = PubSubOptions::new(self.twitch.endpoints.pubsub.clone());
            let (pubsub, rx) = PubSub::start(options, session.access_token.clone());
            self.pubsub = Some(pubsub);
            self.pubsub_rx = Some(rx);
        }
        let mut topics = vec![wire::drops_topic(session.user_id)];
        topics.extend(
            self.candidates
                .iter()
                .map(|c| wire::playback_topic(c.stream.channel_id)),
        );
        topics.truncate(MAX_TOPICS);
        if let Some(pubsub) = &self.pubsub {
            pubsub.set_topics(topics);
        }
    }

    fn stop_pubsub(&mut self) {
        self.pubsub = None;
        self.pubsub_rx = None;
    }

    // ------------------------------------------------------------ snapshot

    /// Everything currently left alone for lack of progress.
    fn skipped_list(&self) -> Vec<SkippedCampaign> {
        let now = Utc::now();
        let mut out: Vec<SkippedCampaign> = self
            .skipped
            .values()
            .map(|(until, info)| SkippedCampaign {
                minutes_left: until.saturating_duration_since(Instant::now()).as_secs() / 60,
                ..info.clone()
            })
            .collect();
        for (game_id, record) in self.links.iter().filter(|(_, r)| !r.linked) {
            let left = (UNLINKED_RETRY - (now - record.at)).num_minutes();
            if left <= 0 {
                continue;
            }
            if let Some(c) = self.campaigns.iter().find(|c| c.game.id == *game_id) {
                out.push(SkippedCampaign {
                    reason: "not_linked",
                    campaign: c.name.clone(),
                    game: c.game.name.clone(),
                    link_url: c.link_url.clone(),
                    minutes_left: u64::try_from(left).unwrap_or(0),
                });
            }
        }
        out.sort_by(|a, b| a.game.cmp(&b.game));
        out.dedup_by(|a, b| a.game == b.game);
        out
    }

    fn watching(&self) -> Option<Watching> {
        let choice = self.choice.as_ref()?;
        let campaign = self.campaigns.iter().find(|c| c.id == choice.campaign_id)?;
        let drop = campaign.drops.iter().find(|d| d.id == choice.drop_id)?;
        Some(Watching {
            channel: choice.login.clone(),
            campaign: campaign.name.clone(),
            game: campaign.game.name.clone(),
            drop_id: drop.id.clone(),
            drop_name: drop.name.clone(),
            minutes: drop.current_minutes,
            required_minutes: drop.required_minutes,
        })
    }

    fn publish(&mut self) {
        let session = self.twitch.session();
        let watching = self.watching();
        let status = if session.is_none() {
            Status::NeedLogin
        } else if self.watcher.is_some() {
            Status::Mining
        } else if let Some(error) = &self.last_error {
            Status::Error(error.clone())
        } else if self.refreshed_at.is_none() {
            Status::Starting
        } else {
            Status::Idle
        };
        let reason = if session.is_none() {
            self.login_prompt.as_ref().map_or_else(
                || "Not logged in. Start the login to get a code.".to_owned(),
                |p| format!("Enter code {} at {}", p.user_code, p.url),
            )
        } else if self.paused {
            "Paused. Choose Resume in the tray menu or the dashboard to continue.".to_owned()
        } else if self.scanning && self.campaigns.is_empty() {
            "Looking for drop campaigns on live channels...".to_owned()
        } else if self.campaigns.is_empty() && self.refreshed_at.is_some() {
            format!(
                "Looked at {} live channels in {} games with drops enabled and found no \
                 campaign. Twitch may simply have none right now; the next look is in a few minutes.",
                self.scan.channels, self.scan.games
            )
        } else {
            let mut text = explain(
                &self.campaigns,
                &self.candidates,
                &self.settings,
                self.choice.as_ref().map(|c| c.login.as_str()),
                Utc::now(),
            )
            .text();
            if self.choice.is_none() && !self.skipped.is_empty() {
                let names: Vec<&str> = self
                    .skipped
                    .values()
                    .map(|(_, s)| s.campaign.as_str())
                    .collect();
                text.push_str(&format!(
                    " Skipped for now because Twitch showed no progress: {}. \
                     Link your account to the game at twitch.tv/drops/campaigns, then press Reload.",
                    names.join(", ")
                ));
            }
            text
        };
        let stalled = self.watcher.is_some()
            && matches!(self.stall.health(self.secs()), Health::Stalled { .. });
        if stalled && !self.stall_notified {
            self.stall_notified = true;
            let channel = self.choice.as_ref().map_or("?", |c| c.login.as_str());
            self.notify(format!(
                "Mining looks stalled on {channel}: no new drop minute"
            ));
        } else if !stalled {
            self.stall_notified = false;
        }
        let snapshot = Snapshot {
            status,
            user: session.map(|s| s.login),
            login: self.login_prompt.clone(),
            watching,
            stalled,
            reason,
            campaigns: self.campaigns.clone(),
            settings: self.settings.clone(),
            claims: self.store.claims(50),
            log: self.log.iter().cloned().collect(),
            refreshed_at: self.refreshed_at,
            notifications: self.notify_config.status(),
            paused: self.paused,
            scanning: self.scanning,
            scan: self.scan,
            skipped: self.skipped_list(),
        };
        self.snap_tx.send_replace(snapshot);
    }
}
