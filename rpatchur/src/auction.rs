//! Auction House client for the launcher view (Friheim, 2026-12-27).
//!
//! Allan asked for the Auction House in the patcher as well as in
//! game and on the site. This module is the launcher side only: it
//! sends intents to the global account API with the existing
//! launcher session (the token stays in Rust, never in the page, and
//! no password is ever asked for here) and sanitizes whatever the
//! API returns before the page renders it. The server/API stay
//! authoritative for items, zeny and escrow; nothing here invents
//! listings, balances or outcomes.
//!
//! Real API contract (live, `friheim-api` `AuctionHouse.cs`,
//! documented in `docs/auction-house.md`): all endpoints live on
//! the global account API, take `realm` (`pure`/`swift`/`storm`)
//! as a **query** parameter, require the `friheim_panel` session
//! cookie, and POSTs also carry `X-Friheim-Panel: 1` like the rest
//! of the panel API.
//!
//! - `GET  /api/ah/currencies?realm=`             unit catalog
//! - `GET  /api/ah/listings?realm=&q=&currency=&limit=50` browse/search
//! - `GET  /api/ah/orders?realm=&q=&currency=&limit=50`   buy orders
//! - `GET  /api/ah/mine?realm=&currency=`         my listings+orders
//! - `GET  /api/ah/claims?realm=`                 pending claims
//! - `GET  /api/ah/history?realm=&currency=&limit=50` my history
//! - `GET  /api/ah/characters?realm=`             payer picker (zeny, online)
//! - `POST /api/ah/listings/{id}/buy?realm=`      `{charId, quantity}`
//! - `POST /api/ah/listings/{id}/cancel?realm=`   `{}`
//! - `POST /api/ah/orders/{id}/cancel?realm=`     `{}`
//!
//! There is deliberately **no** create-buy-order and **no**
//! collect-claim endpoint: both need a live inventory/zeny, so
//! they stay in game (`@ah orders` / `@ah claims`), as does
//! listing an item for sale. The view says so instead of faking
//! them, and this module refuses those actions. Buying debits an
//! offline character; the item lands in Claims to collect in game.
//! Item names are Gravity data and are not shipped by the API, so
//! rows honestly show `#<itemId>`; refine/cards arrive under
//! `props`.
//!
//! Multi-unit prices (Allan, 2026-12-27): zeny, barter items,
//! episode coins/tokens and other valuables, Blessings, and
//! credits earned through gameplay; cosmetics are a separate
//! segment, never pay-to-win. Rows carry `currency`+`segment`
//! and tabs filter by unit; unknown unit ids pass through so a
//! new episode coin needs no launcher rebuild. Only zeny can
//! be bought (or have buy-order escrow cancelled) here; other
//! units are in-game-only and this module refuses them.
//! Field aliases are accepted on read (`itemName`/`name`,
//! `amount`/`qty`, `sellerName`/`seller`, …) so the panel API front
//! can land without a launcher rebuild for naming alone.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::auth::{api_client, load_session, validate_api_url, COOKIE_NAME};

/// Tabs the page may ask for; anything else is refused in Rust so
/// the page can never steer the session to an arbitrary endpoint.
pub fn tab_path(tab: &str) -> Option<&'static str> {
    match tab {
        "browse" => Some("/api/ah/listings"),
        "orders" => Some("/api/ah/orders"),
        "mine" => Some("/api/ah/mine"),
        "claims" => Some("/api/ah/claims"),
        "history" => Some("/api/ah/history"),
        // Character picker for buying: the AH characters endpoint
        // exposes `charId`, `zeny` and `online` (the payer must be
        // offline); without a usable character the page disables
        // Buy honestly instead of guessing one.
        "characters" => Some("/api/ah/characters"),
        _ => None,
    }
}

