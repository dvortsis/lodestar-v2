//! The cluster port in `lodestar serve` (architecture §19.2, §19.6, §12;
//! workers plan WK-1 and Q3).
//!
//! **Off until allowed.** [`Cluster::start`] binds nothing and opens nothing
//! while "Allow workers" (`[cluster] enabled`) is off: no listener, no
//! cluster CA, no `cluster.` rows in `settings`, no secrets key opened for
//! it. Turning it on ([`ClusterHandle::set_allowed`], or the config at
//! start):
//! 1. binds `[cluster] listen` (default `0.0.0.0:8091`) first, so a port
//!    that's taken creates nothing;
//! 2. opens the cluster PKI ([`Coordinator::open`]: the CA and the
//!    coordinator's certificate are created on first use) on its own store
//!    connection, with the install's `secrets.key`;
//! 3. builds the [`ClusterServer`] on the pipeline's one
//!    [`LeaseAuthority`] (WK-0), with a store check for claimed keys, and
//!    serves the port. The server's own heartbeat tick reloads the PKI,
//!    runs `maintain` hourly, sweeps revoked and silent sessions and
//!    re-grants expired leases.
//!
//! Turning it off stops every session (`Stop(Shutdown)`) and closes the
//! port. Leases remote workers held stay in the authority and expire as
//! any silent worker's do. Nothing already created is deleted: the CA and
//! its workers' certificates are kept for when it's on again.
//!
//! **At start** a failure to bind or to open the PKI fails `serve` with the
//! reason, as any other bad configuration does. A later change that fails
//! is logged (`cluster.start_failed`) and counted; serving goes on.
//!
//! **Secrets-key rotation** ([`ClusterHandle::reseal`]) goes between
//! `SecretStore::rotate` and `SecretStore::retire_old_keys`. The server is
//! stopped first, so its hourly upkeep can't write a key sealed with the
//! old secrets key meanwhile; then the CA, previous CA and the
//! coordinator's keys are sealed again with the new primary key, and the
//! server is rebuilt on the key file as it is now. `serve` has no rotation
//! flow yet; whichever slice adds one calls this.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use lodestar_api::dto::workers::{
    ClusterStartFailure, ClusterStartKind as StartKind, ClusterStartStep as StartStep,
};
use lodestar_cluster::assign::Politeness;
use lodestar_cluster::proto::{
    HintItem, Outcome, Payload, ReverifyReply, SnapshotAck, SnapshotKind,
};
use lodestar_cluster::{
    Clock, ClusterError, ClusterServer, Coordinator, FleetSnapshot, InboundSink, KeyCheck, Lease,
    LeaseAuthority, PauseSource, Pki, ServerConfig, ServerHooks, StoredKeys, WorkerId,
};
use lodestar_filter::Handle;
use lodestar_integrations::SecretStore;
use lodestar_metainfo::InfoHash;
use lodestar_pipeline::remote::{RemoteIntake, RemoteSink};
use lodestar_pipeline::reverify::{self, Sampler, Verdicts};
use lodestar_pipeline::wire::filter_snapshot::{DictSnapshot, WireKey, WireKeys};
use lodestar_pipeline::{Have, HaveObserver, Monitor};
use lodestar_store::{Store, StoreConfig};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::filter::{WorkerSnapshots, day_of, read_snapshot, wire_keys};
use super::have::WorkerFilter;
use super::placement::Placement;
use crate::config;
use crate::logging::events;

/// The cluster PKI's rows in `settings` (`lodestar_cluster::Coordinator`).
const PKI_PREFIX: &str = "cluster.";

/// What the cluster port needs from the rest of `serve`.
#[derive(Clone)]
pub struct Wiring {
    /// `lodestar.db` and its settings: the PKI and the store check each
    /// open their own connection.
    pub db: PathBuf,
    pub store: StoreConfig,
    /// Holds `secrets.key`, which seals the cluster's private keys.
    pub data_dir: PathBuf,
    /// The pipeline's lease authority (`Monitor::lease_authority`).
    pub authority: Arc<LeaseAuthority>,
    /// The pipeline's intake for what workers send (`Monitor::remote`,
    /// WK-9). Without one, results and counters are refused.
    pub remote: Option<Arc<RemoteIntake>>,
    pub settings: config::Cluster,
    pub clock: Arc<dyn Clock>,
    /// The one planner (`Workers::placement`, WK-14): the tick syncs it.
    pub placement: Arc<Placement>,
    /// What the tick sends remote workers to judge with and check against
    /// (WK-3, WK-8). Without it no snapshot is built or sent and no
    /// sealed record opens.
    pub fleet: Option<Fleet>,
    /// The coordinator's own DHT node, while it runs (`DhtSource`'s
    /// handle): its address vote is the coordinator's public address for
    /// the planner (`set_coordinator_ips`, WK-5). `None`: no DHT.
    pub coordinator_dht: Option<CoordinatorDht>,
    /// Applies the coordinator's own share of the plan to its pool and its
    /// DHT (WK-10e, [`CoordinatorShare`]). `None`: nothing to apply it to.
    pub coordinator_share: Option<Arc<dyn ApplyShare>>,
    /// The built-in worker's held set (`PipelineConfig::held`): a worker's
    /// floor report goes into it as the sink takes it, so the built-in worker refuses
    /// the key too (WK-10d). `None` in tests that need none.
    pub held: Option<Arc<lodestar_filter::HeldSet>>,
}

/// The coordinator DHT's handle slot, set while its node runs.
pub type CoordinatorDht = Arc<std::sync::Mutex<Option<lodestar_dht::node::NodeHandle>>>;

/// Where the coordinator's own share of the plan goes (WK-10e): its
/// pool's per-peer-IP cap and its DHT's BEP 51 scale, so the coordinator
/// and the workers behind its public address together act as one install.
pub trait ApplyShare: Send + Sync + 'static {
    fn apply(
        &self,
        share: Politeness,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>;
}

/// The coordinator's pool, and its DHT's source, which hands the share to
/// every node it makes.
pub struct CoordinatorShare {
    pub pool: lodestar_sources::PoolHandle,
    pub dht: Option<Arc<lodestar_pipeline::DhtSource>>,
}

impl ApplyShare for CoordinatorShare {
    fn apply(
        &self,
        share: Politeness,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        let pool = self.pool.clone();
        if let Some(dht) = &self.dht {
            dht.set_sample_scale(share.bep51_interval_scale);
        }
        Box::pin(async move {
            let cap = crate::worker::runtime::ShareCap(share);
            pool.set_ip_cap(Some(Arc::new(cap))).await;
        })
    }
}

/// `share` if it's a share the protocol accepts (the same check an
/// `Assign` gets, `AssignError::Field("politeness")` otherwise), so the
/// coordinator never applies one a worker would refuse.
fn checked_share(share: Politeness) -> Result<Politeness, lodestar_cluster::assign::AssignError> {
    lodestar_cluster::assign::Assignment {
        revision: 1,
        dht: None,
        fetch: true,
        prepare: true,
        intensity: lodestar_cluster::assign::Intensity::default(),
        budget: lodestar_cluster::assign::Budget::default(),
        pool_cap: 1,
        dict_version: 0,
        filter_version: 0,
        politeness: share,
    }
    .validate()
    .map(|()| share)
}

impl std::fmt::Debug for Wiring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wiring")
            .field("listen", &self.settings.listen)
            .field("fleet", &self.fleet.is_some())
            .finish_non_exhaustive()
    }
}

/// The coordinator's stored set, as the workers' have-filter needs it.
pub trait Stored: Send + Sync + 'static {
    /// Stored swarm hashes (`Have::len`, not torrents).
    fn swarm_hashes(&self) -> u64;
    /// Sets the one insert observer (`Have::observe`).
    fn observe(&self, observer: Arc<dyn HaveObserver>) -> bool;
    /// Whether the start's fill is done (`Have::is_filled`), so
    /// `swarm_hashes` is the whole stored set (X-healthz-cold-start).
    fn filled(&self) -> bool;
}

impl Stored for Monitor {
    fn swarm_hashes(&self) -> u64 {
        self.have().len()
    }

    fn observe(&self, observer: Arc<dyn HaveObserver>) -> bool {
        self.have().observe(observer)
    }

    fn filled(&self) -> bool {
        self.have().is_filled()
    }
}

impl Stored for Have {
    fn swarm_hashes(&self) -> u64 {
        self.len()
    }

    fn observe(&self, observer: Arc<dyn HaveObserver>) -> bool {
        Have::observe(self, observer)
    }

    fn filled(&self) -> bool {
        self.is_filled()
    }
}

/// What remote workers are sent and checked against (WK-3, WK-8, WK-10).
#[derive(Clone)]
pub struct Fleet {
    pub stored: Arc<dyn Stored>,
    /// The commit's filter engine: its version says when the filter
    /// snapshot is due again.
    pub filter: Arc<Handle>,
    /// `seal.key`: the day's wire keys are derived from it (WK-8). It
    /// never leaves this process.
    pub seal_key: [u8; 32],
}

/// The server configuration `[cluster]` gives (its numbers were checked at
/// load, `config::Cluster::check`). Heartbeats, lease TTL and the rest keep
/// the protocol's defaults.
pub fn server_config(c: &config::Cluster) -> ServerConfig {
    ServerConfig {
        max_skew_ms: c.max_skew_ms,
        handshake_timeout: Duration::from_secs(c.handshake_timeout_secs),
        max_pending: c.max_pending,
        max_pending_per_ip: c.max_pending_per_ip,
        session_queue_bytes: c.session_queue_mib << 20,
        ..ServerConfig::default()
    }
}

/// Why the cluster port couldn't open, for `serve`'s error and the log.
/// Its text never holds key material: `ClusterError`'s doesn't.
#[derive(Debug)]
pub struct StartError {
    step: StartStep,
    /// A fixed kind for the log line and the workers API.
    kind: StartKind,
    detail: String,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cluster port ({}): {}", self.step.as_str(), self.detail)
    }
}

impl std::error::Error for StartError {}

impl StartError {
    fn bind(listen: SocketAddr, e: &std::io::Error) -> StartError {
        StartError {
            step: StartStep::Bind,
            kind: io_kind(e.kind()),
            detail: format!("binding cluster.listen {listen}: {e}"),
        }
    }

    fn pki(step: StartStep, e: &ClusterError) -> StartError {
        StartError {
            step,
            kind: cluster_kind(e),
            detail: e.to_string(),
        }
    }

    fn task() -> StartError {
        StartError {
            step: StartStep::Pki,
            kind: StartKind::TaskFailed,
            detail: "the PKI task failed".into(),
        }
    }
}

fn io_kind(k: std::io::ErrorKind) -> StartKind {
    use std::io::ErrorKind as K;
    match k {
        K::AddrInUse => StartKind::AddrInUse,
        K::AddrNotAvailable => StartKind::AddrNotAvailable,
        K::PermissionDenied => StartKind::PermissionDenied,
        _ => StartKind::Io,
    }
}

fn cluster_kind(e: &ClusterError) -> StartKind {
    match e {
        ClusterError::Store(_) => StartKind::Store,
        ClusterError::Secret(_) => StartKind::Secrets,
        ClusterError::Tls(_) | ClusterError::Verifier(_) => StartKind::Tls,
        ClusterError::Io(..) => StartKind::Io,
        ClusterError::Corrupt(_) => StartKind::Corrupt,
        ClusterError::Random => StartKind::Random,
        _ => StartKind::Pki,
    }
}

/// Floor drops remote workers reported (`Lost(Blocked)`, WK-10d), until
/// each is a `worker-floor:<id>` tombstone in the store
/// ([`Store::tombstone_from_worker_unless_stored`]), which lasts
/// [`WORKER_FLOOR_HOLD_SECS`].
///
/// - **Refused as soon as the sink sees it, everywhere:** a report goes
///   into this map, and into the built-in worker's `HeldSet` (its intake,
///   parked keys and commit refuse what that set holds), on the sink's
///   path: short locks, nothing that waits. (The floor writer holds the
///   map's lock across a bounded store read when it lets keys go, at
///   most 256 at a time, so a report can wait that long.) The claim check
///   ([`StoreCheck`]) reads the map before the store, so a re-claim is
///   denied before the row lands.
/// - **Never dropped within the budget:** a report leaves the map only
///   once its row is written; a failed write keeps it for the next try.
/// - **Bounded:** each worker may report [`FLOOR_BUDGET`] drops per
///   [`FLOOR_WINDOW`] (rolling). The first report past that is the sink's
///   cue to pause the worker and take its leases back; that one and any
///   later ones are dropped (counted, nowhere else): the worker is
///   untrusted by then, and the floor still applies to whoever fetches
///   the key next. So only reports within a budget are in the map, and at
///   most [`FLOOR_PENDING_CAP`] of them (reached only if writes keep
///   failing); past that a report is turned away, counted, and doesn't
///   use up a budget slot. (The leases a worker holds don't bound it: a
///   worker can claim and report again and again, #607's reviews.)
#[derive(Debug)]
pub(crate) struct FloorReports {
    pending: Mutex<BTreeMap<[u8; 20], Report>>,
    /// Each worker's reports in the rolling window (oldest first).
    recent: Mutex<HashMap<u32, std::collections::VecDeque<Instant>>>,
    /// The built-in worker's held set (`None` in tests that need none).
    held: Option<Arc<lodestar_filter::HeldSet>>,
    /// [`FLOOR_PENDING_CAP`], smaller in tests.
    cap: usize,
    /// [`LAPSED_CAP`], smaller in tests.
    lapsed_cap: usize,
    /// Held across a whole flush and a revoke's purge, so a purge never
    /// lands while a batch it should cover is being written.
    writing: Mutex<()>,
    /// Workers revoked in this run: their reports are refused.
    revoked: Mutex<std::collections::HashSet<u32>>,
    /// Keys a failed revoke dropped from the pending map, still to leave
    /// the built-in held set once the retry lands.
    to_release: Mutex<Vec<[u8; 20]>>,
    /// Revoked workers whose written reports are still to be deleted (a
    /// purge that failed): every flush tries them first.
    to_purge: Mutex<std::collections::BTreeSet<u32>>,
    /// Keys whose worker report lapsed, with their last workers
    /// ([`LAPSED_CAP`] keys at most, oldest out).
    lapsed: Mutex<Lapsed>,
    wake: tokio::sync::Notify,
    /// Reports taken, rows written, writes that failed (kept), reports
    /// over a worker's budget (dropped), and reports the full map turned
    /// away.
    pub reported: AtomicU64,
    pub written: AtomicU64,
    pub write_failures: AtomicU64,
    pub over_budget: AtomicU64,
    pub turned_away: AtomicU64,
    /// Reports refused as [`Reported::Lapsed`].
    pub lapsed_refused: AtomicU64,
    /// Lapsed keys forgotten because the map was at [`LAPSED_CAP`].
    pub lapsed_evicted: AtomicU64,
    /// Expiry ticks the writer has finished, skipped ones included (for
    /// tests to wait on).
    #[cfg(test)]
    expiries: AtomicU64,
}

/// One pending report: who reported it, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Report {
    worker: u32,
    at: i64,
}

/// What became of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reported {
    /// Within the worker's budget: refused, and written soon.
    Taken,
    /// Over its budget: dropped; `first` the first report over it in this
    /// window (the sink pauses the worker and evicts its leases then).
    OverBudget { first: bool },
    /// Within its budget, but the map is full: counted, nothing else, and
    /// no budget slot used.
    TurnedAway,
    /// From a revoked worker: dropped, nothing held.
    Revoked,
    /// From the worker whose own report of the key lapsed: dropped,
    /// nothing held, no budget slot used.
    Lapsed,
}

/// Keys whose worker report lapsed, each with the last
/// [`LAPSED_WORKERS`] workers whose report of it lapsed, in the order the
/// keys lapsed. A key lapsing again moves to the back.
#[derive(Debug, Default)]
struct Lapsed {
    by_key: HashMap<[u8; 20], LapsedKey>,
    /// `(key, seq)` oldest first; an entry whose seq no longer matches
    /// `by_key` was moved or cleared.
    order: std::collections::VecDeque<([u8; 20], u32)>,
    next: u32,
}

/// One lapsed key: its workers, oldest first, and its place in `order`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LapsedKey {
    workers: [u32; LAPSED_WORKERS],
    len: u8,
    seq: u32,
}

impl LapsedKey {
    fn workers(&self) -> &[u32] {
        &self.workers[..usize::from(self.len)]
    }

    /// Adds `worker` as the newest, dropping the oldest when full.
    fn push(&mut self, worker: u32) {
        self.remove(worker);
        let len = usize::from(self.len);
        if len == LAPSED_WORKERS {
            self.workers.copy_within(1.., 0);
            self.workers[LAPSED_WORKERS - 1] = worker;
        } else {
            self.workers[len] = worker;
            self.len += 1;
        }
    }

    /// Takes `worker` out, keeping the others' order.
    fn remove(&mut self, worker: u32) {
        let len = usize::from(self.len);
        if let Some(i) = self.workers[..len].iter().position(|&w| w == worker) {
            self.workers.copy_within(i + 1..len, i);
            self.len -= 1;
        }
    }
}

impl Lapsed {
    /// Returns how many keys the cap pushed out.
    fn insert(&mut self, key: [u8; 20], worker: u32, cap: usize) -> u64 {
        // Wraps after 2^32 lapses; a stale entry matching by chance only
        // forgets a key early, which is the bound's own fallback.
        let seq = self.next;
        self.next = self.next.wrapping_add(1);
        let entry = self.by_key.entry(key).or_insert(LapsedKey {
            workers: [0; LAPSED_WORKERS],
            len: 0,
            seq,
        });
        entry.push(worker);
        entry.seq = seq;
        self.order.push_back((key, seq));
        let mut evicted = 0;
        while self.by_key.len() > cap {
            let Some((k, q)) = self.order.pop_front() else {
                break;
            };
            if self.by_key.get(&k).is_some_and(|e| e.seq == q) {
                self.by_key.remove(&k);
                evicted += 1;
            }
        }
        self.compact();
        evicted
    }

    /// Whether `worker`'s report of `key` is one of its last lapsed ones.
    fn from(&self, key: &[u8; 20], worker: u32) -> bool {
        self.by_key
            .get(key)
            .is_some_and(|e| e.workers().contains(&worker))
    }

    fn clear_worker(&mut self, worker: u32) {
        self.by_key.retain(|_, e| {
            e.remove(worker);
            e.len > 0
        });
        self.compact();
    }

    /// Drops `order`'s stale entries once they're over half the live
    /// ones (and past a small floor), so `order` stays within about one
    /// and a half times the map.
    fn compact(&mut self) {
        let live = self.by_key.len();
        if live == 0 {
            self.order.clear();
        } else if self.order.len() > live + live / 2 + LAPSED_SLACK {
            let by_key = &self.by_key;
            self.order
                .retain(|(k, q)| by_key.get(k).is_some_and(|e| e.seq == *q));
        }
    }
}

/// Workers [`Lapsed`] remembers per key: the runner's choice (2026-11-14).
const LAPSED_WORKERS: usize = 4;
/// Stale `order` entries [`Lapsed`] allows past half the live ones.
const LAPSED_SLACK: usize = 1024;

/// A worker's floor reports per rolling window before it's paused. An
/// honest worker reports a floor drop rarely: the hash lists refuse most
/// floor keys before a claim, and a CS-8a repost is rare.
pub(crate) const FLOOR_BUDGET: usize = 100;
pub(crate) const FLOOR_WINDOW: Duration = Duration::from_secs(3600);
/// Reports the map holds at most (about 5 MB).
pub(crate) const FLOOR_PENDING_CAP: usize = 100_000;
/// Lapsed keys [`FloorReports`] remembers workers of, at most; past it
/// the oldest is forgotten. At most about 9 MB: the map's 131,072 slots of
/// 45 bytes, and `order`'s up to 131,072 of 24.
pub(crate) const LAPSED_CAP: usize = 65_536;

impl Default for FloorReports {
    fn default() -> FloorReports {
        FloorReports::new(None)
    }
}

impl FloorReports {
    pub(crate) fn new(held: Option<Arc<lodestar_filter::HeldSet>>) -> FloorReports {
        FloorReports::with_cap(held, FLOOR_PENDING_CAP)
    }

    fn with_cap(held: Option<Arc<lodestar_filter::HeldSet>>, cap: usize) -> FloorReports {
        FloorReports::with_caps(held, cap, LAPSED_CAP)
    }

