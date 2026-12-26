//! The companion supervisor against a real process (CMP-4a).
//!
//! **The fake companion is this test binary.** It runs itself filtered to
//! [`fake_companion`] with `FAKE_MODE` in the (cleared) environment; that
//! test then acts out the mode and never returns. Without `FAKE_MODE` it
//! does nothing. So the fake is a real, cargo-built executable on every
//! platform, with no shell script.
//!
//! Every wait is a condition polled against a deadline of at least 10 s.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_companions::CompanionId;
use lodestar_companions::adapter::{
    AdapterError, BoxFuture, GuardedHttp, Health, HealthStatus, ProbeRequest, ProbeResponse, Target,
};
use lodestar_companions::inputs::PortNumber;
use lodestar_companions::manager::Outcome;
use lodestar_companions::supervise::{
    Attention, Companion, EnvName, LogRing, NoHook, Probe, SpawnSpec, State, Status, Stop,
    Supervisor, Timings, pidfile, process,
};
use lodestar_integrations::secret::Secret;
use tokio::sync::watch;

#[cfg(any(target_os = "linux", windows))]
#[path = "../../integrations/tests/support/refused.rs"]
mod refused;

/// Generous: on Windows each start also runs PowerShell, and a crash
/// loop is five starts.
const DEADLINE: Duration = Duration::from_secs(60);
const SECRET: &str = "Hunter2-Very-Secret-Value";

/// The fake companion's modes. Never returns when `FAKE_MODE` is set.
#[test]
fn fake_companion() {
    let Ok(mode) = std::env::var("FAKE_MODE") else {
        return;
    };
    let mut out = std::io::stdout();
    match mode.as_str() {
        "report" => {
            let mut names: Vec<String> = std::env::vars_os()
                .map(|(k, _)| k.to_string_lossy().into_owned())
                .collect();
            names.sort();
            let _ = writeln!(out, "ENV {}", names.join(","));
            let cwd = std::env::current_dir().unwrap_or_default();
            let _ = writeln!(out, "CWD {}", cwd.display());
            let mut buf = [0u8; 16];
            let n = std::io::Read::read(&mut std::io::stdin(), &mut buf);
            let _ = writeln!(out, "STDIN {n:?}");
            // A secret split across two writes, flushed between them.
            let (a, b) = SECRET.split_at(7);
            let _ = write!(out, "secret {a}");
            let _ = out.flush();
            std::thread::sleep(Duration::from_millis(50));
            let _ = writeln!(out, "{b} apikey=abc123");
            let _ = out.flush();
            hang()
        }
        "crash" => std::process::exit(3),
        // Answers HTTP on 127.0.0.1:`FAKE_PORT`, and exits at `GET /exit`.
        "serve" => {
            use std::io::Read;
            let port: u16 = std::env::var("FAKE_PORT")
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or_else(|| panic!("FAKE_PORT"));
            let listener =
                std::net::TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|e| panic!("{e}"));
            let _ = writeln!(out, "READY");
            let _ = out.flush();
            for sock in listener.incoming() {
                let Ok(mut sock) = sock else { continue };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap_or(0);
                let _ = sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"OK\"}",
                );
                if buf[..n].starts_with(b"GET /exit ") {
                    std::process::exit(9);
                }
            }
            hang()
        }
        // Starts a grandchild of its own, as FlareSolverr starts a browser.
        "parent" => {
            let child = std::process::Command::new(std::env::current_exe().unwrap_or_default())
                .args(fake_args())
                .env("FAKE_MODE", "hang")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"));
            let _ = writeln!(out, "CHILD {}", child.id());
            let _ = out.flush();
            // Waits on the grandchild forever (it hangs).
            let mut child = child;
            let _ = child.wait();
            hang()
        }
        "hang" => {
            let _ = writeln!(out, "READY");
            let _ = out.flush();
            hang()
        }
        #[cfg(unix)]
        "stubborn" => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap_or_else(|e| panic!("{e}"));
            rt.block_on(async {
                let mut term =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                        .unwrap_or_else(|e| panic!("{e}"));
                let _ = writeln!(std::io::stdout(), "READY");
                let _ = std::io::stdout().flush();
                loop {
                    term.recv().await;
                    let _ = writeln!(std::io::stdout(), "IGNORED TERM");
                    let _ = std::io::stdout().flush();
                }
            })
        }
        // The work child: supervises one hanging companion.
        "work" => {
            let data = PathBuf::from(std::env::var_os("FAKE_DATA").unwrap_or_default());
            let rt = tokio::runtime::Runtime::new().unwrap_or_else(|e| panic!("{e}"));
            rt.block_on(async move {
                let mut sup = Supervisor::new(data.clone(), Arc::new(NoHook), Timings::default())
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                let mut c = companion(&data, "qbittorrent", "hang", &[]);
                c.spawn.executable =
                    PathBuf::from(std::env::var_os("FAKE_EXE").unwrap_or_default());
                sup.add(c).unwrap_or_else(|e| panic!("{e}"));
                std::future::pending::<()>().await;
            });
            hang()
        }
        _ => std::process::exit(64),
    }
}

fn hang() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

fn id(s: &str) -> CompanionId {
    CompanionId::parse(s).unwrap_or_else(|e| panic!("{e:?}"))
}

/// The arguments that make this binary run [`fake_companion`] only.
fn fake_args() -> Vec<OsString> {
    [
        "fake_companion",
        "--exact",
        "--nocapture",
        "--test-threads=1",
        "-q",
    ]
    .map(OsString::from)
    .to_vec()
}

