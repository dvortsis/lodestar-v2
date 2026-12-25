//! What a companion starts stays inside the supervising process and goes
//! when the companion does (Linux; `supervise::contain`).
//!
//! **The fake companion is this test binary**, run filtered to
//! [`fake_companion`] with `FAKE_MODE` set, as in `supervise.rs`. In
//! `spawner` mode it starts a child that starts a grandchild and exits; the
//! grandchild, started in a group of its own, writes its pid. Its parent
//! gone, the grandchild is this process's own child.
//!
//! Containment is process-wide and these tests start processes of their
//! own, so they run one at a time ([`serial`]), in this binary only.
//! Every wait is a condition polled against a deadline of at least 10 s.
#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lodestar_companions::CompanionId;
use lodestar_companions::adapter::{
    AdapterError, GuardedHttp, Limits, ProbeRequest, RequestPath, Target,
};
use lodestar_companions::detect::{CompanionHttp, LISTENER_UNTRUSTED};
use lodestar_companions::inputs::PortNumber;
use lodestar_companions::loopback::{Approved, PeerGuard};
use lodestar_companions::supervise::bind::Bindings;
use lodestar_companions::supervise::{
    Companion, EnvName, NoHook, SpawnSpec, Supervisor, Timings, contain, pidfile, process,
};
use lodestar_integrations::net::{GuardedClient, ListenerRefusal, NetError, NetPolicy};
use rustix::process::{Pid, WaitOptions, waitpid};

const DEADLINE: Duration = Duration::from_secs(30);

