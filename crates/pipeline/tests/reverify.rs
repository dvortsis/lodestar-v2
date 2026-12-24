//! Re-verification of remote workers' results (WK-13b,
//! `lodestar_pipeline::reverify`): the sampler's rate and stability, the
//! offer's private and full-queue rules, and the check's verdicts on a
//! real store: a matching result loses `REMOTE_UNVERIFIED` on its row only,
//! a lying worker is quarantined and its row keeps the bit, and no dict,
//! a dict for another key or a row that isn't the worker's gives no
//! verdict.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::FileInfo;
use lodestar_cluster::{Token, WorkerId};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::enrich::file_infos;
use lodestar_pipeline::reverify::{
    CHECKS, CHECKS_EACH, Claim, FLAG_AFTER, Floor, Mismatch, ONE_IN, Offers, PER_WORKER,
    PoolRefetch, Refetch, Refetched, Reverifier, ReverifyStats, Sampler, TOLD_EVERY, TRIES, Turn,
    Verdicts, WorkerChecks,
};
use lodestar_sources::pool::{Reservation, spawn};
use lodestar_sources::{
    BoxFuture, DialGate, Fetcher, FunnelCounts, Outside, PeerIpCap, PeerRequest, PoolConfig,
    PoolHandle, PoolIo, Shutdown,
};
use lodestar_store::{Prepared, PreparedTorrent, SourceId, Store, StoreConfig, WriteBatch, flags};
use proptest::prelude::*;
use tokio::sync::{Semaphore, mpsc};

const T: i64 = 1_700_000_000;
/// Longer than anything in a test takes.
const PATIENT: Duration = Duration::from_secs(600);
const KEY: [u8; 16] = [0x42; 16];

fn info_bytes(name: &str, private: bool) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let file = |n: &str, len: i64| {
        OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(len)),
                (b"path".to_vec(), OwnedValue::List(vec![b(n.as_bytes())])),
            ]
            .into_iter()
            .collect(),
        )
    };
    let mut e: Vec<(Vec<u8>, OwnedValue)> = vec![
        (b"name".to_vec(), b(name.as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(16_384)),
        (b"pieces".to_vec(), b(&[0; 20])),
        (
            b"files".to_vec(),
            OwnedValue::List(vec![file("a.mkv", 1_000), file("b.srt", 20)]),
        ),
    ];
    if private {
        e.push((b"private".to_vec(), OwnedValue::Int(1)));
    }
    to_vec(&OwnedValue::Dict(e.into_iter().collect()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    V1,
    V2,
    Hybrid,
}

/// A single-file info dict in `form`, named `name`.
fn form_bytes(name: &str, form: Form) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let d = |e: Vec<(&str, OwnedValue)>| {
        OwnedValue::Dict(
            e.into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    };
    let leaf = d(vec![
        ("length", OwnedValue::Int(100)),
        ("pieces root", b(&[5; 32])),
    ]);
    let tree = || d(vec![(name, d(vec![("", leaf.clone())]))]);
    let mut e = vec![
        ("name", b(name.as_bytes())),
        ("piece length", OwnedValue::Int(16_384)),
    ];
    if form != Form::V2 {
        e.push(("length", OwnedValue::Int(100)));
        e.push(("pieces", b(&[9; 20])));
    }
    if form != Form::V1 {
        e.push(("file tree", tree()));
        e.push(("meta version", OwnedValue::Int(2)));
    }
    to_vec(&d(e))
}

/// A torrent as a worker's record carries it: prepared, with its files.
fn prepared(store: &Store, raw: &[u8]) -> (Prepared, Vec<FileInfo>) {
    let info = Info::parse(raw).unwrap();
    let p = store.preparer().prepare(&info, Some(raw)).unwrap();
    (
        p,
        file_infos(
            &info.files,
            info.path_encoding,
            lodestar_classify::payload::Layout::of(&info),
        ),
    )
}

/// A store on disk: one connection writes as the writer does, the
/// reverifier opens its own.
struct Rig {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    store: Store,
    source: SourceId,
}

impl Rig {
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut store = Store::open(&path, StoreConfig::default()).unwrap();
        let source = store.register_source("dht", "1", T).unwrap();
        Rig {
            _dir: dir,
            path,
            store,
            source,
        }
    }

    /// Commits `p` as worker `w`'s record does: `REMOTE_UNVERIFIED`,
    /// attributed to it. Returns the row's id.
    fn commit_remote(&mut self, p: &Prepared, w: u32) -> i64 {
        self.store
            .write(&WriteBatch {
                prepared: &[PreparedTorrent {
                    torrent: p,
                    discovered_at: T,
                    metadata_at: T,
                    extra_flags: flags::REMOTE_UNVERIFIED,
                    source: self.source,
                    verified: true,
                }],
                prepared_by: &[w],
                ..WriteBatch::default()
            })
            .unwrap()
            .prepared[0]
            .id()
    }

    fn flags(&self, id: i64) -> i64 {
        self.store
            .connection()
            .query_row("SELECT flags FROM torrents WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn reindexed(&self, id: i64) -> i64 {
        self.store
            .connection()
            .query_row(
                "SELECT count(*) FROM reindex_log WHERE torrent_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn reader(&self) -> Store {
        Store::open(&self.path, StoreConfig::default()).unwrap()
    }
}

fn dict(raw: Vec<u8>) -> Refetched {
    Refetched::Dict(raw, Turn::default())
}

fn found(raw: Option<Vec<u8>>) -> Refetched {
    raw.map_or(Refetched::NoDict, dict)
}

/// Hands back a fixed dict (or none) and counts its calls.
#[derive(Default)]
struct FakeRefetch {
    raw: Option<Vec<u8>>,
    calls: AtomicU64,
}

impl Refetch for FakeRefetch {
    fn refetch(&self, _: InfoHash) -> BoxFuture<'static, Refetched> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let raw = self.raw.clone();
        Box::pin(async move { found(raw) })
    }
}

/// Failed checks, flagged workers with their counts, and the rest told.
#[derive(Default)]
struct Recorded(
    Mutex<Vec<(WorkerId, Mismatch)>>,
    Mutex<Vec<(WorkerId, u64, u64)>>,
    Mutex<Vec<String>>,
);

impl Verdicts for Recorded {
    fn failed(&self, w: WorkerId, m: Mismatch) -> BoxFuture<'static, ()> {
        self.0.lock().unwrap().push((w, m));
        Box::pin(async {})
    }

    fn flagged(&self, w: WorkerId, checked: u64, unverifiable: u64) {
        self.1.lock().unwrap().push((w, checked, unverifiable));
    }

    fn mostly_dropped(&self, w: WorkerId, picked: u64, dropped: u64) {
        assert!(dropped * 4 >= picked * 3);
        self.2.lock().unwrap().push(format!("{} dropped", w.0));
    }

    fn contradicted(&self, w: WorkerId) {
        self.2.lock().unwrap().push(format!("{} contradicted", w.0));
    }

    fn told(&self, w: WorkerId, day: WorkerChecks) {
        let said = format!("{} day: {} results, {}", w.0, day.results, day.per_100k());
        self.2.lock().unwrap().push(said);
    }
}

/// Hands back a dict by the hash it's asked for, never answers for the
/// hashes in `hangs`, and records what it was asked.
#[derive(Default)]
struct KeyedRefetch {
    dicts: HashMap<[u8; 20], Vec<u8>>,
    hangs: HashSet<[u8; 20]>,
    asked: Mutex<Vec<InfoHash>>,
}

impl KeyedRefetch {
    fn asked(&self) -> Vec<InfoHash> {
        self.asked.lock().unwrap().clone()
    }
}

impl Refetch for KeyedRefetch {
    fn refetch(&self, key: InfoHash) -> BoxFuture<'static, Refetched> {
        self.asked.lock().unwrap().push(key);
        if self.hangs.contains(&key.0) {
            return Box::pin(std::future::pending());
        }
        let raw = self.dicts.get(&key.0).cloned();
        Box::pin(async move { found(raw) })
    }
}

/// A reverifier running on `rig`'s store, and the offers that feed it.
fn running(
    rig: &Rig,
    refetch: Arc<dyn Refetch>,
    verdicts: Arc<Recorded>,
    stats: Arc<ReverifyStats>,
) -> (Offers, tokio::task::JoinHandle<()>) {
    let sampler = Arc::new(Sampler::new(KEY, 1));
    let (offers, queue) = Offers::channel(sampler.clone(), stats.clone());
    let task = Reverifier {
        parses: lodestar_pipeline::parse::Parses::main(16 << 20),
        refetch,
        verdicts,
        floor: Arc::new(|_: &[[u8; 20]]| false),
        store: rig.reader(),
        stats,
        settle: Duration::ZERO,
    };
    (offers, tokio::spawn(task.run(queue)))
}

/// Waits for `f`, for at most 20 s.
async fn until(what: &str, f: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !f() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting: {what}"));
}

/// Runs the reverifier over `offer`'s results until they're all checked.
async fn check(
    rig: &Rig,
    refetch: Arc<FakeRefetch>,
    offer: impl FnOnce(&Offers),
) -> (Arc<ReverifyStats>, Arc<Recorded>) {
    check_with(rig, refetch, Arc::new(|_: &[[u8; 20]]| false), offer).await
}

