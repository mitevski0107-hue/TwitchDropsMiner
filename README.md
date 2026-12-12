# Twitch Drops Miner (Rust)

Earns timed Twitch drops without playing video. A Rust rewrite of
[DevilXD/TwitchDropsMiner](https://github.com/DevilXD/TwitchDropsMiner) (MIT), with a local web
dashboard instead of a Tk window. The original Python app is kept in [`python-legacy/`](python-legacy).

> **Status: built and unit-tested, not yet proven against a live account.** All 133 tests run against
> recorded-shape fixtures and a mock Twitch. Run `tdm doctor` on your own account first (below).
> Twitch changes its API often and its Terms of Service restrict automation: use it at your own risk,
> and expect it to break now and then.

## Quick start (Windows)

1. Download `tdm.exe` (one file, no installer) and double-click it. Nothing appears on screen: it
   lives in the **system tray** (click the `^` next to the clock if you don't see the purple icon).
2. First start only: your browser opens Twitch's activation page by itself. Type the code shown there
   (it is also on the dashboard and in the icon's tooltip). No password goes through this app.
3. That's it. It looks at the live channels that have drops, finds the campaigns by itself, and starts
   mining. Twitch only tells the app whether your account is linked to a game after progress begins, so it
   tries a game for a minute, reads your inventory, and moves on if you are not linked (it remembers).
   To choose games, left-click the tray icon (opens the dashboard) and use *Mine this first* on the
   Campaigns tab.

**Where files go:** next to `tdm.exe`: `session.json` (your login: keep it private), `settings.json`,
`links.json`, `claims.jsonl`, `tdm.log`. Put the exe in its own folder (not the loose Downloads folder).
Moving that folder moves everything. If the exe's folder is read-only the app uses
`%APPDATA%\twitch-drops-miner` instead; data from an older install there is moved next to the exe on
first start.

Link your Twitch account to games at <https://www.twitch.tv/drops/campaigns>; unlinked games earn nothing.

**Tray menu:** status line, Open dashboard, Pause/Resume mining, Reload campaigns, *Start with Windows*,
Open data folder, Quit. Left-click the icon to open the dashboard. Launching `tdm.exe` a second time
just opens the dashboard of the running one. Everything is logged to `tdm.log`.

**Updates:** the app checks GitHub for a newer release twice a day. When one exists the dashboard shows a banner
and the tray menu offers *Update to vX.Y.Z*: it downloads the file for your system, checks its SHA-256 against the
release's `SHA256SUMS.txt`, swaps the exe and restarts. Turn on *Install new versions automatically* in Settings
to skip the click. `tdm update` does the same from a terminal; `TDM_NO_UPDATE_CHECK=1` turns checking off.

Windows may show a SmartScreen warning because the exe is not code-signed (signing needs a paid certificate):
choose *More info* then *Run anyway*.

From source (any OS): `cargo build --release -p tdm`, then `tdm` (tray on Windows/macOS) or
`tdm run --open` (terminal plus dashboard on <http://127.0.0.1:47080>).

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
| `tdm` | Silent tray app (Windows, macOS) |
| `tdm run [--listen ADDR] [--headless] [--open]` | Mine and serve the dashboard in a terminal |
| `tdm autostart on/off/status` | Start with Windows |
| `tdm update [--check-only]` | Install the newest GitHub release |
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
crates/app        the `tdm` binary: tray, CLI, doctor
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
