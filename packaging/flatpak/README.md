# Friheim Launcher — Flatpak packaging

The installable pack is the **launcher only** (Flatpak/AppImage on Linux,
zip on Windows, dmg on macOS, never tar.gz). The game client and the
pinned game data are downloaded in parallel during Setup and verified
by hash; neither is bundled here, and official Gravity data is never
hosted or redistributed by Friheim.

## Build (test bundle)

Binaries come from the launcher workspace release build
(`rpatchur`, `friheim-fetch-data`, `mkpatch`). Stage them next to this
manifest together with `game-data-manifest.toml`, then:

    flatpak-builder --user --install-deps-from=flathub --force-clean \
        build-dir org.friheim.Launcher.yml
    flatpak build-bundle ~/.local/share/flatpak/repo \
        Friheim-Launcher.flatpak org.friheim.Launcher

(Exact commands used for the 2026-12-25 test bundle are recorded in the
umbrella PROGRESS.md.)

## Install / run

    flatpak install --user ./Friheim-Launcher.flatpak
    flatpak run org.friheim.Launcher

Install/data directory: `~/.var/app/org.friheim.Launcher/data/friheim`
(config `rpatchur.yml` is copied there on first run; `game-data/` is
created by Setup). No home filesystem permission is requested.

## WebKitGTK note

`rpatchur`'s GUI originally used `web-view` 0.7, linking
`libwebkit2gtk-4.0`/`libjavascriptcoregtk-4.0`/`libsoup-2.4` — absent
from current systems (e.g. CachyOS) and from GNOME Flatpak runtimes
since 42 (verified 2026-12-25: GNOME 43 and 46 ship only
`webkit2gtk-4.1`). Pinning an end-of-life GNOME 41 runtime was
rejected. Instead the UI layer was ported to `wry`/`tao`
(`webkit2gtk-4.1`/`libsoup-3`), keeping the legacy
`external.invoke(...)` JavaScript bridge via an initialization script,
so this package uses the current `org.gnome.Platform` 50.

Flatpak auto-update note: a published Flatpak updates through its
repository; a side-loaded `.flatpak` bundle does not self-update. The
launcher self-update design (signed manifest + helper + rollback)
applies to AppImage/zip/dmg; for Flatpak prefer a Friheim repo remote.


## Local patch-server test (2026-12-25)

The default config in this test bundle points at the local Friheim
patch server container on `127.0.0.1:18767` (index, `plist.txt`,
`.thor` patches, signed `manifest.json`, client) plus a separate
local iRO test mirror on `127.0.0.1:18768` (test override only, never
a public source). Pin: PACKETVER 20250402 + iRO Dec-25-2026.
See `../../patch-server/README.md` for container commands.

Document-portal note: the launcher does not need the Flatpak document
portal (no home filesystem permission; manual patch uses a native file
dialog). If `flatpak run` fails with a bwrap document-portal
permission error, `flatpak run --no-documents-portal
org.friheim.Launcher` is a safe workaround; there is no finish-arg or
override that persists that option. Root cause found 2026-12-25: the
user's primary group was `muse-shared` instead of their own group —
`muse-shared` must stay a supplementary group, never primary.
