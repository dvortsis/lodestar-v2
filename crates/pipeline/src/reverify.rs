//! Re-verification of remote workers' results (WK-13b; architecture §19.4
//! "trust but verify"; `docs/decisions/2026-11-30-WK-13b.md`).
//!
//! A remote worker's record is stored on its word: every privacy gate
//! treats the row as private until this node has checked it
//! (`flags::REMOTE_UNVERIFIED`, WK-9). About one result in
//! [`ONE_IN`] is checked here, and every result whose leased key isn't
//! the hash it's stored under (a hybrid found by its v2 key):
//!
//! - **Sample.** [`Sampler`] picks a result by a keyed hash of its key. The
//!   key is new at every start, from the system's random source, and never
//!   leaves the process (no setting, export, log, event or metric holds
//!   it), so a worker can't tell which of its other results are checked.
//! - **Offer.** The remote intake offers each picked result ([`Offers`]).
//!   Each worker has its own queue of at most [`PER_WORKER`] picks, and
//!   all of them together at most [`QUEUE`]; a pick past either is
//!   dropped and counted, for that worker too. A result the worker marked
//!   private (BEP 27), or that only private sources reported by the
//!   coordinator's own record, is never checked: its key must never reach
//!   a public peer finder (§18.7). It's counted, and the intake also
//!   counts each worker's private claims in Insights.
//! - **Turns.** [`Reverifier`] runs up to [`CHECKS`] checks at once, at
//!   most one per worker, taking the workers in turn, each pick once its
//!   [`SETTLE`] time has passed. One worker holds at most one of the
//!   [`CHECKS`] slots.
//! - **Check.** It reads the row stored under the result's primary hash
//!   and checks that it's unverified, that worker's and not private
//!   ([`RemoteRow::Pending`]), and that the content-safety floor refuses
//!   none of its hashes ([`Floor`]; a refused key is never fetched
//!   and counts as unverifiable). It fetches the info dict with the
//!   coordinator's own fetcher ([`Refetch`], peers from its own peer
//!   finders, the fetch options' size cap and timeouts) by the key the
//!   worker was leased, a key a public source reported. The dict must
//!   hash to every one of the row's stored hashes, and the facts
//!   the coordinator derives from it ([`Facts`]) must equal the worker's.
//! - **Verdict.** Every hash and fact matches: the bit is cleared on that
//!   one row ([`Store::clear_remote_unverified`]), the only path that
//!   clears it. A hash or fact differs: that worker is quarantined
//!   ([`Verdicts::failed`]); nothing else changes. No dict (no peers, a
//!   refused or oversize fetch, a dict that hashes to none of the row's
//!   hashes, the coordinator's own failure to prepare it): unverifiable,
//!   counted, the row as it is, never a verdict.
//! - **Flag.** A worker whose checks are mostly unverifiable, at least
//!   [`FLAG_AFTER`] of them and [`FLAG_PERCENT`] % or more, is flagged
//!   once per run ([`Verdicts::flagged`]).
//! - **Stop.** When the cluster server or the pipeline closes, the intake
//!   stops the checks ([`Offers::stop`]): a wait or fetch under way ends,
//!   and the queued picks are dropped.
//!
//! The coordinator's lookup of a sampled key is the one public lookup of a
//! `REMOTE_UNVERIFIED` key: a key a public source reported, which the
//! worker didn't mark private, is no secret (decisions file).

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lodestar_classify::FileInfo;
use lodestar_cluster::WorkerId;
use lodestar_metainfo::InfoHash;
use lodestar_sources::{BoxFuture, Fetcher, PeerRequest};

use crate::parse::{Parses, Refused, STORED_LIMITS};
use lodestar_store::workers::{RemoteRow, StoredHashes};
use lodestar_store::{Prepared, Preparer, Store, flags};
use siphasher::sip::SipHasher13;
use siphasher::sip128::{Hasher128, SipHasher13 as SipHasher13x128};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

/// One result in this many is checked: 0.5% (§19.4).
pub const ONE_IN: u64 = 200;

/// Picked results waiting for their check, at most, from all workers
/// together.
pub const QUEUE: usize = 256;

/// Picked results waiting for their check, at most, from one worker.
pub const PER_WORKER: usize = 8;

/// Checks under way at once, at most; never two of one worker's.
pub const CHECKS: usize = 4;

/// A worker is flagged once at least this many of its checks are done
/// and [`FLAG_PERCENT`] % or more of them were unverifiable.
pub const FLAG_AFTER: u64 = 16;

/// See [`FLAG_AFTER`].
pub const FLAG_PERCENT: u64 = 75;

