//! The setup hold (LEGAL-2), through the real binary: on a data directory
//! nobody has set up, the DHT never starts (it binds no socket, so it
//! announces nothing) until `POST /setup` succeeds and "Do you use a VPN?"
//! is answered (`POST /crawler/start`), across a restart; then it starts on
//! its own, and an instance that has answered, or was set up before the
//! question existed, starts crawling at once.
//!
//! A tracker on this machine records whether it's asked, and the process's
//! own sockets are read: before the answer nothing has asked it, and there
//! is no socket the DHT or a tracker could be asked with. After it there
//! are both, so an attempt would have been seen. (The DHT refuses
//! addresses that aren't public, so no node here could count it.)
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;
mod session;

/// The longest any condition here is waited for.
const DEADLINE: Duration = Duration::from_secs(30);
/// The DHT's `pipeline.dht_started` line: logged once it has bound.
const DHT_STARTED: &str = "pipeline.dht_started";
/// Logged once the DHT knows its earlier state, about a second after
/// [`DHT_STARTED`]. A stop before it can leave `dht-state.bin` unwritten.
const DHT_CHECKED: &str = "dht.restart_check";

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

/// Waits for `ok` to give a value, up to [`DEADLINE`].
fn until<T>(what: &str, mut ok: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = ok() {
            return v;
        }
        assert!(start.elapsed() < DEADLINE, "timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The session cookie a response sets.
fn cookie(response: &str) -> String {
    session::of(response)
}

struct Server {
    child: Child,
    log: Arc<Mutex<String>>,
    reader: std::thread::JoinHandle<()>,
    port: u16,
}

impl Server {
    /// Starts `serve` on `dir` and waits until its health check answers.
    /// Its DHT asks no public router and it scrapes a local tracker
    /// nothing listens on: nothing leaves the machine either way.
    fn start(dir: &Path) -> Server {
        Server::start_with(dir, 9)
    }

    /// As [`Server::start`], with a tracker that listens.
    fn start_on(dir: &Path, tracker: &Tracker) -> Server {
        Server::start_with(dir, tracker.0.local_addr().unwrap().port())
    }

    fn start_with(dir: &Path, tracker: u16) -> Server {
        std::fs::write(
            dir.join("config.toml"),
            format!(
                "[dht]\nbootstrap = []\n\
                 [scrape]\ntrackers = [\"udp://127.0.0.1:{tracker}\"]\n"
            ),
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_lodestar"))
            .env("LODESTAR_DATA_DIR", dir)
            .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
            .env("LODESTAR_DHT_PORT", "0")
            .env("LODESTAR_LOG", "info")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let log = Arc::new(Mutex::new(String::new()));
        let reader = {
            let (log, stderr) = (log.clone(), child.stderr.take().unwrap());
            std::thread::spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(stderr)
                    .lines()
                    .map_while(Result::ok)
                {
                    let mut all = log.lock().unwrap();
                    all.push_str(&line);
                    all.push('\n');
                }
            })
        };
        let port = until("the port it serves on", || {
            common::serving_port(&log.lock().unwrap())
        });
        until("the health check", || {
            request(port, "GET /healthz HTTP/1.0", "").filter(|r| r.starts_with("HTTP/1.0 200"))
        });
        Server {
            child,
            log,
            reader,
            port,
        }
    }

    fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    /// Stops it with SIGTERM; returns everything it logged.
    fn stop(mut self) -> String {
        let killed = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        let exit = self.child.wait().unwrap();
        let log = self.log.clone();
        self.reader.join().unwrap();
        let log = log.lock().unwrap().clone();
        assert!(exit.success(), "exit {exit:?}: {log}");
        log
    }

    fn metrics(&self) -> String {
        request(self.port, "GET /metrics HTTP/1.0", "").unwrap()
    }

    /// The setup token from the log (§12).
    fn token(&self) -> String {
        until("the setup token", || {
            let log = self.log();
            let rest = log.split("setup token ").nth(1)?;
            rest.split_whitespace().next().map(str::to_string)
        })
    }

    /// Starts and stops it without setting it up; returns its log, after
    /// checking the DHT never started (a node that ran logs
    /// [`DHT_STARTED`] when it binds).
    fn run_unset(dir: &Path) -> String {
        let server = Server::start(dir);
        let metrics = server.metrics();
        assert!(
            !metrics.contains("lodestar_dht_packets_out_total"),
            "{metrics}"
        );
        let log = server.stop();
        assert!(!log.contains(DHT_STARTED), "{log}");
        log
    }

    /// `POST /login` with the password `setup` chose; returns the cookie.
    fn login(&self) -> String {
        self.login_with("correct horse battery")
    }

    fn login_with(&self, password: &str) -> String {
        let r = request(
            self.port,
            "POST /api/v1/login HTTP/1.0\r\nContent-Type: application/json",
            &format!(r#"{{"password":"{password}"}}"#),
        )
        .unwrap();
        assert!(r.starts_with("HTTP/1.0 200"), "{r}");
        cookie(&r)
    }

    /// `POST /setup`, then "No, start now"; returns the session cookie.
    fn setup(&self) -> String {
        let cookie = self.claim();
        let r = self.answer(&cookie, r#"{"vpn":false}"#);
        assert!(r.contains(r#""waiting":false"#), "{r}");
        cookie
    }

    /// `POST /crawler/start`.
    fn answer(&self, cookie: &str, body: &str) -> String {
        let r = self.send("/api/v1/crawler/start", cookie, body);
        assert!(r.starts_with("HTTP/1.0 200"), "{r}");
        r
    }

    /// `POST /setup` alone; returns the session cookie.
    fn claim(&self) -> String {
        let token = self.token();
        let r = request(
            self.port,
            "POST /api/v1/setup HTTP/1.0\r\nContent-Type: application/json",
            &format!(
                r#"{{"token":"{token}","password":"correct horse battery","notice_version":{v}}}"#,
                v = lodestar_api::legal::NOTICE_VERSION
            ),
        )
        .unwrap();
        assert!(r.starts_with("HTTP/1.0 200"), "{r}");
        cookie(&r)
    }

    fn post(&self, path: &str, cookie: &str) -> String {
        self.send(path, cookie, "{}")
    }

    fn get(&self, path: &str, cookie: &str) -> String {
        request(
            self.port,
            &format!("GET {path} HTTP/1.0\r\nCookie: {cookie}"),
            "",
        )
        .unwrap()
    }

    fn send(&self, path: &str, cookie: &str, body: &str) -> String {
        request(
            self.port,
            &format!(
                "POST {path} HTTP/1.0\r\nCookie: {cookie}\r\nOrigin: http://localhost\r\n\
                 Content-Type: application/json"
            ),
            body,
        )
        .unwrap()
    }

    fn status(&self, cookie: &str) -> String {
        request(
            self.port,
            &format!("GET /api/status HTTP/1.0\r\nCookie: {cookie}"),
            "",
        )
        .unwrap()
    }
}

/// A UDP tracker on this machine that answers nothing.
struct Tracker(UdpSocket);

impl Tracker {
    fn new() -> Tracker {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        Tracker(socket)
    }

    fn asked(&self) -> bool {
        self.0.peek_from(&mut [0; 2048]).is_ok()
    }
}

/// The UDP sockets a process holds: the DHT's and the tracker scrapes'.
/// Nothing else of Lodestar's uses UDP while it serves.
#[cfg(target_os = "linux")]
fn udp_sockets(pid: u32) -> usize {
    let tables = ["udp", "udp6"]
        .map(|t| std::fs::read_to_string(format!("/proc/{pid}/net/{t}")).unwrap_or_default());
    let open: Vec<&str> = tables
        .iter()
        .flat_map(|t| t.lines().skip(1))
        .filter_map(|l| l.split_whitespace().nth(9))
        .collect();
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .filter_map(|f| std::fs::read_link(f.ok()?.path()).ok())
        .filter(|l| {
            l.to_str()
                .and_then(|l| l.strip_prefix("socket:[")?.strip_suffix(']'))
                .is_some_and(|inode| open.contains(&inode))
        })
        .count()
}

impl Server {
    /// What has gone out, or could: the tracker asked, and a UDP socket.
    fn reaches_out(&self, tracker: &Tracker) -> (bool, bool) {
        #[cfg(target_os = "linux")]
        let socket = {
            // `serve` supervises the process that does the work.
            let pid = self.child.id();
            let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"));
            let worker = children
                .ok()
                .and_then(|c| c.split(' ').next()?.parse().ok());
            udp_sockets(worker.expect("the serving process")) > 0
        };
        #[cfg(not(target_os = "linux"))]
        let socket = self.log().contains(DHT_STARTED);
        (tracker.asked(), socket)
    }

    /// Neither, for `time`.
    fn stays_quiet(&self, tracker: &Tracker, time: Duration, when: &str) {
        let start = Instant::now();
        while start.elapsed() < time {
            assert_eq!(self.reaches_out(tracker), (false, false), "{when}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn crawls(&self, tracker: &Tracker) {
        until(
            "the tracker to be asked and the DHT to have its socket",
            || (self.reaches_out(tracker) == (true, true)).then_some(()),
        );
    }
}

/// The library the published v0.6.1 wrote (`fixtures/v061`), with its
/// `auth.json`: six torrents, so there's something to ask a tracker about.
fn v061(dir: &Path) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v061/data");
    let gz = std::fs::read(from.join("lodestar.db.gz")).unwrap();
    let mut db = Vec::new();
    flate2::read::GzDecoder::new(&gz[..])
        .read_to_end(&mut db)
        .unwrap();
    std::fs::write(dir.join("lodestar.db"), db).unwrap();
    std::fs::copy(from.join("seal.key.fixture"), dir.join("seal.key")).unwrap();
    std::fs::copy(from.join("auth.json"), dir.join("auth.json")).unwrap();
}

/// How long a start on 0.6.1's library, which was never asked, takes to
/// ask the tracker and open its DHT. It is what an existing install does
/// after the update, and it says how long to watch one that must not.
fn an_existing_install_crawls() -> Duration {
    let (dir, tracker) = (tempfile::tempdir().unwrap(), Tracker::new());
    v061(dir.path());
    let start = Instant::now();
    let server = Server::start_on(dir.path(), &tracker);
    server.crawls(&tracker);
    let took = start.elapsed();
    let cookie = server.login_with("v061 fixture password");
    // The notice is newer than the one 0.6.1 stored: confirmed once.
    let r = server.send(
        "/api/v1/legal/accept",
        &cookie,
        &format!(r#"{{"version":{}}}"#, lodestar_api::legal::NOTICE_VERSION),
    );
    assert!(r.starts_with("HTTP/1.0 200"), "{r}");
    let asked = server.get("/api/v1/crawler/start", &cookie);
    assert!(asked.contains(r#""waiting":false"#), "{asked}");
    assert!(asked.contains(r#""restart_required":false"#), "{asked}");
    server.stop();
    let auth = std::fs::read_to_string(dir.path().join("auth.json")).unwrap();
    assert!(!auth.contains("first_crawl"), "{auth}");
    took
}

#[test]
fn nothing_is_asked_before_the_answer_and_an_existing_install_never_waits() {
    let took = an_existing_install_crawls();

    // The same library on a new instance (an import, say): set up, and the
    // question is open. Nothing goes out, for twice as long as it took
    // above, on this start and the next.
    let (dir, tracker) = (tempfile::tempdir().unwrap(), Tracker::new());
    v061(dir.path());
    std::fs::remove_file(dir.path().join("auth.json")).unwrap();
    let server = Server::start_on(dir.path(), &tracker);
    let cookie = server.claim();
    let status = server.status(&cookie);
    assert!(
        status.contains(r#""crawler":{"paused":true,"reason":"setup"}"#),
        "{status}"
    );
    server.stays_quiet(&tracker, 2 * took, "set up, not answered");
    // Resuming the crawler isn't an answer.
    let resumed = server.post("/api/v1/crawler/resume", &cookie);
    assert!(resumed.contains(r#""state":"waiting""#), "{resumed}");
    assert!(!server.stop().contains(DHT_STARTED));

    let server = Server::start_on(dir.path(), &tracker);
    let cookie = server.login();
    let asked = server.get("/api/v1/crawler/start", &cookie);
    assert!(asked.contains(r#""waiting":true"#), "{asked}");
    server.stays_quiet(&tracker, 2 * took, "not answered, after a restart");

    // Answered: the tracker is asked and the DHT has its socket, so an
    // attempt before would have shown.
    server.answer(&cookie, r#"{"vpn":false}"#);
    server.crawls(&tracker);
    server.stop();
}

/// "Yes", with an interface that isn't there after the restart: nothing
/// goes out in either process, and the second says why.
#[cfg(target_os = "linux")]
#[test]
fn an_interface_that_is_gone_after_the_restart_keeps_the_crawl_stopped() {
    let took = an_existing_install_crawls();
    let (dir, tracker) = (tempfile::tempdir().unwrap(), Tracker::new());
    v061(dir.path());
    std::fs::remove_file(dir.path().join("auth.json")).unwrap();
    let server = Server::start_on(dir.path(), &tracker);
    let cookie = server.claim();
    let answer = server.answer(&cookie, r#"{"vpn":true,"interface":"lodestargone0"}"#);
    assert!(answer.contains(r#""restart_required":true"#), "{answer}");
    server.stays_quiet(&tracker, 2 * took, "answered, waiting for the restart");
    assert!(!server.stop().contains(DHT_STARTED));

    let server = Server::start_on(dir.path(), &tracker);
    let cookie = server.login();
    let crawler = server.get("/api/v1/crawler", &cookie);
    assert!(crawler.contains(r#""state":"vpn_down""#), "{crawler}");
    assert!(crawler.contains(r#""reason":"missing""#), "{crawler}");
    server.stays_quiet(&tracker, 2 * took, "the interface is missing");
    server.stop();
}

#[test]
fn the_crawler_waits_for_setup_across_a_restart_then_starts() {
    let dir = tempfile::tempdir().unwrap();

    // A fresh data directory, served and stopped twice without setup: the
    // DHT never ran (its state file is written only by a node that ran).
    Server::run_unset(dir.path());
    Server::run_unset(dir.path());
    assert!(!dir.path().join("dht-state.bin").exists());

    // Setup releases it: the DHT starts and the crawler runs.
    let server = Server::start(dir.path());
    let cookie = server.setup();
    until("the DHT to start after setup", || {
        server.log().contains(DHT_STARTED).then_some(())
    });
    until("the crawler to run", || {
        let status = server.status(&cookie);
        status
            .contains(r#""crawler":{"paused":false,"reason":null}"#)
            .then_some(())
    });
    until("the DHT's restart check", || {
        server.log().contains(DHT_CHECKED).then_some(())
    });
    server.stop();
    assert!(dir.path().join("dht-state.bin").exists());

    // Set up: the next start crawls at once, with no setup.
    let server = Server::start(dir.path());
    until("the DHT to start", || {
        server.log().contains(DHT_STARTED).then_some(())
    });
    let cookie = server.login();
    let status = server.status(&cookie);
    assert!(
        status.contains(r#""crawler":{"paused":false,"reason":null}"#),
        "{status}"
    );
    let log = server.stop();
    assert!(!log.contains("setup token "), "{log}");
}

#[test]
fn a_pause_the_user_chose_stays_after_setup() {
    let dir = tempfile::tempdir().unwrap();
    // Set up and paused by the user…
    let server = Server::start(dir.path());
    let cookie = server.setup();
    let paused = server.post("/api/v1/crawler/pause", &cookie);
    assert!(paused.starts_with("HTTP/1.0 200"), "{paused}");
    // The proof that this folder has crawled is saved from here on.
    until("the DHT's restart check", || {
        server.log().contains(DHT_CHECKED).then_some(())
    });
    server.stop();
    assert!(dir.path().join("dht-state.bin").exists());
    // …then the password reset (`auth.json` removed): held for setup
    // again (a paused DHT still binds, so a node that ran would show), but
    // not for the question, since this folder has crawled…
    std::fs::remove_file(dir.path().join("auth.json")).unwrap();
    Server::run_unset(dir.path());
    // …and after setup the user's pause still stands.
    let server = Server::start(dir.path());
    let cookie = server.claim();
    until("the DHT to start after setup", || {
        server.log().contains(DHT_STARTED).then_some(())
    });
    until("the hold to lift", || {
        server
            .status(&cookie)
            .contains(r#""crawler":{"paused":true,"reason":"user"}"#)
            .then_some(())
    });
    server.stop();
}
