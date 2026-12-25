//! The worker's stages built without a store (WK-7, architecture §19.4):
//! a remote worker's fetch pool, prepare stage and funnel from
//! `WorkerStages`, with a `Preparer` from dictionary bytes, and the
//! byte cap on what's queued for the coordinator (owner §1.6.5).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_cluster::{Token, WorkerId};
use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, FetchOptions, Fetched};
use lodestar_pipeline::default_filter;
use lodestar_pipeline::gate::GateStats;
use lodestar_pipeline::source_adult::AdultSources;
use lodestar_pipeline::stages::{
    ByteBudget, ByteReceiver, Charge, Closed, FETCHED_BYTES, OUTBOUND_BYTES, Outbox, Queues,
    Reports, Results, Running, Weigh, WorkerLeases, WorkerStages, byte_queue,
};
use lodestar_pipeline::wire::ResultsBatch;
use lodestar_sources::{
    BoxFuture, Discovery, Fetcher, Found, FunnelCounts, Loss, PoolConfig, Shutdown,
};
use lodestar_store::{Preparer, SourceId, StoreConfig};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

/// An info dict whose unknown `x-pad` key is `pad` bytes, so its fetched
/// dict and its prepared result each weigh at least that.
fn info(name: &str, pad: usize) -> Vec<u8> {
    to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(1 << 20)),
            (b"name".to_vec(), OwnedValue::from(name)),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 18)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 80])),
            (b"x-pad".to_vec(), OwnedValue::Bytes(vec![b'p'; pad])),
        ]
        .into_iter()
        .collect(),
    ))
}

/// An info dict of `files` files, each named in about 100 bytes: its
/// prepared result holds each as a `FileInfo`.
fn listed(name: &str, files: usize) -> Vec<u8> {
    let file = |i: usize| {
        let path = vec![OwnedValue::from(format!("{i:0>100}").as_str())];
        OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(1)),
                (b"path".to_vec(), OwnedValue::List(path)),
            ]
            .into_iter()
            .collect(),
        )
    };
    to_vec(&OwnedValue::Dict(
        [
            (
                b"files".to_vec(),
                OwnedValue::List((0..files).map(file).collect()),
            ),
            (b"name".to_vec(), OwnedValue::from(name)),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 18)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect(),
    ))
}

fn key_of(raw: &[u8]) -> InfoHash {
    InfoHash(lodestar_peer_wire::testing::Seed::v1(raw.to_vec()).info_hash)
}

/// Serves each key's dict from memory, counting fetches; a key mapped to
/// `None` is too large to fetch.
#[derive(Default)]
struct MapFetch {
    infos: Mutex<HashMap<InfoHash, Option<Vec<u8>>>>,
    calls: AtomicUsize,
}

impl Fetcher for MapFetch {
    fn fetch(
        &self,
        _peer: SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let info = self.infos.lock().unwrap().get(&key).cloned();
        Box::pin(async move {
            match info {
                Some(Some(info)) => Ok(Fetched {
                    info,
                    v2: false,
                    encrypted: false,
                    pex: Vec::new(),
                    client: None,
                }),
                Some(None) => Err(FailureKind::Oversize),
                None => Err(FailureKind::Refused),
            }
        })
    }
}

/// What a remote worker's session would be told.
#[derive(Default)]
struct Told(Mutex<Vec<(InfoHash, Token, Loss)>>);

impl Reports for Told {
    fn lost(&self, key: &InfoHash, token: Token, loss: Loss) -> bool {
        self.0.lock().unwrap().push((*key, token, loss));
        true
    }
}

struct Worker {
    running: Running,
    discoveries: mpsc::Sender<Discovery>,
    leases: Arc<WorkerLeases>,
    stop: watch::Sender<bool>,
}

const WORKER: WorkerId = WorkerId(7);

fn source() -> SourceId {
    SourceId::new(1).unwrap()
}

