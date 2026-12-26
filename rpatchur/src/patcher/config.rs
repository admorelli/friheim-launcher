use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use super::get_patcher_name;
use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Deserialize, Clone)]
pub struct PatcherConfiguration {
    pub window: WindowConfiguration,
    pub play: PlayConfiguration,
    pub setup: SetupConfiguration,
    pub web: WebConfiguration,
    pub client: ClientConfiguration,
    pub patching: PatchingConfiguration,
}

#[derive(Deserialize, Clone)]
pub struct WindowConfiguration {
    pub title: String,
    pub width: i32,
    pub height: i32,
    pub resizable: bool,
}

#[derive(Deserialize, Clone)]
pub struct PlayConfiguration {
    pub path: String,
    pub arguments: Vec<String>,
    // Legacy `exit_on_success` is ignored: Play hides the launcher
    // while the game runs and restores it when the client exits.
}

#[derive(Deserialize, Clone)]
pub struct SetupConfiguration {
    pub path: String,
    pub arguments: Vec<String>,
    pub exit_on_success: Option<bool>,
}

#[derive(Deserialize, Clone)]
pub struct WebConfiguration {
    pub index_url: String, // URL of the index file implementing the UI
    /// Friheim API base URL for launcher account sign-in. HTTPS in
    /// production; loopback HTTP only for local test stacks.
    #[serde(default)]
    pub api_url: Option<String>,
    /// Global account API (Allan, 2026-12-25): one sign-in for every
    /// realm; the realm is chosen after sign-in, before the game
    /// ticket. Defaults to the Pure realm's api_url, then api_url.
    #[serde(default)]
    pub global_api_url: Option<String>,
    /// Friheim realms selectable in the single launcher (Pure/Swift/
    /// Storm). One launcher, one client, one global account;
    /// characters, economy and rates are isolated per realm. Empty
    /// falls back to api_url.
    #[serde(default)]
    pub realms: Vec<RealmConfiguration>,
    /// Friheim TLS gateway endpoints + certificate pin, shared by
    /// every realm. Absent on older configs: the local stack then
    /// uses the built-in local gateway defaults, production stays
    /// plaintext development (see `resolve_gateway`).
    #[serde(default)]
    pub gateway: Option<GatewayConfiguration>,
    /// Signed launcher release manifest for self-update. HTTPS in
    /// production; loopback HTTP only for local test stacks.
    #[serde(default)]
    pub self_update_url: Option<String>,
    /// Pinned Ed25519 public key (hex) for the release manifest.
    #[serde(default)]
    pub self_update_pubkey: Option<String>,
    pub preferred_patch_server: Option<String>, // Name of the patch server to use in priority
    pub patch_servers: Vec<PatchServerInfo>,
}

#[derive(Deserialize, Clone)]
pub struct RealmConfiguration {
    pub id: String,
    pub name: String,
    /// Human rate label, e.g. "3x EXP \u00b7 2x drops \u00b7 1x cards".
    #[serde(default)]
    pub rates: String,
    pub api_url: String,
    /// Legacy plaintext login server, "host:port", kept for config
    /// compatibility and local development. In gateway mode the
    /// client ignores it and dials the gateway login port instead;
    /// it is never a production backend address.
    pub login_server: String,
}

/// Friheim TLS gateway: the only game-facing route in production.
/// One gateway serves every realm (the realm id travels inside TLS),
/// so this sits on `web`, not per realm. `login`/`char`/`map` are the
/// three gateway ports as "host:port"; `pin` is the SHA-256 hex of
/// the gateway certificate DER, comma-separated while a rotation
/// carries current + next. Realm backend addresses are never carried
/// here. Absent on the local stack means the built-in local gateway
/// defaults (older configs copied before the gateway existed keep
/// working with no environment variable); absent in production
/// means plaintext development through each realm's legacy
/// `login_server` (see `resolve_gateway`).
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GatewayConfiguration {
    pub login: String,
    #[serde(rename = "char")]
    pub char_endpoint: String,
    pub map: String,
    pub pin: String,
}

/// SHA-256 pin of the Friheim local-stack gateway certificate, the
/// same pin the Flatpak config template carries. Built in so a
/// config copied before `web.gateway` existed migrates itself on
/// the local stack instead of dialing the removed direct backend
/// ports; `FRIHEIM_GATEWAY_PIN` overrides it for another local
/// gateway certificate. Never used outside the local stack.
pub const LOCAL_GATEWAY_PIN: &str =
    "08f10f83b9f24e03319ac78616e586de528b2a4e541cfe8fc01d346391ed7301";

