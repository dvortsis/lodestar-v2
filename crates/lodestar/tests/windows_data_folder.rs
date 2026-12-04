//! A Windows run that isn't the service, in the real binary: a copy of
//! `lodestar.exe` in a folder laid out as the portable zip unpacks it,
//! with a data folder that starts out not private.
//!
//! - After a start, every entry in the data folder, made before or during
//!   the start, lets in only `OWNER RIGHTS`, `SYSTEM`, `Administrators`,
//!   `CREATOR OWNER` and the account Lodestar runs as, and the folder
//!   inherits nothing. The account keeps its access.
//! - A folder that isn't plainly Lodestar's is left as it is.
//! - With no address configured, the web UI answers on this PC's loopback
//!   address only.
//!
//! Every wait is for a condition, with a deadline.
#![cfg(windows)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long a start may take on the slowest runner.
const START: Duration = Duration::from_secs(90);

/// `C:\Windows\System32\<tool>`.
fn system32(tool: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join("System32").join(tool)
}

fn run(tool: &str, args: &[&std::ffi::OsStr]) -> String {
    let out = Command::new(system32(tool)).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{tool} {args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The portable layout, with a data folder that isn't private yet:
/// `app\lodestar.exe`, the launcher, and `app\data` holding `files`.
fn portable(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    run(
        "icacls.exe",
        &[
            tmp.path().as_os_str(),
            "/grant".as_ref(),
            "*S-1-5-32-545:(OI)(CI)RX".as_ref(),
        ],
    );
    let app = tmp.path().join("app");
    let data = app.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_lodestar"), app.join("lodestar.exe")).unwrap();
    std::fs::write(app.join("Start Lodestar.cmd"), "@echo off\r\n").unwrap();
    for (name, body) in files {
        let path = data.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    (tmp, app)
}

/// A port nothing listens on now.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A running `lodestar.exe`, stopped when dropped, so a failed assert
/// never leaves it holding the temporary folder.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `lodestar.exe serve` as the launcher starts it, left running.
fn spawn(app: &Path, env: &[(&str, String)]) -> Running {
    let mut cmd = Command::new(app.join("lodestar.exe"));
    cmd.arg("serve")
        .current_dir(app)
        .env("LODESTAR_DATA_DIR", app.join("data"))
        .env_remove("LODESTAR_HTTP_BIND")
        .env_remove("LODESTAR_RELAUNCH_TOKEN")
        .env_remove("LODESTAR_PORTABLE_WINDOW")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(app.join("serve.stderr")).unwrap());
    for (k, v) in env {
        cmd.env(k, v);
    }
    Running(cmd.spawn().unwrap())
}

fn healthz(addr: (&str, u16)) -> Option<String> {
    let mut s = TcpStream::connect(addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    s.write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    out.starts_with("HTTP/1.").then_some(out)
}

/// Waits for `/healthz` on `127.0.0.1:port`; panics with the run's
/// stderr if it exits first or the deadline passes. How long it took.
fn wait_healthy(child: &mut Running, app: &Path, port: u16) -> Duration {
    let started = Instant::now();
    loop {
        if healthz(("127.0.0.1", port)).is_some() {
            return started.elapsed();
        }
        let exited = child.0.try_wait().unwrap();
        if exited.is_some() || started.elapsed() > START {
            panic!(
                "no healthz ({exited:?})\n{}",
                std::fs::read_to_string(app.join("serve.stderr")).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn stop(child: Running) {
    drop(child);
}

/// The account this process runs as, from `whoami`.
fn own_sid() -> String {
    let out = run(
        "whoami.exe",
        &[
            "/user".as_ref(),
            "/fo".as_ref(),
            "csv".as_ref(),
            "/nh".as_ref(),
        ],
    );
    out.split(',')
        .map(|f| f.trim().trim_matches('"'))
        .find(|f| f.starts_with("S-1-"))
        .unwrap()
        .to_string()
}

/// Each entry beneath `dir`, and `dir` itself first, with its SDDL.
fn descriptors(dir: &Path) -> Vec<(String, String)> {
    let script = "$ErrorActionPreference = 'Stop'
$p = $env:LODESTAR_TEST_PATH
\"$p`t$((Get-Acl -LiteralPath $p).Sddl)\"
foreach ($c in Get-ChildItem -LiteralPath $p -Force -Recurse) {
  \"$($c.FullName)`t$((Get-Acl -LiteralPath $c.FullName).Sddl)\"
}";
    let out = Command::new(system32(r"WindowsPowerShell\v1.0\powershell.exe"))
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .env("LODESTAR_TEST_PATH", dir)
        .env_remove("PSModulePath")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (path, sddl) = l.split_once('\t').unwrap();
            (path.to_string(), sddl.trim().to_string())
        })
        .collect()
}

/// The DACL part of an SDDL string (after `D:`, before any `S:`).
fn dacl(sddl: &str) -> &str {
    let d = &sddl[sddl.find("D:").expect("a DACL") + 2..];
    d.find("S:").map_or(d, |i| &d[..i])
}

/// The accounts a DACL's allow entries name, spelled out. A machine's
/// own accounts written by their RID (`LA`, the built-in Administrator a
/// CI runner may run as) take `own`'s machine prefix.
fn allowed(dacl: &str, own: &str) -> Vec<String> {
    let machine = own.rsplit_once('-').map_or("", |(prefix, _)| prefix);
    dacl.split('(')
        .skip(1)
        .filter_map(|e| {
            let fields: Vec<&str> = e.trim_end_matches(')').split(';').collect();
            (fields.first() == Some(&"A")).then(|| fields.last().unwrap().to_string())
        })
        .map(|sid| {
            match sid.as_str() {
                "OW" => "S-1-3-4",
                "CO" => "S-1-3-0",
                "SY" => "S-1-5-18",
                "BA" => "S-1-5-32-544",
                "BU" => "S-1-5-32-545",
                "AU" => "S-1-5-11",
                "WD" => "S-1-1-0",
                "IU" => "S-1-5-4",
                "LA" => return format!("{machine}-500"),
                "LG" => return format!("{machine}-501"),
                other => other,
            }
            .to_string()
        })
        .collect()
}

/// Whether the folder's only allow entries name the kept accounts.
fn only_kept(dacl: &str, own: &str) -> Result<(), String> {
    let kept = ["S-1-3-4", "S-1-3-0", "S-1-5-18", "S-1-5-32-544", own];
    match allowed(dacl, own)
        .into_iter()
        .find(|s| !kept.contains(&s.as_str()))
    {
        Some(sid) => Err(sid),
        None => Ok(()),
    }
}

#[test]
fn after_a_start_the_data_folder_lets_in_only_its_owner_and_the_system() {
    let port = free_port();
    let config = format!("[dht]\nenabled = false\n[http]\nbind = \"127.0.0.1:{port}\"\n");
    let (_tmp, app) = portable(&[
        ("config.toml", config.as_str()),
        (r"earlier\note.txt", "made before the start"),
    ]);
    let data = app.join("data");
    let own = own_sid();
    let before = descriptors(&data);
    assert!(
        before
            .iter()
            .any(|(_, sddl)| allowed(dacl(sddl), &own).contains(&"S-1-5-32-545".to_string())),
        "the data folder isn't private before the start: {before:?}"
    );

    let mut child = spawn(&app, &[]);
    wait_healthy(&mut child, &app, port);
    let after = descriptors(&data);
    assert!(
        after.len() > before.len(),
        "the start made files: {after:?}"
    );
    let (root, root_sddl) = &after[0];
    assert!(
        dacl(root_sddl).starts_with('P'),
        "{root} still inherits: {root_sddl}"
    );
    for (path, sddl) in &after {
        if let Err(sid) = only_kept(dacl(sddl), &own) {
            panic!("{path} lets {sid} in: {sddl}");
        }
    }
    // The account keeps its access, to what was there and to new files.
    assert_eq!(
        std::fs::read_to_string(data.join(r"earlier\note.txt")).unwrap(),
        "made before the start"
    );
    std::fs::write(data.join("written-after.txt"), b"ok").unwrap();
    assert_eq!(
        std::fs::read(data.join("written-after.txt")).unwrap(),
        b"ok"
    );
    stop(child);

    // A second start finds the folder as it left it; how long it takes
    // goes to CI's log (libtest captures only print!/eprint!).
    let mut child = spawn(&app, &[]);
    let took = wait_healthy(&mut child, &app, port);
    stop(child);
    let _ = writeln!(
        std::io::stderr(),
        "::notice title=portable second start::launch to healthz took {} ms",
        took.as_millis()
    );
    assert_eq!(descriptors(&data)[0].1, *root_sddl);
}

#[test]
fn a_data_folder_that_isnt_plainly_lodestars_is_left_as_it_is() {
    let port = free_port();
    let (_tmp, app) = portable(&[("notes.txt", "someone else's")]);
    let data = app.join("data");
    let before = descriptors(&data)[0].1.clone();
    let mut child = spawn(
        &app,
        &[
            ("LODESTAR_DHT_ENABLED", "false".into()),
            ("LODESTAR_HTTP_BIND", format!("127.0.0.1:{port}")),
        ],
    );
    wait_healthy(&mut child, &app, port);
    stop(child);
    assert_eq!(descriptors(&data)[0].1, before);
}

/// This machine's address on its default route, if it has one that isn't
/// loopback. A UDP `connect` sends nothing.
fn other_address() -> Option<std::net::IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[test]
fn with_no_address_configured_the_web_ui_answers_on_loopback_only() {
    let (_tmp, app) = portable(&[("config.toml", "[dht]\nenabled = false\n")]);
    assert!(
        healthz(("127.0.0.1", 8090)).is_none(),
        "something else already answers on 8090"
    );
    let mut child = spawn(&app, &[]);
    wait_healthy(&mut child, &app, 8090);
    let elsewhere = other_address()
        .map(|ip| TcpStream::connect_timeout(&(ip, 8090).into(), Duration::from_secs(5)));
    stop(child);
    // It was this run that answered.
    assert!(healthz(("127.0.0.1", 8090)).is_none());
    match elsewhere {
        Some(reached) => assert!(reached.is_err(), "the web UI answered on another address"),
        None => {
            let _ = writeln!(
                std::io::stderr(),
                "::notice title=loopback default::no address but loopback to try from"
            );
        }
    }
}