/// A worker's stages: no store anywhere, only a dictionary-less preparer
/// at the store's defaults.
fn worker(
    fetcher: Arc<MapFetch>,
    reports: Arc<Told>,
    filter: Arc<lodestar_filter::Handle>,
    pool: PoolConfig,
    queues: Queues,
    out: impl Outbox<Results>,
) -> Worker {
    let defaults = StoreConfig::default();
    let leases = Arc::new(WorkerLeases::default());
    let (tx, rx) = mpsc::channel(1024);
    let (stop, shutdown) = Shutdown::new();
    let running = WorkerStages {
        oversize: Arc::default(),
        parses: lodestar_pipeline::parse::Parses::main(16 << 20),
        worker: WORKER,
        pool,
        fetcher,
        peer_finders: Vec::new(),
        weights: HashMap::new(),
        restore: Vec::new(),
        preparer: Preparer::from_dict(None, defaults.compression_level, defaults.archive_raw),
        filter,
        reports,
        leases: leases.clone(),
        funnel: Arc::new(FunnelCounts::default()),
        gate: Arc::new(GateStats::new(0)),
        stats: Arc::default(),
        adult: AdultSources::default(),
        queues,
    }
    .spawn(rx, shutdown, out);
    Worker {
        running,
        discoveries: tx,
        leases,
        stop,
    }
}

impl Worker {
    /// Claims (here: a lease the test grants) and hands the key to the pool
    /// with a peer that has it.
    async fn found(&self, key: InfoHash, token: u64) {
        self.leases.insert(key, Token(token));
        let mut found = Found::key(key, 0);
        // Peers of its own for each key (documentation addresses), so
        // fetches aren't held by the per-address connection cap. This pool
        // has no peer finder, so the pool's address limits don't apply.
        // Three, each in a network of its own: a key is lost for its
        // dict's size only once peers in three networks have said so.
        let net = token as u16;
        found.peers = (0..3)
            .map(|n| {
                std::net::SocketAddr::from(([0x2001, 0xdb8, net + n * 0x100, 0, 0, 0, 0, 1], 6881))
            })
            .collect();
        self.discoveries
            .send(Discovery {
                source: source(),
                found,
                at: 1_700_000_000,
                reply: false,
            })
            .await
            .unwrap();
    }
}

/// Waits for `done` for at most 10 s, polling, and fails with what it saw.
async fn until(what: &str, mut done: impl FnMut() -> bool, saw: impl Fn() -> String) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(
            Instant::now() < deadline,
            "timed out: {what}; saw {}",
            saw()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn recv(rx: &mut ByteReceiver<Results>) -> Results {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("a result within 10 s")
        .expect("open")
        .into_inner()
}

/// A worker fetches, prepares and judges with no store: a usable dict
/// becomes its result under the lease's token and the worker's id; a hash
/// on the floor's list and unusable metainfo (the prepare stage's losses)
/// and a dict too large to fetch (the pool's, through the funnel) are
/// reported lost under their tokens; and no lease is left behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_prepares_without_a_store() {
    let fetcher = Arc::new(MapFetch::default());
    let told = Arc::new(Told::default());
    let filter = Arc::new(default_filter());
    let raws = [info("Fine", 16), info("Floor", 16), b"de".to_vec()];
    let keys: Vec<InfoHash> = raws.iter().map(|r| key_of(r)).collect();
    for (k, r) in keys.iter().zip(&raws) {
        fetcher.infos.lock().unwrap().insert(*k, Some(r.clone()));
    }
    let huge = InfoHash([0xee; 20]);
    fetcher.infos.lock().unwrap().insert(huge, None);
    filter.update(|core| {
        core.cs
            .add_hash(keys[1].0, lodestar_filter::Origin::Imported)
    });
    let (out, mut rx) = byte_queue(OUTBOUND_BYTES, 64);
    let w = worker(
        fetcher.clone(),
        told.clone(),
        filter,
        PoolConfig::default(),
        Queues::worker(),
        out,
    );
    for (n, k) in keys.iter().enumerate() {
        w.found(*k, 100 + n as u64).await;
    }
    w.found(huge, 103).await;
    let r = recv(&mut rx).await;
    assert_eq!(r.key, keys[0]);
    assert_eq!(r.token, Token(100));
    assert_eq!(r.worker, WORKER);
    assert_eq!(r.torrent.name, "Fine");
    assert_eq!(r.torrent.files.dict_id, None);
    assert!(r.weigh() > 16, "a result weighs its heap");
    let torrent = r.torrent.clone();
    let (key, token) = (r.key, r.token);
    // It fits the wire: WK-6's codec carries it and gives it back.
    let batch = ResultsBatch {
        batch: 1,
        records: vec![r.into_record()],
    };
    let back = ResultsBatch::decode(&batch.encode().unwrap()).unwrap();
    assert_eq!(back, batch);
    let rec = &back.records[0];
    assert_eq!((rec.key, rec.token, &rec.torrent), (key, token, &torrent));
    assert_eq!(rec.action, None);
    until(
        "the three losses reported",
        || told.0.lock().unwrap().len() == 3,
        || format!("{:?}", told.0.lock().unwrap()),
    )
    .await;
    let mut lost = told.0.lock().unwrap().clone();
    lost.sort_by_key(|(_, t, _)| t.0);
    assert_eq!(
        lost,
        vec![
            (keys[1], Token(101), Loss::Blocked),
            (keys[2], Token(102), Loss::Invalid),
            (huge, Token(103), Loss::Oversize),
        ]
    );
    assert!(w.leases.is_empty());
    // Stopped, the pool ends and the prepare stage after it.
    w.stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), w.running.pool_task)
        .await
        .expect("the pool stops")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), w.running.prepare)
        .await
        .expect("the prepare stage ends")
        .unwrap();
}

