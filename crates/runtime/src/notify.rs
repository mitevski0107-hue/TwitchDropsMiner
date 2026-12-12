//! Discord and Telegram messages for claims and problems.
//!
//! The Discord webhook must be an https discord.com address, so a dashboard
//! user cannot point the server at an arbitrary URL.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotifyConfig {
    pub discord_webhook: Option<String>,
    pub telegram_token: Option<String>,
    pub telegram_chat: Option<String>,
}

// Webhook URLs and bot tokens are secrets: never print them.
impl std::fmt::Debug for NotifyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotifyConfig")
            .field("discord", &self.discord_webhook.is_some())
            .field("telegram", &self.telegram_token.is_some())
            .finish()
    }
}

/// What the dashboard may know: which channels are set up, not their secrets.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct NotifyStatus {
    pub discord: bool,
    pub telegram: bool,
}

fn blank_to_none(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

impl NotifyConfig {
    pub fn status(&self) -> NotifyStatus {
        NotifyStatus {
            discord: blank_to_none(&self.discord_webhook).is_some(),
            telegram: blank_to_none(&self.telegram_token).is_some()
                && blank_to_none(&self.telegram_chat).is_some(),
        }
    }

    /// Normalizes (blank means unset) and checks every present field.
    pub fn validated(mut self) -> Result<Self, String> {
        for field in [
            &mut self.discord_webhook,
            &mut self.telegram_token,
            &mut self.telegram_chat,
        ] {
            *field = blank_to_none(field).map(str::to_owned);
        }
        if let Some(url) = &self.discord_webhook {
            let rest = url
                .strip_prefix("https://")
                .ok_or("Discord webhook must start with https://")?;
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            let allowed = ["discord.com", "discordapp.com"];
            if !allowed
                .iter()
                .any(|a| host == *a || host.ends_with(&format!(".{a}")))
                || !rest[host.len()..].starts_with("/api/webhooks/")
            {
                return Err("not a Discord webhook address".into());
            }
        }
        if let Some(token) = &self.telegram_token
            && !token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
        {
            return Err("Telegram token has unexpected characters".into());
        }
        if let Some(chat) = &self.telegram_chat {
            let ok = chat.strip_prefix('@').map_or_else(
                || {
                    chat.trim_start_matches('-')
                        .chars()
                        .all(|c| c.is_ascii_digit())
                        && !chat.is_empty()
                },
                |name| {
                    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                },
            );
            if !ok {
                return Err("Telegram chat must be a number or @name".into());
            }
        }
        if self.telegram_token.is_some() != self.telegram_chat.is_some() {
            return Err("Telegram needs both a token and a chat".into());
        }
        Ok(self)
    }
}

#[derive(Clone)]
pub struct Notifier {
    http: reqwest::Client,
    config: NotifyConfig,
    telegram_base: String,
}

impl Notifier {
    pub fn new(config: NotifyConfig) -> Option<Self> {
        Self::with_telegram_base(config, "https://api.telegram.org".into())
    }

    pub fn with_telegram_base(config: NotifyConfig, telegram_base: String) -> Option<Self> {
        let status = config.status();
        if !status.discord && !status.telegram {
            return None;
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .ok()?;
        Some(Self {
            http,
            config,
            telegram_base,
        })
    }

    /// Sends to every configured channel. Returns one error text per failure.
    pub async fn send(&self, text: &str) -> Vec<String> {
        let mut errors = Vec::new();
        if let Some(url) = blank_to_none(&self.config.discord_webhook) {
            self.post(url, &json!({"content": text}), "Discord", &mut errors)
                .await;
        }
        if let (Some(token), Some(chat)) = (
            blank_to_none(&self.config.telegram_token),
            blank_to_none(&self.config.telegram_chat),
        ) {
            let url = format!("{}/bot{token}/sendMessage", self.telegram_base);
            self.post(
                &url,
                &json!({"chat_id": chat, "text": text}),
                "Telegram",
                &mut errors,
            )
            .await;
        }
        errors
    }

    /// `send_to_discord` for tests: skips the host rule that `validated` enforces.
    pub async fn send_to(&self, url: &str, body: &serde_json::Value) -> Option<String> {
        let mut errors = Vec::new();
        self.post(url, body, "webhook", &mut errors).await;
        errors.pop()
    }

    async fn post(
        &self,
        url: &str,
        body: &serde_json::Value,
        name: &str,
        errors: &mut Vec<String>,
    ) {
        // never include the URL in an error: it contains the secret
        match self.http.post(url).json(body).send().await {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => errors.push(format!("{name} answered HTTP {}", r.status())),
            Err(e) => errors.push(format!("{name} unreachable ({})", e.without_url())),
        }
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn cfg(discord: Option<&str>, token: Option<&str>, chat: Option<&str>) -> NotifyConfig {
        NotifyConfig {
            discord_webhook: discord.map(Into::into),
            telegram_token: token.map(Into::into),
            telegram_chat: chat.map(Into::into),
        }
    }

    #[test]
    fn only_discord_webhook_addresses_are_accepted() {
        assert!(
            cfg(Some("https://discord.com/api/webhooks/1/abc"), None, None)
                .validated()
                .is_ok()
        );
        assert!(
            cfg(
                Some("https://canary.discord.com/api/webhooks/1/abc"),
                None,
                None
            )
            .validated()
            .is_ok()
        );
        for bad in [
            "http://discord.com/api/webhooks/1/a",
            "https://evil.example/api/webhooks/1/a",
            "https://discord.com.evil.example/api/webhooks/1/a",
            "https://evildiscord.com/api/webhooks/1/a",
            "https://discord.com/other",
            "https://127.0.0.1/api/webhooks/1/a",
        ] {
            assert!(cfg(Some(bad), None, None).validated().is_err(), "{bad}");
        }
    }

    #[test]
    fn telegram_needs_both_and_sane_characters() {
        assert!(
            cfg(None, Some("123:ABC-def_1"), Some("-100123"))
                .validated()
                .is_ok()
        );
        assert!(
            cfg(None, Some("123:ABC"), Some("@mychannel"))
                .validated()
                .is_ok()
        );
        assert!(cfg(None, Some("123:ABC"), None).validated().is_err());
        assert!(cfg(None, Some("a/b"), Some("1")).validated().is_err());
        assert!(
            cfg(None, Some("1:A"), Some("not a chat"))
                .validated()
                .is_err()
        );
    }

    #[test]
    fn blank_fields_mean_unset_and_debug_hides_secrets() {
        let c = cfg(Some("  "), Some(""), None).validated().expect("valid");
        assert_eq!(c, NotifyConfig::default());
        assert_eq!(c.status(), NotifyStatus::default());
        let secret = cfg(
            Some("https://discord.com/api/webhooks/1/TOPSECRET"),
            None,
            None,
        );
        assert!(!format!("{secret:?}").contains("TOPSECRET"));
        assert!(Notifier::new(NotifyConfig::default()).is_none());
    }

    #[tokio::test]
    async fn telegram_message_reaches_the_bot_api() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/bot123:ABC/sendMessage"))
            .and(body_partial_json(json!({"chat_id": "42", "text": "hello"})))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let n = Notifier::with_telegram_base(cfg(None, Some("123:ABC"), Some("42")), server.uri())
            .expect("notifier");
        assert!(n.send("hello").await.is_empty());
    }

    #[tokio::test]
    async fn failures_are_reported_without_leaking_the_secret_url() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let n = Notifier::with_telegram_base(
            cfg(None, Some("123:SECRETTOKEN"), Some("42")),
            server.uri(),
        )
        .expect("notifier");
        let errors = n.send("x").await;
        assert_eq!(errors.len(), 1);
        assert!(
            errors[0].contains("500") && !errors[0].contains("SECRETTOKEN"),
            "{errors:?}"
        );
        // unreachable host: reqwest's error text normally holds the URL
        let down = Notifier::with_telegram_base(
            cfg(None, Some("123:SECRETTOKEN"), Some("42")),
            "http://127.0.0.1:9".into(),
        )
        .expect("notifier");
        let errors = down.send("x").await;
        assert!(!errors[0].contains("SECRETTOKEN"), "{errors:?}");
    }
}
