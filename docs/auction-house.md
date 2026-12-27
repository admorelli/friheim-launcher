# Auction House in the launcher

Allan asked on 2026-12-27 for a graphical Auction House window in
game, on the site **and in the patcher/launcher**. This document is
the launcher side: the view, the bridge and the API contract it
expects. The server (`friheim-server`,
`npc/custom/friheim/auction_house.txt`) stays authoritative for
items, zeny and escrow; the API (`friheim-api`) is the only thing
the launcher talks to. Selling from a character's inventory stays
in game — the launcher cannot see inventory, and pretending
otherwise would be fake UI.

## View

Rail entry **Auction House** (Play / News / Panel / Auction House /
Account / Settings), Play footer always visible, English-first.
Tabs, always for the realm selected on the Play view:

- **Browse** — search (`q`) + fixed-price listings, quantity + Buy.
- **Buy Orders** — open buy orders, plus placing a new one
  (item ID, amount, price each; zeny escrowed by the server).
- **Mine** — my active listings and buy orders, with Cancel.
- **Claims** — pending zeny/item claims, with Collect.
- **History** — my buys and sells.

Every mutating action is two-step in the UI (action → Confirm?)
and its result message comes from the API. A character picker
chooses which character pays/receives; without a usable character
the actions are disabled and browsing still works.

## Bridge and session safety

The page never sees the password or the session token. It sends
`ah_data` / `ah_action` intents over the existing IPC bridge;
Rust (`rpatchur/src/auction.rs`) attaches the global launcher
session cookie, pins the realm to Rust's selected realm (never a
page-supplied one), validates ids/amounts/prices, caps and strips
every API response before the page renders it, and the page escapes
all fields. Unknown tabs/actions are refused in Rust, so the page
cannot steer the session to an arbitrary endpoint.

## Expected API contract

Global account API, session cookie `friheim_panel`, POSTs also
carry `X-Friheim-Panel: 1` (same as the rest of the panel API).
`realm` is `pure` | `swift` | `storm` on every call.

| Call | Response (200) |
| --- | --- |
| `GET /api/ah/listings?realm=&q=&limit=50` | `{listings:[{id,itemId,itemName,amount,price,refine,cards:[…],sellerName,status,expiresAt,mine}]}` |
| `GET /api/ah/orders?realm=&q=&limit=50` | `{orders:[{id,itemId,itemName,amount,price,buyerName,status,expiresAt,mine}]}` |
| `GET /api/ah/mine?realm=` | `{listings:[…], orders:[…]}` (same row shapes) |
| `GET /api/ah/claims?realm=` | `{claims:[{id,kind:"zeny"\|"item",zeny,itemId,itemName,amount,refine,note,createdAt}]}` |
| `GET /api/ah/history?realm=&limit=50` | `{history:[{id,kind:"buy"\|"sell",itemId,itemName,amount,price,counterpart,createdAt}]}` |
| `POST /api/ah/listings/{id}/buy` `{realm,amount,characterId}` | `{message}` |
| `POST /api/ah/listings/{id}/cancel` `{realm}` | `{message}` |
| `POST /api/ah/orders` `{realm,itemId,amount,price,characterId}` | `{message}` |
| `POST /api/ah/orders/{id}/cancel` `{realm}` | `{message}` |
| `POST /api/ah/claims/{id}/collect` `{realm,characterId}` | `{message}` |

Notes for the API front:

- `price` is zeny **each**; `amount` is units remaining.
- `itemName` should be resolved server-side (the launcher has no
  item database); without it the view honestly shows `#<itemId>`.
- `mine` marks the caller's own rows (Buy hidden, Cancel shown).
- The character picker reads `GET /api/me/characters?realm=`, which
  must additionally expose each character's `id` and `zeny` for
  buy/collect/create-order to enable. Until then those actions stay
  disabled with an honest note; browsing works regardless.
- Errors: `401` session expired, `501`/`404`/`410` not available
  yet, anything else unavailable. Error bodies may carry
  `{message}`; it is relayed (capped) to the player.
- Read-side field aliases are tolerated (`name`, `qty`, `seller`,
  `card1`…`card4`, snake_case), so naming alone never needs a
  launcher rebuild.

## Honest states

Until the API implements the contract (today
`GET /api/ah/listings` is an authenticated `501` stub), the view
says the Auction House API is not answering in the launcher yet,
shows **no listings**, and notes trading still works in game.
Offline/API-down and expired-session states are distinct, and none
of them touches Play or update state.
