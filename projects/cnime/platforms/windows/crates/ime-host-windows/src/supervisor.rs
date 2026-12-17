use std::collections::VecDeque;
use std::error::Error;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CreateMutexW};
use windows::core::HSTRING;

const SUPERVISE_ARGUMENT: &str = "--supervise";
const MUTEX_NAME: &str = "Local\\MaNongIme.CNIME.HostSupervisor.v1";
const STABLE_RUN: Duration = Duration::from_secs(60);
const CRASH_WINDOW: Duration = Duration::from_secs(60);
const CRASH_LIMIT: usize = 5;
const CIRCUIT_COOLDOWN: Duration = Duration::from_secs(5 * 60);
const RETRY_BACKOFF: [Duration; 4] = [
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];

pub fn requested(arguments: &[String]) -> bool {
    arguments
        .windows(2)
        .any(|pair| pair[0] == SUPERVISE_ARGUMENT && pair[1] == "true")
}

fn input_config_data_dir(arguments: &[String]) -> Option<std::path::PathBuf> {
    arguments
        .windows(2)
        .find(|pair| pair[0] == "--input-config")
        .and_then(|pair| std::path::Path::new(&pair[1]).parent())
        .map(std::path::Path::to_path_buf)
}

pub fn run(arguments: &[String]) -> Result<(), Box<dyn Error>> {
    let _lease = SupervisorLease::acquire()?;
    let child_arguments = strip_supervise(arguments)?;
    let data_dir = input_config_data_dir(&child_arguments);
    let executable = std::env::current_exe()?;
    let mut policy = RestartPolicy::default();

    loop {
        let started = Instant::now();
        let status = Command::new(&executable)
            .args(&child_arguments)
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .and_then(|mut child| child.wait());
        let now = Instant::now();
        let clean_exit = status.as_ref().is_ok_and(std::process::ExitStatus::success);
        if clean_exit {
            return Ok(());
        }
        if let Err(error) = &status {
            eprintln!("ime-host-windows supervisor child launch/wait error: {error}");
            crate::diag_log::write_supervisor_event(
                data_dir.as_deref(),
                crate::diag_log::Level::Error,
                "supervisor_child_launch_error",
                &format!("err={error}"),
            );
        } else if let Ok(status) = &status {
            eprintln!("ime-host-windows supervisor observed child exit: {status}");
            crate::diag_log::write_supervisor_event(
                data_dir.as_deref(),
                crate::diag_log::Level::Warn,
                "supervisor_child_exit",
                &format!("status={status}"),
            );
        }

        match policy.after_failure(now, now.saturating_duration_since(started)) {
            RestartDecision::Backoff(delay) => {
                eprintln!(
                    "ime-host-windows supervisor restart_backoff_ms={}",
                    delay.as_millis()
                );
                crate::diag_log::write_supervisor_event(
                    data_dir.as_deref(),
                    crate::diag_log::Level::Warn,
                    "supervisor_restart_backoff",
                    &format!("delay_ms={}", delay.as_millis()),
                );
                thread::sleep(delay);
            }
            RestartDecision::CircuitOpen(delay) => {
                eprintln!(
                    "ime-host-windows supervisor circuit_open cooldown_ms={}",
                    delay.as_millis()
                );
                crate::diag_log::write_supervisor_event(
                    data_dir.as_deref(),
                    crate::diag_log::Level::Error,
                    "supervisor_circuit_open",
                    &format!("cooldown_ms={}", delay.as_millis()),
                );
                thread::sleep(delay);
                policy.half_open();
            }
        }
    }
}

fn strip_supervise(arguments: &[String]) -> Result<Vec<String>, Box<dyn Error>> {
    if !arguments.len().is_multiple_of(2) {
        return Err("supervised host arguments must be key/value pairs".into());
    }
    let mut stripped = Vec::with_capacity(arguments.len().saturating_sub(2));
    let mut found = false;
    for pair in arguments.chunks_exact(2) {
        if pair[0] == SUPERVISE_ARGUMENT {
            if found || pair[1] != "true" {
                return Err("--supervise must appear exactly once with value true".into());
            }
            found = true;
        } else {
            stripped.extend_from_slice(pair);
        }
    }
    if !found {
        return Err("supervisor invocation is missing --supervise true".into());
    }
    Ok(stripped)
}

