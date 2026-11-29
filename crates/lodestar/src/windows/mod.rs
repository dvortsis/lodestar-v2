//! The Windows runtime (architecture §11): the service entrypoint,
//! below-normal priority, the ephemeral-port warning and the portable
//! build's Restart now ([`relaunch`]).
//!
//! `main` calls [`hook`] first. Elsewhere it's a no-op; the parsing and
//! policy code compiles and is tested on every OS, and only the parts
//! that touch Windows are `cfg(windows)`.
//!
//! The rest of §11's Windows list lives with the code it concerns:
//! `SO_LINGER(0)` on outbound peer sockets in `lodestar-peer-wire`, and
//! retried renames and deletes of mapped index files in `lodestar-search`
//! (B5a/B5b).

#![cfg_attr(not(windows), allow(dead_code))]

pub mod acl;
pub mod launch;
pub mod logfile;
pub mod ports;
pub mod priority;
pub mod process;
pub mod service;
pub mod temp_log;

use std::process::ExitCode;

/// `main`'s hook, before its own argument parsing. For a service command
/// line (none, `serve` or plain `worker`, with an optional `--config
/// <path>`) it runs the whole service when the Service Control Manager
/// started this process, and returns its exit code. Otherwise, for serve,
/// it starts the [`startup`] checks; it returns `None` either way so
/// `main` carries on (an ordinary `worker` run starts as it always did). Any other command, or arguments that don't parse
/// (`main` reports those), is left alone.
pub fn hook() -> Option<ExitCode> {
    #[cfg(windows)]
    {
        // This program's path, before an update can rename the running
        // file aside: the successor is always started from it.
        relaunch::record_program(std::env::current_exe());
        // A copy started by Restart now waits for the old one to hand
        // over and exit, or ends here if it doesn't.
        if let Some(code) = relaunch::wait_if_successor() {
            return Some(code);
        }
        // Restart now for an ordinary run; a service sets its own method,
        // which never runs this.
        crate::system::Restart::global().set_prepare(Box::new(relaunch::start_successor));
        let command = service::service_command(std::env::args_os())?;
        let config_path = command.config.clone();
        let role = command.role;
        if let Some(code) = service::run_if_launched(command) {
            return Some(code);
        }
        // An ordinary `lodestar worker` run starts as it always did.
        if role == service::Role::Worker {
            return None;
        }
        // An unreadable config is `main`'s to report. So is the service's
        // folder: this never reads it, and leaves its check to `main`,
        // which then runs the start-up checks once the folder passes.
        match crate::cli::load_serve_config(
            config_path.as_deref(),
            &crate::cli::Install::here(),
            |k| std::env::var(k).ok(),
            |_| {
                Err(crate::cli::util::Failure::Refused(
                    "the service's folder is main's to check".into(),
                ))
            },
        ) {
            Ok(config) => STARTUP.run_now(|| startup(&config)),
            Err(crate::cli::LoadError::Folder(_)) => STARTUP.defer(),
            Err(crate::cli::LoadError::Config(_)) => {}
        }
    }
    None
}

/// The [`startup`] checks, run exactly once: by [`hook`], or, when it left
/// the service's folder to `main`, by `main` once the folder passes.
pub static STARTUP: Startup = Startup::new();

/// Whether the [`startup`] checks have run, and whether [`hook`] left them
/// to `main`.
#[derive(Debug)]
pub struct Startup {
    deferred: std::sync::atomic::AtomicBool,
    ran: std::sync::atomic::AtomicBool,
}

