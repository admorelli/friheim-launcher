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
const COOKIE_NAME: &str = "friheim_panel";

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

fn session_path() -> PathBuf {
    PathBuf::from(SESSION_FILE)
}

pub fn load_session() -> Option<LauncherSession> {
    let text = fs::read_to_string(session_path()).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save_session(session: &LauncherSession) -> Result<()> {
    let text = serde_json::to_string(session)?;
    fs::write(session_path(), text).context("Could not store the launcher session")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(session_path(), fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn clear_session() {
    let _ = fs::remove_file(session_path());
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

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .context("Could not build the Friheim API client")
}

pub async fn login(api_url: &str, username: &str, password: &str) -> Result<LauncherSession> {
    let base = validate_api_url(api_url)?;
    let response = client()?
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
        .unwrap_or(username)
        .to_string();
    let session = LauncherSession { username, token };
    save_session(&session)?;
    Ok(session)
}

pub async fn current_account(api_url: &str) -> Option<LauncherSession> {
    let session = load_session()?;
    let base = validate_api_url(api_url).ok()?;
    let response = client()
        .ok()?
        .get(format!("{base}/api/me"))
        .header(reqwest::header::COOKIE, format!("{COOKIE_NAME}={}", session.token))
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
            if let Ok(client) = client() {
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
    fn parses_only_the_panel_session_cookie() {
        assert_eq!(
            parse_session_cookie("friheim_panel=abcdefghijklmnopqrstuvwxyz; Path=/; HttpOnly"),
            Some("abcdefghijklmnopqrstuvwxyz".to_string())
        );
        assert_eq!(parse_session_cookie("other=abcdefghijklmnopqrstuvwxyz"), None);
        assert_eq!(parse_session_cookie("friheim_panel=short"), None);
    }
}

pub async fn game_ticket(api_url: &str) -> Result<(String, String)> {
    let session = load_session().ok_or_else(|| anyhow!("Sign in first"))?;
    let base = validate_api_url(api_url)?;
    let response = client()?
        .post(format!("{base}/api/auth/game-ticket"))
        .header("X-Friheim-Panel", "1")
        .header(reqwest::header::COOKIE, format!("{COOKIE_NAME}={}", session.token))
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