/// How long after its offer a result is checked: the writer commits well
/// within it, so the row it wrote is there to check.
pub const SETTLE: Duration = Duration::from_secs(60);

/// How long the peer finders get to answer a check's lookup.
pub const LOOKUP_WAIT: Duration = Duration::from_secs(60);

/// Peers a check tries, one after another, each under the fetch options'
/// own timeouts and size cap.
pub const PEERS: usize = 8;

/// Picks the results to check by a keyed hash of their key.
pub struct Sampler {
    key: [u8; 16],
    one_in: u64,
}

impl std::fmt::Debug for Sampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sampler")
            .field("one_in", &self.one_in)
            .finish_non_exhaustive()
    }
}

impl Sampler {
    /// A sampler that picks about one key in `one_in` ([`ONE_IN`] in
    /// production), under `key`: 128 bits from the system's random
    /// source, new at every start and kept nowhere else.
    pub fn new(key: [u8; 16], one_in: u64) -> Sampler {
        Sampler {
            key,
            one_in: one_in.max(1),
        }
    }

    /// Whether `key` is checked. The same key always gets the same answer
    /// under one sampler.
    pub fn picks(&self, key: &InfoHash) -> bool {
        use std::hash::Hasher;
        let mut h = SipHasher13::new_with_key(&self.key);
        h.write(&key.0);
        h.finish().is_multiple_of(self.one_in)
    }

    /// A keyed digest of a file list, for [`Facts`]: without the key, a
    /// worker can't make a different list with the same digest.
    fn files_digest(&self, files: &[FileInfo]) -> [u8; 16] {
        use std::hash::Hasher;
        let mut h = SipHasher13x128::new_with_key(&self.key);
        h.write_u64(files.len() as u64);
        for f in files {
            h.write_u64(f.path.len() as u64);
            for seg in &f.path {
                h.write_u64(seg.len() as u64);
                h.write(seg.as_bytes());
            }
            h.write_u64(f.size);
            h.write_u8(u8::from(f.padding));
        }
        h.finish128().as_bytes()
    }
}

/// What a check compares: everything a worker's record says of the info
/// dict that the coordinator stores or judges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// The dict-derived flags, BEP 27's `PRIVATE` among them
    /// (`REMOTE_UNVERIFIED` left out).
    flags: i64,
    name: String,
    name_raw: Option<(Vec<u8>, u8)>,
    /// The legacy encoding id the text is read in (`Prepared::legacy_enc`).
    legacy_enc: Option<u8>,
    size: u64,
    file_count: u64,
    piece_len: u64,
    piece_count: u64,
    info_size: u64,
    v2: Option<[u8; 32]>,
    files: [u8; 16],
}

impl Facts {
    /// The facts of a prepared torrent and its file list.
    pub fn of(p: &Prepared, files: &[FileInfo], sampler: &Sampler) -> Facts {
        Facts {
            flags: p.flags & !flags::REMOTE_UNVERIFIED,
            name: p.name.clone(),
            name_raw: p.name_raw.clone(),
            legacy_enc: p.legacy_enc,
            size: p.size,
            file_count: p.file_count,
            piece_len: p.piece_len,
            piece_count: p.piece_count,
            info_size: p.info_size,
            v2: p.info_hash_v2.map(|h| h.0),
            files: sampler.files_digest(files),
        }
    }

    /// The first fact that differs from `own` (the coordinator's), in the
    /// order an admin would look: privacy first.
    pub fn mismatch(&self, own: &Facts) -> Option<Mismatch> {
        if (self.flags ^ own.flags) & flags::PRIVATE != 0 {
            Some(Mismatch::Private)
        } else if self.name != own.name
            || self.name_raw != own.name_raw
            || self.legacy_enc != own.legacy_enc
        {
            Some(Mismatch::Name)
        } else if (self.size, self.file_count) != (own.size, own.file_count) {
            Some(Mismatch::Size)
        } else if self.files != own.files {
            Some(Mismatch::Files)
        } else if (self.piece_len, self.piece_count, self.info_size, self.v2)
            != (own.piece_len, own.piece_count, own.info_size, own.v2)
        {
            Some(Mismatch::Pieces)
        } else if self.flags != own.flags {
            Some(Mismatch::Flags)
        } else {
            None
        }
    }
}

/// Which fact a failed check found different.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mismatch {
    /// BEP 27's private bit.
    Private,
    /// The torrent's name.
    Name,
    /// Its total size or file count.
    Size,
    /// Its file list (paths, sizes, padding).
    Files,
    /// Its piece length or count, its info dict's size, or a swarm hash
    /// the row is stored under.
    Pieces,
    /// Another dict-derived flag.
    Flags,
    /// The dict hashes to the key but isn't metainfo the coordinator can
    /// parse, though the worker's record said it was.
    Invalid,
}