    fn with_caps(
        held: Option<Arc<lodestar_filter::HeldSet>>,
        cap: usize,
        lapsed_cap: usize,
    ) -> FloorReports {
        FloorReports {
            pending: Mutex::default(),
            recent: Mutex::default(),
            held,
            cap,
            writing: Mutex::new(()),
            revoked: Mutex::default(),
            to_release: Mutex::default(),
            to_purge: Mutex::default(),
            lapsed: Mutex::default(),
            lapsed_cap,
            wake: tokio::sync::Notify::new(),
            reported: AtomicU64::new(0),
            written: AtomicU64::new(0),
            write_failures: AtomicU64::new(0),
            over_budget: AtomicU64::new(0),
            turned_away: AtomicU64::new(0),
            lapsed_refused: AtomicU64::new(0),
            lapsed_evicted: AtomicU64::new(0),
            #[cfg(test)]
            expiries: AtomicU64::new(0),
        }
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, BTreeMap<[u8; 20], Report>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lapsed(&self) -> std::sync::MutexGuard<'_, Lapsed> {
        self.lapsed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `worker` is one of `key`'s last [`LAPSED_WORKERS`] lapsed
    /// reporters. The built-in worker never reports, so it's never one.
    pub(crate) fn lapsed_from(&self, worker: WorkerId, key: &InfoHash) -> bool {
        worker != WorkerId::LOCAL && self.lapsed().from(&key.0, worker.0)
    }

    fn recent(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<u32, std::collections::VecDeque<Instant>>> {
        self.recent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A worker's floor drop at `now`. The first report of a key keeps its
    /// worker. The budget decides first, on its own: whether the map has
    /// room never changes whether a report is over budget, or the first
    /// one over it. (Locks: `recent`, then `pending`.)
    fn report(&self, worker: WorkerId, key: &InfoHash, at: i64, now: Instant) -> Reported {
        self.reported.fetch_add(1, Ordering::Relaxed);
        let mut recent = self.recent();
        // Under `recent`, as `forget_worker` marks a worker revoked: a
        // report lands either before the revoke (and goes with it) or is
        // refused.
        if self
            .revoked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&worker.0)
        {
            return Reported::Revoked;
        }
        if self.lapsed().from(&key.0, worker.0) {
            self.lapsed_refused.fetch_add(1, Ordering::Relaxed);
            return Reported::Lapsed;
        }
        let q = recent.entry(worker.0).or_default();
        while q
            .front()
            .is_some_and(|t| now.duration_since(*t) >= FLOOR_WINDOW)
        {
            q.pop_front();
        }
        if q.len() >= FLOOR_BUDGET {
            // The window holds the budget's reports, plus one mark for the
            // first report over it, so that one alone is `first`.
            let first = q.len() == FLOOR_BUDGET;
            if first {
                q.push_back(now);
            }
            self.over_budget.fetch_add(1, Ordering::Relaxed);
            return Reported::OverBudget { first };
        }
        {
            let mut pending = self.pending();
            if !pending.contains_key(&key.0) {
                if pending.len() >= self.cap {
                    self.turned_away.fetch_add(1, Ordering::Relaxed);
                    return Reported::TurnedAway;
                }
                pending.insert(
                    key.0,
                    Report {
                        worker: worker.0,
                        at,
                    },
                );
            }
        }
        q.push_back(now);
        // Before `recent` goes, so a revoke right after finds the key held
        // and can let it go.
        if let Some(held) = &self.held {
            held.insert(key.0);
        }
        drop(recent);
        self.wake.notify_one();
        Reported::Taken
    }

    /// Forgets a revoked worker: marks it revoked (its later reports are
    /// refused), and drops its budget window and its reports not written
    /// yet (#607's review). Returns the dropped reports' keys; the written
    /// ones go with [`revoke`](Self::revoke), which lets the built-in
    /// worker's held set go of both.
    pub(crate) fn forget_worker(&self, worker: WorkerId) -> Vec<[u8; 20]> {
        let mut recent = self.recent();
        self.revoked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(worker.0);
        recent.remove(&worker.0);
        self.lapsed().clear_worker(worker.0);
        let mut pending = self.pending();
        let mut dropped = Vec::new();
        pending.retain(|k, r| {
            let mine = r.worker == worker.0;
            if mine {
                dropped.push(*k);
            }
            !mine
        });
        dropped
    }

    /// A revoke: forgets the worker's reports not written yet and deletes
    /// its written ones (`worker-floor:<id>`; the owner's choice of
    /// 2026-11-14), with no flush in between, and lets the built-in
    /// worker's held set go of each key nothing else holds. A delete that
    /// fails is counted and logged as a failed write, kept, and tried
    /// again by every flush until it lands. Blocking. Returns the rows
    /// deleted.
    pub(crate) fn revoke(
        &self,
        worker: WorkerId,
        db: &std::path::Path,
        config: StoreConfig,
    ) -> Result<usize, lodestar_store::Error> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let dropped = self.forget_worker(worker);
        self.to_purge
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(worker.0);
        let done = Store::open(db, config.clone()).and_then(|mut s| {
            let gone = s.purge_worker_floor(worker.0)?;
            self.release_held(&s, &gone);
            self.release_held(&s, &dropped);
            Ok(gone.len())
        });
        if done.is_ok() {
            self.to_purge
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&worker.0);
            // An earlier failed revoke's keys, if nothing is left to purge.
            let _ = self.release_dropped(db, &config);
        }
        match &done {
            Ok(_) => {}
            Err(e) => {
                self.to_release
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend(dropped.iter().copied());
                self.write_failures.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    events::CLUSTER_FLOOR_REPORT_FAILED,
                    error = lodestar_log::Error::new(e)
                );
                self.wake.notify_one();
            }
        }
        done
    }

    /// Lets go of workers' reports written more than
    /// [`WORKER_FLOOR_HOLD_SECS`] before `now`, and of each such key in
    /// the built-in worker's held set unless something else holds it.
    /// Blocking. Returns the rows deleted.
    fn expire(
        &self,
        db: &std::path::Path,
        config: StoreConfig,
        now: i64,
    ) -> Result<usize, lodestar_store::Error> {
        self.expire_with(db, config, now, || {})
    }

    /// [`expire`](Self::expire), with `between` run once the lapsed keys
    /// are recorded and before their delete commits (a seam for the
    /// ordering test).
    fn expire_with(
        &self,
        db: &std::path::Path,
        config: StoreConfig,
        now: i64,
        between: impl FnOnce(),
    ) -> Result<usize, lodestar_store::Error> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut store = Store::open(db, config)?;
        let before = now.saturating_sub(WORKER_FLOOR_HOLD_SECS);
        // Recorded before the delete commits, so no check reads a key free
        // before its exclusion is in place.
        let gone = store.expire_worker_floor_with(before, |rows| {
            self.record_lapsed(rows);
            between();
        })?;
        let gone: Vec<[u8; 20]> = gone.into_iter().map(|(k, _)| k).collect();
        self.release_held(&store, &gone);
        Ok(gone.len())
    }

    /// Records lapsing rows' keys under their workers. Under `recent`, as
    /// `forget_worker` marks a worker revoked and clears its keys there: a
    /// revoke either comes after and clears these, or came before, and its
    /// rows (left only by a failed purge; its id never comes back) are
    /// skipped.
    ///
    /// In chunks of [`RELEASE_CHUNK`], so a large expiry never holds the
    /// map (which a claim's check reads) for long.
    fn record_lapsed(&self, rows: &[([u8; 20], Option<u32>)]) {
        for chunk in rows.chunks(RELEASE_CHUNK) {
            let _recent = self.recent();
            let revoked = self.revoked.lock().unwrap_or_else(PoisonError::into_inner);
            let mut lapsed = self.lapsed();
            for (k, w) in chunk {
                if let Some(w) = w.filter(|w| !revoked.contains(w)) {
                    let n = lapsed.insert(*k, w, self.lapsed_cap);
                    self.lapsed_evicted.fetch_add(n, Ordering::Relaxed);
                }
            }
        }
    }

    /// Takes `gone` (hashes whose worker-floor rows were just deleted) out
    /// of the built-in worker's held set, except those the store still
    /// holds (another rule, quarantine) or a report not written yet holds.
    /// A store that can't answer leaves them held: over-strict, never
    /// loose. Call with `writing` held.
    ///
    /// The pending map's lock is held across each chunk's check and
    /// removal, so a report landing meanwhile (which adds to the map
    /// before the held set) keeps its key held.
    fn release_held(&self, store: &Store, gone: &[[u8; 20]]) {
        let Some(held) = &self.held else {
            return;
        };
        for chunk in gone.chunks(RELEASE_CHUNK) {
            let pending = self.pending();
            let free: Vec<[u8; 20]> = chunk
                .iter()
                .filter(|h| !pending.contains_key(*h))
                .copied()
                .collect();
            let done = held.remove_released(&free, |hs| store.held_among(hs));
            drop(pending);
            if done.is_err() {
                // The store can't answer: the rest stay held.
                return;
            }
        }
    }

    /// Once no purge is left to do, lets the built-in held set go of the
    /// keys failed revokes dropped (`to_release`). With purges still to
    /// do, or a store that can't be opened, they wait for the next try.
    /// Call with `writing` held.
    fn release_dropped(
        &self,
        db: &std::path::Path,
        config: &StoreConfig,
    ) -> Result<(), lodestar_store::Error> {
        let idle = self
            .to_purge
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty();
        let waiting = !self
            .to_release
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty();
        if !idle || !waiting {
            return Ok(());
        }
        let store = Store::open(db, config.clone())?;
        let dropped = std::mem::take(
            &mut *self
                .to_release
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        self.release_held(&store, &dropped);
        Ok(())
    }

    /// Lapsed keys remembered now ([`LAPSED_CAP`] at most).
    pub(crate) fn lapsed_len(&self) -> usize {
        self.lapsed().by_key.len()
    }

    fn holds(&self, key: &InfoHash) -> bool {
        self.pending().contains_key(&key.0)
    }

    pub(crate) fn len(&self) -> usize {
        self.pending().len()
    }

    /// Reports waiting to be written, and purges still to do.
    fn unwritten(&self) -> usize {
        self.len()
            + self
                .to_purge
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len()
    }

    /// Writes up to `FLOOR_BATCH` pending reports, removing each once its
    /// row is in. Blocking. `Err` keeps them all for the next try.
    fn flush(
        &self,
        db: &std::path::Path,
        config: StoreConfig,
    ) -> Result<usize, lodestar_store::Error> {
        self.flush_with(db, config, || {})
    }

    /// [`flush`](Self::flush), with `between` run after the batch is taken
    /// and before it's written (a seam for the lock test).
    fn flush_with(
        &self,
        db: &std::path::Path,
        config: StoreConfig,
        between: impl FnOnce(),
    ) -> Result<usize, lodestar_store::Error> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        // Purges a revoke couldn't finish, first.
        let purges: Vec<u32> = self
            .to_purge
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .copied()
            .collect();
        if !purges.is_empty() {
            let mut store = Store::open(db, config.clone())?;
            for w in purges {
                let gone = store.purge_worker_floor(w)?;
                self.release_held(&store, &gone);
                self.to_purge
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&w);
            }
        }
        self.release_dropped(db, &config)?;
        let batch: Vec<([u8; 20], Report)> = self
            .pending()
            .iter()
            .take(FLOOR_BATCH)
            .map(|(k, v)| (*k, *v))
            .collect();
        if batch.is_empty() {
            return Ok(0);
        }
        between();
        let mut store = Store::open(db, config)?;
        let mut by_worker: BTreeMap<(u32, i64), Vec<[u8; 20]>> = BTreeMap::new();
        for (k, r) in &batch {
            by_worker.entry((r.worker, r.at)).or_default().push(*k);
        }
        let mut kept = Vec::new();
        for ((w, at), keys) in &by_worker {
            // A key the store has something under (a stored torrent, an
            // item awaiting verification, an import candidate) is the main
            // node's to judge: a worker's report never holds it, nor
            // removes what's there; the checks and the write are one
            // transaction. A key already tombstoned (by its rule or an
            // earlier report) keeps its row; either way it's held now.
            let (_, skipped) = store.tombstone_from_worker_unless_stored(keys, *w, *at)?;
            kept.extend(skipped);
        }
        {
            let mut pending = self.pending();
            for (k, v) in &batch {
                if pending.get(k) == Some(v) {
                    pending.remove(k);
                }
            }
        }
        // Not held in the store, so not held in memory either.
        self.release_held(&store, &kept);
        self.written
            .fetch_add((batch.len() - kept.len()) as u64, Ordering::Relaxed);
        Ok(batch.len())
    }
}

/// Floor reports written per store transaction.
const FLOOR_BATCH: usize = 1024;
/// Keys let go from the built-in held set per hold of the pending map.
const RELEASE_CHUNK: usize = 256;
/// How long the floor writer waits before trying a failed write again.
const FLOOR_RETRY: Duration = Duration::from_secs(5);
/// How long a worker's floor report holds its key: 7 days, the owner's
/// choice of 2026-11-14 (`docs/decisions/2026-11-14-X-sec-S6-02-03-r3.md`).
/// A key let go is judged again in full by the main node on its next fetch.
pub(crate) const WORKER_FLOOR_HOLD_SECS: i64 = 7 * 24 * 3600;
/// How often the floor writer lets go of reports past their hold.
const FLOOR_EXPIRE_EVERY: Duration = Duration::from_secs(3600);

/// Writes floor reports as they come, until `stopped`; then once more,
/// so a report taken before a shutdown is in the store when it ends.
async fn write_floor(
    floor: Arc<FloorReports>,
    db: PathBuf,
    config: StoreConfig,
    clock: Arc<dyn Clock>,
    mut stopped: watch::Receiver<bool>,
) {
    let mut failing = false;
    // At start, then hourly.
    let mut expire = tokio::time::interval(FLOOR_EXPIRE_EVERY);
    expire.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let stop = tokio::select! {
            () = floor.wake.notified() => false,
            () = tokio::time::sleep(FLOOR_RETRY), if failing || floor.unwritten() > 0 => false,
            _ = expire.tick() => {
                // No database yet: no server has opened, so no report was
                // written, and opening one would create it (with workers off,
                // nothing is created; X-store-migrate-race). The check is file
                // I/O, so it runs off the async threads with the expiry it
                // guards (X-store-busy-nits).
                let (f, db, config) = (floor.clone(), db.clone(), config.clone());
                // The clock that stamps the reports (`Sink::outcomes`).
                let now = clock.now_secs();
                // A failure is tried again at the next tick; holds only last
                // longer meanwhile.
                let _ = tokio::task::spawn_blocking(move || {
                    if db.exists() {
                        let _ = f.expire(&db, config, now);
                    }
                })
                .await;
                #[cfg(test)]
                floor.expiries.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            _ = stopped.changed() => true,
        };
        loop {
            let (f, db, config) = (floor.clone(), db.clone(), config.clone());
            match tokio::task::spawn_blocking(move || f.flush(&db, config)).await {
                Ok(Ok(0)) => {
                    failing = false;
                    break;
                }
                Ok(Ok(_)) => failing = false,
                Ok(Err(e)) => {
                    floor.write_failures.fetch_add(1, Ordering::Relaxed);
                    if !std::mem::replace(&mut failing, true) {
                        lodestar_log::log_event!(
                            events::CLUSTER_FLOOR_REPORT_FAILED,
                            error = lodestar_log::Error::new(&e)
                        );
                    }
                    break;
                }
                Err(_) => break,
            }
        }
        if stop {
            return;
        }
    }
}

/// Whether claimed keys are stored (§19.3's authoritative check before a
/// grant, and before a re-grant), on a read-only connection of its own. A
/// key that's tombstoned or quarantined, reported by a worker, or on the
/// floor's hash lists is held: it's never granted, so a held key (a floor
/// drop above all) is never fetched again by a worker, as the built-in
/// worker's intake refuses it (WK-10d). A read that fails leaves the
/// answer unknown, which refuses a claim and makes a re-grant wait: the
/// check fails closed (#607's reviews).
struct StoreCheck {
    reader: Mutex<Store>,
    errors: Arc<AtomicU64>,
    /// Floor reports not written yet: refused as held.
    floor: Arc<FloorReports>,
    /// The floor's hash lists (CS-1a/1b and floor-marked lists), as the
    /// built-in intake checks them (`None` without a fleet).
    filter: Option<Arc<Handle>>,
}

impl StoreCheck {
    /// One answer per key, with `between` run after the floor map is read
    /// and before the store is (a seam for the ordering test).
    fn check_with(&self, keys: &[InfoHash], between: impl FnOnce()) -> Vec<KeyCheck> {
        // The map first: a report leaves it only after its row is
        // committed, so a key read missing here is in the store by the
        // time the store is read (#607's review).
        let reported: Vec<bool> = keys.iter().map(|k| self.floor.holds(k)).collect();
        between();
        let reader = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        let hashes: Vec<[u8; 20]> = keys.iter().map(|k| k.0).collect();
        // `None`: the read failed (or came back short), so any key might
        // have been held.
        let held = held_answers(reader.held_among(&hashes), keys.len());
        if held.is_none() {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
        let engine = self.filter.as_ref().map(|f| f.current());
        keys.iter()
            .enumerate()
            .map(|(i, k)| {
                let listed = engine
                    .as_ref()
                    .is_some_and(|e| e.blocked_hash(&[k.0]).is_some());
                let held = held.as_ref().map(|h| h[i]);
                // `find` only when the answer still depends on it.
                let found = if reported[i] || listed || held == Some(true) {
                    Ok(false)
                } else {
                    reader.find(k).map(|f| f.is_some()).map_err(|_| {
                        self.errors.fetch_add(1, Ordering::Relaxed);
                    })
                };
                classify(reported[i], listed, held, found)
            })
            .collect()
    }
}

/// `held_among`'s answer, or `None` if the read failed or came back short
/// (#607's review: a short answer reads as unknown, not as held).
fn held_answers<E>(read: Result<Vec<bool>, E>, n: usize) -> Option<Vec<bool>> {
    read.ok().filter(|h| h.len() == n)
}

/// One key's answer: reported by a worker, on the floor's hash lists, held
/// in the store (`None`: unknown), and found in the store (`Err`: the read
/// failed).
fn classify(reported: bool, listed: bool, held: Option<bool>, found: Result<bool, ()>) -> KeyCheck {
    if reported || listed {
        return KeyCheck::Held;
    }
    match (held, found) {
        (Some(true), _) => KeyCheck::Held,
        (_, Ok(true)) => KeyCheck::Stored,
        (Some(false), Ok(false)) => KeyCheck::Free,
        (None, Ok(false)) | (_, Err(())) => KeyCheck::Unknown,
    }
}

impl StoredKeys for StoreCheck {
    /// The intake's check (a claim and a re-grant use `key_checks`):
    /// anything but a free key reads as stored, an unknown one included.
    fn stored(&self, keys: &[InfoHash]) -> Vec<bool> {
        self.check_with(keys, || {})
            .into_iter()
            .map(|c| c != KeyCheck::Free)
            .collect()
    }

    fn key_checks(&self, keys: &[InfoHash]) -> Vec<KeyCheck> {
        self.check_with(keys, || {})
    }

    fn excludes(&self, worker: WorkerId, key: &InfoHash) -> bool {
        self.floor.lapsed_from(worker, key)
    }
}

/// Opens the PKI (creating the CA on first use) and the store check's
/// connection. Blocking.
fn open_pki(
    w: &Wiring,
    errors: Arc<AtomicU64>,
    floor: Arc<FloorReports>,
) -> Result<(Pki, StoreCheck), StartError> {
    let store_err =
        |e: lodestar_store::Error| StartError::pki(StartStep::Store, &ClusterError::Store(e));
    let mut store = Store::open(&w.db, w.store.clone()).map_err(store_err)?;
    let secrets = SecretStore::open_or_create(&w.data_dir)
        .map_err(|e| StartError::pki(StartStep::Secrets, &ClusterError::Secret(e)))?;
    let coordinator = Coordinator::open(&mut store, &secrets, w.clock.now_secs())
        .map_err(|e| StartError::pki(StartStep::Pki, &e))?;
    // Before any connection is served: what every remote claim counts under.
    let dht = lodestar_pipeline::register_dht(&mut store, w.clock.now_secs()).map_err(store_err)?;
    w.authority.set_remote_source(dht);
    let reader = Store::open_reader(&w.db, w.store.clone()).map_err(store_err)?;
    Ok((
        Pki {
            coordinator,
            store,
            secrets,
        },
        StoreCheck {
            reader: Mutex::new(reader),
            errors,
            floor,
            filter: w.fleet.as_ref().map(|f| f.filter.clone()),
        },
    ))
}

/// Seals the cluster's keys again with the key file's primary key, if a
/// cluster PKI exists; `Ok(false)` (and nothing written) if it never did.
/// Blocking; no server may be running on this database (an offline
/// rotation, with `serve` stopped, can call it directly).
pub(crate) fn reseal_pki(w: &Wiring) -> Result<bool, ClusterError> {
    let mut store = Store::open(&w.db, w.store.clone())?;
    if store.settings_with_prefix(PKI_PREFIX)?.is_empty() {
        return Ok(false);
    }
    let secrets = SecretStore::open_or_create(&w.data_dir)?;
    let mut coordinator = Coordinator::open(&mut store, &secrets, w.clock.now_secs())?;
    coordinator.reseal(&mut store, &secrets)?;
    Ok(true)
}

/// How often the cluster tick runs (WK-10): placement, the have-filter and
/// the filter and dictionary snapshots.
pub const TICK: Duration = Duration::from_secs(1);
/// Filter and dictionary acknowledgements one worker may have waiting for
/// the tick. An honest worker has at most a window of chunks in flight per
/// kind (`filter::WINDOW`, two kinds), so this is twice that; past it, that
/// worker's acknowledgements are dropped and counted, and no other
/// worker's are.
const ACKS_PER_WORKER: u32 = 4 * super::filter::WINDOW;
/// The tick's acknowledgement queue: room for every planned worker's share.
const ACK_QUEUE: usize = lodestar_cluster::placement::MAX_WORKERS * ACKS_PER_WORKER as usize;
/// Back-off between failed have-filter rebuilds (WK-3: a failing store
/// would otherwise be scanned again on every tick).
const REBUILD_RETRY_FIRST: Duration = Duration::from_secs(1);
const REBUILD_RETRY_MAX: Duration = Duration::from_secs(300);

/// A back-off after failures: 1 s, doubling to 5 minutes, cleared by a
/// success (WK-3's note for rebuilds; the review's N2 for snapshot reads).
#[derive(Debug)]
struct Retry {
    first: Duration,
    after: Mutex<Option<(Instant, Duration)>>,
}

impl Retry {
    fn new(first: Duration) -> Retry {
        Retry {
            first,
            after: Mutex::new(None),
        }
    }

    /// Whether a try is due.
    fn due(&self) -> bool {
        lock(&self.after).is_none_or(|(at, _)| Instant::now() >= at)
    }

    fn failed(&self) {
        let mut after = lock(&self.after);
        let wait = after.map_or(self.first, |(_, w)| (w * 2).min(REBUILD_RETRY_MAX));
        *after = Some((Instant::now() + wait, wait));
    }

    fn succeeded(&self) {
        *lock(&self.after) = None;
    }

    /// The current wait, if backing off.
    #[cfg(test)]
    fn wait(&self) -> Option<Duration> {
        lock(&self.after).map(|(_, w)| w)
    }
}

/// From this time of day (UTC), the next day's wire key and its snapshot
/// go out, so workers seal under it at 00:00Z with no gap (runner,
/// #592's B2).
pub const PRESEND_FROM: i64 = 23 * 3600;
const DAY: i64 = 86_400;

/// The time whose day the snapshot's wire key is for: `now`, or from
/// [`PRESEND_FROM`] the start of the next day.
fn key_time(now: i64) -> i64 {
    let into = now.rem_euclid(DAY);
    if into >= PRESEND_FROM {
        now - into + DAY
    } else {
        now
    }
}

/// The keys sealed records open with at `now`: yesterday's (a spool holds
/// a record for at most 24 h), today's, and from [`PRESEND_FROM`] the next
/// day's, which the snapshot sent then carries. A worker only ever holds a
/// key the coordinator built, and refuses to seal past that key's day by
/// its own clock (`Judge::judge_at`).
fn open_keys(seal_key: &[u8; 32], now: i64) -> Vec<WireKey> {
    let mut keys = wire_keys(seal_key, now);
    let next = day_of(key_time(now));
    if next > day_of(now) {
        keys.push(super::filter::wire_key(seal_key, next));
    }
    keys
}

/// Sets `keys` to the open keys at `now` when they've changed since
/// `seen` (the day, and the key day: a new day or the pre-send window).
/// Returns whether it set them.
fn follow_keys(
    keys: &WireKeys,
    seal_key: &[u8; 32],
    now: i64,
    seen: &mut Option<(u32, u32)>,
) -> bool {
    let mark = (day_of(now), day_of(key_time(now)));
    if *seen == Some(mark) {
        return false;
    }
    keys.set(open_keys(seal_key, now));
    *seen = Some(mark);
    true
}

/// The coordinator's per-process cluster state the tick drives: one
/// workers' have-filter (its observer can be set only once), one set of
/// snapshots, the counters.
struct Tick {
    placement: Arc<Placement>,
    fleet: Option<Fleet>,
    have: Arc<WorkerFilter>,
    /// The observer is set the first time a server is built.
    observing: AtomicBool,
    /// Taken out while an install runs on a blocking thread; the blocking
    /// side always puts it back, even if the tick is aborted meanwhile.
    snapshots: Mutex<Option<WorkerSnapshots>>,
    /// The intake's keys for the server being served (WK-9c).
    keys: Mutex<Option<Arc<WireKeys>>>,
    /// Filter and dictionary acknowledgements each worker has queued.
    queued_acks: Mutex<HashMap<WorkerId, u32>>,
    rebuilding: Arc<AtomicBool>,
    /// After a failed rebuild, and after a failed snapshot read.
    rebuild_retry: Arc<Retry>,
    read_retry: Retry,
    /// The have-filter is at its largest size and full; said once.
    at_cap: AtomicBool,
    /// The snapshots' store reads are failing; said once until they work.
    store_failing: AtomicBool,
    install_failures: AtomicU64,
    rebuild_failures: Arc<AtomicU64>,
    have_rebuilds: Arc<AtomicU64>,
    snapshot_installs: AtomicU64,
    acks_dropped: AtomicU64,
    /// Ticks run, for tests that wait on them.
    steps: AtomicU64,
    /// One read connection for the snapshots, opened on first use and
    /// dropped after an error.
    reader: Mutex<Option<Store>>,
    db: PathBuf,
    store: StoreConfig,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tick {
    fn new(w: &Wiring) -> Tick {
        Tick {
            placement: w.placement.clone(),
            fleet: w.fleet.clone(),
            have: Arc::new(WorkerFilter::new()),
            observing: AtomicBool::new(false),
            snapshots: Mutex::new(Some(WorkerSnapshots::new())),
            keys: Mutex::new(None),
            queued_acks: Mutex::new(HashMap::new()),
            rebuilding: Arc::new(AtomicBool::new(false)),
            rebuild_retry: Arc::new(Retry::new(REBUILD_RETRY_FIRST)),
            read_retry: Retry::new(REBUILD_RETRY_FIRST),
            at_cap: AtomicBool::new(false),
            store_failing: AtomicBool::new(false),
            install_failures: AtomicU64::new(0),
            rebuild_failures: Arc::new(AtomicU64::new(0)),
            have_rebuilds: Arc::new(AtomicU64::new(0)),
            snapshot_installs: AtomicU64::new(0),
            acks_dropped: AtomicU64::new(0),
            steps: AtomicU64::new(0),
            reader: Mutex::new(None),
            db: w.db.clone(),
            store: w.store.clone(),
        }
    }

    fn snapshots(&self) -> std::sync::MutexGuard<'_, Option<WorkerSnapshots>> {
        lock(&self.snapshots)
    }

    /// Runs `f` on the snapshots' read connection (blocking). `None` if it
    /// can't open or `f` fails; the connection is opened again next time.
    fn with_reader<T>(
        &self,
        f: impl FnOnce(&Store) -> Result<T, lodestar_store::Error>,
    ) -> Option<T> {
        let mut reader = lock(&self.reader);
        if reader.is_none() {
            *reader = Store::open_reader(&self.db, self.store.clone()).ok();
        }
        let out = f(reader.as_ref()?);
        if out.is_err() {
            *reader = None;
        }
        out.ok()
    }

    /// A snapshot store read failed: said once, until one works again, and
    /// not tried again before its back-off.
    fn store_failed(&self) {
        self.read_retry.failed();
        self.install_failures.fetch_add(1, Ordering::Relaxed);
        if !self.store_failing.swap(true, Ordering::Relaxed) {
            lodestar_log::log_event!(
                events::CLUSTER_SNAPSHOT_FAILED,
                error = lodestar_log::Error::kind("store")
            );
        }
    }

    /// Once workers are allowed: every insert reaches the workers' filter
    /// from now on (until a worker connects that costs one atomic load).
    fn observe(&self) {
        if let Some(f) = &self.fleet
            && !self.observing.swap(true, Ordering::AcqRel)
        {
            f.stored.observe(self.have.clone());
        }
    }
}

/// What `Workers` does when a worker first goes over its floor budget:
/// saves its pause (WK-14's row), so Workers shows it, it survives a
/// restart, and only an admin's resume ends it. It must not block.
pub(crate) type OverBudgetHook = Arc<dyn Fn(WorkerId) + Send + Sync>;

/// Where `Workers` registers its [`OverBudgetHook`] (empty until then).
type HookSlot = Arc<Mutex<Option<OverBudgetHook>>>;

/// The server's inbound sink: the pipeline's intake (WK-9), with snapshot
/// acknowledgements routed to the tick (WK-10). Nothing here blocks: the
/// have-filter's `ack` takes only its own mutex, and the other kinds are
/// queued for the tick, at most [`ACKS_PER_WORKER`] per worker.
struct Sink {
    remote: Option<Arc<RemoteSink>>,
    floor: Arc<FloorReports>,
    clock: Arc<dyn Clock>,
    have: Arc<WorkerFilter>,
    acks: mpsc::Sender<(WorkerId, SnapshotAck)>,
    server: OnceLock<Weak<ClusterServer>>,
    tick: Weak<Tick>,
    over_budget: HookSlot,
}

impl Sink {
    /// A worker's first floor report over its budget: far more than an
    /// honest worker reports. In this order: it's paused and its leases
    /// are taken back (so its later reports are stale), it's logged, and
    /// then `Workers` saves the pause. The save never comes first, and the
    /// first two stand whether or not it happens (#607's review).
    fn over_budget(&self, worker: WorkerId) {
        if let Some(server) = self.server.get().and_then(Weak::upgrade) {
            // `false` only for the built-in worker, which keeps its leases.
            if server.pause(worker) {
                server.authority().evict(worker);
            }
        }
        lodestar_log::log_event!(
            events::CLUSTER_FLOOR_REPORTS_OVER_BUDGET,
            worker = lodestar_log::Count(u64::from(worker.0))
        );
        let hook = self
            .over_budget
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(worker);
        }
    }
}

impl InboundSink for Sink {
    fn results(&self, worker: WorkerId, batch: Payload) -> bool {
        self.remote
            .as_ref()
            .is_some_and(|r| r.results(worker, batch))
    }

    fn counters(&self, worker: WorkerId, batch: Payload) -> bool {
        self.remote
            .as_ref()
            .is_some_and(|r| r.counters(worker, batch))
    }

    fn outcomes(&self, worker: WorkerId, accepted: Vec<(InfoHash, Lease, Outcome)>) {
        // A floor drop leaves a tombstone: the key isn't claimed, fetched
        // or stored again while it's held (WK-10d; a worker's hold lasts
        // `WORKER_FLOOR_HOLD_SECS`).
        let blocked = lodestar_sources::Loss::Blocked as u8;
        let (now, mono) = (self.clock.now_secs(), Instant::now());
        for (key, _, outcome) in &accepted {
            if !matches!(outcome, Outcome::Lost { reason } if *reason == blocked) {
                continue;
            }
            if let Reported::OverBudget { first: true } = self.floor.report(worker, key, now, mono)
            {
                self.over_budget(worker);
            }
        }
        if let Some(r) = &self.remote {
            r.outcomes(worker, accepted);
        }
    }

