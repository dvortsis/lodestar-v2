//! X-indexer-start-retry: the serving index starts on a store with
//! `reindex_log` work pending (new torrents and re-indexed ones, as after
//! an offline import) while other start-up work holds the store's write
//! lock. Its `reindex_log` record and prune wait for that writer as every
//! other store connection does, without holding indexing back: no
//! "a step failed; trying again" line while the writer is only busy, and
//! the record and the prune land once it lets go. A writer that holds on
//! past the store's busy timeout is still logged, and still retried.
//!
//! Its own test binary: it installs the process's log sink and counts a
//! process-wide log event.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::{LiveConfig, RECORD_PATIENCE, Serving, ServingConfig, parse};
use lodestar_store::reindex_prune::{LIVE, ReindexReaders};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig, Touch, WriteBatch};

/// Torrents the index has before the start.
const OLD: usize = 20;
/// Torrents stored while the server was stopped.
const NEW: usize = 30;
const T: i64 = 1_700_000_000;
const NOW: i64 = 1_700_000_100;

/// The tests count one process-wide event, so they run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

/// The "a step failed; trying again" lines, as the log writes them.
struct Lines(Mutex<Vec<String>>);

impl lodestar_log::Sink for Lines {
    fn record(&self, r: &lodestar_log::Record<'_>) {
        if std::ptr::eq(r.event, &lodestar_search::log_events::INDEXER_RETRY::EVENT) {
            let line = r.text(lodestar_log::Mask::PRIVATE, None);
            self.0.lock().unwrap_or_else(|e| e.into_inner()).push(line);
        }
    }
}

/// The lines logged so far.
fn logged() -> Vec<String> {
    static SINK: OnceLock<&'static Lines> = OnceLock::new();
    let sink = SINK.get_or_init(|| {
        let sink: &'static Lines = Box::leak(Box::new(Lines(Mutex::new(Vec::new()))));
        lodestar_log::set_sink(sink).unwrap();
        sink
    });
    sink.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The failed steps logged since `before` (a count of [`logged`]).
fn since(before: usize) -> Vec<String> {
    logged().split_off(before)
}

fn raw(i: usize) -> Vec<u8> {
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(1000)),
            (b"name".to_vec(), b(&format!("Start.Item.{i}.mkv"))),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 16)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect(),
    ))
}

/// Stores torrents `ids`, found by the DHT.
fn insert(store: &mut Store, ids: std::ops::Range<usize>) {
    let raws: Vec<Vec<u8>> = ids.map(raw).collect();
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&raws)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: T,
            metadata_at: T + 1,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    store.insert(&batch).unwrap();
}

/// `source` sees torrents `ids` again: one `reindex_log` entry each.
fn touch(store: &mut Store, source: &str, ids: std::ops::Range<usize>) {
    let src = store.register_source(source, "1", T).unwrap();
    let touches: Vec<Touch> = ids
        .map(|i| Touch {
            hash: Info::parse(&raw(i)).unwrap().v1.unwrap(),
            sources: 1u64 << src.get(),
            at: T + 30,
            public: false,
        })
        .collect();
    store
        .write(&WriteBatch {
            touches: &touches,
            ..WriteBatch::default()
        })
        .unwrap();
}

fn config() -> ServingConfig {
    ServingConfig {
        live: LiveConfig {
            heap_bytes: 15 << 20,
            poll: Duration::from_millis(20),
            commit_every: Duration::from_millis(50),
            batch: 10,
            ..LiveConfig::default()
        },
        ..ServingConfig::default()
    }
}

/// Waits for `done` with a deadline that only stops a hang.
fn until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "waited {limit:?} for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

const WAIT: Duration = Duration::from_secs(60);

struct Setup {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    root: PathBuf,
    writer: Store,
}

/// An index that followed the store and recorded its watermark, then,
/// with the server stopped, `NEW` more torrents and a source that saw
/// half the old ones again: work the next start has to apply.
fn stopped_with_work_pending() -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let (db, root) = (tmp.path().join("s.db"), tmp.path().join("index"));
    let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
    let dht = writer.register_source("dht", "1", T).unwrap();
    assert_eq!(dht, SourceId::new(0).unwrap());
    insert(&mut writer, 0..OLD);
    let serving = Serving::open_or_rebuild(&root, &db, config()).unwrap();
    let readers = ReindexReaders::open(&db).unwrap();
    until("the first index", WAIT, || {
        serving.index().num_docs() == OLD as u64 && readers.get(LIVE).unwrap().is_some()
    });
    serving.shutdown().unwrap();

    insert(&mut writer, OLD..OLD + NEW);
    touch(&mut writer, "nyaa", 0..OLD / 2);
    assert_eq!(readers.entries().unwrap(), (OLD / 2) as i64);
    Setup {
        _tmp: tmp,
        db,
        root,
        writer,
    }
}

