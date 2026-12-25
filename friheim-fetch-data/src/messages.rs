//! User-facing messages for friheim-fetch-data (presentation layer).
//!
//! English is the source locale (decision 2026-12-25): every string a
//! player can see lives here, so a future locale is a sibling module
//! with the same functions — no call-site changes. Developer-facing
//! error context (`anyhow` contexts in the other modules) stays inline
//! in English for now. CLI `--help` text is in the clap doc comments in
//! `main.rs`, also English.

use std::path::Path;

pub const TEST_OVERRIDE_WARNING: &str = "WARNING: LOCAL TEST override manifest — game-data URL is a local simulation, not a public source.";
pub const DATA_ALREADY_PRESENT: &str =
    "Pinned game data already present (data.grf found, marker matches).";
pub const DATA_MISSING_OR_OUTDATED: &str =
    "Pinned game data is missing or outdated. Run without --check to download it.";
pub const EXISTING_SYSTEM_FOLDER: &str =
    "Existing System folder found; official System will go to System-iro/.";

pub fn fetching_signed_patch_manifest(url: &str) -> String {
    format!("Fetching signed patch manifest: {url}")
}

pub fn patch_manifest_signature_ok(name: &str, version: &str, patch_files: usize) -> String {
    format!("Patch manifest signature OK: {name} {version} ({patch_files} patch file(s))")
}

pub fn client_already_present(path: &Path) -> String {
    format!(
        "Friheim client already present and hash OK: {}",
        path.display()
    )
}

pub fn downloading_client(url: &str) -> String {
    format!("Downloading Friheim client from patch server: {url}")
}

pub fn client_sha256_mismatch(expected: &str, actual: &str) -> String {
    format!("client SHA-256 mismatch: expected {expected}, got {actual}")
}

pub fn client_installed(path: &Path) -> String {
    format!("Friheim client installed and hash OK: {}", path.display())
}

pub fn patch_manifest_packetver(packetver: u32) -> String {
    format!("Patch manifest pin: PACKETVER {packetver}")
}

pub fn game_data(name: &str, version: &str) -> String {
    format!("Friheim game data: {name} ({version})")
}

pub fn source(source: &str) -> String {
    format!("Source: {source}")
}

pub fn destination(path: &Path) -> String {
    format!("Destination: {}", path.display())
}

pub fn extracting_into(path: &Path) -> String {
    format!("Extracting selected entries into {} ...", path.display())
}

pub fn done(files: usize, size: &str, destination: &Path, system_dir: &str) -> String {
    format!(
        "Done: {files} files extracted ({size}) into {}. Official System folder: {system_dir}/",
        destination.display()
    )
}

pub fn error(message: &str) -> String {
    format!("error: {message}")
}

pub fn archive_already_downloaded(path: &Path) -> String {
    format!("Archive already downloaded: {}", path.display())
}

pub fn downloading_archive(url: &str, size: &str, chunks: u64, connections: usize) -> String {
    format!("Downloading {url} ({size}, {chunks} chunks, {connections} connections)")
}

pub fn download_progress(done: &str, total: &str, percent: f64) -> String {
    format!("  {done} / {total} ({percent:.1}%)")
}

pub fn download_complete(elapsed: std::time::Duration, path: &Path) -> String {
    format!("Download complete in {elapsed:.0?}: {}", path.display())
}

pub fn assembled_archive_size(actual: u64, expected: u64) -> String {
    format!("assembled archive has {actual} bytes, expected {expected}")
}

pub fn verifying_hashes(path: &Path) -> String {
    format!("Verifying MD5/SHA1/SHA-256 of {} ...", path.display())
}

pub fn hash_mismatch(algorithm: &str, actual: &str, expected: &str) -> String {
    format!(
        "{algorithm} mismatch: got {actual}, expected {expected}. Delete the archive and rerun."
    )
}

pub fn hashes_ok(md5: &str, sha1: &str, sha256: &str) -> String {
    format!("Hashes OK (md5 {md5}, sha1 {sha1}, sha256 {sha256})")
}

pub fn extracted(path: &Path, size: &str) -> String {
    format!("Extracted {} ({size})", path.display())
}

pub fn extraction_missing_data_grf(destination: &Path) -> String {
    format!(
        "extraction finished but data.grf is missing in {}",
        destination.display()
    )
}
