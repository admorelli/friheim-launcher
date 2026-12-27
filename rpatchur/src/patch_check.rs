//! Periodic patch availability check (BLL + DML adapter).
//!
//! The launcher page asks for this check every 30 seconds while it is
//! idle. This module only reads and verifies metadata: it never
//! downloads or applies a patch. A changed fingerprint tells the UI to
//! run the existing full update flow, which re-verifies everything
//! before installing. The signed patch manifest is Ed25519-verified and
//! every client/data/patch pin in it must be SHA-256. The unsigned
//! plist must name exactly the patches pinned by that signed manifest.

use anyhow::{bail, Context, Result};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::time::Duration;
use url::Url;

use crate::patcher::PatcherConfiguration;

const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const MAX_PLIST_BYTES: usize = 1024 * 1024;
const MAX_SIGNATURE_BYTES: usize = 4096;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchCheck {
    pub fingerprint: String,
    pub manifest_version: String,
    pub patch_count: usize,
}

#[derive(Debug, Deserialize)]
struct SignedPatchManifest {
    name: String,
    version: String,
    #[serde(default)]
    client: Option<SignedFilePin>,
    #[serde(default)]
    game_data: Option<SignedFilePin>,
    #[serde(default)]
    patches: Vec<SignedPatchPin>,
}

#[derive(Debug, Deserialize)]
struct SignedFilePin {
    size: u64,
    sha256: String,
}

#[derive(Debug, Deserialize)]
struct SignedPatchPin {
    name: String,
    sha256: String,
}

