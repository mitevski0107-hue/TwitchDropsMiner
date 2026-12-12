# Notices

This project is a rewrite in Rust of [DevilXD/TwitchDropsMiner](https://github.com/DevilXD/TwitchDropsMiner),
MIT licensed, copyright (c) 2024 DevilXD. The full license text is in [LICENSE](LICENSE).

- GQL operation names, persisted-query hashes, client ids and the overall watch/claim flow come from upstream.
- Behaviour ideas credited in PLAN.md: stall detection (thozoz/twitch-drops-miner-go, MIT), channel based
  campaign discovery (upstream PR #1174).
- No source code was taken from forks under non-MIT licenses. ohne-b/twitch-drops-miner (PolyForm
  Noncommercial) was read for architecture ideas only.
