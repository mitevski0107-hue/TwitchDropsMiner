//! Protocol constants that Twitch changes often (client ids, GQL hashes,
//! user agent). Kept as plain data so they can be replaced without a release.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::ProtocolError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    /// Rejected by Twitch for device-code login since 2026-09-18 ("invalid client").
    AndroidApp,
    /// The only client Twitch still issues device codes to (checked 2026-12-11).
    #[default]
    Smartbox,
    /// Rejected for device-code login; needs an integrity token for many queries.
    Web,
}

/// How one Twitch client identifies itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientProfile {
    pub client_id: String,
    pub client_url: String,
    pub user_agent: String,
}

impl ClientKind {
    pub fn key(self) -> &'static str {
        match self {
            Self::AndroidApp => "android_app",
            Self::Smartbox => "smartbox",
            Self::Web => "web",
        }
    }
}

/// One persisted GQL operation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Operation {
    /// `operationName` sent to Twitch.
    pub name: String,
    pub sha256: String,
    /// Variables always sent with this operation.
    #[serde(default)]
    pub variables: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtocolConfig {
    /// Bumped whenever the data changes; a newer config replaces an older one.
    pub revision: u64,
    pub client_id: String,
    pub client_url: String,
    pub user_agent: String,
    pub gql_url: String,
    pub operations: BTreeMap<String, Operation>,
    /// Known client identities by `ClientKind::key`. Updatable, since Twitch
    /// retires them one at a time.
    #[serde(default)]
    pub clients: BTreeMap<String, ClientProfile>,
    /// Plain GraphQL documents for things Twitch has no persisted query for
    /// us to call. Updatable like the hashes.
    #[serde(default)]
    pub raw_queries: BTreeMap<String, String>,
}

/// Live streams that have drops enabled, any game, 30 per page. Works for the
/// Smart TV client, which gets no campaign list at all.
pub const DROPS_STREAMS_QUERY: &str = "query($after: Cursor) { streams(first: 30, after: $after, \
    options: {systemFilters: [DROPS_ENABLED]}) { pageInfo { hasNextPage } edges { cursor node { \
    id viewersCount title game { id displayName slug } broadcaster { id login displayName } } } } }";

const SMARTBOX_CLIENT_ID: &str = "ue6666qo983tsx6so1t0vnawi233wa";
const SMARTBOX_USER_AGENT: &str = "Mozilla/5.0 (Linux; Android 7.1; Smart Box C1) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36";
const WEB_CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
const WEB_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36";
const ANDROID_CLIENT_ID: &str = "kd1unb4b3q4t58fwlpcbzcbnm76a8fp";
const ANDROID_USER_AGENT: &str = "Dalvik/2.1.0 (Linux; U; Android 16; SM-S911B Build/TP1A.220624.014) \
     tv.twitch.android.app/31.8.0/3108006";

