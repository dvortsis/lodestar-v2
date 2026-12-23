//! The restore drill (audit 2026-12-12, F-007), in the real binary: a
//! backup taken while Lodestar serves, restored by the user guide's own
//! steps into an empty data folder, then reindexed and searched.
//!
//! - **The library:** the data folder the released v0.5.1 binary wrote
//!   (`fixtures/v051`, checked against its `SHA256SUMS` as
//!   `tests/upgrade_v051.rs` does), started once so it's this build's
//!   store and index, signed in and with the current Legal Notice
//!   accepted.
//! - **The backup:** `lodestar backup --to <folder>` while that server
//!   runs, into a folder of its own outside the data folder, as the guide
//!   has the user copy it off the machine (the user guide's §3.7 and
//!   `docs/operations.md` §7). The source data folder is then
//!   stopped and, where the OS lets the test delete it at once, deleted:
//!   nothing after that can come from it.
//! - **The restore:** the steps of the backup's own `README.txt`, which
//!   the guide's per-platform steps spell out: nothing to stop, delete the
//!   old write-ahead files if any, copy the files the README lists,
//!   `lodestar reindex`, start, then sign out the other sessions.
//! - **What it shows:** every torrent the fixture put in is found again,
//!   by name and by filters, from an index rebuilt from the restored
//!   store; the restored `auth.json` signs in with the old password and
//!   even accepts the session taken before the backup, until step 6 signs
//!   the other sessions out.
//!
//! Every wait is for a condition, with a deadline.

use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

mod common;
mod session;

/// How long a start, an index rebuild or a stop may take on the slowest
/// runner.
const DEADLINE: Duration = Duration::from_secs(90);

/// The sha256 of the v0.5.1 fixture's `SHA256SUMS`, which lists every
/// file in it (the fixture's README gives the same).
const SHA256SUMS_SHA256: &str = "1ff19a04261811de273e24e46026f76a2bb1b666c576893273575b3210377cab";

/// The schema v0.5.1 wrote.
const V051_SCHEMA: i64 = 12;

/// The password the fixture's v0.5.1 setup set.
const PASSWORD: &str = "v051 fixture password";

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
/// `SHA256SUMS` first (and that it lists them all), with the store
/// gunzipped to `lodestar.db`.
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

/// The binary on `data`, offline. Started as root (a CI container), it
/// stays root, as `tests/cli.rs` runs it: who owns the files is
/// `maintenance_runs_as_puid`'s subject, not this drill's.
fn lodestar(data: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    c.env("LODESTAR_DATA_DIR", data)
        .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
        .env("LODESTAR_DHT_ENABLED", "false")
        .env("LODESTAR_SCRAPE_ENABLED", "false")
        .env("PUID", "0")
        .env("PGID", "0")
        .env("LODESTAR_ALLOW_ROOT", "1")
        .stdin(Stdio::null());
    c
}

/// A maintenance command on `data`: its output, after checking it
/// succeeded.
#[track_caller]
fn run(data: &Path, args: &[&str]) -> String {
    let out: Output = lodestar(data)
        .args(args)
        .env("LODESTAR_LOG", "warn")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "lodestar {args:?}: {}\n{text}",
        out.status
    );
    text
}

/// `lodestar serve` on `data`, on a loopback port of its own choosing.
struct Server {
    child: Child,
    lines: Receiver<String>,
    log: String,
}

