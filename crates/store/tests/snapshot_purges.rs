//! Source, tier and worker purges reach the store's snapshots and a
//! rollback's copy: a snapshot taken before a purge holds nothing of what
//! it purged once the hourly pass has run, and a restored copy never does.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_store::claims::Claims;
use lodestar_store::snapshots::purge_for_restore;
use lodestar_store::unverified::{Network, NewUnverified, PurgeCursor};
use lodestar_store::{
    Prepared, PreparedTorrent, QueueDelta, QueuedKey, SourceId, SourceState, Store, StoreConfig,
    WriteBatch,
};
use rusqlite::{Connection, params};

const T: i64 = 1_700_000_000;
const DAY: i64 = 86_400;

fn real_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn info_bytes(name: &str) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let e: Vec<(Vec<u8>, OwnedValue)> = vec![
        (b"length".to_vec(), OwnedValue::Int(5)),
        (b"name".to_vec(), b(name.as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(16_384)),
        (b"pieces".to_vec(), b(&[0; 20])),
    ];
    to_vec(&OwnedValue::Dict(e.into_iter().collect()))
}

fn prepared(store: &Store, name: &str) -> Prepared {
    store
        .preparer()
        .prepare(&Info::parse(&info_bytes(name)).unwrap(), None)
        .unwrap()
}

fn store_torrent(store: &mut Store, p: &Prepared, source: SourceId) -> i64 {
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: p,
                discovered_at: T + 10,
                metadata_at: T + 10,
                extra_flags: 0,
                source,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap()
        .prepared[0]
        .id()
}

fn exec(conn: &Connection, sql: &str, p: impl rusqlite::Params) {
    conn.execute(sql, p).unwrap();
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// A snapshot of `store` beside `db`, taken at `at`.
fn snapshot(store: &Store, db: &Path, at: i64) -> PathBuf {
    let path = db.with_file_name("lodestar.pre-v24.db");
    store
        .connection()
        .execute("VACUUM INTO ?1", [path.to_string_lossy()])
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(at as u64))
        .unwrap();
    path
}

fn claims(name: &str) -> Claims {
    Claims {
        name: Some(name.into()),
        ..Claims::default()
    }
}

fn item(key: &[u8; 20], source: SourceId) -> NewUnverified<'_> {
    NewUnverified {
        network: Network::Bt,
        key,
        source,
        private_source: false,
        claims: Some(&ITEM_CLAIMS),
        at: T,
    }
}

static ITEM_CLAIMS: std::sync::LazyLock<Claims> = std::sync::LazyLock::new(|| claims("item-text"));

struct Scene {
    _dir: tempfile::TempDir,
    db: PathBuf,
    store: Store,
    nyaa: SourceId,
    prowlarr: SourceId,
}