fn valid_realm(realm: &str) -> bool {
    !realm.is_empty()
        && realm.len() <= 32
        && realm
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Price-unit filter the page may ask for: a family
/// (`barter`, `episode`, `blessings`, `credits`, `cosmetics`, …),
/// an exact unit id, or `item:<id>` for one barter item.
/// Anything else is dropped, never steered into the URL raw.
pub fn valid_currency(raw: &str) -> Option<String> {
    let id = raw.trim().to_ascii_lowercase();
    if id.is_empty() || id == "all" {
        return None;
    }
    let ok = id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'));
    if !ok {
        return None;
    }
    if let Some(item) = id.strip_prefix("item:") {
        if item.parse::<u64>().map(|v| v == 0).unwrap_or(true) {
            return None;
        }
    }
    Some(id)
}

fn encode_query(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.trim().chars().take(64).collect::<String>().as_bytes())
        .collect()
}

/// Fetch one Auction House tab for the selected realm. Always
/// returns a JSON payload for the page: sanitized data, or
/// `{error: "ah_not_available" | "unauthorized" | "ah_unavailable"}`
/// so the view can be honest about offline/not-built-yet states.
pub async fn ah_data(realm: &str, api_url: &str, tab: &str, query: &str, currency: &str) -> Value {
    match ah_data_inner(realm, api_url, tab, query, currency).await {
        Ok(value) => value,
        Err(error) => json!({ "error": error, "realm": realm, "tab": tab }),
    }
}

async fn ah_data_inner(
    realm: &str,
    api_url: &str,
    tab: &str,
    query: &str,
    currency: &str,
) -> std::result::Result<Value, &'static str> {
    let path = tab_path(tab).ok_or("ah_unavailable")?;
    if !valid_realm(realm) {
        return Err("ah_unavailable");
    }
    let base = validate_api_url(api_url).map_err(|_| "ah_unavailable")?;
    let session = load_session().ok_or("unauthorized")?;
    let mut url = format!("{base}{path}?realm={realm}");
    if matches!(tab, "browse" | "orders" | "history") {
        url.push_str("&limit=50");
    }
    if matches!(tab, "browse" | "orders") && !query.trim().is_empty() {
        url.push_str(&format!("&q={}", encode_query(query)));
    }
    if matches!(tab, "browse" | "orders" | "mine" | "history") {
        if let Some(unit) = valid_currency(currency) {
            url.push_str(&format!("&currency={}", encode_query(&unit)));
        }
    }
    let response = api_client()
        .map_err(|_| "ah_unavailable")?
        .get(url)
        .header(
            reqwest::header::COOKIE,
            format!("{COOKIE_NAME}={}", session.token),
        )
        .send()
        .await
        .map_err(|_| "ah_unavailable")?;
    match response.status().as_u16() {
        200..=299 => {}
        401 | 403 => return Err("unauthorized"),
        // Not built yet on the API (current stub answers 501) or a
        // realm API refusing panel routes (410): honest placeholder.
        404 | 410 | 501 => return Err("ah_not_available"),
        _ => return Err("ah_unavailable"),
    }
    let text = response.text().await.map_err(|_| "ah_unavailable")?;
    let raw: Value = serde_json::from_str(&text).map_err(|_| "ah_unavailable")?;
    Ok(sanitize_tab(tab, realm, &raw))
}

/// One safe action intent. Ids/amounts/prices are validated here;
/// the API re-validates everything against escrow and ownership.
pub async fn ah_action(realm: &str, api_url: &str, action: &str, params: &Value) -> Value {
    match ah_action_inner(realm, api_url, action, params).await {
        Ok(message) => json!({ "ok": true, "message": message.to_string(), "realm": realm }),
        Err(message) => json!({ "ok": false, "message": message.to_string(), "realm": realm }),
    }
}

fn positive_id(params: &Value, key: &str) -> Result<u64> {
    params[key]
        .as_u64()
        .filter(|id| *id > 0 && *id <= 4_294_967_295)
        .ok_or_else(|| anyhow!("Invalid {key}."))
}

