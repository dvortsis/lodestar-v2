//! X-vpn-logs: the real binary's `lodestar worker` refusing a crawl
//! interface in its own config file says to fix it there, not to reset a
//! value saved in the app, which a worker has none of. The refusal itself
//! is `serve`'s, word for word, and still stops the start (exit code 1).
#![cfg(unix)]

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long the worker may take to refuse its config and exit. The
/// refusal comes before it starts anything, so this only bounds a start
/// that went wrong.
const EXIT_WITHIN: Duration = Duration::from_secs(30);

/// Runs `lodestar worker --data <dir>` with `config_toml` as that folder's
/// config.toml and returns its exit code and stderr. A worker still
/// running after [`EXIT_WITHIN`] is killed and the test fails with what
/// it wrote so far.
fn worker(config_toml: &str) -> (Option<i32>, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("w");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), config_toml).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .arg("worker")
        .arg("--data")
        .arg(&dir)
        .env_remove("LODESTAR_DATA_DIR")
        .env_remove("LODESTAR_TOKEN")
        .env_remove("LODESTAR_DHT_INTERFACE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Read stderr as it comes, so a full pipe can't hold the worker up.
    let mut pipe = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = pipe.read_to_end(&mut text);
        String::from_utf8_lossy(&text).into_owned()
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > EXIT_WITHIN {
            let _ = child.kill();
            let _ = child.wait();
            let stderr = reader.join().unwrap();
            panic!("the worker didn't exit within {EXIT_WITHIN:?}: {stderr}");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    (status.code(), reader.join().unwrap())
}

#[test]
fn a_refused_crawl_interface_names_the_workers_config_file() {
    for (config_toml, why) in [
        // A newline: refused by Linux's rule (and Windows').
        (
            "[dht]\ninterface = \"wg\\n0\"\n",
            "config: dht.interface: that isn't a valid network interface name (",
        ),
        (
            "[dht]\ninterface = \"wg0\"\nbind = [\"192.0.2.5:6881\"]\n",
            "config: dht.interface: dht.bind must use the unspecified address",
        ),
    ] {
        let (code, stderr) = worker(config_toml);
        assert_eq!(code, Some(1), "{stderr}");
        let line = stderr
            .lines()
            .find(|l| l.starts_with("config: "))
            .unwrap_or_else(|| panic!("no config refusal: {stderr}"));
        assert!(line.starts_with(why), "{line}");
        assert!(
            line.contains("in this worker's config file"),
            "the worker's own hint: {line}"
        );
        // A specific bind's fix keeps the pin: never "remove interface".
        if why.contains("dht.bind") {
            assert!(line.contains("keep interface"), "{line}");
            assert!(!line.contains("remove interface"), "{line}");
        }
        assert!(!stderr.contains("saved in the app"), "{stderr}");
        assert!(!stderr.contains("lodestar settings reset"), "{stderr}");
        assert!(!stderr.contains("192.0.2.5"), "no value: {stderr}");
    }
}
