# Status (2026-12-11)

Branch `rust-rewrite`. Phases 1 and 2 are built and unit/integration tested (133 tests, clippy clean with
`-D warnings`). **Phase 0, the live check on a real account, has not been done**: only the login
code request was tried against Twitch. Run `tdm doctor --live 120` and compare with the Twitch inventory page.

## What exists

| Plan item | State |
|---|---|
| Typed protocol crate, fixtures, tests | done (fixtures are hand-built from known response shapes, not recorded; `tdm doctor --save-fixtures` records real ones) |
| Pure engine: priority modes, ACL/drops-enabled checks, preconditions, "cannot finish in time", claims, stall detection, "why isn't it mining" | done, with property tests |
| Login by device code, token refresh | done; Smart TV client is the default (Twitch answers "invalid client" for Android/Web on 2026-12-11) |
| Discovery by live channels (no third-party catalog) | done, end-to-end tested against a mock |
| Watch by playlist HEAD, PubSub, claims, claim history | done |
| Web dashboard, loopback-only by default, password required otherwise | done |
| Signed hotfix config (ed25519, rollback) | done, **off until you pin a public key** (MAINTAINING.md) |
| `doctor`, redacted fixture capture | done |
| CI (fmt, clippy, test, audit on 3 OSes), Dockerfile | written, **never run** |

## Deviations from this plan

- Dashboard is one vanilla JS page, not Svelte (no build step, nothing to maintain).
- Claim history is a JSONL file, not SQLite (SQLite needs a C compiler in the build).
- The login token is stored in `session.json` (owner-only permissions on Unix, plain file on Windows), not the OS keyring.
- Discord and Telegram notifications (claim, stall, login expired): **built** (webhook address restricted to discord.com; secrets never shown in the dashboard).
- Discovery without a campaign list (live-channel scan), link status read from the inventory, portable data next to the exe: **built** after first live use showed an empty dashboard.
- Full live scan (every page of drops-enabled channels, every channel asked, in the background), self-update from GitHub releases with checksum, app icon/favicon: **built**.
- Tray app (single silent exe on Windows/macOS): **built**. Pause/resume, start with Windows, auto-login on first launch, single instance, log file. Windows tray verified running; macOS tray compiled in CI only.
- Desktop toast notifications, i18n, multiple accounts, channel points: **not built**.
- The third-party SunkwiBOT catalog fallback: **not built** (first-party discovery only).
- Phase 3 soak test (7 days) and the schema-drift canary beyond `doctor`: **not done**.
- Targets measured so far: release binary 7.6 MB, idle memory 8.4 MB working set (not logged in). No Python baseline was measured.

---

# Rust Twitch Drops Miner: full plan