/// Build the exact API request for one action: `realm` in the
/// query string, never in the body. Create-buy-order and
/// collect-claim have no API endpoint (in game only), so they are
/// refused here even if an old page asks for them.
/// Only zeny may move from the launcher: barter/episode/
/// Blessings/credit prices need the live inventory or credit
/// balance in game. The page passes the row's unit; Rust
/// refuses non-zeny even if an old page offers the button.
fn require_zeny(params: &Value) -> Result<()> {
    let unit = params["currency"]
        .as_str()
        .map(|c| c.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if unit.is_empty() || unit == "zeny" {
        Ok(())
    } else {
        Err(anyhow!(
            "That price is not in zeny, so it is traded in game (@ah). Nothing was changed."
        ))
    }
}

fn action_request(realm: &str, action: &str, params: &Value) -> Result<(String, Value)> {
    match action {
        "buy" => {
            require_zeny(params)?;
            let id = positive_id(params, "id")?;
            let quantity = positive_id(params, "quantity")?;
            if quantity > 30_000 {
                return Err(anyhow!("Quantity is too large."));
            }
            Ok((
                format!("/api/ah/listings/{id}/buy?realm={realm}"),
                json!({ "charId": positive_id(params, "charId")?, "quantity": quantity }),
            ))
        }
        "cancel_listing" => Ok((
            format!(
                "/api/ah/listings/{}/cancel?realm={realm}",
                positive_id(params, "id")?
            ),
            json!({}),
        )),
        "cancel_order" => {
            // Escrowed non-zeny units return in game, not here.
            require_zeny(params)?;
            Ok((
                format!(
                    "/api/ah/orders/{}/cancel?realm={realm}",
                    positive_id(params, "id")?
                ),
                json!({}),
            ))
        }
        "create_order" | "collect_claim" => Err(anyhow!(
            "That is in game only (@ah orders / @ah claims). Nothing was changed."
        )),
        _ => Err(anyhow!("Unknown Auction House action.")),
    }
}

/// The API answers actions with structured fields, not a message:
/// relay what actually happened, including where the item/zeny
/// landed (Claims, collected in game).
fn success_message(action: &str, parsed: &Value) -> String {
    if let Some(message) = parsed["message"].as_str().filter(|m| !m.is_empty()) {
        return message.chars().take(300).collect();
    }
    match action {
        "buy" => format!(
            "Bought \u{d7}{} for {} {}. Collect it in game with @ah claims.",
            parsed["quantity"].as_u64().unwrap_or(0),
            parsed["total"].as_u64().unwrap_or(0),
            currency_label(&parsed["currency"])
        ),
        "cancel_listing" => format!(
            "Listing cancelled. {} item(s) returned to Claims \u{2014} collect in game with @ah claims.",
            parsed["returned"].as_u64().unwrap_or(0)
        ),
        "cancel_order" => format!(
            "Buy order cancelled. {} {} escrow returned to Claims \u{2014} collect in game with @ah claims.",
            parsed["escrowReturned"].as_u64().unwrap_or(0),
            currency_label(&parsed["currency"])
        ),
        _ => "Done.".to_string(),
    }
}

async fn ah_action_inner(
    realm: &str,
    api_url: &str,
    action: &str,
    params: &Value,
) -> Result<String> {
    if !valid_realm(realm) {
        return Err(anyhow!("Unknown realm."));
    }
    let (path, body) = action_request(realm, action, params)?;
    let base = validate_api_url(api_url)?;
    let session = load_session().ok_or_else(|| anyhow!("Sign in first."))?;
    let response = api_client()?
        .post(format!("{base}{path}"))
        .header("X-Friheim-Panel", "1")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::COOKIE,
            format!("{COOKIE_NAME}={}", session.token),
        )
        .body(body.to_string())
        .send()
        .await
        .map_err(|_| anyhow!("Auction House unavailable right now. Nothing was changed."))?;
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let parsed: Value = serde_json::from_str(&text).unwrap_or_default();
    let message = parsed["message"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(|m| m.chars().take(300).collect::<String>());
    match status {
        200..=299 => Ok(success_message(action, &parsed)),
        401 => Err(anyhow!("Your session expired. Sign in again.")),
        // A realm API refusing panel routes, or an API build
        // without the Auction House: honest placeholder. A 404
        // here is a real "listing/order no longer available"
        // from the live API, so its message is relayed below.
        410 | 501 => Err(anyhow!(
            "The Auction House API is not available yet. Nothing was changed."
        )),
        _ => Err(anyhow!(message.unwrap_or_else(|| {
            "The Auction House refused that action. Nothing was changed.".to_string()
        }))),
    }
}

// ---- sanitization: cap, strip and coerce before the page sees it ----

fn text_field(item: &Value, keys: &[&str], max: usize) -> String {
    for key in keys {
        if let Some(value) = item[key].as_str() {
            return value.chars().take(max).collect();
        }
    }
    String::new()
}

fn num_field(item: &Value, keys: &[&str]) -> u64 {
    for key in keys {
        if let Some(value) = item[key].as_u64() {
            return value;
        }
        if let Some(value) = item[key].as_str().and_then(|s| s.parse::<u64>().ok()) {
            return value;
        }
    }
    0
}

fn bool_field(item: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|key| item[key].as_bool().unwrap_or(false))
}

