//! Friheim launcher self-update (BLL + DML adapter).
//!
//! The Flatpak bundle is a stable bootstrap. The actual launcher payload
//! (rpatchur + friheim-fetch-data + mkpatch) lives in the app data dir:
//!
//!   launcher-payload/
//!     current                  -> text file with the active version
//!     previous                 -> text file with the rollback version
//!     update-status.json       -> last check result for the UI
//!     versions/<version>/...   -> verified payload binaries
//!
//! On every start the bootstrap wrapper runs `--self-update` before the
//! GUI. A newer payload is accepted only from an Ed25519-signed release
//! manifest, every artifact is pinned by size + SHA-256 (minimum hash;
//! legacy weak hashes are never proof), staged beside the live payload,
//! health-checked, and only then switched in by atomically replacing the
//! `current` file. Any failure keeps (or restores) the previous payload.
//! Updates never run while the game client is running.

use anyhow::{bail, Context, Result};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::patcher::retrieve_patcher_configuration;

pub const PAYLOAD_DIR: &str = "launcher-payload";
const ARTIFACTS: [&str; 3] = ["rpatchur", "friheim-fetch-data", "mkpatch"];
const MAX_ARTIFACT_SIZE: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseManifest {
    #[allow(dead_code)] // release name, shown in future UI
    pub name: String,
    pub version: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    pub min_bootstrap_version: String,
    pub artifacts: Vec<ReleaseArtifact>,
}

fn default_channel() -> String {
    "stable".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseArtifact {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatus {
    pub state: String,
    #[serde(rename = "currentVersion")]
    pub current_version: String,
    #[serde(rename = "availableVersion", skip_serializing_if = "Option::is_none")]
    pub available_version: Option<String>,
    pub message: String,
    #[serde(rename = "checkedAtUnix")]
    pub checked_at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Version(Vec<u64>);

fn parse_version(text: &str) -> Result<Version> {
    let mut parts = Vec::new();
    for part in text.trim().split('.') {
        anyhow::ensure!(
            !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()),
            "invalid version {text:?}"
        );
        parts.push(part.parse::<u64>().context("invalid version number")?);
    }
    anyhow::ensure!((2..=4).contains(&parts.len()), "invalid version {text:?}");
    while parts.len() < 3 {
        parts.push(0);
    }
    Ok(Version(parts))
}

fn version_cmp(a: &str, b: &str) -> Result<Ordering> {
    Ok(parse_version(a)?.cmp(&parse_version(b)?))
}

fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let text = text.trim();
    anyhow::ensure!(text.len() % 2 == 0, "hex string must have even length");
    (0..text.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&text[i..i + 2], 16)
                .with_context(|| format!("invalid hex at byte {}", i / 2))
        })
        .collect()
}

pub fn verify_release_manifest(
    manifest_bytes: &[u8],
    signature_hex: &str,
    pubkey_hex: &str,
) -> Result<ReleaseManifest> {
    let key_bytes: [u8; 32] = hex_decode(pubkey_hex)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("self-update public key must be 32 bytes"))?;
    let sig_bytes: [u8; 64] = hex_decode(signature_hex)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("self-update signature must be 64 bytes"))?;
    let key = VerifyingKey::from_bytes(&key_bytes).context("invalid self-update public key")?;
    key.verify(manifest_bytes, &Signature::from_bytes(&sig_bytes))
        .context("launcher release manifest signature verification FAILED")?;
    let manifest: ReleaseManifest =
        serde_json::from_slice(manifest_bytes).context("invalid launcher release manifest")?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn url_allowed(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    // Plain HTTP is a local-test exception only (loopback). Production
    // release manifests and artifacts must be HTTPS (TLS 1.3 hop).
    url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://127.0.0.1/")
        || url.starts_with("http://[::1]:")
        || url.starts_with("http://[::1]/")
}

