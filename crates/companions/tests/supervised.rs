//! CMP-5g-3: the manager's real `Run`, `Supervised`, as serve wires it (and
//! #621's N3 and N5). A companion with no route isn't started; one on a
//! route it can't follow is refused (Q8); one on a route that's down is
//! held, and its health check fails at once instead of waiting the whole
//! deadline; nothing starts after shutdown. Nothing here spawns a process:
//! a held companion isn't started until its route is up.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_companions::adapter::{
    AdapterError, BoxFuture, GuardedHttp, ProbeRequest, ProbeResponse, Target,
};
use lodestar_companions::adapter::{Limits as ProbeLimits, RequestPath};
use lodestar_companions::configure::{InterfaceName, Socks5Proxy};
use lodestar_companions::detect::CompanionHttp;
use lodestar_companions::inputs::{CompanionId, PortNumber};
#[cfg(target_os = "linux")]
use lodestar_companions::manager::LOG_WENT_BACK;
use lodestar_companions::manager::{
    Launch, Outcome, Prelaunch, Routes, Run, Supervised, launch_env,
};
use lodestar_companions::supervise::bind::Bindings;
use lodestar_companions::supervise::egress::Route;
use lodestar_companions::supervise::{Launcher, Limits, Sandbox, State, Supervisor, Timings};
use lodestar_sources::egress::{DownReason, RouteKind, RouteState};
use tokio::sync::watch;

const WAIT: Duration = Duration::from_secs(10);

const DOTNET8: &str = r#"{"runtimeOptions":{"tfm":"net8.0","includedFrameworks":[{"name":"Microsoft.NETCore.App","version":"8.0.11"}]}}"#;

fn proxy() -> Socks5Proxy {
    Socks5Proxy::new("10.8.0.1:1080".parse().unwrap()).unwrap()
}

/// Never reached: nothing here runs.
struct NoHttp;

impl GuardedHttp for NoHttp {
    fn send<'a>(
        &'a self,
        _: ProbeRequest<'a>,
    ) -> BoxFuture<'a, Result<ProbeResponse, AdapterError>> {
        Box::pin(async { Err(AdapterError::Refused("test")) })
    }
}

/// One route for every companion, or none.
struct Fixed(Mutex<Option<Prelaunch>>);

impl Routes for Fixed {
    fn route<'a>(&'a self, _: &'a CompanionId) -> BoxFuture<'a, Option<Prelaunch>> {
        let r = self.0.lock().unwrap().clone();
        Box::pin(async move { r })
    }
}

struct World {
    data: tempfile::TempDir,
    routes: Arc<Fixed>,
    /// The route's state, held so it stays readable.
    state: watch::Sender<RouteState>,
}

impl World {
    fn new(kind: Option<RouteKind>) -> World {
        let (state, rx) = watch::channel(RouteState::Down(DownReason::ProxyUnreachable));
        let route = kind.map(|kind| Prelaunch {
            route: Route { kind, state: rx },
            proxy: (kind == RouteKind::Socks5).then(proxy),
            interface: None,
            downloads: None,
        });
        World {
            data: tempfile::tempdir().unwrap(),
            routes: Arc::new(Fixed(Mutex::new(route))),
            state,
        }
    }

    async fn supervised(&self) -> Supervised {
        self.supervised_with(None).await
    }

    async fn supervised_with(&self, bindings: Option<Arc<Bindings>>) -> Supervised {
        self.supervised_at(bindings, Timings::default()).await
    }

    async fn supervised_at(&self, bindings: Option<Arc<Bindings>>, t: Timings) -> Supervised {
        self.supervised_by(bindings, t, Vec::new()).await
    }

    /// The same, its launcher started with `args`.
    async fn supervised_by(
        &self,
        bindings: Option<Arc<Bindings>>,
        t: Timings,
        args: Vec<std::ffi::OsString>,
    ) -> Supervised {
        let launcher = Launcher {
            exe: std::env::current_exe().unwrap(),
            args,
        };
        let sandbox = Sandbox::new(Limits::default(), launcher).unwrap();
        let data = self.data.path().to_path_buf();
        let sup = Supervisor::new(data.clone(), sandbox.hook(), t)
            .await
            .unwrap();
        let s = Supervised::new(
            data,
            sup,
            sandbox,
            Arc::new(NoHttp),
            self.routes.clone(),
            None,
        );
        match bindings {
            Some(b) => s.with_bindings(b),
            None => s,
        }
    }