/// An outbox with a byte budget and no queue, as a worker's sealing is:
/// records what's charged at once at most, and each result sent.
struct Budgeted {
    budget: ByteBudget,
    /// Charged now, and the most so far.
    charged: Arc<Mutex<(usize, usize)>>,
    /// Results prepared while others took all of the budget.
    beside: Arc<AtomicUsize>,
    sent: mpsc::UnboundedSender<InfoHash>,
}

impl Budgeted {
    fn count(&self, bytes: usize) {
        let mut c = self.charged.lock().unwrap();
        c.0 += bytes;
        c.1 = c.1.max(c.0);
    }
}

impl Outbox<Results> for Budgeted {
    async fn send(&self, item: Results) -> Result<(), Closed> {
        self.sent.send(item.key).map_err(|_| Closed)
    }

    fn try_charge(&self, bytes: usize) -> Result<Option<Charge>, Closed> {
        if !self.budget.has_room() {
            self.beside.fetch_add(1, Ordering::SeqCst);
        }
        let charge = self.budget.try_charge(bytes);
        if charge.is_some() {
            self.count(bytes);
        }
        Ok(charge)
    }

    fn has_room(&self) -> bool {
        self.budget.has_room()
    }

    async fn charge(&self, bytes: usize) -> Result<Charge, Closed> {
        let charge = self.budget.charge(bytes).await;
        self.count(bytes);
        Ok(charge)
    }

    async fn send_charged(&self, r: Results, charge: Charge, bytes: usize) -> Result<(), Closed> {
        let sent = self.send(r).await;
        self.charged.lock().unwrap().0 -= bytes;
        drop(charge);
        sent
    }
}

