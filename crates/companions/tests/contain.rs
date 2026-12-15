//! What a companion starts stays inside the supervising process and goes
//! when the companion does (Linux; `supervise::contain`).
//!
//! **The fake companion is this test binary**, run filtered to
//! [`fake_companion`] with `FAKE_MODE` set, as in `supervise.rs`. In
//! `spawner` mode it starts a child that starts a grandchild and exits; the
//! grandchild makes its own session, holds a loopback port and writes its
//! pid. Its parent gone, the grandchild is this process's own child.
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
use lodestar_companions::supervise::{
    Companion, EnvName, NoHook, SpawnSpec, Supervisor, Timings, contain, pidfile, process,
};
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
        // Starts `holder` as its own child, then stays; never waits on it.
        #[allow(clippy::zombie_processes)]
        "keeper" => {
            let _ = again("holder")
                .env("FAKE_PORT", env("FAKE_PORT"))
                .env("FAKE_PIDFILE", env("FAKE_PIDFILE"))
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"));
            hang()
        }
        // Starts `between`, then stays; never waits on it.
        #[allow(clippy::zombie_processes)]
        "spawner" => {
            let _ = again("between")
                .env("FAKE_PORT", env("FAKE_PORT"))
                .env("FAKE_PIDFILE", env("FAKE_PIDFILE"))
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"));
            hang()
        }
        // Starts `holder` and exits at once, leaving it without a parent.
        #[allow(clippy::zombie_processes)]
        "between" => {
            let _ = again("holder")
                .env("FAKE_PORT", env("FAKE_PORT"))
                .env("FAKE_PIDFILE", env("FAKE_PIDFILE"))
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"));
            std::process::exit(0)
        }
        // Its own session, a loopback port held, its pid written.
        "holder" => {
            let _ = rustix::process::setsid();
            let port: u16 = env("FAKE_PORT")
                .to_str()
                .and_then(|p| p.parse().ok())
                .unwrap_or_else(|| panic!("FAKE_PORT"));
            let _held =
                std::net::TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|e| panic!("{e}"));
            write_pid(Path::new(&env("FAKE_PIDFILE")));
            hang()
        }
        // A work child: contained, supervising one `keeper` companion.
        "work" => {
            contain::enable();
            let data = PathBuf::from(env("FAKE_DATA"));
            let port = env("FAKE_PORT").into_string().unwrap_or_default();
            let pids = env("FAKE_PIDFILE").into_string().unwrap_or_default();
            let rt = tokio::runtime::Runtime::new().unwrap_or_else(|e| panic!("{e}"));
            rt.block_on(async move {
                let mut sup = Supervisor::new(data.clone(), Arc::new(NoHook), slow())
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                let c = companion_in(&data, "keeper", &port, Path::new(&pids));
                sup.add(c).unwrap_or_else(|e| panic!("{e}"));
                std::future::pending::<()>().await;
            });
            hang()
        }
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

fn companion(data: &Path, port: &str, pids: &Path) -> Companion {
    companion_in(data, "spawner", port, pids)
}

