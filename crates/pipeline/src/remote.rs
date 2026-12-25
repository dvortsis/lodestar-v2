//! The coordinator's intake of what remote workers send (architecture
//! §19.3, §19.4, §19.5, §18.7; workers plan WK-9).
//!
//! **Results.** A `Results` payload is decoded with WK-6's codec, all or
//! nothing. Each record is then fenced against the lease table: a record
//! whose token isn't the current lease of the worker that sent it is
//! dropped and counted as stale (§19.3). A survivor is rebuilt before it
//! goes to the writer, which re-judges it like every remote result
//! (`writer::rejudge`), so nothing that is stored or judged rests on the
//! worker's word:
//! - the file list is decoded from the blob, under a cap derived from the
//!   row's own `info_size` and metainfo's limits, and a batch-wide budget;
//! - `size` and `file_count` must match it, and the blob must name a
//!   dictionary the coordinator has;
//! - the classification and the enrichment are rebuilt from the name and
//!   that file list (`enrich_infos`): **the worker's enrichment record is
//!   never stored**, of any version, since search builds its adult term
//!   and tags from the stored record bytes;
//! - `sources` and `private_source` come from the lease, `metadata_at` is
//!   corrected by the worker's clock offset and kept between the key's
//!   discovery and now, and the worker's verdict, rule fix and
//!   always-adult mark are dropped (the writer judges again, and finds an
//!   always-adult source from the lease's sources);
//! - a raw dict is kept only while the coordinator's `archive_raw` is on.
//!
//! A record refused for its content ends its lease as `Invalid`, once.
//!
//! **Second swarm hashes.** A record that carries a swarm hash other than
//! its key (a hybrid, found by either of its hashes) is never stored: its
//! lease goes to the built-in worker, which fetches the key itself and
//! stores the torrent under the hashes of the dict it fetched
//! ([`LeaseAuthority::hand_swarm_to_local`]).
//!
//! **Late results (plan Q7).** A record under a token from an earlier
//! epoch (a coordinator restart since) is committed only when its key is
//! neither stored nor in flight now, under a lease rebuilt from the
//! coordinator's own record of the key (the fetch queue it started from),
//! never the worker's. It never counts "harvested" again; the key's
//! earlier terminal outcome gets a `LATE_RESULTS` correction beside it, so
//! the funnel still reconciles. Any result from a quarantined, revoked or
//! purged worker is refused outright, late or not (WK-11), and so is any
//! result older than that worker's last purge ([`Standing`], which WK-13
//! fills).
//!
//! **The queue (§19.5).** Results wait in a small queue in front of the
//! writer, [`INTAKE_QUEUE`] batches across the fleet. Each worker has its
//! own share of it, [`INTAKE_SHARE`] batches, and a worker with none
//! waiting may queue one into [`INTAKE_RESERVE`] more; the writer takes
//! them a worker at a time, in turn. A worker past its share is answered
//! "send it again later", and gets no new lease until its share has room;
//! the sink never blocks the session. A worker that sends more than
//! [`INVALID_RATE`] invalid batches (undecodable, or more than half the
//! records judged refused for what it sent, [`Taken::mostly_refused`]) within
//! [`INVALID_WINDOW`] has one batch's share and no new lease for
//! [`SLOWED_FOR`].
//!
//! **Still to come (WK-9b):** counters into the rollups with a worker
//! dimension, grants held back while the writer is behind (WK-0's
//! `GrantAdmission`), and remote and waiting leases in the fetch queue.
//! Until then a `Counters` payload is refused (the worker's spool keeps
//! it) and no admission hook is set.
//!
//! **Peer hints** are relayed in memory only (§18.7), filtered with
//! `lodestar_network_policy::allows`; nothing here writes one anywhere.
//!
//! Every batch that was read is answered `accepted`, stale or refused
//! records included, so the worker calls `committed` and drops what it
//! held for it; only a full share, or a full queue while one of the
//! worker's batches waits, answers "send it again later".

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::time::Duration;

use lodestar_cluster::proto::{HintItem, Outcome, Payload};
use lodestar_cluster::{
    ClusterServer, GrantAdmission, HandBack, InboundSink, Lease, LeaseAuthority, LocalIntake,
    RestoredLease, StoredKeys, Token, WorkerId,
};
use lodestar_filter::{Handle, HeldSet, Trail, Verdict};
use lodestar_metainfo::{InfoHash, Limits};
use lodestar_sources::{Discovery, Found, Loss};
use lodestar_store::{Preparer, QueueHolder, QueuedKey, SourceId, flags};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

use crate::books::Books;
use crate::parse::Parses;
use crate::reverify::{Offers, Refetch, Reverifier, ReverifyStats, Sampler, Verdicts};
use crate::rollups::{Admit, Rollups, metric};
use crate::wire::filter_snapshot::WireKeys;
use crate::wire::{CountersBatch, ResultRecord, ResultsBatch};
use crate::worker::{Results, WorkerLeases};

/// Payloads waiting in front of the writer (each ≤ 512 KiB), at most,
/// beside [`INTAKE_RESERVE`] more from workers that had none waiting.
pub const INTAKE_QUEUE: usize = 16;

/// One worker's payloads waiting in front of the writer, at most.
pub const INTAKE_SHARE: usize = 4;

/// Payloads beyond [`INTAKE_QUEUE`], at most, each from a worker that had
/// none waiting.
pub const INTAKE_RESERVE: usize = 16;

/// Invalid batches a worker may send within [`INVALID_WINDOW`]; one more
/// slows it for [`SLOWED_FOR`].
pub const INVALID_RATE: u32 = 4;

/// See [`INVALID_RATE`].
pub const INVALID_WINDOW: Duration = Duration::from_secs(60);

/// How long a worker past [`INVALID_RATE`] has a share of one batch and
/// no new lease.
pub const SLOWED_FOR: Duration = Duration::from_secs(60);

/// A blob may decompress to its info dict's size plus this much (the file
/// tree is never larger than the dict it was built from, plus its header).
pub const BLOB_SLACK: usize = 4 << 10;

/// What one blob may decompress to, at most: metainfo's info dict cap.
pub const MAX_BLOB: usize = Limits::DEFAULT.max_info_bytes;

/// What one batch's blobs may decompress to, in total. A record that would
/// pass it is refused alone.
pub const BATCH_BLOBS: usize = 64 << 20;

/// Path components one batch's file trees may hold in all, and so one
/// record's: metainfo's bencode item cap (`max_items`), which a single
/// largest torrent fits. Each costs a few dozen bytes once decoded, so a
/// batch's file lists stay within about 150 MB however its blobs are shaped
/// (`filetree::Shape::components` counts every directory's and file's
/// path, at least what decoding builds).
pub const BATCH_COMPONENTS: u64 = 2_000_000;

/// Bytes of paths one batch's file trees may hold in all (what decoding
/// copies, charged once a blob's shape passes, whether or not it then
/// decodes). Each record's are bounded by the largest info dict
/// ([`MAX_BLOB`], 16 MiB) and by what the batch has left
/// (`docs/decisions/2026-11-07-WK-9.md` has the arithmetic).
pub const BATCH_PATH_BYTES: u64 = 64 << 20;

/// What the rest of one batch may still decode.
#[derive(Debug, Clone, Copy)]
struct Budget {
    bytes: usize,
    components: u64,
    path_bytes: u64,
}

/// A remote worker's timestamps may be ahead of the coordinator's by this
/// much and still be clamped at the claim (`ServerConfig::max_skew_ms`):
/// the margin a purge cutoff allows for (seconds).
const SKEW_SECS: i64 = 60;

/// Parked keys handed to the built-in worker per heartbeat, at most.
pub const PARKED_PER_BEAT: usize = 512;

/// A late result is possible only while a spool can hold one (24 h,
/// owner §2.17); the start's records are dropped after this.
pub const LATE_FOR_SECS: i64 = 25 * 3600;

/// Whether a worker's results and counters may still be taken (plan Q7).
/// The binary's cluster fills it from quarantine and purge-by-worker
/// (WK-13); [`NoStanding`] where there's no cluster.
pub trait Standing: Send + Sync + 'static {
    /// Every result and counter batch from `worker` is refused, late or of
    /// this epoch: it is quarantined, revoked or purged (WK-11 widened it
    /// from late results only; the name is kept).
    fn refuses_late(&self, worker: WorkerId) -> bool;
    /// Unix seconds of `worker`'s last purge: any result fetched at or
    /// before it is refused, late or not.
    fn last_purge(&self, worker: WorkerId) -> Option<i64>;
}

/// Refuses nobody: for an intake with no cluster standing behind it.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoStanding;

impl Standing for NoStanding {
    fn refuses_late(&self, _: WorkerId) -> bool {
        false
    }
    fn last_purge(&self, _: WorkerId) -> Option<i64> {
        None
    }
}

