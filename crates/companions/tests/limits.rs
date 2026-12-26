//! Companion limits, sandbox and route gate against a real process
//! (CMP-4b).
//!
//! **The fake companion is this test binary,** as in `tests/supervise.rs`:
//! it runs itself filtered to [`fake_companion`] with `FAKE_MODE` set. On
//! Linux the launcher is this binary too, filtered to [`fake_launcher`],
//! which acts as Lodestar's launcher when the plan is in its environment.
//! Under Landlock the companion may only run what's in its install folder,
//! so the Linux tests copy this binary there.
//!
//! Every wait is a condition polled against a deadline of at least 10 s.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lodestar_companions::CompanionId;
use lodestar_companions::supervise::egress::{self, Follows, GateError, Route};
use lodestar_companions::supervise::{
    Companion, EnvName, LogRing, NoHook, SpawnSpec, State, Status, Supervisor, Timings,
};
use lodestar_sources::egress::{DownReason, RouteKind, RouteState};
use tokio::sync::watch;

const DEADLINE: Duration = Duration::from_secs(60);

/// The fake companion. Never returns when `FAKE_MODE` is set.
#[test]
fn fake_companion() {
    let Ok(mode) = std::env::var("FAKE_MODE") else {
        return;
    };
    let mut out = std::io::stdout();
    match mode.as_str() {
        "hang" => {
            let _ = writeln!(out, "READY");
        }
        "crash" => std::process::exit(3),
        #[cfg(target_os = "linux")]
        "limits" => {
            use rustix::process::{Resource, getrlimit};
            let show = |r: Option<u64>| r.map_or("unlimited".to_owned(), |v| v.to_string());
            let n = getrlimit(Resource::Nofile);
            let a = getrlimit(Resource::As);
            let c = getrlimit(Resource::Core);
            let _ = writeln!(
                out,
                "LIMITS nofile={}/{} as={} core={}",
                show(n.current),
                show(n.maximum),
                show(a.current),
                show(c.current)
            );
        }
        "probe" => {
            let data = PathBuf::from(std::env::var_os("FAKE_DATA").unwrap_or_default());
            let read = |p: PathBuf| match std::fs::read(p) {
                Ok(_) => "ok",
                Err(_) => "denied",
            };
            let _ = writeln!(out, "READ_DATA {}", read(data.join("secrets.key")));
            let _ = writeln!(
                out,
                "READ_RUN {}",
                read(data.join("companions").join("run").join("canary"))
            );
            let _ = writeln!(
                out,
                "READ_OTHER {}",
                read(data.join("companions").join("prowlarr").join("config.xml"))
            );
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
                let got = openat2(CWD, ".", OFlags::PATH, Mode::empty(), ResolveFlags::empty());
                let _ = writeln!(out, "OPENAT2 {:?}", got.err());
            }
            for (k, folder) in std::env::vars_os() {
                if let Some(name) = k.to_str().and_then(|k| k.strip_prefix("FAKE_FOLDER_")) {
                    let wrote = std::fs::write(Path::new(&folder).join("f"), b"x").is_ok();
                    let _ = writeln!(out, "WRITE_{name} {}", if wrote { "ok" } else { "denied" });
                }
            }
            let wrote = std::fs::write("probe.txt", b"x").is_ok();
            let _ = writeln!(out, "WRITE_HOME {}", if wrote { "ok" } else { "denied" });
        }
        // Saves a file as .NET does its login keys: written in the system's
        // folder for temporary files, then moved to a folder of its own.
        #[cfg(unix)]
        "temp" => {
            let saved = || -> std::io::Result<Vec<u8>> {
                let made = std::env::temp_dir().join("tmpA1.tmp");
                std::fs::write(&made, b"key")?;
                std::fs::create_dir_all("asp")?;
                std::fs::rename(&made, "asp/key.xml")?;
                std::fs::read("asp/key.xml")
            };
            let said = |ok: bool| if ok { "ok" } else { "denied" };
            let kept = saved().is_ok_and(|b| b == b"key");
            let _ = writeln!(out, "TEMP_KEPT {}", said(kept));
            let shared = format!("/tmp/lodestar-test-{}", std::process::id());
            let got = std::fs::write(&shared, b"x").is_ok();
            let _ = std::fs::remove_file(&shared);
            let _ = writeln!(out, "SHARED_TMP {}", said(got));
        }
        _ => std::process::exit(64),
    }
    let _ = out.flush();
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// The launcher: with the plan in its environment, applies it and execs
/// the companion. Without it, does nothing.
#[test]
fn fake_launcher() {
    #[cfg(target_os = "linux")]
    if std::env::var_os(lodestar_companions::supervise::limits_linux::PLAN_ENV).is_some() {
        if std::env::var_os("FAKE_SYSTEMD").is_some() {
            without_openat2();
        }
        std::process::exit(lodestar_companions::supervise::limits_linux::run_launcher());
    }
}

