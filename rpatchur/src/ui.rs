use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::sync::{Arc, Mutex};

use crate::auth;
use crate::messages;
use crate::patcher::{get_patcher_name, PatcherCommand, PatcherConfiguration};
use crate::process::{executable_dir, start_executable, start_executable_in};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
use tao::window::WindowBuilder;
use tinyfiledialogs as tfd;
use wry::WebViewBuilder;

#[cfg(target_os = "linux")]
use tao::platform::unix::WindowExtUnix;
#[cfg(target_os = "linux")]
use wry::WebViewBuilderExtUnix;

/// Embedded Friheim index page, used until a real patch server exists.
/// Our own HTML/CSS/JS only; no third-party game assets.
const FRIHEIM_INDEX_HTML: &str = include_str!("../assets/friheim-index.html");

/// The placeholder (or empty) index URL means: show the embedded page.
fn is_local_index(index_url: &str) -> bool {
    let url = index_url.trim();
    url.is_empty() || url == "local" || url.contains("example.invalid")
}

/// Events sent to the UI thread from the patching thread or IPC handler.
pub enum UiEvent {
    Eval(String),
    SetPatchInProgress(bool),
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
            PatchingStatus::InstallationInProgress(nb_installed, nb_total) => format!(
                "patchingStatusInstalling({}, {})",
                nb_installed, nb_total
            ),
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
}

/// Creates the event loop whose proxy the patching thread reports through.
pub fn build_event_loop() -> EventLoop<UiEvent> {
    EventLoopBuilder::<UiEvent>::with_user_event().build()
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
    // 780x580 and hid Play below the fold; clamp up and always allow
    // resizing so the native close button remains the only close.
    let width = width.max(780);
    let height = height.max(640);
    let _ = resizable;
    let window = WindowBuilder::new()
        .with_title(title)
        .with_inner_size(LogicalSize::new(width as f64, height as f64))
        .with_min_inner_size(LogicalSize::new(680.0, 560.0))
        .with_resizable(true)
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
            Event::UserEvent(UiEvent::Exit) => {
                if let Ok(data) = data.lock() {
                    let _ = data.patching_thread_tx.try_send(PatcherCommand::Quit);
                }
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if let Ok(data) = data.lock() {
                    let _ = data.patching_thread_tx.try_send(PatcherCommand::Quit);
                }
                *control_flow = ControlFlow::Exit;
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
        "play" => handle_play(ctx),
        "setup" => handle_setup(ctx),
        "exit" => handle_exit(ctx),
        "start_update" => handle_start_update(ctx),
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
    let status = serde_json::json!({
        "clientExists": Path::new(&play_path).exists(),
        "dataExists": Path::new(&dest).join("data.grf").exists(),
    });
    ctx.eval(&format!("friheimStatus({})", status));
}

fn friheim_error(ctx: &UiContext, msg: &str) {
    ctx.eval(&format!("friheimError({})", js_string(msg)));
}

/// Opens the configured game client with the configured arguments.
///
/// This function can create elevated processes on Windows with UAC activated.
fn handle_play(ctx: &UiContext) {
    // Friheim: Play requires launcher sign-in. The API issues a
    // two-minute single-use ticket; the client never sees a password.
    let ctx = ctx.clone();
    let api_url = api_url(&ctx);
    thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => {
                friheim_error(&ctx, "Account service unavailable.");
                return;
            }
        };
        match runtime.block_on(auth::game_ticket(&api_url)) {
            Ok((username, ticket)) => {
                let client_exe = ctx
                    .data
                    .lock()
                    .unwrap()
                    .patcher_config
                    .play
                    .path
                    .clone();
                let ticket_path = executable_dir(&client_exe)
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".friheim-ticket");
                if let Err(error) = write_ticket_file(&ticket_path, &username, &ticket) {
                    friheim_error(&ctx, &format!("Could not prepare game sign-in: {error}"));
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
                start_game_client(&ctx, &client_arguments);
            }
            Err(error) => friheim_error(&ctx, &error.to_string()),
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
    let (setup_exe, setup_arguments, exit_on_success) = {
        let data = ctx.data.lock().unwrap();
        (
            data.patcher_config.setup.path.clone(),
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

/// Starts the patching task/thread.
fn handle_start_update(ctx: &UiContext) {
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

fn api_url(ctx: &UiContext) -> String {
    ctx.data
        .lock()
        .unwrap()
        .patcher_config
        .web
        .api_url
        .clone()
        .unwrap_or_else(|| "http://127.0.0.1:18773".to_string())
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
    let api_url = api_url(&ctx);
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
                Some("Sign-in failed. Check your username and password, or try again later."),
            ),
        }
    });
}

fn handle_auth_status(ctx: &UiContext) {
    let ctx = ctx.clone();
    let api_url = api_url(&ctx);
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
    let api_url = api_url(&ctx);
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

fn start_game_client(ctx: &UiContext, client_arguments: &[String]) {
    let (client_exe, exit_on_success) = {
        let data = ctx.data.lock().unwrap();
        (
            data.patcher_config.play.path.clone(),
            data.patcher_config.play.exit_on_success.unwrap_or(true),
        )
    };
    if !Path::new(&client_exe).exists() {
        friheim_error(ctx, messages::CLIENT_NOT_INSTALLED);
        return;
    }
    // The client loads data.grf and friends relative to its own folder.
    let client_directory = executable_dir(&client_exe);
    match start_executable_in(&client_exe, client_arguments, client_directory.as_deref()) {
        Ok(success) => {
            if success {
                log::trace!("Client started");
                if exit_on_success {
                    ctx.exit();
                }
            }
        }
        Err(e) => {
            log::warn!("Failed to start client: {}", e);
            friheim_error(ctx, &messages::could_not_start_client(e));
        }
    }
}
