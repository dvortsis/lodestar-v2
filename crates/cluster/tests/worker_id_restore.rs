//! Worker ids stay unique across a restore: a store rolled back to a
//! snapshot (`snapshots::purge_for_restore`, which every restore path runs)
//! never issues a worker id the store it replaced had issued, whether or
//! not the snapshot's cluster was set up; and its cluster is the one the
//! store had: who may connect, and who may not.

use std::path::{Path, PathBuf};

use lodestar_cluster::{ClusterError, Coordinator, JoinError, JoinToken, KeyPair, WorkerId};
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

/// Each certificate the cluster of the store at `path` knows: its worker,
/// and whether it's revoked.
fn certificates(path: &Path) -> Vec<(u32, bool)> {
    let mut store = Store::open(path, StoreConfig::default()).unwrap();
    let coord = Coordinator::open(&mut store, &secrets(), T0).unwrap();
    (coord.certificates().iter())
        .map(|c| (c.worker.0, c.revoked))
        .collect()
}

#[test]
fn a_restored_cluster_has_the_certificates_the_store_had() {
    let dir = tempfile::tempdir().unwrap();
    for before_cluster in [false, true] {
        let dir = dir.path().join(before_cluster.to_string());
        std::fs::create_dir(&dir).unwrap();
        let (mut store, snap) = issued_three(&dir, before_cluster);
        let later = snapshot(&store, &dir.join("later.db"));
        let mut coord = Coordinator::open(&mut store, &secrets(), T0).unwrap();
        for worker in [1, 2] {
            assert_eq!(coord.revoke(&mut store, WorkerId(worker)).unwrap(), 1);
        }
        let revoked = coord.revoked_serials();
        let want = [(1, true), (2, true), (3, false)];
        purge_for_restore(store.connection(), &snap, T0).unwrap();
        assert_eq!(certificates(&snap), want, "{before_cluster}");
        // And a restore of the restored store, over a copy from between.
        let mut restored = Store::open(&snap, StoreConfig::default()).unwrap();
        purge_for_restore(restored.connection(), &later, T0).unwrap();
        assert_eq!(certificates(&later), want, "{before_cluster}");
        let again = Coordinator::open(&mut restored, &secrets(), T0).unwrap();
        assert_eq!(again.revoked_serials(), revoked);
        assert_eq!(again.ca_fingerprint(), coord.ca_fingerprint());
    }
}

#[test]
fn a_join_token_used_since_is_used_in_the_restored_cluster() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    let mut coord = Coordinator::open(&mut store, &secrets(), T0).unwrap();
    let token = coord.create_join_token(&mut store, "nas", T0).unwrap();
    let token = JoinToken::parse(&token.expose()).unwrap();
    let snap = snapshot(&store, &dir.path().join("snap.db"));
    let key = KeyPair::generate().unwrap().public_key();
    coord.redeem(&mut store, &token, &key, T0).unwrap();
    purge_for_restore(store.connection(), &snap, T0).unwrap();
    let mut restored = Store::open(&snap, StoreConfig::default()).unwrap();
    let mut coord = Coordinator::open(&mut restored, &secrets(), T0).unwrap();
    let other = KeyPair::generate().unwrap().public_key();
    let again = coord.redeem(&mut restored, &token, &other, T0);
    assert!(matches!(again, Err(JoinError::AlreadyUsed)), "{again:?}");
}

/// A certificate revoked, or a token used, in the copy only stays so.
#[test]
fn what_the_copys_cluster_revoked_stays_revoked() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    let mut coord = Coordinator::open(&mut store, &secrets(), T0).unwrap();
    join(&mut store, &mut coord, "one");
    let token = coord.create_join_token(&mut store, "nas", T0).unwrap();
    let token = JoinToken::parse(&token.expose()).unwrap();
    let copy = snapshot(&store, &dir.path().join("copy.db"));
    let mut later = Store::open(&copy, StoreConfig::default()).unwrap();
    let mut coord = Coordinator::open(&mut later, &secrets(), T0).unwrap();
    assert_eq!(coord.revoke(&mut later, WorkerId(1)).unwrap(), 1);
    let key = KeyPair::generate().unwrap().public_key();
    coord.redeem(&mut later, &token, &key, T0).unwrap();
    drop(later);
    purge_for_restore(store.connection(), &copy, T0).unwrap();
    assert_eq!(certificates(&copy), [(1, true)]);
    let mut restored = Store::open(&copy, StoreConfig::default()).unwrap();
    let mut coord = Coordinator::open(&mut restored, &secrets(), T0).unwrap();
    let again = coord.redeem(&mut restored, &token, &key, T0);
    assert!(matches!(again, Err(JoinError::AlreadyUsed)), "{again:?}");
}

/// A cluster that can't be read isn't put in the copy: a new one opens
/// there, no earlier worker is in it, and its ids go on.
#[test]
fn a_cluster_that_cant_be_read_is_new_after_a_restore() {
    let dir = tempfile::tempdir().unwrap();
    let (store, snap) = issued_three(dir.path(), false);
    let damaged = store.connection().execute(
        "UPDATE settings SET value = x'00' WHERE key = 'cluster.next_worker'",
        [],
    );
    assert_eq!(damaged.unwrap(), 1);
    purge_for_restore(store.connection(), &snap, T0).unwrap();
    assert_eq!(certificates(&snap), []);
    assert_eq!(restore_and_join(&store, &snap), WorkerId(4));
}
