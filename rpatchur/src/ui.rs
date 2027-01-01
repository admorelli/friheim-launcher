use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::auth;
use crate::messages;
use crate::patcher::config::{resolve_gateway, GatewayConfiguration, RealmConfiguration};
use crate::patcher::{get_patcher_name, PatcherCommand, PatcherConfiguration};
use crate::process::{clear_game_pid, executable_dir, spawn_executable_in_env, start_executable};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
use tao::window::{Icon, WindowBuilder};
use tinyfiledialogs as tfd;
use wry::WebViewBuilder;

#[cfg(target_os = "linux")]
use tao::platform::unix::{EventLoopBuilderExtUnix, WindowExtUnix};
#[cfg(target_os = "linux")]
use wry::WebViewBuilderExtUnix;

/// Embedded Friheim index page, used until a real patch server exists.
/// Our own HTML/CSS/JS only; no third-party game assets.
const FRIHEIM_INDEX_HTML: &str = include_str!("../assets/friheim-index.html");

/// Friheim icon A (dark + light variants), embedded so the window and
/// taskbar always carry the brand even before the Flatpak desktop icon
/// is refreshed. Raw RGBA generated from assets/friheim-icon*-256.png.
const FRIHEIM_ICON_RGBA: &[u8] = include_bytes!("../../assets/friheim-icon-256.rgba");
const FRIHEIM_ICON_LIGHT_RGBA: &[u8] = include_bytes!("../../assets/friheim-icon-light-256.rgba");

fn friheim_window_icon() -> Option<Icon> {
    // Light variant when the desktop prefers a light theme.
    let light = std::env::var("GTK_THEME")
        .map(|t| !t.to_lowercase().contains("dark"))
        .unwrap_or(false)
        && std::env::var_os("FRIHEIM_LIGHT_ICON").is_some();
    let rgba = if light {
        FRIHEIM_ICON_LIGHT_RGBA
    } else {
        FRIHEIM_ICON_RGBA
    };
    Icon::from_rgba(rgba.to_vec(), 256, 256).ok()
}

/// The placeholder (or empty) index URL means: show the embedded page.
fn is_local_index(index_url: &str) -> bool {
    let url = index_url.trim();
    url.is_empty() || url == "local" || url.contains("example.invalid")
}

/// Events sent to the UI thread from the patching thread or IPC handler.
pub enum UiEvent {
    Eval(String),
    SetPatchInProgress(bool),
    GameStarted,
    GameExited,
    Exit,
}

/// 'Opaque" struct that can be used to update the UI.
pub struct UiController {
    proxy: EventLoopProxy<UiEvent>,
}
impl UiController {
    pub fn new(proxy: EventLoopProxy<UiEvent>) -> UiController {
        UiController { proxy }
    }

    /// Allows another thread to indicate the current status of the patching process.
    ///
    /// This updates the UI with useful information.
    pub fn dispatch_patching_status(&self, status: PatchingStatus) {
        let script = match status {
            PatchingStatus::Ready => "patchingStatusReady()".to_string(),
            PatchingStatus::Error(msg) => {
                format!("patchingStatusError({})", js_string(&msg))
            }
            PatchingStatus::DownloadInProgress(nb_downloaded, nb_total, bytes_per_sec) => {
                format!(
                    "patchingStatusDownloading({}, {}, {})",
                    nb_downloaded, nb_total, bytes_per_sec
                )
            }
            PatchingStatus::InstallationInProgress(nb_installed, nb_total) => {
                format!("patchingStatusInstalling({}, {})", nb_installed, nb_total)
            }
            PatchingStatus::ManualPatchApplied(name) => {
                format!("patchingStatusPatchApplied({})", js_string(&name))
            }
        };
        if let Err(e) = self.proxy.send_event(UiEvent::Eval(script)) {
            log::warn!("Failed to dispatch patching status: {}.", e);
        }
    }

    pub fn set_patch_in_progress(&self, value: bool) {
        if let Err(e) = self.proxy.send_event(UiEvent::SetPatchInProgress(value)) {
            log::warn!("Failed to dispatch patching status: {}.", e);
        }
    }
}

fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

/// Used to indicate the current status of the patching process.
pub enum PatchingStatus {
    Ready,
    Error(String),                         // Error message
    DownloadInProgress(usize, usize, u64), // Downloaded files, Total number, Bytes per second
    InstallationInProgress(usize, usize),  // Installed patches, Total number
    ManualPatchApplied(String),            // Patch file name
}

pub struct WebViewUserData {
    patcher_config: PatcherConfiguration,
    patching_thread_tx: flume::Sender<PatcherCommand>,
    patching_in_progress: bool,
    patch_check_in_progress: bool,
    /// True from the moment Play is accepted (ticket request) until
    /// the game client exits. Guards against duplicate Play clicks,
    /// duplicate game instances and updates while the game runs.
    game_running: bool,
}
impl WebViewUserData {
    pub fn new(
        patcher_config: PatcherConfiguration,
        patching_thread_tx: flume::Sender<PatcherCommand>,
    ) -> WebViewUserData {
        WebViewUserData {
            patcher_config,
            patching_thread_tx,
            patching_in_progress: false,
            patch_check_in_progress: false,
            game_running: false,
        }
    }
}
impl Drop for WebViewUserData {
    fn drop(&mut self) {
        // Ask the patching thread to stop whenever WebViewUserData is dropped
        let _res = self.patching_thread_tx.try_send(PatcherCommand::Quit);
    }
}