fn rows(raw: &Value, keys: &[&str]) -> Vec<Value> {
    if let Some(array) = raw.as_array() {
        return array.iter().take(100).cloned().collect();
    }
    for key in keys {
        if let Some(array) = raw[key].as_array() {
            return array.iter().take(100).cloned().collect();
        }
    }
    Vec::new()
}

fn props_cards(item: &Value) -> Vec<u64> {
    // The live API nests refine/cards under `props`.
    let props = &item["props"];
    if let Some(cards) = props["cards"].as_array() {
        return cards
            .iter()
            .filter_map(|card| card.as_u64())
            .filter(|card| *card > 0)
            .take(4)
            .collect();
    }
    Vec::new()
}

fn refine_of(item: &Value) -> u64 {
    let nested = num_field(&item["props"], &["refine"]);
    if nested > 0 {
        nested
    } else {
        num_field(item, &["refine"])
    }
}

fn currency_label(currency: &Value) -> String {
    let label = text_field(currency, &["label", "id"], 64);
    if label.is_empty() || label.eq_ignore_ascii_case("zeny") {
        "zeny".to_string()
    } else {
        label
    }
}

/// Row price unit, sanitized: legacy rows are zeny; unknown
/// extensible ids (new episode coins/tokens, `item:<id>`
/// barter) pass through capped. `webBuy` is only ever true
/// for zeny, whatever the payload claims.
fn sanitize_currency(item: &Value) -> Value {
    let raw = &item["currency"];
    let mut id = text_field(raw, &["id"], 64).to_ascii_lowercase();
    let mut item_id = num_field(raw, &["itemId", "item_id"]);
    if id.is_empty() {
        // Flat aliases some API builds may use.
        id = text_field(item, &["currencyId", "currency_id"], 64).to_ascii_lowercase();
        item_id = num_field(item, &["currencyItemId", "currency_item_id"]);
    }
    if (id == "barter" || id == "item") && item_id > 0 {
        id = format!("item:{item_id}");
    }
    if id.is_empty() {
        // A claim kind may name the unit (credits, blessings…).
        let kind_hint = text_field(item, &["kind"], 32).to_ascii_lowercase();
        id = if matches!(kind_hint.as_str(), "zeny" | "item" | "buy" | "sell" | "") {
            "zeny".to_string()
        } else {
            kind_hint
        };
    }
    if id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
    {
        id = "zeny".to_string();
        item_id = 0;
    }
    if let Some(rest) = id.strip_prefix("item:") {
        if let Ok(parsed) = rest.parse::<u64>() {
            item_id = parsed;
        }
    }
    if let Some(rest) = id.strip_prefix("barter_") {
        if let Ok(parsed) = rest.parse::<u64>() {
            item_id = parsed;
        }
    }
    let kind = {
        let k = text_field(raw, &["kind"], 32).to_ascii_lowercase();
        if !k.is_empty() {
            k
        } else if id == "zeny" {
            "zeny".to_string()
        } else if id.starts_with("item:") || id == "barter" || id.starts_with("barter_") {
            "barter".to_string()
        } else if id.starts_with("episode-coin") || id.ends_with("_coin") {
            "episode_coin".to_string()
        } else if id.starts_with("episode-token") || id.ends_with("_badge") {
            "episode_token".to_string()
        } else if id.contains("blessing") {
            "blessing".to_string()
        } else if id.starts_with("cosmetic") {
            "cosmetic".to_string()
        } else if id.contains("credit") {
            "credit".to_string()
        } else {
            "valuable".to_string()
        }
    };
    let label = {
        let l = text_field(raw, &["label"], 64);
        if !l.is_empty() {
            l
        } else if id == "zeny" {
            "Zeny".to_string()
        } else if kind == "barter" && item_id > 0 {
            format!("Item #{item_id}")
        } else {
            id.clone()
        }
    };
    let web_buy = id == "zeny";
    json!({
        "id": id,
        "kind": kind,
        "label": label,
        "itemId": if item_id > 0 { json!(item_id) } else { Value::Null },
        "webBuy": web_buy,
        "inGameOnly": !web_buy,
    })
}