/// A store where Nyaa has a record of every kind, Prowlarr some of its
/// own, and the DHT shares a torrent with Nyaa.
fn scene() -> Scene {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let dht = store.register_source("dht", "1", T).unwrap();
    let nyaa = store.register_source("nyaa", "1", T).unwrap();
    let prowlarr = store.register_source("prowlarr", "1", T).unwrap();
    // Torrents: one only Nyaa found, one Nyaa first and then the DHT.
    let alone = prepared(&store, "alone");
    store_torrent(&mut store, &alone, nyaa);
    let shared = prepared(&store, "shared");
    let shared_id = store_torrent(&mut store, &shared, nyaa);
    store_torrent(&mut store, &shared, dht);
    store
        .put_claims(shared_id, nyaa, &claims("nyaa-claim-text"), false)
        .unwrap();
    store
        .put_claims(shared_id, prowlarr, &claims("prowlarr-claim-text"), false)
        .unwrap();
    store.set_plugin_state(nyaa, "cursor", Some(b"42")).unwrap();
    store
        .set_plugin_state(prowlarr, "cursor", Some(b"7"))
        .unwrap();
    // Unverified items: one only Nyaa found, one both found.
    let (k1, k2) = ([0x51u8; 20], [0x52u8; 20]);
    store.put_unverified(&[item(&k1, nyaa)]).unwrap();
    store.put_unverified(&[item(&k2, nyaa)]).unwrap();
    store.put_unverified(&[item(&k2, prowlarr)]).unwrap();
    let queued = |b: u8, source| QueuedKey {
        info_hash: lodestar_metainfo::InfoHash([b; 20]),
        source,
        cohort: 0,
        strategy: 0,
        priority: 0,
        attempts: 0,
        private_source: false,
        held: None,
    };
    store
        .save_fetch_queue(&[queued(0x61, nyaa), queued(0x62, prowlarr)])
        .unwrap();
    let conn = store.connection();
    // Nyaa's import job: a candidate, a private one, and the shared
    // torrent as its unverified import.
    exec(
        conn,
        "INSERT INTO import_sources (id, adapter, dataset, schema_sig) VALUES (1, 'nyaa', x'01', x'01')",
        [],
    );
    exec(
        conn,
        "INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase, control, options,
             created_at, updated_at) VALUES (1, 1, 1, 1, 5, 0, x'', ?1, ?1)",
        [T],
    );
    for (b, privacy) in [(0x71u8, 0), (0x72, 2)] {
        exec(
            conn,
            "INSERT INTO import_candidates (hash, job, name, size, missing, privacy, at)
             VALUES (?1, 1, CAST('candidate-text' AS BLOB), 5, 1, ?2, ?3)",
            params![&[b; 20][..], privacy, T],
        );
    }
    exec(
        conn,
        "INSERT INTO import_membership (torrent_id, job, created) VALUES (?1, 1, 0)",
        [shared_id],
    );
    exec(
        conn,
        "INSERT INTO import_quality (torrent_id, completeness, verification, privacy, repair,
             source_at, imported_at) VALUES (?1, 2, 1, 1, 0, NULL, ?2)",
        params![shared_id, T],
    );
    exec(
        conn,
        "UPDATE torrents SET flags = flags | 32 WHERE id = ?1",
        [shared_id],
    );
    // Insights rows by source.
    for s in [nyaa, prowlarr] {
        exec(
            conn,
            "INSERT INTO cohort_hour (cohort, source, stage, reason, count) VALUES (?1, ?2, 1, 0, 3)",
            params![T / 3600, s.get()],
        );
        exec(
            conn,
            "INSERT INTO rollup_hour (hour, metric, dim, key, value)
             VALUES (?1, 1, ?2, 0, 4), (?1, 16, ?2, 0, 1)",
            params![T / 3600, s.get()],
        );
    }
    Scene {
        _dir: dir,
        db,
        store,
        nyaa,
        prowlarr,
    }
}

fn purge(store: &mut Store, source: SourceId, at: i64) {
    store
        .set_source_state(source, SourceState::Disabled)
        .unwrap();
    store.begin_source_purge(source, at).unwrap();
    let mut cursor = Some(PurgeCursor::START);
    while let Some(c) = cursor {
        cursor = store.purge_source(source, c, 100).unwrap().next;
    }
    store.finish_source_purge(source, at).unwrap();
}

/// What a store file holds of source `source`, by kind: each must be 0.
fn of_source(path: &Path, source: SourceId) -> Vec<(&'static str, i64)> {
    let conn = Connection::open(path).unwrap();
    let (id, bit) = (source.get() as i64, 1i64 << source.get());
    [
        ("claims", format!("SELECT count(*) FROM torrent_claims WHERE source_id = {id}")),
        ("plugin state", format!("SELECT count(*) FROM source_state WHERE source_id = {id}")),
        ("queued keys", format!("SELECT count(*) FROM fetch_queue WHERE source = {id}")),
        ("torrent bits", format!("SELECT count(*) FROM torrents WHERE sources & {bit} != 0")),
        ("first source", format!("SELECT count(*) FROM torrents WHERE first_source = {id}")),
        ("items", format!("SELECT count(*) FROM unverified_items WHERE sources & {bit} != 0")),
        ("item owner", format!("SELECT count(*) FROM unverified_items WHERE source_id = {id}")),
        ("memberships", "SELECT count(*) FROM import_membership WHERE job = 1".into()),
        (
            "candidate text",
            "SELECT count(*) FROM import_candidates WHERE job = 1 AND (name IS NOT NULL OR privacy != 2)"
                .into(),
        ),
        ("imported text", "SELECT count(*) FROM torrents WHERE name = 'shared'".into()),
        ("cohorts", format!("SELECT count(*) FROM cohort_hour WHERE source = {id}")),
        ("rollups", format!("SELECT count(*) FROM rollup_hour WHERE metric = 1 AND dim = {id}")),
        ("late results", format!("SELECT count(*) FROM rollup_hour WHERE metric = 16 AND dim = {id}")),
    ]
    .into_iter()
    .map(|(what, sql)| (what, count(&conn, &sql)))
    .collect()
}