/// Shared state handed to IPC handlers.
#[derive(Clone)]
struct UiContext {
    data: Arc<Mutex<WebViewUserData>>,
    proxy: EventLoopProxy<UiEvent>,
}
impl UiContext {
    fn eval(&self, script: &str) {
        let _ = self.proxy.send_event(UiEvent::Eval(script.to_string()));
    }
    fn exit(&self) {
        let _ = self.proxy.send_event(UiEvent::Exit);
    }
    /// Atomically claims the single game slot. Returns false when a
    /// launch is already in flight or the game is already running.
    fn claim_game_launch(&self) -> bool {
        let mut data = self.data.lock().unwrap();
        if data.game_running {
            false
        } else {
            data.game_running = true;
            true
        }
    }
    fn release_game_launch(&self) {
        self.data.lock().unwrap().game_running = false;
    }
    fn game_running(&self) -> bool {
        self.data.lock().unwrap().game_running
    }
    fn patching_in_progress(&self) -> bool {
        self.data.lock().unwrap().patching_in_progress
    }
    /// Claims the single periodic patch-check slot. Returns false
    /// while the game, a full update, or another check is running:
    /// metadata checks never compete with play or installation.
    fn claim_patch_check(&self) -> bool {
        let mut data = self.data.lock().unwrap();
        if data.game_running || data.patching_in_progress || data.patch_check_in_progress {
            false
        } else {
            data.patch_check_in_progress = true;
            true
        }
    }
    fn release_patch_check(&self) {
        self.data.lock().unwrap().patch_check_in_progress = false;
    }
}

/// Creates the event loop whose proxy the patching thread reports through.
pub fn build_event_loop() -> EventLoop<UiEvent> {
    {
        let mut builder = EventLoopBuilder::<UiEvent>::with_user_event();
        #[cfg(target_os = "linux")]
        builder.with_app_id("org.friheim.Launcher");
        builder.build()
    }
}