impl Mismatch {
    /// Its name in events and the API.
    pub fn as_str(self) -> &'static str {
        match self {
            Mismatch::Private => "private",
            Mismatch::Name => "name",
            Mismatch::Size => "size",
            Mismatch::Files => "files",
            Mismatch::Pieces => "pieces",
            Mismatch::Flags => "flags",
            Mismatch::Invalid => "invalid",
        }
    }
}

/// A picked result, waiting for its check.
#[derive(Debug, Clone)]
pub struct Claim {
    /// The key the worker was leased.
    pub key: InfoHash,
    /// The hash its record is stored under (its primary hash).
    pub primary: InfoHash,
    pub worker: WorkerId,
    pub facts: Facts,
    /// When it was offered.
    pub at: Instant,
}

/// One worker's re-verification counts ([`ReverifyStats::worker`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerChecks {
    /// Its picks dropped because its queue, or the whole queue, was full.
    pub dropped: u64,
    /// Its checks that ended passed, failed or unverifiable.
    pub checked: u64,
    /// Of those, the unverifiable ones.
    pub unverifiable: u64,
    /// Whether it was flagged ([`FLAG_AFTER`]).
    pub flagged: bool,
}

impl WorkerChecks {
    /// At least [`FLAG_AFTER`] checks, and [`FLAG_PERCENT`] % or more of
    /// them unverifiable.
    fn mostly_unverifiable(&self) -> bool {
        self.checked >= FLAG_AFTER
            && self.unverifiable.saturating_mul(100) >= self.checked.saturating_mul(FLAG_PERCENT)
    }
}

/// What re-verification did, for tests and diagnostics.
#[derive(Debug, Default)]
pub struct ReverifyStats {
    /// Results the sampler picked, and those always checked because their
    /// key isn't their primary hash (counted in `sampled` too).
    pub sampled: AtomicU64,
    pub not_primary: AtomicU64,
    /// Picked results never checked because they're private (the worker's
    /// claim, the coordinator's own record of private-only sources, or the
    /// stored row's flags).
    pub skipped_private: AtomicU64,
    /// Picked results dropped because a queue was full.
    pub dropped: AtomicU64,
    /// Checked results whose row was gone, verified already or another
    /// worker's by the time of the check.
    pub gone: AtomicU64,
    /// Checks that got no dict, or one that hashes to none of the row's
    /// hashes.
    pub unverifiable: AtomicU64,
    /// Checks where every hash and fact matched, and the bit was cleared.
    pub passed: AtomicU64,
    /// Checks where a hash or fact differed.
    pub failed: AtomicU64,
    /// Checks that couldn't read or write the store.
    pub store_errors: AtomicU64,
    /// Workers flagged as mostly unverifiable.
    pub flagged: AtomicU64,
    /// Each worker's counts. One entry per worker that had a pick, and
    /// workers are the coordinator's own enrolled ones.
    workers: Mutex<HashMap<WorkerId, WorkerChecks>>,
}

impl ReverifyStats {
    /// `worker`'s counts.
    pub fn worker(&self, worker: WorkerId) -> WorkerChecks {
        lock(&self.workers)
            .get(&worker)
            .copied()
            .unwrap_or_default()
    }

    fn with_worker<T>(&self, worker: WorkerId, f: impl FnOnce(&mut WorkerChecks) -> T) -> T {
        f(lock(&self.workers).entry(worker).or_default())
    }
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The picks waiting for their check: a queue per worker, and the order
/// the workers take their turns in.
#[derive(Debug)]
struct Pending {
    by_worker: HashMap<WorkerId, VecDeque<Claim>>,
    /// Each worker with a pick waiting, once, next turn first.
    turns: VecDeque<WorkerId>,
    total: usize,
    /// `false` once the [`Offers`] is dropped: what's queued drains.
    open: bool,
}

impl Pending {
    /// Queues `claim`: `false`, with nothing queued, when its worker's
    /// queue or the whole queue is full.
    fn push(&mut self, claim: Claim) -> bool {
        let w = claim.worker;
        let mine = self.by_worker.get(&w).map_or(0, VecDeque::len);
        if mine >= PER_WORKER || self.total >= QUEUE {
            return false;
        }
        if mine == 0 {
            self.turns.push_back(w);
        }
        self.by_worker.entry(w).or_default().push_back(claim);
        self.total += 1;
        true
    }

