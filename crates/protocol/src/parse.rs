//! Raw Twitch JSON -> domain types. Each function takes the whole GQL
//! response (`{"data": ...}`) so callers never touch JSON themselves.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::error::ProtocolError;
use crate::models::{
    AclChannel, Benefit, Campaign, CurrentDrop, Game, Inventory, PlaybackToken, Stream, TimedDrop,
};

/// Twitch sends ids as strings in some places and numbers in others.
fn flex_u64<'de, D: Deserializer<'de>>(de: D) -> Result<u64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Num(u64),
        Text(String),
    }
    match Id::deserialize(de)? {
        Id::Num(n) => Ok(n),
        Id::Text(s) => s.trim().parse().map_err(serde::de::Error::custom),
    }
}

fn null_default<'de, D, T>(de: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGame {
    #[serde(deserialize_with = "flex_u64")]
    id: u64,
    display_name: Option<String>,
    name: Option<String>,
    slug: Option<String>,
}

impl RawGame {
    fn convert(self) -> Option<Game> {
        Some(Game {
            id: self.id,
            name: self.display_name.or(self.name)?,
            slug: self.slug,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawBenefit {
    id: String,
    name: String,
    #[serde(rename = "imageAssetURL")]
    image_asset_url: Option<String>,
}

#[derive(Deserialize)]
struct RawBenefitEdge {
    benefit: RawBenefit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDropSelf {
    #[serde(default, deserialize_with = "null_default")]
    current_minutes_watched: u32,
    #[serde(rename = "dropInstanceID")]
    drop_instance_id: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    is_claimed: bool,
}

#[derive(Deserialize)]
struct RawId {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDrop {
    id: String,
    name: String,
    start_at: DateTime<Utc>,
    end_at: DateTime<Utc>,
    #[serde(default, deserialize_with = "null_default")]
    required_minutes_watched: u32,
    #[serde(default, deserialize_with = "null_default")]
    benefit_edges: Vec<RawBenefitEdge>,
    #[serde(default, rename = "self")]
    own: Option<RawDropSelf>,
    #[serde(default, deserialize_with = "null_default")]
    precondition_drops: Vec<RawId>,
}

#[derive(Deserialize)]
struct RawAclChannel {
    #[serde(deserialize_with = "flex_u64")]
    id: u64,
    name: String,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct RawAllow {
    #[serde(default, deserialize_with = "null_default")]
    channels: Vec<RawAclChannel>,
    #[serde(default = "yes", rename = "isEnabled")]
    is_enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct RawCampaignSelf {
    #[serde(
        default,
        rename = "isAccountConnected",
        deserialize_with = "null_default"
    )]
    is_account_connected: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCampaign {
    id: String,
    name: String,
    game: Option<RawGame>,
    start_at: Option<DateTime<Utc>>,
    end_at: DateTime<Utc>,
    #[serde(rename = "accountLinkURL")]
    account_link_url: Option<String>,
    allow: Option<RawAllow>,
    #[serde(default, rename = "self")]
    own: Option<RawCampaignSelf>,
    #[serde(default, deserialize_with = "null_default")]
    time_based_drops: Vec<RawDrop>,
}

impl RawCampaign {
    /// `None` for campaigns without a game or without timed drops; Twitch
    /// returns those and the miner cannot use them.
    fn convert(self, context: &'static str) -> Result<Option<Campaign>, ProtocolError> {
        let Some(game) = self.game.and_then(RawGame::convert) else {
            return Ok(None);
        };
        if self.time_based_drops.is_empty() {
            return Ok(None);
        }
        let _ = context;
        let drops: Vec<TimedDrop> = self
            .time_based_drops
            .into_iter()
            .map(|d| {
                let own = d.own;
                TimedDrop {
                    id: d.id,
                    name: d.name,
                    starts_at: d.start_at,
                    ends_at: d.end_at,
                    required_minutes: d.required_minutes_watched,
                    current_minutes: own.as_ref().map_or(0, |s| s.current_minutes_watched),
                    claim_id: own.as_ref().and_then(|s| s.drop_instance_id.clone()),
                    is_claimed: own.as_ref().is_some_and(|s| s.is_claimed),
                    benefits: d
                        .benefit_edges
                        .into_iter()
                        .map(|e| Benefit {
                            id: e.benefit.id,
                            name: e.benefit.name,
                            image_url: e.benefit.image_asset_url,
                        })
                        .collect(),
                    preconditions: d.precondition_drops.into_iter().map(|p| p.id).collect(),
                }
            })
            .collect();
        let starts_at = self
            .start_at
            .or_else(|| drops.iter().map(|d| d.starts_at).min())
            .unwrap_or(self.end_at);
        let channels = match self.allow {
            Some(allow) if allow.is_enabled => allow
                .channels
                .into_iter()
                .map(|c| AclChannel {
                    id: c.id,
                    login: c.name,
                    display_name: c.display_name,
                })
                .collect(),
            _ => Vec::new(),
        };
        Ok(Some(Campaign {
            id: self.id,
            name: self.name,
            game,
            starts_at,
            ends_at: self.end_at,
            linked: self.own.as_ref().is_some_and(|s| s.is_account_connected),
            link_verified: self.own.is_some(),
            link_url: self.account_link_url,
            channels,
            drops,
        }))
    }
}

fn walk<'a>(
    value: &'a Value,
    context: &'static str,
    path: &[&'static str],
) -> Result<&'a Value, ProtocolError> {
    let mut current = value;
    for key in path {
        current = current
            .get(*key)
            .ok_or_else(|| ProtocolError::missing(context, key))?;
    }
    Ok(current)
}

fn campaigns_from(list: &Value, context: &'static str) -> Result<Vec<Campaign>, ProtocolError> {
    if list.is_null() {
        return Ok(Vec::new());
    }
    let raw: Vec<RawCampaign> =
        serde_json::from_value(list.clone()).map_err(ProtocolError::json(context))?;
    let mut out = Vec::with_capacity(raw.len());
    for campaign in raw {
        if let Some(c) = campaign.convert(context)? {
            out.push(c);
        }
    }
    Ok(out)
}

/// `Inventory`: campaigns in progress plus already claimed benefits.
pub fn inventory(response: &Value) -> Result<Inventory, ProtocolError> {
    const CTX: &str = "Inventory";
    let inv = walk(response, CTX, &["data", "currentUser", "inventory"])?;
    let campaigns = campaigns_from(
        inv.get("dropCampaignsInProgress").unwrap_or(&Value::Null),
        CTX,
    )?;
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Edge {
        id: String,
        last_awarded_at: DateTime<Utc>,
    }
    let edges: Vec<Edge> = match inv.get("gameEventDrops") {
        Some(v) if !v.is_null() => {
            serde_json::from_value(v.clone()).map_err(ProtocolError::json(CTX))?
        }
        _ => Vec::new(),
    };
    Ok(Inventory {
        campaigns,
        claimed_benefits: edges
            .into_iter()
            .map(|e| (e.id, e.last_awarded_at))
            .collect::<HashMap<_, _>>(),
    })
}

/// `DropsHighlightService_AvailableDrops`: campaigns one live channel can earn.
pub fn available_drops(response: &Value) -> Result<Vec<Campaign>, ProtocolError> {
    const CTX: &str = "AvailableDrops";
    let channel = walk(response, CTX, &["data", "channel"])?;
    if channel.is_null() {
        return Ok(Vec::new());
    }
    campaigns_from(
        channel.get("viewerDropCampaigns").unwrap_or(&Value::Null),
        CTX,
    )
}

/// `DropCurrentSessionContext`: what Twitch says is being earned right now.
pub fn current_drop(response: &Value) -> Result<Option<CurrentDrop>, ProtocolError> {
    const CTX: &str = "CurrentDrop";
    let session = walk(
        response,
        CTX,
        &["data", "currentUser", "dropCurrentSession"],
    )?;
    if session.is_null() {
        return Ok(None);
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Session {
        #[serde(rename = "dropID")]
        drop_id: String,
        #[serde(default, deserialize_with = "null_default")]
        current_minutes_watched: u32,
    }
    let s: Session = serde_json::from_value(session.clone()).map_err(ProtocolError::json(CTX))?;
    Ok(Some(CurrentDrop {
        drop_id: s.drop_id,
        minutes: s.current_minutes_watched,
    }))
}

/// `DirectoryPage_Game`: live streams of one game.
pub fn directory(response: &Value, drops_enabled: bool) -> Result<Vec<Stream>, ProtocolError> {
    const CTX: &str = "GameDirectory";
    let data = walk(response, CTX, &["data"])?;
    let Some(edges) = data
        .get("game")
        .filter(|g| !g.is_null())
        .and_then(|g| g.pointer("/streams/edges"))
        .and_then(Value::as_array)
    else {
        return Ok(Vec::new());
    };
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Broadcaster {
        #[serde(deserialize_with = "flex_u64")]
        id: u64,
        login: String,
        display_name: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Node {
        id: Option<String>,
        title: Option<String>,
        #[serde(default, deserialize_with = "null_default")]
        viewers_count: u64,
        broadcaster: Option<Broadcaster>,
        game: Option<RawGame>,
    }
    let mut out = Vec::new();
    for edge in edges {
        let Some(node) = edge.get("node") else {
            continue;
        };
        let node: Node = serde_json::from_value(node.clone()).map_err(ProtocolError::json(CTX))?;
        let Some(b) = node.broadcaster else {
            continue;
        };
        out.push(Stream {
            channel_id: b.id,
            login: b.login,
            display_name: b.display_name,
            broadcast_id: node.id,
            viewers: node.viewers_count,
            title: node.title,
            game: node.game.and_then(RawGame::convert),
            drops_enabled,
        });
    }
    Ok(out)
}

/// `VideoPlayerStreamInfoOverlayChannel`: is a channel live, and playing what.
/// `None` means offline or unknown channel.
pub fn stream_info(response: &Value, login: &str) -> Result<Option<Stream>, ProtocolError> {
    const CTX: &str = "StreamInfo";
    let user = walk(response, CTX, &["data", "user"])?;
    if user.is_null() {
        return Ok(None);
    }
    let Some(stream) = user.get("stream").filter(|s| !s.is_null()) else {
        return Ok(None);
    };
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct S {
        id: Option<String>,
        #[serde(default, deserialize_with = "null_default")]
        viewers_count: u64,
        game: Option<RawGame>,
    }
    let s: S = serde_json::from_value(stream.clone()).map_err(ProtocolError::json(CTX))?;
    let channel_id = user
        .get("id")
        .and_then(|v| match v {
            Value::String(t) => t.parse().ok(),
            Value::Number(n) => n.as_u64(),
            _ => None,
        })
        .ok_or_else(|| ProtocolError::missing(CTX, "user.id"))?;
    Ok(Some(Stream {
        channel_id,
        login: login.to_owned(),
        display_name: user
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_owned),
        broadcast_id: s.id,
        viewers: s.viewers_count,
        title: user
            .pointer("/broadcastSettings/title")
            .and_then(Value::as_str)
            .map(str::to_owned),
        game: s.game.and_then(RawGame::convert),
        drops_enabled: false,
    }))
}

/// `PlaybackAccessToken`.
pub fn playback_token(response: &Value) -> Result<PlaybackToken, ProtocolError> {
    const CTX: &str = "PlaybackAccessToken";
    let t = walk(response, CTX, &["data", "streamPlaybackAccessToken"])?;
    let text = |key: &'static str| {
        t.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| ProtocolError::missing(CTX, key))
    };
    Ok(PlaybackToken {
        value: text("value")?,
        signature: text("signature")?,
    })
}

/// `DropsPage_ClaimDropRewards`: Ok(()) when the claim went through or the
/// drop was already claimed.
pub fn claim_result(response: &Value) -> Result<(), ProtocolError> {
    const CTX: &str = "ClaimDrop";
    if let Some(errors) = response.pointer("/data/errors").filter(|e| !e.is_null()) {
        return Err(ProtocolError::Api(errors.to_string()));
    }
    let claim = walk(response, CTX, &["data", "claimDropRewards"])?;
    if claim.is_null() {
        return Err(ProtocolError::missing(CTX, "claimDropRewards"));
    }
    match claim.get("status").and_then(Value::as_str) {
        Some("ELIGIBLE_FOR_ALL" | "DROP_INSTANCE_ALREADY_CLAIMED") => Ok(()),
        Some(other) => Err(ProtocolError::Api(format!("claim status {other}"))),
        None => Err(ProtocolError::missing(CTX, "status")),
    }
}

/// Merges `Inventory` progress into the general campaign list. Campaigns that
/// only appear in the inventory are kept, since Twitch still lets them be
/// finished.
pub fn merge(available: Vec<Campaign>, inventory: &Inventory) -> Vec<Campaign> {
    let mut by_id: HashMap<String, Campaign> =
        available.into_iter().map(|c| (c.id.clone(), c)).collect();
    for owned in &inventory.campaigns {
        match by_id.get_mut(&owned.id) {
            Some(existing) => existing.absorb_progress(owned),
            None => {
                by_id.insert(owned.id.clone(), owned.clone());
            }
        }
    }
    for campaign in by_id.values_mut() {
        for drop in &mut campaign.drops {
            if !drop.is_claimed
                && !drop.benefits.is_empty()
                && drop
                    .benefits
                    .iter()
                    .all(|b| inventory.claimed_benefits.contains_key(&b.id))
            {
                drop.is_claimed = true;
            }
        }
    }
    let mut out: Vec<Campaign> = by_id.into_values().collect();
    out.sort_by(|a, b| a.ends_at.cmp(&b.ends_at).then_with(|| a.id.cmp(&b.id)));
    out
}

/// `ViewerDropsDashboard`: ids of campaigns that are active or upcoming.
/// Since 2026-09 Twitch may answer `null` here; that is an empty list, and
/// the caller falls back to channel based discovery.
pub fn dashboard_ids(response: &Value) -> Result<Vec<String>, ProtocolError> {
    const CTX: &str = "Campaigns";
    let list = walk(response, CTX, &["data", "currentUser"])?;
    let Some(items) = list.get("dropCampaigns").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    Ok(items
        .iter()
        .filter(|c| {
            matches!(
                c.get("status").and_then(Value::as_str),
                Some("ACTIVE" | "UPCOMING")
            )
        })
        .filter_map(|c| c.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect())
}

/// `DropCampaignDetails`: one full campaign, or `None` when Twitch hides it.
pub fn campaign_details(response: &Value) -> Result<Option<Campaign>, ProtocolError> {
    const CTX: &str = "CampaignDetails";
    let user = walk(response, CTX, &["data", "user"])?;
    match user.get("dropCampaign") {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => {
            let raw: RawCampaign =
                serde_json::from_value(raw.clone()).map_err(ProtocolError::json(CTX))?;
            raw.convert(CTX)
        }
    }
}

/// `DirectoryGameRedirect`: turns a game name into a game with its slug.
pub fn slug_redirect(response: &Value) -> Result<Option<Game>, ProtocolError> {
    const CTX: &str = "SlugRedirect";
    let game = walk(response, CTX, &["data", "game"])?;
    if game.is_null() {
        return Ok(None);
    }
    let raw: RawGame = serde_json::from_value(game.clone()).map_err(ProtocolError::json(CTX))?;
    Ok(raw.convert())
}

/// `AvailableDrops` carries no account-link information. Like upstream PR
/// #1174: copy it from a known campaign of the same game, and assume linked
/// when the game is new. Without this every discovered campaign would be
/// skipped as "not linked".
///
/// `remembered` holds earlier findings by game id (true: progress was seen,
/// false: none was); those win over guesses.
pub fn infer_linked(
    discovered: &mut [Campaign],
    known: &[Campaign],
    remembered: &HashMap<u64, bool>,
) {
    for campaign in discovered {
        let game = campaign.game.id;
        if let Some(fact) = remembered.get(&game) {
            campaign.linked = *fact;
            campaign.link_verified = *fact;
        } else if let Some(k) = known.iter().find(|k| k.game.id == game && k.link_verified) {
            campaign.linked = k.linked;
            campaign.link_verified = true;
        } else {
            campaign.linked = true;
            campaign.link_verified = false;
        }
    }
}

/// One page of live drops-enabled streams.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamsPage {
    pub streams: Vec<Stream>,
    /// Cursor of the last edge, for the next page.
    pub cursor: Option<String>,
    pub has_next: bool,
}

/// Result of the `DropsStreams` raw query.
pub fn drop_streams(response: &Value) -> Result<StreamsPage, ProtocolError> {
    const CTX: &str = "DropsStreams";
    if let Some(errors) = response.get("errors").filter(|e| !e.is_null()) {
        return Err(ProtocolError::Api(errors.to_string()));
    }
    let streams = walk(response, CTX, &["data", "streams"])?;
    if streams.is_null() {
        return Ok(StreamsPage::default());
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Broadcaster {
        #[serde(deserialize_with = "flex_u64")]
        id: u64,
        login: String,
        display_name: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Node {
        id: Option<String>,
        title: Option<String>,
        #[serde(default, deserialize_with = "null_default")]
        viewers_count: u64,
        broadcaster: Option<Broadcaster>,
        game: Option<RawGame>,
    }
    let edges = streams.get("edges").and_then(Value::as_array);
    let mut page = StreamsPage {
        has_next: streams
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ..StreamsPage::default()
    };
    for edge in edges.into_iter().flatten() {
        page.cursor = edge
            .get("cursor")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let Some(node) = edge.get("node").filter(|n| !n.is_null()) else {
            continue;
        };
        let node: Node = serde_json::from_value(node.clone()).map_err(ProtocolError::json(CTX))?;
        let (Some(b), Some(game)) = (node.broadcaster, node.game.and_then(RawGame::convert)) else {
            continue;
        };
        page.streams.push(Stream {
            channel_id: b.id,
            login: b.login,
            display_name: b.display_name,
            broadcast_id: node.id,
            viewers: node.viewers_count,
            title: node.title,
            game: Some(game),
            drops_enabled: true,
        });
    }
    if page.cursor.is_none() {
        page.has_next = false;
    }
    Ok(page)
}