/// Runs the launcher window until the user exits or closes it.
///
/// The web UI keeps using the legacy `external.invoke(...)` bridge; an
/// initialization script maps it onto wry's `window.ipc.postMessage`.
pub fn run_ui(
    event_loop: EventLoop<UiEvent>,
    title: &str,
    user_data: WebViewUserData,
) -> Result<()> {
    let (width, height, resizable, index_url) = {
        let config = &user_data.patcher_config;
        (
            config.window.width,
            config.window.height,
            config.window.resizable,
            config.web.index_url.clone(),
        )
    };
    // The Friheim page needs room for realms, status, account and a
    // permanently visible Play footer. Older configs asked for
    // 780x640 and hid Play below the fold; clamp up and always allow
    // resizing so the native close button remains the only close.
    let width = width.max(1180);
    let height = height.max(760);
    let _ = resizable;
    let window_builder = WindowBuilder::new()
        .with_title(title)
        .with_window_icon(friheim_window_icon())
        .with_inner_size(LogicalSize::new(width as f64, height as f64))
        .with_min_inner_size(LogicalSize::new(900.0, 620.0))
        .with_resizable(true);
    let window = window_builder
        .build(&event_loop)
        .context("Failed to build the launcher window")?;

    let ctx = UiContext {
        data: Arc::new(Mutex::new(user_data)),
        proxy: event_loop.create_proxy(),
    };
    let ipc_ctx = ctx.clone();
    let builder = WebViewBuilder::new();
    let builder = if is_local_index(&index_url) {
        builder.with_html(FRIHEIM_INDEX_HTML)
    } else {
        builder.with_url(index_url)
    };
    let builder = builder
        .with_initialization_script(
            "window.external = { invoke: function(arg) { window.ipc.postMessage(arg); } };",
        )
        .with_ipc_handler(move |request| {
            handle_ipc(&ipc_ctx, request.body());
        });

    #[cfg(target_os = "linux")]
    let webview = {
        let vbox = window
            .default_vbox()
            .context("Failed to get the GTK container for the web view")?;
        builder
            .build_gtk(vbox)
            .context("Failed to build a web view")?
    };
    #[cfg(not(target_os = "linux"))]
    let webview = builder
        .build_as_child(&window)
        .context("Failed to build a web view")?;

    let data = ctx.data.clone();
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UiEvent::Eval(script)) => {
                if let Err(e) = webview.evaluate_script(&script) {
                    log::warn!("Failed to evaluate UI script: {}.", e);
                }
            }
            Event::UserEvent(UiEvent::SetPatchInProgress(value)) => {
                if let Ok(mut data) = data.lock() {
                    data.patching_in_progress = value;
                }
            }
            Event::UserEvent(UiEvent::GameStarted) => {
                // The game owns the screen now; the launcher process
                // stays alive hidden so it can come back on exit.
                window.set_visible(false);
            }
            Event::UserEvent(UiEvent::GameExited) => {
                window.set_minimized(false);
                window.set_visible(true);
                window.set_focus();
                if let Err(e) = webview.evaluate_script("friheimGameExited()") {
                    log::warn!("Failed to evaluate UI script: {}.", e);
                }
            }
            Event::UserEvent(UiEvent::Exit) => {
                if data.lock().map(|d| d.game_running).unwrap_or(false) {
                    // Never orphan a running game: closing the
                    // launcher while playing just hides it again.
                    window.set_visible(false);
                } else {
                    if let Ok(data) = data.lock() {
                        let _ = data.patching_thread_tx.try_send(PatcherCommand::Quit);
                    }
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if data.lock().map(|d| d.game_running).unwrap_or(false) {
                    window.set_visible(false);
                } else {
                    if let Ok(data) = data.lock() {
                        let _ = data.patching_thread_tx.try_send(PatcherCommand::Quit);
                    }
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}

fn handle_ipc(ctx: &UiContext, arg: &str) {
    match arg {
        "friheim_status" => send_friheim_status(ctx),
        "auth_status" => handle_auth_status(ctx),
        "auth_logout" => handle_auth_logout(ctx),
        "panel_data" => handle_panel_data(ctx),
        "news_data" => handle_news_data(ctx),
        "realm_status_data" => handle_realm_status_data(ctx),
        "play" => handle_play(ctx),
        "setup" => handle_setup(ctx),
        "exit" => handle_exit(ctx),
        "start_update" => handle_start_update(ctx),
        "periodic_patch_check" => handle_periodic_patch_check(ctx),
        "cancel_update" => handle_cancel_update(ctx),
        "reset_cache" => handle_reset_cache(ctx),
        "manual_patch" => handle_manual_patch(ctx),
        request => handle_json_request(ctx, request),
    }
}

/// Reports local install state to the embedded Friheim page.
fn send_friheim_status(ctx: &UiContext) {
    let (play_path, setup_arguments) = {
        let data = ctx.data.lock().unwrap();
        (
            data.patcher_config.play.path.clone(),
            data.patcher_config.setup.arguments.clone(),
        )
    };
    let dest = setup_arguments
        .windows(2)
        .find(|w| w[0] == "--dest")
        .map(|w| w[1].clone())
        .unwrap_or_else(|| "game-data".to_string());
    let update_status = std::fs::read_to_string("launcher-payload/update-status.json")
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let realm = selected_realm(ctx);
    let realms: Vec<serde_json::Value> = realm_list(ctx)
        .iter()
        .map(|r| serde_json::json!({"id": r.id, "name": r.name, "rates": r.rates}))
        .collect();
    let status = serde_json::json!({
        "realms": realms,
        "realm": realm.id,
        "realmName": realm.name,
        "clientExists": Path::new(&play_path).exists(),
        "dataExists": Path::new(&dest).join("data.grf").exists(),
        "launcherVersion": std::env::var("FRIHEIM_LAUNCHER_VERSION")
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string()),
        "launcherUpdate": update_status,
    });
    ctx.eval(&format!("friheimStatus({})", status));
}

fn friheim_error(ctx: &UiContext, msg: &str) {
    ctx.eval(&format!("friheimError({})", js_string(msg)));
}

/// Play/ticket/launch failures: toast only, keep the verified-ready
/// update state instead of marking the update itself as failed.
fn friheim_play_error(ctx: &UiContext, msg: &str) {
    ctx.eval(&format!("friheimPlayError({})", js_string(msg)));
}

/// Opens the configured game client with the configured arguments.
///
/// This function can create elevated processes on Windows with UAC activated.
fn handle_play(ctx: &UiContext) {
    if ctx.patching_in_progress() {
        friheim_play_error(ctx, "Wait for the update to finish before playing.");
        return;
    }
    // One game instance only: claim the slot before asking for a
    // ticket so double-clicks cannot mint two tickets/clients.
    if !ctx.claim_game_launch() {
        friheim_play_error(ctx, "The game is already running.");
        return;
    }
    // Friheim: Play requires launcher sign-in. The API issues a
    // two-minute single-use ticket; the client never sees a password.
    let ctx = ctx.clone();
    let realm = selected_realm(&ctx);
    // Resolve the gateway before minting the single-use ticket: a
    // broken gateway configuration fails here, never as a plaintext
    // fallback after the ticket exists.
    let gateway = match gateway_for(&ctx) {
        Ok(gateway) => gateway,
        Err(error) => {
            ctx.release_game_launch();
            friheim_play_error(&ctx, &error);
            return;
        }
    };
    // Global account API mints the ticket for the selected realm.
    let api_url = global_api_url(&ctx);
    thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => {
                ctx.release_game_launch();
                friheim_play_error(&ctx, "Account service unavailable.");
                return;
            }
        };
        match runtime.block_on(auth::game_ticket(&realm.id, &api_url)) {
            Ok((username, ticket)) => {
                let client_exe = ctx.data.lock().unwrap().patcher_config.play.path.clone();
                let ticket_path = executable_dir(&client_exe)
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".friheim-ticket");
                if let Err(error) = write_ticket_file(&ticket_path, &username, &ticket) {
                    ctx.release_game_launch();
                    friheim_play_error(&ctx, &format!("Could not prepare game sign-in: {error}"));
                    return;
                }
                let client_arguments = ctx
                    .data
                    .lock()
                    .unwrap()
                    .patcher_config
                    .play
                    .arguments
                    .clone();
                if !start_game_client(&ctx, &client_arguments, &realm, gateway.as_ref()) {
                    ctx.release_game_launch();
                }
            }
            Err(error) => {
                ctx.release_game_launch();
                friheim_play_error(&ctx, &error.to_string());
            }
        }
    });
}

