//! Re-verification of remote workers' results (WK-13b,
//! `lodestar_pipeline::reverify`): the sampler's rate and stability, the
//! offer's private and full-queue rules, and the check's verdicts on a
//! real store: a matching result loses `REMOTE_UNVERIFIED` on its row only,
//! a lying worker is quarantined and its row keeps the bit, and no dict,
//! a dict for another key or a row that isn't the worker's gives no
//! verdict.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::FileInfo;
use lodestar_cluster::WorkerId;
use lodestar_metainfo::{Info, InfoHash};
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::enrich::file_infos;
use lodestar_pipeline::reverify::{
    Claim, Floor, Mismatch, ONE_IN, Offers, PoolRefetch, QUEUE, Refetch, Reverifier, ReverifyStats,
    Sampler, Verdicts,
};
use lodestar_sources::{BoxFuture, Fetcher, PeerRequest};
use lodestar_store::{Prepared, PreparedTorrent, SourceId, Store, StoreConfig, WriteBatch, flags};
use tokio::sync::mpsc;

const T: i64 = 1_700_000_000;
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

/// Hands back a fixed dict (or none) and counts its calls.
#[derive(Default)]
struct FakeRefetch {
    raw: Option<Vec<u8>>,
    calls: AtomicU64,
}

impl Refetch for FakeRefetch {
    fn refetch(&self, _: InfoHash) -> BoxFuture<'static, Option<Vec<u8>>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let raw = self.raw.clone();
        Box::pin(async move { raw })
    }
}

#[derive(Default)]
struct Recorded(Mutex<Vec<(WorkerId, Mismatch)>>);

impl Verdicts for Recorded {
    fn failed(&self, w: WorkerId, m: Mismatch) -> BoxFuture<'static, ()> {
        self.0.lock().unwrap().push((w, m));
        Box::pin(async {})
    }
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
        sampler,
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
    offers.offer(private.info_hash, w, &private, &files, false);
    private.flags &= !flags::PRIVATE;
    private.flags |= flags::PRIVATE_SOURCE;
    offers.offer(private.info_hash, w, &private, &files, false);
    // Only private sources reported it, by the coordinator's own record.
    offers.offer(p.info_hash, w, &p, &files, true);
    assert_eq!(n(&stats.skipped_private), 3);
    assert!(rx.try_recv().is_err());
    for _ in 0..QUEUE + 5 {
        offers.offer(p.info_hash, w, &p, &files, false);
    }
    assert_eq!(n(&stats.dropped), 5);
    assert_eq!(n(&stats.sampled), QUEUE as u64 + 8);
    let c: Claim = rx.try_recv().unwrap();
    assert_eq!((c.key, c.worker), (p.info_hash, w));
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
        o.offer(p.info_hash, WorkerId(7), &p, &files, false);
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
            o.offer(key, WorkerId(7), &said, &files, false);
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
        o.offer(p.info_hash, WorkerId(7), &p, &files, false);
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
        o.offer(p.info_hash, WorkerId(7), &p, &files, false);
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
        o.offer(p.info_hash, WorkerId(7), &p, &files, false);
    })
    .await;
    assert_eq!((n(&stats4.unverifiable), n(&stats4.failed)), (1, 0));

    // Worker 7 offered a row worker 8 wrote, and a key nobody stored:
    // nothing is fetched.
    let unused = Arc::new(FakeRefetch::default());
    let (stats3, verdicts3) = check(&rig, unused.clone(), |o| {
        o.offer(theirs.info_hash, WorkerId(7), &theirs, &theirs_files, false);
        let mut gone = theirs.clone();
        gone.info_hash = InfoHash([9; 20]);
        o.offer(gone.info_hash, WorkerId(7), &gone, &theirs_files, false);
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
        o.offer(p.info_hash, WorkerId(7), &p, &files, false);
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

/// The production fetcher asks each peer finder, passes over the peers the
/// fetcher's policy refuses, and tries the rest in turn until one answers;
/// with no peers, no dict.
#[tokio::test]
async fn the_pool_refetch_asks_the_finders_and_tries_the_peers() {
    let raw = info_bytes("pool", false);
    let key = Info::parse(&raw).unwrap().primary_hash();
    let addr = |p: u16| SocketAddr::from(([192, 0, 2, 1], p));
    let (dead, refused, good) = (addr(1), addr(2), addr(3));
    let calls = Arc::new(AtomicU64::new(0));
    let fetcher = Arc::new(TableFetcher {
        dicts: vec![(good, raw.clone()), (refused, raw.clone())],
        refused,
        calls: calls.clone(),
    });
    let (finder, mut requests) = mpsc::channel::<PeerRequest>(4);
    let answering = tokio::spawn(async move {
        while let Some(r) = requests.recv().await {
            assert_eq!(r.key, key);
            assert!(r.session.is_none() && r.permit.is_none());
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = r.admit.send(Some(rx));
            let _ = tx.send(vec![dead, refused, dead, good]);
        }
    });
    let refetch = PoolRefetch {
        fetcher: fetcher.clone(),
        finders: vec![finder],
        lookup_wait: Duration::from_secs(30),
        peers: 8,
    };
    assert_eq!(refetch.refetch(key).await, Some(raw));
    // `dead` once (deduplicated), never `refused`, then `good`.
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    drop(refetch);
    answering.await.unwrap();

    // No finder answers: nothing to fetch from.
    let (finder, requests) = mpsc::channel::<PeerRequest>(4);
    drop(requests);
    let refetch = PoolRefetch {
        fetcher,
        finders: vec![finder],
        lookup_wait: Duration::from_secs(30),
        peers: 8,
    };
    assert_eq!(refetch.refetch(key).await, None);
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
        o.offer(p.info_hash, WorkerId(7), &p, &files, false);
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
        o.offer(p.info_hash, WorkerId(7), &p, &files, false);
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
    offers.offer(p.info_hash, WorkerId(7), &p, &files, false);
    offers.offer(p.info_hash, WorkerId(7), &p, &files, false);
    let task = Reverifier {
        parses: lodestar_pipeline::parse::Parses::main(16 << 20),
        sampler,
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
    fn refetch(&self, _: InfoHash) -> BoxFuture<'static, Option<Vec<u8>>> {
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
    offers.offer(p.info_hash, WorkerId(7), &p, &files, false);
    let task = Reverifier {
        parses: lodestar_pipeline::parse::Parses::main(16 << 20),
        sampler,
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
