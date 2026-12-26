use std::io;
use std::process::{Child, Command, ExitStatus, Output};
use std::time::Duration;

/// Default maximum number of attempts when retrying Linux `ETXTBSY` (`os error 26`).
pub const DEFAULT_ETXTBSY_MAX_ATTEMPTS: usize = 50;
const INITIAL_BACKOFF: Duration = Duration::from_millis(1);
const MAX_BACKOFF: Duration = Duration::from_millis(10);

/// Returns `true` if `err` represents Linux `ETXTBSY` (`Text file busy`, `os error 26`).
pub fn is_etxtbsy(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::ExecutableFileBusy || err.raw_os_error() == Some(26)
}

/// Runs `op` with bounded retry and capped exponential backoff whenever it fails
/// with `ETXTBSY` (`ErrorKind::ExecutableFileBusy` or `raw_os_error() == Some(26)`).
///
/// Any other `io::Error` is returned immediately without retrying.
pub fn retry_on_etxtbsy<T, F>(op: F) -> io::Result<T>
where
    F: FnMut() -> io::Result<T>,
{
    retry_on_etxtbsy_with_config(
        DEFAULT_ETXTBSY_MAX_ATTEMPTS,
        INITIAL_BACKOFF,
        MAX_BACKOFF,
        op,
    )
}

fn retry_on_etxtbsy_with_config<T, F>(
    max_attempts: usize,
    initial_delay: Duration,
    max_delay: Duration,
    mut op: F,
) -> io::Result<T>
where
    F: FnMut() -> io::Result<T>,
{
    let attempts = max_attempts.max(1);
    let mut delay = initial_delay;
    for attempt in 0..attempts {
        match op() {
            Ok(val) => return Ok(val),
            Err(err) if is_etxtbsy(&err) && attempt + 1 < attempts => {
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                    delay = delay.saturating_mul(2).min(max_delay);
                } else {
                    std::thread::yield_now();
                }
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("retry loop always returns on final attempt")
}

/// Executes `cmd.output()`, retrying transiently on `ETXTBSY` while preserving all
/// caller `Command` configuration (args, cwd, env, stdio).
pub fn command_output(cmd: &mut Command) -> io::Result<Output> {
    retry_on_etxtbsy(|| cmd.output())
}

/// Executes `cmd.status()`, retrying transiently on `ETXTBSY` while preserving all
/// caller `Command` configuration (args, cwd, env, stdio).
pub fn command_status(cmd: &mut Command) -> io::Result<ExitStatus> {
    retry_on_etxtbsy(|| cmd.status())
}

/// Executes `cmd.spawn()`, retrying transiently on `ETXTBSY` while preserving all
/// caller `Command` configuration (args, cwd, env, stdio).
pub fn command_spawn(cmd: &mut Command) -> io::Result<Child> {
    retry_on_etxtbsy(|| cmd.spawn())
}

/// Extension methods on `std::process::Command` that retry transient `ETXTBSY`
/// (`os error 26`) failures with bounded backoff.
pub trait ExecCommandExt {
    fn output_retry(&mut self) -> io::Result<Output>;
    fn status_retry(&mut self) -> io::Result<ExitStatus>;
    fn spawn_retry(&mut self) -> io::Result<Child>;
}

impl ExecCommandExt for Command {
    fn output_retry(&mut self) -> io::Result<Output> {
        command_output(self)
    }

    fn status_retry(&mut self) -> io::Result<ExitStatus> {
        command_status(self)
    }

    fn spawn_retry(&mut self) -> io::Result<Child> {
        command_spawn(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::Stdio;

    #[test]
    fn retries_executable_file_busy_and_raw_os_error_26_until_success() {
        let mut calls = 0usize;
        let res = retry_on_etxtbsy_with_config(5, Duration::ZERO, Duration::ZERO, || {
            calls += 1;
            match calls {
                1 => Err(io::Error::new(
                    io::ErrorKind::ExecutableFileBusy,
                    "text file busy",
                )),
                2 => Err(io::Error::from_raw_os_error(26)),
                _ => Ok(42),
            }
        });
        assert_eq!(res.expect("should succeed on third attempt"), 42);
        assert_eq!(calls, 3);
    }

    #[test]
    fn propagates_non_retryable_errors_immediately() {
        let mut calls = 0usize;
        let err = retry_on_etxtbsy_with_config(10, Duration::ZERO, Duration::ZERO, || -> io::Result<()> {
            calls += 1;
            Err(io::Error::new(io::ErrorKind::NotFound, "missing binary"))
        })
        .expect_err("should fail immediately");
        assert_eq!(calls, 1, "non-ETXTBSY errors must not be retried");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let mut perm_calls = 0usize;
        let perm_err = retry_on_etxtbsy_with_config(10, Duration::ZERO, Duration::ZERO, || -> io::Result<()> {
            perm_calls += 1;
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        })
        .expect_err("should fail immediately");
        assert_eq!(perm_calls, 1, "PermissionDenied must not be retried");
        assert_eq!(perm_err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn fails_cleanly_after_exhausting_retries() {
        let mut calls = 0usize;
        let err = retry_on_etxtbsy_with_config(4, Duration::ZERO, Duration::ZERO, || -> io::Result<()> {
            calls += 1;
            Err(io::Error::new(
                io::ErrorKind::ExecutableFileBusy,
                "still busy",
            ))
        })
        .expect_err("should fail after exhausting attempts");
        assert_eq!(calls, 4);
        assert!(is_etxtbsy(&err));
        assert_eq!(err.kind(), io::ErrorKind::ExecutableFileBusy);
    }

    #[test]
    fn preserves_command_configuration_across_output_status_and_spawn() {
        let tmp_dir = std::env::temp_dir();

        // output_retry preserves args, env, and cwd
        let out = Command::new("/bin/sh")
            .args(["-c", "printf '%s|%s' \"$ICHOR_TEST_ENV\" \"$PWD\""])
            .env("ICHOR_TEST_ENV", "preserved_val")
            .current_dir(&tmp_dir)
            .output_retry()
            .expect("output_retry should succeed");
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.starts_with("preserved_val|"),
            "expected preserved env in output, got: {}",
            stdout
        );

        // status_retry preserves args and exit code
        let status = Command::new("/bin/sh")
            .args(["-c", "exit 7"])
            .status_retry()
            .expect("status_retry should succeed");
        assert_eq!(status.code(), Some(7));

        // spawn_retry preserves piped stdin/stdout
        let mut child = Command::new("/bin/sh")
            .args(["-c", "cat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn_retry()
            .expect("spawn_retry should succeed");
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(b"hello_spawn")
            .expect("write stdin");
        let spawn_out = child.wait_with_output().expect("wait_with_output");
        assert!(spawn_out.status.success());
        assert_eq!(String::from_utf8_lossy(&spawn_out.stdout), "hello_spawn");
    }
}