/// Answers `openat2` with `ENOSYS` from here on, in this process and what it
/// starts, as systemd does in a service with `RestrictSUIDSGID=`.
#[cfg(target_os = "linux")]
fn without_openat2() {
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, apply_filter};
    /// The same on every architecture.
    const OPENAT2: i64 = 437;
    let filter = SeccompFilter::new(
        [(OPENAT2, Vec::new())].into(),
        SeccompAction::Allow,
        SeccompAction::Errno(rustix::io::Errno::NOSYS.raw_os_error() as u32),
        std::env::consts::ARCH.try_into().unwrap(),
    );
    let program: BpfProgram = filter.unwrap().try_into().unwrap();
    apply_filter(&program).unwrap();
}

/// Every event logged in this binary: its id and its fields.
#[cfg(target_os = "linux")]
struct Logged(std::sync::Mutex<Vec<String>>);

#[cfg(target_os = "linux")]
impl lodestar_log::Sink for Logged {
    fn record(&self, record: &lodestar_log::Record<'_>) {
        let text = record.text(lodestar_log::Mask::NONE, None);
        let fields = text.strip_prefix(record.event.message).unwrap_or(&text);
        let line = format!("{}{fields}", record.event.id);
        self.0.lock().unwrap().push(line);
    }
}

/// What's been logged since the first call, whichever test made it.
#[cfg(target_os = "linux")]
fn logged() -> Vec<String> {
    static SINK: std::sync::OnceLock<Logged> = std::sync::OnceLock::new();
    let sink = SINK.get_or_init(|| Logged(std::sync::Mutex::new(Vec::new())));
    let _ = lodestar_log::set_sink(sink);
    for e in lodestar_companions::log_events::CATALOGUE.events {
        e.set_on(true);
    }
    sink.0.lock().unwrap().clone()
}

fn id(s: &str) -> CompanionId {
    CompanionId::parse(s).unwrap_or_else(|e| panic!("{e:?}"))
}

fn args_for(test: &str) -> Vec<OsString> {
    [test, "--exact", "--nocapture", "--test-threads=1", "-q"]
        .map(OsString::from)
        .to_vec()
}

fn spec(data: &Path, name: &str, exe: PathBuf, env: &[(&str, &OsString)]) -> SpawnSpec {
    SpawnSpec {
        id: id(name),
        executable: exe,
        args: args_for("fake_companion"),
        env: env
            .iter()
            .map(|(k, v)| {
                (
                    EnvName::parse(k).unwrap_or_else(|e| panic!("{e}")),
                    (*v).clone(),
                )
            })
            .collect(),
        data_dir: data.to_owned(),
        allow_privileged: true,
    }
}

fn companion(spawn: SpawnSpec) -> Companion {
    Companion {
        spawn,
        depends_on: Vec::new(),
        probe: None,
        secrets: Vec::new(),
        stop: None,
        prepare: None,
    }
}

fn me() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|e| panic!("{e}"))
}

