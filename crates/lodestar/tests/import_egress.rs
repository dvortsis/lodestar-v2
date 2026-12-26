//! `lodestar import egress` and the Bitmagnet importer's proxy login,
//! through the real binary: the login goes in on standard input, an
//! import signs in to a SOCKS5 proxy with it, and neither the user name
//! nor the password shows in anything the binary prints or writes, at
//! the most verbose log level (a canary, as `tests/log_canary.rs` checks
//! the server).
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_store::{Store, StoreConfig};

mod ports;
use ports::test_port;

const USER: &str = "canary-importer-user-5d2e";
const PASS: &str = "canary-importer-pass-8a4f";

/// Whether the system tells who listens on a port. Where it doesn't
/// (macOS), a proxy on this computer never gets the login.
const TOLD: bool = cfg!(target_os = "linux");

/// What the fake proxy saw: whether each client's login was right, and the
/// names it was asked to connect to.
#[derive(Default)]
struct Seen {
    logins: Vec<bool>,
    connected: Vec<String>,
}

/// A SOCKS5 proxy that wants `pass` with [`USER`]. It accepts the CONNECT
/// and then closes, so the import fails at the database's handshake,
/// after the proxy has done its part.
fn fake_proxy(pass: &'static str) -> (u16, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for tcp in listener.incoming() {
            let Ok(mut tcp) = tcp else { return };
            let log = log.clone();
            std::thread::spawn(move || {
                let _ = serve(&mut tcp, pass, &log);
            });
        }
    });
    (port, seen)
}

fn serve(tcp: &mut TcpStream, pass: &str, log: &Mutex<Seen>) -> std::io::Result<()> {
    tcp.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut b = [0u8; 2];
    tcp.read_exact(&mut b)?;
    let mut methods = vec![0u8; b[1] as usize];
    tcp.read_exact(&mut methods)?;
    if !methods.contains(&2) {
        return tcp.write_all(&[5, 0xff]);
    }
    tcp.write_all(&[5, 2])?;
    // RFC 1929: a version byte, then the user name and the password.
    let mut version = [0u8; 1];
    tcp.read_exact(&mut version)?;
    let mut field = || -> std::io::Result<Vec<u8>> {
        let mut n = [0u8; 1];
        tcp.read_exact(&mut n)?;
        let mut v = vec![0u8; n[0] as usize];
        tcp.read_exact(&mut v)?;
        Ok(v)
    };
    let (u, p) = (field()?, field()?);
    let ok = u == USER.as_bytes() && p == pass.as_bytes();
    log.lock().unwrap().logins.push(ok);
    if !ok {
        return tcp.write_all(&[1, 1]);
    }
    tcp.write_all(&[1, 0])?;
    let mut req = [0u8; 4];
    tcp.read_exact(&mut req)?;
    let mut n = [0u8; 1];
    tcp.read_exact(&mut n)?;
    let mut name = vec![0u8; n[0] as usize];
    tcp.read_exact(&mut name)?;
    let mut port = [0u8; 2];
    tcp.read_exact(&mut port)?;
    log.lock()
        .unwrap()
        .connected
        .push(String::from_utf8_lossy(&name).into_owned());
    tcp.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
}

struct Data {
    dir: tempfile::TempDir,
    port: u16,
}

