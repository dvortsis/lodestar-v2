//! Running a child process with a deadline: the update helper's `msiexec`,
//! its PowerShell checks ([`output_bounded`]) and both Event Log notes (the
//! update helper's and the service's refusal note) go through
//! [`supervise`], so a hung child is always killed and reaped rather than
//! waited on for good (rv-702's N2).
//!
//! This module writes nothing itself: it runs the command it's handed.
//! The Event Log writers are `update/windows/helper.rs` and
//! `windows/service.rs`, which `tests/legal_facts.rs` checks against the
//! Legal Notice's section 5, so the writer's name stays out of this file.
//!
//! Cross-platform: the waiting and the kill are `std`'s, so the tests run
//! on every OS with a real child.

use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The longest a writer waits for its Event Log note to be written. One
/// note takes far less; past it the note is given up (it's best effort),
/// so a hung writer never holds up a rollback, a restart or the service's
/// refusal.
pub const EVENT_LOG_WAIT: Duration = Duration::from_secs(10);

/// How often [`run_bounded`] and [`output_bounded`] look at the child.
const POLL: Duration = Duration::from_millis(50);

/// The most of a child's standard output [`output_bounded`] keeps.
const MAX_OUTPUT: u64 = 16 * 1024 * 1024;
/// The least [`output_bounded`] waits for a child's output once the child
/// has ended, so one that ends right at the limit still has its output read.
const OUTPUT_FLOOR: Duration = Duration::from_secs(1);

/// A started child, as [`supervise`] sees it.
pub trait Started {
    /// `Some(code)` once it has ended (`Some(None)`: with no exit code).
    fn ended(&mut self) -> io::Result<Option<Option<i32>>>;
    /// Ends it and reaps it.
    fn end(&mut self);
}

impl Started for std::process::Child {
    fn ended(&mut self) -> io::Result<Option<Option<i32>>> {
        Ok(self.try_wait()?.map(|s| s.code()))
    }
    /// Reaped only once it's killed (an ended child counts as killed), so
    /// a kill that fails never leaves this waiting.
    fn end(&mut self) {
        if self.kill().is_ok() {
            let _ = self.wait();
        }
    }
}

/// Waits for a started child (`what` names it in errors), ending it at
/// `deadline`. Every error comes after it started, so it's `TimedOut` (the
/// deadline) or `Interrupted` (no exit code, or it couldn't be waited on):
/// the update helper never answers one as "not started" (P-4).
pub fn supervise(
    child: &mut dyn Started,
    what: &str,
    deadline: Duration,
    poll: Duration,
    now: &dyn Fn() -> Instant,
    sleep: &mut dyn FnMut(Duration),
) -> io::Result<i32> {
    let start = now();
    loop {
        match child.ended() {
            Ok(Some(Some(code))) => return Ok(code),
            Ok(Some(None)) => {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    format!("{what} ended without a code"),
                ));
            }
            Err(e) => {
                child.end();
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    format!("waiting for {what}: {e}"),
                ));
            }
            Ok(None) => {}
        }
        if now().saturating_duration_since(start) >= deadline {
            child.end();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{what} ran past its deadline"),
            ));
        }
        sleep(poll);
    }
}

/// Runs `cmd` with no input or output, for at most `limit`: past it the
/// child is killed and reaped, and the call answers `TimedOut`. Through
/// [`supervise`], so the bound and the kill are the ones msiexec gets.
pub fn run_bounded(mut cmd: Command, what: &str, limit: Duration) -> io::Result<i32> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    supervise(
        &mut child,
        what,
        limit,
        POLL,
        &Instant::now,
        &mut std::thread::sleep,
    )
}

/// What [`output_bounded`] collected from a child that ended in time.
#[derive(Debug)]
pub struct Bounded {
    pub code: i32,
    pub stdout: Vec<u8>,
}