    /// An installed version's program for `id`, as the manager launches it.
    fn launch(&self, id: &str, port: u16) -> Launch {
        let install = self.data.path().join("companions").join(id).join("1.0.0");
        std::fs::create_dir_all(&install).unwrap();
        let executable = install.join(id);
        std::fs::write(&executable, b"not run").unwrap();
        // A self-contained .NET 8 build, as Prowlarr ships.
        std::fs::write(install.join(format!("{id}.runtimeconfig.json")), DOTNET8).unwrap();
        Launch {
            id: CompanionId::parse(id).unwrap(),
            executable,
            install,
            args: Vec::new(),
            target: Target::Loopback(PortNumber::new(port).unwrap()),
            secrets: Vec::new(),
            prepare: None,
        }
    }
}

#[tokio::test]
async fn a_companion_without_a_route_is_not_started() {
    let w = World::new(None);
    let s = w.supervised().await;
    let l = w.launch("prowlarr", 9696);
    let id = l.id.clone();
    assert_eq!(s.start(l).await, Err("no_route"));
    assert!(s.status(&id).is_none());
    assert!(s.logs(&id).is_none());
}

/// Q8: qBittorrent can't follow a SOCKS5 route, so it never starts, and
/// never on the direct route instead.
#[tokio::test]
async fn a_route_it_cant_follow_is_refused() {
    let w = World::new(Some(RouteKind::Socks5));
    let s = w.supervised().await;
    let l = w.launch("qbittorrent", 8080);
    let id = l.id.clone();
    assert_eq!(s.start(l).await, Err("cant_follow_route"));
    assert!(s.status(&id).is_none());
}

/// #621 N3: a companion held for its route is supervised but not
/// running, and its health check says so at once rather than after
/// `HEALTH_DEADLINE` (120 s). Its logs stay readable after it stops.
#[tokio::test]
async fn a_held_companion_fails_its_health_check_at_once() {
    let w = World::new(Some(RouteKind::Socks5));
    let s = w.supervised().await;
    let l = w.launch("prowlarr", 9696);
    let (id, target) = (l.id.clone(), l.target.clone());
    s.start(l).await.unwrap();
    let status = s.status(&id).expect("not supervised");
    assert_eq!(status.borrow().state, State::Held);
    // Held, it wasn't to start, also while its route isn't known down.
    w.state.send_replace(RouteState::Unchecked);
    assert_eq!(status.borrow().state, State::Held);
    assert_eq!(s.outcome(&id), None);
    w.state
        .send_replace(RouteState::Down(DownReason::ProxyUnreachable));
    // It's launched on its proxy (X-cmp-egress-prelaunch).
    let env = s.launched_env(&id).unwrap();
    assert!(
        env.iter()
            .any(|(k, v)| k == "ALL_PROXY" && v.to_str() == Some("socks5://10.8.0.1:1080")),
        "{env:?}"
    );
    let healthy = tokio::time::timeout(WAIT, s.healthy(&id, &target)).await;
    assert_eq!(
        healthy,
        Ok(false),
        "the health check waited for a held companion"
    );
    assert_eq!(s.logs(&id), Some(Vec::new()));
    s.stop(&id).await;
    assert!(s.status(&id).is_none());
    assert_eq!(s.logs(&id), Some(Vec::new()));
    // Nothing reads its route any more (the gate's copy and the
    // supervisor's), so a relay would stop probing it. The test's own
    // copy is in `Fixed`.
    w.routes.0.lock().unwrap().take();
    let closed = tokio::time::timeout(WAIT, w.state.closed()).await;
    assert!(closed.is_ok(), "the route is still read after the stop");
}

