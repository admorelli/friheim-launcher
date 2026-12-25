use anyhow::Result;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::{Child, ExitStatus};

/// Directory containing an executable, when the configured path has one.
/// The game client loads its data (data.grf, System/, ...) relative to
/// its own folder, so Play must start it there, not in the launcher
/// folder.
pub fn executable_dir(exe_path: &str) -> Option<PathBuf> {
    Path::new(exe_path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// A started child process the launcher can wait for.
///
/// On Unix this owns the `Child`, so Play can hide the launcher, wait
/// for the game to close and then restore the launcher window. The
/// Windows elevation path (`ShellExecuteExW`) does not currently hand
/// back a waitable handle, so `wait` returns `None` there and the
/// launcher stays visible instead of hiding with no way back.
pub struct SpawnedProcess {
    #[cfg(not(windows))]
    child: Child,
    pid: Option<u32>,
}

impl SpawnedProcess {
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    #[cfg(not(windows))]
    pub fn wait(mut self) -> Result<Option<ExitStatus>> {
        Ok(Some(self.child.wait()?))
    }

    #[cfg(windows)]
    pub fn wait(self) -> Result<Option<()>> {
        Ok(None)
    }
}

/// Removes the recorded game PID, but only if it still names `pid`.
/// Launcher self-update uses that file to defer updates while the
/// game is running; a stale file must not block it forever.
pub fn clear_game_pid(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    let recorded = std::fs::read_to_string(".friheim-game.pid")
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok());
    if recorded == Some(pid) {
        let _ = std::fs::remove_file(".friheim-game.pid");
    }
}

/// Starts an executable file in a cross-platform way.
///
/// This is the Windows version.
#[cfg(windows)]
pub fn start_executable<I, S>(exe_path: &str, exe_arguments: I) -> Result<bool>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    start_executable_in(exe_path, exe_arguments, None)
}

/// Same as `start_executable`, with an explicit working directory.
#[cfg(windows)]
pub fn start_executable_in<I, S>(
    exe_path: &str,
    exe_arguments: I,
    working_directory: Option<&Path>,
) -> Result<bool>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    Ok(spawn_executable_in(exe_path, exe_arguments, working_directory)?.is_some())
}

/// Starts an executable and returns the child so the caller can wait
/// for it to exit. `Ok(None)` means the OS reported it did not start.
#[cfg(windows)]
pub fn spawn_executable_in<I, S>(
    exe_path: &str,
    exe_arguments: I,
    working_directory: Option<&Path>,
) -> Result<Option<SpawnedProcess>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    // Fold parameter list into a String
    let exe_parameter = exe_arguments
        .into_iter()
        .fold(String::new(), |a: String, b| a + " " + b.as_ref() + "");
    let started =
        windows::win32_spawn_process_runas(exe_path, &exe_parameter, working_directory)?;
    Ok(started.then_some(SpawnedProcess { pid: None }))
}

/// Windows: environment is inherited, so set it on this process
/// before spawning (realm login server only, never credentials).
#[cfg(windows)]
pub fn spawn_executable_in_env<I, S>(
    exe_path: &str,
    exe_arguments: I,
    working_directory: Option<&Path>,
    envs: &[(&str, &str)],
) -> Result<Option<SpawnedProcess>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    for (key, value) in envs {
        std::env::set_var(key, value);
    }
    spawn_executable_in(exe_path, exe_arguments, working_directory)
}

/// Starts an executable file in a cross-platform way.
///
/// This is the non-Windows version.
#[cfg(not(windows))]
pub fn start_executable<I, S>(exe_path: &str, exe_arguments: I) -> Result<bool>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    start_executable_in(exe_path, exe_arguments, None)
}

/// Same as `start_executable`, with an explicit working directory.
#[cfg(not(windows))]
pub fn start_executable_in<I, S>(
    exe_path: &str,
    exe_arguments: I,
    working_directory: Option<&Path>,
) -> Result<bool>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    Ok(spawn_executable_in(exe_path, exe_arguments, working_directory)?.is_some())
}

