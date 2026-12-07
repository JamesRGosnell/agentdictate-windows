use agentdictate_core::ClientCommand;
use agentdictate_runtime::IpcClient;
use std::{
    ffi::OsStr,
    io,
    os::windows::ffi::OsStrExt,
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
fn wide_os(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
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
const SYNCHRONIZE: u32 = 0x0010_0000;
/// `STATUS_DLL_INIT_FAILED`: returned when `user32.dll` cannot attach to the
/// requested window station/desktop (for example, `WinSta0\Default` from a
/// restricted ACL context).
const STATUS_DLL_INIT_FAILED: u32 = 0xC000_0142;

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

fn format_daemon_desktop_marker(pid: u32, desktop: &str) -> String {
    format!("{pid}\t{desktop}")
}

fn parse_daemon_desktop_marker(raw: &str) -> (Option<u32>, Option<&str>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, None);
    }
    if let Some((pid_str, desktop)) = trimmed.split_once('\t') {
        let pid = pid_str.trim().parse::<u32>().ok();
        let desktop = desktop.trim();
        let desktop = (!desktop.is_empty()).then_some(desktop);
        if pid.is_some() {
            return (pid, desktop);
        }
    }
    (None, Some(trimmed))
}

fn read_daemon_desktop_marker(runtime: &Path) -> Option<(Option<u32>, Option<String>)> {
    let raw = std::fs::read_to_string(daemon_desktop_path(runtime)).ok()?;
    let (pid, desktop) = parse_daemon_desktop_marker(&raw);
    Some((pid, desktop.map(str::to_owned)))
}

/// Records the PID and desktop the running daemon attached to, so launchers on
/// the interactive `Default` desktop can detect and heal a stranded daemon.
/// Called only after acquiring the IPC lock, so overwriting or removing a stale
/// marker is always owned by this daemon.
pub fn record_daemon_desktop(runtime: &Path) {
    let Some(name) = current_desktop_name() else {
        let _ = std::fs::remove_file(daemon_desktop_path(runtime));
        return;
    };
    let marker = format_daemon_desktop_marker(std::process::id(), &name);
    if let Err(error) =
        agentdictate_runtime::write_atomic(&daemon_desktop_path(runtime), marker.as_bytes(), 0o600)
    {
        tracing::warn!(%error, "could not record daemon desktop name");
    }
}

/// Removes the desktop marker only when it belongs to `pid` (or predates PID
/// tagging), preventing an exiting daemon during restart from deleting a
/// freshly spawned daemon's marker.
fn clear_daemon_desktop_for_pid(runtime: &Path, pid: u32) {
    let path = daemon_desktop_path(runtime);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let (recorded_pid, _) = parse_daemon_desktop_marker(&raw);
        if let Some(recorded_pid) = recorded_pid
            && recorded_pid != pid
        {
            return;
        }
    }
    let _ = std::fs::remove_file(path);
}

/// Removes the desktop marker when the current daemon process exits cleanly.
pub fn clear_daemon_desktop(runtime: &Path) {
    clear_daemon_desktop_for_pid(runtime, std::process::id());
}

/// Returns the wrong desktop name when a running daemon is stranded off the
/// interactive `Default` desktop.
fn wrong_desktop(recorded: Option<&str>) -> Option<String> {
    let recorded = recorded.map(str::trim).filter(|name| !name.is_empty());
    match recorded {
        Some(name) if !name.eq_ignore_ascii_case(DEFAULT_DESKTOP_NAME) => Some(name.to_owned()),
        _ => None,
    }
}

fn daemon_on_wrong_desktop(runtime: &Path) -> Option<String> {
    if std::env::var_os(KEEP_DESKTOP_ENV).is_some() {
        return None;
    }
    let (_, desktop) = read_daemon_desktop_marker(runtime)?;
    wrong_desktop(desktop.as_deref())
}

struct ProcessHandle(HANDLE);