/// Runs `cmd` with no input and its errors discarded, collecting its
/// standard output (up to [`MAX_OUTPUT`]), for at most `limit`: past it
/// the child is killed and reaped, and the call answers `TimedOut`. The
/// output is read on a thread while the child runs, so a child that
/// writes more than a pipe holds can't stall, and the read is bounded by
/// the same `limit`, and at least [`OUTPUT_FLOOR`] once the child has
/// ended (a grandchild holding the pipe open can't hold the call).
/// Through [`supervise`], so the kill is the one msiexec gets.
pub fn output_bounded(mut cmd: Command, what: &str, limit: Duration) -> io::Result<Bounded> {
    let start = Instant::now();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (tx, rx) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let read = out.take(MAX_OUTPUT).read_to_end(&mut buf).map(|_| buf);
            let _ = tx.send(read);
        });
    }
    let code = supervise(
        &mut child,
        what,
        limit,
        POLL,
        &Instant::now,
        &mut std::thread::sleep,
    )?;
    match rx.recv_timeout(output_wait(limit, start.elapsed())) {
        Ok(Ok(stdout)) => Ok(Bounded { code, stdout }),
        Ok(Err(e)) => Err(io::Error::new(
            e.kind(),
            format!("reading {what}'s output: {e}"),
        )),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{what}'s output ran past its deadline"),
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other(format!(
            "{what}'s output couldn't be read"
        ))),
    }
}

/// How long [`output_bounded`] waits for the output of a child that has
/// ended, `elapsed` into its `limit`: what's left of it, and at least
/// [`OUTPUT_FLOOR`].
fn output_wait(limit: Duration, elapsed: Duration) -> Duration {
    limit.saturating_sub(elapsed).max(OUTPUT_FLOOR)
}

/// A child that never exits, on either platform: for the tests of every
/// bounded writer.
#[cfg(test)]
pub fn never_exits() -> Command {
    if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 600",
        ]);
        c
    } else {
        let mut c = Command::new("sleep");
        c.arg("600");
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A child that never exits is killed at the limit and the call
    /// answers `TimedOut`, well within the test's 10 s deadline; one that
    /// ends answers its code.
    #[test]
    fn a_hung_child_is_killed_at_its_bound() {
        let start = Instant::now();
        let e = run_bounded(never_exits(), "sleep", Duration::from_millis(300)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(e.to_string().contains("sleep ran past its deadline"), "{e}");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );

        let quick = if cfg!(windows) {
            let mut c = Command::new("cmd.exe");
            c.args(["/C", "exit 3"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "exit 3"]);
            c
        };
        assert_eq!(run_bounded(quick, "exit", EVENT_LOG_WAIT).unwrap(), 3);
        assert!(EVENT_LOG_WAIT >= Duration::from_secs(10));
    }

    fn shell(script: &str) -> Command {
        if cfg!(windows) {
            let mut c = Command::new("cmd.exe");
            c.args(["/C", script]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            c
        }
    }

    /// A child that has ended has its output waited for for what's left of
    /// its limit, and at least the floor, so one that ends right at the
    /// limit isn't read as timed out.
    #[test]
    fn a_child_that_ends_at_its_limit_still_has_its_output_read() {
        let limit = Duration::from_secs(30);
        assert_eq!(
            output_wait(limit, Duration::from_secs(10)),
            Duration::from_secs(20)
        );
        assert_eq!(output_wait(limit, limit), OUTPUT_FLOOR);
        assert_eq!(output_wait(limit, Duration::from_secs(40)), OUTPUT_FLOOR);
        assert!(OUTPUT_FLOOR > Duration::ZERO);
    }

    /// Collected output is bounded the same way: a child that never exits
    /// is killed at the limit, well within the test's 10 s deadline; one
    /// that ends answers its code and its output, however much of it.
    #[test]
    fn a_hung_child_with_output_is_killed_at_its_bound() {
        let start = Instant::now();
        let e = output_bounded(never_exits(), "sleep", Duration::from_millis(300)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );

        let out = output_bounded(
            shell("echo hello&& exit 3"),
            "echo",
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(out.code, 3);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hello");

        // More than a pipe holds.
        if cfg!(unix) {
            let out = output_bounded(
                shell("head -c 1000000 /dev/zero"),
                "head",
                Duration::from_secs(30),
            )
            .unwrap();
            assert_eq!((out.code, out.stdout.len()), (0, 1_000_000));
        }
    }
}
