//! What a default install crawls with, and what it must leave off, as the
//! real binary reports it with no config file and no crawler setting in the
//! environment: the preset and the switches G-cr-qual qualified (CR-COMB,
//! `docs/plan/2026-11-27-revised-path-to-100.md` §6.5 step 4), and no
//! remote workers and no automatic updates (the 0.6.0 feature manifest,
//! `docs/plan/2026-12-22-sec-release-manifest.md` §3). The sources are `webhooks_e2e.rs`'s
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
mod session;

const DEADLINE: Duration = Duration::from_secs(60);

/// Each switch as the passed run had it in effect (`SWITCHES` in
/// `docs/soak/tools/cr_qual/verdict.py`). Another value needs a fresh
/// qualification run.
const QUALIFIED: [(&str, &str); 13] = [
    ("coordinated_admission", "1"),
    ("hint_first", "1"),
    ("lookup_end", "1"),
    ("preset_slots", "1"),
    ("responder_hints", "1"),
    ("route_backoff", "0"),
    ("safe_restart", "1"),
    ("sample_backoff_escalate", "1"),
    ("sampler_cooldown_split", "1"),
    ("soft_timeout", "1"),
    ("streaming_peers", "1"),
    ("target_prefixes", "1"),
    ("utp", "1"),
];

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
fn a_default_install_crawls_as_qualified_and_leaves_the_rest_off() {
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

    // The 12 crawler switches and safe restart, by name.
    let (_, metrics) = ok(port, "GET /metrics HTTP/1.0");
    let mut switches: Vec<_> = metrics
        .lines()
        .filter_map(|l| l.strip_prefix("lodestar_dht_switch{switch=\""))
        .map(|rest| rest.split_once("\"} ").unwrap())
        .collect();
    switches.sort_unstable();
    assert_eq!(switches, QUALIFIED, "{metrics}");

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
    let cookie = session::of(&format!("{head}\n{body}"));
    let get = |path: &str| -> serde_json::Value {
        let (_, body) = ok(port, &format!("GET {path} HTTP/1.0\r\nCookie: {cookie}"));
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("{path}: {e}: {body}"))
    };

    // The preset, from the program itself.
    let crawler = get("/api/v1/settings/crawler");
    let intensity = &crawler["fields"]["intensity"];
    assert_eq!(intensity["value"], "balanced", "{crawler}");
    assert_eq!(intensity["source"], "default", "{crawler}");
    // Remote workers: not allowed, none joined.
    let workers = get("/api/v1/workers");
    assert_eq!(workers["allowed"], false, "{workers}");
    // Updates: nothing is checked for or installed until the user asks.
    let updates = get("/api/v1/updates");
    assert_eq!(updates["policy"]["mode"], "off", "{updates}");
}
