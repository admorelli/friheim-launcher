# Friheim launcher auto-update

Auto-update is not optional (Allan, 2026-12-25). After the one-time
bootstrap install, the launcher updates itself on every start; players
never reinstall by hand to pick up a launcher fix.

## Shape

- The Flatpak bundle is a **stable bootstrap**: wrapper script, bundled
  payload, config template, icon/desktop file. It rarely changes.
- The **payload** (`rpatchur`, `friheim-fetch-data`, `mkpatch`) lives in
  the app data dir under `launcher-payload/versions/<version>/`, with
  `current` / `previous` pointer files and `update-status.json` for the
  UI. No home filesystem permission is needed.
- On start the wrapper runs the active payload with `--self-update`,
  then execs the active payload GUI. A failed check never blocks
  launching: the previous payload stays active.

## Trust rules

- Release manifest (`launcher-release.json`) is **Ed25519-signed**
  (detached hex `.sig`), verified against the public key pinned in
  `rpatchur.yml` before anything is downloaded.
- Every artifact is pinned by **size + SHA-256** (minimum hash; legacy
  weak hashes are never accepted as proof, no MD5 anywhere).
- Manifest and artifact URLs must be **HTTPS** (TLS 1.3 hop, NIST
  aligned). Plain HTTP is accepted only on loopback for local tests.
- Downloads land in a staging directory beside the live payload, are
  hash-verified, health-checked (`--self-test --expected-version`),
  and only then switched in by atomically replacing `current`.
- Post-switch health failure restores `previous` automatically
  (rollback). Only current + previous payloads are kept.
- Updates are **deferred while the game client is running** (Play
  records the client PID; stale PID files are ignored).
- A manifest may require a newer bootstrap (`min_bootstrap_version`);
  that is the only case that asks for a one-time reinstall, and it
  fails closed with a clear message instead of half-updating.

## Release flow

1. Build the workspace release binaries.
2. Stage them as `launcher/<version>/{rpatchur,friheim-fetch-data,mkpatch}`
   on the patch server (Friheim files only; never official game data).
3. Generate the manifest with
   `packaging/release/make_launcher_release.py <version> <base-url> <dir> launcher-release.json`.
4. Sign the exact manifest bytes **outside** the container and git with
   the release key; publish `launcher-release.json` + `.sig`.
5. Players pick it up on next launcher start. Rollback is publishing
   the previous signed manifest again, or the automatic health-check
   rollback if a payload is broken.

## Periodic game-patch checks

Separate from launcher self-update: while the GUI is idle it asks Rust
for a lightweight patch check every 30 seconds. Rust verifies the
Ed25519-signed patch manifest, requires SHA-256 pins, and requires the
plist to name exactly the signed patches before fingerprinting the
verified metadata. Only a changed fingerprint starts the full patch
flow. Checks are skipped during play and full updates; offline checks
back off to 60s, 120s, 240s and then 5 minutes, keeping Play available
from the last verified state.

## Production gaps (honest)

- Production hosting/CDN and the real release signing key are not set
  up yet; the local proof uses the local patch server and test key.
- AppImage/Windows zip/macOS dmg payloads reuse the same signed
  manifest + staging/rollback design; only the Flatpak bootstrap is
  implemented and proven so far.
- The currently installed pre-bootstrap bundle cannot update itself:
  one final manual reinstall of the bootstrap bundle is required,
  after which every launcher update is automatic.
