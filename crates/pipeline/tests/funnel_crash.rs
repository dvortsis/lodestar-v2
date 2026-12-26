//! The funnel adds up after a coordinator crash (§19.8,
//! X-funnel-crash-reconcile): on disk at any moment, each key harvested has
//! its end counted, or a row in the saved queue. A crash here is a killed
//! process: the pipeline's runtime is dropped with everything on it.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_cluster::proto::Payload;
use lodestar_cluster::{
    BatchAnswer, Claim, Claimed, InboundSink, LeaseAuthority, StoredKeys, Token, WorkerId,
};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_pipeline::log_events::QUEUE_CHANGES_DROPPED;
use lodestar_pipeline::remote::{Clocks, NoStanding, RemoteSink, SinkParts};
use lodestar_pipeline::wire::filter_snapshot::{SealedRecord, WireKey, WireKeys};
use lodestar_pipeline::wire::{ResultRecord, ResultsBatch};
use lodestar_pipeline::{
    EPOCH_FLOOR_SETTING, Pipeline, PipelineConfig, QUEUE_COUNTED_SETTING, metric,
};
use lodestar_sources::{
    BoxFuture, Consent, Found, Kind, Loss, Manifest, PluginError, PoolConfig, Priority, Risk,
    SourceCtx, SourcePlugin, Stage,
};
use lodestar_store::unverified::{Network, NewUnverified, PurgeCursor};
use lodestar_store::{
    Prepared, RepairCodes, RepairOptions, Repaired, SearchableCodes, SourceId, SourceState, Store,
    StoreConfig,
};

const WAIT: Duration = Duration::from_secs(20);
const W: WorkerId = WorkerId(7);

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !f() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// The store's counts, and the keys its saved queue has.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Disk {
    harvested: i64,
    stored: i64,
    lost: i64,
    late: i64,
    rows: Vec<InfoHash>,
}

impl Disk {
    fn read(db: &Path) -> Disk {
        let s = Store::open_reader(db, StoreConfig::default()).unwrap();
        let cohorts = s.cohorts(i64::MIN, i64::MAX).unwrap();
        let of = |stage: Stage| -> i64 {
            (cohorts.iter().filter(|c| c.stage == stage as u8))
                .map(|c| c.count)
                .sum()
        };
        let late = s.rollup(metric::LATE_RESULTS, i64::MIN, i64::MAX).unwrap();
        let mut rows: Vec<InfoHash> = (s.load_fetch_queue().unwrap().iter())
            .map(|q| q.info_hash)
            .collect();
        rows.sort();
        Disk {
            harvested: of(Stage::Harvested),
            stored: of(Stage::Stored),
            lost: of(Stage::Lost),
            late: late.iter().map(|c| c.value).sum(),
            rows,
        }
    }

    /// §19.8's identity, on the disk alone.
    fn adds_up(&self) -> bool {
        self.harvested == self.stored + self.lost - self.late + self.rows.len() as i64
    }

    /// Harvested, stored, lost, late and rows, which must add up.
    #[track_caller]
    fn is(&self, want: (i64, i64, i64, i64, usize)) {
        assert!(self.adds_up(), "{self:?}");
        let got = (
            self.harvested,
            self.stored,
            self.lost,
            self.late,
            self.rows.len(),
        );
        assert_eq!(got, want, "harvested, stored, lost, late, rows");
    }
}

struct Ahead;
impl Clocks for Ahead {
    fn offset_ms(&self, _: WorkerId) -> i64 {
        0
    }
}

struct Reader(Mutex<Store>);
impl StoredKeys for Reader {
    fn stored(&self, keys: &[InfoHash]) -> Vec<bool> {
        let r = self.0.lock().unwrap();
        keys.iter().map(|k| r.find(k).unwrap().is_some()).collect()
    }
}

/// Counts go out only with a batch: a crash finds what the last one left.
fn config() -> PipelineConfig {
    PipelineConfig {
        remote_workers: true,
        pool: PoolConfig {
            lookup_wait: Duration::from_secs(600),
            ..PoolConfig::default()
        },
        flush_every: Duration::from_secs(3600),
        batch_wait: Duration::from_millis(5),
        ..PipelineConfig::default()
    }
}

