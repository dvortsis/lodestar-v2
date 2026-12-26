//! M8-CHAOS-4: single-machine parity (architecture §19.8). With only the
//! built-in worker, the pipeline does what the pipeline before the cluster
//! did.
//!
//! # The reference
//! Allowing workers or not isn't a before and after: a key goes through an
//! in-process lease either way. The leases came with #23 (56e19e4b), so
//! [`Direct`] is the wiring of its parent, `82a51e00`: intake asks the
//! have-filter, `pool::spawn` fetches, one transaction parses and stores,
//! and the pool's queue is saved. No lease, token, coordinator or worker
//! stage. It runs on today's pool and store, so a difference is the lease
//! path's, and a change to the pool or the store since then isn't seen.
//! It differs from `82a51e00` in what can't change an end state here: one
//! task does intake and writing, the have-filter is exact, a transaction
//! stores one torrent, the queue is saved at the stop only, and it writes
//! no rollups and no start or stop events.
//!
//! # The script
//! Each seed gives a list of keys, each with a fate ([`Fate`]), found by
//! two scripted sources; a scripted fetcher and peer finder answer for the
//! network. The three arms ([`Direct`], the pipeline with workers off, and
//! with workers allowed and none joined) run the same script, are stopped
//! with keys still waiting, and are started again. What's compared is the
//! end state ([`Outcome`]). Where it depends on the order of two finds, the
//! script waits for the first one's effect; every wait is for a condition,
//! with a deadline. The two deliberate differences are applied to the
//! reference ([`refusing_before_the_fetch`], [`counting_every_find`]).
//!
//! Long seeds: `LODESTAR_CHAOS_SEEDS=<first>..<end>` (hexadecimal or
//! decimal, end exclusive) with `cargo test -p lodestar-crawler-sim --test
//! chaos_parity -- --ignored`, as `chaos_smoke`'s.
//!
//! Speed is `bench/tests/cluster_ingest.rs`'s.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_cluster::WorkerId;
use lodestar_metainfo::{Info, InfoHash};
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::metric::STORED;
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_sources::pool::{self, FetchedKey, PoolIo};
use lodestar_sources::{
    BoxFuture, Consent, Discovery, Fetcher, Found, Funnel, FunnelCounts, Kind, Loss, Manifest,
    Network, PeerRequest, PluginError, PoolConfig, PoolHandle, Priority, Risk, Shutdown, SourceCtx,
    SourcePlugin, Stage,
};
use lodestar_store::{
    CohortCount, NewTorrent, QueuedKey, SourceId, Store, StoreConfig, Touch, WriteBatch, flags,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

const SEEDS: std::ops::RangeInclusive<u64> = 0x1..=0x8;
/// Keys with each fate in a seed's script.
const PER_FATE: usize = 3;
const DEADLINE: Duration = Duration::from_secs(30);
const PLUGINS: [&str; 3] = ["alpha", "beta", "finder"];
const BETA: usize = 1;

// ── The script ──────────────────────────────────────────────────────────

/// What becomes of a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Fate {
    /// Its one peer serves it.
    Served,
    /// Its first peer refuses, its second serves it.
    SecondPeer,
    /// Every peer fails, in this way.
    Fails(FailureKind),
    /// Nobody has it.
    NoPeers,
    /// Its peer serves metainfo that can't be used.
    Unusable,
    /// On the blocklist.
    Blocked,
    /// Held (a tombstone).
    Held,
    /// Stored before the first start, and found by both sources.
    Stored,
    /// Found by the second source too, which brings its only peer.
    Both,
    /// Served, then found again by the second source.
    Again,
    /// Waits for peers at the stop, and gets them after the restart.
    Waits,
    /// As `Waits`, found by both sources meanwhile; nobody has it after
    /// the restart either.
    WaitsForNothing,
    /// Served, and found last, by beta: once it's stored, beta's finds
    /// before it have been through.
    Last,
}

const FATES: [Fate; 15] = [
    Fate::Served,
    Fate::SecondPeer,
    Fate::Fails(FailureKind::Refused),
    Fate::Fails(FailureKind::Unreachable),
    Fate::Fails(FailureKind::TimedOut),
    Fate::NoPeers,
    Fate::Unusable,
    Fate::Blocked,
    Fate::Held,
    Fate::Stored,
    Fate::Both,
    Fate::Again,
    Fate::Waits,
    Fate::WaitsForNothing,
    Fate::Last,
];

impl Fate {
    fn waits(self) -> bool {
        matches!(self, Fate::Waits | Fate::WaitsForNothing)
    }

    /// The other source finds it too.
    fn found_twice(self) -> bool {
        use Fate::{Again, Both, Stored, WaitsForNothing};
        matches!(self, Both | Again | Stored | WaitsForNothing)
    }
}