fn write_ticket_file(path: &Path, username: &str, ticket: &str) -> Result<()> {
    fs::write(path, format!("{username}\n{ticket}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Opens the configured 'Setup' software with the configured arguments.
///
/// The Friheim setup tool runs in a thread with its output streamed to
/// the page, so the user sees progress and honest errors instead of a
/// silent spawn. Other setup programs keep the legacy spawn behaviour.
fn handle_setup(ctx: &UiContext) {
    if ctx.patching_in_progress() {
        friheim_error(ctx, "An update is already in progress.");
        return;
    }
    if ctx.game_running() {
        friheim_error(ctx, "Close the game before repairing or reinstalling.");
        return;
    }
    let (setup_exe, setup_arguments, exit_on_success) = {
        let data = ctx.data.lock().unwrap();
        (
            // Self-updated payload tools win over the bundled bootstrap.
            std::env::var("FRIHEIM_FETCH_DATA")
                .ok()
                .filter(|path| Path::new(path).is_file())
                .unwrap_or_else(|| data.patcher_config.setup.path.clone()),
            data.patcher_config.setup.arguments.clone(),
            data.patcher_config.setup.exit_on_success.unwrap_or(false),
        )
    };
    if !setup_exe.contains("friheim-fetch-data") {
        match start_executable(&setup_exe, &setup_arguments) {
            Ok(true) if exit_on_success => ctx.exit(),
            Ok(_) => {}
            Err(e) => friheim_error(ctx, &messages::could_not_start_setup(e)),
        }
        return;
    }
    let ctx = ctx.clone();
    thread::spawn(move || {
        let mut child = match Command::new(&setup_exe)
            .args(&setup_arguments)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                ctx.eval(&format!(
                    "friheimSetupDone(false, {})",
                    js_string(&messages::could_not_start_program(&setup_exe, e))
                ));
                return;
            }
        };
        let mut forwarders = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let ctx = ctx.clone();
            forwarders.push(thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    ctx.eval(&format!("friheimSetupProgress({})", js_string(&line)));
                }
            }));
        }
        if let Some(stderr) = child.stderr.take() {
            let ctx = ctx.clone();
            forwarders.push(thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    ctx.eval(&format!("friheimSetupProgress({})", js_string(&line)));
                }
            }));
        }
        let status = child.wait();
        for f in forwarders {
            let _ = f.join();
        }
        match status {
            Ok(status) if status.success() => {
                ctx.eval("friheimSetupDone(true, '')");
                send_friheim_status(&ctx);
                if exit_on_success {
                    ctx.exit();
                }
            }
            Ok(status) => ctx.eval(&format!(
                "friheimSetupDone(false, {})",
                js_string(&messages::setup_tool_exited(status))
            )),
            Err(e) => ctx.eval(&format!(
                "friheimSetupDone(false, {})",
                js_string(&messages::could_not_wait_for_setup(e))
            )),
        }
    });
}

/// Exits the patcher cleanly.
fn handle_exit(ctx: &UiContext) {
    ctx.exit();
}

/// Lightweight periodic patch check. The page schedules this every
/// 30 seconds while idle (with offline backoff); Rust re-checks the
/// game/update guards here so a stale timer can never start network
/// work under a running game or a full update. Only verified metadata
/// is read — a changed fingerprint asks the page to run the existing
/// full update flow.
fn handle_periodic_patch_check(ctx: &UiContext) {
    if !ctx.claim_patch_check() {
        ctx.eval("friheimPatchCheck({state:'skipped'})");
        return;
    }
    let config = ctx.data.lock().unwrap().patcher_config.clone();
    let ctx = ctx.clone();
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let payload = match runtime {
            Ok(runtime) => match runtime.block_on(crate::patch_check::check_for_patches(&config)) {
                Ok(check) => serde_json::json!({
                    "state": "ok",
                    "fingerprint": check.fingerprint,
                    "manifestVersion": check.manifest_version,
                    "patchCount": check.patch_count,
                }),
                Err(error) => {
                    log::warn!("Periodic patch check unavailable: {error:#}");
                    serde_json::json!({ "state": "unavailable" })
                }
            },
            Err(error) => {
                log::warn!("Periodic patch check runtime failed: {error}");
                serde_json::json!({ "state": "unavailable" })
            }
        };
        ctx.release_patch_check();
        ctx.eval(&format!("friheimPatchCheck({payload})"));
    });
}