/// X-crfix-companions CMP-02: the downloads folder chosen at the install
/// reaches each start ([`Prelaunch::downloads`]) and is checked there: one
/// inside the companion's own folder, which a removal deletes, is refused;
/// one outside is granted.
#[tokio::test]
async fn each_start_checks_the_downloads_folder_it_names() {
    // Again in a process of its own, whose `HOME` is a folder of the test's.
    #[cfg(unix)]
    if std::env::var_os("LODESTAR_TEST_OWN_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".config")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "each_start_checks_the_downloads_folder_it_names"])
            .env("HOME", home.path())
            .env("LODESTAR_TEST_OWN_HOME", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        return;
    }
    let w = World::new(Some(RouteKind::Socks5));
    let s = w.supervised().await;
    #[cfg(unix)]
    {
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        for bad in [home.clone(), home.join(".config")] {
            w.routes.0.lock().unwrap().as_mut().unwrap().downloads = Some(bad);
            let l = w.launch("prowlarr", 9696);
            assert_eq!(s.start(l).await, Err("downloads_home"));
        }
    }
    let own = w.data.path().join("companions").join("prowlarr");
    let inside = own.join("downloads");
    std::fs::create_dir_all(&inside).unwrap();
    w.routes.0.lock().unwrap().as_mut().unwrap().downloads = Some(inside);
    let l = w.launch("prowlarr", 9696);
    assert_eq!(s.start(l).await, Err("downloads_inside_companion"));
    let outside = tempfile::tempdir().unwrap();
    w.routes.0.lock().unwrap().as_mut().unwrap().downloads = Some(outside.path().to_path_buf());
    let l = w.launch("prowlarr", 9696);
    let id = l.id.clone();
    s.start(l).await.unwrap();
    s.stop(&id).await;
}

/// A program that can't be started is told as soon as the supervisor gives
/// up on it, with why, not after the health check's whole deadline.
#[tokio::test]
async fn a_start_that_is_never_made_is_told_early() {
    let w = World::new(Some(RouteKind::Direct));
    let quick = Timings {
        backoff_start: std::time::Duration::from_millis(1),
        backoff_cap: std::time::Duration::from_millis(2),
        ..Timings::default()
    };
    let s = w.supervised_at(None, quick).await;
    w.state.send_replace(RouteState::Up);
    let mut l = w.launch("prowlarr", 9696);
    l.prepare = Some(Arc::new(|| false));
    let (id, target) = (l.id.clone(), l.target.clone());
    assert_eq!(s.outcome(&id), None);
    s.start(l).await.unwrap();
    let healthy = tokio::time::timeout(std::time::Duration::from_secs(60), s.healthy(&id, &target));
    assert!(!healthy.await.expect("it waited for the whole deadline"));
    let told = s.outcome(&id).unwrap();
    assert!(matches!(told, Outcome::NotStarted(_)), "{told:?}");
    assert_eq!(told.code(), "start_not_made");
    // Its route went down: it isn't to start, so its start isn't why.
    w.state
        .send_replace(RouteState::Down(DownReason::ProxyUnreachable));
    assert_eq!(s.outcome(&id), None);
    s.stop(&id).await;
    assert_eq!(s.outcome(&id), None);
}

/// The launcher's process ([`Sandbox`]), when a test starts it as one.
#[cfg(target_os = "linux")]
#[test]
fn fake_launcher() {
    use lodestar_companions::supervise::limits_linux::{PLAN_ENV, run_launcher};
    if std::env::var_os(PLAN_ENV).is_some() {
        std::process::exit(run_launcher());
    }
}

/// What an undone update printed stays in the log, ahead of the version
/// that runs again, until the start after that. No other start keeps any.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn the_log_of_an_undone_update_is_kept() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        println!("skipped: no companion is started as root");
        return;
    }
    let w = World::new(Some(RouteKind::Direct));
    w.state.send_replace(RouteState::Up);
    let args = ["--exact", "fake_launcher", "--nocapture"].map(Into::into);
    let s = w.supervised_by(None, Timings::default(), args.into()).await;
    let run = async |says: &str| {
        let l = w.launch("prowlarr", 9696);
        std::fs::write(&l.executable, format!("#!/bin/sh\necho {says}\nsleep 60\n")).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&l.executable, mode).unwrap();
        let id = l.id.clone();
        s.start(l).await.unwrap();
        let until = tokio::time::Instant::now() + WAIT;
        loop {
            let mut lines = s.logs(&id).unwrap();
            // The test harness that stands in for the launcher speaks too.
            lines.retain(|l| !l.is_empty() && l != "running 1 test");
            if lines.last().is_some_and(|l| l == says) {
                return lines;
            }
            let now = *s.status(&id).unwrap().borrow();
            assert!(
                tokio::time::Instant::now() < until,
                "{says}: {lines:?} {now:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let id = CompanionId::parse("prowlarr").unwrap();
    assert_eq!(run("one").await, ["one"]);
    s.stop(&id).await;
    assert_eq!(run("two").await, ["two"]);
    s.stop(&id).await;
    s.keep_log(&id);
    assert_eq!(run("three").await, ["two", LOG_WENT_BACK, "three"]);
    s.stop(&id).await;
    assert_eq!(run("four").await, ["four"]);
    s.stop(&id).await;
}

/// Serve's shutdown stops what runs, and nothing starts after it.
#[tokio::test]
async fn nothing_starts_after_shutdown() {
    let w = World::new(Some(RouteKind::Socks5));
    let s = w.supervised().await;
    let l = w.launch("prowlarr", 9696);
    let id = l.id.clone();
    s.start(l).await.unwrap();
    tokio::time::timeout(WAIT, s.shutdown())
        .await
        .expect("shutdown wasn't bounded");
    let again = w.launch("prowlarr", 9696);
    assert_eq!(s.start(again).await, Err("shutting_down"));
    assert!(s.status(&id).is_none());
}

/// X-cmp-egress-prelaunch: a SOCKS5 route whose proxy isn't known can't be
/// put into the companion's launch, so it isn't started at all: never
/// "direct, then configured".
#[tokio::test]
async fn a_route_that_cant_be_launched_on_is_refused() {
    let w = World::new(Some(RouteKind::Socks5));
    if let Some(p) = w.routes.0.lock().unwrap().as_mut() {
        p.proxy = None;
    }
    let s = w.supervised().await;
    let l = w.launch("prowlarr", 9696);
    let id = l.id.clone();
    assert_eq!(s.start(l).await, Err("route_not_expressible"));
    assert!(s.status(&id).is_none());
}

/// The launch environment carries the route: on SOCKS5, every proxy
/// variable .NET reads, with the proxy resolving names, and only loopback
/// bypassed; direct carries nothing; a kind with no launch form refuses.
#[test]
fn the_launch_environment_carries_the_route() {
    let (_tx, rx) = watch::channel(RouteState::Up);
    let pre = |kind, proxy| Prelaunch {
        route: Route {
            kind,
            state: rx.clone(),
        },
        proxy,
        interface: None,
        downloads: None,
    };
    let env = |p: &Prelaunch| {
        launch_env(p).map(|e| {
            e.into_iter()
                .map(|(k, v)| (k.as_str().to_owned(), v.into_string().unwrap()))
                .collect::<Vec<_>>()
        })
    };
    let url = "socks5://10.8.0.1:1080";
    let loopback = "localhost,127.0.0.1,::1,[::1]";
    let mut want = vec![
        ("ALL_PROXY", url),
        ("HTTP_PROXY", url),
        ("HTTPS_PROXY", url),
    ];
    if cfg!(unix) {
        want.extend([
            ("all_proxy", url),
            ("http_proxy", url),
            ("https_proxy", url),
        ]);
        want.extend([("NO_PROXY", loopback), ("no_proxy", loopback)]);
    } else {
        want.push(("NO_PROXY", loopback));
    }
    let want: Vec<(String, String)> = want
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    assert_eq!(env(&pre(RouteKind::Socks5, Some(proxy()))), Some(want));
    let v6 = Socks5Proxy::new("[fd00::1]:1080".parse().unwrap()).unwrap();
    let got = env(&pre(RouteKind::Socks5, Some(v6))).unwrap();
    assert_eq!(got[0].1, "socks5://[fd00::1]:1080");
    // Direct adds none of them, even with a proxy known.
    assert_eq!(
        env(&pre(RouteKind::Direct, Some(proxy()))),
        Some(Vec::new())
    );
    assert_eq!(env(&pre(RouteKind::Socks5, None)), None);
    assert_eq!(env(&pre(RouteKind::Interface, None)), None);
    assert_eq!(env(&pre(RouteKind::BindAddress, None)), None);
}

/// A .NET older than 8 ignores a `socks5://` proxy variable and would go
/// direct, and a program that isn't .NET (no runtime config) isn't known
/// to read it: neither is started on a SOCKS5 route.
#[tokio::test]
async fn only_a_runtime_that_reads_the_proxy_variables_starts_on_socks5() {
    let w = World::new(Some(RouteKind::Socks5));
    let s = w.supervised().await;
    let l = w.launch("prowlarr", 9696);
    let config = l.install.join("prowlarr.runtimeconfig.json");
    std::fs::write(
        &config,
        r#"{"runtimeOptions":{"tfm":"net6.0","includedFrameworks":[{"name":"Microsoft.NETCore.App","version":"6.0.36"}]}}"#,
    )
    .unwrap();
    assert_eq!(s.start(l).await, Err("route_not_expressible"));
    let l = w.launch("prowlarr", 9696);
    std::fs::remove_file(l.install.join("prowlarr.runtimeconfig.json")).unwrap();
    assert_eq!(s.start(l).await, Err("route_not_expressible"));
    // (Direct needs no runtime check: `launch_env` adds nothing there, and
    // a direct start would spawn the program, which these tests don't.)
}

/// A route the companion can't follow at all keeps its own refusal, ahead
/// of whether it could be launched on.
#[tokio::test]
async fn cant_follow_comes_before_cant_launch() {
    let w = World::new(Some(RouteKind::Socks5));
    if let Some(p) = w.routes.0.lock().unwrap().as_mut() {
        p.proxy = None;
    }
    let s = w.supervised().await;
    let l = w.launch("qbittorrent", 8080);
    assert_eq!(s.start(l).await, Err("cant_follow_route"));
}

/// Answers every request on 127.0.0.1 with `200 ok`, counting them.
async fn answering() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });
    (port, seen)
}