/// A store, and the torrents its keys name.
struct Rig {
    dir: tempfile::TempDir,
    db: PathBuf,
    source: SourceId,
    torrents: Vec<Prepared>,
}

impl Rig {
    fn new(keys: usize) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let source = store.register_source("feed", "1", 0).unwrap();
        let torrents = (0..keys)
            .map(|i| {
                let name = format!("Harbour.Light.{i:02}.2026.mkv");
                let raw = format!(
                    "d6:lengthi1073741824e4:name{}:{name}12:piece lengthi1048576e6:pieces20:{}e",
                    name.len(),
                    "\0".repeat(20)
                );
                let info = Info::parse(raw.as_bytes()).unwrap();
                let mut p = (store.preparer().prepare(&info, Some(raw.as_bytes()))).unwrap();
                let files = lodestar_classify::file_infos(
                    &info.files,
                    info.path_encoding,
                    lodestar_classify::payload::Layout::of(&info),
                );
                p.enrichment = Some(lodestar_pipeline::enrich::enrich_infos(&p.name, &files).0);
                p
            })
            .collect();
        Rig {
            dir,
            db,
            source,
            torrents,
        }
    }

    fn key(&self, i: usize) -> InfoHash {
        self.torrents[i].info_hash
    }

    fn store(&self) -> Store {
        Store::open(&self.db, StoreConfig::default()).unwrap()
    }

    /// The recount from the torrents, which the server runs after a crash,
    /// before it starts the pipeline.
    fn repair(&self) -> Repaired {
        let codes = RepairCodes {
            searchable: SearchableCodes {
                stage: Stage::Searchable as u8,
                newly: metric::NEWLY_SEARCHABLE,
                delay: metric::TIME_TO_SEARCHABLE,
            },
            stored_stage: Stage::Stored as u8,
            stored: metric::STORED,
        };
        (self.store())
            .repair_rollups(RepairOptions {
                codes,
                since_hour: 0,
                recount_imported: false,
            })
            .unwrap()
    }

    fn repair_changes_nothing(&self) {
        let before = Disk::read(&self.db);
        let r = self.repair();
        assert_eq!(r.cohorts_stored, 0, "{r:?}");
        assert_eq!(Disk::read(&self.db), before);
    }

    fn set(&self, key: &str, value: i64) {
        self.store().set_setting_i64(key, value).unwrap();
    }

    fn run(&self) -> Run {
        self.run_with(config())
    }

    fn run_with(&self, config: PipelineConfig) -> Run {
        Run::start(&self.db, self.source, config)
    }

    /// Four keys found, the first stored, its end not yet counted.
    fn first_stored(&self) -> (Run, Vec<Token>) {
        let run = self.run();
        let tokens: Vec<Token> = (0..4).map(|i| run.lease(self.key(i))).collect();
        run.store(&self.torrents[0], tokens[0]);
        (run, tokens)
    }
}

struct Run {
    rt: tokio::runtime::Runtime,
    pipeline: Pipeline,
    sink: Arc<RemoteSink>,
    source: SourceId,
    db: PathBuf,
    batch: std::sync::atomic::AtomicU64,
}

impl Run {
    fn start(db: &Path, source: SourceId, config: PipelineConfig) -> Run {
        Run::start_with(db, source, config, vec![])
    }

    fn start_with(
        db: &Path,
        source: SourceId,
        config: PipelineConfig,
        plugins: Vec<Arc<dyn SourcePlugin>>,
    ) -> Run {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let store = Store::open(db, StoreConfig::default()).unwrap();
        let pipeline = (rt.block_on(Pipeline::start(config, store, plugins))).unwrap();
        let reader = || Store::open_reader(db, StoreConfig::default()).unwrap();
        let keys = Arc::new(WireKeys::default());
        keys.set(vec![WireKey::new(1, [7; 32])]);
        let _on = rt.enter();
        let sink = pipeline.monitor().remote().sink(SinkParts {
            preparer: Mutex::new(reader().preparer()),
            standing: Arc::new(NoStanding),
            keys,
            stored: Arc::new(Reader(Mutex::new(reader()))),
            clocks: Arc::new(Ahead),
            hints_allow_private: false,
        });
        drop(_on);
        Run {
            rt,
            pipeline,
            sink,
            source,
            db: db.to_path_buf(),
            batch: 1.into(),
        }
    }