/// [`check`] with the content-safety floor `floor`.
async fn check_with(
    rig: &Rig,
    refetch: Arc<FakeRefetch>,
    floor: Floor,
    offer: impl FnOnce(&Offers),
) -> (Arc<ReverifyStats>, Arc<Recorded>) {
    let sampler = Arc::new(Sampler::new(KEY, 1));
    let stats = Arc::new(ReverifyStats::default());
    let verdicts = Arc::new(Recorded::default());
    let (offers, rx) = Offers::channel(sampler.clone(), stats.clone());
    offer(&offers);
    drop(offers);
    let task = Reverifier {
        parses: lodestar_pipeline::parse::Parses::main(16 << 20),
        refetch,
        verdicts: verdicts.clone(),
        floor,
        store: rig.reader(),
        stats: stats.clone(),
        settle: Duration::ZERO,
    };
    tokio::time::timeout(Duration::from_secs(30), task.run(rx))
        .await
        .expect("the checks end once the offers are gone");
    (stats, verdicts)
}

/// A lease of its own for each offer.
fn lease() -> Token {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    Token(NEXT.fetch_add(1, Ordering::Relaxed))
}

fn n(c: &AtomicU64) -> u64 {
    c.load(Ordering::Relaxed)
}

#[test]
fn the_sampler_picks_about_one_in_200_the_same_way_each_time() {
    let keys: Vec<InfoHash> = (0u32..200_000)
        .map(|i| {
            let mut k = [0u8; 20];
            k[..4].copy_from_slice(&i.to_le_bytes());
            k[19] = 0xA5;
            InfoHash(k)
        })
        .collect();
    let s = Sampler::new(KEY, ONE_IN);
    let picked: HashSet<usize> = (0..keys.len()).filter(|&i| s.picks(&keys[i])).collect();
    // 1,000 expected; ± 20% is well over five standard deviations.
    assert!((800..=1_200).contains(&picked.len()), "{}", picked.len());
    // Stable under one key.
    let again = Sampler::new(KEY, ONE_IN);
    assert!(keys.iter().all(|k| s.picks(k) == again.picks(k)));
    // Another key picks another set: a worker can't learn the sample from
    // one install or one start.
    let other = Sampler::new([0x43; 16], ONE_IN);
    let theirs: HashSet<usize> = (0..keys.len()).filter(|&i| other.picks(&keys[i])).collect();
    assert!(picked.intersection(&theirs).count() < 50);
    // The key never shows in its debug output.
    assert!(!format!("{s:?}").contains("66"));
}

#[tokio::test]
async fn private_results_are_never_queued_and_a_full_queue_drops() {
    let rig = Rig::new();
    let (p, files) = prepared(&rig.store, &info_bytes("public", false));
    let (mut private, _) = prepared(&rig.store, &info_bytes("private", true));
    assert_ne!(private.flags & flags::PRIVATE, 0);
    let stats = Arc::new(ReverifyStats::default());
    let (offers, mut rx) = Offers::channel(Arc::new(Sampler::new(KEY, 1)), stats.clone());
    let w = WorkerId(7);
    offers.offer(private.info_hash, lease(), w, &private, &files, false);
    private.flags &= !flags::PRIVATE;
    private.flags |= flags::PRIVATE_SOURCE;
    offers.offer(private.info_hash, lease(), w, &private, &files, false);
    // Only private sources reported it, by the coordinator's own record.
    offers.offer(p.info_hash, lease(), w, &p, &files, true);
    assert_eq!(n(&stats.skipped_private), 3);
    assert!(rx.try_recv().is_err());
    // One worker's queue holds `PER_WORKER` picks; the rest are dropped,
    // and counted for it.
    for _ in 0..PER_WORKER + 5 {
        offers.offer(p.info_hash, lease(), w, &p, &files, false);
    }
    assert_eq!(n(&stats.dropped), 5);
    let mine = stats.worker(w);
    assert_eq!((mine.dropped, mine.picked), (5, PER_WORKER as u64 + 5));
    assert_eq!(mine.results, PER_WORKER as u64 + 8);
    assert_eq!(n(&stats.sampled), PER_WORKER as u64 + 8);
    // Another worker's picks queue, and the workers take turns.
    let v = WorkerId(8);
    offers.offer(p.info_hash, lease(), v, &p, &files, false);
    assert_eq!(stats.worker(v).dropped, 0);
    let order: Vec<WorkerId> = (0..3).map(|_| rx.try_recv().unwrap().worker).collect();
    assert_eq!(order, vec![w, v, w]);
    let c: Claim = rx.try_recv().unwrap();
    assert_eq!((c.key, c.primary, c.worker), (p.info_hash, p.info_hash, w));
}