fn validate_manifest(manifest: &ReleaseManifest) -> Result<()> {
    parse_version(&manifest.version)?;
    parse_version(&manifest.min_bootstrap_version)?;
    anyhow::ensure!(
        manifest.channel == "stable" || manifest.channel == "beta",
        "unknown release channel {:?}",
        manifest.channel
    );
    anyhow::ensure!(
        manifest.artifacts.len() == ARTIFACTS.len(),
        "release manifest must pin exactly {} artifacts",
        ARTIFACTS.len()
    );
    for expected in ARTIFACTS {
        let artifact = manifest
            .artifacts
            .iter()
            .find(|a| a.name == expected)
            .with_context(|| format!("release manifest is missing artifact {expected}"))?;
        anyhow::ensure!(
            artifact.size > 0 && artifact.size <= MAX_ARTIFACT_SIZE,
            "artifact {expected} has an implausible size"
        );
        anyhow::ensure!(
            artifact.sha256.len() == 64 && artifact.sha256.chars().all(|c| c.is_ascii_hexdigit()),
            "artifact {expected} sha256 must be 64 hex chars (SHA-256 minimum)"
        );
        anyhow::ensure!(
            url_allowed(&artifact.url),
            "artifact {expected} URL must be HTTPS (loopback HTTP is local-test only)"
        );
    }
    Ok(())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_status(payload_root: &Path, status: &UpdateStatus) {
    let _ = fs::create_dir_all(payload_root);
    if let Ok(text) = serde_json::to_string_pretty(status) {
        let tmp = payload_root.join("update-status.json.tmp");
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(&tmp, payload_root.join("update-status.json"));
        }
    }
    println!(
        "launcher self-update: {} (current {}, {})",
        status.state, status.current_version, status.message
    );
}

fn read_version_file(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| parse_version(s).is_ok())
}