#[derive(Debug, Clone)]
struct Key {
    hash: InfoHash,
    fate: Fate,
    /// The source that finds it first (0 or 1).
    first: usize,
    strategy: u8,
    info: Vec<u8>,
    good: SocketAddr,
    bad: SocketAddr,
}

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

fn info_dict(name: &str, files: u64, rng: &mut Rng) -> Vec<u8> {
    let files = (0..files)
        .map(|i| {
            let path = OwnedValue::from(format!("{name} {i}.mkv").as_str());
            OwnedValue::Dict(BTreeMap::from([
                (
                    b"length".to_vec(),
                    OwnedValue::Int(1 + rng.below(1 << 30) as i64),
                ),
                (b"path".to_vec(), OwnedValue::List(vec![path])),
            ]))
        })
        .collect();
    to_vec(&OwnedValue::Dict(BTreeMap::from([
        (b"files".to_vec(), OwnedValue::List(files)),
        (b"name".to_vec(), OwnedValue::from(name)),
        (b"piece length".to_vec(), OwnedValue::Int(1 << 18)),
        (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 80])),
    ])))
}

/// The keys of `seed`, in the order they're found.
fn script(seed: u64) -> Vec<Key> {
    let mut rng = Rng(seed);
    let mut keys: Vec<Key> = (0..FATES.len() * PER_FATE)
        .map(|i| {
            let fate = FATES[i % FATES.len()];
            let files = 1 + rng.below(4);
            let mut info = info_dict(&format!("Title {seed:x} {i}"), files, &mut rng);
            let hash = Info::parse(&info).expect("metainfo").primary_hash();
            if fate == Fate::Unusable {
                info = b"d4:name5:Titlee".to_vec();
            }
            let peer = |port| SocketAddr::from(([198, 51, 100, i as u8 + 1], port));
            Key {
                hash,
                fate,
                first: match fate {
                    Fate::Last => BETA,
                    _ => rng.below(2) as usize,
                },
                strategy: rng.below(3) as u8,
                info,
                good: peer(6881),
                bad: peer(6882),
            }
        })
        .collect();
    for i in (1..keys.len()).rev() {
        keys.swap(i, rng.below(i as u64 + 1) as usize);
    }
    keys
}

/// The peers the first find of `k` brings, or the other source's.
fn peers(k: &Key, first: bool) -> Vec<SocketAddr> {
    match k.fate {
        Fate::Both if !first => vec![k.good],
        _ if !first => vec![],
        Fate::SecondPeer => vec![k.bad, k.good],
        Fate::Fails(_) => vec![k.bad],
        Fate::NoPeers | Fate::Stored | Fate::Both | Fate::Waits | Fate::WaitsForNothing => vec![],
        _ => vec![k.good],
    }
}

/// One unusable and one blocked key: beta finds them again once they're
/// lost.
fn found_again(keys: &[Key]) -> [&Key; 2] {
    [Fate::Unusable, Fate::Blocked].map(|f| keys.iter().find(|k| k.fate == f).unwrap())
}

/// The scripted network: every fetch is logged, and the peer finder answers
/// from the script.
struct Net {
    keys: HashMap<InfoHash, Key>,
    fetches: Mutex<BTreeMap<InfoHash, u32>>,
}

impl Net {
    fn new(keys: &[Key]) -> Arc<Net> {
        Arc::new(Net {
            keys: keys.iter().map(|k| (k.hash, k.clone())).collect(),
            fetches: Mutex::default(),
        })
    }

    /// The finder's answer: `None` leaves the lookup open.
    fn lookup(&self, key: &InfoHash, restarted: bool) -> Option<Vec<SocketAddr>> {
        let k = &self.keys[key];
        match k.fate {
            Fate::Both => None,
            f if f.waits() && !restarted => None,
            Fate::Waits => Some(vec![k.good]),
            Fate::Fails(_) => Some(vec![k.bad]),
            _ => Some(vec![]),
        }
    }

    /// Answers the pool's lookups until it stops asking.
    async fn find(self: Arc<Net>, mut asked: mpsc::Receiver<PeerRequest>, restarted: bool) {
        let mut open = Vec::new();
        while let Some(r) = asked.recv().await {
            let (done, rx) = oneshot::channel();
            let _ = r.admit.send(Some(rx));
            match self.lookup(&r.key, restarted) {
                Some(peers) => drop(done.send(peers)),
                None => open.push(done),
            }
        }
    }
}

impl Fetcher for Net {
    fn fetch(
        &self,
        peer: SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        *self.fetches.lock().unwrap().entry(key).or_default() += 1;
        let k = &self.keys[&key];
        let result = match k.fate {
            Fate::Fails(how) => Err(how),
            _ if peer == k.bad => Err(FailureKind::Refused),
            _ => Ok(Fetched {
                info: k.info.clone(),
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            }),
        };
        Box::pin(async move { result })
    }
}