/// Each worker's clock offset as the coordinator measured it (§19.3):
/// worker clock − coordinator clock, in milliseconds.
pub trait Clocks: Send + Sync + 'static {
    fn offset_ms(&self, worker: WorkerId) -> i64;
}

/// Counters for metrics.
#[derive(Debug, Default)]
pub struct RemoteStats {
    /// `Results` payloads decoded, and records in them (counted once the
    /// whole batch has been taken).
    pub batches: AtomicU64,
    pub records: AtomicU64,
    /// Records handed to the writer (late ones included). A resend read
    /// before the first copy's commit ends the lease is handed over too;
    /// the writer's own fence stores it once.
    pub committed: AtomicU64,
    /// Under a token that isn't the sender's current lease (current epoch),
    /// or a late result whose key is stored or in flight.
    pub stale: AtomicU64,
    /// Late results handed to the writer, and refused outright (Q7).
    pub late: AtomicU64,
    pub late_refused: AtomicU64,
    /// Results fetched before the worker's last purge.
    pub purged: AtomicU64,
    /// Records refused because they came in clear: every remote record is
    /// sealed (WK-8), so one in clear is a misbehaving worker.
    pub clear: AtomicU64,
    /// Sealed records refused because they didn't open: an unknown or
    /// expired wire key, a seal that fails under the session's worker id,
    /// or an inside that isn't its header's one record.
    pub unopened: AtomicU64,
    /// Records refused for their content (counts, blob, dictionary, a
    /// hybrid hash naming another stored torrent).
    pub refused: AtomicU64,
    /// Payloads that didn't decode (answered, and dropped).
    pub undecodable: AtomicU64,
    /// Batches refused for now because the queue was full.
    pub backpressure: AtomicU64,
    /// Records refused because the batch's decode budget (bytes, path
    /// bytes, components) was spent before them (also in `refused`).
    pub over_budget: AtomicU64,
    /// Batches that were invalid (undecodable, or more than half their
    /// records refused), and the times a worker was slowed for them.
    pub invalid_batches: AtomicU64,
    pub slowed: AtomicU64,
    /// Records that carry a swarm hash other than their key (a hybrid):
    /// never stored. Of this run's, those whose key
    /// went to the built-in worker; that it refused (ended as blocked);
    /// that waited for a re-grant (its pool was full); and that the
    /// authority ended (handed back once already, or past the allowance).
    pub not_primary: AtomicU64,
    pub handed_local: AtomicU64,
    pub handed_refused: AtomicU64,
    pub handed_full: AtomicU64,
    pub handed_lost: AtomicU64,
    /// Peer hints relayed to a holder, and dropped by the network policy.
    pub hints: AtomicU64,
    pub hints_dropped: AtomicU64,
    /// Counters accepted and refused (out of domain, out of the window,
    /// over a row or day cap, or from a quarantined or purged worker).
    pub counters: AtomicU64,
    pub counters_refused: AtomicU64,
    /// New leases not granted while the writer was past its high-water
    /// mark or the intake's queue was full (per key).
    pub held_back: AtomicU64,
    /// Waiting keys handed to the built-in worker while no server ran, and
    /// those it refused (held or blocked), whose leases ended.
    pub parked: AtomicU64,
    pub parked_refused: AtomicU64,
    /// Each worker's counts. One entry per worker that sent a batch, and
    /// workers are the coordinator's own enrolled ones.
    workers: Mutex<HashMap<WorkerId, WorkerIntake>>,
}

/// One worker's intake counts ([`RemoteStats::worker`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerIntake {
    /// Batches answered "send it again later": its share, or the whole
    /// queue, was full.
    pub backpressure: u64,
    /// Its invalid batches, and the times it was slowed for them.
    pub invalid_batches: u64,
    pub slowed: u64,
    /// New leases it asked for while its share was full or it was slowed
    /// (per key; also in `held_back`).
    pub held_back: u64,
    /// Its records that carry a swarm hash other than their key.
    pub not_primary: u64,
}

impl RemoteStats {
    /// `worker`'s counts.
    pub fn worker(&self, worker: WorkerId) -> WorkerIntake {
        lock(&self.workers)
            .get(&worker)
            .copied()
            .unwrap_or_default()
    }

    fn add(&self, worker: WorkerId, f: impl FnOnce(&mut WorkerIntake)) {
        f(lock(&self.workers).entry(worker).or_default());
    }
}

/// What [`RemoteIntake::start_local`] did with a key.
enum Started {
    /// The built-in worker refuses it: its lease ended as blocked.
    Refused,
    Fetching,
    /// No room in the pool now.
    Full,
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

fn epoch_of(token: Token) -> u32 {
    (token.0 >> 32) as u32
}

/// The fetch queue the coordinator started from: its own record of keys
/// in flight before the restart, for late results (Q7).
///
/// Kept only when remote workers are allowed at the start; empty
/// otherwise, so a single machine holds nothing. Bounded by the start
/// queue, which the pool caps (`PoolConfig::max_pending`, 200,000 keys),
/// at about 30 bytes a key (the key, its cohort hour, source and
/// strategy: what the restart restored, so nothing is lost by keeping no
/// more). It never grows after the start: each key is removed when its
/// late result is committed, and the whole map is dropped
/// [`LATE_FOR_SECS`] after the start, when no spool can hold a result
/// from before it.
#[derive(Debug, Default)]
pub struct Prior {
    keys: HashMap<[u8; 20], (i32, u8, u8)>,
    until: i64,
    started_at: i64,
}

impl Prior {
    /// `queue`: the fetch queue as the start read it, restored as leases.
    pub fn new(
        queue: impl IntoIterator<Item = (InfoHash, RestoredLease)>,
        started_at: i64,
    ) -> Prior {
        let keys = queue
            .into_iter()
            .filter_map(|(k, l)| {
                Some((
                    k.0,
                    (i32::try_from(l.cohort).ok()?, l.source.get(), l.strategy),
                ))
            })
            .collect();
        Prior {
            keys,
            until: started_at.saturating_add(LATE_FOR_SECS),
            started_at,
        }
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The key's lease as the start restored it (`lib.rs`: a refetch's
    /// discovery is the start's hour).
    fn get(&mut self, key: &InfoHash, now: i64) -> Option<RestoredLease> {
        if now > self.until && !self.keys.is_empty() {
            self.keys = HashMap::new();
        }
        let &(cohort, source, strategy) = self.keys.get(&key.0)?;
        let source = SourceId::new(source)?;
        let cohort = i64::from(cohort);
        let discovered_at = if crate::in_funnel(cohort) {
            cohort * 3600
        } else {
            self.started_at.div_euclid(3600) * 3600
        };
        Some(RestoredLease {
            cohort,
            source,
            sources: 1u64 << source.get(),
            strategy,
            discovered_at,
        })
    }

    /// Takes the key's record: `false` if there was none (already used).
    fn remove(&mut self, key: &InfoHash) -> bool {
        self.keys.remove(&key.0).is_some()
    }
}

/// What the pipeline gives the intake when it starts.
pub struct RemoteParts {
    pub authority: Arc<LeaseAuthority>,
    /// The writer's input, shared with the built-in worker.
    pub writer: crate::stages::ByteSender<Results>,
    /// The built-in worker's pool, for hints a remote worker found.
    pub pool: mpsc::Sender<Discovery>,
    pub rollups: Arc<Rollups>,
    /// This run's first epoch (its start time): a token from below it is
    /// a late result.
    pub epoch: u32,
    pub prior: Prior,
    /// Sources whose every find is private (`finds_private`), as a bitset.
    pub private_sources: u64,
    /// The built-in worker's leases, for parked keys handed to it.
    pub leases: Arc<WorkerLeases>,
    /// The held keys and the content filter, so a parked key the built-in
    /// worker would refuse isn't handed to it (`None`: nothing refused).
    pub refusals: Option<Refusals>,
}

/// What the built-in worker refuses before fetching (`lib.rs`'s intake):
/// tombstoned or quarantined keys, and the filter's blocked hashes.
#[derive(Clone)]
pub struct Refusals {
    pub held: Arc<HeldSet>,
    pub filter: Arc<Handle>,
}

impl std::fmt::Debug for Refusals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Refusals")
            .field("held", &self.held.len())
            .finish_non_exhaustive()
    }
}

impl Refusals {
    fn refuses(&self, key: &InfoHash) -> bool {
        self.held.contains(&key.0) || self.filter.current().blocked_hash(&[key.0]).is_some()
    }
}