/// Starts the patching task/thread.
fn handle_start_update(ctx: &UiContext) {
    if ctx.game_running() {
        // Updates never run under a live game client.
        ctx.eval("notificationInProgress()");
        return;
    }
    // No real patch server yet: never chase placeholder URLs.
    let placeholder = ctx
        .data
        .lock()
        .unwrap()
        .patcher_config
        .web
        .patch_servers
        .iter()
        .any(|server| {
            server.plist_url.contains("example.invalid")
                || server.patch_url.contains("example.invalid")
        });
    if placeholder {
        friheim_error(ctx, messages::NO_PATCH_SERVER_YET);
        return;
    }
    // Patching is already in progress, abort.
    let send_res = {
        let data = ctx.data.lock().unwrap();
        if data.patching_in_progress {
            None
        } else {
            Some(data.patching_thread_tx.send(PatcherCommand::StartUpdate))
        }
    };
    match send_res {
        None => ctx.eval("notificationInProgress()"),
        Some(Ok(())) => log::trace!("Sent StartUpdate command to patching thread"),
        Some(Err(_)) => {}
    }
}

/// Cancels the patching task/thread.
fn handle_cancel_update(ctx: &UiContext) {
    let send_res = ctx
        .data
        .lock()
        .unwrap()
        .patching_thread_tx
        .send(PatcherCommand::CancelUpdate);
    if send_res.is_ok() {
        log::trace!("Sent CancelUpdate command to patching thread");
    }
}

/// Resets the patcher cache (which is used to keep track of already applied
/// patches).
fn handle_reset_cache(_ctx: &UiContext) {
    if let Ok(patcher_name) = get_patcher_name() {
        let cache_file_path = PathBuf::from(patcher_name).with_extension("dat");
        if let Err(e) = fs::remove_file(cache_file_path) {
            log::warn!("Failed to remove the cache file: {}", e);
        }
    }
}

/// Asks the user to provide a patch file to apply
fn handle_manual_patch(ctx: &UiContext) {
    if ctx.game_running() {
        ctx.eval("notificationInProgress()");
        return;
    }
    // Patching is already in progress, abort.
    if ctx.data.lock().unwrap().patching_in_progress {
        ctx.eval("notificationInProgress()");
        return;
    }

    let opt_path = tfd::open_file_dialog(
        "Select a file",
        "",
        Some((&["*.thor"], "Patch Files (*.thor)")),
    );
    if let Some(path) = opt_path {
        log::info!("Requesting manual patch '{}'", path);
        let send_res = ctx
            .data
            .lock()
            .unwrap()
            .patching_thread_tx
            .send(PatcherCommand::ApplyPatch(PathBuf::from(path)));
        if send_res.is_ok() {
            log::trace!("Sent ApplyPatch command to patching thread");
        }
    }
}

/// Parses JSON requests (for invoking functions with parameters) and dispatches
/// them to the invoked function.
fn handle_json_request(ctx: &UiContext, request: &str) {
    let result: serde_json::Result<Value> = serde_json::from_str(request);
    match result {
        Err(e) => {
            log::error!("Invalid JSON request: {}", e);
        }
        Ok(json_req) => {
            let function_name = json_req["function"].as_str();
            if let Some(function_name) = function_name {
                let function_params = json_req["parameters"].clone();
                match function_name {
                    "auth_login" => handle_auth_login(ctx, function_params),
                    "auth_register" => handle_auth_register(ctx, function_params),
                    "realm_select" => handle_realm_select(ctx, function_params),
                    "ah_data" => handle_ah_data(ctx, function_params),
                    "ah_action" => handle_ah_action(ctx, function_params),
                    "open_url" => handle_open_url(function_params),
                    _ => {
                        log::error!("Unknown function '{}'", function_name);
                    }
                }
            }
        }
    }
}

/// Parameters expected for launcher account sign-in. The password is
/// used once against the Friheim API and never stored, logged, or
/// passed to the game client as an argument/environment variable.
#[derive(Deserialize)]
struct AuthLoginParameters {
    username: String,
    password: String,
}

/// Realms from config. Older installed configs may predate realms
/// or list only Pure; on the local test stack (loopback Pure API)
/// complete the Pure/Swift/Storm trio so the selector always shows
/// all three. Production configs list realms explicitly and are
/// respected as-is.
fn realm_list(ctx: &UiContext) -> Vec<crate::patcher::config::RealmConfiguration> {
    let data = ctx.data.lock().unwrap();
    let mut realms = data.patcher_config.web.realms.clone();
    let api_url = data
        .patcher_config
        .web
        .api_url
        .clone()
        .unwrap_or_else(|| "http://127.0.0.1:18773".to_string());
    let local = is_local_stack(&api_url, &realms);
    if !local {
        if realms.is_empty() {
            realms.push(crate::patcher::config::RealmConfiguration {
                id: "pure".to_string(),
                name: "Midgard Pure".to_string(),
                rates: "3x EXP".to_string(),
                api_url,
                login_server: "127.0.0.1:6900".to_string(),
            });
        }
        return realms;
    }
    let realm = |id: &str, name: &str, rates: &str, api: &str, login: &str| {
        crate::patcher::config::RealmConfiguration {
            id: id.to_string(),
            name: name.to_string(),
            rates: rates.to_string(),
            api_url: api.to_string(),
            login_server: login.to_string(),
        }
    };
    for fallback in [
        realm(
            "pure",
            "Midgard Pure",
            "3x EXP \u{b7} 2x drops \u{b7} 1x cards",
            &api_url,
            "127.0.0.1:6900",
        ),
        realm(
            "swift",
            "Midgard Swift",
            "10x EXP \u{b7} 5x drops \u{b7} 3x cards",
            "http://127.0.0.1:18774",
            "127.0.0.1:26900",
        ),
        realm(
            "storm",
            "Midgard Storm",
            "50x EXP \u{b7} 10x drops \u{b7} 5x cards",
            "http://127.0.0.1:18775",
            "127.0.0.1:36900",
        ),
    ] {
        if !realms.iter().any(|r| r.id == fallback.id) {
            realms.push(fallback);
        }
    }
    realms.sort_by_key(|r| match r.id.as_str() {
        "pure" => 0,
        "swift" => 1,
        "storm" => 2,
        _ => 3,
    });
    realms
}