/// The fake companion's modes. Never returns when `FAKE_MODE` is set.
#[test]
fn fake_companion() {
    let Ok(mode) = std::env::var("FAKE_MODE") else {
        return;
    };
    let env = |k: &str| std::env::var_os(k).unwrap_or_else(|| panic!("{k}"));
    match mode.as_str() {
        // Starts `grouped` as its own child, then stays; never waits on it.
        #[allow(clippy::zombie_processes)]
        "keeper" => {
            let _ = again("grouped")
                .env("FAKE_PIDFILE", env("FAKE_PIDFILE"))
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"));
            hang()
        }
        // Starts `between`, then stays; never waits on it.
        #[allow(clippy::zombie_processes)]
        "spawner" => {
            let _ = again("between")
                .env("FAKE_PIDFILE", env("FAKE_PIDFILE"))
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"));
            hang()
        }
        // Starts `grouped` and exits at once, leaving it without a parent.
        #[allow(clippy::zombie_processes)]
        "between" => {
            let _ = again("grouped")
                .env("FAKE_PIDFILE", env("FAKE_PIDFILE"))
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"));
            std::process::exit(0)
        }
        // In a group of its own; writes its pid.
        "grouped" => {
            let _ = rustix::process::setsid();
            write_pid(Path::new(&env("FAKE_PIDFILE")));
            hang()
        }
        // A work child: contained, supervising one `keeper` companion.
        "work" => {
            contain::enable();
            let data = PathBuf::from(env("FAKE_DATA"));
            let pids = env("FAKE_PIDFILE").into_string().unwrap_or_default();
            let rt = tokio::runtime::Runtime::new().unwrap_or_else(|e| panic!("{e}"));
            rt.block_on(async move {
                let mut sup = Supervisor::new(data.clone(), Arc::new(NoHook), slow())
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                let c = companion_in(&data, "keeper", Path::new(&pids));
                sup.add(c).unwrap_or_else(|e| panic!("{e}"));
                std::future::pending::<()>().await;
            });
            hang()
        }
        // Starts `answer` as a process without a parent, then stays.
        "away" => {
            let _ = again("away-between")
                .env("FAKE_PIDFILE", env("FAKE_PIDFILE"))
                .status();
            hang()
        }
        #[allow(clippy::zombie_processes)]
        "away-between" => {
            let _ = again("answer")
                .env("FAKE_PIDFILE", env("FAKE_PIDFILE"))
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"));
            std::process::exit(0)
        }
        "answer" => answer(Path::new(&env("FAKE_PIDFILE"))),
        "hang" => hang(),
        // Starts a `hang` child of its own and stays.
        #[allow(clippy::zombie_processes)]
        "parent" => {
            let _child = again("hang").spawn().unwrap_or_else(|e| panic!("{e}"));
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

/// Listens at the address in `<pids>.at`, writes the one it got to
/// `<pids>.on`, and answers each request with 200. What it was sent goes to
/// `<pids>.got`.
fn answer(pids: &Path) -> ! {
    let _ = rustix::process::setsid();
    let at = std::fs::read_to_string(pids.with_extension("at")).unwrap_or_default();
    let listener = std::net::TcpListener::bind(at.trim()).unwrap_or_else(|e| panic!("{e}"));
    let mut got =
        std::fs::File::create(pids.with_extension("got")).unwrap_or_else(|e| panic!("{e}"));
    write_pid(pids);
    let on = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_default();
    let tmp = pids.with_extension("on.tmp");
    std::fs::write(&tmp, on).unwrap_or_else(|e| panic!("{e}"));
    std::fs::rename(&tmp, pids.with_extension("on")).unwrap_or_else(|e| panic!("{e}"));
    for conn in listener.incoming().flatten() {
        let mut conn = conn;
        let mut buf = [0u8; 4096];
        let n = std::io::Read::read(&mut conn, &mut buf).unwrap_or(0);
        let _ = got.write_all(&buf[..n]).and_then(|()| got.flush());
        if n > 0 {
            let _ = conn
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    }
    hang()
}

fn write_pid(path: &Path) {
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).unwrap_or_else(|e| panic!("{e}"));
    let _ = write!(f, "{}", std::process::id());
    drop(f);
    std::fs::rename(&tmp, path).unwrap_or_else(|e| panic!("{e}"));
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

fn again(mode: &str) -> std::process::Command {
    let mut cmd =
        std::process::Command::new(std::env::current_exe().unwrap_or_else(|e| panic!("{e}")));
    cmd.args(fake_args())
        .env_clear()
        .env("FAKE_MODE", mode)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd
}

fn id(s: &str) -> CompanionId {
    CompanionId::parse(s).unwrap_or_else(|e| panic!("{e:?}"))
}

fn companion(data: &Path, pids: &Path) -> Companion {
    companion_in(data, "spawner", pids)
}

fn companion_in(data: &Path, mode: &str, pids: &Path) -> Companion {
    let env = |k: &str, v: OsString| (EnvName::parse(k).unwrap_or_else(|e| panic!("{e}")), v);
    Companion {
        spawn: SpawnSpec {
            id: id("qbittorrent"),
            executable: std::env::current_exe().unwrap_or_else(|e| panic!("{e}")),
            args: fake_args(),
            env: vec![
                env("FAKE_MODE", mode.into()),
                env("FAKE_PIDFILE", pids.as_os_str().to_owned()),
            ],
            data_dir: data.to_owned(),
            allow_privileged: true,
        },
        depends_on: Vec::new(),
        probe: None,
        secrets: Vec::new(),
        stop: None,
        prepare: None,
    }
}

/// No restarts on their own while a test looks.
fn slow() -> Timings {
    Timings {
        backoff_start: Duration::from_secs(60),
        backoff_cap: Duration::from_secs(60),
        stop_deadline: Duration::from_millis(500),
        ..Timings::default()
    }
}

fn serial() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let held = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    contain::enable();
    assert!(contain::start(), "containment couldn't start");
    held
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Runtime::new().unwrap_or_else(|e| panic!("{e}"))
}

/// Whether any thread of `pid` is running (an ended process, reaped
/// or not, has none).
fn running(pid: u32) -> bool {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return false;
    };
    tasks.flatten().any(|t| {
        std::fs::read_to_string(t.path().join("stat")).is_ok_and(|s| {
            s.rfind(')')
                .and_then(|i| s[i + 1..].split_whitespace().next())
                .is_some_and(|st| st != "Z")
        })
    })
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < until, "waited for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits for the started process's pid file (a new pid, when `not` is
/// given) and for it to be this process's child.
fn started_pid(pids: &Path, not: Option<u32>) -> u32 {
    let mut pid = 0;
    wait_until("the started process's pid", || {
        pid = std::fs::read_to_string(pids)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        pid != 0 && Some(pid) != not
    });
    assert!(running(pid));
    wait_until("the started process to be this process's child", || {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| {
                s[s.rfind(')')? + 1..]
                    .split_whitespace()
                    .nth(1)
                    .and_then(|p| p.parse::<u32>().ok())
            })
            == Some(std::process::id())
    });
    pid
}

fn gone(pid: u32) {
    wait_until("the started process to end", || !running(pid));
}

#[test]
fn nothing_a_companion_started_outlives_its_stop() {
    let _one = serial();
    runtime().block_on(nothing_a_companion_started_outlives_its_stop_run());
}

async fn nothing_a_companion_started_outlives_its_stop_run() {
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let pids = data.path().join("started.pid");
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(data.path(), &pids))
        .unwrap_or_else(|e| panic!("{e}"));
    let first = started_pid(&pids, None);

    // A restart: the first run's process has ended by the time the next
    // run's is started.
    assert!(sup.restart(&id("qbittorrent")));
    let second = started_pid(&pids, Some(first));
    assert!(!running(first));

    // A stop.
    sup.shutdown().await;
    gone(second);
}

#[test]
fn nothing_a_companion_started_outlives_its_removal() {
    let _one = serial();
    runtime().block_on(nothing_a_companion_started_outlives_its_removal_run());
}

async fn nothing_a_companion_started_outlives_its_removal_run() {
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let pids = data.path().join("started.pid");
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(data.path(), &pids))
        .unwrap_or_else(|e| panic!("{e}"));
    let pid = started_pid(&pids, None);
    sup.remove(&id("qbittorrent")).await;
    gone(pid);
    assert!(sup.status(&id("qbittorrent")).is_none());
    drop(sup);
}