fn sanitize_segment(item: &Value) -> String {
    let segment = text_field(item, &["segment"], 32).to_ascii_lowercase();
    if segment == "cosmetic" || segment == "cosmetics" {
        "cosmetic".to_string()
    } else {
        "standard".to_string()
    }
}

fn sanitize_listing(item: &Value) -> Value {
    let nested_cards = props_cards(item);
    let cards: Vec<u64> = if !nested_cards.is_empty() {
        nested_cards
    } else {
        item["cards"]
            .as_array()
            .map(|cards| {
                cards
                    .iter()
                    .filter_map(|card| card.as_u64())
                    .filter(|card| *card > 0)
                    .take(4)
                    .collect()
            })
            .unwrap_or_else(|| {
                ["card1", "card2", "card3", "card4"]
                    .iter()
                    .map(|key| num_field(item, &[key]))
                    .filter(|card| *card > 0)
                    .collect()
            })
    };
    json!({
        "id": num_field(item, &["id"]),
        "itemId": num_field(item, &["itemId", "item_id"]),
        "itemName": text_field(item, &["itemName", "name", "item_name"], 120),
        "amount": num_field(item, &["amount", "qty", "quantity"]),
        "price": num_field(item, &["price", "priceZeny", "zeny"]),
        "currency": sanitize_currency(item),
        "segment": sanitize_segment(item),
        "refine": refine_of(item),
        "cards": cards,
        "sellerName": text_field(item, &["sellerName", "seller", "seller_name"], 64),
        "status": text_field(item, &["status"], 32),
        "expiresAt": text_field(item, &["expiresAt", "expires_at"], 40),
        "mine": bool_field(item, &["mine", "own", "isMine"]),
    })
}

fn sanitize_order(item: &Value) -> Value {
    json!({
        "id": num_field(item, &["id"]),
        "itemId": num_field(item, &["itemId", "item_id"]),
        "itemName": text_field(item, &["itemName", "name", "item_name"], 120),
        "amount": num_field(item, &["amount", "qty", "quantity"]),
        "price": num_field(item, &["price", "priceZeny", "zeny"]),
        "currency": sanitize_currency(item),
        "segment": sanitize_segment(item),
        "escrow": num_field(item, &["escrow"]),
        "buyerName": text_field(item, &["buyerName", "buyer", "buyer_name"], 64),
        "status": text_field(item, &["status"], 32),
        "expiresAt": text_field(item, &["expiresAt", "expires_at"], 40),
        "mine": bool_field(item, &["mine", "own", "isMine"]),
    })
}