fn spec(data: &Path, name: &str, mode: &str, extra: &[(&str, &str)]) -> SpawnSpec {
    let mut env = vec![(
        EnvName::parse("FAKE_MODE").unwrap_or_else(|e| panic!("{e}")),
        OsString::from(mode),
    )];
    for (k, v) in extra {
        env.push((
            EnvName::parse(k).unwrap_or_else(|e| panic!("{e}")),
            (*v).into(),
        ));
    }
    SpawnSpec {
        id: id(name),
        executable: std::env::current_exe().unwrap_or_else(|e| panic!("{e}")),
        args: fake_args(),
        env,
        data_dir: data.to_owned(),
        allow_privileged: true,
    }
}

fn companion(data: &Path, name: &str, mode: &str, extra: &[(&str, &str)]) -> Companion {
    Companion {
        spawn: spec(data, name, mode, extra),
        depends_on: Vec::new(),
        probe: None,
        secrets: vec![Secret::new(SECRET)],
        stop: None,
        prepare: None,
    }
}

fn fast() -> Timings {
    Timings {
        backoff_start: Duration::from_millis(10),
        backoff_cap: Duration::from_millis(40),
        crash_window: Duration::from_secs(600),
        crash_limit: 5,
        health_every: Duration::from_millis(50),
        health_failures: 3,
        stop_deadline: Duration::from_millis(500),
    }
}

fn data_dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"))
}

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

async fn wait_status(
    rx: &mut watch::Receiver<Status>,
    what: &str,
    f: impl FnMut(&Status) -> bool,
) -> Status {
    let got = match tokio::time::timeout(DEADLINE, rx.wait_for(f)).await {
        Ok(Ok(s)) => Some(*s),
        _ => None,
    };
    got.unwrap_or_else(|| panic!("waited for {what}; last saw {:?}", *rx.borrow()))
}

/// Waits until it has restarted `n` times, or needs attention, and returns
/// what it saw then. It waits one restart at a time, each with the whole
/// [`DEADLINE`]: a start costs a process spawn, an fsync and, on Windows, a
/// PowerShell identity check, so on a loaded host a run of restarts can take
/// longer than one deadline while each restart still comes. A restart that
/// never comes still fails within one deadline.
async fn wait_restarts(rx: &mut watch::Receiver<Status>, n: u32) -> Status {
    let mut s = *rx.borrow();
    while s.restarts < n && !matches!(s.state, State::NeedsAttention(_)) {
        let next = s.restarts + 1;
        s = wait_status(rx, &format!("restart {next} of {n}"), |s| {
            s.restarts >= next || matches!(s.state, State::NeedsAttention(_))
        })
        .await;
    }
    s
}