fn write_version_file_atomic(path: &Path, version: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, format!("{version}\n"))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn game_is_running(data_dir: &Path) -> bool {
    // Play records the client PID; a stale file is ignored unless that
    // PID still belongs to the game client.
    let Ok(text) = fs::read_to_string(data_dir.join(".friheim-game.pid")) else {
        return false;
    };
    let Ok(pid) = text.trim().parse::<u32>() else {
        return false;
    };
    #[cfg(target_os = "linux")]
    {
        if let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) {
            let cmdline = String::from_utf8_lossy(&cmdline);
            return cmdline.contains("rustnarok-client");
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn health_check(binary: &Path, expected_version: &str) -> Result<()> {
    let mut child = Command::new(binary)
        .args(["--self-test", "--expected-version", expected_version])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting health check {}", binary.display()))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait()? {
            Some(status) => {
                anyhow::ensure!(
                    status.success(),
                    "health check failed with {status} for {}",
                    binary.display()
                );
                return Ok(());
            }
            None if std::time::Instant::now() > deadline => {
                let _ = child.kill();
                bail!("health check timed out for {}", binary.display());
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

async fn download_verified(
    client: &reqwest::Client,
    artifact: &ReleaseArtifact,
    destination: &Path,
) -> Result<()> {
    let response = client
        .get(&artifact.url)
        .send()
        .await
        .with_context(|| format!("downloading {}", artifact.name))?
        .error_for_status()
        .with_context(|| format!("downloading {}", artifact.name))?;
    let bytes = response
        .bytes()
        .await
        .with_context(|| format!("reading {}", artifact.name))?;
    anyhow::ensure!(
        bytes.len() as u64 == artifact.size,
        "artifact {} size mismatch: manifest {}, downloaded {}",
        artifact.name,
        artifact.size,
        bytes.len()
    );
    let actual = format!("{:x}", Sha256::digest(&bytes));
    anyhow::ensure!(
        actual.eq_ignore_ascii_case(&artifact.sha256),
        "artifact {} SHA-256 mismatch",
        artifact.name
    );
    fs::write(destination, &bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(destination, fs::Permissions::from_mode(0o755))?;
    }
    anyhow::ensure!(
        sha256_file(destination)?.eq_ignore_ascii_case(&artifact.sha256),
        "artifact {} SHA-256 mismatch after staging",
        artifact.name
    );
    Ok(())
}

fn prune_payloads(payload_root: &Path, keep: &[Option<String>]) {
    let versions = payload_root.join("versions");
    let Ok(entries) = fs::read_dir(&versions) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if keep.iter().flatten().any(|v| v == &name) {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

/// Entry point for `--self-update`. Always leaves a runnable launcher:
/// errors are reported in the status file and the previous payload (or
/// the bundled bootstrap payload) stays active.
pub async fn run_self_update(data_dir: &Path, current_version: &str) -> Result<UpdateStatus> {
    let payload_root = data_dir.join(PAYLOAD_DIR);
    fs::create_dir_all(payload_root.join("versions"))?;
    let status = |state: &str, available: Option<String>, message: String| UpdateStatus {
        state: state.to_string(),
        current_version: current_version.to_string(),
        available_version: available,
        message,
        checked_at_unix: now_unix(),
    };

    if game_is_running(data_dir) {
        let s = status(
            "deferred",
            None,
            "Game is running; launcher update deferred.".to_string(),
        );
        write_status(&payload_root, &s);
        return Ok(s);
    }

    let config = retrieve_patcher_configuration(Some(data_dir.join("rpatchur.yml")))
        .context("reading launcher configuration for self-update")?;
    let (Some(manifest_url), Some(pubkey)) = (
        config.web.self_update_url.clone(),
        config.web.self_update_pubkey.clone(),
    ) else {
        let s = status(
            "disabled",
            None,
            "Launcher auto-update is not configured.".to_string(),
        );
        write_status(&payload_root, &s);
        return Ok(s);
    };
    anyhow::ensure!(
        url_allowed(&manifest_url),
        "self-update manifest URL must be HTTPS (loopback HTTP is local-test only)"
    );

    // One updater at a time; a stale lock (>10 min) is reclaimed.
    let lock_path = payload_root.join("update.lock");
    if let Ok(meta) = fs::metadata(&lock_path) {
        let stale = meta
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|age| age > Duration::from_secs(600))
            .unwrap_or(true);
        if stale {
            let _ = fs::remove_file(&lock_path);
        }
    }
    let lock = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path);
    if lock.is_err() {
        let s = status(
            "deferred",
            None,
            "Another launcher update check is already running.".to_string(),
        );
        write_status(&payload_root, &s);
        return Ok(s);
    }
    let _lock_guard = scopeguard::guard(lock_path.clone(), |p| {
        let _ = fs::remove_file(p);
    });

    let result = check_and_apply(
        data_dir,
        &payload_root,
        current_version,
        &manifest_url,
        &pubkey,
    )
    .await;
    match result {
        Ok(s) => {
            write_status(&payload_root, &s);
            Ok(s)
        }
        Err(error) => {
            // Rollback: the active payload pointer is only switched after
            // a verified, health-checked staging install, so reaching
            // here means the previous payload is still the active one.
            let s = status(
                "rolled-back",
                None,
                format!("Launcher update failed; previous version kept. {error:#}"),
            );
            write_status(&payload_root, &s);
            Ok(s)
        }
    }
}

async fn check_and_apply(
    _data_dir: &Path,
    payload_root: &Path,
    current_version: &str,
    manifest_url: &str,
    pubkey: &str,
) -> Result<UpdateStatus> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()?;
    let manifest_bytes = client
        .get(manifest_url)
        .send()
        .await
        .context("fetching launcher release manifest")?
        .error_for_status()
        .context("fetching launcher release manifest")?
        .bytes()
        .await?;
    let signature = client
        .get(format!("{manifest_url}.sig"))
        .send()
        .await
        .context("fetching launcher release signature")?
        .error_for_status()
        .context("fetching launcher release signature")?
        .text()
        .await?;
    let manifest = verify_release_manifest(&manifest_bytes, &signature, pubkey)?;

    let bootstrap_version = std::env::var("FRIHEIM_BOOTSTRAP_VERSION")
        .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string());
    anyhow::ensure!(
        version_cmp(&bootstrap_version, &manifest.min_bootstrap_version)? != Ordering::Less,
        "launcher {} needs bootstrap {} or newer; reinstall the launcher once",
        manifest.version,
        manifest.min_bootstrap_version
    );

    if version_cmp(&manifest.version, current_version)? != Ordering::Greater {
        return Ok(UpdateStatus {
            state: "up-to-date".to_string(),
            current_version: current_version.to_string(),
            available_version: Some(manifest.version.clone()),
            message: format!("Launcher {} is up to date.", current_version),
            checked_at_unix: now_unix(),
        });
    }

    // Stage beside the live payload, verify, health-check, then switch.
    let versions_dir = payload_root.join("versions");
    let staging = versions_dir.join(format!(
        ".staging-{}-{}",
        manifest.version,
        std::process::id()
    ));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    let staged = async {
        for artifact in &manifest.artifacts {
            download_verified(&client, artifact, &staging.join(&artifact.name)).await?;
        }
        health_check(&staging.join("rpatchur"), &manifest.version)
    }
    .await;
    if let Err(error) = staged {
        let _ = fs::remove_dir_all(&staging);
        return Err(error.context("staged launcher payload rejected"));
    }

    let target = versions_dir.join(&manifest.version);
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    fs::rename(&staging, &target)?;

    let previous = read_version_file(&payload_root.join("current"))
        .or_else(|| Some(current_version.to_string()));
    if let Some(previous) = &previous {
        write_version_file_atomic(&payload_root.join("previous"), previous)?;
    }
    write_version_file_atomic(&payload_root.join("current"), &manifest.version)?;

    // Post-switch health check; restore the previous payload on failure.
    if let Err(error) = health_check(&target.join("rpatchur"), &manifest.version) {
        if let Some(previous) = &previous {
            let _ = write_version_file_atomic(&payload_root.join("current"), previous);
        }
        return Err(error.context("new launcher payload failed after switch; rolled back"));
    }

    prune_payloads(
        payload_root,
        &[Some(manifest.version.clone()), previous.clone()],
    );
    Ok(UpdateStatus {
        state: "updated".to_string(),
        current_version: manifest.version.clone(),
        available_version: Some(manifest.version.clone()),
        message: format!(
            "Launcher updated from {} to {}.",
            current_version, manifest.version
        ),
        checked_at_unix: now_unix(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ordering() {
        assert_eq!(version_cmp("0.4.1", "0.4.0").unwrap(), Ordering::Greater);
        assert_eq!(version_cmp("0.4.0", "0.4.0").unwrap(), Ordering::Equal);
        assert_eq!(version_cmp("1.0", "0.9.9").unwrap(), Ordering::Greater);
        assert!(parse_version("0.4.x").is_err());
        assert!(parse_version("../etc").is_err());
    }

    #[test]
    fn manifest_validation_rejects_weak_or_unsafe_pins() {
        let artifact = |name: &str, url: &str, sha: String| ReleaseArtifact {
            name: name.to_string(),
            url: url.to_string(),
            size: 10,
            sha256: sha,
        };
        let good = "a".repeat(64);
        let manifest = ReleaseManifest {
            name: "Friheim Launcher".to_string(),
            version: "0.4.1".to_string(),
            channel: "stable".to_string(),
            min_bootstrap_version: "0.4.0".to_string(),
            artifacts: ARTIFACTS
                .iter()
                .map(|n| artifact(n, "https://example.invalid/x", good.clone()))
                .collect(),
        };
        assert!(validate_manifest(&manifest).is_ok());

        let mut weak = manifest.clone();
        weak.artifacts[0].sha256 = "a".repeat(32);
        assert!(validate_manifest(&weak).is_err());

        let mut plain_http = manifest.clone();
        plain_http.artifacts[0].url = "http://example.invalid/x".to_string();
        assert!(validate_manifest(&plain_http).is_err());
    }

    #[test]
    fn bad_signature_is_rejected() {
        assert!(verify_release_manifest(b"{}", &"00".repeat(64), &"00".repeat(32)).is_err());
    }
}