    fn authority(&self) -> Arc<LeaseAuthority> {
        self.pipeline.monitor().lease_authority().clone()
    }

    fn lease(&self, key: InfoHash) -> Token {
        let c = Claim {
            key,
            source: self.source,
            strategy: 3,
            at: now(),
        };
        match self.authority().claim_batch(W, &[c], now(), None, None)[0] {
            BatchAnswer::Claimed {
                claimed: Claimed::Granted(t),
                ..
            } => t,
            other => panic!("{other:?}"),
        }
    }

    /// Hands over the worker's result for `t`.
    fn send(&self, t: &Prepared, token: Token) {
        let batch = self.batch.fetch_add(1, Ordering::Relaxed);
        let record = ResultRecord {
            key: t.info_hash,
            token,
            torrent: t.clone(),
            sources: 0,
            metadata_at: now(),
            action: None,
            rule_version: 0,
            fix: None,
            private_source: false,
            source_adult: false,
        };
        let sealed = SealedRecord::seal(&record, &WireKey::new(1, [7; 32]), W).unwrap();
        let bytes = ResultsBatch {
            batch,
            records: Vec::new(),
        }
        .encode_with(&[sealed])
        .unwrap();
        assert!(self.sink.results(W, Payload { batch, bytes }));
    }

    /// The same, until it's stored and its lease has ended.
    fn store(&self, t: &Prepared, token: Token) {
        self.send(t, token);
        let (key, authority) = (t.info_hash, self.authority());
        let reader = Store::open_reader(&self.db, StoreConfig::default()).unwrap();
        self.rt.block_on(until("the key is stored", || {
            reader.find(&key).unwrap().is_some() && !authority.in_flight(&key)
        }));
        // Its end is counted a moment after its lease ends.
        let done = self.pipeline.writer_stats();
        let stored = || done.stored.load(Ordering::Relaxed) + done.existing.load(Ordering::Relaxed);
        self.rt
            .block_on(until("its end is counted", || stored() > 0));
    }

    fn lose(&self, key: InfoHash, token: Token) {
        let lost = self
            .authority()
            .report(W, &key, token, Some(Loss::NoPeers as u8));
        assert!(lost.is_some());
    }

    fn crash(self) -> Disk {
        self.crash_holding(None)
    }

    /// The crash; `lock` keeps the store from being written until nothing
    /// of the run is left.
    fn crash_holding(self, lock: Option<Store>) -> Disk {
        let Run {
            rt,
            pipeline,
            sink,
            db,
            ..
        } = self;
        drop((pipeline, sink));
        rt.shutdown_timeout(WAIT);
        drop(lock);
        Disk::read(&db)
    }

    fn stop(self) -> Disk {
        let Run {
            rt,
            pipeline,
            sink,
            db,
            ..
        } = self;
        drop(sink);
        drop(rt.block_on(pipeline.shutdown()).unwrap());
        Disk::read(&db)
    }
}

/// Between a commit and its count: the start counts it, once, and gives the
/// key to nobody.
#[test]
fn a_stored_keys_end_is_counted_at_the_next_start() {
    let rig = Rig::new(4);
    let (run, _) = rig.first_stored();
    run.crash().is((4, 0, 0, 0, 4));
    let run = rig.run();
    Disk::read(&rig.db).is((4, 1, 0, 0, 3));
    assert!(!run.authority().in_flight(&rig.key(0)));
    assert_eq!(run.authority().len(), 3);
    // Neither a crash nor a clean stop counts it again.
    run.crash().is((4, 1, 0, 0, 3));
    rig.run().stop().is((4, 1, 0, 0, 3));
    rig.run().stop().is((4, 1, 0, 0, 3));
}

