//! X-vpn-logs: the real binary's `lodestar worker` refusing a crawl
//! interface in its own config file says to fix it there, not to reset a
//! value saved in the app, which a worker has none of. The refusal itself
//! is `serve`'s, word for word, and still stops the start (exit code 1).
#![cfg(unix)]

use std::process::{Command, Stdio};

/// Runs `lodestar worker --data <dir>` with `config_toml` as that folder's
/// config.toml and returns its exit code and stderr.
fn worker(config_toml: &str) -> (Option<i32>, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("w");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), config_toml).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .arg("worker")
        .arg("--data")
        .arg(&dir)
        .env_remove("LODESTAR_DATA_DIR")
        .env_remove("LODESTAR_TOKEN")
        .env_remove("LODESTAR_DHT_INTERFACE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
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
