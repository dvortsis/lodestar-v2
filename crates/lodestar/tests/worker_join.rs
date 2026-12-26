//! The real binary as a remote worker (WK-2, architecture §19.6): `lodestar
//! worker --join … --token-file …` joins a real `serve` and connects; a
//! restart runs from the saved credentials; a reused token fails with one
//! message; a first join may take `LODESTAR_TOKEN`, which is ignored with a
//! warning once joined; and the token reaches no output or argv.
#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use lodestar_cluster::Coordinator;
use lodestar_integrations::SecretStore;
use lodestar_store::{Store, StoreConfig};

mod common;
mod ports;

const DEADLINE: Duration = Duration::from_secs(30);

/// A child process whose stderr is collected, line by line.
struct Proc {
    child: Child,
    lines: Receiver<String>,
    /// Lines already received, in order.
    seen: Vec<String>,
    log: JoinHandle<String>,
}

fn spawn(cmd: Command) -> Proc {
    spawn_with(cmd, None)
}

/// Spawns `cmd`, writing `stdin` to it and closing it when given.
fn spawn_with(mut cmd: Command, stdin: Option<&str>) -> Proc {
    let mut child = cmd
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(text) = stdin {
        use std::io::Write;
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(text.as_bytes()).unwrap();
        // Dropped: closed, so the reader sees the end.
    }
    let stderr = child.stderr.take().unwrap();
    let (tx, lines) = channel();
    let log = std::thread::spawn(move || {
        let mut all = String::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = tx.send(line.clone());
            all.push_str(&line);
            all.push('\n');
        }
        all
    });
    Proc {
        child,
        lines,
        seen: Vec::new(),
        log,
    }
}

