//! X-files-si-floors in the real binary, from a data folder the released
//! v0.5.1 binary wrote (`fixtures/v051`, as `upgrade_v051.rs` uses it).
//!
//! - The first start rebuilds v0.5.1's index from the store. The rebuilt
//!   index records `file_bucket` and `file_ext_bucket` at this build's
//!   generation, complete, and `file:(… size:…)` bounds typed in decimal
//!   units (`/search?q=` reads `MB` in 1,000s) find the fixture's files.
//! - An index built before the SI floors (both fields at generation 2,
//!   as every index built since X-search-files-6 records them) is
//!   backfilled by the next start, without a rebuild, and answers the
//!   same once started and once complete; the start after that keeps
//!   both fields complete. (Its documents already hold this build's
//!   codes; `lodestar-search`'s tests cover an index of real old ones.)
//!
//! Every wait is for a condition, with a deadline.

use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

mod common;

/// How long a start, the index rebuild or the backfill may take on the
/// slowest runner.
const DEADLINE: Duration = Duration::from_secs(90);

/// The sha256 of the fixture's `SHA256SUMS`, which pins every file in it
/// (as `upgrade_v051.rs` and the fixture's README give it).
const SHA256SUMS_SHA256: &str = "1ff19a04261811de273e24e46026f76a2bb1b666c576893273575b3210377cab";

/// The generation `file_bucket` and `file_ext_bucket` had before the SI
/// floors (X-search-files-6).
const BEFORE: u32 = 2;

/// The fixture's torrents (synthetic hashes: one byte repeated), with
/// their files' sizes in bytes (`fixtures/v051/make-fixture.sh`).
const QUOKKA_1080: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1"; // .mkv 2,147,000,000; .srt 483,648
const QUOKKA_720: &str = "a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2"; // .mkv 1,073,000,000; .srt 741,824
const PANGOLIN_FLAC: &str = "a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3"; // .flac 300,000,000 and 224,288,000
const PANGOLIN_MP3: &str = "a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4"; // .mp3 60,000,000 and 44,857,600
const AXOLOTL_PDF: &str = "a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5"; // .pdf 10,485,760
const NARWHAL_ISO: &str = "a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6"; // .iso 3,221,225,472

/// File clauses with bounds typed in decimal units, each on an SI floor,
/// and the torrents with a file inside.
const QUERIES: [(&str, &[&str]); 8] = [
    ("file:(size:>2GB)", &[QUOKKA_1080, NARWHAL_ISO]),
    ("file:(ext:mkv size:<2GB)", &[QUOKKA_720]),
    ("file:(size:1GB..2GB)", &[QUOKKA_720]),
    ("file:(ext:flac size:>200MB)", &[PANGOLIN_FLAC]),
    ("file:(ext:mp3 size:>50MB)", &[PANGOLIN_MP3]),
    ("file:(ext:srt size:<500KB)", &[QUOKKA_1080]),
    ("file:(ext:pdf size:>=10MB)", &[AXOLOTL_PDF]),
    ("file:(ext:iso size:>5GB)", &[]),
];

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v051")
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The fixture's data folder copied into `to`, each file checked against
/// `SHA256SUMS` first, with the store gunzipped to `lodestar.db`.
fn copy_fixture(to: &Path) {
    let sums = std::fs::read_to_string(fixture().join("SHA256SUMS")).unwrap();
    assert_eq!(sha256(sums.as_bytes()), SHA256SUMS_SHA256, "SHA256SUMS");
    for line in sums.lines().filter(|l| !l.trim().is_empty()) {
        let (want, name) = line.split_once("  ").expect("`<sha256>  <path>`");
        let rel = name.strip_prefix("./").unwrap_or(name);
        let mut from = fixture().join("data");
        let mut dest = to.to_path_buf();
        for part in rel.split('/') {
            from.push(part);
            dest.push(part);
        }
        let bytes = std::fs::read(&from).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
        assert_eq!(sha256(&bytes), want, "{rel} isn't the committed fixture");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        if rel == "lodestar.db.gz" {
            let mut db = Vec::new();
            flate2::read::GzDecoder::new(&bytes[..])
                .read_to_end(&mut db)
                .unwrap();
            std::fs::write(to.join("lodestar.db"), db).unwrap();
        } else {
            std::fs::write(&dest, bytes).unwrap();
        }
    }
}

