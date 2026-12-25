//! `hash:` and `sig:<info hash>` through the store (v10, X-index-bytes):
//! what each finds, when it's looked up, and what a failed look-up does.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::hashes::{Hash, HashIds, Resolved, StoreHashes};
use lodestar_search::{
    CancelToken, Due, Error, FacetParams, Indexer, Lease, PercolateLimits, Percolation,
    SearchIndex, Sort, Start, facets, parse, percolate, percolate_one,
};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig};

const NOW: i64 = 1_700_000_100;
const HEAP: usize = 15 << 20;

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn b(s: &str) -> OwnedValue {
    OwnedValue::Bytes(s.as_bytes().to_vec())
}

/// A v1 torrent called `name` with one file of `size` bytes.
fn raw(name: &str, size: i64) -> Vec<u8> {
    to_vec(&d(vec![
        ("length", OwnedValue::Int(size)),
        ("name", b(name)),
        ("piece length", OwnedValue::Int(1 << 16)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

fn hash_of(raw: &[u8]) -> Hash {
    Info::parse(raw).unwrap().v1.unwrap().0
}

fn hex(h: &Hash) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn insert(store: &mut Store, raws: &[Vec<u8>]) {
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(raws)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_001,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    store.insert(&batch).unwrap();
}

/// Gives torrent `id` a v2 hash whose first 20 bytes are `short`.
fn set_v2(store: &Store, id: i64, short: &Hash) {
    let mut v2 = [7u8; 32];
    v2[..20].copy_from_slice(short);
    store
        .connection()
        .execute(
            "UPDATE torrents SET info_hash_v2 = ?2 WHERE id = ?1",
            lodestar_store::rusqlite::params![id, &v2[..]],
        )
        .unwrap();
}

/// Counts the look-ups made, and fails them while told to.
struct Watched {
    inner: Arc<dyn HashIds>,
    lookups: AtomicUsize,
    fail: AtomicBool,
}

impl HashIds for Watched {
    fn ids(&self, hashes: &[Hash], cancel: &CancelToken) -> lodestar_search::Result<Resolved> {
        self.lookups.fetch_add(1, Ordering::Relaxed);
        if self.fail.load(Ordering::Relaxed) {
            return Err(Error::Store(lodestar_store::Error::Invalid("injected")));
        }
        self.inner.ids(hashes, cancel)
    }
}

/// A store file, an index that follows it, and the look-ups it makes.
struct World {
    _dir: tempfile::TempDir,
    store: Store,
    index: Arc<SearchIndex>,
    writer: Indexer,
    ids: Arc<Watched>,
}

impl World {
    fn new(raws: &[Vec<u8>]) -> World {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        insert(&mut store, raws);
        let ids = Arc::new(Watched {
            inner: Arc::new(StoreHashes::open(&db, StoreConfig::default()).unwrap()),
            lookups: AtomicUsize::new(0),
            fail: AtomicBool::new(false),
        });
        let index = SearchIndex::in_memory().unwrap().with_hash_ids(ids.clone());
        let writer = index.writer(HEAP).unwrap();
        let mut w = World {
            _dir: dir,
            store,
            index: Arc::new(index),
            writer,
            ids,
        };
        w.catch_up();
        w
    }

    fn catch_up(&mut self) {
        while self.writer.catch_up(&mut self.store, 1000).unwrap() > 0 {}
        self.writer.commit().unwrap();
        self.index.refresh().unwrap();
    }

    fn add(&mut self, raws: &[Vec<u8>]) {
        insert(&mut self.store, raws);
        self.catch_up();
    }

    fn try_find(&self, q: &str) -> lodestar_search::Result<Vec<u64>> {
        let node = parse(q).unwrap();
        let q = self
            .index
            .query_cancelled(&node, NOW, 0, &CancelToken::new())?;
        let mut ids: Vec<u64> = self
            .index
            .search(&q, 100)?
            .hits
            .iter()
            .map(|h| h.id)
            .collect();
        ids.sort_unstable();
        Ok(ids)
    }

    fn find(&self, q: &str) -> Vec<u64> {
        self.try_find(q).unwrap()
    }

    /// One percolation of `q` from `watermark`.
    fn percolate(&self, q: &str, watermark: i64, count_only: bool) -> Percolation {
        let node = parse(q).unwrap();
        let due = [Due {
            id: 1,
            watermark,
            query: &node,
            utc_offset: 0,
            count_only,
            stems: false,
            stoppable: count_only,
            hold_unresolved: true,
        }];
        let limits = PercolateLimits {
            keep: 100,
            max_range: 1000,
        };
        let cancel = CancelToken::new();
        percolate(&self.index, &due, i64::MAX, limits, NOW, &cancel).unwrap()
    }
}

fn raws(n: usize) -> Vec<Vec<u8>> {
    // Two payloads, by turns.
    (0..n)
        .map(|i| raw(&format!("item {i}.mkv"), 1_000_000 + (i as i64 % 2)))
        .collect()
}

#[test]
fn a_hash_finds_every_torrent_stored_under_it() {
    let raws = raws(6);
    let h: Vec<Hash> = raws.iter().map(|r| hash_of(r)).collect();
    let mut w = World::new(&raws);
    // 3 has a v2 hash of its own; 5's truncated v2 hash is 1's own hash.
    let v2 = [0xc3; 20];
    set_v2(&w.store, 3, &v2);
    set_v2(&w.store, 5, &h[0]);
    let unknown = hex(&[0xee; 20]);
    let q = |h: &Hash| format!("hash:{}", hex(h));
    assert_eq!(w.find(&q(&h[1])), [2]);
    assert_eq!(
        w.find(&q(&h[1]).to_uppercase().replace("HASH", "hash")),
        [2]
    );
    assert_eq!(w.find(&hex(&h[1])), [2], "bare");
    let magnet = format!("magnet:?xt=urn:btih:{}&dn=x", hex(&h[1]));
    assert_eq!(w.find(&magnet), [2]);
    assert_eq!(w.find(&q(&h[2])), [3], "by its v1 hash");
    assert_eq!(w.find(&q(&v2)), [3], "by its truncated v2 hash");
    assert_eq!(w.find(&q(&h[0])), [1, 5], "both that share it");
    assert_eq!(w.find(&format!("hash:{unknown}")), [] as [u64; 0]);
    assert_eq!(w.find(&format!("-hash:{unknown}")), [1, 2, 3, 4, 5, 6]);
    assert_eq!(w.find(&format!("item -{}", q(&h[0]))), [2, 3, 4, 6]);
    let any = format!("{} | {} | hash:{unknown}", q(&h[3]), q(&v2));
    assert_eq!(w.find(&any), [3, 4]);
    assert_eq!(w.find(&format!("{} {}", q(&h[3]), q(&v2))), [] as [u64; 0]);
    // The same payload as a torrent, by either of its hashes; torrents
    // 1, 3 and 5 share one.
    for reference in [&h[2], &v2, &h[0]] {
        assert_eq!(w.find(&format!("sig:{}", hex(reference))), [1, 3, 5]);
    }
    assert_eq!(w.find(&format!("sig:{unknown}")), [] as [u64; 0]);
    assert_eq!(w.find(&format!("item -sig:{}", hex(&h[1]))), [1, 3, 5]);
    // Not served while it waits to be judged: as if not stored, before the
    // index drops it too, and its payload isn't given away.
    let pending = |on: bool| {
        let sql = if on {
            "UPDATE torrents SET flags = flags | ?1 WHERE id = 4"
        } else {
            "UPDATE torrents SET flags = flags & ~?1 WHERE id = 4"
        };
        w.store
            .connection()
            .execute(sql, [lodestar_store::flags::LIST_PENDING])
            .unwrap();
    };
    pending(true);
    assert_eq!(w.find(&q(&h[3])), [] as [u64; 0]);
    assert_eq!(w.find(&format!("sig:{}", hex(&h[3]))), [] as [u64; 0]);
    pending(false);
    assert_eq!(w.find(&q(&h[3])), [4]);
    // Deleted from the store: gone, whether or not the index caught up.
    w.store.delete_torrents(&[h[1]]).unwrap();
    assert_eq!(w.find(&q(&h[1])), [] as [u64; 0]);
    w.catch_up();
    assert_eq!(w.find(&q(&h[1])), [] as [u64; 0]);
}

/// Integrations send many hashes at once: one look-up answers them all,
/// `sig:` references included, and a query without one makes none.
#[test]
fn one_look_up_answers_every_hash_in_a_query() {
    let raws = raws(45);
    let w = World::new(&raws);
    let lookups = || w.ids.lookups.swap(0, Ordering::Relaxed);
    assert_eq!(w.find("item").len(), 45);
    assert_eq!(lookups(), 0);
    let many: Vec<String> = raws[..40]
        .iter()
        .map(|r| format!("hash:{}", hex(&hash_of(r))))
        .collect();
    // As the API's own JSON queries are: the text form caps their length.
    let node = lodestar_search::Node::Or {
        of: many.iter().map(|q| parse(q).unwrap()).collect(),
    };
    let q = w.index.query(&node, NOW);
    assert_eq!(w.index.search(&q, 100).unwrap().total, 40);
    assert_eq!(lookups(), 1);
    let mixed = format!("({} | {}) -sig:{}", many[0], many[1], &many[1][5..]);
    assert_eq!(w.find(&mixed), [1]);
    assert_eq!(lookups(), 1);
}

/// Everything that runs a kept query compiles it afresh, so a hash that
/// isn't stored yet is found once it is: a search, an alert, a live
/// count and a promoted torrent's own pass.
#[test]
fn a_hash_stored_later_is_found_by_the_next_run() {
    let mut w = World::new(&raws(3));
    let late = raw("late.mkv", 5);
    let q = format!("hash:{}", hex(&hash_of(&late)));
    assert_eq!(w.find(&q), [] as [u64; 0]);
    let first = w.percolate(&q, 0, false);
    assert_eq!((first.matched[0].through, first.matched[0].count), (3, 0));
    assert_eq!(w.percolate(&q, 0, true).matched[0].count, 0);

    w.add(&[late]);
    assert_eq!(w.find(&q), [4]);
    let next = w.percolate(&q, first.matched[0].through, false);
    assert_eq!(next.matched[0].torrent_ids, [4]);
    assert_eq!(w.percolate(&q, 3, true).matched[0].count, 1);
    let node = parse(&q).unwrap();
    let due = [Due {
        id: 1,
        watermark: i64::MAX,
        query: &node,
        utc_offset: 0,
        count_only: false,
        stems: false,
        stoppable: false,
        hold_unresolved: false,
    }];
    let one = || percolate_one(&w.index, &due, 4, NOW, &CancelToken::new());
    // A failed look-up fails the whole pass: its caller keeps the torrent.
    w.ids.fail.store(true, Ordering::Relaxed);
    assert!(matches!(one(), Err(Error::Store(_))));
    w.ids.fail.store(false, Ordering::Relaxed);
    assert_eq!(one().unwrap().matched[0].torrent_ids, [4]);
}

/// A failed look-up is never "no match": a search returns the error, and
/// an alert keeps its watermark, so it arrives once the store reads
/// again, and once only.
#[test]
fn a_failed_look_up_is_an_error_and_loses_no_alert() {
    let raws = raws(4);
    let w = World::new(&raws);
    let q = format!("hash:{}", hex(&hash_of(&raws[2])));
    for count_only in [false, true] {
        w.ids.fail.store(true, Ordering::Relaxed);
        assert!(matches!(w.try_find(&q), Err(Error::Store(_))));
        assert!(matches!(
            w.try_find(&format!("item -{q}")),
            Err(Error::Store(_))
        ));
        let failed = w.percolate(&q, 0, count_only);
        assert_eq!(failed.failed, [1]);
        assert!(failed.matched.is_empty(), "its watermark stays");

        w.ids.fail.store(false, Ordering::Relaxed);
        let run = w.percolate(&q, 0, count_only);
        assert!(run.failed.is_empty());
        assert_eq!((run.matched[0].count, run.matched[0].through), (1, 4));
        let again = w.percolate(&q, run.matched[0].through, count_only);
        assert!(again.matched.is_empty(), "nothing new: {again:?}");
    }
    // An index with no store to ask can't answer either.
    let alone = SearchIndex::in_memory().unwrap();
    let node = parse(&q).unwrap();
    let compiled = alone.query_cancelled(&node, NOW, 0, &CancelToken::new());
    assert!(matches!(compiled, Err(Error::NoHashes)));
}

/// The segment cache keys on what a hash named when it was looked up: one
/// that names a second torrent later isn't answered from the first.
#[test]
fn a_hash_that_gains_a_torrent_isnt_answered_from_the_cache() {
    let raws = raws(4);
    let w = World::new(&raws);
    let shared = hash_of(&raws[0]);
    let node = parse(&format!("hash:{}", hex(&shared))).unwrap();
    let by_size = Sort::Size { desc: true };
    let sorted = || {
        let q = w.index.query(&node, NOW);
        let page = w.index.search_page(&q, by_size, 10, 0).unwrap();
        let ids: BTreeSet<u64> = page.hits.iter().map(|h| h.id).collect();
        (ids, page.total)
    };
    assert_eq!(sorted(), (BTreeSet::from([1]), 1));
    assert_eq!(sorted(), (BTreeSet::from([1]), 1), "from the cache");
    // The same segments, so the first answer is still cached.
    set_v2(&w.store, 3, &shared);
    assert_eq!(sorted(), (BTreeSet::from([1, 3]), 2));
}

/// A lease's pages, facets and removal counts all read what its hashes
/// named when it was taken, whatever is stored or deleted since.
#[test]
fn a_lease_never_mixes_two_answers() {
    let raws = raws(8);
    let mut w = World::new(&raws);
    let h: Vec<String> = raws.iter().map(|r| hex(&hash_of(r))).collect();
    let late = raw("late.mkv", 5);
    let q = format!(
        "(hash:{} | hash:{} | hash:{} | hash:{}) ext:mkv",
        h[0],
        h[1],
        h[2],
        hex(&hash_of(&late))
    );
    let node = parse(&q).unwrap();
    let cancel = CancelToken::new();
    let sort = Sort::Discovered { desc: true };
    let take = |w: &World| Lease::new(w.index.clone(), &node, NOW, sort, &cancel).unwrap();
    let lease = take(&w);
    let first = lease.page(Start::Offset(0), 2, &cancel).unwrap();
    // One of the three goes, the fourth arrives, and another torrent
    // comes to share the first's hash.
    w.store.delete_torrents(&[hash_of(&raws[1])]).unwrap();
    set_v2(&w.store, 6, &hash_of(&raws[0]));
    w.add(&[late]);
    w.ids.lookups.store(0, Ordering::Relaxed);
    let next = first.next.expect("a second page");
    let second = lease.page(Start::After(next), 2, &cancel).unwrap();
    let mut seen: Vec<u64> = first
        .hits
        .iter()
        .chain(&second.hits)
        .map(|h| h.id)
        .collect();
    seen.sort_unstable();
    assert_eq!(seen, [1, 2, 3]);
    let params = FacetParams::default();
    let f = facets(&lease, &node, &[], &params, &cancel).unwrap();
    assert_eq!(f.matches, 3);
    // `ext:` is a facet's own clause: its counts are a pass of their own.
    let exts = f.term(lodestar_search::Facet::Ext).expect("the ext facet");
    let mkv: Vec<u64> = exts
        .values
        .iter()
        .filter(|v| v.value == "mkv")
        .map(|v| v.count)
        .collect();
    assert_eq!(mkv, [3]);
    let without_ext = lodestar_search::recovery::without_clause(&node, 1);
    let totals = lodestar_search::recovery::totals_on(
        &lease,
        &[without_ext],
        &cancel,
        Duration::from_secs(60),
    );
    assert_eq!(totals.unwrap()[0].unwrap().value, 3);
    assert_eq!(
        w.ids.lookups.load(Ordering::Relaxed),
        0,
        "nothing looked up"
    );
    // A lease taken now reads the store as it is.
    let now = take(&w).page(Start::Offset(0), 10, &cancel).unwrap();
    let ids: BTreeSet<u64> = now.hits.iter().map(|h| h.id).collect();
    assert_eq!(ids, BTreeSet::from([1, 3, 6, 9]));
}

/// The wide pass a stemmed word can add, in a lease and in a removal's
/// count, reuses what the first pass's hashes resolved to.
#[test]
fn a_stemmed_second_pass_looks_nothing_up_again() {
    let raws = [
        raw("Lake.Runner.2008.mkv", 5),
        raw("Hill.Runner.2009.mkv", 6),
    ];
    let mut w = World::new(&raws);
    // Stems are of parsed titles.
    lodestar_pipeline::enrich::enrich_stored(&mut w.store, 0, 100)
        .unwrap()
        .unwrap();
    w.catch_up();
    let cancel = CancelToken::new();
    let sort = Sort::Discovered { desc: true };
    let of = |i: usize| parse(&format!("runners hash:{}", hex(&hash_of(&raws[i])))).unwrap();
    let lookups = || w.ids.lookups.swap(0, Ordering::Relaxed);
    let lease = Lease::new(w.index.clone(), &of(0), NOW, sort, &cancel).unwrap();
    assert!(lease.stemmed(), "found by the wide pass alone");
    assert_eq!(lookups(), 1);
    let budget = Duration::from_secs(60);
    let totals = lodestar_search::recovery::totals_on(&lease, &[of(1)], &cancel, budget);
    assert_eq!(totals.unwrap()[0].unwrap().value, 1);
    assert_eq!(lookups(), 1);
}

/// A database another connection locks whole: the look-up stops with the
/// search's own deadline, long before SQLite's, and works again after.
#[test]
fn a_busy_store_stops_with_the_searchs_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("s.db");
    let raws = raws(1);
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    insert(&mut store, &raws);
    // Without WAL, a write transaction shuts readers out.
    let mode: String = store
        .connection()
        .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
    let ids = StoreHashes::open(&db, StoreConfig::default()).unwrap();
    let hash = [hash_of(&raws[0])];
    assert_eq!(ids.ids(&hash, &CancelToken::new()).unwrap()[&hash[0]], [1]);
    store.connection().execute_batch("BEGIN EXCLUSIVE").unwrap();
    let started = Instant::now();
    let short = || CancelToken::new().with_budget(Duration::from_millis(50));
    assert!(matches!(ids.ids(&hash, &short()), Err(Error::OutOfTime)));
    // More at once than there are idle connections: the others open one,
    // under the same deadline.
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| assert!(matches!(ids.ids(&hash, &short()), Err(Error::OutOfTime))));
        }
    });
    let gone = CancelToken::new();
    gone.cancel();
    assert!(matches!(ids.ids(&hash, &gone), Err(Error::Cancelled)));
    // SQLite alone would have waited 5 s for each.
    assert!(started.elapsed() < Duration::from_secs(5));
    store.connection().execute_batch("COMMIT").unwrap();
    assert_eq!(ids.ids(&hash, &CancelToken::new()).unwrap()[&hash[0]], [1]);
}

/// A store that can't be opened fails when the source is made.
#[test]
fn a_missing_store_fails_at_the_start() {
    let missing = Path::new("/nonexistent/s.db");
    assert!(StoreHashes::open(missing, StoreConfig::default()).is_err());
    // One held in memory resolves through its own connection.
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let raws = raws(2);
    insert(&mut store, &raws);
    let hash = hash_of(&raws[1]);
    let found = Mutex::new(store).ids(&[hash], &CancelToken::new()).unwrap();
    assert_eq!(found[&hash], [2]);
}
