use anyhow::Result;
use std::path::{Path, PathBuf};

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
    // Fold parameter list into a String
    let exe_parameter = exe_arguments
        .into_iter()
        .fold(String::new(), |a: String, b| a + " " + b.as_ref() + "");
    windows::win32_spawn_process_runas(exe_path, &exe_parameter, working_directory)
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
    use std::process::Command;

    let exe_arguments: Vec<String> = exe_arguments
        .into_iter()
        .map(|e| e.as_ref().into())
        .collect();
    let mut command = Command::new(exe_path);
    command.args(exe_arguments);
    if let Some(directory) = working_directory {
        command.current_dir(directory);
    }
    command.spawn().map(|_| Ok(true))?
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
}