Date: 2026-12-11. Base project: [DevilXD/TwitchDropsMiner](https://github.com/DevilXD/TwitchDropsMiner) (MIT).
Goal: a Rust rewrite that is more reliable, smaller, easier to diagnose and easier to run than any current fork.

"100x better" is not one number. This plan defines it as measurable targets (section 7). Targets are goals. Nothing here has been measured yet; Phase 0 measures the Python baseline.

---

## 1. What I reviewed, and what I did not

| Project | Reviewed how | Notes |
|---|---|---|
| DevilXD/TwitchDropsMiner (upstream, Python, 3.5k stars) | Read code, issues, PRs, history | Source of truth for protocol behavior. MIT. |
| ohne-b/twitch-drops-miner (Rust + React) | Read layout, Cargo, login, catalog, playback code | 31k lines of Rust, 329 tests. **PolyForm Noncommercial**, see section 3. |
| rangermix/TwitchDropsMiner (Python web GUI, Docker) | Read README, docs, auth module layout | MIT. 128 test files. Heavy browser-based login machinery. |
| SimpliAj/TwitchDropsMiner (rangermix fork) | Read README and feature list | MIT. Most features of any fork. |
| thozoz/twitch-drops-miner-go | Read README and layout | MIT. Headless daemon, stall detection, IPC. README says fresh login is currently broken. |
| t0mil0v-rev/twitchkit (Go library) | Read README and layout | MIT. Drops pipeline as a library. |
| vocino/TwitchDropsMiner-CLI (TypeScript) | Read README | MIT. "Bring your own Twitch app" login. |
| Valentin-Metz, Kaysharp42, Deen0X forks | Read README | Docker/headless and web dashboard variants. |
| 0xONI-R/TwitchDropsMiner | Read commit list vs upstream | 59 commits ahead: login, discovery and "scan Twitch for games with drops". Code not read. |
| johnwatso/SwiftMiner (Swift), TwitchDropsMiner-Android, Windows200000 fork (402 stars, last push January) | **Not reviewed** | SwiftMiner finished cloning after I stopped reading; the others were skipped as stale or out of scope. Look before relying on them. |
| ~30 other forks | Description only | Almost all are untouched copies. |

I read code only where it decides the architecture. I have not run any of them and have not tested anything against a live Twitch account.

---

## 2. State of the world (December 2026)

Twitch changed its login and campaign APIs repeatedly this year. Every project is a different workaround.

- **Login.** Device-code login with the `ANDROID_APP` client ID stopped working around 2026-09-18 (upstream #1165). Upstream now uses a real browser (zendriver) and the implicit grant flow, since 2026-10-26.
- **Discovery.** With the `SMARTBOX` client, the campaign dashboard queries return `null` with no error. With `WEB`, they fail an integrity check (upstream #1174). `Inventory`, `DropsHighlightService_AvailableDrops` and `DirectoryPage_Game` still work.
- **Mining.** Upstream switched on 2026-10-09 from spade beacons to HLS playlist plus segment `HEAD` requests. The Go fork does the same.
- **Progress.** PubSub topic `user-drop-events.<user_id>` gives real-time progress. GQL polling reconciles it.

How each project copes:

| Project | Login | Campaign discovery |
|---|---|---|
| Upstream | Browser login (zendriver) | Inventory + dashboard queries; the 2026-10 changes are in master |
| ohne-b (Rust) | Device code with the SMARTBOX client | Third-party SunkwiBOT catalog; no integrity code |
| rangermix / SimpliAj | Embedded Chromium or desktop helper, with session renewal | Captured integrity tokens |
| 0xONI-R | Unknown (not read) | "Scan Twitch for games with drops" |
| Go / TS forks | Device code, bring-your-own app | Mostly inventory only |

**The critical path is login plus campaign discovery, not the UI.** If those two work, everything else is ordinary engineering.

---

## 3. Rules for this project

**License and copying**
- Our license: MIT, with the upstream notice preserved in `NOTICE.md`.
- ohne-b's repository is PolyForm Noncommercial. Its Rust code first appears on 2026-09-26, the same day the license text was being changed, so I can find no MIT-era Rust code. Treat it as **read for ideas, never copy**. Write our own code from the protocol behavior, not from their source. If you later want to sell or relicense, copied code would block that.
- Safe sources to port from: upstream (MIT), rangermix and SimpliAj (MIT), the Go projects (MIT).
- Reuse as-is: upstream's 20 `lang/*.json` translation files (MIT, credit kept).

**Lines we do not cross** (consistent with what I told you earlier)
- No automated harvesting or forging of Twitch integrity tokens, and no headless-browser session farming. rangermix does this. It is detection evasion against Twitch's anti-abuse system, and it is also the most fragile part of their code.
- Login is done by the user, on their own machine, in a real browser or by device code.
- Multi-account means accounts you own. No proxy pools or account farms.
- Auto-betting on predictions and similar extras stay out of the core roadmap.
- Twitch's Terms of Service restrict automation. Accounts can be limited and Twitch can break us any day. The README will say so plainly.

---

## 4. Architecture

A Cargo workspace:

```
crates/
  protocol/   typed Twitch models: GQL operations, PubSub, HLS, OAuth. No policy.
  engine/     miner state machine, channel/campaign selection, claim logic. No I/O.
  runtime/    tokio tasks, reqwest, websocket, storage, event bus.
  server/     axum HTTP + WebSocket API, embedded web UI, auth.
  app/        binary: headless daemon, tray, CLI subcommands (login, status, doctor).
ui/           Svelte + TypeScript dashboard, built by Vite, embedded with rust-embed.
```

Key choices:
- **Pure engine.** `engine` takes events in and returns actions out, with no network. Selection and priority logic is then testable with plain unit tests and `proptest`.
- **Typed protocol.** `serde` models with `deny_unknown_fields` off but required fields strict. A Twitch shape change fails with "operation X, field Y missing", not a stack trace.
- **Pluggable `CampaignSource` trait.** Sources are combined and ranked:
  1. `Inventory` (first-party, always on)
  2. `AvailableDrops` on live channels of your priority games (first-party, the approach from upstream PR #1174)
  3. SunkwiBOT catalog (third-party, **off by default**, labeled as a trust and availability risk)
- **Pluggable `Login` trait.** Device code and browser-assisted login behind one interface, so a Twitch change costs one module.
- **Watch method.** HLS master playlist, media playlist, `HEAD` the newest segments, every ~20 s. Renew playback tokens on expiry.
- **PubSub.** Sharded sockets, tracking up to 199 channels like upstream. Reconcile with GQL on a timer.
- **Storage.** Settings in JSON written atomically. Claim history and analytics in SQLite (`rusqlite`). Tokens in the OS keyring (`keyring` crate), with a `0600` file fallback.
- **API.** One typed event stream to the UI over WebSocket. TypeScript types are generated from Rust (`ts-rs`), so the two cannot drift.
- **Safety defaults.** Dashboard binds `127.0.0.1`. A password is required before binding any other address. No secrets in logs; logging goes through a redaction layer. `#![forbid(unsafe_code)]`, clippy with `-D warnings`, `cargo deny` and `cargo audit` in CI.
- **Updatable protocol config.** GQL hashes, client IDs, the user-agent and app version live in a small JSON file. The app checks your repo's releases for a new one, verifies an **ed25519 signature** against a public key compiled into the binary, and keeps the previous version for rollback. It is data only, never code, and users can turn it off. This turns most "Twitch changed a hash" breakages from a release into a one-file update.

Tools and crates: `tokio`, `reqwest` (rustls), `tokio-tungstenite`, `serde`, `axum`, `rusqlite`, `tracing`, `clap`, `tray-icon`, `notify-rust`, `wiremock`, `proptest`, `insta` (snapshot tests).

---

## 5. Phases and exit criteria

Each phase ends only when its exit criteria pass. Rough effort is for focused work and is an estimate.

### Phase 0: Protocol spike (gate), 3 to 5 days
A small Rust CLI, no UI, that proves on **your own Twitch account**:
1. Login works (device code with SMARTBOX first; browser-assisted login if that fails).
2. `Inventory` returns your in-progress campaigns.
3. Discovery finds a campaign you have not started, via `AvailableDrops` on live channels.
4. Playlist `HEAD` watching advances a drop by at least one minute, seen through PubSub and GQL.
5. A completed drop is claimed.
Also: record and **redact** the real responses as test fixtures, and measure the Python baseline (RAM, startup, install size).

**Exit:** all five steps worked live, and fixtures are saved. **I cannot run this phase for you.** It needs your real login and a live stream, so you run the CLI and send me the redacted output. If login or discovery cannot be made to work first-party, we stop here and decide the fallback (section 8) before writing anything else.

### Phase 1: Core engine, 2 to 3 weeks
Typed protocol crate, engine state machine, selection and priority logic, claim logic, stall detection (borrowed idea from the Go fork: if Twitch-reported minutes do not pass their high-water mark for 5 minutes, report `stalled`).
- Port upstream behaviors: priority list, exclude list, priority modes, channel ACL checks, stream tag validation, "ending soonest", unlinked campaigns.
- Turn known upstream bugs into regression tests: #1236, #1214, #1183 (drops-enabled detection), #1207 (repeated past drops), #1202 (skip campaigns that cannot finish).

**Exit:** engine passes unit and property tests; recorded fixtures replay through `wiremock` and the engine produces the expected channel and claim decisions; a full mining session runs headless with the CLI.

### Phase 2: Daemon, web UI, tray, 2 to 3 weeks
- Axum server, embedded Svelte dashboard: current drop and progress, queue, inventory (virtualized, so many campaigns never crash it, unlike upstream #1237), settings, claim history, logs.
- **"Why isn't it mining?" panel.** One plain-language reason per state (no linked account, campaign not started, channel offline, stalled, login expired), with the fix.
- Tray icon, autostart, notifications.
- First-run flow: log in, pick games, start.

**Exit:** a new user can go from download to mining without reading docs; the UI works on desktop and phone width; no secret appears in logs (checked by a test).

### Phase 3: Reliability, 1 to 2 weeks
Self-healing (reconnect, token refresh, replay of missed claims), signed protocol-config updates, a **schema-drift canary** that compares live response shapes against the fixtures on your machine and reports "Twitch changed X" in the UI, Discord and Telegram notifications (webhook only), `doctor` command that checks login, network, clock and config.

**Exit:** a 7-day soak run with no manual restart; network cut and token expiry both recover on their own; a deliberately broken hash is fixed by a config update without reinstalling.

### Phase 4: Packaging and release, about 1 week
Single binaries for Windows, Linux (x86_64 and arm64) and macOS, Docker image (multi-arch), CI build and release, checksums, in-app update check.
**Exit:** fresh install on each OS works. Signing needs your certificates: Windows code signing and Apple notarization both require paid accounts, so unsigned builds will show OS warnings until you buy them.

### Phase 5: Extras, ongoing, ordered by value
1. Full i18n using the upstream language files.
2. Your own multiple accounts, with an account switcher (SimpliAj has this).
3. Channel points auto-claim, "daily watch" and reward-campaign tracking (SimpliAj features).
4. Backup and restore of settings and accounts.
5. Optional Tauri desktop shell if the browser dashboard feels lacking.

### Phase 6: Staying alive
A weekly check of upstream commits for hash, user-agent and flow changes. A maintenance runbook: what broke, where to look, how to ship a config update.

---

## 6. Features compared

| Feature | Upstream | rangermix / SimpliAj | ohne-b | Go fork | **This plan** |
|---|---|---|---|---|---|
| Streamless mining | yes | yes | yes | yes | yes |
| Priority / exclude lists | yes | yes | yes | yes | yes |
| Working login today | browser | embedded browser | device code | broken | spike decides |
| Discovers unstarted campaigns | partial | yes (integrity tokens) | catalog (3rd party) | no | first-party + optional catalog |
| Web dashboard | no | yes | yes | no | yes |
| Headless / Docker | no | yes | yes | yes | yes |
| Multi-account | no | yes | yes | no | phase 5 |
| Tests | none | 128 files | 329 tests | yes | required in every phase |
| "Why isn't it mining?" | no | partial | partial | `status` | yes |
| Stall detection | no | no | unknown | yes | yes |
| Hotfix without release | no | no | no | no | signed config |
| Single static binary | no | no | desktop app | yes | yes |
| Notifications | tray | Discord | Telegram | no | Discord, Telegram |

---

## 7. Targets for "100x better"

| Dimension | Today | Target |
|---|---|---|
| Unattended uptime | restarts and re-logins are common in the issue list | 30 days without manual action |
| Recovery from a Twitch change | wait for a new release | named cause in the UI; config hotfix under 1 hour after the fix is known |
| Time to diagnose a stuck miner | read logs, open an issue | one screen, one reason |
| Headless idle memory | measure in Phase 0 | under 50 MB |
| Download size | measure in Phase 0 | under 20 MB desktop, under 15 MB headless |
| Start time | measure in Phase 0 | under 1 second |
| Automated tests | none | engine logic fully covered; every fixed bug has a test |
| Crash on large inventory | #1237 | impossible by design |

---

## 8. Risks and fallbacks

- **Login stops working again.** Likely, based on this year. The `Login` trait and the signed config limit the damage, and the drift canary tells you at once.
- **First-party discovery is not enough.** Then the SunkwiBOT catalog is the fallback, opt-in. Its owner is anonymous, so users must be told.
- **Twitch blocks the approach entirely.** Possible. A rewrite does not protect against that.
- **Browser-assisted login in Rust is untested.** No Rust crate matches zendriver. The fallback is opening the system browser and having the user paste the result. Phase 0 settles this.
- **Scope.** SimpliAj has 20 or more features. We copy none until the core is solid.

---

## 9. Fork mechanics

1. Fork `DevilXD/TwitchDropsMiner` to your account. Keep `upstream` as a remote so protocol fixes stay visible.
2. On the fork: create a `rust` branch, move the Python code to `python-legacy/`, put the workspace at the root, set it as the default branch. Alternative: a separate new repo that credits upstream. A fork is simpler for history and credit; a new repo is cleaner for a project that will diverge fully. Your choice.
3. Commits stay small. Each phase is a PR into your own default branch.

---

## 10. Decisions I need from you

1. Fork in place (recommended) or new repo, and its name.
2. Run Phase 0 on your own Twitch account (it needs a few minutes of live testing from you).
3. UI stack: Svelte (recommended, small bundle) or React.
4. Is the optional third-party catalog fallback acceptable, off by default?
5. Do you plan to share or sell this? That decides whether I copy nothing from ohne-b, as this plan assumes, or whether that rule can relax.