/// A result whose key isn't the hash it's stored under is always picked,
/// whatever the sampler says; the rest follow the sampler.
#[test]
fn a_result_whose_key_is_not_its_primary_hash_is_always_picked() {
    let store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let (p, files) = prepared(&store, &form_bytes("by v2", Form::Hybrid));
    let v2 = p.info_hash_v2.unwrap().truncated();
    assert_ne!(v2, p.info_hash);
    let stats = Arc::new(ReverifyStats::default());
    // A sampler that picks next to nothing.
    let (offers, mut rx) = Offers::channel(Arc::new(Sampler::new(KEY, u64::MAX)), stats.clone());
    let w = WorkerId(7);
    offers.offer(v2, lease(), w, &p, &files, false);
    let c = rx.try_recv().unwrap();
    assert_eq!((c.key, c.primary), (v2, p.info_hash));
    assert_eq!(n(&stats.not_primary), 1);
    if !Sampler::new(KEY, u64::MAX).picks(&p.info_hash) {
        offers.offer(p.info_hash, lease(), w, &p, &files, false);
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn a_matching_result_loses_the_bit_on_its_row_alone() {
    let mut rig = Rig::new();
    let raw = info_bytes("honest", false);
    let (p, files) = prepared(&rig.store, &raw);
    let (other, _) = prepared(&rig.store, &info_bytes("unchecked", false));
    let id = rig.commit_remote(&p, 7);
    let untouched = rig.commit_remote(&other, 7);
    let before = rig.reindexed(id);
    let refetch = Arc::new(FakeRefetch {
        raw: Some(raw),
        ..FakeRefetch::default()
    });
    let (stats, verdicts) = check(&rig, refetch, |o| {
        o.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    })
    .await;
    assert_eq!((n(&stats.passed), n(&stats.failed)), (1, 0));
    assert!(verdicts.0.lock().unwrap().is_empty());
    assert_eq!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
    assert_eq!(rig.reindexed(id), before + 1);
    assert_ne!(rig.flags(untouched) & flags::REMOTE_UNVERIFIED, 0);
}

#[tokio::test]
async fn a_lying_worker_is_quarantined_and_its_row_keeps_the_bit() {
    for (lie, raw, want) in [
        // It said the torrent was public; the dict says private.
        ("hidden", info_bytes("hidden", true), Mismatch::Private),
        // It renamed the torrent (the filter judged its name, not this).
        (
            "renamed",
            info_bytes("the real name", false),
            Mismatch::Name,
        ),
    ] {
        let mut rig = Rig::new();
        let (mut said, files) = prepared(&rig.store, &info_bytes(lie, false));
        let key = Info::parse(&raw).unwrap().primary_hash();
        said.info_hash = key;
        let id = rig.commit_remote(&said, 7);
        let refetch = Arc::new(FakeRefetch {
            raw: Some(raw),
            ..FakeRefetch::default()
        });
        let (stats, verdicts) = check(&rig, refetch, |o| {
            o.offer(key, lease(), WorkerId(7), &said, &files, false);
        })
        .await;
        assert_eq!((n(&stats.passed), n(&stats.failed)), (0, 1), "{lie}");
        assert_eq!(*verdicts.0.lock().unwrap(), vec![(WorkerId(7), want)]);
        assert_ne!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0, "{lie}");
    }
}

#[tokio::test]
async fn no_dict_another_keys_dict_or_another_workers_row_gives_no_verdict() {
    let mut rig = Rig::new();
    let (p, files) = prepared(&rig.store, &info_bytes("mine", false));
    let (theirs, theirs_files) = prepared(&rig.store, &info_bytes("theirs", false));
    let id = rig.commit_remote(&p, 7);
    rig.commit_remote(&theirs, 8);

    // No peer gave the dict.
    let none = Arc::new(FakeRefetch::default());
    let (stats, verdicts) = check(&rig, none.clone(), |o| {
        o.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    })
    .await;
    assert_eq!(n(&stats.unverifiable), 1);
    assert_eq!(none.calls.load(Ordering::Relaxed), 1);

    // A dict that hashes to another key.
    let wrong = Arc::new(FakeRefetch {
        raw: Some(info_bytes("elsewhere", false)),
        ..FakeRefetch::default()
    });
    let (stats2, verdicts2) = check(&rig, wrong, |o| {
        o.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    })
    .await;
    assert_eq!(n(&stats2.unverifiable), 1);

    // Bytes that hash to nothing it was asked for, metainfo or not: the
    // check doesn't rely on the fetcher having verified them.
    let garbage = Arc::new(FakeRefetch {
        raw: Some(b"not an info dict".to_vec()),
        ..FakeRefetch::default()
    });
    let (stats4, verdicts4) = check(&rig, garbage, |o| {
        o.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    })
    .await;
    assert_eq!((n(&stats4.unverifiable), n(&stats4.failed)), (1, 0));

    // Worker 7 offered a row worker 8 wrote, and a key nobody stored:
    // nothing is fetched.
    let unused = Arc::new(FakeRefetch::default());
    let (stats3, verdicts3) = check(&rig, unused.clone(), |o| {
        o.offer(
            theirs.info_hash,
            lease(),
            WorkerId(7),
            &theirs,
            &theirs_files,
            false,
        );
        let mut gone = theirs.clone();
        gone.info_hash = InfoHash([9; 20]);
        o.offer(
            gone.info_hash,
            lease(),
            WorkerId(7),
            &gone,
            &theirs_files,
            false,
        );
    })
    .await;
    assert_eq!(n(&stats3.gone), 2);
    assert_eq!(unused.calls.load(Ordering::Relaxed), 0);

    for v in [verdicts, verdicts2, verdicts3, verdicts4] {
        assert!(v.0.lock().unwrap().is_empty());
    }
    assert_ne!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
}

/// A stored row that's private by now (a private source's find merged
/// into it) is never looked up, whatever the worker's claim said.
#[tokio::test]
async fn a_row_private_by_now_is_never_looked_up() {
    let mut rig = Rig::new();
    let raw = info_bytes("now private", false);
    let (p, files) = prepared(&rig.store, &raw);
    let mut stored = p.clone();
    stored.flags |= flags::PRIVATE_SOURCE;
    let id = rig.commit_remote(&stored, 7);
    assert_ne!(rig.flags(id) & flags::PRIVATE_SOURCE, 0);
    let refetch = Arc::new(FakeRefetch {
        raw: Some(raw),
        ..FakeRefetch::default()
    });
    let (stats, _) = check(&rig, refetch.clone(), |o| {
        o.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    })
    .await;
    assert_eq!(n(&stats.skipped_private), 1);
    assert_eq!(refetch.calls.load(Ordering::Relaxed), 0);
    assert_ne!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
}

/// Answers each fetch from a table of peers; counts calls.
struct TableFetcher {
    dicts: Vec<(SocketAddr, Vec<u8>)>,
    refused: SocketAddr,
    calls: Arc<AtomicU64>,
}

impl Fetcher for TableFetcher {
    fn allows(&self, peer: SocketAddr) -> bool {
        peer != self.refused
    }

    fn fetch(
        &self,
        peer: SocketAddr,
        _: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let found = self
            .dicts
            .iter()
            .find(|(p, _)| *p == peer)
            .map(|(_, d)| d.clone());
        Box::pin(async move {
            found
                .map(|info| Fetched {
                    info,
                    v2: false,
                    encrypted: false,
                    pex: Vec::new(),
                    client: None,
                })
                .ok_or(FailureKind::Refused)
        })
    }
}

/// A fetch pool over `fetcher`, with nothing of its own to fetch, and what
/// keeps it running.
fn a_pool(
    fetcher: Arc<dyn Fetcher>,
    config: PoolConfig,
) -> (PoolHandle, Vec<Box<dyn std::any::Any>>) {
    let (discover, discoveries) = mpsc::channel(1);
    let (out, results) = mpsc::channel(1);
    let (stop, shutdown) = Shutdown::new();
    let io = PoolIo {
        discoveries,
        peer_finders: Vec::new(),
        out,
        funnel: Arc::new(FunnelCounts::default()),
        shutdown,
    };
    let (pool, _task) = spawn(config, fetcher, io, HashMap::new(), Vec::new());
    (
        pool,
        vec![Box::new(discover), Box::new(results), Box::new(stop)],
    )
}

fn pool_refetch(
    pool: &PoolHandle,
    fetcher: Arc<dyn Fetcher>,
    finders: Vec<mpsc::Sender<PeerRequest>>,
) -> PoolRefetch {
    PoolRefetch {
        pool: pool.clone(),
        fetcher,
        finders,
        lookup_wait: Duration::from_secs(30),
        dial_wait: Duration::from_secs(30),
        peers: 8,
        dialing: Arc::new(Semaphore::new(1)),
    }
}

/// A finder that answers each request for `key` with `peers`.
fn finder(key: InfoHash, peers: Vec<SocketAddr>) -> mpsc::Sender<PeerRequest> {
    let (finder, mut requests) = mpsc::channel::<PeerRequest>(4);
    tokio::spawn(async move {
        while let Some(r) = requests.recv().await {
            assert_eq!(r.key, key);
            assert!(r.session.is_none() && r.permit.is_none());
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = r.admit.send(Some(rx));
            let _ = tx.send(peers.clone());
        }
    });
    finder
}

fn addr(p: u16) -> SocketAddr {
    SocketAddr::from(([192, 0, 2, u8::try_from(p).unwrap()], p))
}

/// The production fetcher asks each peer finder, passes over the peers the
/// fetcher's policy refuses, and tries the rest until one answers; nobody
/// having it is no dict.
#[tokio::test]
async fn the_pool_refetch_asks_the_finders_and_tries_the_peers() {
    let raw = info_bytes("pool", false);
    let key = Info::parse(&raw).unwrap().primary_hash();
    let (dead, refused, good) = (addr(1), addr(2), addr(3));
    let calls = Arc::new(AtomicU64::new(0));
    let fetcher = Arc::new(TableFetcher {
        dicts: vec![(good, raw.clone()), (refused, raw.clone())],
        refused,
        calls: calls.clone(),
    });
    let (pool, _running) = a_pool(fetcher.clone(), PoolConfig::default());
    let finders = vec![finder(key, vec![dead, refused, dead, good])];
    let refetch = pool_refetch(&pool, fetcher.clone(), finders);
    assert_eq!(refetch.refetch(key).await, dict(raw));
    // `dead` at most once (deduplicated), never `refused`, then `good`.
    assert!((1..=2).contains(&calls.load(Ordering::Relaxed)));

    for (peers, none) in [
        (vec![], Refetched::NoDict),
        (vec![dead], Refetched::NoDict),
        // Not one this server may dial: it can't tell.
        (vec![refused], Refetched::NotNow),
    ] {
        let refetch = pool_refetch(&pool, fetcher.clone(), vec![finder(key, peers)]);
        assert_eq!(refetch.refetch(key).await, none);
    }
}

/// What keeps this server from trying isn't "nobody has it": no finder
/// that takes the lookup, a paused crawl, no connection in time, or an
/// address that isn't this install's to dial.
#[tokio::test]
async fn a_fetch_this_server_cant_make_is_not_now() {
    let raw = info_bytes("not now", false);
    let key = Info::parse(&raw).unwrap().primary_hash();
    let calls = Arc::new(AtomicU64::new(0));
    let fetcher = Arc::new(TableFetcher {
        dicts: vec![(addr(1), raw.clone())],
        refused: addr(99),
        calls: calls.clone(),
    });
    let (pool, _running) = a_pool(fetcher.clone(), PoolConfig::default());
    let with = |finders| pool_refetch(&pool, fetcher.clone(), finders);
    let has_it = || vec![finder(key, vec![addr(1)])];

    let (gone, requests) = mpsc::channel::<PeerRequest>(4);
    drop(requests);
    for none in [vec![], vec![gone]] {
        assert_eq!(with(none).refetch(key).await, Refetched::NotNow);
    }
    // Nor one that takes the lookup and doesn't answer in time.
    let (mute, mut requests) = mpsc::channel::<PeerRequest>(4);
    let refetch = PoolRefetch {
        lookup_wait: Duration::from_millis(1),
        ..with(vec![mute])
    };
    let looking = tokio::spawn(async move { refetch.refetch(key).await });
    let request = requests.recv().await.unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let _ = request.admit.send(Some(rx));
    assert_eq!(looking.await.unwrap(), Refetched::NotNow);
    drop(tx);
    pool.set_paused(true).await;
    pool.queued().await;
    assert_eq!(with(has_it()).refetch(key).await, Refetched::NotNow);
    pool.set_paused(false).await;
    pool.queued().await;

    struct Nobody;
    impl PeerIpCap for Nobody {
        fn connections_to(&self, _: std::net::IpAddr) -> usize {
            0
        }
    }
    pool.set_ip_cap(Some(Arc::new(Nobody))).await;
    assert_eq!(with(has_it()).refetch(key).await, Refetched::NotNow);
    pool.set_ip_cap(None).await;

    let no_sockets = PoolConfig {
        max_sockets: 0,
        ..PoolConfig::default()
    };
    let (full, _running) = a_pool(fetcher.clone(), no_sockets);
    let refetch = PoolRefetch {
        dial_wait: Duration::from_millis(1),
        ..pool_refetch(&full, fetcher.clone(), has_it())
    };
    assert_eq!(refetch.refetch(key).await, Refetched::NotNow);

    // Paused while the peers were being looked up: that lookup says
    // nothing either.
    let (slow, mut requests) = mpsc::channel::<PeerRequest>(4);
    let looking = with(vec![slow]);
    let looking = tokio::spawn(async move { looking.refetch(key).await });
    let request = requests.recv().await.unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    request.admit.send(Some(rx)).unwrap();
    pool.set_paused(true).await;
    pool.set_paused(false).await;
    pool.queued().await;
    tx.send(vec![]).unwrap();
    assert_eq!(looking.await.unwrap(), Refetched::NotNow);

    assert_eq!(calls.load(Ordering::Relaxed), 0, "nobody was dialled");
    assert_eq!(with(has_it()).refetch(key).await, dict(raw));
}

/// A check that waits for a connection, or has one, when its pool's gate
/// shuts (a worker cut off from its coordinator) is not now, so it's put
/// back. Another pool, whose gate is its own, goes on meanwhile.
#[tokio::test]
async fn a_check_cut_off_while_it_waits_is_not_now() {
    let raw = info_bytes("cut off", false);
    let key = Info::parse(&raw).unwrap().primary_hash();
    let open = Arc::new(AtomicBool::new(true));
    let gate = open.clone();
    let one = PoolConfig {
        max_sockets: 1,
        gate: DialGate(Some(Arc::new(move || gate.load(Ordering::Acquire)))),
        ..PoolConfig::default()
    };
    let dialled: Arc<Mutex<Vec<SocketAddr>>> = Arc::default();
    let go = Arc::new(Semaphore::new(0));
    let fetcher = Arc::new(Slow {
        raw: raw.clone(),
        good: addr(1),
        go: go.clone(),
        dialled: dialled.clone(),
    });
    let (pool, _running) = a_pool(fetcher.clone(), one);
    let (other, _other_running) = a_pool(fetcher.clone(), PoolConfig::default());
    let refetch = |pool, peer| {
        let r = pool_refetch(pool, fetcher.clone(), vec![finder(key, vec![addr(peer)])]);
        tokio::spawn(async move { r.refetch(key).await })
    };
    let has_it = refetch(&pool, 1);
    until("the one connection taken", || {
        *dialled.lock().unwrap() == [addr(1)]
    })
    .await;
    let waits = tokio::spawn({
        let pool = pool.clone();
        async move { pool.fetch_outside(addr(2), key, PATIENT).await }
    });
    pool.queued().await;
    open.store(false, Ordering::Release);
    pool.queued().await;
    assert_eq!(waits.await.unwrap(), Outside::NotNow);
    assert_eq!(refetch(&pool, 3).await.unwrap(), Refetched::NotNow);
    // The other pool lends as before.
    let lent = refetch(&other, 1);
    until("its dial", || dialled.lock().unwrap().len() == 2).await;
    go.add_permits(2);
    assert_eq!(lent.await.unwrap(), dict(raw.clone()));
    // One already connected finishes.
    assert_eq!(has_it.await.unwrap(), dict(raw));
    assert_eq!(*dialled.lock().unwrap(), [addr(1), addr(1)]);
}

/// Hands over a dict from `good` alone, once `go` lets it; every other peer
/// never answers. Records whom it dialled.
struct Slow {
    raw: Vec<u8>,
    good: SocketAddr,
    go: Arc<Semaphore>,
    dialled: Arc<Mutex<Vec<SocketAddr>>>,
}

impl Fetcher for Slow {
    fn fetch(
        &self,
        peer: SocketAddr,
        _: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        self.dialled.lock().unwrap().push(peer);
        let (info, go, good) = (self.raw.clone(), self.go.clone(), peer == self.good);
        Box::pin(async move {
            if !good {
                return std::future::pending().await;
            }
            go.acquire().await.unwrap().forget();
            Ok(Fetched {
                info,
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            })
        })
    }
}

/// A peer whose address is busy, or that another install dials, is passed
/// over: the check goes on to the next, however many of them there are.
#[tokio::test(start_paused = true)]
async fn one_busy_address_doesnt_end_a_check() {
    let raw = info_bytes("busy", false);
    let key = Info::parse(&raw).unwrap().primary_hash();
    let (held, good) = (addr(1), addr(200));
    let dialled: Arc<Mutex<Vec<SocketAddr>>> = Arc::default();
    let fetcher = Arc::new(Slow {
        raw: raw.clone(),
        good,
        go: Arc::new(Semaphore::new(1)),
        dialled: dialled.clone(),
    });
    let one_each = PoolConfig {
        per_ip: 1,
        ..PoolConfig::default()
    };
    let (pool, _running) = a_pool(fetcher.clone(), one_each);
    /// No connection to an address from .100 to .199.
    struct NotMine;
    impl PeerIpCap for NotMine {
        fn connections_to(&self, ip: std::net::IpAddr) -> usize {
            let std::net::IpAddr::V4(ip) = ip else {
                return 1;
            };
            usize::from(!(100..200).contains(&ip.octets()[3]))
        }
    }
    pool.set_ip_cap(Some(Arc::new(NotMine))).await;
    let borrowed = {
        let pool = pool.clone();
        tokio::spawn(async move { pool.fetch_outside(held, key, Duration::from_secs(9)).await })
    };
    until("the address held", || {
        dialled.lock().unwrap().contains(&held)
    })
    .await;
    // The held address again on other ports, then others' to dial.
    let port = |p| SocketAddr::new(held.ip(), p);
    let mut peers: Vec<_> = (2..6).map(port).collect();
    peers.extend((100..120).map(addr));
    peers.push(good);
    let refetch = pool_refetch(&pool, fetcher.clone(), vec![finder(key, peers)]);
    assert_eq!(refetch.refetch(key).await, dict(raw));
    // With nobody else to ask, that address kept busy is that peer's
    // failure.
    let refetch = pool_refetch(&pool, fetcher, vec![finder(key, vec![port(2)])]);
    assert_eq!(refetch.refetch(key).await, Refetched::NoDict);
    borrowed.abort();
}

/// No more checks connect to peers at once than [`PoolRefetch::dialing`]
/// lets in; the next goes once one is done.
#[tokio::test]
async fn only_so_many_checks_dial_at_once() {
    let raw = info_bytes("in turn", false);
    let key = Info::parse(&raw).unwrap().primary_hash();
    let (go, dialled) = (Arc::new(Semaphore::new(0)), Arc::default());
    let fetcher = Arc::new(Slow {
        raw: raw.clone(),
        good: addr(1),
        go: go.clone(),
        dialled: Arc::clone(&dialled),
    });
    let (pool, _running) = a_pool(fetcher.clone(), PoolConfig::default());
    let refetch = PoolRefetch {
        dialing: Arc::new(Semaphore::new(2)),
        ..pool_refetch(&pool, fetcher, vec![finder(key, vec![addr(1)])])
    };
    let mut checks: Vec<_> = (0..3)
        .map(|_| {
            // Its place goes back as it ends, whichever is read first.
            let check = refetch.refetch(key);
            tokio::spawn(async move { matches!(check.await, Refetched::Dict(..)) })
        })
        .collect();
    let count = || dialled.lock().unwrap().len();
    until("two of them dial", || count() == 2).await;
    until("the third looked its peers up", || {
        refetch.dialing.available_permits() == 0 && refetch.finders[0].capacity() == 4
    })
    .await;
    pool.queued().await;
    assert_eq!(count(), 2);
    go.add_permits(3);
    for check in checks.drain(..) {
        assert!(check.await.unwrap());
    }
    assert_eq!(count(), 3);
}

/// Reserves more room than there is for every peer but `good` and `.8`, which
/// refuses, and gives up after 2 s of waiting for it.
struct Greedy {
    raw: Vec<u8>,
    good: SocketAddr,
}

impl Fetcher for Greedy {
    fn fetch(
        &self,
        _: SocketAddr,
        _: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        unreachable!("the pool reserves")
    }

    fn fetch_reserving(
        &self,
        peer: SocketAddr,
        _: InfoHash,
        room: Reservation,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let (info, good) = (self.raw.clone(), peer == self.good);
        Box::pin(async move {
            let wait = Duration::from_secs(2);
            if !good {
                if peer.port() == 8 {
                    return Err(FailureKind::Refused);
                }
                if peer.port() == 1 {
                    room.reserve(1 << 20, 1 << 20).await;
                    return std::future::pending().await;
                }
                let got = tokio::time::timeout(wait, room.reserve(1 << 20, 1 << 20)).await;
                assert!(got.is_err());
                return Err(FailureKind::TimedOut);
            }
            Ok(Fetched {
                info,
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            })
        })
    }
}

/// Peers this server had no room for don't end a check either: the next
/// ones are asked, and only if none delivers is it for later.
#[tokio::test(start_paused = true)]
async fn a_check_goes_on_past_peers_it_had_no_room_for() {
    let raw = info_bytes("no room", false);
    let key = Info::parse(&raw).unwrap().primary_hash();
    let fetcher = Arc::new(Greedy {
        raw: raw.clone(),
        good: addr(9),
    });
    let small = PoolConfig {
        max_held_bytes: 1 << 20,
        ..PoolConfig::default()
    };
    let (pool, _running) = a_pool(fetcher.clone(), small);
    let hog = {
        let pool = pool.clone();
        tokio::spawn(async move {
            pool.fetch_outside(addr(1), key, Duration::from_secs(9))
                .await
        })
    };
    until("the room is taken", || {
        pool.stats().outside.load(Ordering::Relaxed) == 1
    })
    .await;
    let short: Vec<_> = (2..6).map(addr).collect();
    let with = |peers| pool_refetch(&pool, fetcher.clone(), vec![finder(key, peers)]);
    let all = [short.clone(), vec![addr(9)]].concat();
    assert_eq!(with(all).refetch(key).await, dict(raw));
    // Nor does one that refused settle it, while others weren't heard.
    let one_refused = [vec![addr(8)], short].concat();
    assert_eq!(with(one_refused).refetch(key).await, Refetched::NotNow);
    assert_eq!(with(vec![addr(8)]).refetch(key).await, Refetched::NoDict);
    hog.abort();
}

/// Says "not now" for the first `times`, then hands over the dict.
struct NotYet {
    raw: Vec<u8>,
    times: u64,
    calls: AtomicU64,
}

impl Refetch for NotYet {
    fn refetch(&self, _: InfoHash) -> BoxFuture<'static, Refetched> {
        let ready = self.calls.fetch_add(1, Ordering::Relaxed) >= self.times;
        let raw = ready.then(|| self.raw.clone());
        Box::pin(async move { raw.map_or(Refetched::NotNow, dict) })
    }
}