fn pool_config() -> PoolConfig {
    PoolConfig {
        // Longer than the run: an open lookup ends with the stop only.
        lookup_wait: Duration::from_secs(600),
        retry_backoff: Duration::from_millis(20),
        max_attempts: 2,
        ..PoolConfig::default()
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_secs() as i64
}

// ── The pipeline before the cluster ─────────────────────────────────────

/// `82a51e00`'s wiring, without its plugins' tasks (see the module docs).
struct Direct {
    ids: Vec<SourceId>,
    finds: mpsc::Sender<Discovery>,
    pool: PoolHandle,
    have: Arc<Mutex<HashSet<InfoHash>>>,
    stop: watch::Sender<bool>,
    pool_task: JoinHandle<Vec<QueuedKey>>,
    writer: JoinHandle<Store>,
}

struct DirectWriter {
    store: Store,
    have: Arc<Mutex<HashSet<InfoHash>>>,
    funnel: Arc<FunnelCounts>,
    blocklist: HashSet<InfoHash>,
}

impl Direct {
    fn start(net: &Arc<Net>, mut store: Store, restarted: bool) -> Direct {
        let ids = PLUGINS
            .iter()
            .map(|p| store.register_source(p, "1", now()).unwrap())
            .collect();
        let queue = store.load_fetch_queue().unwrap();
        let have: Arc<Mutex<HashSet<InfoHash>>> = Arc::default();
        store
            .for_each_swarm_hash(|h| have.lock().unwrap().extend([h]))
            .unwrap();
        let (stop, shutdown) = Shutdown::new();
        let (finds, found) = mpsc::channel(256);
        let (to_pool, discoveries) = mpsc::channel(256);
        let (out, fetched) = mpsc::channel(64);
        let (finder, asked) = mpsc::channel(1024);
        tokio::spawn(net.clone().find(asked, restarted));
        let funnel = Arc::new(FunnelCounts::default());
        let (pool, pool_task) = pool::spawn(
            pool_config(),
            net.clone(),
            PoolIo {
                discoveries,
                peer_finders: vec![finder],
                out,
                funnel: funnel.clone(),
                shutdown,
            },
            HashMap::new(),
            queue,
        );
        let blocked = |k: &&Key| matches!(k.fate, Fate::Blocked | Fate::Held);
        let writer = DirectWriter {
            store,
            have: have.clone(),
            funnel,
            blocklist: net.keys.values().filter(blocked).map(|k| k.hash).collect(),
        };
        Direct {
            ids,
            finds,
            pool,
            have,
            stop,
            pool_task,
            writer: tokio::spawn(writer.run(found, to_pool, fetched)),
        }
    }

    async fn stop(self) -> Store {
        let _ = self.stop.send(true);
        let queue = self.pool_task.await.unwrap();
        drop(self.finds);
        let mut store = self.writer.await.unwrap();
        store.save_fetch_queue(&queue).unwrap();
        store
    }
}

impl DirectWriter {
    /// Intake and writer, until the pool has stopped.
    async fn run(
        mut self,
        mut found: mpsc::Receiver<Discovery>,
        to_pool: mpsc::Sender<Discovery>,
        mut fetched: mpsc::Receiver<FetchedKey>,
    ) -> Store {
        let mut flush = tokio::time::interval(Duration::from_millis(20));
        loop {
            tokio::select! {
                Some(d) = found.recv() => {
                    if !self.have.lock().unwrap().contains(&d.found.key) {
                        let _ = to_pool.send(d).await;
                        continue;
                    }
                    self.write(&[], &[Touch {
                        hash: d.found.key,
                        sources: 1 << d.source.get(),
                        at: d.at,
                        public: true,
                    }]);
                }
                f = fetched.recv() => {
                    let Some(f) = f else { break };
                    self.fetched(&f);
                }
                _ = flush.tick() => self.write(&[], &[]),
            }
        }
        self.write(&[], &[]);
        self.store
    }

    fn fetched(&mut self, f: &FetchedKey) {
        let lost = |loss| (Stage::Lost, Some(loss));
        let (stage, loss) = match Info::parse(&f.fetched.info) {
            _ if self.blocklist.contains(&f.key) => lost(Loss::Blocked),
            Err(_) => lost(Loss::Invalid),
            Ok(info) => {
                let touches = [Touch {
                    hash: f.key,
                    sources: f.sources,
                    at: f.discovered_at,
                    public: true,
                }];
                let torrent = NewTorrent {
                    info: &info,
                    raw_info: Some(&f.fetched.info),
                    discovered_at: f.discovered_at,
                    metadata_at: now(),
                    // Every find is within the first run's warm-up.
                    extra_flags: flags::BACKFILL,
                    source: f.source,
                };
                let twice = f.sources != 1 << f.source.get();
                self.write(&[torrent], if twice { &touches } else { &[] });
                self.have.lock().unwrap().extend(info.swarm_hashes());
                (Stage::Stored, None)
            }
        };
        self.funnel.record(f.cohort, f.source, stage, loss);
    }

    fn write(&mut self, torrents: &[NewTorrent<'_>], touches: &[Touch]) {
        let cohorts = self.funnel.drain();
        let batch = WriteBatch {
            torrents,
            touches,
            cohorts: &cohorts,
            ..WriteBatch::default()
        };
        tokio::task::block_in_place(|| self.store.write(&batch)).unwrap();
    }
}

// ── Today's pipeline ────────────────────────────────────────────────────

fn manifest(id: &'static str, kinds: &'static [Kind]) -> Manifest {
    Manifest {
        id,
        name: id,
        version: "1",
        kinds,
        networks: &[Network::Bt],
        endpoints: &[],
        risk: Risk::Low,
        consent: Consent::None,
        default_priority: Priority::Normal,
        enabled_by_default: true,
        always_adult: false,
        finds_private: false,
    }
}

/// A source the test drives.
struct Scripted(Manifest, Mutex<Option<mpsc::Receiver<Found>>>);

impl SourcePlugin for Scripted {
    fn manifest(&self) -> &Manifest {
        &self.0
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        let mut rx = self.1.lock().unwrap().take().expect("run once");
        Box::pin(async move {
            loop {
                tokio::select! {
                    () = ctx.shutdown.requested() => return Ok(()),
                    Some(f) = rx.recv() => {
                        ctx.emitter.emit(f).await.map_err(|_| PluginError("closed".into()))?;
                    }
                }
            }
        })
    }
}

/// The scripted peer finder.
struct Finder(Manifest, Arc<Net>, bool);

impl SourcePlugin for Finder {
    fn manifest(&self) -> &Manifest {
        &self.0
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        let asked = ctx.peer_requests.take().expect("a peer finder");
        let answers = self.1.clone().find(asked, self.2);
        Box::pin(async move {
            tokio::select! {
                () = ctx.shutdown.requested() => {}
                () = answers => {}
            }
            Ok(())
        })
    }
}

struct Leased {
    pipeline: Pipeline,
    finds: Vec<mpsc::Sender<Found>>,
    allowed: bool,
}

impl Leased {
    async fn start(net: &Arc<Net>, store: Store, restarted: bool, allowed: bool) -> Leased {
        let config = PipelineConfig {
            remote_workers: allowed,
            pool: pool_config(),
            flush_every: Duration::from_millis(50),
            batch_wait: Duration::from_millis(5),
            ..PipelineConfig::default()
        };
        let with = |fate| {
            let keys = net.keys.values().filter(move |k| k.fate == fate);
            keys.map(|k| k.hash.0)
        };
        let blocked = Arc::new(with(Fate::Blocked).collect());
        let filter = config.filter.clone();
        filter.update(|core| core.cs.set_list(1, Some(blocked)));
        with(Fate::Held).for_each(|h| config.held.insert(h));
        let mut plugins: Vec<Arc<dyn SourcePlugin>> = Vec::new();
        let mut finds = Vec::new();
        for id in &PLUGINS[..2] {
            let (tx, rx) = mpsc::channel(256);
            finds.push(tx);
            let m = manifest(id, &[Kind::Discovery]);
            plugins.push(Arc::new(Scripted(m, Mutex::new(Some(rx)))));
        }
        let m = manifest(PLUGINS[2], &[Kind::PeerFinder]);
        plugins.push(Arc::new(Finder(m, net.clone(), restarted)));
        Leased {
            pipeline: Pipeline::start_with(config, store, plugins, net.clone())
                .await
                .unwrap(),
            finds,
            allowed,
        }
    }

    /// What isn't idle, though no worker has ever joined.
    fn busy(&self, waiting: &[InfoHash]) -> Vec<String> {
        let m = self.pipeline.monitor();
        let mut busy = Vec::new();
        let mut zero = |what: &str, n: u64| {
            if n != 0 {
                busy.push(format!("{what} is {n}"));
            }
        };
        let leases = m.lease_stats();
        zero("stale leases", leases.stale.load(Ordering::Relaxed));
        zero("expired leases", leases.expired.load(Ordering::Relaxed));
        let outstanding = leases.outstanding.load(Ordering::Relaxed);
        zero(
            "leases besides the waiting keys'",
            outstanding.abs_diff(waiting.len() as u64),
        );
        let elsewhere = waiting
            .iter()
            .filter(|k| m.lease_authority().get(k).map(|l| l.holder) != Some(WorkerId::LOCAL));
        zero(
            "waiting keys the built-in worker doesn't hold",
            elsewhere.count() as u64,
        );
        if !self.allowed {
            zero("late-result records", m.remote().late_records() as u64);
        }
        // Every counter of the remote intake, by its `Debug` form.
        let stats = format!("{:?}", m.remote().stats);
        assert!(stats.contains("batches: 0"), "the counters' form: {stats}");
        busy.extend(
            stats
                .split([',', '{', '}'])
                .filter_map(|f| f.trim().rsplit_once(": "))
                .filter(|(_, n)| n.parse::<u64>().is_ok_and(|n| n != 0))
                .map(|(name, n)| format!("remote intake: {name} is {n}")),
        );
        busy
    }
}

// ── The arms ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Direct,
    WorkersOff,
    WorkersAllowed,
}

enum Arm {
    Direct(Direct),
    Leased(Box<Leased>),
}

impl Arm {
    async fn start(kind: Which, net: &Arc<Net>, store: Store, restarted: bool) -> Arm {
        match kind {
            Which::Direct => Arm::Direct(Direct::start(net, store, restarted)),
            _ => {
                let allowed = kind == Which::WorkersAllowed;
                Arm::Leased(Box::new(
                    Leased::start(net, store, restarted, allowed).await,
                ))
            }
        }
    }

    /// The first find of `k`, or the other source's.
    async fn find(&self, k: &Key, first: bool) {
        let source = if first { k.first } else { 1 - k.first };
        self.find_by(source, k, first).await;
    }

    async fn find_by(&self, source: usize, k: &Key, first: bool) {
        let found = Found::key(k.hash, k.strategy).with_peers(peers(k, first));
        match self {
            Arm::Direct(d) => d
                .finds
                .send(Discovery {
                    source: d.ids[source],
                    found,
                    at: now(),
                    reply: false,
                })
                .await
                .unwrap(),
            Arm::Leased(l) => l.finds[source].send(found).await.unwrap(),
        }
    }

    fn pool(&self) -> &PoolHandle {
        match self {
            Arm::Direct(d) => &d.pool,
            Arm::Leased(l) => l.pipeline.pool(),
        }
    }

    fn has(&self, key: &InfoHash) -> bool {
        match self {
            Arm::Direct(d) => d.have.lock().unwrap().contains(key),
            Arm::Leased(l) => l.pipeline.have().contains(key),
        }
    }

    fn busy(&self, waiting: &[InfoHash]) -> Vec<String> {
        match self {
            Arm::Direct(_) => Vec::new(),
            Arm::Leased(l) => l.busy(waiting),
        }
    }

    async fn stop(self) -> Store {
        match self {
            Arm::Direct(d) => d.stop().await,
            Arm::Leased(l) => l.pipeline.shutdown().await.unwrap(),
        }
    }
}

// ── What's compared ─────────────────────────────────────────────────────

/// A stored torrent, its times left out (they're the run's own).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    name: String,
    size: u64,
    pieces: (u64, u64),
    files: u64,
    flags: i64,
    first_source: Option<SourceId>,
    sources: u64,
}