impl Data {
    fn new() -> Data {
        let dir = tempfile::tempdir().unwrap();
        drop(Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap());
        Data {
            dir,
            port: test_port(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Runs the binary on this data folder, at the most verbose log level,
    /// with `stdin` as its standard input.
    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lodestar"))
            .args(args)
            .env("LODESTAR_DATA_DIR", self.path())
            .env("LODESTAR_HTTP_BIND", format!("127.0.0.1:{}", self.port))
            .env("LODESTAR_LOG", "trace")
            .env("LODESTAR_IMPORT_PG_PASSWORD", "database-password")
            .env("PUID", "0")
            .env("PGID", "0")
            .env("LODESTAR_ALLOW_ROOT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Every file under `dir`, except the store and the key file, whose
/// sealed rows the store test checks.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                todo.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out
}

fn assert_no_secret(what: &str, bytes: &[u8]) {
    for s in [USER, PASS] {
        assert!(
            !bytes.windows(s.len()).any(|w| w == s.as_bytes()),
            "{what} holds a login value"
        );
    }
}

/// Whether Linux keeps from this process which program is the first one's:
/// as root in a container that hides it. It can't tell there whose child a
/// listener is, so the listener reads `Unverified`, as it should. Says so for
/// a test that needs the answer, which then ends early; never in CI.
#[cfg(target_os = "linux")]
fn hidden_first_program() -> bool {
    let root = rustix::process::geteuid().is_root();
    let hidden = root && std::fs::read_link("/proc/1/exe").is_err();
    if hidden {
        assert!(std::env::var_os("CI").is_none(), "this must run in CI");
        println!(
            "skipped: as root, and the first process hides its program. Run it with \
             `unshare --pid --fork --mount-proc setsid -w cargo test ...`"
        );
    }
    hidden
}

#[test]
fn an_import_signs_in_with_the_saved_login_and_nothing_shows_it() {
    #[cfg(target_os = "linux")]
    if hidden_first_program() {
        return;
    }
    let data = Data::new();
    let (port, seen) = fake_proxy(PASS);
    let route = ["socks5", "127.0.0.1", &port.to_string(), "proxy"].map(str::to_owned);
    let mut set = vec!["import", "egress", "set"];
    set.extend(route.iter().map(String::as_str));
    set.extend(["--login-file", "-"]);
    let mut outputs = Vec::new();

    let o = data.run(&set, &format!("{USER}\n{PASS}\n"));
    assert!(o.status.success(), "{}", text(&o));
    outputs.push(o);
    let o = data.run(&["import", "egress", "show"], "");
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("Proxy login saved: yes"), "{}", text(&o));
    outputs.push(o);
    let o = data.run(&["import", "egress", "show", "--json"], "");
    assert!(text(&o).contains("\"login_saved\":\"yes\""), "{}", text(&o));
    outputs.push(o);

    // An import reaches the database through the proxy, signed in. The
    // fake closes after the CONNECT, so the import itself fails there.
    let inspect = [
        "import",
        "inspect",
        "--source",
        "bitmagnet",
        "--host",
        "db.example",
        "--port",
        "5432",
        "--dbname",
        "bitmagnet",
        "--user",
        "reader",
    ];
    let o = data.run(&inspect, "");
    assert!(!o.status.success());
    let said = text(&o);
    outputs.push(o);
    if TOLD {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.logins, [true]);
        assert_eq!(seen.connected, ["db.example"]);
    } else {
        assert!(said.contains("listener_unverified"), "{said}");
        assert!(said.contains("a proxy on another computer"), "{said}");
        assert!(seen.lock().unwrap().logins.is_empty());
    }

    // A login saved for one proxy isn't kept for another.
    let (other, refused) = fake_proxy("another-password");
    let other = other.to_string();
    let mut set = vec!["import", "egress", "set", "socks5", "127.0.0.1"];
    set.extend([other.as_str(), "proxy"]);
    let o = data.run(&set, "");
    assert!(!o.status.success());
    assert!(text(&o).contains("is for another proxy"), "{}", text(&o));
    outputs.push(o);
    // A proxy that wants another password refuses the one given.
    set.extend(["--login-file", "-"]);
    let o = data.run(&set, &format!("{USER}\n{PASS}\n"));
    assert!(o.status.success(), "{}", text(&o));
    outputs.push(o);
    let o = data.run(&inspect, "");
    let want = if TOLD {
        "proxy_login_refused"
    } else {
        "listener_unverified"
    };
    assert!(text(&o).contains(want), "{}", text(&o));
    outputs.push(o);
    assert_eq!(refused.lock().unwrap().logins, vec![false; TOLD.into()]);
    assert!(refused.lock().unwrap().connected.is_empty());

    for o in &outputs {
        assert_no_secret("an output", &o.stdout);
        assert_no_secret("an output", &o.stderr);
    }
    for f in files(data.path()) {
        let name = f.file_name().unwrap().to_string_lossy();
        if name.starts_with("lodestar.db") || name == "secrets.key" {
            continue;
        }
        assert_no_secret(&f.display().to_string(), &std::fs::read(&f).unwrap());
    }
}

/// A program of its own that listens, when it's started as one: it says its
/// port, then how many bytes came over each connection, one after another.
#[cfg(target_os = "linux")]
#[test]
fn listening_program() {
    if std::env::var_os("LISTENS").is_none() {
        return;
    }
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("port {}", l.local_addr().unwrap().port());
    for c in l.incoming() {
        let mut c = c.unwrap();
        c.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        // Takes a sign-in with a name and a password, as a proxy would.
        let mut got = vec![0u8; 64];
        let mut n = c.read(&mut got).unwrap_or(0);
        if got[0] == 5 && c.write_all(&[5, 2]).is_ok() {
            n += c.read(&mut got).unwrap_or(0);
        }
        println!("bytes {n}");
    }
}

/// Killed and reaped when dropped.
#[cfg(target_os = "linux")]
struct Killed(std::process::Child);

#[cfg(target_os = "linux")]
impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A command doesn't sign in to a companion's program: it isn't even
/// connected to.
#[cfg(target_os = "linux")]
#[test]
fn a_companions_program_gets_no_connection() {
    use std::io::{BufRead, BufReader, ErrorKind};
    let data = Data::new();
    let folder = data.path().join("companions/x");
    std::fs::create_dir_all(&folder).unwrap();
    let program = folder.join("program");
    std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
    let mut cmd = Command::new(&program);
    cmd.args(["--exact", "listening_program", "--nocapture"])
        .env("LISTENS", "1")
        .stdout(Stdio::piped());
    // A fork in another test can hold it open for writing for a moment.
    let until = std::time::Instant::now() + Duration::from_secs(20);
    let mut child = loop {
        match cmd.spawn() {
            Ok(c) => break Killed(c),
            Err(e)
                if e.kind() == ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < until =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("{e}"),
        }
    };
    let mut said = BufReader::new(child.0.stdout.take().unwrap()).lines();
    let mut line = |start: &str| loop {
        let l = said.next().expect("it ended").unwrap();
        if let Some((_, rest)) = l.split_once(start) {
            break rest.trim().to_owned();
        }
    };
    let port = line("port ");
    let set = [
        "import",
        "egress",
        "set",
        "socks5",
        "127.0.0.1",
        &port,
        "proxy",
        "--login-file",
        "-",
    ];
    let o = data.run(&set, &format!("{USER}\n{PASS}\n"));
    assert!(o.status.success(), "{}", text(&o));
    let inspect = "import inspect --source bitmagnet --host db.example --port 5432 \
                   --dbname bitmagnet --user reader";
    let o = data.run(&inspect.split_whitespace().collect::<Vec<_>>(), "");
    // Its first connection is this one.
    let mut c = TcpStream::connect(("127.0.0.1", port.parse().unwrap())).unwrap();
    c.write_all(b"last").unwrap();
    let first = line("bytes ");
    assert!(!o.status.success());
    assert!(text(&o).contains("listener_untrusted"), "{}", text(&o));
    assert_eq!(first, "4");
}

#[test]
fn a_login_file_others_can_read_is_refused_and_nothing_is_saved() {
    use std::os::unix::fs::PermissionsExt;
    let data = Data::new();
    let file = data.path().join("proxy-login");
    std::fs::write(&file, format!("{USER}\n{PASS}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let path = file.to_string_lossy().into_owned();
    let o = data.run(
        &[
            "import",
            "egress",
            "set",
            "socks5",
            "10.0.0.1",
            "1080",
            "proxy",
            "--login-file",
            &path,
        ],
        "",
    );
    assert!(!o.status.success());
    assert!(
        text(&o).contains("can be read by other users"),
        "{}",
        text(&o)
    );
    assert_no_secret("an output", &o.stderr);
    let o = data.run(&["import", "egress", "show"], "");
    assert!(text(&o).contains("Route: not set"), "{}", text(&o));
    assert!(text(&o).contains("Proxy login saved: no"), "{}", text(&o));
}