impl Startup {
    pub const fn new() -> Startup {
        Startup {
            deferred: std::sync::atomic::AtomicBool::new(false),
            ran: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// [`hook`] left them to `main`.
    pub fn defer(&self) {
        self.deferred
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Runs `f` unless the checks have already run.
    pub fn run_now(&self, f: impl FnOnce()) {
        if !self.ran.swap(true, std::sync::atomic::Ordering::SeqCst) {
            f();
        }
    }

    /// `main`'s turn: runs `f` only if [`hook`] left the checks to it and
    /// they haven't run. Whether it ran.
    pub fn run_deferred(&self, f: impl FnOnce()) -> bool {
        let owed = self.deferred.load(std::sync::atomic::Ordering::SeqCst)
            && !self.ran.swap(true, std::sync::atomic::Ordering::SeqCst);
        if owed {
            f();
        }
        owed
    }
}

impl Default for Startup {
    fn default() -> Startup {
        Startup::new()
    }
}

/// Lowers the process priority and checks the port range, on a thread of
/// its own: both run a system tool, which shouldn't hold up the start.
/// They log once a subscriber is installed (`main` installs it just after
/// [`hook`]).
#[cfg(windows)]
pub fn startup(config: &crate::config::Config) {
    let max_sockets = config.pipeline_config().map_or(0, |p| p.pool.max_sockets);
    let _ = std::thread::Builder::new()
        .name("windows-startup".into())
        .spawn(move || {
            wait_for_subscriber();
            priority::apply();
            if max_sockets > 0 {
                ports::check(max_sockets);
            }
        });
}

/// Waits up to 5 s for the global subscriber.
#[cfg(windows)]
fn wait_for_subscriber() {
    for _ in 0..100 {
        if tracing::dispatcher::has_been_set() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// `CREATE_NO_WINDOW`: a console tool started with it opens no window.
const NO_WINDOW: u32 = 0x0800_0000;

/// `NORMAL_PRIORITY_CLASS` (X-win-portable-restart-load). Lodestar lowers
/// itself to below normal ([`priority`]), and Windows starts a
/// below-normal process's children below normal too unless they're given
/// a class. Restart now's processes are given this one, so a busy PC
/// can't starve the hand-over: under load at normal priority, a
/// below-normal PowerShell couldn't even start its watch within a minute.
const NORMAL_PRIORITY: u32 = 0x0000_0020;

/// The creation flags of the copy Restart now starts: normal priority,
/// sharing this process's console. It lowers itself as any start does
/// ([`startup`]), which comes after its wait for this process.
const SUCCESSOR_FLAGS: u32 = NORMAL_PRIORITY;

/// The creation flags of that copy's watch on this process
/// ([`crate::system::restart::predecessor_script`]): no window, and normal
/// priority whatever the copy's own.
const WATCH_FLAGS: u32 = NO_WINDOW | NORMAL_PRIORITY;

/// A command for a tool in `System32`, started as every program Lodestar
/// starts is ([`launch::system_command`]): by absolute path from the
/// Windows folder the kernel names, no window, `System32` as its working
/// folder, and a minimal environment (no relaunch token, no search path
/// from this process). `None` if the Windows folder can't be found.
#[cfg(windows)]
fn system32_command(relative: &str) -> Option<std::process::Command> {
    launch::system_command(relative).ok()
}

/// Windows PowerShell 5.1 from System32 ([`system32_command`]). Its
/// module path isn't passed on, so it uses its own: one inherited from
/// PowerShell 7 (a parent shell, a CI runner) points at modules 5.1 can't
/// load.
#[cfg(windows)]
fn powershell_command() -> Option<std::process::Command> {
    system32_command(r"WindowsPowerShell\v1.0\powershell.exe")
}

/// Restart now for the portable build (architecture §10.10.6): a new copy
/// of the same program with the same arguments takes this one's place.
///
/// - **At the request** ([`start_successor`], run by
///   `Restart::request`), the new copy is started, never through a shell
///   and with no argument added. Its stdin is a pipe from this process,
///   and [`MARKER`] in its environment holds a one-time token. If it can't
///   be started, the request is dropped and this process keeps serving.
/// - **The new copy waits** ([`wait_if_successor`], first thing in
///   [`hook`]) for the token on stdin, which this process writes only once
///   its graceful shutdown is done ([`hand_over`]), then for end of file,
///   which comes as this process exits. A stop instead of a restart
///   (Ctrl+C, a crash) closes the pipe without the token, and the new copy
///   ends quietly. Both waits have deadlines: [`GO_LIMIT`] for the
///   shutdown and [`EXIT_LIMIT`] for the end of file.
/// - **Then it waits for this process itself to have exited**
///   (X-flake-portable-restart): the end of file comes when Windows closes
///   this process's handles, before it has unmapped its files (SQLite's
///   `-shm`, the index), so a store opened then can fail. A watch started
///   first thing ([`crate::system::restart::predecessor_script`]) waits on
///   the process named in the token; past
///   [`crate::system::restart::PREDECESSOR_WAIT`] the new copy refuses to
///   start, before opening anything in the data folder.
/// - **It shares this process's console** and output, so the window it
///   was started in shows the new copy, and Ctrl+C there stops it.
pub mod relaunch {
    use std::ffi::OsString;
    use std::io::Read;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    /// The new copy's environment variable holding the hand-over token.
    pub const MARKER: &str = "LODESTAR_RELAUNCH_TOKEN";
    /// How long the new copy waits for the graceful shutdown.
    pub const GO_LIMIT: Duration = Duration::from_secs(600);
    /// How long it then waits for the old process to exit.
    pub const EXIT_LIMIT: Duration = Duration::from_secs(60);
    /// The longest token line read.
    const MAX_LINE: usize = 128;

    /// This program's path as it was when the process started
    /// ([`record_program`], first thing in [`super::hook`]): the portable
    /// update renames the running file aside and puts the new program at
    /// this path, and the successor is started from the path, never from
    /// wherever the running image now is.
    static PROGRAM: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();

    /// Records [`program`]; only the first call counts.
    pub fn record_program(exe: std::io::Result<std::path::PathBuf>) {
        record_in(&PROGRAM, exe);
    }

    pub(super) fn record_in(
        cell: &std::sync::OnceLock<Option<std::path::PathBuf>>,
        exe: std::io::Result<std::path::PathBuf>,
    ) -> Option<std::path::PathBuf> {
        cell.get_or_init(|| exe.ok()).clone()
    }

    /// The program the successor is started from: the recorded path, or
    /// `current_exe` when nothing was recorded (a test).
    pub fn program() -> std::io::Result<std::path::PathBuf> {
        match PROGRAM.get() {
            Some(Some(p)) => Ok(p.clone()),
            Some(None) => Err(std::io::Error::other(
                "this program's path couldn't be read",
            )),
            None => std::env::current_exe(),
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Handover {
        /// Handed over: start.
        Go,
        /// The old process stopped instead, or never handed over: end.
        Abandoned,
    }

    enum Step {
        Line(Vec<u8>),
        End,
    }

    /// The new copy's side: `Go` once `input` gives `token` on a line of
    /// its own within `go_limit`, then ends (or `exit_limit` passes).
    pub fn await_handover(
        input: impl Read + Send + 'static,
        token: &str,
        go_limit: Duration,
        exit_limit: Duration,
    ) -> Handover {
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::Builder::new()
            .name("relaunch-wait".into())
            .spawn(move || {
                let mut input = input;
                let mut line = Vec::new();
                let mut byte = [0u8; 1];
                loop {
                    match input.read(&mut byte) {
                        Ok(1) if byte[0] == b'\n' => break,
                        Ok(1) if line.len() < MAX_LINE => line.push(byte[0]),
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        // End of file, an error or an overlong line.
                        _ => {
                            let _ = tx.send(Step::End);
                            return;
                        }
                    }
                }
                let _ = tx.send(Step::Line(line));
                let mut sink = [0u8; 64];
                loop {
                    match input.read(&mut sink) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let _ = tx.send(Step::End);
            });
        if reader.is_err() {
            return Handover::Abandoned;
        }
        match rx.recv_timeout(go_limit) {
            Ok(Step::Line(line))
                if line.strip_suffix(b"\r").unwrap_or(&line) == token.as_bytes() => {}
            _ => return Handover::Abandoned,
        }
        // The old process exits next; past the deadline, go ahead anyway.
        let _ = rx.recv_timeout(exit_limit);
        Handover::Go
    }

    /// The new copy: `exe` with `args`, the token in its environment, its
    /// stdin a pipe from this process, its output and console shared.
    pub fn command(exe: &Path, args: impl IntoIterator<Item = OsString>, token: &str) -> Command {
        let mut cmd = Command::new(exe);
        cmd.args(args).env(MARKER, token).stdin(Stdio::piped());
        cmd
    }

    /// A token no other process would write: this process's id and the
    /// time, which only the new copy is given.
    pub fn token() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("lodestar-{}-{nanos}", std::process::id())
    }

    #[cfg(windows)]
    pub use os::{hand_over, start_successor, wait_if_successor};

    #[cfg(windows)]
    pub(super) mod os {
        use std::io::{IsTerminal, Write};
        use std::process::{Child, ExitCode};
        use std::sync::Mutex;

        use super::{EXIT_LIMIT, GO_LIMIT, Handover, MARKER};
        use crate::system::restart::{self, Predecessor};

        /// The copy waiting to take over, and its token.
        static SUCCESSOR: Mutex<Option<(Child, String)>> = Mutex::new(None);
        /// Its stdin once handed over, kept open until this process exits.
        static HANDED: Mutex<Option<Child>> = Mutex::new(None);

        /// For [`super::super::hook`]: `None` unless this process is a copy
        /// started by Restart now; then it waits, and `Some` ends it.
        pub fn wait_if_successor() -> Option<ExitCode> {
            let token = std::env::var(MARKER).ok().filter(|t| !t.is_empty())?;
            // Started from a console by hand, with the variable inherited:
            // there's no old process to wait for.
            if std::io::stdin().is_terminal() {
                return None;
            }
            // Started first, so its start overlaps the old one's shutdown.
            let mut watch = watch_predecessor(&token);
            let log = watch
                .as_mut()
                .and_then(|w| w.stdout.take())
                .map(|out| restart::read_watch(out, std::time::Instant::now));
            let handed = super::await_handover(std::io::stdin(), &token, GO_LIMIT, EXIT_LIMIT);
            let gone = match handed {
                Handover::Go => {
                    let (gone, note) = restart::await_watch(
                        watch.as_mut(),
                        log.as_deref(),
                        restart::PREDECESSOR_WAIT,
                        restart::PREDECESSOR_POLL,
                        std::time::Instant::now,
                        std::thread::sleep,
                    );
                    if let Some(note) = note {
                        eprintln!("{note}");
                    }
                    gone
                }
                Handover::Abandoned => Predecessor::Unknown,
            };
            if let Some(mut w) = watch {
                // Ended already unless the old process is still there.
                let _ = w.kill();
                let _ = w.wait();
            }
            match (handed, gone) {
                (Handover::Abandoned, _) => Some(ExitCode::SUCCESS),
                (Handover::Go, Predecessor::Running) => {
                    eprintln!(
                        "{}",
                        restart::predecessor_refusal(restart::PREDECESSOR_WAIT)
                    );
                    Some(ExitCode::FAILURE)
                }
                (Handover::Go, _) => None,
            }
        }

        /// The watch on the process this copy replaces, named in its token:
        /// a Windows PowerShell with no window that ends once that process
        /// has exited, printing its status on a pipe
        /// ([`restart::watch_command`]). `None` if the token names none or
        /// it can't start.
        ///
        /// It runs at normal priority ([`super::super::WATCH_FLAGS`]), so a
        /// busy PC can't starve it while this copy waits.
        pub(in super::super) fn watch_predecessor(token: &str) -> Option<Child> {
            use std::os::windows::process::CommandExt;
            let old = restart::predecessor_pid(token)?;
            let shell = super::super::powershell_command()?;
            restart::watch_command(shell, old, std::process::id())
                .creation_flags(super::super::WATCH_FLAGS)
                .spawn()
                .ok()
        }

        /// The new copy, at normal priority ([`super::super::SUCCESSOR_FLAGS`])
        /// through the hand-over; it lowers itself once past it.
        fn spawn() -> std::io::Result<(Child, String)> {
            use std::os::windows::process::CommandExt;
            let exe = super::program()?;
            let token = super::token();
            let child = super::command(&exe, std::env::args_os().skip(1), &token)
                .creation_flags(super::super::SUCCESSOR_FLAGS)
                .spawn()?;
            Ok((child, token))
        }

        /// `Restart::request`'s step: starts the copy that takes over.
        pub fn start_successor() -> std::io::Result<()> {
            let started = spawn()?;
            let previous = SUCCESSOR
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replace(started);
            // Only one request runs this; a leftover copy is told nothing,
            // so it ends once its stdin closes.
            drop(previous);
            Ok(())
        }

        fn send(mut child: Child, token: &str) -> std::io::Result<()> {
            if child.try_wait()?.is_some() {
                return Err(std::io::Error::other("the new copy has exited"));
            }
            let stdin = child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no pipe to the new copy"))?;
            stdin.write_all(format!("{token}\n").as_bytes())?;
            stdin.flush()?;
            *HANDED.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
            Ok(())
        }

        /// After the graceful shutdown: hands over to the waiting copy, or,
        /// if it's gone, to a new one, which starts once this process has
        /// exited. An error means no copy takes over.
        pub fn hand_over() -> std::io::Result<()> {
            let waiting = SUCCESSOR.lock().unwrap_or_else(|e| e.into_inner()).take();
            let handed = match waiting {
                Some((child, token)) => send(child, &token),
                None => Err(std::io::Error::other("no copy was started")),
            };
            if handed.is_err() {
                let (child, token) = spawn()?;
                send(child, &token)?;
            }
            lodestar_log::log_event!(crate::logging::events::APP_RELAUNCH);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::relaunch::*;
    use std::io::Read;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// The start-up checks run exactly once: by the hook, or by `main`
    /// when the hook left them to it (S8-07's deferred path).
    #[test]
    fn the_startup_checks_run_exactly_once() {
        let runs = std::cell::Cell::new(0);
        let run = || runs.set(runs.get() + 1);

        // The hook ran them: main has nothing owed.
        let s = super::Startup::new();
        s.run_now(run);
        assert!(!s.run_deferred(run));
        assert_eq!(runs.get(), 1);

        // The hook deferred: main runs them, once.
        runs.set(0);
        let s = super::Startup::new();
        s.defer();
        assert!(s.run_deferred(run));
        assert!(!s.run_deferred(run));
        s.run_now(run);
        assert_eq!(runs.get(), 1);

        // Neither (not a service command line, or a broken config): main
        // runs nothing.
        runs.set(0);
        let s = super::Startup::new();
        assert!(!s.run_deferred(run));
        assert_eq!(runs.get(), 0);
    }

    const LONG: Duration = Duration::from_secs(10);

    /// A pipe end fed from a channel: `None` closes it.
    struct Pipe(mpsc::Receiver<Option<Vec<u8>>>, Vec<u8>);

    impl Read for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            while self.1.is_empty() {
                match self.0.recv() {
                    Ok(Some(bytes)) => self.1 = bytes,
                    _ => return Ok(0),
                }
            }
            let n = buf.len().min(self.1.len());
            buf[..n].copy_from_slice(&self.1[..n]);
            self.1.drain(..n);
            Ok(n)
        }
    }

    fn pipe() -> (mpsc::Sender<Option<Vec<u8>>>, Pipe) {
        let (tx, rx) = mpsc::channel();
        (tx, Pipe(rx, Vec::new()))
    }

    #[test]
    fn the_new_copy_starts_once_handed_over_and_the_old_one_exits() {
        let (tx, input) = pipe();
        tx.send(Some(b"tok-1\n".to_vec())).unwrap();
        tx.send(None).unwrap();
        assert_eq!(await_handover(input, "tok-1", LONG, LONG), Handover::Go);
        // While the old process hasn't exited it waits, up to the limit.
        let (tx, input) = pipe();
        tx.send(Some(b"tok-1\n".to_vec())).unwrap();
        let limit = Duration::from_millis(300);
        let start = Instant::now();
        assert_eq!(await_handover(input, "tok-1", LONG, limit), Handover::Go);
        assert!(start.elapsed() >= limit);
        drop(tx);
    }

    #[test]
    fn a_stop_instead_of_a_restart_ends_the_new_copy() {
        for input in [&b""[..], b"tok", b"other\n", b"tok-1x\n"] {
            let (tx, from) = pipe();
            tx.send(Some(input.to_vec())).unwrap();
            tx.send(None).unwrap();
            assert_eq!(
                await_handover(from, "tok-1", LONG, LONG),
                Handover::Abandoned,
                "{input:?}"
            );
        }
        // An endless line is cut off.
        let (tx, input) = pipe();
        tx.send(Some(vec![b'a'; 4096])).unwrap();
        assert_eq!(await_handover(input, "a", LONG, LONG), Handover::Abandoned);
    }

    #[test]
    fn both_waits_have_deadlines() {
        // No hand-over in time: ends.
        let (_tx, input) = pipe();
        let start = Instant::now();
        let short = Duration::from_millis(100);
        assert_eq!(await_handover(input, "t", short, LONG), Handover::Abandoned);
        assert!(start.elapsed() < LONG);
        // A CRLF line counts.
        let (tx, input) = pipe();
        tx.send(Some(b"t\r\n".to_vec())).unwrap();
        tx.send(None).unwrap();
        assert_eq!(await_handover(input, "t", LONG, LONG), Handover::Go);
    }

    #[test]
    fn the_successor_is_started_from_the_path_recorded_at_start() {
        let cell = std::sync::OnceLock::new();
        let started = std::path::PathBuf::from(r"C:\app\lodestar.exe");
        assert_eq!(
            super::relaunch::record_in(&cell, Ok(started.clone())),
            Some(started.clone())
        );
        // The running file renamed aside afterwards changes nothing.
        let renamed = std::path::PathBuf::from(r"C:\app\data\bin\previous.exe");
        assert_eq!(
            super::relaunch::record_in(&cell, Ok(renamed)),
            Some(started)
        );
        // A path that couldn't be read is never guessed later.
        let unread = std::sync::OnceLock::new();
        assert_eq!(
            super::relaunch::record_in(&unread, Err(std::io::Error::other("no"))),
            None
        );
    }

    /// Every tool the updater runs (the ACL checks' PowerShell, `whoami`)
    /// is started without the relaunch token (PK-win-restart's review).
    #[cfg(windows)]
    #[test]
    fn system_tools_never_get_the_relaunch_token() {
        // The environment is cleared and rebuilt (`launch::minimal_env`):
        // what's set is all a tool gets, and the token isn't among it.
        let clean = |cmd: std::process::Command| {
            let set: Vec<_> = cmd.get_envs().filter(|(_, v)| v.is_some()).collect();
            set.iter()
                .any(|(k, _)| *k == std::ffi::OsStr::new("SystemRoot"))
                && !set
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case(std::ffi::OsStr::new(MARKER)))
        };
        assert!(clean(super::system32_command("whoami.exe").unwrap()));
        assert!(clean(super::powershell_command().unwrap()));
    }

    /// Restart now's processes are started at normal priority, the watch
    /// with no window: the flags Windows reads, pinned on every platform
    /// (the Windows test below checks what they do).
    #[test]
    fn restart_now_starts_its_processes_at_normal_priority() {
        assert_eq!(super::NORMAL_PRIORITY, 0x0000_0020);
        assert_eq!(super::SUCCESSOR_FLAGS, 0x0000_0020);
        assert_eq!(super::WATCH_FLAGS, 0x0800_0020);
        // No other class bit: below normal is 0x4000, above normal 0x8000,
        // high 0x80, idle 0x40, realtime 0x100.
        for other in [0x4000, 0x8000, 0x80, 0x40, 0x100] {
            assert_eq!(super::SUCCESSOR_FLAGS & other, 0);
            assert_eq!(super::WATCH_FLAGS & other, 0);
        }
    }

    /// A copy that Lodestar's below-normal priority was passed down to
    /// still runs its watch at normal priority, so normal-priority load
    /// can't starve it (X-win-portable-restart-load).
    #[cfg(windows)]
    #[test]
    fn the_predecessor_watch_runs_at_normal_priority_from_a_below_normal_copy() {
        use super::priority::{self, Priority};
        // The test binary's own class, put back afterwards whatever it was.
        let before = priority::get(std::process::id()).expect("the test's priority");
        struct Restore(String);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = priority::set_class(std::process::id(), &self.0);
            }
        }
        priority::set(std::process::id(), Priority::BelowNormal).expect("lowered");
        let _restore = Restore(before);
        assert_eq!(
            priority::get(std::process::id()).as_deref(),
            Ok("BelowNormal")
        );
        // A token naming this process: the watch waits on it until killed.
        let token = format!("lodestar-{}-1", std::process::id());
        let mut watch = super::relaunch::os::watch_predecessor(&token).expect("the watch starts");
        let class = priority::get(watch.id());
        let _ = watch.kill();
        let _ = watch.wait();
        assert_eq!(class.as_deref(), Ok("Normal"));
    }

    #[test]
    fn the_new_copy_gets_the_same_arguments_and_nothing_more() {
        let args = ["serve", "--config", "C:\\a b\\c.toml"].map(std::ffi::OsString::from);
        let cmd = command(std::path::Path::new("lodestar.exe"), args.clone(), "tok");
        assert_eq!(cmd.get_program(), "lodestar.exe");
        assert!(cmd.get_args().eq(args.iter().map(|a| a.as_os_str())));
        let envs: Vec<_> = cmd.get_envs().collect();
        assert_eq!(
            envs,
            vec![(
                std::ffi::OsStr::new(MARKER),
                Some(std::ffi::OsStr::new("tok"))
            )]
        );
        assert_ne!(token(), "");
    }
}
