//! What the tests of an upgrade share: a data folder a released version
//! wrote, this build's server on a copy of it, and what its searches must
//! find. Every wait is for a condition, with a deadline.

use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::{common, ports, session};

/// How long a start, the index rebuild or a refusal may take on the
/// slowest runner.
pub const DEADLINE: Duration = Duration::from_secs(90);

/// The fixture's torrents (synthetic hashes: one byte repeated).
pub const QUOKKA_1080: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
pub const QUOKKA_720: &str = "a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2";
pub const PANGOLIN_FLAC: &str = "a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3";
pub const NARWHAL_ISO: &str = "a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6";
pub const ALL: [&str; 6] = [
    QUOKKA_1080,
    QUOKKA_720,
    PANGOLIN_FLAC,
    "a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4",
    "a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5",
    NARWHAL_ISO,
];

/// A committed data folder that a released binary wrote.
pub struct Fixture {
    /// Its folder under `tests/fixtures`.
    pub dir: &'static str,
    /// The sha256 of its `SHA256SUMS`, which lists every file in it: this
    /// pins the whole fixture (its README gives the same).
    pub sums_sha256: &'static str,
    /// The store schema the released binary wrote.
    pub schema: i64,
    /// The password its setup set.
    pub password: &'static str,
}

impl Fixture {
    fn path(&self) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(self.dir)
    }

    /// The fixture's data folder copied into `to`, each file checked against
    /// `SHA256SUMS` first (a checkout that changed a byte fails here, not as
    /// a confusing upgrade failure), with the store gunzipped to
    /// `lodestar.db`.
    pub fn copy(&self, to: &Path) {
        let sums = std::fs::read_to_string(self.path().join("SHA256SUMS")).unwrap();
        assert_eq!(
            sha256(sums.as_bytes()),
            self.sums_sha256,
            "SHA256SUMS isn't the committed fixture's"
        );
        let mut copied = 0;
        for line in sums.lines().filter(|l| !l.trim().is_empty()) {
            let (want, name) = line.split_once("  ").expect("`<sha256>  <path>`");
            let rel = name.strip_prefix("./").unwrap_or(name);
            let mut from = self.path().join("data");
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
            copied += 1;
        }
        // Every file in `data/` is listed, so none is left out of the copy.
        assert_eq!(copied, count_files(&self.path().join("data")), "SHA256SUMS");
        assert_eq!(schema_of(&to.join("lodestar.db")), self.schema);
    }

    /// Logs in with the password the released version's setup set: the session cookie.
    pub fn login(&self, port: u16) -> String {
        let r = request(
            port,
            "POST /api/v1/login HTTP/1.0\r\nContent-Type: application/json",
            &format!(r#"{{"password":"{}"}}"#, self.password),
        )
        .unwrap();
        assert!(r.starts_with("HTTP/1.0 200"), "{r}");
        session::of(&r)
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn count_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .map(|p| if p.is_dir() { count_files(&p) } else { 1 })
        .sum()
}

/// The store's schema version, read-only.
pub fn schema_of(db: &Path) -> i64 {
    use lodestar_store::rusqlite::{Connection, OpenFlags};
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row("SELECT max(version) FROM schema_migrations", [], |r| {
        r.get(0)
    })
    .unwrap()
}

/// A number from the store's `settings`, read-only.
pub fn setting(db: &Path, key: &str) -> Option<i64> {
    use lodestar_store::rusqlite::{Connection, OpenFlags, OptionalExtension};
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.busy_timeout(Duration::from_secs(10)).unwrap();
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .optional()
    .unwrap()
}

/// The stored torrents' hashes, sorted, and their highest id, read-only.
pub fn stored(db: &Path) -> (Vec<String>, i64) {
    use lodestar_store::rusqlite::{Connection, OpenFlags};
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.busy_timeout(Duration::from_secs(10)).unwrap();
    let mut stmt = conn
        .prepare("SELECT lower(hex(info_hash)), id FROM torrents ORDER BY 1")
        .unwrap();
    let rows: Vec<(String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let max = rows.iter().map(|r| r.1).max().unwrap_or(0);
    (rows.into_iter().map(|r| r.0).collect(), max)
}

/// Whether every torrent stored now was judged by this build's filter
/// core, as the store records it: this core's version, up to the highest
/// id, with no pass under way. The judging itself is
/// `lodestar-pipeline`'s to test (`core_rejudge.rs`).
pub fn every_verdict_is_current(db: &Path) -> bool {
    use lodestar_store::{CORE_JUDGED_KEY, CORE_PASS_KEY, CORE_SEEN_KEY};
    setting(db, CORE_JUDGED_KEY) == Some(lodestar_filter::CORE_VERSION)
        && setting(db, CORE_SEEN_KEY).is_some_and(|seen| seen >= stored(db).1)
        && setting(db, CORE_PASS_KEY).is_none()
}

/// Waits until [`every_verdict_is_current`].
pub fn wait_judged(server: &mut Server, db: &Path) {
    let start = Instant::now();
    while !every_verdict_is_current(db) {
        assert!(
            start.elapsed() < DEADLINE,
            "stored torrents without a current verdict after {DEADLINE:?}:\n{}",
            server.drain()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `lodestar serve` on `data`, offline: no DHT, no scrape, loopback on a
/// port of its own choosing.
pub struct Server {
    child: Child,
    lines: Receiver<String>,
    log: String,
}

impl Server {
    pub fn start(data: &Path) -> Server {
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

    /// The log so far, with every line the server has written by now.
    pub fn drain(&mut self) -> &str {
        while let Ok(line) = self.lines.try_recv() {
            self.log.push_str(&line);
            self.log.push('\n');
        }
        &self.log
    }

    /// Waits for `found` in the log, failing with the log at the deadline
    /// or when the server exits first.
    pub fn wait_for<T>(&mut self, what: &str, found: impl Fn(&str) -> Option<T>) -> T {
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

    /// The exit status of a server expected to stop by itself.
    // Off Unix, `stop` doesn't use it, and neither does every test that has this module.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn exit(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                // The pipes close at exit: read them to the end.
                while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(10)) {
                    self.log.push_str(&line);
                    self.log.push('\n');
                }
                return status;
            }
            if start.elapsed() >= DEADLINE {
                let _ = self.child.kill();
                panic!(
                    "the server didn't stop by itself in {DEADLINE:?}:\n{}",
                    self.drain()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Stops the server as its service manager would, and checks it
    /// stopped cleanly. On Windows, where a console run has no stop
    /// signal a test can send, it's ended and waited for instead.
    pub fn stop(mut self) {
        #[cfg(unix)]
        {
            let pid = self.child.id().to_string();
            let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
            assert!(sent.success(), "kill -TERM {pid}");
            let status = self.exit();
            let log = self.drain().to_string();
            assert!(status.success(), "{status}:\n{log}");
            assert!(log.contains("app.stopped_cleanly"), "{log}");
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

pub fn request(port: u16, head: &str, body: &str) -> Option<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(DEADLINE)).ok()?;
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
pub fn encode(q: &str) -> String {
    q.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The hashes `q` finds, sorted, or `None` until the search answers.
pub fn search(port: u16, cookie: &str, q: &str) -> Option<Vec<String>> {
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

/// Whether the session must accept the current Legal Notice first.
pub fn notice_required(port: u16, cookie: &str) -> bool {
    let r = request(
        port,
        &format!("GET /api/v1/auth HTTP/1.0\r\nCookie: {cookie}"),
        "",
    )
    .expect("an answer from /auth");
    assert!(r.starts_with("HTTP/1.0 200"), "{r}");
    let body = r.split_once("\r\n\r\n").unwrap().1;
    let json: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(json["logged_in"], true, "{body}");
    json["notice_required"].as_bool().expect("notice_required")
}

/// Accepts the current Legal Notice for the session.
pub fn accept_notice(port: u16, cookie: &str) {
    let accepted = request(
        port,
        &format!(
            "POST /api/v1/legal/accept HTTP/1.0\r\nContent-Type: application/json\r\nCookie: {cookie}"
        ),
        &format!(
            r#"{{"version":{}}}"#,
            lodestar_api::legal::NOTICE_VERSION
        ),
    )
    .expect("an answer to the notice's acceptance");
    assert!(accepted.starts_with("HTTP/1.0 200"), "{accepted}");
}

pub fn sorted(hashes: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = hashes.iter().map(|h| h.to_string()).collect();
    v.sort();
    v
}

/// Waits until `q` finds exactly `want`.
pub fn wait_found(server: &mut Server, port: u16, cookie: &str, q: &str, want: &[&str]) {
    let start = Instant::now();
    loop {
        let found = search(port, cookie, q);
        if found.as_deref() == Some(&sorted(want)[..]) {
            return;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "after {DEADLINE:?} `{q}` found {found:?}:\n{}",
            server.drain()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The fixture's torrents, by name and by filters.
pub fn check_queries(server: &mut Server, port: u16, cookie: &str) {
    for (q, hashes) in [
        ("fixture", &ALL[..]),
        ("quokka", &[QUOKKA_1080, QUOKKA_720][..]),
        ("pangolin ext:flac", &[PANGOLIN_FLAC][..]),
        // 1.07 GB and 2.15 GB on either side of the bound, 3.22 GB above.
        ("size:>1.5GB", &[QUOKKA_1080, NARWHAL_ISO][..]),
        ("quokka size:<1.5GB", &[QUOKKA_720][..]),
    ] {
        assert_eq!(
            search(port, cookie, q),
            Some(sorted(hashes)),
            "{q}:\n{}",
            server.drain()
        );
    }
}

/// `lodestar rollback` with this build on `data`: what it printed.
pub fn rollback(data: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .arg("rollback")
        .args(args)
        .env("LODESTAR_DATA_DIR", data)
        .env(
            "LODESTAR_HTTP_BIND",
            format!("127.0.0.1:{}", ports::test_port()),
        )
        // Started as root (a CI container), it stays root, as in
        // `cli.rs`; elsewhere these are ignored.
        .env("PUID", "0")
        .env("PGID", "0")
        .env("LODESTAR_ALLOW_ROOT", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{}:\n{text}", out.status);
    text
}