impl GatewayConfiguration {
    /// Local stack gateway ports with the built-in local pin.
    pub fn local(pin: String) -> Self {
        Self {
            login: "127.0.0.1:16901".to_string(),
            char_endpoint: "127.0.0.1:16902".to_string(),
            map: "127.0.0.1:16903".to_string(),
            pin,
        }
    }

    /// Honest configuration errors, checked before Play mints the
    /// single-use game ticket: a broken gateway config must fail
    /// closed here, never fall back to a plaintext backend.
    pub fn validate(&self) -> Result<(), String> {
        for (name, endpoint) in [
            ("login", &self.login),
            ("char", &self.char_endpoint),
            ("map", &self.map),
        ] {
            let valid = endpoint.rsplit_once(':').is_some_and(|(host, port)| {
                !host.is_empty()
                    && !host.chars().any(char::is_whitespace)
                    && port.parse::<u16>().is_ok_and(|port| port != 0)
            });
            if !valid {
                return Err(format!(
                    "Gateway {name} endpoint {endpoint:?} is not host:port. Fix web.gateway in the launcher configuration."
                ));
            }
        }
        let pins_valid = !self.pin.trim().is_empty()
            && self.pin.split(',').all(|pin| {
                let pin = pin.trim();
                pin.len() == 64 && pin.bytes().all(|byte| byte.is_ascii_hexdigit())
            });
        if !pins_valid {
            return Err(
                "Gateway pin must be the SHA-256 hex of the gateway certificate (64 hex characters, comma-separated during rotation). Fix web.gateway.pin in the launcher configuration."
                    .to_string(),
            );
        }
        Ok(())
    }

    /// Environment Play passes to the game client. Endpoints, pin and
    /// realm only: never the ticket, which keeps travelling by the
    /// 0600 ticket file.
    pub fn client_env(&self, realm_id: &str) -> Vec<(String, String)> {
        vec![
            ("FRIHEIM_GATEWAY_LOGIN".to_string(), self.login.clone()),
            (
                "FRIHEIM_GATEWAY_CHAR".to_string(),
                self.char_endpoint.clone(),
            ),
            ("FRIHEIM_GATEWAY_MAP".to_string(), self.map.clone()),
            ("FRIHEIM_GATEWAY_PIN".to_string(), self.pin.clone()),
            ("FRIHEIM_REALM".to_string(), realm_id.to_string()),
        ]
    }
}