/// What an earlier run in this process left (a re-exec keeps the process
/// and its children) is gone once a supervisor starts.
#[test]
fn a_new_supervisor_clears_what_an_earlier_one_left() {
    let _one = serial();
    runtime().block_on(a_new_supervisor_clears_what_an_earlier_one_left_run());
}

async fn a_new_supervisor_clears_what_an_earlier_one_left_run() {
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let pids = data.path().join("started.pid");
    // Left for the supervisor's sweep to kill and reap.
    #[allow(clippy::zombie_processes)]
    let _left = again("grouped")
        .env("FAKE_PIDFILE", &pids)
        .spawn()
        .unwrap_or_else(|e| panic!("{e}"));
    let pid = started_pid(&pids, None);
    let sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    gone(pid);
    sup.shutdown().await;
}

/// A companion's own wait completes when a sweep ran while it was
/// running: the sweep never waits on a registered companion.
#[test]
fn a_companions_own_wait_completes_after_a_sweep() {
    let _one = serial();
    runtime().block_on(a_companions_own_wait_completes_after_a_sweep_run());
}

async fn a_companions_own_wait_completes_after_a_sweep_run() {
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let mut spec = companion(data.path(), &data.path().join("unused")).spawn;
    spec.env = vec![(
        EnvName::parse("FAKE_MODE").unwrap_or_else(|e| panic!("{e}")),
        "hang".into(),
    )];
    let started = tokio::task::spawn_blocking(move || process::spawn(&spec, &NoHook))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|e| panic!("{e}"));
    let mut child = started.child;
    let swept = tokio::task::spawn_blocking(|| contain::sweep(contain::SWEEP_WAIT))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(swept.complete());
    assert!(running(started.pid), "a sweep killed a companion");
    assert!(matches!(child.try_wait(), Ok(None)));
    child.start_kill().unwrap_or_else(|e| panic!("{e}"));
    let status = tokio::time::timeout(DEADLINE, child.wait())
        .await
        .unwrap_or_else(|_| panic!("its wait never completed"))
        .unwrap_or_else(|e| panic!("its wait failed: {e}"));
    assert!(!status.success());
    started.leader.reaped();
}