/// Another connection's write transaction, open until [`Held::release`]:
/// start-up work (Insights' first records, say) holding the write lock.
struct Held(Store);

impl Held {
    fn take(db: &Path) -> Held {
        let s = Store::open(db, StoreConfig::default()).unwrap();
        s.connection().execute_batch("BEGIN IMMEDIATE").unwrap();
        Held(s)
    }

    fn release(self) {
        self.0.connection().execute_batch("COMMIT").unwrap();
    }
}

fn hits(serving: &Serving, q: &str) -> usize {
    let index = serving.index();
    index
        .search(&index.query(&parse(q).unwrap(), NOW), 1000)
        .unwrap()
        .hits
        .len()
}

/// What may be logged for a writer held `held`: nothing while it's under
/// [`RECORD_PATIENCE`] (any machine this test runs on drains these few
/// torrents well within it), and at most one busy line per patience for
/// the record and one for the prune on a runner slow enough to pass it.
fn allowed(lines: &[String], held: Duration) {
    let most = 2 * (held.as_millis() / RECORD_PATIENCE.as_millis()) as usize;
    assert!(
        lines.len() <= most && lines.iter().all(|l| l.contains("error=store:busy")),
        "a busy writer held {held:?} is no failed step before {RECORD_PATIENCE:?}: {lines:?}"
    );
}

/// Everything applied, recorded and pruned.
fn caught_up(serving: &Serving, readers: &ReindexReaders, head: i64) -> bool {
    serving.index().num_docs() == (OLD + NEW) as u64
        && hits(serving, "source:nyaa") == OLD / 2
        && readers.get(LIVE).unwrap() == Some(head)
        && readers.entries().unwrap() == 0
}

/// The finding: on the 47M store, each start logged "a step failed;
/// trying again" (`error=store`) 2 to 4 times in its first 30 s. The
/// live indexer's record after a commit, and its prune once idle, waited
/// at most 100 ms for the store's writer and logged a busy writer as a
/// failed step; the record then waited for the next commit, and the prune
/// too. Here the writer holds on until the indexer has drained, recorded
/// (refused) and reached an idle poll (its prune refused), then lets go.
#[test]
fn a_start_while_start_up_work_holds_the_store_logs_no_failed_step() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let s = stopped_with_work_pending();
    let head = s.writer.reindex_head().unwrap();
    let readers = ReindexReaders::open(&s.db).unwrap();
    let before = logged().len();

    let taken = Instant::now();
    let held = Held::take(&s.db);
    let serving = Serving::open_or_rebuild(&s.root, &s.db, config()).unwrap();
    let stats = serving.stats();
    // Published at an idle poll, after the commits' records and the prune
    // were tried: all of it while the writer holds on.
    until("the drain and an idle poll", WAIT, || {
        serving.index().num_docs() == (OLD + NEW) as u64
            && stats.reindex_log.lock().unwrap().is_some()
    });
    assert_eq!(hits(&serving, "source:nyaa"), OLD / 2, "applied while held");
    assert_eq!(
        readers.get(LIVE).unwrap(),
        Some(head - (OLD / 2) as i64),
        "the record waits for the writer"
    );
    assert_eq!(
        readers.entries().unwrap(),
        (OLD / 2) as i64,
        "and so does the prune"
    );
    allowed(&since(before), taken.elapsed());

    // Let go: the owed record and the prune follow at the next idle polls,
    // with no new commit to carry them.
    held.release();
    until("the record and the prune", WAIT, || {
        caught_up(&serving, &readers, head)
    });
    allowed(&since(before), taken.elapsed());
    serving.shutdown().unwrap();
}

/// A writer that holds on past the store's busy timeout is a real
/// failure: logged (kept, not hidden), and the record is tried again
/// until it lands.
#[test]
fn a_writer_held_past_the_busy_timeout_is_logged_and_the_record_still_lands() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let s = stopped_with_work_pending();
    let head = s.writer.reindex_head().unwrap();
    let readers = ReindexReaders::open(&s.db).unwrap();
    let before = logged().len();

    let held = Held::take(&s.db);
    let serving = Serving::open_or_rebuild(&s.root, &s.db, config()).unwrap();
    until("the failed step's line", WAIT, || !since(before).is_empty());
    let line = &since(before)[0];
    assert!(line.contains("error=store:busy"), "{line}");
    // Indexing doesn't wait for the record.
    until("the drain while held", WAIT, || {
        serving.index().num_docs() == (OLD + NEW) as u64
    });
    held.release();
    until("the record and the prune", WAIT, || {
        caught_up(&serving, &readers, head)
    });
    serving.shutdown().unwrap();
}
