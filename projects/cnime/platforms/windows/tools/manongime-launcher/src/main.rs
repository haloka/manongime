//! The logon task's entry point for the per-user model host (docs/124).
//!
//! It replaces the Windows PowerShell wrapper and keeps its contract: at most one host per
//! installed executable, the host's output written to the user's log files, no console window,
//! and the host's exit code returned so the task's restart-on-failure policy still applies.
//!
//! The host is the one next to the launcher, or the one `--host` names (docs/148): an install
//! set from before docs/124 has no launcher of its own, and the PowerShell wrapper that started
//! its host left an empty terminal window open at every logon.
#![windows_subsystem = "windows"]

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
    TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::core::PWSTR;

/// The branded host first; older install sets only have the internal name.
const HOST_NAMES: [&str; 2] = ["MaNongImeHost.exe", "ime-host-windows.exe"];
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The launcher's own failure; non-zero so the task records it and retries.
const LAUNCH_FAILED: i32 = 2;

#[derive(Debug, PartialEq)]
struct Arguments {
    stdout: PathBuf,
    stderr: PathBuf,
    /// The host to start instead of the one next to the launcher.
    host_path: Option<PathBuf>,
    host: Vec<OsString>,
}

fn main() {
    let arguments = match parse(std::env::args_os().skip(1)) {
        Ok(arguments) => arguments,
        Err(_) => std::process::exit(LAUNCH_FAILED),
    };
    let code = match run(&arguments) {
        Ok(code) => code,
        Err(error) => {
            log_failure(&arguments.stderr, &error);
            LAUNCH_FAILED
        }
    };
    std::process::exit(code);
}

/// `--stdout PATH --stderr PATH [--host PATH] -- HOST_ARGUMENTS...`
fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Arguments, String> {
    let mut stdout = None;
    let mut stderr = None;
    let mut host_path = None;
    let mut arguments = arguments.into_iter();
    loop {
        let flag = arguments
            .next()
            .ok_or("expected -- before the host arguments")?;
        let slot = match flag.to_str() {
            Some("--stdout") => &mut stdout,
            Some("--stderr") => &mut stderr,
            Some("--host") => &mut host_path,
            Some("--") => break,
            _ => return Err(format!("unknown argument: {}", flag.to_string_lossy())),
        };
        let path = PathBuf::from(arguments.next().ok_or("a path flag needs a path")?);
        if !path.is_absolute() || slot.replace(path).is_some() {
            return Err("each path must be given once, as an absolute path".into());
        }
    }
    // Only a model host: the launcher must not become a way to start any program hidden.
    if let Some(path) = &host_path
        && !path.file_name().and_then(|name| name.to_str()).is_some_and(is_host_name)
    {
        return Err(format!("not a model host: {}", path.display()));
    }
    Ok(Arguments {
        stdout: stdout.ok_or("--stdout is required")?,
        stderr: stderr.ok_or("--stderr is required")?,
        host_path,
        host: arguments.collect(),
    })
}

fn run(arguments: &Arguments) -> Result<i32, String> {
    let host = match &arguments.host_path {
        Some(path) if path.is_file() => path.clone(),
        Some(path) => return Err(format!("no model host at {}", path.display())),
        None => {
            let launcher = std::env::current_exe().map_err(|error| error.to_string())?;
            let directory = launcher.parent().ok_or("the launcher has no directory")?;
            HOST_NAMES
                .iter()
                .map(|name| directory.join(name))
                .find(|path| path.is_file())
                .ok_or("no model host next to the launcher")?
        }
    };
    // The host runs from its own folder, wherever the launcher is.
    let directory = host
        .parent()
        .ok_or("the model host has no directory")?
        .to_path_buf();

    // A host the user or an installer already started keeps running; supervise it instead.
    if let Some(process) = oldest_running(&host) {
        return Ok(wait_for(process));
    }

    for log in [&arguments.stdout, &arguments.stderr] {
        if let Some(parent) = log.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
    }
    let stdout = File::create(&arguments.stdout).map_err(|error| error.to_string())?;
    let stderr = File::create(&arguments.stderr).map_err(|error| error.to_string())?;
    let status = Command::new(&host)
        .args(&arguments.host)
        .current_dir(&directory)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|error| format!("{}: {error}", host.display()))?;
    Ok(status.code().unwrap_or(LAUNCH_FAILED))
}

