# Changelog

## [Unreleased]
### Added
- Fair-play charter page in the launcher (sidebar Charter, linked
  from Play, Support and account creation): fixed Pure/Swift/Storm
  rates with MVP cards at 1x everywhere, real money for cosmetics
  only, earned and weekly-capped boosters, no surprise wipe, and
  the bots/multiclienting/RMT rules with gentle enforcement. Same
  promise as the site charter, readable offline; no external URL
  is invented while Friheim has no public site address.
- Next objective panel on Play: onboarding steps and one concrete
  next step derived only from the session, selected realm and that
  realm's panel data (characters, weekly allowance). Unknown or
  unavailable panel data is shown as such, never as "no character",
  and stale panel responses for another realm are dropped.

## [0.5.0] - 2027-01-01
### Changed
- Launcher redesign: permanent sidebar (Play, News, Characters,
  Auction House, Tools, Settings, Support), realm status with
  players online from each realm API, prominent gold Play in the
  sidebar for the selected realm, account/credits top bar (earned
  and cosmetic credits separate and honestly "not live yet" until
  issuance exists), Continue + latest news on Play, character cards
  grouped by realm with Play, Tools (verify/repair, logs, redacted
  diagnostics) and Support (service status, quick answers).
  Settings gain language (English active), interface scale and
  reduce-motion, saved on the device. Friheim navy/teal/gold
  identity throughout; login, patch, ticket Play and the fullscreen
  Auction House flows are unchanged.

## [0.4.14] - 2026-12-30
### Added
- Full-screen Auction House in the launcher, rendering the shared
  Market UI component vendored from friheim-market-ui/web (same
  component as the website panel): categories/filters rail on the
  left, results, detail and publish fee preview on the right,
  Sell/Publish, Buy Orders, My Listings, Claims with badge and
  History. Multi-currency without conversion; price ranges and
  price sorts only compare inside one currency; empty search
  browses everything. Buying stays zeny-only with an offline
  character; publishing, buy-order creation, selling into an
  order and collecting claims stay in game (@ah). The Rust bridge
  whitelists the new filter parameters and the
  categories/preview/detail tabs.

## [0.4.13] - 2026-12-27
### Added
- Auction House multi-unit prices in the launcher: zeny, barter
  items, episode coins/tokens and other valuables, Blessings,
  and credits earned in game, with cosmetics as a separate
  segment. Rows show their unit and tabs filter by it; new
  unit ids from the API are learned without a rebuild. Only
  zeny listings can be bought here (offline character); other
  units are paid in game (@ah), and the bridge refuses them.

## [0.4.12] - 2026-12-27
### Fixed
- Re-release of the Auction House view aligned with the live API
  contract (realm as a query parameter, offline-character buy,
  read-only claims; buy-order creation and claim collection stay
  in game). The corrected payload first shipped under 0.4.11,
  which installs that had already taken 0.4.11 would never
  re-download, so the same correction ships again as 0.4.12 for
  auto-update to deliver it.

## [0.4.11] - 2026-12-27
### Added
- Auction House view in the launcher (Browse/Search, Buy Orders, Mine,
  Claims, History) for the selected realm, through the global account
  API with the existing launcher session: buy with an offline
  character and cancel my listings/orders. Creating buy orders,
  selling and collecting claims stay in game (@ah) — there is no API
  for them and the launcher does not fake them. See
  docs/auction-house.md for the real contract.

## [0.3.0] - 2021-05-07
### Added
- Add a new `manual_patch` binding for allowing users to apply manual patches
- Add a `window.title` field in the configuration that sets the window's title 

### Changed
- Serialize cache file as JSON
- Startup errors are displayed with native message boxes
- Use structopt instead of clap for CLI parsing
- Switch to tokio's single-threaded runtime
- Multiple patch servers can be specified in the configuration file.
  A new `web.patch_servers` list field replace the `web.plist_url` and `web.patch_url`
  fields in the configuration. A new optional `web.preferred_patch_server` has also
  been added.

### Fixed
- Prevent multiple instances of the patcher to update the game at the same time

## [0.2.3] - 2021-04-15
### Changed
- Migrate to `tokio` v1.5
- Update dependencies

### Fixed
- Fix deadlock that could happen when canceling downloads early at launch

## [0.2.2] - 2021-03-14
### Changed
- Allow launching game clients and setup executables that do not have a `.exe`
  extensions in their file name.

### Fixed
- Fix wrong command-line arguments' order preventing SSO login to work correctly
  (thanks to @waken22 and @vstumpf).

## [0.2.1] - 2021-03-10
### Added
- Implement THOR archive generation in `gruf`.
- Add a new `mkpatch` utility. This is a command-line utility that can be used
  to generate THOR patch archives in a cross-platform manner.

### Changed
- Compile binaries with `panic = 'abort'` in release.
- Update `web-view` from v0.6.3 to v0.7.3.

## [0.2.0] - 2020-12-20
### Added
- Add two new optional `exit_on_success` configuration fields that allow users
  to make the patcher exit when starting the game client or the setup software.
- Add an optional `--working-directory` command line argument to set the
  patcher's working directory.
- Add a new `login` binding that allows Javascript code to start the game
  client with credentials (to act a launcher).
- Add a new `basic_launcher` example that implements a simple launcher
  interface.
- Build additional Linux binary assets with musl.

### Changed
- Replace local copies of JS and CSS assets with links to CDNs in the
  `boostrap` UI example.
- Rename `argument` configuration fields to `arguments` and make them list of
  strings.

### Fixed
- Fix an issue with how command-line arguments are handled when creating
  processes on Linux.

## [0.1.0] - 2020-11-18
Initial release