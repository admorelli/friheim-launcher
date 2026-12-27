//! DML: parallel resumable download and streaming hash verification.
//!
//! The archive is fetched in fixed-size chunks with several connections in
//! parallel (archive.org throttles single connections hard). Each chunk is
//! a file in a `.chunks` folder next to the archive, so an interrupted run
//! resumes chunk by chunk; chunks are concatenated and removed at the end.

use anyhow::{Context, Result};
use futures::StreamExt;
use sha2::Sha256;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

const CHUNK_SIZE: u64 = 64 * 1024 * 1024;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn chunk_range(index: u64, total: u64) -> (u64, u64) {
    let start = index * CHUNK_SIZE;
    let end = ((index + 1) * CHUNK_SIZE).min(total);
    (start, end)
}

async fn download_chunk(
    client: reqwest::Client,
    url: String,
    chunk_path: PathBuf,
    start: u64,
    end: u64,
    progress: Arc<AtomicU64>,
) -> Result<()> {
    let expected = end - start;
    let mut have = tokio::fs::metadata(&chunk_path)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if have > expected {
        tokio::fs::remove_file(&chunk_path).await.ok();
        have = 0;
    }
    if have == expected {
        progress.fetch_add(expected, Ordering::Relaxed);
        return Ok(());
    }
    let mut response = client
        .get(&url)
        .header(
            reqwest::header::RANGE,
            format!("bytes={}-{}", start + have, end - 1),
        )
        .send()
        .await
        .context("chunk download request failed")?;
    if response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && have > 0 {
        // The cached chunk no longer fits the served file (a previous pin
        // was bigger): it is stale, not resumable. Drop it and start over
        // instead of failing every retry with HTTP 416.
        tokio::fs::remove_file(&chunk_path).await.ok();
        have = 0;
        response = client
            .get(&url)
            .header(
                reqwest::header::RANGE,
                format!("bytes={}-{}", start, end - 1),
            )
            .send()
            .await
            .context("chunk download request failed")?;
    }
    anyhow::ensure!(
        response.status() == reqwest::StatusCode::PARTIAL_CONTENT,
        "server did not honour Range request (HTTP {})",
        response.status()
    );
    let mut file = if have > 0 {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(&chunk_path)
            .await?
    } else {
        tokio::fs::File::create(&chunk_path).await?
    };
    progress.fetch_add(have, Ordering::Relaxed);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("download stream interrupted (rerun to resume)")?;
        file.write_all(&chunk).await?;
        have += chunk.len() as u64;
        progress.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    }
    file.flush().await?;
    anyhow::ensure!(
        have == expected,
        "chunk incomplete: got {have} of {expected} bytes (rerun to resume)"
    );
    Ok(())
}

pub fn hash_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut sha256 = <Sha256 as sha2::Digest>::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        sha2::Digest::update(&mut sha256, &buffer[..read]);
    }
    Ok(hex(&sha2::Digest::finalize(sha256)))
}

fn pin_matches(path: &Path, expected_size: u64, expected_sha256: &str) -> bool {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) == expected_size
        && hash_file(path)
            .map(|actual| actual.eq_ignore_ascii_case(expected_sha256))
            .unwrap_or(false)
}