impl std::fmt::Debug for RemoteParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteParts")
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// The coordinator's intake: one per pipeline, shared by every cluster
/// server built on it ([`RemoteIntake::sink`]).
pub struct RemoteIntake {
    authority: Arc<LeaseAuthority>,
    /// `None` once the pipeline is stopping, so the writer's input closes.
    writer: RwLock<Option<crate::stages::ByteSender<Results>>>,
    pool: RwLock<Option<mpsc::Sender<Discovery>>>,
    rollups: Arc<Rollups>,
    epoch: u32,
    prior: Mutex<Prior>,
    private_sources: u64,
    leases: Arc<WorkerLeases>,
    refusals: Option<Refusals>,
    /// Writer-queue fill at or past which no new lease is granted.
    high_water: usize,
    admit: Mutex<Admit>,
    /// The server running now, for hints the built-in worker found.
    server: RwLock<Option<(Weak<ClusterServer>, bool)>>,
    /// The coordinator's have-filter, once the pipeline sets it: no lease
    /// is granted until it's filled (X-healthz-cold-start).
    have: OnceLock<Weak<crate::Have>>,
    /// Where a late result's correction is counted with its key's saved
    /// row, once the pipeline sets it.
    books: OnceLock<Arc<Books>>,
    pub stats: Arc<RemoteStats>,
    /// The coordinator's own fetcher for re-verification (WK-13b), once
    /// the pipeline sets it.
    refetch: OnceLock<(Arc<dyn Refetch>, Parses)>,
    /// Where picked results go for their check, while a cluster server
    /// runs re-verification ([`RemoteIntake::start_reverify`]).
    reverify: RwLock<Option<Arc<Offers>>>,
    pub reverify_stats: Arc<ReverifyStats>,
}

impl std::fmt::Debug for RemoteIntake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteIntake")
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the cluster port gives the intake when it opens.
pub struct SinkParts {
    /// The store's dictionaries and `archive_raw`, from the connection the
    /// port opened: built only once workers are allowed, so a single
    /// machine holds no second copy of the dictionaries.
    pub preparer: Mutex<Preparer>,
    pub standing: Arc<dyn Standing>,
    /// The wire keys sealed records open with (WK-8): today's and the
    /// day before's. Empty, nothing opens, and every record is refused.
    pub keys: Arc<WireKeys>,
    pub stored: Arc<dyn StoredKeys>,
    pub clocks: Arc<dyn Clocks>,
    /// `lodestar_network_policy::allows`' `allow_private` for hints.
    pub hints_allow_private: bool,
}

impl SinkParts {
    fn preparer_archive_raw(&self) -> bool {
        lock(&self.preparer).archive_raw()
    }
}

impl std::fmt::Debug for SinkParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SinkParts")
            .field("hints_allow_private", &self.hints_allow_private)
            .finish_non_exhaustive()
    }
}

/// One batch, as decoded and fenced.
#[derive(Debug, Default)]
pub struct Taken {
    /// For the writer.
    pub results: Vec<Results>,
    /// Records in the batch.
    pub records: usize,
    /// Of those, the records judged for what the worker sent: those in
    /// clear, and those the intake rebuilt or refused for their content.
    /// A stale, purged or unopened record (a wire key rotated out), or one
    /// handed to the built-in worker, isn't judged.
    pub judged: usize,
    /// Of the judged, those refused for what the worker sent: in clear, or
    /// for a malformed blob, counts or dictionary.
    pub refused: usize,
}

impl Taken {
    /// Some records were judged, and more than half of them refused.
    pub fn mostly_refused(&self) -> bool {
        self.judged > 0 && self.refused * 2 > self.judged
    }
}

/// [`Taken::judged`] and [`Taken::refused`], as a batch is taken.
#[derive(Debug, Default)]
struct Tally {
    judged: std::cell::Cell<usize>,
    malformed: std::cell::Cell<usize>,
}

impl Tally {
    /// One record judged: rebuilt, or refused for `why`.
    fn judged(&self, outcome: Result<(), Refusal>) {
        self.judged.set(self.judged.get() + 1);
        if outcome.is_err_and(Refusal::is_malformed) {
            self.malformed.set(self.malformed.get() + 1);
        }
    }
}

/// Whether `rec` carries a swarm hash other than its key.
fn second_hash(rec: &ResultRecord) -> bool {
    rec.torrent.swarm_hashes().any(|h| h != rec.key)
}

/// Why a record was refused for its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    UnknownDictionary,
    Blob,
    Counts,
    OtherHashStored,
}

impl Refusal {
    /// The record itself is malformed (its blob, counts or dictionary),
    /// as opposed to the coordinator's own state for its other hash.
    pub fn is_malformed(self) -> bool {
        matches!(
            self,
            Refusal::UnknownDictionary | Refusal::Blob | Refusal::Counts
        )
    }
}

impl RemoteIntake {
    pub fn new(p: RemoteParts) -> RemoteIntake {
        let high_water = p.writer.max_len() * 3 / 4;
        RemoteIntake {
            authority: p.authority,
            writer: RwLock::new(Some(p.writer)),
            pool: RwLock::new(Some(p.pool)),
            rollups: p.rollups,
            epoch: p.epoch,
            prior: Mutex::new(p.prior),
            private_sources: p.private_sources,
            high_water,
            leases: p.leases,
            refusals: p.refusals,
            admit: Mutex::new(Admit::default()),
            server: RwLock::new(None),
            have: OnceLock::new(),
            books: OnceLock::new(),
            stats: Arc::new(RemoteStats::default()),
            refetch: OnceLock::new(),
            reverify: RwLock::new(None),
            reverify_stats: Arc::new(ReverifyStats::default()),
        }
    }

    /// The books of the pipeline's coordinator. Set once, before a server
    /// runs.
    pub(crate) fn set_books(&self, books: Arc<Books>) {
        let _ = self.books.set(books);
    }

    /// The coordinator's own fetcher for re-verification, and the node's
    /// parse pool it parses within. Set once, by the pipeline; unset,
    /// [`start_reverify`](Self::start_reverify) starts nothing.
    pub fn set_refetch(&self, refetch: Arc<dyn Refetch>, parses: Parses) {
        let _ = self.refetch.set((refetch, parses));
    }

