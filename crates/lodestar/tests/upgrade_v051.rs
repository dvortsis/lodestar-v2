//! The upgrade a v0.5.1 user's first start of this version makes, in the
//! real binary, from a data folder the released v0.5.1 binary wrote
//! (`fixtures/v051`, whose README says how it was made and checked).
//!
//! - One start migrates the store from v0.5.1's schema (12) to this
//!   build's, after a snapshot of it, and rebuilds the search index from
//!   the store while v0.5.1's index serves; the fixture's torrents are
//!   then found by name and by filters.
//! - A damaged store is refused: the start fails by itself with exit
//!   status 1, never panics or serves, and leaves the store as it was.
//!
//! The per-migration tests stay with the store crate. Every
//! wait is for a condition, with a deadline.

use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

mod common;

/// How long a start, the index rebuild or a refusal may take on the
/// slowest runner.
const DEADLINE: Duration = Duration::from_secs(90);

/// The sha256 of the fixture's `SHA256SUMS`, which lists every file in
/// it: this pins the whole fixture (its README gives the same).
const SHA256SUMS_SHA256: &str = "1ff19a04261811de273e24e46026f76a2bb1b666c576893273575b3210377cab";

/// The schema v0.5.1 wrote.
const V051_SCHEMA: i64 = 12;

/// The fixture's torrents (synthetic hashes: one byte repeated).
const QUOKKA_1080: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const QUOKKA_720: &str = "a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2";
const PANGOLIN_FLAC: &str = "a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3";
const NARWHAL_ISO: &str = "a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6";
const ALL: [&str; 6] = [
    QUOKKA_1080,
    QUOKKA_720,
    PANGOLIN_FLAC,
    "a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4",
    "a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5",
    NARWHAL_ISO,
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
/// `SHA256SUMS` first (a checkout that changed a byte fails here, not as
/// a confusing upgrade failure), with the store gunzipped to
/// `lodestar.db`.
fn copy_fixture(to: &Path) {
    let sums = std::fs::read_to_string(fixture().join("SHA256SUMS")).unwrap();
    assert_eq!(
        sha256(sums.as_bytes()),
        SHA256SUMS_SHA256,
        "SHA256SUMS isn't the committed fixture's"
    );
    let mut copied = 0;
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
        copied += 1;
    }
    // Every file in `data/` is listed, so none is left out of the copy.
    assert_eq!(copied, count_files(&fixture().join("data")), "SHA256SUMS");
    assert_eq!(schema_of(&to.join("lodestar.db")), V051_SCHEMA);
}

fn count_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .map(|p| if p.is_dir() { count_files(&p) } else { 1 })
        .sum()
}