    /// The next pick that's `due`, from the first worker in turn that
    /// isn't `busy`; that worker's turn then goes to the back.
    fn take(&mut self, busy: &HashSet<WorkerId>, due: impl Fn(&Claim) -> bool) -> Option<Claim> {
        let i = self.turns.iter().position(|w| {
            !busy.contains(w)
                && self
                    .by_worker
                    .get(w)
                    .and_then(VecDeque::front)
                    .is_some_and(&due)
        })?;
        let w = self.turns.remove(i)?;
        let queue = self.by_worker.get_mut(&w)?;
        let claim = queue.pop_front()?;
        self.total -= 1;
        if queue.is_empty() {
            self.by_worker.remove(&w);
        } else {
            self.turns.push_back(w);
        }
        Some(claim)
    }

    /// The earliest offer time among the next picks of workers that
    /// aren't `busy`.
    fn first_at(&self, busy: &HashSet<WorkerId>) -> Option<Instant> {
        self.by_worker
            .iter()
            .filter(|(w, _)| !busy.contains(w))
            .filter_map(|(_, q)| q.front().map(|c| c.at))
            .min()
    }
}

/// What [`Offers`] and its [`Queue`] share.
#[derive(Debug)]
struct Shared {
    pending: Mutex<Pending>,
    /// A pick was queued, or the offers were dropped.
    wake: Notify,
}

/// The remote intake's side: picks results and queues them for their
/// check.
#[derive(Debug)]
pub struct Offers {
    sampler: Arc<Sampler>,
    shared: Arc<Shared>,
    stop: watch::Sender<bool>,
    stats: Arc<ReverifyStats>,
}

/// The checking side of [`Offers::channel`], for [`Reverifier::run`].
#[derive(Debug)]
pub struct Queue {
    shared: Arc<Shared>,
    stop: watch::Receiver<bool>,
}

impl Queue {
    /// The next queued pick, workers in turn, without waiting for it to
    /// be due.
    pub fn try_recv(&mut self) -> Result<Claim, mpsc::error::TryRecvError> {
        let mut p = lock(&self.shared.pending);
        match p.take(&HashSet::new(), |_| true) {
            Some(c) => Ok(c),
            None if p.open => Err(mpsc::error::TryRecvError::Empty),
            None => Err(mpsc::error::TryRecvError::Disconnected),
        }
    }
}

impl Offers {
    /// Offers and the queue's checking end, for [`Reverifier::run`].
    pub fn channel(sampler: Arc<Sampler>, stats: Arc<ReverifyStats>) -> (Offers, Queue) {
        let shared = Arc::new(Shared {
            pending: Mutex::new(Pending {
                by_worker: HashMap::new(),
                turns: VecDeque::new(),
                total: 0,
                open: true,
            }),
            wake: Notify::new(),
        });
        let (stop, stopped) = watch::channel(false);
        (
            Offers {
                sampler,
                shared: shared.clone(),
                stop,
                stats,
            },
            Queue {
                shared,
                stop: stopped,
            },
        )
    }

    /// Stops the checks at once: those waiting or fetching end, and the rest
    /// of the queue is dropped (the server or the pipeline closed).
    /// Dropping the `Offers` without this lets the queue drain.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    /// Offers one result handed to the writer: `worker`'s record of `key`,
    /// prepared as `torrent` with `files`. `private_source`: only private
    /// sources reported the key, by the coordinator's own record. A
    /// result whose key isn't `torrent`'s primary hash is always picked.
    pub fn offer(
        &self,
        key: InfoHash,
        worker: WorkerId,
        torrent: &Prepared,
        files: &[FileInfo],
        private_source: bool,
    ) {
        // Checked whatever the sampler says. The remote intake hands such
        // results to the built-in worker and offers none of them; any other
        // caller's are checked.
        let not_primary = key != torrent.info_hash;
        if !not_primary && !self.sampler.picks(&key) {
            return;
        }
        bump(&self.stats.sampled);
        if not_primary {
            bump(&self.stats.not_primary);
        }
        if private_source || torrent.flags & (flags::PRIVATE | flags::PRIVATE_SOURCE) != 0 {
            bump(&self.stats.skipped_private);
            return;
        }
        let claim = Claim {
            key,
            primary: torrent.info_hash,
            worker,
            facts: Facts::of(torrent, files, &self.sampler),
            at: Instant::now(),
        };
        if lock(&self.shared.pending).push(claim) {
            self.shared.wake.notify_one();
        } else {
            bump(&self.stats.dropped);
            self.stats.with_worker(worker, |c| c.dropped += 1);
        }
    }
}

impl Drop for Offers {
    fn drop(&mut self) {
        lock(&self.shared.pending).open = false;
        self.shared.wake.notify_one();
    }
}

/// Fetches a key's info dict for a check, with the coordinator's own
/// fetcher. `None` when it gets none.
pub trait Refetch: Send + Sync + 'static {
    fn refetch(&self, key: InfoHash) -> BoxFuture<'static, Option<Vec<u8>>>;
}