/// The init's hook when its work child has died: every child left, the
/// companion and what it started, is killed. This process stands in for
/// the init.
#[test]
fn kill_all_adopted_takes_every_adopted_child() {
    let _one = serial();
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let pids = data.path().join("started.pid");
    let mut work = again("work")
        .env("FAKE_DATA", data.path())
        .env("FAKE_PIDFILE", &pids)
        .spawn()
        .unwrap_or_else(|e| panic!("{e}"));
    let mut pid = 0;
    wait_until("the started process's pid", || {
        pid = std::fs::read_to_string(&pids)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        pid != 0 && running(pid)
    });
    let rec: pidfile::Record = serde_json::from_slice(
        &std::fs::read(pidfile::run_dir(data.path()).join("qbittorrent.json"))
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    // The work child dies and is reaped; then the hook, with nothing
    // started again yet.
    let _ = work.kill();
    let _ = work.wait();
    // One call, as the init makes it. The started process is the
    // companion's own child at first: it becomes this process's only as
    // the companion ends, and the same call takes it.
    let done = pidfile::kill_all_adopted(std::process::id());
    assert!(done.complete(), "{done:?}");
    assert!(done.reaped >= 2, "{done:?}");
    assert!(!running(rec.pid) && !running(pid));
    for p in [rec.pid, pid] {
        let p = Pid::from_raw(p as i32).unwrap_or_else(|| panic!("pid"));
        wait_until("the reap", || {
            matches!(waitpid(Some(p), WaitOptions::NOHANG), Ok(Some(_)) | Err(_))
        });
    }
}

/// A child whose first thread has ended while another runs is
/// running: the init's hook kills it and waits for all of it to end.
#[test]
fn kill_all_adopted_takes_a_child_whose_first_thread_exited() {
    let _one = serial();
    // Python's `pthread_exit` on its first thread, with a second thread
    // left running: no unsafe code needed here.
    let child = std::process::Command::new("python3")
        .args([
            "-I",
            "-c",
            "import ctypes, threading, time\n\
             threading.Thread(target=lambda: time.sleep(3600)).start()\n\
             time.sleep(0.2)\n\
             ctypes.CDLL('libc.so.6').pthread_exit(None)",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("python3: {e}"));
    let pid = child.id();
    wait_until("its first thread to end with another running", || {
        let first_ended = std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
            s[s.rfind(')').unwrap_or(0) + 1..]
                .trim_start()
                .starts_with('Z')
        });
        first_ended && running(pid)
    });
    let done = pidfile::kill_all_adopted(std::process::id());
    assert!(done.complete(), "{done:?}");
    assert!(done.reaped >= 1, "{done:?}");
    assert!(!running(pid), "it outlived the hook");
    let p = Pid::from_raw(pid as i32).unwrap_or_else(|| panic!("pid"));
    wait_until("the reap", || {
        matches!(waitpid(Some(p), WaitOptions::NOHANG), Ok(Some(_)) | Err(_))
    });
    drop(child);
}

/// Only the caller's own children are ever signalled: naming another
/// parent signals nothing.
#[test]
fn kill_all_adopted_leaves_other_processes_alone() {
    let _one = serial();
    let mut parent = again("parent").spawn().unwrap_or_else(|e| panic!("{e}"));
    let mut theirs = Vec::new();
    wait_until("the other parent's child", || {
        theirs = contain_children(parent.id());
        !theirs.is_empty()
    });
    assert_eq!(
        pidfile::kill_all_adopted(parent.id()),
        contain::Swept::default()
    );
    assert!(theirs.iter().all(|p| running(*p)));
    let _ = parent.kill();
    let _ = parent.wait();
    // Its child is this process's (the subreaper): a sweep takes it.
    let swept = contain::sweep(contain::SWEEP_WAIT);
    assert!(swept.complete());
    wait_until("the other child to go", || {
        theirs.iter().all(|p| !running(*p))
    });
}