/// Found and stored since the last flush: the crash loses both counts, so
/// the disk still adds up, and the recount that follows a crash adds both,
/// before the next start or after it.
#[test]
fn a_key_found_and_stored_between_flushes_is_counted_once() {
    for repair in [false, true] {
        found_and_stored_between_flushes(repair);
    }
}

fn found_and_stored_between_flushes(repair: bool) {
    let rig = Rig::new(7);
    let (run, tokens) = rig.first_stored();
    let t = run.lease(rig.key(4));
    run.lease(rig.key(5));
    run.store(&rig.torrents[4], t);
    // Its find was flushed: its row counts it.
    run.store(&rig.torrents[1], tokens[1]);
    // Found, lost and found again, then stored.
    let t = run.lease(rig.key(6));
    run.lose(rig.key(6), t);
    let t = run.lease(rig.key(6));
    run.store(&rig.torrents[6], t);
    run.crash().is((4, 0, 0, 0, 4));
    if repair {
        // Cells, of which an hour's turn makes two.
        assert!(rig.repair().cohorts_stored > 0);
        Disk::read(&rig.db).is((6, 4, 0, 0, 2));
    } else {
        rig.run().crash().is((4, 2, 0, 0, 2));
        assert!(rig.repair().cohorts_stored > 0);
    }
    rig.run().crash().is((6, 4, 0, 0, 2));
    rig.repair_changes_nothing();
}

/// A loss that wasn't counted: the key comes back, and ends once.
#[test]
fn an_uncounted_loss_comes_back_and_ends_once() {
    let rig = Rig::new(5);
    let (run, tokens) = rig.first_stored();
    run.lose(rig.key(1), tokens[1]);
    run.crash().is((4, 0, 0, 0, 4));
    let run = rig.run();
    let l = run.authority().get(&rig.key(1)).expect("back");
    assert!(run.authority().lost(&rig.key(1), l.token, 1).is_some());
    // Counted with the next batch, its row gone with it.
    let t = run.lease(rig.key(4));
    run.store(&rig.torrents[4], t);
    let disk = run.crash();
    disk.is((5, 1, 1, 0, 3));
    assert!(!disk.rows.contains(&rig.key(1)));
}

/// A find that wasn't counted is forgotten with its key: found again, it's
/// harvested once.
#[test]
fn an_uncounted_find_is_forgotten_with_its_key() {
    let rig = Rig::new(5);
    let (run, _) = rig.first_stored();
    run.lease(rig.key(4));
    run.crash().is((4, 0, 0, 0, 4));
    let run = rig.run();
    assert!(!run.authority().in_flight(&rig.key(4)));
    run.lease(rig.key(4));
    run.stop().is((5, 1, 0, 0, 4));
}

/// A late result's correction and its key's row come and go with the counts
/// too.
#[test]
fn a_late_result_adds_up_across_a_crash() {
    let rig = Rig::new(5);
    let (run, tokens) = rig.first_stored();
    run.stop().is((4, 1, 0, 0, 3));
    let run = rig.run();
    run.lose(rig.key(1), tokens[1]);
    // Its earlier lease ended as a loss, and this result comes after all.
    run.store(&rig.torrents[1], tokens[1]);
    assert_eq!(
        (run.pipeline.monitor().remote().stats.late).load(Ordering::Relaxed),
        1
    );
    run.crash().is((4, 1, 1, 1, 3));
    rig.run().crash().is((4, 2, 1, 1, 2));
}

/// While the store can't be written nothing is counted, and what's there
/// adds up. Once it can, everything is.
#[test]
fn a_failed_batch_keeps_its_rows_with_its_counts() {
    for crash in [true, false] {
        let rig = Rig::new(6);
        let (run, tokens) = rig.first_stored();
        let lock = rig.store();
        lock.connection().execute_batch("BEGIN IMMEDIATE").unwrap();
        run.lease(rig.key(4));
        run.lose(rig.key(2), tokens[2]);
        run.send(&rig.torrents[1], tokens[1]);
        let stats = run.pipeline.writer_stats();
        (run.rt).block_on(until("the write fails", || {
            stats.errors.load(Ordering::Relaxed) > 0
        }));
        // More happens while the batch waits.
        run.lease(rig.key(5));
        run.lose(rig.key(3), tokens[3]);
        if crash {
            run.crash_holding(Some(lock)).is((4, 0, 0, 0, 4));
            rig.run().stop().is((4, 1, 0, 0, 3));
        } else {
            drop(lock);
            run.stop().is((6, 2, 2, 0, 2));
        }
    }
}