/// A run's end state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Outcome {
    torrents: BTreeMap<InfoHash, Row>,
    /// Keys by source, stage and loss reason, all hours together.
    funnel: BTreeMap<(SourceId, u8, u8), i64>,
    /// Fetches per key.
    fetches: BTreeMap<InfoHash, u32>,
    /// The saved queue at the stop: source and strategy.
    waiting: BTreeMap<InfoHash, (SourceId, u8)>,
    /// What wasn't idle ([`Leased::busy`]).
    busy: Vec<String>,
}

impl Outcome {
    fn count(&self, stage: Stage) -> i64 {
        let of = self
            .funnel
            .iter()
            .filter(|((_, s, _), _)| *s == stage as u8);
        of.map(|(_, n)| n).sum()
    }

    /// Where `self` differs from `direct`, a line each.
    fn differs_from(&self, direct: &Outcome) -> Vec<String> {
        fn each<K: Ord + std::fmt::Debug, V: PartialEq + std::fmt::Debug>(
            what: &str,
            is: &BTreeMap<K, V>,
            was: &BTreeMap<K, V>,
            out: &mut Vec<String>,
        ) {
            for k in is.keys().chain(was.keys()).collect::<BTreeSet<_>>() {
                let (is, was) = (is.get(k), was.get(k));
                if is != was {
                    out.push(format!("{what} {k:?}: {is:?}, before the cluster {was:?}"));
                }
            }
        }
        let mut out = Vec::new();
        each("torrent", &self.torrents, &direct.torrents, &mut out);
        each("funnel", &self.funnel, &direct.funnel, &mut out);
        each("fetches of", &self.fetches, &direct.fetches, &mut out);
        each("waiting", &self.waiting, &direct.waiting, &mut out);
        out.extend(self.busy.iter().map(|b| format!("not idle: {b}")));
        let ended = self.count(Stage::Stored) + self.count(Stage::Lost);
        if self.count(Stage::Harvested) != ended {
            out.push(format!("the funnel: {ended} ended of {:?}", self.funnel));
        }
        out
    }
}

