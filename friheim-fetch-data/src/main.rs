//! friheim-fetch-data — presentation layer (CLI).
//!
//! Downloads the pinned, archived iRO game data (see
//! game-data-manifest.toml), verifies MD5/SHA1 and extracts data.grf,
//! rdata.grf, BGM/ and System/ into the destination folder. Designed to be
//! executed by the Friheim launcher (Setup button) or directly by players.

mod download;
mod extract;
mod manifest;

use anyhow::{Context, Result};
use clap::Parser;
use manifest::{verify_patch_manifest, Manifest, PatchManifest};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(name = "friheim-fetch-data", version, about)]
struct Args {
    /// Destination folder for the extracted game data.
    #[arg(long, default_value = "game-data")]
    dest: PathBuf,

    /// Manifest file to use instead of the embedded pinned manifest.
    #[arg(long)]
    manifest: Option<PathBuf>,

    /// Folder where the downloaded archive is cached.
    /// Defaults to <dest>/.friheim-cache.
    #[arg(long)]
    cache_dir: Option<PathBuf>,

    /// Only report whether the pinned data is already present.
    /// Exit code 0 = present, 2 = missing or outdated.
    #[arg(long)]
    check: bool,

    /// Re-download and re-extract even if the data is already present.
    #[arg(long)]
    force: bool,

    /// Parallel download connections (archive.org throttles single ones).
    #[arg(long, default_value_t = 8)]
    connections: usize,

    /// Signed patch-server manifest URL (manifest.json; detached
    /// Ed25519 signature at <url>.sig, hex). When set, the manifest is
    /// verified before anything is downloaded and may provide the
    /// Friheim client download alongside the game data.
    #[arg(long)]
    patch_manifest_url: Option<String>,

    /// Pinned Ed25519 public key (hex) for the patch manifest.
    #[arg(long)]
    patch_pubkey: Option<String>,
}

fn marker_path(dest: &Path) -> PathBuf {
    dest.join(".friheim-data.toml")
}

fn marker_matches(dest: &Path, manifest: &Manifest) -> bool {
    let Ok(text) = std::fs::read_to_string(marker_path(dest)) else {
        return false;
    };
    text.contains(&format!("version = \"{}\"", manifest.version))
        && text.contains(&format!("md5 = \"{}\"", manifest.md5))
        && dest.join("data.grf").exists()
}

fn write_marker(dest: &Path, manifest: &Manifest, system_dir: &str) -> Result<()> {
    let text = format!(
        "# Written by friheim-fetch-data. Do not edit by hand.\nname = \"{}\"\nversion = \"{}\"\nsource = \"{}\"\nmd5 = \"{}\"\nsha1 = \"{}\"\nsystem_dir = \"{}\"\n",
        manifest.name, manifest.version, manifest.source, manifest.md5, manifest.sha1, system_dir
    );
    std::fs::write(marker_path(dest), text).context("writing data marker")?;
    Ok(())
}


async fn fetch_patch_manifest(args: &Args) -> Result<Option<PatchManifest>> {
    let Some(url) = &args.patch_manifest_url else {
        return Ok(None);
    };
    let pubkey = args
        .patch_pubkey
        .as_deref()
        .context("--patch-pubkey is required with --patch-manifest-url")?;
    println!("Fetching signed patch manifest: {url}");
    let client = reqwest::Client::new();
    let manifest_bytes = client
        .get(url)
        .send()
        .await
        .context("downloading patch manifest")?
        .error_for_status()?
        .bytes()
        .await?;
    let signature = client
        .get(format!("{url}.sig"))
        .send()
        .await
        .context("downloading patch manifest signature")?
        .error_for_status()?
        .text()
        .await?;
    let patch = verify_patch_manifest(&manifest_bytes, &signature, pubkey)?;
    println!(
        "Patch manifest signature OK: {} {} ({} patch file(s))",
        patch.name,
        patch.version,
        patch.patches.len()
    );
    if patch.test_override {
        println!("WARNING: LOCAL TEST override manifest — game-data URL is a local simulation, not a public source.");
    }
    Ok(Some(patch))
}

fn sha256_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

async fn ensure_client(dest: &Path, patch: &PatchManifest, connections: usize) -> Result<()> {
    let Some(client) = &patch.client else {
        return Ok(());
    };
    let target = dest.join(&client.file);
    if target.exists() && sha256_file(&target)? == client.sha256 {
        println!("Friheim client already present and hash OK: {}", target.display());
        return Ok(());
    }
    println!("Downloading Friheim client from patch server: {}", client.url);
    std::fs::create_dir_all(dest)?;
    download::download_resumable(&client.url, &target, client.size, connections).await?;
    let actual = sha256_file(&target)?;
    anyhow::ensure!(
        actual == client.sha256,
        "client SHA-256 mismatch: expected {}, got {}",
        client.sha256,
        actual
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
    }
    println!("Friheim client installed and hash OK: {}", target.display());
    Ok(())
}

async fn run(args: Args) -> Result<i32> {
    let patch = fetch_patch_manifest(&args).await?;
    let mut manifest = Manifest::load(args.manifest.as_deref())?;
    if let Some(game_data) = patch.as_ref().and_then(|p| p.game_data.clone()) {
        manifest = game_data;
    }
    if let Some(url) = patch.as_ref().and_then(|p| p.game_data_url.clone()) {
        manifest.url = url;
    }
    if let Some(packetver) = patch.as_ref().and_then(|p| p.packetver) {
        println!("Patch manifest pin: PACKETVER {packetver}");
    }
    println!("Friheim game data: {} ({})", manifest.name, manifest.version);
    println!("Source: {}", manifest.source);
    println!("Destination: {}", args.dest.display());

    if marker_matches(&args.dest, &manifest) && !args.force {
        println!("Pinned game data already present (data.grf found, marker matches).");
        if let Some(patch) = &patch {
            ensure_client(&args.dest, patch, args.connections).await?;
        }
        return Ok(0);
    }
    if args.check {
        println!("Pinned game data is missing or outdated. Run without --check to download it.");
        return Ok(2);
    }

    let cache_dir = args
        .cache_dir
        .clone()
        .unwrap_or_else(|| args.dest.join(".friheim-cache"));
    let archive_path = cache_dir.join(&manifest.archive_file);
    // Client (Friheim file, from the patch server) downloads in parallel
    // with the game-data archive (official/archived source).
    match &patch {
        Some(patch) => {
            let (archive_res, client_res) = tokio::join!(
                download::download_resumable(
                    &manifest.url,
                    &archive_path,
                    manifest.size,
                    args.connections
                ),
                ensure_client(&args.dest, patch, args.connections)
            );
            archive_res?;
            client_res?;
        }
        None => {
            download::download_resumable(
                &manifest.url,
                &archive_path,
                manifest.size,
                args.connections,
            )
            .await?;
        }
    }
    download::verify_hashes(&archive_path, &manifest.md5, &manifest.sha1, manifest.sha256.as_deref())?;

    println!("Extracting selected entries into {} ...", args.dest.display());
    let report = extract::extract_selected(&archive_path, &args.dest, &manifest)?;
    write_marker(&args.dest, &manifest, &report.system_dir)?;
    println!(
        "Done: {} files extracted ({}) into {}. Official System folder: {}/",
        report.files,
        download::human_bytes(report.bytes),
        args.dest.display(),
        report.system_dir
    );
    Ok(0)
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    match run(args).await {
        Ok(code) => ExitCode::from(code as u8),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(1)
        }
    }
}
