# Friheim patch server

Serves **only Friheim files**: the launcher index page, a signed patch
manifest (`manifest.json` + detached Ed25519 `manifest.json.sig`, hex),
`.thor` patches with our overlay/assets, and the Friheim client binary
with its SHA-256 in the manifest.

It **never** hosts official game data (GRF/System/BGM/client zip) or
deltas that rebuild official files. The signed manifest points the
Setup tool at the official/recognised archived game-data source, pinned
by size + SHA-256 (the minimum accepted hash) in `../game-data-manifest.toml`; downloads are
verified client-side. A local test manifest may override that URL with
a `127.0.0.1` simulation and must set `"test_override": true` — such a
manifest is never a public source and is never committed with a real
key.

## Architecture

- Presentation/DML: `server.py` (Python stdlib only) serves a read-only
  directory with Range + `/healthz` + request logs. No business rules.
- BLL lives in the launcher: `rpatchur` applies `.thor` patches from
  `plist.txt`; `friheim-fetch-data` verifies the manifest signature
  (pinned Ed25519 public key), hashes, and installs client + data.
- Signing is done **outside** the container. The private key stays out
  of the image, the served volume and git.

## Run (local test, Podman)

    podman build -t localhost/friheim-patch-server:dev -f Containerfile .
    podman run -d --name friheim-patch-server --restart unless-stopped \
        --read-only --cap-drop ALL --security-opt no-new-privileges \
        -p 127.0.0.1:18767:8080 \
        -v "$PWD/public:/srv/friheim:ro,Z" \
        localhost/friheim-patch-server:dev
    curl http://127.0.0.1:18767/healthz
    podman logs -f friheim-patch-server   # stop: podman stop friheim-patch-server

Or `podman-compose up -d` with the included `compose.yml`.
Production hosting (CDN/static + signed manifest + repo remote for
Flatpak auto-update) is a later decision; this component is the same
content either way.
