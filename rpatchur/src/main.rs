#![windows_subsystem = "windows"]

mod auction;
mod auth;
mod messages;
mod patch_check;
mod patcher;
mod process;
mod self_update;
mod ui;

use advisory_lock::FileLockMode;
use log::LevelFilter;
use std::env;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;
use simple_logger::SimpleLogger;
use tinyfiledialogs as tfd;
use tokio::runtime;

use patcher::{
    patcher_thread_routine, retrieve_patcher_configuration, PatcherCommand, PatcherConfiguration,
};
use ui::{UiController, WebViewUserData};

const PKG_NAME: &str = env!("CARGO_PKG_NAME");
const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");
const PKG_AUTHORS: &str = env!("CARGO_PKG_AUTHORS");
const PKG_DESCRIPTION: &str = env!("CARGO_PKG_DESCRIPTION");

#[derive(Debug, Parser)]
#[command(name = PKG_NAME, version = PKG_VERSION, author = PKG_AUTHORS, about = PKG_DESCRIPTION)]
struct Opt {
    /// Sets a custom working directory
    #[arg(short, long)]
    working_directory: Option<PathBuf>,
    /// Check for a signed launcher payload update, install it beside the
    /// current payload with rollback, print the result and exit. Run by
    /// the Flatpak bootstrap wrapper before the GUI starts.
    #[arg(long)]
    self_update: bool,
    /// Launcher data directory (config + payload) for --self-update.
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Active payload version for --self-update.
    #[arg(long)]
    current_version: Option<String>,
    /// Print the launcher version and exit (payload health check).
    #[arg(long)]
    self_test: bool,
    /// Expected version for --self-test.
    #[arg(long)]
    expected_version: Option<String>,
}

fn main() -> Result<()> {
    SimpleLogger::new()
        .with_level(LevelFilter::Off)
        .with_module_level(PKG_NAME, LevelFilter::Info)
        .init()
        .with_context(|| "Failed to initalize the logger")?;

    // Parse CLI arguments
    let cli_args = Opt::parse();
    if cli_args.self_test {
        if let Some(expected) = &cli_args.expected_version {
            anyhow::ensure!(
                expected == PKG_VERSION,
                "launcher version mismatch: expected {expected}, binary is {PKG_VERSION}"
            );
        }
        println!("friheim-launcher {PKG_VERSION} self-test ok");
        return Ok(());
    }
    // Single launcher instance: a second start (including its
    // self-update check) must not duplicate the GUI or swap payloads
    // under the running launcher/game. The lock file lives in the
    // launcher data/working directory and is held for the process
    // lifetime; the OS releases it on exit.
    let lock_dir = cli_args
        .data_dir
        .clone()
        .or_else(|| cli_args.working_directory.clone())
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let _launcher_lock = match acquire_launcher_lock(&lock_dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            if cli_args.self_update {
                println!("deferred: Friheim launcher is already running");
            } else {
                tfd::message_box_ok(
                    "Friheim",
                    "The Friheim launcher is already running.",
                    tfd::MessageBoxIcon::Info,
                );
            }
            return Ok(());
        }
        Err(error) => {
            // A lock we cannot even create (read-only folder) must not
            // brick the launcher; duplicate Play is still guarded in
            // the UI. Log and continue without the instance lock.
            log::warn!("Could not create launcher lock: {error:#}");
            // Keep the type uniform: an unlocked temp file stands in.
            match tempfile::tempfile() {
                Ok(file) => file,
                Err(_) => return Err(error),
            }
        }
    };
    if cli_args.self_update {
        let data_dir = cli_args
            .data_dir
            .clone()
            .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let current = cli_args
            .current_version
            .clone()
            .or_else(|| env::var("FRIHEIM_LAUNCHER_VERSION").ok())
            .unwrap_or_else(|| PKG_VERSION.to_string());
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .with_context(|| "Failed to build a tokio runtime")?;
        // Self-update never leaves the player without a launcher: the
        // status is reported and the previous payload stays active.
        match runtime.block_on(self_update::run_self_update(&data_dir, &current)) {
            Ok(status) => println!("{}: {}", status.state, status.message),
            Err(error) => println!("rolled-back: launcher update check failed: {error:#}"),
        }
        return Ok(());
    }
    if let Some(working_directory) = cli_args.working_directory {
        env::set_current_dir(working_directory)
            .with_context(|| "Specified working directory is invalid or inaccessible")?;
    };

    let config = match retrieve_patcher_configuration(None) {
        Err(e) => {
            let err_msg = "Failed to retrieve the patcher's configuration";
            tfd::message_box_ok(
                "Error",
                format!("Error: {}: {:#}.", err_msg, e).as_str(),
                tfd::MessageBoxIcon::Error,
            );
            return Err(e);
        }
        Ok(v) => v,
    };

    // Create a channel to allow the webview's thread to communicate with the patching thread
    let (tx, rx) = flume::bounded(32);
    let window_title = config.window.title.clone();
    let event_loop = ui::build_event_loop();
    let ui_controller = UiController::new(event_loop.create_proxy());

    // Spawn a patching thread
    let _patching_thread = new_patching_thread(rx, ui_controller, config.clone());
    // Runs until the window is closed; the UI asks the patching thread
    // to quit before exiting.
    ui::run_ui(
        event_loop,
        window_title.as_str(),
        WebViewUserData::new(config, tx),
    )
}

/// Spawns a new thread that runs a single threaded tokio runtime to execute the patcher routine
fn new_patching_thread(
    rx: flume::Receiver<PatcherCommand>,
    ui_ctrl: UiController,
    config: PatcherConfiguration,
) -> std::thread::JoinHandle<Result<()>> {
    std::thread::spawn(move || {
        // Build a tokio runtime that runs a scheduler on the current thread and a reactor
        let tokio_rt = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .with_context(|| "Failed to build a tokio runtime")?;
        // Block on the patching task from our synchronous function
        tokio_rt.block_on(patcher_thread_routine(ui_ctrl, config, rx));

        Ok(())
    })
}

/// Takes the single-instance launcher lock in `dir`.
/// `Ok(None)` means another launcher process already holds it.
fn acquire_launcher_lock(dir: &Path) -> Result<Option<std::fs::File>> {
    let lock_path = dir.join(".friheim-launcher.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("opening launcher lock {}", lock_path.display()))?;
    match <_ as advisory_lock::AdvisoryFileLock>::try_lock(
        &lock_file,
        FileLockMode::Exclusive,
    ) {
        Ok(()) => Ok(Some(lock_file)),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_lock_is_exclusive() {
        let dir = std::env::temp_dir().join(format!(
            "friheim-launcher-lock-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let first = acquire_launcher_lock(&dir).unwrap();
        assert!(first.is_some(), "first launcher takes the lock");
        let second = acquire_launcher_lock(&dir).unwrap();
        assert!(second.is_none(), "second launcher is refused");
        drop(first);
        let third = acquire_launcher_lock(&dir).unwrap();
        assert!(third.is_some(), "lock frees when the launcher exits");
        drop(third);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