/// The save between flushes says who holds each row and changes nothing
/// else: after it, a crash gives each lease back to its holder.
#[test]
fn the_periodic_save_only_names_holders() {
    let rig = Rig::new(5);
    let run = rig.run_with(PipelineConfig {
        save_queue_every: Duration::from_millis(50),
        ..config()
    });
    let tokens: Vec<Token> = (0..4).map(|i| run.lease(rig.key(i))).collect();
    run.store(&rig.torrents[0], tokens[0]);
    // Found since the last batch: saves come and go, and it gets no row.
    run.lease(rig.key(4));
    let reader = Store::open_reader(&rig.db, StoreConfig::default()).unwrap();
    let writes = || {
        let n = reader.setting_i64("fetch_queue_writes").unwrap();
        n.unwrap_or_default()
    };
    let before = writes();
    run.rt
        .block_on(until("two saves", || writes() >= before + 2));
    let disk = run.crash();
    disk.is((4, 0, 0, 0, 4));
    assert!(disk.rows.contains(&rig.key(0)) && !disk.rows.contains(&rig.key(4)));
    let run = rig.run();
    for (i, token) in tokens.iter().enumerate().skip(1) {
        assert!(run.authority().held(W, &rig.key(i), *token).is_some());
    }
}

/// A verified torrent that promotes an unverified item is counted once
/// across a crash.
#[test]
fn a_promotion_is_counted_once_across_a_crash() {
    let rig = Rig::new(4);
    let claims = lodestar_store::claims::Claims {
        name: Some("Harbour Light".into()),
        ..Default::default()
    };
    (rig.store())
        .put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &rig.key(0).0,
            source: rig.source,
            private_source: false,
            claims: Some(&claims),
            at: now() - 7_200,
        }])
        .unwrap();
    let (run, _) = rig.first_stored();
    let unverified = &run.pipeline.writer_stats().unverified;
    assert_eq!(unverified.promoted.load(Ordering::Relaxed), 1);
    run.crash().is((4, 0, 0, 0, 4));
    rig.run().crash().is((4, 1, 0, 0, 3));
    // Under the item's own hour and source, as while running.
    rig.repair_changes_nothing();
}

/// Results still with the writer at a clean stop are counted once, and
/// leave no row.
#[test]
fn a_clean_stop_leaves_no_row_of_a_key_it_stored() {
    let rig = Rig::new(4);
    let (run, tokens) = rig.first_stored();
    run.send(&rig.torrents[1], tokens[1]);
    run.send(&rig.torrents[2], tokens[2]);
    let disk = run.stop();
    assert!(disk.adds_up(), "{disk:?}");
    let store = rig.store();
    for row in &disk.rows {
        assert!(store.find(row).unwrap().is_none(), "{disk:?}");
    }
    drop(store);
    // The next start finds nothing to count.
    assert_eq!(rig.run().stop(), disk);
}

/// Something else stored the key while its lease was open: the end is
/// counted, as the running pipeline counts a fetch of a stored key.
#[test]
fn a_key_stored_by_another_path_ends_as_stored() {
    let rig = Rig::new(4);
    let (run, _) = rig.first_stored();
    run.crash().is((4, 0, 0, 0, 4));
    // A row as an import leaves it.
    (rig.store())
        .write(&lodestar_store::WriteBatch {
            prepared: &[lodestar_store::PreparedTorrent {
                torrent: &rig.torrents[1],
                discovered_at: now(),
                metadata_at: now(),
                extra_flags: lodestar_store::flags::IMPORTED,
                source: rig.source,
                verified: true,
            }],
            ..Default::default()
        })
        .unwrap();
    rig.run().crash().is((4, 2, 0, 0, 2));
}