fn assert_none(path: &Path, source: SourceId) {
    for (what, n) in of_source(path, source) {
        assert_eq!(n, 0, "{what}");
    }
}

/// Another source's records, which every purge of Nyaa keeps.
fn assert_others_kept(path: &Path, other: SourceId) {
    let conn = Connection::open(path).unwrap();
    let id = other.get();
    for sql in [
        format!("SELECT count(*) FROM torrent_claims WHERE source_id = {id}"),
        format!("SELECT count(*) FROM source_state WHERE source_id = {id}"),
        format!("SELECT count(*) FROM fetch_queue WHERE source = {id}"),
        format!("SELECT count(*) FROM cohort_hour WHERE source = {id}"),
        format!("SELECT count(*) FROM rollup_hour WHERE metric = 16 AND dim = {id}"),
        "SELECT count(*) FROM import_candidates WHERE job = 1 AND privacy = 2".into(),
        "SELECT count(*) FROM torrents WHERE name != 'alone'".into(),
    ] {
        assert!(count(&conn, &sql) > 0, "{sql}");
    }
}

#[test]
fn a_source_purge_reaches_older_snapshots() {
    let Scene {
        _dir,
        db,
        mut store,
        nyaa,
        prowlarr,
    } = scene();
    let snap = snapshot(&store, &db, T);
    let held = of_source(&snap, nyaa);
    assert!(held.iter().all(|&(_, n)| n > 0), "{held:?}");
    purge(&mut store, nyaa, T + DAY);
    let r = store.purge_snapshots(T + 2 * DAY, i64::MIN);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert_none(&snap, nyaa);
    assert_others_kept(&snap, prowlarr);
    // Done, and marked so: the next pass has nothing of it to do.
    let again = store.purge_snapshots(T + 2 * DAY, i64::MIN);
    assert!(again.purged.is_empty(), "{again:?}");
}

/// The saved queue's changes since its last save are rows of `settings`: no
/// key a purged source found or lost there is left, nor when they can't be
/// read. Another source's stay, unless they can't.
#[test]
fn a_source_purge_reaches_the_queues_changes() {
    let damage = [
        "value",
        "substr(value, 1, 50)",
        "CAST(x'02' || substr(value, 2) AS BLOB)",
    ];
    for damage in damage {
        let mut s = scene();
        let queued = |b: u8, source| QueuedKey {
            info_hash: lodestar_metainfo::InfoHash([b; 20]),
            source,
            cohort: 0,
            strategy: 0,
            priority: 0,
            attempts: 0,
            private_source: false,
            held: None,
        };
        let added = [queued(0x63, s.nyaa), queued(0x64, s.prowlarr)];
        let ended = [(lodestar_metainfo::InfoHash([0x61; 20]), s.nyaa)];
        s.store
            .write(&WriteBatch {
                queue: QueueDelta {
                    ended: &ended,
                    added: &added,
                },
                ..WriteBatch::default()
            })
            .unwrap();
        let sql =
            format!("UPDATE settings SET value = {damage} WHERE key LIKE 'fetch_queue_log:%'");
        assert_eq!(s.store.connection().execute(&sql, []).unwrap(), 1);
        let snap = snapshot(&s.store, &s.db, T);
        let holds = |b: u8| {
            let bytes = std::fs::read(&snap).unwrap();
            bytes.windows(20).any(|w| w == [b; 20])
        };
        assert!(holds(0x61) && holds(0x63), "{damage}");
        purge(&mut s.store, s.nyaa, T + DAY);
        let r = s.store.purge_snapshots(T + 2 * DAY, i64::MIN);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_none(&snap, s.nyaa);
        assert_others_kept(&snap, s.prowlarr);
        assert!(!holds(0x61) && !holds(0x63), "{damage}");
        assert!(holds(0x62));
        assert_eq!(holds(0x64), damage == "value", "{damage}");
    }
}