impl ProcessHandle {
    fn open_for_wait(pid: u32) -> Option<Self> {
        // Request PROCESS_TERMINATE alongside SYNCHRONIZE so restart can reap
        // a wedged daemon that already released IPC instead of running two
        // daemons competing for global hotkeys and the tray icon.
        // SAFETY: `OpenProcess` returns either NULL or a handle closed on Drop.
        let handle = unsafe { OpenProcess(SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
        if !handle.is_null() {
            return Some(Self(handle));
        }
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        (!handle.is_null()).then_some(Self(handle))
    }

    fn terminate(&self) {
        // SAFETY: `self.0` is a valid process handle owned by this guard.
        unsafe {
            let _ = TerminateProcess(self.0, 1);
        }
    }

    fn wait(&self, timeout: Duration) -> bool {
        let millis = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: `self.0` is a valid process handle owned by this guard.
        unsafe { WaitForSingleObject(self.0, millis) == WAIT_OBJECT_0 }
    }

    fn try_exit_code(&self) -> io::Result<Option<u32>> {
        // SAFETY: `self.0` is a valid process handle owned by this guard.
        unsafe {
            match WaitForSingleObject(self.0, 0) {
                WAIT_OBJECT_0 => {
                    let mut code = 0u32;
                    if GetExitCodeProcess(self.0, &mut code) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Some(code))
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

fn quote_wide_argument(arg: &OsStr) -> Vec<u16> {
    let mut result = vec![b'"' as u16];
    let mut slashes = 0usize;
    for unit in arg.encode_wide() {
        if unit == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        if unit == b'"' as u16 {
            result.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
        } else {
            result.extend(std::iter::repeat_n(b'\\' as u16, slashes));
        }
        slashes = 0;
        result.push(unit);
    }
    result.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    result.push(b'"' as u16);
    result
}

fn daemon_command_line_wide(executable: &Path) -> Vec<u16> {
    let mut cmd = quote_wide_argument(executable.as_os_str());
    cmd.push(b' ' as u16);
    cmd.extend(quote_wide_argument(OsStr::new(SERVICE_ARGUMENT)));
    cmd.push(0);
    cmd
}

fn spawn_daemon_on_desktop(
    executable: &Path,
    flags: u32,
    desktop: Option<&str>,
) -> io::Result<ProcessHandle> {
    let app = wide_os(executable.as_os_str());
    let mut cmd = daemon_command_line_wide(executable);
    let mut desktop_wide = desktop.map(wide);
    let cwd = executable
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| wide_os(parent.as_os_str()));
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
            cwd.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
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

fn stop_running_daemon(
    runtime: &Path,
    ipc_timeout: Duration,
    exit_timeout: Duration,
) -> anyhow::Result<()> {
    let (mut client, _) = match IpcClient::connect(runtime) {
        Ok(connected) => connected,
        Err(_) => return Ok(()),
    };
    // Read the live server PID directly from the named pipe rather than the
    // desktop marker so PID reuse or a missing marker can never wait on the
    // wrong process.
    let old_pid = client.peer_pid().ok();
    let old_process = old_pid.and_then(ProcessHandle::open_for_wait);
    let _ = client.send(ClientCommand::quit(1));
    drop(client);
    let ipc_deadline = Instant::now() + ipc_timeout;
    let mut ipc_gone = false;
    while Instant::now() < ipc_deadline {
        if IpcClient::connect(runtime).is_err() {
            ipc_gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !ipc_gone {
        anyhow::bail!(
            "Existing AgentDictate daemon did not stop within {}s",
            ipc_timeout.as_secs()
        );
    }
    // Give process teardown its own wait budget; if the IPC lock is already
    // released and teardown is wedged, terminate the lingering process so it
    // does not keep holding global hotkeys or the tray icon when the new
    // daemon launches.
    if let Some(process) = old_process
        && !process.wait(exit_timeout)
    {
        tracing::warn!(
            pid = old_pid.unwrap_or_default(),
            wait_secs = exit_timeout.as_secs(),
            "old AgentDictate daemon released IPC but is still tearing down; terminating it before launching replacement"
        );
        process.terminate();
        let _ = process.wait(Duration::from_millis(500));
    }
    Ok(())
}

/// Cleanly stops any running daemon and launches a fresh one on `WinSta0\Default`.
pub fn restart_daemon_service(
    runtime: &Path,
    service: &Path,
    executable: &Path,
) -> anyhow::Result<()> {
    stop_running_daemon(runtime, Duration::from_secs(5), Duration::from_secs(10))?;
    let _ = std::fs::remove_file(daemon_desktop_path(runtime));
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
            stop_running_daemon(runtime, Duration::from_secs(5), Duration::from_secs(10))?;
            let _ = std::fs::remove_file(daemon_desktop_path(runtime));
        } else {
            return Ok(());
        }
    }
    let prefer_interactive = std::env::var_os(KEEP_DESKTOP_ENV).is_none();
    let mut target_desktop = prefer_interactive.then_some(INTERACTIVE_DESKTOP);
    let mut retried_inherited = false;
    loop {
        let child = spawn_outside_job(|flags| {
            spawn_daemon_on_desktop(executable, flags, target_desktop)
        })
        .or_else(|error| {
            if target_desktop.is_some() {
                tracing::warn!(
                    %error,
                    "could not target WinSta0\\Default directly; retrying with inherited desktop"
                );
                target_desktop = None;
                retried_inherited = true;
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
                if code == STATUS_DLL_INIT_FAILED && target_desktop.is_some() && !retried_inherited
                {
                    tracing::warn!(
                        exit_code = format_args!("{code:#010x}"),
                        "daemon could not initialize on WinSta0\\Default; retrying with inherited desktop"
                    );
                    target_desktop = None;
                    retried_inherited = true;
                    break;
                }
                anyhow::bail!(
                    "AgentDictate daemon exited during startup (exit code {code:#010x}); see its log"
                );
            }
            if Instant::now() >= deadline {
                anyhow::bail!("AgentDictate daemon did not become ready; see its log");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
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
            wrong_desktop(Some("exebox-ABC123")).as_deref(),
            Some("exebox-ABC123")
        );
        assert_eq!(wrong_desktop(Some("Default")), None);
        assert_eq!(wrong_desktop(Some("default")), None);
        assert_eq!(wrong_desktop(None), None);
    }
    #[test]
    fn desktop_marker_round_trips_pid_and_guards_foreign_cleanup() {
        assert_eq!(
            parse_daemon_desktop_marker("4242\tDefault"),
            (Some(4242), Some("Default"))
        );
        assert_eq!(
            parse_daemon_desktop_marker("exebox-123"),
            (None, Some("exebox-123"))
        );
        assert_eq!(parse_daemon_desktop_marker("   "), (None, None));

        let dir = tempfile::tempdir().unwrap();
        let path = daemon_desktop_path(dir.path());
        std::fs::write(&path, format_daemon_desktop_marker(200, "Default")).unwrap();
        // Exiting old daemon (PID 100) must not delete the new daemon's (PID 200) marker.
        clear_daemon_desktop_for_pid(dir.path(), 100);
        assert!(path.exists());
        // Owning daemon (PID 200) removes its own marker on exit.
        clear_daemon_desktop_for_pid(dir.path(), 200);
        assert!(!path.exists());
    }
    #[test]
    fn daemon_command_line_quotes_executable_and_service_flag() {
        let wide = daemon_command_line_wide(Path::new(
            r"C:\Program Files\AgentDictate\agentdictated.exe",
        ));
        assert_eq!(wide.last(), Some(&0));
        let rendered = String::from_utf16(&wide[..wide.len() - 1]).unwrap();
        assert_eq!(
            rendered,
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