/// X-cmp-supervisor-bind: a companion Lodestar runs owns its port from its
/// start. While it isn't running (here, held for its route), an answer on
/// 127.0.0.1 never passes its health check or lets a request that carries
/// something through, and the port stays managed after the stop.
#[tokio::test]
async fn a_companion_not_running_gets_no_credentialed_request() {
    let (port, seen) = answering().await;
    let bindings = Arc::new(Bindings::new());
    let w = World::new(Some(RouteKind::Socks5));
    let s = w.supervised_with(Some(bindings.clone())).await;
    let l = w.launch("prowlarr", port);
    let (id, target) = (l.id.clone(), l.target.clone());
    assert!(!bindings.managed(port));
    s.start(l).await.unwrap();
    assert_eq!(s.status(&id).unwrap().borrow().state, State::Held);
    assert!(bindings.managed(port) && !bindings.ready(port));
    let client = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_bindings(bindings.clone());
    let limits = || ProbeLimits::new(Duration::from_secs(15), 1024).unwrap();
    let path = || RequestPath::parse("/api/v1/system/status").unwrap();
    let carrying = || ProbeRequest::new(&target, path(), limits()).post(b"x".to_vec());
    let got = client.send(carrying()).await;
    assert!(matches!(got, Err(AdapterError::NotReady)), "{got:?}");
    // The health check never counts that answer.
    let healthy = tokio::time::timeout(WAIT, s.healthy(&id, &target)).await;
    assert_eq!(healthy, Ok(false));
    assert!(!bindings.ready(port));
    s.stop(&id).await;
    assert!(bindings.managed(port) && !bindings.ready(port));
    let got = client.send(carrying()).await;
    assert!(matches!(got, Err(AdapterError::NotReady)), "{got:?}");
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 0);
    // A bare probe still reaches 127.0.0.1 alone.
    let got = client
        .send(ProbeRequest::new(&target, path(), limits()))
        .await
        .unwrap();
    assert_eq!(got.status(), 200);
}