fn sanitize_claim(item: &Value) -> Value {
    json!({
        "id": num_field(item, &["id"]),
        "kind": text_field(item, &["kind"], 32),
        "zeny": num_field(item, &["zeny"]),
        "itemId": num_field(item, &["itemId", "item_id"]),
        "itemName": text_field(item, &["itemName", "name", "item_name"], 120),
        "amount": num_field(item, &["amount", "qty", "quantity"]),
        "currency": sanitize_currency(item),
        "segment": sanitize_segment(item),
        "currencyAmount": num_field(item, &["currencyAmount", "currency_amount"]),
        "refine": refine_of(item),
        "cards": props_cards(item),
        "note": text_field(item, &["note"], 160),
        "createdAt": text_field(item, &["createdAt", "created_at"], 40),
    })
}

fn sanitize_history(item: &Value) -> Value {
    json!({
        "id": num_field(item, &["id"]),
        "kind": text_field(item, &["kind"], 32),
        "itemId": num_field(item, &["itemId", "item_id"]),
        "itemName": text_field(item, &["itemName", "name", "item_name"], 120),
        "amount": num_field(item, &["amount", "qty", "quantity"]),
        "price": num_field(item, &["price", "priceZeny", "zeny"]),
        "currency": sanitize_currency(item),
        "segment": sanitize_segment(item),
        "counterpart": text_field(item, &["counterpart", "counterpartName"], 64),
        "createdAt": text_field(item, &["createdAt", "created_at"], 40),
    })
}

fn sanitize_character(item: &Value) -> Value {
    json!({
        "id": num_field(item, &["id", "charId", "characterId", "char_id"]),
        "name": text_field(item, &["name"], 64),
        "baseLevel": num_field(item, &["baseLevel", "base_level"]),
        "jobLevel": num_field(item, &["jobLevel", "job_level"]),
        "zeny": if item.get("zeny").is_some() { json!(num_field(item, &["zeny"])) } else { Value::Null },
        "map": text_field(item, &["map", "lastMap", "last_map"], 64),
        "online": bool_field(item, &["online"]),
    })
}

