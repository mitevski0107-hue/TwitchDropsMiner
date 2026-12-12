# Twitch Drops Miner (Rust)

Earns timed Twitch drops without playing video. A Rust rewrite of
[DevilXD/TwitchDropsMiner](https://github.com/DevilXD/TwitchDropsMiner) (MIT), with a local web
dashboard instead of a Tk window. The original Python app is kept in [`python-legacy/`](python-legacy).

> **Status: built and unit-tested, not yet proven against a live account.** All 102 tests run against
> recorded-shape fixtures and a mock Twitch. Run `tdm doctor` on your own account first (below).
> Twitch changes its API often and its Terms of Service restrict automation: use it at your own risk,
> and expect it to break now and then.

## Quick start

```powershell
cargo build --release -p tdm
./target/release/tdm run          # dashboard on http://127.0.0.1:8080
```

1. Open the dashboard, press **Log in with Twitch**, type the shown code at twitch.tv/activate.
   (No password goes through this app.) Terminal alternative: `tdm login`.
2. Add games to the **priority list**, press **Save**.
3. Link your Twitch account to those games on <https://www.twitch.tv/drops/campaigns>.

**Check it works before trusting it:**

```powershell
tdm doctor --live 120 --save-fixtures ./fixtures
```

It tests network, clock, login, inventory, campaign list, channel discovery, and (with `--live`) really
mines for 120 seconds and reports the minutes. Compare them with <https://www.twitch.tv/drops/inventory>.
`--save-fixtures` writes redacted Twitch responses you can turn into regression tests.

## What it does differently

- **"Why isn't it mining?"** One plain sentence on the dashboard: not linked, no live channel, excluded, stalled...
- **Stall detection**: no new minute for 5 minutes shows a warning, even if requests succeed.
- **Typed protocol**: a Twitch shape change fails as `Inventory: missing field game`, not a stack trace.
- **Channel discovery**: finds campaigns the dashboard query no longer lists, through live channels
  (the approach from upstream PR #1174). No third-party catalog is used.
- **Signed hotfixes**: GQL hashes and client identities can be updated from your repo without a release;
  data only, ed25519-verified, rollback kept. Off until you pin a key ([MAINTAINING.md](MAINTAINING.md)).
- **Notifications**: Discord webhook or Telegram bot message when a drop is claimed, mining stalls, or the login expires.
- **Safe by default**: dashboard binds `127.0.0.1`; any other address requires `TDM_PASSWORD`; Host-header
  and custom-header checks block DNS rebinding and cross-site posts; the login token is never logged.

## Commands

| Command | Does |
|---|---|
| `tdm run [--listen ADDR] [--headless] [--open]` | Mine and serve the dashboard (default) |
| `tdm login` | Log in from the terminal |
| `tdm doctor [--live SECS] [--save-fixtures DIR]` | Live checks against your account |
| `tdm config dump / keygen / sign / check` | Maintainer tools for signed hotfixes |
| `tdm healthcheck` | Exit 0 if the dashboard answers (Docker) |

`--client smartbox|android|web` picks the Twitch client identity. **Smart TV is the default**: on 2026-12-11
Twitch still issued device codes to it and answered "invalid client" for the Android and Web identities.

Docker: `TDM_PASSWORD=... docker compose up -d` (untested here, see below).

## Layout

```
crates/protocol   typed Twitch models: GQL operations, parsers, PubSub frames, HLS (no I/O)
crates/engine     mining policy: eligibility, ranking, channel choice, claims, stall detection (no I/O)
crates/runtime    HTTP/GQL with retries, device-code login, watching, PubSub, miner loop, storage, signed config
crates/server     axum API + WebSocket + embedded dashboard
crates/app        the `tdm` binary
python-legacy/    the upstream Python app, untouched
```

## Development

```powershell
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On Windows with the GNU toolchain, put a full MinGW (for example WinLibs) on `PATH`, in a path
without spaces, its linker breaks on them.

## Credits and license

MIT. Based on DevilXD/TwitchDropsMiner and its contributors; see [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).
Design ideas (not code) from other forks are credited in [PLAN.md](PLAN.md).