fn fast() -> Timings {
    Timings {
        backoff_start: Duration::from_millis(10),
        backoff_cap: Duration::from_millis(40),
        crash_window: Duration::from_secs(600),
        crash_limit: 2,
        health_every: Duration::from_millis(50),
        health_failures: 3,
        stop_deadline: Duration::from_millis(500),
    }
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

async fn wait_lines(ring: &LogRing, prefix: &str, count: usize) -> Vec<String> {
    let until = Instant::now() + DEADLINE;
    loop {
        let got: Vec<String> = ring
            .lines()
            .into_iter()
            .filter(|l| l.starts_with(prefix))
            .collect();
        if got.len() >= count {
            return got;
        }
        assert!(
            Instant::now() < until,
            "wanted {count} {prefix:?} lines; saw {:?}",
            ring.lines()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---- the route gate (every platform) -------------------------------

fn route(kind: RouteKind, state: RouteState) -> (watch::Sender<RouteState>, Route) {
    let (tx, rx) = watch::channel(state);
    (tx, Route { kind, state: rx })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_companion_runs_only_while_its_route_is_up_and_holds_are_not_crashes() {
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let hang = OsString::from("hang");
    let c = companion(spec(
        data.path(),
        "qbittorrent",
        me(),
        &[("FAKE_MODE", &hang)],
    ));
    let (tx, r) = route(RouteKind::Interface, RouteState::Unchecked);
    let gated = egress::add(&mut sup, c, Follows::of(&id("qbittorrent")), r)
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        gated.decision,
        egress::Decision::Follow(RouteKind::Interface)
    );
    let q = id("qbittorrent");
    let mut st = sup.status(&q).unwrap_or_else(|| panic!("not supervised"));
    let ring = sup.logs(&q).unwrap_or_else(|| panic!("no ring"));
    // Not checked yet, then down: it never starts.
    assert_eq!(st.borrow().state, State::Held);
    let _ = tx.send(RouteState::Down(DownReason::InterfaceDown));
    wait_status(&mut st, "held", |s| s.state == State::Held).await;
    assert!(
        ring.lines().is_empty(),
        "started while down: {:?}",
        ring.lines()
    );
    // Up, down, up, ... with a crash limit of 2: never Needs attention.
    for round in 1..=4 {
        let _ = tx.send(RouteState::Up);
        wait_status(&mut st, "running", |s| s.state == State::Running).await;
        // One start per time the route came up, and none while it was down.
        assert_eq!(wait_lines(&ring, "READY", round).await.len(), round);
        let _ = tx.send(RouteState::Down(DownReason::InterfaceMissing));
        let s = wait_status(&mut st, "held again", |s| s.state == State::Held).await;
        assert_eq!(s.restarts, 0, "a hold counted as a crash");
    }
    assert_eq!(ring.lines().iter().filter(|l| *l == "READY").count(), 4);
    // Nothing reports the route any more: it stays held.
    let _ = tx.send(RouteState::Up);
    wait_status(&mut st, "running", |s| s.state == State::Running).await;
    drop(tx);
    let s = wait_status(&mut st, "held, route gone", |s| s.state == State::Held).await;
    assert_eq!(s.restarts, 0);
    drop(gated);
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_route_the_companion_cant_follow_never_starts_it() {
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let hang = OsString::from("hang");
    for (name, kind) in [
        ("prowlarr", RouteKind::Interface),
        ("prowlarr", RouteKind::BindAddress),
        ("qbittorrent", RouteKind::Socks5),
    ] {
        let c = companion(spec(data.path(), name, me(), &[("FAKE_MODE", &hang)]));
        let (_tx, r) = route(kind, RouteState::Up);
        let got = egress::add(&mut sup, c, Follows::of(&id(name)), r);
        assert_eq!(got.err(), Some(GateError::CantFollow(kind)), "{name}");
        assert!(sup.status(&id(name)).is_none(), "{name} was added");
    }
    // Direct: it just runs.
    let c = companion(spec(data.path(), "prowlarr", me(), &[("FAKE_MODE", &hang)]));
    let (_tx, r) = route(RouteKind::Direct, RouteState::Up);
    let gated =
        egress::add(&mut sup, c, Follows::of(&id("prowlarr")), r).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(gated.decision, egress::Decision::Direct);
    let mut st = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("not supervised"));
    wait_status(&mut st, "running", |s| s.state == State::Running).await;
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn needs_attention_survives_a_route_flap_and_dropping_the_gate_holds() {
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let crash = OsString::from("crash");
    let c = companion(spec(
        data.path(),
        "qbittorrent",
        me(),
        &[("FAKE_MODE", &crash)],
    ));
    let (tx, r) = route(RouteKind::Interface, RouteState::Up);
    let gated = egress::add(&mut sup, c, Follows::of(&id("qbittorrent")), r)
        .unwrap_or_else(|e| panic!("{e}"));
    let q = id("qbittorrent");
    let mut st = sup.status(&q).unwrap_or_else(|| panic!("not supervised"));
    let attention = State::NeedsAttention(lodestar_companions::supervise::Attention::CrashLoop);
    let before = wait_status(&mut st, "crash loop", |s| s.state == attention).await;
    // Down and back up: still waiting for you, no new starts.
    let _ = tx.send(RouteState::Down(DownReason::InterfaceDown));
    wait_status(&mut st, "held", |s| s.state == State::Held).await;
    let _ = tx.send(RouteState::Up);
    let after = wait_status(&mut st, "crash loop again", |s| s.state == attention).await;
    assert_eq!(after.restarts, before.restarts, "a route flap restarted it");

    // A running companion whose gate is dropped is held, not left running.
    let hang = OsString::from("hang");
    let p = companion(spec(data.path(), "prowlarr", me(), &[("FAKE_MODE", &hang)]));
    let (_tx2, r2) = route(RouteKind::Socks5, RouteState::Up);
    let g2 = egress::add(&mut sup, p, Follows::of(&id("prowlarr")), r2)
        .unwrap_or_else(|e| panic!("{e}"));
    let mut st2 = sup
        .status(&id("prowlarr"))
        .unwrap_or_else(|| panic!("not supervised"));
    wait_status(&mut st2, "running", |s| s.state == State::Running).await;
    drop(g2);
    wait_status(&mut st2, "held after drop", |s| s.state == State::Held).await;
    drop(gated);
    sup.shutdown().await;
}

/// A real `PluginEgress` from the factory: the loopback interface is up,
/// a missing one is down.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_factory_route_drives_the_gate() {
    use lodestar_sources::egress::{Egress, EgressFactory, Endpoints, NoCredentials};
    let factory = EgressFactory::new(Arc::new(NoCredentials));
    let up = factory
        .build(
            "companion:qbittorrent",
            &Egress::Interface("lo".into()),
            Endpoints::manifest(&[]),
        )
        .await;
    let down = factory
        .build(
            "companion:qbittorrent",
            &Egress::Interface("nosuchif0".into()),
            Endpoints::manifest(&[]),
        )
        .await;
    assert_eq!(up.check_now().await, RouteState::Up);
    assert!(matches!(down.check_now().await, RouteState::Down(_)));
    assert_eq!(Route::of(&up).kind, RouteKind::Interface);

    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let hang = OsString::from("hang");
    let follows = Follows::of(&id("qbittorrent"));
    let a = companion(spec(
        data.path(),
        "qbittorrent",
        me(),
        &[("FAKE_MODE", &hang)],
    ));
    let _ga = egress::add(&mut sup, a, follows, Route::of(&up)).unwrap_or_else(|e| panic!("{e}"));
    let mut st = sup
        .status(&id("qbittorrent"))
        .unwrap_or_else(|| panic!("none"));
    wait_status(&mut st, "running on lo", |s| s.state == State::Running).await;
    sup.shutdown().await;

    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let mut sup = Supervisor::new(data.path().to_owned(), Arc::new(NoHook), fast())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let b = companion(spec(
        data.path(),
        "qbittorrent",
        me(),
        &[("FAKE_MODE", &hang)],
    ));
    let _gb = egress::add(&mut sup, b, follows, Route::of(&down)).unwrap_or_else(|e| panic!("{e}"));
    let st = sup
        .status(&id("qbittorrent"))
        .unwrap_or_else(|| panic!("none"));
    assert_eq!(st.borrow().state, State::Held);
    sup.shutdown().await;
}

// ---- Linux: rlimits and Landlock -----------------------------------

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use lodestar_companions::supervise::limits::{Level, Mechanism, host_sandbox};
    use lodestar_companions::supervise::{Confinement, Launcher, Limits, Sandbox};

    /// A data folder with secrets outside the companion's folder, and this
    /// binary installed as the companion.
    struct Setup {
        _tmp: tempfile::TempDir,
        data: PathBuf,
        install: PathBuf,
        exe: PathBuf,
    }

    fn setup(name: &str) -> Setup {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let data = tmp.path().join("data");
        let install = data.join("companions").join(name).join("1.0.0");
        let run = data.join("companions").join("run");
        let other = data.join("companions").join("prowlarr");
        for d in [&install, &run, &other] {
            std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("{e}"));
        }
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700));
        let write = |p: PathBuf| std::fs::write(p, b"secret").unwrap_or_else(|e| panic!("{e}"));
        write(data.join("secrets.key"));
        write(run.join("canary"));
        write(other.join("config.xml"));
        let exe = install.join("fake");
        copy_program(&exe);
        Setup {
            _tmp: tmp,
            data,
            install,
            exe,
        }
    }

    /// This binary, copied by another process: a child another test starts
    /// meanwhile inherits this one's open files until its own `exec`, and
    /// Linux refuses to run a file somebody has open for writing.
    fn copy_program(to: &Path) {
        let done = std::process::Command::new("cp").arg(me()).arg(to).status();
        assert!(done.is_ok_and(|s| s.success()), "cp to {}", to.display());
    }

    fn sandbox(limits: Limits) -> Sandbox {
        Sandbox::new(
            limits,
            Launcher {
                exe: me(),
                args: args_for("fake_launcher"),
            },
        )
        .unwrap_or_else(|e| panic!("{e}"))
    }

    async fn run_one(s: &Setup, sb: &Sandbox, mode: &str) -> (Supervisor, LogRing) {
        run_one_with(s, sb, mode, &[]).await
    }

    /// The same with `set` in its environment.
    async fn run_one_with(
        s: &Setup,
        sb: &Sandbox,
        mode: &str,
        set: &[&str],
    ) -> (Supervisor, LogRing) {
        let mut sup = Supervisor::new(s.data.clone(), sb.hook(), fast())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let (mode, data) = (OsString::from(mode), s.data.clone().into_os_string());
        let one = OsString::from("1");
        let mut env = vec![("FAKE_MODE", &mode), ("FAKE_DATA", &data)];
        env.extend(set.iter().map(|k| (*k, &one)));
        let raw = spec(&s.data, "qbittorrent", s.exe.clone(), &env);
        let (wrapped, _) = sb
            .prepare(
                raw,
                &Confinement {
                    install: s.install.clone(),
                    downloads: None,
                },
            )
            .unwrap_or_else(|e| panic!("{e}"));
        sup.add(companion(wrapped))
            .unwrap_or_else(|e| panic!("{e}"));
        let ring = sup
            .logs(&id("qbittorrent"))
            .unwrap_or_else(|| panic!("no ring"));
        // A start that fails says so here, not as output that never comes.
        let mut st = sup
            .status(&id("qbittorrent"))
            .unwrap_or_else(|| panic!("none"));
        let got = wait_status(&mut st, "a start", |s| {
            matches!(s.state, State::Running | State::NeedsAttention(_))
        })
        .await;
        assert_eq!(got.state, State::Running, "{got:?}");
        (sup, ring)
    }

    /// Under `DynamicUser=yes`, `/var/lib/lodestar` is a link to
    /// `/var/lib/private/lodestar`: everything still starts, and stays
    /// confined, when the data folder is reached through a link.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_data_folder_reached_through_a_link_still_starts() {
        let Setup {
            _tmp,
            data,
            install: _,
            exe: _,
        } = setup("qbittorrent");
        let link = data.parent().unwrap_or(&data).join("link");
        std::os::unix::fs::symlink(&data, &link).unwrap_or_else(|e| panic!("{e}"));
        let install = link.join("companions").join("qbittorrent").join("1.0.0");
        let s = Setup {
            _tmp,
            exe: install.join("fake"),
            install,
            data: link,
        };
        let sb = sandbox(Limits::default());
        let (sup, ring) = run_one(&s, &sb, "probe").await;
        let lines = wait_lines(&ring, "WRITE_HOME", 1).await;
        assert_eq!(lines, ["WRITE_HOME ok"]);
        let all = ring.lines();
        if landlock_enforced(&s, &sb) {
            for want in ["READ_DATA denied", "READ_RUN denied", "READ_OTHER denied"] {
                assert!(all.iter().any(|l| l == want), "no {want:?} in {all:?}");
            }
        }
        sup.shutdown().await;
    }

    /// Under Lodestar's own systemd unit `openat2` isn't there
    /// ([`without_openat2`]). A companion starts all the same, and is as
    /// confined: its launcher, its sandbox and containment on, as shipped.
    /// In a process of its own, since containment takes every other child
    /// of the process for a stray.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_companion_starts_where_systemd_takes_openat2_away() {
        use lodestar_companions::supervise::contain;
        const NAME: &str = "linux::a_companion_starts_where_systemd_takes_openat2_away";
        if std::env::var_os("LODESTAR_TEST_CONTAINED").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env("LODESTAR_TEST_CONTAINED", "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            let why = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success() && said.contains("1 passed"),
                "{said}{why}"
            );
            return;
        }
        contain::enable();
        let s = setup("qbittorrent");
        let sb = sandbox(Limits::default());
        let (sup, ring) = run_one_with(&s, &sb, "probe", &["FAKE_SYSTEMD"]).await;
        let lines = wait_lines(&ring, "WRITE_HOME", 1).await;
        assert_eq!(lines, ["WRITE_HOME ok"]);
        let mut want = vec!["OPENAT2 Some(Os { code: 38"];
        if landlock_enforced(&s, &sb) {
            want.extend(["READ_DATA denied", "READ_RUN denied", "READ_OTHER denied"]);
        }
        let all = ring.lines();
        for want in want {
            assert!(all.iter().any(|l| l.starts_with(want)), "{want:?}: {all:?}");
        }
        assert!(contain::is_on() && contain::start());
        sup.shutdown().await;
        assert_eq!(
            contain::sweep(contain::SWEEP_WAIT),
            contain::Swept::default()
        );
    }

    fn landlock_enforced(s: &Setup, sb: &Sandbox) -> bool {
        let (_, report) = sb
            .prepare(
                spec(&s.data, "qbittorrent", s.exe.clone(), &[]),
                &Confinement {
                    install: s.install.clone(),
                    downloads: None,
                },
            )
            .unwrap_or_else(|e| panic!("{e}"));
        report.sandbox.level != Level::None
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_companion_runs_with_its_rlimits() {
        let s = setup("qbittorrent");
        let sb = sandbox(Limits {
            open_files: 1000,
            memory: Some(64 << 30),
        });
        let (_, report) = sb
            .prepare(
                spec(&s.data, "qbittorrent", s.exe.clone(), &[]),
                &Confinement {
                    install: s.install.clone(),
                    downloads: None,
                },
            )
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report.limits.open_files, Some(1000));
        assert_eq!(report.limits.memory, Some(64 << 30));
        // No cgroup is used in this version.
        assert_eq!(report.limits.mechanism, Mechanism::Rlimits);
        assert_eq!(report.limits.cgroup_skipped, Some("not_delegated"));
        let (sup, ring) = run_one(&s, &sb, "limits").await;
        let line = wait_lines(&ring, "LIMITS", 1).await.remove(0);
        assert_eq!(
            line,
            format!("LIMITS nofile=1000/1000 as={} core=0", 64u64 << 30)
        );
        // The record names the companion, not the launcher.
        let rec = std::fs::read_to_string(
            s.data
                .join("companions")
                .join("run")
                .join("qbittorrent.json"),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let canon = std::fs::canonicalize(&s.exe).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            rec.contains(&*canon.to_string_lossy()),
            "record {rec} doesn't name {}",
            canon.display()
        );
        sup.shutdown().await;
    }

    /// A companion's temporary files have a folder of their own in its
    /// sandbox, and can be moved from there to the rest of its home. The
    /// system's shared one stays out of reach.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_made_in_the_temp_folder_can_be_kept() {
        let s = setup("qbittorrent");
        let sb = sandbox(Limits::default());
        let enforced = landlock_enforced(&s, &sb);
        let (sup, ring) = run_one(&s, &sb, "temp").await;
        let shared = wait_lines(&ring, "SHARED_TMP", 1).await;
        let saved = wait_lines(&ring, "TEMP_KEPT", 1).await;
        assert_eq!(saved, ["TEMP_KEPT ok"]);
        if enforced {
            assert_eq!(shared, ["SHARED_TMP denied"]);
        }
        let home = s.data.join("companions/qbittorrent/home");
        assert_eq!(std::fs::read_dir(home.join("temp")).unwrap().count(), 0);
        sup.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn landlock_keeps_the_companion_out_of_lodestars_data() {
        let s = setup("qbittorrent");
        let sb = sandbox(Limits::default());
        let (_, report) = sb
            .prepare(
                spec(&s.data, "qbittorrent", s.exe.clone(), &[]),
                &Confinement {
                    install: s.install.clone(),
                    downloads: None,
                },
            )
            .unwrap_or_else(|e| panic!("{e}"));
        // What an install offer shows is what the launch gets.
        assert_eq!(report.sandbox, host_sandbox());
        let (sup, ring) = run_one(&s, &sb, "probe").await;
        let lines = wait_lines(&ring, "WRITE_HOME", 1).await;
        assert_eq!(lines, ["WRITE_HOME ok"]);
        let all = ring.lines();
        match report.sandbox.level {
            Level::Full | Level::Partial => {
                for want in ["READ_DATA denied", "READ_RUN denied", "READ_OTHER denied"] {
                    assert!(all.iter().any(|l| l == want), "no {want:?} in {all:?}");
                }
            }
            Level::None => {
                // The kernel doesn't enforce it: the report says so.
                assert_eq!(report.sandbox.reason, "landlock_unavailable");
                assert!(all.iter().any(|l| l == "READ_DATA ok"), "{all:?}");
            }
        }
        sup.shutdown().await;
    }

    /// Each start's sandbox has the one downloads folder that start names:
    /// after a change, in either direction, never the other one as well.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_has_the_one_downloads_folder_it_names() {
        let s = setup("qbittorrent");
        let sb = sandbox(Limits::default());
        let folders = ["OWN", "NEW"].map(|n| s.data.parent().unwrap().join(n));
        for f in &folders {
            std::fs::create_dir_all(f).unwrap();
        }
        let enforced = landlock_enforced(&s, &sb);
        for (at, other) in [(0, 1), (1, 0), (0, 1)] {
            let mut sup = Supervisor::new(s.data.clone(), sb.hook(), fast())
                .await
                .unwrap();
            let [own, new] = folders.clone().map(PathBuf::into_os_string);
            let (mode, data) = (OsString::from("probe"), s.data.clone().into_os_string());
            let env = [
                ("FAKE_MODE", &mode),
                ("FAKE_DATA", &data),
                ("FAKE_FOLDER_OWN", &own),
                ("FAKE_FOLDER_NEW", &new),
            ];
            let raw = spec(&s.data, "qbittorrent", s.exe.clone(), &env);
            let confinement = Confinement {
                install: s.install.clone(),
                downloads: Some(folders[at].clone()),
            };
            let (wrapped, _) = sb.prepare(raw, &confinement).unwrap();
            sup.add(companion(wrapped)).unwrap();
            let ring = sup.logs(&id("qbittorrent")).unwrap();
            wait_lines(&ring, "WRITE_HOME", 1).await;
            let all = ring.lines();
            let said = |i: usize, how: &str| {
                let line = format!("WRITE_{} {how}", ["OWN", "NEW"][i]);
                assert!(all.contains(&line), "{line:?}: {all:?}");
            };
            said(at, "ok");
            if enforced {
                said(other, "denied");
            }
            sup.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_granted_folder_swapped_for_a_link_is_never_followed() {
        let s = setup("qbittorrent");
        let dl = s.data.parent().unwrap_or(&s.data).join("downloads");
        std::fs::create_dir_all(&dl).unwrap_or_else(|e| panic!("{e}"));
        let sb = sandbox(Limits::default());
        let mut sup = Supervisor::new(s.data.clone(), sb.hook(), fast())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let (mode, data) = (OsString::from("probe"), s.data.clone().into_os_string());
        let raw = spec(
            &s.data,
            "qbittorrent",
            s.exe.clone(),
            &[("FAKE_MODE", &mode), ("FAKE_DATA", &data)],
        );
        let (wrapped, report) = sb
            .prepare(
                raw,
                &Confinement {
                    install: s.install.clone(),
                    downloads: Some(dl.clone()),
                },
            )
            .unwrap_or_else(|e| panic!("{e}"));
        // Between `prepare` (or a run) and the next start, the downloads
        // folder becomes a link to Lodestar's data folder.
        std::fs::remove_dir(&dl).unwrap_or_else(|e| panic!("{e}"));
        std::os::unix::fs::symlink(&s.data, &dl).unwrap_or_else(|e| panic!("{e}"));
        sup.add(companion(wrapped))
            .unwrap_or_else(|e| panic!("{e}"));
        let ring = sup
            .logs(&id("qbittorrent"))
            .unwrap_or_else(|| panic!("no ring"));
        let mut st = sup
            .status(&id("qbittorrent"))
            .unwrap_or_else(|| panic!("none"));
        if report.sandbox.level != Level::None {
            // The launcher refuses to open the link: it never starts.
            wait_status(&mut st, "refused start", |s| {
                matches!(s.state, State::NeedsAttention(_))
            })
            .await;
            assert!(
                !ring.lines().iter().any(|l| l.starts_with("READ_DATA")),
                "{:?}",
                ring.lines()
            );
        }
        sup.shutdown().await;
    }

    /// The same in its sandbox: its end isn't taken for the launcher's.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_that_ends_at_once_was_started_in_its_sandbox() {
        let s = setup("qbittorrent");
        let sb = sandbox(Limits::default());
        let copied = std::process::Command::new("cp")
            .arg("-L")
            .arg("/bin/false")
            .arg(&s.exe)
            .status();
        assert!(copied.unwrap().success());
        for round in 0..100 {
            let raw = spec(&s.data, "qbittorrent", s.exe.clone(), &[]);
            let confinement = Confinement {
                install: s.install.clone(),
                downloads: None,
            };
            let (wrapped, _) = sb.prepare(raw, &confinement).unwrap();
            let hook = sb.hook();
            let started = tokio::task::spawn_blocking(move || {
                lodestar_companions::supervise::process::spawn(&wrapped, hook.as_ref())
            });
            let mut started = started
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("round {round}: {e}"));
            let exit = started.child.wait().await.unwrap();
            assert_eq!(exit.code(), Some(1), "round {round}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_launcher_that_cant_launch_fails_the_start() {
        // A damaged plan, and a target that became a link out of
        // `<data>/companions/`: the launcher exits, the hook sees it and the
        // start fails, so nothing is recorded. So does a program that can't
        // be run, by its mode or for want of what runs it.
        logged();
        for (case, want) in [
            ("damaged plan", "launcher_bad_plan"),
            ("target outside companions", "launcher_bad_target"),
            ("not executable", "launcher_exec_denied"),
            ("no loader", "launcher_exec_missing"),
        ] {
            let s = setup("qbittorrent");
            let sb = sandbox(Limits::default());
            let mut sup = Supervisor::new(s.data.clone(), sb.hook(), fast())
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            let hang = OsString::from("hang");
            let raw = spec(
                &s.data,
                "qbittorrent",
                s.exe.clone(),
                &[("FAKE_MODE", &hang)],
            );
            let (mut wrapped, _) = sb
                .prepare(
                    raw,
                    &Confinement {
                        install: s.install.clone(),
                        downloads: None,
                    },
                )
                .unwrap_or_else(|e| panic!("{e}"));
            if case == "damaged plan" {
                for (k, v) in &mut wrapped.env {
                    if k.as_str() == lodestar_companions::supervise::limits_linux::PLAN_ENV {
                        *v = OsString::from("garbage");
                    }
                }
            } else if case == "not executable" {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::Permissions::from_mode(0o644);
                std::fs::set_permissions(&s.exe, mode).unwrap();
            } else if case == "no loader" {
                std::fs::write(&s.exe, "#!/nowhere/loader\n").unwrap();
            } else {
                // After `prepare`, the installed program becomes a link to
                // a program outside `companions/`.
                std::fs::remove_file(&s.exe).unwrap_or_else(|e| panic!("{e}"));
                std::os::unix::fs::symlink(me(), &s.exe).unwrap_or_else(|e| panic!("{e}"));
            }
            sup.add(companion(wrapped))
                .unwrap_or_else(|e| panic!("{e}"));
            let mut st = sup
                .status(&id("qbittorrent"))
                .unwrap_or_else(|| panic!("none"));
            let got = wait_status(&mut st, case, |s| {
                matches!(s.state, State::NeedsAttention(_))
            })
            .await;
            assert!(got.restarts >= 2, "{case}");
            // The log has the launcher's own code, once.
            let code = got.not_started.unwrap();
            assert_eq!(code, want, "{case}");
            let line =
                format!("companions.start_failed companion=qbittorrent reason={code} exit=0");
            let logged = logged();
            let of = |l: &&String| **l == line;
            assert_eq!(logged.iter().filter(of).count(), 1, "{case}: {logged:?}");
            assert!(
                !s.data
                    .join("companions")
                    .join("run")
                    .join("qbittorrent.json")
                    .exists(),
                "{case}"
            );
            sup.shutdown().await;
        }
    }
}

