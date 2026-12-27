//! The consent gate through the real binary (X-consent-gate-052,
//! `docs/plan/2026-11-06-v052-feature-manifest.md` §3.4,
//! X-consent-gate-lift): while the Legal Notice says the torrent cache
//! can't be turned on in this version, `PATCH /sources/{id}`
//! refuses, with a clear error, to turn on a source whose class asks for
//! consent (the torrent cache, External), even when the request names the
//! class and version `GET /sources` gives. A source that needs no consent
//! (Sonarr/Radarr webhooks, None) can still be turned on. One an earlier
//! build turned on with an acknowledgement is switched off at the next
//! start, before it runs, and the log says so. Prowlarr or Jackett
//! (Account) is turned on with an address, its API key and the admin
//! password (X-consent-gate-lift-account).
#![cfg(unix)]

use std::io::{BufRead, Read, Write};
#[cfg(target_os = "linux")]
use std::net::TcpListener;
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use lodestar_store::unverified::Network;
use lodestar_store::{Store, StoreConfig};
use serde_json::Value;

mod common;
mod session;

const PASSWORD: &str = "correct horse battery";
/// Long enough for the slowest CI runner to start the binary.
const DEADLINE: Duration = Duration::from_secs(30);

/// Waits for `f` to give a value, failing with `what` past the deadline.
fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct Server {
    port: u16,
    child: Child,
    log: Arc<Mutex<String>>,
    cookie: String,
}