impl Proc {
    /// Waits for a line containing `what`, or finds one already seen.
    fn wait_for(&mut self, what: &str) -> String {
        if let Some(line) = self.seen.iter().find(|l| l.contains(what)) {
            return line.clone();
        }
        let start = std::time::Instant::now();
        loop {
            let left = DEADLINE.saturating_sub(start.elapsed());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if line.contains(what) {
                        return line;
                    }
                }
                Err(_) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    panic!("no line with {what:?}");
                }
            }
        }
    }

    fn stop(mut self) -> (std::process::ExitStatus, String) {
        let killed = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        let exit = self.child.wait().unwrap();
        (exit, self.log.join().unwrap())
    }

    /// Waits for it to exit by itself (killed past the deadline).
    fn finish(mut self) -> (std::process::ExitStatus, String) {
        let start = std::time::Instant::now();
        let exit = loop {
            if let Some(exit) = self.child.try_wait().unwrap() {
                break exit;
            }
            if start.elapsed() > DEADLINE {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!(
                    "still running after {DEADLINE:?}: {}",
                    self.log.join().unwrap()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        (exit, self.log.join().unwrap())
    }
}

fn serve(dir: &Path, port: u16) -> Proc {
    std::fs::write(
        dir.join("config.toml"),
        format!("[cluster]\nenabled = true\nlisten = \"127.0.0.1:{port}\"\n"),
    )
    .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    cmd.env("LODESTAR_DATA_DIR", dir)
        .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
        .env("LODESTAR_DHT_ENABLED", "false")
        .env("LODESTAR_SCRAPE_ENABLED", "false")
        .env("LODESTAR_LOG", "info");
    let mut p = spawn(cmd);
    let serving = p.wait_for("app.serving");
    assert!(common::serving_port(&serving).is_some(), "{serving}");
    p.wait_for("cluster.listening");
    p
}

/// A join token, made the way the CLI or the API makes one: on the
/// coordinator's own store, which the running server reloads.
fn make_token(dir: &Path, name: &str) -> String {
    let mut store = Store::open(dir.join("lodestar.db"), StoreConfig::default()).unwrap();
    let secrets = SecretStore::open_or_create(dir).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let mut coord = Coordinator::open(&mut store, &secrets, now).unwrap();
    let token = coord.create_join_token(&mut store, name, now).unwrap();
    token.expose().to_string()
}

fn worker(data: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    cmd.arg("worker")
        .args(args)
        .arg("--data")
        .arg(data)
        .env("LODESTAR_DATA_DIR", data)
        .env("LODESTAR_LOG", "debug")
        .env_remove("LODESTAR_TOKEN");
    cmd
}

/// The token's text, or its secret part alone, anywhere in `text`.
fn leaks(text: &str, token: &str) -> bool {
    let text = text.to_lowercase();
    text.contains(token) || text.contains(&token[4..60])
}

#[test]
fn joins_restarts_and_never_shows_the_token() {
    let coord_dir = tempfile::tempdir().unwrap();
    let worker_dir = tempfile::tempdir().unwrap();
    let port = ports::test_port();
    let server = serve(coord_dir.path(), port);
    let token = make_token(coord_dir.path(), "w1");
    let token_file = coord_dir.path().join("join-token");
    std::fs::write(&token_file, format!("{token}\n")).unwrap();
    let url = format!("https://127.0.0.1:{port}");
    let join_args = [
        "--join",
        url.as_str(),
        "--token-file",
        token_file.to_str().unwrap(),
    ];

    // Join, and stay connected.
    let mut joined = spawn(worker(worker_dir.path(), &join_args));
    joined.wait_for("joined 127.0.0.1");
    joined.wait_for("connected as worker w1");
    #[cfg(target_os = "linux")]
    for part in ["cmdline", "environ"] {
        let bytes = std::fs::read(format!("/proc/{}/{part}", joined.child.id())).unwrap();
        assert!(
            !leaks(&String::from_utf8_lossy(&bytes), &token),
            "the token is in the worker's {part}"
        );
    }
    let (exit, log) = joined.stop();
    assert!(exit.success(), "{exit:?}: {log}");
    assert!(log.contains("lodestar worker: stopped"), "{log}");
    assert!(!leaks(&log, &token), "the token reached the output:\n{log}");
    assert!(worker_dir.path().join("cluster/credentials").exists());

    // The same token again: one message, and the saved worker is kept.
    let (exit, log) = spawn(worker(worker_dir.path(), &join_args)).finish();
    assert_eq!(exit.code(), Some(1), "{log}");
    let errors: Vec<&str> = log
        .lines()
        .filter(|l| l.starts_with("lodestar worker: "))
        .collect();
    assert_eq!(errors.len(), 1, "{log}");
    assert!(
        errors[0].contains("refused the join token") && errors[0].contains("worker w1"),
        "{log}"
    );
    assert!(!leaks(&log, &token), "{log}");

    // A restart runs from the saved credentials.
    let mut restarted = spawn(worker(worker_dir.path(), &[]));
    restarted.wait_for("connected as worker w1");
    let (exit, log) = restarted.stop();
    assert!(exit.success(), "{exit:?}: {log}");

    // A first join may take the token from the environment (plan Q2),
    // with the address in LODESTAR_JOIN as the Unraid template sets it.
    let second = make_token(coord_dir.path(), "w2");
    let fresh = tempfile::tempdir().unwrap();
    let with_env = || {
        let mut cmd = worker(fresh.path(), &[]);
        cmd.env("LODESTAR_TOKEN", &second)
            .env("LODESTAR_JOIN", &url);
        cmd
    };
    let mut first = spawn(with_env());
    first.wait_for("connected as worker w2");
    let (exit, log) = first.stop();
    assert!(exit.success(), "{exit:?}: {log}");
    assert!(log.contains("joined 127.0.0.1"), "{log}");
    assert!(!log.contains("LODESTAR_TOKEN is still set"), "{log}");
    assert!(!leaks(&log, &second), "{log}");

    // Once joined, the variable is ignored, with a warning to remove it.
    let mut again = spawn(with_env());
    again.wait_for("LODESTAR_TOKEN is still set");
    again.wait_for("connected as worker w2");
    // The variable is ignored, so the worker started itself again without
    // it (same process): it's no longer in the process's environment. (This
    // token was spent by the first join; a fresh one ignored here would
    // still be valid, which is why it matters.)
    #[cfg(target_os = "linux")]
    {
        let environ = std::fs::read(format!("/proc/{}/environ", again.child.id())).unwrap();
        let environ = String::from_utf8_lossy(&environ);
        assert!(!leaks(&environ, &second), "the ignored token is in environ");
        assert!(!environ.contains("LODESTAR_TOKEN="), "{environ}");
    }
    let (exit, log) = again.stop();
    assert!(exit.success(), "{exit:?}: {log}");
    assert!(!log.contains("joined 127.0.0.1"), "no second join: {log}");
    assert!(!leaks(&log, &second), "{log}");

    // A token on stdin (`--token-file -`).
    let third = make_token(coord_dir.path(), "w3");
    let piped = tempfile::tempdir().unwrap();
    // A fresh, unredeemed token in LODESTAR_TOKEN too: the file wins, and
    // the worker starts itself again without the variable.
    let unused = make_token(coord_dir.path(), "w4");
    let mut cmd = worker(piped.path(), &["--join", url.as_str(), "--token-file", "-"]);
    cmd.env("LODESTAR_TOKEN", &unused);
    let mut on_stdin = spawn_with(cmd, Some(&format!("{third}\n")));
    on_stdin.wait_for("LODESTAR_TOKEN is ignored: --token-file was given");
    on_stdin.wait_for("connected as worker w3");
    #[cfg(target_os = "linux")]
    {
        let environ = std::fs::read(format!("/proc/{}/environ", on_stdin.child.id())).unwrap();
        assert!(
            !leaks(&String::from_utf8_lossy(&environ), &unused),
            "the unused token is in environ"
        );
    }
    #[cfg(target_os = "linux")]
    for part in ["cmdline", "environ"] {
        let bytes = std::fs::read(format!("/proc/{}/{part}", on_stdin.child.id())).unwrap();
        assert!(
            !leaks(&String::from_utf8_lossy(&bytes), &third),
            "the token is in the worker's {part}"
        );
    }
    let (exit, log) = on_stdin.stop();
    assert!(exit.success(), "{exit:?}: {log}");
    assert!(!leaks(&log, &third), "{log}");

    let (exit, log) = server.stop();
    assert!(exit.success(), "{exit:?}: {log}");
    assert!(
        !leaks(&log, &token),
        "the token is in the coordinator's log"
    );
}

/// `--join-only` (WK-18s, the Windows installer's one-shot join): joins,
/// saves the credentials and exits 0 without running the worker; on the
/// joined folder it refuses (exit 3) before reading the token file, which
/// here doesn't exist; and the token reaches no output.
#[test]
fn join_only_joins_exits_and_refuses_a_joined_folder() {
    let coord_dir = tempfile::tempdir().unwrap();
    let worker_dir = tempfile::tempdir().unwrap();
    let port = ports::test_port();
    let server = serve(coord_dir.path(), port);
    let token = make_token(coord_dir.path(), "once");
    let token_file = coord_dir.path().join("join-token");
    std::fs::write(&token_file, format!("{token}\n")).unwrap();
    let url = format!("https://127.0.0.1:{port}");

    let (exit, log) = spawn(worker(
        worker_dir.path(),
        &[
            "--join",
            &url,
            "--token-file",
            token_file.to_str().unwrap(),
            "--join-only",
        ],
    ))
    .finish();
    assert!(exit.success(), "{exit:?}: {log}");
    assert!(log.contains("joined 127.0.0.1"), "{log}");
    // It never ran the worker.
    assert!(!log.contains("connecting to"), "{log}");
    assert!(!leaks(&log, &token), "the token reached the output:\n{log}");
    assert!(worker_dir.path().join("cluster/credentials").exists());
    // The token file is the caller's to delete (the installer does).
    assert!(token_file.exists());

    let missing = coord_dir.path().join("no-such-token");
    let (exit, log) = spawn(worker(
        worker_dir.path(),
        &[
            "--join",
            &url,
            "--token-file",
            missing.to_str().unwrap(),
            "--join-only",
        ],
    ))
    .finish();
    assert_eq!(exit.code(), Some(3), "{log}");
    assert!(
        log.contains("already joined") && log.contains("worker once"),
        "{log}"
    );

    // Plain `lodestar worker` runs from what --join-only saved.
    let mut restarted = spawn(worker(worker_dir.path(), &[]));
    restarted.wait_for("connected as worker once");
    let (exit, log) = restarted.stop();
    assert!(exit.success(), "{exit:?}: {log}");

    let (exit, log) = server.stop();
    assert!(exit.success(), "{exit:?}: {log}");
}

/// Whether `pid` ignores or handles SIGPIPE (13), so that it doesn't end by
/// it.
#[cfg(target_os = "linux")]
fn survives_sigpipe(pid: u32) -> bool {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    ["SigIgn:", "SigCgt:"].iter().any(|set| {
        let line = status.lines().find_map(|l| l.strip_prefix(set));
        line.and_then(|v| u64::from_str_radix(v.trim(), 16).ok())
            .is_some_and(|v| v & 1 << 12 != 0)
    })
}

/// The value of `name` in the environment `pid` was started with.
#[cfg(target_os = "linux")]
fn started_with(pid: u32, name: &str) -> Option<String> {
    let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    let environ = String::from_utf8_lossy(&environ).into_owned();
    let mut vars = environ.split('\0').filter_map(|v| v.split_once('='));
    vars.find(|(k, _)| *k == name).map(|(_, v)| v.to_owned())
}

/// A worker starts itself again once, in the same process, with the
/// allocator giving memory back sooner; a value of yours stands. Where it
/// can't, it says so in one line and goes on, a closed pipe as harmless as
/// ever. What `main` warns about is said once.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_gives_memory_back_sooner() {
    use std::os::unix::fs::PermissionsExt;
    const DELAY: &str = "MIMALLOC_PURGE_DELAY";
    // Takes the connection and never answers, so the worker waits.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}", silent.local_addr().unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let coord_dir = tempfile::tempdir().unwrap();
    let token_file = tmp.path().join("join-token");
    std::fs::write(&token_file, make_token(coord_dir.path(), "w")).unwrap();
    // A binary replaced by a file that can't be started: the running one's
    // name ends as Linux names a removed one.
    let replaced = tmp.path().join("lodestar (deleted)");
    std::fs::copy(env!("CARGO_BIN_EXE_lodestar"), &replaced).unwrap();
    let new = tmp.path().join("lodestar");
    std::fs::write(&new, "no program").unwrap();
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o644)).unwrap();

    let own = Path::new(env!("CARGO_BIN_EXE_lodestar"));
    for (n, (exe, yours, runs_with, said)) in [
        (own, None, Some("10"), 0),
        (own, Some("500"), Some("500"), 0),
        (&*replaced, None, None, 1),
    ]
    .into_iter()
    .enumerate()
    {
        let data = tmp.path().join(format!("w{n}"));
        let mut cmd = Command::new(exe);
        cmd.args(["worker", "--join", &url, "--token-file"])
            .arg(&token_file)
            .arg("--data")
            .arg(&data)
            .env("LODESTAR_DATA_DIR", &data)
            .env("LODESTAR_LOG", "debug")
            .env("LODESTAR_THP", "perhaps")
            .env_remove("LODESTAR_TOKEN")
            .env_remove(DELAY);
        if let Some(ms) = yours {
            cmd.env(DELAY, ms);
        }
        let mut p = spawn(cmd);
        // It reached the network: the start is behind it.
        silent.set_nonblocking(true).unwrap();
        let start = std::time::Instant::now();
        let mut held = None;
        while held.is_none() && start.elapsed() < DEADLINE {
            held = silent.accept().ok();
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid = p.child.id();
        let (delay, survives) = (started_with(pid, DELAY), survives_sigpipe(pid));
        // Stopped before anything is checked, so no failure leaves it
        // running.
        let _ = p.child.kill();
        p.child.wait().unwrap();
        let log = p.log.join().unwrap();
        assert!(held.is_some(), "case {n}: never connected: {log}");
        assert_eq!(delay.as_deref(), runs_with, "case {n}");
        assert!(survives, "case {n}: SIGPIPE would end it");
        let count = |line: &str| log.matches(line).count();
        assert_eq!(count("couldn't start again with"), said, "case {n}: {log}");
        assert_eq!(count("LODESTAR_THP: \"perhaps\""), 1, "case {n}: {log}");
    }
}