    /// Whether results are being offered for re-verification.
    pub fn reverifying(&self) -> bool {
        self.reverify
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Starts re-verifying about one result in the sampler's rate (WK-13b,
    /// [`crate::reverify`]): from now on each picked result goes to a task
    /// that checks it on `store` (its own connection) and sends a failed
    /// check's verdict to `verdicts`. Stops and replaces the last one.
    /// `false`, with nothing started, when the pipeline set no fetcher or
    /// no refusals (the floor) to ask.
    pub fn start_reverify(
        &self,
        store: lodestar_store::Store,
        sampler: Sampler,
        verdicts: Arc<dyn Verdicts>,
        settle: std::time::Duration,
    ) -> bool {
        let Some((refetch, parses)) = self.refetch.get().cloned() else {
            return false;
        };
        // No floor to ask, no checks: a key is never fetched unchecked.
        let Some(refusals) = &self.refusals else {
            return false;
        };
        let (held, filter) = (refusals.held.clone(), refusals.filter.clone());
        let floor: crate::reverify::Floor = Arc::new(move |hashes: &[[u8; 20]]| {
            hashes.iter().any(|h| held.contains(h))
                || filter.current().blocked_hash(hashes).is_some()
        });
        let sampler = Arc::new(sampler);
        let (offers, rx) = Offers::channel(sampler, self.reverify_stats.clone());
        let task = Reverifier {
            parses,
            refetch,
            verdicts,
            floor,
            store,
            stats: self.reverify_stats.clone(),
            settle,
        };
        tokio::spawn(task.run(rx));
        let last = self
            .reverify
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(Arc::new(offers));
        if let Some(last) = last {
            last.stop();
        }
        true
    }

    /// Stops re-verification (the cluster server closed): a check under
    /// way ends, queued ones are dropped, and nothing more is offered
    /// until [`start_reverify`](Self::start_reverify) runs again.
    pub fn stop_reverify(&self) {
        let last = self
            .reverify
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(last) = last {
            last.stop();
        }
    }

    /// Grants no lease until `have` is filled (X-healthz-cold-start): a
    /// worker without a filter of its own would claim and fetch keys that
    /// are already stored. Set once, by the pipeline; unset, grants
    /// aren't held.
    pub fn wait_for_fill(&self, have: &Arc<crate::Have>) {
        let _ = self.have.set(Arc::downgrade(have));
    }

    /// Whether the have-filter, if one is set, is still filling.
    fn filling(&self) -> bool {
        self.have
            .get()
            .and_then(Weak::upgrade)
            .is_some_and(|h| !h.is_filled())
    }

    /// Writer-queue entries waiting now (the built-in worker's included).
    pub fn writer_fill(&self) -> usize {
        self.writer().map_or(0, |w| w.len())
    }

    /// The writer's byte budget is three-quarters used or more (the
    /// built-in worker's results included): new leases wait (§19.5).
    pub fn writer_bytes_high(&self) -> bool {
        self.writer()
            .is_some_and(|w| w.queued_bytes() >= w.cap() / 4 * 3)
    }

    /// Adds one `Counters` payload to the rollups, under [`Admit`]'s
    /// bounds: the fleet's own row and the worker's [`metric::BY_WORKER`]
    /// row, whose dim is `worker`, the authenticated session's. `false` if
    /// it didn't decode (it's answered and dropped all the same).
    pub fn counters(&self, worker: WorkerId, payload: &[u8], offset_ms: i64, now: i64) -> bool {
        let Ok(batch) = CountersBatch::decode(payload) else {
            bump(&self.stats.undecodable);
            return false;
        };
        // What a remote worker found counts under the coordinator's source
        // for it, as its claims do.
        let source = self.authority.remote_source();
        let mut admit = lock(&self.admit);
        for mut c in batch.counters {
            if let (Some(s), metric::REDISCOVERED | metric::DROPPED) = (source, c.metric) {
                c.dim = u32::from(s.get());
            }
            let Some(c) = admit.admit(worker, c, offset_ms, now) else {
                bump(&self.stats.counters_refused);
                continue;
            };
            bump(&self.stats.counters);
            self.rollups
                .add_dim(c.hour * 3600, c.metric, c.dim, c.key, c.value);
            self.rollups.add_dim(
                c.hour * 3600,
                metric::BY_WORKER,
                worker.0,
                metric::by_worker_key(c.metric, c.dim, c.key),
                c.value,
            );
            // Discover's per-worker totals (WK-15), so its page never
            // reads the packed rows above.
            if let Some(key) = crate::marginal::counted_key(c.metric) {
                self.rollups
                    .add_dim(c.hour * 3600, metric::WORKER_LEASES, worker.0, key, c.value);
            }
        }
        true
    }

    /// Remote and waiting leases as fetch-queue rows (§19.3: outstanding
    /// leases are saved with the coordinator's fetch queue). After a
    /// restart a held lease goes back to its holder under its own token
    /// (X-cluster-reconcile-keys), and the built-in worker holds the rest;
    /// a late result for one finds its record (plan Q7).
    pub fn queue_rows(&self) -> Vec<QueuedKey> {
        self.rows(self.authority.outstanding_remote())
    }

    /// [`queue_rows`](Self::queue_rows) for a save that's about to write
    /// them; [`LeaseAuthority::end_save`] says how it went.
    pub fn begin_save(&self) -> Vec<QueuedKey> {
        self.rows(self.authority.begin_save())
    }

    fn rows(&self, leases: Vec<lodestar_cluster::Outstanding>) -> Vec<QueuedKey> {
        leases
            .into_iter()
            .map(|(key, l, held)| QueuedKey {
                info_hash: key,
                source: l.source,
                cohort: l.cohort,
                strategy: l.strategy,
                priority: 0,
                attempts: 0,
                private_source: self.private(l.sources | (1u64 << l.source.get())),
                held: held.map(|(worker, token)| QueueHolder {
                    worker: worker.0,
                    token: token.0,
                }),
            })
            .collect()
    }

    /// While no cluster server runs (workers off, WK-1), keys waiting for a
    /// re-grant go to the built-in worker instead of waiting for a remote
    /// one: not a harvest, with their cohort, sources and privacy kept
    /// (§18.7: a key every source of which is private never reaches public
    /// peer finding). A key the built-in worker refuses (held, or blocked
    /// by the filter) ends its lease as blocked, as the built-in worker's
    /// own intake does, and is never fetched. A key the pool has no room
    /// for goes back to wait.
    pub fn hand_parked(&self, now: i64) {
        let serving = self
            .server
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|(s, _)| s.strong_count() > 0);
        if serving || self.authority.pending() == 0 {
            return;
        }
        let Some(pool) = self.pool() else { return };
        for (_, keys) in self
            .authority
            .regrant_pending(&[WorkerId::LOCAL], PARKED_PER_BEAT, now)
        {
            for (key, token) in keys {
                let Some(lease) = self.authority.current(&key, token) else {
                    continue;
                };
                match self.start_local(&pool, key, token, lease) {
                    Started::Refused => bump(&self.stats.parked_refused),
                    Started::Fetching => bump(&self.stats.parked),
                    Started::Full => {
                        self.authority.requeue(&key, token);
                    }
                }
            }
        }
    }

    /// A key a remote worker found too large, now leased to the built-in
    /// worker under `token`: into its pool, as a parked key is
    /// ([`hand_parked`](Self::hand_parked)), refused first if the built-in
    /// worker refuses it (its lease then ended as blocked). `Full` if the
    /// pool is gone or full: the lease is left for the server to end.
    pub fn take_handed(&self, key: InfoHash, token: Token, lease: Lease) -> LocalIntake {
        let Some(pool) = self.pool() else {
            return LocalIntake::Full;
        };
        match self.start_local(&pool, key, token, lease) {
            Started::Refused => LocalIntake::Refused,
            Started::Fetching => LocalIntake::Fetching,
            Started::Full => LocalIntake::Full,
        }
    }

    /// The built-in worker refuses `key` (held, or blocked by the filter).
    pub fn refuses_local(&self, key: &InfoHash) -> bool {
        self.refusals.as_ref().is_some_and(|r| r.refuses(key))
    }

    /// Starts the built-in worker's fetch of `key`, leased to it under
    /// `token`. A key it refuses (held, or blocked by the filter) ends its
    /// lease as blocked, as its own intake does, and is never fetched.
    fn start_local(
        &self,
        pool: &mpsc::Sender<Discovery>,
        key: InfoHash,
        token: Token,
        lease: Lease,
    ) -> Started {
        if self.refuses_local(&key) {
            // As the server's own check before a hand-back does (a blocked
            // report): the loss is remembered with the recent commits under
            // the lock that ends the lease, so a remote claim whose store
            // check ran before the refusal isn't granted the key.
            self.authority
                .report(WorkerId::LOCAL, &key, token, Some(Loss::Blocked as u8));
            return Started::Refused;
        }
        let mut found = Found::key(key, lease.strategy);
        found.private_source = self.private(lease.sources | (1u64 << lease.source.get()));
        let d = Discovery {
            source: lease.source,
            found,
            at: lease.discovered_at,
            reply: false,
        };
        self.leases.insert(key, token);
        if pool.try_send(d).is_err() {
            self.leases.take(&key);
            return Started::Full;
        }
        Started::Fetching
    }