#[test]
fn a_restored_copy_holds_nothing_of_a_purged_source() {
    let Scene {
        _dir,
        db,
        mut store,
        nyaa,
        prowlarr,
    } = scene();
    let snap = snapshot(&store, &db, T);
    purge(&mut store, nyaa, T + DAY);
    let copy = db.with_file_name("restore.tmp");
    std::fs::copy(&snap, &copy).unwrap();
    purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
    assert_none(&copy, nyaa);
    assert_others_kept(&copy, prowlarr);
}

#[test]
fn a_snapshot_without_its_done_marker_is_purged() {
    let Scene {
        _dir,
        db,
        mut store,
        nyaa,
        ..
    } = scene();
    let snap = snapshot(&store, &db, T);
    purge(&mut store, nyaa, T + DAY);
    // The source's purge recorded in it, but no done marker.
    {
        let conn = Connection::open(&snap).unwrap();
        exec(
            &conn,
            "INSERT INTO settings (key, value) VALUES ('sources.purged.nyaa', ?1)",
            [T + DAY],
        );
        exec(
            &conn,
            "UPDATE sources SET state = 3 WHERE plugin = 'nyaa'",
            [],
        );
    }
    store.purge_snapshots(T + 2 * DAY, i64::MIN);
    assert_none(&snap, nyaa);
}

/// Usenet items, and one BitTorrent item that a tier purge keeps.
fn tier_items(store: &mut Store, source: SourceId) {
    let conn = store.connection();
    for b in 1..=3u8 {
        exec(
            conn,
            "INSERT INTO unverified_items (network, key, sources, source_id, flags, first_at,
                 last_at) VALUES (4, ?1, ?2, ?3, 1, ?4, ?4)",
            params![&[b; 32][..], 1i64 << source.get(), source.get(), T],
        );
    }
}

fn items(path: &Path, network: i64) -> i64 {
    count(
        &Connection::open(path).unwrap(),
        &format!("SELECT count(*) FROM unverified_items WHERE network = {network}"),
    )
}

#[test]
fn a_tier_purge_reaches_older_snapshots() {
    let Scene {
        _dir,
        db,
        mut store,
        prowlarr,
        ..
    } = scene();
    tier_items(&mut store, prowlarr);
    let now = real_now();
    let before = snapshot(&store, &db, now - 2 * DAY);
    let after = db.with_file_name("lodestar.pre-v23.db");
    std::fs::copy(&before, &after).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&after)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs((now + 5 * DAY) as u64))
        .unwrap();
    let mut at = 0;
    loop {
        let step = store.purge_network(Network::Usenet, at, 100).unwrap();
        match step.next {
            Some(n) => at = n,
            None => break,
        }
    }
    store.purge_snapshots(now + 10 * DAY, i64::MIN);
    assert_eq!(items(&before, 4), 0, "taken before: none of the tier's");
    assert!(items(&before, 0) > 0, "other tiers' items stay");
    assert_eq!(items(&after, 4), 3, "taken after: its own");
}

fn worker_rows(path: &Path, worker: i64) -> i64 {
    count(
        &Connection::open(path).unwrap(),
        &format!("SELECT count(*) FROM rollup_hour WHERE metric IN (17, 18) AND dim = {worker}"),
    )
}

/// Insights rows of workers 5 and 6.
fn worker_counts(store: &Store) {
    for w in [5, 6] {
        for metric in [17, 18] {
            exec(
                store.connection(),
                "INSERT INTO rollup_hour (hour, metric, dim, key, value) VALUES (?1, ?2, ?3, 0, 9)",
                params![T / 3600, metric, w],
            );
        }
    }
}

#[test]
fn a_worker_purge_reaches_older_snapshots() {
    let Scene {
        _dir,
        db,
        mut store,
        ..
    } = scene();
    worker_counts(&store);
    let now = real_now();
    let snap = snapshot(&store, &db, now - 2 * DAY);
    store.purge_worker_rollups(5).unwrap();
    store.purge_snapshots(now, i64::MIN);
    assert_eq!(worker_rows(&snap, 5), 0);
    assert_eq!(worker_rows(&snap, 6), 2, "another worker's stay");
}

