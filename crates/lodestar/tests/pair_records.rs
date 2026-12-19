//! The real binary and the store's keyed pair records (X-pair-keys):
//! `main` requires a data folder's key before any store opens, so the
//! binary refuses a store whose records the development key wrote; and
//! `lodestar reset-pair-records` lets a store whose records the folder's
//! `seal.key` can't read open.

use std::path::Path;
use std::process::{Command, Output, Stdio};

use lodestar_store::pair_key::PairKey;
use lodestar_store::{Store, StoreConfig};

mod ports;
use ports::test_port;

fn run(data: &Path, port: u16, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .args(args)
        .env("LODESTAR_DATA_DIR", data)
        .env("LODESTAR_HTTP_BIND", format!("127.0.0.1:{port}"))
        .env("LODESTAR_LOG", "warn")
        .env("PUID", "0")
        .env("PGID", "0")
        .env("LODESTAR_ALLOW_ROOT", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// A store at `data` with one pair record under `key`, as its first
/// record writes it.
fn keyed_store(data: &Path, key: PairKey) {
    let s = Store::open(
        data.join("lodestar.db"),
        StoreConfig {
            pair_key: Some(key),
            ..StoreConfig::default()
        },
    )
    .unwrap();
    s.connection()
        .execute_batch(
            "INSERT INTO swarm_pair_keys (k, sealed)
                 VALUES (pair_k(zeroblob(20)), pair_open(zeroblob(20), zeroblob(20)));
             INSERT INTO settings (key, value) VALUES ('pairs.key_check', pair_check());",
        )
        .unwrap();
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// `main` requires a key before anything opens a store: a store whose
/// records the development key wrote is refused as such, by an offline
/// command as by any other entry, and the reset mends it.
#[test]
fn the_binary_refuses_the_development_key_and_the_reset_mends_it() {
    let dir = tempfile::tempdir().unwrap();
    let port = test_port();
    keyed_store(dir.path(), PairKey::development());
    let out = run(dir.path(), port, &["vacuum"]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("development key"), "{}", text(&out));

    let out = run(dir.path(), port, &["reset-pair-records", "--yes"]);
    assert!(out.status.success(), "{}", text(&out));
    let out = run(dir.path(), port, &["vacuum"]);
    assert!(out.status.success(), "{}", text(&out));
}

/// A store keyed with the folder's own `seal.key` opens as usual; one
/// keyed with another key is refused until the reset, which asks first
/// and needs `--yes` with no terminal.
#[test]
fn a_store_from_another_key_needs_the_reset() {
    let dir = tempfile::tempdir().unwrap();
    let port = test_port();
    let seal = [0x5e; 32];
    std::fs::write(dir.path().join("seal.key"), seal).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            dir.path().join("seal.key"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    keyed_store(dir.path(), PairKey::from_seal_key(&seal));
    let out = run(dir.path(), port, &["vacuum"]);
    assert!(out.status.success(), "{}", text(&out));

    // Another seal.key: the records are another key's.
    std::fs::write(dir.path().join("seal.key"), [0x5f; 32]).unwrap();
    let out = run(dir.path(), port, &["vacuum"]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("seal.key"), "{}", text(&out));
    let out = run(dir.path(), port, &["reset-pair-records"]);
    assert!(!out.status.success(), "no terminal: {}", text(&out));
    let out = run(dir.path(), port, &["reset-pair-records", "--yes"]);
    assert!(out.status.success(), "{}", text(&out));
    let out = run(dir.path(), port, &["vacuum"]);
    assert!(out.status.success(), "{}", text(&out));
}
