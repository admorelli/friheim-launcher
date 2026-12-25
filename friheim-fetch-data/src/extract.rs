//! DML: selective 7z extraction of the pinned game data.

use crate::manifest::{extraction_target, game_root_prefix, Manifest};
use anyhow::{Context, Result};
use sevenz_rust2::{ArchiveReader, Password};
use std::path::{Path, PathBuf};

pub struct ExtractReport {
    pub files: usize,
    pub bytes: u64,
    pub system_dir: String,
}

/// Extract only the manifest-listed entries into `dest`. Existing files
/// outside that list (clientinfo.xml, translation data/, ...) are untouched.
/// When `dest/System` already exists (e.g. a translation symlink), the
/// official System folder is extracted to `System-iro` instead.
pub fn extract_selected(archive_path: &Path, dest: &Path, manifest: &Manifest) -> Result<ExtractReport> {
    if archive_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        return extract_selected_zip(archive_path, dest, manifest);
    }
    let mut reader = ArchiveReader::open(archive_path, Password::empty())
        .with_context(|| format!("opening archive {}", archive_path.display()))?;
    let entry_names: Vec<String> = reader
        .archive()
        .files
        .iter()
        .map(|entry| entry.name().to_string())
        .collect();
    let root_prefix = game_root_prefix(&entry_names)
        .context("archive does not contain data.grf; wrong archive or version")?;

    let system_dir = if dest.join("System").exists() {
        "System-iro".to_string()
    } else {
        "System".to_string()
    };
    if system_dir != "System" {
        println!("Existing System folder found; official System will go to System-iro/.");
    }
    std::fs::create_dir_all(dest)?;

    let mut report = ExtractReport {
        files: 0,
        bytes: 0,
        system_dir: system_dir.clone(),
    };
    let extract = manifest.extract.clone();
    reader.for_each_entries(|entry, data| {
        let target = extraction_target(entry.name(), &root_prefix, &extract, &system_dir);
        let Some(relative) = target else {
            // Drain skipped entries so solid blocks keep decoding.
            let mut sink = std::io::sink();
            std::io::copy(data, &mut sink)
                .map_err(|e| sevenz_rust2::Error::Io(e, entry.name().to_string().into()))?;
            return Ok(true);
        };
        if entry.is_directory() {
            std::fs::create_dir_all(dest.join(&relative))
                .map_err(|e| sevenz_rust2::Error::Io(e, entry.name().to_string().into()))?;
            return Ok(true);
        }
        let out_path: PathBuf = dest.join(&relative);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| sevenz_rust2::Error::Io(e, entry.name().to_string().into()))?;
        }
        let mut out = std::fs::File::create(&out_path)
            .map_err(|e| sevenz_rust2::Error::Io(e, entry.name().to_string().into()))?;
        let copied = std::io::copy(data, &mut out)
            .map_err(|e| sevenz_rust2::Error::Io(e, entry.name().to_string().into()))?;
        report.files += 1;
        report.bytes += copied;
        if relative == Path::new("data.grf") || relative == Path::new("rdata.grf") {
            println!("Extracted {} ({})", relative.display(), crate::download::human_bytes(copied));
        }
        Ok(true)
    })?;
    anyhow::ensure!(
        dest.join("data.grf").exists(),
        "extraction finished but data.grf is missing in {}",
        dest.display()
    );
    Ok(report)
}


/// Selective extraction for .zip game-data archives (current iRO pin),
/// with the same target rules as the 7z path.
fn extract_selected_zip(
    archive_path: &Path,
    dest: &Path,
    manifest: &Manifest,
) -> Result<ExtractReport> {
    let file = std::fs::File::open(archive_path)
        .with_context(|| format!("opening archive {}", archive_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("reading zip archive")?;
    let entry_names: Vec<String> = archive.file_names().map(|n| n.to_string()).collect();
    let root_prefix = game_root_prefix(&entry_names)
        .context("archive does not contain data.grf; wrong archive or version")?;
    let system_dir = if dest.join("System").exists() {
        "System-iro".to_string()
    } else {
        "System".to_string()
    };
    std::fs::create_dir_all(dest)?;
    let mut report = ExtractReport {
        files: 0,
        bytes: 0,
        system_dir: system_dir.clone(),
    };
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        let Some(relative) =
            extraction_target(&name, &root_prefix, &manifest.extract, &system_dir)
        else {
            continue;
        };
        if entry.is_dir() {
            std::fs::create_dir_all(dest.join(&relative))?;
            continue;
        }
        let out_path = dest.join(&relative);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&out_path)?;
        let copied = std::io::copy(&mut entry, &mut out)?;
        report.files += 1;
        report.bytes += copied;
        if relative == Path::new("data.grf") {
            println!(
                "Extracted {} ({})",
                relative.display(),
                crate::download::human_bytes(copied)
            );
        }
    }
    anyhow::ensure!(
        dest.join("data.grf").exists(),
        "extraction finished but data.grf is missing in {}",
        dest.display()
    );
    Ok(report)
}