// ── A run ───────────────────────────────────────────────────────────────

/// A folder removed on drop (as the chaos harness's: no `tempfile` here).
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("lodestar-parity-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An arm at work, and its store as a reader sees it.
struct Running<'a> {
    what: String,
    arm: Arm,
    reader: &'a Store,
}

impl Running<'_> {
    /// Polls `f` until it answers `true`.
    async fn until(&self, what: &str, mut f: impl AsyncFnMut() -> bool) {
        let start = std::time::Instant::now();
        while !f().await {
            if start.elapsed() > DEADLINE {
                let queue = self.arm.pool().snapshot().await.unwrap();
                let queue: Vec<_> = queue.iter().map(|q| q.info_hash).collect();
                panic!(
                    "{}: timed out waiting for {what}; funnel {:?}; queue {queue:?}",
                    self.what,
                    self.funnel()
                );
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn funnel(&self) -> BTreeMap<(SourceId, u8, u8), i64> {
        funnel(self.reader.cohorts(i64::MIN, i64::MAX).unwrap())
    }

    /// Waits until the store has `n` keys stored or lost.
    async fn ended(&self, n: usize) {
        let end = |s: u8| s == Stage::Stored as u8 || s == Stage::Lost as u8;
        self.until(&format!("{n} keys to end"), async || {
            let funnel = self.funnel();
            let ended = funnel.iter().filter(|((_, s, _), _)| end(*s));
            ended.map(|(_, n)| *n as usize).sum::<usize>() == n
        })
        .await;
    }

    /// Waits until each of `keys` is stored with both sources.
    async fn seen_by_both(&self, keys: &[&Key], ids: &[SourceId]) {
        let both = 1u64 << ids[0].get() | 1 << ids[1].get();
        self.until("both sources on the stored keys", async || {
            keys.iter().all(|k| {
                let id = self.reader.find(&k.hash).unwrap();
                let row = id.and_then(|id| self.reader.torrent(id).unwrap());
                row.is_some_and(|t| t.sources == both)
            })
        })
        .await;
    }
}

/// Keys by source, stage and loss reason, all hours together.
fn funnel(cohorts: Vec<CohortCount>) -> BTreeMap<(SourceId, u8, u8), i64> {
    let mut funnel = BTreeMap::new();
    for c in cohorts {
        *funnel.entry((c.source, c.stage, c.reason)).or_default() += c.count;
    }
    funnel
}

/// Runs `keys` through `which`, with a stop and a restart part-way.
async fn run(seed: u64, which: Which, keys: &[Key]) -> Outcome {
    let started = now();
    let dir = Scratch::new();
    let db = dir.0.join("lodestar.db");
    let net = Net::new(keys);
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let ids: Vec<_> = PLUGINS
        .iter()
        .map(|p| store.register_source(p, "1", now()).unwrap())
        .collect();
    for k in keys.iter().filter(|k| k.fate == Fate::Stored) {
        let torrent = NewTorrent {
            info: &Info::parse(&k.info).unwrap(),
            raw_info: Some(&k.info),
            discovered_at: now(),
            metadata_at: now(),
            extra_flags: 0,
            source: ids[k.first],
        };
        let batch = WriteBatch {
            torrents: &[torrent],
            ..WriteBatch::default()
        };
        store.write(&batch).unwrap();
    }
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let of = |f: &dyn Fn(Fate) -> bool| keys.iter().filter(|k| f(k.fate)).collect::<Vec<_>>();
    let waiting: Vec<_> = of(&Fate::waits).iter().map(|k| k.hash).collect();
    let last = of(&|f| f == Fate::Last);
    let mut out = Outcome::default();

    let run = Running {
        what: format!("seed {seed:#x}, {which:?}"),
        arm: Arm::start(which, &net, store, false).await,
        reader: &reader,
    };
    let arm = &run.arm;
    for k in keys.iter().filter(|k| k.fate != Fate::Last) {
        arm.find(k, true).await;
    }
    for k in of(&Fate::found_twice) {
        run.until("a key to be stored, or to wait", async || match k.fate {
            // The store's row, too: the have-filter says yes to every key
            // while it fills, and the second find could then be the first.
            Fate::Again | Fate::Stored => {
                reader.find(&k.hash).unwrap().is_some() && arm.has(&k.hash)
            }
            _ => {
                let queue = arm.pool().snapshot().await.unwrap();
                queue.iter().any(|q| q.info_hash == k.hash)
            }
        })
        .await;
        arm.find(k, false).await;
    }
    let harvested = of(&|f| f != Fate::Stored).len();
    let ended = harvested - waiting.len();
    run.ended(ended - last.len()).await;
    for k in found_again(keys) {
        arm.find_by(BETA, k, true).await;
    }
    for k in last {
        arm.find(k, true).await;
    }
    // The second deliberate difference ([`counting_every_find`]).
    let again = match which {
        Which::Direct => 0,
        _ => found_again(keys).len(),
    };
    run.ended(ended + again).await;
    let twice = of(&|f| matches!(f, Fate::Both | Fate::Again | Fate::Stored));
    run.seen_by_both(&twice, &ids).await;
    out.busy.extend(idle(arm, &waiting).await);
    let store = run.arm.stop().await;
    out.waiting = store
        .load_fetch_queue()
        .unwrap()
        .into_iter()
        .map(|q| (q.info_hash, (q.source, q.strategy)))
        .collect();

    let run = Running {
        what: format!("seed {seed:#x}, {which:?}, started again"),
        arm: Arm::start(which, &net, store, true).await,
        reader: &reader,
    };
    let known = of(&|f| f == Fate::Served);
    for k in &known {
        run.arm.find(k, false).await;
    }
    run.ended(harvested + again).await;
    run.seen_by_both(&known, &ids).await;
    out.busy.extend(idle(&run.arm, &[]).await);
    let store = run.arm.stop().await;

    assert!(store.load_fetch_queue().unwrap().is_empty());
    for k in keys {
        let Some(id) = store.find(&k.hash).unwrap() else {
            continue;
        };
        let t = store.torrent(id).unwrap().expect("a served torrent");
        // The saved queue keeps only the hour a key was found in.
        let since = match k.fate {
            Fate::Waits => started - started % 3600,
            _ => started,
        };
        assert!((since..=now()).contains(&t.discovered_at), "{t:?}");
        if store.torrent_worker(id).unwrap().is_some() {
            out.busy.push(format!("{} is a remote worker's", t.name));
        }
        out.torrents.insert(
            k.hash,
            Row {
                name: t.name,
                size: t.size,
                pieces: (t.piece_len, t.piece_count),
                files: t.file_count,
                flags: t.flags,
                first_source: t.first_source,
                sources: t.sources,
            },
        );
    }
    assert_eq!(store.count().unwrap(), out.torrents.len() as u64);
    let settings = store.settings_with_prefix_raw("cluster.").unwrap();
    out.busy
        .extend(settings.iter().map(|s| format!("a cluster setting: {s:?}")));
    out.funnel = funnel(store.cohorts(i64::MIN, i64::MAX).unwrap());
    if which != Which::Direct {
        // Insights' hourly count of stored torrents is the funnel's.
        let mut rollup = BTreeMap::new();
        for c in store.rollup(STORED, i64::MIN, i64::MAX).unwrap() {
            *rollup.entry(c.dim).or_default() += c.value;
        }
        let stored = out.funnel.iter();
        let stored = stored.filter(|((_, s, _), _)| *s == Stage::Stored as u8);
        let stored = stored.map(|((id, ..), n)| (u32::from(id.get()), *n));
        assert_eq!(rollup, stored.collect(), "seed {seed:#x}, {which:?}");
    }
    out.fetches = net.fetches.lock().unwrap().clone();
    out
}

/// What isn't idle once the last leases have ended.
async fn idle(arm: &Arm, waiting: &[InfoHash]) -> Vec<String> {
    let start = std::time::Instant::now();
    loop {
        let busy = arm.busy(waiting);
        if busy.is_empty() || start.elapsed() > Duration::from_secs(10) {
            return busy;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ── Tests ───────────────────────────────────────────────────────────────

/// The first deliberate difference: since 10f127b15 (§20.3) a blocked or
/// held key is refused before any peer lookup or fetch, and still lost as
/// blocked. `direct` with those fetches taken out.
fn refusing_before_the_fetch(direct: &mut Outcome, keys: &[Key]) {
    let refused = keys
        .iter()
        .filter(|k| matches!(k.fate, Fate::Blocked | Fate::Held));
    for k in refused {
        assert_eq!(direct.fetches.remove(&k.hash), Some(1), "{k:?}");
        for stage in [Stage::PeerFound, Stage::Fetched] {
            let at = (SourceId::new(k.first as u8).unwrap(), stage as u8, 0);
            *direct.funnel.get_mut(&at).unwrap() -= 1;
        }
    }
}

/// The second: a key that was fetched and then lost, or refused, isn't
/// fetched again when it's found again, before or after, but since the
/// leases (#23) each such find is its own harvest and loss. `direct` with
/// those counted.
fn counting_every_find(direct: &mut Outcome) {
    let beta = SourceId::new(BETA as u8).unwrap();
    let lost = |loss| (beta, Stage::Lost as u8, loss as u8);
    let harvested = (beta, Stage::Harvested as u8, 0);
    *direct.funnel.entry(harvested).or_default() += 2;
    *direct.funnel.entry(lost(Loss::Invalid)).or_default() += 1;
    *direct.funnel.entry(lost(Loss::Blocked)).or_default() += 1;
}

/// §19.8: with only the built-in worker, the end state is the one the
/// pipeline before the cluster reaches, and every cluster part stays idle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_single_machine_matches_the_pipeline_before_the_cluster() {
    matches_on(SEEDS).await;
}

/// The seeds in `LODESTAR_CHAOS_SEEDS` (`a..b`). Unset, it refuses rather
/// than pass having run nothing.
fn long_seeds() -> std::ops::Range<u64> {
    let form = "set LODESTAR_CHAOS_SEEDS=<first>..<end> to run the long seeds";
    let parse = |s: &str| {
        let s = s.trim();
        (s.strip_prefix("0x"))
            .map_or_else(|| s.parse(), |hex| u64::from_str_radix(hex, 16))
            .expect(form)
    };
    let v = std::env::var("LODESTAR_CHAOS_SEEDS").expect(form);
    let (a, b) = v.split_once("..").expect(form);
    let seeds = parse(a)..parse(b);
    assert!(!seeds.is_empty(), "{form}");
    seeds
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long seeds: M8-CI runs them with LODESTAR_CHAOS_SEEDS"]
async fn long_seeds_match_the_pipeline_before_the_cluster() {
    matches_on(long_seeds()).await;
}

async fn matches_on(seeds: impl Iterator<Item = u64>) {
    for seed in seeds {
        let keys = script(seed);
        let mut direct = run(seed, Which::Direct, &keys).await;
        println!("seed {seed:#x}, before the cluster: {direct:?}");
        // The script reaches what it's meant to.
        let n = |fate| keys.iter().filter(|k| k.fate == fate).count();
        assert_eq!(
            direct.waiting.len(),
            n(Fate::Waits) + n(Fate::WaitsForNothing)
        );
        assert_eq!(direct.torrents.len(), 7 * PER_FATE);
        refusing_before_the_fetch(&mut direct, &keys);
        counting_every_find(&mut direct);
        for which in [Which::WorkersOff, Which::WorkersAllowed] {
            let differs = run(seed, which, &keys).await.differs_from(&direct);
            assert!(
                differs.is_empty(),
                "seed {seed:#x}, {which:?}: {differs:#?}"
            );
        }
    }
}

/// A difference in each part is reported.
#[test]
fn each_difference_is_reported() {
    let source = SourceId::new(1).unwrap();
    let key = InfoHash([1; 20]);
    let lost = |loss| (source, Stage::Lost as u8, loss as u8);
    let same = Outcome {
        funnel: BTreeMap::from([
            ((source, Stage::Harvested as u8, 0), 1),
            (lost(Loss::NoPeers), 1),
        ]),
        ..Outcome::default()
    };
    assert_eq!(same.differs_from(&same), Vec::<String>::new());
    let row = Row {
        name: "Title".into(),
        size: 10,
        pieces: (4, 3),
        files: 1,
        flags: 0,
        first_source: Some(source),
        sources: 2,
    };
    let mut other = same.clone();
    other.torrents.insert(key, row);
    // Another reason, the total unchanged.
    other.funnel.remove(&lost(Loss::NoPeers));
    other.funnel.insert(lost(Loss::TimedOut), 1);
    other.fetches.insert(key, 1);
    other.waiting.insert(key, (source, 0));
    other.busy.push("hints is 1".into());
    let differs = other.differs_from(&same);
    let parts = [
        "torrent", "funnel", "funnel", "fetches", "waiting", "not idle",
    ];
    assert_eq!(differs.len(), parts.len(), "{differs:?}");
    for (line, part) in differs.iter().zip(parts) {
        assert!(line.starts_with(part), "{line}");
    }
    // A funnel that doesn't add up is wrong whatever it's compared with.
    let mut twice = same.clone();
    twice.funnel.insert(lost(Loss::TimedOut), 1);
    let differs = twice.differs_from(&twice);
    assert!(differs[0].starts_with("the funnel"), "{differs:?}");
}
