//! X-vpn-serve-env: the real binary's `serve` refuses to start while
//! `LODESTAR_DHT_INTERFACE`, the variable only `lodestar worker` reads, is
//! set to anything: a name, an empty or blank value, or one that isn't
//! valid Unicode. It names the server's own setting, and nothing is written
//! or bound first.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const VAR: &str = "LODESTAR_DHT_INTERFACE";

/// Runs `lodestar <args>` with the variable set to `value` and its data
/// folder at `data` (not created), and returns its exit code and stderr.
/// A server that starts anyway is killed and the test fails.
fn run(args: &[&str], value: &OsString, data: &Path) -> (Option<i32>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .args(args)
        .env(VAR, value)
        .env("LODESTAR_DATA_DIR", data)
        .env("LODESTAR_HTTP_BIND", "127.0.0.1:0")
        .env("LODESTAR_DHT_PORT", "0")
        // Should it start, it reaches nothing outside this machine.
        .env("LODESTAR_DHT_ENABLED", "false")
        .env("LODESTAR_SCRAPE_ENABLED", "false")
        .env("LODESTAR_LOG", "info")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("serve started with {VAR}={value:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut stderr).unwrap();
    (status.code(), stderr)
}

fn refused(args: &[&str], value: OsString) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let (code, stderr) = run(args, &value, &data);
    // A config refusal, as a bad `dht.interface` in config.toml is.
    assert_eq!(code, Some(1), "{args:?} {value:?}: {stderr}");
    assert!(
        stderr.starts_with("config: LODESTAR_DHT_INTERFACE is set"),
        "{args:?} {value:?}: {stderr}"
    );
    // The way to limit this server's crawl instead.
    assert!(stderr.contains("crawler.interface"), "{stderr}");
    assert!(stderr.contains("Settings → Crawler"), "{stderr}");
    // Before anything is written: no log and no store. (Run as root, the
    // PUID/PGID drop, which comes first, makes the folder itself.)
    let written: Vec<_> = std::fs::read_dir(&data)
        .map(|d| d.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    assert!(written.is_empty(), "{args:?} {value:?}: {written:?}");
}

#[test]
fn serve_refuses_the_workers_crawl_interface_variable() {
    for value in ["wg0", "", "  "] {
        refused(&["serve"], value.into());
    }
    // The default command is `serve` too.
    refused(&[], "wg0".into());
}

/// The Unix supervisor's child goes through the same check.
#[cfg(unix)]
#[test]
fn the_supervisors_child_refuses_it_too() {
    refused(&["serve", "--child"], "wg0".into());
}

/// A value that isn't valid Unicode is refused too, not read as unset.
#[test]
fn serve_refuses_an_undecodable_value() {
    #[cfg(unix)]
    let bad = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(b"wg\xff0").to_owned()
    };
    #[cfg(windows)]
    let bad = {
        use std::os::windows::ffi::OsStringExt;
        // An unpaired surrogate.
        OsString::from_wide(&[0x77, 0x67, 0xD800, 0x30])
    };
    assert!(bad.to_str().is_none());
    refused(&["serve"], bad);
}