/// The pids whose parent is `parent`.
fn contain_children(parent: u32) -> Vec<u32> {
    std::fs::read_dir("/proc")
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
                .filter(|pid| {
                    std::fs::read_to_string(format!("/proc/{pid}/stat"))
                        .ok()
                        .and_then(|s| {
                            s[s.rfind(')')? + 1..]
                                .split_whitespace()
                                .nth(1)?
                                .parse::<u32>()
                                .ok()
                        })
                        == Some(parent)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Between sweeps, a stray that has exited is collected and a running one
/// is left alone.
#[test]
fn an_exited_stray_is_collected_and_a_running_one_is_left() {
    let _one = serial();
    let mut live = again("hang").spawn().unwrap_or_else(|e| panic!("{e}"));
    // Collected below, not by its handle.
    #[allow(clippy::zombie_processes)]
    let quick = std::process::Command::new("true")
        .spawn()
        .unwrap_or_else(|e| panic!("{e}"));
    let pid = quick.id();
    wait_until("the quick one to exit", || {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
            s[s.rfind(')').unwrap_or(0) + 1..]
                .trim_start()
                .starts_with('Z')
        })
    });
    assert!(contain::reap_exited() >= 1);
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "not collected"
    );
    assert!(running(live.id()), "a running one was touched");
    let _ = live.kill();
    let _ = live.wait();
}

/// A folder for one `answer` that listens at `at`.
fn answering(dir: &Path, name: &str, at: &str) -> PathBuf {
    let pids = dir.join(name).with_extension("pid");
    std::fs::write(pids.with_extension("at"), at).unwrap_or_else(|e| panic!("{e}"));
    pids
}

/// The address `answer` got.
fn listens_on(pids: &Path) -> std::net::SocketAddr {
    let mut on = None;
    wait_until("an address", || {
        on = std::fs::read_to_string(pids.with_extension("on"))
            .ok()
            .and_then(|s| s.parse().ok());
        on.is_some()
    });
    on.unwrap_or_else(|| panic!("no address"))
}

fn got(pids: &Path) -> Vec<u8> {
    std::fs::read(pids.with_extension("got")).unwrap_or_else(|e| panic!("{e}"))
}

/// An app you run yourself: under this account, and not started by this
/// process or by a companion.
struct App(PathBuf);

impl App {
    fn start(pids: PathBuf) -> App {
        use rustix::process::{getpid, set_child_subreaper};
        set_child_subreaper(None).unwrap_or_else(|e| panic!("{e}"));
        let started = again("away-between").env("FAKE_PIDFILE", &pids).status();
        let app = App(pids);
        let _ = listens_on(&app.0);
        set_child_subreaper(Some(getpid())).unwrap_or_else(|e| panic!("{e}"));
        assert!(started.is_ok_and(|s| s.success()));
        app
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let pid = std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|s| s.parse().ok());
        if let Some(pid) = pid.and_then(Pid::from_raw) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
}

/// Sends a request with a body to `url` as every guarded client does, and,
/// for a loopback port, as the companions' own client does.
async fn sent(url: &str, runs: &Arc<Bindings>) -> Result<u16, NetError> {
    let guard = PeerGuard::new(Arc::new(Approved::new())).with_bindings(runs.clone());
    let client = GuardedClient::new(NetPolicy::download_client(), Duration::from_secs(15))
        .and_then(|c| c.with_peer_check(Arc::new(guard)))
        .unwrap_or_else(|e| panic!("{e:?}"));
    let url: reqwest::Url = url.parse().unwrap_or_else(|e| panic!("{e}"));
    let mut req = reqwest::Request::new(reqwest::Method::POST, url);
    *req.body_mut() = Some("password=x".into());
    client.send(req).await.map(|r| r.status().as_u16())
}