/// Which gateway Play uses, if any. A configured `web.gateway` wins
/// and must validate. On the local stack without one (a config
/// copied before the gateway existed), the built-in local gateway
/// defaults apply with no environment variable needed; the pin and
/// endpoints stay overridable by `FRIHEIM_GATEWAY_PIN` /
/// `FRIHEIM_GATEWAY_LOGIN`/`_CHAR`/`_MAP`. Production configs carry
/// `web.gateway` explicitly and get no defaults.
pub fn resolve_gateway(
    configured: Option<GatewayConfiguration>,
    local_stack: bool,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<GatewayConfiguration>, String> {
    if let Some(gateway) = configured {
        gateway.validate()?;
        return Ok(Some(gateway));
    }
    if !local_stack {
        return Ok(None);
    }
    let pin = env("FRIHEIM_GATEWAY_PIN")
        .filter(|pin| !pin.trim().is_empty())
        .unwrap_or_else(|| LOCAL_GATEWAY_PIN.to_string());
    let mut gateway = GatewayConfiguration::local(pin);
    if let Some(login) = env("FRIHEIM_GATEWAY_LOGIN").filter(|v| !v.trim().is_empty()) {
        gateway.login = login;
    }
    if let Some(char_endpoint) = env("FRIHEIM_GATEWAY_CHAR").filter(|v| !v.trim().is_empty()) {
        gateway.char_endpoint = char_endpoint;
    }
    if let Some(map) = env("FRIHEIM_GATEWAY_MAP").filter(|v| !v.trim().is_empty()) {
        gateway.map = map;
    }
    gateway.validate()?;
    Ok(Some(gateway))
}

#[derive(Deserialize, Clone)]
pub struct PatchServerInfo {
    pub name: String,      // Name of that identifies the patch server
    pub plist_url: String, // URL of the plist.txt file
    pub patch_url: String, // URL of the directory containing .thor files
}

#[derive(Deserialize, Clone)]
pub struct ClientConfiguration {
    pub default_grf_name: String, // GRF file to patch by default
}

#[derive(Deserialize, Clone)]
pub struct PatchingConfiguration {
    pub in_place: bool,        // In-place GRF patching
    pub check_integrity: bool, // Check THOR archives' integrity
    pub create_grf: bool,      // Create new GRFs if they don't exist
}

pub fn retrieve_patcher_configuration(
    config_file_path: Option<PathBuf>,
) -> Result<PatcherConfiguration> {
    let patcher_name = get_patcher_name()?;
    // Use given configuration path if present
    let config_file_path =
        config_file_path.unwrap_or_else(|| PathBuf::from(patcher_name).with_extension("yml"));
    // Read the YAML content of the file as an instance of `PatcherConfiguration`.
    parse_configuration(config_file_path)
}

fn parse_configuration(config_file_path: impl AsRef<Path>) -> Result<PatcherConfiguration> {
    let config_file = File::open(config_file_path)?;
    let config_reader = BufReader::new(config_file);
    serde_yaml::from_reader(config_reader).context("Invalid configuration")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const PIN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn parses_the_gateway_block() {
        let web: WebConfiguration = serde_yaml::from_str(&format!(
            "index_url: ''\ngateway:\n  login: gateway.example:16901\n  char: gateway.example:16902\n  map: gateway.example:16903\n  pin: {PIN}\npatch_servers: []\n"
        ))
        .unwrap();
        let gateway = web.gateway.unwrap();
        assert_eq!(gateway.login, "gateway.example:16901");
        assert_eq!(gateway.char_endpoint, "gateway.example:16902");
        assert_eq!(gateway.map, "gateway.example:16903");
        assert_eq!(gateway.pin, PIN);
        // Older configs without the block keep parsing.
        let web: WebConfiguration =
            serde_yaml::from_str("index_url: ''\npatch_servers: []\n").unwrap();
        assert!(web.gateway.is_none());
    }

    #[test]
    fn play_env_carries_endpoints_pin_and_realm() {
        let env = GatewayConfiguration::local(PIN.to_string()).client_env("storm");
        assert_eq!(
            env,
            vec![
                ("FRIHEIM_GATEWAY_LOGIN".into(), "127.0.0.1:16901".into()),
                ("FRIHEIM_GATEWAY_CHAR".into(), "127.0.0.1:16902".into()),
                ("FRIHEIM_GATEWAY_MAP".into(), "127.0.0.1:16903".into()),
                ("FRIHEIM_GATEWAY_PIN".into(), PIN.into()),
                ("FRIHEIM_REALM".into(), "storm".into()),
            ]
        );
    }

    #[test]
    fn local_stack_defaults_migrate_old_configs() {
        // Old config without web.gateway, no environment: built-in
        // local gateway defaults, no manual pin needed.
        let gateway = resolve_gateway(None, true, env_from(&[])).unwrap().unwrap();
        assert_eq!(
            gateway,
            GatewayConfiguration::local(LOCAL_GATEWAY_PIN.to_string())
        );
        // Environment pin overrides the built-in local pin.
        let gateway = resolve_gateway(None, true, env_from(&[("FRIHEIM_GATEWAY_PIN", PIN)]))
            .unwrap()
            .unwrap();
        assert_eq!(gateway, GatewayConfiguration::local(PIN.to_string()));
        // Production never gets local defaults from the environment.
        assert_eq!(
            resolve_gateway(None, false, env_from(&[("FRIHEIM_GATEWAY_PIN", PIN)])).unwrap(),
            None
        );
    }

    #[test]
    fn a_configured_gateway_must_validate() {
        let mut gateway = GatewayConfiguration::local("not-a-pin".to_string());
        assert!(resolve_gateway(Some(gateway.clone()), false, env_from(&[])).is_err());
        gateway.pin = format!("{PIN},{}", PIN.to_uppercase());
        assert!(resolve_gateway(Some(gateway), false, env_from(&[]))
            .unwrap()
            .is_some());
    }
}