/// `--data` and `LODESTAR_DATA_DIR` naming different folders is refused
/// before anything is created or owned.
#[test]
fn data_and_the_variable_must_agree() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    cmd.arg("worker")
        .arg("--data")
        .arg(&a)
        .env("LODESTAR_DATA_DIR", &b)
        .env_remove("LODESTAR_TOKEN");
    let (exit, log) = spawn(cmd).finish();
    assert_eq!(exit.code(), Some(2), "{log}");
    assert!(log.contains("name different folders"), "{log}");
    assert!(!a.exists() && !b.exists());
}

/// A `--data` that isn't UTF-8 is refused before anything is created.
#[test]
fn a_data_folder_that_isnt_utf8_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = tempfile::tempdir().unwrap();
    let bad = tmp.path().join(std::ffi::OsStr::from_bytes(b"w\xff"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    cmd.arg("worker")
        .arg("--data")
        .arg(&bad)
        .env_remove("LODESTAR_DATA_DIR")
        .env_remove("LODESTAR_TOKEN");
    let (exit, log) = spawn(cmd).finish();
    assert_eq!(exit.code(), Some(2), "{log}");
    assert!(log.contains("UTF-8"), "{log}");
    assert!(!bad.exists());
}

/// `--data` alone is the data folder for the config and the privilege
/// drop alike, so the drop's "the config's folder isn't the one checked"
/// warning doesn't fire.
#[test]
fn data_alone_is_the_folder_everything_uses() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("w");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    cmd.arg("worker")
        .arg("--data")
        .arg(&dir)
        .env("LODESTAR_LOG", "debug")
        .env_remove("LODESTAR_DATA_DIR")
        .env_remove("LODESTAR_TOKEN");
    let (exit, log) = spawn(cmd).finish();
    assert_eq!(exit.code(), Some(1), "{log}");
    assert!(log.contains("hasn't joined a coordinator yet"), "{log}");
    assert!(!log.contains("data_dir_mismatch"), "{log}");
}

