//! DML: parallel resumable download and streaming hash verification.
//!
//! The archive is fetched in fixed-size chunks with several connections in
//! parallel (archive.org throttles single connections hard). Each chunk is
//! a file in a `.chunks` folder next to the archive, so an interrupted run
//! resumes chunk by chunk; chunks are concatenated and removed at the end.

use anyhow::{Context, Result};
use futures::StreamExt;
use md5::{Digest as _, Md5};
use sha1::Sha1;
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
    let response = client
        .get(&url)
        .header(
            reqwest::header::RANGE,
            format!("bytes={}-{}", start + have, end - 1),
        )
        .send()
        .await
        .context("chunk download request failed")?;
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

/// Download `url` to `archive_path` with `connections` parallel chunk
/// downloads. No-op when the finished archive already exists.
pub async fn download_resumable(
    url: &str,
    archive_path: &Path,
    expected_size: u64,
    connections: usize,
) -> Result<()> {
    if let Ok(meta) = tokio::fs::metadata(archive_path).await {
        if meta.len() == expected_size {
            println!(
                "{}",
                crate::messages::archive_already_downloaded(archive_path)
            );
            return Ok(());
        }
    }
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

/// Stream the file once, computing MD5, SHA1 and (when pinned) SHA-256,
/// and compare with the pinned values from the manifest.
pub fn verify_hashes(
    path: &Path,
    expected_md5: &str,
    expected_sha1: &str,
    expected_sha256: Option<&str>,
) -> Result<()> {
    println!("{}", crate::messages::verifying_hashes(path));
    let mut file =
        std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut md5 = Md5::new();
    let mut sha1 = Sha1::new();
    let mut sha256 = <Sha256 as sha2::Digest>::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        md5.update(&buffer[..read]);
        sha1.update(&buffer[..read]);
        sha2::Digest::update(&mut sha256, &buffer[..read]);
    }
    let md5_hex = hex(&md5.finalize());
    let sha1_hex = hex(&sha1.finalize());
    anyhow::ensure!(
        md5_hex.eq_ignore_ascii_case(expected_md5),
        "{}",
        crate::messages::hash_mismatch("MD5", &md5_hex, expected_md5)
    );
    anyhow::ensure!(
        sha1_hex.eq_ignore_ascii_case(expected_sha1),
        "{}",
        crate::messages::hash_mismatch("SHA1", &sha1_hex, expected_sha1)
    );
    let sha256_hex = hex(&sha2::Digest::finalize(sha256));
    if let Some(expected) = expected_sha256 {
        anyhow::ensure!(
            sha256_hex.eq_ignore_ascii_case(expected),
            "{}",
            crate::messages::hash_mismatch("SHA-256", &sha256_hex, expected)
        );
    }
    println!(
        "{}",
        crate::messages::hashes_ok(&md5_hex, &sha1_hex, &sha256_hex)
    );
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