/// A check this server can't make is put back and made later. Until then
/// it's neither passed nor unverifiable, however often that is, and its
/// worker is never flagged for it.
#[tokio::test(start_paused = true)]
async fn a_check_that_cant_be_made_is_put_back() {
    let mut rig = Rig::new();
    let raw = info_bytes("later", false);
    let (p, files) = prepared(&rig.store, &raw);
    let id = rig.commit_remote(&p, 7);
    let times = u64::from(TRIES);
    let refetch = Arc::new(NotYet {
        raw,
        times,
        calls: AtomicU64::new(0),
    });
    let stats = Arc::new(ReverifyStats::default());
    let verdicts = Arc::new(Recorded::default());
    let (offers, run) = running(&rig, refetch.clone(), verdicts.clone(), stats.clone());
    let w = WorkerId(7);
    offers.offer(p.info_hash, lease(), w, &p, &files, false);
    let end = tokio::time::Instant::now() + Duration::from_secs(24 * 3600);
    while n(&stats.passed) == 0 {
        assert!(tokio::time::Instant::now() < end, "never made");
        // Time stands still here until every task waits for it.
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(n(&stats.unverifiable) + n(&stats.failed), 0);
        assert!(refetch.calls.load(Ordering::Relaxed) <= times + 1);
    }
    let mine = stats.worker(w);
    assert_eq!(
        (mine.put_off, mine.checked, mine.unverifiable, mine.dropped),
        (times, 1, 0, 0)
    );
    assert!(!mine.flagged && verdicts.1.lock().unwrap().is_empty());
    assert_eq!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
    drop(offers);
    run.await.unwrap();
}