async fn wait_line(ring: &LogRing, prefix: &str) -> String {
    let until = Instant::now() + DEADLINE;
    loop {
        if let Some(l) = ring.lines().into_iter().find(|l| l.starts_with(prefix)) {
            return l;
        }
        assert!(
            Instant::now() < until,
            "no {prefix:?} line; saw {:?}",
            ring.lines()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_companion_gets_a_minimal_env_its_folder_and_no_stdin() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        // Its folder is read back whole.
        .with_shows(Arc::new(|| true));
    sup.add(companion(
        data.path(),
        "prowlarr",
        "report",
        &[("X_TEMPLATE", SECRET)],
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    let ring = sup
        .logs(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no ring"));

    let mut env = wait_line(&ring, "ENV ").await;
    // macOS: CoreFoundation, which the fake companion (this test binary)
    // links through the TLS stack, sets `__CF_USER_TEXT_ENCODING` inside
    // the process at start-up when it's missing. It's added by the child
    // after exec, not passed through: the spawn clears the environment.
    if cfg!(target_os = "macos") {
        let names: Vec<&str> = env["ENV ".len()..]
            .split(',')
            .filter(|n| *n != "__CF_USER_TEXT_ENCODING")
            .collect();
        env = format!("ENV {}", names.join(","));
    }
    let mut want = vec!["FAKE_MODE", "X_TEMPLATE"];
    if cfg!(windows) {
        want.extend([
            "APPDATA",
            "PATH",
            "SystemRoot",
            "TEMP",
            "TMP",
            "USERPROFILE",
        ]);
    } else {
        want.push("TMPDIR");
    }
    want.sort();
    assert_eq!(env, format!("ENV {}", want.join(",")));

    let cwd = wait_line(&ring, "CWD ").await;
    let home = process::home_dir(data.path(), &id("prowlarr"));
    assert_eq!(canonical(Path::new(&cwd["CWD ".len()..])), canonical(&home));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&home)
            .map(|m| m.permissions().mode())
            .unwrap_or(0);
        assert_eq!(mode & 0o777, 0o700);
    }
    assert_eq!(wait_line(&ring, "STDIN ").await, "STDIN Ok(0)");

    let secret = wait_line(&ring, "secret ").await;
    assert_eq!(secret, "secret [redacted] apikey=[redacted]");
    assert!(!ring.lines().iter().any(|l| l.contains("Hunter2")));
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn crashes_back_off_then_need_attention_until_restarted() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(data.path(), "prowlarr", "crash", &[]))
        .unwrap_or_else(|e| panic!("{e}"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    wait_restarts(&mut rx, 5).await;
    let s = wait_status(&mut rx, "needs attention", |s| {
        matches!(s.state, State::NeedsAttention(_))
    })
    .await;
    assert_eq!(s.state, State::NeedsAttention(Attention::CrashLoop));
    assert_eq!(s.restarts, 5);
    assert_eq!(s.last_exit, Some(3));
    assert_eq!(Outcome::of(&s), Outcome::Ended(3));
    // It stays there: nothing restarts it.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.changed())
            .await
            .is_err()
    );

    assert!(sup.restart(&id("prowlarr")));
    // Until the first new crash, the status may still read Needs attention.
    wait_status(&mut rx, "restart 6", |s| s.restarts >= 6).await;
    wait_restarts(&mut rx, 10).await;
    let s = wait_status(&mut rx, "a second crash loop", |s| {
        s.restarts == 10 && matches!(s.state, State::NeedsAttention(_))
    })
    .await;
    assert_eq!(s.state, State::NeedsAttention(Attention::CrashLoop));
    sup.shutdown().await;
}

/// A program that ends the moment it starts was started: whenever its end is
/// seen, its exit code is kept.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_ends_at_once_was_started() {
    // Side by side, so its end is met at every moment of a start.
    let mut all = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let data = data_dir();
        let spec = companion(data.path(), "prowlarr", "crash", &[]).spawn;
        all.spawn_blocking(move || {
            let _data = data;
            for round in 0..300 {
                let started = process::spawn(&spec, &NoHook);
                let mut started = started.unwrap_or_else(|e| panic!("round {round}: {e}"));
                let exit = tokio::runtime::Handle::current().block_on(started.child.wait());
                assert_eq!(exit.unwrap().code(), Some(3), "round {round}");
            }
        });
    }
    while let Some(done) = all.join_next().await {
        done.unwrap();
    }
}

/// What has to be done before a start is done before each one, a restart
/// after a crash included, and the program runs only if it worked.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_starts_until_its_preparation_worked() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (asked, ready) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    let mut c = companion(data.path(), "prowlarr", "crash", &[]);
    let (n, ok) = (asked.clone(), ready.clone());
    c.prepare = Some(Arc::new(move || {
        n.fetch_add(1, Ordering::SeqCst);
        ok.load(Ordering::SeqCst) == 1
    }));
    sup.add(c).unwrap_or_else(|e| panic!("{e}"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    wait_restarts(&mut rx, 5).await;
    let s = wait_status(&mut rx, "needs attention", |s| {
        matches!(s.state, State::NeedsAttention(_))
    })
    .await;
    assert_eq!((s.restarts, s.last_exit), (5, None), "it never ran");
    assert_eq!(Outcome::of(&s), Outcome::NotStarted("start_failed"));
    assert_eq!(asked.load(Ordering::SeqCst), 5);

    ready.store(1, Ordering::SeqCst);
    assert!(sup.restart(&id("prowlarr")));
    wait_status(&mut rx, "restart 6", |s| s.restarts >= 6).await;
    wait_restarts(&mut rx, 10).await;
    let s = wait_status(&mut rx, "a second crash loop", |s| {
        s.restarts == 10 && matches!(s.state, State::NeedsAttention(_))
    })
    .await;
    assert_eq!((s.last_exit, s.not_started), (Some(3), None), "it ran");
    assert_eq!(asked.load(Ordering::SeqCst), 10, "once before each run");
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn crashes_outside_the_window_never_need_attention() {
    let data = data_dir();
    let t = Timings {
        crash_window: Duration::from_millis(1),
        ..fast()
    };
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), t)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(data.path(), "prowlarr", "crash", &[]))
        .unwrap_or_else(|e| panic!("{e}"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    let s = wait_restarts(&mut rx, 8).await;
    assert!(!matches!(s.state, State::NeedsAttention(_)), "{s:?}");
    assert!(s.restarts >= 8, "{s:?}");
    sup.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn what_a_companion_starts_is_stopped_with_it() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(data.path(), "flaresolverr", "parent", &[]))
        .unwrap_or_else(|e| panic!("{e}"));
    let ring = sup
        .logs(&id("flaresolverr"))
        .unwrap_or_else(|| panic!("no ring"));
    let line = wait_line(&ring, "CHILD ").await;
    let pid: u32 = line["CHILD ".len()..]
        .parse()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(alive(pid));
    sup.shutdown().await;
    let until = Instant::now() + DEADLINE;
    while alive(pid) {
        assert!(Instant::now() < until, "the grandchild survived");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Running, not a zombie or gone.
#[cfg(target_os = "linux")]
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| {
            s.rfind(')')
                .map(|i| s[i + 1..].trim_start().starts_with(['R', 'S', 'D']))
        })
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
#[test]
fn the_init_hook_kills_only_its_own_children() {
    let data = data_dir();
    records_dir(data.path());
    let mut child = unsupervised(data.path());
    pidfile::record(data.path(), &id("prowlarr"), child.id()).unwrap_or_else(|e| panic!("{e}"));
    // The test process isn't pid 1, so pid 1 isn't this child's parent.
    let done = pidfile::kill_adopted(data.path(), 1).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(done.killed, 0);
    assert!(
        matches!(child.try_wait(), Ok(None)),
        "a stranger's child was killed"
    );
    let me = std::process::id();
    let done = pidfile::kill_adopted(data.path(), me).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(done.killed, 1);
    assert!(wait_exit(&mut child));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_spawn_needs_attention_at_once() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut c = companion(data.path(), "prowlarr", "hang", &[]);
    c.spawn.executable = data.path().join("missing");
    sup.add(c).unwrap_or_else(|e| panic!("{e}"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    let s = wait_status(&mut rx, "needs attention", |s| {
        matches!(s.state, State::NeedsAttention(_))
    })
    .await;
    assert_eq!(
        s.state,
        State::NeedsAttention(Attention::Refused("bad_executable"))
    );
    assert_eq!(s.restarts, 0);
    sup.shutdown().await;
}

/// Set by CI's Linux root step (`.github/workflows/ci.yml`, "companion
/// refusal as root"), which runs [`root_or_an_administrator_is_refused`]
/// alone under `sudo`: the run then must be root, so the refusal is
/// asserted.
const ROOT_RUN: &str = "LODESTAR_TEST_ROOT_RUN";

/// Whether this run must be privileged, so the refusal below can't quietly
/// stop being asserted: CI's root step on Linux, and GitHub's Windows
/// runners, which are administrators.
fn must_be_privileged() -> bool {
    let root_run = std::env::var_os(ROOT_RUN).is_some_and(|v| v == "1");
    let windows_ci =
        cfg!(windows) && std::env::var_os("GITHUB_ACTIONS").is_some_and(|v| v == "true");
    root_run || windows_ci
}

/// `spawn` refuses to start a companion while Lodestar runs as root or an
/// administrator, and starts nothing: no folder, no record, no process.
/// Only `allow_privileged`, honoured only in test builds (`testing`), lets
/// the other tests here run on an administrator's Windows runner.
#[tokio::test(flavor = "multi_thread")]
async fn root_or_an_administrator_is_refused() {
    let privileged = process::privileged();
    if must_be_privileged() {
        #[cfg(unix)]
        assert!(
            rustix::process::geteuid().is_root(),
            "{ROOT_RUN}=1 but not running as root"
        );
        assert_eq!(
            privileged,
            Ok(true),
            "this run must be root or an administrator"
        );
    }
    let data = data_dir();
    let mut s = spec(data.path(), "prowlarr", "hang", &[]);
    s.allow_privileged = false;
    let got = process::spawn(&s, &NoHook);
    match privileged {
        Ok(true) => {
            assert_eq!(got.err(), Some(process::SpawnError::Privileged));
            let left: Vec<_> = std::fs::read_dir(data.path())
                .unwrap_or_else(|e| panic!("{e}"))
                .collect();
            assert!(left.is_empty(), "a refused spawn left {left:?}");
            println!("refused: privileged, nothing started");
        }
        // Unknown fails closed. Windows asks again after a failed probe,
        // so the second answer may be the definite one.
        Err(_) => assert!(
            matches!(
                got.err(),
                Some(process::SpawnError::PrivilegeUnknown | process::SpawnError::Privileged)
            ),
            "spawn didn't fail closed"
        ),
        Ok(false) => {
            let mut started = got.unwrap_or_else(|e| panic!("{e}"));
            let _ = started.child.kill().await;
        }
    }
}

struct FakeHealth {
    id: CompanionId,
    healthy: bool,
    calls: AtomicU32,
}

impl Health for FakeHealth {
    fn companion(&self) -> &CompanionId {
        &self.id
    }
    fn check<'a>(&'a self, _: &'a dyn GuardedHttp, _: &'a Target) -> BoxFuture<'a, HealthStatus> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let s = if self.healthy {
            HealthStatus::Healthy
        } else {
            HealthStatus::Unhealthy
        };
        Box::pin(async move { s })
    }
}

struct NoHttp;

impl GuardedHttp for NoHttp {
    fn send<'a>(
        &'a self,
        _: ProbeRequest<'a>,
    ) -> BoxFuture<'a, Result<ProbeResponse, AdapterError>> {
        Box::pin(async { Err(AdapterError::Timeout) })
    }
}