pub fn sanitize_tab(tab: &str, realm: &str, raw: &Value) -> Value {
    let mut out = json!({ "realm": realm, "tab": tab });
    match tab {
        "browse" => {
            out["listings"] = json!(rows(raw, &["listings", "items", "results"])
                .iter()
                .map(sanitize_listing)
                .collect::<Vec<_>>());
        }
        "orders" => {
            out["orders"] = json!(rows(raw, &["orders", "buyOrders", "items", "results"])
                .iter()
                .map(sanitize_order)
                .collect::<Vec<_>>());
        }
        "mine" => {
            out["listings"] = json!(rows(raw, &["listings"])
                .iter()
                .map(sanitize_listing)
                .collect::<Vec<_>>());
            out["orders"] = json!(rows(raw, &["orders", "buyOrders"])
                .iter()
                .map(sanitize_order)
                .collect::<Vec<_>>());
        }
        "claims" => {
            out["claims"] = json!(rows(raw, &["claims", "items", "results"])
                .iter()
                .map(sanitize_claim)
                .collect::<Vec<_>>());
        }
        "history" => {
            out["history"] = json!(rows(raw, &["history", "entries", "items", "results"])
                .iter()
                .map(sanitize_history)
                .collect::<Vec<_>>());
        }
        "characters" => {
            out["characters"] = json!(rows(raw, &["characters"])
                .iter()
                .map(sanitize_character)
                .collect::<Vec<_>>());
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_tabs_and_realms_reach_the_api() {
        assert_eq!(tab_path("browse"), Some("/api/ah/listings"));
        assert_eq!(tab_path("claims"), Some("/api/ah/claims"));
        assert_eq!(tab_path("characters"), Some("/api/ah/characters"));
        assert_eq!(tab_path("../../etc"), None);
        assert!(valid_realm("pure"));
        assert!(!valid_realm("pure/../admin"));
        assert!(!valid_realm(""));
    }

    #[test]
    fn listings_are_capped_stripped_and_alias_tolerant() {
        let raw = json!({"listings": [{
            "id": 7, "item_id": 501, "name": "Red Potion", "qty": 10,
            "price": 250, "refine": 0, "card1": 4001, "seller": "Ada",
            "expires_at": "2027-01-03", "mine": true, "secret": "nope"
        }]});
        let clean = sanitize_tab("browse", "pure", &raw);
        let listing = &clean["listings"][0];
        assert_eq!(listing["itemName"], "Red Potion");
        assert_eq!(listing["amount"], 10);
        assert_eq!(listing["cards"], json!([4001]));
        assert_eq!(listing["mine"], true);
        assert!(listing.get("secret").is_none());

        let many = json!({"orders": (0..150).map(|id| json!({"id": id})).collect::<Vec<_>>()});
        assert_eq!(
            sanitize_tab("orders", "swift", &many)["orders"]
                .as_array()
                .unwrap()
                .len(),
            100
        );
    }

    #[test]
    fn characters_without_id_or_zeny_stay_honestly_unusable() {
        let raw = json!({"characters": [{"name": "Ada", "baseLevel": 99}]});
        let clean = sanitize_tab("characters", "pure", &raw);
        assert_eq!(clean["characters"][0]["id"], 0);
        assert!(clean["characters"][0]["zeny"].is_null());

        // Live API shape: charId + zeny + online.
        let raw = json!({"characters": [{
            "charId": 150001, "name": "Ada", "baseLevel": 99,
            "jobLevel": 50, "map": "prontera", "online": true, "zeny": 12345
        }]});
        let clean = sanitize_tab("characters", "swift", &raw);
        assert_eq!(clean["characters"][0]["id"], 150001);
        assert_eq!(clean["characters"][0]["zeny"], 12345);
        assert_eq!(clean["characters"][0]["online"], true);
    }

    #[test]
    fn actions_match_the_live_api_contract_exactly() {
        let (path, body) = action_request(
            "storm",
            "buy",
            &json!({"id": 7, "charId": 150001, "quantity": 3}),
        )
        .unwrap();
        assert_eq!(path, "/api/ah/listings/7/buy?realm=storm");
        assert_eq!(body, json!({"charId": 150001, "quantity": 3}));

        let (path, body) = action_request("pure", "cancel_listing", &json!({"id": 7})).unwrap();
        assert_eq!(path, "/api/ah/listings/7/cancel?realm=pure");
        assert_eq!(body, json!({}));

        let (path, body) = action_request("swift", "cancel_order", &json!({"id": 9})).unwrap();
        assert_eq!(path, "/api/ah/orders/9/cancel?realm=swift");
        assert_eq!(body, json!({}));

        // No create-order / collect-claim endpoint exists: both
        // are in game only and must be refused, never faked.
        for action in ["create_order", "collect_claim"] {
            let err = action_request("pure", action, &json!({"id": 1})).unwrap_err();
            assert!(err.to_string().contains("in game only"), "{action}: {err}");
        }
    }

    #[test]
    fn live_api_shapes_are_sanitized_with_nested_props() {
        let raw = json!({"realm": "pure", "total": 1, "items": [{
            "id": 7, "mine": false, "sellerName": "Ada", "itemId": 501,
            "amount": 10, "price": 250, "status": "active",
            "props": {"refine": 7, "cards": [4001, 0], "grade": 0},
            "expiresAt": "2027-01-03T00:00:00Z", "secret": "nope"
        }]});
        let clean = sanitize_tab("browse", "pure", &raw);
        let listing = &clean["listings"][0];
        assert_eq!(listing["refine"], 7);
        assert_eq!(listing["cards"], json!([4001]));
        assert_eq!(listing["itemName"], "");
        assert!(listing.get("secret").is_none());

        let raw = json!({"items": [{
            "id": 3, "kind": "item", "zeny": 0, "itemId": 501, "amount": 2,
            "props": {"refine": 4, "cards": [4002]},
            "note": "Auction House purchase (website)",
            "createdAt": "2026-12-27T00:00:00Z"
        }], "collectInGame": "@ah claims"});
        let clean = sanitize_tab("claims", "pure", &raw);
        assert_eq!(clean["claims"][0]["refine"], 4);
        assert_eq!(clean["claims"][0]["cards"], json!([4002]));
    }

    #[test]
    fn multi_unit_rows_are_sanitized_and_gated() {
        // Barter, episode, Blessings, credits and cosmetics all
        // pass through; only zeny is web-buyable.
        let raw = json!({"items": [
            {"id": 1, "itemId": 501, "amount": 2, "price": 3,
             "currency": {"id": "barter", "kind": "barter",
                          "label": "Item #123", "itemId": 123,
                          "webBuy": true},
             "segment": "standard"},
            {"id": 2, "itemId": 502, "amount": 1, "price": 10,
             "currency": {"id": "episode-coin-17", "label": "Episode Coin 17"}},
            {"id": 3, "itemId": 503, "amount": 1, "price": 5,
             "currency": {"id": "blessings", "kind": "blessing", "label": "Blessings"}},
            {"id": 4, "itemId": 504, "amount": 1, "price": 50,
             "currency": {"id": "credits", "kind": "credit",
                          "label": "Credits (earned in game)"},
             "segment": "cosmetic"},
            {"id": 5, "itemId": 505, "amount": 1, "price": 1000},
        ]});
        let clean = sanitize_tab("browse", "pure", &raw);
        let rows = clean["listings"].as_array().unwrap();
        assert_eq!(rows[0]["currency"]["id"], "item:123");
        assert_eq!(rows[0]["currency"]["itemId"], 123);
        // A payload claiming webBuy for barter is not believed.
        assert_eq!(rows[0]["currency"]["webBuy"], false);
        assert_eq!(rows[1]["currency"]["kind"], "episode_coin");
        assert_eq!(rows[2]["currency"]["kind"], "blessing");
        assert_eq!(rows[3]["segment"], "cosmetic");
        assert_eq!(rows[4]["currency"]["id"], "zeny");
        assert_eq!(rows[4]["currency"]["webBuy"], true);

        assert_eq!(valid_currency("blessings").as_deref(), Some("blessings"));
        assert_eq!(valid_currency("item:123").as_deref(), Some("item:123"));
        assert_eq!(valid_currency("all"), None);
        assert_eq!(valid_currency("item:0"), None);
        assert_eq!(valid_currency("x&admin=1"), None);

        // Non-zeny buy / buy-order cancel are refused in Rust;
        // listing cancel stays allowed for every unit.
        for (action, params) in [
            (
                "buy",
                json!({"id": 1, "charId": 2, "quantity": 1, "currency": "credits"}),
            ),
            ("cancel_order", json!({"id": 1, "currency": "item:123"})),
        ] {
            let err = action_request("pure", action, &params).unwrap_err();
            assert!(err.to_string().contains("in game"), "{action}: {err}");
        }
        assert!(action_request(
            "pure",
            "cancel_listing",
            &json!({"id": 1, "currency": "blessings"})
        )
        .is_ok());
    }

    #[test]
    fn search_query_is_encoded_and_capped() {
        assert_eq!(encode_query("red potion&x=1"), "red+potion%26x%3D1");
        assert!(encode_query(&"a".repeat(200)).len() <= 64);
    }
}
