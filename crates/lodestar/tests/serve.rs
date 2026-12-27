//! The real binary: serve, answer health and status, stop on SIGTERM with
//! its state saved.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

mod common;
mod session;

/// Ends `serve` and everything it started: the test starts it as the
/// leader of a process group of its own (`process_group(0)`), which its
/// `--child` joins. A SIGKILL to the supervisor alone would leave the
/// child serving, with nothing to stop it if the lifeline failed.
fn kill_group(serve: &mut Child) {
    if let Some(group) = rustix::process::Pid::from_raw(serve.id() as i32) {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = serve.wait();
}

/// The live children of `pid`: from `/proc` on Linux, from `pgrep -P`
/// elsewhere (macOS has no `/proc`).
fn children(pid: u32) -> Vec<u32> {
    #[cfg(target_os = "linux")]
    let list =
        std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default();
    #[cfg(not(target_os = "linux"))]
    let list = Command::new("pgrep")
        .args(["-P", &pid.to_string()])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    list.split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect()
}

fn request(port: u16, head: &str, body: &str) -> Option<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(
        s,
        "{head}\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

fn get(port: u16, path: &str) -> Option<String> {
    request(port, &format!("GET {path} HTTP/1.0"), "")
}

fn get_with(port: u16, path: &str, cookie: &str) -> String {
    request(
        port,
        &format!("GET {path} HTTP/1.0\r\nCookie: {cookie}"),
        "",
    )
    .unwrap()
}

#[test]
fn serves_status_and_stops_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    // Scrape a local tracker nothing listens on, never the public list.
    std::fs::write(
        dir.path().join("config.toml"),
        "[scrape]\ntrackers = [\"udp://127.0.0.1:9\"]\n",
    )
    .unwrap();
    // The server binds any port and says which in `app.serving` (an
    // Info line); the health check is then pointed at that port.
    let env = |c: &mut Command, bind: &str| {
        c.env("LODESTAR_DATA_DIR", dir.path())
            .env("LODESTAR_HTTP_BIND", bind)
            .env("LODESTAR_DHT_PORT", "0")
            .env("LODESTAR_LOG", "info");
    };
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    env(&mut cmd, common::ANY_PORT);
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The first run prints its setup token to the log (§12).
    let stderr = child.stderr.take().unwrap();
    let (token_tx, token_rx) = std::sync::mpsc::channel();
    let (port_tx, port_rx) = std::sync::mpsc::channel();
    let log = std::thread::spawn(move || {
        use std::io::BufRead;
        let mut all = String::new();
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if let Some(rest) = line.split("setup token ").nth(1) {
                let _ = token_tx.send(rest.split_whitespace().next().unwrap_or("").to_string());
            }
            if let Some(port) = common::serving_port(&line) {
                let _ = port_tx.send(port);
            }
            all.push_str(&line);
            all.push('\n');
        }
        all
    });

    let port = port_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the port it serves on");
    let bind = format!("127.0.0.1:{port}");
    let start = Instant::now();
    let health = loop {
        if let Some(r) = get(port, "/healthz") {
            break r;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "server didn't come up"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(health.starts_with("HTTP/1.0 200"), "{health}");

    let mut check = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    env(&mut check, &bind);
    assert!(check.arg("healthcheck").status().unwrap().success());

    // Status and the API need a session; metrics and health don't.
    assert!(
        get(port, "/api/status")
            .unwrap()
            .starts_with("HTTP/1.0 401")
    );
    let token = token_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("setup token logged");
    let setup = request(
        port,
        "POST /api/v1/setup HTTP/1.0\r\nContent-Type: application/json",
        &format!(
            r#"{{"token":"{token}","password":"correct horse battery","notice_version":{v}}}"#,
            v = lodestar_api::legal::NOTICE_VERSION
        ),
    )
    .unwrap();
    assert!(setup.starts_with("HTTP/1.0 200"), "{setup}");
    let cookie = session::of(&setup);
    // The DHT binds only once the first crawl's question is answered.
    let started = request(
        port,
        &format!(
            "POST /api/v1/crawler/start HTTP/1.0\r\nContent-Type: application/json\r\nCookie: {cookie}"
        ),
        r#"{"vpn":false}"#,
    )
    .unwrap();
    assert!(started.starts_with("HTTP/1.0 200"), "{started}");
    // It runs, so its stop saves what it knows (`dht-state.bin`, below).
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let crawler = get_with(port, "/api/v1/crawler", &cookie);
        if !crawler.contains("\"dht\":null") {
            break;
        }
        assert!(Instant::now() < deadline, "the DHT didn't start: {crawler}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The count lands on the fill thread after the start
    // (X-healthz-count-async): null until then, 0 for this empty store.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        let status = get_with(port, "/api/status", &cookie);
        if status.contains("\"torrents\":0") {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "after 10 s /api/status still had no torrent count: {status}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let search = get_with(port, "/api/v1/search?q=anything", &cookie);
    assert!(
        search.starts_with("HTTP/1.0 200") && search.contains("\"total\":0"),
        "{search}"
    );
    assert!(status.contains("\"plugin\":\"dht\""), "{status}");
    assert!(status.contains("\"torrents\":0"), "{status}");
    let metrics = get(port, "/metrics").unwrap();
    assert!(
        metrics.contains("lodestar_source_up{source=\"dht\"} 1"),
        "{metrics}"
    );
    assert!(metrics.contains("# TYPE lodestar_fetch_lost_total counter"));
    for reason in ["cap_source", "cap_total", "aged"] {
        assert!(
            metrics.contains(&format!(
                "lodestar_unverified_evicted_total{{reason=\"{reason}\"}} 0"
            )),
            "{metrics}"
        );
    }
    assert!(
        metrics.contains("lodestar_leases_outstanding 0"),
        "{metrics}"
    );
    assert!(metrics.contains("lodestar_search_docs 0"), "{metrics}");
    assert!(
        metrics.contains("# TYPE lodestar_scrape_rounds_total counter"),
        "{metrics}"
    );
    assert!(
        metrics.contains("lodestar_tracker_health{tracker=\"1\"}"),
        "{metrics}"
    );
    assert!(
        !metrics.contains("127.0.0.1:9"),
        "no tracker URLs in metrics"
    );
    assert!(status.contains("\"search\":{"), "{status}");
    assert!(status.contains("\"swarm\":{"), "{status}");
    assert!(status.contains("udp://127.0.0.1:9"), "{status}");
    // `/` is the UI (or its stub) under the strict policy; the status page
    // moved to `/status` with its own.
    let page = get(port, "/").unwrap();
    assert!(page.starts_with("HTTP/1.0 200"), "{page}");
    assert!(
        page.contains("content-security-policy: default-src 'self'; script-src 'self'"),
        "{page}"
    );
    assert!(page.contains("<html"), "{page}");
    let spa = get(port, "/search?q=x").unwrap();
    assert!(
        spa.starts_with("HTTP/1.0 200") && spa.contains("<html"),
        "{spa}"
    );
    let status_page = get(port, "/status").unwrap();
    assert!(status_page.starts_with("HTTP/1.0 200"), "{status_page}");
    assert!(
        status_page.contains("script-src 'unsafe-inline'"),
        "{status_page}"
    );
    assert!(status_page.contains("get(\"/api/status\")"));
    // The UI never shadows the API: unknown paths keep the envelope.
    for path in ["/api/v1/nope", "/api/nope"] {
        let r = get(port, path).unwrap();
        assert!(
            r.starts_with("HTTP/1.0 404") && r.contains("\"code\":\"no_route\""),
            "{path}: {r}"
        );
    }

    // The live stream goes out through the whole router as written: never
    // compressed (a compression layer would hold frames back), and the
    // first crawler snapshot within one 5 s period. It stays open across
    // the shutdown below, which must still finish.
    let mut events = TcpStream::connect(("127.0.0.1", port)).unwrap();
    events
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    write!(
        events,
        "GET /api/v1/events?topics=crawler HTTP/1.1\r\nHost: localhost\r\n\
         Cookie: {cookie}\r\nAccept-Encoding: gzip, br\r\n\r\n"
    )
    .unwrap();
    let mut stream = String::new();
    let start = Instant::now();
    let mut buf = [0u8; 4096];
    while !stream.contains("event: crawler\n") {
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "no crawler event: {stream}"
        );
        match events.read(&mut buf) {
            Ok(0) => panic!("the stream closed: {stream}"),
            Ok(n) => stream.push_str(&String::from_utf8_lossy(&buf[..n])),
            Err(_) => {}
        }
    }
    assert!(stream.contains("retry: 5000\n\n"), "{stream}");
    let head = stream.to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("content-type: text/event-stream"), "{head}");
    assert!(!head.contains("content-encoding"), "{head}");

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let exit = child.wait().unwrap();
    let stderr = log.join().unwrap();
    assert!(exit.success(), "exit {exit:?}: {stderr}");
    // The shutdown ended the open stream.
    events
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    while let Ok(n) = events.read(&mut buf) {
        if n == 0 {
            break;
        }
    }
    assert!(dir.path().join("dht-state.bin").exists());
    assert!(dir.path().join("lodestar.db").exists());
    assert!(dir.path().join("index").is_dir(), "search index created");
    assert!(
        dir.path().join("hot").join("seeders.col").exists(),
        "hot columns saved at shutdown"
    );

    // Nothing listening any more: the health check fails.
    let mut check = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    env(&mut check, &bind);
    assert!(
        !check
            .arg("healthcheck")
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
}

/// A GET whose `Host` header is `host`.
fn get_as(port: u16, path: &str, host: &str) -> Option<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(s, "GET {path} HTTP/1.0\r\nHost: {host}\r\n\r\n").ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

/// The served app, as `serve` builds it, answers by the names it accepts
/// and a listed one, and refuses others with 421.
#[test]
fn served_router_checks_the_host() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "[scrape]\ntrackers = [\"udp://127.0.0.1:9\"]\n",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .env("LODESTAR_DATA_DIR", dir.path())
        .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
        .env("LODESTAR_HTTP_ALLOWED_HOSTS", "lodestar.example.com")
        .env("LODESTAR_DHT_PORT", "0")
        .env("LODESTAR_LOG", "info")
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (port_tx, port_rx) = std::sync::mpsc::channel();
    let log = std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if let Some(port) = common::serving_port(&line) {
                let _ = port_tx.send(port);
            }
        }
    });
    let port = port_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the port it serves on");
    let start = Instant::now();
    let local = loop {
        if let Some(r) = get_as(port, "/healthz", &format!("localhost:{port}")) {
            break r;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "server didn't come up"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(local.starts_with("HTTP/1.0 200"), "{local}");
    for host in [format!("127.0.0.1:{port}"), "lodestar.example.com".into()] {
        let r = get_as(port, "/healthz", &host).unwrap();
        assert!(r.starts_with("HTTP/1.0 200"), "{host}: {r}");
    }
    for path in ["/healthz", "/api/v1/auth", "/"] {
        let r = get_as(port, path, &format!("elsewhere.example:{port}")).unwrap();
        assert!(r.starts_with("HTTP/1.0 421"), "{path}: {r}");
    }
    // Stopped with SIGTERM, which the Unix supervisor forwards to its
    // `serve --child`. A SIGKILL would end only the supervisor: Linux
    // stops the child through its parent-death signal, but macOS has none,
    // so the child kept serving and kept the stderr pipe open, and the
    // log reader below never finished (X-macos-tests-b-hang).
    let stopped = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(stopped.success());
    let deadline = Instant::now() + Duration::from_secs(30);
    let exit = loop {
        if let Some(exit) = child.try_wait().unwrap() {
            break exit;
        }
        if Instant::now() >= deadline {
            // The whole group: a SIGKILL to the supervisor alone could
            // leave its child running, holding the pipe and the port.
            kill_group(&mut child);
            panic!("serve was still running 30 s after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(exit.success(), "exit {exit:?}");
    // The supervisor exits only once its child has, so nothing holds the
    // pipe any more and the reader sees its end.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !log.is_finished() {
        if Instant::now() >= deadline {
            kill_group(&mut child);
            panic!("the server's stderr was still open 10 s after it exited");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    log.join().unwrap();
}

/// A supervisor killed outright (SIGKILL: no signal to forward, no chance
/// to stop its child) takes its `--child` with it on every Unix. Linux
/// stops the child through its parent-death signal; elsewhere the
/// supervisor's lifeline ends and the child stops itself. Either way it
/// stops as a forwarded SIGTERM stops it: its state saved, its port and
/// the stderr pipe it shared closed. Before, macOS left the child serving
/// as an orphan (X-macos-tests-b-hang, X-serve-orphan-child).
#[test]
fn a_killed_supervisor_takes_its_child_with_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "[scrape]\ntrackers = [\"udp://127.0.0.1:9\"]\n",
    )
    .unwrap();
    let mut serve = Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .env("LODESTAR_DATA_DIR", dir.path())
        .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
        .env("LODESTAR_DHT_PORT", "0")
        .env("LODESTAR_LOG", "info")
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = serve.stderr.take().unwrap();
    let (port_tx, port_rx) = std::sync::mpsc::channel();
    // Ends when every holder of the pipe has: the supervisor and its child.
    let log = std::thread::spawn(move || {
        use std::io::BufRead;
        let mut all = String::new();
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if let Some(port) = common::serving_port(&line) {
                let _ = port_tx.send(port);
            }
            all.push_str(&line);
            all.push('\n');
        }
        all
    });
    let Ok(port) = port_rx.recv_timeout(Duration::from_secs(30)) else {
        kill_group(&mut serve);
        panic!("no port 30 s after the start: {}", log.join().unwrap());
    };
    let start = Instant::now();
    while get(port, "/healthz").is_none_or(|r| !r.starts_with("HTTP/1.0 200")) {
        if start.elapsed() > Duration::from_secs(20) {
            kill_group(&mut serve);
            panic!("server didn't come up: {}", log.join().unwrap());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // The child serving is the supervisor's one child.
    let start = Instant::now();
    let child = loop {
        if let [one] = children(serve.id())[..] {
            break one;
        }
        if start.elapsed() > Duration::from_secs(10) {
            kill_group(&mut serve);
            panic!("no single `serve --child` under the supervisor");
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    // SIGKILL to the supervisor alone.
    serve.kill().unwrap();
    let killed = serve.wait().unwrap();
    assert!(!killed.success(), "the supervisor was killed: {killed:?}");

    // The child stops on its own: nothing else holds the stderr pipe.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !log.is_finished() {
        if Instant::now() >= deadline {
            kill_group(&mut serve);
            panic!(
                "serve --child (pid {child}) was still running 30 s after its supervisor was killed: {}",
                log.join().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let stderr = log.join().unwrap();
    // It stopped the way a forwarded SIGTERM stops it: nothing serves on
    // its port any more, its shutdown saved the hot columns (written only
    // then) and it said it stopped cleanly.
    assert!(get(port, "/healthz").is_none(), "still serving: {stderr}");
    assert!(
        dir.path().join("hot").join("seeders.col").exists(),
        "the child didn't save its state: {stderr}"
    );
    assert!(
        stderr.contains("app.stopped_cleanly"),
        "the child didn't stop cleanly: {stderr}"
    );
}