/// The production [`Refetch`]: peers from the coordinator's own peer
/// finders (one lookup each, no permit, as the pool's lookups without
/// coordinated admission), then the pool's own fetcher on up to
/// [`PEERS`] of them, one at a time. The fetcher keeps its options: the
/// metadata size cap, the timeouts, the network policy's address checks
/// and the interface binding.
pub struct PoolRefetch {
    pub fetcher: Arc<dyn Fetcher>,
    pub finders: Vec<mpsc::Sender<PeerRequest>>,
    pub lookup_wait: Duration,
    pub peers: usize,
}

impl std::fmt::Debug for PoolRefetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolRefetch")
            .field("finders", &self.finders.len())
            .finish_non_exhaustive()
    }
}

impl Refetch for PoolRefetch {
    fn refetch(&self, key: InfoHash) -> BoxFuture<'static, Option<Vec<u8>>> {
        let (fetcher, finders) = (self.fetcher.clone(), self.finders.clone());
        let (wait, most) = (self.lookup_wait, self.peers);
        Box::pin(async move {
            let deadline = Instant::now() + wait;
            let mut admits = Vec::new();
            for finder in &finders {
                let (admit, rx) = oneshot::channel();
                let request = PeerRequest {
                    key,
                    admit,
                    session: None,
                    permit: None,
                    ask: None,
                };
                if finder.try_send(request).is_ok() {
                    admits.push(rx);
                }
            }
            let mut peers: Vec<SocketAddr> = Vec::new();
            for admit in admits {
                if let Ok(Ok(Some(answer))) = timeout_at(deadline, admit).await
                    && let Ok(Ok(found)) = timeout_at(deadline, answer).await
                {
                    peers.extend(found);
                }
            }
            let mut seen = std::collections::HashSet::new();
            peers.retain(|p| seen.insert(*p) && fetcher.allows(*p));
            for peer in peers.into_iter().take(most) {
                if let Ok(f) = fetcher.fetch(peer, key).await {
                    return Some(f.info);
                }
            }
            None
        })
    }
}

/// The content-safety floor's refusal of a key's hashes (the floor's hash
/// list, a subscribed list that drops, a held hash): a refused key is
/// never fetched, and counts as unverifiable.
pub type Floor = Arc<dyn Fn(&[[u8; 20]]) -> bool + Send + Sync>;

/// Where re-verification's verdicts go.
pub trait Verdicts: Send + Sync + 'static {
    /// A check failed: that worker, and only it, is quarantined.
    fn failed(&self, worker: WorkerId, mismatch: Mismatch) -> BoxFuture<'static, ()>;

    /// `worker`'s checks are mostly unverifiable ([`FLAG_AFTER`]): `checked`
    /// of them done, `unverifiable` of those. Called once per worker per
    /// run. Nothing by default.
    fn flagged(&self, worker: WorkerId, checked: u64, unverifiable: u64) {
        let _ = (worker, checked, unverifiable);
    }
}

/// Checks the offered results, up to [`CHECKS`] at once, until the
/// [`Offers`] is dropped (the queue drains) or stopped ([`Offers::stop`]).
pub struct Reverifier {
    /// The node's parse pool; a refetched dict is parsed within it under
    /// [`STORED_LIMITS`](crate::parse::STORED_LIMITS).
    pub parses: Parses,
    pub sampler: Arc<Sampler>,
    pub refetch: Arc<dyn Refetch>,
    pub verdicts: Arc<dyn Verdicts>,
    pub floor: Floor,
    /// Its own connection.
    pub store: Store,
    pub stats: Arc<ReverifyStats>,
    /// [`SETTLE`] in production.
    pub settle: Duration,
}

impl std::fmt::Debug for Reverifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reverifier").finish_non_exhaustive()
    }
}

/// What a check found.
enum Found {
    /// Leave the row as it is (counted already).
    Skip,
    Matched,
    Differs(Mismatch),
}

/// How a check ended, for its worker's counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Passed or failed.
    Judged,
    Unverifiable,
    /// Not checked: gone, private, a store error, or stopped.
    Other,
}

