//! Worker ids stay unique across a restore: a store rolled back to a
//! snapshot (`snapshots::purge_for_restore`, which every restore path runs)
//! never issues a worker id the store it replaced had issued, whether or
//! not the snapshot's cluster was set up.

use std::path::{Path, PathBuf};

use lodestar_cluster::{ClusterError, Coordinator, JoinToken, KeyPair, WorkerId};
use lodestar_integrations::SecretStore;
use lodestar_store::rusqlite::Connection;
use lodestar_store::snapshots::purge_for_restore;
use lodestar_store::{Store, StoreConfig};

const T0: i64 = 1_800_000_000;

fn secrets() -> SecretStore {
    SecretStore::from_key(&[7; 32])
}

/// Joins a worker named `name` and returns its id.
fn join(store: &mut Store, coord: &mut Coordinator, name: &str) -> WorkerId {
    let token = coord.create_join_token(store, name, T0).unwrap();
    let token = JoinToken::parse(&token.expose()).unwrap();
    let key = KeyPair::generate().unwrap().public_key();
    coord.redeem(store, &token, &key, T0).unwrap().worker
}

/// A copy of `store` at `path`, as a snapshot is taken.
fn snapshot(store: &Store, path: &Path) -> PathBuf {
    store
        .connection()
        .execute("VACUUM INTO ?1", [path.to_string_lossy()])
        .unwrap();
    path.to_path_buf()
}

/// Restores `copy` against `live`, then opens it as the store and joins a
/// worker: the id it's issued.
fn restore_and_join(live: &Store, copy: &Path) -> WorkerId {
    purge_for_restore(live.connection(), copy, T0).unwrap();
    let mut restored = Store::open(copy, StoreConfig::default()).unwrap();
    let mut coord = Coordinator::open(&mut restored, &secrets(), T0).unwrap();
    join(&mut restored, &mut coord, "after")
}

/// A store whose cluster issued ids 1 to 3, and a snapshot taken after
/// the first; with `before_cluster`, one taken before the cluster was
/// set up.
fn issued_three(dir: &Path, before_cluster: bool) -> (Store, PathBuf) {
    let mut store = Store::open(dir.join("lodestar.db"), StoreConfig::default()).unwrap();
    let early = before_cluster.then(|| snapshot(&store, &dir.join("snap.db")));
    let mut coord = Coordinator::open(&mut store, &secrets(), T0).unwrap();
    assert_eq!(join(&mut store, &mut coord, "one"), WorkerId(1));
    let snap = early.unwrap_or_else(|| snapshot(&store, &dir.join("snap.db")));
    assert_eq!(join(&mut store, &mut coord, "two"), WorkerId(2));
    assert_eq!(join(&mut store, &mut coord, "three"), WorkerId(3));
    (store, snap)
}

#[test]
fn a_restored_cluster_issues_past_every_id_the_store_issued() {
    let dir = tempfile::tempdir().unwrap();
    let (store, snap) = issued_three(dir.path(), false);
    assert_eq!(restore_and_join(&store, &snap), WorkerId(4));
}

#[test]
fn a_restored_copy_without_a_cluster_issues_past_every_id_the_store_issued() {
    let dir = tempfile::tempdir().unwrap();
    let (store, snap) = issued_three(dir.path(), true);
    let conn = Connection::open(&snap).unwrap();
    let cluster_rows: i64 = conn
        .query_row(
            "SELECT count(*) FROM settings WHERE key LIKE 'cluster.%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cluster_rows, 0, "the snapshot predates the cluster");
    drop(conn);
    assert_eq!(restore_and_join(&store, &snap), WorkerId(4));
}

#[test]
fn a_restore_of_a_restored_store_whose_cluster_never_ran_keeps_the_floor() {
    let dir = tempfile::tempdir().unwrap();
    let (store, snap) = issued_three(dir.path(), true);
    // A second snapshot, as old, for the next restore.
    let older = dir.path().join("older.db");
    std::fs::copy(&snap, &older).unwrap();
    purge_for_restore(store.connection(), &snap, T0).unwrap();
    drop(store);
    // The restored store runs without its cluster, then is rolled back.
    let restored = Store::open(&snap, StoreConfig::default()).unwrap();
    assert_eq!(restore_and_join(&restored, &older), WorkerId(4));
}

#[test]
fn a_restore_with_a_higher_floor_already_in_the_copy_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let (store, snap) = issued_three(dir.path(), false);
    Connection::open(&snap)
        .unwrap()
        .execute(
            "INSERT INTO settings (key, value) VALUES ('workers.next_floor', 9)",
            [],
        )
        .unwrap();
    assert_eq!(restore_and_join(&store, &snap), WorkerId(9));
}

/// Floors that aren't a worker id, as an integer or not.
const BAD_FLOORS: [&str; 4] = ["-1", "4294967296", "'9'", "9.5"];

fn set_floor(store: &Store, floor: &str) {
    store
        .connection()
        .execute(
            &format!(
                "INSERT INTO settings (key, value) VALUES ('workers.next_floor', {floor})
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value"
            ),
            [],
        )
        .unwrap();
}

#[test]
fn a_floor_that_is_not_a_worker_id_is_refused_when_the_cluster_is_created() {
    for floor in BAD_FLOORS {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        set_floor(&store, floor);
        let err = Coordinator::open(&mut store, &secrets(), T0).unwrap_err();
        assert!(matches!(err, ClusterError::Corrupt(_)), "{floor}: {err:?}");
    }
}

#[test]
fn a_floor_that_is_not_a_worker_id_is_refused_when_a_worker_joins() {
    // The last worker id: the one after it is past the range.
    for floor in BAD_FLOORS.into_iter().chain(["4294967295"]) {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut coord = Coordinator::open(&mut store, &secrets(), T0).unwrap();
        let token = coord.create_join_token(&mut store, "nas", T0).unwrap();
        let token = JoinToken::parse(&token.expose()).unwrap();
        set_floor(&store, floor);
        let key = KeyPair::generate().unwrap().public_key();
        let refused = coord.redeem(&mut store, &token, &key, T0);
        assert!(refused.is_err(), "{floor}");
        let next: String = store.setting_text("cluster.next_worker").unwrap().unwrap();
        assert_eq!(next, "1", "{floor}: nothing issued");
    }
}

#[test]
fn a_restore_counts_a_copys_floor_stored_as_text() {
    let dir = tempfile::tempdir().unwrap();
    let (store, snap) = issued_three(dir.path(), false);
    Connection::open(&snap)
        .unwrap()
        .execute(
            "INSERT INTO settings (key, value) VALUES ('workers.next_floor', '9')",
            [],
        )
        .unwrap();
    assert_eq!(restore_and_join(&store, &snap), WorkerId(9));
}

#[test]
fn a_copys_floor_stored_as_text_is_read_when_the_store_gives_none() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    let snap = snapshot(&store, &dir.path().join("snap.db"));
    Connection::open(&snap)
        .unwrap()
        .execute(
            "INSERT INTO settings (key, value) VALUES ('workers.next_floor', '9')",
            [],
        )
        .unwrap();
    assert_eq!(restore_and_join(&store, &snap), WorkerId(9));
}