    fn handed_back(
        &self,
        key: InfoHash,
        token: lodestar_cluster::Token,
        lease: Lease,
    ) -> lodestar_cluster::LocalIntake {
        self.remote
            .as_ref()
            .map_or(lodestar_cluster::LocalIntake::Full, |r| {
                r.handed_back(key, token, lease)
            })
    }

    fn refuses_local(&self, key: &InfoHash) -> bool {
        self.remote.as_ref().is_some_and(|r| r.refuses_local(key))
    }

    /// Quarantined or purged: it keeps no lease restored across a restart
    /// (X-cluster-reconcile-keys).
    fn refuses_worker(&self, worker: WorkerId) -> bool {
        self.remote
            .as_ref()
            .is_some_and(|r| r.refuses_worker(worker))
    }

    fn snapshot_ack(&self, worker: WorkerId, ack: SnapshotAck) {
        if ack.kind == SnapshotKind::HaveFilter {
            if let Some(server) = self.server.get().and_then(Weak::upgrade) {
                self.have.ack(worker, ack, &server, Instant::now());
            }
            return;
        }
        let Some(tick) = self.tick.upgrade() else {
            return;
        };
        let mut queued = lock(&tick.queued_acks);
        let n = queued.entry(worker).or_insert(0);
        if *n >= ACKS_PER_WORKER || self.acks.try_send((worker, ack)).is_err() {
            drop(queued);
            tick.acks_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        *n += 1;
    }

    fn reverified(&self, worker: WorkerId, reply: ReverifyReply) {
        if let Some(r) = &self.remote {
            r.reverified(worker, reply);
        }
    }

    fn local_hints(&self, hints: Vec<HintItem>) {
        if let Some(r) = &self.remote {
            r.local_hints(hints);
        }
    }
}

/// What one tick remembers for the next.
#[derive(Debug, Default)]
struct Seen {
    /// Each connected remote worker's session id at the last tick.
    sessions: BTreeMap<WorkerId, u64>,
    /// The day and key day the open keys were last set for.
    key_day: Option<(u32, u32)>,
    /// When the coordinator DHT's address vote was last read.
    address_at: Option<Instant>,
    /// The coordinator's own share as last applied, and when (WK-10e).
    share: Option<(Politeness, Instant)>,
}

/// How often the coordinator DHT's address vote is read.
const ADDRESS_EVERY: Duration = Duration::from_secs(60);

/// Hands the planner the coordinator's public address from its DHT's
/// vote, every [`ADDRESS_EVERY`] (WK-5: without it every plan treats the
/// fleet as one address). A missing vote, or one that isn't public,
/// changes nothing; the planner itself ignores an unchanged set.
async fn coordinator_address(tick: &Tick, wiring: &Wiring, seen: &mut Seen) {
    let due = seen
        .address_at
        .is_none_or(|at| at.elapsed() >= ADDRESS_EVERY);
    let Some(slot) = wiring.coordinator_dht.as_ref().filter(|_| due) else {
        return;
    };
    seen.address_at = Some(Instant::now());
    let handle = slot.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let Some(handle) = handle else { return };
    let Ok(Some(snap)) = tokio::time::timeout(Duration::from_secs(2), handle.snapshot()).await
    else {
        return;
    };
    let ips = public_ips(snap.external_ip);
    if !ips.is_empty() {
        let _ = tick.placement.set_coordinator_ips(ips);
    }
}

/// Applies the coordinator's own share of the plan (WK-10e): at once when
/// it changes, and again every [`ADDRESS_EVERY`], so a DHT node started
/// meanwhile (a settings change restarts it) gets it within a minute. An
/// invalid share is refused and the last one stands; the coordinator's
/// DHT shard stays its own (`[dht]` settings), as before.
async fn coordinator_share(placement: &Placement, wiring: &Wiring, seen: &mut Seen) {
    let Some(apply) = &wiring.coordinator_share else {
        return;
    };
    let Ok(share) = checked_share(placement.coordinator().politeness) else {
        return;
    };
    let fresh = seen
        .share
        .is_some_and(|(s, at)| s == share && at.elapsed() < ADDRESS_EVERY);
    if fresh {
        return;
    }
    // Bounded: a stuck pool never holds the tick, and is asked again at the
    // next one.
    let applied = tokio::time::timeout(Duration::from_secs(2), apply.apply(share)).await;
    seen.share = applied.is_ok().then(|| (share, Instant::now()));
}

/// Only a public address enters the planner's set: never a loopback,
/// private, link-local, CGNAT or unspecified one (the same filter as a
/// worker's `Hello`). A v4-mapped v6 address counts as its v4.
fn public_ips(vote: Option<std::net::IpAddr>) -> Vec<std::net::IpAddr> {
    vote.map(|ip| ip.to_canonical())
        .filter(|ip| lodestar_network_policy::allows(SocketAddr::new(*ip, 1), false))
        .into_iter()
        .collect()
}

/// One server's tick: runs every [`TICK`] and applies acknowledgements as
/// they come, until it's aborted on close (before the server shuts down).
async fn run_tick(
    tick: Arc<Tick>,
    server: Arc<ClusterServer>,
    wiring: Wiring,
    mut acks: mpsc::Receiver<(WorkerId, SnapshotAck)>,
) {
    let mut every = tokio::time::interval(TICK);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut seen = Seen::default();
    loop {
        tokio::select! {
            _ = every.tick() => step(&tick, &server, &wiring, &mut seen).await,
            Some((worker, ack)) = acks.recv() => {
                if let Some(n) = lock(&tick.queued_acks).get_mut(&worker) {
                    *n = n.saturating_sub(1);
                }
                if let Some(s) = tick.snapshots().as_mut() {
                    s.ack(worker, ack, &server, Instant::now());
                }
            }
        }
    }
}

/// Aborts a task when dropped.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Waits on the tick and says once, at error level, if it panicked (the
/// review's N7): placement, snapshots and the have-filter then stop until
/// the port reopens. Aborting the returned future's task aborts the tick,
/// even before it first runs: the guard is made here, not in the future
/// (#592's delta review).
fn watch_tick(tick: JoinHandle<()>) -> impl std::future::Future<Output = ()> + Send {
    let abort = AbortOnDrop(tick.abort_handle());
    async move {
        let _abort = abort;
        if let Err(e) = tick.await
            && e.is_panic()
        {
            lodestar_log::log_event!(
                events::CLUSTER_TICK_FAILED,
                error = lodestar_log::Error::kind("panic")
            );
        }
    }
}

/// One tick (the contracts are WK-3's, WK-5's and WK-8's for WK-10):
/// 1. a worker whose session is new starts both snapshots from chunk 0;
/// 2. placement brings membership in line and queues each assignment;
/// 3. the open keys follow the day;
/// 4. the have-filter syncs, and is rebuilt on a blocking thread when due;
/// 5. the filter and dictionary snapshots are read and installed on a
///    blocking thread when due, then synced.
async fn step(tick: &Arc<Tick>, server: &Arc<ClusterServer>, wiring: &Wiring, seen: &mut Seen) {
    tick.steps.fetch_add(1, Ordering::Relaxed);
    let fleet_snapshot = server.snapshot();
    new_sessions(tick, &fleet_snapshot, seen);
    // Members whose queue was full are retried by the next tick's sync.
    let _ = tick.placement.sync(&fleet_snapshot, server);
    coordinator_share(&tick.placement, wiring, seen).await;
    coordinator_address(tick, wiring, seen).await;
    let Some(fleet) = &tick.fleet else { return };
    let now = wiring.clock.now_secs();
    if let Some(k) = lock(&tick.keys).as_ref() {
        follow_keys(k, &fleet.seal_key, now, &mut seen.key_day);
    }
    have_step(tick, server, fleet, &fleet_snapshot, wiring);
    // From 23:00Z the snapshot is built for the next day's key.
    snapshot_step(tick, server, fleet, &fleet_snapshot, key_time(now)).await;
}

/// Starts both snapshots from chunk 0 for each worker whose session is new
/// (WK-8: a worker that restarted gets them again), and only for it. The
/// server's session ids (`WorkerStatus::session`) tell a reconnect apart
/// even when it happens between two ticks, as a certificate renewal's
/// does; another worker's transfer is never touched.
fn new_sessions(tick: &Tick, fleet: &FleetSnapshot, seen: &mut Seen) {
    let now: BTreeMap<WorkerId, u64> = fleet
        .workers
        .iter()
        .filter(|w| w.worker != WorkerId::LOCAL)
        .filter_map(|w| Some((w.worker, w.session?)))
        .collect();
    // While the snapshots are out of their slot (an install), nothing is
    // noted, so the next tick sees the new sessions.
    let mut slot = tick.snapshots();
    let Some(s) = slot.as_mut() else { return };
    for (w, id) in &now {
        if seen.sessions.get(w) != Some(id) {
            s.forget(*w);
        }
    }
    seen.sessions = now;
}

/// Clears a flag when dropped.
struct Clear<'a>(&'a AtomicBool);

impl Drop for Clear<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn have_step(
    tick: &Arc<Tick>,
    server: &ClusterServer,
    fleet: &Fleet,
    snapshot: &FleetSnapshot,
    wiring: &Wiring,
) {
    let synced = tick.have.sync(snapshot, server, Instant::now());
    // Said once each time it turns true (WK-3).
    if synced.at_cap && !tick.at_cap.swap(true, Ordering::Relaxed) {
        lodestar_log::log_event!(
            events::CLUSTER_HAVE_AT_CAP,
            stored = fleet.stored.swarm_hashes()
        );
    } else if !synced.at_cap {
        tick.at_cap.store(false, Ordering::Relaxed);
    }
    // Not while the coordinator's filter is still filling at start: it
    // would be sized from a partial count (X-healthz-cold-start).
    if !synced.rebuild
        || !fleet.stored.filled()
        || !tick.rebuild_retry.due()
        || tick.rebuilding.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let (have, rebuilding, failures, rebuilds, retry) = (
        tick.have.clone(),
        tick.rebuilding.clone(),
        tick.rebuild_failures.clone(),
        tick.have_rebuilds.clone(),
        tick.rebuild_retry.clone(),
    );
    let stored = fleet.stored.swarm_hashes();
    let (db, config) = (wiring.db.clone(), wiring.store.clone());
    // Its own connection, opened in the scan: the scan is long, and the
    // snapshots' reads shouldn't wait for it.
    tokio::task::spawn_blocking(move || {
        let counts = RebuildCounts {
            rebuilding: &rebuilding,
            retry: &retry,
            failures: &failures,
            rebuilds: &rebuilds,
        };
        rebuild_have(&have, &counts, stored, |insert| {
            Store::open_reader(&db, config)?.for_each_swarm_hash(insert)
        });
    });
}

/// What a rebuild updates.
struct RebuildCounts<'a> {
    rebuilding: &'a AtomicBool,
    retry: &'a Retry,
    failures: &'a AtomicU64,
    rebuilds: &'a AtomicU64,
}

/// One rebuild of the workers' have-filter (blocking). The tick's flag is
/// cleared however it ends, a panic included. A panic in the scan becomes
/// an error inside `rebuild`, so the filter's own flag clears too and the
/// old filter stays (the review's N5); `WorkerFilter::rebuild` also clears
/// its flag if its own sizing or allocation unwinds.
fn rebuild_have(
    have: &WorkerFilter,
    c: &RebuildCounts<'_>,
    stored: u64,
    scan: impl FnOnce(&mut dyn FnMut(InfoHash)) -> Result<(), lodestar_store::Error>,
) {
    let _clear = Clear(c.rebuilding);
    let built = have.rebuild(stored, |insert| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan(insert)))
            .unwrap_or(Err(lodestar_store::Error::Corrupt("the scan panicked")))
    });
    match built {
        Ok(true) => {
            c.rebuilds.fetch_add(1, Ordering::Relaxed);
            c.retry.succeeded();
        }
        Ok(false) => {}
        Err(_) => {
            c.failures.fetch_add(1, Ordering::Relaxed);
            c.retry.failed();
        }
    }
}

/// The active file-tree dictionary as saved now. The store caches it at
/// open, so a long-lived reader's `active_file_dict` wouldn't see a newly
/// trained one: the id is read from `settings` and the bytes by that id.
/// The row is the store's own (`FILE_DICT_SETTING`), an integer.
fn active_dict(reader: &Store) -> Result<Option<i64>, lodestar_store::Error> {
    let mut stmt = reader
        .connection()
        .prepare_cached("SELECT value FROM settings WHERE key = 'file_dict'")?;
    let mut rows = stmt.query([])?;
    Ok(match rows.next()? {
        Some(row) => Some(row.get::<_, i64>(0)?),
        None => None,
    })
}

fn dict_by_id(reader: &Store, id: i64) -> Result<DictSnapshot, lodestar_store::Error> {
    let bytes: Vec<u8> =
        reader
            .connection()
            .query_row("SELECT data FROM zstd_dicts WHERE id = ?1", [id], |r| {
                r.get(0)
            })?;
    Ok(DictSnapshot { id, bytes })
}

async fn snapshot_step(
    tick: &Arc<Tick>,
    server: &ClusterServer,
    fleet: &Fleet,
    snapshot: &FleetSnapshot,
    now: i64,
) {
    let remote = snapshot
        .workers
        .iter()
        .any(|w| w.connected && w.worker != WorkerId::LOCAL);
    if remote && tick.read_retry.due() {
        let t = tick.clone();
        let read = tokio::task::spawn_blocking(move || t.with_reader(active_dict))
            .await
            .ok()
            .flatten();
        match read {
            None => tick.store_failed(),
            Some(dict_id) => {
                tick.store_failing.store(false, Ordering::Relaxed);
                tick.read_retry.succeeded();
                let engine = fleet.filter.current().version;
                let due = tick
                    .snapshots()
                    .as_ref()
                    .is_some_and(|s| s.due(&snapshot.workers, engine, now, dict_id));
                if due {
                    install(tick, fleet, engine, now, dict_id).await;
                }
            }
        }
    }
    let versions = tick.snapshots().as_mut().map(|s| {
        let _ = s.sync(snapshot, server, Instant::now());
        s.versions()
    });
    // Every tick (the review's N1): a change made while the snapshots were
    // out of their slot still reaches the plan. An unchanged pair is a
    // no-op. The coordinator's share of the replan is WK-10e's.
    if let Some((dict, filter)) = versions {
        let _ = tick.placement.set_versions(dict, filter);
    }
}

/// Reads both snapshots and installs them, on a blocking thread: at the
/// caps the read, the encode and the decode check are tens of MiB.
/// Acknowledgements that arrive meanwhile wait in the tick's queue and are
/// applied after it (stale ones are ignored by version and sequence). The
/// blocking side puts the snapshots back itself, so an abort of the tick
/// (Allow workers turned off, a reseal) can't lose them.
async fn install(tick: &Arc<Tick>, fleet: &Fleet, engine: u64, now: i64, dict_id: Option<i64>) {
    let Some(mut s) = tick.snapshots().take() else {
        return;
    };
    let (seal, t) = (fleet.seal_key, tick.clone());
    let joined = tokio::task::spawn_blocking(move || {
        let read = t.with_reader(|r| {
            let filter = read_snapshot(r, &seal, now)?;
            Ok((filter, dict_id.map(|id| dict_by_id(r, id)).transpose()?))
        });
        let installed = read.map(|(filter, dict)| {
            s.install(engine, &seal, &filter, dict.as_ref())
                .map_err(|e| wire_kind(&e))
        });
        *t.snapshots() = Some(s);
        installed
    })
    .await;
    match joined {
        Ok(Some(Ok(_))) => {
            tick.store_failing.store(false, Ordering::Relaxed);
            tick.read_retry.succeeded();
            tick.snapshot_installs.fetch_add(1, Ordering::Relaxed);
            // The new versions reach placement at the end of this tick.
        }
        // Remembered by `install`, so not read again until something
        // changes: said each time.
        Ok(Some(Err(kind))) => {
            tick.store_failing.store(false, Ordering::Relaxed);
            tick.read_retry.succeeded();
            tick.install_failures.fetch_add(1, Ordering::Relaxed);
            lodestar_log::log_event!(
                events::CLUSTER_SNAPSHOT_FAILED,
                error = lodestar_log::Error::kind(kind)
            );
        }
        Ok(None) => tick.store_failed(),
        // The read panicked: the snapshots went with it, so start again.
        Err(_) => {
            *tick.snapshots() = Some(WorkerSnapshots::new());
            tick.install_failures.fetch_add(1, Ordering::Relaxed);
            lodestar_log::log_event!(
                events::CLUSTER_SNAPSHOT_FAILED,
                error = lodestar_log::Error::kind("task_failed")
            );
        }
    }
}

/// A fixed kind for a snapshot's build error: the cap it passed, never
/// what's in it.
fn wire_kind(e: &lodestar_pipeline::wire::Error) -> &'static str {
    use lodestar_pipeline::wire::Error as E;
    match e {
        E::TooLarge(cap) | E::Invalid(cap) => cap,
        _ => "encode",
    }
}

/// The counters a server keeps, summed over every server this process
/// built (one per time "Allow workers" was turned on), so they never go
/// backwards.
#[derive(Debug, Default, Clone, Copy)]
struct Totals {
    sessions: u64,
    refused_capacity: u64,
    refused_timeout: u64,
    refused_handshake: u64,
    join_requests: u64,
    granted: u64,
    regrants: u64,
    busy: u64,
    stale_reports: u64,
    handed_back: u64,
    revoked: u64,
    protocol_errors: u64,
    version_refused: u64,
    skew_flags: u64,
    pki_errors: u64,
    check_failures: u64,
    busy_check_failed: u64,
    busy_unknown: u64,
    busy_capped: u64,
    denied_excluded: u64,
    reconcile_returned: u64,
    reconcile_unknown: u64,
    reconcile_refused: u64,
}

impl Totals {
    fn of(s: &FleetSnapshot) -> Totals {
        Totals {
            sessions: s.sessions,
            refused_capacity: s.refused,
            refused_timeout: s.handshake_timeouts,
            refused_handshake: s.handshake_failures,
            join_requests: s.join_requests,
            granted: s.harvested,
            regrants: s.regrants,
            busy: s.busy,
            stale_reports: s.stale_reports,
            handed_back: s.handed_back,
            revoked: s.revoked,
            protocol_errors: s.protocol_errors,
            version_refused: s.version_refused,
            skew_flags: s.skew_flags,
            pki_errors: s.pki_errors,
            check_failures: s.check_failures,
            busy_check_failed: s.busy_check_failed,
            busy_unknown: s.busy_unknown,
            busy_capped: s.busy_capped,
            denied_excluded: s.denied_excluded,
            reconcile_returned: s.reconcile_returned,
            reconcile_unknown: s.reconcile_unknown,
            reconcile_refused: s.reconcile_refused,
        }
    }

    fn plus(self, o: Totals) -> Totals {
        Totals {
            sessions: self.sessions + o.sessions,
            refused_capacity: self.refused_capacity + o.refused_capacity,
            refused_timeout: self.refused_timeout + o.refused_timeout,
            refused_handshake: self.refused_handshake + o.refused_handshake,
            join_requests: self.join_requests + o.join_requests,
            granted: self.granted + o.granted,
            regrants: self.regrants + o.regrants,
            busy: self.busy + o.busy,
            stale_reports: self.stale_reports + o.stale_reports,
            handed_back: self.handed_back + o.handed_back,
            revoked: self.revoked + o.revoked,
            protocol_errors: self.protocol_errors + o.protocol_errors,
            version_refused: self.version_refused + o.version_refused,
            skew_flags: self.skew_flags + o.skew_flags,
            pki_errors: self.pki_errors + o.pki_errors,
            check_failures: self.check_failures + o.check_failures,
            busy_check_failed: self.busy_check_failed + o.busy_check_failed,
            busy_unknown: self.busy_unknown + o.busy_unknown,
            busy_capped: self.busy_capped + o.busy_capped,
            denied_excluded: self.denied_excluded + o.denied_excluded,
            reconcile_returned: self.reconcile_returned + o.reconcile_returned,
            reconcile_unknown: self.reconcile_unknown + o.reconcile_unknown,
            reconcile_refused: self.reconcile_refused + o.reconcile_refused,
        }
    }
}

#[derive(Default)]
struct State {
    /// The server serving the port now, and where.
    current: Option<(Arc<ClusterServer>, SocketAddr)>,
    /// Why the port couldn't open, while it's tried again.
    failing: Option<ClusterStartFailure>,
    /// Counters of the servers already stopped.
    base: Totals,
}

type ResealReply = oneshot::Sender<Result<bool, ClusterError>>;

struct Inner {
    wiring: Wiring,
    allowed: watch::Sender<bool>,
    state: Mutex<State>,
    // Read by `ClusterHandle::reseal`, which the rotation flow calls.
    #[cfg_attr(not(test), allow(dead_code))]
    reseal: mpsc::Sender<ResealReply>,
    start_failures: AtomicU64,
    store_errors: Arc<AtomicU64>,
    tick: Arc<Tick>,
    /// Workers' floor reports, across servers (`write_floor` empties it).
    floor: Arc<FloorReports>,
    /// `Workers`' hook for a worker over its floor budget, across servers.
    over_budget: HookSlot,
    /// `Workers`' pause source, installed on each new server before it
    /// serves anyone.
    pause_source: Mutex<Option<PauseSource>>,
    /// Quarantined and purged workers (WK-13), seeded before the first
    /// server serves.
    standing: Arc<super::quarantine::Standing>,
    /// `Workers`' verdicts for failed re-verifications (WK-13b): each new
    /// server's intake re-verifies only once they're set.
    reverify: Mutex<Option<Arc<dyn Verdicts>>>,
}

/// The workers saved as paused (WK-14's rows), for a new server. A row
/// that doesn't parse is read as paused unless it says otherwise
/// (`Saved::maybe_paused`); a store that can't be read is an error, and
/// the server doesn't start (fails closed).
fn saved_pauses(
    db: &std::path::Path,
    config: StoreConfig,
) -> Result<Vec<WorkerId>, lodestar_store::Error> {
    let store = Store::open(db, config)?;
    let rows = store.settings_with_prefix(super::ops::PREFS_PREFIX)?;
    Ok(rows
        .into_iter()
        .filter_map(|(key, text)| {
            let id = key
                .strip_prefix(super::ops::PREFS_PREFIX)?
                .parse::<u32>()
                .ok()
                .filter(|&id| id != 0)?;
            let paused = match super::ops::Saved::parse(&text) {
                Some(s) => s.paused(),
                None => super::ops::Saved::maybe_paused(&text),
            };
            paused.then_some(WorkerId(id))
        })
        .collect())
}

/// How long `close` waits for an aborted tick to go.
const CLOSE_TICK: Duration = Duration::from_secs(10);

/// A running server, its `serve` task and its tick.
struct Running {
    server: Arc<ClusterServer>,
    task: JoinHandle<()>,
    ticker: JoinHandle<()>,
    /// Closes when the tick's future is gone (ended, or dropped by its
    /// abort), so `close` can wait for the tick, not only its watcher.
    tick_gone: watch::Receiver<()>,
}