/// Panics at the first ask, then hands over the dict.
struct Panics(NotYet);

impl Refetch for Panics {
    fn refetch(&self, key: InfoHash) -> BoxFuture<'static, Refetched> {
        let first = self.0.calls.load(Ordering::Relaxed) == 0;
        let then = self.0.refetch(key);
        Box::pin(async move {
            assert!(!first, "a check's bug");
            then.await
        })
    }
}

/// A row that isn't stored yet is looked at again, and a check that ended in
/// a bug of this server's is made again.
#[tokio::test(start_paused = true)]
async fn a_late_row_and_a_panic_are_tried_again() {
    let mut rig = Rig::new();
    let raw = info_bytes("late", false);
    let (p, files) = prepared(&rig.store, &raw);
    let refetch = Arc::new(Panics(NotYet {
        raw,
        times: 0,
        calls: AtomicU64::new(0),
    }));
    let stats = Arc::new(ReverifyStats::default());
    let (offers, run) = running(&rig, refetch, Arc::default(), stats.clone());
    let w = WorkerId(7);
    offers.offer(p.info_hash, lease(), w, &p, &files, false);
    until("it's put back", || stats.worker(w).put_off == 1).await;
    rig.commit_remote(&p, 7);
    let end = tokio::time::Instant::now() + Duration::from_secs(24 * 3600);
    while n(&stats.passed) == 0 {
        assert!(tokio::time::Instant::now() < end, "never made");
        assert!(stats.worker(w).put_off <= 2);
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
    let mine = stats.worker(w);
    assert_eq!((mine.put_off, mine.gone, mine.dropped), (2, 0, 0));
    drop(offers);
    run.await.unwrap();
}

/// A check is put off so often and no more: then it's counted, as dropped,
/// or as gone when its row never came.
#[tokio::test(start_paused = true)]
async fn a_check_is_given_up_in_the_end() {
    let mut rig = Rig::new();
    let raw = info_bytes("never", false);
    let (p, files) = prepared(&rig.store, &raw);
    rig.commit_remote(&p, 7);
    let (unstored, _) = prepared(&rig.store, &info_bytes("not stored", false));
    let refetch = Arc::new(NotYet {
        raw,
        times: u64::MAX,
        calls: AtomicU64::new(0),
    });
    let stats = Arc::new(ReverifyStats::default());
    let (offers, run) = running(&rig, refetch.clone(), Arc::default(), stats.clone());
    let (w, v) = (WorkerId(7), WorkerId(8));
    offers.offer(p.info_hash, lease(), w, &p, &files, false);
    offers.offer(unstored.info_hash, lease(), v, &unstored, &files, false);
    tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
    let (mine, other) = (stats.worker(w), stats.worker(v));
    assert_eq!(refetch.calls.load(Ordering::Relaxed), u64::from(TRIES) + 1);
    assert_eq!((mine.dropped, mine.gone), (1, 0));
    assert_eq!((other.dropped, other.gone), (0, 1));
    assert_eq!(mine.checked + other.checked, 0);
    drop(offers);
    run.await.unwrap();
}

/// Told once per run and worker: most picks dropped, and two different
/// words on one torrent. And once a day, what was checked.
#[tokio::test(start_paused = true)]
async fn what_there_is_to_tell_is_told_once() {
    let mut rig = Rig::new();
    let raw = info_bytes("told", false);
    let (p, files) = prepared(&rig.store, &raw);
    rig.commit_remote(&p, 7);
    let (mut other, _) = prepared(&rig.store, &info_bytes("else", false));
    other.info_hash = p.info_hash;
    let stats = Arc::new(ReverifyStats::default());
    let verdicts = Arc::new(Recorded::default());
    let refetch = Arc::new(FakeRefetch {
        raw: Some(raw),
        ..FakeRefetch::default()
    });
    let (w, v) = (WorkerId(7), WorkerId(8));
    let (offers, run) = running(&rig, refetch, verdicts.clone(), stats.clone());
    let a = lease();
    offers.offer(p.info_hash, a, w, &p, &files, false);
    for _ in 0..3 {
        offers.offer(p.info_hash, a, w, &other, &files, false);
    }
    // Far more at once than are kept.
    for _ in 0..PER_WORKER * 8 {
        offers.offer(p.info_hash, lease(), v, &p, &files, false);
    }
    tokio::time::sleep(TOLD_EVERY + Duration::from_secs(1)).await;
    let told = std::mem::take(&mut *verdicts.2.lock().unwrap());
    assert_eq!(told.iter().filter(|t| *t == "7 contradicted").count(), 1);
    assert_eq!(
        told.iter().filter(|t| t.starts_with("8 dropped")).count(),
        1
    );
    // One of its four was checked, of the row's own torrent.
    assert!(
        told.contains(&"7 day: 4 results, 25000".to_owned()),
        "{told:?}"
    );
    // A day without results says nothing.
    tokio::time::sleep(TOLD_EVERY).await;
    assert!(verdicts.2.lock().unwrap().is_empty());
    drop(offers);
    run.await.unwrap();
}

/// A new run over the same counts tells only what came since it began.
#[tokio::test(start_paused = true)]
async fn a_new_run_tells_only_its_own_day() {
    let rig = Rig::new();
    let (p, files) = prepared(&rig.store, &info_bytes("again", false));
    let stats = Arc::new(ReverifyStats::default());
    for (offered, want) in [(3, vec!["7 day: 3 results, 0"]), (0, vec![])] {
        let verdicts = Arc::new(Recorded::default());
        let none = Arc::new(FakeRefetch::default());
        let (offers, run) = running(&rig, none, verdicts.clone(), stats.clone());
        for _ in 0..offered {
            offers.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
        }
        tokio::time::sleep(TOLD_EVERY + Duration::from_secs(1)).await;
        assert_eq!(*verdicts.2.lock().unwrap(), want);
        drop(offers);
        run.await.unwrap();
    }
}

/// The content-safety floor (runner's condition 2): a key the floor or a
/// hold refuses, by any hash it's stored under, is never fetched, and
/// counts as unverifiable; its row keeps the bit.
#[tokio::test]
async fn a_key_the_floor_refuses_is_never_fetched() {
    let mut rig = Rig::new();
    let raw = info_bytes("floored", false);
    let (p, files) = prepared(&rig.store, &raw);
    let id = rig.commit_remote(&p, 7);
    let refetch = Arc::new(FakeRefetch {
        raw: Some(raw),
        ..FakeRefetch::default()
    });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let floor: Floor = Arc::new(move |hashes: &[[u8; 20]]| {
        seen.lock().unwrap().push(hashes.to_vec());
        true
    });
    let (stats, verdicts) = check_with(&rig, refetch.clone(), floor, |o| {
        o.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    })
    .await;
    assert_eq!(n(&stats.unverifiable), 1);
    assert_eq!(refetch.calls.load(Ordering::Relaxed), 0);
    assert!(verdicts.0.lock().unwrap().is_empty());
    assert_eq!(*asked.lock().unwrap(), vec![vec![p.info_hash.0]]);
    assert_ne!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);

    // The store's own floor on the stored hash deletes the row: gone,
    // and never fetched either.
    rig.store.add_cs_hashes(&[p.info_hash.0], 0, 1).unwrap();
    let refetch = Arc::new(FakeRefetch {
        raw: Some(info_bytes("floored", false)),
        ..FakeRefetch::default()
    });
    let (stats, _) = check(&rig, refetch.clone(), |o| {
        o.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    })
    .await;
    assert_eq!(n(&stats.gone), 1);
    assert_eq!(refetch.calls.load(Ordering::Relaxed), 0);
}

/// A stop (the server or the pipeline closed) ends the checks at once: the
/// one waiting for its commit never fetches, and the queue is dropped.
#[tokio::test]
async fn a_stop_ends_the_checks_before_any_fetch() {
    let mut rig = Rig::new();
    let raw = info_bytes("stopped", false);
    let (p, files) = prepared(&rig.store, &raw);
    let id = rig.commit_remote(&p, 7);
    let sampler = Arc::new(Sampler::new(KEY, 1));
    let stats = Arc::new(ReverifyStats::default());
    let refetch = Arc::new(FakeRefetch {
        raw: Some(raw),
        ..FakeRefetch::default()
    });
    let (offers, queue) = Offers::channel(sampler.clone(), stats.clone());
    offers.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    offers.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    let task = Reverifier {
        parses: lodestar_pipeline::parse::Parses::main(16 << 20),
        refetch: refetch.clone(),
        verdicts: Arc::new(Recorded::default()),
        floor: Arc::new(|_: &[[u8; 20]]| false),
        store: rig.reader(),
        stats: stats.clone(),
        // Far longer than the deadline below: only the stop ends it.
        settle: Duration::from_secs(3600),
    };
    let run = tokio::spawn(task.run(queue));
    offers.stop();
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("a stop ends the checks")
        .unwrap();
    assert_eq!(refetch.calls.load(Ordering::Relaxed), 0);
    assert_eq!(
        n(&stats.passed) + n(&stats.unverifiable) + n(&stats.gone),
        0
    );
    assert_ne!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
}