impl Server {
    /// Starts the binary on `dir` with nothing leaving the machine: no
    /// DHT and no tracker scrapes. The first start sets the password up;
    /// a later one logs in with it.
    fn start(dir: &Path, first: bool) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lodestar"))
            .env("LODESTAR_DATA_DIR", dir)
            .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
            .env("LODESTAR_DHT_ENABLED", "false")
            .env("LODESTAR_DHT_PORT", "0")
            .env("LODESTAR_SCRAPE_ENABLED", "false")
            .env("LODESTAR_LOG", "info")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let log = Arc::new(Mutex::new(String::new()));
        {
            let log = log.clone();
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(stderr)
                    .lines()
                    .map_while(Result::ok)
                {
                    let mut l = log.lock().unwrap();
                    l.push_str(&line);
                    l.push('\n');
                }
            });
        }
        let port = wait_for("the serving port", || {
            common::serving_port(&log.lock().unwrap())
        });
        let mut s = Server {
            port,
            child,
            log,
            cookie: String::new(),
        };
        wait_for("health", || s.request("GET /healthz HTTP/1.0", ""));
        let r = if first {
            let token = wait_for("the setup token", || {
                let l = s.log.lock().unwrap();
                let rest = l.split("setup token ").nth(1)?;
                rest.split_whitespace().next().map(str::to_owned)
            });
            s.send(
                "POST",
                "/api/v1/setup",
                &format!(
                    r#"{{"token":"{token}","password":"{PASSWORD}","notice_version":{}}}"#,
                    lodestar_api::legal::NOTICE_VERSION
                ),
            )
        } else {
            s.send(
                "POST",
                "/api/v1/login",
                &format!(r#"{{"password":"{PASSWORD}"}}"#),
            )
        };
        assert!(r.starts_with("HTTP/1.0 200"), "{r}");
        s.cookie = session::of(&r);
        if first {
            // No source runs before this answer.
            let r = s.send("POST", "/api/v1/crawler/start", r#"{"vpn":false}"#);
            assert!(r.starts_with("HTTP/1.0 200"), "{r}");
        }
        s
    }

    fn request(&self, head: &str, body: &str) -> Option<String> {
        let mut c = TcpStream::connect(("127.0.0.1", self.port)).ok()?;
        c.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
        write!(
            c,
            "{head}\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .ok()?;
        let mut out = Vec::new();
        if c.read_to_end(&mut out).is_err() && out.is_empty() {
            return None;
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    fn send(&self, method: &str, path: &str, body: &str) -> String {
        self.request(
            &format!(
                "{method} {path} HTTP/1.0\r\nContent-Type: application/json\r\nCookie: {}",
                self.cookie
            ),
            body,
        )
        .unwrap()
    }

    /// `plugin`'s entry in `GET /sources`.
    fn source(&self, plugin: &str) -> Value {
        let r = self.send("GET", "/api/v1/sources", "");
        assert_eq!(status(&r), 200, "{r}");
        let v: Value = serde_json::from_str(body(&r)).unwrap();
        v.as_array()
            .or_else(|| v["sources"].as_array())
            .unwrap()
            .iter()
            .find(|x| x["plugin"] == plugin)
            .unwrap_or_else(|| panic!("{plugin} is registered: {v}"))
            .clone()
    }

    fn patch(&self, id: u64, body: &str) -> String {
        self.send("PATCH", &format!("/api/v1/sources/{id}"), body)
    }

    fn stop(&mut self) -> String {
        let killed = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        let status = self.child.wait().unwrap();
        let log = self.log.lock().unwrap().clone();
        assert!(status.success(), "{log}");
        log
    }
}

impl Drop for Server {
    /// A failed assertion doesn't leave the server running. After
    /// [`Server::stop`] the process is already reaped and this does nothing.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn body(r: &str) -> &str {
    r.split("\r\n\r\n").nth(1).unwrap_or("")
}

fn status(r: &str) -> u16 {
    r.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Asserts `r` is the gate's refusal: a `400` that names `enabled` and
/// says why in words a user can act on.
fn assert_gated(r: &str) {
    assert_eq!(status(r), 400, "{r}");
    let v: Value = serde_json::from_str(body(r)).unwrap();
    let e = &v["error"];
    assert_eq!(e["code"], "invalid_setting", "{r}");
    assert_eq!(e["field"], "enabled", "{r}");
    let message = e["message"].as_str().unwrap();
    assert!(
        message.contains("asks for your consent")
            && message.contains("can't show you an approved consent text yet"),
        "{r}"
    );
}

#[test]
fn a_source_that_needs_consent_cant_be_turned_on_and_one_that_doesnt_can() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Server::start(dir.path(), true);

    let cache = s.source("torrent_cache");
    assert_eq!(cache["consent"], "external", "{cache}");
    assert_eq!(cache["consent_required"], true, "{cache}");
    assert_eq!(cache["enabled"], false, "off by default: {cache}");
    let cache_id = cache["id"].as_u64().unwrap();
    let version = cache["consent_version"].as_str().unwrap().to_owned();
    assert!(!version.is_empty(), "{cache}");

    // Refused however it's asked: bare, with the acknowledgement
    // `GET /sources` asks for, and with the password as well.
    for patch in [
        r#"{"enabled":true}"#.to_owned(),
        format!(r#"{{"enabled":true,"consent":"external","consent_version":"{version}"}}"#),
        format!(
            r#"{{"enabled":true,"consent":"external","consent_version":"{version}","password":"{PASSWORD}"}}"#
        ),
        format!(
            r#"{{"enabled":true,"priority":"max","consent":"external","consent_version":"{version}"}}"#
        ),
    ] {
        assert_gated(&s.patch(cache_id, &patch));
    }
    // Nothing was saved: still off, still asking, priority unchanged.
    let after = s.source("torrent_cache");
    assert_eq!(after["enabled"], false, "{after}");
    assert_eq!(after["consent_required"], true, "{after}");
    assert_eq!(after["priority"], cache["priority"], "{after}");
    // Turning it off, or a change that doesn't turn it on, still works.
    let r = s.patch(cache_id, r#"{"enabled":false}"#);
    assert_eq!(status(&r), 200, "{r}");

    // The webhooks need no consent: they stay API-enable-able.
    let arr = s.source("arr_webhooks");
    assert_eq!(arr["consent"], "none", "{arr}");
    let arr_id = arr["id"].as_u64().unwrap();
    let r = s.patch(arr_id, r#"{"enabled":true}"#);
    assert_eq!(status(&r), 200, "{r}");
    s.stop();
    drop(s);

    // A build before the gate (a nightly) recorded the acknowledgement
    // and turned the cache on.
    {
        let mut store =
            Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        let id = store
            .sources()
            .unwrap()
            .into_iter()
            .find(|r| r.plugin == "torrent_cache")
            .unwrap()
            .id;
        store
            .enable_source(id, Some(&format!("external|{version}|1")))
            .unwrap();
    }

    // At the next start the cache is switched off before it runs, and the
    // log says so; the webhooks run.
    let mut s = Server::start(dir.path(), false);
    wait_for("the webhooks source running", || {
        let v = s.source("arr_webhooks");
        (v["health"]["running"] == true).then_some(())
    });
    let cache = s.source("torrent_cache");
    assert_eq!(cache["enabled"], false, "{cache}");
    assert_ne!(cache["health"]["running"], true, "{cache}");
    // The stored record covers what's shown, so nothing is left to
    // acknowledge: it's off because no consent text is approved yet, not
    // because its consent lapsed. The log names that reason.
    assert_eq!(cache["needs"], Value::Null, "{cache}");
    {
        let log = s.log.lock().unwrap();
        assert!(
            log.lines().any(|l| l.contains("Source state changed")
                && l.contains("torrent_cache")
                && l.contains("disabled")
                && l.contains("consent_text_unapproved")),
            "{log}"
        );
        assert!(!log.contains("consent_lapsed"), "{log}");
    }
    // The record is kept for when an approved text ships.
    let kept = Store::open_reader(dir.path().join("lodestar.db"), StoreConfig::default())
        .unwrap()
        .source_consent("torrent_cache")
        .unwrap();
    assert_eq!(kept, Some(format!("external|{version}|1")));
    assert_gated(&s.patch(
        cache_id,
        &format!(r#"{{"enabled":true,"consent":"external","consent_version":"{version}"}}"#),
    ));
    let log = s.stop();
    assert!(!log.contains(PASSWORD), "the password is never logged");
}

/// A stand-in indexer manager on 127.0.0.1: answers with Prowlarr's
/// recorded pages and keeps the head of every request it gets.
///
/// For Linux only: Lodestar sends a key to a program on this computer only
/// when it can tell which one is listening, and macOS doesn't say.
#[cfg(target_os = "linux")]
struct Manager {
    origin: String,
    heads: Arc<Mutex<Vec<String>>>,
}

#[cfg(target_os = "linux")]
impl Manager {
    fn start() -> Manager {
        let page = |name: &str| {
            let p = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../sources-plugins/fixtures/prowlarr/prowlarr_rss")
                .join(name);
            std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
        };
        let pages = [
            ("/api/v1/indexer", page("001.body")),
            ("/1/api?", page("002.body")),
            ("/2/api?", page("003.body")),
        ];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let heads = Arc::new(Mutex::new(Vec::new()));
        let seen = heads.clone();
        // Ends with the test process.
        std::thread::spawn(move || {
            for sock in listener.incoming() {
                let Ok(mut sock) = sock else { continue };
                let _ = sock.set_read_timeout(Some(Duration::from_secs(10)));
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && matches!(sock.read(&mut byte), Ok(1)) {
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let path = head.split_whitespace().nth(1).unwrap_or_default();
                let (status, body) = match pages.iter().find(|(p, _)| path.starts_with(p)) {
                    Some((_, body)) => (200, body.as_str()),
                    None => (404, ""),
                };
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                seen.lock().unwrap().push(head);
                let _ = sock.write_all(reply.as_bytes());
            }
        });
        Manager { origin, heads }
    }

    fn heads(&self) -> Vec<String> {
        self.heads.lock().unwrap().clone()
    }
}

#[cfg(target_os = "linux")]
fn error_code(r: &str) -> String {
    let v: Value = serde_json::from_str(body(r)).unwrap();
    v["error"]["code"].as_str().unwrap_or_default().to_owned()
}

/// Prowlarr / Jackett (X-prowlarr-settings, X-consent-gate-lift-account):
/// registered and off. It's turned on only with an address, its API key
/// and the admin password, and runs from the next start. Then it asks
/// only the saved address, with the key, and what a private indexer
/// reported is private. Its key is never echoed or logged, and removing it
/// turns the source off at once.
#[cfg(target_os = "linux")] // see `Manager`
#[test]
fn prowlarr_is_turned_on_with_an_address_a_key_and_the_password() {
    const KEY: &str = "0123456789abcdef0123456789abcdef";
    /// What the recorded private and public indexers list.
    const PRIVATE: &str = "00112233445566778899aabbccddeeff00112233";
    const PUBLIC: &str = "1f2e3d4c5b6a79880123456789abcdeffedcba98";
    let manager = Manager::start();
    let dir = tempfile::tempdir().unwrap();
    let mut s = Server::start(dir.path(), true);

    let p = s.source("prowlarr");
    assert_eq!(p["consent"], "account", "{p}");
    assert_eq!(p["enabled"], false, "off by default: {p}");
    assert_eq!(p["needs"], "credentials", "{p}");
    assert_eq!(p["endpoints"], serde_json::json!([]), "{p}");
    assert!(
        p["editable"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "config"),
        "{p}"
    );
    let id = p["id"].as_u64().unwrap();

    // Hostile addresses are refused, naming the rule and never the value.
    for url in [
        "http://169.254.169.254/latest",
        "http://user:hunter2@prowlarr.lan:9696",
        "http://prowlarr.lan:9696/#hunter2",
        "file:///hunter2",
    ] {
        let r = s.patch(
            id,
            &format!(
                r#"{{"config":{{"url":"{url}","manager":"prowlarr"}},"password":"{PASSWORD}"}}"#
            ),
        );
        assert_eq!(status(&r), 400, "{url}: {r}");
        assert!(body(&r).contains("invalid_config"), "{r}");
        assert!(
            !body(&r).contains("hunter2") && !body(&r).contains("169.254"),
            "{r}"
        );
    }
    // Each change above was confirmed with the password, and confirmations
    // are rate-limited: a fresh start (and sign-in) begins a new allowance.
    s.stop();
    drop(s);
    let mut s = Server::start(dir.path(), false);
    let credentials = format!("/api/v1/sources/{id}/credentials");
    // The key, without the addresses that were shown: nothing is stored.
    let r = s.send(
        "PATCH",
        &credentials,
        &format!(
            r#"{{"credentials":{{"api_key":"{KEY}"}},"enabled":true,"password":"{PASSWORD}"}}"#
        ),
    );
    assert_eq!(status(&r), 400, "{r}");
    assert!(body(&r).contains("Nothing was stored"), "{r}");
    assert_eq!(s.source("prowlarr")["credentials"], serde_json::json!([]));
    // The key, and no address: stored, and still off.
    let r = s.send(
        "PATCH",
        &credentials,
        &format!(
            r#"{{"credentials":{{"api_key":"{KEY}"}},"enabled":true,"endpoints":[],"password":"{PASSWORD}"}}"#
        ),
    );
    assert_eq!(status(&r), 400, "{r}");
    assert!(
        body(&r).contains("has no address yet") && body(&r).contains("credentials_saved"),
        "{r}"
    );
    assert!(!r.contains(KEY), "{r}");
    assert_eq!(s.source("prowlarr")["enabled"], false);

    let r = s.patch(
        id,
        &format!(r#"{{"config":{{"url":"http://prowlarr.lan:9696","manager":"prowlarr","api_key":"{KEY}"}},"password":"{PASSWORD}"}}"#),
    );
    assert_eq!(status(&r), 400, "a key isn't a setting: {r}");
    assert!(!r.contains(KEY), "{r}");

    let r = s.patch(
        id,
        &format!(
            r#"{{"config":{{"url":"{}/","manager":"prowlarr","agents":3}},"password":"{PASSWORD}"}}"#,
            manager.origin
        ),
    );
    assert_eq!(status(&r), 200, "{r}");
    let p = s.source("prowlarr");
    assert_eq!(
        p["restart_required"], true,
        "saved settings apply at the next start: {p}"
    );
    assert_eq!(
        p["endpoints"],
        serde_json::json!([manager.origin]),
        "the dialog names the saved address: {p}"
    );
    assert_eq!(p["credentials"], serde_json::json!(["api_key"]), "{p}");
    assert!(!p.to_string().contains(KEY), "{p}");

    // A start with an address and a key saved doesn't turn it on. (It also
    // begins a new allowance.)
    s.stop();
    drop(s);
    let mut s = Server::start(dir.path(), false);
    let p = s.source("prowlarr");
    assert_eq!(p["enabled"], false, "{p}");
    assert_ne!(p["health"]["running"], true, "{p}");
    assert_eq!(p["restart_required"], false, "running what was saved: {p}");

    // The password is asked for, and has to be right.
    let r = s.patch(id, r#"{"enabled":true}"#);
    assert_eq!(
        (status(&r), error_code(&r).as_str()),
        (428, "confirm_required"),
        "{r}"
    );
    let r = s.patch(id, r#"{"enabled":true,"password":"not the password"}"#);
    assert_eq!(
        (status(&r), error_code(&r).as_str()),
        (401, "bad_password"),
        "{r}"
    );
    // So has the address that was shown, sent with the key or without it.
    for (path, field) in [
        (format!("/api/v1/sources/{id}"), ""),
        (credentials.clone(), r#""credentials":{"api_key":null},"#),
    ] {
        let r = s.send(
            "PATCH",
            &path,
            &format!(
                r#"{{{field}"enabled":true,"endpoints":["http://prowlarr.lan:9696"],"password":"{PASSWORD}"}}"#
            ),
        );
        assert_eq!(
            (status(&r), error_code(&r).as_str()),
            (409, "addresses_changed"),
            "{r}"
        );
    }
    let p = s.source("prowlarr");
    assert_eq!(p["enabled"], false, "{p}");
    assert_eq!(p["credentials"], serde_json::json!(["api_key"]), "{p}");
    let r = s.patch(
        id,
        &format!(
            r#"{{"enabled":true,"endpoints":["{}"],"password":"{PASSWORD}"}}"#,
            manager.origin
        ),
    );
    assert_eq!(status(&r), 200, "{r}");
    let p = s.source("prowlarr");
    assert_eq!(p["enabled"], true, "{p}");
    assert_eq!(p["restart_required"], true, "{p}");
    let log = s.stop();
    assert!(!log.contains(KEY), "the key is never logged");
    assert_eq!(
        manager.heads(),
        Vec::<String>::new(),
        "nothing was sent yet"
    );
    drop(s);

    // From the next start it runs, on what was saved.
    let mut s = Server::start(dir.path(), false);
    wait_for("the source running", || {
        (s.source("prowlarr")["health"]["running"] == true).then_some(())
    });
    let p = s.source("prowlarr");
    assert_eq!(p["restart_required"], false, "running what was saved: {p}");
    assert!(!p.to_string().contains(KEY), "{p}");
    let db = dir.path().join("lodestar.db");
    let found = |hash: &str| {
        let key: Vec<u8> = (0..20)
            .map(|i| u8::from_str_radix(&hash[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        wait_for("what an indexer listed", || {
            Store::open_reader(&db, StoreConfig::default())
                .unwrap()
                .unverified(Network::Bt, &key)
                .unwrap()
        })
    };
    let private = found(PRIVATE);
    assert!(private.private_source && private.claims_private);
    assert!(!found(PUBLIC).private_source);
    // The list and the two torrent indexers' pages, each with the key.
    let heads = manager.heads();
    for head in &heads {
        let path = head.split_whitespace().nth(1).unwrap();
        assert!(
            path == "/api/v1/indexer" || path.starts_with("/1/api?") || path.starts_with("/2/api?"),
            "{path}"
        );
        assert!(!path.contains(KEY), "the key goes in a header: {path}");
        assert!(
            head.lines()
                .any(|l| l.eq_ignore_ascii_case(&format!("x-api-key: {KEY}"))),
            "{path}"
        );
    }

    // Without its key it's off and stopped, at once.
    let r = s.send("PATCH", &credentials, r#"{"credentials":{"api_key":null}}"#);
    assert_eq!(status(&r), 200, "{r}");
    let p = s.source("prowlarr");
    assert_eq!(p["enabled"], false, "{p}");
    assert_eq!(p["health"]["running"], false, "{p}");
    assert_eq!(p["needs"], "credentials", "{p}");
    let log = s.stop();
    assert!(!log.contains(KEY), "the key is never logged");
    let bytes = std::fs::read(&db).unwrap();
    assert!(
        !bytes.windows(KEY.len()).any(|w| w == KEY.as_bytes()),
        "the database holds the key sealed only"
    );
}

/// `/healthz`, and what Docker's check runs, say only what Lodestar itself
/// needs (X-healthz-sources): an indexer manager with a wrong path, an
/// address changed while it was on and a source turned off leave them green.
/// The update's check asks the same `/healthz`.
#[cfg(target_os = "linux")] // see `Manager`
#[test]
fn a_sources_trouble_leaves_the_health_check_green() {
    let manager = Manager::start();
    let dir = tempfile::tempdir().unwrap();
    let mut s = Server::start(dir.path(), true);
    let id = |s: &Server, plugin: &str| s.source(plugin)["id"].as_u64().unwrap();
    let green = |s: &Server, when: &str| {
        let r = s.request("GET /healthz HTTP/1.0", "").unwrap();
        assert_eq!((status(&r), body(&r)), (200, "ok\n"), "{when}: {r}");
        let check = Command::new(env!("CARGO_BIN_EXE_lodestar"))
            .arg("healthcheck")
            .env("LODESTAR_DATA_DIR", dir.path())
            .env("LODESTAR_HTTP_BIND", format!("127.0.0.1:{}", s.port))
            .output()
            .unwrap();
        assert!(check.status.success(), "{when}: {check:?}");
    };
    let prowlarr = id(&s, "prowlarr");
    let config = |path: &str| {
        format!(
            r#"{{"config":{{"url":"{}{path}","manager":"prowlarr"}},"password":"{PASSWORD}"}}"#,
            manager.origin
        )
    };
    let r = s.patch(prowlarr, &config("/wrong"));
    assert_eq!(status(&r), 200, "{r}");
    let shown = s.source("prowlarr")["endpoints"].to_string();
    let r = s.send(
        "PATCH",
        &format!("/api/v1/sources/{prowlarr}/credentials"),
        &format!(
            r#"{{"credentials":{{"api_key":"0123456789abcdef0123456789abcdef"}},"enabled":true,"endpoints":{shown},"password":"{PASSWORD}"}}"#
        ),
    );
    assert_eq!(status(&r), 200, "{r}");
    let r = s.patch(id(&s, "arr_webhooks"), r#"{"enabled":true}"#);
    assert_eq!(status(&r), 200, "{r}");
    s.stop();
    drop(s);

    let mut s = Server::start(dir.path(), false);
    let p = wait_for("the source stopping on the wrong path", || {
        let p = s.source("prowlarr");
        p["health"]["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("needs setup"))
            .then_some(p)
    });
    assert_eq!(p["enabled"], true, "still on: {p}");
    assert_eq!(p["health"]["running"], false, "{p}");
    green(&s, "a wrong path");
    let r = s.patch(prowlarr, &config(""));
    assert_eq!(status(&r), 200, "{r}");
    green(&s, "another address");
    wait_for("the webhooks running", || {
        (s.source("arr_webhooks")["health"]["running"] == true).then_some(())
    });
    let r = s.patch(id(&s, "arr_webhooks"), r#"{"enabled":false}"#);
    assert_eq!(status(&r), 200, "{r}");
    assert_eq!(s.source("arr_webhooks")["health"]["running"], false);
    green(&s, "turned off while running");
    s.stop();
}

/// X-source-says-listener: an approval for the port of the saved Prowlarr
/// address is kept across a start and an unrelated Integrations save, and
/// taken back once the address is saved with another port. One for a port
/// nothing names isn't read back.
#[test]
fn an_approval_for_the_indexer_managers_port_lasts_as_long_as_its_address() {
    use lodestar_companions::guided::StoredListener;
    use lodestar_companions::loopback::{Account, Listener};
    let dir = tempfile::tempdir().unwrap();
    let mut s = Server::start(dir.path(), true);
    let id = s.source("prowlarr")["id"].as_u64().unwrap();
    let save = |s: &Server, port: u16| {
        let r = s.patch(
            id,
            &format!(
                r#"{{"config":{{"url":"http://127.0.0.1:{port}","manager":"prowlarr"}},"password":"{PASSWORD}"}}"#
            ),
        );
        assert_eq!(status(&r), 200, "{r}");
    };
    save(&s, 9696);
    s.stop();
    drop(s);
    {
        let mut store =
            Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        for port in [9696, 9117] {
            let row = StoredListener::of(port, &Listener::Account(Account::Uid(4242))).to_row();
            store
                .set_settings_text(&[(&format!("integrations.listener.{port}"), &row)])
                .unwrap();
        }
    }
    let approved = |s: &Server| -> Vec<u64> {
        let r = s.send("GET", "/api/v1/settings/listeners", "");
        let v: Value = serde_json::from_str(body(&r)).unwrap();
        let list = v["approvals"].as_array().unwrap();
        list.iter().map(|l| l["port"].as_u64().unwrap()).collect()
    };
    let mut s = Server::start(dir.path(), false);
    assert_eq!(approved(&s), [9696]);
    // The source isn't refused, so it names nobody.
    let r = s.send("POST", &format!("/api/v1/sources/{id}/listener"), "{}");
    assert_eq!((status(&r), body(&r)), (200, "{}"), "{r}");
    let clients = r#"{"clients":[{"id":"home","name":"Home","kind":"transmission","url":"http://127.0.0.1:9091/"}],"default_client":"home"}"#;
    let r = s.send("PATCH", "/api/v1/settings/integrations", clients);
    assert_eq!(status(&r), 200, "{r}");
    save(&s, 9696);
    assert_eq!(approved(&s), [9696]);
    save(&s, 9697);
    assert_eq!(approved(&s), [] as [u64; 0]);
    s.stop();
}