impl Reverifier {
    pub async fn run(self, queue: Queue) {
        let Queue { shared, mut stop } = queue;
        let settle = self.settle;
        let checks = Arc::new(Checks {
            parses: self.parses,
            store: Arc::new(Mutex::new(self.store)),
            sampler: self.sampler,
            refetch: self.refetch,
            verdicts: self.verdicts,
            floor: self.floor,
            stats: self.stats,
            stop: stop.clone(),
        });
        let mut running: JoinSet<Outcome> = JoinSet::new();
        let mut workers: HashMap<tokio::task::Id, WorkerId> = HashMap::new();
        let mut busy: HashSet<WorkerId> = HashSet::new();
        loop {
            let now = Instant::now();
            let (next, done) = {
                let mut p = lock(&shared.pending);
                while running.len() < CHECKS {
                    let Some(claim) = p.take(&busy, |c| c.at + settle <= now) else {
                        break;
                    };
                    busy.insert(claim.worker);
                    let w = claim.worker;
                    let c = checks.clone();
                    let id = running.spawn(async move { c.check(claim).await }).id();
                    workers.insert(id, w);
                }
                (
                    next_wake(&p, &busy, running.len(), settle),
                    !p.open && p.total == 0,
                )
            };
            if done && running.is_empty() {
                return;
            }
            tokio::select! {
                biased;
                () = stopped(&mut stop) => {
                    // Each check ends its own network part at the stop; the
                    // store's and a verdict's finish.
                    while running.join_next().await.is_some() {}
                    return;
                }
                Some(ended) = running.join_next_with_id() => {
                    let (id, outcome) = match ended {
                        Ok((id, outcome)) => (id, outcome),
                        Err(e) => (e.id(), Outcome::Other),
                    };
                    if let Some(w) = workers.remove(&id) {
                        busy.remove(&w);
                        checks.counted(w, outcome);
                    }
                }
                () = shared.wake.notified() => {}
                () = sleep_until_some(next) => {}
            }
        }
    }
}

/// When the run loop next looks for a due pick by the clock: the first
/// pick of a worker without a check under way comes due, while a slot is
/// free. With every slot taken, a check's end wakes the loop.
fn next_wake(
    p: &Pending,
    busy: &HashSet<WorkerId>,
    running: usize,
    settle: Duration,
) -> Option<Instant> {
    (running < CHECKS)
        .then(|| p.first_at(busy).map(|at| at + settle))
        .flatten()
}

/// Resolves at `at`; never when there's none.
async fn sleep_until_some(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Resolves once [`Offers::stop`] is called; never when the offers are
/// only dropped (the queue drains).
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let gone = stop.wait_for(|stopped| *stopped).await.is_err();
    if gone {
        std::future::pending::<()>().await;
    }
}

/// [`Reverifier`]'s state while it runs, shared by its checks: the store
/// is used on a blocking thread, one call at a time.
struct Checks {
    parses: Parses,
    store: Arc<Mutex<Store>>,
    sampler: Arc<Sampler>,
    refetch: Arc<dyn Refetch>,
    verdicts: Arc<dyn Verdicts>,
    floor: Floor,
    stats: Arc<ReverifyStats>,
    stop: watch::Receiver<bool>,
}

