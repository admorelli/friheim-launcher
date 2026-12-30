# Auction House in the launcher

Allan asked on 2026-12-27 for a graphical Auction House window in
game, on the site **and in the patcher/launcher**. This document is
the launcher side: the view, the bridge and the real API contract
it speaks. The server (`friheim-server`,
`npc/custom/friheim/auction_house.txt`) stays authoritative for
items, zeny and escrow; the API (`friheim-api`, `AuctionHouse.cs`)
is the only thing the launcher talks to.

## What is in the launcher, and what stays in game

In the launcher (per selected realm): the full-screen shared
Market UI (vendored byte-for-byte from `friheim-market-ui/web`,
same component as the website panel) — categories/filters rail on
the left; browse/search results, listing/order detail, publish
fee preview, open buy orders, my listings + buy orders, pending
claims (with badge), history, buying a listing, and cancelling
my listing or buy order on the right. Empty search browses
everything; price ranges and price sorts only compare inside one
currency.

In game only (`@ah`), because they need a live inventory/zeny:
listing an item for sale, **placing a buy order**, selling into a
buy order, and **collecting claims**. There is no API endpoint for
creating a buy order or collecting a claim, and the launcher does
not fake them: the Buy Orders and Claims tabs say so, and the Rust
bridge refuses `create_order` / `collect_claim` actions outright.

Buying from the launcher debits zeny from one of your own
characters, which must be **offline** (the API locks the character
row and refuses online characters); online characters are shown in
the picker but cannot be selected to pay. The bought item lands in
Claims — collect it in game with `@ah claims`. Cancelling returns
the escrowed items/zeny through Claims the same way (5% sale tax
applies to the seller's proceeds, as in game).

## View

Rail entry **Auction House** (Play / News / Panel / Auction House /
Account / Settings), Play footer always visible, English-first.
Sections, always for the realm selected on the Play view, with a
categories/filters rail (category counts, price unit, price range
in one exact unit, refine, cards, slots, required level, sort)
and a full-screen toggle (Esc exits):

- **Browse** — search (item ID or seller name; empty browses all)
  + fixed-price listings; Details opens the right-hand detail
  panel with the authoritative fee preview, quantity + Buy
  (two-step confirm, zeny only).
- **Sell / Publish** — honest in-game publishing instructions
  plus the authoritative fee/duration preview.
- **Buy Orders** — open buy orders (search by item ID or buyer),
  Cancel on my own zeny orders; placing one is in game
  (`@ah orders`).
- **My Listings** — my active listings and buy orders, with Cancel.
- **Claims** — pending zeny/item claims with a count badge,
  read-only here; collect in game (`@ah claims`).
- **History** — my buys and sells, paginated.

Item names are Gravity data and are not shipped by the API, so
rows honestly show `#<itemId>` with refine/cards from `props`.

The page is embedded in the payload (`rpatchur/assets/
friheim-index.html`) and mirrored at `patch-server/public/
index.html` for configs whose `index_url` points at the local
patch server; keep the two in sync.

## Bridge and session safety

The page never sees the password or the session token. It sends
`ah_data` / `ah_action` intents over the existing IPC bridge;
Rust (`rpatchur/src/auction.rs`) attaches the global launcher
session cookie, pins the realm to Rust's selected realm (never a
page-supplied one), validates ids/quantities, caps and strips
every API response before the page renders it, and the page
escapes all fields. Unknown tabs/actions are refused in Rust, so
the page cannot steer the session to an arbitrary endpoint.

## Real API contract (live)

Global account API, session cookie `friheim_panel`, POSTs also
carry `X-Friheim-Panel: 1` (same as the rest of the panel API).
`realm` is `pure` | `swift` | `storm`, always as a **query**
parameter — never in the body.

| Call | Response (200) |
| --- | --- |
| `GET /api/ah/listings?realm=&q=&currency=&limit=50` | `{realm,provisioned,total,limit,offset,items:[{id,mine,sellerName,itemId,amount,price,props:{refine,cards,…},status,createdAt,expiresAt}]}` |
| `GET /api/ah/orders?realm=&q=&currency=&limit=50` | `{…,items:[{id,mine,buyerName,itemId,amount,price,escrow,status,createdAt,expiresAt}]}` |
| `GET /api/ah/mine?realm=&currency=` | `{realm,provisioned,listings:[…],orders:[…]}` (same row shapes) |
| `GET /api/ah/claims?realm=` | `{realm,provisioned,items:[{id,kind,zeny,itemId,amount,props,note,createdAt}],collectInGame:"@ah claims"}` |
| `GET /api/ah/history?realm=&currency=&limit=50` | `{realm,provisioned,items:[{id,kind:"buy"\|"sell",itemId,amount,price,counterpart,createdAt}]}` |
| `GET /api/ah/characters?realm=` | `{realm,provisioned,characters:[{charId,name,baseLevel,jobLevel,map,online,zeny}]}` |
| `POST /api/ah/listings/{id}/buy?realm=` body `{charId,quantity}` | `{ok,realm,listingId,itemId,quantity,price,total,tax,proceeds,remaining,collectInGame}` |
| `POST /api/ah/listings/{id}/cancel?realm=` body `{}` | `{ok,realm,listingId,returned,collectInGame}` |
| `POST /api/ah/orders/{id}/cancel?realm=` body `{}` | `{ok,realm,orderId,escrowReturned,collectInGame}` |

Multi-unit prices (Allan, 2026-12-27): zeny, barter items
(`item:<id>`, quantity per unit), episode coins/tokens and
other valuables, Blessings, and credits earned through
gameplay; cosmetics are a separate segment, never pay-to-win.
Rows carry `currency {id,kind,label,itemId,webBuy,inGameOnly}`
and `segment`; browse/orders/mine/history filter with
`?currency=` (`zeny`, `barter`, `item:<id>`, `episode`,
`episode-coin`, `episode-token`, `valuable`, `blessings`,
`credits`, `cosmetics`, or an exact unit id), and
`GET /api/ah/currencies` returns the extensible catalog. The
launcher shows/filters every unit and learns new ids from
rows, but only buys zeny listings and only cancels zeny
buy-order escrow; other units are traded in game (`@ah`) and
the Rust bridge refuses them. Cancelling a listing works for
every unit.

Notes:

- `price` is the amount of the row's `currency` **each**;
  `amount` is units remaining; search `q` matches an item ID
  or the seller/buyer name.
- `mine` marks the caller's own rows (Buy hidden, Cancel shown).
- Action responses carry structured fields, not a `message`; the
  launcher relays what happened (quantity/total/returned escrow)
  and that collection is in game. Errors are `{error,message}`
  and the message is relayed (capped): `401` session expired,
  `404`/`409` listing/order/character state (e.g. character
  online, insufficient zeny), `410`/`501` API not available on
  that server, `503` unavailable. Nothing is shown as done unless
  the API confirmed it.
- An account that has not entered a realm yet gets
  `provisioned:false` with empty rows on reads, and a clear
  "enter this server in game once first" error on actions.
- Read-side field aliases are still tolerated (`name`, `qty`,
  `seller`, `card1`…`card4`, snake_case), so naming alone never
  needs a launcher rebuild; the live shapes above are what the
  tests pin.
