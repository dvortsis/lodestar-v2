//! M8-PURGE, part 2: the purge audit's executable half for the purge by
//! worker (WK-12, WK-13), snapshot and migration-snapshot purge and
//! expiry, quarantine expiry and the byte scans (architecture §18.1,
//! §18.9; owner decisions §2.16, §2.17, §2.21).
//! `docs/gates/v1/audits/purge.md` maps each row to a test here, in
//! `purge_audit.rs` (part 1), or to the existing test that proves it.
//!
//! The fixture is part 1's (`support/purge.rs`): one store file, the
//! router over it, and one source of each kind. Part 2 adds what it
//! needs to it: two remote workers' torrents, a quarantined sealed name,
//! and a pre-migration snapshot taken by `VACUUM INTO` under the name
//! the store gives its own.
//!
//! **Byte scans** read the store's own files (the database, its WAL and
//! the snapshot) and count a marker word's occurrences. Only counts and
//! file kinds are reported, never the bytes around them. The WAL is kept
//! from checkpointing on its own (`wal_autocheckpoint = 0` on the store's
//! connection) before the purge runs, and every scan first shows the
//! marker present, so its absence afterwards is the purge's doing, not
//! a checkpoint's.
//!
//! **Time** is the store's parameter: expiry is driven by the `now` each
//! purge takes, and a snapshot's age by its file's modification time. No
//! test sleeps for it.

#[path = "support/purge.rs"]
mod purge;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use axum::Extension;
use lodestar_api::dto::workers::{
    PurgeTorrents, Worker, WorkerList, WorkerPatch, WorkerPurgePreview, WorkerRevoked,
};
use lodestar_api::workers::{
    NewToken, PurgeBegun, PurgeFinished, PurgeStep as WorkerStep, UnattributedStep, WorkersApi,
    WorkersError,
};
use lodestar_store::{Filtered, Held, PreparedTorrent, WriteBatch};
use purge::*;

/// The two remote workers: the one purged, and the one that stays.
const PURGED_WORKER: u32 = 7;
const OTHER_WORKER: u32 = 8;
/// Insights' worker metrics (`BY_WORKER`, `WORKER_LEASES`).
const WORKER_METRICS: [i64; 2] = [17, 18];
const DAY: i64 = 86_400;

mod marks {
    pub const PURGED_WORKER: &str = "Qxworkerpurged";
    pub const OTHER_WORKER: &str = "Qxworkerkept";
    pub const SEALED: &str = "Qxsealedname";
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// How often `marker` occurs in `path`: 0 for a file that isn't there.
/// Any other read error fails the test, so it never counts as absence.
fn occurrences(path: &Path, marker: &str) -> usize {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("reading a store file: {e}"),
    };
    let m = marker.as_bytes();
    bytes.windows(m.len()).filter(|w| *w == m).count()
}