/// Stored, then deleted before the restart: the key isn't there, so its
/// lease comes back to end once.
#[test]
fn a_key_deleted_before_the_restart_comes_back() {
    let rig = Rig::new(4);
    let (run, _) = rig.first_stored();
    run.crash().is((4, 0, 0, 0, 4));
    let mut store = rig.store();
    assert_eq!(store.delete_torrents(&[rig.key(0).0]).unwrap().len(), 1);
    drop(store);
    let run = rig.run();
    assert!(run.authority().in_flight(&rig.key(0)));
    run.crash().is((4, 0, 0, 0, 4));
}

/// A source switched off before the restart: its keys end, as the writer
/// ends what's fetched for it.
#[test]
fn a_disabled_sources_keys_end_at_the_start() {
    let rig = Rig::new(4);
    let (run, _) = rig.first_stored();
    run.crash();
    (rig.store())
        .set_source_state(rig.source, SourceState::Disabled)
        .unwrap();
    let run = rig.run();
    assert_eq!(run.authority().len(), 0);
    run.crash().is((4, 1, 3, 0, 0));
}

/// Counts that wait for the next flush while their source is purged go with
/// its others: neither that flush nor a restart brings one back.
#[test]
fn a_purged_sources_waiting_counts_go_with_it() {
    let rig = Rig::new(5);
    let (run, tokens) = rig.first_stored();
    // Found and lost since the last flush.
    run.lease(rig.key(4));
    run.lose(rig.key(1), tokens[1]);
    let mut store = rig.store();
    store.begin_source_purge(rig.source, now()).unwrap();
    let mut cursor = Some(PurgeCursor::START);
    while let Some(c) = cursor {
        cursor = store.purge_source(rig.source, c, 100).unwrap().next;
    }
    store.finish_source_purge(rig.source, now()).unwrap();
    // And one lost after it.
    run.lose(rig.key(2), tokens[2]);
    run.stop().is((0, 0, 0, 0, 0));
    rig.run().stop().is((0, 0, 0, 0, 0));
    rig.repair_changes_nothing();
    for m in [metric::HARVESTED, metric::STORED] {
        let left = rig.store().rollup(m, i64::MIN, i64::MAX).unwrap();
        assert_eq!(left, [], "metric {m}");
    }
}

/// A queue an earlier build kept isn't trusted: its rows' ends may have
/// been counted already, so none is counted. An earlier build that ran in
/// between took an epoch of its own at its start and left the mark alone,
/// whether it then crashed or stopped cleanly, and saved the queue whole.
#[test]
fn an_earlier_builds_queue_counts_nothing() {
    enum Then {
        NoMark,
        OlderCrashed,
        OlderStopped,
    }
    for then in [Then::NoMark, Then::OlderCrashed, Then::OlderStopped] {
        let rig = Rig::new(5);
        let (run, _) = rig.first_stored();
        run.crash();
        let mut store = rig.store();
        let epoch = store.setting_i64(EPOCH_FLOOR_SETTING).unwrap().unwrap();
        assert_eq!(
            store.setting_i64(QUEUE_COUNTED_SETTING).unwrap(),
            Some(epoch)
        );
        match then {
            Then::NoMark => {
                let sql = format!("DELETE FROM settings WHERE key = '{QUEUE_COUNTED_SETTING}'");
                store.connection().execute_batch(&sql).unwrap();
            }
            Then::OlderCrashed => {
                store
                    .set_setting_i64(EPOCH_FLOOR_SETTING, epoch + 1)
                    .unwrap();
            }
            Then::OlderStopped => {
                store
                    .set_setting_i64(EPOCH_FLOOR_SETTING, epoch + 1)
                    .unwrap();
                let queue = store.load_fetch_queue().unwrap();
                store.save_fetch_queue(&queue).unwrap();
            }
        }
        drop(store);
        let run = rig.run();
        let disk = Disk::read(&rig.db);
        assert_eq!((disk.stored, disk.rows.len()), (0, 3));
        // From here on it's this build's: the next crash loses nothing.
        let t = run.lease(rig.key(4));
        run.store(&rig.torrents[4], t);
        let disk = run.crash();
        assert_eq!((disk.harvested, disk.stored, disk.rows.len()), (5, 0, 4));
        let after = rig.run().crash();
        assert_eq!((after.stored, after.rows.len()), (1, 3));
    }
}

