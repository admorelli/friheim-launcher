//! Launcher account session (Friheim).
//!
//! The launcher never stores the player's password. It sends it once
//! to the Friheim API over HTTPS (loopback HTTP only for local test
//! stacks), receives the panel session cookie, and keeps only that
//! short-lived session token in the launcher sandbox data directory
//! with owner-only permissions. Play still logs in inside the client
//! until a one-time ticket handoff exists; credentials are never
//! passed as process arguments or environment variables.

use std::fs;
use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

const SESSION_FILE: &str = ".friheim-session.json";

/// One global session for every realm (Allan, 2026-12-25): sign in
/// once, then pick Pure/Swift/Storm before Play mints the ticket.
/// The old per-realm session files are legacy; the Pure file was
/// already the global one, so existing sign-ins carry over.
fn session_file() -> PathBuf {
    PathBuf::from(SESSION_FILE)
}

fn legacy_session_files() -> Vec<PathBuf> {
    ["swift", "storm"]
        .iter()
        .map(|realm| PathBuf::from(format!(".friheim-session-{realm}.json")))
        .collect()
}
pub(crate) const COOKIE_NAME: &str = "friheim_panel";

#[derive(Serialize, Deserialize, Clone)]
pub struct LauncherSession {
    pub username: String,
    pub token: String,
}

pub fn validate_api_url(raw: &str) -> Result<String> {
    let url = url::Url::parse(raw.trim()).context("Invalid Friheim API URL")?;
    let host = url.host_str().unwrap_or_default();
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "::1");
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(anyhow!(
            "Friheim API URL must use HTTPS (HTTP is allowed only on loopback)"
        ));
    }
    if url.username() != "" || url.password().is_some() {
        return Err(anyhow!("Friheim API URL must not contain credentials"));
    }
    Ok(raw.trim().trim_end_matches('/').to_string())
}

pub fn load_session() -> Option<LauncherSession> {
    let text = fs::read_to_string(session_file()).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save_session(session: &LauncherSession) -> Result<()> {
    let text = serde_json::to_string(session)?;
    fs::write(session_file(), text).context("Could not store the launcher session")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(session_file(), fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn clear_session() {
    let _ = fs::remove_file(session_file());
    for legacy in legacy_session_files() {
        let _ = fs::remove_file(legacy);
    }
}

pub fn parse_session_cookie(set_cookie: &str) -> Option<String> {
    for part in set_cookie.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix(&format!("{COOKIE_NAME}=")) {
            if value.len() >= 20 {
                return Some(value.to_string());
            }
        }
    }
    None
}

pub(crate) fn api_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .context("Could not build the Friheim API client")
}

pub async fn login(api_url: &str, username: &str, password: &str) -> Result<LauncherSession> {
    let base = validate_api_url(api_url)?;
    let response = api_client()?
        .post(format!("{base}/api/auth/login"))
        .header("X-Friheim-Panel", "1")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "username": username, "password": password }).to_string())
        .send()
        .await
        .context("Account service unavailable")?;
    if !response.status().is_success() {
        return Err(anyhow!("Sign-in failed"));
    }
    session_from_response(response, username).await
}

/// Create the global Friheim account without SSO (Allan,
/// 2026-12-25): username, email and password go once to the global
/// account API (Argon2id there, never stored here) and the reply
/// session signs the launcher in immediately. API error messages
/// are relayed verbatim: closed registration, taken username and
/// the local captcha placeholder must read honestly, not as a
/// generic failure.
pub async fn register(
    api_url: &str,
    username: &str,
    email: &str,
    sex: &str,
    password: &str,
    elapsed_ms: u64,
) -> Result<LauncherSession> {
    let base = validate_api_url(api_url)?;
    let response = api_client()?
        .post(format!("{base}/api/register"))
        .header("X-Friheim-Panel", "1")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "username": username,
                "email": email,
                "sex": sex,
                "password": password,
                "acceptRules": true,
                "website": "",
                "elapsedMs": elapsed_ms,
            })
            .to_string(),
        )
        .send()
        .await
        .context("Account service unavailable")?;
    if !response.status().is_success() {
        let body: serde_json::Value = response
            .text()
            .await
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let message = body["message"]
            .as_str()
            .filter(|m| !m.is_empty() && m.len() <= 300)
            .unwrap_or("Registration failed. Try again later.");
        return Err(anyhow!("{message}"));
    }
    session_from_response(response, username).await
}

