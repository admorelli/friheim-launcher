# Friheim Launcher — agent guide

Friheim's patcher/launcher: a fork of rpatchur (Rust workspace: `rpatchur`,
`gruf`, `mkpatch`). It downloads, verifies and applies client patches and
launches the Friheim client. Friheim is a free, no-pay-to-win Ragnarok
Online Renewal server family (Pure 1–5x, Swift 6–20x, Storm 50–100x; first
server: Midgard Pure).

## Boundaries

Belongs here: the patcher application (`rpatchur/`: web-based UI, YAML
config, HTTP/HTTPS download, GRF/THOR patching, SSO login launch), the
archive library (`gruf/`: GRF/THOR parsing and building), and the patch
authoring tool (`mkpatch/`: THOR patch generation). Friheim's fetch-data
tooling (downloading pinned official client data for the player) also lives
with the launcher flow, as a separate support tool.

Does not belong here:

- Game client code/UI plugins → `friheim-client`, `friheim-ui-sdk`,
  `friheim-market-ui`. The launcher installs/updates them; it does not host
  game UI or rules.
- Server code or authoritative decisions → `friheim-server`. The launcher
  never decides items/zeny/account state; SSO here only hands credentials to
  the client login flow, it does not become an auth authority.
- Translation/assets content → `friheim-translation`, `friheim-assets`
  (the launcher delivers pinned versions of them).
- Version locking/design/Compose → umbrella repo `admorelli/friheim`;
  `versions.lock.json` there pins this repo's commit. Player downloads are
  Flatpak/AppImage (Linux), zip (Windows), dmg (macOS) — never tar.gz, and
  packaging definitions live with the client repo.

## Layered architecture (mapped to this workspace)

Presentation → BLL → DML, dependencies only downward, no skipping, no cycles:

- **Presentation** — `rpatchur/src/ui.rs` and the web UI, CLI parsing in
  `main.rs`: screens, progress, input only. No patch/download decisions.
- **BLL** — patch planning and policy (`rpatchur/src/patcher/`): which
  patches apply, in what order, mirror selection, resume/retry rules,
  verification policy. Pure decisions over manifests/state; testable without
  network or UI.
- **DML** — downloads (reqwest), filesystem, archive formats: `gruf` is the
  DML library (GRF/THOR bytes ↔ entries); it has no UI and no policy.
  `rpatchur`'s IO code adapts network/files to the BLL, never the reverse.

`mkpatch` and fetch-data are support tools: separate binaries, reusable,
depending on `gruf`/shared code downward only, never coupled to the
presentation layer. `gruf` must not depend on `rpatchur` or `mkpatch`.

## Decided rules

- **Pinned downloads only**: every downloadable (client build, plugin,
  patch, official data archive) is referenced by manifest + hash (size and
  SHA-256 minimum — legacy weak hashes are never accepted as proof,
  even when a publisher offers only those; pin our own SHA-256) and
  verified before use. No floating "latest"
  URLs; a changed hash is a deliberate, reviewed lock/manifest update.
- **Cryptography (NIST-aligned, Allan 2026-12-25)**: TLS 1.3 for every
  network hop, internal hops included — "internal network" is never a
  reason for plaintext. Approved algorithms only: SHA-256+ hashes,
  Argon2id passwords, Ed25519 manifest signatures, AES-GCM/ChaCha20-
  Poly1305 where symmetric encryption is needed. Keys are generated,
  stored, rotated and revoked deliberately; no shared long-lived
  secrets across nodes.
- Official game data is player-supplied and **never committed** to any
  Friheim repo; the launcher fetches the locked official source onto the
  player's machine and verifies it there.
- Patch application must be resumable and fail safe: never leave a
  half-patched client as the only copy; verify before replacing.
- No secrets in git or in shipped config; mirrors/URLs in config are public
  endpoints, credentials are the player's and stay on their machine.
- Known upstream limits stay documented (GRF build only 0x200, no RGZ/GPF,
  launcher payload self-updates from a signed manifest) unless deliberately lifted with tests.

## YAGNI over upstream rpatchur

- Keep the fork diff minimal, justified and easy to rebase: prefer YAML
  config, examples and Friheim-owned modules over editing upstream core.
  Dependency bumps are fine when they compile and tests pass; feature
  rewrites of upstream UI/patcher internals are not, without a concrete need.
- No speculative abstractions. Reuse across the workspace instead of
  copying: shared code goes in `gruf` or a workspace crate, and Cargo
  workspace inheritance (`workspace.dependencies`, lints, edition in the
  root `Cargo.toml`) is preferred over per-crate drift. A new shared crate
  only at the second real use.
- Small readable code; no `unwrap()` in production paths unless justified
  (network/filesystem input is hostile until verified). Tests concentrated
  on BLL/DML: `gruf` format fixtures (GRF 1.02/1.03/2.0, THOR), patch
  planning, download verification/resume. `cargo fmt` and
  `cargo clippy -- -D warnings` clean. Small focused commits.

## Verification

Builds run in the Ubuntu 22.04 container (web-view/GTK deps), image
`localhost/friheim-launcher-build:dev`:

```bash
podman run --rm -v "$PWD:/src:Z" -w /src localhost/friheim-launcher-build:dev \
  cargo test --workspace
podman run --rm -v "$PWD:/src:Z" -w /src localhost/friheim-launcher-build:dev \
  cargo build --release
cargo fmt --check   # host or container, but always before committing
```

A download/patch change is not verified by unit tests alone: run the
launcher against a local test manifest/mirror and confirm hash verification,
resume and a clean client launch. Keep `TODO.md`/project `PROGRESS.md`
current; on long tasks report status roughly every 5 minutes. Do not push
unless explicitly asked.

## Future work: shared AI harness (APM) — not yet

Planned, not implemented: a shared AI-agent harness for all Friheim repos
via APM (Microsoft Agent Package Manager), proposed repo
`admorelli/friheim-harness` (`.apm/{skills,instructions,agents,prompts,hooks}/`,
`apm.yml` + `apm.lock.yaml` per repo, `apm install --frozen`). Until then
this `AGENTS.md` is the source of truth; do not create that repo or install
APM unless explicitly asked. Tracked in the umbrella `TODO.md`.