/// `lodestar serve` on `data`, offline: no DHT, no scrape, loopback on a
/// port of its own choosing.
struct Server {
    child: Child,
    lines: Receiver<String>,
    log: String,
}

impl Server {
    fn start(data: &Path) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lodestar"))
            .arg("serve")
            .env("LODESTAR_DATA_DIR", data)
            .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
            .env("LODESTAR_DHT_ENABLED", "false")
            .env("LODESTAR_SCRAPE_ENABLED", "false")
            .env("LODESTAR_LOG", "info")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, lines) = channel();
        for pipe in [
            Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>,
            Box::new(child.stderr.take().unwrap()),
        ] {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(pipe).lines().map_while(Result::ok) {
                    let _ = tx.send(line);
                }
            });
        }
        Server {
            child,
            lines,
            log: String::new(),
        }
    }

    /// The log so far.
    fn drain(&mut self) -> &str {
        while let Ok(line) = self.lines.try_recv() {
            self.log.push_str(&line);
            self.log.push('\n');
        }
        &self.log
    }

    /// Waits for `found`, which may read the log, failing with the log at
    /// the deadline or when the server exits first.
    fn wait_for<T>(&mut self, what: &str, found: impl Fn(&str) -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Ok(line) = self.lines.recv_timeout(Duration::from_millis(200)) {
                self.log.push_str(&line);
                self.log.push('\n');
            }
            if let Some(t) = found(&self.log) {
                return t;
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                let log = self.drain().to_string();
                panic!("the server exited ({status}) before {what}:\n{log}");
            }
            assert!(
                start.elapsed() < DEADLINE,
                "no {what} after {DEADLINE:?}:\n{}",
                self.drain()
            );
        }
    }

    /// Stops the server as its service manager would, and checks it
    /// stopped cleanly. On Windows, where a console run has no stop
    /// signal a test can send, it's ended and waited for instead.
    fn stop(mut self) {
        #[cfg(unix)]
        {
            let pid = self.child.id().to_string();
            let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
            assert!(sent.success(), "kill -TERM {pid}");
            let start = Instant::now();
            let status = loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    break status;
                }
                assert!(
                    start.elapsed() < DEADLINE,
                    "the server didn't stop in {DEADLINE:?}:\n{}",
                    self.drain()
                );
                std::thread::sleep(Duration::from_millis(100));
            };
            // The pipes close at exit: read them to the end.
            while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(10)) {
                self.log.push_str(&line);
                self.log.push('\n');
            }
            assert!(status.success(), "{status}:\n{}", self.log);
            assert!(self.log.contains("app.stopped_cleanly"), "{}", self.log);
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn request(port: u16, head: &str, body: &str) -> Option<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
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