/// A fetch that never ends, counting its calls.
#[derive(Default)]
struct Hangs(AtomicU64);

impl Refetch for Hangs {
    fn refetch(&self, _: InfoHash) -> BoxFuture<'static, Refetched> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(std::future::pending())
    }
}

/// A stop during a fetch ends it: the check gives no verdict, counts
/// nothing and leaves the row as it was.
#[tokio::test]
async fn a_stop_during_a_fetch_ends_it() {
    let mut rig = Rig::new();
    let (p, files) = prepared(&rig.store, &info_bytes("hangs", false));
    let id = rig.commit_remote(&p, 7);
    let sampler = Arc::new(Sampler::new(KEY, 1));
    let stats = Arc::new(ReverifyStats::default());
    let refetch = Arc::new(Hangs::default());
    let verdicts = Arc::new(Recorded::default());
    let (offers, queue) = Offers::channel(sampler.clone(), stats.clone());
    offers.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
    let task = Reverifier {
        parses: lodestar_pipeline::parse::Parses::main(16 << 20),
        refetch: refetch.clone(),
        verdicts: verdicts.clone(),
        floor: Arc::new(|_: &[[u8; 20]]| false),
        store: rig.reader(),
        stats: stats.clone(),
        settle: Duration::ZERO,
    };
    let run = tokio::spawn(task.run(queue));
    tokio::time::timeout(Duration::from_secs(10), async {
        while refetch.0.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the fetch starts");
    offers.stop();
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("a stop ends the fetch")
        .unwrap();
    assert!(verdicts.0.lock().unwrap().is_empty());
    assert_eq!(
        n(&stats.passed) + n(&stats.unverifiable) + n(&stats.failed),
        0
    );
    assert_ne!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(12))]

    /// Every hash a remote row is stored under leads its check to that
    /// row: a v1, v2 or hybrid torrent, offered by any of its swarm hashes,
    /// is read by its stored primary hash and looked up by the key it was
    /// offered under, and passes when a peer answers for that key.
    #[test]
    fn every_swarm_hash_of_a_stored_row_can_be_checked(
        name in "[A-Za-z0-9.]{1,24}",
        form in proptest::prop_oneof![
            proptest::strategy::Just(Form::V1),
            proptest::strategy::Just(Form::V2),
            proptest::strategy::Just(Form::Hybrid),
        ],
        by_other in proptest::bool::ANY,
        answers_key in proptest::bool::ANY,
    ) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut rig = Rig::new();
            let raw = form_bytes(&name, form);
            let (p, files) = prepared(&rig.store, &raw);
            let primary = p.info_hash;
            let other = p
                .info_hash_v2
                .map(|h| h.truncated())
                .filter(|h| *h != primary);
            let key = if by_other { other.unwrap_or(primary) } else { primary };
            let id = rig.commit_remote(&p, 7);
            let mut refetch = KeyedRefetch::default();
            // A peer answers for the key, or only for a hash it wasn't
            // offered under.
            let answer = if answers_key {
                Some(key)
            } else {
                [primary].into_iter().chain(other).find(|h| *h != key)
            };
            if let Some(h) = answer {
                refetch.dicts.insert(h.0, raw.clone());
            }
            let refetch = Arc::new(refetch);
            let stats = Arc::new(ReverifyStats::default());
            let verdicts = Arc::new(Recorded::default());
            let (offers, run) = running(&rig, refetch.clone(), verdicts.clone(), stats.clone());
            offers.offer(key, lease(), WorkerId(7), &p, &files, false);
            drop(offers);
            tokio::time::timeout(Duration::from_secs(20), run)
                .await
                .expect("the check ends")
                .unwrap();
            assert_eq!(refetch.asked(), vec![key], "looked up by its key alone");
            assert!(verdicts.0.lock().unwrap().is_empty());
            if answers_key {
                assert_eq!(n(&stats.passed), 1, "{form:?}");
                assert_eq!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
            } else {
                assert_eq!(n(&stats.unverifiable), 1, "{form:?}");
                assert_ne!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
            }
        });
    }
}

/// A dict that hashes to one of a row's stored hashes must hash to every
/// one of them: when another stored hash differs, the check fails, that
/// worker is quarantined and the row keeps the bit.
#[tokio::test]
async fn every_stored_hash_must_match_the_dict() {
    let raw = form_bytes("both hashes", Form::Hybrid);
    let other_raw = form_bytes("another torrent", Form::Hybrid);
    let store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let (real, files) = prepared(&store, &raw);
    let (other, _) = prepared(&store, &other_raw);
    // Rows whose stored hashes aren't all the dict's.
    let mut v2_differs = real.clone();
    v2_differs.info_hash_v2 = other.info_hash_v2;
    let mut primary_differs = real.clone();
    primary_differs.info_hash = other.info_hash;
    for (row, key) in [
        (v2_differs, real.info_hash),
        (primary_differs, real.info_hash_v2.unwrap().truncated()),
    ] {
        let mut rig = Rig::new();
        let id = rig.commit_remote(&row, 7);
        let mut refetch = KeyedRefetch::default();
        refetch.dicts.insert(key.0, raw.clone());
        let refetch = Arc::new(refetch);
        let stats = Arc::new(ReverifyStats::default());
        let verdicts = Arc::new(Recorded::default());
        let (offers, run) = running(&rig, refetch.clone(), verdicts.clone(), stats.clone());
        offers.offer(key, lease(), WorkerId(7), &row, &files, false);
        drop(offers);
        tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .expect("the check ends")
            .unwrap();
        assert_eq!(refetch.asked(), vec![key]);
        assert_eq!((n(&stats.passed), n(&stats.failed)), (0, 1));
        assert_eq!(
            *verdicts.0.lock().unwrap(),
            vec![(WorkerId(7), Mismatch::Pieces)]
        );
        assert_ne!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
    }
}

/// Checks take workers in turn, at most `CHECKS_EACH` of a worker's at a
/// time: a worker whose checks never end holds that many of the `CHECKS`
/// slots, and another worker's result is checked beside them.
#[tokio::test]
async fn one_workers_checks_never_hold_up_anothers() {
    let mut rig = Rig::new();
    let mut refetch = KeyedRefetch::default();
    let mut slow = Vec::new();
    for i in 0..CHECKS {
        let (p, files) = prepared(&rig.store, &info_bytes(&format!("slow {i}"), false));
        rig.commit_remote(&p, 7);
        refetch.hangs.insert(p.info_hash.0);
        slow.push((p, files));
    }
    let raw = info_bytes("quick", false);
    let (quick, quick_files) = prepared(&rig.store, &raw);
    let id = rig.commit_remote(&quick, 8);
    refetch.dicts.insert(quick.info_hash.0, raw);
    let refetch = Arc::new(refetch);
    let stats = Arc::new(ReverifyStats::default());
    let (offers, run) = running(
        &rig,
        refetch.clone(),
        Arc::new(Recorded::default()),
        stats.clone(),
    );
    for (p, files) in &slow {
        offers.offer(p.info_hash, lease(), WorkerId(7), p, files, false);
    }
    offers.offer(
        quick.info_hash,
        lease(),
        WorkerId(8),
        &quick,
        &quick_files,
        false,
    );
    until("the other worker's result is checked", || {
        n(&stats.passed) == 1
    })
    .await;
    assert_eq!(rig.flags(id) & flags::REMOTE_UNVERIFIED, 0);
    let slow_asked = || {
        refetch
            .asked()
            .iter()
            .filter(|k| slow.iter().any(|(p, _)| p.info_hash == **k))
            .count()
    };
    until("the slow checks start", || slow_asked() >= CHECKS_EACH).await;
    assert_eq!(slow_asked(), CHECKS_EACH, "its share at a time");
    const { assert!(CHECKS > CHECKS_EACH) };
    offers.stop();
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("a stop ends the checks")
        .unwrap();
}