async fn session_from_response(
    response: reqwest::Response,
    fallback_username: &str,
) -> Result<LauncherSession> {
    let token = response
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(parse_session_cookie)
        .ok_or_else(|| anyhow!("Account service did not return a session"))?;
    let body: serde_json::Value = response
        .text()
        .await
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let username = body["username"]
        .as_str()
        .unwrap_or(fallback_username)
        .to_string();
    let session = LauncherSession { username, token };
    save_session(&session)?;
    Ok(session)
}

pub async fn current_account(api_url: &str) -> Option<LauncherSession> {
    let session = load_session()?;
    let base = validate_api_url(api_url).ok()?;
    let response = api_client()
        .ok()?
        .get(format!("{base}/api/me"))
        .header(
            reqwest::header::COOKIE,
            format!("{COOKIE_NAME}={}", session.token),
        )
        .send()
        .await
        .ok()?;
    if response.status().is_success() {
        Some(session)
    } else {
        clear_session();
        None
    }
}

pub async fn logout(api_url: &str) {
    if let Some(session) = load_session() {
        if let Ok(base) = validate_api_url(api_url) {
            if let Ok(client) = api_client() {
                let _ = client
                    .post(format!("{base}/api/auth/logout"))
                    .header("X-Friheim-Panel", "1")
                    .header(
                        reqwest::header::COOKIE,
                        format!("{COOKIE_NAME}={}", session.token),
                    )
                    .send()
                    .await;
            }
        }
    }
    clear_session();
}

/// Panel data for the launcher Panel view, from the global account
/// API with characters for the selected realm. The session token
/// stays in Rust; only the API JSON reaches the page. The Auction
/// House has its own view/module (`auction.rs`).
pub async fn panel_data(realm: &str, api_url: &str) -> Result<serde_json::Value> {
    let base = validate_api_url(api_url)?;
    let session = load_session().ok_or_else(|| anyhow!("Not signed in"))?;
    let client = api_client()?;
    let mut out = serde_json::json!({});
    let characters_path = format!("/api/me/characters?realm={realm}");
    for (key, path) in [
        ("me", "/api/me"),
        ("characters", characters_path.as_str()),
        ("credits", "/api/me/credits"),
    ] {
        let response = client
            .get(format!("{base}{path}"))
            .header(
                reqwest::header::COOKIE,
                format!("{COOKIE_NAME}={}", session.token),
            )
            .send()
            .await
            .context("Account service unavailable")?;
        if !response.status().is_success() {
            return Err(anyhow!("Panel data unavailable"));
        }
        let text = response.text().await.context("Panel data unavailable")?;
        let value: serde_json::Value =
            serde_json::from_str(&text).context("Panel data unavailable")?;
        out[key] = value;
    }
    Ok(out)
}

/// News/devlog for the launcher News view. Public API data: no
/// session is sent. Items are capped and stripped to the fields the
/// page renders, so a malformed payload can never flood the view;
/// the page escapes every field before inserting it.
pub async fn news(api_url: &str) -> Result<serde_json::Value> {
    let base = validate_api_url(api_url)?;
    let response = api_client()?
        .get(format!("{base}/api/news"))
        .send()
        .await
        .context("News unavailable")?;
    if !response.status().is_success() {
        return Err(anyhow!("News unavailable"));
    }
    let text = response.text().await.context("News unavailable")?;
    let value: serde_json::Value = serde_json::from_str(&text).context("News unavailable")?;
    Ok(sanitize_news(&value))
}

fn sanitize_news(value: &serde_json::Value) -> serde_json::Value {
    let items = value["items"].as_array().cloned().unwrap_or_default();
    let items: Vec<serde_json::Value> = items
        .iter()
        .filter_map(|item| {
            let title = item["title"].as_str()?.trim();
            if title.is_empty() {
                return None;
            }
            let field = |key: &str, max: usize| {
                item[key]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(max)
                    .collect::<String>()
            };
            Some(serde_json::json!({
                "date": field("date", 32),
                "tag": field("tag", 32),
                "title": title.chars().take(200).collect::<String>(),
                "body": field("body", 2000),
            }))
        })
        .take(50)
        .collect();
    serde_json::json!({ "items": items })
}

/// Public realm status for the launcher shell. No session is sent;
/// only the fields the page renders survive sanitisation, and a
/// failed probe is reported as unavailable, never invented online.
pub async fn realm_status(api_url: &str) -> Result<serde_json::Value> {
    let base = validate_api_url(api_url)?;
    let response = api_client()?
        .get(format!("{base}/api/status"))
        .send()
        .await
        .context("Realm status unavailable")?;
    if !response.status().is_success() {
        return Err(anyhow!("Realm status unavailable"));
    }
    let text = response.text().await.context("Realm status unavailable")?;
    let value: serde_json::Value =
        serde_json::from_str(&text).context("Realm status unavailable")?;
    Ok(sanitize_realm_status(&value))
}