    fn writer(&self) -> Option<crate::stages::ByteSender<Results>> {
        self.writer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn pool(&self) -> Option<mpsc::Sender<Discovery>> {
        self.pool
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The pipeline is stopping: lets go of the writer's and the pool's
    /// inputs, so they close when the built-in worker's do, and stops
    /// re-verification. Anything still arriving is refused (and stays in
    /// the worker's spool).
    pub fn close(&self) {
        *self.writer.write().unwrap_or_else(PoisonError::into_inner) = None;
        *self.pool.write().unwrap_or_else(PoisonError::into_inner) = None;
        self.stop_reverify();
    }

    /// Keys of the start's fetch queue still kept for late results (0 with
    /// workers off at the start, or 25 h after it).
    pub fn late_records(&self) -> usize {
        let mut prior = lock(&self.prior);
        let _ = prior.get(&InfoHash([0; 20]), crate::unix_now());
        prior.len()
    }

    /// Whether every source of a key is a private one (§18.7).
    fn private(&self, sources: u64) -> bool {
        self.private_sources != 0 && sources & !self.private_sources == 0
    }

    /// Takes one `Results` payload from `worker`: decodes it, fences every
    /// record and rebuilds the survivors. Blocking (decompression and, for
    /// late results, store reads). `None` if it didn't decode.
    pub fn take(
        &self,
        worker: WorkerId,
        payload: &[u8],
        parts: &SinkParts,
        now: i64,
    ) -> Option<Taken> {
        let Ok((clear, sealed)) = ResultsBatch::decode_with(payload) else {
            bump(&self.stats.undecodable);
            return None;
        };
        bump(&self.stats.batches);
        let n = (clear.records.len() + sealed.len()) as u64;
        // Every remote record is sealed (WK-8): only the built-in worker,
        // which never comes here, sends one in clear. One in clear is
        // refused and counted, a signal for WK-13; one that doesn't open
        // (an unknown or old key, a seal that fails under this session's
        // worker id, or an inside that isn't the clear header's record)
        // is refused alone and counted, never logged. Either ends its
        // lease once, as any refused record does, if the sender holds it.
        let tally = Tally::default();
        // A token the sender doesn't hold ends nothing (`report` checks).
        let refuse = |key: &InfoHash, token: Token, count: &AtomicU64| {
            bump(count);
            self.authority
                .report(worker, key, token, Some(Loss::Invalid as u8));
        };
        for rec in &clear.records {
            tally.judged(Err(Refusal::Blob));
            refuse(&rec.key, rec.token, &self.stats.clear);
        }
        drop(clear);
        // Each seal is dropped as it's opened: its ciphertext isn't kept
        // beside its plaintext.
        let mut records = Vec::with_capacity(sealed.len());
        for s in sealed {
            match parts.keys.open(&s, worker) {
                Ok(rec) => records.push(rec),
                Err(_) => refuse(&s.key, s.token, &self.stats.unopened),
            }
        }
        let offset = parts.clocks.offset_ms(worker);
        let purge = parts.standing.last_purge(worker);
        let mut budget = Budget {
            bytes: BATCH_BLOBS,
            components: BATCH_COMPONENTS,
            path_bytes: BATCH_PATH_BYTES,
        };
        let mut out = Taken::default();
        // Refused whatever the epoch (plan Q7, WK-11): a quarantined,
        // revoked or purged worker's replayed spool is no more welcome in
        // this run than in a later one.
        let refused = parts.standing.refuses_late(worker);
        for rec in records {
            let fetched_at = corrected(rec.metadata_at, offset);
            // A lease restored across the restart keeps its earlier epoch's
            // token (X-cluster-reconcile-keys): one the sender holds now
            // isn't late.
            let late = epoch_of(rec.token) < self.epoch
                && self.authority.held(worker, &rec.key, rec.token).is_none();
            if refused {
                bump(&self.stats.late_refused);
                // One of this run still under its lease goes back to wait
                // for a re-grant (its cohort kept, no loss counted), so the
                // key isn't stranded with a worker that's been refused.
                if !late && self.authority.held(worker, &rec.key, rec.token).is_some() {
                    self.authority.requeue_back(&rec.key, rec.token);
                }
                continue;
            }
            if late {
                if let Some(r) = self.late(
                    worker,
                    rec,
                    fetched_at,
                    purge,
                    parts,
                    &mut budget,
                    &tally,
                    now,
                ) {
                    out.results.push(r);
                }
                continue;
            }
            let Some(lease) = self.authority.held(worker, &rec.key, rec.token) else {
                bump(&self.stats.stale);
                continue;
            };
            // Before the worker's last purge, by the coordinator's own time
            // for the lease (its discovery, clamped to the claim's clock),
            // never a time the worker chose.
            if purged(purge, lease.discovered_at) {
                bump(&self.stats.purged);
                // Ends once, so the key isn't stranded once the worker
                // forgets it.
                self.authority
                    .report(worker, &rec.key, rec.token, Some(Loss::Invalid as u8));
                continue;
            }
            // A record that carries a swarm hash other than its key (a
            // hybrid, found by either of its hashes): the built-in worker
            // fetches the key itself, and the record isn't stored.
            if second_hash(&rec) {
                self.hand_local(worker, rec.key, rec.token, now);
                continue;
            }
            let (key, token) = (rec.key, rec.token);
            let rebuilt = self.rebuild(worker, rec, &lease, fetched_at, parts, &mut budget, now);
            tally.judged(rebuilt.as_ref().map(|_| ()).map_err(|why| *why));
            match rebuilt {
                Ok(r) => {
                    bump(&self.stats.committed);
                    out.results.push(r);
                }
                Err(_) => {
                    bump(&self.stats.refused);
                    // Ends once: the lease is the sender's, under `token`.
                    self.authority
                        .report(worker, &key, token, Some(Loss::Invalid as u8));
                }
            }
        }
        out.records = usize::try_from(n).unwrap_or(usize::MAX);
        out.judged = tally.judged.get();
        out.refused = tally.malformed.get();
        self.offer(worker, &out.results, now);
        // Counted once each has its outcome, so a reader of the counters
        // sees every record's outcome with its count.
        // Release: a reader that sees the count sees every outcome above.
        self.stats.records.fetch_add(n, Ordering::Release);
        Some(out)
    }

    /// Counts `worker`'s results that it marked private (BEP 27) in
    /// Insights, so an admin can see a worker that marks everything
    /// private (WK-13b: such rows are never re-verified), and offers each
    /// result for re-verification.
    fn offer(&self, worker: WorkerId, results: &[Results], now: i64) {
        let private = results
            .iter()
            .filter(|r| r.torrent.flags & flags::PRIVATE != 0)
            .count();
        if private > 0 {
            self.rollups.add_dim(
                now,
                metric::WORKER_LEASES,
                worker.0,
                crate::marginal::key::CLAIMED_PRIVATE,
                private as i64,
            );
        }
        let offers = self
            .reverify
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(offers) = offers {
            for r in results {
                offers.offer(
                    r.key,
                    r.token,
                    worker,
                    &r.torrent,
                    &r.files,
                    r.private_source,
                );
            }
        }
    }

    /// A record from `worker` that carries a swarm hash other than its key:
    /// its lease goes to the built-in worker, which fetches the key itself
    /// ([`LeaseAuthority::hand_swarm_to_local`]: its cohort kept, no loss
    /// counted, and no remote worker is granted the key while the built-in
    /// worker holds it). A key handed back once already, or past the
    /// worker's allowance for these, ends as evicted.
    fn hand_local(&self, worker: WorkerId, key: InfoHash, token: Token, now: i64) {
        bump(&self.stats.not_primary);
        self.stats.add(worker, |c| c.not_primary += 1);
        let handed =
            self.authority
                .hand_swarm_to_local(worker, &key, token, now, Loss::Evicted as u8);
        match handed {
            HandBack::Handed(local, lease) => match self.take_handed(key, local, lease) {
                LocalIntake::Fetching => bump(&self.stats.handed_local),
                // Ended as blocked by the built-in worker's refusal.
                LocalIntake::Refused => bump(&self.stats.handed_refused),
                // No room in its pool: the key waits for a re-grant.
                LocalIntake::Full => {
                    self.authority.requeue(&key, local);
                    bump(&self.stats.handed_full);
                }
            },
            HandBack::Lost(_) => bump(&self.stats.handed_lost),
            HandBack::Stale => bump(&self.stats.stale),
        }
    }

    /// A late result (Q7): committed under the coordinator's own record of
    /// the key, only when it's neither stored nor in flight now.
    #[allow(clippy::too_many_arguments)]
    fn late(
        &self,
        worker: WorkerId,
        rec: ResultRecord,
        fetched_at: i64,
        purge: Option<i64>,
        parts: &SinkParts,
        budget: &mut Budget,
        tally: &Tally,
        now: i64,
    ) -> Option<Results> {
        let key = rec.key;
        // No lease to hand to the built-in worker: a record that carries a
        // swarm hash other than its key waits for rediscovery.
        if second_hash(&rec) {
            bump(&self.stats.not_primary);
            self.stats.add(worker, |c| c.not_primary += 1);
            bump(&self.stats.stale);
            return None;
        }
        let Some(record) = lock(&self.prior).get(&key, now) else {
            // No record of ours: nothing to attribute it to.
            bump(&self.stats.stale);
            return None;
        };
        // Discovered (by our own record) before the worker's last purge.
        if purged(purge, record.discovered_at) {
            bump(&self.stats.purged);
            return None;
        }
        // A key that isn't granted to this worker isn't taken from it here
        // either.
        if parts.stored.excludes(worker, &key) {
            bump(&self.stats.stale);
            return None;
        }
        // Taken before the store check, so the lease below knows whether
        // every commit since is still remembered.
        let checked_at = self.authority.commit_seq();
        if self.authority.in_flight(&key) || parts.stored.stored(&[key])[0] {
            bump(&self.stats.stale);
            return None;
        }
        let lease = Lease {
            holder: worker,
            token: Token(0),
            cohort: record.cohort,
            source: record.source,
            sources: record.sources,
            strategy: record.strategy,
            discovered_at: record.discovered_at,
            // A late result's key isn't anyone's find (WK-15).
            finder: None,
        };
        // Its record is used up here, before the costly rebuild, and taking
        // it is the check: of any number of copies, however they arrive,
        // one finds the record; the rest are stale and never rebuilt.
        // Rebuilt before any lease exists, so a refusal counts nothing.
        if !lock(&self.prior).remove(&key) {
            bump(&self.stats.stale);
            return None;
        }
        let rebuilt = self.rebuild(worker, rec, &lease, fetched_at, parts, budget, now);
        tally.judged(rebuilt.as_ref().map(|_| ()).map_err(|why| *why));
        let Ok(mut r) = rebuilt else {
            bump(&self.stats.refused);
            return None;
        };
        // Not a harvest. Leased only if it's still neither held nor waiting,
        // in one step under the authority's lock: a claim, an expiry or
        // another feed in between makes this record stale, never a second
        // lease or a second correction.
        // Its first lease ended with a terminal outcome (it isn't stored or
        // in flight), and this one will end with another: one correction
        // beside them keeps harvested = Σ terminal − late + in flight.
        let leased = self.books.get_or_init(Arc::default).late(
            &key,
            &record,
            || {
                self.authority
                    .restore_if_free(worker, key, record, now, checked_at)
            },
            || {
                self.rollups.add(
                    record.cohort * 3600,
                    metric::LATE_RESULTS,
                    record.source,
                    0,
                    1,
                );
            },
        );
        let Some(token) = leased else {
            bump(&self.stats.stale);
            return None;
        };
        r.token = token;
        bump(&self.stats.late);
        bump(&self.stats.committed);
        Some(r)
    }

    /// The record as the coordinator rebuilds it (module docs).
    #[allow(clippy::too_many_arguments)]
    fn rebuild(
        &self,
        worker: WorkerId,
        rec: ResultRecord,
        lease: &Lease,
        fetched_at: i64,
        parts: &SinkParts,
        budget: &mut Budget,
        now: i64,
    ) -> Result<Results, Refusal> {
        let mut torrent = rec.torrent;
        let (files, derived) = {
            let preparer = lock(&parts.preparer);
            if let Some(id) = torrent.files.dict_id
                && !preparer.has_dict(id)
            {
                return Err(Refusal::UnknownDictionary);
            }
            let own = usize::try_from(torrent.info_size)
                .unwrap_or(usize::MAX)
                .saturating_add(BLOB_SLACK)
                .min(MAX_BLOB);
            let cap = own.min(budget.bytes);
            // A refused blob may have taken its whole cap: charged as such,
            // so a batch of bombs costs the budget, not 1,024 caps. Its
            // shape is read before any path is built. Directory paths are
            // copied into each child's, which the info dict doesn't spell
            // out: an honest deep tree can outweigh it, so a record's paths
            // are bounded by the largest dict (`MAX_BLOB`, 16 MiB) and the
            // batch's rest.
            let paths = budget.path_bytes.min(MAX_BLOB as u64);
            let measured = preparer.measure_files(&torrent.files, cap, budget.components, paths);
            let (raw, shape) = match measured {
                Ok(m) => m,
                Err(e) => {
                    budget.bytes = budget.bytes.saturating_sub(cap);
                    // Over what the batch has left: refused before decoding.
                    let over = match &e {
                        lodestar_store::Error::Corrupt(why) => *why == lodestar_store::OVER_BUDGET,
                        // Over a cap the batch's remaining bytes set. A bomb
                        // over its own cap too is counted here then: only
                        // this statistic, never what's refused.
                        lodestar_store::Error::Compression(io) => {
                            io.kind() == std::io::ErrorKind::InvalidData && cap < own
                        }
                        _ => false,
                    };
                    if over {
                        bump(&self.stats.over_budget);
                    }
                    return Err(Refusal::Blob);
                }
            };
            // Charged in full once the shape passes, whether or not the
            // decode then succeeds: the shape's counts are at least what
            // decoding builds.
            budget.bytes = budget.bytes.saturating_sub(raw.len());
            budget.components = budget.components.saturating_sub(shape.components);
            budget.path_bytes = budget.path_bytes.saturating_sub(shape.path_bytes);
            let tree = lodestar_store::filetree::decode(&raw).map_err(|_| Refusal::Blob)?;
            drop(raw);
            let derived = derived_flags(&tree.files);
            let infos = crate::enrich::file_infos(
                &tree.files,
                tree.encoding,
                lodestar_store::hold_sig::layout(torrent.piece_len, torrent.flags),
            );
            // The tree goes here: only the file list is kept.
            drop(tree);
            (infos, derived)
        };
        // The store counts size and files over every file not flagged as
        // padding (`Store::prepare`): compared the same way.
        let content = files.iter().filter(|f| !f.claims_padding);
        let size = content
            .clone()
            .try_fold(0u64, |s, f| s.checked_add(f.size))
            .ok_or(Refusal::Counts)?;
        if size != torrent.size || content.count() as u64 != torrent.file_count {
            return Err(Refusal::Counts);
        }
        check_pieces(&torrent, &files)?;
        // The file-list flags are rebuilt, never taken as sent.
        if !derived.single_file && torrent.flags & flags::SINGLE_FILE != 0 {
            return Err(Refusal::Counts);
        }
        torrent.flags = (torrent.flags & !(flags::PADDING | flags::SYMLINKS)) | derived.bits;
        // `PRIVATE` is the worker's word: every privacy gate treats the row
        // as private until WK-13 re-verifies it (fail closed).
        torrent.flags |= flags::REMOTE_UNVERIFIED;
        // A hybrid's other hash is the worker's word: a record that would
        // merge into another stored torrent through it is refused.
        let other: Vec<InfoHash> = torrent.swarm_hashes().filter(|h| *h != rec.key).collect();
        if !other.is_empty() && parts.stored.stored(&other).iter().any(|s| *s) {
            return Err(Refusal::OtherHashStored);
        }
        if !parts.preparer_archive_raw() {
            torrent.raw = None;
        }
        // Content safety: the coordinator's own enrichment, never the
        // worker's bytes (search reads `Enriched::data`).
        let (enriched, class) = crate::enrich::enrich_infos(&torrent.name, &files);
        torrent.enrichment = Some(enriched);
        let sources = lease.sources | (1u64 << lease.source.get());
        let private_source = self.private(sources);
        Ok(Results {
            key: rec.key,
            token: lease.token,
            worker,
            torrent,
            sources,
            metadata_at: fetched_at.clamp(lease.discovered_at.min(now), now),
            files,
            class,
            // Judged again at commit, as every remote result is.
            verdict: Verdict::default(),
            version: 0,
            trail: Trail::default(),
            fix: None,
            private_source,
            source_adult: false,
        })
    }

    /// Hints the built-in worker found for a key a remote worker holds:
    /// relayed to it in memory, through the server running now.
    pub fn relay_local(&self, key: InfoHash, token: Token, peers: &[SocketAddr]) -> bool {
        let server = self
            .server
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|(s, private)| s.upgrade().map(|s| (s, *private)));
        let Some((server, allow_private)) = server else {
            return false;
        };
        let hints = self.allowed(peers, allow_private);
        if hints.is_empty() {
            return false;
        }
        let sent = server.relay_hints(key, token, hints);
        if sent {
            bump(&self.stats.hints);
        }
        sent
    }

    fn allowed(&self, peers: &[SocketAddr], allow_private: bool) -> Vec<SocketAddr> {
        let kept: Vec<SocketAddr> = peers
            .iter()
            .copied()
            .filter(|a| lodestar_network_policy::allows(*a, allow_private))
            .collect();
        let dropped = (peers.len() - kept.len()) as u64;
        self.stats
            .hints_dropped
            .fetch_add(dropped, Ordering::Relaxed);
        kept
    }

    /// The sink and admission hook for a cluster server about to be built
    /// on this pipeline. Spawns the task that feeds the writer; it ends
    /// when the server (and so the sink) is dropped.
    pub fn sink(self: &Arc<Self>, parts: SinkParts) -> Arc<RemoteSink> {
        let inbox = Arc::new(Inbox::default());
        let parts = Arc::new(parts);
        tokio::spawn(feed(Arc::clone(self), Arc::clone(&parts), inbox.clone()));
        Arc::new(RemoteSink {
            intake: Arc::clone(self),
            parts,
            inbox,
        })
    }

    /// The server now serving, for [`relay_local`](Self::relay_local).
    pub fn serving(&self, server: Option<&Arc<ClusterServer>>, hints_allow_private: bool) {
        *self.server.write().unwrap_or_else(PoisonError::into_inner) =
            server.map(|s| (Arc::downgrade(s), hints_allow_private));
    }
}

/// Whether a lease discovered at `at` (the coordinator's own time) comes
/// from before the worker's last purge, allowing for the skew a claim may
/// carry.
fn purged(purge: Option<i64>, at: i64) -> bool {
    purge.is_some_and(|p| at <= p.saturating_add(SKEW_SECS))
}

/// The file-list flags as `Preparer` derives them, from the decoded list.
struct Derived {
    bits: i64,
    /// The list can be a single-file torrent's (one file whose path is a
    /// single name), as `SINGLE_FILE` needs.
    single_file: bool,
}

fn derived_flags(files: &[lodestar_metainfo::File]) -> Derived {
    let mut bits = 0;
    if files.iter().any(lodestar_metainfo::File::is_padding) {
        bits |= flags::PADDING;
    }
    if files
        .iter()
        .any(|f| f.attrs.contains(lodestar_metainfo::FileAttrs::SYMLINK))
    {
        bits |= flags::SYMLINKS;
    }
    Derived {
        bits,
        single_file: files.len() == 1 && files[0].path.len() == 1,
    }
}

/// `piece_len` as metainfo accepts it, and `piece_count` as it follows
/// from it and the file list: exactly for v2 (per file), and for v1 unless
/// metainfo flagged a mismatch in the dict (`WARNINGS`), as it keeps the
/// dict's own count then.
fn check_pieces(
    t: &lodestar_store::Prepared,
    files: &[lodestar_classify::FileInfo],
) -> Result<(), Refusal> {
    let v2 = t.flags & flags::V2 != 0;
    let hybrid = t.flags & flags::HYBRID != 0;
    if t.piece_len == 0 || (v2 && (t.piece_len < 16 << 10 || !t.piece_len.is_power_of_two())) {
        return Err(Refusal::Counts);
    }
    let expected = if v2 && !hybrid {
        files
            .iter()
            .filter(|f| !f.padding)
            .map(|f| f.size.div_ceil(t.piece_len))
            .try_fold(0u64, u64::checked_add)
    } else {
        files
            .iter()
            .try_fold(0u64, |s, f| s.checked_add(f.size))
            .map(|all| all.div_ceil(t.piece_len))
    }
    .ok_or(Refusal::Counts)?;
    if t.piece_count != expected && (t.flags & flags::WARNINGS == 0 || v2 && !hybrid) {
        return Err(Refusal::Counts);
    }
    Ok(())
}

/// A worker's timestamp on the coordinator's clock (§19.3).
fn corrected(at: i64, offset_ms: i64) -> i64 {
    at.saturating_sub(offset_ms.div_euclid(1000))
}

/// The batches waiting in front of the writer: a queue per worker, and
/// the order the workers take their turns in.
#[derive(Debug, Default)]
struct Inbox {
    state: Mutex<InboxState>,
    /// A batch was queued, or the sink was dropped.
    wake: Notify,
}

#[derive(Debug, Default)]
struct InboxState {
    by_worker: HashMap<WorkerId, VecDeque<Payload>>,
    /// Each worker with a batch waiting, once, next turn first.
    turns: VecDeque<WorkerId>,
    total: usize,
    /// Set once the sink is dropped: what's queued drains, then the feed
    /// ends.
    closed: bool,
    /// Each worker's invalid batches in its current window. An entry goes
    /// once its window and any slowdown have passed.
    rates: HashMap<WorkerId, Rate>,
}

/// One worker's invalid batches ([`INVALID_RATE`]).
#[derive(Debug, Clone, Copy)]
struct Rate {
    since: Instant,
    invalid: u32,
    slowed_until: Option<Instant>,
}

impl InboxState {
    fn slowed(&self, worker: WorkerId, now: Instant) -> bool {
        self.rates
            .get(&worker)
            .and_then(|r| r.slowed_until)
            .is_some_and(|until| now < until)
    }