/// A worker whose checks are mostly unverifiable is flagged, once, with
/// its counts; its rows keep the bit.
#[tokio::test]
async fn a_mostly_unverifiable_worker_is_flagged_once() {
    let mut rig = Rig::new();
    let total = FLAG_AFTER as usize + 4;
    let rows: Vec<_> = (0..total)
        .map(|i| {
            let (p, files) = prepared(&rig.store, &info_bytes(&format!("dark {i}"), false));
            rig.commit_remote(&p, 7);
            (p, files)
        })
        .collect();
    let stats = Arc::new(ReverifyStats::default());
    let verdicts = Arc::new(Recorded::default());
    let (offers, run) = running(
        &rig,
        Arc::new(KeyedRefetch::default()),
        verdicts.clone(),
        stats.clone(),
    );
    for chunk in rows.chunks(PER_WORKER) {
        let done = stats.worker(WorkerId(7)).checked;
        for (p, files) in chunk {
            offers.offer(p.info_hash, lease(), WorkerId(7), p, files, false);
        }
        let want = done + chunk.len() as u64;
        until("the chunk is checked", || {
            stats.worker(WorkerId(7)).checked == want
        })
        .await;
    }
    drop(offers);
    tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the checks end")
        .unwrap();
    assert_eq!(
        *verdicts.1.lock().unwrap(),
        vec![(WorkerId(7), FLAG_AFTER, FLAG_AFTER)]
    );
    let counts = stats.worker(WorkerId(7));
    assert!(counts.flagged);
    assert_eq!(
        (counts.checked, counts.unverifiable),
        (total as u64, total as u64)
    );
    assert_eq!(n(&stats.flagged), 1);
    assert!(verdicts.0.lock().unwrap().is_empty());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// A row is cleared exactly when it equals what this server reads of the
    /// dict, whichever of its facts differs.
    #[test]
    fn a_row_is_cleared_only_if_it_equals_the_dict(
        name in "[a-z]{1,12}", stored in "[a-z]{1,12}",
        size in 0u64..3, pieces in 0u64..3, private in any::<bool>(), single in any::<bool>(),
    ) {
        let raw = info_bytes(&name, private);
        let mut rig = Rig::new();
        let (own, files) = prepared(&rig.store, &raw);
        let mut row = own.clone();
        row.name = stored;
        row.size += size;
        row.piece_count += pieces;
        row.flags &= !flags::PRIVATE;
        if single {
            row.flags ^= flags::SINGLE_FILE;
        }
        let equal = row == own;
        let id = rig.commit_remote(&row, 7);
        let refetch = Arc::new(FakeRefetch { raw: Some(raw), ..FakeRefetch::default() });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (stats, verdicts) = rt.block_on(check(&rig, refetch, |o| {
            o.offer(row.info_hash, lease(), WorkerId(7), &row, &files, false);
        }));
        prop_assert_eq!(rig.flags(id) & flags::REMOTE_UNVERIFIED == 0, equal);
        prop_assert_eq!(n(&stats.passed), u64::from(equal));
        prop_assert_eq!(verdicts.0.lock().unwrap().is_empty(), equal);
    }
}

/// A copy sent again under its lease is counted, and one that says
/// something else apart; neither is another pick. Another lease is.
#[test]
fn a_pick_is_decided_once_per_lease() {
    let store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let (p, files) = prepared(&store, &info_bytes("once", false));
    let (mut other, _) = prepared(&store, &info_bytes("twice", false));
    other.info_hash = p.info_hash;
    let stats = Arc::new(ReverifyStats::default());
    let (offers, mut rx) = Offers::channel(Arc::new(Sampler::new(KEY, 1)), stats.clone());
    let (a, b, w) = (lease(), lease(), WorkerId(7));
    offers.offer(p.info_hash, a, w, &p, &files, false);
    offers.offer(p.info_hash, a, w, &p, &files, false);
    offers.offer(p.info_hash, a, w, &other, &files, false);
    let counts = || {
        (
            n(&stats.sampled),
            n(&stats.repeated),
            n(&stats.contradicted),
        )
    };
    assert_eq!(counts(), (1, 2, 1));
    // Taken for its check: still decided.
    assert_eq!(rx.try_recv().unwrap().token, a);
    offers.offer(p.info_hash, a, w, &p, &files, false);
    assert!(rx.try_recv().is_err());
    offers.offer(p.info_hash, b, w, &p, &files, false);
    offers.offer(p.info_hash, a, WorkerId(8), &p, &files, false);
    assert_eq!(counts(), (3, 3, 1));
}

/// Waits to hand its dict over until it's told to.
struct Gated {
    raw: Vec<u8>,
    asked: Arc<tokio::sync::Notify>,
    go: Arc<tokio::sync::Notify>,
}

impl Refetch for Gated {
    fn refetch(&self, _: InfoHash) -> BoxFuture<'static, Refetched> {
        let (raw, asked, go) = (self.raw.clone(), self.asked.clone(), self.go.clone());
        Box::pin(async move {
            asked.notify_one();
            go.notified().await;
            dict(raw)
        })
    }
}

/// A row that goes, or becomes another worker's, while its dict is being
/// fetched gives no verdict, and nothing is written.
#[tokio::test]
async fn a_row_that_changes_hands_during_its_check_gives_no_verdict() {
    for (sql, kept) in [
        ("DELETE FROM torrents WHERE id = ?1", 0),
        (
            "UPDATE torrent_worker SET worker = 8 WHERE torrent_id = ?1",
            1,
        ),
        (
            "UPDATE torrents SET flags = flags & ~16384 WHERE id = ?1",
            1,
        ),
    ] {
        let mut rig = Rig::new();
        let raw = info_bytes("changes hands", false);
        let (p, files) = prepared(&rig.store, &raw);
        // Not what the dict says: a verdict, if it were still its row.
        let (mut said, _) = prepared(&rig.store, &info_bytes("something else", false));
        said.info_hash = p.info_hash;
        let id = rig.commit_remote(&said, 7);
        let gated = Arc::new(Gated {
            raw,
            asked: Arc::default(),
            go: Arc::default(),
        });
        let stats = Arc::new(ReverifyStats::default());
        let verdicts = Arc::new(Recorded::default());
        let (offers, run) = running(&rig, gated.clone(), verdicts.clone(), stats.clone());
        offers.offer(p.info_hash, lease(), WorkerId(7), &said, &files, false);
        tokio::time::timeout(Duration::from_secs(20), gated.asked.notified())
            .await
            .expect("the fetch starts");
        rig.store.connection().execute(sql, [id]).unwrap();
        let logged = rig.reindexed(id);
        gated.go.notify_one();
        drop(offers);
        tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .expect("the check ends")
            .unwrap();
        assert_eq!((n(&stats.gone), n(&stats.failed)), (1, 0), "{sql}");
        assert!(verdicts.0.lock().unwrap().is_empty(), "{sql}");
        assert_eq!(rig.reindexed(id), logged, "{sql}");
        let rows: i64 = rig
            .store
            .connection()
            .query_row("SELECT count(*) FROM torrents", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, kept, "{sql}");
    }
}

/// So does one whose dict alone would decide, whether it can't be read or
/// is another torrent's: the row is looked at again before the verdict.
#[tokio::test]
async fn a_row_gone_by_the_verdict_gives_none() {
    let not_a_dict = b"not a dict".to_vec();
    let other = info_bytes("another", false);
    for (raw, want) in [(not_a_dict, Mismatch::Invalid), (other, Mismatch::Pieces)] {
        use sha1::Digest as _;
        let key = InfoHash(sha1::Sha1::digest(&raw).into());
        for (sql, outcome) in [
            ("UPDATE torrents SET flags = flags WHERE id = ?1", "failed"),
            ("DELETE FROM torrents WHERE id = ?1", "gone"),
            (
                "UPDATE torrent_worker SET worker = 8 WHERE torrent_id = ?1",
                "gone",
            ),
            (
                "UPDATE torrents SET flags = flags | 1 WHERE id = ?1",
                "private",
            ),
        ] {
            let mut rig = Rig::new();
            let (p, files) = prepared(&rig.store, &info_bytes("goes", false));
            let id = rig.commit_remote(&p, 7);
            let gated = Arc::new(Gated {
                raw: raw.clone(),
                asked: Arc::default(),
                go: Arc::default(),
            });
            let stats = Arc::new(ReverifyStats::default());
            let verdicts = Arc::new(Recorded::default());
            let (offers, run) = running(&rig, gated.clone(), verdicts.clone(), stats.clone());
            offers.offer(key, lease(), WorkerId(7), &p, &files, false);
            tokio::time::timeout(Duration::from_secs(20), gated.asked.notified())
                .await
                .expect("the fetch starts");
            rig.store.connection().execute(sql, [id]).unwrap();
            gated.go.notify_one();
            drop(offers);
            tokio::time::timeout(Duration::from_secs(20), run)
                .await
                .expect("the check ends")
                .unwrap();
            let ended = [&stats.failed, &stats.gone, &stats.skipped_private].map(n);
            let is = |o| u64::from(outcome == o);
            assert_eq!(
                ended,
                [is("failed"), is("gone"), is("private")],
                "{want:?}: {sql}"
            );
            let named: Vec<_> = verdicts.0.lock().unwrap().iter().map(|v| v.1).collect();
            assert_eq!(named, vec![want; ended[0] as usize], "{sql}");
        }
    }
}

/// Runs a check that ends in the verdict `named` (the row was renamed, or
/// the dict is another torrent's) through trouble of this server's own:
/// `trouble` sets it up and gives back what ends it. Meanwhile the check
/// is put back, and nothing is counted against the worker; afterwards it's
/// made.
async fn put_back_through<T>(
    parses: lodestar_pipeline::parse::Parses,
    named: Mismatch,
    errors: u64,
    trouble: impl AsyncFnOnce(&Rig, &Gated) -> T,
    over: impl FnOnce(&Rig, T),
) {
    let mut rig = Rig::new();
    let raw = info_bytes("trouble here", false);
    let (p, files) = prepared(&rig.store, &raw);
    let mut row = p.clone();
    row.name.push('x');
    rig.commit_remote(&row, 7);
    let (raw, key) = match named {
        Mismatch::Name => (raw, p.info_hash),
        _ => {
            let raw = info_bytes("another", false);
            let key = Info::parse(&raw).unwrap().primary_hash();
            (raw, key)
        }
    };
    let gated = Arc::new(Gated {
        raw,
        asked: Arc::default(),
        go: Arc::default(),
    });
    let stats = Arc::new(ReverifyStats::default());
    let verdicts = Arc::new(Recorded::default());
    let (offers, queue) = Offers::channel(Arc::new(Sampler::new(KEY, 1)), stats.clone());
    let task = Reverifier {
        parses,
        refetch: gated.clone(),
        verdicts: verdicts.clone(),
        floor: Arc::new(|_: &[[u8; 20]]| false),
        store: rig.reader(),
        stats: stats.clone(),
        settle: Duration::ZERO,
    };
    let run = tokio::spawn(task.run(queue));
    let w = WorkerId(7);
    offers.offer(key, lease(), w, &row, &files, false);
    // The check starts at the first wait in here.
    let held = trouble(&rig, &gated).await;
    until("it's put back", || {
        let c = stats.worker(w);
        c.put_off + c.checked + c.gone > 0
    })
    .await;
    let c = stats.worker(w);
    assert_eq!((c.put_off, c.checked, c.unverifiable, c.gone), (1, 0, 0, 0));
    assert_eq!(n(&stats.store_errors), errors);
    assert!(verdicts.0.lock().unwrap().is_empty());
    over(&rig, held);
    gated.go.notify_one();
    until_later("it's made", || stats.worker(w).checked == 1).await;
    let c = stats.worker(w);
    assert_eq!((c.put_off, c.checked, c.unverifiable), (1, 1, 0));
    assert_eq!(*verdicts.0.lock().unwrap(), vec![(w, named)]);
    drop(offers);
    run.await.unwrap();
}