#[test]
fn a_restored_copy_issues_no_purged_workers_id() {
    let Scene {
        _dir,
        db,
        mut store,
        ..
    } = scene();
    worker_counts(&store);
    exec(
        store.connection(),
        "INSERT INTO settings (key, value) VALUES
             ('cluster.ca.current', 'v1 aa bb'),
             ('cluster.server', 'v1 aa bb 9 cc'),
             ('cluster.next_worker', '3')",
        [],
    );
    let snap = snapshot(&store, &db, real_now() - 2 * DAY);
    store.purge_worker_rollups(5).unwrap();
    let copy = db.with_file_name("restore.tmp");
    std::fs::copy(&snap, &copy).unwrap();
    purge_for_restore(store.connection(), &copy, real_now()).unwrap();
    let conn = Connection::open(&copy).unwrap();
    assert_eq!(worker_rows(&copy, 5), 0);
    let next: String = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'cluster.next_worker'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(next, "6");
}

#[test]
fn a_snapshot_taken_after_a_source_purge_keeps_what_it_holds() {
    let Scene {
        _dir,
        db,
        mut store,
        nyaa,
        ..
    } = scene();
    purge(&mut store, nyaa, T + DAY);
    // Taken well after the purge: what it holds was saved since.
    let snap = snapshot(&store, &db, T + 3 * DAY);
    {
        let conn = Connection::open(&snap).unwrap();
        exec(
            &conn,
            "INSERT INTO source_state (source_id, key, value) VALUES (?1, 'cursor', x'01')",
            [nyaa.get()],
        );
    }
    store.purge_snapshots(T + 4 * DAY, i64::MIN);
    let conn = Connection::open(&snap).unwrap();
    assert_eq!(
        count(
            &conn,
            &format!(
                "SELECT count(*) FROM source_state WHERE source_id = {}",
                nyaa.get()
            )
        ),
        1
    );
}

#[test]
fn a_restored_copy_holds_nothing_of_a_purged_tier_or_worker() {
    let Scene {
        _dir,
        db,
        mut store,
        prowlarr,
        ..
    } = scene();
    tier_items(&mut store, prowlarr);
    worker_counts(&store);
    let snap = snapshot(&store, &db, real_now() - 2 * DAY);
    let mut at = 0;
    while let Some(n) = store.purge_network(Network::Usenet, at, 100).unwrap().next {
        at = n;
    }
    store.purge_worker_rollups(5).unwrap();
    let copy = db.with_file_name("restore.tmp");
    std::fs::copy(&snap, &copy).unwrap();
    purge_for_restore(store.connection(), &copy, real_now()).unwrap();
    assert_eq!(items(&copy, 4), 0);
    assert_eq!(worker_rows(&copy, 5), 0);
    assert_eq!(worker_rows(&copy, 6), 2);
    // The copy carries the records, so a store restored from it goes on
    // purging the other snapshots.
    let conn = Connection::open(&copy).unwrap();
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM settings WHERE key IN ('networks.purged.4', 'workers.purged.5')"
        ),
        2
    );
}

#[test]
fn a_restore_keeps_a_source_purge_that_has_begun() {
    let Scene {
        _dir,
        db,
        mut store,
        nyaa,
        ..
    } = scene();
    store.enable_source(nyaa, Some("CONSENT-RECORD-7")).unwrap();
    let snap = snapshot(&store, &db, T);
    // Begun, not ended.
    store.set_source_state(nyaa, SourceState::Disabled).unwrap();
    store.begin_source_purge(nyaa, T + DAY).unwrap();
    let copy = db.with_file_name("restore.tmp");
    std::fs::copy(&snap, &copy).unwrap();
    purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
    let conn = Connection::open(&copy).unwrap();
    let state: i64 = conn
        .query_row("SELECT state FROM sources WHERE plugin = 'nyaa'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(state, SourceState::Disabled as i64, "off");
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM settings WHERE key = 'sources.purging.nyaa'"
        ),
        1,
        "its purge under way, to run again from the start"
    );
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM settings WHERE CAST(value AS TEXT) LIKE '%CONSENT-RECORD-7%'"
        ),
        0,
        "its consent dropped"
    );
    drop(conn);
    // The restored store refuses to enable it until the purge ends.
    let mut restored = Store::open(&copy, StoreConfig::default()).unwrap();
    assert!(restored.enable_source(nyaa, None).is_err());
}