/// Results wait for their turn within the budget: six in a row at its edge
/// go one by one, small ones share it, and one larger than all of it goes
/// alone, before the next torrent is prepared. None waits for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn results_go_out_within_their_budget() {
    const BUDGET: usize = 1 << 20;
    // Each file weighs about 250 bytes: how much is charged at once, at
    // least and at most.
    for (files, least, most) in [
        (vec![2_600; 6], BUDGET / 2, BUDGET),
        (vec![500; 20], BUDGET / 2, BUDGET),
        (vec![2, 10_000, 2, 2], 2 * BUDGET, 4 * BUDGET),
        (vec![10_000; 2], 2 * BUDGET, 4 * BUDGET),
    ] {
        let fetcher = Arc::new(MapFetch::default());
        let keys: Vec<InfoHash> = (files.iter().enumerate())
            .map(|(i, files)| {
                let raw = listed(&format!("Torrent {i}"), *files);
                let k = key_of(&raw);
                fetcher.infos.lock().unwrap().insert(k, Some(raw));
                k
            })
            .collect();
        let charged = Arc::new(Mutex::new((0, 0)));
        let beside = Arc::new(AtomicUsize::new(0));
        let (sent, mut got) = mpsc::unbounded_channel();
        let out = Budgeted {
            budget: ByteBudget::new(BUDGET),
            charged: charged.clone(),
            beside: beside.clone(),
            sent,
        };
        let told = Arc::new(Told::default());
        // All in one batch, however slowly they're fetched.
        let queues = Queues {
            fetched_bytes: Some(64 << 20),
            batch_wait: Duration::from_millis(200),
            ..Queues::worker()
        };
        let pool = PoolConfig::default();
        let w = worker(
            fetcher,
            told.clone(),
            Arc::new(default_filter()),
            pool,
            queues,
            out,
        );
        for (n, k) in keys.iter().enumerate() {
            w.found(*k, 1 + n as u64).await;
        }
        let mut all: Vec<InfoHash> = Vec::new();
        while all.len() < keys.len() {
            let k = tokio::time::timeout(Duration::from_secs(20), got.recv()).await;
            all.push(k.expect("a result waits for ever").expect("open"));
        }
        all.sort_by_key(|k| k.0);
        let mut want = keys.clone();
        want.sort_by_key(|k| k.0);
        assert_eq!(all, want);
        assert!(told.0.lock().unwrap().is_empty());
        until(
            "nothing charged",
            || charged.lock().unwrap().0 == 0,
            || format!("{:?}", charged.lock().unwrap()),
        )
        .await;
        let peak = charged.lock().unwrap().1;
        let bounds = least..=most;
        assert!(bounds.contains(&peak), "{peak} charged at once: {bounds:?}");
        assert_eq!(
            beside.load(Ordering::SeqCst),
            0,
            "prepared beside a full budget"
        );
    }
}

/// A stalled link pauses fetching: with nobody reading what's queued for
/// the coordinator, the queue stays within its cap and the pool stops at
/// what the two capped queues and its sockets can hold, far short of what
/// was found. Once the link moves again every key arrives.
///
/// On paused time: the fetcher answers at once, so the clock moves only
/// when every task is idle (and no prepare batch is running), which is
/// the point where the pool has stalled.
#[tokio::test(start_paused = true)]
async fn a_stalled_link_pauses_fetching() {
    const KEYS: usize = 400;
    const PAD: usize = 4096;
    const CAP: usize = 64 << 10;
    const SOCKETS: usize = 4;
    let fetcher = Arc::new(MapFetch::default());
    let told = Arc::new(Told::default());
    let keys: Vec<InfoHash> = (0..KEYS)
        .map(|i| {
            let raw = info(&format!("Torrent {i}"), PAD);
            let k = key_of(&raw);
            fetcher.infos.lock().unwrap().insert(k, Some(raw));
            k
        })
        .collect();
    let (out, mut rx) = byte_queue(CAP, 1024);
    let queues = Queues {
        fetched_bytes: Some(CAP),
        ..Queues::worker()
    };
    let pool = PoolConfig {
        max_sockets: SOCKETS,
        ..PoolConfig::default()
    };
    let w = worker(
        fetcher.clone(),
        told.clone(),
        Arc::new(default_filter()),
        pool,
        queues,
        out.clone(),
    );
    for (n, k) in keys.iter().enumerate() {
        w.found(*k, n as u64 + 1).await;
    }
    // Every item weighs more than PAD, so each capped queue holds at most
    // CAP / PAD of them, plus one in the pool's channel, one in the
    // forwarder's hand and one per socket.
    let bound = 2 * (CAP / PAD + 1) + 2 + SOCKETS;
    until(
        "the outbound queue to fill",
        || out.queued_bytes() + 2 * PAD > CAP,
        || format!("{} bytes", out.queued_bytes()),
    )
    .await;
    // The pool runs on as far as it can before the paused clock moves.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(out.queued_bytes() <= CAP, "{} > {CAP}", out.queued_bytes());
    let calls = fetcher.calls.load(Ordering::SeqCst);
    assert!(
        calls <= bound,
        "{calls} fetches with the link stalled, bound {bound}"
    );
    assert!(told.0.lock().unwrap().is_empty(), "nothing lost");

    // The link moves: everything arrives, once each, within the cap.
    let mut seen = std::collections::HashSet::new();
    while seen.len() < KEYS {
        assert!(out.queued_bytes() <= CAP);
        let r = recv(&mut rx).await;
        assert_eq!(
            r.token.0,
            keys.iter().position(|k| *k == r.key).unwrap() as u64 + 1
        );
        assert!(seen.insert(r.key), "once each");
    }
    assert_eq!(fetcher.calls.load(Ordering::SeqCst), KEYS);
    assert!(w.leases.is_empty());
}