/// Starts an executable and returns the child so the caller can wait
/// for it to exit. Play uses this to hide the launcher while the game
/// runs and restore it when the game closes.
#[cfg(not(windows))]
pub fn spawn_executable_in<I, S>(
    exe_path: &str,
    exe_arguments: I,
    working_directory: Option<&Path>,
) -> Result<Option<SpawnedProcess>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    spawn_executable_in_env(exe_path, exe_arguments, working_directory, &[])
}

/// Like spawn_executable_in, with extra environment for the child
/// (Friheim: RUSTNAROK_CLIENT_SERVER selects the realm login server
/// in the single shared client; never credentials).
#[cfg(not(windows))]
pub fn spawn_executable_in_env<I, S>(
    exe_path: &str,
    exe_arguments: I,
    working_directory: Option<&Path>,
    envs: &[(&str, &str)],
) -> Result<Option<SpawnedProcess>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    use std::process::Command;

    let exe_arguments: Vec<String> = exe_arguments
        .into_iter()
        .map(|e| e.as_ref().into())
        .collect();
    // Resolve a relative executable before changing directory: on Unix,
    // Command resolves it against the child's working directory, so
    // "game-data/rustnarok-client" + current_dir("game-data") would look
    // for "game-data/game-data/rustnarok-client" and fail with ENOENT.
    let exe_path = std::fs::canonicalize(exe_path)
        .unwrap_or_else(|_| PathBuf::from(exe_path));
    let mut command = Command::new(&exe_path);
    command.args(exe_arguments);
    for (key, value) in envs {
        command.env(key, value);
    }
    if let Some(directory) = working_directory {
        command.current_dir(directory);
    }
    let child = command.spawn()?;
    let pid = child.id();
    // Record the game PID so launcher self-update never runs while the
    // game client is alive. Stale files are ignored by the updater,
    // and the waiter clears the file when the game exits.
    if exe_path.to_string_lossy().contains("rustnarok-client") {
        let _ = std::fs::write(".friheim-game.pid", format!("{pid}\n"));
    }
    Ok(Some(SpawnedProcess {
        child,
        pid: Some(pid),
    }))
}

// Note: Taken from the rustup project
#[cfg(windows)]
mod windows {
    use anyhow::{anyhow, Result};
    use std::ffi::OsStr;
    use std::path::Path;
    use std::os::windows::ffi::OsStrExt;

    fn to_u16s<S: AsRef<OsStr>>(s: S) -> Result<Vec<u16>> {
        fn inner(s: &OsStr) -> Result<Vec<u16>> {
            let mut maybe_result: Vec<u16> = s.encode_wide().collect();
            if maybe_result.iter().any(|&u| u == 0) {
                return Err(anyhow!("strings passed to WinAPI cannot contain NULs"));
            }
            maybe_result.push(0);
            Ok(maybe_result)
        }
        inner(s.as_ref())
    }

