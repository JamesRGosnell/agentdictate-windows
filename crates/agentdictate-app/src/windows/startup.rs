use agentdictate_core::ClientCommand;
use agentdictate_runtime::IpcClient;
use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Registry::*, StationsAndDesktops::*, Threading::*},
};
pub const DAEMON_SERVICE_NAME: &str = "AgentDictate";
pub const START_SERVICE_ARGUMENT: &str = "--start-service";
pub const SERVICE_ARGUMENT: &str = "--service";
/// The interactive desktop where the user's keyboard hook and taskbar tray live.
const INTERACTIVE_DESKTOP: &str = r"WinSta0\Default";
const DEFAULT_DESKTOP_NAME: &str = "Default";
const DAEMON_DESKTOP_FILE: &str = "daemon-desktop.txt";
/// Test-only escape hatch so isolated-desktop probes never touch the live desktop.
const KEEP_DESKTOP_ENV: &str = "AGENTDICTATE_KEEP_DESKTOP";
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
pub fn sync_startup_with_systemctl(
    entry: &Path,
    service: &Path,
    enabled: bool,
    daemon: &Path,
    _systemctl: &Path,
) -> io::Result<()> {
    sync_startup_command(
        entry,
        service,
        enabled,
        daemon,
        &[SERVICE_ARGUMENT.into()],
        daemon,
        &[SERVICE_ARGUMENT.into()],
        _systemctl,
    )
}
#[allow(clippy::too_many_arguments)]
pub fn sync_startup_command(
    entry: &Path,
    _service: &Path,
    enabled: bool,
    _daemon: &Path,
    _daemon_args: &[String],
    bootstrap: &Path,
    arguments: &[String],
    _systemctl: &Path,
) -> io::Result<()> {
    let command = std::iter::once(bootstrap.as_os_str().to_string_lossy().into_owned())
        .chain(arguments.iter().cloned())
        .map(|arg| quote_argument(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    unsafe {
        let mut key = std::ptr::null_mut();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(r"Software\Microsoft\Windows\CurrentVersion\Run").as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let value = wide(&command);
        let status = if enabled {
            RegSetValueExW(
                key,
                wide("AgentDictate").as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(key, wide("AgentDictate").as_ptr())
        };
        RegCloseKey(key);
        if status != 0 && (status != ERROR_FILE_NOT_FOUND || enabled) {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
    }
    agentdictate_runtime::write_atomic(entry, serde_json::to_string(&enabled)?.as_bytes(), 0o600)
}
fn quote_argument(arg: &str) -> String {
    let mut result = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        if c == '"' {
            result.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
        } else {
            result.extend(std::iter::repeat_n('\\', slashes));
        }
        slashes = 0;
        result.push(c);
    }
    result.extend(std::iter::repeat_n('\\', slashes * 2));
    result.push('"');
    result
}
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
const STILL_ACTIVE: u32 = 259;

/// Name of the Windows desktop the calling thread is currently attached to
/// (for example `"Default"` or an agent sandbox `"exebox-..."`).
#[must_use]
pub fn current_desktop_name() -> Option<String> {
    // SAFETY: GetThreadDesktop returns a handle owned by the system that must
    // not be closed; GetUserObjectInformationW writes into our sized buffer.
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId());
        if desktop.is_null() {
            return None;
        }
        let mut needed: u32 = 0;
        GetUserObjectInformationW(desktop, UOI_NAME, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 || needed > 4096 {
            return None;
        }
        let mut buffer = vec![0u16; (needed as usize).div_ceil(2)];
        let ok = GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        );
        if ok == 0 {
            return None;
        }
        let end = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        let name = String::from_utf16_lossy(&buffer[..end]);
        (!name.is_empty()).then_some(name)
    }
}

fn daemon_desktop_path(runtime: &Path) -> PathBuf {
    runtime.join(DAEMON_DESKTOP_FILE)
}

/// Records the desktop the running daemon attached to, so launchers on the
/// interactive `Default` desktop can detect and heal a stranded daemon.
pub fn record_daemon_desktop(runtime: &Path) {
    let Some(name) = current_desktop_name() else {
        return;
    };
    if let Err(error) =
        agentdictate_runtime::write_atomic(&daemon_desktop_path(runtime), name.as_bytes(), 0o600)
    {
        tracing::warn!(%error, "could not record daemon desktop name");
    }
}

/// Removes the desktop marker when the daemon exits cleanly.
pub fn clear_daemon_desktop(runtime: &Path) {
    let _ = std::fs::remove_file(daemon_desktop_path(runtime));
}

/// Returns the wrong desktop name when a running daemon is stranded off the
/// interactive `Default` desktop.
fn wrong_desktop(recorded: Option<&str>, current: Option<&str>) -> Option<String> {
    let recorded = recorded.map(str::trim).filter(|name| !name.is_empty());
    let current = current.map(str::trim).filter(|name| !name.is_empty());
    match recorded {
        Some(name) if !name.eq_ignore_ascii_case(DEFAULT_DESKTOP_NAME) => Some(name.to_owned()),
        // An older daemon without a desktop marker started from an isolated
        // desktop cannot be distinguished unless the caller itself is on
        // Default and explicitly requests a restart.
        _ => match current {
            Some(_) => None,
            None => None,
        },
    }
}

fn daemon_on_wrong_desktop(runtime: &Path) -> Option<String> {
    let recorded = std::fs::read_to_string(daemon_desktop_path(runtime)).ok();
    wrong_desktop(recorded.as_deref(), current_desktop_name().as_deref())
}

struct ProcessHandle(HANDLE);

impl ProcessHandle {
    fn try_exit_code(&self) -> io::Result<Option<u32>> {
        // SAFETY: `self.0` is a valid process handle owned by this guard.
        unsafe {
            match WaitForSingleObject(self.0, 0) {
                WAIT_OBJECT_0 => {
                    let mut code = 0u32;
                    if GetExitCodeProcess(self.0, &mut code) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok((code != STILL_ACTIVE).then_some(code))
                }
                WAIT_TIMEOUT => Ok(None),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is owned by this guard and closed once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn daemon_command_line(executable: &Path) -> String {
    format!(
        "{} {}",
        quote_argument(&executable.to_string_lossy()),
        quote_argument(SERVICE_ARGUMENT)
    )
}

fn spawn_daemon_on_desktop(
    executable: &Path,
    flags: u32,
    desktop: Option<&str>,
) -> io::Result<ProcessHandle> {
    let app = wide(&executable.to_string_lossy());
    let mut cmd = wide(&daemon_command_line(executable));
    let mut desktop_wide = desktop.map(wide);
    // SAFETY: all wide string pointers remain valid for the duration of
    // CreateProcessW; returned thread handle is closed immediately and the
    // process handle is wrapped in `ProcessHandle`.
    unsafe {
        let mut startup: STARTUPINFOW = std::mem::zeroed();
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        if let Some(target) = desktop_wide.as_mut() {
            startup.lpDesktop = target.as_mut_ptr();
        }
        let mut info: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessW(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            flags,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut info,
        );
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if !info.hThread.is_null() {
            CloseHandle(info.hThread);
        }
        Ok(ProcessHandle(info.hProcess))
    }
}

/// Starts the daemon outside the launcher's job object. A terminal or IDE
/// often runs its children in a kill-on-close job, so a daemon left inside
/// it dies when that session ends. A job that forbids breakaway rejects the
/// flag with ERROR_ACCESS_DENIED; the daemon then starts inside the job.
fn spawn_outside_job<T>(mut spawn: impl FnMut(u32) -> io::Result<T>) -> io::Result<T> {
    match spawn(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB) {
        Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            tracing::warn!(
                "cannot start the daemon outside this job; it will end with its session"
            );
            spawn(CREATE_NO_WINDOW)
        }
        result => result,
    }
}

fn stop_running_daemon(runtime: &Path, timeout: Duration) {
    if let Ok((mut client, _)) = IpcClient::connect(runtime) {
        let _ = client.send(ClientCommand::quit(1));
    } else {
        return;
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if IpcClient::connect(runtime).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Cleanly stops any running daemon and launches a fresh one on `WinSta0\Default`.
pub fn restart_daemon_service(
    runtime: &Path,
    service: &Path,
    executable: &Path,
) -> anyhow::Result<()> {
    stop_running_daemon(runtime, Duration::from_secs(5));
    clear_daemon_desktop(runtime);
    bootstrap_daemon_service(runtime, service, executable)
}

pub fn bootstrap_daemon_service(
    runtime: &Path,
    _service: &Path,
    executable: &Path,
) -> anyhow::Result<()> {
    if IpcClient::connect(runtime).is_ok() {
        if let Some(wrong) = daemon_on_wrong_desktop(runtime) {
            tracing::warn!(
                desktop = %wrong,
                "AgentDictate daemon is running on a non-interactive desktop; restarting it on Default"
            );
            stop_running_daemon(runtime, Duration::from_secs(5));
            clear_daemon_desktop(runtime);
        } else {
            return Ok(());
        }
    }
    let target_desktop = if std::env::var_os(KEEP_DESKTOP_ENV).is_some() {
        None
    } else {
        Some(INTERACTIVE_DESKTOP)
    };
    let child = spawn_outside_job(|flags| {
        spawn_daemon_on_desktop(executable, flags, target_desktop)
    })
    .or_else(|error| {
        if target_desktop.is_some() {
            tracing::warn!(
                %error,
                "could not target WinSta0\\Default directly; retrying with inherited desktop"
            );
            spawn_outside_job(|flags| spawn_daemon_on_desktop(executable, flags, None))
        } else {
            Err(error)
        }
    })?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if IpcClient::connect(runtime).is_ok() {
            return Ok(());
        }
        if let Some(code) = child.try_exit_code()? {
            anyhow::bail!(
                "AgentDictate daemon exited during startup (exit code {code}); see its log"
            );
        }
        if Instant::now() >= deadline {
            anyhow::bail!("AgentDictate daemon did not become ready; see its log");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_paths_are_quoted() {
        assert_eq!(
            quote_argument(r"C:\My Apps\agentdictated.exe"),
            r#""C:\My Apps\agentdictated.exe""#
        );
        assert_eq!(quote_argument("a\"b"), "\"a\\\"b\"");
    }
    #[test]
    fn wrong_desktop_flags_non_default_daemons_only() {
        assert_eq!(
            wrong_desktop(Some("exebox-ABC123"), Some("Default")).as_deref(),
            Some("exebox-ABC123")
        );
        assert_eq!(wrong_desktop(Some("Default"), Some("Default")), None);
        assert_eq!(wrong_desktop(Some("default"), Some("Default")), None);
        assert_eq!(wrong_desktop(None, Some("Default")), None);
    }
    #[test]
    fn daemon_command_line_quotes_executable_and_service_flag() {
        assert_eq!(
            daemon_command_line(Path::new(
                r"C:\Program Files\AgentDictate\agentdictated.exe"
            )),
            r#""C:\Program Files\AgentDictate\agentdictated.exe" "--service""#
        );
    }
    #[test]
    fn current_desktop_name_is_reported() {
        assert!(current_desktop_name().is_some());
    }
    #[test]
    fn the_daemon_breaks_away_from_the_launcher_job_when_allowed() {
        let mut attempts = Vec::new();
        let flags = spawn_outside_job(|flags| {
            attempts.push(flags);
            Ok(flags)
        })
        .unwrap();
        assert_eq!(flags, CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
        assert_eq!(attempts.len(), 1);
    }
    #[test]
    fn a_job_that_forbids_breakaway_still_starts_the_daemon() {
        let mut attempts = Vec::new();
        let flags = spawn_outside_job(|flags| {
            attempts.push(flags);
            if flags & CREATE_BREAKAWAY_FROM_JOB != 0 {
                Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32))
            } else {
                Ok(flags)
            }
        })
        .unwrap();
        assert_eq!(flags, CREATE_NO_WINDOW);
        assert_eq!(
            attempts,
            [
                CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB,
                CREATE_NO_WINDOW
            ]
        );
    }
    #[test]
    fn other_spawn_failures_are_not_retried() {
        let mut attempts = 0;
        let error = spawn_outside_job::<()>(|_| {
            attempts += 1;
            Err(io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_FILE_NOT_FOUND as i32));
        assert_eq!(attempts, 1);
    }
}