/// X-vpn-companions: qBittorrent on the crawl interface's route. Its
/// `qBittorrent.conf` names the interface before anything starts, and it's
/// held (never spawned) while the interface's state is unchecked or down.
#[tokio::test]
async fn an_interface_route_binds_qbittorrent_first_and_holds_it_until_up() {
    for first in [
        RouteState::Unchecked,
        RouteState::Down(DownReason::InterfaceMissing),
        RouteState::Down(DownReason::InterfaceDown),
    ] {
        let w = World::new(Some(RouteKind::Interface));
        w.state.send_replace(first);
        if let Some(p) = w.routes.0.lock().unwrap().as_mut() {
            p.interface = Some(InterfaceName::parse("wg0").unwrap());
        }
        let s = w.supervised().await;
        let l = w.launch("qbittorrent", 8080);
        let id = l.id.clone();
        s.start(l).await.unwrap();
        let conf = w
            .data
            .path()
            .join("companions/qbittorrent/home/qBittorrent/config/qBittorrent.conf");
        let text = std::fs::read_to_string(&conf).expect("no qBittorrent.conf before the start");
        for line in [
            "[BitTorrent]",
            "Session\\Interface=wg0",
            "Session\\InterfaceName=wg0",
            "Session\\InterfaceAddress=",
        ] {
            assert!(text.lines().any(|l| l == line), "{first:?}: {line}: {text}");
        }
        let status = s.status(&id).expect("not supervised");
        {
            let st = status.borrow();
            assert_eq!(st.state, State::Held, "{first:?}");
            // Held, so never spawned: no run of its process, no pid.
            assert_eq!((st.run, st.up, st.pid), (0, false, None), "{first:?}");
        }
        // An interface route puts nothing in the launch environment.
        assert_eq!(s.launched_env(&id), Some(Vec::new()));
        s.stop(&id).await;
    }
}