    fn queued(&self, worker: WorkerId) -> usize {
        self.by_worker.get(&worker).map_or(0, VecDeque::len)
    }

    /// `worker`'s share of the queue at `now`.
    fn share(&self, worker: WorkerId, now: Instant) -> usize {
        if self.slowed(worker, now) {
            1
        } else {
            INTAKE_SHARE
        }
    }

    /// Whether `worker`'s share is full (or it's slowed): no new lease.
    fn holds(&self, worker: WorkerId, now: Instant) -> bool {
        self.slowed(worker, now) || self.queued(worker) >= self.share(worker, now)
    }

    /// Queues `batch` from `worker`: `false`, with nothing queued, past its
    /// share, when the whole queue is full and it has one waiting, or when
    /// the reserve is spent too.
    fn push(&mut self, worker: WorkerId, batch: Payload, now: Instant) -> bool {
        let mine = self.queued(worker);
        if mine >= self.share(worker, now)
            || (mine > 0 && self.total >= INTAKE_QUEUE)
            || self.total >= INTAKE_QUEUE + INTAKE_RESERVE
        {
            return false;
        }
        if mine == 0 {
            self.turns.push_back(worker);
        }
        self.by_worker.entry(worker).or_default().push_back(batch);
        self.total += 1;
        true
    }