    /// This function is required to start processes that require elevation, from
    /// a non-elevated process.
    pub fn win32_spawn_process_runas<S>(
        path: S,
        parameter: S,
        working_directory: Option<&Path>,
    ) -> Result<bool>
    where
        S: AsRef<OsStr>,
    {
        use std::ptr;
        use winapi::ctypes::c_int;
        use winapi::shared::minwindef::{BOOL, ULONG};
        use winapi::um::shellapi::SHELLEXECUTEINFOW;
        extern "system" {
            pub fn ShellExecuteExW(pExecInfo: *mut SHELLEXECUTEINFOW) -> BOOL;
        }
        const SEE_MASK_CLASSNAME: ULONG = 1;
        const SW_SHOW: c_int = 5;

        // Note: It seems `path` has to be absolute for the class overwrite to work
        let exe_path = std::env::current_dir()?.join(path.as_ref());
        let exe_path = to_u16s(exe_path.to_str().unwrap_or(""))?;
        let parameter = to_u16s(parameter)?;
        let operation = to_u16s("runas")?;
        let class = to_u16s("exefile")?;
        let directory = match working_directory {
            Some(directory) => Some(to_u16s(
                std::env::current_dir()?
                    .join(directory)
                    .to_str()
                    .unwrap_or(""),
            )?),
            None => None,
        };
        let mut execute_info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_CLASSNAME,
            hwnd: ptr::null_mut(),
            lpVerb: operation.as_ptr(),
            lpFile: exe_path.as_ptr(),
            lpParameters: parameter.as_ptr(),
            lpDirectory: directory.as_ref().map_or(ptr::null(), |d| d.as_ptr()),
            nShow: SW_SHOW,
            hInstApp: ptr::null_mut(),
            lpIDList: ptr::null_mut(),
            lpClass: class.as_ptr(),
            hkeyClass: ptr::null_mut(),
            dwHotKey: 0,
            hMonitor: ptr::null_mut(),
            hProcess: ptr::null_mut(),
        };

        let result = unsafe { ShellExecuteExW(&mut execute_info) };
        Ok(result != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_dir_is_the_parent_folder() {
        assert_eq!(
            executable_dir("game-data/rustnarok-client"),
            Some(PathBuf::from("game-data"))
        );
        assert_eq!(executable_dir("rustnarok-client"), None);
    }

    #[cfg(unix)]
    #[test]
    fn start_executable_in_runs_in_the_given_directory() {
        let directory = std::env::temp_dir().join(format!(
            "friheim-process-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let started = start_executable_in(
            "/bin/sh",
            ["-c", "pwd > friheim-cwd.txt"],
            Some(&directory),
        )
        .unwrap();
        assert!(started);
        let output = directory.join("friheim-cwd.txt");
        for _ in 0..100 {
            if output.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let cwd = std::fs::read_to_string(&output).unwrap();
        assert_eq!(
            std::fs::canonicalize(cwd.trim()).unwrap(),
            std::fs::canonicalize(&directory).unwrap()
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn relative_executable_resolves_before_working_directory_change() {
        // Regression: Play used "game-data/rustnarok-client" with
        // current_dir("game-data"), which resolved to
        // "game-data/game-data/rustnarok-client" (ENOENT) even though the
        // client was present and hash-verified.
        let root = std::env::temp_dir().join(format!(
            "friheim-relative-exe-test-{}",
            std::process::id()
        ));
        let game_data = root.join("game-data");
        std::fs::create_dir_all(&game_data).unwrap();
        let script = game_data.join("rustnarok-client");
        std::fs::write(&script, "#!/bin/sh\npwd > cwd.txt\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let previous = std::env::current_dir().unwrap();
        std::env::set_current_dir(&root).unwrap();
        let result = start_executable_in(
            "game-data/rustnarok-client",
            Vec::<String>::new(),
            Some(Path::new("game-data")),
        );
        std::env::set_current_dir(previous).unwrap();
        assert!(result.unwrap());
        let output = game_data.join("cwd.txt");
        for _ in 0..100 {
            if output.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let cwd = std::fs::read_to_string(&output).unwrap();
        assert_eq!(
            std::fs::canonicalize(cwd.trim()).unwrap(),
            std::fs::canonicalize(&game_data).unwrap()
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn spawned_process_can_be_waited_for() {
        // Simulated game client: exits on its own; the launcher waiter
        // must observe the exit instead of the launcher closing first.
        let process = spawn_executable_in(
            "/bin/sh",
            ["-c", "exit 7"],
            None,
        )
        .unwrap()
        .expect("simulated client should start");
        assert!(process.pid().is_some());
        let status = process.wait().unwrap().expect("unix wait status");
        assert_eq!(status.code(), Some(7));
    }
}
