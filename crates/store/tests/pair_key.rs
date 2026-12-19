//! The pair-record key's install rules (`lodestar_store::pair_key`),
//! in a process of their own: the install registry is process-wide.
//!
//! Once the binary requires a key (`require_install`), no writable connection
//! uses the development key: not for a file outside every keyed folder,
//! nor for a store whose records the development key wrote.

use std::time::Duration;

use lodestar_store::open;
use lodestar_store::pair_key::{self, PairKey};
use lodestar_store::rusqlite;
use lodestar_store::{Store, StoreConfig};

#[test]
fn the_binary_never_writes_under_the_development_key() {
    // Before any install, a store with no key of its own falls back to
    // the development key (a library caller, a test).
    let dev_dir = tempfile::tempdir().unwrap();
    let dev_db = dev_dir.path().join("lodestar.db");
    {
        // A record makes the development key the store's.
        let s = Store::open(&dev_db, StoreConfig::default()).unwrap();
        s.connection()
            .execute(
                "INSERT INTO swarm_pair_keys (k, sealed) VALUES (pair_k(?1), pair_open(?1, ?2));
                 ",
                [&[1u8; 20][..], &[2u8; 20][..]],
            )
            .unwrap();
        s.connection()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, pair_check())",
                [pair_key::CHECK_SETTING],
            )
            .unwrap();
    }

    // The binary requires a key, then installs its folder's.
    pair_key::require_install();
    assert!(pair_key::install_required());
    let data = tempfile::tempdir().unwrap();
    let key = PairKey::from_seal_key(&[0x42; 32]);
    pair_key::install(data.path(), key.clone()).unwrap();
    assert!(pair_key::installed());
    // The same key twice is fine; another for the same folder isn't.
    pair_key::install(data.path(), key.clone()).unwrap();
    assert!(pair_key::install(data.path(), PairKey::from_seal_key(&[0x43; 32])).is_err());

    // An in-memory store keeps nothing: it opens.
    drop(Store::open_in_memory(StoreConfig::default()).unwrap());

    // A store in that folder is keyed with it from its first record.
    let db = data.path().join("lodestar.db");
    let s = Store::open(&db, StoreConfig::default()).unwrap();
    s.connection()
        .execute(
            "INSERT INTO settings (key, value) VALUES (?1, pair_check())",
            [pair_key::CHECK_SETTING],
        )
        .unwrap();
    let check: String = s
        .connection()
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [pair_key::CHECK_SETTING],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(check, key.check());
    drop(s);
    // Its snapshots folder is under it, so a copy there takes the same key.
    let snaps = data.path().join("snapshots");
    std::fs::create_dir(&snaps).unwrap();
    std::fs::copy(&db, snaps.join("copy.db")).unwrap();
    drop(Store::open(snaps.join("copy.db"), StoreConfig::default()).unwrap());

    // Outside every keyed folder there's no key: a writable open is
    // refused before anything is written, naming the seal key, never the
    // key.
    let elsewhere = tempfile::tempdir().unwrap();
    let outside = elsewhere.path().join("lodestar.db");
    let err = Store::open(&outside, StoreConfig::default())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("no pair key") && err.contains("seal.key"),
        "{err}"
    );
    if outside.exists() {
        let c = rusqlite::Connection::open(&outside).unwrap();
        let tables: i64 = c
            .query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tables, 0, "nothing migrated");
    }
    // A read-only connection there opens, but its pair functions refuse.
    let copied = elsewhere.path().join("copied.db");
    std::fs::copy(&db, &copied).unwrap();
    let ro = open::open_file(&copied, open::Access::ReadOnly, Duration::ZERO).unwrap();
    assert!(
        ro.query_row("SELECT pair_k(?1)", [&[1u8; 20][..]], |_| Ok(()))
            .is_err()
    );
    drop(ro);
    // A store the development key wrote is refused too, even read with
    // it, and a writable open under this install's key is a mismatch.
    assert!(Store::open(&dev_db, StoreConfig::default()).is_err());
    let explicit = StoreConfig {
        pair_key: Some(key),
        ..StoreConfig::default()
    };
    assert!(Store::open(&dev_db, explicit).is_err());
}

/// A folder with a key installed reports it, for its stores and those in
/// a folder under it; one without doesn't.
#[test]
fn a_key_is_installed_only_for_its_folder() {
    let keyed = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    pair_key::install(keyed.path(), PairKey::from_seal_key(&[0x51; 32])).unwrap();
    assert!(pair_key::key_installed_for(
        &keyed.path().join("lodestar.db")
    ));
    let under = keyed.path().join("under");
    std::fs::create_dir(&under).unwrap();
    assert!(pair_key::key_installed_for(&under.join("copy.db")));
    assert!(!pair_key::key_installed_for(
        &other.path().join("lodestar.db")
    ));
}