    /// The next worker's next batch; that worker's turn goes to the back.
    fn pop(&mut self) -> Option<(WorkerId, Payload)> {
        let worker = self.turns.pop_front()?;
        let queue = self.by_worker.get_mut(&worker)?;
        let batch = queue.pop_front()?;
        self.total -= 1;
        if queue.is_empty() {
            self.by_worker.remove(&worker);
        } else {
            self.turns.push_back(worker);
        }
        Some((worker, batch))
    }

    /// Counts an invalid batch from `worker`: `true` when it slows the
    /// worker ([`INVALID_RATE`]).
    fn invalid(&mut self, worker: WorkerId, now: Instant) -> bool {
        self.rates.retain(|_, r| {
            now.duration_since(r.since) < INVALID_WINDOW || r.slowed_until.is_some_and(|u| now < u)
        });
        let r = self.rates.entry(worker).or_insert(Rate {
            since: now,
            invalid: 0,
            slowed_until: None,
        });
        if now.duration_since(r.since) >= INVALID_WINDOW {
            r.since = now;
            r.invalid = 0;
        }
        r.invalid += 1;
        if r.invalid > INVALID_RATE {
            r.since = now;
            r.invalid = 0;
            r.slowed_until = Some(now + SLOWED_FOR);
            return true;
        }
        false
    }
}

impl Inbox {
    fn state(&self) -> std::sync::MutexGuard<'_, InboxState> {
        lock(&self.state)
    }

    /// The next batch, workers in turn; `None` once the sink is dropped
    /// and the queue is empty.
    async fn next(&self) -> Option<(WorkerId, Payload)> {
        loop {
            {
                let mut s = self.state();
                if let Some(next) = s.pop() {
                    return Some(next);
                }
                if s.closed {
                    return None;
                }
            }
            // One reader: a wake ahead of this wait is kept as its permit.
            self.wake.notified().await;
        }
    }
}

/// Takes batches off the queue a worker at a time, in turn, and hands
/// their records to the writer (waiting on it: the queue then fills, and
/// new batches wait in their workers' spools).
async fn feed(intake: Arc<RemoteIntake>, parts: Arc<SinkParts>, inbox: Arc<Inbox>) {
    while let Some((worker, payload)) = inbox.next().await {
        let (i, p) = (Arc::clone(&intake), Arc::clone(&parts));
        let taken = tokio::task::spawn_blocking(move || {
            i.take(worker, &payload.bytes, &p, crate::unix_now())
        })
        .await;
        let invalid = match &taken {
            Ok(Some(t)) => t.mostly_refused(),
            Ok(None) => true,
            Err(_) => false,
        };
        if invalid {
            bump(&intake.stats.invalid_batches);
            let slowed = inbox.state().invalid(worker, Instant::now());
            if slowed {
                bump(&intake.stats.slowed);
            }
            intake.stats.add(worker, |c| {
                c.invalid_batches += 1;
                c.slowed += u64::from(slowed);
            });
        }
        // `take` doesn't panic on any input; were it to, that batch's leases
        // would last while the worker heartbeats, as an undecodable one's do.
        let Ok(Some(taken)) = taken else { continue };
        // Stopping: what's taken isn't committed, and its leases (and a late
        // result's correction) are left as a crash would leave them.
        let Some(writer) = intake.writer() else {
            return;
        };
        // The whole batch counts from here, before any of it waits on the
        // writer's queue: one charge, clamped to the budget, so a batch
        // larger than the budget waits for it to empty and then passes.
        // Its last results take their parts first, so what's charged is
        // given back only as the end of the batch is written.
        let weights: Vec<usize> = taken
            .results
            .iter()
            .map(crate::stages::Weigh::weigh)
            .collect();
        let Ok(mut charge) = writer.charge(weights.iter().sum()).await else {
            return;
        };
        let mut parts: Vec<_> = weights.iter().rev().map(|&n| charge.take(n)).collect();
        parts.reverse();
        for ((r, n), part) in taken.results.into_iter().zip(weights).zip(parts) {
            if writer.send_charged(r, part, n).await.is_err() {
                return;
            }
        }
    }
}

/// The cluster server's [`InboundSink`] and [`GrantAdmission`].
pub struct RemoteSink {
    intake: Arc<RemoteIntake>,
    parts: Arc<SinkParts>,
    inbox: Arc<Inbox>,
}

impl Drop for RemoteSink {
    fn drop(&mut self) {
        self.inbox.state().closed = true;
        self.inbox.wake.notify_one();
    }
}

impl std::fmt::Debug for RemoteSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteSink").finish_non_exhaustive()
    }
}

impl RemoteSink {
    /// Batches waiting for the writer.
    pub fn queued(&self) -> usize {
        self.inbox.state().total
    }

    /// `worker`'s batches waiting for the writer.
    pub fn queued_from(&self, worker: WorkerId) -> usize {
        self.inbox.state().queued(worker)
    }
}