/// X-vpn-companions: Prowlarr can't bind an interface, so on the crawl
/// interface's route it never starts, and nothing is written for it.
#[tokio::test]
async fn a_companion_that_cant_bind_is_refused_the_interface_route() {
    let w = World::new(Some(RouteKind::Interface));
    if let Some(p) = w.routes.0.lock().unwrap().as_mut() {
        p.interface = Some(InterfaceName::parse("wg0").unwrap());
    }
    let s = w.supervised().await;
    let l = w.launch("prowlarr", 9696);
    let id = l.id.clone();
    assert_eq!(s.start(l).await, Err("cant_follow_route"));
    assert!(s.status(&id).is_none());
    assert!(!w.data.path().join("companions/prowlarr/home").exists());
}

/// An interface route with no interface named can't be launched on: it
/// isn't started at all, never unbound.
#[tokio::test]
async fn an_interface_route_without_its_name_is_refused() {
    let w = World::new(Some(RouteKind::Interface));
    let s = w.supervised().await;
    let l = w.launch("qbittorrent", 8080);
    let id = l.id.clone();
    assert_eq!(s.start(l).await, Err("route_not_expressible"));
    assert!(s.status(&id).is_none());
}

/// A conf the interface can't be written into (here an unclean exit's
/// leftover `qBittorrent_new.conf`, which qBittorrent would load instead)
/// refuses the start: never unbound.
#[tokio::test]
async fn a_conf_that_cant_name_the_interface_refuses_the_start() {
    let w = World::new(Some(RouteKind::Interface));
    if let Some(p) = w.routes.0.lock().unwrap().as_mut() {
        p.interface = Some(InterfaceName::parse("wg0").unwrap());
    }
    let dir = w
        .data
        .path()
        .join("companions/qbittorrent/home/qBittorrent/config");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("qBittorrent_new.conf"), "[Preferences]\n").unwrap();
    let s = w.supervised().await;
    let l = w.launch("qbittorrent", 8080);
    let id = l.id.clone();
    assert_eq!(s.start(l).await, Err("interface_not_written"));
    assert!(s.status(&id).is_none());
}
