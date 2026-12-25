RPatchur
========

[![Build Status](https://travis-ci.org/L1nkZ/rpatchur.svg?branch=master)](https://travis-ci.org/L1nkZ/rpatchur)
[![Build status](https://ci.appveyor.com/api/projects/status/uxhueyysdy7f7o9f/branch/master?svg=true)](https://ci.appveyor.com/project/L1nkZ/rpatchur/branch/master)

`rpatchur` is a customizable, cross-platform patcher for Ragnarok Online clients.

Features
--------

* Customizable, web-based UI
* Configurable through an external YAML file
* HTTP/HTTPS support
* GRF file patching (version 0x101, 0x102, 0x103 and 0x200)
* THOR patch format support
* Drop-in replacement for the Thor patcher
* SSO login support (i.e., can act as a launcher)
* Manual patching
* Can use multiple patch mirrors
* Cross-platform (Windows, Linux, macOS)

Known Limitations
-----------------

* Can only build GRF files in version 0x200
* No support for `RGZ` and `GPF` patch formats
* Cannot patch GRF files containing multiple entries pointing to the same
offset

Screenshot
----------

![screen](https://i.imgur.com/mE51Iif.png)

Documentation
-------------

You can find the project's documentation [here](https://l1nkz.github.io/rpatchur/).

Examples
--------

You can find example files for the UI and the configuration file in the
`examples` directory.

Building
--------

The `rpatchur` directory contains the actual patcher code (UI, archive merging, etc.).

The `mkpatch` directory contains a THOR patch archive generation utility.

The `gruf` directory contains the core library for parsing and building GRF and THOR archives.


To clone the repository and build everything, simply run:
```
$ git clone https://github.com/L1nkZ/rpatchur.git
$ cd rpatchur
$ cargo build --release
```

Note: Rust 1.49 or later is required.

Note: For targetting 32bit Windows when building on a 64bit system, you need to manually add the target with `rustup target add i686-pc-windows-msvc`. You can now run:
```
$ cargo build --target=i686-pc-windows-msvc --release
```

### Cross Compilation

It is recommended to build the project on the platform that you target. However,
for those of you who'd like to compile from Linux and distribute to Windows,
there's a `Dockerfile` [here](docker). This `Dockerfile` builds a Docker image
that can be used to easily cross-compile the project from Linux to Windows.

Note: The executable's icon and description will be missing for cross compiled
builds.

Additional Notes
----------------

The icon used for Windows executables was taken from
[rathena.org](https://rathena.org/board/files/file/3190-s1-lykos-icon-pack/).

License
-------

Copyright (c) 2020-2021 rpatchur developers

`rpatchur` is distributed under the terms of both the MIT License and the Apache License 2.0.

See the [LICENSE-APACHE](LICENSE-APACHE) and [LICENSE-MIT](LICENSE-MIT) files for license details.

Friheim game data (friheim-fetch-data)
---------------------------------------

`friheim-fetch-data` is a Friheim tool in this workspace. It downloads the
pinned iRO game data described by `game-data-manifest.toml`
(currently the iRO Dec-25-2026 client), verifies its SHA-256
(the minimum accepted hash; legacy weak hashes are never accepted
as proof), and extracts only `data.grf`,
`rdata.grf`, `BGM/` and `System/` into the destination folder. Downloads
resume after interruptions, and rerunning is a no-op once the pinned data
is present. Game data is never committed to git.

The Friheim launcher configuration in `examples/friheim/rpatchur.yml`
runs this tool from the Setup button and starts the Friheim Rust client
from the Play button. It can also be run directly:

    ./friheim-fetch-data --dest game-data
    ./friheim-fetch-data --check --dest game-data

Periodic patch checks
---------------------

While idle, the launcher checks for new game patches every 30 seconds.
The check only reads metadata: the Ed25519-signed patch manifest
(SHA-256 pins for client, game data and patches) and the patch list,
which must name exactly the signed patches. A changed fingerprint runs
the existing full update flow; an unchanged one leaves Play ready and
only updates the small status line. Checks pause while the game or a
full update is running, and offline failures back off exponentially
(60s, 120s, 240s, then 5 minutes) without discarding the last verified
ready state.

Launcher auto-update
--------------------

After the one-time bootstrap install, the launcher updates itself on
every start from an Ed25519-signed release manifest (SHA-256 pinned
payload, staged install, health check, automatic rollback, never while
the game is running). See `docs/launcher-auto-update.md`.

Release binaries: old-glibc container only
------------------------------------------

**Never publish a payload binary built on the host.** Every Linux
binary shipped to players — `rpatchur`, `friheim-fetch-data`,
`mkpatch` and the game client — is built in the Ubuntu 22.04
container, so it needs at most GLIBC 2.35 and runs inside the
Flatpak runtime. A build on a rolling-release host (e.g. CachyOS)
links the host's newer glibc and cannot even start in the runtime.

This regressed once, on 2026-12-25: launcher payload 0.4.4 was
host-built, required GLIBC 2.39, the staged health check failed
with exit status 127 (dynamic loader could not start it) and
auto-update correctly rolled back to 0.4.3. Rollback working is
not a pass: the release was still broken. Before signing any
release manifest, check the staged binaries' highest GLIBC symbol
(e.g. `objdump -T <bin> | grep -o 'GLIBC_[0-9.]*' | sort -V | tail`)
and require 2.35 or lower.

Bundle vs payload: the Flatpak bundle is the one-time bootstrap.
Desktop icon, `app_id`/taskbar identity and Flatpak permissions
(finish-args such as `--talk-name=org.a11y.Bus`) live in the
bundle, so changing them needs one manual bundle reinstall.
The self-updating payload only carries launcher code and page;
it cannot change the installed icon or permissions.

To bump the game data to a newer version later, update
`game-data-manifest.toml` (name, version, URL, size, SHA-256 together),
verify the new archive end to end, and update `versions.lock.json` in the
Friheim umbrella repository.

Launcher lifecycle
------------------

Play hides the launcher while the game runs and brings it back, with
Play ready again, when the client closes. One launcher instance and
one game client only; updates never run under a live game. See
`docs/launcher-lifecycle.md`.
