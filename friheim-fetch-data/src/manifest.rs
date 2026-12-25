//! BLL: the pinned game-data manifest and the decisions derived from it.
//! No network, filesystem extraction or UI lives here.

use anyhow::{Context, Result};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

pub const EMBEDDED_MANIFEST: &str = include_str!("../../game-data-manifest.toml");

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub source: String,
    pub url: String,
    pub archive_file: String,
    pub size: u64,
    pub md5: String,
    pub sha1: String,
    #[serde(default)]
    pub sha256: Option<String>,
    pub extract: Vec<String>,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Manifest = toml::from_str(text).context("invalid game-data manifest")?;
        anyhow::ensure!(manifest.size > 0, "manifest size must be positive");
        anyhow::ensure!(
            manifest.md5.len() == 32 && manifest.md5.chars().all(|c| c.is_ascii_hexdigit()),
            "manifest md5 must be 32 hex chars"
        );
        anyhow::ensure!(
            manifest.sha1.len() == 40 && manifest.sha1.chars().all(|c| c.is_ascii_hexdigit()),
            "manifest sha1 must be 40 hex chars"
        );
        if let Some(sha256) = &manifest.sha256 {
            anyhow::ensure!(
                sha256.len() == 64 && sha256.chars().all(|c| c.is_ascii_hexdigit()),
                "manifest sha256 must be 64 hex chars"
            );
        }
        anyhow::ensure!(
            manifest.extract.iter().any(|e| e == "data.grf"),
            "manifest extract list must include data.grf"
        );
        Ok(manifest)
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        match path {
            Some(path) => {
                let text = std::fs::read_to_string(path)
                    .with_context(|| format!("reading manifest {}", path.display()))?;
                Self::parse(&text)
            }
            None => Self::parse(EMBEDDED_MANIFEST),
        }
    }
}

/// Normalise an archive entry name to a safe relative path, rejecting
/// absolute paths and `..` traversal. Returns None for unsafe names.
pub fn safe_relative_path(entry_name: &str) -> Option<PathBuf> {
    let normalised = entry_name.replace('\\', "/");
    let mut out = PathBuf::new();
    for component in Path::new(&normalised).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Find the archive-internal game root: the directory prefix that contains
/// `data.grf`. Returns "" when data.grf sits at the archive root.
pub fn game_root_prefix(entry_names: &[String]) -> Option<String> {
    for name in entry_names {
        let normalised = name.replace('\\', "/");
        if normalised == "data.grf" {
            return Some(String::new());
        }
        if let Some(prefix) = normalised.strip_suffix("/data.grf") {
            return Some(format!("{prefix}/"));
        }
    }
    None
}

/// Decide where an entry lands under the destination, or None to skip it.
/// `system_dir_name` lets the caller divert the official System folder to
/// `System-iro` when a translation System already occupies `System`.
pub fn extraction_target(
    entry_name: &str,
    root_prefix: &str,
    extract: &[String],
    system_dir_name: &str,
) -> Option<PathBuf> {
    let normalised = entry_name.replace('\\', "/");
    let relative = normalised.strip_prefix(root_prefix)?;
    let relative_path = safe_relative_path(relative)?;
    let first = relative_path.components().next()?.as_os_str().to_str()?;
    let listed = extract.iter().any(|e| e == first);
    // Any top-level .grf archive is game data the client may load through
    // DATA.INI (data.grf, rdata.grf, event.grf, ...); extract them all.
    let is_grf = relative_path.components().count() == 1
        && first.to_ascii_lowercase().ends_with(".grf");
    if !listed && !is_grf {
        return None;
    }
    if first == "System" && system_dir_name != "System" {
        let rest: PathBuf = relative_path.components().skip(1).collect();
        return Some(Path::new(system_dir_name).join(rest));
    }
    Some(relative_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_manifest_parses() {
        let manifest = Manifest::parse(EMBEDDED_MANIFEST).expect("embedded manifest");
        assert_eq!(manifest.size, 4_638_411_635);
        assert!(manifest.extract.iter().any(|e| e == "data.grf"));
    }

    #[test]
    fn bad_signature_is_rejected() {
        let key = "00".repeat(32);
        let sig = "00".repeat(64);
        assert!(verify_patch_manifest(b"{}", &sig, &key).is_err());
    }

    #[test]
    fn traversal_is_rejected() {
        assert!(safe_relative_path("../evil.grf").is_none());
        assert!(safe_relative_path("/abs/data.grf").is_none());
        assert_eq!(
            safe_relative_path("BGM\\01.mp3"),
            Some(PathBuf::from("BGM/01.mp3"))
        );
    }

    #[test]
    fn root_prefix_and_selection() {
        let names = vec![
            "Ragnarok/data.grf".to_string(),
            "Ragnarok/BGM/01.mp3".to_string(),
            "Ragnarok/Ragexe.exe".to_string(),
        ];
        let prefix = game_root_prefix(&names).expect("prefix");
        assert_eq!(prefix, "Ragnarok/");
        let extract = vec!["data.grf".into(), "BGM".into(), "System".into()];
        assert_eq!(
            extraction_target("Ragnarok/BGM/01.mp3", &prefix, &extract, "System"),
            Some(PathBuf::from("BGM/01.mp3"))
        );
        assert_eq!(
            extraction_target("Ragnarok/Ragexe.exe", &prefix, &extract, "System"),
            None
        );
        assert_eq!(
            extraction_target("Ragnarok/event.grf", &prefix, &extract, "System"),
            Some(PathBuf::from("event.grf"))
        );
        assert_eq!(
            extraction_target("Ragnarok/System/itemInfo.lub", &prefix, &extract, "System-iro"),
            Some(PathBuf::from("System-iro/itemInfo.lub"))
        );
    }
}


/// Signed patch-server manifest (JSON). The patch server only ever
/// serves Friheim files; `game_data_url` normally points at the official
/// or recognised archived source pinned in the game-data manifest. A
/// local test override must set `test_override` and is loudly reported.
#[derive(Debug, Clone, Deserialize)]
pub struct PatchManifest {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub test_override: bool,
    pub packetver: Option<u32>,
    /// Full game-data pin carried by the signed manifest. This is how a
    /// pin bump (e.g. PACKETVER 20250402 + iRO Dec-25-2026) reaches
    /// players without a new launcher build.
    pub game_data: Option<Manifest>,
    pub game_data_url: Option<String>,
    pub client: Option<PatchClient>,
    #[serde(default)]
    pub patches: Vec<PatchFile>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PatchClient {
    pub url: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PatchFile {
    pub name: String,
    pub sha256: String,
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>> {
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

/// Verify a detached Ed25519 signature (hex) over the exact manifest
/// bytes, against the pinned public key (hex). Fails closed.
pub fn verify_patch_manifest(
    manifest_bytes: &[u8],
    signature_hex: &str,
    pubkey_hex: &str,
) -> Result<PatchManifest> {
    let key_bytes: [u8; 32] = hex_decode(pubkey_hex)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("patch public key must be 32 bytes"))?;
    let sig_bytes: [u8; 64] = hex_decode(signature_hex)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("patch signature must be 64 bytes"))?;
    let key = VerifyingKey::from_bytes(&key_bytes).context("invalid patch public key")?;
    key.verify(manifest_bytes, &Signature::from_bytes(&sig_bytes))
        .context("patch manifest signature verification FAILED")?;
    serde_json::from_slice(manifest_bytes).context("invalid patch manifest JSON")
}
