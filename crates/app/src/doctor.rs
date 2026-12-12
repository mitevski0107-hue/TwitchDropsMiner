//! `tdm doctor`: the live checks of Phase 0. Run it on your own account; it
//! tells you which parts of the Twitch protocol work today, and can save
//! redacted responses to use as test fixtures.

use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};
use tdm_protocol::parse;
use tdm_runtime::miner::Command;
use tdm_runtime::{Miner, Store, Timing, Twitch, login};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Fail,
}

struct Report {
    fails: u32,
}

impl Report {
    fn line(&mut self, level: Level, text: impl AsRef<str>) {
        let tag = match level {
            Level::Ok => "[ ok ]",
            Level::Warn => "[warn]",
            Level::Fail => {
                self.fails += 1;
                "[FAIL]"
            }
        };
        println!("{tag} {}", text.as_ref());
    }
}

/// Keys whose values must never end up in a shared fixture.
const SECRET_KEYS: [&str; 7] = [
    "dropInstanceID",
    "accountLinkURL",
    "access_token",
    "refresh_token",
    "authorization",
    "signature",
    "value",
];

pub fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                if SECRET_KEYS.contains(&key.as_str()) && v.is_string() {
                    *v = Value::String("REDACTED".into());
                } else {
                    redact(v);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        _ => {}
    }
}

fn save(dir: Option<&Path>, name: &str, mut value: Value) {
    let Some(dir) = dir else { return };
    redact(&mut value);
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let _ = std::fs::write(dir.join(format!("{name}.json")), text);
    }
}