/// The earliest started process in the current session running this executable: the supervisor, not its worker.
fn oldest_running(host: &Path) -> Option<HANDLE> {
    let expected = comparable(host);
    let mut current_session = 0_u32;
    let current_pid = unsafe { GetCurrentProcessId() };
    let filter_session =
        unsafe { ProcessIdToSessionId(current_pid, &raw mut current_session) }.is_ok();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut oldest: Option<(u64, u32, HANDLE)> = None;
    let mut next = unsafe { Process32FirstW(snapshot, &raw mut entry) };
    while next.is_ok() {
        let length = entry.szExeFile.iter().position(|&unit| unit == 0);
        let name = String::from_utf16_lossy(&entry.szExeFile[..length.unwrap_or(0)]);
        let process_id = entry.th32ProcessID;
        if is_host_name(&name)
            && let Some((created, process)) = open_if_running(
                process_id,
                &expected,
                filter_session.then_some(current_session),
            )
        {
            if oldest.is_none_or(|(time, id, _)| (created, process_id) < (time, id)) {
                if let Some((_, _, replaced)) = oldest.replace((created, process_id, process)) {
                    let _ = unsafe { CloseHandle(replaced) };
                }
            } else {
                let _ = unsafe { CloseHandle(process) };
            }
        }
        next = unsafe { Process32NextW(snapshot, &raw mut entry) };
    }
    let _ = unsafe { CloseHandle(snapshot) };
    oldest.map(|(_, _, process)| process)
}

fn open_if_running(
    process_id: u32,
    expected: &str,
    expected_session: Option<u32>,
) -> Option<(u64, HANDLE)> {
    if let Some(session_id) = expected_session {
        let mut proc_session = 0_u32;
        if unsafe { ProcessIdToSessionId(process_id, &raw mut proc_session) }.is_err()
            || proc_session != session_id
        {
            return None;
        }
    }
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            process_id,
        )
    }
    .ok()?;
    let mut text = vec![0_u16; 32_768];
    let mut length = text.len() as u32;
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let matches = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(text.as_mut_ptr()),
            &raw mut length,
        )
    }
    .is_ok()
        && comparable(Path::new(&String::from_utf16_lossy(&text[..length as usize]))) == expected
        && unsafe {
            GetProcessTimes(
                process,
                &raw mut created,
                &raw mut exited,
                &raw mut kernel,
                &raw mut user,
            )
        }
        .is_ok();
    if !matches {
        let _ = unsafe { CloseHandle(process) };
        return None;
    }
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Some((created, process))
}

fn wait_for(process: HANDLE) -> i32 {
    let mut code = LAUNCH_FAILED as u32;
    unsafe {
        let _ = WaitForSingleObject(process, INFINITE);
        let _ = GetExitCodeProcess(process, &raw mut code);
        let _ = CloseHandle(process);
    }
    code as i32
}

fn is_host_name(name: &str) -> bool {
    HOST_NAMES
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(name))
}

/// Windows paths compare case-insensitively; the task may also start us through a `\\?\` path.
fn comparable(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .to_lowercase()
}

