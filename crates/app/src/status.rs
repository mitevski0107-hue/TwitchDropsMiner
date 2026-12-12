//! What the tray shows, as a pure function of the miner snapshot.

use tdm_runtime::miner::{Snapshot, Status};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconState {
    Mining,
    Idle,
    Paused,
    NeedsAttention,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayStatus {
    /// One line for the first menu entry.
    pub text: String,
    pub icon: IconState,
    pub paused: bool,
    pub logged_in: bool,
}

impl TrayStatus {
    /// Windows cuts tooltips at 127 characters.
    pub fn tooltip(&self) -> String {
        let full = format!("Twitch Drops Miner - {}", self.text);
        cut(&full, 120)
    }
}

pub fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn first_sentence(text: &str) -> &str {
    text.split_once(". ").map_or(text, |(a, _)| a)
}

pub fn summarize(snap: &Snapshot) -> TrayStatus {
    let logged_in = snap.user.is_some();
    let (text, icon) = match &snap.status {
        Status::NeedLogin => match &snap.login {
            Some(prompt) => (
                format!("Enter code {} at twitch.tv/activate", prompt.user_code),
                IconState::NeedsAttention,
            ),
            None => (
                "Not logged in: click to log in".to_owned(),
                IconState::NeedsAttention,
            ),
        },
        _ if snap.paused => ("Paused".to_owned(), IconState::Paused),
        Status::Mining => match &snap.watching {
            Some(w) => (
                format!(
                    "{}{}: {} {}/{} min",
                    if snap.stalled { "No progress? " } else { "" },
                    w.game,
                    w.drop_name,
                    w.minutes,
                    w.required_minutes
                ),
                if snap.stalled {
                    IconState::NeedsAttention
                } else {
                    IconState::Mining
                },
            ),
            None => ("Mining".to_owned(), IconState::Mining),
        },
        Status::Error(message) => (format!("Problem: {message}"), IconState::Error),
        Status::Idle | Status::Starting => (cut(first_sentence(&snap.reason), 90), IconState::Idle),
    };
    TrayStatus {
        text: cut(&text, 100),
        icon,
        paused: snap.paused,
        logged_in,
    }
}

#[cfg(test)]
mod tests {
    use tdm_runtime::miner::{LoginPrompt, Watching};

    use super::*;

    fn watching() -> Watching {
        Watching {
            channel: "streamer".into(),
            campaign: "Spring".into(),
            game: "Game One".into(),
            drop_id: "d".into(),
            drop_name: "Hat".into(),
            minutes: 31,
            required_minutes: 60,
        }
    }

    #[test]
    fn mining_shows_game_drop_and_progress() {
        let snap = Snapshot {
            status: Status::Mining,
            user: Some("me".into()),
            watching: Some(watching()),
            ..Snapshot::default()
        };
        let s = summarize(&snap);
        assert_eq!(s.text, "Game One: Hat 31/60 min");
        assert_eq!(s.icon, IconState::Mining);
        assert!(s.logged_in);
    }

    #[test]
    fn stalled_asks_for_attention() {
        let snap = Snapshot {
            status: Status::Mining,
            watching: Some(watching()),
            stalled: true,
            ..Snapshot::default()
        };
        let s = summarize(&snap);
        assert!(s.text.starts_with("No progress?"));
        assert_eq!(s.icon, IconState::NeedsAttention);
    }

    #[test]
    fn login_code_is_visible_in_the_tray() {
        let snap = Snapshot {
            status: Status::NeedLogin,
            login: Some(LoginPrompt {
                user_code: "ABCD1234".into(),
                url: "https://www.twitch.tv/activate".into(),
            }),
            ..Snapshot::default()
        };
        assert!(summarize(&snap).text.contains("ABCD1234"));
        let none = summarize(&Snapshot {
            status: Status::NeedLogin,
            ..Snapshot::default()
        });
        assert!(none.text.starts_with("Not logged in") && !none.logged_in);
    }

    #[test]
    fn paused_wins_over_everything_but_login() {
        let snap = Snapshot {
            status: Status::Idle,
            paused: true,
            user: Some("me".into()),
            ..Snapshot::default()
        };
        let s = summarize(&snap);
        assert_eq!(
            (s.text.as_str(), s.icon, s.paused),
            ("Paused", IconState::Paused, true)
        );
    }

    #[test]
    fn idle_uses_the_first_sentence_of_the_reason() {
        let snap = Snapshot {
            status: Status::Idle,
            reason: "Campaigns exist, but none can be mined: x. More detail follows here.".into(),
            ..Snapshot::default()
        };
        assert_eq!(
            summarize(&snap).text,
            "Campaigns exist, but none can be mined: x"
        );
    }

    #[test]
    fn errors_and_long_text_are_shortened() {
        let snap = Snapshot {
            status: Status::Error("x".repeat(300)),
            ..Snapshot::default()
        };
        let s = summarize(&snap);
        assert_eq!(s.icon, IconState::Error);
        assert!(s.text.chars().count() <= 100);
        assert!(s.tooltip().chars().count() <= 120);
    }
}
