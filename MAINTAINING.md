# Maintaining

Twitch breaks this kind of tool regularly. Most breakages are a changed GQL hash, user agent or client id.
Those live in data (`protocol/protocol.json`), not code, and can be fixed without a release.

## Find out what broke

1. `tdm doctor` names the failing step ("inventory shape changed: ...", "login rejected: invalid client").
2. Compare with upstream: <https://github.com/DevilXD/TwitchDropsMiner/commits/master>; look for commits
   named "GQL hashes update", "User agent update", "Update Campaigns GQL hash".
3. Edit `protocol/protocol.json`, raise `revision`, and publish it (below).

## One-time: set up signing

```powershell
tdm config keygen            # prints a secret and a public key
```
- Save the **secret** in a file outside the repo (never commit it).
- Paste the **public** key into `PINNED_PUBLIC_KEY` in `crates/runtime/src/config_update.rs`, release once.
  Until then updates stay off.

## Publish a hotfix

```powershell
tdm config dump > protocol/protocol.json     # or edit the existing file; bump "revision"
tdm config sign protocol/protocol.json --key-file C:\path\to\secret.txt
git add protocol; git commit; git push
```
Running miners check every 6 hours (`tdm config check` to force). A config is accepted only if the signature
verifies against the pinned key and `revision` is higher. `TDM_NO_CONFIG_UPDATES=1` turns it off;
`TDM_CONFIG_URL` points elsewhere. The previous config is kept as `protocol.prev.json` in the data folder.

## Weekly

Skim upstream commits for protocol changes and port them into `protocol/protocol.json` or `crates/protocol`.

## Releases and self-update

Pushing a tag `vX.Y.Z` runs `.github/workflows/release.yml`: it tests on Windows, macOS and Linux and publishes
`tdm-windows-x64.exe`, `tdm-macos-arm64`, `tdm-linux-x64` and `SHA256SUMS.txt`. Installed apps find that release
through the GitHub API, download the file for their system and refuse to install it unless its SHA-256 matches
`SHA256SUMS.txt`. Bump `version` in the root `Cargo.toml` before tagging, or running apps will not see the release as newer.
The trust is HTTPS plus whoever can publish releases to the repository; a signing key for exes is not set up.