impl GrantAdmission for RemoteSink {
    /// No new lease while the writer is past its high-water mark (§19.5):
    /// workers harvest less, and nothing piles up. None for a worker whose
    /// share of the intake's queue is full, or that's slowed for invalid
    /// batches. Nor while the have-filter fills at start, as the built-in
    /// worker's intake waits for it (X-healthz-cold-start). Keys already
    /// held aren't asked about, and late results never come through a
    /// grant.
    fn admit(&self, worker: WorkerId, wanted: usize) -> usize {
        let fleet = self.intake.filling()
            || self.intake.writer_fill() >= self.intake.high_water
            || self.intake.writer_bytes_high();
        let own = !fleet && self.inbox.state().holds(worker, Instant::now());
        if fleet || own {
            self.intake
                .stats
                .held_back
                .fetch_add(wanted as u64, Ordering::Relaxed);
            if own {
                self.intake
                    .stats
                    .add(worker, |c| c.held_back += wanted as u64);
            }
            0
        } else {
            wanted
        }
    }
}

impl InboundSink for RemoteSink {
    fn results(&self, worker: WorkerId, batch: Payload) -> bool {
        let queued = self.inbox.state().push(worker, batch, Instant::now());
        if queued {
            self.inbox.wake.notify_one();
        } else {
            // Its share, or the queue with one of its batches waiting (or
            // the reserve), is full: "send it again later". Refusing keeps
            // the batch in the worker's spool.
            bump(&self.intake.stats.backpressure);
            self.intake.stats.add(worker, |c| c.backpressure += 1);
        }
        queued
    }

    fn counters(&self, worker: WorkerId, batch: Payload) -> bool {
        // A quarantined or purged worker's counts are refused as its
        // results are (WK-13): its harvest would read in Insights again.
        if self.parts.standing.refuses_late(worker) {
            bump(&self.intake.stats.counters_refused);
            return true;
        }
        let offset = self.parts.clocks.offset_ms(worker);
        self.intake
            .counters(worker, &batch.bytes, offset, crate::unix_now());
        // Answered even when refused or undecodable: nothing in it is kept
        // for later, so the worker's spool can let it go.
        true
    }

    /// The server ended their leases (losses) or kept them (`Fetched`,
    /// which the commit ends); nothing is stored for them here.
    fn outcomes(&self, _worker: WorkerId, _accepted: Vec<(InfoHash, Lease, Outcome)>) {}

    /// A key a remote worker found too large: the built-in worker fetches
    /// it ([`RemoteIntake::take_handed`]).
    fn handed_back(&self, key: InfoHash, token: Token, lease: Lease) -> LocalIntake {
        self.intake.take_handed(key, token, lease)
    }

    /// Held, or blocked by the filter: the built-in worker's own refusals.
    fn refuses_local(&self, key: &InfoHash) -> bool {
        self.intake.refuses_local(key)
    }

    /// Quarantined or purged (WK-13): it keeps no lease restored for it
    /// across a restart (X-cluster-reconcile-keys).
    fn refuses_worker(&self, worker: WorkerId) -> bool {
        self.parts.standing.refuses_late(worker)
    }

    /// Hints for keys the built-in worker holds: into its pool as a reply,
    /// so they're merged into a queued key and never admit one.
    fn local_hints(&self, hints: Vec<HintItem>) {
        for item in hints {
            let key = InfoHash(item.key);
            let Some(lease) = self.intake.authority.current(&key, Token(item.token)) else {
                continue;
            };
            if lease.holder != WorkerId::LOCAL {
                continue;
            }
            let peers = self
                .intake
                .allowed(&item.hints, self.parts.hints_allow_private);
            if peers.is_empty() {
                continue;
            }
            let mut found = Found::key(key, lease.strategy);
            found.peers = peers;
            // A reply only adds peers to the pool's entry. Merged, its flag
            // can only make the entry public (`private &= private_source`,
            // `pool.rs`), so it's set: a worker's hints never make a
            // private key public (§18.7).
            found.private_source = true;
            let d = Discovery {
                source: lease.source,
                found,
                at: crate::unix_now(),
                reply: true,
            };
            if self.intake.pool().is_some_and(|p| p.try_send(d).is_ok()) {
                bump(&self.intake.stats.hints);
            }
        }
    }
}

/// The private-sources bitset from sources' manifests.
pub fn private_sources<'a>(sources: impl IntoIterator<Item = (SourceId, bool)> + 'a) -> u64 {
    sources
        .into_iter()
        .filter(|(_, private)| *private)
        .fold(0, |m, (id, _)| m | (1u64 << id.get()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_name_their_epoch() {
        assert_eq!(epoch_of(Token((7u64 << 32) | 9)), 7);
    }

    #[test]
    fn timestamps_are_corrected_by_the_offset() {
        // The worker's clock is 90 s ahead.
        assert_eq!(corrected(1_000, 90_000), 910);
        assert_eq!(corrected(1_000, -1_500), 1_002);
        assert_eq!(corrected(i64::MIN, 1), i64::MIN);
    }

    #[test]
    fn the_start_queue_is_kept_only_while_a_spool_can_hold_a_result() {
        let key = InfoHash([1; 20]);
        let lease = RestoredLease {
            cohort: 5,
            source: SourceId::new(1).unwrap(),
            sources: 2,
            strategy: 4,
            discovered_at: 18_000,
        };
        let mut p = Prior::new([(key, lease)], 100);
        // What the start restored: the cohort's hour, its one source.
        assert_eq!(p.get(&key, 100 + LATE_FOR_SECS), Some(lease));
        assert_eq!(p.len(), 1);
        // 25 h after the start, on the clock it's given: gone, all of it.
        assert_eq!(p.get(&key, 101 + LATE_FOR_SECS), None);
        assert!(p.is_empty());
        assert_eq!(LATE_FOR_SECS, 25 * 3600);
    }

    fn junk() -> Payload {
        Payload {
            batch: 1,
            bytes: vec![1],
        }
    }

    /// Invalid batches spread over more than the window never slow a
    /// worker; more than the rate within it slows it for `SLOWED_FOR`,
    /// with a share of one batch, after which its share and grants return.
    #[test]
    fn a_slowdown_ends_and_the_window_resets() {
        let w = WorkerId(3);
        let t0 = Instant::now();
        let mut s = InboxState::default();
        for i in 0..3 * INVALID_RATE {
            let at = t0 + INVALID_WINDOW / INVALID_RATE * i;
            assert!(!s.invalid(w, at), "{i}");
        }
        let t1 = t0 + INVALID_WINDOW * 4;
        for _ in 0..INVALID_RATE {
            assert!(!s.invalid(w, t1));
        }
        assert!(s.invalid(w, t1));
        assert!(s.holds(w, t1));
        assert_eq!(s.share(w, t1), 1);
        assert!(s.push(w, junk(), t1));
        assert!(!s.push(w, junk(), t1));
        let after = t1 + SLOWED_FOR;
        assert!(!s.slowed(w, after));
        assert_eq!(s.share(w, after), INTAKE_SHARE);
        assert!(!s.holds(w, after));
        for _ in 1..INTAKE_SHARE {
            assert!(s.push(w, junk(), after));
        }
        assert!(s.holds(w, after));
        // Another worker's entry goes once its window has passed.
        let v = WorkerId(4);
        assert!(!s.invalid(v, after));
        assert!(!s.invalid(v, after + INVALID_WINDOW));
        assert!(!s.rates.contains_key(&w));
    }

    /// The queue holds at most `INTAKE_QUEUE` plus `INTAKE_RESERVE`
    /// batches, however many workers send.
    #[test]
    fn the_intake_queue_has_a_ceiling() {
        let now = Instant::now();
        let mut s = InboxState::default();
        let mut taken = 0;
        for w in 0..1_000 {
            for _ in 0..INTAKE_SHARE {
                if s.push(WorkerId(w), junk(), now) {
                    taken += 1;
                }
            }
        }
        assert_eq!(taken, INTAKE_QUEUE + INTAKE_RESERVE);
        assert_eq!(s.total, taken);
        // Taken a worker at a time, in turn.
        let first: Vec<u32> = (0..3).map(|_| s.pop().unwrap().0.0).collect();
        assert_eq!(first, vec![0, 1, 2]);
    }

    /// A batch is mostly refused by the records judged for what the worker
    /// sent: records that were never judged (stale, unopened, handed on)
    /// neither dilute it nor count.
    #[test]
    fn a_batch_is_mostly_refused_by_its_judged_records() {
        let taken = |records, judged, refused| Taken {
            results: Vec::new(),
            records,
            judged,
            refused,
        };
        assert!(taken(100, 2, 2).mostly_refused());
        assert!(!taken(100, 2, 1).mostly_refused());
        assert!(!taken(100, 0, 0).mostly_refused());
        let tally = Tally::default();
        tally.judged(Err(Refusal::Blob));
        tally.judged(Err(Refusal::OtherHashStored));
        tally.judged(Ok(()));
        assert_eq!((tally.judged.get(), tally.malformed.get()), (3, 1));
    }

    #[test]
    fn private_sources_make_a_bitset() {
        let s = |n| SourceId::new(n).unwrap();
        assert_eq!(
            private_sources([(s(1), true), (s(2), false), (s(5), true)]),
            0b10_0010
        );
    }
}