/// `path` with `suffix` added to its file name (`-wal`).
fn side(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// A marker's count in a store file and in its WAL, by file kind.
fn scan(path: &Path, marker: &str) -> [(&'static str, usize); 2] {
    [
        ("database", occurrences(path, marker)),
        ("wal", occurrences(&side(path, "-wal"), marker)),
    ]
}

fn total(counts: [(&'static str, usize); 2]) -> usize {
    counts.iter().map(|(_, n)| n).sum()
}

fn db(f: &Fixture) -> PathBuf {
    f._dir.path().join("lodestar.db")
}

/// The name the store gives the snapshot a migration to the current
/// schema takes, beside the database.
fn snapshot(f: &Fixture) -> PathBuf {
    f._dir.path().join(format!(
        "lodestar.pre-v{}.db",
        lodestar_store::latest_schema_version()
    ))
}

/// Takes a snapshot of the store's current state.
fn take_snapshot(f: &Fixture) -> PathBuf {
    let path = snapshot(f);
    f.store
        .lock()
        .unwrap()
        .connection()
        .execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
    path
}

/// Keeps the WAL from checkpointing on its own from here on.
fn hold_wal(f: &Fixture) {
    f.store
        .lock()
        .unwrap()
        .connection()
        .pragma_update(None, "wal_autocheckpoint", 0)
        .unwrap();
}

/// Where a scan first finds a name: in the WAL, or in the database
/// file after a checkpoint moved it there.
#[derive(Debug, Clone, Copy)]
enum Placed {
    Wal,
    Database,
}

/// Puts the store's pages where `placed` says, and shows `marker` is in
/// that file before the purge.
fn place(f: &Fixture, marker: &str, placed: Placed) {
    if let Placed::Database = placed {
        f.store
            .lock()
            .unwrap()
            .connection()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
    }
    let [(_, database), (_, wal)] = scan(&db(f), marker);
    match placed {
        Placed::Wal => assert!(wal > 0, "in the WAL before: database {database}, wal {wal}"),
        Placed::Database => assert!(
            database > 0,
            "in the database file before: database {database}, wal {wal}"
        ),
    }
}

/// Ids and hashes of the two workers' torrents.
struct Workers {
    purged: Item,
    other: Item,
}

/// A torrent each remote worker prepared, as the writer commits one
/// (`WriteBatch::prepared_by`), each in the user's collection, the
/// saved search's alerts and marked; and Insights rows for each.
fn add_workers(f: &Fixture) -> Workers {
    let mut s = f.store.lock().unwrap();
    let dht = SourceId::new(DHT).unwrap();
    let mut items = Vec::new();
    for (marker, worker) in [
        (marks::PURGED_WORKER, PURGED_WORKER),
        (marks::OTHER_WORKER, OTHER_WORKER),
    ] {
        let raw = metainfo(&format!("{marker}.Item"));
        let info = Info::parse(&raw).unwrap();
        let p = s.preparer().prepare(&info, None).unwrap();
        let id = s
            .write(&WriteBatch {
                prepared: &[PreparedTorrent {
                    torrent: &p,
                    discovered_at: T,
                    metadata_at: T,
                    extra_flags: lodestar_store::flags::REMOTE_UNVERIFIED,
                    source: dht,
                    verified: true,
                }],
                prepared_by: &[worker],
                ..WriteBatch::default()
            })
            .unwrap()
            .prepared[0]
            .id();
        assert_eq!(s.torrent_worker(id).unwrap(), Some(worker));
        items.push(Item {
            id,
            hash: hex(&info.primary_hash().0),
        });
    }
    let ids: Vec<i64> = items.iter().map(|i| i.id).collect();
    s.record_percolation(
        *ids.iter().max().unwrap(),
        &[SearchHits {
            saved_search_id: f.saved_search,
            torrent_ids: &ids,
        }],
        T + 40,
    )
    .unwrap();
    s.add_to_collection(f.collection, &ids, T).unwrap();
    for &id in &ids {
        s.set_user_item(
            id,
            &lodestar_store::UserItemUpdate {
                favourite: Some(true),
                hidden: None,
                labels: None,
                note: None,
            },
            T,
        )
        .unwrap();
    }
    for table in ["rollup_hour", "rollup_day"] {
        let at = if table == "rollup_hour" {
            "hour"
        } else {
            "day"
        };
        for worker in [PURGED_WORKER, OTHER_WORKER] {
            for metric in WORKER_METRICS {
                s.connection()
                    .execute(
                        &format!(
                            "INSERT INTO {table} ({at}, metric, dim, key, value)
                             VALUES (100, ?1, ?2, 0, 5)"
                        ),
                        params(metric, worker),
                    )
                    .unwrap();
            }
        }
    }
    drop(s);
    f.catch_up();
    let other = items.pop().unwrap();
    let purged = items.pop().unwrap();
    Workers { purged, other }
}

fn params(metric: i64, worker: u32) -> [i64; 2] {
    [metric, i64::from(worker)]
}

/// The Insights rows of `worker`'s metrics, hourly and daily.
fn worker_rows(f: &Fixture, worker: u32) -> i64 {
    let s = f.store.lock().unwrap();
    ["rollup_hour", "rollup_day"]
        .iter()
        .map(|t| -> i64 {
            s.connection()
                .query_row(
                    &format!("SELECT count(*) FROM {t} WHERE metric IN (17, 18) AND dim = ?1"),
                    [i64::from(worker)],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .sum()
}

/// The binary's `/workers` purge, as far as these routes ask, over the
/// shared store: the store's own purge by worker (one torrent a step) and
/// its rollup purge. The binary's refusal, revoke and settle wait around
/// these calls are tested in `crates/lodestar/src/cluster/ops.rs`.
struct StoreWorkers {
    store: Arc<Mutex<Store>>,
}

fn off<T: Send + 'static>() -> BoxFuture<'static, Result<T, WorkersError>> {
    Box::pin(async { Err(WorkersError::Off) })
}

fn failed(e: lodestar_store::Error) -> WorkersError {
    WorkersError::Failed(e.to_string())
}

impl WorkersApi for StoreWorkers {
    fn list(&self) -> BoxFuture<'_, Result<WorkerList, WorkersError>> {
        off()
    }
    fn create_token(&self, _: String) -> BoxFuture<'_, Result<NewToken, WorkersError>> {
        off()
    }
    fn drain(&self, _: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        off()
    }
    fn resume(&self, _: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        off()
    }
    fn pause(&self, _: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        off()
    }
    fn revoke(&self, _: u32) -> BoxFuture<'_, Result<WorkerRevoked, WorkersError>> {
        off()
    }
    fn update(&self, _: u32, _: WorkerPatch) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        off()
    }

    fn purge_preview(
        &self,
        id: u32,
        unattributed: bool,
    ) -> BoxFuture<'_, Result<WorkerPurgePreview, WorkersError>> {
        Box::pin(async move {
            let s = self.store.lock().unwrap();
            let t = s.worker_torrents(id).map_err(failed)?;
            let u = if unattributed {
                let u = s.unattributed_remote_torrents().map_err(failed)?;
                Some(PurgeTorrents {
                    torrents: u.torrents,
                    with_claims: u.with_claims,
                })
            } else {
                None
            };
            Ok(WorkerPurgePreview::new(
                id,
                None,
                true,
                PurgeTorrents {
                    torrents: t.torrents,
                    with_claims: t.with_claims,
                },
                t.upgraded,
                u,
            ))
        })
    }

    fn begin_purge(&self, id: u32) -> BoxFuture<'_, Result<PurgeBegun, WorkersError>> {
        Box::pin(async move {
            let t = self
                .store
                .lock()
                .unwrap()
                .worker_torrents(id)
                .map_err(failed)?;
            Ok(PurgeBegun {
                name: None,
                torrents: t.torrents,
            })
        })
    }

    fn purge_step(&self, id: u32) -> BoxFuture<'_, Result<WorkerStep, WorkersError>> {
        Box::pin(async move {
            let step = self
                .store
                .lock()
                .unwrap()
                .purge_worker_step(id, 1)
                .map_err(failed)?;
            Ok(WorkerStep {
                deleted: step.deleted.len() as u64,
                done: step.done,
            })
        })
    }

    fn purge_unattributed_step(
        &self,
        after: i64,
    ) -> BoxFuture<'_, Result<UnattributedStep, WorkersError>> {
        Box::pin(async move {
            let step = self
                .store
                .lock()
                .unwrap()
                .purge_unattributed_remote_step(after, 1)
                .map_err(failed)?;
            Ok(UnattributedStep {
                deleted: step.deleted.len() as u64,
                next: step.next,
            })
        })
    }

    fn finish_purge(&self, id: u32, _: u64) -> BoxFuture<'_, Result<PurgeFinished, WorkersError>> {
        Box::pin(async move {
            let mut s = self.store.lock().unwrap();
            let mut torrents = 0;
            loop {
                let step = s.purge_worker_step(id, 1).map_err(failed)?;
                torrents += step.deleted.len() as u64;
                if step.done {
                    break;
                }
            }
            let insights_rows = s.purge_worker_rollups(id).map_err(failed)?;
            Ok(PurgeFinished {
                torrents,
                insights_rows,
            })
        })
    }
}