fn sanitize_realm_status(value: &serde_json::Value) -> serde_json::Value {
    // Honest states only: a missing/non-boolean `online` stays null
    // (unknown) instead of collapsing into a false "offline", a
    // player count survives only for an online answer and never
    // negative, and a non-positive check time is unknown.
    let online = value["online"].as_bool();
    let players_online = match online {
        Some(true) => value["playersOnline"]
            .as_i64()
            .filter(|count| (0..=1_000_000).contains(count)),
        _ => None,
    };
    serde_json::json!({
        "online": online,
        "playersOnline": players_online,
        "checkedAtUnix": value["checkedAtUnix"].as_i64().filter(|at| *at > 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_url_requires_https_except_loopback() {
        assert!(validate_api_url("https://api.example.test").is_ok());
        assert!(validate_api_url("http://127.0.0.1:18773").is_ok());
        assert!(validate_api_url("http://api.example.test").is_err());
        assert!(validate_api_url("https://user:pass@api.example.test").is_err());
    }

    #[test]
    fn news_items_are_capped_and_stripped() {
        let raw = serde_json::json!({"items": [
            {"date": "2026-12-25", "tag": "devlog", "title": "Hello", "body": "World", "extra": 1},
            {"title": "  "},
            {"nope": true}
        ]});
        let clean = sanitize_news(&raw);
        let items = clean["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["title"], "Hello");
        assert!(items[0].get("extra").is_none());
        assert_eq!(
            sanitize_news(&serde_json::json!({}))["items"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn realm_status_is_sanitized() {
        let clean = sanitize_realm_status(&serde_json::json!({
            "online": true, "playersOnline": 12, "checkedAtUnix": 42,
            "databaseUrl": "must-not-leak"
        }));
        assert_eq!(clean["online"], true);
        assert_eq!(clean["playersOnline"], 12);
        assert!(clean.get("databaseUrl").is_none());
        // Missing online is unknown (null), never invented offline.
        assert!(sanitize_realm_status(&serde_json::json!({}))["online"].is_null());
        // A reported-offline realm carries no player count, even if
        // the payload contradicts itself.
        let offline = sanitize_realm_status(&serde_json::json!({
            "online": false, "playersOnline": 12, "checkedAtUnix": 42
        }));
        assert_eq!(offline["online"], false);
        assert!(offline["playersOnline"].is_null());
        // Negative counts and non-positive check times are dropped.
        let bogus = sanitize_realm_status(&serde_json::json!({
            "online": true, "playersOnline": -3, "checkedAtUnix": 0
        }));
        assert!(bogus["playersOnline"].is_null());
        assert!(bogus["checkedAtUnix"].is_null());
    }

    #[test]
    fn one_global_session_file_for_every_realm() {
        assert_eq!(session_file(), PathBuf::from(".friheim-session.json"));
        assert_eq!(legacy_session_files().len(), 2);
    }

    #[test]
    fn parses_only_the_panel_session_cookie() {
        assert_eq!(
            parse_session_cookie("friheim_panel=abcdefghijklmnopqrstuvwxyz; Path=/; HttpOnly"),
            Some("abcdefghijklmnopqrstuvwxyz".to_string())
        );
        assert_eq!(
            parse_session_cookie("other=abcdefghijklmnopqrstuvwxyz"),
            None
        );
        assert_eq!(parse_session_cookie("friheim_panel=short"), None);
    }
}

/// Ticket for the selected realm, minted by the global account API
/// inside that realm's database only.
pub async fn game_ticket(realm: &str, api_url: &str) -> Result<(String, String)> {
    let session = load_session().ok_or_else(|| anyhow!("Sign in first"))?;
    let base = validate_api_url(api_url)?;
    let response = api_client()?
        .post(format!("{base}/api/auth/game-ticket"))
        .header("X-Friheim-Panel", "1")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::COOKIE,
            format!("{COOKIE_NAME}={}", session.token),
        )
        .body(serde_json::json!({ "realm": realm }).to_string())
        .send()
        .await
        .context("Account service unavailable")?;
    if !response.status().is_success() {
        return Err(anyhow!("Could not get a game ticket. Sign in again."));
    }
    let body: serde_json::Value = response
        .text()
        .await
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let ticket = body["ticket"]
        .as_str()
        .filter(|ticket| ticket.len() >= 32)
        .ok_or_else(|| anyhow!("Account service did not return a game ticket"))?
        .to_string();
    Ok((session.username, ticket))
}
