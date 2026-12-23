//! `lodestar import egress set … --login-file -`, through the real binary:
//! a login piped in is read whichever user made the pipe and whichever
//! Lodestar runs as (X-login-stdin), and what isn't a login is refused
//! without being quoted.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use lodestar_store::{Store, StoreConfig};

mod ports;
use ports::test_port;

const USER: &str = "canary-piped-user-7c1b";
const PASS: &str = "canary-piped-pass-2e9d";
/// How the word about waiting for a login starts.
const WAITING: &str = "Waiting for the login on standard input";

fn data() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    drop(Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap());
    dir
}

/// Runs `lodestar import egress <args>` on `data` with `stdin`. Run as
/// root, it switches to an ordinary user first, as the Docker image does.
fn egress(data: &Path, args: &[&str], stdin: Stdio) -> Output {
    let child = command(data, args).stdin(stdin).spawn().unwrap();
    child.wait_with_output().unwrap()
}

fn command(data: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    c.args(["import", "egress"])
        .args(args)
        .env("LODESTAR_DATA_DIR", data)
        .env("LODESTAR_HTTP_BIND", format!("127.0.0.1:{}", test_port()))
        .env("PUID", "65532")
        .env("PGID", "65532")
        .env_remove("LODESTAR_ALLOW_ROOT")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

/// How long a test waits for the command before it fails.
const DEADLINE: Duration = Duration::from_secs(60);

const SET: [&str; 7] = [
    "set",
    "socks5",
    "10.0.0.1",
    "1080",
    "proxy",
    "--login-file",
    "-",
];

/// A pipe holding `text`, its writing end closed.
fn pipe(text: &str) -> std::io::PipeReader {
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(text.as_bytes()).unwrap();
    reader
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn login_saved(data: &Path) -> String {
    let o = egress(data, &["show"], Stdio::null());
    assert!(o.status.success(), "{}", text(&o));
    let shown = text(&o);
    let line = shown.lines().find(|l| l.starts_with("Proxy login saved: "));
    line.unwrap_or_else(|| panic!("{shown}"))["Proxy login saved: ".len()..].to_owned()
}

#[test]
fn a_piped_login_is_saved_with_or_without_a_last_line_end() {
    for end in ["\n", "", "\r\n"] {
        let data = data();
        let o = egress(
            data.path(),
            &SET,
            pipe(&format!("{USER}\n{PASS}{end}")).into(),
        );
        let said = text(&o);
        assert!(o.status.success(), "{end:?}: {said}");
        assert!(!said.contains(WAITING), "{end:?}: {said}");
        assert_eq!(login_saved(data.path()), "yes", "{end:?}");
    }
}

/// Another user's pipe can't be opened again by name, only read where it's
/// already open. Taking every permission off this one makes it such a pipe
/// for an ordinary user, its owner included; run as root, the command has
/// switched to one, and the pipe is root's.
#[cfg(target_os = "linux")]
#[test]
fn a_pipe_another_user_made_is_read() {
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::PermissionsExt;
    let data = data();
    let pipe = std::fs::File::from(OwnedFd::from(pipe(&format!("{USER}\n{PASS}\n"))));
    pipe.set_permissions(std::fs::Permissions::from_mode(0o000))
        .unwrap();
    let o = egress(data.path(), &SET, pipe.into());
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(login_saved(data.path()), "yes");
}

#[test]
fn what_isnt_a_login_is_refused_and_not_quoted() {
    let long = format!("{USER}\n{PASS}{}\n", "x".repeat(2000));
    for bad in ["", "\n", USER, &long] {
        let data = data();
        let o = egress(data.path(), &SET, pipe(bad).into());
        let said = text(&o);
        assert!(!o.status.success(), "{bad:?}: {said}");
        assert!(said.contains("the login must be two lines"), "{said}");
        assert!(!said.contains(USER) && !said.contains(PASS), "{said}");
        assert_eq!(login_saved(data.path()), "no", "{bad:?}");
    }
    // Nothing given at all: refused the same way, never waited for.
    let data = data();
    let o = egress(data.path(), &SET, Stdio::null());
    assert!(
        text(&o).contains("the login must be two lines"),
        "{}",
        text(&o)
    );
    assert_eq!(login_saved(data.path()), "no");
}

/// Past the limit it's refused at once: the pipe is still open, so a read
/// without a limit would wait for its end.
#[test]
fn a_login_over_the_limit_is_refused_without_reading_on() {
    let data = data();
    let mut child = command(data.path(), &SET)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut writer = child.stdin.take().unwrap();
    writer.write_all(&[b'x'; 1025]).unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > DEADLINE {
            child.kill().unwrap();
            panic!("still reading past the limit");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let said = text(&child.wait_with_output().unwrap());
    assert!(said.contains("the login must be two lines"), "{said}");
    drop(writer);
}

/// A pipe nobody writes to (`docker run -i` with nothing piped in): the
/// command says it's waiting, and still takes a login that comes late.
#[test]
fn a_silent_pipe_gets_a_word_and_a_late_login_is_taken() {
    let data = data();
    let mut child = command(data.path(), &SET)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut writer = child.stdin.take().unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    let lines = std::thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let start = Instant::now();
    loop {
        match rx.recv_timeout(DEADLINE.saturating_sub(start.elapsed())) {
            Ok(line) if line.contains(WAITING) => break,
            Ok(_) => {}
            Err(e) => {
                child.kill().unwrap();
                panic!("it waited without a word: {e}");
            }
        }
    }
    write!(writer, "{USER}\n{PASS}\n").unwrap();
    drop(writer);
    assert!(child.wait().unwrap().success());
    lines.join().unwrap();
    assert_eq!(login_saved(data.path()), "yes");
}

/// At a terminal it's refused at once, before anything can be typed.
#[cfg(target_os = "linux")]
#[test]
fn a_terminal_is_refused() {
    let data = data();
    // `script` (util-linux) gives its command a terminal of its own.
    let line = format!(
        "'{}' import egress {}",
        env!("CARGO_BIN_EXE_lodestar"),
        SET.join(" ")
    );
    let o = Command::new("script")
        .args(["-qec", &line, "/dev/null"])
        .env("LODESTAR_DATA_DIR", data.path())
        .env("LODESTAR_HTTP_BIND", format!("127.0.0.1:{}", test_port()))
        .env("PUID", "65532")
        .env("PGID", "65532")
        .env_remove("LODESTAR_ALLOW_ROOT")
        .stdin(Stdio::null())
        .output()
        .expect("script, from util-linux");
    let said = text(&o);
    assert!(said.contains("standard input is a terminal"), "{said}");
    assert!(!o.status.success());
    assert_eq!(login_saved(data.path()), "no");
}