/// Part 1's fixture with the workers' routes answered over its store.
fn worker_fixture() -> Fixture {
    let mut f = fixture();
    let api: Arc<dyn WorkersApi> = Arc::new(StoreWorkers {
        store: f.store.clone(),
    });
    f.app = f.app.layer(Extension(api));
    f
}

/// Runs `POST /workers/{id}/purge` to its end and returns the job.
async fn purge_worker(f: &Fixture, c: &Callers, id: u32) -> Value {
    let session = [(header::COOKIE, c.cookie.as_str())];
    let started = f
        .post(
            &format!("/api/v1/workers/{id}/purge"),
            &c.cookie,
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!(started.status, StatusCode::ACCEPTED, "{}", started.text);
    let job = started.json()["id"].as_u64().unwrap();
    let deadline = Instant::now() + DEADLINE;
    loop {
        let j = f.get(&format!("/api/v1/jobs/{job}"), &session).await.json();
        if j["state"] != "running" {
            return j;
        }
        assert!(Instant::now() < deadline, "the purge didn't end: {j}");
        // Polled until the job leaves `running`, within the deadline.
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_worker_purge_leaves_nothing_of_its_own_on_any_surface() {
    for placed in [Placed::Wal, Placed::Database] {
        worker_purge(placed).await;
    }
}

async fn worker_purge(placed: Placed) {
    let f = worker_fixture();
    hold_wal(&f);
    let w = add_workers(&f);
    let c = f.callers().await;
    let hashes = [w.purged.hash.as_str()];
    // Before: a remote worker's find is served on all 6 session surfaces
    // and on none of a key's (§19.4: never a key's while it isn't
    // verified here).
    let before = f.surfaces(&c, marks::PURGED_WORKER, &hashes).await;
    let seen = served(&before, marks::PURGED_WORKER);
    assert_eq!(seen.len(), 6, "{seen:?}");
    assert!(seen.iter().all(|s| s.starts_with("session")), "{seen:?}");
    place(&f, marks::PURGED_WORKER, placed);
    assert_eq!(worker_rows(&f, PURGED_WORKER), 4);

    let session = [(header::COOKIE, c.cookie.as_str())];
    let preview = f
        .get(
            &format!("/api/v1/workers/{PURGED_WORKER}/purge/preview"),
            &session,
        )
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.text);
    assert_eq!(preview.json()["stored"]["torrents"], 1, "{}", preview.text);
    let job = purge_worker(&f, &c, PURGED_WORKER).await;
    assert_eq!(job["state"], "done", "{job}");
    assert_eq!(job["worker_purge"]["stage"], "purged", "{job}");
    assert_eq!(job["worker_purge"]["torrents_deleted_total"], 1, "{job}");
    assert_eq!(job["worker_purge"]["insights_rows_deleted"], 4, "{job}");

    // Its torrent, the user's records on it and its Insights rows go.
    assert_eq!(
        f.count("SELECT count(*) FROM torrents WHERE id = ?1", w.purged.id),
        0
    );
    for table in ["alerts", "collection_items", "user_items", "torrent_worker"] {
        assert_eq!(
            f.count(
                &format!("SELECT count(*) FROM {table} WHERE torrent_id = ?1"),
                w.purged.id
            ),
            0,
            "{table}"
        );
    }
    assert_eq!(worker_rows(&f, PURGED_WORKER), 0);
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let answers = f.surfaces(&c, marks::PURGED_WORKER, &hashes).await;
        assert_gone(&answers, &[marks::PURGED_WORKER], &hashes);
    }
    // Nor is its name left in the database file or its WAL.
    let left = scan(&db(&f), marks::PURGED_WORKER);
    assert_eq!(total(left), 0, "{placed:?}: {left:?}");

    // The other worker's, and every local torrent, stay.
    assert_eq!(worker_rows(&f, OTHER_WORKER), 4);
    assert_eq!(
        f.store.lock().unwrap().torrent_worker(w.other.id).unwrap(),
        Some(OTHER_WORKER)
    );
    let kept = f.surfaces(&c, marks::OTHER_WORKER, &[&w.other.hash]).await;
    assert_eq!(served(&kept, marks::OTHER_WORKER).len(), 6);
    for m in [
        mark::DHT_ONLY,
        mark::FEED_ONLY,
        mark::SHARED,
        mark::IMPORT_ONLY,
    ] {
        let a = f.surfaces(&c, m, &[]).await;
        assert_eq!(served(&a, m).len(), SURFACES - 4, "{m}");
    }
}

#[tokio::test]
async fn a_source_purge_leaves_no_name_in_the_database_file() {
    for placed in [Placed::Wal, Placed::Database] {
        let f = fixture();
        hold_wal(&f);
        let c = f.callers().await;
        place(&f, mark::FEED_ONLY, placed);
        f.purge(&c, FEED).await;
        let after = scan(&db(&f), mark::FEED_ONLY);
        assert_eq!(total(after), 0, "{placed:?}: {after:?}");
    }
}

/// A hybrid torrent's info dict: its bytes and its two swarm hashes.
fn hybrid(name: &str) -> (Vec<u8>, [u8; 20], [u8; 20]) {
    use lodestar_bencode::{OwnedValue, to_vec};
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let dict = |e: Vec<(&[u8], OwnedValue)>| {
        OwnedValue::Dict(e.into_iter().map(|(k, v)| (k.to_vec(), v)).collect())
    };
    let file = dict(vec![(
        b"",
        dict(vec![
            (b"length", OwnedValue::Int(5)),
            (b"pieces root", b(&[5; 32])),
        ]),
    )]);
    let raw = to_vec(&dict(vec![
        (b"file tree", dict(vec![(name.as_bytes(), file)])),
        (b"length", OwnedValue::Int(5)),
        (b"meta version", OwnedValue::Int(2)),
        (b"name", b(name.as_bytes())),
        (b"piece length", OwnedValue::Int(16_384)),
        (b"pieces", b(&[0; 20])),
    ]));
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    let hashes: Vec<[u8; 20]> = info.swarm_hashes().map(|h| h.0).collect();
    (raw, hashes[0], hashes[1])
}

/// How often any of `markers` occurs in the file `path` and its WAL.
fn found(path: &Path, markers: &[Vec<u8>]) -> usize {
    [path.to_path_buf(), side(path, "-wal")]
        .iter()
        .map(|p| {
            let bytes = match std::fs::read(p) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => panic!("reading a store file: {e}"),
            };
            bytes
                .windows(20)
                .filter(|w| markers.iter().any(|m| m == w))
                .count()
        })
        .sum()
}