struct SupervisorLease(HANDLE);

impl SupervisorLease {
    fn acquire() -> Result<Self, Box<dyn Error>> {
        let name = HSTRING::from(MUTEX_NAME);
        // SAFETY: the name buffer remains live for this call and the returned handle is uniquely
        // owned by the lease. The default DACL scopes access to the current user's logon context.
        let handle = unsafe { CreateMutexW(None, true, &name)? };
        // SAFETY: GetLastError has no pointer preconditions and immediately observes CreateMutexW.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: this branch still owns the handle returned for the existing object.
            let _ = unsafe { CloseHandle(handle) };
            return Err("a CNIME host supervisor is already running in this session".into());
        }
        Ok(Self(handle))
    }
}

impl Drop for SupervisorLease {
    fn drop(&mut self) {
        // SAFETY: the lease owns exactly this mutex handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RestartDecision {
    Backoff(Duration),
    CircuitOpen(Duration),
}

#[derive(Default)]
struct RestartPolicy {
    failures: VecDeque<Instant>,
    retry_index: usize,
}

impl RestartPolicy {
    fn after_failure(&mut self, now: Instant, run_duration: Duration) -> RestartDecision {
        if run_duration >= STABLE_RUN {
            self.failures.clear();
            self.retry_index = 0;
        }
        while self
            .failures
            .front()
            .is_some_and(|failure| now.saturating_duration_since(*failure) > CRASH_WINDOW)
        {
            self.failures.pop_front();
        }
        self.failures.push_back(now);
        if self.failures.len() >= CRASH_LIMIT {
            self.failures.clear();
            self.retry_index = 0;
            return RestartDecision::CircuitOpen(CIRCUIT_COOLDOWN);
        }
        let index = self.retry_index.min(RETRY_BACKOFF.len() - 1);
        self.retry_index = (index + 1).min(RETRY_BACKOFF.len() - 1);
        RestartDecision::Backoff(RETRY_BACKOFF[index])
    }

    fn half_open(&mut self) {
        self.failures.clear();
        self.retry_index = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervise_argument_is_removed_before_child_launch() {
        let arguments = vec![
            "--persistent".to_owned(),
            "true".to_owned(),
            "--supervise".to_owned(),
            "true".to_owned(),
        ];
        assert!(requested(&arguments));
        assert_eq!(
            strip_supervise(&arguments).unwrap(),
            vec!["--persistent".to_owned(), "true".to_owned()]
        );
    }

    #[test]
    fn repeated_crashes_back_off_then_open_the_circuit() {
        let base = Instant::now();
        let mut policy = RestartPolicy::default();
        for (index, expected) in RETRY_BACKOFF.iter().enumerate() {
            assert_eq!(
                policy.after_failure(base + Duration::from_secs(index as u64), Duration::ZERO),
                RestartDecision::Backoff(*expected)
            );
        }
        assert_eq!(
            policy.after_failure(base + Duration::from_secs(4), Duration::ZERO),
            RestartDecision::CircuitOpen(CIRCUIT_COOLDOWN)
        );
    }

    #[test]
    fn stable_run_resets_backoff_and_old_crashes_age_out() {
        let base = Instant::now();
        let mut policy = RestartPolicy::default();
        assert_eq!(
            policy.after_failure(base, Duration::ZERO),
            RestartDecision::Backoff(RETRY_BACKOFF[0])
        );
        assert_eq!(
            policy.after_failure(base + STABLE_RUN, STABLE_RUN),
            RestartDecision::Backoff(RETRY_BACKOFF[0])
        );
        assert_eq!(policy.failures.len(), 1);
    }

    #[test]
    fn input_config_data_dir_parses_even_with_odd_prefix_arguments() {
        let args = vec![
            "--verbose".to_owned(),
            "--input-config".to_owned(),
            r"C:\Users\demo\AppData\Local\MaNongIme\input-config.json".to_owned(),
            "--persistent".to_owned(),
            "true".to_owned(),
        ];
        assert_eq!(
            input_config_data_dir(&args),
            Some(std::path::PathBuf::from(
                r"C:\Users\demo\AppData\Local\MaNongIme"
            ))
        );
        assert_eq!(input_config_data_dir(&["--input-config".to_owned()]), None);
    }
}