impl Checks {
    /// `f` on the store, on a blocking thread.
    async fn with_store<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> T + Send + 'static,
    ) -> T {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || f(&mut lock(&store)))
            .await
            .expect("re-verification store task")
    }

    /// Adds a check's `outcome` to `worker`'s counts, and flags the worker
    /// the first time they're mostly unverifiable.
    fn counted(&self, worker: WorkerId, outcome: Outcome) {
        if outcome == Outcome::Other {
            return;
        }
        let flag = self.stats.with_worker(worker, |c| {
            c.checked += 1;
            if outcome == Outcome::Unverifiable {
                c.unverifiable += 1;
            }
            let flag = !c.flagged && c.mostly_unverifiable();
            c.flagged |= flag;
            flag.then_some((c.checked, c.unverifiable))
        });
        if let Some((checked, unverifiable)) = flag {
            bump(&self.stats.flagged);
            self.verdicts.flagged(worker, checked, unverifiable);
        }
    }

    fn unverifiable(&self) -> Outcome {
        bump(&self.stats.unverifiable);
        Outcome::Unverifiable
    }

    async fn check(&self, claim: Claim) -> Outcome {
        let (key, primary, worker) = (claim.key.0, claim.primary.0, claim.worker.0);
        // The row stored under the primary hash, the hashes it's stored
        // under, and every hash it goes by (a hybrid's pair, a hold on its
        // partner) for the floor.
        let row = self
            .with_store(move |s| -> Result<_, lodestar_store::Error> {
                let row = s.remote_unverified(&primary, worker)?;
                let RemoteRow::Pending(id) = row else {
                    return Ok((row, None, false));
                };
                let Some(stored) = s.stored_hashes(id)? else {
                    return Ok((RemoteRow::NotStored, None, false));
                };
                let mut hashes = stored.swarm();
                let pairs = s.torrent_swarm_hashes(id)?.unwrap_or_default();
                for h in pairs.into_iter().chain([key]) {
                    if !hashes.contains(&h) {
                        hashes.push(h);
                    }
                }
                let held = s.held_with_partners(&hashes)?;
                Ok((RemoteRow::Pending(id), Some((stored, hashes)), held))
            })
            .await;
        let stored = match row {
            Ok((RemoteRow::Pending(_), Some((stored, hashes)), held)) => {
                if held || (self.floor)(&hashes) {
                    return self.unverifiable();
                }
                stored
            }
            Ok((RemoteRow::Private, ..)) => {
                bump(&self.stats.skipped_private);
                return Outcome::Other;
            }
            Ok(_) => {
                bump(&self.stats.gone);
                return Outcome::Other;
            }
            Err(_) => {
                bump(&self.stats.store_errors);
                return Outcome::Other;
            }
        };
        // The network part ends at a stop; the store's and a verdict's
        // never start half-way.
        let mut stop = self.stop.clone();
        let mut fetched = None;
        for by in lookups(&claim) {
            let raw = tokio::select! {
                biased;
                () = stopped(&mut stop) => return Outcome::Other,
                raw = self.refetch.refetch(by) => raw,
            };
            if let Some(raw) = raw {
                fetched = Some((by, raw));
                break;
            }
        }
        let Some((by, raw)) = fetched else {
            return self.unverifiable();
        };
        let sampler = self.sampler.clone();
        let parses = self.parses.clone();
        let theirs = claim.facts;
        let found = self
            .with_store(move |s| {
                let mut preparer = s.preparer();
                judge(
                    &mut preparer,
                    &parses,
                    &sampler,
                    &by,
                    &stored,
                    &raw,
                    &theirs,
                )
            })
            .await;
        match found {
            Found::Skip => self.unverifiable(),
            Found::Differs(m) => {
                bump(&self.stats.failed);
                self.verdicts.failed(claim.worker, m).await;
                Outcome::Judged
            }
            Found::Matched => {
                match self
                    .with_store(move |s| s.clear_remote_unverified(&primary, worker))
                    .await
                {
                    Ok(RemoteRow::Pending(_)) => {
                        bump(&self.stats.passed);
                        Outcome::Judged
                    }
                    Ok(RemoteRow::Private) => {
                        bump(&self.stats.skipped_private);
                        Outcome::Other
                    }
                    Ok(_) => {
                        bump(&self.stats.gone);
                        Outcome::Other
                    }
                    Err(_) => {
                        bump(&self.stats.store_errors);
                        Outcome::Other
                    }
                }
            }
        }
    }
}

/// The hashes a check looks up on the coordinator's own peer finders, in
/// turn: the key the worker was leased, which a public source reported
/// (§18.7). The dict that comes back must hash to every one of the row's
/// stored hashes ([`judge`]).
fn lookups(claim: &Claim) -> Vec<InfoHash> {
    vec![claim.key]
}

/// Compares the coordinator's own reading of `raw`, fetched by `by`, with
/// the row's `stored` hashes and the worker's facts.
fn judge(
    preparer: &mut Preparer,
    parses: &Parses,
    sampler: &Sampler,
    by: &InfoHash,
    stored: &StoredHashes,
    raw: &[u8],
    theirs: &Facts,
) -> Found {
    // Only bytes that hash to the hash they were fetched by say anything
    // about the row. The fetcher checks it too; this doesn't rely on any
    // [`Refetch`] having done so.
    if !hashes_to(raw, by) {
        return Found::Skip;
    }
    // A stored dict's limits: whatever the worker could store, this reads.
    let (info, _held) = match parses.info_with(raw, &STORED_LIMITS) {
        Ok(parsed) => parsed,
        // What does hash to the key but isn't metainfo can't be what the
        // worker's record described.
        Err(Refused::Invalid) => return Found::Differs(Mismatch::Invalid),
        // The coordinator's own limits or room, not the worker's:
        // unverifiable, never a fail.
        Err(Refused::Oversize | Refused::Busy) => return Found::Skip,
    };
    // The dict hashes to one of the row's hashes: it must hash to every
    // one of them.
    if info.primary_hash().0 != stored.primary || info.v2.map(|h| h.0) != stored.v2 {
        return Found::Differs(Mismatch::Pieces);
    }
    // A failure here is the coordinator's own (compressing the file list,
    // its limits), not the worker's: unverifiable, never a fail.
    let Ok(own) = preparer.prepare(&info, Some(raw)) else {
        return Found::Skip;
    };
    let files = crate::enrich::file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(&info),
    );
    match theirs.mismatch(&Facts::of(&own, &files, sampler)) {
        Some(m) => Found::Differs(m),
        None => Found::Matched,
    }
}