/// `%`-encodes a query string value.
fn encode(q: &str) -> String {
    q.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The hashes `/search?q=` finds for `q`, sorted, or `None` until the
/// search answers.
fn search(port: u16, cookie: &str, q: &str) -> Option<Vec<String>> {
    let r = request(
        port,
        &format!(
            "GET /api/v1/search?q={}&limit=50 HTTP/1.0\r\nCookie: {cookie}",
            encode(q)
        ),
        "",
    )?;
    if !r.starts_with("HTTP/1.0 200") {
        return None;
    }
    let body = r.split_once("\r\n\r\n")?.1;
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    let mut hashes: Vec<String> = json["hits"]
        .as_array()?
        .iter()
        .filter_map(|h| h["hash"].as_str().map(str::to_string))
        .collect();
    hashes.sort();
    Some(hashes)
}

/// The password the fixture's v0.5.1 setup set.
const PASSWORD: &str = "v051 fixture password";

/// Logs in, accepting this build's Legal Notice if it's asked for: the
/// session cookie.
fn login(port: u16) -> String {
    let r = request(
        port,
        "POST /api/v1/login HTTP/1.0\r\nContent-Type: application/json",
        &format!(r#"{{"password":"{PASSWORD}"}}"#),
    )
    .unwrap();
    assert!(r.starts_with("HTTP/1.0 200"), "{r}");
    let cookie = r
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|c| c.split(';').next())
        .expect("session cookie")
        .to_string();
    let accepted = request(
        port,
        &format!(
            "POST /api/v1/legal/accept HTTP/1.0\r\nContent-Type: application/json\r\nCookie: {cookie}"
        ),
        &format!(r#"{{"version":{}}}"#, lodestar_api::legal::NOTICE_VERSION),
    )
    .unwrap();
    assert!(accepted.starts_with("HTTP/1.0 200"), "{accepted}");
    cookie
}

fn sorted(hashes: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = hashes.iter().map(|h| h.to_string()).collect();
    v.sort();
    v
}

/// Checks every typed bound finds exactly its torrents.
fn check_queries(server: &mut Server, port: u16, cookie: &str, when: &str) {
    for (q, want) in QUERIES {
        assert_eq!(
            search(port, cookie, q),
            Some(sorted(want)),
            "{when}: {q}:\n{}",
            server.drain()
        );
    }
}

/// The torrent index's `meta.json`, where its commit payload records each
/// tracked field's generation (`…;pop:name=gen[@cursor/high],…`).
fn meta(data: &Path) -> PathBuf {
    data.join("index")
        .join(lodestar_search::IndexVersion::CURRENT.dir_name())
        .join("meta.json")
}

/// What the committed payload records for `field`: `gen` when complete,
/// `gen@cursor/high` while its walk is under way.
fn recorded(data: &Path, field: &str) -> Option<String> {
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(meta(data)).ok()?).ok()?;
    let payload = json["payload"].as_str()?;
    let (_, pop) = payload.split_once(";pop:")?;
    pop.split(',')
        .find_map(|e| e.strip_prefix(&format!("{field}=")))
        .map(str::to_string)
}

#[test]
fn typed_decimal_bounds_find_the_files_after_a_v051_upgrade_and_a_backfill() {
    let now = lodestar_search::Generations::current();
    let generation = now.get("file_bucket").unwrap();
    assert_eq!(now.get("file_ext_bucket"), Some(generation));
    assert!(generation > BEFORE, "{generation}");
    let fields = ["file_bucket", "file_ext_bucket"];

    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    copy_fixture(data);

    // The first start: the store's migration, then the rebuild of
    // v0.5.1's index, which writes this build's codes.
    let mut server = Server::start(data);
    let port = server.wait_for("app.serving", common::serving_port);
    let cookie = login(port);
    server.wait_for("the swap to the rebuilt index", |log| {
        log.contains("search.swapped").then_some(())
    });
    check_queries(&mut server, port, &cookie, "rebuilt");
    for f in fields {
        assert_eq!(recorded(data, f), Some(generation.to_string()), "{f}");
    }
    // The server deletes v0.5.1's index after the swap, retrying while
    // its files are still in use: wait for that before stopping, as
    // `upgrade_v051.rs` does, so the stop doesn't leave it behind.
    let old_index = data.join("index").join("v5-t1");
    let deleted = server.wait_for("v0.5.1's index to be deleted", |log| {
        if !old_index.exists() {
            Some(true)
        } else {
            log.contains("search.cleanup_left").then_some(false)
        }
    });
    assert!(deleted, "the cleanup gave up:\n{}", server.drain());
    server.stop();

    // As an index built before the SI floors records them.
    let text = std::fs::read_to_string(meta(data)).unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let payload = json["payload"].as_str().unwrap().to_string();
    let mut older = payload.clone();
    for f in fields {
        older = older.replace(&format!("{f}={generation}"), &format!("{f}={BEFORE}"));
    }
    assert_ne!(older, payload);
    json["payload"] = serde_json::Value::String(older);
    std::fs::write(meta(data), serde_json::to_string(&json).unwrap()).unwrap();
    for f in fields {
        assert_eq!(recorded(data, f), Some(BEFORE.to_string()), "{f}");
    }

    // The next start backfills both fields, without a rebuild, and
    // answers the same while it does and once it's done.
    let mut server = Server::start(data);
    let port = server.wait_for("app.serving", common::serving_port);
    let cookie = login(port);
    check_queries(&mut server, port, &cookie, "started");
    server.wait_for("the backfill to complete", |_| {
        fields
            .iter()
            .all(|f| recorded(data, f) == Some(generation.to_string()))
            .then_some(())
    });
    check_queries(&mut server, port, &cookie, "backfilled");
    assert!(
        !server.drain().contains("search.rebuild_started"),
        "{}",
        server.drain()
    );
    server.stop();

    // Complete for good: the start after that keeps both complete.
    let mut server = Server::start(data);
    let port = server.wait_for("app.serving", common::serving_port);
    let cookie = login(port);
    check_queries(&mut server, port, &cookie, "restarted");
    for f in fields {
        assert_eq!(recorded(data, f), Some(generation.to_string()), "{f}");
    }
    server.stop();
}