const REALM_FILE: &str = ".friheim-realm";

fn selected_realm(ctx: &UiContext) -> crate::patcher::config::RealmConfiguration {
    let realms = realm_list(ctx);
    let stored = fs::read_to_string(REALM_FILE)
        .map(|t| t.trim().to_string())
        .unwrap_or_default();
    realms
        .iter()
        .find(|r| r.id == stored)
        .cloned()
        .unwrap_or_else(|| realms[0].clone())
}

/// Global account API base URL: explicit config first, then the
/// Pure realm's API (the global instance), then web.api_url.
/// Sign-in, panel, news and ticket minting all go here; realm APIs
/// serve status/news only and refuse auth.
fn global_api_url(ctx: &UiContext) -> String {
    let configured = {
        let data = ctx.data.lock().unwrap();
        data.patcher_config.web.global_api_url.clone()
    };
    if let Some(url) = configured.filter(|u| !u.trim().is_empty()) {
        return url;
    }
    let realms = realm_list(ctx);
    if let Some(pure) = realms.iter().find(|r| r.id == "pure") {
        return pure.api_url.clone();
    }
    let data = ctx.data.lock().unwrap();
    data.patcher_config
        .web
        .api_url
        .clone()
        .unwrap_or_else(|| realms[0].api_url.clone())
}

fn handle_realm_select(ctx: &UiContext, parameters: Value) {
    let wanted = parameters["realm"].as_str().unwrap_or_default().to_string();
    if realm_list(ctx).iter().any(|r| r.id == wanted) {
        let _ = fs::write(REALM_FILE, format!("{wanted}\n"));
    }
    send_friheim_status(ctx);
    handle_auth_status(ctx);
}

fn send_auth(ctx: &UiContext, username: Option<&str>, error: Option<&str>) {
    let payload = serde_json::json!({
        "username": username,
        "error": error,
    });
    ctx.eval(&format!("friheimAuth({})", payload));
}

fn handle_auth_login(ctx: &UiContext, parameters: Value) {
    let params: AuthLoginParameters = match serde_json::from_value(parameters) {
        Ok(params) => params,
        Err(_) => {
            send_auth(ctx, None, Some("Sign-in failed."));
            return;
        }
    };
    let ctx = ctx.clone();
    let api_url = global_api_url(&ctx);
    thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => {
                send_auth(&ctx, None, Some("Account service unavailable."));
                return;
            }
        };
        match runtime.block_on(auth::login(&api_url, &params.username, &params.password)) {
            Ok(session) => send_auth(&ctx, Some(&session.username), None),
            Err(_) => send_auth(
                &ctx,
                None,
                Some("Sign-in failed. One Friheim account works on every server - check your username and password."),
            ),
        }
    });
}

/// Parameters expected for launcher account creation without SSO.
/// The password is used once against the global account API and
/// never stored, logged, or passed to the game client.
#[derive(Deserialize)]
struct AuthRegisterParameters {
    username: String,
    email: String,
    sex: String,
    password: String,
    #[serde(rename = "elapsedMs")]
    elapsed_ms: u64,
}

fn handle_auth_register(ctx: &UiContext, parameters: Value) {
    let params: AuthRegisterParameters = match serde_json::from_value(parameters) {
        Ok(params) => params,
        Err(_) => {
            send_auth(
                ctx,
                None,
                Some("Registration failed. Check the form and try again."),
            );
            return;
        }
    };
    let ctx = ctx.clone();
    let api_url = global_api_url(&ctx);
    thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => {
                send_auth(&ctx, None, Some("Account service unavailable."));
                return;
            }
        };
        match runtime.block_on(auth::register(
            &api_url,
            &params.username,
            &params.email,
            &params.sex,
            &params.password,
            params.elapsed_ms,
        )) {
            Ok(session) => send_auth(&ctx, Some(&session.username), None),
            // Relay the API message: closed registration, taken
            // username/email and throttling must read honestly.
            Err(error) => send_auth(&ctx, None, Some(&error.to_string())),
        }
    });
}