// ---- Windows: the Job Object ----------------------------------------

#[cfg(windows)]
mod windows {
    use super::*;
    use lodestar_companions::supervise::limits::{Level, Mechanism, host_sandbox};
    use lodestar_companions::supervise::{Confinement, Launcher, Limits, Sandbox, process};

    #[tokio::test(flavor = "multi_thread")]
    async fn companions_are_in_the_job_and_die_when_it_closes() {
        let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let install = data
            .path()
            .join("companions")
            .join("qbittorrent")
            .join("1.0.0");
        std::fs::create_dir_all(&install).unwrap_or_else(|e| panic!("{e}"));
        let exe = install.join("fake.exe");
        std::fs::copy(me(), &exe).unwrap_or_else(|e| panic!("{e}"));
        let sb = Sandbox::new(
            Limits::default(),
            Launcher {
                exe: me(),
                args: Vec::new(),
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let hang = OsString::from("hang");
        let raw = spec(data.path(), "qbittorrent", exe, &[("FAKE_MODE", &hang)]);
        let (spec, report) = sb
            .prepare(
                raw,
                &Confinement {
                    install,
                    downloads: None,
                },
            )
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report.limits.mechanism, Mechanism::JobObject);
        assert!(report.limits.dies_with_lodestar);
        assert_eq!(report.sandbox.level, Level::None);
        assert_eq!(report.sandbox.reason, "no_safe_wrapper");
        assert_eq!(report.sandbox, host_sandbox());
        let hook = sb.hook();
        let started = tokio::task::spawn_blocking(move || process::spawn(&spec, hook.as_ref()))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|e| panic!("{e}"));
        let mut child = started.child;
        assert!(
            sb.job_members().contains(&started.pid),
            "{} not in {:?}",
            started.pid,
            sb.job_members()
        );
        // Closing the job (dropping its last handle) kills it.
        drop(sb);
        let exit = tokio::time::timeout(DEADLINE, child.wait())
            .await
            .unwrap_or_else(|_| panic!("still running after the job closed"));
        assert!(exit.is_ok());
    }
}
