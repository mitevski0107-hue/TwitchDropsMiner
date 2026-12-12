//! Looking at Twitch: which campaigns exist and which channels can earn them.
//!
//! Runs as its own task so watching never pauses while a scan takes a minute.
//! Twitch gives some logins no campaign list, so the full scan walks every
//! live channel that has drops enabled and asks each one what it offers.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use futures_util::StreamExt;
use serde_json::{Value, json};
use tdm_engine::{Candidate, PriorityMode, Settings, ranked};
use tdm_protocol::models::{AclChannel, Campaign, Game, Stream};
use tdm_protocol::parse;
use tokio::sync::mpsc::UnboundedSender;

use crate::error::RuntimeError;
use crate::net::Twitch;

const MAX_SCAN_GAMES: usize = 12;
/// 30 channels a page: 200 pages is far more than Twitch has live with drops.
const MAX_SCAN_PAGES: usize = 200;
const MAX_ASKED_CHANNELS: usize = 6000;
const BATCH: usize = 20;
/// Batches in flight at once. Polite, and 1500 channels take about ten seconds.
const CONCURRENCY: usize = 6;
/// A campaign offered by few channels is tied to them; this many are kept.
const MAX_ACL_CHANNELS: usize = 25;

pub struct ScanInput {
    pub user_id: u64,
    pub settings: Settings,
    /// Link findings that still count, by game id.
    pub remembered: HashMap<u64, bool>,
    /// Game name (lowercase) -> game with slug, from earlier lookups.
    pub slugs: HashMap<String, Option<Game>>,
}

pub struct ScanOutput {
    pub campaigns: Vec<Campaign>,
    /// `None` for a light scan: the live channels did not change.
    pub candidates: Option<Vec<Candidate>>,
    pub slugs: HashMap<String, Option<Game>>,
}