/// The start takes the queue over in one transaction: one that fails or
/// crashes inside it leaves counts that add up, and the next counts nothing
/// again. So does a
/// start after one that got that far and no further.
#[test]
fn a_start_that_ends_early_counts_nothing_twice() {
    let rig = Rig::new(4);
    let (run, _) = rig.first_stored();
    run.crash();
    let rt = tokio::runtime::Runtime::new().unwrap();
    for key in [EPOCH_FLOOR_SETTING, QUEUE_COUNTED_SETTING] {
        let store = rig.store();
        (store.connection())
            .execute_batch(&format!(
                "CREATE TEMP TRIGGER refuse BEFORE INSERT ON main.settings WHEN new.key = '{key}'
                     BEGIN SELECT RAISE(ABORT, 'refused'); END;"
            ))
            .unwrap();
        assert!(
            rt.block_on(Pipeline::start(config(), store, vec![]))
                .is_err()
        );
        // Its first step stands on its own: the stored key, counted once.
        Disk::read(&rig.db).is((4, 1, 0, 0, 3));
    }
    // As when the port is taken: the pipeline started, and nothing after.
    for _ in 0..3 {
        rig.run().crash().is((4, 1, 0, 0, 3));
    }
}

/// A copy of the store, a backup's or a restore point's, is of one moment:
/// the queue, the counts and the mark still agree in it, and a restore
/// changes none of them. The store the copy replaces doesn't matter.
#[test]
fn a_restored_copy_adds_up() {
    for restore in [false, true] {
        let rig = Rig::new(5);
        let (run, _) = rig.first_stored();
        let copy = rig.dir.path().join("copy.db");
        // Taken while it runs, between a commit and its count.
        let reader = Store::open_reader(&rig.db, StoreConfig::default()).unwrap();
        (reader.connection())
            .execute("VACUUM INTO ?1", [copy.to_str().unwrap()])
            .unwrap();
        drop(reader);
        run.crash();
        // The store goes on without it.
        let run = rig.run();
        let t = run.lease(rig.key(4));
        run.store(&rig.torrents[4], t);
        run.stop().is((5, 2, 0, 0, 3));
        if restore {
            let live = rig.store();
            let purged =
                lodestar_store::snapshots::purge_for_restore(live.connection(), &copy, now());
            assert!(purged.unwrap().is_some());
        }
        Disk::read(&copy).is((4, 0, 0, 0, 4));
        let run = Run::start(&copy, rig.source, config());
        run.crash().is((4, 1, 0, 0, 3));
        // An epoch raised by hand, as any path that moves one of the three
        // apart would leave it, isn't trusted.
        rig.set(QUEUE_COUNTED_SETTING, 1);
        assert_eq!(rig.run().stop().stored, 2);
    }
}

/// Changes to the saved queue that can't be read stop no start: it goes on
/// from the last save, says so, and counts none of its keys as ended.
#[test]
fn changes_that_cant_be_read_stop_no_start() {
    for damage in [
        "substr(value, 1, 30)",
        "CAST(x'02' || substr(value, 2) AS BLOB)",
    ] {
        for repair in [false, true] {
            let rig = Rig::new(5);
            // Saved with four keys.
            let run = rig.run();
            let tokens: Vec<Token> = (0..4).map(|i| run.lease(rig.key(i))).collect();
            run.store(&rig.torrents[0], tokens[0]);
            run.stop().is((4, 1, 0, 0, 3));
            // One lost and one found since then, and one stored.
            let run = rig.run();
            let token = |i: usize| run.authority().get(&rig.key(i)).unwrap().token;
            run.lease(rig.key(4));
            run.lose(rig.key(1), token(1));
            run.store(&rig.torrents[2], token(2));
            run.crash();
            let sql =
                format!("UPDATE settings SET value = {damage} WHERE key LIKE 'fetch_queue_log:%'");
            assert!(rig.store().connection().execute(&sql, []).unwrap() > 0);
            if repair {
                rig.repair();
            }
            let before = QUEUE_CHANGES_DROPPED::EVENT.count();
            let run = rig.run();
            assert_eq!(QUEUE_CHANGES_DROPPED::EVENT.count(), before + 1);
            // The saved keys, but the one that's stored.
            assert_eq!(run.authority().len(), 2);
            assert!(run.authority().in_flight(&rig.key(3)));
            // From here on, it's counted as ever.
            let kept = run.crash();
            let again = rig.run();
            assert_eq!(QUEUE_CHANGES_DROPPED::EVENT.count(), before + 1);
            assert_eq!(again.crash(), kept);
        }
    }
}