/// With nobody left to read stderr, a worker still ends with its own exit
/// status, not a panic's (101).
#[test]
fn nobody_reading_stderr_changes_no_exit_status() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("w");
    for (args, code) in [(&[][..], 1), (&["--rotate-key"], 0), (&["--join", "x"], 1)] {
        let (reader, stderr) = std::io::pipe().unwrap();
        drop(reader);
        let exit = Command::new(env!("CARGO_BIN_EXE_lodestar"))
            .arg("worker")
            .args(args)
            .arg("--data")
            .arg(&dir)
            .env_remove("LODESTAR_DATA_DIR")
            .env_remove("LODESTAR_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .status()
            .unwrap();
        assert_eq!(exit.code(), Some(code), "{args:?}");
    }
}

/// Started as root, `--data` gets the privilege drop's own checks, the same
/// as `LODESTAR_DATA_DIR`: the filesystem root and a symlink are refused,
/// and nothing is owned. (Skipped when not root, like `tests/privdrop.rs`.)
#[cfg(target_os = "linux")]
#[test]
fn data_goes_through_the_privilege_drops_checks() {
    if !rustix::process::geteuid().is_root() {
        eprintln!("skipping: the drop only happens when started as root");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    for (dir, says) in [
        (Path::new("/"), "filesystem root"),
        (link.as_path(), "symlink"),
    ] {
        let by_flag = {
            let mut c = Command::new(env!("CARGO_BIN_EXE_lodestar"));
            c.env_clear().arg("worker").arg("--data").arg(dir);
            spawn(c).finish()
        };
        let by_var = {
            let mut c = Command::new(env!("CARGO_BIN_EXE_lodestar"));
            c.env_clear().env("LODESTAR_DATA_DIR", dir).arg("worker");
            spawn(c).finish()
        };
        for (how, (exit, log)) in [("--data", by_flag), ("LODESTAR_DATA_DIR", by_var)] {
            assert!(!exit.success(), "{how} {dir:?}: {log}");
            assert!(log.contains(says), "{how} {dir:?}: {log}");
        }
    }
    use std::os::unix::fs::MetadataExt;
    assert_eq!(std::fs::metadata(&real).unwrap().uid(), 0, "nothing owned");
    assert!(!real.join("cluster").exists());
}