/// A hybrid torrent only the purged source found leaves neither of its
/// hashes, nor a record of the two together, in the database file, its WAL
/// or a snapshot. One that's held keeps its record, and a hold under one
/// hash still reaches the other.
#[tokio::test]
async fn a_source_purge_leaves_no_record_of_a_hybrids_hashes() {
    let f = fixture();
    let feed = SourceId::new(FEED).unwrap();
    let (raw, v1, v2) = hybrid("Qxhybridpurged");
    let (kept_raw, kept_v1, kept_v2) = hybrid("Qxhybridheld");
    let mut markers = vec![v1.to_vec(), v2.to_vec()];
    {
        let mut s = f.store.lock().unwrap();
        for raw in [&raw, &kept_raw] {
            let info = lodestar_metainfo::Info::parse(raw).unwrap();
            s.insert(&[NewTorrent {
                info: &info,
                raw_info: Some(raw),
                discovered_at: T,
                metadata_at: T,
                extra_flags: 0,
                source: feed,
            }])
            .unwrap();
        }
        for h in [v1, v2] {
            let k = |sql: &str| -> Vec<u8> {
                s.connection()
                    .query_row(sql, [&h[..]], |r| r.get(0))
                    .unwrap()
            };
            markers.push(k("SELECT pair_k(?1)"));
            markers.push(k("SELECT sealed FROM swarm_pair_keys WHERE k = pair_k(?1)"));
        }
        s.floor_hashes(&[kept_v1], 1, T).unwrap();
    }
    let snap = take_snapshot(&f);
    for m in &markers {
        let one = std::slice::from_ref(m);
        assert!(
            found(&db(&f), one) > 0 && found(&snap, one) > 0,
            "there before"
        );
    }
    let start = now();
    let mut s = f.store.lock().unwrap();
    s.begin_source_purge(feed, start).unwrap();
    let mut cursor = Some(PurgeCursor::START);
    while let Some(from) = cursor {
        cursor = s.purge_source(feed, from, 2).unwrap().next;
    }
    s.finish_source_purge(feed, start).unwrap();
    // Past the margin in which a backup could still be written, so the
    // journal lets go of what the pass has seen to.
    let report = s.purge_snapshots(start + 1_200, i64::MIN);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    s.purge_filter(start, i64::MIN).unwrap();
    assert_eq!(found(&db(&f), &markers), 0);
    // The snapshot's own deletion journal lets go of them a pass after the
    // live store's.
    let report = s.purge_snapshots(start + 1_201, i64::MIN);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(found(&snap, &markers), 0);
    assert_eq!(s.swarm_partners(&[kept_v1]).unwrap(), [kept_v2]);
    assert_eq!(s.held_among(&[kept_v2]).unwrap(), [true]);
    let c = lodestar_store::rusqlite::Connection::open(&snap).unwrap();
    let left: i64 = c
        .query_row("SELECT count(*) FROM swarm_pair_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 2, "the held one's");
}

/// The snapshot a migration takes before a source purge, after the
/// snapshot purge's pass, holds none of the torrents the purge deleted.
#[tokio::test]
async fn a_snapshot_loses_what_a_source_purge_deleted() {
    let f = fixture();
    let snap = take_snapshot(&f);
    let consent = mark::consent("nyaa");
    for m in [mark::FEED_ONLY, consent.as_str()] {
        assert!(occurrences(&snap, m) > 0, "{m} in the snapshot before");
    }
    let start = now();
    {
        let mut s = f.store.lock().unwrap();
        let feed = SourceId::new(FEED).unwrap();
        s.begin_source_purge(feed, start).unwrap();
        let mut cursor = Some(PurgeCursor::START);
        while let Some(from) = cursor {
            cursor = s.purge_source(feed, from, 2).unwrap().next;
        }
        s.finish_source_purge(feed, start).unwrap();
        let report = s.purge_snapshots(start + 60, i64::MIN);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.purged, std::slice::from_ref(&snap));
    }
    for m in [mark::FEED_ONLY, consent.as_str()] {
        let left = scan(&snap, m);
        assert_eq!(total(left), 0, "{left:?}");
    }
    let c = lodestar_store::rusqlite::Connection::open(&snap).unwrap();
    let rows: i64 = c
        .query_row(
            "SELECT count(*) FROM torrents WHERE id = ?1",
            [f.feed_only.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0);
    for m in [mark::DHT_ONLY, mark::SHARED, mark::IMPORT_ONLY] {
        assert!(
            occurrences(&snap, m) > 0,
            "the snapshot is intact after the pass"
        );
    }
}

/// A snapshot is kept through the 90-day rollback window and deleted
/// once it's past it (owner decisions §2.21), going by its file's time.
#[tokio::test]
async fn a_snapshot_is_deleted_once_past_ninety_days() {
    let f = fixture();
    let snap = take_snapshot(&f);
    let at = now();
    let age = |secs: i64| {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs((at - secs) as u64);
        std::fs::File::options()
            .write(true)
            .open(&snap)
            .unwrap()
            .set_modified(t)
            .unwrap();
    };
    let pass = |f: &Fixture| f.store.lock().unwrap().purge_snapshots(at, i64::MIN);
    age(90 * DAY - 60);
    let r = pass(&f);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert!(snap.exists(), "kept inside the window");
    age(90 * DAY + 60);
    let r = pass(&f);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert!(!snap.exists(), "deleted past the window");
}

/// A quarantined torrent's sealed name is kept until its expiry (the
/// pipeline sets it 30 days on, owner decisions §2.16), then goes from
/// the database, its WAL and a snapshot taken while it was held; the
/// hash stays refused as a tombstone of hash and rule.
#[tokio::test]
async fn a_sealed_name_goes_when_its_quarantine_ends() {
    let f = fixture();
    hold_wal(&f);
    let hash = [0x7e; 20];
    let at = now();
    let ends = at + 30 * DAY;
    let sealed = format!("{} Item", marks::SEALED);
    f.store
        .lock()
        .unwrap()
        .write(&WriteBatch {
            filtered: &[Filtered {
                hashes: &[hash],
                rule: "qx-rule",
                action: 3,
                held: Some(Held::Quarantine),
                sealed: Some(sealed.as_bytes()),
                evidence: &[2, 0],
                at,
                expires_at: ends,
                adult_hold: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    let snap = take_snapshot(&f);
    assert!(total(scan(&db(&f), marks::SEALED)) > 0);
    assert!(occurrences(&snap, marks::SEALED) > 0);

    let mut s = f.store.lock().unwrap();
    // A second short of its end, it's held, name and all.
    s.purge_filter(ends - 1, i64::MIN).unwrap();
    assert!(s.quarantine_row(&hash).unwrap().is_some());
    assert!(total(scan(&db(&f), marks::SEALED)) > 0);
    // At its end, the name goes and the hash stays refused.
    s.purge_filter(ends, i64::MIN).unwrap();
    assert!(s.quarantine_row(&hash).unwrap().is_none());
    let tomb = s.tombstone_row(&hash).unwrap();
    assert!(tomb.is_some(), "the hash stays refused");
    let left = scan(&db(&f), marks::SEALED);
    assert_eq!(total(left), 0, "{left:?}");
    // The snapshot purge's pass does the same to the snapshot.
    let r = s.purge_snapshots(ends, i64::MIN);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert!(snap.exists(), "purged, not deleted");
    assert_eq!(r.purged, std::slice::from_ref(&snap));
    assert_eq!(occurrences(&snap, marks::SEALED), 0);
    assert!(!side(&snap, "-wal").exists());
}

/// Every connection the store opens zeroes what it deletes (owner
/// decisions §2.17): the writer, the user-data connection and the
/// routes' reader.
#[test]
fn every_store_connection_kind_has_secure_delete_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let writer = Store::open(&db, StoreConfig::default()).unwrap();
    let second = Store::open(&db, StoreConfig::default()).unwrap();
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let memory = Store::open_in_memory(StoreConfig::default()).unwrap();
    for (what, s) in [
        ("writer", &writer),
        ("user data", &second),
        ("reader", &reader),
        ("in memory", &memory),
    ] {
        let on: i64 = s
            .connection()
            .pragma_query_value(None, "secure_delete", |r| r.get(0))
            .unwrap();
        assert_eq!(on, 1, "{what}");
    }
}