impl Server {
    fn start(data: &Path) -> Server {
        let mut child = lodestar(data)
            .arg("serve")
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

    /// The exit status, once the server has stopped.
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
                panic!("the server didn't stop in {DEADLINE:?}:\n{}", self.drain());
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
            let _ = self.exit();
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

fn json_body(r: &str) -> serde_json::Value {
    let body = r.split_once("\r\n\r\n").expect("a body").1;
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {r}"))
}

/// The session cookie a response sets.
fn set_cookie(r: &str) -> String {
    session::of(r)
}

/// Signs in with the fixture's password: the session cookie.
fn login(port: u16) -> String {
    login_again(port, "")
}

/// Signs in from a browser that holds `had`: the same session with a new
/// expiry, when the server knows it.
fn login_again(port: u16, had: &str) -> String {
    let r = request(
        port,
        &format!("POST /api/v1/login HTTP/1.0\r\nContent-Type: application/json\r\nCookie: {had}"),
        &format!(r#"{{"password":"{PASSWORD}"}}"#),
    )
    .unwrap();
    assert!(r.starts_with("HTTP/1.0 200"), "{r}");
    set_cookie(&r)
}

/// The part of a session cookie that names the session.
fn session_name(cookie: &str) -> &str {
    cookie.split('.').nth(1).expect("a session cookie")
}

/// What `/api/v1/auth` says of `cookie`'s session.
fn auth(port: u16, cookie: &str) -> serde_json::Value {
    let r = request(
        port,
        &format!("GET /api/v1/auth HTTP/1.0\r\nCookie: {cookie}"),
        "",
    )
    .unwrap();
    assert!(r.starts_with("HTTP/1.0 200"), "{r}");
    json_body(&r)
}

fn logged_in(port: u16, cookie: &str) -> bool {
    auth(port, cookie)["logged_in"]
        .as_bool()
        .expect("logged_in")
}

fn notice_required(port: u16, cookie: &str) -> bool {
    let auth = auth(port, cookie);
    assert_eq!(auth["logged_in"], true, "{auth}");
    auth["notice_required"].as_bool().expect("notice_required")
}

/// Accepts the current Legal Notice for the session, if it asks.
fn accept_notice(port: u16, cookie: &str) {
    if !notice_required(port, cookie) {
        return;
    }
    let r = request(
        port,
        &format!(
            "POST /api/v1/legal/accept HTTP/1.0\r\nContent-Type: application/json\r\nCookie: {cookie}"
        ),
        &format!(r#"{{"version":{}}}"#, lodestar_api::legal::NOTICE_VERSION),
    )
    .unwrap();
    assert!(r.starts_with("HTTP/1.0 200"), "{r}");
    assert!(!notice_required(port, cookie));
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

fn sorted(hashes: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = hashes.iter().map(|h| h.to_string()).collect();
    v.sort();
    v
}

/// The fixture's torrents, by name and by filters, each query waited for
/// until it finds exactly its torrents: an index rebuilt from the store
/// fills in while it runs.
fn find_everything(server: &mut Server, port: u16, cookie: &str) {
    for (q, want) in [
        ("fixture", &ALL[..]),
        ("quokka", &[QUOKKA_1080, QUOKKA_720][..]),
        ("pangolin ext:flac", &[PANGOLIN_FLAC][..]),
        // 1.07 GB and 2.15 GB on either side of the bound, 3.22 GB above.
        ("size:>1.5GB", &[QUOKKA_1080, NARWHAL_ISO][..]),
        ("quokka size:<1.5GB", &[QUOKKA_720][..]),
    ] {
        let start = Instant::now();
        loop {
            let found = search(port, cookie, q);
            if found.as_deref() == Some(&sorted(want)[..]) {
                break;
            }
            assert!(
                start.elapsed() < DEADLINE,
                "after {DEADLINE:?} `{q}` found {found:?}:\n{}",
                server.drain()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// The names of the entries in `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The files a backup's `README.txt` lists (the indented lines after its
/// first line), sorted: what its restore step 3 calls "these files".
fn listed_files(readme: &str) -> Vec<String> {
    let mut names: Vec<String> = readme
        .lines()
        .skip_while(|l| !l.is_empty())
        .skip(1)
        .take_while(|l| !l.is_empty())
        .map(|l| {
            assert!(l.starts_with("  "), "not a listed file: {l:?}\n{readme}");
            l.trim().to_string()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn a_backup_restored_into_an_empty_data_folder_finds_its_torrents() {
    // The library: v0.5.1's data folder, upgraded and indexed by one start
    // of this build, signed in and with the current notice accepted.
    let source = tempfile::tempdir().unwrap();
    copy_fixture(source.path());
    let mut server = Server::start(source.path());
    let port = server.wait_for("app.serving", common::serving_port);
    let before_backup = login(port);
    accept_notice(port, &before_backup);
    server.wait_for("the swap to the rebuilt index", |log| {
        log.contains("search.swapped").then_some(())
    });
    find_everything(&mut server, port, &before_backup);

    // The backup, while Lodestar serves, into a folder of its own outside
    // the data folder.
    let offsite = tempfile::tempdir().unwrap();
    let said = run(
        source.path(),
        &["backup", "--to", offsite.path().to_str().unwrap()],
    );
    let folder = said
        .lines()
        .find_map(|l| l.strip_prefix("Backup written to "))
        .unwrap_or_else(|| panic!("no backup folder named:\n{said}"));
    let folder = PathBuf::from(folder.trim());
    assert!(said.contains("The store holds 6 torrents"), "{said}");
    assert!(said.contains("lodestar reindex"), "{said}");
    let [name] = entries(offsite.path()).try_into().unwrap();
    assert!(name.starts_with("lodestar-backup-"), "{name}");
    assert_eq!(
        std::fs::canonicalize(offsite.path().join(&name)).unwrap(),
        std::fs::canonicalize(&folder).unwrap()
    );
    // One file for the store, the copy `VACUUM INTO` writes: no
    // write-ahead files beside it. There's no config.toml to copy.
    assert_eq!(
        entries(&folder),
        ["README.txt", "auth.json", "lodestar.db", "seal.key"]
    );
    server.stop();

    // The source is gone, as when the server it ran on is: nothing below
    // can come from it. Windows can hold a file a moment after the
    // process that had it open exits, so there the delete is best effort.
    #[cfg(unix)]
    source.close().unwrap();
    #[cfg(not(unix))]
    let _ = source.close();

    // The restore, by the README's steps, into an empty data folder.
    let readme = std::fs::read_to_string(folder.join("README.txt")).unwrap();
    for step in [
        "1. Stop Lodestar.",
        "2. In the data folder, delete lodestar.db-wal and lodestar.db-shm if they exist.",
        "3. Copy these files into the data folder, replacing the ones there.",
        "4. Run `lodestar reindex`.",
        "5. Start Lodestar.",
        "\"Sign out other sessions\"",
    ] {
        assert!(
            readme.contains(step),
            "no {step:?} in README.txt:\n{readme}"
        );
    }
    let target = tempfile::tempdir().unwrap();
    let data = target.path();
    // Step 1: nothing runs on the new folder. Step 2: it has no
    // write-ahead files, but the step is done as written.
    for wal in ["lodestar.db-wal", "lodestar.db-shm"] {
        match std::fs::remove_file(data.join(wal)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            other => panic!("{wal}: {other:?}"),
        }
    }
    // Step 3: the files the README lists, which are every file beside it.
    let files = listed_files(&readme);
    let mut beside: Vec<String> = entries(&folder);
    beside.retain(|f| f != "README.txt");
    assert_eq!(files, beside, "README.txt:\n{readme}");
    for f in &files {
        std::fs::copy(folder.join(f), data.join(f)).unwrap();
    }
    // Step 4. An empty folder has no index to mark yet; the start builds
    // one either way.
    let said = run(data, &["reindex"]);
    assert!(said.contains("no search index yet"), "{said}");
    assert_eq!(entries(data), files, "the restored folder holds more");

    // Step 5: the start builds the index from the restored store, and
    // every torrent is found again.
    let mut server = Server::start(data);
    let port = server.wait_for("app.serving", common::serving_port);
    let cookie = login(port);
    assert!(
        !notice_required(port, &cookie),
        "the accepted notice is lost"
    );
    // The folder had no index of any version, so the start made
    // `index/<version>` itself before it served, and fills it live from the
    // restored store. `find_everything` waits for the fill.
    let current = lodestar_search::IndexVersion::CURRENT.dir_name();
    assert!(
        data.join("index").join(&current).is_dir(),
        "no index/{current} once serving:\n{}",
        server.drain()
    );
    find_everything(&mut server, port, &cookie);
    for (f, want) in [
        ("seal.key", fixture().join("data/seal.key")),
        ("auth.json", folder.join("auth.json")),
    ] {
        assert_eq!(
            std::fs::read(data.join(f)).unwrap(),
            std::fs::read(&want).unwrap(),
            "{f}"
        );
    }

    // Step 6: the restored auth.json brought back the session taken
    // before the backup, which is why the guide signs the others out. This
    // server has another port, so the page's value is made anew.
    let restored = login_again(port, &before_backup);
    assert_eq!(
        session_name(&restored),
        session_name(&before_backup),
        "the old session is gone"
    );
    assert_ne!(session_name(&cookie), session_name(&before_backup));
    assert!(logged_in(port, &restored));
    let r = request(
        port,
        &format!(
            "POST /api/v1/sessions/revoke-others HTTP/1.0\r\nContent-Type: application/json\r\nCookie: {cookie}"
        ),
        &format!(r#"{{"password":"{PASSWORD}"}}"#),
    )
    .unwrap();
    assert!(r.starts_with("HTTP/1.0 200"), "{r}");
    let cookie = set_cookie(&r);
    assert!(!logged_in(port, &restored), "the old session still works");
    assert!(logged_in(port, &cookie));
    find_everything(&mut server, port, &cookie);
    server.stop();
}