/// The store's schema version, read-only.
fn schema_of(db: &Path) -> i64 {
    use lodestar_store::rusqlite::{Connection, OpenFlags};
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row("SELECT max(version) FROM schema_migrations", [], |r| {
        r.get(0)
    })
    .unwrap()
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

    /// The log so far, with every line the server has written by now.
    fn drain(&mut self) -> &str {
        while let Ok(line) = self.lines.try_recv() {
            self.log.push_str(&line);
            self.log.push('\n');
        }
        &self.log
    }

    /// Waits for `found` in the log, failing with the log at the deadline
    /// or when the server exits first.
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

    /// The exit status of a server expected to stop by itself.
    fn exit(&mut self) -> ExitStatus {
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
    fn stop(mut self) {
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

/// The hashes `q` finds, sorted, or `None` until the search answers.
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

/// Logs in with the password v0.5.1's setup set: the session cookie.
fn login(port: u16) -> String {
    let r = request(
        port,
        "POST /api/v1/login HTTP/1.0\r\nContent-Type: application/json",
        &format!(r#"{{"password":"{PASSWORD}"}}"#),
    )
    .unwrap();
    assert!(r.starts_with("HTTP/1.0 200"), "{r}");
    r.lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|c| c.split(';').next())
        .expect("session cookie")
        .to_string()
}

/// Whether the session must accept the current Legal Notice first.
fn notice_required(port: u16, cookie: &str) -> bool {
    let r = request(
        port,
        &format!("GET /api/v1/auth HTTP/1.0\r\nCookie: {cookie}"),
        "",
    )
    .unwrap();
    assert!(r.starts_with("HTTP/1.0 200"), "{r}");
    let body = r.split_once("\r\n\r\n").unwrap().1;
    let json: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(json["logged_in"], true, "{body}");
    json["notice_required"].as_bool().expect("notice_required")
}

fn sorted(hashes: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = hashes.iter().map(|h| h.to_string()).collect();
    v.sort();
    v
}

/// Waits until `q` finds exactly `want`.
fn wait_found(server: &mut Server, port: u16, cookie: &str, q: &str, want: &[&str]) {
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
fn check_queries(server: &mut Server, port: u16, cookie: &str) {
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

#[test]
fn a_v051_data_folder_upgrades_and_its_torrents_are_found() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    copy_fixture(data);

    // The first start of this build: the migration, then the index
    // rebuild while v0.5.1's index serves.
    let mut server = Server::start(data);
    let port = server.wait_for("app.serving", common::serving_port);
    // The account v0.5.1's setup made still signs in. v0.5.1 accepted
    // notice 3, so the newer one is asked for first, as for any user
    // after a notice change.
    let cookie = login(port);
    assert!(notice_required(port, &cookie));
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
    .unwrap();
    assert!(accepted.starts_with("HTTP/1.0 200"), "{accepted}");
    assert!(!notice_required(port, &cookie));
    wait_found(
        &mut server,
        port,
        &cookie,
        "quokka",
        &[QUOKKA_1080, QUOKKA_720],
    );
    server.wait_for("the swap to the rebuilt index", |log| {
        log.contains("search.swapped").then_some(())
    });
    check_queries(&mut server, port, &cookie);
    // After the swap the server deletes v0.5.1's index, retrying while
    // the files are still in use (Windows can't delete a file that's
    // still mapped), so it can outlast the queries: wait for it to go
    // before stopping the server, or the stop can leave it behind. If
    // the cleanup gives up (`search.cleanup_left`), fail at once and say
    // so rather than wait out the deadline.
    let old_index = data.join("index").join("v5-t1");
    let deleted = server.wait_for("v0.5.1's index to be deleted", |log| {
        if !old_index.exists() {
            Some(true)
        } else {
            log.contains("search.cleanup_left").then_some(false)
        }
    });
    assert!(
        deleted,
        "the cleanup gave up on v0.5.1's index:\n{}",
        server.drain()
    );
    server.stop();

    // That one start did the whole upgrade: the store is at this build's
    // schema, and v0.5.1's store was kept as the snapshot before it.
    let db = data.join("lodestar.db");
    assert_eq!(schema_of(&db), lodestar_store::latest_schema_version());
    let snaps = lodestar_store::snapshots::list(&db).unwrap();
    let first = snaps
        .iter()
        .find(|s| {
            matches!(
                s.kind,
                lodestar_store::snapshots::Kind::PreMigration { version, .. }
                    if version == V051_SCHEMA + 1
            )
        })
        .unwrap_or_else(|| panic!("no snapshot before the first migration: {snaps:?}"));
    assert_eq!(schema_of(&first.path), V051_SCHEMA);
    // The rebuilt index replaced v0.5.1's on disk.
    let index = data.join("index");
    let current = lodestar_search::IndexVersion::CURRENT.dir_name();
    assert!(index.join(&current).is_dir(), "no index/{current}");
    assert!(
        !index.join("v5-t1").exists(),
        "v0.5.1's index is still there"
    );

    // The next start opens the upgraded store and the rebuilt index as
    // they are: nothing is rebuilt again.
    let mut server = Server::start(data);
    let port = server.wait_for("app.serving", common::serving_port);
    let cookie = login(port);
    assert!(!notice_required(port, &cookie));
    wait_found(&mut server, port, &cookie, "fixture", &ALL);
    check_queries(&mut server, port, &cookie);
    assert!(
        !server.drain().contains("search.rebuild_started"),
        "{}",
        server.drain()
    );
    server.stop();
}

#[test]
fn a_damaged_v051_store_is_refused_and_left_as_it_was() {
    /// Damages the store file at the path.
    type Damage = fn(&Path);
    /// Overwrites the root page of `table` (`None`: page 1, the header).
    fn overwrite(db: &Path, table: Option<&str>) {
        use lodestar_store::rusqlite::{Connection, OpenFlags};
        let (page, size): (i64, i64) = {
            let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let page = match table {
                None => 1,
                Some(t) => conn
                    .query_row(
                        "SELECT rootpage FROM sqlite_schema WHERE type = 'table' AND name = ?1",
                        [t],
                        |r| r.get(0),
                    )
                    .unwrap(),
            };
            let size = conn
                .query_row("PRAGMA page_size", [], |r| r.get(0))
                .unwrap();
            (page, size)
        };
        let mut f = std::fs::OpenOptions::new().write(true).open(db).unwrap();
        std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(((page - 1) * size) as u64)).unwrap();
        f.write_all(&vec![0xde; size as usize]).unwrap();
    }
    // Each with what SQLite says of it.
    let damage: [(&str, Damage, &str); 4] = [
        (
            "settings root page",
            |db| overwrite(db, Some("settings")),
            "malformed",
        ),
        (
            "torrent_files root page",
            |db| overwrite(db, Some("torrent_files")),
            "malformed",
        ),
        ("header", |db| overwrite(db, None), "not a database"),
        (
            "truncated",
            |db| {
                let f = std::fs::OpenOptions::new().write(true).open(db).unwrap();
                f.set_len(50_000).unwrap();
            },
            "malformed",
        ),
    ];
    for (what, damage, said) in damage {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        copy_fixture(data);
        let db = data.join("lodestar.db");
        damage(&db);
        let before = std::fs::read(&db).unwrap();

        let mut server = Server::start(data);
        let status = server.exit();
        let log = server.drain().to_string();
        assert_eq!(status.code(), Some(1), "{what}: {status}\n{log}");
        assert!(!log.contains("panicked"), "{what}:\n{log}");
        assert!(!log.contains("app.serving"), "{what}:\n{log}");
        assert!(log.contains("app.command_failed"), "{what}:\n{log}");
        assert!(log.contains(said), "{what}: no {said:?}:\n{log}");
        assert_eq!(
            std::fs::read(&db).unwrap(),
            before,
            "{what}: the refused start changed the store"
        );
        assert!(
            lodestar_store::snapshots::list(&db).unwrap().is_empty(),
            "{what}: the refused start took a snapshot"
        );
    }
}