/// Fetch and verify the signed manifest plus the first reachable patch
/// server's plist, returning a SHA-256 fingerprint of the verified
/// metadata. Any network, signature, pin or plist mismatch fails
/// closed as an unavailable check; the caller keeps the last verified
/// ready state and retries with backoff.
pub async fn check_for_patches(config: &PatcherConfiguration) -> Result<PatchCheck> {
    let (manifest_url, pubkey) =
        signed_manifest_config(config).context("signed patch manifest is not configured")?;
    ensure_url_allowed(&manifest_url)?;
    if config.web.patch_servers.is_empty() {
        bail!("no patch servers are configured");
    }

    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .context("building patch-check HTTP client")?;

    let manifest_bytes = fetch_limited(&client, &manifest_url, MAX_MANIFEST_BYTES)
        .await
        .context("downloading signed patch manifest")?;
    let signature_url = format!("{manifest_url}.sig");
    ensure_url_allowed(&signature_url)?;
    let signature = fetch_limited(&client, &signature_url, MAX_SIGNATURE_BYTES)
        .await
        .context("downloading patch manifest signature")?;
    let signature = String::from_utf8(signature.to_vec())
        .context("patch manifest signature is not UTF-8 hex")?;
    let manifest = verify_signed_manifest(&manifest_bytes, &signature, &pubkey)?;

    let mut last_error = None;
    for server in ordered_patch_servers(config) {
        match fetch_plist(&client, &server.plist_url).await {
            Ok(plist_bytes) => {
                let plist = std::str::from_utf8(&plist_bytes).context("patch list is not UTF-8")?;
                validate_plist_matches_manifest(plist, &manifest)?;
                return Ok(PatchCheck {
                    fingerprint: fingerprint(
                        &manifest_bytes,
                        &server.plist_url,
                        &server.patch_url,
                        &plist_bytes,
                    ),
                    manifest_version: manifest.version.clone(),
                    patch_count: manifest.patches.len(),
                });
            }
            Err(error) => {
                log::warn!("Patch check: '{}' unavailable: {error:#}", server.name);
                last_error = Some(error);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no patch server answered")))
}

fn signed_manifest_config(config: &PatcherConfiguration) -> Option<(String, String)> {
    let args = &config.setup.arguments;
    let value_after = |flag: &str| {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].clone())
            .filter(|value| !value.trim().is_empty())
    };
    Some((
        value_after("--patch-manifest-url")?,
        value_after("--patch-pubkey")?,
    ))
}

fn ordered_patch_servers(config: &PatcherConfiguration) -> Vec<crate::patcher::PatchServerInfo> {
    let mut servers = Vec::new();
    if let Some(preferred) = &config.web.preferred_patch_server {
        if let Some(server) = config
            .web
            .patch_servers
            .iter()
            .find(|server| &server.name == preferred)
        {
            servers.push(server.clone());
        }
    }
    for server in &config.web.patch_servers {
        if !servers
            .iter()
            .any(|known| known.plist_url == server.plist_url && known.patch_url == server.patch_url)
        {
            servers.push(server.clone());
        }
    }
    servers
}

async fn fetch_plist(client: &reqwest::Client, plist_url: &str) -> Result<Vec<u8>> {
    ensure_url_allowed(plist_url)?;
    fetch_limited(client, plist_url, MAX_PLIST_BYTES)
        .await
        .context("downloading patch list")
}

async fn fetch_limited(client: &reqwest::Client, url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let mut response = client
        .get(url)
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .header(reqwest::header::PRAGMA, "no-cache")
        .send()
        .await
        .with_context(|| format!("requesting {url}"))?
        .error_for_status()
        .with_context(|| format!("requesting {url}"))?;
    ensure_url_allowed(response.url().as_str())?;
    if let Some(length) = response.content_length() {
        anyhow::ensure!(
            length <= max_bytes as u64,
            "response from {url} is too large ({length} bytes)"
        );
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.context("reading response body")? {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= max_bytes,
            "response from {url} exceeds {max_bytes} bytes"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn verify_signed_manifest(
    manifest_bytes: &[u8],
    signature_hex: &str,
    pubkey_hex: &str,
) -> Result<SignedPatchManifest> {
    let key_bytes: [u8; 32] = hex_decode(pubkey_hex)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("patch public key must be 32 bytes"))?;
    let sig_bytes: [u8; 64] = hex_decode(signature_hex)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("patch signature must be 64 bytes"))?;
    let key = VerifyingKey::from_bytes(&key_bytes).context("invalid patch public key")?;
    key.verify(manifest_bytes, &Signature::from_bytes(&sig_bytes))
        .context("patch manifest signature verification FAILED")?;
    let manifest: SignedPatchManifest =
        serde_json::from_slice(manifest_bytes).context("invalid patch manifest JSON")?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn validate_manifest(manifest: &SignedPatchManifest) -> Result<()> {
    anyhow::ensure!(
        !manifest.name.trim().is_empty(),
        "patch manifest name is empty"
    );
    anyhow::ensure!(
        !manifest.version.trim().is_empty(),
        "patch manifest version is empty"
    );
    if let Some(client) = &manifest.client {
        validate_file_pin("client", client)?;
    }
    if let Some(game_data) = &manifest.game_data {
        validate_file_pin("game_data", game_data)?;
    }
    if let (Some(client), Some(game_data)) = (&manifest.client, &manifest.game_data) {
        // The official data archive is far larger than the client binary;
        // a smaller or identical game_data pin means the two pins were
        // swapped while publishing (2026-12-27) and must fail closed.
        anyhow::ensure!(
            game_data.size > client.size && !game_data.sha256.eq_ignore_ascii_case(&client.sha256),
            "game_data pin looks swapped with the client pin"
        );
    }
    let mut names = HashSet::new();
    for patch in &manifest.patches {
        anyhow::ensure!(
            is_plain_patch_name(&patch.name),
            "signed patch name {:?} is not a plain .thor file name",
            patch.name
        );
        anyhow::ensure!(
            names.insert(patch.name.as_str()),
            "signed patch manifest repeats {:?}",
            patch.name
        );
        validate_sha256(&format!("patch {}", patch.name), &patch.sha256)?;
    }
    Ok(())
}

fn validate_file_pin(label: &str, pin: &SignedFilePin) -> Result<()> {
    anyhow::ensure!(pin.size > 0, "{label} size must be positive");
    validate_sha256(label, &pin.sha256)
}

fn validate_sha256(label: &str, value: &str) -> Result<()> {
    anyhow::ensure!(
        value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit()),
        "{label} sha256 must be 64 hex chars (SHA-256 minimum)"
    );
    Ok(())
}

fn is_plain_patch_name(name: &str) -> bool {
    !name.is_empty()
        && name.ends_with(".thor")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

fn validate_plist_matches_manifest(plist: &str, manifest: &SignedPatchManifest) -> Result<()> {
    let entries = gruf::thor::patch_list_from_string(plist);
    let listed: Vec<&str> = entries
        .iter()
        .map(|entry| entry.file_name.as_str())
        .collect();
    let signed: Vec<&str> = manifest
        .patches
        .iter()
        .map(|patch| patch.name.as_str())
        .collect();
    anyhow::ensure!(
        listed == signed,
        "patch list does not match the signed patch manifest"
    );
    anyhow::ensure!(
        entries.windows(2).all(|pair| pair[0].index < pair[1].index),
        "patch list indexes must be strictly increasing"
    );
    Ok(())
}

fn fingerprint(
    manifest_bytes: &[u8],
    plist_url: &str,
    patch_url: &str,
    plist_bytes: &[u8],
) -> String {
    let mut hasher = Sha256::new();
    for part in [
        b"friheim-patch-check-v1".as_slice(),
        manifest_bytes,
        plist_url.as_bytes(),
        patch_url.as_bytes(),
        plist_bytes,
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    format!("{:x}", hasher.finalize())
}

fn ensure_url_allowed(url: &str) -> Result<()> {
    let parsed = Url::parse(url).with_context(|| format!("invalid URL {url:?}"))?;
    let host = parsed.host_str().unwrap_or_default();
    let loopback = matches!(host, "127.0.0.1" | "::1" | "localhost");
    anyhow::ensure!(
        parsed.scheme() == "https" || (parsed.scheme() == "http" && loopback),
        "patch-check URL must be HTTPS (loopback HTTP is local-test only): {url}"
    );
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn manifest_json() -> Vec<u8> {
        serde_json::json!({
            "name": "Friheim patch manifest",
            "version": "2026-12-25.8",
            "client": {"size": 123, "sha256": "a".repeat(64)},
            "game_data": {"size": 456, "sha256": "b".repeat(64)},
            "patches": [
                {"name": "friheim-overlay.thor", "sha256": "c".repeat(64)},
                {"name": "friheim-skin.thor", "sha256": "d".repeat(64)}
            ]
        })
        .to_string()
        .into_bytes()
    }

    fn signed_manifest() -> SignedPatchManifest {
        let bytes = manifest_json();
        let signing_key = SigningKey::from_bytes(&[7; 32]);
        let signature = signing_key.sign(&bytes);
        verify_signed_manifest(
            &bytes,
            &hex_encode(&signature.to_bytes()),
            &hex_encode(signing_key.verifying_key().as_bytes()),
        )
        .expect("valid signed manifest")
    }

    fn hex_encode(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn signed_manifest_and_plist_must_agree() {
        let manifest = signed_manifest();
        validate_plist_matches_manifest("1 friheim-overlay.thor\n2 friheim-skin.thor\n", &manifest)
            .expect("matching plist");
        assert!(validate_plist_matches_manifest(
            "1 friheim-overlay.thor\n2 unsigned.thor\n",
            &manifest,
        )
        .is_err());
        // The plist parser sorts by index, so file order may differ;
        // duplicate indexes are ambiguous and must fail closed.
        validate_plist_matches_manifest("2 friheim-skin.thor\n1 friheim-overlay.thor\n", &manifest)
            .expect("index order wins over file order");
        assert!(validate_plist_matches_manifest(
            "1 friheim-overlay.thor\n1 friheim-skin.thor\n",
            &manifest,
        )
        .is_err());
    }

    #[test]
    fn weak_hash_pin_is_rejected() {
        let mut manifest = signed_manifest();
        manifest.patches[0].sha256 = "a".repeat(32);
        assert!(validate_manifest(&manifest).is_err());
    }

    #[test]
    fn bad_signature_is_rejected() {
        let bytes = manifest_json();
        let signing_key = SigningKey::from_bytes(&[7; 32]);
        assert!(verify_signed_manifest(
            &bytes,
            &"00".repeat(64),
            &hex_encode(signing_key.verifying_key().as_bytes()),
        )
        .is_err());
    }

    #[test]
    fn fingerprint_changes_with_verified_metadata() {
        let first = fingerprint(
            b"manifest",
            "https://example.test/plist.txt",
            "https://example.test/data/",
            b"1 a.thor",
        );
        let second = fingerprint(
            b"manifest",
            "https://example.test/plist.txt",
            "https://example.test/data/",
            b"1 a.thor\n2 b.thor",
        );
        assert_ne!(first, second);
        assert_eq!(first.len(), 64);
    }

    #[test]
    fn only_https_or_loopback_http_is_allowed() {
        assert!(ensure_url_allowed("https://patch.example.test/manifest.json").is_ok());
        assert!(ensure_url_allowed("http://127.0.0.1:18767/manifest.json").is_ok());
        assert!(ensure_url_allowed("http://patch.example.test/manifest.json").is_err());
    }
}