impl Inner {
    /// Starts re-verifying this server's workers' results (WK-13b), on a
    /// store connection of its own, under a sampler key from the system's
    /// random source that's kept nowhere else. Without `Workers`' verdicts,
    /// a store or a random source, nothing starts: the rows stay
    /// unverified, which every privacy gate already treats as private.
    /// Only for `server` while it's the one serving: a close that came
    /// while the store opened wins.
    async fn start_reverify(&self, remote: &Arc<RemoteIntake>, server: &Arc<ClusterServer>) {
        let Some(verdicts) = lock(&self.reverify).clone() else {
            return;
        };
        let mut key = [0u8; 16];
        if getrandom::fill(&mut key).is_err() {
            return;
        }
        let (db, config) = (self.wiring.db.clone(), self.wiring.store.clone());
        let Ok(Ok(store)) = tokio::task::spawn_blocking(move || Store::open(&db, config)).await
        else {
            self.store_errors.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let sampler = Sampler::new(key, reverify::ONE_IN);
        // Under the state lock: `close` clears `current` under it and
        // stops the checks after, so a start either sees the server gone
        // or is stopped.
        let state = self.state();
        if state
            .current
            .as_ref()
            .is_some_and(|(s, _)| Arc::ptr_eq(s, server))
        {
            remote.start_reverify(store, sampler, verdicts, reverify::SETTLE);
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn open(&self) -> Result<Running, StartError> {
        let listen = self.wiring.settings.listen;
        // Bound first: a port that's taken creates no CA.
        let listener = TcpListener::bind(listen)
            .await
            .map_err(|e| StartError::bind(listen, &e))?;
        let addr = listener
            .local_addr()
            .map_err(|e| StartError::bind(listen, &e))?;
        let (w, errors) = (self.wiring.clone(), self.store_errors.clone());
        let floor = self.floor.clone();
        let (pki, check) = tokio::task::spawn_blocking(move || open_pki(&w, errors, floor))
            .await
            .map_err(|_| StartError::task())??;
        let (db, store) = (self.wiring.db.clone(), self.wiring.store.clone());
        let standing = self.standing.clone();
        let paused = tokio::task::spawn_blocking(move || {
            // Quarantined and purged workers too (WK-13), read before any
            // result can arrive: a store that can't be read doesn't serve.
            standing.seed(&db, store.clone())?;
            saved_pauses(&db, store)
        })
        .await
        .map_err(|_| StartError::task())?
        .map_err(|e| StartError::pki(StartStep::Pauses, &ClusterError::Store(e)))?;
        let preparer = check
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .preparer();
        let check: Arc<dyn StoredKeys> = Arc::new(check);
        let config = server_config(&self.wiring.settings);
        // The intake (WK-9); the writer's backpressure is WK-9b's.
        let attached = self.wiring.remote.as_ref().map(|r| {
            super::intake::attach(
                r,
                preparer,
                check.clone(),
                self.standing.clone(),
                config.hints_allow_private,
            )
        });
        let (acks, ack_rx) = mpsc::channel(ACK_QUEUE);
        let sink = Arc::new(Sink {
            remote: attached.as_ref().map(|a| a.sink.clone()),
            floor: self.floor.clone(),
            clock: self.wiring.clock.clone(),
            have: self.tick.have.clone(),
            acks,
            server: OnceLock::new(),
            tick: Arc::downgrade(&self.tick),
            over_budget: self.over_budget.clone(),
        });
        let hooks = ServerHooks {
            authority: self.wiring.authority.clone(),
            stored: Some(check),
            sink: Some(sink.clone() as _),
            admission: attached.as_ref().map(|a| a.sink.clone() as _),
        };
        let server = ClusterServer::with_hooks(pki, self.wiring.clock.clone(), config, hooks)
            .map_err(|e| StartError::pki(StartStep::Server, &e))?;
        let _ = sink.server.set(Arc::downgrade(&server));
        if let (Some(a), Some(r)) = (&attached, &self.wiring.remote) {
            a.serving(r, &server);
        }
        // Sealed records open from the first result on, a spool replayed
        // after a restart included (WK-9c's note for WK-10).
        let keys = attached.as_ref().map(|a| a.keys.clone());
        if let (Some(k), Some(f)) = (&keys, &self.wiring.fleet) {
            k.set(open_keys(&f.seal_key, self.wiring.clock.now_secs()));
        }
        *lock(&self.tick.keys) = keys;
        // The last server's queue went with it.
        lock(&self.tick.queued_acks).clear();
        self.tick.observe();
        // The saved pauses are in before the first connection is served:
        // a paused worker that reconnects at once is never granted a key
        // (WK-14's window; `Workers` re-applies them too, later).
        for w in paused.into_iter().chain(self.standing.refused_workers()) {
            server.pause(w);
        }
        // And every session asks `Workers` (unsaved pauses included).
        if let Some(source) = lock(&self.pause_source).clone() {
            server.set_pause_source(source);
        }
        let task = tokio::spawn(server.clone().serve(listener));
        let (gone, tick_gone) = watch::channel(());
        let tick = run_tick(
            self.tick.clone(),
            server.clone(),
            self.wiring.clone(),
            ack_rx,
        );
        let ticker = tokio::spawn(watch_tick(tokio::spawn(async move {
            let _gone = gone;
            tick.await;
        })));
        self.state().current = Some((server.clone(), addr));
        // After `current` is set, so `Workers` registering its verdicts at
        // any moment starts the checks: here, in `on_reverify_failed`, or
        // in both (the second start replaces the first).
        if let Some(r) = &self.wiring.remote {
            self.start_reverify(r, &server).await;
        }
        lodestar_log::log_event!(
            events::CLUSTER_LISTENING,
            address = lodestar_log::Listen(addr)
        );
        Ok(Running {
            server,
            task,
            ticker,
            tick_gone,
        })
    }

    async fn close(&self, running: Running, reason: &'static str) {
        if let Some(r) = &self.wiring.remote {
            r.serving(None, false);
            // No checks outlive the server that started them (WK-13b).
            r.stop_reverify();
        }
        running.ticker.abort();
        let _ = running.ticker.await;
        // Aborting the watcher aborts the tick, which goes at its next
        // await: waited for here (#592's review), so nothing of the old
        // tick runs on once the port is closed. Blocking work it started
        // (a rebuild, an install) finishes by itself and finds the server
        // gone.
        let mut gone = running.tick_gone;
        let _ =
            tokio::time::timeout(CLOSE_TICK, async { while gone.changed().await.is_ok() {} }).await;
        let after = lodestar_cluster::cutoff::hand_over(running.server.heartbeat_interval());
        running.server.shutdown();
        let _ = running.task.await;
        // From here [`run`] looks after the shares of the workers that were
        // connected.
        self.wiring.placement.closed(Instant::now(), after);
        {
            let mut state = self.state();
            state.base = state.base.plus(Totals::of(&running.server.snapshot()));
            state.current = None;
        }
        // Again once `current` is cleared: a start that was opening its
        // store finds the server gone, or started before this and stops.
        if let Some(r) = &self.wiring.remote {
            r.stop_reverify();
        }
        lodestar_log::log_event!(events::CLUSTER_CLOSED, reason = reason);
    }

    /// Opens the port. A failure is counted, and the next try is set in
    /// `retry` (X-cluster-start-retry); a success clears it.
    async fn try_open(&self, retry: &mut Option<StartRetry>) -> Option<Running> {
        match self.open().await {
            Ok(r) => {
                *retry = None;
                self.state().failing = None;
                Some(r)
            }
            Err(e) => {
                let next = StartRetry::after(retry.take(), &e);
                self.counted(&e, next.said);
                self.state().failing = Some(ClusterStartFailure {
                    step: e.step,
                    kind: e.kind,
                    next_retry_at: self
                        .wiring
                        .clock
                        .now_secs()
                        .saturating_add(i64::try_from(next.wait.as_secs()).unwrap_or(i64::MAX)),
                });
                *retry = Some(next);
                None
            }
        }
    }

    /// Workers are off: nothing is tried, so nothing is failing.
    fn not_trying(&self, retry: &mut Option<StartRetry>) {
        *retry = None;
        self.state().failing = None;
    }

    fn failed(&self, e: &StartError) {
        self.counted(e, true);
    }

    /// Counts a failed start, and logs it if `say`.
    fn counted(&self, e: &StartError, say: bool) {
        self.start_failures.fetch_add(1, Ordering::Relaxed);
        if say {
            lodestar_log::log_event!(
                events::CLUSTER_START_FAILED,
                step = e.step.as_str(),
                error = lodestar_log::Error::kind(e.kind.as_str())
            );
        }
    }
}

/// The cluster port's controls and metrics, for `serve`'s other parts.
#[derive(Clone)]
pub struct ClusterHandle(Arc<Inner>);

impl std::fmt::Debug for ClusterHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterHandle")
            .field("allowed", &self.allowed())
            .field("listening", &self.local_addr())
            .finish()
    }
}

impl ClusterHandle {
    /// Sets `Workers`' pause source: on the server serving now, and on
    /// every server started from here on, before it serves anyone.
    pub(crate) fn set_pause_source(&self, source: PauseSource) {
        *lock(&self.0.pause_source) = Some(source.clone());
        if let Some(server) = self.server() {
            server.set_pause_source(source);
        }
    }

    /// The pause source `Workers` set, if any.
    pub(crate) fn pause_source(&self) -> Option<PauseSource> {
        lock(&self.0.pause_source).clone()
    }

    /// Quarantined and purged workers (WK-13): the intake refuses what
    /// they send, and `Workers` changes it.
    pub(crate) fn standing(&self) -> &Arc<super::quarantine::Standing> {
        &self.0.standing
    }

    /// Where `lodestar.db` is, and how to open it (for a purge's own
    /// connection).
    pub(crate) fn store_at(&self) -> (PathBuf, StoreConfig) {
        (self.0.wiring.db.clone(), self.0.wiring.store.clone())
    }

    /// Where failed re-verifications go (WK-13b): set once by `Workers`,
    /// which opens after the cluster starts. A server opened from now on
    /// re-verifies its workers' results, and so does one serving already.
    pub(crate) fn on_reverify_failed(&self, verdicts: Arc<dyn Verdicts>) {
        *lock(&self.0.reverify) = Some(verdicts);
        let Some(remote) = self.0.wiring.remote.clone() else {
            return;
        };
        if let Some(server) = self.server()
            && !remote.reverifying()
        {
            let inner = self.0.clone();
            tokio::spawn(async move { inner.start_reverify(&remote, &server).await });
        }
    }

    /// Registers what to do when a worker first goes over its floor
    /// budget (`Workers` saves the pause). One hook; a later call replaces
    /// it.
    pub(crate) fn on_floor_over_budget(&self, hook: OverBudgetHook) {
        *self
            .0
            .over_budget
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// A floor report from `worker` for a key made of `a` and `b`, as the
    /// sink takes one; `true` if it was taken (within the budget).
    #[cfg(test)]
    pub(crate) fn floor_report_for_test(&self, worker: WorkerId, a: u8, b: usize) -> bool {
        let mut key = [a; 20];
        key[1..9].copy_from_slice(&(b as u64).to_le_bytes());
        self.0
            .floor
            .report(worker, &InfoHash(key), 1, Instant::now())
            == Reported::Taken
    }

    /// How many of `worker`'s floor reports aren't written yet.
    #[cfg(test)]
    pub(crate) fn floor_pending_for_test(&self, worker: WorkerId) -> usize {
        self.0
            .floor
            .pending()
            .values()
            .filter(|r| r.worker == worker.0)
            .count()
    }

    /// A revoke's floor side ([`FloorReports::revoke`]): the worker's
    /// reports not written yet and its budget window go, and so do its
    /// written reports. Blocking. Returns the rows deleted.
    pub(crate) fn revoke_floor_reports(
        &self,
        worker: WorkerId,
    ) -> Result<usize, lodestar_store::Error> {
        let w = &self.0.wiring;
        self.0.floor.revoke(worker, &w.db, w.store.clone())
    }

    /// Turns "Allow workers" on or off; the port follows in the
    /// background. Not saved: the config (and, later, Settings →
    /// Workers) decides at the next start.
    // Settings → Workers calls it (WK-14); tests do today.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_allowed(&self, allowed: bool) {
        // Only a change wakes the port's task: a settings save that leaves
        // "Allow workers" as it was doesn't try a failing start at once or
        // reset its back-off.
        self.0.allowed.send_if_modified(|now| {
            let changed = *now != allowed;
            *now = allowed;
            changed
        });
    }

    pub fn allowed(&self) -> bool {
        *self.0.allowed.borrow()
    }

    /// Why the cluster port couldn't open, while it's being tried again
    /// (for the workers API).
    pub fn start_failure(&self) -> Option<ClusterStartFailure> {
        self.0.state().failing
    }

    /// Where the cluster port is listening, while it is.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.0.state().current.as_ref().map(|(_, a)| *a)
    }

    /// The server serving the port now (for the workers API, WK-14).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn server(&self) -> Option<Arc<ClusterServer>> {
        self.0.state().current.as_ref().map(|(s, _)| s.clone())
    }

    /// Secrets-key rotation's cluster step, between `SecretStore::rotate`
    /// (which saved the new key to `secrets.key`) and
    /// `SecretStore::retire_old_keys`: stops the server, seals the
    /// cluster's keys again with the new primary key, and serves again if
    /// workers are allowed. `Ok(false)` if there's no cluster PKI to seal
    /// (nothing is created). Retire the old keys only after `Ok`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn reseal(&self) -> Result<bool, ClusterError> {
        let (reply, answer) = oneshot::channel();
        let stopped = || ClusterError::Corrupt("the cluster task has stopped");
        self.0.reseal.send(reply).await.map_err(|_| stopped())?;
        answer.await.map_err(|_| stopped())?
    }

    /// The `lodestar_cluster_*` series (docs/metrics.md, "Cluster port").
    pub fn render(&self, out: &mut String) {
        let inner = &self.0;
        let (snapshot, base) = {
            let state = inner.state();
            (
                state.current.as_ref().map(|(s, _)| s.snapshot()),
                state.base,
            )
        };
        let totals = snapshot.as_ref().map_or(base, |s| base.plus(Totals::of(s)));
        let mut o = Out(out);
        o.one(
            "cluster_allowed",
            "gauge",
            "1 when workers are on ([cluster] enabled).",
            u8::from(self.allowed()),
        );
        o.one(
            "cluster_listening",
            "gauge",
            "1 while the cluster port is bound and served.",
            u8::from(snapshot.is_some()),
        );
        o.one(
            "cluster_start_failing",
            "gauge",
            "1 while workers are on but the cluster port couldn't open and is being tried again.",
            u8::from(inner.state().failing.is_some()),
        );
        let connected = snapshot
            .as_ref()
            .map_or(0, |s| s.workers.iter().filter(|w| w.connected).count());
        o.one(
            "cluster_workers_connected",
            "gauge",
            "Remote workers with a live session.",
            connected,
        );
        o.one(
            "cluster_handshaking",
            "gauge",
            "Connections still in their pre-authentication handshake.",
            snapshot.as_ref().map_or(0, |s| s.handshaking),
        );
        o.one(
            "cluster_leases_held",
            "gauge",
            "Leases held by remote workers.",
            snapshot
                .as_ref()
                .map_or(0, |s| s.workers.iter().map(|w| w.leases).sum::<usize>()),
        );
        o.one(
            "cluster_leases_waiting",
            "gauge",
            "Keys whose lease ended without an outcome, waiting to be granted again.",
            snapshot.as_ref().map_or(0, |s| s.pending),
        );
        o.one(
            "cluster_sessions_total",
            "counter",
            "Worker sessions started.",
            totals.sessions,
        );
        o.family(
            "cluster_preauth_refused_total",
            "counter",
            "Connections closed before authentication, by reason.",
        );
        for (reason, n) in [
            ("capacity", totals.refused_capacity),
            ("handshake_timeout", totals.refused_timeout),
            ("handshake_failed", totals.refused_handshake),
        ] {
            o.value(
                "cluster_preauth_refused_total",
                &format!("reason=\"{reason}\""),
                n,
            );
        }
        claims_busy(&mut o, &totals);
        lease_reconcile(&mut o, &totals);
        for (name, help, n) in [
            (
                "cluster_join_requests_total",
                "Join requests answered (granted or refused).",
                totals.join_requests,
            ),
            (
                "cluster_granted_total",
                "Keys granted to remote workers for the first time.",
                totals.granted,
            ),
            (
                "cluster_regrants_total",
                "Keys granted again after their lease ended without an outcome.",
                totals.regrants,
            ),
            (
                "cluster_busy_total",
                "Claimed keys denied because grants were held back.",
                totals.busy,
            ),
            (
                "cluster_handed_back_total",
                "Keys a remote worker found too large, handed to the built-in worker.",
                totals.handed_back,
            ),
            (
                "cluster_stale_reports_total",
                "Reports with a stale fencing token, ignored.",
                totals.stale_reports,
            ),
            (
                "cluster_revoked_total",
                "Sessions closed because their certificate was revoked or expired.",
                totals.revoked,
            ),
            (
                "cluster_protocol_errors_total",
                "Sessions closed for a protocol error.",
                totals.protocol_errors,
            ),
            (
                "cluster_version_refused_total",
                "Workers refused for a protocol major version mismatch.",
                totals.version_refused,
            ),
            (
                "cluster_claims_denied_excluded_total",
                "Claimed keys denied as stored only because the store check excludes them for that worker.",
                totals.denied_excluded,
            ),
            (
                "cluster_skew_flags_total",
                "Times a worker's clock was flagged as too far off.",
                totals.skew_flags,
            ),
            (
                "cluster_pki_errors_total",
                "Failed PKI reloads or upkeep on the heartbeat tick.",
                totals.pki_errors,
            ),
            (
                "cluster_start_failures_total",
                "Times turning the cluster port on failed (bind or PKI), each retry included.",
                inner.start_failures.load(Ordering::Relaxed),
            ),
            (
                "cluster_store_check_errors_total",
                "Store reads that failed in the check before a grant (the key is refused, or a re-grant waits).",
                inner.store_errors.load(Ordering::Relaxed) + totals.check_failures,
            ),
            (
                "cluster_have_rebuilds_total",
                "Times the workers' have-filter was built or rebuilt from the store.",
                inner.tick.have_rebuilds.load(Ordering::Relaxed),
            ),
            (
                "cluster_have_rebuild_failures_total",
                "Workers' have-filter rebuilds that failed (the old filter stays).",
                inner.tick.rebuild_failures.load(Ordering::Relaxed),
            ),
            (
                "cluster_snapshot_installs_total",
                "Filter and dictionary snapshots built for remote workers.",
                inner.tick.snapshot_installs.load(Ordering::Relaxed),
            ),
            (
                "cluster_snapshot_install_failures_total",
                "Snapshot builds or store reads that failed (workers keep the ones they have).",
                inner.tick.install_failures.load(Ordering::Relaxed),
            ),
            (
                "cluster_snapshot_acks_dropped_total",
                "Snapshot acknowledgements dropped because that worker had too many waiting for the tick.",
                inner.tick.acks_dropped.load(Ordering::Relaxed),
            ),
        ] {
            o.one(name, "counter", help, n);
        }
        o.one(
            "cluster_have_filter_bytes",
            "gauge",
            "Memory the workers' have-filter holds (0 until a remote worker connects).",
            inner.tick.have.memory_bytes(),
        );
        o.one(
            "cluster_have_filter_at_cap",
            "gauge",
            "1 when the workers' have-filter is at its largest size and full.",
            u8::from(inner.tick.at_cap.load(Ordering::Relaxed)),
        );
        let floor = &inner.floor;
        o.one(
            "cluster_floor_reports_pending",
            "gauge",
            "Remote workers' floor drops not yet written as tombstones (refused to every claim meanwhile).",
            floor.len(),
        );
        o.one(
            "cluster_floor_lapsed_keys",
            "gauge",
            "Keys whose worker floor report lapsed, remembered with their workers (65,536 at most).",
            floor.lapsed_len(),
        );
        for (name, help, n) in [
            (
                "cluster_floor_reports_total",
                "Floor drops remote workers reported (Lost as blocked).",
                &floor.reported,
            ),
            (
                "cluster_floor_reports_written_total",
                "Workers' floor drops written as worker-floor tombstones.",
                &floor.written,
            ),
            (
                "cluster_floor_report_write_failures_total",
                "Writes of workers' floor drops the store refused; the reports are kept and tried again.",
                &floor.write_failures,
            ),
            (
                "cluster_floor_reports_over_budget_total",
                "Floor drops reported past a worker's budget (100 an hour): dropped; the worker is paused and its leases taken back.",
                &floor.over_budget,
            ),
            (
                "cluster_floor_reports_turned_away_total",
                "Floor drops within a budget reported while 100,000 were already pending: counted only.",
                &floor.turned_away,
            ),
            (
                "cluster_floor_reports_lapsed_total",
                "Floor drops refused because the same worker's report of the key lapsed: nothing held, no budget used.",
                &floor.lapsed_refused,
            ),
            (
                "cluster_floor_lapsed_evicted_total",
                "Lapsed keys forgotten because 65,536 were already remembered (oldest out).",
                &floor.lapsed_evicted,
            ),
        ] {
            o.one(name, "counter", help, n.load(Ordering::Relaxed));
        }
    }
}

/// Claimed keys denied as busy, by cause (X-wk-busy-metrics): the
/// coordinator's side of the workers' busy retry. A fixed set of four
/// causes (`capped`: the worker holds its lease cap, CLUSTER-02); no key,
/// worker or free-form label.
fn claims_busy(o: &mut Out<'_>, totals: &Totals) {
    o.family(
        "cluster_claims_busy_total",
        "counter",
        "Claimed keys denied as busy (claim again later), by cause.",
    );
    for (cause, n) in [
        ("held_back", totals.busy),
        ("check_failed", totals.busy_check_failed),
        ("key_unknown", totals.busy_unknown),
        ("capped", totals.busy_capped),
    ] {
        o.value(
            "cluster_claims_busy_total",
            &format!("cause=\"{cause}\""),
            n,
        );
    }
}

/// WK-11b: what workers' reconcile lists did.
fn lease_reconcile(o: &mut Out<'_>, totals: &Totals) {
    o.family(
        "cluster_lease_reconcile_total",
        "counter",
        "Leases workers' reconcile lists gave back, listed leases not on record, and lists refused.",
    );
    for (result, n) in [
        ("returned", totals.reconcile_returned),
        ("unknown", totals.reconcile_unknown),
        ("refused", totals.reconcile_refused),
    ] {
        o.value(
            "cluster_lease_reconcile_total",
            &format!("result=\"{result}\""),
            n,
        );
    }
}

struct Out<'a>(&'a mut String);

impl Out<'_> {
    fn family(&mut self, name: &str, kind: &str, help: &str) {
        use std::fmt::Write;
        let _ = writeln!(self.0, "# HELP lodestar_{name} {help}");
        let _ = writeln!(self.0, "# TYPE lodestar_{name} {kind}");
    }

    fn value(&mut self, name: &str, labels: &str, v: impl std::fmt::Display) {
        use std::fmt::Write;
        let _ = writeln!(self.0, "lodestar_{name}{{{labels}}} {v}");
    }

    fn one(&mut self, name: &str, kind: &str, help: &str, v: impl std::fmt::Display) {
        use std::fmt::Write;
        self.family(name, kind, help);
        let _ = writeln!(self.0, "lodestar_{name} {v}");
    }
}

/// The cluster port, following "Allow workers" until [`shutdown`](Self::shutdown).
pub struct Cluster {
    handle: ClusterHandle,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    /// Writes workers' floor reports; it ends after a last flush, once
    /// `writer_stop` fires.
    writer_stop: watch::Sender<bool>,
    writer: JoinHandle<()>,
}

impl std::fmt::Debug for Cluster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.handle.fmt(f)
    }
}

impl Cluster {
    /// Starts following `[cluster] enabled`. If it's on, the port is bound
    /// and the PKI opened before this returns, and a failure is returned.
    /// If it's off, nothing is bound, opened or created.
    pub async fn start(wiring: Wiring) -> Result<Cluster, StartError> {
        let enabled = wiring.settings.enabled;
        let (allowed, follow) = watch::channel(enabled);
        let (reseal, reseals) = mpsc::channel(1);
        let tick = Arc::new(Tick::new(&wiring));
        let wiring_held = wiring.held.clone();
        let inner = Arc::new(Inner {
            tick,
            wiring,
            allowed,
            state: Mutex::new(State::default()),
            reseal,
            start_failures: AtomicU64::new(0),
            store_errors: Arc::new(AtomicU64::new(0)),
            floor: Arc::new(FloorReports::new(wiring_held)),
            over_budget: HookSlot::default(),
            pause_source: Mutex::new(None),
            standing: Arc::default(),
            reverify: Mutex::new(None),
        });
        let running = if enabled {
            match inner.open().await {
                Ok(r) => Some(r),
                Err(e) => {
                    inner.failed(&e);
                    return Err(e);
                }
            }
        } else {
            None
        };
        let (stop, stopped) = watch::channel(false);
        // The writer's own stop, fired only once the sessions are gone.
        let (writer_stop, writer_stopped) = watch::channel(false);
        let writer = tokio::spawn(write_floor(
            inner.floor.clone(),
            inner.wiring.db.clone(),
            inner.wiring.store.clone(),
            inner.wiring.clock.clone(),
            writer_stopped,
        ));
        let task = tokio::spawn(run(inner.clone(), follow, reseals, stopped, running));
        Ok(Cluster {
            handle: ClusterHandle(inner),
            stop,
            task,
            writer_stop,
            writer,
        })
    }

    pub fn handle(&self) -> ClusterHandle {
        self.handle.clone()
    }

    /// Stops every session and closes the port. Before the pipeline stops,
    /// so no remote work arrives while it saves.
    pub async fn shutdown(self) {
        let writer = self.stop_serving().await;
        writer.finish().await;
    }

    /// Stops every session and closes the port; the floor writer still
    /// runs (a session could deliver a report until the port closed).
    async fn stop_serving(self) -> FloorWriter {
        let _ = self.stop.send(true);
        let _ = self.task.await;
        FloorWriter {
            stop: self.writer_stop,
            task: self.writer,
        }
    }
}

/// The floor writer after the sessions are gone.
struct FloorWriter {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl FloorWriter {
    /// Writes the last reports, then ends: before the pipeline stops.
    async fn finish(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

/// The first wait before a failed start is tried again.
const START_RETRY_FIRST: Duration = Duration::from_secs(2);
/// The longest wait between tries.
const START_RETRY_MAX: Duration = Duration::from_secs(300);

/// The next try after a failed start, while "Allow workers" stays on: 2 s,
/// doubling to 5 minutes (X-cluster-start-retry). A run of failures logs
/// its first, and then only a failure of another step or kind; every try
/// is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StartRetry {
    at: tokio::time::Instant,
    wait: Duration,
    /// The step and kind last logged.
    seen: (StartStep, StartKind),
    /// Whether this failure was logged.
    said: bool,
}

impl StartRetry {
    fn after(last: Option<StartRetry>, e: &StartError) -> StartRetry {
        let wait = last.map_or(START_RETRY_FIRST, |r| (r.wait * 2).min(START_RETRY_MAX));
        let seen = (e.step, e.kind);
        StartRetry {
            at: tokio::time::Instant::now() + wait,
            wait,
            seen,
            said: last.is_none_or(|r| r.seen != seen),
        }
    }
}

/// Follows "Allow workers" and reseal requests until `stopped`.
async fn run(
    inner: Arc<Inner>,
    mut allowed: watch::Receiver<bool>,
    mut reseals: mpsc::Receiver<ResealReply>,
    mut stopped: watch::Receiver<bool>,
    mut running: Option<Running>,
) {
    // Set only while workers are allowed and the port isn't open.
    let mut retry: Option<StartRetry> = None;
    // What the coordinator was given while no tick does it: with the port
    // closed, the workers' shares still end in time.
    let mut seen = Seen::default();
    let mut owed = false;
    loop {
        let due = retry.map(|r| r.at);
        let placement = &inner.wiring.placement;
        if running.is_some() {
            // Once after a close too: its last tick may not have got through.
            (seen, owed) = (Seen::default(), true);
        }
        let holding = running.is_none() && (placement.holding() || owed);
        tokio::select! {
            _ = stopped.changed() => break,
            () = tokio::time::sleep(TICK), if holding => {
                placement.expire(Instant::now());
                coordinator_share(placement, &inner.wiring, &mut seen).await;
                owed = seen.share.is_none();
            }
            changed = allowed.changed() => {
                if changed.is_err() {
                    break;
                }
                let want = *allowed.borrow_and_update();
                if !want {
                    inner.not_trying(&mut retry);
                }
                match (want, running.take()) {
                    (false, Some(r)) => inner.close(r, "workers_off").await,
                    (true, None) => running = inner.try_open(&mut retry).await,
                    (_, r) => running = r,
                }
            }
            () = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                running = inner.try_open(&mut retry).await;
            }
            Some(reply) = reseals.recv() => {
                if let Some(r) = running.take() {
                    inner.close(r, "reseal").await;
                }
                let w = inner.wiring.clone();
                let resealed = tokio::task::spawn_blocking(move || reseal_pki(&w))
                    .await
                    .unwrap_or(Err(ClusterError::Corrupt("the reseal task failed")));
                if *allowed.borrow_and_update() {
                    running = inner.try_open(&mut retry).await;
                } else {
                    inner.not_trying(&mut retry);
                }
                let _ = reply.send(resealed);
            }
        }
    }
    if let Some(r) = running {
        inner.close(r, "shutdown").await;
    }
    // Stopped: nothing is tried any more, so nothing is failing.
    inner.state().failing = None;
}

#[cfg(test)]
mod tests {
    use lodestar_cluster::{Credentials, JoinToken, Joining, NoEvents, SystemClock};