/// Waits for `f` for an hour of the test's own clock.
async fn until_later(what: &str, f: impl Fn() -> bool) {
    let end = tokio::time::Instant::now() + Duration::from_secs(3600);
    while !f() {
        assert!(tokio::time::Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Waits until `n` wait for `room`. The test's own clock stands still while
/// a check does, so this goes by the real one.
async fn in_line(what: &str, room: &lodestar_pipeline::parse::Pool, n: usize) {
    let start = std::time::Instant::now();
    while room.waiting() < n {
        let waited = start.elapsed();
        assert!(waited < Duration::from_secs(20), "not in line: {what}");
        tokio::task::yield_now().await;
    }
}

const BREAK: &str = "ALTER TABLE torrent_worker RENAME TO away";
const MEND: &str = "ALTER TABLE away RENAME TO torrent_worker";

/// A store that can't be read, before the fetch or after it, puts the
/// check back.
#[tokio::test(start_paused = true)]
async fn a_store_error_puts_the_check_back() {
    let main = || lodestar_pipeline::parse::Parses::main(16 << 20);
    let mend = |rig: &Rig, ()| rig.store.connection().execute_batch(MEND).unwrap();
    let before = async |rig: &Rig, _: &Gated| {
        rig.store.connection().execute_batch(BREAK).unwrap();
    };
    put_back_through(main(), Mismatch::Name, 1, before, mend).await;
    let after = async |rig: &Rig, gated: &Gated| {
        gated.asked.notified().await;
        rig.store.connection().execute_batch(BREAK).unwrap();
        gated.go.notify_one();
    };
    // Where the row would be compared, and where it's looked at again.
    for named in [Mismatch::Name, Mismatch::Pieces] {
        put_back_through(main(), named, 1, after, mend).await;
    }
}

/// So does no room to read the dict in, or to compare it with the row.
#[tokio::test(start_paused = true)]
async fn no_room_to_read_puts_the_check_back() {
    let main = || lodestar_pipeline::parse::Parses::main(16 << 20);
    let long = || std::time::Instant::now() + Duration::from_secs(600);

    let parses = main().with_wait(Duration::ZERO);
    let room = parses.pool().clone();
    let read = async |_: &Rig, gated: &Gated| {
        let all = room.take(room.capacity(), long()).unwrap();
        gated.go.notify_one();
        all
    };
    put_back_through(parses, Mismatch::Name, 0, read, |_, all| drop(all)).await;

    // Another asks for all the room while the dict waits to be read, so
    // it's next in line, before the comparison.
    let parses = main().with_wait(Duration::from_secs(3));
    let room = parses.pool().clone();
    let compare = async |_: &Rig, gated: &Gated| {
        let all = room.take(room.capacity(), long()).unwrap();
        gated.go.notify_one();
        in_line("the check", &room, 1).await;
        let next = std::thread::spawn({
            let room = room.clone();
            move || room.take(room.capacity(), long()).unwrap()
        });
        in_line("the other", &room, 2).await;
        drop(all);
        next
    };
    put_back_through(parses, Mismatch::Name, 0, compare, |_, next| {
        drop(next.join().unwrap());
    })
    .await;
}

/// A row that goes while its comparison waits for room gives no verdict.
#[tokio::test]
async fn a_row_gone_while_the_comparison_waits_gives_none() {
    let long = || std::time::Instant::now() + Duration::from_secs(600);
    let mut rig = Rig::new();
    let raw = info_bytes("goes late", false);
    let (p, files) = prepared(&rig.store, &raw);
    let mut row = p.clone();
    row.name.push('x');
    let id = rig.commit_remote(&row, 7);
    let parses = lodestar_pipeline::parse::Parses::main(16 << 20);
    let room = parses.pool().clone();
    let all = room.take(room.capacity(), long()).unwrap();
    let stats = Arc::new(ReverifyStats::default());
    let verdicts = Arc::new(Recorded::default());
    let (offers, queue) = Offers::channel(Arc::new(Sampler::new(KEY, 1)), stats.clone());
    offers.offer(p.info_hash, lease(), WorkerId(7), &row, &files, false);
    drop(offers);
    let task = Reverifier {
        parses,
        refetch: Arc::new(FakeRefetch {
            raw: Some(raw),
            ..FakeRefetch::default()
        }),
        verdicts: verdicts.clone(),
        floor: Arc::new(|_: &[[u8; 20]]| false),
        store: rig.reader(),
        stats: stats.clone(),
        settle: Duration::ZERO,
    };
    let run = tokio::spawn(task.run(queue));
    in_line("the check", &room, 1).await;
    let next = std::thread::spawn({
        let room = room.clone();
        move || room.take(room.capacity(), long()).unwrap()
    });
    in_line("the other", &room, 2).await;
    drop(all);
    // Read now; the comparison waits behind the other.
    let all = next.join().unwrap();
    in_line("the comparison", &room, 1).await;
    rig.store
        .connection()
        .execute("DELETE FROM torrents WHERE id = ?1", [id])
        .unwrap();
    drop(all);
    tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the check ends")
        .unwrap();
    assert_eq!((n(&stats.gone), n(&stats.failed)), (1, 0));
    assert!(verdicts.0.lock().unwrap().is_empty());
}

/// Its dict's place is a check's until its verdict: no more dicts are held
/// at once than there are places.
#[tokio::test]
async fn a_checks_place_is_its_own_until_its_verdict() {
    struct Placed(Vec<u8>, Arc<Semaphore>);
    impl Refetch for Placed {
        fn refetch(&self, _: InfoHash) -> BoxFuture<'static, Refetched> {
            let (raw, places) = (self.0.clone(), self.1.clone());
            Box::pin(async move {
                let place = places.acquire_owned().await.unwrap();
                Refetched::Dict(raw, place.into())
            })
        }
    }
    /// The places free at each verdict.
    struct Free(Arc<Semaphore>, Mutex<Vec<usize>>);
    impl Verdicts for Free {
        fn failed(&self, _: WorkerId, _: Mismatch) -> BoxFuture<'static, ()> {
            self.1.lock().unwrap().push(self.0.available_permits());
            Box::pin(async {})
        }
    }
    let mut rig = Rig::new();
    let raw = info_bytes("in its place", false);
    let (p, files) = prepared(&rig.store, &raw);
    let mut row = p.clone();
    row.name.push('x');
    rig.commit_remote(&row, 7);
    let places = Arc::new(Semaphore::new(1));
    let verdicts = Arc::new(Free(places.clone(), Mutex::default()));
    let (offers, queue) = Offers::channel(Arc::new(Sampler::new(KEY, 1)), Arc::default());
    for _ in 0..2 {
        offers.offer(p.info_hash, lease(), WorkerId(7), &row, &files, false);
    }
    drop(offers);
    let task = Reverifier {
        parses: lodestar_pipeline::parse::Parses::main(16 << 20),
        refetch: Arc::new(Placed(raw, places.clone())),
        verdicts: verdicts.clone(),
        floor: Arc::new(|_: &[[u8; 20]]| false),
        store: rig.reader(),
        stats: Arc::default(),
        settle: Duration::ZERO,
    };
    tokio::time::timeout(Duration::from_secs(20), task.run(queue))
        .await
        .expect("the checks end");
    assert_eq!(*verdicts.1.lock().unwrap(), [0, 0]);
    assert_eq!(places.available_permits(), 1);
}

/// A row whose v2 hash this server cleared (another row holds it) isn't
/// a verdict; the rest of the row still decides.
#[tokio::test]
async fn a_v2_hash_cleared_here_is_no_verdict() {
    let raw = form_bytes("both", Form::Hybrid);
    for want in [None, Some(Mismatch::Name)] {
        let mut rig = Rig::new();
        let (p, files) = prepared(&rig.store, &raw);
        let mut row = p.clone();
        row.info_hash_v2 = None;
        row.flags &= !(flags::V2 | flags::HYBRID);
        if want.is_some() {
            row.name.push('x');
        }
        rig.commit_remote(&row, 7);
        let refetch = Arc::new(FakeRefetch {
            raw: Some(raw.clone()),
            ..FakeRefetch::default()
        });
        let (stats, verdicts) = check(&rig, refetch, |o| {
            o.offer(p.info_hash, lease(), WorkerId(7), &p, &files, false);
        })
        .await;
        let named: Vec<_> = verdicts.0.lock().unwrap().iter().map(|v| v.1).collect();
        assert_eq!(named, want.into_iter().collect::<Vec<_>>());
        assert_eq!(n(&stats.unverifiable), u64::from(want.is_none()));
        assert_eq!(n(&stats.passed), 0);
    }
}