pub enum ScanEvent {
    Log(&'static str, String),
    /// Short progress text for the dashboard.
    Note(String),
    Done(Result<ScanOutput, RuntimeError>),
}

struct Ctx {
    twitch: Twitch,
    tx: UnboundedSender<ScanEvent>,
}

impl Ctx {
    fn log(&self, level: &'static str, text: impl Into<String>) {
        let _ = self.tx.send(ScanEvent::Log(level, text.into()));
    }
    fn note(&self, text: impl Into<String>) {
        let _ = self.tx.send(ScanEvent::Note(text.into()));
    }
}

/// Everything: inventory, campaign list, live channels, discovery.
pub async fn run_full(twitch: Twitch, input: ScanInput, tx: UnboundedSender<ScanEvent>) {
    let ctx = Ctx { twitch, tx };
    let result = full(&ctx, input).await;
    let _ = ctx.tx.send(ScanEvent::Done(result));
}

/// Only the inventory, merged into what is already known. Cheap, and used
/// after a claim or to read the link status once progress has begun.
pub async fn run_light(
    twitch: Twitch,
    previous: Vec<Campaign>,
    slugs: HashMap<String, Option<Game>>,
    tx: UnboundedSender<ScanEvent>,
) {
    let result = async {
        let response = twitch.op("Inventory", json!({})).await?;
        let inventory = parse::inventory(&response)?;
        Ok(ScanOutput {
            campaigns: parse::merge(previous, &inventory),
            candidates: None,
            slugs,
        })
    }
    .await;
    let _ = tx.send(ScanEvent::Done(result));
}

async fn full(ctx: &Ctx, mut input: ScanInput) -> Result<ScanOutput, RuntimeError> {
    ctx.note("Reading your inventory…");
    let inventory = parse::inventory(&ctx.twitch.op("Inventory", json!({})).await?)?;
    let mut known = match dashboard(ctx, input.user_id).await {
        Ok(list) => list,
        Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
        Err(e) => {
            ctx.log(
                "warn",
                format!("campaign list unavailable ({e}); using channel discovery"),
            );
            Vec::new()
        }
    };
    let mut campaigns = parse::merge(known.clone(), &inventory);

    let games = games_to_scan(ctx, &mut input, &campaigns).await?;
    let mut streams: Vec<Stream> = Vec::new();
    for game in &games {
        let Some(slug) = &game.slug else { continue };
        let vars = json!({"slug": slug, "limit": 30, "options": {
            "includeRestricted": ["SUB_ONLY_LIVE"], "systemFilters": ["DROPS_ENABLED"]}});
        match ctx.twitch.op("GameDirectory", vars).await {
            Ok(v) => streams.extend(parse::directory(&v, true)?),
            Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
            Err(e) => ctx.log("warn", format!("directory for {} failed: {e}", game.name)),
        }
    }

    if known.is_empty() {
        streams.extend(live_streams(ctx).await?);
    }

    let discovered = discover(ctx, &input, &streams, &campaigns).await?;
    if !discovered.is_empty() {
        ctx.log(
            "info",
            format!(
                "Found {} campaign(s) through live channels",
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
    candidates.extend(acl_candidates(ctx, &input.settings, &campaigns).await?);
    let mut seen = HashSet::new();
    candidates.retain(|c| seen.insert(c.stream.channel_id));
    Ok(ScanOutput {
        campaigns,
        candidates: Some(candidates),
        slugs: input.slugs,
    })
}

async fn dashboard(ctx: &Ctx, user_id: u64) -> Result<Vec<Campaign>, RuntimeError> {
    let ids = parse::dashboard_ids(&ctx.twitch.op("Campaigns", json!({})).await?)?;
    let config = ctx.twitch.config();
    let mut out = Vec::new();
    for chunk in ids.chunks(BATCH) {
        let bodies = chunk
            .iter()
            .map(|id| {
                config.request(
                    "CampaignDetails",
                    json!({"channelLogin": user_id.to_string(), "dropID": id}),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let response = ctx.twitch.gql(&Value::Array(bodies)).await?;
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

/// Games the user named (or all with campaigns, unless priority-only), with slugs.
async fn games_to_scan(
    ctx: &Ctx,
    input: &mut ScanInput,
    campaigns: &[Campaign],
) -> Result<Vec<Game>, RuntimeError> {
    let settings = &input.settings;
    let mut names: Vec<String> = settings.priority.clone();
    if settings.mode != PriorityMode::PriorityOnly {
        names.extend(
            campaigns
                .iter()
                .filter(|c| c.linked || settings.mine_unlinked)
                .map(|c| c.game.name.clone()),
        );
    }
    let mut seen = HashSet::new();
    names.retain(|n| !settings.is_excluded(n) && seen.insert(n.trim().to_lowercase()));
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
            None => match input.slugs.get(&key) {
                Some(cached) => cached.clone(),
                None => {
                    let found = match ctx.twitch.op("SlugRedirect", json!({"name": name})).await {
                        Ok(v) => parse::slug_redirect(&v)?,
                        Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
                        Err(e) => {
                            ctx.log("warn", format!("could not look up game {name}: {e}"));
                            None
                        }
                    };
                    input.slugs.insert(key, found.clone());
                    found
                }
            },
        };
        out.extend(game);
    }
    Ok(out)
}

/// Pages through every live channel that has drops enabled, any game.
async fn live_streams(ctx: &Ctx) -> Result<Vec<Stream>, RuntimeError> {
    let config = ctx.twitch.config();
    let mut out: Vec<Stream> = Vec::new();
    let mut after: Option<String> = None;
    for page_no in 1..=MAX_SCAN_PAGES {
        let body = config.raw_request("DropsStreams", json!({"after": after}))?;
        let page = match ctx.twitch.gql(&body).await {
            Ok(v) => parse::drop_streams(&v)?,
            Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
            Err(e) => {
                ctx.log("warn", format!("scan of live channels stopped early: {e}"));
                break;
            }
        };
        out.extend(page.streams);
        if page_no % 5 == 0 {
            ctx.note(format!(
                "Looking through live channels… {} so far",
                out.len()
            ));
        }
        if !page.has_next {
            break;
        }
        after = page.cursor;
    }
    Ok(out)
}

/// Asks the live channels which campaigns they can earn. Twitch hides the
/// campaign list from some logins; this finds every campaign that has at
/// least one live channel (upstream PR #1174's idea, applied to all of them).
async fn discover(
    ctx: &Ctx,
    input: &ScanInput,
    streams: &[Stream],
    known: &[Campaign],
) -> Result<Vec<Campaign>, RuntimeError> {
    let settings = &input.settings;
    let mut seen_channels = HashSet::new();
    let mut asked_per_game: HashMap<u64, usize> = HashMap::new();
    let mut picked: Vec<&Stream> = Vec::new();
    for s in streams {
        let Some(game) = &s.game else { continue };
        let wanted = !settings.is_excluded(&game.name)
            && (settings.mode != PriorityMode::PriorityOnly
                || settings.priority_index(&game.name).is_some());
        if wanted && picked.len() < MAX_ASKED_CHANNELS && seen_channels.insert(s.channel_id) {
            *asked_per_game.entry(game.id).or_default() += 1;
            picked.push(s);
        }
    }
    let known_ids: HashSet<&str> = known.iter().map(|c| c.id.as_str()).collect();
    let config = ctx.twitch.config();
    let chunks: Vec<&[&Stream]> = picked.chunks(BATCH).collect();
    let total = chunks.len();
    // owned request bodies: the futures below must not borrow from this scope
    let bodies: Vec<Value> = chunks
        .iter()
        .map(|chunk| {
            chunk
                .iter()
                .map(|s| {
                    config.request(
                        "AvailableDrops",
                        json!({"channelID": s.channel_id.to_string()}),
                    )
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array)
        })
        .collect::<Result<_, _>>()?;

    let twitch = ctx.twitch.clone();
    let mut batches = futures_util::stream::iter(bodies)
        .map(move |body| {
            let twitch = twitch.clone();
            async move { twitch.gql(&body).await }
        })
        .buffered(CONCURRENCY);

    // campaign id -> (campaign, channels that offered it)
    let mut found: Vec<(Campaign, Vec<AclChannel>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut done = 0;
    let mut failures = 0;
    for chunk in &chunks {
        let Some(result) = batches.next().await else {
            break;
        };
        done += 1;
        if done % 5 == 0 || done == total {
            ctx.note(format!(
                "Asking channels what they offer… {done}/{total}, {} campaigns so far",
                found.len()
            ));
        }
        let response = match result {
            Ok(v) => v,
            Err(RuntimeError::NotLoggedIn) => return Err(RuntimeError::NotLoggedIn),
            Err(e) => {
                failures += 1;
                if failures == 1 {
                    ctx.log("warn", format!("channel discovery had an error: {e}"));
                }
                continue;
            }
        };
        let Some(items) = response.as_array() else {
            continue;
        };
        for (stream, item) in chunk.iter().zip(items) {
            for campaign in parse::available_drops(item)? {
                if known_ids.contains(campaign.id.as_str()) {
                    continue;
                }
                let channel = AclChannel {
                    id: stream.channel_id,
                    login: stream.login.clone(),
                    display_name: stream.display_name.clone(),
                };
                match index.get(&campaign.id) {
                    Some(i) => found[*i].1.push(channel),
                    None => {
                        index.insert(campaign.id.clone(), found.len());
                        found.push((campaign, vec![channel]));
                    }
                }
            }
        }
    }

    let mut out = Vec::with_capacity(found.len());
    for (mut campaign, channels) in found {
        let seen = channels.len();
        let asked = asked_per_game.get(&campaign.game.id).copied().unwrap_or(0);
        // offered by most of the game's channels: any channel with drops can earn it
        let general = if campaign.game.is_special() {
            seen >= 5
        } else {
            seen >= 3 && seen * 2 >= asked
        };
        campaign.channels = if general {
            Vec::new()
        } else {
            channels.into_iter().take(MAX_ACL_CHANNELS).collect()
        };
        out.push(campaign);
    }
    parse::infer_linked(&mut out, known, &input.remembered);
    Ok(out)
}

/// Live status of channels named by a campaign's allow list.
async fn acl_candidates(
    ctx: &Ctx,
    settings: &Settings,
    campaigns: &[Campaign],
) -> Result<Vec<Candidate>, RuntimeError> {
    let mut out = Vec::new();
    let mut checked = HashSet::new();
    for campaign in ranked(campaigns, settings, Utc::now()).into_iter().take(5) {
        for channel in campaign.channels.iter().take(20) {
            if !checked.insert(channel.id) {
                continue;
            }
            let response = ctx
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
                Err(e) => ctx.log("warn", format!("status of {} unknown: {e}", channel.login)),
            }
        }
    }
    Ok(out)
}