    use super::*;

    const DEADLINE: Duration = Duration::from_secs(20);
    const WAIT: Duration = Duration::from_secs(15);

    fn wiring(dir: &std::path::Path, enabled: bool, listen: SocketAddr) -> Wiring {
        Wiring {
            db: dir.join("lodestar.db"),
            store: StoreConfig::default(),
            data_dir: dir.to_path_buf(),
            authority: Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents))),
            remote: None,
            settings: config::Cluster {
                enabled,
                listen,
                ..config::Cluster::default()
            },
            clock: Arc::new(SystemClock),
            placement: Arc::new(Placement::new(false)),
            fleet: None,
            coordinator_dht: None,
            coordinator_share: None,
            held: None,
        }
    }

    fn any_port() -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 0))
    }

    /// Polls `what` until it holds; fails with what it last saw.
    async fn until<T: std::fmt::Debug>(name: &str, mut what: impl FnMut() -> (bool, T)) -> T {
        let start = Instant::now();
        loop {
            let (done, seen) = what();
            if done {
                return seen;
            }
            assert!(start.elapsed() < DEADLINE, "{name}: still {seen:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn pki_rows(dir: &std::path::Path) -> usize {
        let store = Store::open(dir.join("lodestar.db"), StoreConfig::default()).unwrap();
        store.settings_with_prefix(PKI_PREFIX).unwrap().len()
    }

    fn metrics(h: &ClusterHandle) -> String {
        let mut out = String::new();
        h.render(&mut out);
        out
    }

    fn series(text: &str, name: &str) -> u64 {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.parse().ok())
            .unwrap_or_else(|| panic!("{name} missing:\n{text}"))
    }

    async fn join(h: &ClusterHandle, name: &str) -> Credentials {
        let server = h.server().expect("serving");
        let token = server.create_join_token(name).await.unwrap();
        let joining = Joining::new(JoinToken::parse(&token.expose()).unwrap()).unwrap();
        let addr = h.local_addr().unwrap().to_string();
        lodestar_cluster::join(&addr, joining, Arc::new(SystemClock), WAIT)
            .await
            .unwrap()
    }

    /// A mutual-TLS link, upgraded, before `Hello`.
    async fn link(h: &ClusterHandle, creds: &Credentials) -> Option<lodestar_cluster::WorkerLink> {
        let addr = h.local_addr()?.to_string();
        lodestar_cluster::connect(&addr, creds, Arc::new(SystemClock), WAIT)
            .await
            .ok()
    }

    /// `Hello`, then `Welcome`, on `link`.
    async fn hello(
        link: lodestar_cluster::WorkerLink,
        creds: &Credentials,
    ) -> Result<lodestar_cluster::WorkerSession, lodestar_cluster::ClientError> {
        let hello = lodestar_cluster::proto::Hello::new(creds.worker().0, Default::default());
        let config = lodestar_cluster::WorkerConfig {
            auto_heartbeat: false,
            ..lodestar_cluster::WorkerConfig::default()
        };
        lodestar_cluster::WorkerSession::start(link, hello, Arc::new(SystemClock), config).await
    }

    /// Whether `creds` gets a session (TLS, the upgrade, then `Hello` and
    /// `Welcome`).
    async fn connects(h: &ClusterHandle, creds: &Credentials) -> bool {
        match link(h, creds).await {
            Some(l) => hello(l, creds).await.is_ok(),
            None => false,
        }
    }

    #[tokio::test]
    async fn off_binds_and_creates_nothing_until_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster::start(wiring(dir.path(), false, any_port()))
            .await
            .unwrap();
        let h = cluster.handle();
        assert_eq!(h.local_addr(), None);
        assert!(h.server().is_none());
        // Not even the database or the secrets key is touched.
        assert!(!dir.path().join("lodestar.db").exists());
        assert!(!dir.path().join(SecretStore::KEY_FILE).exists());
        // Still nothing once the floor writer's first expiry (at start)
        // is done: it finds no database and leaves it uncreated.
        until("the first expiry", || {
            let n = h.0.floor.expiries.load(Ordering::Relaxed);
            (n >= 1, n)
        })
        .await;
        assert!(!dir.path().join("lodestar.db").exists());
        let off = metrics(&h);
        assert_eq!(series(&off, "lodestar_cluster_allowed"), 0);
        assert_eq!(series(&off, "lodestar_cluster_listening"), 0);
        assert_eq!(series(&off, "lodestar_cluster_sessions_total"), 0);

        h.set_allowed(true);
        let addr = until("listening", || (h.local_addr().is_some(), h.local_addr()))
            .await
            .unwrap();
        assert!(tokio::net::TcpStream::connect(addr).await.is_ok());
        assert!(pki_rows(dir.path()) >= 3, "the CA is created on first use");
        assert!(dir.path().join(SecretStore::KEY_FILE).exists());
        let on = metrics(&h);
        assert_eq!(series(&on, "lodestar_cluster_allowed"), 1);
        assert_eq!(series(&on, "lodestar_cluster_listening"), 1);

        // A worker's session is counted, and the count survives the port
        // closing.
        let creds = join(&h, "w1").await;
        assert!(connects(&h, &creds).await);
        until("a session", || {
            let n = series(&metrics(&h), "lodestar_cluster_sessions_total");
            (n >= 1, n)
        })
        .await;

        h.set_allowed(false);
        until("closed", || (h.local_addr().is_none(), h.local_addr())).await;
        until("port refused", || {
            let refused = std::net::TcpStream::connect(addr).is_err();
            (refused, refused)
        })
        .await;
        let closed = metrics(&h);
        assert_eq!(series(&closed, "lodestar_cluster_listening"), 0);
        assert!(series(&closed, "lodestar_cluster_sessions_total") >= 1);
        // The PKI is kept for the next time: the same worker comes back.
        let rows = pki_rows(dir.path());
        h.set_allowed(true);
        until("listening again", || {
            (h.local_addr().is_some(), h.local_addr())
        })
        .await;
        assert!(connects(&h, &creds).await);
        assert!(pki_rows(dir.path()) >= rows);
        cluster.shutdown().await;
    }

    #[tokio::test]
    async fn refuses_clients_without_this_clusters_certificate() {
        let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = Cluster::start(wiring(a_dir.path(), true, any_port()))
            .await
            .unwrap();
        let b = Cluster::start(wiring(b_dir.path(), true, any_port()))
            .await
            .unwrap();
        let (ah, bh) = (a.handle(), b.handle());
        // Bytes that aren't TLS are dropped before anything is read.
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut raw = tokio::net::TcpStream::connect(ah.local_addr().unwrap())
                .await
                .unwrap();
            raw.write_all(b"GET /cluster HTTP/1.1\r\nHost: x\r\n\r\n")
                .await
                .unwrap();
            let mut buf = Vec::new();
            let _ = tokio::time::timeout(WAIT, raw.read_to_end(&mut buf)).await;
            assert!(!String::from_utf8_lossy(&buf).contains("HTTP/1.1 101"));
        }
        until("handshake refused", || {
            let m = metrics(&ah);
            let n = series(
                &m,
                "lodestar_cluster_preauth_refused_total{reason=\"handshake_failed\"}",
            );
            (n >= 1, n)
        })
        .await;
        // A worker of another cluster has a certificate, but not one this
        // cluster's CA issued.
        let stranger = join(&bh, "stranger").await;
        assert!(connects(&bh, &stranger).await, "its own cluster takes it");
        assert!(!connects(&ah, &stranger).await);
        assert_eq!(
            series(&metrics(&ah), "lodestar_cluster_sessions_total"),
            0,
            "no session for an unauthenticated client"
        );
        a.shutdown().await;
        b.shutdown().await;
    }

    /// Turning workers off ends live sessions with `Stop(Shutdown)`, and a
    /// connection still before its `Hello` gets no session afterwards.
    #[tokio::test]
    async fn off_ends_every_session_and_every_handshake() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster::start(wiring(dir.path(), true, any_port()))
            .await
            .unwrap();
        let h = cluster.handle();
        let (one, two) = (join(&h, "w1").await, join(&h, "w2").await);
        let held = link(&h, &one).await.expect("a link");
        let mut live = hello(link(&h, &two).await.unwrap(), &two).await.unwrap();
        until("connected", || {
            let n = series(&metrics(&h), "lodestar_cluster_workers_connected");
            (n == 1, n)
        })
        .await;

        h.set_allowed(false);
        let ended = tokio::time::timeout(DEADLINE, async {
            loop {
                match live.next_event().await {
                    Some(lodestar_cluster::WorkerEvent::Ended(reason)) => return reason,
                    Some(_) => continue,
                    None => return None,
                }
            }
        })
        .await
        .expect("the live session ended");
        assert_eq!(
            ended,
            Some(lodestar_cluster::proto::StopReason::Shutdown),
            "told why"
        );
        until("closed", || (h.local_addr().is_none(), h.local_addr())).await;
        // The link that was through TLS and the upgrade, but hadn't said
        // `Hello`, is refused now.
        assert!(hello(held, &one).await.is_err());
        let m = metrics(&h);
        assert_eq!(series(&m, "lodestar_cluster_workers_connected"), 0);
        assert_eq!(series(&m, "lodestar_cluster_sessions_total"), 1, "{m}");
        cluster.shutdown().await;
    }

    #[tokio::test]
    async fn a_taken_port_fails_the_start_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let taken = std::net::TcpListener::bind(any_port()).unwrap();
        let addr = taken.local_addr().unwrap();
        let e = Cluster::start(wiring(dir.path(), true, addr))
            .await
            .unwrap_err();
        assert_eq!((e.step, e.kind), (StartStep::Bind, StartKind::AddrInUse));
        assert!(e.to_string().contains("cluster.listen"), "{e}");
        assert!(!dir.path().join("lodestar.db").exists());
        assert!(!dir.path().join(SecretStore::KEY_FILE).exists());

        // Turned on later, a failure is counted and serving goes on.
        let cluster = Cluster::start(wiring(dir.path(), false, addr))
            .await
            .unwrap();
        let h = cluster.handle();
        h.set_allowed(true);
        until("a start failure", || {
            let n = series(&metrics(&h), "lodestar_cluster_start_failures_total");
            (n >= 1, n)
        })
        .await;
        assert_eq!(h.local_addr(), None);
        // It's tried again with workers still allowed, nothing toggled
        // (X-cluster-start-retry)...
        until("a second try", || {
            let n = series(&metrics(&h), "lodestar_cluster_start_failures_total");
            (n >= 2, n)
        })
        .await;
        assert_eq!(h.local_addr(), None);
        let m = metrics(&h);
        assert_eq!(series(&m, "lodestar_cluster_listening"), 0);
        assert_eq!(series(&m, "lodestar_cluster_start_failing"), 1);
        // The workers API says why, in fixed labels, and when it tries next.
        let failing = h.start_failure().expect("failing");
        assert_eq!(
            (failing.step, failing.kind),
            (StartStep::Bind, StartKind::AddrInUse)
        );
        let now = SystemClock.now_secs();
        assert!(
            failing.next_retry_at > now - 2 && failing.next_retry_at <= now + 300,
            "{failing:?} at {now}"
        );
        // ...and opens once the port is free.
        drop(taken);
        until("listening once the port is free", || {
            (h.local_addr() == Some(addr), h.local_addr())
        })
        .await;
        let m = metrics(&h);
        assert_eq!(series(&m, "lodestar_cluster_listening"), 1);
        assert_eq!(series(&m, "lodestar_cluster_start_failing"), 0);
        assert_eq!(h.start_failure(), None, "a start clears it");
        cluster.shutdown().await;
    }

    /// Turning workers off while a start keeps failing stops the tries and
    /// clears what the API and the gauge say.
    #[tokio::test]
    async fn turning_workers_off_stops_the_retry() {
        let dir = tempfile::tempdir().unwrap();
        let taken = std::net::TcpListener::bind(any_port()).unwrap();
        let addr = taken.local_addr().unwrap();
        let cluster = Cluster::start(wiring(dir.path(), false, addr))
            .await
            .unwrap();
        let h = cluster.handle();
        h.set_allowed(true);
        until("failing", || {
            (h.start_failure().is_some(), h.start_failure())
        })
        .await;
        h.set_allowed(false);
        until("cleared", || {
            (h.start_failure().is_none(), h.start_failure())
        })
        .await;
        assert_eq!(series(&metrics(&h), "lodestar_cluster_start_failing"), 0);
        // Allowed again, it tries at once, from the first wait.
        drop(taken);
        h.set_allowed(true);
        until("listening", || {
            (h.local_addr() == Some(addr), h.local_addr())
        })
        .await;
        assert_eq!(h.start_failure(), None);
        cluster.shutdown().await;
    }

    /// With the port closed, or never open, no tick looks after the plan:
    /// the coordinator gets its whole share back all the same once the
    /// workers that may still dial must have stopped.
    #[tokio::test]
    async fn a_closed_port_gives_the_coordinator_its_share_back() {
        let dir = tempfile::tempdir().unwrap();
        let shares = Arc::new(Shares::default());
        let mut w = wiring(dir.path(), false, any_port());
        w.coordinator_share = Some(shares.clone());
        let placement = w.placement.clone();
        let soon = Duration::from_millis(1);
        placement.expect([WorkerId(1)], Instant::now(), soon);
        assert_ne!(placement.coordinator().politeness, Politeness::ALONE);
        let cluster = Cluster::start(w).await.unwrap();
        until("alone again", || {
            let applied = shares.0.lock().unwrap().clone();
            (applied.last() == Some(&Politeness::ALONE), applied)
        })
        .await;
        assert!(!placement.holding());
        cluster.shutdown().await;
    }

    /// A pool that doesn't take the share in time is asked again, also when
    /// no worker's share is held any more.
    #[tokio::test]
    async fn a_closed_port_gives_a_stuck_pool_its_share_again() {
        #[derive(Default)]
        struct StuckOnce {
            asked: AtomicBool,
            taken: Arc<Mutex<Vec<Politeness>>>,
        }
        impl ApplyShare for StuckOnce {
            fn apply(
                &self,
                share: Politeness,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>
            {
                let stuck = !self.asked.swap(true, Ordering::SeqCst);
                let taken = self.taken.clone();
                Box::pin(async move {
                    if stuck {
                        std::future::pending::<()>().await;
                    }
                    taken.lock().unwrap().push(share);
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let pool = Arc::new(StuckOnce::default());
        let mut w = wiring(dir.path(), false, any_port());
        w.coordinator_share = Some(pool.clone());
        w.placement
            .expect([WorkerId(1)], Instant::now(), Duration::from_millis(1));
        let cluster = Cluster::start(w).await.unwrap();
        until("the share taken", || {
            let taken = pool.taken.lock().unwrap().clone();
            (taken == [Politeness::ALONE], taken)
        })
        .await;
        cluster.shutdown().await;
    }

    /// A failed start waits 2 s, then twice as long each time, up to 5
    /// minutes. A run of failures logs its first, and then only a failure
    /// of another step or kind.
    #[tokio::test]
    async fn a_failed_start_backs_off_and_logs_a_new_cause_only() {
        let bind = StartError::bind(any_port(), &std::io::ErrorKind::AddrInUse.into());
        let store = StartError::pki(StartStep::Store, &ClusterError::Corrupt("unreadable"));
        let first = StartRetry::after(None, &bind);
        assert_eq!(first.wait, START_RETRY_FIRST);
        assert!(first.said, "a run's first failure is logged");
        let mut r = first;
        let mut waits = vec![r.wait.as_secs()];
        for _ in 0..10 {
            r = StartRetry::after(Some(r), &bind);
            assert!(!r.said, "the same cause isn't logged again");
            waits.push(r.wait.as_secs());
        }
        assert_eq!(waits, [2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]);
        let other = StartRetry::after(Some(r), &store);
        assert!(other.said, "another step is logged");
        assert_eq!(other.wait, START_RETRY_MAX, "and the wait keeps growing");
        assert!(!StartRetry::after(Some(other), &store).said);
        assert!(StartRetry::after(Some(other), &bind).said, "and back again");
        assert!(r.at <= tokio::time::Instant::now() + START_RETRY_MAX);
    }

    #[tokio::test]
    async fn reseal_between_rotate_and_retire_keeps_the_pki_open() {
        let dir = tempfile::tempdir().unwrap();
        // Never turned on: nothing to seal, and nothing is created.
        let off = Cluster::start(wiring(dir.path(), false, any_port()))
            .await
            .unwrap();
        // The database exists (another part of serve made it) but holds no
        // cluster rows.
        drop(Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap());
        assert!(!off.handle().reseal().await.unwrap());
        assert_eq!(pki_rows(dir.path()), 0);
        off.shutdown().await;

        let cluster = Cluster::start(wiring(dir.path(), true, any_port()))
            .await
            .unwrap();
        let h = cluster.handle();
        let creds = join(&h, "w1").await;
        let fingerprint = |secrets: &SecretStore| {
            let mut store =
                Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
            Coordinator::open(&mut store, secrets, SystemClock.now_secs())
                .map(|c| c.ca_fingerprint())
        };
        let mut secrets = SecretStore::open_or_create(dir.path()).unwrap();
        let before = fingerprint(&secrets).unwrap();
        let old_key = secrets.primary_key_id();

        secrets.rotate().unwrap();
        assert!(h.reseal().await.unwrap());
        secrets.retire_old_keys().unwrap();

        // Only the new key is left, and the PKI still opens with it: the
        // same CA, so joined workers keep working.
        let fresh = SecretStore::open_or_create(dir.path()).unwrap();
        assert_eq!(fresh.key_count(), 1);
        assert_ne!(fresh.primary_key_id(), old_key);
        assert_eq!(fingerprint(&fresh).unwrap(), before);
        until("serving again", || {
            (h.local_addr().is_some(), h.local_addr())
        })
        .await;
        assert!(connects(&h, &creds).await);

        // Off with a PKI: it's resealed, and the port stays closed.
        h.set_allowed(false);
        until("closed", || (h.local_addr().is_none(), h.local_addr())).await;
        let mut secrets = SecretStore::open_or_create(dir.path()).unwrap();
        secrets.rotate().unwrap();
        assert!(h.reseal().await.unwrap());
        secrets.retire_old_keys().unwrap();
        assert_eq!(h.local_addr(), None);
        let fresh = SecretStore::open_or_create(dir.path()).unwrap();
        assert_eq!(fingerprint(&fresh).unwrap(), before);
        cluster.shutdown().await;
    }

    /// "Off" right after "on" (before `serve` was first polled) still
    /// closes the port, and shutdown returns: the server notices a
    /// shutdown flag set before it subscribed.
    #[tokio::test]
    async fn off_right_after_on_closes_and_shuts_down() {
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let cluster = Cluster::start(wiring(dir.path(), false, any_port()))
                .await
                .unwrap();
            let h = cluster.handle();
            h.set_allowed(true);
            until("the PKI opening", || {
                let made = dir.path().join("lodestar.db").exists();
                (made, made)
            })
            .await;
            h.set_allowed(false);
            tokio::time::timeout(DEADLINE, cluster.shutdown())
                .await
                .expect("shutdown returned");
            assert_eq!(h.local_addr(), None);
        }
    }

    /// A rotation that forgets the cluster's reseal doesn't pass quietly:
    /// once the old key is retired the PKI no longer opens, and turning
    /// workers on fails with the reason.
    #[tokio::test]
    async fn retire_without_reseal_fails_loudly() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster::start(wiring(dir.path(), true, any_port()))
            .await
            .unwrap();
        cluster.shutdown().await;
        let mut secrets = SecretStore::open_or_create(dir.path()).unwrap();
        secrets.rotate().unwrap();
        secrets.retire_old_keys().unwrap();
        let e = Cluster::start(wiring(dir.path(), true, any_port()))
            .await
            .unwrap_err();
        assert_eq!(e.step, StartStep::Pki, "{e}");
        assert!(e.to_string().starts_with("cluster port (pki): "), "{e}");
    }

    /// Every family rendered has its row in docs/metrics.md, and the text
    /// is valid exposition (one TYPE per family, every sample under one).
    #[tokio::test]
    async fn every_family_is_documented() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster::start(wiring(dir.path(), false, any_port()))
            .await
            .unwrap();
        let text = metrics(&cluster.handle());
        let doc = include_str!("../../../../docs/metrics.md");
        let families: Vec<&str> = text
            .lines()
            .filter_map(|l| l.strip_prefix("# TYPE lodestar_"))
            .map(|l| l.split(' ').next().unwrap())
            .collect();
        assert_eq!(families.len(), 41, "{text}");
        // The lapsed-key series render, each as one series, at 0 here.
        for name in [
            "lodestar_cluster_claims_denied_excluded_total",
            "lodestar_cluster_floor_lapsed_keys",
            "lodestar_cluster_floor_lapsed_evicted_total",
            "lodestar_cluster_floor_reports_lapsed_total",
        ] {
            assert_eq!(series(&text, name), 0, "{name}");
        }
        for family in &families {
            assert!(
                doc.lines().any(|l| l.starts_with(&format!("| `{family}"))),
                "docs/metrics.md has no row for {family}"
            );
            assert_eq!(
                text.matches(&format!("# TYPE lodestar_{family} ")).count(),
                1
            );
        }
        for sample in text.lines().filter(|l| !l.starts_with('#')) {
            let name = sample.split(['{', ' ']).next().unwrap();
            assert!(
                families.iter().any(|f| name == format!("lodestar_{f}")),
                "{sample}"
            );
        }
        cluster.shutdown().await;
    }

    /// X-wk-busy-metrics: the four causes render with their own values,
    /// summed over the port's openings like every cluster counter.
    #[test]
    fn claims_busy_renders_each_cause() {
        let first = Totals {
            busy: 3,
            busy_check_failed: 5,
            busy_unknown: 7,
            busy_capped: 9,
            ..Totals::default()
        };
        let again = Totals {
            busy: 1,
            busy_check_failed: 1,
            busy_unknown: 1,
            busy_capped: 1,
            ..Totals::default()
        };
        let mut text = String::new();
        claims_busy(&mut Out(&mut text), &first.plus(again));
        assert!(text.contains("# TYPE lodestar_cluster_claims_busy_total counter"));
        for (cause, n) in [
            ("held_back", 4),
            ("check_failed", 6),
            ("key_unknown", 8),
            ("capped", 10),
        ] {
            let name = format!("lodestar_cluster_claims_busy_total{{cause=\"{cause}\"}}");
            assert_eq!(series(&text, &name), n, "{text}");
        }
        assert_eq!(text.lines().filter(|l| !l.starts_with('#')).count(), 4);
    }

    /// WK-11b: each result is read from its own snapshot field.
    #[test]
    fn lease_reconcile_reads_each_result_from_the_snapshot() {
        let snapshot = lodestar_cluster::FleetSnapshot {
            reconcile_returned: 2,
            reconcile_unknown: 3,
            reconcile_refused: 5,
            ..Default::default()
        };
        let mut text = String::new();
        let totals = Totals::of(&snapshot);
        lease_reconcile(&mut Out(&mut text), &totals.plus(Totals::of(&snapshot)));
        assert!(text.contains("# TYPE lodestar_cluster_lease_reconcile_total counter"));
        for (result, n) in [("returned", 4), ("unknown", 6), ("refused", 10)] {
            let name = format!("lodestar_cluster_lease_reconcile_total{{result=\"{result}\"}}");
            assert_eq!(series(&text, &name), n, "{text}");
        }
    }

    /// #642's review: each cause is read from its own snapshot field, so
    /// two swapped fields fail here.
    #[test]
    fn claims_busy_reads_each_cause_from_the_snapshot() {
        let snapshot = lodestar_cluster::FleetSnapshot {
            busy: 2,
            busy_check_failed: 3,
            busy_unknown: 5,
            busy_capped: 7,
            ..Default::default()
        };
        let mut text = String::new();
        claims_busy(&mut Out(&mut text), &Totals::of(&snapshot));
        for (cause, n) in [
            ("held_back", 2),
            ("check_failed", 3),
            ("key_unknown", 5),
            ("capped", 7),
        ] {
            let name = format!("lodestar_cluster_claims_busy_total{{cause=\"{cause}\"}}");
            assert_eq!(series(&text, &name), n, "{text}");
        }
    }

    #[test]
    fn the_section_sets_the_server() {
        let c = config::Cluster {
            max_skew_ms: 5_000,
            handshake_timeout_secs: 7,
            max_pending: 32,
            max_pending_per_ip: 4,
            session_queue_mib: 2,
            ..config::Cluster::default()
        };
        let s = server_config(&c);
        assert_eq!(s.max_skew_ms, 5_000);
        assert_eq!(s.handshake_timeout, Duration::from_secs(7));
        assert_eq!((s.max_pending, s.max_pending_per_ip), (32, 4));
        assert_eq!(s.session_queue_bytes, 2 << 20);
        // The protocol's own defaults stay.
        let d = ServerConfig::default();
        assert_eq!(
            (s.heartbeat, s.lease_ttl_secs),
            (d.heartbeat, d.lease_ttl_secs)
        );
        assert!(s.auto_tick);
    }

    fn fleet() -> Fleet {
        Fleet {
            stored: Arc::new(Have::new(1 << 20)),
            filter: Arc::new(lodestar_pipeline::default_filter()),
            seal_key: [7; 32],
        }
    }

    /// The pipeline's intake, on `authority`, for a rig that needs one,
    /// with the writer's and the pool's ends (kept open by the caller).
    fn intake(authority: &Arc<LeaseAuthority>) -> (Arc<RemoteIntake>, Box<dyn std::any::Any>) {
        use lodestar_pipeline::remote::{Prior, RemoteParts};
        let (writer, w) =
            lodestar_pipeline::stages::byte_queue(lodestar_pipeline::stages::RESULTS_BYTES, 8);
        let (pool, p) = mpsc::channel(8);
        let intake = Arc::new(RemoteIntake::new(RemoteParts {
            authority: authority.clone(),
            writer,
            pool,
            rollups: Arc::new(lodestar_pipeline::Rollups::default()),
            epoch: 1,
            prior: Prior::default(),
            private_sources: 0,
            leases: Arc::new(lodestar_pipeline::stages::WorkerLeases::default()),
            refusals: None,
        }));
        (intake, Box::new((w, p)))
    }

    /// Makes a file-tree dictionary the active one, as training does.
    fn activate_dict(db: &std::path::Path, bytes: &[u8]) -> i64 {
        let store = Store::open(db, StoreConfig::default()).unwrap();
        let conn = store.connection();
        let id: i64 = conn
            .query_row(
                "INSERT INTO zstd_dicts (kind, created_at, samples, data)
                 VALUES ('file_tree', unixepoch(), 1, ?1) RETURNING id",
                [bytes],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('file_dict', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [id],
        )
        .unwrap();
        id
    }

    /// What one session was sent, acknowledging each snapshot chunk as it
    /// comes, until `done` says it has seen enough.
    #[derive(Debug, Default)]
    struct Got {
        assign: Option<lodestar_cluster::assign::Assignment>,
        have_headers: usize,
        /// (kind, version, seq) of every chunk.
        chunks: Vec<(SnapshotKind, u64, u32)>,
        /// (kind, version) of each transfer whose last chunk arrived.
        complete: Vec<(SnapshotKind, u64)>,
    }

    impl Got {
        fn done(&self, kind: SnapshotKind) -> bool {
            self.complete.iter().any(|c| c.0 == kind)
        }
    }

    async fn watch_session(
        link: &mut lodestar_cluster::WorkerLink,
        done: impl Fn(&Got) -> bool,
    ) -> Got {
        use lodestar_cluster::proto::{ToCoordinator, ToWorker};
        let mut got = Got::default();
        let watched = tokio::time::timeout(DEADLINE, async {
            while !done(&got) {
                let Ok(Some(msg)) = link.recv().await else {
                    panic!("the session ended: {got:?}");
                };
                match msg {
                    ToWorker::Assign(a) => {
                        got.assign = lodestar_cluster::assign::Assignment::from_message(&a)
                            .expect("a valid assignment");
                    }
                    ToWorker::HaveSnapshot(_) => got.have_headers += 1,
                    ToWorker::Snapshot(c) => {
                        got.chunks.push((c.kind, c.version, c.seq));
                        if c.seq + 1 == c.total {
                            got.complete.push((c.kind, c.version));
                        }
                        let ack = SnapshotAck {
                            kind: c.kind,
                            version: c.version,
                            seq: c.seq,
                        };
                        link.send(ToCoordinator::SnapshotAck(ack)).await.unwrap();
                    }
                    _ => {}
                }
            }
        })
        .await;
        assert!(watched.is_ok(), "not seen in time: {got:?}");
        got
    }

    /// A session on `addr`: the link, then `Hello` (the worker's side is
    /// read by hand).
    async fn session_at(addr: &str, creds: &Credentials) -> lodestar_cluster::WorkerLink {
        use lodestar_cluster::proto::{Hello, ToCoordinator};
        let mut l = lodestar_cluster::connect(addr, creds, Arc::new(SystemClock), WAIT)
            .await
            .expect("a link");
        l.send(ToCoordinator::Hello(Hello::new(
            creds.worker().0,
            Default::default(),
        )))
        .await
        .unwrap();
        l
    }

    fn ticks(h: &ClusterHandle) -> u64 {
        h.0.tick.steps.load(Ordering::Relaxed)
    }

    /// WK-14's window: a worker saved as paused is paused on a new server
    /// before it serves anyone, so one that reconnects at once is never
    /// granted a key. A row that doesn't read is read as paused.
    #[tokio::test]
    async fn saved_pauses_are_in_before_the_server_serves() {
        let dir = tempfile::tempdir().unwrap();
        let w = wiring(dir.path(), true, any_port());
        {
            let mut store = Store::open(&w.db, w.store.clone()).unwrap();
            let paused = r#"{"v":1,"dht_off":false,"intensity":1,"cpu_permille":1000,"ram_mb":0,"up_kbps":0,"down_kbps":0,"pool_cap":50000,"paused":true}"#;
            let running = paused.replace("\"paused\":true", "\"paused\":false");
            store
                .set_settings_text(&[
                    ("workers.prefs.9", paused),
                    ("workers.prefs.10", &running),
                    ("workers.prefs.11", "not json"),
                ])
                .unwrap();
        }
        // A store that can't be read is an error, never "nobody paused".
        let gone = dir.path().join("no-such-dir").join("lodestar.db");
        assert!(saved_pauses(&gone, w.store.clone()).is_err());
        let mut saved = saved_pauses(&w.db, w.store.clone()).unwrap();
        saved.sort();
        assert_eq!(saved, vec![WorkerId(9), WorkerId(11)]);
        let cluster = Cluster::start(w).await.unwrap();
        let h = cluster.handle();
        // Paused already: in the server's fleet before any connection.
        let snap = h.server().unwrap().snapshot();
        let nine = snap.workers.iter().find(|s| s.worker == WorkerId(9));
        assert!(nine.is_some_and(|s| s.paused), "{:?}", snap.workers);
        assert!(!snap.workers.iter().any(|s| s.worker == WorkerId(10)));
        cluster.shutdown().await;
    }

    /// A held key (tombstoned here, as a floor drop leaves it) counts as
    /// stored for a claim, so no worker is granted it to fetch; a read
    /// error counts as not stored and is counted.
    #[test]
    fn a_held_key_is_never_granted_to_a_worker() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        store
            .write(&lodestar_store::WriteBatch {
                filtered: &[lodestar_store::Filtered {
                    hashes: &[[3; 20]],
                    rule: "CS-8a",
                    action: 4,
                    held: Some(lodestar_store::Held::Tombstone),
                    sealed: None,
                    evidence: &[],
                    at: 1,
                    expires_at: 0,
                    adult_hold: false,
                }],
                ..Default::default()
            })
            .unwrap();
        let check = StoreCheck {
            reader: Mutex::new(Store::open_reader(&db, StoreConfig::default()).unwrap()),
            errors: Arc::default(),
            floor: Arc::default(),
            filter: None,
        };
        assert_eq!(
            check.stored(&[InfoHash([3; 20]), InfoHash([4; 20])]),
            vec![true, false],
            "the tombstoned key is refused; the other is free"
        );
        assert_eq!(check.errors.load(Ordering::Relaxed), 0);
    }

    /// WK-10d: a worker's floor report is refused to every claim as soon as the sink takes it,
    /// kept across a failed write, and written as a `worker-floor:<id>`
    /// tombstone on the next try; only a `Blocked` loss counts.
    #[test]
    fn a_floor_report_is_refused_at_once_and_never_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        drop(Store::open(&db, StoreConfig::default()).unwrap());
        let floor = Arc::new(FloorReports::new(None));
        let tick = Arc::new(Tick::new(&wiring(dir.path(), false, any_port())));
        let sink = Sink {
            remote: None,
            floor: floor.clone(),
            clock: Arc::new(SystemClock),
            have: tick.have.clone(),
            acks: mpsc::channel(1).0,
            server: OnceLock::new(),
            tick: Arc::downgrade(&tick),
            over_budget: HookSlot::default(),
        };
        let lease = Lease {
            holder: WorkerId(7),
            token: lodestar_cluster::Token(1),
            cohort: 0,
            source: lodestar_store::SourceId::new(1).unwrap(),
            sources: 2,
            strategy: 0,
            discovered_at: 0,
            finder: None,
        };
        let lost = |reason: lodestar_sources::Loss| Outcome::Lost {
            reason: reason as u8,
        };
        sink.outcomes(
            WorkerId(7),
            vec![
                (
                    InfoHash([5; 20]),
                    lease,
                    lost(lodestar_sources::Loss::Blocked),
                ),
                (
                    InfoHash([6; 20]),
                    lease,
                    lost(lodestar_sources::Loss::GaveUp),
                ),
            ],
        );
        assert_eq!(floor.len(), 1, "only the floor drop");
        let check = StoreCheck {
            reader: Mutex::new(Store::open_reader(&db, StoreConfig::default()).unwrap()),
            errors: Arc::default(),
            floor: floor.clone(),
            filter: None,
        };
        let refused = || check.stored(&[InfoHash([5; 20]), InfoHash([6; 20])]);
        assert_eq!(refused(), vec![true, false], "refused before any write");
        // The store refuses the write: kept, still refused.
        let gone = dir.path().join("no-such-dir").join("lodestar.db");
        assert!(floor.flush(&gone, StoreConfig::default()).is_err());
        assert_eq!(floor.len(), 1);
        assert_eq!(refused(), vec![true, false]);
        // The next try lands it.
        assert_eq!(floor.flush(&db, StoreConfig::default()).unwrap(), 1);
        assert_eq!(floor.len(), 0);
        assert_eq!(refused(), vec![true, false], "now from the store");
        let rule = Store::open(&db, StoreConfig::default())
            .unwrap()
            .tombstones(10)
            .unwrap()
            .into_iter()
            .find(|t| t.hash == [5; 20])
            .map(|t| t.rule);
        assert_eq!(rule.as_deref(), Some("worker-floor:7"));
    }

    /// A key stored after its grant (another worker's result, judged by
    /// the coordinator's own filter as it was written) and then reported
    /// as a floor drop stays stored and isn't held: a worker's report alone
    /// never removes a stored torrent. The report still leaves the map.
    #[test]
    fn a_floor_report_never_removes_or_holds_a_stored_torrent() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let raw = b"d6:lengthi1048576e4:name9:floor.bin12:piece lengthi262144e6:pieces20:aaaaaaaaaaaaaaaaaaaae".to_vec();
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let key = info.v1.unwrap();
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: lodestar_store::SourceId::new(0).unwrap(),
            }])
            .unwrap();
        assert!(store.find(&key).unwrap().is_some());
        drop(store);
        let floor = FloorReports::new(None);
        floor.report(WorkerId(4), &key, 2, Instant::now());
        // Another key, not stored: held as before.
        floor.report(WorkerId(4), &key_n(1), 2, Instant::now());
        assert_eq!(floor.flush(&db, StoreConfig::default()).unwrap(), 2);
        assert_eq!(floor.len(), 0);
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        assert!(store.find(&key).unwrap().is_some(), "still stored");
        assert_eq!(
            store.held_among(&[key.0, key_n(1).0]).unwrap(),
            vec![false, true]
        );
    }

    /// A worker's report holds its key for `WORKER_FLOOR_HOLD_SECS`: past
    /// that it's let go, so a claim's check finds it free and whoever
    /// fetches it next judges it, and a new report holds it again.
    #[test]
    fn a_floor_hold_lapses_after_its_time_and_a_new_report_holds_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = FloorReports::new(None);
        let at = 1_000_000;
        floor.report(WorkerId(4), &key_n(1), at, Instant::now());
        assert_eq!(floor.flush(&db, StoreConfig::default()).unwrap(), 1);
        let check = || {
            StoreCheck {
                reader: Mutex::new(Store::open_reader(&db, StoreConfig::default()).unwrap()),
                errors: Arc::default(),
                floor: Arc::new(FloorReports::new(None)),
                filter: None,
            }
            .key_checks(&[key_n(1)])
        };
        assert_eq!(check(), vec![KeyCheck::Held]);
        // Not yet.
        let end = at + WORKER_FLOOR_HOLD_SECS;
        assert_eq!(floor.expire(&db, StoreConfig::default(), end).unwrap(), 0);
        assert_eq!(check(), vec![KeyCheck::Held]);
        // Past it: claimable.
        assert_eq!(
            floor.expire(&db, StoreConfig::default(), end + 1).unwrap(),
            1
        );
        assert_eq!(check(), vec![KeyCheck::Free]);
        // Fetched and judged again: a new report holds it again.
        floor.report(WorkerId(5), &key_n(1), end + 2, Instant::now());
        assert_eq!(floor.flush(&db, StoreConfig::default()).unwrap(), 1);
        assert_eq!(check(), vec![KeyCheck::Held]);
    }

    /// Writes each `(key, worker)` report at `at` and lets them lapse.
    fn lapse(floor: &FloorReports, db: &std::path::Path, reports: &[(usize, u32)], at: i64) {
        for &(k, w) in reports {
            assert_eq!(
                floor.report(WorkerId(w), &key_n(k), at, Instant::now()),
                Reported::Taken
            );
        }
        assert_eq!(
            floor.flush(db, StoreConfig::default()).unwrap(),
            reports.len()
        );
        assert_eq!(
            floor
                .expire(db, StoreConfig::default(), at + WORKER_FLOOR_HOLD_SECS + 1)
                .unwrap(),
            reports.len()
        );
    }

    /// Once a worker's report lapses, the store check excludes the key for
    /// that worker only: another worker and the built-in one may have it,
    /// and that worker's own report of it is refused while another's is
    /// taken.
    #[test]
    fn a_lapsed_key_is_excluded_for_its_worker_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = Arc::new(FloorReports::new(None));
        lapse(&floor, &db, &[(1, 4)], 1_000_000);
        let check = StoreCheck {
            reader: Mutex::new(Store::open_reader(&db, StoreConfig::default()).unwrap()),
            errors: Arc::default(),
            floor: floor.clone(),
            filter: None,
        };
        let keys = [key_n(1), key_n(2)];
        assert_eq!(check.key_checks(&keys), vec![KeyCheck::Free; 2]);
        let excluded = |w: WorkerId| {
            keys.iter()
                .map(|k| check.excludes(w, k))
                .collect::<Vec<_>>()
        };
        assert_eq!(excluded(WorkerId(4)), vec![true, false]);
        assert_eq!(excluded(WorkerId(5)), vec![false, false]);
        assert_eq!(excluded(WorkerId::LOCAL), vec![false, false]);
        let now = Instant::now();
        assert_eq!(
            floor.report(WorkerId(4), &key_n(1), 2_000_000, now),
            Reported::Lapsed
        );
        assert_eq!(floor.len(), 0, "nothing held");
        assert_eq!(
            floor.report(WorkerId(5), &key_n(1), 2_000_000, now),
            Reported::Taken
        );
    }

    /// A key that lapses again keeps its earlier workers too, and a revoke
    /// clears its worker's lapsed keys only.
    #[test]
    fn lapsed_keys_keep_their_workers_and_a_revoke_clears_them() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = FloorReports::new(None);
        let at = 1_000_000;
        lapse(&floor, &db, &[(1, 4), (2, 4), (3, 5)], at);
        lapse(&floor, &db, &[(1, 6)], at + 2 * WORKER_FLOOR_HOLD_SECS);
        let from = |w: u32, k: usize| floor.lapsed_from(WorkerId(w), &key_n(k));
        assert!(from(4, 1) && from(6, 1) && !from(5, 1));
        assert!(from(4, 2) && from(5, 3));
        floor
            .revoke(WorkerId(4), &db, StoreConfig::default())
            .unwrap();
        assert!(!from(4, 1) && !from(4, 2), "cleared");
        assert!(from(5, 3) && from(6, 1), "another worker's stay");
    }

    /// The lapsed map's size and the reports refused as lapsed are
    /// counted, and the claims denied by exclusion reach the totals.
    #[test]
    fn lapsed_keys_and_refusals_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = FloorReports::new(None);
        assert_eq!(floor.lapsed_len(), 0);
        lapse(&floor, &db, &[(1, 4), (2, 4), (3, 5)], 1_000_000);
        assert_eq!(floor.lapsed_len(), 3);
        let now = Instant::now();
        for _ in 0..2 {
            assert_eq!(
                floor.report(WorkerId(4), &key_n(1), 2_000_000, now),
                Reported::Lapsed
            );
        }
        floor.report(WorkerId(5), &key_n(1), 2_000_000, now);
        assert_eq!(floor.lapsed_refused.load(Ordering::Relaxed), 2);
        floor
            .revoke(WorkerId(4), &db, StoreConfig::default())
            .unwrap();
        assert_eq!(floor.lapsed_len(), 1);

        let snapshot = lodestar_cluster::FleetSnapshot {
            denied_excluded: 4,
            busy_capped: 9,
            ..Default::default()
        };
        let totals = Totals::of(&snapshot).plus(Totals::of(&snapshot));
        assert_eq!(totals.denied_excluded, 8);
        assert_eq!(totals.busy_capped, 18);
    }

    /// The lapsed keys are bounded, oldest out, and forgetting one never
    /// excludes it, or any other key, for a different worker.
    #[test]
    fn lapsed_keys_are_bounded_oldest_out() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = FloorReports::with_caps(None, FLOOR_PENDING_CAP, 2);
        let at = 1_000_000;
        lapse(&floor, &db, &[(1, 4)], at);
        lapse(&floor, &db, &[(2, 5)], at + 2 * WORKER_FLOOR_HOLD_SECS);
        lapse(&floor, &db, &[(3, 6)], at + 4 * WORKER_FLOOR_HOLD_SECS);
        let from = |w: u32, k: usize| floor.lapsed_from(WorkerId(w), &key_n(k));
        assert!(!from(4, 1), "the oldest went");
        assert_eq!(floor.lapsed_evicted.load(Ordering::Relaxed), 1);
        assert!(from(5, 2) && from(6, 3));
        for w in [4, 5, 6, 7] {
            for k in 1..=3 {
                assert_eq!(
                    from(w, k),
                    (w, k) == (5, 2) || (w, k) == (6, 3),
                    "worker {w}, key {k}"
                );
            }
        }
        // Many more, new keys and the same ones lapsing again, stay
        // within the bound, and `order` within one and a half times it.
        let mut lapsed = Lapsed::default();
        let cap = 4096;
        for i in 0..100_000u32 {
            let mut k = [0; 20];
            k[..4].copy_from_slice(&(i % 6000).to_be_bytes());
            lapsed.insert(k, i % 7, cap);
            if i % 997 == 0 {
                lapsed.clear_worker(i % 7);
            }
            assert!(lapsed.by_key.len() <= cap);
            assert!(lapsed.order.len() <= cap + cap / 2 + LAPSED_SLACK + 1);
            assert!(
                lapsed
                    .by_key
                    .values()
                    .all(|e| e.workers().len() <= LAPSED_WORKERS)
            );
        }
    }

    /// Two workers taking turns on a key are both remembered, and so are
    /// up to [`LAPSED_WORKERS`]: one more drops the oldest.
    #[test]
    fn workers_taking_turns_on_a_key_are_all_excluded() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = FloorReports::new(None);
        let hold = 2 * WORKER_FLOOR_HOLD_SECS;
        let from = |w: u32| floor.lapsed_from(WorkerId(w), &key_n(1));
        // W (4) and X (5) take turns.
        lapse(&floor, &db, &[(1, 4)], 1_000_000);
        lapse(&floor, &db, &[(1, 5)], 1_000_000 + hold);
        assert!(from(4) && from(5));
        let now = Instant::now();
        for w in [4, 5] {
            assert_eq!(
                floor.report(WorkerId(w), &key_n(1), 1_000_000 + 2 * hold, now),
                Reported::Lapsed
            );
        }
        // Three more: the oldest, W, is forgotten.
        for (i, w) in [6, 7, 8].into_iter().enumerate() {
            let at = 1_000_000 + hold * (2 + i64::try_from(i).unwrap());
            lapse(&floor, &db, &[(1, w)], at);
        }
        assert!(!from(4));
        assert!([5, 6, 7, 8].into_iter().all(from));
    }

    /// The exclusion is in place before the store lets the key go: while
    /// the expiring row's delete is still uncommitted, the check reads the
    /// key as held and excluded for its worker.
    #[test]
    fn a_key_is_excluded_before_its_row_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = Arc::new(FloorReports::new(None));
        let at = 1_000_000;
        floor.report(WorkerId(4), &key_n(1), at, Instant::now());
        assert_eq!(floor.flush(&db, StoreConfig::default()).unwrap(), 1);
        let check = StoreCheck {
            reader: Mutex::new(Store::open_reader(&db, StoreConfig::default()).unwrap()),
            errors: Arc::default(),
            floor: floor.clone(),
            filter: None,
        };
        let mut during = None;
        let n = floor
            .expire_with(
                &db,
                StoreConfig::default(),
                at + WORKER_FLOOR_HOLD_SECS + 1,
                || {
                    during = Some((
                        check.key_checks(&[key_n(1)]),
                        check.excludes(WorkerId(4), &key_n(1)),
                    ));
                },
            )
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(during, Some((vec![KeyCheck::Held], true)));
        assert_eq!(check.key_checks(&[key_n(1)]), vec![KeyCheck::Free]);
        assert!(check.excludes(WorkerId(4), &key_n(1)));
    }

    /// A revoked worker's rows that lapse later (left by a purge that
    /// didn't run) stay out of the lapsed keys.
    #[test]
    fn a_revoked_workers_rows_that_lapse_later_stay_out() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = FloorReports::new(None);
        let at = 1_000_000;
        floor.report(WorkerId(4), &key_n(1), at, Instant::now());
        floor.report(WorkerId(5), &key_n(2), at, Instant::now());
        assert_eq!(floor.flush(&db, StoreConfig::default()).unwrap(), 2);
        // Revoked, but its row not purged.
        floor.forget_worker(WorkerId(4));
        assert_eq!(
            floor
                .expire(&db, StoreConfig::default(), at + WORKER_FLOOR_HOLD_SECS + 1)
                .unwrap(),
            2
        );
        assert!(!floor.lapsed_from(WorkerId(4), &key_n(1)));
        assert!(floor.lapsed_from(WorkerId(5), &key_n(2)));
    }

    /// A revoke drops the worker's reports not written yet and deletes its
    /// written ones; another worker's stay. A delete that fails is tried
    /// again by the next flush.
    #[test]
    fn a_revoke_drops_and_deletes_a_workers_reports_and_retries_a_failed_delete() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = FloorReports::new(None);
        let at = SystemClock.now_secs();
        floor.report(WorkerId(4), &key_n(1), at, Instant::now());
        floor.report(WorkerId(5), &key_n(2), at, Instant::now());
        assert_eq!(floor.flush(&db, StoreConfig::default()).unwrap(), 2);
        floor.report(WorkerId(4), &key_n(3), at, Instant::now());
        assert_eq!(
            floor
                .revoke(WorkerId(4), &db, StoreConfig::default())
                .unwrap(),
            1
        );
        assert_eq!(floor.len(), 0, "the unwritten report is dropped");
        let held = |keys: &[InfoHash]| {
            let hashes: Vec<[u8; 20]> = keys.iter().map(|k| k.0).collect();
            Store::open(&db, StoreConfig::default())
                .unwrap()
                .held_among(&hashes)
                .unwrap()
        };
        assert_eq!(
            held(&[key_n(1), key_n(2), key_n(3)]),
            vec![false, true, false]
        );
        // A delete that can't reach the store is kept and retried.
        let gone = dir.path().join("no-such-dir").join("lodestar.db");
        assert!(
            floor
                .revoke(WorkerId(5), &gone, StoreConfig::default())
                .is_err()
        );
        assert_eq!(floor.unwritten(), 1);
        assert_eq!(held(&[key_n(2)]), vec![true]);
        floor.flush(&db, StoreConfig::default()).unwrap();
        assert_eq!(floor.unwritten(), 0);
        assert_eq!(held(&[key_n(2)]), vec![false]);
    }

    /// When a worker's report lapses or its worker is revoked, the built-in
    /// worker's held set lets the key go too, so the main node judges its
    /// next fetch; a key something else still holds (another rule, a
    /// report not written yet) stays held there.
    #[test]
    fn the_built_in_held_set_follows_expiry_and_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let held = Arc::new(lodestar_filter::HeldSet::default());
        let floor = FloorReports::new(Some(held.clone()));
        let at = 1_000_000;
        // Expiry: [1] lapses; [2] is re-reported meanwhile, not yet written.
        floor.report(WorkerId(4), &key_n(1), at, Instant::now());
        floor.report(WorkerId(4), &key_n(2), at, Instant::now());
        floor.flush(&db, StoreConfig::default()).unwrap();
        let end = at + WORKER_FLOOR_HOLD_SECS + 1;
        floor.report(WorkerId(6), &key_n(2), end, Instant::now());
        assert!(held.contains(&key_n(1).0) && held.contains(&key_n(2).0));
        assert_eq!(floor.expire(&db, StoreConfig::default(), end).unwrap(), 2);
        assert!(!held.contains(&key_n(1).0), "let go with the row");
        assert!(held.contains(&key_n(2).0), "a newer report holds it");
        floor.flush(&db, StoreConfig::default()).unwrap();

        // Revoke: worker 5's [3] goes; [4], also held by the main node's
        // own rule, stays.
        floor.report(WorkerId(5), &key_n(3), end, Instant::now());
        floor.report(WorkerId(5), &key_n(4), end, Instant::now());
        floor.flush(&db, StoreConfig::default()).unwrap();
        Store::open(&db, StoreConfig::default())
            .unwrap()
            .connection()
            .execute(
                "UPDATE tombstones SET rule = 'CS-1a' WHERE hash = ?1",
                [&key_n(4).0[..]],
            )
            .unwrap();
        assert_eq!(
            floor
                .revoke(WorkerId(5), &db, StoreConfig::default())
                .unwrap(),
            1
        );
        assert!(!held.contains(&key_n(3).0));
        assert!(held.contains(&key_n(4).0));
        assert!(held.contains(&key_n(2).0), "another worker's report stays");
    }

    /// A revoke lets the built-in held set go of the worker's reports not
    /// written yet, and a report from that worker arriving after the
    /// revoke (an outcome already past its lease check) is refused: never
    /// held, never written.
    #[test]
    fn a_revoked_workers_late_report_is_refused_and_its_unwritten_ones_released() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let held = Arc::new(lodestar_filter::HeldSet::default());
        let floor = FloorReports::new(Some(held.clone()));
        let at = SystemClock.now_secs();
        floor.report(WorkerId(5), &key_n(1), at, Instant::now());
        floor.report(WorkerId(6), &key_n(2), at, Instant::now());
        assert!(held.contains(&key_n(1).0));
        floor
            .revoke(WorkerId(5), &db, StoreConfig::default())
            .unwrap();
        assert!(!held.contains(&key_n(1).0), "unwritten, let go");
        assert!(held.contains(&key_n(2).0), "another worker's stays");
        // The late report.
        assert_eq!(
            floor.report(WorkerId(5), &key_n(3), at, Instant::now()),
            Reported::Revoked
        );
        assert!(!held.contains(&key_n(3).0) && !floor.holds(&key_n(3)));
        floor.flush(&db, StoreConfig::default()).unwrap();
        let rows = Store::open(&db, StoreConfig::default())
            .unwrap()
            .held_among(&[key_n(1).0, key_n(2).0, key_n(3).0])
            .unwrap();
        assert_eq!(rows, vec![false, true, false]);
    }

    /// A report on a key the store has something under (here an item
    /// awaiting verification) holds nothing: after its flush the key is
    /// out of the built-in held set too, and a claim's check doesn't
    /// read it as held.
    #[test]
    fn a_report_the_store_keeps_leaves_the_built_in_held_set() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let key = key_n(7);
        Store::open(&db, StoreConfig::default())
            .unwrap()
            .connection()
            .execute_batch(&format!(
                "INSERT OR IGNORE INTO sources (id, plugin, version, state, added_at)
                     VALUES (0, 'dht', '1', 0, 0);
                 INSERT INTO unverified_items (network, key, source_id, sources, flags, claims,
                     first_at, last_at) VALUES (0, x'{}', 0, 1, 0, x'01000000000000', 0, 0);",
                key.0.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ))
            .unwrap();
        let held = Arc::new(lodestar_filter::HeldSet::default());
        let floor = Arc::new(FloorReports::new(Some(held.clone())));
        floor.report(WorkerId(4), &key, SystemClock.now_secs(), Instant::now());
        assert!(held.contains(&key.0), "held while the report waits");
        floor.flush(&db, StoreConfig::default()).unwrap();
        assert!(!held.contains(&key.0), "kept by the store: let go");
        assert_eq!(floor.written.load(Ordering::Relaxed), 0, "not written");
        let check = StoreCheck {
            reader: Mutex::new(Store::open_reader(&db, StoreConfig::default()).unwrap()),
            errors: Arc::default(),
            floor,
            filter: None,
        };
        assert_ne!(check.key_checks(&[key]), vec![KeyCheck::Held]);
    }

    /// A revoke whose delete failed lets the built-in held set go of the
    /// worker's unwritten reports once the retry lands.
    #[test]
    fn a_retried_revoke_releases_the_dropped_reports() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        drop(Store::open(&db, StoreConfig::default()).unwrap());
        let held = Arc::new(lodestar_filter::HeldSet::default());
        let floor = FloorReports::new(Some(held.clone()));
        floor.report(
            WorkerId(5),
            &key_n(1),
            SystemClock.now_secs(),
            Instant::now(),
        );
        let gone = dir.path().join("no-such-dir").join("lodestar.db");
        assert!(
            floor
                .revoke(WorkerId(5), &gone, StoreConfig::default())
                .is_err()
        );
        assert!(held.contains(&key_n(1).0), "kept until the retry lands");
        floor.flush(&db, StoreConfig::default()).unwrap();
        assert!(!held.contains(&key_n(1).0));
        assert_eq!(floor.unwritten(), 0);
    }

    /// A failed revoke followed by a successful one lets the built-in held
    /// set go of the first one's dropped reports too.
    #[test]
    fn a_failed_then_successful_revoke_releases_the_dropped_reports() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        drop(Store::open(&db, StoreConfig::default()).unwrap());
        let held = Arc::new(lodestar_filter::HeldSet::default());
        let floor = FloorReports::new(Some(held.clone()));
        floor.report(
            WorkerId(5),
            &key_n(1),
            SystemClock.now_secs(),
            Instant::now(),
        );
        let gone = dir.path().join("no-such-dir").join("lodestar.db");
        assert!(
            floor
                .revoke(WorkerId(5), &gone, StoreConfig::default())
                .is_err()
        );
        assert!(held.contains(&key_n(1).0));
        floor
            .revoke(WorkerId(5), &db, StoreConfig::default())
            .unwrap();
        floor.flush(&db, StoreConfig::default()).unwrap();
        assert!(!held.contains(&key_n(1).0));
        assert_eq!(floor.unwritten(), 0);
    }

    /// A flush keeps the writer's lock from taking its batch to removing
    /// it, so a revoke can't land in between.
    #[test]
    fn a_flush_holds_the_writers_lock_across_its_batch() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let floor = FloorReports::new(None);
        floor.report(WorkerId(4), &key_n(1), 1, Instant::now());
        let mut seen = None;
        floor
            .flush_with(&db, StoreConfig::default(), || {
                seen = Some(floor.writing.try_lock().is_err());
            })
            .unwrap();
        assert_eq!(
            seen,
            Some(true),
            "the lock is held while the batch is written"
        );
        assert!(floor.writing.try_lock().is_ok(), "and released after");
    }

    fn key_n(i: usize) -> InfoHash {
        let mut h = [0u8; 20];
        h[..8].copy_from_slice(&(i as u64).to_le_bytes());
        InfoHash(h)
    }

    /// #607's reviews: each worker may report `FLOOR_BUDGET` floor drops a
    /// rolling window; within it each one reaches the map and the built-in
    /// worker's held set. The first over it is `first` (once); it and the
    /// rest are dropped: neither in the map nor in the held set.
    #[test]
    fn floor_reports_have_a_per_worker_budget_and_reach_the_built_in_worker() {
        let held = Arc::new(lodestar_filter::HeldSet::default());
        let floor = FloorReports::new(Some(held.clone()));
        let now = Instant::now();
        for i in 0..FLOOR_BUDGET {
            assert_eq!(
                floor.report(WorkerId(2), &key_n(i), 1, now),
                Reported::Taken
            );
        }
        assert!(held.contains(&key_n(0).0), "the built-in worker refuses it");
        assert_eq!(
            floor.report(WorkerId(2), &key_n(1000), 1, now),
            Reported::OverBudget { first: true }
        );
        assert_eq!(
            floor.report(WorkerId(2), &key_n(1001), 1, now),
            Reported::OverBudget { first: false }
        );
        assert!(!floor.holds(&key_n(1001)) && !held.contains(&key_n(1001).0));
        assert_eq!(floor.unwritten(), FLOOR_BUDGET, "only those within it");
        assert_eq!(floor.over_budget.load(Ordering::Relaxed), 2);
        // Another worker has its own budget; and the window rolls.
        assert_eq!(
            floor.report(WorkerId(3), &key_n(2000), 1, now),
            Reported::Taken
        );
        let later = now + FLOOR_WINDOW;
        assert_eq!(
            floor.report(WorkerId(2), &key_n(3000), 1, later),
            Reported::Taken
        );
    }

    /// #607's delta review: the cap counts only reports within a budget; a
    /// turned-away report uses up no budget slot, and crossing the budget
    /// while the map is full is still `first`.
    #[test]
    fn a_full_map_turns_reports_away_but_never_hides_the_budget() {
        let held = Arc::new(lodestar_filter::HeldSet::default());
        let floor = FloorReports::with_cap(Some(held.clone()), 3);
        let now = Instant::now();
        for i in 0..3 {
            assert_eq!(
                floor.report(WorkerId(1), &key_n(i), 1, now),
                Reported::Taken
            );
        }
        // Full: worker 2's reports are turned away, counted, not held, and
        // its budget is untouched.
        for i in 0..FLOOR_BUDGET {
            assert_eq!(
                floor.report(WorkerId(2), &key_n(100 + i), 1, now),
                Reported::TurnedAway
            );
        }
        assert_eq!(
            floor.turned_away.load(Ordering::Relaxed),
            FLOOR_BUDGET as u64
        );
        assert!(!held.contains(&key_n(100).0));
        // A key already in the map is still taken (it uses no room).
        assert_eq!(
            floor.report(WorkerId(2), &key_n(0), 1, now),
            Reported::Taken
        );
        // Turned away, worker 2 used no slot: its whole budget is left.
        // Worker 1 uses up its budget on keys already in the map, and
        // crosses it while the map is full: still `first`, once.
        for _ in 3..FLOOR_BUDGET {
            assert_eq!(
                floor.report(WorkerId(1), &key_n(1), 1, now),
                Reported::Taken
            );
        }
        assert_eq!(
            floor.report(WorkerId(1), &key_n(600), 1, now),
            Reported::OverBudget { first: true }
        );
        assert_eq!(
            floor.report(WorkerId(1), &key_n(601), 1, now),
            Reported::OverBudget { first: false }
        );
        for _ in 1..FLOOR_BUDGET {
            assert_eq!(
                floor.report(WorkerId(2), &key_n(2), 1, now),
                Reported::Taken
            );
        }
        assert_eq!(
            floor.report(WorkerId(2), &key_n(2), 1, now),
            Reported::OverBudget { first: true }
        );
        assert_eq!(floor.len(), 3);
    }

    /// #607's delta review (M1): a worker over its budget can't fill the
    /// map for everyone: an honest worker's report is still taken.
    #[test]
    fn a_worker_over_budget_cant_crowd_out_an_honest_one() {
        let floor = FloorReports::with_cap(None, FLOOR_BUDGET + 10);
        let now = Instant::now();
        for i in 0..10_000 {
            let _ = floor.report(WorkerId(9), &key_n(i), 1, now);
        }
        assert_eq!(floor.len(), FLOOR_BUDGET);
        assert_eq!(
            floor.report(WorkerId(4), &key_n(50_000), 1, now),
            Reported::Taken
        );
        assert_eq!(floor.turned_away.load(Ordering::Relaxed), 0);
        // Revoked, it's forgotten: its unwritten reports and its window,
        // and its later reports are refused.
        assert_eq!(floor.forget_worker(WorkerId(9)).len(), FLOOR_BUDGET);
        assert_eq!(floor.len(), 1);
        assert_eq!(
            floor.report(WorkerId(9), &key_n(1), 1, now),
            Reported::Revoked
        );
    }

    /// #607's delta review: a `held_among` answer that's short, or failed,
    /// leaves a key unknown (refused by a claim, waiting in a re-grant),
    /// never held or free; a stored key is stored even then.
    #[test]
    fn a_short_held_read_is_unknown() {
        let short = held_answers::<()>(Ok(vec![false]), 2);
        assert_eq!(short, None);
        assert_eq!(held_answers::<()>(Err(()), 1), None);
        assert_eq!(
            held_answers::<()>(Ok(vec![true, false]), 2),
            Some(vec![true, false])
        );
        let held = short.as_ref().map(|h| h[0]);
        assert_eq!(classify(false, false, held, Ok(false)), KeyCheck::Unknown);
        assert_eq!(classify(false, false, held, Ok(true)), KeyCheck::Stored);
        assert_eq!(
            classify(false, false, Some(false), Ok(false)),
            KeyCheck::Free
        );
        assert_eq!(
            classify(false, false, Some(false), Err(())),
            KeyCheck::Unknown
        );
        assert_eq!(classify(false, true, None, Err(())), KeyCheck::Held);
        assert_eq!(
            classify(true, false, Some(false), Ok(false)),
            KeyCheck::Held
        );
    }

    /// #607's review: the claim check reads the floor map before the store,
    /// so a report written (and removed from the map) between the two reads
    /// is still refused; and the floor's hash list refuses too.
    #[test]
    fn a_report_written_between_the_checks_reads_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        drop(Store::open(&db, StoreConfig::default()).unwrap());
        let floor = Arc::new(FloorReports::new(None));
        floor.report(WorkerId(7), &InfoHash([5; 20]), 1, Instant::now());
        let filter = lodestar_pipeline::default_filter();
        filter.update(|c| {
            c.cs.add_hash([6; 20], lodestar_filter::Origin::Confirmed);
        });
        let check = StoreCheck {
            reader: Mutex::new(Store::open_reader(&db, StoreConfig::default()).unwrap()),
            errors: Arc::default(),
            floor: floor.clone(),
            filter: Some(Arc::new(filter)),
        };
        let keys = [InfoHash([5; 20]), InfoHash([6; 20]), InfoHash([7; 20])];
        let got = check.check_with(&keys, || {
            assert_eq!(floor.flush(&db, StoreConfig::default()).unwrap(), 1);
            assert_eq!(floor.len(), 0, "gone from the map before the store is read");
        });
        assert_eq!(got, vec![KeyCheck::Held, KeyCheck::Held, KeyCheck::Free]);
    }

    /// A report taken just before a shutdown is in the store once the
    /// cluster has shut down.
    #[tokio::test]
    async fn the_last_floor_reports_are_written_at_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let w = wiring(dir.path(), false, any_port());
        let db = w.db.clone();
        drop(Store::open(&db, StoreConfig::default()).unwrap());
        let cluster = Cluster::start(w).await.unwrap();
        let h = cluster.handle();
        let floor = h.0.floor.clone();
        let at = SystemClock.now_secs();
        floor.report(WorkerId(3), &InfoHash([9; 20]), at, Instant::now());
        // Pending or already written: the metrics say which.
        let mut m = String::new();
        h.render(&mut m);
        let pending = series(&m, "lodestar_cluster_floor_reports_pending");
        let written = series(&m, "lodestar_cluster_floor_reports_written_total");
        assert_eq!(series(&m, "lodestar_cluster_floor_reports_total"), 1);
        assert_eq!(pending + written, 1, "{m}");
        // The sessions stop, and a report still in flight lands after: the
        // writer runs until they're gone (#607's review).
        let writer = cluster.stop_serving().await;
        floor.report(WorkerId(3), &InfoHash([10; 20]), at + 1, Instant::now());
        writer.finish().await;
        assert_eq!(floor.len(), 0);
        let held = Store::open(&db, StoreConfig::default())
            .unwrap()
            .held_among(&[[9; 20], [10; 20]])
            .unwrap();
        assert_eq!(held, vec![true, true]);
    }

    /// Only public addresses reach the planner from the DHT's vote.
    #[test]
    fn only_a_public_vote_is_the_coordinators_address() {
        let ip = |s: &str| Some(s.parse::<std::net::IpAddr>().unwrap());
        assert_eq!(public_ips(ip("81.2.69.7")), vec![ip("81.2.69.7").unwrap()]);
        assert_eq!(
            public_ips(ip("::ffff:81.2.69.7")),
            vec![ip("81.2.69.7").unwrap()]
        );
        assert_eq!(public_ips(ip("2a00:1450::1")).len(), 1);
        for not in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.9",
            "169.254.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
        ] {
            assert!(public_ips(ip(not)).is_empty(), "{not}");
        }
        assert!(public_ips(None).is_empty());
    }

    /// Once a shutdown returns, nothing of the old tick holds the server.
    /// (`close` also waits for the aborted tick to go, #592's review; this
    /// doesn't catch that wait's removal, since an aborted tick normally
    /// goes before `close` gets on.)
    #[tokio::test]
    async fn a_close_releases_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = wiring(dir.path(), false, any_port());
        w.settings.enabled = true;
        w.fleet = Some(fleet());
        let (remote, _ends) = intake(&w.authority);
        w.remote = Some(remote);
        let cluster = Cluster::start(w).await.unwrap();
        let h = cluster.handle();
        until("ticking", || (ticks(&h) > 0, ticks(&h))).await;
        let server = Arc::downgrade(&h.server().unwrap());
        cluster.shutdown().await;
        assert!(server.upgrade().is_none(), "nothing still holds the server");
    }

    /// The tick's gate: a connected worker is planned and sent its
    /// assignment, the have-filter (built for it), the filter snapshot and
    /// the dictionary, paced by its acknowledgements; the assignment then
    /// names both versions, and the intake opens records under today's
    /// and yesterday's keys. A newly trained dictionary is built and sent
    /// once, not on every tick.
    #[tokio::test]
    async fn a_worker_gets_its_assignment_every_snapshot_and_a_new_dictionary() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = wiring(dir.path(), false, any_port());
        let first_dict = activate_dict(&w.db, &[b'a'; 2048]);
        w.settings.enabled = true;
        w.fleet = Some(fleet());
        let (remote, _ends) = intake(&w.authority);
        w.remote = Some(remote);
        let (placement, now) = (w.placement.clone(), w.clock.now_secs());
        let w_clock = w.clock.clone();
        let cluster = Cluster::start(w).await.unwrap();
        let h = cluster.handle();
        // The keys are set when the server is built, before any tick.
        // Yesterday's and today's, and from 23:00Z tomorrow's too: whatever
        // `open_keys` says for now (the test may run either side of 23:00Z
        // or of midnight, so the expectation follows the clock).
        let keys = format!("{:?}", lock(&h.0.tick.keys));
        let later = w_clock.now_secs();
        // Midnight may pass between `now` and the build: either day's pair.
        assert!(
            [now, later].iter().any(|&t| {
                let today = day_of(t);
                keys.contains(&format!("{}, {today}", today - 1))
            }),
            "{keys}"
        );
        let want = |at: i64| {
            let ids: Vec<String> = open_keys(&[7; 32], at)
                .iter()
                .map(|k| k.id.to_string())
                .collect();
            format!("Some(WireKeys([{}]))", ids.join(", "))
        };
        assert!(keys == want(now) || keys == want(later), "{keys}");
        let creds = join(&h, "w1").await;
        let addr = h.local_addr().unwrap().to_string();

        let mut l = session_at(&addr, &creds).await;
        let got = watch_session(&mut l, |g| {
            g.have_headers >= 1
                && g.done(SnapshotKind::Filter)
                && g.done(SnapshotKind::Dictionary)
                && g.done(SnapshotKind::HaveFilter)
                && g.assign.is_some_and(|a| a.filter_version != 0)
        })
        .await;
        let a = got.assign.unwrap();
        let version = |kind| got.complete.iter().find(|c| c.0 == kind).unwrap().1;
        assert_eq!(a.filter_version, version(SnapshotKind::Filter), "{got:?}");
        assert_eq!(a.dict_version, u64::try_from(first_dict).unwrap());
        assert_eq!(version(SnapshotKind::Dictionary), a.dict_version);
        assert!(a.fetch && a.prepare);
        assert_eq!(placement.assignment(creds.worker()), Some(a));
        let m = metrics(&h);
        assert_eq!(series(&m, "lodestar_cluster_snapshot_installs_total"), 1);
        assert_eq!(series(&m, "lodestar_cluster_have_rebuilds_total"), 1);
        assert!(series(&m, "lodestar_cluster_have_filter_bytes") > 0);
        assert_eq!(
            series(&m, "lodestar_cluster_snapshot_install_failures_total"),
            0
        );

        // A new dictionary is trained: it's read by its id (the long-lived
        // reader's cached one is stale), sent, and built once.
        let second = activate_dict(&dir.path().join("lodestar.db"), &[b'b'; 2048]);
        let second = u64::try_from(second).unwrap();
        let got = watch_session(&mut l, |g| {
            g.complete.contains(&(SnapshotKind::Dictionary, second))
                && g.assign.is_some_and(|a| a.dict_version == second)
        })
        .await;
        assert!(got.assign.is_some());
        let settled = ticks(&h) + 3;
        until("three more ticks", || (ticks(&h) >= settled, ticks(&h))).await;
        assert_eq!(
            series(&metrics(&h), "lodestar_cluster_snapshot_installs_total"),
            2,
            "built once per change, not every tick"
        );
        cluster.shutdown().await;
    }

    /// A rig whose tick runs only when the test says: the server, its
    /// tick state, and a joined worker.
    struct Rig {
        _dir: tempfile::TempDir,
        tick: Arc<Tick>,
        server: Arc<ClusterServer>,
        wiring: Wiring,
        addr: String,
        creds: Credentials,
        acks: mpsc::Receiver<(WorkerId, SnapshotAck)>,
        seen: Seen,
    }

    async fn rig(db: Option<&str>) -> Rig {
        rig_with(db, fleet()).await
    }

    async fn rig_with(db: Option<&str>, fleet: Fleet) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let mut wiring = wiring(dir.path(), true, any_port());
        wiring.fleet = Some(fleet);
        rig_in(dir, wiring, db).await
    }

    /// [`rig`] on a data folder and wiring the test made.
    async fn rig_in(dir: tempfile::TempDir, mut wiring: Wiring, db: Option<&str>) -> Rig {
        let (pki, check) = open_pki(&wiring, Arc::new(AtomicU64::new(0)), Arc::default()).unwrap();
        let mut tick = Tick::new(&wiring);
        if let Some(db) = db {
            // The tick's reads go to a store that isn't there. Its reads are
            // retried at once and its rebuilds not for an hour, so the test
            // decides what runs, however slow the runner.
            wiring.db = dir.path().join(db);
            tick = Tick::new(&wiring);
            tick.rebuild_retry = Arc::new(Retry::new(Duration::from_secs(3600)));
            tick.read_retry = Retry::new(Duration::ZERO);
        }
        let tick = Arc::new(tick);
        let (acks, ack_rx) = mpsc::channel(ACK_QUEUE);
        let sink = Arc::new(Sink {
            remote: None,
            floor: Arc::default(),
            clock: wiring.clock.clone(),
            have: tick.have.clone(),
            acks,
            server: OnceLock::new(),
            tick: Arc::downgrade(&tick),
            over_budget: HookSlot::default(),
        });
        let hooks = ServerHooks {
            authority: wiring.authority.clone(),
            stored: Some(Arc::new(check)),
            sink: Some(sink.clone() as _),
            admission: None,
        };
        let server =
            ClusterServer::with_hooks(pki, wiring.clock.clone(), ServerConfig::default(), hooks)
                .unwrap();
        let _ = sink.server.set(Arc::downgrade(&server));
        let listener = TcpListener::bind(any_port()).await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(server.clone().serve(listener));
        let token = server.create_join_token("w1").await.unwrap();
        let joining = Joining::new(JoinToken::parse(&token.expose()).unwrap()).unwrap();
        let creds = lodestar_cluster::join(&addr, joining, Arc::new(SystemClock), WAIT)
            .await
            .unwrap();
        Rig {
            _dir: dir,
            tick,
            server,
            wiring,
            addr,
            creds,
            acks: ack_rx,
            seen: Seen::default(),
        }
    }

    impl Rig {
        async fn step(&mut self) {
            step(&self.tick, &self.server, &self.wiring, &mut self.seen).await;
        }

        fn sessions(&self) -> (u64, bool) {
            let s = self.server.snapshot();
            let on = s
                .workers
                .iter()
                .any(|w| w.worker == self.creds.worker() && w.connected);
            (s.sessions, on)
        }

        /// A second worker on the same server.
        async fn join(&self, name: &str) -> Credentials {
            let token = self.server.create_join_token(name).await.unwrap();
            let joining = Joining::new(JoinToken::parse(&token.expose()).unwrap()).unwrap();
            lodestar_cluster::join(&self.addr, joining, Arc::new(SystemClock), WAIT)
                .await
                .unwrap()
        }

        fn session_of(&self, w: WorkerId) -> Option<u64> {
            self.server
                .snapshot()
                .workers
                .iter()
                .find(|s| s.worker == w)
                .and_then(|s| s.session)
        }

        /// Applies the acknowledgements the sink queued, as the tick does,
        /// until one from each of `from` is in.
        async fn take_acks(&mut self, from: &[WorkerId]) {
            let mut seen: Vec<WorkerId> = Vec::new();
            while !from.iter().all(|w| seen.contains(w)) {
                let (w, ack) = tokio::time::timeout(DEADLINE, self.acks.recv())
                    .await
                    .expect("an acknowledgement in time")
                    .unwrap();
                if let Some(s) = self.tick.snapshots().as_mut() {
                    s.ack(w, ack, &self.server, Instant::now());
                }
                seen.push(w);
            }
        }
    }

    /// Reads `link` until a chunk of `until` arrives, and returns the
    /// filter-snapshot chunks seen before it, as (version, seq). Snapshot
    /// chunks of every kind share one queue per session, so they arrive in
    /// the order they were sent.
    async fn filter_chunks_before(
        link: &mut lodestar_cluster::WorkerLink,
        until: SnapshotKind,
    ) -> Vec<(u64, u32)> {
        use lodestar_cluster::proto::ToWorker;
        let mut chunks = Vec::new();
        tokio::time::timeout(DEADLINE, async {
            loop {
                match link.recv().await {
                    Ok(Some(ToWorker::Snapshot(c))) if c.kind == until => return,
                    Ok(Some(ToWorker::Snapshot(c))) if c.kind == SnapshotKind::Filter => {
                        chunks.push((c.version, c.seq));
                    }
                    Ok(Some(_)) => {}
                    other => panic!("the session ended: {other:?}"),
                }
            }
        })
        .await
        .expect("the marker chunk in time");
        chunks
    }

    /// The review's B1: one worker reconnecting (as a certificate renewal
    /// does, between two ticks) restarts its own snapshot transfer and
    /// leaves another worker's finished one alone.
    #[tokio::test]
    async fn a_reconnect_restarts_only_that_workers_transfer() {
        let mut r = rig(None).await;
        let b = r.join("w2").await;
        let a = r.creds.worker();
        let mut la = session_at(&r.addr, &r.creds).await;
        let mut lb = session_at(&r.addr, &b).await;
        until("both connected", || {
            let on = (r.session_of(a), r.session_of(b.worker()));
            (on.0.is_some() && on.1.is_some(), on)
        })
        .await;
        r.step().await;
        watch_session(&mut la, |g| g.done(SnapshotKind::Filter)).await;
        watch_session(&mut lb, |g| g.done(SnapshotKind::Filter)).await;
        // Both transfers finish: their acknowledgements are taken.
        r.take_acks(&[a, b.worker()]).await;

        // A reconnects with no tick in between.
        let first = r.session_of(a).unwrap();
        drop(la);
        until("A gone", || {
            let s = r.session_of(a);
            (s.is_none(), s)
        })
        .await;
        let mut la = session_at(&r.addr, &r.creds).await;
        until("A back on a new session", || {
            let s = r.session_of(a);
            (s.is_some_and(|s| s != first), s)
        })
        .await;
        r.step().await;
        let a_again = watch_session(&mut la, |g| g.done(SnapshotKind::Filter)).await;
        assert_eq!(a_again.chunks[0].2, 0, "A starts over: {a_again:?}");
        // A marker on B's snapshot queue: a dictionary, trained now, goes to
        // both. Any resend of B's finished filter transfer would be ahead
        // of it.
        activate_dict(&r.wiring.db, &[b'm'; 512]);
        r.step().await;
        let b_chunks = filter_chunks_before(&mut lb, SnapshotKind::Dictionary).await;
        assert!(
            b_chunks.is_empty(),
            "B's finished transfer was resent: {b_chunks:?}"
        );
    }

    /// #607's delta review: the first floor report over a worker's budget
    /// pauses it and takes its leases back in the sink itself, with no
    /// `Workers` hook registered (as at startup, or with `Workers` gone),
    /// so its later reports are stale.
    #[tokio::test]
    async fn a_worker_over_its_floor_budget_is_paused_and_loses_its_leases() {
        use lodestar_cluster::proto::{
            Capabilities, ClaimItem, GrantItem, Hello, Outcome, OutcomeItem,
        };
        let r = rig(None).await;
        let w = r.creds.worker();
        let link = lodestar_cluster::connect(&r.addr, &r.creds, Arc::new(SystemClock), WAIT)
            .await
            .unwrap();
        let config = lodestar_cluster::WorkerConfig {
            auto_heartbeat: false,
            ..lodestar_cluster::WorkerConfig::default()
        };
        let s = lodestar_cluster::WorkerSession::start(
            link,
            Hello::new(w.0, Capabilities::default()),
            Arc::new(SystemClock),
            config,
        )
        .await
        .unwrap();
        let items: Vec<ClaimItem> = (0..=FLOOR_BUDGET + 1)
            .map(|i| ClaimItem {
                key: key_n(i).0,
                source: 0,
                strategy: 0,
                discovered_ms: SystemClock.now_ms(),
                hints: vec![],
            })
            .collect();
        let grants = s.claim(items).await.unwrap();
        let mut reports: Vec<OutcomeItem> = grants
            .iter()
            .map(|g| match g {
                GrantItem::Granted { key, token, .. } => OutcomeItem {
                    key: *key,
                    token: *token,
                    outcome: Outcome::Lost {
                        reason: lodestar_sources::Loss::Blocked as u8,
                    },
                },
                GrantItem::Denied { .. } => panic!("denied: {g:?}"),
            })
            .collect();
        // One lease kept back: it's evicted with the rest.
        let kept = reports.pop().unwrap();
        s.report(reports).await.unwrap();
        s.heartbeat().await.unwrap();
        let status = |server: &ClusterServer| {
            server
                .snapshot()
                .workers
                .into_iter()
                .find(|x| x.worker == w)
                .map(|x| (x.paused, x.leases))
        };
        until("paused, leases gone", || {
            let st = status(&r.server);
            (st == Some((true, 0)), st)
        })
        .await;
        // Its report of the kept key is stale now.
        let stale = r.server.snapshot().stale_reports;
        s.report(vec![kept]).await.unwrap();
        s.heartbeat().await.unwrap();
        assert_eq!(r.server.snapshot().stale_reports, stale + 1);
    }

    /// Opening the cluster registers the DHT source if the store has none,
    /// on as the pipeline registers it, and keeps the one it has, whatever
    /// its state.
    #[test]
    fn opening_the_cluster_registers_the_dht_source_once() {
        use lodestar_store::SourceState;
        let dir = tempfile::tempdir().unwrap();
        let w = wiring(dir.path(), true, any_port());
        let open = || open_pki(&w, Arc::new(AtomicU64::new(0)), Arc::default()).map(drop);
        let dht = || {
            let store = Store::open(&w.db, StoreConfig::default()).unwrap();
            let mut rows = store.sources().unwrap();
            rows.retain(|r| r.plugin == "dht");
            assert_eq!(rows.len(), 1);
            (rows[0].id, rows[0].state)
        };
        Store::open(&w.db, StoreConfig::default())
            .unwrap()
            .register_source("one", "1", 0)
            .unwrap();
        open().unwrap();
        let (id, state) = dht();
        assert_eq!(state, SourceState::Enabled);
        assert_eq!(w.authority.remote_source(), Some(id));
        Store::open(&w.db, StoreConfig::default())
            .unwrap()
            .set_source_state(id, SourceState::Disabled)
            .unwrap();
        open().unwrap();
        assert_eq!(dht(), (id, SourceState::Disabled));
        assert_eq!(w.authority.remote_source(), Some(id));
    }

    /// With every source id in use and none of them the DHT's, the cluster
    /// doesn't open.
    #[test]
    fn the_cluster_doesnt_open_without_an_id_for_the_dht_source() {
        let dir = tempfile::tempdir().unwrap();
        let w = wiring(dir.path(), true, any_port());
        let mut store = Store::open(&w.db, StoreConfig::default()).unwrap();
        for n in 0..lodestar_store::MAX_SOURCES {
            store.register_source(&format!("s{n}"), "1", 0).unwrap();
        }
        drop(store);
        let opened = open_pki(&w, Arc::new(AtomicU64::new(0)), Arc::default());
        assert!(opened.is_err());
        assert_eq!(w.authority.remote_source(), None);
    }

    /// A remote worker's claims count under the coordinator's own DHT
    /// source, for a new key and for one the built-in worker holds.
    #[tokio::test]
    async fn a_remote_claims_source_is_the_coordinators() {
        use lodestar_cluster::proto::{Capabilities, ClaimItem, Hello};
        use lodestar_store::SourceId;
        let dir = tempfile::tempdir().unwrap();
        let mut w = wiring(dir.path(), true, any_port());
        w.fleet = Some(fleet());
        // The DHT isn't the first source here.
        let dht = {
            let mut store = Store::open(&w.db, StoreConfig::default()).unwrap();
            for first in ["one", "two", "three"] {
                store.register_source(first, "1", 0).unwrap();
            }
            store.register_source("dht", "1", 0).unwrap()
        };
        assert_eq!(dht, SourceId::new(3).unwrap());
        let r = rig_in(dir, w, None).await;
        let authority = r.wiring.authority.clone();
        let own = SourceId::new(0).unwrap();
        let ids = 0..lodestar_store::MAX_SOURCES;
        let now = SystemClock.now_secs();
        // Every other key is the built-in worker's already.
        let held = |i: u8| i % 2 == 1;
        for i in ids.clone().filter(|i| held(*i)) {
            let c = lodestar_cluster::Claim {
                key: key_n(usize::from(i)),
                source: own,
                strategy: 0,
                at: now,
            };
            authority.claim(WorkerId::LOCAL, c, now);
        }
        let link = lodestar_cluster::connect(&r.addr, &r.creds, Arc::new(SystemClock), WAIT)
            .await
            .unwrap();
        let s = lodestar_cluster::WorkerSession::start(
            link,
            Hello::new(r.creds.worker().0, Capabilities::default()),
            Arc::new(SystemClock),
            lodestar_cluster::WorkerConfig::default(),
        )
        .await
        .unwrap();
        let items: Vec<ClaimItem> = ids
            .clone()
            .map(|i| ClaimItem {
                key: key_n(usize::from(i)).0,
                source: i,
                strategy: 0,
                discovered_ms: SystemClock.now_ms(),
                hints: vec![],
            })
            .collect();
        s.claim(items).await.unwrap();
        let bit = |s: SourceId| 1u64 << s.get();
        for i in ids {
            let lease = authority.get(&key_n(usize::from(i))).unwrap();
            let want = if held(i) {
                (own, bit(own) | bit(dht))
            } else {
                (dht, bit(dht))
            };
            assert_eq!((lease.source, lease.sources), want, "id {i}");
        }
    }

    /// The coordinator's shares as the tick applied them.
    #[derive(Default)]
    struct Shares(Mutex<Vec<Politeness>>);

    impl ApplyShare for Shares {
        fn apply(
            &self,
            share: Politeness,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
            self.0.lock().unwrap().push(share);
            Box::pin(async {})
        }
    }

    /// WK-10e: the tick applies the coordinator's own share of the plan, at
    /// once when it changes and not again while it holds. Just started, an
    /// enrolled worker may still be dialling, so its connections are split
    /// (X-worker-cutoff-pause); once that one reports in from an address of
    /// its own, they aren't.
    #[tokio::test]
    async fn the_coordinator_applies_its_own_share() {
        use lodestar_cluster::proto::{Capabilities, Hello, ToCoordinator};
        let mut r = rig(None).await;
        let shares = Arc::new(Shares::default());
        r.wiring.coordinator_share = Some(shares.clone());
        let ip = |n| std::net::IpAddr::from([81, 2, 69, n]);
        r.tick.placement.set_coordinator_ips(vec![ip(1)]);
        let after = Duration::from_secs(3600);
        let enrolled = [r.creds.worker()];
        r.tick.placement.expect(enrolled, Instant::now(), after);
        r.step().await;
        r.step().await;
        let split = r.tick.placement.coordinator().politeness;
        assert_eq!(split.per_peer_ip, 1);
        assert_eq!(*shares.0.lock().unwrap(), [split], "applied once");
        let mut link = lodestar_cluster::connect(&r.addr, &r.creds, Arc::new(SystemClock), WAIT)
            .await
            .expect("a link");
        let there = Capabilities {
            external_ips: vec![ip(2)],
            ..Capabilities::default()
        };
        let hello = Hello::new(r.creds.worker().0, there);
        link.send(ToCoordinator::Hello(hello)).await.unwrap();
        until("connected", || {
            let s = r.sessions();
            (s.1, s)
        })
        .await;
        r.step().await;
        assert_eq!(*shares.0.lock().unwrap(), [split, Politeness::ALONE]);
    }

    /// WK-10e: a share the protocol wouldn't accept is refused, so the
    /// last one stands; never "unlimited".
    #[test]
    fn an_invalid_share_is_refused() {
        assert_eq!(checked_share(Politeness::ALONE), Ok(Politeness::ALONE));
        for bad in [
            Politeness {
                peer_ip_groups: 0,
                ..Politeness::ALONE
            },
            Politeness {
                peer_ip_group: 1,
                ..Politeness::ALONE
            },
            Politeness {
                per_peer_ip: 0,
                ..Politeness::ALONE
            },
            Politeness {
                bep51_interval_scale: 0,
                ..Politeness::ALONE
            },
        ] {
            assert_eq!(
                checked_share(bad),
                Err(lodestar_cluster::assign::AssignError::Field("politeness"))
            );
        }
    }

    /// WK-8: a worker whose session restarted gets both snapshots again
    /// from chunk 0, even when it reconnected between two ticks, so the
    /// tick never saw it gone (here the first transfer is still waiting for
    /// the tick to take its acknowledgement, and would otherwise never be
    /// sent again).
    #[tokio::test]
    async fn a_session_that_restarted_between_ticks_gets_the_snapshot_again() {
        let mut r = rig(None).await;
        let mut first = session_at(&r.addr, &r.creds).await;
        until("connected", || {
            let s = r.sessions();
            (s.1, s)
        })
        .await;
        r.step().await;
        let got = watch_session(&mut first, |g| g.done(SnapshotKind::Filter)).await;
        let chunk = got
            .chunks
            .iter()
            .find(|c| c.0 == SnapshotKind::Filter)
            .copied()
            .unwrap();
        assert_eq!(chunk.2, 0);

        // Gone and back with no tick in between.
        drop(first);
        until("disconnected", || {
            let s = r.sessions();
            (!s.1, s)
        })
        .await;
        let mut second = session_at(&r.addr, &r.creds).await;
        until("connected again", || {
            let s = r.sessions();
            (s.1 && s.0 == 2, s)
        })
        .await;
        r.step().await;
        let again = watch_session(&mut second, |g| g.done(SnapshotKind::Filter)).await;
        assert!(again.chunks.contains(&chunk), "{again:?}");
        drop(r.acks);
    }

    /// Turning workers off (or a reseal) aborts the tick, maybe in the
    /// middle of an install: the snapshots still go back, so the next
    /// server's tick builds and sends them.
    #[tokio::test]
    // Held on purpose, to park the blocking half; nothing else here takes
    // the reader.
    #[allow(clippy::await_holding_lock)]
    async fn an_install_aborted_midway_keeps_the_snapshots() {
        let r = rig(None).await;
        let fleet = r.wiring.fleet.clone().unwrap();
        // Holding the read connection parks the install's blocking half
        // once it has taken the snapshots.
        let held = lock(&r.tick.reader);
        let tick = r.tick.clone();
        let task = tokio::spawn(async move { install(&tick, &fleet, 1, 1_000, None).await });
        until("taken", || {
            let taken = r.tick.snapshots().is_none();
            (taken, taken)
        })
        .await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        drop(held);
        until("put back by the blocking half", || {
            let back = r.tick.snapshots().is_some();
            (back, back)
        })
        .await;
        let version = until("installed", || {
            let v = r.tick.snapshots().as_ref().map(|s| s.versions().1);
            (v.is_some_and(|v| v != 0), v)
        })
        .await
        .unwrap();
        // The next tick hands the versions to placement (the review's N1),
        // though the install's own tick was aborted before it could.
        let _link = session_at(&r.addr, &r.creds).await;
        until("connected", || {
            let s = r.sessions();
            (s.1, s)
        })
        .await;
        let mut r = r;
        r.step().await;
        let planned = r
            .wiring
            .placement
            .assignment(r.creds.worker())
            .map(|a| a.filter_version);
        // That tick's own build (a real engine and day this time) may have
        // replaced it; whichever is installed is what's planned.
        let now = r.tick.snapshots().as_ref().map(|s| s.versions().1);
        assert!(now.is_some_and(|v| v != 0) && version != 0);
        assert_eq!(planned, now);
    }

    /// A worker connected while the coordinator's have-filter is still
    /// filling at start gets no filter built until the fill is done, so
    /// the build is sized from the whole stored set (X-healthz-cold-start).
    #[tokio::test]
    async fn no_worker_filter_is_built_while_the_have_filter_fills() {
        let have = Arc::new(Have::filling(1 << 20));
        let mut r = rig_with(
            None,
            Fleet {
                stored: have.clone(),
                ..fleet()
            },
        )
        .await;
        let _link = session_at(&r.addr, &r.creds).await;
        until("connected", || {
            let s = r.sessions();
            (s.1, s)
        })
        .await;
        r.step().await;
        r.step().await;
        // `have_step` starts a rebuild synchronously: none was started.
        assert!(!r.tick.rebuilding.load(Ordering::Acquire));
        assert_eq!(r.tick.have_rebuilds.load(Ordering::Relaxed), 0);

        have.fill(|insert| {
            (0..1_000u32).for_each(|i| {
                let mut h = [0u8; 20];
                h[..4].copy_from_slice(&i.to_le_bytes());
                insert(InfoHash(h));
            });
            Ok::<_, ()>(())
        })
        .unwrap();
        have.mark_filled();
        assert!(have.swarm_hashes() > 990, "sized from the whole set");
        r.step().await;
        until("the rebuild", || {
            let n = r.tick.have_rebuilds.load(Ordering::Relaxed);
            (n == 1, n)
        })
        .await;
    }

    /// A store the snapshots can't read: said once, counted each time; a
    /// rebuild that fails backs off instead of scanning again every tick.
    #[tokio::test]
    async fn store_failures_are_said_once_and_rebuilds_back_off() {
        crate::test_log::install();
        let mut r = rig(Some("missing/lodestar.db")).await;
        let _link = session_at(&r.addr, &r.creds).await;
        until("connected", || {
            let s = r.sessions();
            (s.1, s)
        })
        .await;
        let said = || {
            crate::test_log::text()
                .matches("cluster.snapshot_failed")
                .count()
        };
        let before = said();
        r.step().await;
        until("the rebuild failed", || {
            let n = r.tick.rebuild_failures.load(Ordering::Relaxed);
            (n == 1 && !r.tick.rebuilding.load(Ordering::Acquire), n)
        })
        .await;
        assert_eq!(r.tick.rebuild_retry.wait(), Some(Duration::from_secs(3600)));
        r.step().await;
        assert_eq!(r.tick.install_failures.load(Ordering::Relaxed), 2);
        assert_eq!(said(), before + 1, "said once while it keeps failing");
        // Not tried again before its wait is up.
        assert!(!r.tick.rebuilding.load(Ordering::Acquire));
        assert_eq!(r.tick.rebuild_failures.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn retries_back_off_and_reset() {
        // Not due while waiting (an hour, so a slow runner can't pass it).
        let r = Retry::new(Duration::from_secs(3600));
        assert!(r.due());
        r.failed();
        assert!(!r.due(), "not before its wait");
        r.succeeded();
        assert!(r.due());
        assert_eq!(r.wait(), None);
        // The waits double from the first, up to five minutes.
        let r = Retry::new(Duration::from_secs(1));
        r.failed();
        assert_eq!(r.wait(), Some(Duration::from_secs(1)));
        for want in [2, 4, 8, 16, 32, 64, 128, 256, 300, 300] {
            r.failed();
            assert_eq!(r.wait(), Some(Duration::from_secs(want)));
        }
    }

    /// Sets a flag when dropped: a task holding it has ended.
    struct Ended(Arc<AtomicBool>);

    impl Drop for Ended {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// #592's delta review: aborting the watcher ends the tick, whether the
    /// watcher had run yet or not (a current-thread runtime, so the first
    /// abort lands before it runs).
    #[tokio::test]
    async fn aborting_the_watcher_ends_the_tick_before_and_after_it_runs() {
        for run_first in [false, true] {
            let (ended, started) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
            );
            let (e, s) = (Ended(ended.clone()), started.clone());
            let tick = tokio::spawn(async move {
                let _e = e;
                s.store(true, Ordering::SeqCst);
                std::future::pending::<()>().await;
            });
            let watcher = tokio::spawn(watch_tick(tick));
            if run_first {
                until("the tick runs", || {
                    let on = started.load(Ordering::SeqCst);
                    (on, on)
                })
                .await;
            }
            watcher.abort();
            until("the tick ended", || {
                let done = ended.load(Ordering::SeqCst);
                (done, (run_first, done))
            })
            .await;
        }
    }

    /// A tick that panics is said once, at error level.
    #[tokio::test]
    async fn a_panicking_tick_is_said_once() {
        crate::test_log::install();
        let said = || {
            crate::test_log::text()
                .matches("cluster.tick_failed")
                .count()
        };
        let before = said();
        let tick = tokio::spawn(async { panic!("a test panic in the tick") });
        watch_tick(tick).await;
        assert_eq!(said(), before + 1);
        // A tick that's aborted, or ends, says nothing.
        let quiet = tokio::spawn(std::future::pending::<()>());
        quiet.abort();
        watch_tick(quiet).await;
        watch_tick(tokio::spawn(async {})).await;
        assert_eq!(said(), before + 1);
    }

    /// A panic in the rebuild's scan: counted as a failure, both flags
    /// clear, the old filter stays, and the next rebuild works.
    #[test]
    fn a_panicking_scan_keeps_the_old_filter() {
        let have = WorkerFilter::new();
        let (rebuilding, failures, rebuilds) =
            (AtomicBool::new(true), AtomicU64::new(0), AtomicU64::new(0));
        let retry = Retry::new(Duration::ZERO);
        let c = RebuildCounts {
            rebuilding: &rebuilding,
            retry: &retry,
            failures: &failures,
            rebuilds: &rebuilds,
        };
        rebuild_have(&have, &c, 10, |insert| {
            insert(InfoHash([1; 20]));
            Ok(())
        });
        let first = have.generation().expect("built");
        assert_eq!(rebuilds.load(Ordering::Relaxed), 1);
        rebuilding.store(true, Ordering::Relaxed);
        rebuild_have(&have, &c, 10, |_| panic!("a test panic in the scan"));
        assert_eq!(failures.load(Ordering::Relaxed), 1);
        assert!(
            !rebuilding.load(Ordering::Relaxed),
            "the tick's flag cleared"
        );
        assert_eq!(have.generation(), Some(first), "the old filter stays");
        // The filter's own flag cleared too: the next rebuild runs.
        rebuild_have(&have, &c, 10, |_| Ok(()));
        assert_eq!(rebuilds.load(Ordering::Relaxed), 2);
        assert!(have.generation() > Some(first));
    }

    /// Without a fleet (tests, or an install whose pipeline has no
    /// intake), the tick still plans, and builds and sends nothing else.
    #[tokio::test]
    async fn without_a_fleet_only_placement_runs() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster::start(wiring(dir.path(), true, any_port()))
            .await
            .unwrap();
        let h = cluster.handle();
        let creds = join(&h, "w1").await;
        let mut l = session_at(&h.local_addr().unwrap().to_string(), &creds).await;
        let got = watch_session(&mut l, |g| g.assign.is_some()).await;
        assert_eq!(got.assign.unwrap().filter_version, 0);
        let m = metrics(&h);
        assert_eq!(series(&m, "lodestar_cluster_have_rebuilds_total"), 0);
        assert_eq!(series(&m, "lodestar_cluster_have_filter_bytes"), 0);
        assert!(got.chunks.is_empty() && got.have_headers == 0, "{got:?}");
        cluster.shutdown().await;
    }

    /// From 23:00Z the snapshot is built for the next day's wire key, and
    /// stays so across midnight (no second build at 00:00Z).
    #[test]
    fn the_next_days_key_goes_out_from_23z() {
        let day = 20_400_i64;
        let at = |d: i64, secs: i64| d * 86_400 + secs;
        assert_eq!(key_time(at(day, 12 * 3600)), at(day, 12 * 3600));
        assert_eq!(
            key_time(at(day, PRESEND_FROM - 1)),
            at(day, PRESEND_FROM - 1)
        );
        assert_eq!(
            day_of(key_time(at(day, PRESEND_FROM))),
            day_of(at(day + 1, 0))
        );
        assert_eq!(day_of(key_time(at(day, 86_399))), day_of(at(day + 1, 0)));
        assert_eq!(day_of(key_time(at(day + 1, 0))), day_of(at(day + 1, 0)));
        // The snapshot's due check, which compares the day it was built for
        // with the key time's: built at 23:00Z for tomorrow, it's not due
        // again at 00:00Z.
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("c.db"), StoreConfig::default()).unwrap();
        let seal = [8; 32];
        let mut s = WorkerSnapshots::new();
        let workers = vec![lodestar_cluster::WorkerStatus {
            worker: WorkerId(3),
            connected: true,
            session: Some(1),
            draining: false,
            paused: false,
            stopped: false,
            offset_ms: 0,
            skewed: false,
            leases: 0,
            last_seen_ms: 0,
            connected_since_ms: None,
            version: None,
            vpn_down: false,
            stats: Default::default(),
            external_ips: Vec::new(),
        }];
        let built = key_time(at(day, PRESEND_FROM));
        let snap = read_snapshot(&store, &seal, built).unwrap();
        assert_eq!(i64::from(snap.key.id), day + 1);
        s.install(1, &seal, &snap, None).unwrap();
        assert!(!s.due(&workers, 1, key_time(at(day, 86_399)), None));
        assert!(!s.due(&workers, 1, key_time(at(day + 1, 60)), None));
        assert!(s.due(&workers, 1, key_time(at(day + 1, PRESEND_FROM)), None));
    }

    #[test]
    fn the_open_keys_follow_the_day() {
        let seal = [3; 32];
        let day = 20_400_i64;
        let at = |d: i64, secs: i64| d * 86_400 + secs;
        let d = |n: i64| u32::try_from(n).unwrap();
        let ids = |keys: &WireKeys| format!("{keys:?}");
        let keys = WireKeys::default();
        let mut seen = None;
        assert!(follow_keys(&keys, &seal, at(day, 43_200), &mut seen));
        assert_eq!(
            ids(&keys),
            format!("WireKeys([{}, {}])", d(day - 1), d(day))
        );
        // The same day, before 23:00Z: nothing to set.
        assert!(!follow_keys(
            &keys,
            &seal,
            at(day, PRESEND_FROM - 1),
            &mut seen
        ));
        // From 23:00Z, the next day's too: the pre-sent snapshot's key.
        assert!(follow_keys(&keys, &seal, at(day, PRESEND_FROM), &mut seen));
        assert_eq!(
            ids(&keys),
            format!("WireKeys([{}, {}, {}])", d(day - 1), d(day), d(day + 1))
        );
        assert!(!follow_keys(&keys, &seal, at(day, 86_399), &mut seen));
        // Midnight: the new day's, and the one before.
        assert!(follow_keys(&keys, &seal, at(day + 1, 0), &mut seen));
        assert_eq!(
            ids(&keys),
            format!("WireKeys([{}, {}])", d(day), d(day + 1))
        );
        // Each is the day's own key, the one the snapshot carries.
        assert_eq!(
            open_keys(&seal, at(day + 1, 5))[1],
            super::super::filter::wire_key(&seal, d(day + 1))
        );
        // The first day has no yesterday.
        assert_eq!(open_keys(&seal, 100).len(), 1);
    }

    /// Acknowledgements of the filter and dictionary snapshots go to the
    /// tick's queue, at most `ACKS_PER_WORKER` waiting per worker: one
    /// worker past its share is dropped and counted, and never takes
    /// another's room or blocks.
    #[tokio::test]
    async fn the_sink_queues_snapshot_acks_per_worker_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let tick = Arc::new(Tick::new(&wiring(dir.path(), false, any_port())));
        let (acks, mut rx) = mpsc::channel(ACK_QUEUE);
        let sink = Sink {
            remote: None,
            floor: Arc::default(),
            clock: Arc::new(SystemClock),
            have: tick.have.clone(),
            acks,
            server: OnceLock::new(),
            tick: Arc::downgrade(&tick),
            over_budget: HookSlot::default(),
        };
        let ack = |kind, seq| SnapshotAck {
            kind,
            version: 9,
            seq,
        };
        for seq in 0..=ACKS_PER_WORKER {
            sink.snapshot_ack(WorkerId(4), ack(SnapshotKind::Filter, seq));
        }
        sink.snapshot_ack(WorkerId(5), ack(SnapshotKind::Dictionary, 0));
        // The have-filter's go straight to it (here, with no server, nowhere).
        sink.snapshot_ack(WorkerId(5), ack(SnapshotKind::HaveFilter, 0));
        assert_eq!(tick.acks_dropped.load(Ordering::Relaxed), 1);
        let mut got = Vec::new();
        while let Ok(a) = rx.try_recv() {
            got.push(a);
        }
        assert_eq!(got.len(), ACKS_PER_WORKER as usize + 1);
        assert!(got.contains(&(WorkerId(5), ack(SnapshotKind::Dictionary, 0))));
        // Without an intake, results and counters are refused for now.
        let payload = Payload {
            batch: 1,
            bytes: vec![1],
        };
        assert!(!sink.results(WorkerId(4), payload.clone()));
        assert!(!sink.counters(WorkerId(4), payload));
    }
}