pub async fn run(
    store: &Store,
    t: Twitch,
    live_secs: u64,
    fixtures: Option<&Path>,
) -> Result<(), String> {
    let mut r = Report { fails: 0 };

    // 1. network and clock
    let id_url = format!("{}/oauth2/validate", t.endpoints.id);
    match t.http().get(&id_url).send().await {
        Ok(resp) => {
            r.line(
                Level::Ok,
                format!("Twitch reachable (HTTP {})", resp.status()),
            );
            let skew = resp
                .headers()
                .get("date")
                .and_then(|v| v.to_str().ok())
                .and_then(|d| chrono::DateTime::parse_from_rfc2822(d).ok())
                .map(|d| (Utc::now() - d.with_timezone(&Utc)).num_seconds());
            match skew {
                Some(s) if s.abs() > 60 => {
                    r.line(
                        Level::Warn,
                        format!("your clock is {s}s off; fix it, logins can fail"),
                    );
                }
                Some(s) => r.line(Level::Ok, format!("clock is within {}s of Twitch", s.abs())),
                None => r.line(Level::Warn, "could not read Twitch's clock"),
            }
        }
        Err(e) => {
            r.line(Level::Fail, format!("cannot reach Twitch: {e}"));
            return Err("no network".into());
        }
    }

    // 2. login
    let Some(session) = store.load_session().map_err(|e| e.to_string())? else {
        r.line(
            Level::Fail,
            "not logged in: run `tdm login` (or log in from the dashboard) first",
        );
        return Err("not logged in".into());
    };
    match login::validate(&t, &session.access_token, &session.device_id).await {
        Ok(valid) => {
            r.line(
                Level::Ok,
                format!("logged in as {} (client {})", valid.login, valid.client_id),
            );
            match valid.expires_at {
                Some(at) => {
                    let hours = (at - Utc::now()).num_hours();
                    let renewal = if session.refresh_token.is_some() {
                        "renews itself"
                    } else {
                        "NO refresh token saved: you will have to log in again then"
                    };
                    r.line(
                        Level::Ok,
                        format!("token expires in about {hours}h ({renewal})"),
                    );
                }
                None => r.line(Level::Warn, "Twitch did not say when the token expires"),
            }
            if valid.client_id != t.config().client_id {
                r.line(
                    Level::Warn,
                    "saved login belongs to a different client; log in again if requests fail",
                );
            }
            t.set_session(Some(session));
        }
        Err(e) => {
            r.line(
                Level::Fail,
                format!("saved login is no longer valid ({e}); run `tdm login`"),
            );
            return Err("login invalid".into());
        }
    }

    // 3. inventory
    let inventory = match t.op("Inventory", json!({})).await {
        Ok(v) => {
            save(fixtures, "inventory", v.clone());
            match parse::inventory(&v) {
                Ok(inv) => {
                    r.line(
                        Level::Ok,
                        format!("inventory: {} campaign(s) in progress", inv.campaigns.len()),
                    );
                    Some(inv)
                }
                Err(e) => {
                    r.line(Level::Fail, format!("inventory shape changed: {e}"));
                    None
                }
            }
        }
        Err(e) => {
            r.line(Level::Fail, format!("inventory request failed: {e}"));
            None
        }
    };

    // 4. campaign list
    match t.op("Campaigns", json!({})).await {
        Ok(v) => {
            save(fixtures, "campaigns", v.clone());
            match parse::dashboard_ids(&v) {
                Ok(ids) if ids.is_empty() => r.line(
                    Level::Warn,
                    "campaign list is empty (Twitch hides it for some clients): the miner will use channel discovery",
                ),
                Ok(ids) => r.line(Level::Ok, format!("campaign list: {} campaign(s)", ids.len())),
                Err(e) => r.line(Level::Fail, format!("campaign list shape changed: {e}")),
            }
        }
        Err(e) => r.line(
            Level::Warn,
            format!("campaign list request failed ({e}); channel discovery will be used"),
        ),
    }

    // 5. discovery through live channels of the priority games
    let settings = store.load_settings();
    if settings.priority.is_empty() {
        r.line(
            Level::Warn,
            "no priority games set: add some in the dashboard to test discovery",
        );
    }
    for name in settings.priority.iter().take(3) {
        let slug = match t.op("SlugRedirect", json!({"name": name})).await {
            Ok(v) => parse::slug_redirect(&v).ok().flatten().and_then(|g| g.slug),
            Err(_) => None,
        };
        let Some(slug) = slug else {
            r.line(Level::Warn, format!("{name}: game not found on Twitch"));
            continue;
        };
        let vars = json!({"slug": slug, "limit": 5, "options": {
            "includeRestricted": ["SUB_ONLY_LIVE"], "systemFilters": ["DROPS_ENABLED"]}});
        let streams = match t.op("GameDirectory", vars).await {
            Ok(v) => {
                save(fixtures, &format!("directory_{slug}"), v.clone());
                parse::directory(&v, true).unwrap_or_default()
            }
            Err(e) => {
                r.line(
                    Level::Fail,
                    format!("{name}: directory request failed: {e}"),
                );
                continue;
            }
        };
        let Some(first) = streams.first() else {
            r.line(
                Level::Warn,
                format!("{name}: no live channel with drops enabled right now"),
            );
            continue;
        };
        match t
            .op(
                "AvailableDrops",
                json!({"channelID": first.channel_id.to_string()}),
            )
            .await
        {
            Ok(v) => {
                save(fixtures, &format!("available_{slug}"), v.clone());
                match parse::available_drops(&v) {
                    Ok(found) => r.line(
                        Level::Ok,
                        format!(
                            "{name}: {} live channel(s); {} found {} campaign(s)",
                            streams.len(),
                            first.login,
                            found.len()
                        ),
                    ),
                    Err(e) => r.line(Level::Fail, format!("{name}: discovery shape changed: {e}")),
                }
            }
            Err(e) => r.line(
                Level::Fail,
                format!("{name}: discovery request failed: {e}"),
            ),
        }
    }

    // 6. live mining test
    if live_secs > 0 {
        r.line(
            Level::Ok,
            format!("mining for {live_secs}s (this sends real watch requests)..."),
        );
        let timing = Timing::default();
        let (miner, handle) = Miner::new(t, store.clone(), timing, true);
        let task = tokio::spawn(miner.run());
        tokio::time::sleep(Duration::from_secs(live_secs)).await;
        let snap = handle.snapshot.borrow().clone();
        let _ = handle.commands.send(Command::Shutdown).await;
        let _ = tokio::time::timeout(Duration::from_secs(10), task).await;
        r.line(
            if snap.scan.campaigns > 0 {
                Level::Ok
            } else {
                Level::Warn
            },
            format!(
                "scan: {} live channel(s) in {} game(s); {} campaign(s) found",
                snap.scan.channels, snap.scan.games, snap.scan.campaigns
            ),
        );
        for c in snap.campaigns.iter().take(8) {
            println!(
                "       {} / {} ({} drop(s), {})",
                c.game.name,
                c.name,
                c.drops.len(),
                if c.linked { "linked?" } else { "not linked" }
            );
        }
        match &snap.watching {
            Some(w) => r.line(
                if snap.stalled { Level::Warn } else { Level::Ok },
                format!(
                    "watching {} for {}: {}/{} min{}",
                    w.channel,
                    w.campaign,
                    w.minutes,
                    w.required_minutes,
                    if snap.stalled { " (stalled)" } else { "" }
                ),
            ),
            None => r.line(
                Level::Warn,
                format!("not watching anything: {}", snap.reason),
            ),
        }
        for line in snap.log.iter().rev().take(8).rev() {
            println!("       {} {}", line.level, line.text);
        }
        if let Some(inv) = &inventory {
            println!(
                "       (inventory at start had {} campaign(s))",
                inv.campaigns.len()
            );
        }
        r.line(
            Level::Ok,
            "compare the minutes above with https://www.twitch.tv/drops/inventory",
        );
    }

    println!();
    if r.fails == 0 {
        println!("Result: no failures.");
        Ok(())
    } else {
        Err(format!("{} check(s) failed", r.fails))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_hides_secrets_everywhere() {
        let mut v = json!({"data": {"streamPlaybackAccessToken": {"value": "TOKVAL", "signature": "SIGVAL"},
            "drops": [{"dropInstanceID": "INSTVAL", "name": "keep"}], "accountLinkURL": "https://secret.example"}});
        redact(&mut v);
        let text = v.to_string();
        for secret in ["TOKVAL", "SIGVAL", "INSTVAL", "secret.example"] {
            assert!(!text.contains(secret), "{secret} leaked");
        }
        assert!(text.contains("keep"));
    }
}