/// Recursive object merge: `extra` wins, but objects on both sides merge.
fn merge_deep(base: &mut Map<String, Value>, extra: Map<String, Value>) {
    for (key, value) in extra {
        match (base.get_mut(&key), value) {
            (Some(Value::Object(existing)), Value::Object(incoming)) => {
                merge_deep(existing, incoming);
            }
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

fn op(name: &str, sha256: &str, variables: Value) -> Operation {
    Operation {
        name: name.to_owned(),
        sha256: sha256.to_owned(),
        variables: match variables {
            Value::Object(map) => map,
            _ => Map::new(),
        },
    }
}

impl ProtocolConfig {
    /// Operations from upstream DevilXD/TwitchDropsMiner (MIT), master of 2026-10-28,
    /// with the default client identity.
    pub fn builtin() -> Self {
        let mut operations = BTreeMap::new();
        let mut add = |key: &str, o: Operation| {
            operations.insert(key.to_owned(), o);
        };
        add(
            "Inventory",
            op(
                "Inventory",
                "8337eb8541b314040b0edde0c09c5c7a2783ba1960aa9edfbf3bac16d0fec404",
                json!({"fetchRewardCampaigns": false}),
            ),
        );
        add(
            "Campaigns",
            op(
                "ViewerDropsDashboard",
                "c16bb890cc8ce7647a96ee69cd313d423a378a3dedadf630a1017cde18975feb",
                json!({"fetchRewardCampaigns": false}),
            ),
        );
        add(
            "CampaignDetails",
            op(
                "DropCampaignDetails",
                "039277bf98f3130929262cc7c6efd9c141ca3749cb6dca442fc8ead9a53f77c1",
                json!({}),
            ),
        );
        add(
            "AvailableDrops",
            op(
                "DropsHighlightService_AvailableDrops",
                "782dad0f032942260171d2d80a654f88bdd0c5a9dddc392e9bc92218a0f42d20",
                json!({}),
            ),
        );
        add(
            "CurrentDrop",
            op(
                "DropCurrentSessionContext",
                "4d06b702d25d652afb9ef835d2a550031f1cf762b193523a92166f40ea3d142b",
                json!({"channelLogin": ""}),
            ),
        );
        add(
            "ClaimDrop",
            op(
                "DropsPage_ClaimDropRewards",
                "a455deea71bdc9015b78eb49f4acfbce8baa7ccbedd28e549bb025bd0f751930",
                json!({}),
            ),
        );
        add(
            "GetStreamInfo",
            op(
                "VideoPlayerStreamInfoOverlayChannel",
                "198492e0857f6aedead9665c81c5a06d67b25b58034649687124083ff288597d",
                json!({}),
            ),
        );
        add(
            "PlaybackAccessToken",
            op(
                "PlaybackAccessToken",
                "ed230aa1e33e07eebb8928504583da78a5173989fadfb1ac94be06a04f3cdbe9",
                json!({
                    "isLive": true, "isVod": false, "platform": "web",
                    "playerType": "site", "vodID": ""
                }),
            ),
        );
        add(
            "GameDirectory",
            op(
                "DirectoryPage_Game",
                "86bcceb4e8b1a51256ff8eed8bd8aae4acacf80d737efe904f84f3aeadf8cafd",
                json!({
                    "limit": 30, "imageWidth": 50, "includeCostreaming": false,
                    "sortTypeIsRecency": false,
                    "options": {
                        "broadcasterLanguages": [], "freeformTags": null,
                        "includeRestricted": ["SUB_ONLY_LIVE"],
                        "recommendationsContext": {"platform": "web"},
                        "sort": "RELEVANCE", "systemFilters": [], "tags": [],
                        "requestID": "JIRA-VXP-2397"
                    }
                }),
            ),
        );
        add(
            "SlugRedirect",
            op(
                "DirectoryGameRedirect",
                "1f0300090caceec51f33c5e20647aceff9017f740f223c3c532ba6fa59f6b6cc",
                json!({}),
            ),
        );
        let profile = |id: &str, url: &str, agent: &str| ClientProfile {
            client_id: id.to_owned(),
            client_url: url.to_owned(),
            user_agent: agent.to_owned(),
        };
        let clients = BTreeMap::from([
            (
                ClientKind::AndroidApp.key().to_owned(),
                profile(
                    ANDROID_CLIENT_ID,
                    "https://www.twitch.tv",
                    ANDROID_USER_AGENT,
                ),
            ),
            (
                ClientKind::Smartbox.key().to_owned(),
                profile(
                    SMARTBOX_CLIENT_ID,
                    "https://android.tv.twitch.tv",
                    SMARTBOX_USER_AGENT,
                ),
            ),
            (
                ClientKind::Web.key().to_owned(),
                profile(WEB_CLIENT_ID, "https://www.twitch.tv", WEB_USER_AGENT),
            ),
        ]);
        Self {
            revision: 1,
            // ANDROID_APP client. Twitch rejected it for device-code login on
            // 2026-09-18; the login module treats the client id as replaceable.
            client_id: ANDROID_CLIENT_ID.to_owned(),
            client_url: "https://www.twitch.tv".to_owned(),
            user_agent: ANDROID_USER_AGENT.to_owned(),
            gql_url: "https://gql.twitch.tv/gql".to_owned(),
            operations,
            clients,
            raw_queries: BTreeMap::from([(
                "DropsStreams".to_owned(),
                DROPS_STREAMS_QUERY.to_owned(),
            )]),
        }
        .with_client(ClientKind::default())
    }

    /// Same operations, different client identity. Twitch disables client ids
    /// one by one, so the identity is a setting, not a constant. Unknown
    /// kinds leave the config unchanged.
    pub fn with_client(mut self, kind: ClientKind) -> Self {
        if let Some(profile) = self.clients.get(kind.key()).cloned() {
            self.client_id = profile.client_id;
            self.client_url = profile.client_url;
            self.user_agent = profile.user_agent;
        }
        self
    }

    /// Which known client identity is active, if any.
    pub fn client_kind(&self) -> Option<ClientKind> {
        [
            ClientKind::Smartbox,
            ClientKind::AndroidApp,
            ClientKind::Web,
        ]
        .into_iter()
        .find(|k| {
            self.clients
                .get(k.key())
                .is_some_and(|p| p.client_id == self.client_id)
        })
    }

    /// Body for a plain GraphQL document stored in `raw_queries`.
    pub fn raw_request(&self, key: &str, variables: Value) -> Result<Value, ProtocolError> {
        let query = self
            .raw_queries
            .get(key)
            .ok_or_else(|| ProtocolError::UnknownOperation(key.to_owned()))?;
        Ok(json!({"query": query, "variables": variables}))
    }

    /// Builds the JSON body for one persisted query. `variables` are merged
    /// over the operation's defaults; nested objects merge key by key, so a
    /// partial `options` override keeps the other options.
    pub fn request(&self, key: &str, variables: Value) -> Result<Value, ProtocolError> {
        let operation = self
            .operations
            .get(key)
            .ok_or_else(|| ProtocolError::UnknownOperation(key.to_owned()))?;
        let mut merged = operation.variables.clone();
        if let Value::Object(extra) = variables {
            merge_deep(&mut merged, extra);
        }
        Ok(json!({
            "operationName": operation.name,
            "variables": merged,
            "extensions": {"persistedQuery": {"version": 1, "sha256Hash": operation.sha256}},
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_merges_variables_over_defaults() {
        let config = ProtocolConfig::builtin();
        let body = config
            .request("CurrentDrop", json!({"channelID": "42"}))
            .ok();
        let body = body.unwrap_or_default();
        assert_eq!(body["operationName"], "DropCurrentSessionContext");
        assert_eq!(body["variables"]["channelID"], "42");
        assert_eq!(body["variables"]["channelLogin"], "");
        assert_eq!(body["extensions"]["persistedQuery"]["version"], 1);
    }

    #[test]
    fn nested_variables_merge_instead_of_replacing() {
        let config = ProtocolConfig::builtin();
        let body = config
            .request(
                "GameDirectory",
                json!({"slug": "g", "options": {"systemFilters": ["DROPS_ENABLED"]}}),
            )
            .unwrap_or_default();
        let options = &body["variables"]["options"];
        assert_eq!(
            options["systemFilters"][0], "DROPS_ENABLED",
            "override applied"
        );
        assert_eq!(options["sort"], "RELEVANCE", "default kept");
        assert_eq!(options["recommendationsContext"]["platform"], "web");
        assert_eq!(body["variables"]["limit"], 30);
    }

    #[test]
    fn unknown_operation_is_an_error() {
        let config = ProtocolConfig::builtin();
        assert!(matches!(
            config.request("Nope", json!({})),
            Err(ProtocolError::UnknownOperation(_))
        ));
    }

    #[test]
    fn client_switch_round_trips_back_to_android() {
        let base = ProtocolConfig::builtin();
        let android = base.clone().with_client(ClientKind::AndroidApp);
        assert_ne!(android.client_id, base.client_id);
        assert_eq!(android.with_client(ClientKind::default()), base);
    }

    #[test]
    fn config_round_trips_through_json() {
        let config = ProtocolConfig::builtin();
        let text = serde_json::to_string(&config).unwrap_or_default();
        let back: Result<ProtocolConfig, _> = serde_json::from_str(&text);
        assert_eq!(back.ok(), Some(config));
    }
}