fn probe(health: Arc<FakeHealth>) -> Probe {
    Probe {
        health,
        http: Arc::new(NoHttp),
        target: Target::Loopback(PortNumber::new(9696).unwrap_or_else(|e| panic!("{e:?}"))),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn three_failed_health_checks_restart_it() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let health = Arc::new(FakeHealth {
        id: id("prowlarr"),
        healthy: false,
        calls: AtomicU32::new(0),
    });
    let mut c = companion(data.path(), "prowlarr", "hang", &[]);
    c.probe = Some(probe(health.clone()));
    sup.add(c).unwrap_or_else(|e| panic!("{e}"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    wait_status(&mut rx, "unhealthy", |s| {
        matches!(s.state, State::Unhealthy { .. })
    })
    .await;
    let s = wait_status(&mut rx, "a health restart", |s| s.restarts >= 1).await;
    assert!(s.last_exit.is_some(), "it was stopped and reaped");
    // It didn't end by itself, in this run or while the next one is up.
    assert_eq!(Outcome::of(&s), Outcome::Silent);
    let s = wait_status(&mut rx, "running again", |s| s.up && s.run >= 2).await;
    assert_eq!(Outcome::of(&s), Outcome::Silent);
    assert!(health.calls.load(Ordering::SeqCst) >= 3);
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_healthy_companion_keeps_running() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let health = Arc::new(FakeHealth {
        id: id("prowlarr"),
        healthy: true,
        calls: AtomicU32::new(0),
    });
    let mut c = companion(data.path(), "prowlarr", "hang", &[]);
    c.probe = Some(probe(health.clone()));
    sup.add(c).unwrap_or_else(|e| panic!("{e}"));
    let until = Instant::now() + DEADLINE;
    while health.calls.load(Ordering::SeqCst) < 5 {
        assert!(Instant::now() < until, "too few health checks");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    assert_eq!(rx.borrow().restarts, 0);
    assert_eq!(rx.borrow().state, State::Running);
    sup.shutdown().await;
}

struct Order(Arc<Mutex<Vec<&'static str>>>, &'static str);

impl Stop for Order {
    fn request(&self) -> BoxFuture<'_, ()> {
        if let Ok(mut v) = self.0.lock() {
            v.push(self.1);
        }
        Box::pin(async {})
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_stops_in_reverse_dependency_order() {
    let data = data_dir();
    let order = Arc::new(Mutex::new(Vec::new()));
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut flare = companion(data.path(), "flaresolverr", "hang", &[]);
    flare.stop = Some(Arc::new(Order(order.clone(), "flaresolverr")));
    let mut prowlarr = companion(data.path(), "prowlarr", "hang", &[]);
    prowlarr.depends_on = vec![id("flaresolverr")];
    prowlarr.stop = Some(Arc::new(Order(order.clone(), "prowlarr")));
    // Not before what it depends on.
    let early = companion(data.path(), "other", "hang", &[]);
    let mut early = early;
    early.depends_on = vec![id("nothing")];
    assert!(sup.add(early).is_err());
    sup.add(flare).unwrap_or_else(|e| panic!("{e}"));
    sup.add(prowlarr).unwrap_or_else(|e| panic!("{e}"));
    let mut a = sup
        .status(&id("flaresolverr"))
        .unwrap_or_else(|| panic!("no status"));
    let mut b = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    wait_status(&mut a, "running", |s| s.state == State::Running).await;
    wait_status(&mut b, "running", |s| s.state == State::Running).await;
    sup.shutdown().await;
    assert_eq!(
        *order.lock().unwrap_or_else(|e| e.into_inner()),
        ["prowlarr", "flaresolverr"]
    );
    assert_eq!(a.borrow().state, State::Stopped);
    assert_eq!(b.borrow().state, State::Stopped);
    assert!(
        pidfile::kill_orphans(data.path()).unwrap_or_default() == pidfile::Cleanup::default(),
        "records were left"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_companion_ignoring_sigterm_is_killed_after_the_deadline() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(data.path(), "prowlarr", "stubborn", &[]))
        .unwrap_or_else(|e| panic!("{e}"));
    let ring = sup
        .logs(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no ring"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    wait_line(&ring, "READY").await;
    let began = Instant::now();
    sup.shutdown().await;
    let took = began.elapsed();
    assert!(
        took >= fast().stop_deadline,
        "killed before the deadline: {took:?}"
    );
    assert!(took < DEADLINE, "shutdown took {took:?}");
    let s = wait_status(&mut rx, "stopped", |s| s.state == State::Stopped).await;
    assert_eq!(s.last_exit, Some(128 + 9), "SIGKILL");
    assert!(ring.lines().iter().any(|l| l == "IGNORED TERM"));
}

/// Starts the fake directly (not supervised) and records it.
/// Starts the fake directly (not supervised), from a copy installed
/// under `<data>/companions/`, where a record may name it.
fn unsupervised(data: &Path) -> std::process::Child {
    let exe = install_fake(data);
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(fake_args())
        .env("FAKE_MODE", "hang")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    spawn_fresh(&mut cmd)
}

/// Copies this binary to `<data>/companions/fake/`, as an install would.
fn install_fake(data: &Path) -> PathBuf {
    let me = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));
    let dir = data.join("companions").join("fake");
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let exe = dir.join(me.file_name().unwrap_or_default());
    if !exe.exists() {
        std::fs::copy(&me, &exe).unwrap_or_else(|e| panic!("{e}"));
    }
    canonical(&exe)
}

/// Spawns a just-written program. Another test thread's fork can briefly
/// hold the copy's write handle open (`ETXTBSY` on Linux): retry that,
/// against the deadline.
fn spawn_fresh(cmd: &mut std::process::Command) -> std::process::Child {
    let until = Instant::now() + DEADLINE;
    loop {
        match cmd.spawn() {
            Ok(c) => return c,
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy && Instant::now() < until =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("{e}"),
        }
    }
}

fn wait_exit(child: &mut std::process::Child) -> bool {
    let until = Instant::now() + DEADLINE;
    while Instant::now() < until {
        if let Ok(Some(_)) = child.try_wait() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn records_dir(data: &Path) -> PathBuf {
    let dir = pidfile::run_dir(data);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    dir
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn a_matching_orphan_is_killed_at_start() {
    let data = data_dir();
    records_dir(data.path());
    let mut child = unsupervised(data.path());
    pidfile::record(data.path(), &id("prowlarr"), child.id()).unwrap_or_else(|e| panic!("{e}"));
    let done = pidfile::kill_orphans(data.path()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        done,
        pidfile::Cleanup {
            killed: 1,
            stale: 0,
            group: 0
        }
    );
    assert!(wait_exit(&mut child), "the orphan survived");
    assert_eq!(
        std::fs::read_dir(pidfile::run_dir(data.path()))
            .map(|d| d.count())
            .unwrap_or(9),
        0
    );
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn a_partial_match_is_never_killed() {
    let data = data_dir();
    let dir = records_dir(data.path());
    let mut child = unsupervised(data.path());
    let rec =
        pidfile::record(data.path(), &id("prowlarr"), child.id()).unwrap_or_else(|e| panic!("{e}"));
    let other_start = pidfile::Record {
        start: rec.start + 1,
        ..rec.clone()
    };
    let other_exe = pidfile::Record {
        exe: data.path().join("other"),
        ..rec.clone()
    };
    std::fs::write(
        dir.join("prowlarr.json"),
        serde_json::to_vec(&other_start).unwrap_or_default(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        dir.join("qbittorrent.json"),
        serde_json::to_vec(&other_exe).unwrap_or_default(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let done = pidfile::kill_orphans(data.path()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        done,
        pidfile::Cleanup {
            killed: 0,
            stale: 2,
            group: 0
        }
    );
    assert!(
        matches!(child.try_wait(), Ok(None)),
        "a reused pid was killed"
    );
    let _ = child.kill();
    let _ = child.wait();
}

/// The plan's required test: SIGKILL the work child, and no companion
/// survives the restart. This process stands in for the init: a
/// subreaper that adopts the companion and calls the same hook.
#[cfg(target_os = "linux")]
#[test]
fn no_companion_survives_a_killed_work_child() {
    use rustix::process::{Pid, WaitOptions, getpid, set_child_subreaper, waitpid};
    set_child_subreaper(Some(getpid())).unwrap_or_else(|e| panic!("{e}"));
    let data = data_dir();
    let mut work =
        std::process::Command::new(std::env::current_exe().unwrap_or_else(|e| panic!("{e}")))
            .args(fake_args())
            .env("FAKE_MODE", "work")
            .env("FAKE_DATA", data.path())
            .env("FAKE_EXE", install_fake(data.path()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("{e}"));
    let record = pidfile::run_dir(data.path()).join("qbittorrent.json");
    let until = Instant::now() + DEADLINE;
    let rec: pidfile::Record = loop {
        let parsed = std::fs::read(&record)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        if let Some(r) = parsed {
            break r;
        }
        assert!(
            Instant::now() < until,
            "the work child never started its companion"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(Path::new(&format!("/proc/{}", rec.pid)).exists());

    let _ = work.kill();
    let _ = work.wait();
    // The init's hook, once its work child has died.
    let me = getpid().as_raw_nonzero().get() as u32;
    let until = Instant::now() + DEADLINE;
    let killed = loop {
        // The kernel reparents the companion as the work child exits.
        let done = pidfile::kill_adopted(data.path(), me).unwrap_or_else(|e| panic!("{e}"));
        if done.killed == 1 {
            break done;
        }
        assert!(
            Instant::now() < until,
            "the companion was never adopted: {done:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(killed.stale, 0);
    let pid = Pid::from_raw(rec.pid as i32).unwrap_or_else(|| panic!("pid"));
    let until = Instant::now() + DEADLINE;
    loop {
        if let Ok(Some((_, status))) = waitpid(Some(pid), WaitOptions::NOHANG) {
            assert_eq!(status.terminating_signal(), Some(9));
            break;
        }
        assert!(Instant::now() < until, "the companion wasn't killed");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The restart: the next work child's start-up cleanup.
    let done = pidfile::kill_orphans(data.path()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        done,
        pidfile::Cleanup {
            killed: 0,
            stale: 1,
            group: 0
        }
    );
    assert!(
        !Path::new(&format!("/proc/{}", rec.pid)).exists(),
        "a companion survived"
    );
}

/// X-cmp-supervisor-bind, against a real child: a request that carries
/// something reaches the companion only once the run that's up has been
/// found ready on 127.0.0.1. When the child dies, such requests are held
/// at once, and stay held through its restart until the new run is found
/// ready, though the new child answers. Linux and Windows only: elsewhere
/// the listener's owner can't be told, so by design no run is ever found
/// ready (`supervise::listener`), as in
/// `only_the_childs_own_listener_counts`.
#[cfg(any(target_os = "linux", windows))]
#[tokio::test(flavor = "multi_thread")]
async fn credentialed_requests_follow_the_run_found_ready() {
    use lodestar_companions::adapter::{Limits as ProbeLimits, RequestPath};
    use lodestar_companions::detect::CompanionHttp;
    use lodestar_companions::supervise::bind::Bindings;

    let port = {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap_or_else(|e| panic!("{e}"));
        l.local_addr().unwrap_or_else(|e| panic!("{e}")).port()
    };
    let port_s = port.to_string();
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let bindings = Arc::new(Bindings::new());
    assert!(bindings.claim(port));
    sup.add(companion(
        data.path(),
        "prowlarr",
        "serve",
        &[("FAKE_PORT", &port_s)],
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    bindings.attach(port, rx.clone());
    let client = CompanionHttp::new()
        .unwrap_or_else(|e| panic!("{e:?}"))
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_bindings(bindings.clone());
    let target = Target::Loopback(PortNumber::new(port).unwrap_or_else(|e| panic!("{e:?}")));
    let limits =
        || ProbeLimits::new(Duration::from_secs(15), 1024).unwrap_or_else(|e| panic!("{e:?}"));
    let at = |p: &str| RequestPath::parse(p).unwrap_or_else(|e| panic!("{e:?}"));
    let carrying = || ProbeRequest::new(&target, at("/api"), limits()).post(b"key=x".to_vec());
    // Supervised's own readiness attempt (`Bindings::try_ready`), with
    // Prowlarr's real health check on this client, until run `want` is
    // found ready.
    let health = lodestar_companions::detect::health(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no prowlarr health check"));
    let found_ready = |want: u64| {
        let (client, bindings, target, health) = (&client, &bindings, &target, &health);
        async move {
            let until = Instant::now() + DEADLINE;
            loop {
                let run = bindings.running_run(port);
                let check =
                    || async { health.check(client, target).await == HealthStatus::Healthy };
                if run == Some(want) && bindings.try_ready(port, check).await {
                    assert_eq!(bindings.ready_run(port), Some(want));
                    return;
                }
                assert!(
                    Instant::now() < until,
                    "run {want} never found ready; {run:?}"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    wait_status(&mut rx, "the first run", |s| s.up && s.run == 1).await;
    let got = client.send(carrying()).await;
    assert!(
        matches!(got, Err(AdapterError::Starting)),
        "{:?}",
        got.map(|r| r.status())
    );
    found_ready(1).await;
    assert_eq!(
        client.send(carrying()).await.map(|r| r.status()).ok(),
        Some(200)
    );
    // The child exits: held from then on, through its restart.
    let _ = client
        .send(ProbeRequest::new(&target, at("/exit"), limits()))
        .await;
    wait_status(&mut rx, "the exit seen", |s| !(s.up && s.run == 1)).await;
    let got = client.send(carrying()).await;
    assert!(
        matches!(got, Err(AdapterError::Starting)),
        "{:?}",
        got.map(|r| r.status())
    );
    wait_status(&mut rx, "the second run", |s| s.up && s.run == 2).await;
    // The new child answers a bare probe, but nothing that carries
    // something goes to it before its run is found ready.
    let until = Instant::now() + DEADLINE;
    while client
        .send(ProbeRequest::new(&target, at("/"), limits()))
        .await
        .is_err()
    {
        assert!(Instant::now() < until, "the second run never listened");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let got = client.send(carrying()).await;
    assert!(
        matches!(got, Err(AdapterError::Starting)),
        "{:?}",
        got.map(|r| r.status())
    );
    found_ready(2).await;
    assert_eq!(
        client.send(carrying()).await.map(|r| r.status()).ok(),
        Some(200)
    );
    sup.shutdown().await;
    assert!(!bindings.ready(port));
}

/// The counterpart of `credentialed_requests_follow_the_run_found_ready`
/// where the listener's owner can't be told (`supervise::listener`): a run
/// that's up, listening and passing its health check is never found
/// ready, its refusal says the listener is unverified, and a request that
/// carries something is held, never sent (the child answers anything with
/// 200, so a held request is the only way it fails).
#[cfg(not(any(target_os = "linux", windows)))]
#[tokio::test(flavor = "multi_thread")]
async fn credentialed_requests_stay_held_where_the_listener_cant_be_told() {
    use lodestar_companions::adapter::{Limits as ProbeLimits, RequestPath};
    use lodestar_companions::detect::CompanionHttp;
    use lodestar_companions::supervise::bind::Bindings;

    let port = {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap_or_else(|e| panic!("{e}"));
        l.local_addr().unwrap_or_else(|e| panic!("{e}")).port()
    };
    let port_s = port.to_string();
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let bindings = Arc::new(Bindings::new());
    assert!(bindings.claim(port));
    sup.add(companion(
        data.path(),
        "prowlarr",
        "serve",
        &[("FAKE_PORT", &port_s)],
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    bindings.attach(port, rx.clone());
    let client = CompanionHttp::new()
        .unwrap_or_else(|e| panic!("{e:?}"))
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_bindings(bindings.clone());
    let target = Target::Loopback(PortNumber::new(port).unwrap_or_else(|e| panic!("{e:?}")));
    let limits =
        || ProbeLimits::new(Duration::from_secs(15), 1024).unwrap_or_else(|e| panic!("{e:?}"));
    let at = |p: &str| RequestPath::parse(p).unwrap_or_else(|e| panic!("{e:?}"));
    let health = lodestar_companions::detect::health(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no prowlarr health check"));
    wait_status(&mut rx, "the first run", |s| s.up && s.run == 1).await;
    // Readiness attempts, as Supervised makes them, until one's health
    // check passes and the listener is found unverified.
    let until = Instant::now() + DEADLINE;
    loop {
        let check = || async { health.check(&client, &target).await == HealthStatus::Healthy };
        assert!(
            !bindings.try_ready(port, check).await,
            "found ready, though the listener can't be told"
        );
        if bindings.refusal(port) == Some("listener_unverified") {
            break;
        }
        assert!(
            Instant::now() < until,
            "never refused as unverified: {:?}",
            bindings.refusal(port)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!bindings.ready(port));
    assert_eq!(bindings.ready_run(port), None);
    // The child answers a bare probe, and a request that carries something
    // is held all the same: not ready, not "starting", since waiting won't
    // make an unverified listener its own (X-companion-starting-steps).
    assert_eq!(
        client
            .send(ProbeRequest::new(&target, at("/"), limits()))
            .await
            .map(|r| r.status())
            .ok(),
        Some(200)
    );
    let got = client
        .send(ProbeRequest::new(&target, at("/api"), limits()).post(b"key=x".to_vec()))
        .await;
    assert!(
        matches!(got, Err(AdapterError::NotReady)),
        "{:?}",
        got.map(|r| r.status())
    );
    sup.shutdown().await;
}

/// The supervisor's timings with a stop that takes its whole deadline for a
/// companion that ignores SIGTERM: long enough to watch the stop happen.
#[cfg(unix)]
fn slow_stop() -> Timings {
    Timings {
        stop_deadline: Duration::from_secs(3),
        ..fast()
    }
}

/// Waits for the first status `done` accepts, and gives it back.
#[cfg(unix)]
fn first(
    mut rx: watch::Receiver<Status>,
    done: impl Fn(&Status) -> bool + Send + Sync + 'static,
) -> tokio::task::JoinHandle<Option<Status>> {
    tokio::spawn(async move {
        match tokio::time::timeout(DEADLINE, rx.wait_for(|s| done(s))).await {
            Ok(Ok(s)) => Some(*s),
            _ => None,
        }
    })
}

/// X-cmp-supervisor-bind: a child told to stop is no longer up from that
/// moment, while it's still running out its stop deadline, so nothing
/// counts it ready meanwhile.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_child_told_to_stop_is_down_before_it_has_stopped() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow_stop())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(data.path(), "prowlarr", "stubborn", &[]))
        .unwrap_or_else(|e| panic!("{e}"));
    let ring = sup
        .logs(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no ring"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    wait_line(&ring, "READY").await;
    wait_status(&mut rx, "up", |s| s.up && s.state == State::Running).await;
    // The first of: down while still running, or stopped.
    let seen = first(rx, |s| {
        (!s.up && s.state == State::Running) || s.state == State::Stopped
    });
    sup.shutdown().await;
    let s = seen.await.unwrap_or_else(|e| panic!("{e}"));
    assert!(
        s.is_some_and(|s| !s.up && s.state == State::Running),
        "it counted as up through its stop: {s:?}"
    );
}

/// The same for a stop after failed health checks: down from the moment
/// the supervisor decides to stop it, before the stop's deadline.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_child_stopped_for_its_health_is_down_before_it_has_stopped() {
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow_stop())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let health = Arc::new(FakeHealth {
        id: id("prowlarr"),
        healthy: false,
        calls: AtomicU32::new(0),
    });
    let mut c = companion(data.path(), "prowlarr", "stubborn", &[]);
    c.probe = Some(probe(health));
    sup.add(c).unwrap_or_else(|e| panic!("{e}"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    wait_status(&mut rx, "up", |s| s.up).await;
    let seen = first(rx, |s| {
        (!s.up && matches!(s.state, State::Unhealthy { .. })) || s.restarts >= 1
    });
    let s = seen.await.unwrap_or_else(|e| panic!("{e}"));
    assert!(
        s.is_some_and(|s| !s.up && matches!(s.state, State::Unhealthy { .. })),
        "it counted as up through its health stop: {s:?}"
    );
    sup.shutdown().await;
}

/// A free loopback port, found by binding one and letting it go.
fn free_port() -> u16 {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap_or_else(|e| panic!("{e}"));
    l.local_addr().unwrap_or_else(|e| panic!("{e}")).port()
}

/// X-cmp09-fix: the listener on a port is told by its owner. A child of
/// ours listening on its port is ours; a listener the test opens isn't,
/// and a port nobody holds has nobody. A readiness attempt on the test's
/// listener, though its health check passes, readies nothing.
#[cfg(any(target_os = "linux", windows))]
#[tokio::test(flavor = "multi_thread")]
async fn only_the_childs_own_listener_counts() {
    use lodestar_companions::supervise::bind::Bindings;
    use lodestar_companions::supervise::listener::{Owner, owner};

    let port = free_port();
    let port_s = port.to_string();
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(
        data.path(),
        "prowlarr",
        "serve",
        &[("FAKE_PORT", &port_s)],
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    let ring = sup
        .logs(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no ring"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    let s = wait_status(&mut rx, "up", |s| s.up && s.pid.is_some()).await;
    wait_line(&ring, "READY").await;
    let pid = s.pid.unwrap_or_else(|| panic!("no pid"));
    let mine = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap_or_else(|e| panic!("{e}"));
    let other = mine.local_addr().unwrap_or_else(|e| panic!("{e}")).port();
    let (_held, unused) = refused::refused_addr();
    let unused = unused.port();
    // On a busy computer a look can run out of time and say it can't tell:
    // that one is made again.
    let until = Instant::now() + Duration::from_secs(60);
    let look = move |port| loop {
        let got = owner(port, pid);
        if got != Owner::Unknown || Instant::now() >= until {
            return got;
        }
    };
    let got = tokio::task::spawn_blocking(move || (look(port), look(other), look(unused)))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(got, (Owner::Ours, Owner::Other, Owner::Nobody));
    // The child's run, held on the test's port: refused, and why.
    let bindings = Bindings::new();
    assert!(bindings.hold(other, rx.clone()));
    loop {
        assert!(!bindings.try_ready(other, || async { true }).await);
        assert!(!bindings.ready(other));
        if bindings.refusal(other) != Some("listener_unverified") || Instant::now() >= until {
            break;
        }
    }
    assert_eq!(bindings.refusal(other), Some("listener_not_ours"));
    // On its own port: ready.
    assert!(bindings.hold(port, rx.clone()));
    while !bindings.try_ready(port, || async { true }).await {
        let why = bindings.refusal(port);
        assert_eq!(why, Some("listener_unverified"));
        assert!(Instant::now() < until, "it never got ready");
    }
    drop(mine);
    sup.shutdown().await;
}

/// X-cmp09-fix: a companion whose port another program already holds is
/// never started. It backs off as after a crash and, while the port stays
/// taken, ends waiting for you with `port_in_use`. Once the port is free
/// a restart starts it.
#[tokio::test(flavor = "multi_thread")]
async fn a_port_already_in_use_is_never_started_on() {
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap_or_else(|e| panic!("{e}"));
    let port = taken.local_addr().unwrap_or_else(|e| panic!("{e}")).port();
    let data = data_dir();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let health = Arc::new(FakeHealth {
        id: id("prowlarr"),
        healthy: true,
        calls: AtomicU32::new(0),
    });
    let mut c = companion(data.path(), "prowlarr", "hang", &[]);
    c.probe = Some(Probe {
        health,
        http: Arc::new(NoHttp),
        target: Target::Loopback(PortNumber::new(port).unwrap_or_else(|e| panic!("{e:?}"))),
    });
    sup.add(c).unwrap_or_else(|e| panic!("{e}"));
    let ring = sup
        .logs(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no ring"));
    let mut rx = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("no status"));
    let s = wait_status(&mut rx, "waiting for you", |s| {
        matches!(s.state, State::NeedsAttention(_))
    })
    .await;
    assert_eq!(s.state, State::NeedsAttention(Attention::PortInUse));
    assert_eq!(Attention::PortInUse.code(), "port_in_use");
    assert_eq!(Outcome::of(&s).code(), "start_port_taken");
    // One that ended by itself first is told as that.
    let ended = Status {
        ended: Some(3),
        ..s
    };
    assert_eq!(Outcome::of(&ended), Outcome::Ended(3));
    assert_eq!((s.run, s.pid), (0, None), "it was started");
    assert!(
        ring.lines().is_empty(),
        "it was started: {:?}",
        ring.lines()
    );
    drop(taken);
    assert!(sup.restart(&id("prowlarr")));
    wait_status(&mut rx, "started", |s| s.up && s.run == 1).await;
    wait_line(&ring, "READY").await;
    sup.shutdown().await;
}