fn companion_in(data: &Path, mode: &str, port: &str, pids: &Path) -> Companion {
    let env = |k: &str, v: OsString| (EnvName::parse(k).unwrap_or_else(|e| panic!("{e}")), v);
    Companion {
        spawn: SpawnSpec {
            id: id("qbittorrent"),
            executable: std::env::current_exe().unwrap_or_else(|e| panic!("{e}")),
            args: fake_args(),
            env: vec![
                env("FAKE_MODE", mode.into()),
                env("FAKE_PORT", port.into()),
                env("FAKE_PIDFILE", pids.as_os_str().to_owned()),
            ],
            data_dir: data.to_owned(),
            allow_privileged: true,
        },
        depends_on: Vec::new(),
        probe: None,
        secrets: Vec::new(),
        stop: None,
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

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or_else(|e| panic!("{e}"))
}

fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

fn alive(pid: u32) -> bool {
    // A zombie is gone for every purpose here, though it has a folder.
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| {
            let rest = s[s.rfind(')')? + 1..].to_owned();
            rest.split_whitespace().next().map(|st| st != "Z")
        })
        .unwrap_or(false)
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < until, "waited for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits for the grandchild's pid file (a new pid, when `not` is given)
/// and its port; removes the file.
fn squatter(pids: &Path, port: u16, not: Option<u32>) -> u32 {
    let mut pid = 0;
    wait_until("the grandchild's pid", || {
        pid = std::fs::read_to_string(pids)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        pid != 0 && Some(pid) != not
    });
    wait_until("the grandchild's port", || !port_free(port));
    assert!(alive(pid));
    // Its own session, and this process is its parent.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let fields: Vec<&str> = stat[stat.rfind(')').unwrap_or(0) + 1..]
        .split_whitespace()
        .collect();
    assert_eq!(
        fields.get(3),
        Some(&pid.to_string().as_str()),
        "its session"
    );
    wait_until("the grandchild's adoption", || {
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

fn gone(pid: u32, port: u16) {
    wait_until("the grandchild to be gone", || !alive(pid));
    wait_until("the port to be free", || port_free(port));
}

#[test]
fn nothing_a_companion_started_outlives_its_stop() {
    let _one = serial();
    runtime().block_on(nothing_a_companion_started_outlives_its_stop_run());
}

async fn nothing_a_companion_started_outlives_its_stop_run() {
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let pids = data.path().join("holder.pid");
    let port = free_port();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(data.path(), &port.to_string(), &pids))
        .unwrap_or_else(|e| panic!("{e}"));
    let first = squatter(&pids, port, None);

    // A restart: the first run's grandchild is gone by the time the
    // next run starts, so the next one can hold the same port.
    assert!(sup.restart(&id("qbittorrent")));
    let second = squatter(&pids, port, Some(first));
    assert!(!alive(first));

    // A stop.
    sup.shutdown().await;
    gone(second, port);
}

#[test]
fn nothing_a_companion_started_outlives_its_removal() {
    let _one = serial();
    runtime().block_on(nothing_a_companion_started_outlives_its_removal_run());
}

async fn nothing_a_companion_started_outlives_its_removal_run() {
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let pids = data.path().join("holder.pid");
    let port = free_port();
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    sup.add(companion(data.path(), &port.to_string(), &pids))
        .unwrap_or_else(|e| panic!("{e}"));
    let pid = squatter(&pids, port, None);
    sup.remove(&id("qbittorrent")).await;
    gone(pid, port);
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
    let pids = data.path().join("holder.pid");
    let port = free_port();
    // Left for the supervisor's sweep to kill and reap.
    #[allow(clippy::zombie_processes)]
    let _left = again("holder")
        .env("FAKE_PORT", port.to_string())
        .env("FAKE_PIDFILE", &pids)
        .spawn()
        .unwrap_or_else(|e| panic!("{e}"));
    let mut pid = 0;
    wait_until("the leftover's pid", || {
        pid = std::fs::read_to_string(&pids)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        pid != 0
    });
    wait_until("the leftover's port", || !port_free(port));
    let sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), slow())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    gone(pid, port);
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
    let mut spec = companion(data.path(), "0", &data.path().join("unused")).spawn;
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
    assert!(alive(started.pid), "a sweep killed a companion");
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
    let pids = data.path().join("holder.pid");
    let port = free_port();
    let mut work = again("work")
        .env("FAKE_DATA", data.path())
        .env("FAKE_PORT", port.to_string())
        .env("FAKE_PIDFILE", &pids)
        .spawn()
        .unwrap_or_else(|e| panic!("{e}"));
    let mut pid = 0;
    wait_until("the grandchild's pid", || {
        pid = std::fs::read_to_string(&pids)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        pid != 0
    });
    wait_until("the grandchild's port", || !port_free(port));
    let rec: pidfile::Record = serde_json::from_slice(
        &std::fs::read(pidfile::run_dir(data.path()).join("qbittorrent.json"))
            .unwrap_or_else(|e| panic!("{e}")),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    // The work child dies and is reaped; then the hook, with nothing
    // started again yet.
    let _ = work.kill();
    let _ = work.wait();
    // One call, as the init makes it. The holder is the companion's own
    // child at first: it becomes this process's only as the companion
    // exits, and the same call takes it.
    let done = pidfile::kill_all_adopted(std::process::id());
    assert!(done.complete(), "{done:?}");
    assert!(done.reaped >= 2, "{done:?}");
    assert!(!alive(rec.pid) && !alive(pid));
    for p in [rec.pid, pid] {
        let p = Pid::from_raw(p as i32).unwrap_or_else(|| panic!("pid"));
        wait_until("the reap", || {
            matches!(waitpid(Some(p), WaitOptions::NOHANG), Ok(Some(_)) | Err(_))
        });
    }
    wait_until("the port to be free", || port_free(port));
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
    assert!(theirs.iter().all(|p| alive(*p)));
    let _ = parent.kill();
    let _ = parent.wait();
    // Its child is this process's (the subreaper): a sweep takes it.
    let swept = contain::sweep(contain::SWEEP_WAIT);
    assert!(swept.complete());
    wait_until("the other child to go", || {
        theirs.iter().all(|p| !alive(*p))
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
    let mut running = again("hang").spawn().unwrap_or_else(|e| panic!("{e}"));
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
    assert!(alive(running.id()), "a running one was touched");
    let _ = running.kill();
    let _ = running.wait();
}

#[test]
fn the_switch_is_off_in_test_builds() {
    const { assert!(!contain::ENABLED) };
}
