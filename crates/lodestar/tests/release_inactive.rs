//! What a default install must leave off (the 0.6.0 feature manifest,
//! `docs/plan/2026-12-22-sec-release-manifest.md` §3), as the real binary
//! reports it with no config file: the crawler switches, remote workers
//! and automatic updates. The sources are `webhooks_e2e.rs`'s
//! `the_binary_registers_only_its_four_sources` and `consent_gate.rs`;
//! adult enrichment and the verification cursor are `release_defaults.rs`.
//!
//! A default changed on purpose changes this list in the same PR.

use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

mod common;

const DEADLINE: Duration = Duration::from_secs(60);

struct Serve(Child);

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The answer's head and body, or `None` until the server gives one.
fn request(port: u16, head: &str, body: &str) -> Option<(String, String)> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(DEADLINE)).ok()?;
    write!(
        s,
        "{head}\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    let (head, body) = out.split_once("\r\n\r\n")?;
    Some((head.to_owned(), body.to_owned()))
}

/// Asks until the answer is a 200, failing with the last one.
fn ok(port: u16, head: &str) -> (String, String) {
    let start = Instant::now();
    loop {
        let r = request(port, head, "");
        if let Some(r) = r.clone().filter(|(h, _)| h.starts_with("HTTP/1.0 200")) {
            return r;
        }
        assert!(start.elapsed() < DEADLINE, "{head}: {r:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_default_install_leaves_the_later_features_off() {
    let dir = tempfile::tempdir().unwrap();
    // The runner's own environment mustn't decide a default.
    let mut command = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("LODESTAR_") {
            command.env_remove(name);
        }
    }
    // Offline: no DHT and no tracker scrapes. Neither changes a switch.
    let mut child = command
        .env("LODESTAR_DATA_DIR", dir.path())
        .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
        .env("LODESTAR_DHT_ENABLED", "false")
        .env("LODESTAR_SCRAPE_ENABLED", "false")
        .env("LODESTAR_LOG", "info")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let _serve = Serve(child);
    let (tx, lines) = channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            let _ = tx.send(line);
        }
    });
    let (mut port, mut token, mut log) = (None, None::<String>, String::new());
    let start = Instant::now();
    while port.is_none() || token.is_none() {
        if let Ok(line) = lines.recv_timeout(Duration::from_millis(200)) {
            port = port.or_else(|| common::serving_port(&line));
            token = token.or_else(|| {
                let rest = line.split("setup token ").nth(1)?;
                rest.split_whitespace().next().map(str::to_owned)
            });
            log.push_str(&line);
            log.push('\n');
        }
        assert!(start.elapsed() < DEADLINE, "not serving:\n{log}");
    }
    let (port, token) = (port.unwrap(), token.unwrap());

    // Every crawler switch, by name: only safe restart is on.
    let (_, metrics) = ok(port, "GET /metrics HTTP/1.0");
    let mut on = Vec::new();
    let mut count = 0;
    for line in metrics.lines() {
        if let Some(rest) = line.strip_prefix("lodestar_dht_switch{switch=\"") {
            let (name, value) = rest.split_once("\"} ").unwrap();
            count += 1;
            if value != "0" {
                on.push(name);
            }
        }
    }
    assert_eq!(count, 13, "{metrics}");
    assert_eq!(on, ["safe_restart"]);

    let (head, body) = request(
        port,
        "POST /api/v1/setup HTTP/1.0",
        &format!(
            r#"{{"token":"{token}","password":"correct horse battery","notice_version":{}}}"#,
            lodestar_api::legal::NOTICE_VERSION
        ),
    )
    .expect("an answer from /setup");
    assert!(head.starts_with("HTTP/1.0 200"), "{head}\n{body}");
    let cookie = head
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|c| c.split(';').next())
        .expect("a session cookie")
        .to_owned();
    let get = |path: &str| -> serde_json::Value {
        let (_, body) = ok(port, &format!("GET {path} HTTP/1.0\r\nCookie: {cookie}"));
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("{path}: {e}: {body}"))
    };

    // Remote workers: not allowed, none joined.
    let workers = get("/api/v1/workers");
    assert_eq!(workers["allowed"], false, "{workers}");
    // Updates: nothing is checked for or installed until the user asks.
    let updates = get("/api/v1/updates");
    assert_eq!(updates["policy"]["mode"], "off", "{updates}");
}