/// Download `url` to `archive_path` with `connections` parallel chunk
/// downloads, verified against the pinned size and SHA-256. A finished
/// file or cached chunks from a previous pin (same size, wrong hash)
/// are repaired by one fresh download instead of failing forever.
pub async fn download_resumable(
    url: &str,
    archive_path: &Path,
    expected_size: u64,
    expected_sha256: &str,
    connections: usize,
) -> Result<()> {
    if pin_matches(archive_path, expected_size, expected_sha256) {
        println!(
            "{}",
            crate::messages::archive_already_downloaded(archive_path)
        );
        return Ok(());
    }
    match download_once(url, archive_path, expected_size, connections).await {
        Ok(()) if pin_matches(archive_path, expected_size, expected_sha256) => Ok(()),
        Ok(()) => {
            // Assembled from stale chunks: clear them and fetch fresh once.
            let chunks_dir = archive_path.with_extension("chunks");
            tokio::fs::remove_dir_all(&chunks_dir).await.ok();
            tokio::fs::remove_file(archive_path).await.ok();
            download_once(url, archive_path, expected_size, connections).await?;
            anyhow::ensure!(
                pin_matches(archive_path, expected_size, expected_sha256),
                "{}",
                crate::messages::hash_mismatch(
                    "SHA-256",
                    &hash_file(archive_path).unwrap_or_default(),
                    expected_sha256
                )
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

async fn download_once(
    url: &str,
    archive_path: &Path,
    expected_size: u64,
    connections: usize,
) -> Result<()> {
    if let Some(parent) = archive_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let chunks_dir = archive_path.with_extension("chunks");
    tokio::fs::create_dir_all(&chunks_dir).await?;
    let chunk_count = expected_size.div_ceil(CHUNK_SIZE);
    println!(
        "{}",
        crate::messages::downloading_archive(
            url,
            &human_bytes(expected_size),
            chunk_count,
            connections
        )
    );

    let client = reqwest::Client::builder()
        .user_agent("friheim-fetch-data/0.1")
        .build()?;
    let progress = Arc::new(AtomicU64::new(0));
    let semaphore = Arc::new(tokio::sync::Semaphore::new(connections.max(1)));
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..chunk_count {
        let (start, end) = chunk_range(index, expected_size);
        let chunk_path = chunks_dir.join(format!("chunk-{index:04}"));
        let client = client.clone();
        let url = url.to_string();
        let progress = Arc::clone(&progress);
        let semaphore = Arc::clone(&semaphore);
        tasks.spawn(async move {
            let _permit = semaphore.acquire_owned().await.expect("semaphore");
            download_chunk(client, url, chunk_path, start, end, progress).await
        });
    }

    let started = Instant::now();
    let mut last_report = Instant::now();
    let mut first_error: Option<anyhow::Error> = None;
    while !tasks.is_empty() {
        match tokio::time::timeout(Duration::from_secs(5), tasks.join_next()).await {
            Ok(Some(Ok(Err(error)))) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
            Ok(Some(Ok(Ok(())))) => {}
            Ok(Some(Err(join_error))) => {
                if first_error.is_none() {
                    first_error = Some(anyhow::anyhow!("download task failed: {join_error}"));
                }
            }
            Ok(None) => break,
            Err(_) => {}
        }
        if last_report.elapsed() >= Duration::from_secs(5) {
            let done = progress.load(Ordering::Relaxed).min(expected_size);
            let pct = done as f64 * 100.0 / expected_size as f64;
            println!(
                "{}",
                crate::messages::download_progress(
                    &human_bytes(done),
                    &human_bytes(expected_size),
                    pct
                )
            );
            last_report = Instant::now();
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }

    // Concatenate chunks into the final archive, then clean up.
    let part_path = archive_path.with_extension("7z.part");
    let mut out = tokio::fs::File::create(&part_path).await?;
    for index in 0..chunk_count {
        let chunk_path = chunks_dir.join(format!("chunk-{index:04}"));
        let mut chunk_file = tokio::fs::File::open(&chunk_path).await?;
        tokio::io::copy(&mut chunk_file, &mut out).await?;
    }
    out.flush().await?;
    drop(out);
    let assembled = tokio::fs::metadata(&part_path).await?.len();
    anyhow::ensure!(
        assembled == expected_size,
        "{}",
        crate::messages::assembled_archive_size(assembled, expected_size)
    );
    tokio::fs::rename(&part_path, archive_path).await?;
    tokio::fs::remove_dir_all(&chunks_dir).await.ok();
    println!(
        "{}",
        crate::messages::download_complete(started.elapsed(), archive_path)
    );
    Ok(())
}

/// Stream the file once, computing SHA-256 (the Friheim minimum;
/// MD5/SHA-1 are not used anywhere, per NIST guidance) and compare
/// with the pinned value from the manifest.
pub fn verify_hashes(path: &Path, expected_sha256: &str) -> Result<()> {
    println!("{}", crate::messages::verifying_hashes(path));
    let mut file =
        std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut sha256 = <Sha256 as sha2::Digest>::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        sha2::Digest::update(&mut sha256, &buffer[..read]);
    }
    let sha256_hex = hex(&sha2::Digest::finalize(sha256));
    anyhow::ensure!(
        sha256_hex.eq_ignore_ascii_case(expected_sha256),
        "{}",
        crate::messages::hash_mismatch("SHA-256", &sha256_hex, expected_sha256)
    );
    println!("{}", crate::messages::hashes_ok(&sha256_hex));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_ranges_cover_total() {
        let total = 2_609_459_996u64;
        let count = total.div_ceil(CHUNK_SIZE);
        let mut covered = 0u64;
        for index in 0..count {
            let (start, end) = chunk_range(index, total);
            assert_eq!(start, covered);
            covered = end;
        }
        assert_eq!(covered, total);
    }
}