fn handle_auth_status(ctx: &UiContext) {
    let ctx = ctx.clone();
    let api_url = global_api_url(&ctx);
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let session = runtime
            .ok()
            .and_then(|runtime| runtime.block_on(auth::current_account(&api_url)));
        send_auth(
            &ctx,
            session.as_ref().map(|session| session.username.as_str()),
            None,
        );
    });
}

fn handle_auth_logout(ctx: &UiContext) {
    let ctx = ctx.clone();
    let api_url = global_api_url(&ctx);
    thread::spawn(move || {
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            runtime.block_on(auth::logout(&api_url));
        } else {
            auth::clear_session();
        }
        send_auth(&ctx, None, None);
    });
}

fn handle_panel_data(ctx: &UiContext) {
    let ctx = ctx.clone();
    let realm = selected_realm(&ctx);
    let api_url = global_api_url(&ctx);
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let mut payload = match runtime {
            Ok(runtime) => runtime
                .block_on(auth::panel_data(&realm.id, &api_url))
                .unwrap_or_else(|_| serde_json::json!({ "error": "panel_unavailable" })),
            Err(_) => serde_json::json!({ "error": "panel_unavailable" }),
        };
        // Tag the payload with the realm it was fetched for, so the
        // page can drop a stale response after a realm switch
        // instead of showing one realm's characters on another.
        if let Some(object) = payload.as_object_mut() {
            object.insert("realm".to_string(), serde_json::json!(realm.id));
        }
        ctx.eval(&format!("friheimPanel({})", payload));
    });
}

/// News/devlog from the global account API. Offline or a
/// dead API yields an honest error payload; the page says so and
/// Play/update state is untouched.
fn handle_news_data(ctx: &UiContext) {
    let ctx = ctx.clone();
    let api_url = global_api_url(&ctx);
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let payload = match runtime {
            Ok(runtime) => runtime
                .block_on(auth::news(&api_url))
                .unwrap_or_else(|_| serde_json::json!({ "error": "news_unavailable" })),
            Err(_) => serde_json::json!({ "error": "news_unavailable" }),
        };
        ctx.eval(&format!("friheimNews({})", payload));
    });
}

/// Realm status for the sidebar/support page: one public
/// `/api/status` read per configured realm, in parallel threads.
/// A realm that does not answer is `error: unavailable`; the page
/// must never present it as online.
fn handle_realm_status_data(ctx: &UiContext) {
    let realms = realm_list(ctx);
    let ctx = ctx.clone();
    thread::spawn(move || {
        let mut handles = Vec::new();
        for realm in realms {
            handles.push(thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let status = runtime
                    .ok()
                    .and_then(|runtime| runtime.block_on(auth::realm_status(&realm.api_url)).ok());
                match status {
                    Some(mut value) => {
                        value["id"] = serde_json::json!(realm.id);
                        value
                    }
                    None => serde_json::json!({ "id": realm.id, "error": "unavailable" }),
                }
            }));
        }
        let realms: Vec<Value> = handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect();
        ctx.eval(&format!(
            "friheimRealmStatus({})",
            serde_json::json!({ "realms": realms })
        ));
    });
}

/// Auction House tab for the selected realm (Allan, 2026-12-27):
/// full-screen shared Market UI (Browse, Sell/Publish preview,
/// Buy Orders, My Listings, Claims, History, categories/detail) in the
/// patcher, through the global account API with the launcher
/// session. The realm always comes from Rust's selected realm,
/// never from the page, and the session token never reaches it.
fn handle_ah_data(ctx: &UiContext, parameters: Value) {
    let tab = parameters["tab"].as_str().unwrap_or_default().to_string();
    let params = parameters["params"].clone();
    let ctx = ctx.clone();
    let realm = selected_realm(&ctx);
    let api_url = global_api_url(&ctx);
    thread::spawn(move || {
        let payload = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => {
                runtime.block_on(crate::auction::ah_data(&realm.id, &api_url, &tab, &params))
            }
            Err(_) => serde_json::json!({ "error": "ah_unavailable", "tab": tab }),
        };
        ctx.eval(&format!("friheimAh({})", payload));
    });
}

/// One Auction House intent (buy, cancel listing/order; creating
/// buy orders and collecting claims are in game only). Rust
/// validates ids/amounts; the API/server re-validate
/// ownership and escrow. The result message is relayed honestly.
fn handle_ah_action(ctx: &UiContext, parameters: Value) {
    let action = parameters["action"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let ctx = ctx.clone();
    let realm = selected_realm(&ctx);
    let api_url = global_api_url(&ctx);
    thread::spawn(move || {
        let payload = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(crate::auction::ah_action(
                &realm.id,
                &api_url,
                &action,
                &parameters,
            )),
            Err(_) => serde_json::json!({
                "ok": false,
                "message": "Auction House unavailable right now. Nothing was changed."
            }),
        };
        ctx.eval(&format!("friheimAhAction({})", payload));
    });
}

/// Parameters expected for the open_url function
#[derive(Deserialize)]
struct OpenUrlParameters {
    url: String,
}

/// Opens an URL with the native URL Handler
fn handle_open_url(parameters: Value) {
    let result: serde_json::Result<OpenUrlParameters> = serde_json::from_value(parameters);
    match result {
        Err(e) => log::error!("Invalid arguments given for 'open_url': {}", e),
        Ok(params) => match open::that(params.url) {
            Ok(()) => {}
            Err(why) => {
                log::error!("Error open_url function: '{}'", why);
            }
        },
    }
}