/// Whether `raw` hashes to `key`: its SHA-1 (a v1 or hybrid key) or its
/// truncated SHA-256 (a v2 key).
fn hashes_to(raw: &[u8], key: &InfoHash) -> bool {
    use sha1::Digest as _;
    let v1: [u8; 20] = sha1::Sha1::digest(raw).into();
    v1 == key.0 || sha2::Sha256::digest(raw)[..20] == key.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::tests::dict;

    /// The run loop sleeps until a pick comes due only while a slot is
    /// free; with every slot taken, it waits for a check to end.
    #[test]
    fn the_loop_waits_by_the_clock_only_with_a_free_slot() {
        let store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let info = lodestar_metainfo::Info::parse(&dict(1, 1, 1, 4, 20)).unwrap();
        let p = store.preparer().prepare(&info, None).unwrap();
        let sampler = Sampler::new([7; 16], 1);
        let (offers, queue) =
            Offers::channel(Arc::new(sampler), Arc::new(ReverifyStats::default()));
        for w in 0..=CHECKS as u32 {
            offers.offer(p.info_hash, WorkerId(w), &p, &[], false);
        }
        let pending = lock(&queue.shared.pending);
        let busy: HashSet<WorkerId> = (0..CHECKS as u32).map(WorkerId).collect();
        let settle = Duration::from_secs(5);
        assert!(next_wake(&pending, &busy, CHECKS - 1, settle).is_some());
        assert_eq!(next_wake(&pending, &busy, CHECKS, settle), None);
        let all: HashSet<WorkerId> = (0..=CHECKS as u32).map(WorkerId).collect();
        assert_eq!(next_wake(&pending, &all, 0, settle), None);
    }

    /// A worker's record whose legacy encoding differs from the
    /// coordinator's own reading of the dict is a name mismatch.
    #[test]
    fn a_different_legacy_encoding_is_a_name_mismatch() {
        let store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let info = lodestar_metainfo::Info::parse(&dict(1, 1, 1, 4, 20)).unwrap();
        let own = store.preparer().prepare(&info, None).unwrap();
        let sampler = Sampler::new([7; 16], 1);
        let mine = Facts::of(&own, &[], &sampler);
        assert_eq!(mine.mismatch(&mine), None);
        for legacy in [
            None,
            lodestar_metainfo::TextEncoding::for_label(b"gbk").map(|e| e.id()),
        ] {
            let theirs = Prepared {
                legacy_enc: legacy,
                ..own.clone()
            };
            let theirs = Facts::of(&theirs, &[], &sampler);
            assert_eq!(theirs.mismatch(&mine), Some(Mismatch::Name), "{legacy:?}");
        }
    }

    /// A refetched dict the coordinator can't read within its own limits
    /// or room is unverifiable, never the worker's fault; one that isn't
    /// metainfo is.
    #[test]
    fn the_coordinators_own_limits_never_fail_a_worker() {
        let store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let mut preparer = store.preparer();
        let sampler = Sampler::new([7; 16], 1);
        let judged = |raw: &[u8], parses: &Parses, preparer: &mut Preparer| {
            let key = InfoHash({
                use sha1::Digest as _;
                sha1::Sha1::digest(raw).into()
            });
            let info = lodestar_metainfo::Info::parse(&dict(1, 1, 1, 4, 20)).unwrap();
            let own = preparer.prepare(&info, None).unwrap();
            let theirs = Facts::of(&own, &[], &sampler);
            let stored = StoredHashes {
                primary: key.0,
                v2: None,
            };
            judge(preparer, parses, &sampler, &key, &stored, raw, &theirs)
        };
        let many = dict(20_000, 4, 1, 8, 20);
        let small = Parses::within(16 << 20, 4 << 20);
        assert!(matches!(judged(&many, &small, &mut preparer), Found::Skip));
        let busy = Parses::main(16 << 20).with_wait(Duration::from_millis(20));
        let _whole = busy
            .pool()
            .take(busy.pool().capacity(), std::time::Instant::now())
            .unwrap();
        assert!(matches!(
            judged(&dict(1, 1, 1, 4, 20), &busy, &mut preparer),
            Found::Skip
        ));
        assert!(matches!(
            judged(b"d4:name1:ne", &Parses::main(16 << 20), &mut preparer),
            Found::Differs(Mismatch::Invalid)
        ));
    }
}