/// A plugin that finds what it's given, and one that notes the keys it's
/// asked to find peers for and never answers.
struct Plugin {
    manifest: Manifest,
    finds: Vec<Found>,
    asked: Arc<Mutex<Vec<InfoHash>>>,
}

impl Plugin {
    fn new(id: &'static str, kinds: &'static [Kind], finds: Vec<Found>) -> Plugin {
        Plugin {
            manifest: Manifest {
                id,
                name: id,
                version: "1",
                kinds,
                networks: &[lodestar_sources::Network::Bt],
                endpoints: &[],
                risk: Risk::Low,
                consent: Consent::None,
                default_priority: Priority::Normal,
                enabled_by_default: true,
                always_adult: false,
                finds_private: false,
            },
            finds,
            asked: Arc::default(),
        }
    }
}

impl SourcePlugin for Plugin {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async move {
            for f in &self.finds {
                let sent = ctx.emitter.emit(f.clone()).await;
                sent.map_err(|_| PluginError("closed".into()))?;
            }
            let Some(mut requests) = ctx.peer_requests.take() else {
                ctx.shutdown.requested().await;
                return Ok(());
            };
            let mut held = Vec::new();
            while let Some(r) = requests.recv().await {
                self.asked.lock().unwrap().push(r.key);
                held.push(r);
            }
            Ok(())
        })
    }
}

/// A private find is still private after a crash, so no peer finder is asked
/// for its key (§18.7): one marked so, and one whose only source finds
/// nothing else.
#[test]
fn a_private_find_stays_private_across_a_crash() {
    let rig = Rig::new(0);
    let [marked, members, public] = [1, 2, 3].map(|n| InfoHash([n; 20]));
    let plugins = |finds: bool| {
        let given = |f: Vec<Found>| if finds { f } else { vec![] };
        let mut private = Found::key(marked, 0);
        private.private_source = true;
        let feed = given(vec![private, Found::key(public, 0)]);
        let mut only_private = Plugin::new(
            "members",
            &[Kind::Discovery],
            given(vec![Found::key(members, 0)]),
        );
        only_private.manifest.finds_private = true;
        let finder = Plugin::new("finder", &[Kind::PeerFinder], vec![]);
        let asked = finder.asked.clone();
        let all: Vec<Arc<dyn SourcePlugin>> = vec![
            Arc::new(Plugin::new("feed", &[Kind::Discovery], feed)),
            Arc::new(only_private),
            Arc::new(finder),
        ];
        (all, asked)
    };
    let start = |finds| {
        let (plugins, asked) = plugins(finds);
        let config = PipelineConfig {
            flush_every: Duration::from_millis(20),
            ..config()
        };
        (Run::start_with(&rig.db, rig.source, config, plugins), asked)
    };
    let (run, _) = start(true);
    let reader = Store::open_reader(&rig.db, StoreConfig::default()).unwrap();
    let rows = || reader.load_fetch_queue().unwrap();
    (run.rt).block_on(until("three rows", || rows().len() == 3));
    run.crash();
    let mut private: Vec<_> = (rows().iter())
        .map(|q| (q.info_hash, q.private_source))
        .collect();
    private.sort_unstable_by_key(|(k, _)| k.0);
    assert_eq!(private, [(marked, true), (members, true), (public, false)]);
    let (run, asked) = start(false);
    assert_eq!(run.authority().len(), 3);
    // The last of the three in the queue's order.
    (run.rt).block_on(until("the public key is asked for", || {
        asked.lock().unwrap().contains(&public)
    }));
    assert_eq!(*asked.lock().unwrap(), [public]);
}