/// The local test stack: loopback Pure API. It completes the realm
/// trio in `realm_list` and enables the local gateway defaults.
fn is_local_stack(api_url: &str, realms: &[RealmConfiguration]) -> bool {
    api_url.contains("127.0.0.1:18773")
        || realms.iter().any(|r| r.api_url.contains("127.0.0.1:18773"))
}

/// The gateway Play passes to the client, if any: configured
/// `web.gateway`, else local-stack defaults when the launcher
/// environment carries the local gateway pin.
fn gateway_for(ctx: &UiContext) -> Result<Option<GatewayConfiguration>, String> {
    let (configured, local) = {
        let data = ctx.data.lock().unwrap();
        let web = &data.patcher_config.web;
        let api_url = web
            .api_url
            .clone()
            .unwrap_or_else(|| "http://127.0.0.1:18773".to_string());
        (web.gateway.clone(), is_local_stack(&api_url, &web.realms))
    };
    resolve_gateway(configured, local, |key| std::env::var(key).ok())
}

/// Starts the game client and keeps the launcher alive hidden until
/// the game exits, then restores the launcher window with Play ready
/// again. Returns false when the client did not start (the caller
/// releases the single-game slot).
fn start_game_client(
    ctx: &UiContext,
    client_arguments: &[String],
    realm: &RealmConfiguration,
    gateway: Option<&GatewayConfiguration>,
) -> bool {
    let client_exe = ctx.data.lock().unwrap().patcher_config.play.path.clone();
    if !Path::new(&client_exe).exists() {
        friheim_play_error(ctx, messages::CLIENT_NOT_INSTALLED);
        return false;
    }
    // The client loads data.grf and friends relative to its own folder.
    let client_directory = executable_dir(&client_exe);
    // RUSTNAROK_CLIENT_SERVER stays for plaintext development and
    // config compatibility; in gateway mode the client ignores that
    // address and dials the gateway ports with FRIHEIM_REALM.
    let mut envs: Vec<(String, String)> = vec![
        (
            "RUSTNAROK_CLIENT_SERVER".to_string(),
            realm.login_server.clone(),
        ),
        ("FRIHEIM_REALM".to_string(), realm.id.clone()),
    ];
    if let Some(gateway) = gateway {
        envs.retain(|(key, _)| key != "FRIHEIM_REALM");
        envs.extend(gateway.client_env(&realm.id));
    }
    let env_refs: Vec<(&str, &str)> = envs
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    match spawn_executable_in_env(
        &client_exe,
        client_arguments,
        client_directory.as_deref(),
        &env_refs,
    ) {
        Ok(Some(process)) => {
            log::info!(
                "Game client started (pid {:?}); launcher hidden",
                process.pid()
            );
            ctx.eval("friheimGameStarted()");
            let _ = ctx.proxy.send_event(UiEvent::GameStarted);
            // Waiter thread: owns the child, clears the self-update
            // PID record and brings the launcher back on exit.
            let ctx = ctx.clone();
            thread::spawn(move || {
                let pid = process.pid();
                match process.wait() {
                    Ok(status) => log::info!("Game client exited: {status:?}"),
                    Err(e) => log::warn!("Failed waiting for game client: {e}"),
                }
                clear_game_pid(pid);
                ctx.release_game_launch();
                let _ = ctx.proxy.send_event(UiEvent::GameExited);
            });
            true
        }
        Ok(None) => {
            friheim_play_error(ctx, "Could not start the client.");
            false
        }
        Err(e) => {
            log::warn!("Failed to start client: {}", e);
            friheim_play_error(ctx, &messages::could_not_start_client(e));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FRIHEIM_INDEX_HTML;

    #[test]
    fn redesign_shell_has_plan_navigation_in_order() {
        let mut last = 0;
        for id in [
            "nav-play",
            "nav-news",
            "nav-charter",
            "nav-panel",
            "nav-auction",
            "nav-tools",
            "nav-settings",
            "nav-support",
        ] {
            let pos = FRIHEIM_INDEX_HTML
                .find(&format!("id=\"{id}\""))
                .unwrap_or_else(|| panic!("missing {id}"));
            assert!(pos > last, "{id} out of order");
            last = pos;
        }
        for marker in [
            "id=\"realm-status-list\"",
            "id=\"btn-play\"",
            "id=\"view-tools\"",
            "id=\"view-support\"",
            "Earned credits",
            "Cosmetic credits",
            "id=\"view-charter\"",
            "Fair-play charter",
            "MVP cards drop at <b>1x</b> on every realm",
            "No surprise wipe",
            "id=\"next-objective\"",
            "function nextObjectiveFor(input)",
            "Create your first character on",
            "showView('charter')",
            "Friheim<span class=\"gold\">◆</span>",
        ] {
            assert!(FRIHEIM_INDEX_HTML.contains(marker), "missing {marker}");
        }
        assert!(!FRIHEIM_INDEX_HTML.contains("MuhRO"));
    }
}