/// What a remote worker's stages add to plan Q5's memory estimate, against
/// the owner's 256 MB (§1.6.5; MB = 10⁶ bytes, the stricter reading).
///
/// Q5 already counts the outbound queue (8 MiB) and "prepare and filter
/// snapshot ≤ 40 MiB", which takes the prepared rows (about 3× their
/// dicts at most: a file is a `FileInfo` with its own strings). The stages
/// add the fetched queue. Q5 with a have-filter swap is 223 MiB; with the
/// fetched queue it's 227 MiB, about 238 MB.
///
/// **It assumes no dict is larger than `FETCHED_BYTES`.** A queue lets an
/// item over its cap through alone, so the real fetched cap is
/// `max(FETCHED_BYTES, max_metadata)`, and an oversized dict's rows
/// (about 3×) and its result (past the outbound cap) come with it: with
/// today's 16 MiB `max_metadata`, about 64–112 MiB more. WK-10 caps it:
/// a worker `max_metadata` of at most `FETCHED_BYTES`, or a budget that
/// covers the oversized case.
///
/// Not in it either, and capped by `X-fetch-pool-bytes`: one dict in the
/// pool's channel, one in the forwarder's hand, and the dict of every
/// fetch the pool finished while waiting on its output (up to
/// `max_sockets`), each up to `max_metadata`. At today's defaults (400
/// sockets, 16 MiB) that's about 6.3 GiB; the test states the headroom
/// that leaves.
#[test]
fn the_worker_queues_fit_the_budget() {
    const MIB: usize = 1 << 20;
    const BUDGET: usize = 256 * 1_000_000;
    let q = Queues::worker();
    assert_eq!(q.fetched_bytes, Some(FETCHED_BYTES));
    assert_eq!(FETCHED_BYTES, 4 * MIB);
    assert_eq!(OUTBOUND_BYTES, 8 * MIB);
    // Q5: pool 46, have-filter 31 during a swap, inbound 8, outbound 8,
    // DHT and routing 60, prepare and filter snapshot 40, runtime 30.
    let q5 = (46 + 31 + 8 + OUTBOUND_BYTES / MIB + 60 + 40 + 30) * MIB;
    assert_eq!(q5, 223 * MIB);
    let steady = q5 + FETCHED_BYTES;
    assert!(steady <= BUDGET, "{} MB", steady / 1_000_000);
    // The fetched queue's rows fit in Q5's prepare line.
    const { assert!(3 * FETCHED_BYTES <= 40 * MIB) };
    // The assumption: a dict over the fetched cap passes it alone, so the
    // estimate holds only for dicts of at most FETCHED_BYTES. Today's
    // default allows larger ones; WK-10 lowers it on a worker or budgets
    // for them.
    let largest = FetchOptions::default().max_metadata;
    assert!(largest > FETCHED_BYTES, "the oversized case is WK-10's");
    let oversized = largest.max(FETCHED_BYTES) * 4 + largest.max(OUTBOUND_BYTES) - FETCHED_BYTES;
    assert!(steady + oversized > BUDGET, "and it doesn't fit as is");

    // The pool's side at today's defaults doesn't fit…
    let held_by_pool = |sockets: usize, max_metadata: usize| (2 + sockets) * max_metadata;
    let defaults = held_by_pool(
        PoolConfig::default().max_sockets,
        FetchOptions::default().max_metadata,
    );
    assert!(steady + defaults > BUDGET, "X-fetch-pool-bytes caps it");
    // What's left for it: about 18 MB, so the pool's cap is on the bytes
    // it holds in finished fetches, not only their count.
    let headroom = BUDGET - steady;
    assert!(headroom >= 16 * 1_000_000, "{} MB", headroom / 1_000_000);
}