fn log_failure(stderr: &Path, error: &str) {
    if let Some(parent) = stderr.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(stderr) {
        let _ = writeln!(file, "launcher error: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn host_arguments_follow_the_separator_unchanged() {
        let parsed = parse(arguments(&[
            "--stdout",
            r"C:\Logs\model-host.stdout.log",
            "--stderr",
            r"C:\Logs\model-host.stderr.log",
            "--",
            "--engine-current",
            r"C:\Program Files\MaNongIme\engine-current.json",
            "--stdout",
            "--host",
        ]))
        .unwrap();
        assert_eq!(parsed.stdout, PathBuf::from(r"C:\Logs\model-host.stdout.log"));
        assert_eq!(parsed.stderr, PathBuf::from(r"C:\Logs\model-host.stderr.log"));
        assert_eq!(parsed.host_path, None);
        assert_eq!(
            parsed.host,
            arguments(&[
                "--engine-current",
                r"C:\Program Files\MaNongIme\engine-current.json",
                "--stdout",
                "--host"
            ])
        );
    }

    #[test]
    fn a_named_host_is_an_absolute_path_to_a_model_host() {
        let host = r"C:\Program Files\CNIME-M0.1\versions\5AB3\model-runtime\MaNongImeHost.exe";
        let parsed = parse(arguments(&[
            "--stdout", r"C:\o.log", "--stderr", r"C:\e.log", "--host", host, "--", "--persistent", "true",
        ]))
        .unwrap();
        assert_eq!(parsed.host_path, Some(PathBuf::from(host)));
        assert_eq!(parsed.host, arguments(&["--persistent", "true"]));
        let older = r"C:\CNIME\model-runtime\ime-host-windows.exe";
        let parsed = parse(arguments(&["--host", older, "--stdout", r"C:\o.log", "--stderr", r"C:\e.log", "--"]))
            .unwrap();
        assert_eq!(parsed.host_path, Some(PathBuf::from(older)));

        let logs = ["--stdout", r"C:\o.log", "--stderr", r"C:\e.log"];
        for named in [
            &["--host", r"model-runtime\MaNongImeHost.exe", "--"][..],
            &["--host", r"C:\Windows\System32\cmd.exe", "--"],
            &["--host", r"C:\a\MaNongImeHost.exe", "--host", r"C:\b\MaNongImeHost.exe", "--"],
            &["--host"],
        ] {
            let invalid = [&logs[..], named].concat();
            assert!(parse(arguments(&invalid)).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn a_named_host_that_is_missing_fails_the_launch() {
        let folder = std::env::temp_dir().join(format!("cnime-launcher-missing-{}", std::process::id()));
        let missing = folder.join("MaNongImeHost.exe");
        let error = run(&Arguments {
            stdout: folder.join("model-host.stdout.log"),
            stderr: folder.join("model-host.stderr.log"),
            host_path: Some(missing.clone()),
            host: Vec::new(),
        })
        .unwrap_err();
        assert!(error.contains(&missing.display().to_string()), "{error}");
        // Nothing is created for a host that is not there; main() records the error itself.
        assert!(!folder.exists());
    }

    #[test]
    fn log_paths_are_required_once_and_absolute() {
        for invalid in [
            &["--stderr", r"C:\e.log", "--"][..],
            &["--stdout", r"C:\o.log", "--stderr", r"C:\e.log"],
            &["--stdout", "o.log", "--stderr", r"C:\e.log", "--"],
            &["--stdout", r"C:\o.log", "--stdout", r"C:\p.log", "--stderr", r"C:\e.log", "--"],
            &["--stdout", r"C:\o.log", "--stderr", r"C:\e.log", "--verbose", "--"],
            &["--stdout"],
        ] {
            assert!(parse(arguments(invalid)).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn paths_compare_without_case_or_verbatim_prefix() {
        assert_eq!(
            comparable(Path::new(r"\\?\C:\Program Files\MaNongIme\model-runtime\MaNongImeHost.exe")),
            comparable(Path::new(r"c:\program files\manongime\Model-Runtime\manongimehost.EXE"))
        );
        assert!(is_host_name("manongimehost.exe"));
        assert!(is_host_name("IME-HOST-WINDOWS.EXE"));
        assert!(!is_host_name("MaNongImeLauncher.exe"));
    }
}