async fn sent_by_companions(port: u16) -> Result<u16, AdapterError> {
    let client = CompanionHttp::new().unwrap_or_else(|e| panic!("{e:?}"));
    let target = Target::Loopback(PortNumber::new(port).unwrap_or_else(|e| panic!("{e:?}")));
    let path = RequestPath::parse("/api").unwrap_or_else(|e| panic!("{e:?}"));
    let limits = Limits::new(Duration::from_secs(15), 1024).unwrap_or_else(|e| panic!("{e:?}"));
    let req = ProbeRequest::new(&target, path, limits).post(b"password=x".to_vec());
    client.send(req).await.map(|r| r.status())
}

/// A companion, and what it starts, is told from an app of yours under the
/// same account: it's recognised by its run on its own port.
#[test]
fn a_companion_is_recognised_on_its_own_port() {
    let _one = serial();
    runtime().block_on(a_companion_is_recognised_on_its_own_port_run());
}

async fn a_companion_is_recognised_on_its_own_port_run() {
    let none = Arc::new(Bindings::new());
    let refused = Err(NetError::Listener(ListenerRefusal::Untrusted));
    for mode in ["answer", "away"] {
        let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let pids = answering(data.path(), "companion", "127.0.0.1:0");
        sup.add(companion_in(data.path(), mode, &pids))
            .unwrap_or_else(|e| panic!("{e}"));
        let at = listens_on(&pids);
        if mode == "away" {
            started_pid(&pids, None);
        }
        assert_eq!(
            sent(&format!("http://{at}/"), &none).await,
            refused,
            "{mode}"
        );
        assert_eq!(
            sent_by_companions(at.port()).await,
            Err(AdapterError::Refused(LISTENER_UNTRUSTED)),
            "{mode}"
        );
        assert!(got(&pids).is_empty(), "{mode}: it was sent something");

        // On the port Lodestar runs it on, its own process is.
        let runs = Arc::new(Bindings::new());
        assert!(runs.claim(at.port()));
        let status = sup
            .status(&id("qbittorrent"))
            .unwrap_or_else(|| panic!("no status"));
        runs.attach(at.port(), status);
        let own = sent(&format!("http://{at}/"), &runs).await;
        match mode {
            "answer" => assert_eq!(own, Ok(200)),
            _ => assert_eq!(own, refused),
        }
        sup.shutdown().await;
    }
}

/// While a companion runs, an app of yours under the same account is still
/// reached, at `127.0.0.1` first when its address says `localhost`.
#[test]
fn your_own_app_is_reached_while_a_companion_runs() {
    let _one = serial();
    runtime().block_on(your_own_app_is_reached_while_a_companion_runs_run());
}

async fn your_own_app_is_reached_while_a_companion_runs_run() {
    let none = Arc::new(Bindings::new());
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let app = App::start(answering(data.path(), "app", "127.0.0.1:0"));
    let port = listens_on(&app.0).port();
    assert_eq!(
        sent(&format!("http://127.0.0.1:{port}/"), &none).await,
        Ok(200)
    );

    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    // Without IPv6, the companion listens elsewhere, which changes nothing.
    let v6 = std::net::TcpListener::bind("[::1]:0").is_ok();
    let at = match v6 {
        true => format!("[::1]:{port}"),
        false => "127.0.0.1:0".to_owned(),
    };
    let pids = answering(data.path(), "companion", &at);
    sup.add(companion_in(data.path(), "answer", &pids))
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = listens_on(&pids);
    for host in ["127.0.0.1", "localhost"] {
        assert_eq!(
            sent(&format!("http://{host}:{port}/"), &none).await,
            Ok(200),
            "{host}"
        );
    }
    assert_eq!(sent_by_companions(port).await, Ok(200));
    if v6 {
        assert_eq!(
            sent(&format!("http://[::1]:{port}/"), &none).await,
            Err(NetError::Listener(ListenerRefusal::Untrusted))
        );
    }
    assert!(got(&pids).is_empty(), "the companion was sent something");
    assert!(!got(&app.0).is_empty());
    sup.shutdown().await;
}

#[test]
fn the_switch_is_off_in_test_builds() {
    const { assert!(!contain::ENABLED) };
}
