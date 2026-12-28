//! The single writer (architecture §7), the coordinator's commit step
//! (§19.4): the one task that changes the store. It commits prepared
//! torrents under current leases, applies rediscoveries, and flushes the
//! Insights counters with them, or on their own every few seconds when
//! nothing else is committing.
//!
//! SQLite calls block, so each transaction runs on the blocking pool with
//! the store moved in and back out; the async side never waits on anything
//! that waits on it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use lodestar_classify::{ContentType, Correction};
use lodestar_cluster::{Lease, WorkerId};
use lodestar_filter::packs::sp4::AtCommit;
use lodestar_filter::{
    Action, Decision, Engine, Facts, Handle, HeldSet, Item, Pending, Sealer, Verdict,
};
use lodestar_metainfo::InfoHash;
use lodestar_sources::{Discovery, Funnel, FunnelCounts, Loss, Stage};
use lodestar_store::hold_sig::Payload;
use lodestar_store::hot::flags as hot_flags;
use lodestar_store::unverified::{Network, Promoted, RefiledUnverified};
use lodestar_store::{
    CohortCount, Counter, Enriched, Event, Filtered, Held, HotColumns, Inserted, LISTED, Prepared,
    PreparedTorrent, QueuedKey, SHADOW, SourceId, Store, SwarmUpdate, Touch, WriteBatch, flags,
    swarm_flags,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, interval_at};

use crate::books::{Owed, Rows, Taken};
use crate::caught::step;
use crate::coordinator::Coordinator;
use crate::gate::{Excluded, GateStats, Origin};
use crate::have::{Bloom, Have, capacity_for};
use crate::health::HealthHandle;
use crate::key_scan::KeyScan;
use crate::readings::Other;
use crate::rollups::{Rollups, metric};
use crate::source_adult::AdultSources;
use crate::unix_now;
use crate::unverified::{self, UnverifiedStats};
use crate::worker::{Results, collect};

#[derive(Debug, Clone)]
pub(crate) struct WriterConfig {
    pub flush_every: Duration,
    pub batch_max: usize,
    pub batch_wait: Duration,
    /// Torrents discovered before this (unix seconds) are flagged
    /// `BACKFILL`: their discovery date only means "when we first saw it".
    pub backfill_until: i64,
    /// Quarantined torrents are purged after this many seconds unless
    /// released or confirmed (§20.3).
    pub quarantine_secs: i64,
    /// Filter hits are kept this long (§20.11).
    pub hits_secs: i64,
    /// Run by the core re-judge's readers before each chunk
    /// ([`PipelineConfig::rejudge_yield`](crate::PipelineConfig::rejudge_yield)).
    pub rejudge_yield: Option<crate::core_rejudge::YieldHook>,
}

/// Expired quarantine and old filter hits are purged this often.
const PURGE_EVERY: i64 = 3600;

/// The names of the saves a stop can fail, as `app.stop_saves_failed`
/// lists them (X-stop-clean-on-save-fail): every one, in one place. The
/// writer fails the first five; the app's stop (`Handles::shutdown`) the
/// last two. A source plugin whose stop failed is named by its id.
pub mod stop_save {
    /// A batch the stop committed (the last claims and swarm rounds).
    pub const COMMIT: &str = "commit";
    /// The fetch queue.
    pub const QUEUE: &str = "queue";
    /// Filter holds still waiting to be written.
    pub const HOLDS: &str = "holds";
    /// The core re-judge's mark.
    pub const JUDGED: &str = "judged";
    /// The WAL checkpoint.
    pub const CHECKPOINT: &str = "checkpoint";
    /// The hot-column snapshot, after the pipeline stops.
    pub const HOT: &str = "hot";
    /// The stop event itself, written last.
    pub const STOP_EVENT: &str = "stop_event";
}

/// What the writer's stop handed back: the store, and what it couldn't
/// save. The stop event isn't written yet: a stop is recorded as clean
/// only by the caller, once every later save has worked too.
#[derive(Debug)]
pub struct Stopped {
    pub store: Store,
    /// The saves that failed, by name, in the order they ran: the writer's
    /// [`stop_save`] names, after any plugin's id whose stop failed. The
    /// caller adds its own ([`stop_save::HOT`], [`stop_save::STOP_EVENT`]).
    pub failed: Vec<&'static str>,
    /// Keys in the saved fetch queue, for the stop event's detail.
    pub queued: usize,
}

/// Counters for metrics and the status page.
#[derive(Debug, Default)]
pub struct WriterStats {
    pub stored: AtomicU64,
    /// Fetched, but already stored (a race with the have-filter).
    pub existing: AtomicU64,
    pub invalid: AtomicU64,
    /// Dropped by a filter rule (or refused by the floor before parsing).
    pub blocked: AtomicU64,
    /// Held in quarantine by a filter rule.
    pub quarantined: AtomicU64,
    pub rediscovered: AtomicU64,
    /// Have-filter "yes" answers the store contradicted; sent on to fetch.
    pub false_positives: AtomicU64,
    pub transactions: AtomicU64,
    pub errors: AtomicU64,
    pub filter_rebuilds: AtomicU64,
    /// Unix seconds of the last commit.
    pub last_commit: AtomicU64,
    /// Unix seconds of the last flush tick that found nothing to write and
    /// nothing waiting to be ([`Writer::flush_counts`]).
    pub last_idle: AtomicU64,
    /// Stored torrents enriched in the background (imports, older rows,
    /// records from an older parser).
    pub enriched: AtomicU64,
    /// Scrape results stored.
    pub swarm_updates: AtomicU64,
    /// The unverified pipeline: claims judged, stored, held, promoted.
    pub unverified: UnverifiedStats,
    /// Torrent-cache files judged and committed (SRC-13b).
    pub torrent_cache: crate::torrent_cache::CacheStats,
    /// Ranges of stored torrents the core re-judge's breaker stopped,
    /// still to judge again, and the torrents they cover
    /// ([`crate::core_rejudge::Stall`]): gauges, as of its last batch.
    pub core_stalled_ranges: AtomicU64,
    pub core_stalled_rows: AtomicU64,
    /// The writer's store writes failing in a row, for `/healthz`
    /// (`2026-11-30-X-healthz-store-writes.md`).
    pub write_failures: WriteFailures,
}

/// Store writes that keep failing, a full disk say: the writer's own
/// writes that log `pipeline.store_write_failed` mark a failure, and a
/// batch of torrents it commits ends the run. `/healthz` reports it once it has lasted
/// [`WriteFailures::FAILING_AFTER`], while failures are still coming
/// ([`WriteFailures::RECENT`]), so it recovers by itself either way
/// (`docs/decisions/2026-11-30-X-healthz-store-writes.md`).
#[derive(Debug, Default)]
pub struct WriteFailures {
    /// Unix seconds of the first failure since the last commit; 0 when
    /// not failing.
    since: AtomicI64,
    /// Unix seconds of the latest failure.
    last: AtomicI64,
}

impl WriteFailures {
    /// How long writes must keep failing before `/healthz` says so
    /// (seconds): a passing error, `SQLITE_BUSY` past the busy timeout
    /// say, never trips it.
    pub const FAILING_AFTER: i64 = 60;
    /// How recent the latest failure must be (seconds): with nothing
    /// written since, an old failure says nothing about the store now.
    /// The commit runs every flush (5 s) while there is work, so a
    /// full disk fails far more often than this.
    pub const RECENT: i64 = 120;

    /// A store write failed at `now` (Unix seconds). It starts a run
    /// unless one is going, and one whose latest failure is older than
    /// [`Self::RECENT`] is over. Only the writer's task calls it.
    pub fn failed(&self, now: i64) {
        let now = now.max(1);
        let since = self.since.load(Ordering::Relaxed);
        let last = self.last.load(Ordering::Relaxed);
        if since == 0 || now.saturating_sub(last) > Self::RECENT {
            self.since.store(now, Ordering::Relaxed);
        }
        self.last.fetch_max(now, Ordering::Relaxed);
    }

    /// A batch of torrents committed: the run of failures, if any, is
    /// over.
    pub fn succeeded(&self) {
        self.since.store(0, Ordering::Relaxed);
    }

    /// How long after a failed write the writer isn't called idle
    /// (seconds). Shorter than the 120 s Insights waits for a flush or an
    /// idle look, so one passing error never shows as a stall.
    pub const NOT_IDLE: i64 = 60;

    /// Whether a write failed within [`Self::NOT_IDLE`] before `now`,
    /// whatever has gone through since. A failure after `now` (the clock
    /// was set back) doesn't count.
    fn just_failed(&self, now: i64) -> bool {
        let last = self.last.load(Ordering::Relaxed);
        last != 0 && (0..=Self::NOT_IDLE).contains(&now.saturating_sub(last))
    }

    /// When the current run of failures began, if writes have been
    /// failing for at least [`Self::FAILING_AFTER`] and the latest
    /// failure is within [`Self::RECENT`] of `now`.
    pub fn failing_since(&self, now: i64) -> Option<i64> {
        let since = self.since.load(Ordering::Relaxed);
        let last = self.last.load(Ordering::Relaxed);
        (since != 0
            && now.saturating_sub(since) >= Self::FAILING_AFTER
            && now.saturating_sub(last) <= Self::RECENT)
            .then_some(since)
    }
}

/// A write to the saved fetch queue. `done` hears whether it's durable.
pub(crate) enum QueueWrite {
    /// The periodic save: who holds each saved row now.
    Save {
        rows: Vec<QueuedKey>,
        done: oneshot::Sender<bool>,
    },
    /// Leases of these keys ended: their rows name no holder any more.
    Ended {
        keys: Vec<lodestar_metainfo::InfoHash>,
        done: oneshot::Sender<bool>,
    },
}

pub(crate) struct WriterIo {
    /// Prepared results, byte-capped ([`crate::stages::RESULTS_BYTES`]):
    /// each one's bytes stay counted until the batch it's in is committed.
    pub results: crate::stages::ByteReceiver<Results>,
    pub touches: mpsc::Receiver<Discovery>,
    /// Writes to the saved fetch queue.
    pub queues: mpsc::Receiver<QueueWrite>,
    /// Have-filter false positives go back to intake, to be claimed.
    pub retry: mpsc::Sender<Discovery>,
    /// The pool's queue at shutdown.
    pub finish: oneshot::Receiver<Vec<QueuedKey>>,
    /// Scrape rounds from the health service.
    pub swarm: mpsc::Receiver<Vec<SwarmUpdate>>,
    /// Discoveries with claims, from intake: judged, then stored as
    /// unverified items or claims (SRC-2).
    pub claims: mpsc::Receiver<unverified::Claimed>,
    /// Torrent-cache files, judged (SRC-13b): verified metadata that came
    /// through no lease, committed by [`Writer::commit_cache`].
    pub cache: mpsc::Receiver<crate::torrent_cache::ToCommit>,
    /// Set first thing at the pipeline's stop (or dropped): a batch that
    /// waits gets one last try, and the writer reads every channel again,
    /// so producers blocked on a full one can finish (PIPE-03).
    pub stop: lodestar_sources::Shutdown,
}

/// The least time between two `pipeline.queue_save_failed` events.
const QUEUE_FAILED_EVERY: Duration = Duration::from_secs(60);

/// Whether a failure at `now` is logged, the last one logged being at
/// `last`.
fn queue_failed_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|at| now.duration_since(at) >= QUEUE_FAILED_EVERY)
}

pub(crate) struct Writer {
    /// When `pipeline.queue_save_failed` was last logged.
    pub queue_failed: Option<Instant>,
    /// Offers each touched row to the verify feeder, never waiting
    /// (X-import-verify-refetch); `None` while it doesn't run.
    pub sightings: Option<crate::verify_feed::Sightings>,
    pub store: Option<Store>,
    /// The sources whose every find is adult ([`crate::source_adult`]).
    pub adult: AdultSources,
    /// SP-3's rate state (RP-4): judged here, at commit, in order.
    pub flood: Flooding,
    /// The adult-enrichment sources: only they may attach an enrichment
    /// section (`unverified::Ctx::enrichers`, ENR-1b).
    pub enrichers: crate::adult_enrich::EnrichSources,
    /// Their consent, judged again before an answer is stored (ENR-G).
    pub enricher_consent: crate::adult_enrich::EnricherConsent,
    /// The background enrichment pass: the last id it reached, and whether
    /// it has found nothing left to do.
    pub backfill_after: i64,
    pub backfill_skipped: Skipped,
    pub backfill_done: bool,
    /// The backfill's wait after a store error.
    pub backfill_backoff: Backoff,
    /// Starts another background-enrichment pass (see `PipelineConfig`).
    pub reenrich: Arc<AtomicBool>,
    pub cfg: WriterConfig,
    pub have: Arc<Have>,
    pub funnel: Arc<FunnelCounts>,
    pub rollups: Arc<Rollups>,
    /// Counts and rows that go with the next flush.
    pub owed: Owed,
    /// When the last flush took the counts; `None` before the first.
    pub flushed: Option<Instant>,
    pub filter: Arc<Handle>,
    pub sealer: Option<Arc<Sealer>>,
    /// The node's parse pool, for judging a held cache file again.
    pub parses: crate::parse::Parses,
    /// Tombstoned and quarantined keys, which intake refuses.
    pub held: Arc<HeldSet>,
    pub last_purge: i64,
    pub coordinator: Arc<Coordinator>,
    pub stats: Arc<WriterStats>,
    /// The crawler gate's commit-point counters.
    pub gate: Arc<GateStats>,
    /// Updated after each commit, so SQLite is always ahead of them.
    pub hot: Option<Arc<HotColumns>>,
    /// Told about rediscoveries, to scrape them sooner (§5).
    pub health: Option<HealthHandle>,
    /// The import-candidate refile sweep.
    pub candidates: CandidateSweep,
    /// The core re-judge of stored torrents after a core change.
    pub core_rejudge: CoreSweep,
    /// Judging the stored torrents waiting for today's filter
    /// ([`crate::core_rejudge::judge_pending`]).
    pub list_pending: PendingSweep,
    /// The library scan a change that makes the packs hold more runs
    /// ([`crate::change_scan`]).
    pub change_scan: crate::change_scan::ChangeScan,
    /// Holds a commit decided but couldn't write: written again until they
    /// are, never dropped.
    pub hold_retry: HoldRetry,
    /// The batch whose write failed, tried again until it lands. While
    /// it waits, the writer reads no new results, cache files, touches or
    /// scrapes, so the fetch pool stops on its full channel (PIPE-03).
    pub retained: Option<Retained>,
    /// The retained batch's wait between tries.
    pub ingest_backoff: Backoff,
    pub upkeep: Upkeep,
    /// The stop has begun: a write that fails is lost at once, as before
    /// PIPE-03, so the stop never waits on a store that doesn't recover.
    pub stopping: bool,
    /// The unverified-item and claims refile sweep (SRC-2).
    pub sweep: unverified::Sweep,
    pub gate_claims: GateClaims,
    /// The scan for claims a new payload key matches.
    pub key_scan: KeyScan,
    /// Filling the table of the claims' signatures.
    pub claim_fill: ClaimFill,
    /// The verification cursor (`sources.verify_unverified`).
    pub verify: unverified::Verify,
    /// Runs between a commit's transaction and its adult reclassification
    /// (`adult_by_source`); `true` skips that step, as a crash there would.
    #[cfg(test)]
    pub(crate) crash_before_adult: bool,
    /// Runs between a sweep or backfill batch's commit and its hold
    /// check, so tests can land a release or a rule change exactly there.
    #[cfg(test)]
    pub(crate) between: Option<fn(&mut Store, &HeldSet, &Handle)>,
    /// Runs after a batch's store commit, before its leases end, so tests
    /// can land a lease expiry exactly there (X-cluster-funnel-commit).
    #[cfg(test)]
    pub(crate) before_leases: Option<Box<dyn Fn() + Send>>,
    /// Runs right after a batch marks its hashes pending, before its store
    /// commit, in every arm (`2026-10-31-B-held-precommit.md`).
    #[cfg(test)]
    pub(crate) marked: Option<MarkedHook>,
    /// Fails a commit's write while it returns `Some` ([`FailHook`]).
    #[cfg(test)]
    pub(crate) fail_writes: Option<FailHook>,
}

/// A test hook run with the hashes a batch just marked pending.
#[cfg(test)]
pub(crate) type MarkedHook = fn(&Store, &HeldSet, &Handle, &[[u8; 20]]);

/// After a batch that marked `pending` committed or rolled back: tells
/// intake to refuse those the store holds and clears the marks, asked
/// under `HeldSet`'s lock, so a release since isn't undone and a hold is
/// never missed (`2026-10-31-B-held-exact.md`,
/// `2026-10-31-B-held-precommit.md`). On a store error every hash goes in.
fn hold_committed(store: &Store, pending: Option<Pending<'_>>, ingest: bool) {
    let Some(pending) = pending else { return };
    // Before intake's lock: the hold checks under it find the copy current.
    let _ = store.sync_floor_lists();
    // Unsettled by a panic, they stay refused ([`Pending`]).
    let settled = crate::caught::unwound(|| pending.settle(|hs| store.held_among(hs)));
    if let Err(e) = settled.unwrap_or(Err(lodestar_store::Error::Panicked)) {
        let error = crate::log_events::store_error(&e);
        if ingest {
            lodestar_log::log_event!(crate::log_events::STORE_WRITE_FAILED, error = error);
        } else {
            lodestar_log::log_event!(crate::log_events::ENRICHMENT_FAILED, error = error);
        }
    }
}

/// A store-error backoff shared by the background sweeps (the candidate
/// refile and the enrichment backfill): after an error the sweep waits,
/// longer after each error in a row, and the flush tick ends the wait.
/// It tries the same batch again, so a transient error doesn't end the
/// sweep and a persistent one doesn't spin.
#[derive(Debug, Default)]
pub(crate) struct Backoff {
    /// After a store error, when the flush tick lets it try again (Unix
    /// seconds); it waits until then.
    pub retry_at: Option<i64>,
    /// Store errors in a row.
    pub failures: u32,
}

impl Backoff {
    /// Not waiting out an error.
    pub(crate) fn ready(&self) -> bool {
        self.retry_at.is_none()
    }

    /// A store error (`SQLITE_BUSY` past the busy timeout, say).
    pub(crate) fn failed(&mut self, now: i64) {
        self.failures = self.failures.saturating_add(1);
        let backoff = RETRY_FIRST
            .saturating_mul(1 << (self.failures - 1).min(10))
            .min(RETRY_MAX);
        self.retry_at = Some(now.saturating_add(backoff));
    }

    /// [`Backoff::failed`], never waiting longer than `max` seconds.
    pub(crate) fn failed_within(&mut self, now: i64, max: i64) {
        self.failed(now);
        self.retry_at = self.retry_at.map(|at| at.min(now.saturating_add(max)));
    }

    /// A batch went through: the next error waits the shortest time.
    pub(crate) fn succeeded(&mut self) {
        self.failures = 0;
    }

    /// [`Backoff::succeeded`] or [`Backoff::failed`] now, as `result` says.
    fn note<T>(&mut self, result: &Result<T, lodestar_store::Error>) {
        match result {
            Ok(_) => self.succeeded(),
            Err(_) => self.failed(unix_now()),
        }
    }

    /// Ends the wait once it's due.
    pub(crate) fn retry_due(&mut self, now: i64) {
        if self.retry_at.is_some_and(|at| now >= at) {
            self.retry_at = None;
        }
    }
}

/// The waits, after an error, of the flush tick's small jobs.
#[derive(Debug, Default)]
pub(crate) struct Upkeep {
    pub verify: Backoff,
    /// Recording what today's core has judged.
    pub judged: Backoff,
    pub age_out: Backoff,
}

impl Upkeep {
    fn retry_due(&mut self, now: i64) {
        for b in [&mut self.verify, &mut self.judged, &mut self.age_out] {
            b.retry_due(now);
        }
    }
}

/// The ranges of rows a pass went past because most of each couldn't be
/// judged: it comes back to them once it's been through the rest, and isn't
/// done before each has gone through. In memory: each start begins the pass
/// from the first row.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Skipped {
    /// Tries at the batch it stands at.
    tries: u32,
    /// The end of the range it has come back to.
    to: Option<i64>,
    /// The others: after the first id, up to the second.
    left: std::collections::VecDeque<(i64, i64)>,
}

impl Skipped {
    /// Tries at a batch before the pass goes on past it.
    const TRIES: u32 = 3;

    /// The batch from `after` went through, up to `last`.
    fn through(&mut self, after: &mut i64, last: i64) {
        self.tries = 0;
        *after = last;
        if self.to.is_some_and(|to| last >= to) && !self.back(after) {
            // The last range: what's past it was gone through before.
            *after = i64::MAX;
        }
    }

    /// Comes back to the next range, if there is one.
    fn back(&mut self, after: &mut i64) -> bool {
        self.to = None;
        let Some((from, to)) = self.left.pop_front() else {
            return false;
        };
        (*after, self.to) = (from, Some(to));
        true
    }

    /// Most of the batch from `after` up to `last` couldn't be judged.
    /// Whether the pass goes on at once, past it; it waits otherwise.
    fn stalled(&mut self, after: &mut i64, last: i64) -> bool {
        if let Some(to) = self.to {
            // To the back, so the next try is at another.
            self.left.push_back((*after, to));
            self.back(after);
            return false;
        }
        self.tries += 1;
        if self.tries < Self::TRIES {
            return false;
        }
        self.tries = 0;
        self.left.push_back((*after, last));
        *after = last;
        true
    }

    /// [`Skipped::stalled`], with the log line and the wait.
    fn stall(&mut self, pass: &'static str, after: &mut i64, last: i64, wait: &mut Backoff) {
        if self.stalled(after, last) {
            crate::log_events::stalled(pass, "go_on");
            wait.succeeded();
        } else {
            crate::log_events::stalled(pass, "try_again");
            wait.failed(unix_now());
        }
    }
}

/// The sweep that judges waiting import candidates again whenever the
/// filter engine changes, and once per start
/// (`docs/decisions/2026-10-31-B-import-refile.md`).
#[derive(Debug, Default)]
pub(crate) struct CandidateSweep {
    /// The engine version it runs under; `None` until the first batch.
    pub version: Option<u64>,
    /// The last candidate id it reached.
    pub after: i64,
    /// Nothing is left to judge under `version`.
    pub done: bool,
    /// The wait after a store error.
    pub backoff: Backoff,
    pub skipped: Skipped,
}

impl CandidateSweep {
    /// Has a batch to judge now.
    fn ready(&self) -> bool {
        !self.done && self.backoff.ready()
    }
}

/// Judging the stored torrents waiting for today's filter: its place is
/// the store's `list_pending` rows, so a restart goes on from them.
#[derive(Debug, Default)]
pub(crate) struct PendingSweep {
    /// None was waiting at the last look. The flush tick looks again.
    pub done: bool,
    /// The last id judged: the next batch starts after it, and from the
    /// first once none waits past it.
    pub after: i64,
    /// The wait after a store error, or for the engine to catch up.
    pub backoff: Backoff,
}

/// Judging the claims on stored torrents again while the core gate is set
/// ([`lodestar_store::CORE_GATE_CLAIMS_KEY`]): beside the core re-judge,
/// since the store serves a torrent only once both have reached it. Its
/// place is in the store, so a restart goes on from there.
#[derive(Debug, Default)]
pub(crate) struct GateClaims {
    /// No gate waits for the claims, at the last look: a new engine or a
    /// start looks again.
    pub done: bool,
    /// The engine version it runs under; `None` until the first step.
    pub version: Option<u64>,
    /// The last `(torrent_id, source)` reached.
    pub after: (i64, u8),
    /// It began at the first claim under `version`.
    pub whole: bool,
    /// The engine version it judged every claim under: the ordinary sweep
    /// needn't judge them again under that one.
    pub judged: Option<u64>,
    /// A page held something that won't read: how many claims are still to
    /// be judged one at a time, to find it.
    pub single: usize,
    /// The wait after a store error, or for the engine to catch up.
    pub backoff: Backoff,
    /// Fewer rows a step than usual, in tests.
    pub page: Option<usize>,
}

impl GateClaims {
    /// Has a step to take now.
    fn ready(&self) -> bool {
        !self.done && self.backoff.ready()
    }

    /// Looks again under `version`, from the store's place.
    fn restart(&mut self, version: u64) {
        *self = GateClaims {
            version: Some(version),
            page: self.page,
            ..GateClaims::default()
        };
    }
}

/// Filling the store's table of the claims' signatures with what was
/// stored before it ([`lodestar_store::claim_sigs::Fill`]): its place is
/// in the store, so a restart goes on from there.
#[derive(Debug)]
pub(crate) struct ClaimFill {
    pub done: bool,
    pub fill: lodestar_store::claim_sigs::Fill,
    /// The claims a step takes: fewer after a long one, more after a
    /// short one, so a slow disk doesn't keep the writer's other work
    /// waiting.
    pub page: usize,
    pub backoff: Backoff,
}

impl Default for ClaimFill {
    fn default() -> ClaimFill {
        ClaimFill {
            done: false,
            fill: Default::default(),
            page: ClaimFill::FIRST,
            backoff: Backoff::default(),
        }
    }
}

impl ClaimFill {
    /// The claims of the first step, and of the first after it turns from
    /// reading to writing or back: how long one takes isn't known then.
    const FIRST: usize = 16;
    /// A step takes no more claims after this. Writing them to the disk
    /// comes on top.
    const TIME: Duration = Duration::from_millis(50);

    /// The next step's claims, after one of `took`.
    fn paced(page: usize, took: Duration) -> usize {
        let aim = crate::core_rejudge::BATCH_TIME;
        if took > aim / 2 {
            (page / 2).max(1)
        } else if took < aim / 5 {
            (page * 2).min(lodestar_store::unverified::MAX_PAGE)
        } else {
            page
        }
    }
}

impl PendingSweep {
    /// Has a batch to judge now.
    fn ready(&self) -> bool {
        !self.done && self.backoff.ready()
    }
}

/// The core re-judge's progress this run ([`crate::core_rejudge`]): its
/// place is in the store, so a restart resumes it there.
#[derive(Debug, Default)]
pub(crate) struct CoreSweep {
    /// Nothing is left to judge again: done, or judged already.
    pub done: bool,
    /// Its start was logged on this run.
    pub started: bool,
    /// Batches failed in a row: after [`CORE_REJUDGE_SINGLE`] of them, it
    /// judges one torrent at a time.
    pub failures: u32,
    /// The wait after a store error.
    pub backoff: Backoff,
    /// When the ranges the breaker stopped are next tried, once only they
    /// are left ([`crate::core_rejudge::RETRY_PHASE`]), in Unix seconds;
    /// the passes that wait for the re-judge run meanwhile. `None` once
    /// due, so the first run after a start tries them at once.
    pub stall_retry_at: Option<i64>,
    /// Tries in a row the breaker stopped again: each waits twice as long.
    pub stall_tries: u32,
    /// The engine version it last looked at: a change to the core puts the
    /// pass due in the store ([`lodestar_store::CORE_EPOCH_KEY`]), and the
    /// engine moves with it, so a new version has it look again.
    pub version: Option<u64>,
    /// Its readers (X-rejudge-parallel): started for the first two
    /// phases, stopped once they're over, at a stop, and while it goes one
    /// torrent at a time.
    pub prefetch: Option<crate::core_rejudge::Prefetch>,
    /// The readers gave up on this run: the serial pass judges on.
    pub prefetch_off: bool,
    /// Rows the readers judged that stopped pools handed over.
    #[cfg(test)]
    pub handed: u64,
}

impl CoreSweep {
    /// Has a batch to judge now.
    fn ready(&self) -> bool {
        !self.done && self.backoff.ready() && self.stall_retry_at.is_none()
    }

    /// Lets the passes that wait for it run: it's done, waiting out a
    /// store failure, or waiting to try its stalled ranges again.
    fn yields(&self) -> bool {
        self.done || !self.backoff.ready() || self.stall_retry_at.is_some()
    }

    /// The stalled ranges are tried again once `stall_retry_at` passes.
    fn stall_due(&mut self, now: i64) {
        if self.stall_retry_at.is_some_and(|at| now >= at) {
            self.stall_retry_at = None;
        }
    }

    /// Waits before the stalled ranges are tried again: from
    /// [`STALL_RETRY_FIRST`], doubling for each try the breaker stopped
    /// again, up to [`STALL_RETRY_MAX`].
    fn stall_wait(&mut self, now: i64) {
        let wait = STALL_RETRY_FIRST
            .saturating_mul(1 << self.stall_tries.min(10))
            .min(STALL_RETRY_MAX);
        self.stall_tries = self.stall_tries.saturating_add(1);
        self.stall_retry_at = Some(now.saturating_add(wait));
    }
}

/// Holds whose commit failed ([`Writer::retry_holds`]): each is written
/// again, with the stored torrent under its hashes deleted, until it is.
#[derive(Debug, Default)]
pub(crate) struct HoldRetry {
    pub holds: Vec<unverified::Hold>,
    /// The wait after a store error.
    pub backoff: Backoff,
}

impl HoldRetry {
    /// Has holds to write now.
    fn ready(&self) -> bool {
        !self.holds.is_empty() && self.backoff.ready()
    }

    /// Queues `holds` for writing again. A waiting hold is replaced only
    /// by a newer hold of the same kind, rule and adult flag that covers
    /// all its hashes: those are then written under the newer hold's
    /// sealed name and evidence, and only the replaced hold's own filter
    /// hit isn't written. So the same hold failing again keeps one entry.
    /// Any other hold waits beside it and both are written, leaving the
    /// store's precedence to decide; holds are never merged.
    fn queue(&mut self, holds: impl IntoIterator<Item = unverified::Hold>) {
        let key = |h: &unverified::Hold| (h.held, h.rule.clone(), h.adult_hold);
        for h in holds {
            self.holds
                .retain(|q| !(key(q) == key(&h) && q.hashes.iter().all(|x| h.hashes.contains(x))));
            self.holds.push(h);
        }
    }
}

/// A result under a current lease, ready to commit, or verified metadata
/// from a torrent cache, which came through no lease.
struct Committing {
    results: Results,
    /// The coordinator's lease; for a cache's file, one made up for it that
    /// the coordinator never issued ([`Committing::lease_free`]).
    lease: Lease,
    /// Under a lease the coordinator issued: the funnel, the gate and the
    /// lease's end are accounted for it. `false` for a cache's file.
    leased: bool,
    /// The authoritative filter verdict, and the sealed name for a
    /// quarantine.
    verdict: Option<Decision>,
    /// What rules in shadow mode would have done (logged only).
    shadow: Vec<Decision>,
    sealed: Option<Vec<u8>>,
    /// The publisher a torrent cache's claims name for this file (SP-3);
    /// a fetched torrent's is read from its unverified item at commit.
    publisher: Option<String>,
    /// Your correction of the torrent already stored under its key
    /// ([`own_correction`]), which its type and its judgment follow.
    /// `None` when it couldn't be read: the write reads it again before
    /// anything is stored or held, and fails with the read.
    own: Option<Correction>,
    /// The correction its verdict and record were made with.
    judged_with: Correction,
    /// What that verdict was made of, while you've corrected it.
    corrected: Option<Box<Corrected>>,
    /// Every hold by the child-safety core it was found to have without
    /// your correction ([`CoreHolds`]).
    core: CoreHolds,
    /// A cache's file that came held: written as it was decided.
    came_held: bool,
    /// The rules moved since it was judged: what it was held for then
    /// stands from here on.
    rules_moved: bool,
    /// What SP-3 and SP-4 found when it was judged, in commit order.
    at: AtCommit,
}

impl Committing {
    /// `results` under `lease`, not judged yet.
    fn new(results: Results, lease: Lease, leased: bool) -> Committing {
        Committing {
            results,
            lease,
            leased,
            verdict: None,
            shadow: Vec::new(),
            sealed: None,
            publisher: None,
            own: Some(Correction::default()),
            judged_with: Correction::default(),
            corrected: None,
            core: CoreHolds::default(),
            came_held: false,
            rules_moved: false,
            at: AtCommit::default(),
        }
    }

    /// Whether its row is an import's. A refetch's is, even when it comes
    /// back new: kept out of the crawl's cohorts and yield. So is a torrent
    /// cache's (SRC-13b): it never came through the crawl's funnel, live or
    /// in a repair.
    fn imported(&self) -> bool {
        !(crate::in_funnel(self.lease.cohort) && self.leased)
    }

    /// Whether what it's judged on counts as a source's listing ([`LISTED`]):
    /// an import a remote worker completed, which this node hasn't checked.
    /// As [`Store`] reads it once it's stored.
    fn read_listing(&self) -> bool {
        self.imported() && self.results.torrent.flags & flags::REMOTE_UNVERIFIED != 0
    }

    /// A cache's admitted file from source `source`, found at `at`: the
    /// record a worker would hand over for a BEP 9 fetch, under a lease
    /// that names the plugin as its only finder. Never in the funnel or
    /// the gate, and never ends a lease (`leased` is `false`).
    fn lease_free(
        a: crate::torrent_cache::Admitted,
        source: SourceId,
        at: i64,
        private_source: bool,
    ) -> Committing {
        let came_held = holds(&a.verdict);
        let mut c = Committing::new(
            Results {
                key: a.key,
                token: lodestar_cluster::Token(0),
                worker: WorkerId::LOCAL,
                torrent: a.torrent,
                sources: bit(source),
                metadata_at: at,
                files: a.files,
                class: a.class,
                verdict: a.verdict,
                version: a.version,
                // Judged in the cache's own pass: the commit's second
                // judgment, where one is needed, judges in full.
                trail: lodestar_filter::Trail::default(),
                fix: a.fix,
                // A private key is never looked up (§18.7), so a cache's
                // file is `false`; a `private=1` upload is `true` (UP-0).
                // Whether a private source stored it since is read at
                // the commit's judge (`stored_private`).
                private_source,
                // Decided at commit (`source_adult`): the item it promotes,
                // or a stored torrent under its hash.
                source_adult: false,
            },
            Lease {
                holder: WorkerId::LOCAL,
                token: lodestar_cluster::Token(0),
                cohort: at.div_euclid(3600),
                source,
                sources: bit(source),
                strategy: 0,
                discovered_at: at,
                finder: None,
            },
            false,
        );
        c.came_held = came_held;
        c
    }

    /// The judgment that stands, while you've corrected it: with your
    /// correction, and the core's hold over it.
    fn settled(&self) -> Option<Judgment> {
        let with = &self.corrected.as_ref()?.with;
        Some(self.core.over(with))
    }

    /// What it's judged now.
    fn stands(&self) -> Verdict {
        Verdict {
            decision: self.verdict.clone(),
            shadow: self.shadow.clone(),
        }
    }

    /// Whether a hold on `d` is an adult hold (§20.9): one by the
    /// Adult-only core on a torrent detection doesn't call adult.
    fn adult_hold(&self, d: &Decision) -> bool {
        let relabelled = match self.settled() {
            Some(j) => j.relabelled,
            None => self.results.fix == Some(true),
        };
        relabelled && lodestar_filter::reclassify::adult_hold(d)
    }
}

/// One judgment of a commit.
#[derive(Debug, Clone)]
struct Judgment {
    verdict: Verdict,
    /// What it stores as adult or not ([`Results::fix`]).
    fix: Option<bool>,
    /// It was read as adult where detection doesn't call it adult.
    relabelled: bool,
}

impl Judgment {
    /// The stricter of this one and `other`, a later one, whose type is
    /// stored.
    fn join(self, other: Judgment) -> Judgment {
        Judgment {
            verdict: lodestar_filter::stricter(self.verdict, other.verdict),
            fix: other.fix,
            relabelled: self.relabelled || other.relabelled,
        }
    }

    fn core_holds(&self) -> bool {
        core_holds(&self.verdict)
    }
}

/// Whether `v` holds.
fn holds(v: &Verdict) -> bool {
    let d = v.decision.as_ref();
    d.is_some_and(|d| matches!(d.action, Action::Drop | Action::Quarantine))
}

/// Whether `v` is a hold by the child-safety core.
fn core_holds(v: &Verdict) -> bool {
    let d = v.decision.as_ref();
    holds(v) && d.is_some_and(|d| matches!(d.rule, lodestar_filter::RuleRef::Core(_)))
}

/// The child-safety core's holds on a commit, found without your
/// correction. One goes in the moment it's found, and none ever leaves:
/// whatever your correction, your rules or a later judgment say, it's
/// there until the write.
#[derive(Debug, Clone, Default)]
struct CoreHolds {
    hold: Option<Judgment>,
    /// The core's hold is what the commit would be held for now. Otherwise
    /// it lies beneath a rule of yours, a pack or a list, and a firmer hold
    /// with your correction takes its place, as it did there.
    named: bool,
}

impl CoreHolds {
    fn add(&mut self, j: Judgment) {
        self.hold = Some(match self.hold.take() {
            Some(then) => then.join(j),
            None => j,
        });
    }

    /// Adds `v`, a verdict without your correction, when it's the core's.
    /// `named`: `v` is what the commit would be held for now.
    fn found(&mut self, v: &Verdict, fix: Option<bool>, named: bool) {
        if named {
            self.named = core_holds(v);
        }
        if core_holds(v) {
            self.add(Judgment {
                verdict: v.clone(),
                fix,
                relabelled: fix == Some(true),
            });
        }
    }

    /// What stands of them and `with`, the judgment with your correction.
    fn over(&self, with: &Judgment) -> Judgment {
        match &self.hold {
            Some(core) if self.named && !with.core_holds() => core.clone(),
            Some(core) => core.clone().join(with.clone()),
            None => with.clone(),
        }
    }
}

/// The judgments of a commit over a torrent you corrected. Your correction
/// decides over your own rules and the packs; [`CoreHolds`] stand over it.
#[derive(Debug, Clone)]
struct Corrected {
    /// Without your correction, as any other commit is judged.
    plain: Judgment,
    /// With it.
    with: Judgment,
}

/// A judged batch, ready for its transaction: what one commit writes,
/// with the funnel's and rollups' counts drained for it. A write that
/// fails keeps it whole ([`Writer::retained`]) until it lands (PIPE-03).
pub(crate) struct Ingest {
    committing: Vec<Committing>,
    /// Where the cache files start in `committing`: the leased results
    /// come first.
    first_cache: usize,
    /// Each cache file's index in the cache batch it came in, in order.
    cache_ids: Vec<usize>,
    touches: Vec<Discovery>,
    swarm: Vec<SwarmUpdate>,
    events: Vec<Event>,
    cohorts: Vec<CohortCount>,
    /// The rollups drained for the batch, with the funnel's transitions
    /// by event time already added ([`crate::rollups::funnel_events`]), so
    /// a retry never counts them twice.
    counters: Vec<Counter>,
    /// The saved queue's rows that go with `cohorts` ([`crate::books`]).
    rows: Rows,
    class_gen: Option<i64>,
    lists_epoch: i64,
    /// The core epoch of the engine that judged the batch, read with
    /// `lists_epoch` ([`lodestar_store::WriteBatch::core_epoch`]).
    core_epoch: i64,
    /// The filter's version the batch was judged under: a try under
    /// newer rules judges it again first ([`judge_again`]).
    judged_under: u64,
    /// A cache batch's claims, by the file's index there, taken once the
    /// file is stored ([`Writer::found_cached`]).
    cache_claims: Vec<Option<Discovery>>,
}

impl Ingest {
    /// The batch without the entries at `written`, in order: what's left
    /// to write after a partial write.
    fn unwritten(self, written: &[usize]) -> Ingest {
        let first_cache = self.first_cache;
        let mut committing = Vec::new();
        let mut cache_ids = Vec::new();
        let mut leased = 0;
        for (i, c) in self.committing.into_iter().enumerate() {
            if written.contains(&i) {
                continue;
            }
            if i < first_cache {
                leased += 1;
            } else {
                cache_ids.push(self.cache_ids[i - first_cache]);
            }
            committing.push(c);
        }
        Ingest {
            committing,
            first_cache: leased,
            cache_ids,
            ..self
        }
    }

    /// Results under a lease, and cache files.
    fn counts(&self) -> (u64, u64) {
        let cache = self.committing.iter().filter(|c| !c.leased).count() as u64;
        (self.committing.len() as u64 - cache, cache)
    }
}

/// A batch whose write failed, waiting to be tried again (PIPE-03).
pub(crate) struct Retained {
    batch: Ingest,
    /// Its results' bytes ([`crate::stages::RESULTS_BYTES`]), counted
    /// until it's written or lost.
    charges: Vec<crate::stages::Charge>,
}

/// A write that didn't land: what's left of the batch, and whether the
/// error is one a later try can get past ([`transient`]).
pub(crate) struct Failed {
    batch: Box<Ingest>,
    transient: bool,
    /// It only met a correction set since it was judged: not counted yet.
    moved: bool,
    /// Writing it panicked ([`Writer::lose`]).
    panicked: bool,
}

/// A store error worth trying the same batch again for (PIPE-03): the
/// lock held past the busy timeout, a full disk, an I/O error. Anything
/// else (a value the store refuses, a row it can't read, a constraint)
/// would fail the same way on every try: that batch is lost at once, as
/// before, so one batch can't stop ingest until a restart.
fn transient(e: &lodestar_store::Error) -> bool {
    use lodestar_store::rusqlite::ErrorCode;
    if moved(e) {
        return true;
    }
    matches!(
        e,
        lodestar_store::Error::Sqlite(s) if matches!(
            s.sqlite_error_code(),
            Some(
                ErrorCode::DatabaseBusy
                    | ErrorCode::DatabaseLocked
                    | ErrorCode::DiskFull
                    | ErrorCode::SystemIoFailure
            )
        )
    )
}

/// The write met a correction set since it was judged: the next try reads
/// it.
fn moved(e: &lodestar_store::Error) -> bool {
    matches!(e, lodestar_store::Error::CorrectionsMoved)
}

/// The step panicked, and that was caught ([`crate::caught::step`]).
fn panicked(e: &lodestar_store::Error) -> bool {
    matches!(e, lodestar_store::Error::Panicked)
}

/// A test hook run in the write's own task just before the transaction:
/// `Some` fails the write with that error, as a busy or full store would.
#[cfg(test)]
pub(crate) type FailHook = Arc<dyn Fn(&mut Store) -> Option<lodestar_store::Error> + Send + Sync>;

/// What a transaction did, for the async side to account.
struct Outcome {
    /// Per stored or already-stored result: (index, new?, swarm hashes).
    stored: Vec<(usize, i64, bool, Vec<InfoHash>)>,
    /// Promoted results, by index, with the cohort and source their
    /// torrent row records (the item's first sighting and finder): the
    /// funnel's Stored stage goes there, where Insights counts it
    /// searchable (`Store::promote`).
    promoted_as: Vec<(usize, i64, SourceId)>,
    /// The batch's write failed after its promotions committed: only
    /// those (and promotion holds) are in `stored` and `blocked`.
    failed: Option<lodestar_store::Error>,
    /// Results the authoritative blocklist rejected.
    blocked: Vec<usize>,
    /// Stored torrents the batch's holds deleted with them.
    deleted: Vec<i64>,
    /// Results the store refused: every source that found them had
    /// stopped (`Inserted::Refused`, SRC-14b). Never stored.
    refused: Vec<usize>,
    /// Per touch: the torrent's id, if the store had it.
    touched: Vec<Option<i64>>,
    /// Per swarm update: whether its torrent still exists.
    swarm: Vec<bool>,
    /// The classification rules changed under the batch (§20.9).
    stale_class: bool,
    /// A stored torrent you corrected was rewritten and is marked for the
    /// backfill ([`corrected_marked`]).
    corrected: bool,
}

impl Writer {
    /// Runs until the pool has stopped (its output closes), then persists
    /// the final queue and returns the store, with what its stop couldn't
    /// save. It records no stop event: the caller does, last, once every
    /// save has worked (X-stop-clean-on-save-fail).
    pub async fn run(mut self, mut io: WriterIo) -> Stopped {
        self.arm_adult_mark();
        let start = Instant::now() + self.cfg.flush_every;
        let mut flush = interval_at(start, self.cfg.flush_every);
        // A reloaded engine (a change to your rules, the packs or the
        // core) is noticed within this, not at the next flush.
        let mut engine_look = interval_at(Instant::now() + ENGINE_LOOK, ENGINE_LOOK);
        engine_look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // `errors` when the stop began: a batch the stop loses from then
        // on leaves it unclean.
        let mut at_stop: Option<u64> = None;
        let scan_wake = self.change_scan.waker();
        loop {
            // Unbiased, so a steady stream of fetches can't starve the
            // rediscoveries or the flush. While a failed batch waits to be
            // written again, no new results, cache files, touches or
            // scrapes are read: their channels fill, and the fetch pool
            // starts no fetch while a result waits for a slot (PIPE-03).
            let open = self.retained.is_none();
            let stopping = self.stopping;
            tokio::select! {
                () = io.stop.requested(), if !stopping => {
                    at_stop = Some(self.stats.errors.load(Ordering::Relaxed));
                    self.stopping = true;
                    self.last_try(&io.retry).await;
                }
                first = io.results.recv(), if open => {
                    let Some(first) = first else { break };
                    // Gathers for at most `batch_wait`, so a batch the
                    // budget keeps short is committed, never waited on.
                    let held =
                        collect(first, &mut io.results, self.cfg.batch_max, self.cfg.batch_wait).await;
                    self.commit_held(held, &io.retry).await;
                }
                Some(first) = io.touches.recv(), if open => {
                    let mut touches = vec![first];
                    while touches.len() < 4 * self.cfg.batch_max {
                        match io.touches.try_recv() {
                            Ok(d) => touches.push(d),
                            Err(_) => break,
                        }
                    }
                    self.commit(Vec::new(), touches, Vec::new(), Vec::new(), &io.retry).await;
                }
                Some(swarm) = io.swarm.recv(), if open => {
                    self.commit(Vec::new(), Vec::new(), swarm, Vec::new(), &io.retry).await;
                }
                Some(first) = io.claims.recv() => {
                    // Up to `batch_max` discoveries and `CLAIMS_STEP_KIB`
                    // of claims, so one step stays short.
                    let mut kib = first.1.num_permits();
                    let mut batch = vec![first];
                    while batch.len() < self.cfg.batch_max
                        && kib < unverified::CLAIMS_STEP_KIB as usize
                    {
                        match io.claims.try_recv() {
                            Ok(d) => {
                                kib += d.1.num_permits();
                                batch.push(d);
                            }
                            Err(_) => break,
                        }
                    }
                    self.ingest_claims(batch).await;
                }
                Some(first) = io.cache.recv(), if open => {
                    let mut batch = vec![first];
                    while batch.len() < self.cfg.batch_max {
                        match io.cache.try_recv() {
                            Ok(c) => batch.push(c),
                            Err(_) => break,
                        }
                    }
                    self.commit_cache(batch, &io.retry).await;
                }
                Some(write) = io.queues.recv() => match write {
                    QueueWrite::Save { rows, done } => {
                        let _ = done.send(self.save_queue(rows).await);
                    }
                    QueueWrite::Ended { keys, done } => {
                        let _ = done.send(self.clear_holders(keys).await);
                    }
                },
                // Always ready until done; the unbiased select gives it a
                // fair share between ingest batches.
                () = std::future::ready(()), if self.backfill_ready() => self.backfill().await,
                () = std::future::ready(()), if self.core_rejudge.yields() && self.candidates.ready() => self.refile_candidates().await,
                () = std::future::ready(()), if self.list_pending.ready() => self.judge_pending().await,
                () = std::future::ready(()), if self.core_rejudge.ready() => self.rejudge_core().await,
                () = std::future::ready(()), if self.gate_claims.ready() => self.judge_gate_claims().await,
                () = std::future::ready(()), if self.key_scan.ready() => self.scan_keys().await,
                () = std::future::ready(()), if self.fills_claim_sigs() => self.fill_claim_sigs().await,
                () = scan_wake.notified() => self.scan_turn().await,
                () = std::future::ready(()), if self.core_rejudge.yields() && self.sweep.ready() => self.refile_unverified().await,
                () = std::future::ready(()), if self.hold_retry.ready() => self.retry_holds().await,
                _ = engine_look.tick() => self.note_engine(),
                _ = flush.tick() => {
                    if self.reenrich.swap(false, Ordering::AcqRel) {
                        self.backfill_after = 0;
                        self.backfill_skipped = Skipped::default();
                        self.backfill_done = false;
                    }
                    self.note_engine();
                    self.candidates.backoff.retry_due(unix_now());
                    self.core_rejudge.backoff.retry_due(unix_now());
                    self.core_rejudge.stall_due(unix_now());
                    self.list_pending.backoff.retry_due(unix_now());
                    // A write may have put torrents aside since: look again.
                    self.list_pending.done = false;
                    self.sweep.backoff.retry_due(unix_now());
                    self.gate_claims.backoff.retry_due(unix_now());
                    self.key_scan.backoff.retry_due(unix_now());
                    self.claim_fill.backoff.retry_due(unix_now());
                    self.backfill_backoff.retry_due(unix_now());
                    self.hold_retry.backoff.retry_due(unix_now());
                    self.ingest_backoff.retry_due(unix_now());
                    self.upkeep.retry_due(unix_now());
                    if self.upkeep.verify.ready() {
                        self.verify(&io.retry).await;
                    }
                    self.flush_counts(&io.retry).await;
                    if self.upkeep.judged.ready() {
                        self.note_judged().await;
                    }
                    self.scan_turn().await;
                    if unix_now() - self.last_purge >= PURGE_EVERY {
                        self.purge().await;
                    }
                    if self.upkeep.age_out.ready() {
                        self.age_out().await;
                    }
                }
            }
        }
        // The scan's readers stop; a restart reads on from what's written.
        let mut scan = std::mem::take(&mut self.change_scan);
        let _ = tokio::task::spawn_blocking(move || scan.stop()).await;
        // A batch from here on (or from the stop's signal) that fails to
        // commit bumps `errors`: the stop's commits then didn't all land.
        let errors = at_stop.unwrap_or_else(|| self.stats.errors.load(Ordering::Relaxed));
        // From here on a write that fails is lost, as before PIPE-03; a
        // batch still waiting (the loop ended without the stop's signal)
        // gets its last try.
        self.stopping = true;
        self.last_try(&io.retry).await;
        let mut failed = Vec::new();
        // Claims already handed over are judged and kept: intake stopped
        // before the writer, so this is bounded by its channel.
        let mut batch = Vec::new();
        while let Ok(d) = io.claims.try_recv() {
            batch.push(d);
            if batch.len() >= self.cfg.batch_max.max(1) {
                self.ingest_claims(std::mem::take(&mut batch)).await;
            }
        }
        if !batch.is_empty() {
            self.ingest_claims(batch).await;
        }
        // Scrape rounds already handed over are kept: the health service
        // stopped before the pipeline's inputs did.
        let mut swarm = Vec::new();
        while let Ok(batch) = io.swarm.try_recv() {
            swarm.extend(batch);
        }
        // None when the pool or the prepare task ended in a panic.
        let queue = io.finish.await.ok();
        let queued = queue.as_ref().map_or(0, Vec::len);
        self.commit(Vec::new(), Vec::new(), swarm, Vec::new(), &io.retry)
            .await;
        // The counts last: every batch before this one has ended its leases.
        self.commit(Vec::new(), Vec::new(), Vec::new(), Vec::new(), &io.retry)
            .await;
        if self.stats.errors.load(Ordering::Relaxed) != errors {
            failed.push(stop_save::COMMIT);
        }
        // Without the queue the saved one stays: an empty save could remove
        // it (`Store::refresh_fetch_queue`, after changes were dropped).
        let saved = match queue {
            Some(queue) => self.save_queue(queue).await,
            None => false,
        };
        if !saved {
            failed.push(stop_save::QUEUE);
        }
        // One more try for holds still waiting, whatever their backoff.
        if !self.hold_retry.holds.is_empty() {
            self.retry_holds().await;
            if !self.hold_retry.holds.is_empty() {
                failed.push(stop_save::HOLDS);
            }
        }
        if !self.note_judged().await {
            failed.push(stop_save::JUDGED);
        }
        let mut store = self.store.take().expect("store");
        let pool = self.core_rejudge.prefetch.take();
        let (store, checkpointed) = tokio::task::spawn_blocking(move || {
            let checkpointed = step(&mut store, "checkpoint", |store| {
                // The re-judge's readers end first; their record goes with
                // them, and a start puts it back from where the pass stands.
                if let Some(pool) = pool {
                    let _ = pool.stop(store);
                }
                store.checkpoint()
            });
            if let Err(e) = &checkpointed {
                lodestar_log::log_event!(
                    crate::log_events::CHECKPOINT_FAILED,
                    error = crate::log_events::store_error(e)
                );
            }
            (store, checkpointed.is_ok())
        })
        .await
        .expect("checkpoint task");
        if !checkpointed {
            failed.push(stop_save::CHECKPOINT);
        }
        Stopped {
            store,
            failed,
            queued,
        }
    }

    /// Rows an always-adult source finds are marked for the backfill in the
    /// commit's own transaction (SRC-13b), so a crash before
    /// [`Writer::adult_by_source`] can't leave one non-adult with no retry.
    fn arm_adult_mark(&mut self) {
        if let Some(store) = self.store.as_mut() {
            store.set_adult_mark(lodestar_store::AdultMark {
                sources: self.adult.0,
                content_type: lodestar_classify::ContentType::Adult.code(),
            });
        }
    }

    /// The authoritative filter check (§19.4, §20.4), on the blocking pool:
    /// it reads the store ([`judge`]).
    async fn judge(&mut self, committing: Vec<Committing>) -> Vec<Committing> {
        if committing.is_empty() {
            return committing;
        }
        let store = self.store.take().expect("store");
        let engine = self.filter.current();
        let (adult, sealer, have) = (self.adult, self.sealer.clone(), self.have.clone());
        let mut flood = std::mem::take(&mut self.flood);
        let (store, flood, committing) = tokio::task::spawn_blocking(move || {
            let committing = judge(
                &store,
                &engine,
                adult,
                sealer.as_deref(),
                &mut flood,
                &have,
                committing,
            );
            (store, flood, committing)
        })
        .await
        .expect("judge task");
        self.store = Some(store);
        self.flood = flood;
        committing
    }

    /// Marks for the backfill the enrichment matches on `ids`, rows this
    /// commit found already stored, whose record it may have rewritten
    /// without them (a partial import's upgrade; ENR-1b), and starts the
    /// pass. A separate transaction after the commit: a crash between them
    /// leaves the kind unpinned until the next rules or parser change.
    async fn mark_rewritten(&mut self, ids: Vec<i64>) {
        // Skipped while no adult-enrichment source is listed (ENR-1c). A
        // match stored in an earlier run under a source no longer listed
        // isn't re-marked then; it keeps its kind until the next rules or
        // parser change (decisions file).
        if ids.is_empty() || self.enrichers.is_empty() {
            return;
        }
        let mut store = self.store.take().expect("store");
        let (store, result, fallback) = tokio::task::spawn_blocking(move || {
            let result = step(&mut store, "mark", |store| {
                crate::enrich::mark_matched(store, &ids)
            });
            // Failed (a busy claims read): mark them all, as
            // `adult_by_source` does, so the backfill finds out (ENR-1c).
            let fallback = result.is_err().then(|| {
                step(&mut store, "mark_again", |store| {
                    store.mark_unenriched(&ids)
                })
            });
            (store, result, fallback)
        })
        .await
        .expect("mark task");
        self.store = Some(store);
        match fallback {
            Some(Ok(_)) => self.reenrich.store(true, Ordering::Release),
            // Both failed: the rows keep their kind until the next rules or
            // parser change re-marks them.
            Some(Err(e)) => lodestar_log::log_event!(
                crate::log_events::ENRICHMENT_FAILED,
                error = crate::log_events::store_error(&e)
            ),
            None => {}
        }
        match result {
            Ok(marked) if !marked.is_empty() => self.reenrich.store(true, Ordering::Release),
            Ok(_) => {}
            Err(e) => {
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::ENRICHMENT_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// Classifies as adult the stored torrents among `ids` that an
    /// always-adult source has just found ([`crate::enrich::adult_by_source`]),
    /// marking what it holds for intake before its write.
    async fn adult_by_source(&mut self, ids: Vec<i64>) {
        if ids.is_empty() || self.adult.is_empty() {
            return;
        }
        let store = self.store.take().expect("store");
        let filter = self.filter.clone();
        let sealer = self.sealer.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let held = self.held.clone();
        let adult = self.adult;
        let (store, result, marked) = tokio::task::spawn_blocking(move || {
            let mut store = store;
            let ctx = crate::enrich::Backfill {
                filter: Some(&filter),
                sealer: sealer.as_deref(),
                quarantine_secs,
                adult,
            };
            let pending = std::cell::RefCell::new(None);
            let mark = |_st: &Store, hs: &[[u8; 20]]| {
                *pending.borrow_mut() = Some(held.pend(hs));
            };
            let result = step(&mut store, "source_adult", |store| {
                crate::enrich::adult_by_source(store, &ids, &ctx, &mark)
            });
            hold_committed(&store, pending.into_inner(), false);
            // Failed: the backfill applies the same once it reaches them.
            // If even the mark fails, the next sighting tries again.
            let mut mark = || {
                step(&mut store, "mark_again", |store| {
                    store.mark_unenriched(&ids)
                })
            };
            let marked = result.is_err() && mark().is_ok();
            (store, result, marked)
        })
        .await
        .expect("source adult task");
        self.store = Some(store);
        if marked {
            self.reenrich.store(true, Ordering::Release);
        }
        match result {
            Ok(b) => {
                if b.rejected {
                    // Marked for the backfill, which applies the same.
                    self.reenrich.store(true, Ordering::Release);
                }
                self.stats
                    .enriched
                    .fetch_add(b.enriched as u64, Ordering::Relaxed);
            }
            Err(e) => {
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::ENRICHMENT_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// One bounded step of the unverified tier's age-out: BitTorrent items
    /// no source has reported for
    /// [`BT_MAX_AGE`](lodestar_store::unverified::BT_MAX_AGE), least
    /// recently reported first, counted. Runs each flush; a step finds
    /// nothing due without taking the write lock.
    async fn age_out(&mut self) {
        let now = unix_now();
        let mut store = self.store.take().expect("store");
        let (store, result) = tokio::task::spawn_blocking(move || {
            let r = step(&mut store, "age_out", |store| {
                store.age_out_unverified(now, lodestar_store::unverified::MAX_PURGE_STEP)
            });
            (store, r)
        })
        .await
        .expect("age-out task");
        self.store = Some(store);
        self.upkeep.age_out.note(&result);
        match result {
            Ok(aged) => self
                .stats
                .unverified
                .count_evicted(lodestar_store::unverified::Evicted {
                    aged: aged as u64,
                    ..Default::default()
                }),
            Err(e) => {
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::STORE_WRITE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// Removes expired quarantine (its keys become fetchable again, except
    /// adult holds, which stay refused as tombstones) and filter hits past
    /// their retention.
    async fn purge(&mut self) {
        let now = unix_now();
        self.last_purge = now;
        let hits_before = now - self.cfg.hits_secs;
        let mut store = self.store.take().expect("store");
        let held = self.held.clone();
        let (store, result) = tokio::task::spawn_blocking(move || {
            let r = step(&mut store, "purge", |store| {
                let r = store.purge_filter(now, hits_before);
                // Only what nothing holds again since: a batch on another
                // connection may have held an expired hash anew.
                let _ = store.sync_floor_lists();
                // With the hashes paired with them, which a hold counts for too.
                if let Ok((expired, _)) = &r
                    && let Err(e) = store.swarm_partners(expired).and_then(|partners| {
                        let all = [&expired[..], &partners[..]].concat();
                        held.remove_released(&all, |hs| store.held_among(hs))
                    })
                {
                    lodestar_log::log_event!(
                        crate::log_events::FILTER_PURGE_FAILED,
                        error = crate::log_events::store_error(&e)
                    );
                }
                let snaps = store.purge_snapshots(now, hits_before);
                for s in &snaps.expired {
                    let days = lodestar_store::snapshots::RETAIN_DAYS;
                    lodestar_log::log_event!(
                        crate::log_events::SNAPSHOT_EXPIRED,
                        what = s.kind.describe(),
                        path = lodestar_log::Path::new(&s.path),
                        days = days
                    );
                }
                // Failing closed: a snapshot whose identify claims couldn't be
                // checked against their terms is deleted, and named here.
                for path in &snaps.unchecked {
                    lodestar_log::log_event!(
                        crate::log_events::SNAPSHOT_UNCHECKED,
                        path = lodestar_log::Path::new(path)
                    );
                }
                // A snapshot stuck on an error the purge retries, at most once
                // a day each.
                for (path, error) in &snaps.stuck {
                    lodestar_log::log_event!(
                        crate::log_events::SNAPSHOT_STUCK,
                        path = lodestar_log::Path::new(path),
                        error = *error
                    );
                }
                // Their text names paths and errors: counted, not repeated.
                if !snaps.warnings.is_empty() {
                    lodestar_log::log_event!(
                        crate::log_events::SNAPSHOT_PURGE_PROBLEMS,
                        count = snaps.warnings.len()
                    );
                }
                r
            });
            (store, r)
        })
        .await
        .expect("purge task");
        self.store = Some(store);
        match result {
            Ok(_) => {}
            Err(e) => lodestar_log::log_event!(
                crate::log_events::FILTER_PURGE_FAILED,
                error = crate::log_events::store_error(&e)
            ),
        }
    }

    /// The flush tick's write: the counts since the last one, or the
    /// waiting batch once its backoff ends. With nothing to write, nothing
    /// waiting and no write failed lately, it notes when it looked, so a
    /// quiet node isn't taken for a stalled one (`stale_of` in
    /// `lodestar_api::insights`).
    async fn flush_counts(&mut self, retry: &mpsc::Sender<Discovery>) {
        if self.retained.is_some() {
            if self.ingest_backoff.ready() {
                self.retry_retained(retry).await;
            }
            return;
        }
        let Some(batch) = self.prepare(vec![], vec![], vec![], vec![], vec![]).await else {
            let now = unix_now();
            if self.hold_retry.holds.is_empty() && !self.stats.write_failures.just_failed(now) {
                self.stats.last_idle.store(now as u64, Ordering::Relaxed);
            }
            return;
        };
        if let Err(failed) = self.write(batch, retry).await {
            self.retain(failed);
        }
    }

    async fn commit(
        &mut self,
        results: Vec<Results>,
        touches: Vec<Discovery>,
        swarm: Vec<SwarmUpdate>,
        events: Vec<Event>,
        retry: &mpsc::Sender<Discovery>,
    ) {
        self.commit_all(
            results,
            Vec::new(),
            touches,
            swarm,
            events,
            Vec::new(),
            retry,
        )
        .await;
    }

    /// [`Writer::commit`], with `cache`'s lease-free files committed in the
    /// same transaction. Returns those of them it stored: the index in
    /// `cache`, the torrent's id, whether it's a new row, and whether it
    /// was committed as `private_source` (read from the store at judging).
    /// `None` when the write failed: the batch is kept
    /// ([`Writer::retained`]) and tried again (PIPE-03).
    // `claims` are `cache`'s, one each, carried with the batch until its
    // files are stored.
    #[allow(clippy::too_many_arguments)]
    async fn commit_all(
        &mut self,
        results: Vec<Results>,
        cache: Vec<Committing>,
        touches: Vec<Discovery>,
        swarm: Vec<SwarmUpdate>,
        events: Vec<Event>,
        claims: Vec<Discovery>,
        retry: &mpsc::Sender<Discovery>,
    ) -> Option<Vec<(usize, i64, bool, bool)>> {
        debug_assert!(
            self.retained.is_none(),
            "nothing new is committed while a batch waits"
        );
        let Some(mut batch) = self.prepare(results, cache, touches, swarm, events).await else {
            return Some(Vec::new());
        };
        batch.cache_claims = claims.into_iter().map(Some).collect();
        match self.write(batch, retry).await {
            Ok(stored) => Some(stored),
            Err(failed) => {
                self.retain(failed);
                None
            }
        }
    }

    /// Fences, judges and drains what a commit writes: its results, under
    /// current leases only; a cache's files after them; and the funnel's
    /// and rollups' counts since the last flush. `None` when there is
    /// nothing to write.
    async fn prepare(
        &mut self,
        results: Vec<Results>,
        cache: Vec<Committing>,
        touches: Vec<Discovery>,
        swarm: Vec<SwarmUpdate>,
        events: Vec<Event>,
    ) -> Option<Ingest> {
        // Fencing (§19.3): only results under a current lease count. A
        // stale one comes from a holder whose lease expired; the key's new
        // holder will deliver it.
        let delivered = results.len();
        let mut committing: Vec<Committing> = results
            .into_iter()
            .filter_map(|r| {
                let lease = self
                    .coordinator
                    .current(&r.key, r.token)
                    .filter(|l| l.holder == r.worker)?;
                Some(Committing::new(r, lease, true))
            })
            .collect();
        self.gate
            .exclude(Excluded::Duplicate, (delivered - committing.len()) as u64);
        // A cache's files follow the leased results: `cache`'s index `j`
        // is `first_cache + j` below.
        let first_cache = committing.len();
        committing.extend(cache);
        // The classification rules' generation before the rules
        // themselves: a batch judged under rules older than the store's
        // generation is marked for enriching again (§20.9).
        let class_gen = self.store.as_ref().and_then(|s| s.class_gen().ok());
        // The lists and core epochs before the rules that judge the batch:
        // what they judged is put aside when the store's lists, or your
        // rules and the packs, moved past them.
        let (lists_epoch, core_epoch) = {
            let e = self.filter.current();
            (e.lists_epoch, e.core_epoch)
        };
        // Read before judging: a change in between judges it again on
        // its first try, which costs nothing but a second look.
        let judged_under = self.filter.current().version;
        let committing = self.judge(committing).await;
        // The counts, and the saved rows that go with them, wait for the
        // flush tick, whose batch is empty: written with every batch, they'd
        // cost more of the disk than the torrents. A batch takes them only
        // when the tick is late.
        let flush = committing.is_empty() && touches.is_empty() && swarm.is_empty()
            || (self.flushed).is_none_or(|at| at.elapsed() >= 2 * self.cfg.flush_every);
        let Taken {
            cohorts,
            mut counters,
            rows,
        } = if flush {
            let now = self.coordinator.books.drain(&self.funnel, &self.rollups);
            let taken = self.owed.with(now);
            if !(taken.cohorts.is_empty() && taken.counters.is_empty() && taken.rows.is_empty()) {
                self.flushed = Some(Instant::now());
            }
            taken
        } else {
            Taken::default()
        };
        // The same transitions by event time, at the flush (B11b).
        counters.extend(crate::rollups::funnel_events(&cohorts, unix_now()));
        if committing.is_empty()
            && touches.is_empty()
            && swarm.is_empty()
            && events.is_empty()
            && cohorts.is_empty()
            && counters.is_empty()
            && rows.is_empty()
        {
            return None;
        }
        let cache_ids = (0..committing.len() - first_cache).collect();
        Some(Ingest {
            committing,
            first_cache,
            cache_ids,
            touches,
            swarm,
            events,
            cohorts,
            counters,
            rows,
            class_gen,
            lists_epoch,
            core_epoch,
            judged_under,
            cache_claims: Vec::new(),
        })
    }

    /// [`Writer::write_once`], tried again at once while all that fails it
    /// is a correction set since it was judged: the next try reads it. One
    /// that keeps meeting them is counted as any failed write.
    async fn write(
        &mut self,
        batch: Ingest,
        retry: &mpsc::Sender<Discovery>,
    ) -> Result<Vec<(usize, i64, bool, bool)>, Failed> {
        let mut out = self.write_once(batch, retry).await;
        for _ in 1..CORRECTION_TRIES {
            match out {
                Err(Failed {
                    batch, moved: true, ..
                }) => out = self.write_once(*batch, retry).await,
                _ => return out,
            }
        }
        if let Err(Failed { moved: true, .. }) = &out {
            self.write_failed(&lodestar_store::Error::CorrectionsMoved);
        }
        out
    }

    /// One try at writing `batch`. The leases are checked again first, in
    /// the write's own task: a result whose lease moved while the batch
    /// waited is dropped, as the fence drops any stale result. On a
    /// failed write the batch comes back whole (`Err`), its counts
    /// included; on a partial one (its promotions committed, the rest
    /// not), what was written is accounted and the rest comes back. `Ok`:
    /// the cache files stored, as [`Writer::commit_all`] returns them.
    async fn write_once(
        &mut self,
        batch: Ingest,
        retry: &mpsc::Sender<Discovery>,
    ) -> Result<Vec<(usize, i64, bool, bool)>, Failed> {
        let Ingest {
            committing,
            first_cache,
            cache_ids,
            touches,
            swarm,
            events,
            cohorts,
            counters,
            rows,
            class_gen,
            lists_epoch,
            core_epoch,
            judged_under,
            cache_claims,
        } = batch;
        let mut store = self.store.take().expect("store");
        let now = unix_now();
        let quarantine_until = now + self.cfg.quarantine_secs;
        let backfill_until = self.cfg.backfill_until;
        let held = self.held.clone();
        let stats = self.stats.clone();
        let coordinator = self.coordinator.clone();
        #[cfg(test)]
        let fail_write = self.fail_writes.clone();
        // Promotion judges the item's stored claims again under these rules.
        let engine = self.filter.current();
        let sealer = self.sealer.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let adult = self.adult;
        #[cfg(test)]
        let (between, marked, filter) = (self.between, self.marked, self.filter.clone());
        let joined = tokio::task::spawn_blocking(move || {
            // Your corrections, read again when they may have changed since
            // it was judged, or couldn't be read then: each result is
            // judged with the one in force. A read that fails fails the
            // try, as any read of the write's own does.
            let mut committing = committing;
            let (corrections_gen, unread) = match store.class_gen() {
                Ok(g) => {
                    let moved = class_gen != Some(g);
                    let read = step(&mut store, "corrections", |store| {
                        refresh_corrections(
                            store,
                            &engine,
                            sealer.as_deref(),
                            &mut committing,
                            moved,
                            engine.version != judged_under,
                        )
                    });
                    (Some(g), read.err())
                }
                Err(e) => (None, Some(e)),
            };
            // Fencing again (§19.3), on every try: a remote worker's lease
            // may have expired, and the key gone to another holder, while
            // the batch waited. Only cache files (no lease) follow the
            // results, so `first_cache` moves down by what's dropped.
            let (committing, fenced): (Vec<Committing>, Vec<Committing>) =
                committing.into_iter().partition(|c| {
                    !c.leased
                        || coordinator
                            .current(&c.results.key, c.results.token)
                            .is_some_and(|l| l.holder == c.results.worker)
                });
            let first_cache = first_cache - fenced.len();
            // A cache file's private mark, read again on every try: a
            // private source may have stored its key while the batch
            // waited, and the commit must never make it public (§18.7).
            let mut committing = committing;
            for c in committing.iter_mut().filter(|c| !c.leased) {
                c.results.private_source |=
                    crate::caught::unwound(|| stored_private(&store, &c.results)).unwrap_or(true);
            }
            // Judged under rules that changed while it waited: a rule added
            // since applies to it (PIPE-03).
            if engine.version != judged_under {
                judge_again(&engine, sealer.as_deref(), &mut committing);
            }
            let judged_under = engine.version;
            // Marked before the commit, so intake refuses them from before
            // the store holds them (`2026-10-31-B-held-precommit.md`).
            let holding: Vec<[u8; 20]> = committing
                .iter()
                .filter(|c| {
                    matches!(
                        c.verdict.as_ref().map(|h| h.action),
                        Some(Action::Drop | Action::Quarantine)
                    )
                })
                .flat_map(|c| c.results.torrent.swarm_hashes().map(|h| h.0))
                .collect();
            // Held since it was judged, before this batch marks its own: a
            // claim's hold (SRC-2), a report, a list. Its verified metadata
            // passed, but nothing is stored under a held hash.
            let refused: Vec<bool> = committing
                .iter()
                .map(|c| {
                    c.results
                        .torrent
                        .swarm_hashes()
                        .any(|h| held.contains(&h.0))
                })
                .collect();
            let pending = (!holding.is_empty()).then(|| held.pend(&holding));
            // A promotion that a claim now holds marks its hashes as the
            // batch's own holds are marked: before its write.
            let promo_pending = std::cell::RefCell::new(Vec::new());
            let mark = |_st: &Store, hs: &[[u8; 20]]| {
                promo_pending.borrow_mut().push(held.pend(hs));
                #[cfg(test)]
                if let Some(f) = marked {
                    f(_st, &held, &filter, hs);
                }
            };
            let promo = Promo {
                engine: &engine,
                lists_epoch,
                core_epoch,
                ctx: unverified::Ctx {
                    sealer: sealer.as_deref(),
                    quarantine_secs,
                    adult,
                    ..Default::default()
                },
                stats: &stats.unverified,
                mark: &mark,
            };
            #[cfg(test)]
            if let (Some(f), Some(_)) = (marked, &pending) {
                f(&store, &held, &filter, &holding);
            }
            let mut result = match unread {
                Some(e) => Err(e),
                None => step(&mut store, "commit", |store| {
                    #[cfg(test)]
                    if let Some(e) = fail_write.as_ref().and_then(|f| f(store)) {
                        return Err(e);
                    }
                    transaction(
                        store,
                        &committing,
                        &touches,
                        &swarm,
                        &cohorts,
                        &counters,
                        &rows,
                        &events,
                        backfill_until,
                        now,
                        quarantine_until,
                        class_gen,
                        corrections_gen,
                        &refused,
                        &promo,
                    )
                }),
            };
            if let Ok(o) = &mut result {
                o.corrected =
                    crate::caught::unwound(|| corrected_marked(&store, &o.stored)).unwrap_or(true);
            }
            // SP-4's signatures this batch added (RP-5), in one row: after
            // the batch, whether or not it committed, so the set in memory
            // and the store agree. A failed write stays pending for the
            // next batch's flush.
            if let Err(e) = step(&mut store, "spam_sigs", |store| {
                engine.spam_sigs.flush(store)
            }) {
                lodestar_log::log_event!(
                    crate::log_events::STORE_WRITE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
            // Rows dropped because memory held as many as it can (never,
            // in practice), by this batch or a release since.
            for n in engine.spam_sigs.take_dropped() {
                lodestar_log::log_event!(
                    crate::log_events::FILTER_RULE_SKIPPED,
                    what = "sp4_row",
                    rule = n,
                    reason = "rows_full"
                );
            }
            let promo_pending = promo_pending.into_inner();
            #[cfg(test)]
            if let Some(f) = between
                && (pending.is_some() || !promo_pending.is_empty())
            {
                f(&mut store, &held, &filter);
            }
            // Committed or rolled back: the store says which hold.
            hold_committed(&store, pending, true);
            for p in promo_pending {
                hold_committed(&store, Some(p), true);
            }
            (
                store,
                Ingest {
                    committing,
                    first_cache,
                    cache_ids,
                    touches,
                    swarm,
                    events,
                    cohorts,
                    counters,
                    rows,
                    class_gen,
                    lists_epoch,
                    core_epoch,
                    judged_under,
                    cache_claims: Vec::new(),
                },
                fenced,
                result,
            )
        })
        .await
        .expect("writer transaction task");
        let (store, mut batch, fenced, result) = joined;
        batch.cache_claims = cache_claims;
        self.store = Some(store);
        // Their lease moved while the batch waited: the key's new holder
        // delivers it. Never written, so their holds go to the retry.
        if !fenced.is_empty() {
            self.gate.exclude(Excluded::Duplicate, fenced.len() as u64);
            self.hold_retry.queue(commit_holds(&fenced, &[]));
        }
        let outcome = match result {
            Ok(mut o) => {
                if let Some(e) = o.failed.take() {
                    // Its promotions committed in their own transactions:
                    // they're accounted below. The rest, the batch's
                    // touches, scrapes, events and counts included, waits
                    // to be tried again (PIPE-03), if the error allows.
                    if !moved(&e) {
                        self.write_failed(&e);
                    }
                    let written: Vec<usize> = o
                        .stored
                        .iter()
                        .map(|s| s.0)
                        .chain(o.blocked.iter().copied())
                        .collect();
                    let (mut batch, stored) =
                        self.finish(batch, Vec::new(), Vec::new(), o, retry).await;
                    let mut claims = std::mem::take(&mut batch.cache_claims);
                    self.found_cached(&mut claims, stored).await;
                    let mut rest = batch.unwritten(&written);
                    rest.cache_claims = claims;
                    return Err(Failed {
                        batch: Box::new(rest),
                        transient: transient(&e),
                        moved: moved(&e),
                        panicked: panicked(&e),
                    });
                } else if !batch.committing.is_empty() {
                    // A batch of torrents went through. A transaction of
                    // touches, swarm updates or counters alone doesn't end
                    // the run: on a nearly full disk it can fit where a
                    // batch won't.
                    self.stats.write_failures.succeeded();
                }
                o
            }
            Err(e) => {
                // Nothing written; the batch and its counts wait to be
                // tried again, if the error allows, and its leases stay
                // held (PIPE-03).
                if !moved(&e) {
                    self.write_failed(&e);
                }
                return Err(Failed {
                    batch: Box::new(batch),
                    transient: transient(&e),
                    moved: moved(&e),
                    panicked: panicked(&e),
                });
            }
        };
        let touches = std::mem::take(&mut batch.touches);
        let swarm = std::mem::take(&mut batch.swarm);
        let (mut batch, stored) = self.finish(batch, touches, swarm, outcome, retry).await;
        let mut claims = std::mem::take(&mut batch.cache_claims);
        Ok(self.found_cached(&mut claims, stored).await)
    }

    /// Counts and logs a batch's write that failed.
    fn write_failed(&self, e: &lodestar_store::Error) {
        self.stats.errors.fetch_add(1, Ordering::Relaxed);
        self.stats.write_failures.failed(unix_now());
        lodestar_log::log_event!(
            crate::log_events::STORE_WRITE_FAILED,
            error = crate::log_events::store_error(e)
        );
    }

    /// Accounts a write's `outcome` for `batch`: the have-filter, the
    /// gate, the funnel, the leases, holds, rediscoveries and scrapes.
    /// Hands `batch` back with the cache files stored, by their index in
    /// the cache batch they came in.
    async fn finish(
        &mut self,
        batch: Ingest,
        touches: Vec<Discovery>,
        swarm: Vec<SwarmUpdate>,
        outcome: Outcome,
        retry: &mpsc::Sender<Discovery>,
    ) -> (Ingest, Vec<(usize, i64, bool, bool)>) {
        let committing = &batch.committing;
        let first_cache = batch.first_cache;
        self.stats.transactions.fetch_add(1, Ordering::Relaxed);
        if outcome.stale_class || outcome.corrected {
            // Its torrents are marked: enrich them in another pass.
            self.reenrich.store(true, Ordering::Release);
        }
        self.stats
            .last_commit
            .store(unix_now() as u64, Ordering::Relaxed);
        #[cfg(test)]
        if let Some(f) = &self.before_leases {
            f();
        }
        // The have-filter learns the keys before their leases end, so a
        // rediscovery in between is held, never claimed and fetched again.
        for (_, _, _, hashes) in &outcome.stored {
            for h in hashes {
                self.have.insert(h);
            }
        }
        // Promoted under their own ids, below every watermark: published
        // for whatever follows them (SRC-2b's percolator pickup).
        let kept: Vec<i64> = outcome
            .promoted_as
            .iter()
            .filter_map(|&(i, _, _)| {
                outcome
                    .stored
                    .iter()
                    .find(|(j, _, new, _)| *j == i && *new)
                    .map(|&(_, id, _, _)| id)
            })
            .collect();
        self.stats.unverified.promoted_hook.publish(&kept);
        // Stored torrents an always-adult source found that may not be
        // stored as adult yet: merged into, or seen again.
        let mut adult_ids: Vec<i64> = outcome
            .stored
            .iter()
            .filter(|(i, _, _, _)| committing[*i].results.source_adult)
            .map(|&(_, id, _, _)| id)
            .collect();
        // Rows already stored that this commit rewrote (a partial import's
        // upgrade writes prepare's record, which knows no match: ENR-1b).
        let rewritten: Vec<i64> = outcome
            .stored
            .iter()
            .filter(|s| !s.2)
            .map(|s| s.1)
            .collect();
        let committed_at = unix_now();
        let mut cache_stored = Vec::new();
        for (i, id, new, _) in outcome.stored {
            let c = &committing[i];
            // A cache's file: no lease to end, and neither the crawl's
            // funnel nor its gate (SRC-13b).
            if !c.leased {
                if let (true, Some(hot)) = (new, &self.hot) {
                    let at = c.lease.discovered_at.clamp(0, i64::from(u32::MAX - 1));
                    hot.touch(id as u64, at as u32);
                }
                let cs = &self.stats.torrent_cache;
                if new {
                    cs.stored.fetch_add(1, Ordering::Relaxed);
                    if outcome.promoted_as.iter().any(|(j, _, _)| *j == i) {
                        cs.promoted.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    cs.existing.fetch_add(1, Ordering::Relaxed);
                }
                cache_stored.push((
                    batch.cache_ids[i - first_cache],
                    id,
                    new,
                    c.results.private_source,
                ));
                continue;
            }
            // The gate counts what the store says, whether or not the
            // lease is still current below: a new row is new once, and a
            // second delivery of it reads as already stored.
            // A refetch that stores a new row (the imported row was deleted
            // meanwhile) is a recovery, never the network's (B-refetch-funnel).
            let crawled = crate::in_funnel(c.lease.cohort);
            if new {
                let origin = if crawled {
                    Origin::Network
                } else {
                    Origin::Recovery
                };
                self.gate
                    .committed_new(origin, id, c.lease.discovered_at, committed_at);
            } else {
                self.gate.exclude(Excluded::AlreadyStored, 1);
            }
            // A new torrent was last seen when it was discovered, as
            // `torrents.last_seen_at` says: `seen:`, the seen sort and the
            // freshness prior read the hot column, not the row.
            if let (true, Some(hot)) = (new, &self.hot) {
                let at = c.lease.discovered_at.clamp(0, i64::from(u32::MAX - 1));
                hot.touch(id as u64, at as u32);
            }
            let Some(lease) = self.end_lease(c, None) else {
                continue;
            };
            if crawled {
                let (cohort, source) = outcome
                    .promoted_as
                    .iter()
                    .find(|(j, _, _)| *j == i)
                    .map_or((lease.cohort, lease.source), |&(_, c, s)| (c, s));
                self.coordinator.books.ended(&c.results.key, &lease, || {
                    self.funnel.record(cohort, source, Stage::Stored, None);
                });
            }
            if new {
                self.stats.stored.fetch_add(1, Ordering::Relaxed);
                // At the fetch's time, as `torrents.metadata_at` holds it,
                // so `rollup --repair` recounts the same hours (B11b).
                if crawled {
                    self.rollups
                        .add(c.results.metadata_at, metric::STORED, lease.source, 0, 1);
                }
            } else {
                self.stats.existing.fetch_add(1, Ordering::Relaxed);
            }
        }
        // Never stored: not in the have-filter or the hot columns, and the
        // lease ends as an eviction does. The pool remembers the key as
        // recently fetched, so a live source's sighting of it is passed
        // over until that memory rolls over or the next start; then it's
        // fetched and stored as new.
        for i in outcome.refused {
            let c = &committing[i];
            if !c.leased {
                self.stats
                    .torrent_cache
                    .refused
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            }
            self.gate.exclude(Excluded::SourceStopped, 1);
            self.end_lease(c, Some(Loss::Evicted));
        }
        // Held by the store in the write (a hold on its hashes or a hash
        // paired with them): intake refuses those hashes from then on.
        if let Some(store) = self.store.as_ref().filter(|_| !outcome.blocked.is_empty()) {
            let _ = store.sync_floor_lists();
            let hashes: Vec<[u8; 20]> = outcome
                .blocked
                .iter()
                .flat_map(|&i| committing[i].results.torrent.swarm_hashes().map(|h| h.0))
                .collect();
            if let Err(e) = self.held.insert_held(&hashes, |hs| store.held_among(hs)) {
                let error = crate::log_events::store_error(&e);
                lodestar_log::log_event!(crate::log_events::STORE_WRITE_FAILED, error = error);
            }
        }
        for i in outcome.blocked {
            let c = &committing[i];
            if !c.leased {
                self.stats
                    .torrent_cache
                    .held
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let (counter, excluded) = match c.verdict.as_ref().map(|h| h.action) {
                Some(Action::Quarantine) => (&self.stats.quarantined, Excluded::Quarantined),
                _ => (&self.stats.blocked, Excluded::Filtered),
            };
            counter.fetch_add(1, Ordering::Relaxed);
            self.gate.exclude(excluded, 1);
            self.end_lease(c, Some(Loss::Blocked));
        }
        if let Some(hot) = &self.hot {
            for (u, stored) in swarm.iter().zip(&outcome.swarm) {
                if let (true, Some(h)) = (*stored, u.hot()) {
                    let id = u.torrent_id as u64;
                    hot.set_swarm(id, h);
                    let suspect = u.flags & swarm_flags::SUSPECT != 0;
                    hot.set_flags(id, hot_flags::SUSPECT, suspect);
                }
            }
        }
        self.stats.swarm_updates.fetch_add(
            outcome.swarm.iter().filter(|s| **s).count() as u64,
            Ordering::Relaxed,
        );
        for (d, id) in touches.into_iter().zip(outcome.touched) {
            // Deleted by the batch's own hold: neither stored nor retried.
            if id.is_some_and(|id| outcome.deleted.contains(&id)) {
                continue;
            }
            if let Some(id) = id {
                if let Some(s) = &self.sightings {
                    s.offer(id);
                }
                if self.adult.has(d.source) {
                    adult_ids.push(id);
                }
                if let Some(hot) = &self.hot {
                    hot.touch(id as u64, d.at.clamp(0, i64::from(u32::MAX - 1)) as u32);
                }
                if let Some(health) = &self.health {
                    health.rediscovered(id);
                }
                self.stats.rediscovered.fetch_add(1, Ordering::Relaxed);
                self.gate.exclude(Excluded::Rediscovered, 1);
                self.rollups.add(
                    d.at,
                    metric::REDISCOVERED,
                    d.source,
                    i64::from(d.found.strategy),
                    1,
                );
            } else {
                self.stats.false_positives.fetch_add(1, Ordering::Relaxed);
                if retry.try_send(d.clone()).is_err() {
                    self.rollups.add(d.at, metric::DROPPED, d.source, 0, 1);
                }
            }
        }
        #[cfg(test)]
        if self.crash_before_adult {
            return (batch, cache_stored);
        }
        self.adult_by_source(adult_ids).await;
        self.mark_rewritten(rewritten).await;
        if self.have.is_full() {
            self.rebuild_have().await;
        }
        (batch, cache_stored)
    }

    /// The claims of the cache files `stored` (by their index in the
    /// cache batch), taken from `claims` and ingested as the plugin's
    /// claims on what it stored: never on what was held or refused.
    /// Marked private as the commit was: storing them must never make a
    /// torrent public that the commit kept private (`put_one` clears the
    /// mark for a public sighting).
    async fn found_cached(
        &mut self,
        claims: &mut [Option<Discovery>],
        stored: Vec<(usize, i64, bool, bool)>,
    ) -> Vec<(usize, i64, bool, bool)> {
        let mut found = Vec::new();
        for &(j, _, _, private) in &stored {
            if let Some(mut d) = claims.get_mut(j).and_then(Option::take) {
                d.found.private_source = private;
                found.push(d);
            }
        }
        if !found.is_empty() {
            self.ingest_found(found, false).await;
        }
        stored
    }

    /// Commits results from the byte-capped queue. Their bytes stay
    /// counted until they're written: kept with the batch should its write
    /// fail ([`Retained`]), given back once it lands or is lost.
    async fn commit_held(
        &mut self,
        held: Vec<crate::stages::Held<Results>>,
        retry: &mpsc::Sender<Discovery>,
    ) {
        let (batch, charges): (Vec<Results>, Vec<_>) = held
            .into_iter()
            .map(crate::stages::Held::into_parts)
            .unzip();
        self.commit(batch, Vec::new(), Vec::new(), Vec::new(), retry)
            .await;
        if let Some(kept) = self.retained.as_mut() {
            kept.charges.extend(charges);
        }
    }

    /// Keeps a batch whose write failed, to try again after the backoff.
    /// It's lost at once instead, as before PIPE-03 ([`Writer::lose`]),
    /// when the error would only repeat ([`transient`]), once the stop has
    /// begun, or should a batch already wait.
    fn retain(&mut self, failed: Failed) {
        let Failed {
            batch,
            transient,
            panicked,
            ..
        } = failed;
        if !transient || self.stopping || self.retained.is_some() {
            self.lose(*batch, panicked);
            return;
        }
        let now = unix_now();
        self.ingest_backoff.failed_within(now, INGEST_RETRY_MAX);
        self.retained = Some(Retained {
            batch: *batch,
            charges: Vec::new(),
        });
    }

    /// Tries the retained batch again. Landed, the writer reads new work
    /// again; failed, it waits longer (up to [`INGEST_RETRY_MAX`]), or is
    /// lost at once on an error that would only repeat.
    async fn retry_retained(&mut self, retry: &mpsc::Sender<Discovery>) {
        let Some(Retained { batch, charges }) = self.retained.take() else {
            return;
        };
        match self.write(batch, retry).await {
            Ok(_) => self.ingest_backoff.succeeded(),
            Err(Failed {
                batch, transient, ..
            }) if transient && !self.stopping => {
                self.ingest_backoff
                    .failed_within(unix_now(), INGEST_RETRY_MAX);
                self.retained = Some(Retained {
                    batch: *batch,
                    charges,
                });
            }
            Err(Failed {
                batch, panicked, ..
            }) => {
                self.ingest_backoff.succeeded();
                self.lose(*batch, panicked);
            }
        }
    }

    /// The stop: one last try at the retained batch, whatever its backoff.
    /// Failing that, it's lost, as every failed batch was before PIPE-03:
    /// its results counted as store failures, its holds written again
    /// until they are, its leases left held. Returns whether it was lost.
    async fn last_try(&mut self, retry: &mpsc::Sender<Discovery>) -> bool {
        if self.retained.is_none() {
            return false;
        }
        self.retry_retained(retry).await;
        let Some(Retained { batch, .. }) = self.retained.take() else {
            return false;
        };
        self.lose(batch, false);
        true
    }

    /// A batch no try will write: its results counted as store failures
    /// (a cache file as the cache's error), its holds written again until
    /// they are, its leases left held, so its keys aren't fetched again
    /// this run. What the funnel needs of its counts goes with the next
    /// batch; the rest are lost.
    ///
    /// The leases aren't left held when writing it `panicked` (a bug), as
    /// one of its torrents may do that each time. They end as an invalid
    /// torrent's do, so none is handed out again when it expires: a key
    /// found once more is passed over while the pool remembers it, then
    /// fetched once.
    fn lose(&mut self, batch: Ingest, panicked: bool) {
        self.hold_retry.queue(commit_holds(&batch.committing, &[]));
        if panicked {
            for c in batch.committing.iter().filter(|c| c.leased) {
                self.end_lease(c, Some(Loss::Invalid));
            }
        }
        let (leased, cache) = batch.counts();
        self.gate.exclude(Excluded::StoreFailed, leased);
        self.owed.keep(batch.cohorts, &batch.counters, batch.rows);
        self.stats
            .torrent_cache
            .errors
            .fetch_add(cache, Ordering::Relaxed);
    }

    /// Ends a leased result's lease, committed (`None`) or lost: a remote
    /// worker's only for its holder (`LeaseAuthority::commit`, WK-9).
    fn end_lease(&self, c: &Committing, loss: Option<Loss>) -> Option<Lease> {
        let r = &c.results;
        match loss {
            None => self.coordinator.complete_for(r.worker, &r.key, r.token),
            Some(loss) => self
                .coordinator
                .lost_for(r.worker, &r.key, r.token, loss)
                .then_some(c.lease),
        }
    }

    /// Commits a batch of judged torrent-cache files (SRC-13b), the
    /// writer's lease-free entry beside the pool's results:
    /// - **`Store`** commits as verified metadata from the plugin's source,
    ///   through the same transaction, re-judge and promotion as a fetched
    ///   result (an unverified item holding the key is promoted under its
    ///   own id, §18.5). The writer judges it again when the rules moved on
    ///   since [`torrent_cache::judge`], or when an always-adult source
    ///   found it, so it stays adult. Once stored, the file's trackers,
    ///   comment and creation date are stored as that source's claims,
    ///   judged as any source's are.
    /// - **`Held`** is written as a held ingest verdict is (a tombstone or
    ///   quarantine, with the rule id and evidence, and the sealed name of
    ///   a quarantine), with intake told before the write. One held under
    ///   rules that have since changed is judged again under the current
    ///   ones first ([`Writer::rejudge_stale_holds`]); should they change
    ///   once more meanwhile, it's dropped unwritten. One for a torrent
    ///   already stored commits as `Store` does instead: judged with your
    ///   correction of it, and held or stored by that (§20.9).
    /// - **`Refused`** is counted and dropped (the judge task counts it).
    ///
    /// [`torrent_cache::judge`]: crate::torrent_cache::judge
    async fn commit_cache(
        &mut self,
        batch: Vec<crate::torrent_cache::ToCommit>,
        retry: &mpsc::Sender<Discovery>,
    ) {
        use crate::torrent_cache::Judged;
        let batch = self.rejudge_stale_holds(batch).await;
        let over = self.held_over_stored(&batch).await;
        let version = self.filter.current().version;
        let cs = &self.stats.torrent_cache;
        let mut admitted = Vec::new();
        let mut claims = Vec::new();
        let mut holds = Vec::new();
        for (t, over) in batch.into_iter().zip(over) {
            let file = match t.judged {
                Judged::Store(file) => file,
                Judged::Held { file, .. } if over => file,
                Judged::Held {
                    hashes,
                    verdict,
                    version: judged_under,
                    sealed,
                    adult_hold,
                    file: _,
                } => {
                    // Counted as `stale` when it was judged again.
                    let Some(d) = verdict.decision.filter(|_| judged_under == version) else {
                        continue;
                    };
                    let held = match d.action {
                        Action::Drop => Held::Tombstone,
                        Action::Quarantine => Held::Quarantine,
                        // `judge` holds only these two.
                        _ => continue,
                    };
                    holds.push(unverified::Hold {
                        hashes,
                        rule: d.rule.id(),
                        action: d.action.code(),
                        held,
                        sealed,
                        evidence: d.evidence_codes(),
                        adult_hold,
                        core: matches!(d.rule, lodestar_filter::RuleRef::Core(_)),
                        sig: None,
                        listed: false,
                    });
                    continue;
                }
                Judged::Refused(_) => {
                    cs.refused.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            };
            let publisher = t.claims.publisher.clone();
            let found = lodestar_sources::Found::key(file.key, 0)
                .with_claims(t.claims)
                .with_provenance(t.provenance);
            claims.push(Discovery {
                source: t.source,
                found,
                at: t.at,
                reply: false,
            });
            let mut c = Committing::lease_free(*file, t.source, t.at, t.private_source);
            c.publisher = publisher;
            admitted.push(c);
        }
        if !holds.is_empty() {
            self.hold_cache(holds).await;
        }
        if admitted.is_empty() {
            return;
        }
        // The fields outside the info dict go in as the plugin's claims
        // on what it stored, when the write lands ([`Writer::found_cached`]).
        self.commit_all(
            Vec::new(),
            admitted,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            claims,
            retry,
        )
        .await;
    }

    /// Whether each of `batch` is held and a torrent is stored under its
    /// hashes. A read that fails counts as one: the commit reads it again.
    async fn held_over_stored(&mut self, batch: &[crate::torrent_cache::ToCommit]) -> Vec<bool> {
        use crate::torrent_cache::Judged;
        let hashes: Vec<Vec<[u8; 20]>> = batch
            .iter()
            .map(|t| match &t.judged {
                Judged::Held { hashes, .. } => hashes.clone(),
                _ => Vec::new(),
            })
            .collect();
        if hashes.iter().all(Vec::is_empty) {
            return vec![false; batch.len()];
        }
        let store = self.store.take().expect("store");
        let (store, over) = tokio::task::spawn_blocking(move || {
            let stored = |h: &[u8; 20]| store.find(&InfoHash(*h)).map_or(true, |id| id.is_some());
            let n = hashes.len();
            let over =
                crate::caught::unwound(|| hashes.iter().map(|hs| hs.iter().any(stored)).collect())
                    .unwrap_or_else(|_| vec![true; n]);
            (store, over)
        })
        .await
        .expect("cache lookup task");
        self.store = Some(store);
        over
    }

    /// Judges again, on the blocking pool and under the current rules,
    /// each held cache file that was judged under rules that have changed
    /// since: a looser rule set may now store it, a stricter one still
    /// holds it. Counted as `stale`. A file whose judging panics stays
    /// held as it was (counted as an error), never stored; the panic
    /// doesn't reach the writer, whose store the task holds.
    async fn rejudge_stale_holds(
        &mut self,
        mut batch: Vec<crate::torrent_cache::ToCommit>,
    ) -> Vec<crate::torrent_cache::ToCommit> {
        use crate::torrent_cache::Judged;
        let engine = self.filter.current();
        let stale = |t: &crate::torrent_cache::ToCommit| matches!(t.judged, Judged::Held { version, .. } if version != engine.version);
        let n = batch.iter().filter(|t| stale(t)).count();
        if n == 0 {
            return batch;
        }
        self.stats
            .torrent_cache
            .stale
            .fetch_add(n as u64, Ordering::Relaxed);
        let store = self.store.take().expect("store");
        let sealer = self.sealer.clone();
        let parses = self.parses.clone();
        let (store, batch, failed) = tokio::task::spawn_blocking(move || {
            let mut preparer = store.preparer();
            let mut failed = 0u64;
            for t in &mut batch {
                if matches!(t.judged, Judged::Held { version, .. } if version != engine.version) {
                    // A panic judging one file mustn't take the writer
                    // down: it stays held, as it was, under these rules.
                    let judged = crate::caught::unwound(|| {
                        crate::torrent_cache::judge_sealed(
                            &engine,
                            &mut preparer,
                            &parses,
                            sealer.as_deref(),
                            t.key,
                            &t.info_raw,
                            unix_now(),
                        )
                    });
                    match judged {
                        Ok(j) => crate::torrent_cache::rejudge(&mut t.judged, j, engine.version),
                        Err(_) => {
                            failed += 1;
                            preparer = preparer.renewed();
                            if let Judged::Held { version, .. } = &mut t.judged {
                                *version = engine.version;
                            }
                        }
                    }
                }
            }
            (store, batch, failed)
        })
        .await
        .expect("cache rejudge task");
        self.store = Some(store);
        if failed > 0 {
            self.stats
                .torrent_cache
                .errors
                .fetch_add(failed, Ordering::Relaxed);
        }
        batch
    }

    /// Writes held cache files' holds (SRC-13b) as a held ingest verdict is
    /// written: marked for intake first, then the hold, removing the
    /// unverified item under the key in the same transaction.
    async fn hold_cache(&mut self, holds: Vec<unverified::Hold>) {
        let mut store = self.store.take().expect("store");
        let held = self.held.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let n = holds.len() as u64;
        let (store, written, result, holds) = tokio::task::spawn_blocking(move || {
            let now = unix_now();
            let hashes: Vec<[u8; 20]> = holds.iter().flat_map(|h| h.hashes.clone()).collect();
            let pending = held.pend(&hashes);
            // One transaction per hold: those before an error are written.
            let mut written = 0u64;
            let result = step(&mut store, "cache_hold", |store| {
                for h in &holds {
                    let f = h.filtered(now, quarantine_secs);
                    let item = h
                        .hashes
                        .iter()
                        .find_map(|k| store.unverified(Network::Bt, k).transpose())
                        .transpose()?;
                    match item {
                        Some(item) => {
                            let refiled = RefiledUnverified {
                                id: item.id,
                                filtered: Some(f),
                            };
                            store.refile_unverified(&[refiled], || true)?;
                        }
                        None => {
                            store.hold_claims(&[f])?;
                        }
                    }
                    written += 1;
                }
                Ok(())
            });
            // Written or failed: the store says which hold.
            hold_committed(&store, Some(pending), true);
            (store, written, result, holds)
        })
        .await
        .expect("cache hold task");
        self.store = Some(store);
        let cs = &self.stats.torrent_cache;
        cs.held.fetch_add(written, Ordering::Relaxed);
        match result {
            Ok(()) => {}
            Err(e) => {
                // Those not written are written again until they are.
                self.hold_retry
                    .queue(holds.into_iter().skip(written as usize));
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                self.stats.write_failures.failed(unix_now());
                cs.errors.fetch_add(n - written, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::STORE_WRITE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// Writes again the holds a failed commit decided
    /// ([`HoldRetry`]): each with the stored torrents under its hashes
    /// deleted in its own transaction, marked for intake first. Those not
    /// written wait out a backoff and are all tried again.
    async fn retry_holds(&mut self) {
        let mut store = self.store.take().expect("store");
        let held = self.held.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let holds = std::mem::take(&mut self.hold_retry.holds);
        let (store, left, error) = tokio::task::spawn_blocking(move || {
            let now = unix_now();
            let hashes: Vec<[u8; 20]> = holds.iter().flat_map(|h| h.hashes.clone()).collect();
            let pending = held.pend(&hashes);
            // One transaction per hold, every hold each pass: one that
            // keeps failing never holds up the rest. A write, as a commit
            // writes a hold, deletes every stored torrent under its hashes.
            let mut left = Vec::new();
            let mut error = None;
            for h in holds {
                let f = h.filtered(now, quarantine_secs);
                let written = step(&mut store, "hold_retry", |store| {
                    store.write(&WriteBatch {
                        filtered: std::slice::from_ref(&f),
                        hold_sigs: &hold_sig(&h),
                        ..WriteBatch::default()
                    })
                });
                if let Err(e) = written {
                    error.get_or_insert(e);
                    left.push(h);
                }
            }
            // Written or failed: the store says which hold.
            hold_committed(&store, Some(pending), true);
            (store, left, error)
        })
        .await
        .expect("hold retry task");
        self.store = Some(store);
        self.hold_retry.holds = left;
        match error {
            None => self.hold_retry.backoff.succeeded(),
            Some(e) => {
                self.hold_retry.backoff.failed(unix_now());
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                self.stats.write_failures.failed(unix_now());
                lodestar_log::log_event!(
                    crate::log_events::STORE_WRITE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// The backfill has a batch to enrich now: not done, and not waiting
    /// out a store error.
    fn backfill_ready(&self) -> bool {
        // The core re-judge goes first, before any other background pass,
        // except while it waits out a store failure.
        self.core_rejudge.yields() && !self.backfill_done && self.backfill_backoff.ready()
    }

    /// Enriches the next batch of stored torrents that lack an up-to-date
    /// enrichment, and queues them for re-indexing. One pass per start:
    /// torrents arriving through the pipeline are enriched in prepare.
    async fn backfill(&mut self) {
        let store = self.store.take().expect("store");
        let after = self.backfill_after;
        let filter = self.filter.clone();
        let sealer = self.sealer.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let held = self.held.clone();
        let adult = self.adult;
        #[cfg(test)]
        let (between, marked) = (self.between, self.marked);
        let (store, result) = tokio::task::spawn_blocking(move || {
            let mut store = store;
            let ctx = crate::enrich::Backfill {
                filter: Some(&filter),
                sealer: sealer.as_deref(),
                quarantine_secs,
                adult,
            };
            let pending = std::cell::RefCell::new(None);
            let mark = |_st: &Store, hs: &[[u8; 20]]| {
                *pending.borrow_mut() = Some(held.pend(hs));
                #[cfg(test)]
                if let Some(f) = marked {
                    f(_st, &held, &filter, hs);
                }
            };
            let result = step(&mut store, "backfill", |store| {
                crate::enrich::enrich_stored_marking(store, after, BACKFILL_BATCH, &ctx, &mark)
            });
            let pending = pending.into_inner();
            #[cfg(test)]
            if let (Some(f), Some(_)) = (between, &pending) {
                f(&mut store, &held, &filter);
            }
            // Committed, rejected or failed: the store says which hold.
            hold_committed(&store, pending, false);
            (store, result)
        })
        .await
        .expect("backfill task");
        self.store = Some(store);
        match result {
            // The rules changed under the batch: the same batch again.
            Ok(Some(b)) if b.rejected => {}
            Ok(Some(b)) if b.tripped => self.backfill_skipped.stall(
                "backfill",
                &mut self.backfill_after,
                b.last,
                &mut self.backfill_backoff,
            ),
            Ok(Some(b)) => {
                (self.backfill_skipped).through(&mut self.backfill_after, b.last);
                self.backfill_backoff.succeeded();
                self.stats
                    .enriched
                    .fetch_add(b.enriched as u64, Ordering::Relaxed);
            }
            Ok(None) => {
                self.backfill_done = !self.backfill_skipped.back(&mut self.backfill_after);
                self.backfill_backoff.succeeded();
            }
            Err(e) => {
                // The same batch again after a backoff (#282): a transient
                // error doesn't end backfill for the run.
                self.backfill_backoff.failed(unix_now());
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::ENRICHMENT_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// When the rules changed since the candidate sweep started (or
    /// finished), starts it again from the first candidate.
    fn note_engine(&mut self) {
        let version = self.filter.current().version;
        if self.core_rejudge.version != Some(version) {
            // A change to the core may have put the pass due again: look.
            self.core_rejudge.version = Some(version);
            self.core_rejudge.done = false;
            // A pass waiting for this engine goes on at once, and so do
            // the torrents waiting to be judged: their first batch isn't
            // held for a flush tick or a retry.
            self.core_rejudge.backoff.succeeded();
            self.list_pending.done = false;
            self.list_pending.backoff = Backoff::default();
            self.change_scan.engine_changed();
            // A pass may be due: the scan's readers claim nothing until
            // the core re-judge says.
            self.change_scan.permit.set_core(true);
        }
        if self.candidates.version != Some(version) {
            self.candidates = CandidateSweep {
                version: Some(version),
                ..CandidateSweep::default()
            };
        }
        if self.sweep.version != Some(version) {
            self.sweep.restart(version);
        }
        if self.gate_claims.version != Some(version) {
            self.gate_claims.restart(version);
        }
        self.key_scan.note(&self.filter.current());
    }

    /// Judges a batch of discoveries with claims and stores what the rules
    /// let through ([`unverified::ingest`]): filtering comes before
    /// storage, and a hold is marked for intake before its commit.
    async fn ingest_claims(&mut self, claimed: Vec<unverified::Claimed>) {
        // The budget is given back when the batch is done, stored or not.
        let (batch, _permits): (Vec<Discovery>, Vec<_>) = claimed.into_iter().unzip();
        self.ingest_found(batch, true).await;
    }

    /// [`Writer::ingest_claims`]'s work, for discoveries that hold no
    /// budget. `rediscovery`: a sighting of a stored torrent is counted as
    /// a rediscovery (a feed's). A cache's claims on the torrent it has
    /// just stored aren't one (SRC-13b), so they skip that accounting.
    async fn ingest_found(&mut self, batch: Vec<Discovery>, rediscovery: bool) {
        // A cache's claims on the torrent it has just stored are counted
        // at its commit, by their publisher: nothing to note.
        if rediscovery {
            self.flood.note_claims(&batch, &self.have);
        }
        let store = self.store.take().expect("store");
        let filter = self.filter.clone();
        let sealer = self.sealer.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let held = self.held.clone();
        let stats = self.stats.clone();
        let adult = self.adult;
        let (enrichers, reenrich) = (self.enrichers, self.reenrich.clone());
        let consent = self.enricher_consent.clone();
        #[cfg(test)]
        let (between, marked) = (self.between, self.marked);
        let (store, result) = tokio::task::spawn_blocking(move || {
            let mut store = store;
            let engine = filter.current();
            let pending = std::cell::RefCell::new(None);
            let mark = |_st: &Store, hs: &[[u8; 20]]| {
                *pending.borrow_mut() = Some(held.pend(hs));
                #[cfg(test)]
                if let Some(f) = marked {
                    f(_st, &held, &filter, hs);
                }
            };
            let ctx = unverified::Ctx {
                sealer: sealer.as_deref(),
                quarantine_secs,
                adult,
                enrichers,
                filter: Some(&filter),
                reenrich: Some(&reenrich),
                page: None,
                consent: Some(&consent),
            };
            let result = step(&mut store, "claims", |store| {
                unverified::ingest(
                    store,
                    &engine,
                    ctx,
                    &batch,
                    &stats.unverified,
                    unix_now(),
                    &mark,
                )
            });
            let pending = pending.into_inner();
            #[cfg(test)]
            if let (Some(f), Some(_)) = (between, &pending) {
                f(&mut store, &held, &filter);
            }
            // Committed or failed: the store says which hold.
            hold_committed(&store, pending, true);
            (store, result)
        })
        .await
        .expect("claims task");
        self.store = Some(store);
        match result {
            Ok(mut done) => {
                self.stats.transactions.fetch_add(1, Ordering::Relaxed);
                let adult_ids = std::mem::take(&mut done.adult);
                // A feed's sighting of a stored torrent is a rediscovery, as
                // a bare one is in `commit`.
                let touched = if rediscovery {
                    std::mem::take(&mut done.touched)
                } else {
                    Vec::new()
                };
                for (id, at, source, strategy) in touched {
                    if let Some(hot) = &self.hot {
                        hot.touch(id as u64, at.clamp(0, i64::from(u32::MAX - 1)) as u32);
                    }
                    if let Some(health) = &self.health {
                        health.rediscovered(id);
                    }
                    self.stats.rediscovered.fetch_add(1, Ordering::Relaxed);
                    self.gate.exclude(Excluded::Rediscovered, 1);
                    self.rollups
                        .add(at, metric::REDISCOVERED, source, i64::from(strategy), 1);
                }
                #[cfg(test)]
                if self.crash_before_adult {
                    return;
                }
                self.adult_by_source(adult_ids).await;
            }
            Err(e) => {
                // The batch is lost; its sources send their items again.
                // The error carries no claim text.
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                self.stats.write_failures.failed(unix_now());
                lodestar_log::log_event!(
                    crate::log_events::STORE_WRITE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// One step of the unverified refile sweep ([`unverified::refile_step`]).
    async fn refile_unverified(&mut self) {
        let store = self.store.take().expect("store");
        let filter = self.filter.clone();
        let version = *self
            .sweep
            .version
            .get_or_insert_with(|| filter.current().version);
        let (phase, after_item, after_claims) = (
            self.sweep.phase,
            self.sweep.after_item,
            self.sweep.after_claims,
        );
        let sealer = self.sealer.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let held = self.held.clone();
        let adult = self.adult;
        // A refile that takes a claim shaping a record starts a backfill
        // pass (X-claims-refile-rearm).
        let reenrich = self.reenrich.clone();
        #[cfg(test)]
        let (between, marked) = (self.between, self.marked);
        let (store, result) = tokio::task::spawn_blocking(move || {
            let mut store = store;
            let pending = std::cell::RefCell::new(None);
            let mark = |_st: &Store, hs: &[[u8; 20]]| {
                *pending.borrow_mut() = Some(held.pend(hs));
                #[cfg(test)]
                if let Some(f) = marked {
                    f(_st, &held, &filter, hs);
                }
            };
            let ctx = unverified::Ctx {
                sealer: sealer.as_deref(),
                quarantine_secs,
                adult,
                reenrich: Some(&reenrich),
                ..Default::default()
            };
            let result = step(&mut store, "refile", |store| {
                unverified::refile_step(
                    store,
                    &filter,
                    version,
                    phase,
                    after_item,
                    after_claims,
                    ctx,
                    unix_now(),
                    &mark,
                )
            });
            let pending = pending.into_inner();
            #[cfg(test)]
            if let (Some(f), Some(_)) = (between, &pending) {
                f(&mut store, &held, &filter);
            }
            // Committed, rejected or failed: the store says which hold.
            hold_committed(&store, pending, false);
            (store, result)
        })
        .await
        .expect("unverified refile task");
        self.store = Some(store);
        match result {
            // The rules changed: all of it again, under the new ones.
            Ok(step) if step.rejected => self.sweep.restart(self.filter.current().version),
            Ok(step) => {
                self.sweep.backoff.succeeded();
                self.stats
                    .unverified
                    .refiled
                    .fetch_add(step.removed as u64, Ordering::Relaxed);
                self.sweep.after_item = step.after_item;
                self.sweep.after_claims = step.after_claims;
                if step.end {
                    match phase {
                        // The claims are judged already when the core
                        // gate had them judged under this engine.
                        unverified::Phase::Items
                            if self.gate_claims.judged.is_none()
                                || self.gate_claims.judged != self.sweep.version =>
                        {
                            self.sweep.phase = unverified::Phase::Claims;
                        }
                        unverified::Phase::Items | unverified::Phase::Claims => {
                            self.sweep.done = true;
                            self.stats.unverified.sweeps.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
            Err(e) => {
                // The same step again after a backoff, so what the current
                // rules hold doesn't stay at rest. No claim text in it.
                self.sweep.backoff.failed(unix_now());
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::ENRICHMENT_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// One step of judging the claims on stored torrents under the core
    /// gate ([`GateClaims`]), and how far it got is recorded in the store:
    /// only once a torrent's last claim is judged does its id count.
    async fn judge_gate_claims(&mut self) {
        let state = std::mem::take(&mut self.gate_claims);
        let (state, done) = self
            .claims_step(state, |store, filter, state, ctx, mark| {
                let engine = filter.current();
                let result = gate_claims_step(store, filter, &engine, state, ctx, mark);
                if result.is_err() {
                    // Counted for status where it can be: the gate stays.
                    let _ = store.note_gate_claims_failed();
                }
                result
            })
            .await;
        self.gate_claims = state;
        if !done {
            // The same step again after a backoff: what isn't judged isn't
            // served.
            self.gate_claims.backoff.failed(unix_now());
        }
    }

    /// One step of the scan for new payload keys ([`KeyScan`]).
    async fn scan_keys(&mut self) {
        let state = std::mem::take(&mut self.key_scan);
        let (state, done) = self.claims_step(state, crate::key_scan::step).await;
        self.key_scan = state;
        if done {
            self.key_scan.backoff.succeeded();
        } else {
            self.key_scan.backoff.failed(unix_now());
        }
    }

    /// Whether a step of the fill is next: it gives way to every pass that
    /// judges.
    fn fills_claim_sigs(&self) -> bool {
        !self.claim_fill.done
            && self.claim_fill.backoff.ready()
            && self.core_rejudge.yields()
            && self.gate_claims.done
            && self.key_scan.done
            && self.list_pending.done
    }

    /// One step of [`ClaimFill`].
    async fn fill_claim_sigs(&mut self) {
        let mut store = self.store.take().expect("store");
        let page = self.claim_fill.page;
        let mut fill = std::mem::take(&mut self.claim_fill.fill);
        let (store, fill, result, next) = tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            let wrote = fill.writes();
            let result = step(&mut store, "claim_fill", |store| {
                fill.step(store, page, ClaimFill::TIME)
            });
            let next = if fill.writes() == wrote {
                ClaimFill::paced(page, started.elapsed())
            } else {
                ClaimFill::FIRST
            };
            (store, fill, result, next)
        })
        .await
        .expect("claim fill task");
        self.store = Some(store);
        self.claim_fill.fill = fill;
        match result {
            Ok(done) => {
                self.claim_fill.backoff.succeeded();
                self.claim_fill.done = done;
                self.claim_fill.page = next;
            }
            Err(e) => {
                self.claim_fill.backoff.failed(unix_now());
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::ENRICHMENT_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// Runs one step, `judge`, of the claims on stored torrents, off the
    /// async threads: what it holds is marked for intake before its commit
    /// and settled after. `false` when it failed, which is counted and
    /// logged.
    async fn claims_step<T: Send + 'static>(
        &mut self,
        mut state: T,
        judge: ClaimsStep<T>,
    ) -> (T, bool) {
        let mut store = self.store.take().expect("store");
        let filter = self.filter.clone();
        let sealer = self.sealer.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let held = self.held.clone();
        let adult = self.adult;
        let reenrich = self.reenrich.clone();
        #[cfg(test)]
        let marked = self.marked;
        let (store, state, result) = tokio::task::spawn_blocking(move || {
            let pending = std::cell::RefCell::new(Vec::new());
            let mark = |_st: &Store, hs: &[[u8; 20]]| {
                pending.borrow_mut().push(held.pend(hs));
                #[cfg(test)]
                if let Some(f) = marked {
                    f(_st, &held, &filter, hs);
                }
            };
            let ctx = unverified::Ctx {
                sealer: sealer.as_deref(),
                quarantine_secs,
                adult,
                reenrich: Some(&reenrich),
                ..Default::default()
            };
            let result = step(&mut store, "judge_claims", |store| {
                judge(store, &filter, &mut state, ctx, &mark)
            });
            // Committed, rejected or failed: the store says which hold.
            for pending in pending.into_inner() {
                hold_committed(&store, Some(pending), false);
            }
            (store, state, result)
        })
        .await
        .expect("claims task");
        self.store = Some(store);
        match result {
            Ok(removed) => {
                self.stats
                    .unverified
                    .refiled
                    .fetch_add(removed as u64, Ordering::Relaxed);
                (state, true)
            }
            Err(e) => {
                // No claim text in it.
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::ENRICHMENT_FAILED,
                    error = crate::log_events::store_error(&e)
                );
                (state, false)
            }
        }
    }

    /// Hands the next few unverified keys to intake for fetching, when
    /// verification is on ([`unverified::Verify`]). Never more than half
    /// of what intake's retry channel has room for, so have-filter
    /// retries keep theirs, and at most [`unverified::VERIFY_PER_FLUSH`].
    async fn verify(&mut self, retry: &mpsc::Sender<Discovery>) {
        if !self.verify.on {
            return;
        }
        let limit = unverified::VERIFY_PER_FLUSH.min(retry.capacity() / 2);
        if limit == 0 {
            return;
        }
        let mut store = self.store.take().expect("store");
        let mut verify = std::mem::take(&mut self.verify);
        let (store, verify, result) = tokio::task::spawn_blocking(move || {
            let r = step(&mut store, "verify", |store| {
                verify.next(store, limit, unix_now())
            });
            (store, verify, r)
        })
        .await
        .expect("verify task");
        self.store = Some(store);
        self.verify = verify;
        self.upkeep.verify.note(&result);
        match result {
            Ok(keys) => {
                for d in keys {
                    // Room was checked above; a key that still finds it
                    // full comes round again with the next pass.
                    if retry.try_send(d).is_err() {
                        break;
                    }
                    self.stats
                        .unverified
                        .verify_sent
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(e) => {
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                self.stats.write_failures.failed(unix_now());
                lodestar_log::log_event!(
                    crate::log_events::STORE_WRITE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// Judges the next batch of waiting import candidates under the
    /// current rules, and holds back those a rule now matches.
    async fn refile_candidates(&mut self) {
        let store = self.store.take().expect("store");
        let filter = self.filter.clone();
        let version = *self
            .candidates
            .version
            .get_or_insert_with(|| filter.current().version);
        let after = self.candidates.after;
        let sealer = self.sealer.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let held = self.held.clone();
        #[cfg(test)]
        let (between, marked) = (self.between, self.marked);
        let (store, result) = tokio::task::spawn_blocking(move || {
            let mut store = store;
            let ctx = crate::enrich::Backfill {
                filter: None,
                sealer: sealer.as_deref(),
                quarantine_secs,
                adult: Default::default(),
            };
            let pending = std::cell::RefCell::new(None);
            let mark = |_st: &Store, hs: &[[u8; 20]]| {
                *pending.borrow_mut() = Some(held.pend(hs));
                #[cfg(test)]
                if let Some(f) = marked {
                    f(_st, &held, &filter, hs);
                }
            };
            let result = step(&mut store, "candidates", |store| {
                crate::enrich::refile_candidates_marking(
                    store,
                    &filter,
                    version,
                    after,
                    REFILE_BATCH,
                    &ctx,
                    &mark,
                )
            });
            let pending = pending.into_inner();
            #[cfg(test)]
            if let (Some(f), Some(_)) = (between, &pending) {
                f(&mut store, &held, &filter);
            }
            // Committed, rejected or failed: the store says which hold.
            hold_committed(&store, pending, false);
            (store, result)
        })
        .await
        .expect("candidate refile task");
        self.store = Some(store);
        match result {
            // The rules changed: all of them again, under the new ones.
            Ok(Some(b)) if b.rejected => {
                self.candidates = CandidateSweep {
                    version: Some(self.filter.current().version),
                    ..CandidateSweep::default()
                };
            }
            Ok(Some(b)) if b.tripped => {
                let c = &mut self.candidates;
                (c.skipped).stall("candidates", &mut c.after, b.last, &mut c.backoff);
            }
            Ok(Some(b)) => {
                let c = &mut self.candidates;
                c.skipped.through(&mut c.after, b.last);
                self.candidates.backoff.succeeded();
            }
            Ok(None) => {
                let c = &mut self.candidates;
                c.done = !c.skipped.back(&mut c.after);
                self.candidates.backoff.succeeded();
            }
            Err(e) => {
                // The same batch again after a backoff, so names the
                // current rules hold don't stay at rest until the next
                // rule change or start. The error carries no name.
                self.candidates.backoff.failed(unix_now());
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::ENRICHMENT_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// Judges the next batch of stored torrents again by today's core, if
    /// the store was judged by an older one ([`crate::core_rejudge`]).
    /// What it holds is marked for intake before the write, as the
    /// backfill's holds are.
    /// One batch of the stored torrents waiting for today's filter: held
    /// back or served again ([`crate::core_rejudge::judge_pending`]).
    async fn judge_pending(&mut self) {
        let store = self.store.take().expect("store");
        let filter = self.filter.clone();
        let sealer = self.sealer.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let held = self.held.clone();
        let adult = self.adult;
        let reenrich = self.reenrich.clone();
        let after = self.list_pending.after;
        let (store, result) = tokio::task::spawn_blocking(move || {
            let mut store = store;
            let ctx = crate::enrich::Backfill {
                filter: Some(&filter),
                sealer: sealer.as_deref(),
                quarantine_secs,
                adult,
            };
            let pending = std::cell::RefCell::new(Vec::new());
            let mark = |_st: &Store, hs: &[[u8; 20]]| {
                pending.borrow_mut().push(held.pend(hs));
            };
            let result = step(&mut store, "judge_pending", |store| {
                crate::core_rejudge::judge_pending(
                    store,
                    &filter,
                    after,
                    CORE_REJUDGE_BATCH,
                    &ctx,
                    Some(&reenrich),
                    &mark,
                )
            });
            // Committed, rejected or failed: the store says which hold.
            for pending in pending.into_inner() {
                hold_committed(&store, Some(pending), false);
            }
            (store, result)
        })
        .await
        .expect("pending judge task");
        self.store = Some(store);
        match result {
            // Waits for the engine's reload (`note_engine` looks again).
            Ok(Some(b)) if b.engine_behind => self.list_pending.backoff.failed(unix_now()),
            Ok(Some(b)) if b.wrapped => self.list_pending.after = 0,
            Ok(Some(b)) => {
                self.list_pending.after = b.last;
                if b.tripped {
                    // Most of it wouldn't read: those keep waiting,
                    // unserved, and are judged again on a later round.
                    self.list_pending.backoff.failed(unix_now());
                } else {
                    self.list_pending.backoff.succeeded();
                }
            }
            Ok(None) => {
                self.list_pending.done = true;
                self.list_pending.after = 0;
                self.list_pending.backoff.succeeded();
            }
            Err(e) => {
                // The store failed: the same place again after a backoff.
                // The error carries no name.
                self.list_pending.backoff.failed(unix_now());
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::CORE_REJUDGE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// The library scan's turn ([`crate::change_scan::ChangeScan::turn`]):
    /// looks at the packs after a reload, writes what its readers found,
    /// and ends or stops it. The core re-judge goes first: while it has a
    /// pass due, the readers claim nothing.
    async fn scan_turn(&mut self) {
        let mut store = self.store.take().expect("store");
        let mut scan = std::mem::take(&mut self.change_scan);
        let engine = self.filter.current();
        let core_due = !self.core_rejudge.done;
        let setup = store
            .reopen_args()
            .map(|(path, config)| crate::change_scan::Setup {
                sealer: self.sealer.clone(),
                quarantine_secs: self.cfg.quarantine_secs,
                adult: self.adult,
                ..crate::change_scan::Setup::new(path, config, self.filter.clone())
            });
        let (store, scan, result) = tokio::task::spawn_blocking(move || {
            let result = step(&mut store, "change_scan", |store| {
                scan.turn(store, &engine, core_due, setup.as_ref())
            });
            if result.as_ref().is_err_and(panicked) {
                scan.start_over();
            }
            (store, scan, result)
        })
        .await
        .expect("change scan task");
        self.store = Some(store);
        self.change_scan = scan;
        match result {
            Ok(turn) => {
                // What it put aside waits to be judged: look at once.
                self.list_pending.done = false;
                if turn.stopped {
                    // The re-judge of every stored torrent is due instead,
                    // and logs as it runs.
                    self.core_rejudge.done = false;
                    self.core_rejudge.backoff.succeeded();
                }
            }
            Err(e) => {
                // Kept, and written at the next turn; past a few in a row
                // the scan stops and the re-judge stands for it.
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                self.stats.write_failures.failed(unix_now());
                lodestar_log::log_event!(
                    crate::log_events::STORE_WRITE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    async fn rejudge_core(&mut self) {
        self.rejudge_core_batch().await;
        // The library scan's readers claim chunks only while no pass is due.
        self.change_scan.permit.set_core(!self.core_rejudge.done);
    }

    async fn rejudge_core_batch(&mut self) {
        let mut store = self.store.take().expect("store");
        let filter = self.filter.clone();
        let sealer = self.sealer.clone();
        let quarantine_secs = self.cfg.quarantine_secs;
        let held = self.held.clone();
        let adult = self.adult;
        // A batch that keeps failing goes one torrent at a time, so one
        // the store can't read past never holds up the rest.
        let limit = if self.core_rejudge.failures >= CORE_REJUDGE_SINGLE {
            1
        } else {
            CORE_REJUDGE_BATCH
        };
        // The readers judge the first two phases ahead of the writer; not
        // while it goes one at a time, nor in memory. They start once a
        // batch has shown a pass under way, and only while it's in one of
        // those phases.
        let mut pool = self.core_rejudge.prefetch.take();
        let pooled = limit > 1 && !self.core_rejudge.prefetch_off;
        let start = pooled && pool.is_none() && self.core_rejudge.started;
        let yield_hook = self.cfg.rejudge_yield.clone();
        let (store, pool, off, handed, result) = tokio::task::spawn_blocking(move || {
            if start
                && matches!(
                    store.core_rejudge_due(lodestar_filter::CORE_VERSION),
                    Ok(Some(p)) if p.phase < crate::core_rejudge::RETRY_PHASE
                )
                && let Some((path, config)) = store.reopen_args()
            {
                pool = Some(crate::core_rejudge::Prefetch::start(
                    crate::core_rejudge::Setup {
                        sealer: sealer.clone(),
                        quarantine_secs,
                        adult,
                        yield_hook,
                        ..crate::core_rejudge::Setup::core(path, config, filter.clone())
                    },
                ));
            }
            let ctx = crate::enrich::Backfill {
                filter: Some(&filter),
                sealer: sealer.as_deref(),
                quarantine_secs,
                adult,
            };
            let pending = std::cell::RefCell::new(None);
            let mark = |_st: &Store, hs: &[[u8; 20]]| {
                *pending.borrow_mut() = Some(held.pend(hs));
            };
            let result = step(&mut store, "core_rejudge", |store| match pool.as_mut() {
                Some(p) if pooled => {
                    crate::core_rejudge::rejudge_pooled(store, &filter, limit, &ctx, &mark, p)
                }
                _ => crate::core_rejudge::rejudge_stored(store, &filter, limit, &ctx, &mark),
            });
            // Committed, rejected or failed: the store says which hold.
            hold_committed(&store, pending.into_inner(), false);
            // The readers go on while the first two phases do: through a
            // wait for the engine and a store error too, which the next
            // batch tries again.
            let off = pool.as_ref().is_some_and(|p| p.is_off());
            let goes_on = pooled
                && !off
                && match &result {
                    Ok(Some(b)) => !b.finished && b.after.phase < crate::core_rejudge::RETRY_PHASE,
                    Ok(None) => false,
                    // Nor past a panic: new readers start from the store.
                    Err(e) => !crate::core_rejudge::is_breaker(e) && !panicked(e),
                };
            let mut handed = 0;
            let pool = match pool {
                Some(p) if !goes_on => {
                    handed = p.handed();
                    let _ = step(&mut store, "core_readers", |store| p.stop(store));
                    None
                }
                p => p,
            };
            // No pass left, or no readers on it: a reader record a crash
            // left behind goes too, so the log's floor isn't held.
            if pool.is_none()
                || matches!(
                    &result,
                    Ok(None)
                        | Ok(Some(crate::core_rejudge::CoreRejudged {
                            finished: true,
                            ..
                        }))
                )
            {
                let clear = crate::core_rejudge::clear_record;
                let _ = step(&mut store, "core_readers", clear);
            }
            (store, pool, off, handed, result)
        })
        .await
        .expect("core rejudge task");
        #[cfg(test)]
        {
            self.core_rejudge.handed += handed;
        }
        #[cfg(not(test))]
        let _ = handed;
        self.core_rejudge.prefetch = pool;
        self.core_rejudge.prefetch_off |= off;
        self.store = Some(store);
        let stalled = match &result {
            Ok(Some(b)) if b.engine_behind => None,
            Ok(Some(b)) => Some(b.stalled),
            Ok(None) => Some(Default::default()),
            Err(_) => None,
        };
        if let Some(st) = stalled {
            self.stats
                .core_stalled_ranges
                .store(st.ranges, Ordering::Relaxed);
            self.stats
                .core_stalled_rows
                .store(st.rows, Ordering::Relaxed);
        }
        match result {
            Ok(Some(b)) if b.engine_behind => {
                // Waits for the engine's reload, which looks again at once
                // (`note_engine`); until then it backs off like a failure.
                self.core_rejudge.backoff.failed(unix_now());
            }
            // The readers hadn't judged its rows yet: nothing was written,
            // so it's no success either. Failures in a row and the wait
            // after them stand, so a store that keeps failing still sends
            // the pass one torrent at a time.
            Ok(Some(b)) if b.waited => {}
            Ok(Some(b)) => {
                let counts = |p: lodestar_store::CorePass| {
                    (p.found as u64, p.held as u64, p.unreadable as u64)
                };
                if !std::mem::replace(&mut self.core_rejudge.started, true) {
                    let (judged, held, unreadable) = counts(b.before);
                    lodestar_log::log_event!(
                        crate::log_events::CORE_REJUDGE_STARTED,
                        judged = judged,
                        held = held,
                        unreadable = unreadable
                    );
                }
                if let Some(stall) = b.stall {
                    lodestar_log::log_event!(
                        crate::log_events::CORE_REJUDGE_STALLED,
                        rows = stall.rows,
                        ranges = b.stalled.ranges
                    );
                }
                if let Some(stall) = b.cleared {
                    self.core_rejudge.stall_tries = 0;
                    lodestar_log::log_event!(
                        crate::log_events::CORE_REJUDGE_STALL_CLEARED,
                        rows = stall.rows,
                        ranges = b.stalled.ranges
                    );
                }
                // Both phases just ended with stalled ranges left: they're
                // tried again after a wait, not at once. (After a start
                // they're tried at once.)
                if b.waiting && b.phase_done {
                    self.core_rejudge.stall_wait(unix_now());
                }
                // A rejected batch (the rules changed under it) runs again.
                if b.finished {
                    let (judged, held, unreadable) = counts(b.after);
                    lodestar_log::log_event!(
                        crate::log_events::CORE_REJUDGE_DONE,
                        judged = judged,
                        held = held,
                        unreadable = unreadable
                    );
                    self.core_rejudge.done = true;
                }
                self.core_rejudge.failures = 0;
                self.core_rejudge.backoff.succeeded();
            }
            Ok(None) => {
                self.core_rejudge.done = true;
                self.core_rejudge.failures = 0;
                self.core_rejudge.backoff.succeeded();
            }
            Err(e) if crate::core_rejudge::is_breaker(&e) => {
                // A stalled range judged again still mostly won't read: it
                // went to the back of the list, and the next try waits
                // longer. Only the core's holds on torrents that did read
                // were written.
                self.core_rejudge.stall_wait(unix_now());
            }
            Err(e) => {
                // The store failed (a torrent's own bad rows are held, not
                // errors): the same place again after a backoff. The error
                // carries no name.
                self.core_rejudge.failures += 1;
                self.core_rejudge.backoff.failed(unix_now());
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::log_events::CORE_REJUDGE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
        }
    }

    /// Records the store's high-water id as judged by today's core
    /// ([`crate::core_rejudge::note_judged`]), once the re-judge is done:
    /// a torrent stored above it later came from a build that doesn't
    /// keep the marker. On the flush tick and at a clean stop.
    /// Whether the mark is written (or not yet due).
    async fn note_judged(&mut self) -> bool {
        if !self.core_rejudge.done {
            return true;
        }
        let mut store = self.store.take().expect("store");
        let (store, result) = tokio::task::spawn_blocking(move || {
            let result = step(&mut store, "core_marker", crate::core_rejudge::note_judged);
            (store, result)
        })
        .await
        .expect("core marker task");
        self.store = Some(store);
        self.upkeep.judged.note(&result);
        if let Err(e) = result {
            // Tried again after a wait; a torrent above the old mark is
            // only judged once more.
            self.stats.errors.fetch_add(1, Ordering::Relaxed);
            self.stats.write_failures.failed(unix_now());
            lodestar_log::log_event!(
                crate::log_events::STORE_WRITE_FAILED,
                error = crate::log_events::store_error(&e)
            );
            return false;
        }
        true
    }

    /// Rebuilds the have-filter at twice the size from the store.
    async fn rebuild_have(&mut self) {
        let mut store = self.store.take().expect("store");
        let capacity = capacity_for(self.have.len());
        let (store, result) = tokio::task::spawn_blocking(move || {
            let bloom = Bloom::new(capacity);
            let result = step(&mut store, "have_rebuild", |store| {
                store.for_each_swarm_hash(|h| bloom.insert(&h))?;
                Ok(bloom)
            });
            (store, result)
        })
        .await
        .expect("have rebuild task");
        self.store = Some(store);
        match result {
            Ok(bloom) => {
                self.have.replace(bloom);
                self.stats.filter_rebuilds.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => lodestar_log::log_event!(
                crate::log_events::HAVE_REBUILD_FAILED,
                error = crate::log_events::store_error(&e)
            ),
        }
    }

    /// Whether the queue is saved.
    async fn save_queue(&mut self, mut queue: Vec<QueuedKey>) -> bool {
        // A refetch is never saved.
        queue.retain(|q| crate::in_funnel(q.cohort));
        self.write_queue(move |store| store.refresh_fetch_queue(&queue))
            .await
    }

    /// Whether these keys' saved rows name no holder now.
    async fn clear_holders(&mut self, keys: Vec<lodestar_metainfo::InfoHash>) -> bool {
        self.write_queue(move |store| store.clear_queue_holders(&keys))
            .await
    }

    async fn write_queue(
        &mut self,
        write: impl FnOnce(&mut Store) -> lodestar_store::Result<()> + Send + 'static,
    ) -> bool {
        let mut store = self.store.take().expect("store");
        let (store, result) = tokio::task::spawn_blocking(move || {
            let result = step(&mut store, "queue_save", write);
            (store, result)
        })
        .await
        .expect("queue save task");
        self.store = Some(store);
        if let Err(e) = result {
            self.stats.errors.fetch_add(1, Ordering::Relaxed);
            let now = Instant::now();
            if queue_failed_due(self.queue_failed, now) {
                self.queue_failed = Some(now);
                lodestar_log::log_event!(
                    crate::log_events::QUEUE_SAVE_FAILED,
                    error = crate::log_events::store_error(&e)
                );
            }
            return false;
        }
        true
    }
}

/// [`Writer::judge_gate_claims`]'s work: one page of claims judged by
/// `engine`, the live one, and the place recorded. Returns how many claims
/// it removed. Blocking.
fn gate_claims_step(
    store: &mut Store,
    filter: &Handle,
    engine: &Engine,
    state: &mut GateClaims,
    ctx: unverified::Ctx<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<usize, lodestar_store::Error> {
    // `engine` is the one that judges below: a new one starts from the
    // store's place, whenever it was loaded.
    if state.version != Some(engine.version) {
        state.restart(engine.version);
    }
    let Some(place) = store.core_gate_claims()? else {
        state.done = true;
        state.backoff.succeeded();
        return Ok(0);
    };
    if state.after == (0, 0) {
        // Every claim up to the store's place is judged.
        state.after = (place, lodestar_store::MAX_SOURCES - 1);
        state.whole = place == 0;
    }
    let ctx = unverified::Ctx {
        page: if state.single > 0 {
            Some(1)
        } else {
            state.page
        },
        ..ctx
    };
    let step = match unverified::refile_step(
        store,
        filter,
        engine.version,
        unverified::Phase::Claims,
        0,
        state.after,
        ctx,
        unix_now(),
        mark,
    ) {
        Ok(step) => step,
        // Something in the page won't read: it's judged one claim at a
        // time, and what can't be is passed ([`pass_unreadable`]).
        Err(e) if crate::core_rejudge::row_level(&e) => {
            if state.single == 0 {
                state.single = state.page.unwrap_or(unverified::REFILE_PAGE);
                return Ok(0);
            }
            let removed = pass_unreadable(store, state.after, ctx.reenrich, e)?;
            state.single = 0;
            return Ok(removed);
        }
        Err(e) => return Err(e),
    };
    if step.rejected {
        // The rules changed: from the store's place, under the new ones.
        state.restart(filter.current().version);
        return Ok(0);
    }
    // The last torrent reached may have more claims.
    let through = if step.end {
        lodestar_store::GATE_DONE
    } else {
        step.after_claims.0 - 1
    };
    if !store.set_core_gate_claims(through, engine.core_epoch)? {
        // The store's core moved on and this engine hasn't read it: judged
        // again by one that has, once it's loaded.
        state.restart(engine.version);
        state.backoff.failed(unix_now());
        return Ok(step.removed);
    }
    state.after = step.after_claims;
    state.single = state.single.saturating_sub(1);
    state.backoff.succeeded();
    if step.end {
        state.done = true;
        state.judged = state.whole.then_some(engine.version);
    }
    Ok(step.removed)
}

/// A step of [`Writer::claims_step`]. Returns how many claims it removed.
type ClaimsStep<T> = fn(
    &mut Store,
    &Handle,
    &mut T,
    unverified::Ctx<'_>,
    &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<usize, lodestar_store::Error>;

/// The claim after `after` failed by itself with `e`, about its own or its
/// torrent's row: finds which one won't read, and takes off the torrent
/// only what that keeps from being judged. When both read now, or the
/// claim is gone, nothing is taken, and `e` is tried again after a wait.
/// Returns how many claims it removed, at least.
pub(crate) fn pass_unreadable(
    store: &mut Store,
    after: (i64, u8),
    reenrich: Option<&AtomicBool>,
    e: lodestar_store::Error,
) -> Result<usize, lodestar_store::Error> {
    let source = SourceId::new(after.1).unwrap_or(SourceId::new(0).expect("0"));
    let Some((id, claim, reads)) = store.next_claim((after.0, source))? else {
        return Err(e);
    };
    if !reads {
        store.drop_unreadable_claims(id, Some(claim))?;
    } else {
        let row = store
            .torrent_swarm_hashes(id)
            .and_then(|_| store.torrent_any(id));
        match row {
            Err(row) if crate::core_rejudge::row_level(&row) => {
                store.drop_unreadable_claims(id, None)?;
            }
            Err(other) => return Err(other),
            Ok(_) => return Err(e),
        }
    }
    unverified::rearm(true, reenrich);
    Ok(1)
}

/// The authoritative filter check (§19.4, §20.4): a verdict from the
/// built-in worker under the current rule set stands; anything else is
/// judged again. Quarantined names are sealed here. Blocking: it reads
/// the store.
fn judge(
    store: &Store,
    engine: &Engine,
    adult: AdultSources,
    sealer: Option<&Sealer>,
    flood: &mut Flooding,
    have: &Have,
    mut committing: Vec<Committing>,
) -> Vec<Committing> {
    // At most one read per batch, and only when it's needed: by the
    // adult check (none while no always-adult source is registered) or
    // by SP-3's publisher lookup. A read error counts as having items:
    // stricter for the adult check, and SP-3's lookup only reads.
    let any = std::cell::OnceCell::new();
    let any_unverified = || *any.get_or_init(|| store.has_unverified().unwrap_or(true));
    let unverified = !adult.is_empty() && any_unverified();
    let now = flood.now();
    let sp3_on = engine.packs.is_on(lodestar_filter::PackRule::Sp3);
    let sp4_on = engine.packs.is_on(lodestar_filter::PackRule::Sp4);
    let sigs = &engine.spam_sigs;
    // One small read per batch while you've corrected nothing. One that
    // fails leaves it to each torrent's own read.
    let corrected = crate::caught::unwound(|| store.corrections(1).map_or(true, |c| !c.is_empty()))
        .unwrap_or(true);
    let mut judge_one = |c: &mut Committing| {
        // A cache's file was looked up as public. Whether a private
        // source has stored the key since is read here, so the commit
        // never clears a private mark from the lookup's old view.
        if !c.leased {
            c.results.private_source |= stored_private(store, &c.results);
        }
        // Found by an always-adult source the worker didn't see: the
        // lease's, or the source of an unverified item it promotes.
        // Judged again as adult before anything is stored.
        let newly_adult = !c.results.source_adult && source_adult(store, adult, c, unverified);
        // Your correction of the stored torrent it rewrites: its metadata
        // changes, what you said of it doesn't.
        if corrected {
            c.own = own_correction(store, &swarm_hashes(&c.results)).ok();
        }
        let r = &mut c.results;
        r.source_adult |= newly_adult;
        // One that came held is written as it was decided.
        c.rules_moved |= c.came_held && r.version != engine.version;
        let prepared = r.worker == WorkerId::LOCAL && r.version == engine.version && !newly_adult;
        let mut verdict = if prepared || c.came_held {
            std::mem::take(&mut r.verdict)
        } else {
            rejudge(engine, r, c.lease.discovered_at, unix_now())
        };
        c.core.found(&verdict, r.fix, false);
        // SP-3 (RP-4) and SP-4 (RP-5): prepare's verdict leaves them out;
        // they're judged here, in commit order.
        // SP-3 is counted with it off too, so switching it on finds the
        // rate as it is; judged again only while it's on.
        let flood_level = flood
            .count(store, have, c, &any_unverified, now)
            .filter(|_| sp3_on);
        // SP-4's payload signature, computed once and only when needed:
        // to look a clone up (SP-4 on, the set not empty) or to add an
        // original. A crawl commit while the set is empty pays nothing.
        let mut payload: Option<Option<u64>> = None;
        let sig_of = |r: &Results| {
            lodestar_filter::spam_sigs::usable(lodestar_filter::payload_sig(&r.files))
        };
        let [clone_of, also_clone_of] = if sp4_on && !sigs.is_empty() {
            let own = *payload.get_or_insert_with(|| sig_of(&c.results));
            sigs.clone_of(own, &c.results.files)
        } else {
            [None; 2]
        };
        let at = AtCommit {
            flood: flood_level,
            clone_of,
            also_clone_of,
        };
        c.at = at;
        if at.any() && !c.came_held {
            let (r, adult) = (&c.results, c.results.source_adult);
            verdict = with_commit_rules(engine, r, c.lease.discovered_at, at, adult, verdict, now);
        }
        set_plain(sealer, c, verdict);
        judge_corrected(engine, sealer, c, c.own, false);
        // SP-4's set (RP-5): SP-2 hiding, or SP-3 demoting or hiding, a
        // torrent this commit stores adds its signature, in memory now so
        // a clone later in the batch is caught, and written once the batch
        // is ([`Writer::commit_all`]). Added with SP-4 off too, so turning
        // it on finds the originals. A clone SP-4 hid adds nothing: its
        // signature is its original's.
        if let Some(original) = c.verdict.as_ref().and_then(|d| match d.rule {
            lodestar_filter::RuleRef::Pack(r) => {
                lodestar_filter::spam_sigs::Original::of(r, d.action)
            }
            _ => None,
        }) && let Some(s) = *payload.get_or_insert_with(|| sig_of(&c.results))
        {
            sigs.add(s, original);
        }
    };
    for c in &mut committing {
        let came = c.results.verdict.clone();
        if crate::caught::judged("commit", || judge_one(c)).is_none() {
            hold_unjudged(engine, sealer, c, came);
        }
    }
    committing
}

/// Holds `c`, whose judging panicked (a bug), as what can't be judged is
/// held: the strictest of that, `then` (what was decided before) and any
/// hold of the core's found meanwhile. A core hold among them isn't lifted
/// from this commit by a correction or a later judgment ([`CoreHolds`]).
fn hold_unjudged(engine: &Engine, sealer: Option<&Sealer>, c: &mut Committing, then: Verdict) {
    let mut held = crate::caught::cannot_judge(engine, &swarm_hashes(&c.results));
    if let Some(core) = &c.core.hold {
        held = lodestar_filter::stricter(core.verdict.clone(), held);
    }
    c.results.trail = Default::default();
    c.judged_with = Correction::default();
    c.corrected = None;
    c.core.found(&held, c.results.fix, false);
    set_plain(sealer, c, lodestar_filter::stricter(then, held));
}

/// `verdict` with SP-3 and SP-4 judged as `at` found them: the stricter of
/// the two stands.
fn with_commit_rules(
    engine: &Engine,
    r: &Results,
    discovered_at: i64,
    at: AtCommit,
    adult: bool,
    verdict: Verdict,
    now: i64,
) -> Verdict {
    let again = judge_at_commit(engine, r, discovered_at, at, adult, now);
    let mut verdict = lodestar_filter::stricter(verdict, again);
    // A shadow entry the two judgments both logged with their own
    // decision's action (a CSX-5 entry in shadow mode) is logged once,
    // with the decision that stands.
    let mut seen = Vec::new();
    verdict.shadow.retain(|d| {
        let first = !seen.contains(&d.rule);
        seen.push(d.rule);
        first || !matches!(d.rule, lodestar_filter::RuleRef::Override(_))
    });
    if let Some(d) = &verdict.decision {
        for e in &mut verdict.shadow {
            if matches!(e.rule, lodestar_filter::RuleRef::Override(_)) {
                e.action = d.action;
            }
        }
    }
    verdict
}

/// Sets what `c` was judged without a correction ([`set_verdict`]).
fn set_plain(sealer: Option<&Sealer>, c: &mut Committing, verdict: Verdict) {
    c.core.found(&verdict, c.results.fix, true);
    set_verdict(sealer, c, verdict);
}

/// Sets what `c` was judged, and seals its name for a quarantine.
fn set_verdict(sealer: Option<&Sealer>, c: &mut Committing, verdict: Verdict) {
    c.verdict = verdict.decision;
    c.shadow = verdict.shadow;
    if c.sealed.is_none()
        && c.verdict
            .as_ref()
            .is_some_and(|h| h.action == Action::Quarantine)
    {
        c.sealed = sealer.and_then(|s| s.seal(&c.results.torrent.name).ok());
    }
}

fn swarm_hashes(r: &Results) -> Vec<[u8; 20]> {
    r.torrent.swarm_hashes().map(|h| h.0).collect()
}

/// Your correction of the stored torrent a commit of the torrent with
/// these swarm `hashes` is over ([`Store::correction_over`]). Blocking.
fn own_correction(store: &Store, hashes: &[[u8; 20]]) -> Result<Correction, lodestar_store::Error> {
    store.correction_over(hashes).map(crate::enrich::correction)
}

/// Reads your corrections of what `committing` is committed over: each
/// one that couldn't be read when it was judged, or every one when they
/// may have `moved` since. A result whose correction isn't the one it was
/// judged with is judged again. `rules_moved`: so did the rules since then.
/// Stops at the first read that fails.
fn refresh_corrections(
    store: &Store,
    engine: &Engine,
    sealer: Option<&Sealer>,
    committing: &mut [Committing],
    moved: bool,
    rules_moved: bool,
) -> Result<(), lodestar_store::Error> {
    for c in committing.iter_mut().filter(|c| moved || c.own.is_none()) {
        match own_correction(store, &swarm_hashes(&c.results)) {
            Ok(own) => {
                let then = c.stands();
                let judge = || judge_corrected(engine, sealer, c, Some(own), rules_moved);
                if crate::caught::judged("commit", judge).is_none() {
                    hold_unjudged(engine, sealer, c, then);
                }
            }
            Err(e) => {
                c.own = None;
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Judges `c` with `own`, the correction in force (`None` when it couldn't
/// be read: nothing changes), beside what it was judged without one
/// ([`Corrected`]). SP-3 and SP-4 stand as counted. When the rules moved
/// since it was judged (`rules_moved`), what it was held for then stands
/// too, as in [`judge_again`].
fn judge_corrected(
    engine: &Engine,
    sealer: Option<&Sealer>,
    c: &mut Committing,
    own: Option<Correction>,
    rules_moved: bool,
) {
    c.own = own;
    c.rules_moved |= rules_moved;
    let Some(own) = own.filter(|own| *own != c.judged_with) else {
        return;
    };
    let plain = match c.corrected.take() {
        Some(k) => k.plain,
        None => Judgment {
            verdict: Verdict {
                decision: c.verdict.take(),
                shadow: std::mem::take(&mut c.shadow),
            },
            fix: c.results.fix,
            relabelled: c.results.fix == Some(true),
        },
    };
    #[cfg(test)]
    tests::panic_on_correcting(c.results.key);
    let (at, now) = (c.at, unix_now());
    let discovered = c.lease.discovered_at;
    let r = &mut c.results;
    let read =
        (own != Correction::default()).then(|| read_with(engine, r, own, discovered, at, now));
    if let Some(Ok(mut with)) = read {
        core_beneath(engine, r, &plain, &mut c.core, discovered, now);
        if c.rules_moved {
            with = plain.clone().join(with);
        }
        record_as(r, own, with.fix);
        c.judged_with = own;
        c.corrected = Some(Box::new(Corrected { plain, with }));
        settle(sealer, c);
    } else if read.is_some() && own.adult == Some(true) {
        // Judging it as adult panicked: only that says whether it's held.
        hold_unjudged(engine, sealer, c, plain.verdict);
    } else {
        // Nothing to follow any more, or judging it with yours panicked: one
        // that only loosens. What it's judged without it stands.
        uncorrected(sealer, c, plain);
    }
}

/// `c` as any other commit, judged `plain`: the background pass follows
/// your correction, if there is one.
fn uncorrected(sealer: Option<&Sealer>, c: &mut Committing, plain: Judgment) {
    let r = &mut c.results;
    r.class = lodestar_classify::classify(&r.torrent.name, &r.files);
    // An adult hold keeps what made it one.
    let held = plain.verdict.decision.as_ref();
    let as_adult = plain.relabelled && held.is_some_and(lodestar_filter::reclassify::adult_hold);
    let fix = if as_adult { Some(true) } else { plain.fix };
    record_as(r, Correction::default(), fix);
    c.judged_with = Correction::default();
    c.corrected = None;
    set_verdict(sealer, c, plain.verdict);
}

/// Sets `c`'s verdict from its judgments ([`Committing::settled`]).
fn settle(sealer: Option<&Sealer>, c: &mut Committing) {
    if let Some(v) = c.settled().map(|j| j.verdict) {
        set_verdict(sealer, c, v);
    }
}

/// Stores `r` as `own` and `fix` say.
fn record_as(r: &mut Results, own: Correction, fix: Option<bool>) {
    let c = Correction { adult: fix, ..own };
    let (enriched, _) = lodestar_filter::reclassify::enrich_corrected(&r.torrent.name, &r.files, c);
    r.torrent.enrichment = Some(enriched);
    r.fix = fix;
}

/// `r` judged with your correction `own` (the default: without one), as the
/// core re-judge reads a stored torrent
/// ([`lodestar_filter::reclassify::rejudge_core`]): Is adult is judged as
/// adult too, Not junk with no junk score, and Not adult sets the stored
/// type only. It decides the type before any rule. SP-3 and SP-4 are
/// judged as `at` found them. Leaves `r`'s classification and trail as
/// read, or as they were when judging panics.
fn read_with(
    engine: &Engine,
    r: &mut Results,
    own: Correction,
    discovered_at: i64,
    at: AtCommit,
    now: i64,
) -> std::thread::Result<Judgment> {
    let (class, trail) = (r.class.clone(), std::mem::take(&mut r.trail));
    let read = crate::caught::unwound(|| {
        let of = Correction { adult: None, ..own };
        r.class = lodestar_classify::classify_corrected(&r.torrent.name, &r.files, of);
        // An always-adult source found it: adult whatever the rules say.
        let adult = r.source_adult || own.adult == Some(true);
        let (mut verdict, says, trail) = judge_results(engine, r, adult, discovered_at, now);
        r.trail = trail;
        if at.any() {
            verdict = with_commit_rules(engine, r, discovered_at, at, adult, verdict, now);
        }
        let fix = match own.adult {
            Some(_) => lodestar_filter::reclassify::rule_fix(own.adult, &r.class),
            None => says,
        };
        let detected = r.class.content_type == ContentType::Adult;
        Judgment {
            verdict,
            fix,
            relabelled: fix == Some(true) || (own.adult.is_some() && !detected),
        }
    });
    read.inspect_err(|_| {
        (r.class, r.trail) = (class, trail);
        lodestar_log::log_event!(crate::log_events::JUDGE_CRASHED, what = "commit");
    })
}

/// Adds to `core` the child-safety core's own hold on `r` without your
/// correction, where `plain` is a hold that names something else; `plain`
/// itself when judging panics.
fn core_beneath(
    engine: &Engine,
    r: &mut Results,
    plain: &Judgment,
    core: &mut CoreHolds,
    discovered_at: i64,
    now: i64,
) {
    if !holds(&plain.verdict) || plain.core_holds() {
        return;
    }
    let mut alone = engine.clone();
    alone.rules = Default::default();
    alone.packs = Default::default();
    alone.lists = Vec::new();
    let own = Correction::default();
    let (class, trail) = (r.class.clone(), std::mem::take(&mut r.trail));
    let read = read_with(&alone, r, own, discovered_at, AtCommit::default(), now);
    (r.class, r.trail) = (class, trail);
    match read {
        Ok(alone) if alone.core_holds() => core.add(alone),
        Ok(_) => {}
        Err(_) => core.add(plain.clone()),
    }
}

/// Whether one of the rows already stored among `stored` is one you
/// corrected that the write marked for the backfill. A read that fails
/// counts: the pass then finds out.
fn corrected_marked(store: &Store, stored: &[(usize, i64, bool, Vec<InfoHash>)]) -> bool {
    if stored.iter().all(|s| s.2) || store.corrections(1).is_ok_and(|c| c.is_empty()) {
        return false;
    }
    let marked = |id: i64| -> Result<bool, lodestar_store::Error> {
        Ok(store.correction(id)?.is_some()
            && store
                .enrichment(id)?
                .is_none_or(|e| e.version != lodestar_classify::ENRICHMENT_VERSION))
    };
    stored
        .iter()
        .any(|&(_, id, new, _)| !new && marked(id).unwrap_or(true))
}

/// Whether the store holds `r`'s key as private now: a torrent under one
/// of its swarm hashes marked `private_source`, or an unverified item
/// under one that is. A read error counts as private: stricter. Blocking.
/// The writer is the store's only writer apart from imports, which never
/// clear a private mark, so what's read here holds at the commit.
fn stored_private(store: &Store, r: &Results) -> bool {
    #[cfg(test)]
    crate::caught::tests::crash(store, "stored_private");
    r.torrent.swarm_hashes().any(|h| {
        let torrent = match store.find(&h) {
            Ok(Some(id)) => store.torrent_any(id).map_or(true, |t| {
                t.is_some_and(|t| t.flags & flags::PRIVATE_SOURCE != 0)
            }),
            Ok(None) => false,
            Err(_) => true,
        };
        torrent
            || store
                .unverified(Network::Bt, &h.0)
                .map_or(true, |i| i.is_some_and(|i| i.private_source))
    })
}

/// Whether an always-adult source found what `c` commits, besides the
/// sources its worker saw: the lease's, a stored torrent's under one of
/// its swarm hashes (a partial import being upgraded), or any finder of
/// an unverified item under one (the one promotion stores it as).
/// Costs nothing while no such source is registered. Blocking.
fn source_adult(store: &Store, adult: AdultSources, c: &Committing, unverified: bool) -> bool {
    if adult.is_empty() {
        return false;
    }
    let r = &c.results;
    if adult.any(r.sources | c.lease.sources | bit(c.lease.source)) {
        return true;
    }
    // Already stored and found by one before: a refetch of a partial
    // import (its lease is the peer finder's) upgrades that row, so
    // the row's own finders count too. A read error counts as adult.
    let stored = r.torrent.swarm_hashes().any(|h| match store.find(&h) {
        Ok(None) => false,
        Ok(Some(id)) => store
            .torrent_any(id)
            .map_or(true, |t| t.is_some_and(|t| adult.any(t.sources))),
        Err(_) => true,
    });
    if stored {
        return true;
    }
    if !unverified {
        return false;
    }
    r.torrent.swarm_hashes().any(|h| {
        // A read error counts as adult: stricter, and the commit's
        // own reads will fail the same way.
        store.unverified(Network::Bt, &h.0).map_or(true, |i| {
            i.is_some_and(|i| adult.any(i.sources) || adult.has(i.source))
        })
    })
}

/// A waiting batch judged again under rules that changed since it was
/// judged (PIPE-03): each result keeps the stricter of its verdict and
/// what the rules say now, so a rule added while it waited applies, and
/// one removed never loosens what was judged (fail closed). Only the
/// rules: the at-commit counts (SP-3's rate, SP-4's signatures) were
/// taken when it was judged, and aren't taken twice. One whose judging
/// panics (a bug) is held ([`hold_unjudged`]), and the rest go on.
fn judge_again(engine: &Engine, sealer: Option<&Sealer>, committing: &mut [Committing]) {
    for c in committing {
        c.rules_moved = true;
        let then = c.stands();
        if crate::caught::judged("commit", || judge_one_again(engine, sealer, c)).is_none() {
            hold_unjudged(engine, sealer, c, then);
        }
    }
}

fn judge_one_again(engine: &Engine, sealer: Option<&Sealer>, c: &mut Committing) {
    let (at, now) = (c.lease.discovered_at, unix_now());
    if let Some(mut k) = c.corrected.take() {
        let (r, own, none) = (&mut c.results, c.judged_with, Correction::default());
        if !c.came_held {
            match read_with(engine, r, none, at, AtCommit::default(), now) {
                Ok(plain) => {
                    c.core.found(&plain.verdict, plain.fix, false);
                    k.plain = k.plain.join(plain);
                    c.core.found(&k.plain.verdict, k.plain.fix, true);
                }
                // The core holds it already, whatever you correct next.
                Err(_) if c.core.hold.is_some() => {}
                Err(_) => {
                    let then = c.stands();
                    hold_unjudged(engine, sealer, c, then);
                    return;
                }
            }
        }
        core_beneath(engine, r, &k.plain, &mut c.core, at, now);
        match read_with(engine, r, own, at, AtCommit::default(), now) {
            Ok(with) => k.with = k.with.join(with),
            Err(_) if !holds(&c.core.over(&k.with).verdict) => {
                // As in [`judge_corrected`].
                if own.adult == Some(true) {
                    hold_unjudged(engine, sealer, c, k.plain.verdict);
                } else {
                    uncorrected(sealer, c, k.plain);
                }
                return;
            }
            Err(_) => {}
        }
        record_as(r, own, k.with.fix);
        c.corrected = Some(k);
        settle(sealer, c);
        return;
    }
    if c.came_held {
        return;
    }
    let then = Verdict {
        decision: c.verdict.take(),
        shadow: std::mem::take(&mut c.shadow),
    };
    let fix = c.results.fix;
    let now = rejudge(engine, &mut c.results, at, now);
    c.core.found(&now, c.results.fix, false);
    set_plain(sealer, c, lodestar_filter::stricter(then, now));
    // An adult hold keeps the correction it was judged by.
    if c.verdict
        .as_ref()
        .is_some_and(lodestar_filter::reclassify::adult_hold)
    {
        c.results.fix = c.results.fix.or(fix);
    }
}

/// Judges a torrent again at commit (a remote worker's, one prepared
/// under an older rule set, or one an always-adult source found that its
/// worker didn't see), and stores what the classification rules (and the
/// source) say now if they changed since prepare (§20.9). Its trail
/// replaces the worker's, for the commit's second judgment.
pub(crate) fn rejudge(engine: &Engine, r: &mut Results, discovered_at: i64, now: i64) -> Verdict {
    // An always-adult source found it: adult whatever the rules say.
    let (verdict, fix, trail) = judge_results(engine, r, r.source_adult, discovered_at, now);
    keep_judgment(r, fix, trail);
    verdict
}

/// [`rejudge`] on a worker, which judges a torrent with another reading
/// only within `cap` ([`crate::source_adult::judge_within`]).
pub(crate) fn rejudge_within(
    engine: &Engine,
    r: &mut Results,
    discovered_at: i64,
    now: i64,
    cap: lodestar_sources::parse::JudgedCap,
) -> Result<Verdict, crate::source_adult::TooHeavy> {
    let mut trail = lodestar_filter::Trail::default();
    let weighs = crate::stages::prepared_weight(&r.torrent, &r.files, &r.class, &r.verdict);
    let other = Other::of(&r.torrent.name, &r.files, r.torrent.legacy_encoding());
    let (verdict, fix) = with_item(r, discovered_at, now, |item, facts| {
        crate::source_adult::judge_within(
            engine,
            item,
            facts,
            r.source_adult,
            now,
            Some(&mut trail),
            &other,
            (weighs, Some(cap)),
        )
    })?;
    keep_judgment(r, fix, trail);
    Ok(verdict)
}

/// Keeps what a second judgment of `r` found beside its verdict.
fn keep_judgment(r: &mut Results, fix: Option<bool>, trail: lodestar_filter::Trail) {
    r.trail = trail;
    if fix != r.fix {
        r.torrent.enrichment = Some(crate::enrich::enrich_with_rule(
            &r.torrent.name,
            &r.files,
            fix,
        ));
        r.fix = fix;
    }
}

/// `r` through the filter as it's classified, in each of its readings, as
/// adult too with `adult`; what your classification rules change, and the
/// trail for a second judgment.
fn judge_results(
    engine: &Engine,
    r: &Results,
    adult: bool,
    discovered_at: i64,
    now: i64,
) -> (Verdict, Option<bool>, lodestar_filter::Trail) {
    #[cfg(test)]
    crate::torrent_cache::panic_on(r.key);
    let mut trail = lodestar_filter::Trail::default();
    let other = Other::of(&r.torrent.name, &r.files, r.torrent.legacy_encoding());
    let (verdict, fix) = with_item(r, discovered_at, now, |item, facts| {
        crate::source_adult::judge_kept(engine, item, facts, adult, now, Some(&mut trail), &other)
    });
    (verdict, fix, trail)
}

/// A commit as the engine judges it: its swarm hashes, name, files and
/// classification, and the stored fields. Shared by [`rejudge`] and
/// [`judge_at_commit`], so the two readings of one commit can't drift.
fn with_item<T>(
    r: &Results,
    discovered_at: i64,
    now: i64,
    f: impl FnOnce(&Item<'_>, &Facts<'_>) -> T,
) -> T {
    let hashes: Vec<[u8; 20]> = r.torrent.swarm_hashes().map(|h| h.0).collect();
    let facts = Facts {
        class: &r.class,
        size: r.torrent.size,
        piece_len: r.torrent.piece_len,
        flags: r.torrent.flags,
        discovered_at,
        now,
    };
    let item = Item {
        hashes: &hashes,
        name: &r.torrent.name,
        files: &r.files,
        content_type: r.class.content_type,
    };
    f(&item, &facts)
}

/// The sources that deliver a live feed of new items, by plugin id: the
/// only ones whose finds count against their own source when no
/// publisher is named (runner, #495, §2.33). Every other source counts
/// only against a publisher its claims name, since its finds can be a
/// backlog: a full scrape sends whole catalogues (BEP 48), a download
/// client's first poll your whole library, `arr`, Internet Archive and
/// Academic Torrents their own collections, Prowlarr every indexer at
/// once, and the torrent cache and importers lookups and history. The
/// ids are the plugins' own `ID`s in `crates/sources-plugins`.
pub const LIVE_FEEDS: &[&str] = &["nyaa", "sukebei"];

/// SP-3's state in the writer (RP-4, plan 2026-11-04 Q10): the rate map,
/// and which sources count, with a publisher or without.
#[derive(Debug, Default)]
pub(crate) struct Flooding {
    pub map: lodestar_filter::flood::Flood,
    /// The sources, a bitset over [`SourceId`]s, whose claims' publisher
    /// counts: every registered source but a peer finder (the DHT, which
    /// publishes nothing, Q10) and an enrichment source, whose matches
    /// describe torrents others published. The one exception is the
    /// torrent cache (an enrichment source): a cache's file counts
    /// against the publisher its claims name ([`Flooding::who`]).
    pub claims_from: u64,
    /// Of them, the sources whose finds also count against the source
    /// itself when no publisher is named: the live feeds
    /// ([`LIVE_FEEDS`]).
    pub per_source: u64,
    /// Whom the claims the writer stored named, by key, so a commit
    /// that promotes their item needn't read it ([`Flooding::who`]).
    pub notes: ClaimNotes,
    /// The clock, for tests; Unix time otherwise.
    #[cfg(test)]
    pub clock: Option<i64>,
}

/// Keys whose claims the writer handed to the store, at most
/// [`ClaimNotes::CAP`], the oldest forgotten first: per key, the flood
/// map's key for the publisher the claims named (with the source that
/// named it), or the source that made them. Memory only. A key it doesn't
/// hold (forgotten, or claimed before this start) costs the commit one
/// read of its unverified item when a live feed is among its finders,
/// and isn't counted otherwise ([`Flooding::who`]).
#[derive(Debug, Default)]
pub(crate) struct ClaimNotes {
    by_key: std::collections::HashMap<[u8; 20], Who>,
    order: std::collections::VecDeque<[u8; 20]>,
}

impl ClaimNotes {
    /// About 40 bytes a key, so a few MB at the cap.
    pub const CAP: usize = 65_536;

    fn insert(&mut self, key: [u8; 20], who: Who) {
        if self.by_key.insert(key, who).is_none() {
            self.order.push_back(key);
            if self.order.len() > ClaimNotes::CAP
                && let Some(old) = self.order.pop_front()
            {
                self.by_key.remove(&old);
            }
        }
    }
}

/// Whom SP-3 counts a commit against: a publisher by its flood-map key
/// ([`lodestar_filter::flood::Flood::key`]), or a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    Publisher(u64),
    Source(SourceId),
}

impl Flooding {
    /// The state for these registered sources ([`Flooding::claims_from`],
    /// [`Flooding::per_source`]).
    pub(crate) fn for_sources<'a>(
        sources: impl IntoIterator<Item = (SourceId, &'a lodestar_sources::Manifest)>,
    ) -> Flooding {
        use lodestar_sources::Kind;
        let mut f = Flooding::default();
        for (id, m) in sources {
            if m.is(Kind::PeerFinder) || m.is(Kind::Enrichment) {
                continue;
            }
            f.claims_from |= bit(id);
            if LIVE_FEEDS.contains(&m.id) && !m.is(Kind::Importer) {
                f.per_source |= bit(id);
            }
        }
        f
    }

    fn now(&self) -> i64 {
        #[cfg(test)]
        if let Some(t) = self.clock {
            return t;
        }
        unix_now()
    }

    /// Counts `c`'s name against its publisher, or else its source
    /// ([`Flooding::who`]), and returns the level the near-duplicates
    /// have reached. `None` for a find that counts against no one, or a
    /// name with no title. Blocking: it may read the store.
    ///
    /// A find no source that counts made (the crawl's usual commit, the
    /// DHT's alone) costs a bit test and nothing more. A torrent already
    /// stored (in the have-filter) isn't counted: a refetch, or a cache
    /// offering a file again, is the same name, not a new one. A
    /// have-filter false positive leaves one out, which only undercounts.
    fn count(
        &mut self,
        store: &Store,
        have: &Have,
        c: &Committing,
        unverified: &dyn Fn() -> bool,
        now: i64,
    ) -> Option<lodestar_filter::flood::Level> {
        use lodestar_filter::flood::{Origin, signature};
        let named = c.publisher.as_deref().is_some_and(|p| !p.is_empty());
        if !named && (!c.leased || self.finders(c) & self.claims_from == 0) {
            return None;
        }
        if c.results.torrent.swarm_hashes().any(|h| have.contains(&h)) {
            return None;
        }
        let who = self.who(store, c, unverified)?;
        let sig = signature(&c.results.class.title.release.title)?;
        let key = match who {
            Who::Publisher(p) => p,
            Who::Source(s) => self.map.key(Origin::Source(s.get())),
        };
        self.map.record_key(key, sig, now)
    }

    fn finders(&self, c: &Committing) -> u64 {
        c.lease.sources | bit(c.lease.source) | c.results.sources
    }

    /// The flood-map key of `publisher` as `source` names it, when it
    /// names one.
    fn publisher(&self, source: SourceId, publisher: Option<&str>) -> Option<Who> {
        use lodestar_filter::flood::Origin;
        publisher
            .filter(|p| !p.is_empty())
            .map(|p| Who::Publisher(self.map.key(Origin::Publisher(source.get(), p))))
    }

    /// Whom a claim from `source` naming `publisher` counts against.
    fn claim_counts(&self, source: SourceId, publisher: Option<&str>) -> Option<Who> {
        if self.claims_from & bit(source) == 0 {
            return None;
        }
        self.publisher(source, publisher)
            .or_else(|| (self.per_source & bit(source) != 0).then_some(Who::Source(source)))
    }

    /// Notes whom each of `batch`'s claims count against, as the writer
    /// hands them to the store ([`ClaimNotes`]). A claim that counts
    /// against no one isn't noted, nor one for a key already stored,
    /// whose commit is never counted: so a busy cache or enrichment source
    /// never pushes a live feed's notes out.
    fn note_claims(&mut self, batch: &[Discovery], have: &Have) {
        for d in batch {
            let Some(c) = d.found.claims.as_deref() else {
                continue;
            };
            if have.contains(&d.found.key) {
                continue;
            }
            if let Some(who) = self.claim_counts(d.source, c.publisher.as_deref()) {
                self.notes.insert(d.found.key.0, who);
            }
        }
    }

    /// The publisher a cache's claims name, or the claims of the
    /// unverified item the commit promotes; else, for a live feed
    /// ([`LIVE_FEEDS`]), that item's source or the lease's. A publisher
    /// is keyed with the source that named it. An empty publisher is
    /// none. A store read that fails reads as no item.
    ///
    /// A non-live source's claim is found only through its note: its item
    /// is read only when a live feed is among the commit's finders.
    ///
    /// A claimed item the DHT alone fetched, before any feed's sighting
    /// reached its lease, isn't counted.
    fn who(&self, store: &Store, c: &Committing, unverified: &dyn Fn() -> bool) -> Option<Who> {
        // A torrent cache's file counts only against a publisher its
        // claims name (runner, #495): a cache's backfill is lookup
        // traffic, not a stream from one uploader.
        if !c.leased {
            return self.publisher(c.lease.source, c.publisher.as_deref());
        }
        if self.finders(c) & self.claims_from != 0 && unverified() {
            // Claims this start stored: no read.
            if let Some(w) = c
                .results
                .torrent
                .swarm_hashes()
                .find_map(|h| self.notes.by_key.get(&h.0))
            {
                return Some(*w);
            }
            // Without a note, the item is read only when a live feed is
            // among the finders (runner, #495). A non-live source's claim
            // counts only through its note, so one claimed before a
            // restart isn't counted: that undercounts, never overcounts,
            // and keeps a full scrape's bulk commits free of a read.
            if self.finders(c) & self.per_source == 0 {
                return None;
            }
            for h in c.results.torrent.swarm_hashes() {
                let Ok(Some(item)) = store.unverified(Network::Bt, &h.0) else {
                    continue;
                };
                let claimed = item.claims.as_ref().and_then(|x| x.publisher.as_deref());
                if let Some(w) = self.claim_counts(item.source, claimed) {
                    return Some(w);
                }
            }
        }
        let s = c.lease.source;
        (self.per_source & bit(s) != 0).then_some(Who::Source(s))
    }
}

/// A commit judged again with SP-3 at its level and SP-4 inheriting its
/// original, as `at` says ([`Engine::judge_at_commit`]), read as
/// [`rejudge`] reads it ([`with_item`]), an always-adult source's find as
/// adult too. From the first judgment's trail where it holds
/// ([`Engine::judge_at_commit_reusing`]): the verdict is the same.
fn judge_at_commit(
    engine: &Engine,
    r: &Results,
    discovered_at: i64,
    at: AtCommit,
    adult: bool,
    now: i64,
) -> Verdict {
    let other = Other::of(&r.torrent.name, &r.files, r.torrent.legacy_encoding());
    with_item(r, discovered_at, now, |item, facts| {
        let v = engine.judge_at_commit_reusing(&r.trail, item, facts, now, at, adult);
        other.heaviest(engine, item, v, |alt| {
            engine.judge_at_commit(alt, facts, now, at, adult)
        })
    })
}

/// Torrents enriched per background step.
const BACKFILL_BATCH: usize = 256;

/// Import candidates judged per refile step: one short transaction each.
const REFILE_BATCH: usize = 512;
/// Stored torrents the core re-judge reads per batch at most; a batch also
/// stops at `core_rejudge::BATCH_TIME`, since one torrent can take up to
/// the core's budget to judge.
const CORE_REJUDGE_BATCH: usize = 256;
/// How often the writer looks for a reloaded engine
/// ([`Writer::note_engine`]): one read of its version.
const ENGINE_LOOK: Duration = Duration::from_millis(250);
/// Core re-judge batches failed in a row before it goes one at a time.
const CORE_REJUDGE_SINGLE: u32 = 3;
/// The wait after a sweep's first store error in a row, doubling after
/// each further one up to the cap (seconds).
const RETRY_FIRST: i64 = 5;
const RETRY_MAX: i64 = 300;
/// Tries at once of a write that met a correction set since it was judged
/// ([`lodestar_store::Error::CorrectionsMoved`]), before it waits as any
/// failed write does.
const CORRECTION_TRIES: usize = 4;
/// The longest a waiting ingest batch goes between tries (PIPE-03), in
/// seconds: under [`WriteFailures::RECENT`], so a store that keeps failing
/// keeps `/healthz` reporting it, as the flush's commit did every 5 s.
const INGEST_RETRY_MAX: i64 = 60;
const _: () = assert!(INGEST_RETRY_MAX < WriteFailures::RECENT);
/// The first wait before stalled core re-judge ranges are tried again,
/// doubling after each try the breaker stops again up to the cap
/// (seconds).
const STALL_RETRY_FIRST: i64 = 300;
const STALL_RETRY_MAX: i64 = 6 * 3600;

/// The holds a batch decided, as [`transaction`] writes them: for a
/// commit that failed, so they're written again ([`HoldRetry`]). Those
/// in `written` (a promotion's, in its own transaction) are left out.
fn commit_holds(committing: &[Committing], written: &[usize]) -> Vec<unverified::Hold> {
    committing
        .iter()
        .enumerate()
        .filter(|(i, _)| !written.contains(i))
        .filter_map(|(_, c)| {
            let d = c.verdict.as_ref()?;
            let held = match d.action {
                Action::Drop => Held::Tombstone,
                Action::Quarantine => Held::Quarantine,
                _ => return None,
            };
            Some(unverified::Hold {
                hashes: c.results.torrent.swarm_hashes().map(|h| h.0).collect(),
                rule: d.rule.id(),
                action: d.action.code(),
                held,
                sealed: c.sealed.clone(),
                evidence: d.evidence_codes(),
                adult_hold: c.adult_hold(d),
                core: matches!(d.rule, lodestar_filter::RuleRef::Core(_)),
                sig: quarantine_sig(held, &c.results),
                listed: c.read_listing(),
            })
        })
        .collect()
}

/// The payload signature a quarantine of `r` keeps (CS-8a, §20.5.1): a
/// specific payload's, from a file list this node verified itself. A
/// remote worker's result keeps none.
///
/// None either when working it out panics (a bug): the hold is written
/// without one.
fn quarantine_sig(held: Held, r: &Results) -> Option<Payload> {
    let kept = held == Held::Quarantine && r.worker == WorkerId::LOCAL;
    let sig = kept.then(|| {
        crate::caught::judged("commit", || {
            #[cfg(test)]
            tests::panic_on_sig(r.key);
            let p = lodestar_filter::payload_sig(&r.files).filter(|s| s.specific)?;
            let content = || r.files.iter().filter(|f| !f.padding);
            Some(Payload {
                sig: p.sig,
                files: Some(content().count() as u64),
                bytes: Some(content().fold(0, |a: u64, f| a.saturating_add(f.size))),
            })
        })
    });
    sig.flatten().flatten()
}

/// A hold's signature as the store takes it, by its first hash.
fn hold_sig(h: &unverified::Hold) -> Vec<([u8; 20], Payload)> {
    h.sig
        .zip(h.hashes.first())
        .map(|(s, &first)| (first, s))
        .into_iter()
        .collect()
}

/// One store transaction (runs on the blocking pool).
#[allow(clippy::too_many_arguments)]
fn transaction(
    store: &mut Store,
    committing: &[Committing],
    touches: &[Discovery],
    swarm: &[SwarmUpdate],
    cohorts: &[CohortCount],
    counters: &[Counter],
    rows: &Rows,
    events: &[Event],
    backfill_until: i64,
    now: i64,
    quarantine_until: i64,
    class_gen: Option<i64>,
    corrections_gen: Option<i64>,
    refused: &[bool],
    promo: &Promo<'_>,
) -> Result<Outcome, lodestar_store::Error> {
    // Filtered torrents are never stored: a drop leaves a tombstone, a
    // quarantine a sealed name (§20.3). Other actions (from rules that
    // don't hold torrents back) don't stop storage.
    let held = |c: &Committing| match c.verdict.as_ref().map(|h| h.action) {
        Some(Action::Drop) => Some(Held::Tombstone),
        Some(Action::Quarantine) => Some(Held::Quarantine),
        _ => None,
    };
    let (mut blocked, accepted): (Vec<usize>, Vec<usize>) = (0..committing.len())
        .partition(|&i| held(&committing[i]).is_some() || refused.get(i).copied().unwrap_or(false));
    // One hit per decision (held, marked or shadow), for the review
    // queue and the replay (§20.7).
    let records: Vec<(usize, &Decision, bool)> = committing
        .iter()
        .enumerate()
        .flat_map(|(i, c)| {
            c.verdict
                .iter()
                .map(move |d| (i, d, false))
                .chain(c.shadow.iter().map(move |d| (i, d, true)))
        })
        .collect();
    let hashes: Vec<Vec<[u8; 20]>> = committing
        .iter()
        .map(|c| c.results.torrent.swarm_hashes().map(|h| h.0).collect())
        .collect();
    let owned: Vec<(String, Vec<u8>)> = records
        .iter()
        .map(|(_, d, _)| (d.rule.id(), d.evidence_codes()))
        .collect();
    let filtered: Vec<Filtered<'_>> = records
        .iter()
        .zip(&owned)
        .map(|(&(i, d, shadow), (rule, evidence))| {
            let c = &committing[i];
            Filtered {
                hashes: &hashes[i],
                rule,
                action: d.action.code()
                    | if shadow { SHADOW } else { 0 }
                    | if c.read_listing() { LISTED } else { 0 },
                held: if shadow { None } else { held(c) },
                sealed: c.sealed.as_deref().filter(|_| !shadow),
                evidence,
                at: now,
                expires_at: quarantine_until,
                // Held by the Adult-only core only because your rule made
                // it adult: a tombstone when the quarantine ends (§20.9).
                adult_hold: !shadow && c.adult_hold(d),
            }
        })
        .collect();
    // A quarantine keeps the payload signature of a specific payload until
    // its name is purged: confirming the hold adds it to the floor
    // (§20.5.2).
    let hold_sigs: Vec<([u8; 20], Payload)> = committing
        .iter()
        .zip(&hashes)
        .filter_map(|(c, hs)| {
            let sig = quarantine_sig(held(c)?, &c.results)?;
            Some((*hs.first()?, sig))
        })
        .collect();
    let all_prepared: Vec<PreparedTorrent<'_>> = accepted
        .iter()
        .map(|&i| {
            let Committing { results, lease, .. } = &committing[i];
            PreparedTorrent {
                torrent: &results.torrent,
                discovered_at: lease.discovered_at,
                metadata_at: results.metadata_at,
                extra_flags: (if lease.discovered_at < backfill_until {
                    flags::BACKFILL
                } else {
                    0
                }) | if results.private_source {
                    flags::PRIVATE_SOURCE
                } else {
                    0
                } | marks(committing[i].verdict.as_ref())
                    | if committing[i].imported() {
                        flags::IMPORTED
                    } else {
                        0
                    },
                source: lease.source,
                verified: true,
            }
        })
        .collect();
    // A hold deletes what's stored under it: only on your corrections as
    // they are now.
    let mut holds_stored = false;
    for c in committing.iter().filter(|c| held(c).is_some()) {
        for h in c.results.torrent.swarm_hashes() {
            holds_stored |= store.find(&h)?.is_some();
        }
    }
    // Promotion (§18.5): a verified torrent whose hash an unverified item
    // holds promotes it under the item's id, whichever path fetched it
    // (a verification fetch, or the crawler finding the same hash), and is
    // never stored twice. Before the batch's inserts, so the id is kept.
    // A store with no unverified items (no source with claims) skips it.
    let mut promoted: Vec<(usize, i64, bool)> = Vec::new();
    let mut promoted_as: Vec<(usize, i64, SourceId)> = Vec::new();
    let mut promo_held: Vec<usize> = Vec::new();
    // A promotion failed: nothing after it is tried.
    let mut failed: Option<lodestar_store::Error> = None;
    let mut rest: Vec<usize> = Vec::with_capacity(accepted.len());
    let mut prepared: Vec<PreparedTorrent<'_>> = Vec::with_capacity(accepted.len());
    let check = !accepted.is_empty() && store.has_unverified()?;
    // The classification rules changed since the batch was classified
    // (§20.9): a promotion is stored without its enrichment, so the
    // background pass enriches it under the current rules, as `write`
    // marks its own rows.
    let stale_promo = check && class_gen.is_some() && store.class_gen().ok() != class_gen;
    for (&i, pt) in accepted.iter().zip(&all_prepared) {
        if !check {
            rest.push(i);
            prepared.push(*pt);
            continue;
        }
        let done = step(store, "promote", |store| {
            promote(store, &committing[i], pt, now, stale_promo, promo)
        });
        match done {
            Ok(Promotion::None) => {
                rest.push(i);
                prepared.push(*pt);
            }
            Ok(Promotion::Stored(id, new, by)) => {
                promoted.push((i, id, new));
                if let Some((cohort, source)) = by {
                    promoted_as.push((i, cohort, source));
                }
            }
            Ok(Promotion::Held) => promo_held.push(i),
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    blocked.extend(&promo_held);
    // Other sources that reported a key while it was leased, then the
    // rediscoveries.
    let mut all_touches: Vec<Touch> = accepted
        .iter()
        .filter(|i| !blocked.contains(i))
        .map(|&i| &committing[i])
        .map(|c| {
            (
                &c.results,
                c.lease.sources | c.results.sources,
                c.lease.source,
            )
        })
        .filter(|&(_, sources, first)| sources != bit(first))
        .map(|(r, sources, _)| Touch {
            hash: r.key,
            sources,
            at: r.metadata_at,
            public: !r.private_source,
        })
        .collect();
    let extra = all_touches.len();
    all_touches.extend(touches.iter().map(|d| Touch {
        hash: d.found.key,
        sources: bit(d.source),
        at: d.at,
        public: !d.found.private_source,
    }));
    let hashes_of = |i: usize| committing[i].results.torrent.swarm_hashes().collect();
    let batch = WriteBatch {
        prepared: &prepared,
        touches: &all_touches,
        swarm,
        counters,
        cohorts,
        queue: lodestar_store::QueueDelta {
            ended: &rows.ended,
            added: &rows.added,
        },
        events,
        filtered: &filtered,
        hold_sigs: &hold_sigs,
        class_gen,
        holds_gen: corrections_gen.filter(|_| holds_stored),
        lists_epoch: Some(promo.lists_epoch),
        core_epoch: Some(promo.core_epoch),
        prepared_by: &rest
            .iter()
            .map(|&i| committing[i].results.worker.0)
            .collect::<Vec<_>>(),
        ..WriteBatch::default()
    };
    let written = match failed {
        Some(e) => Err(e),
        None => step(store, "write", |store| store.write(&batch)),
    };
    let written = match written {
        Ok(w) => w,
        // The promotions before it committed on their own: report them.
        Err(e) if !promoted.is_empty() || !promo_held.is_empty() => {
            return Ok(Outcome {
                stored: promoted
                    .into_iter()
                    .map(|(i, id, new)| (i, id, new, hashes_of(i)))
                    .collect(),
                promoted_as,
                failed: Some(e),
                blocked: promo_held,
                deleted: Vec::new(),
                refused: Vec::new(),
                touched: Vec::new(),
                swarm: Vec::new(),
                stale_class: stale_promo,
                corrected: false,
            });
        }
        Err(e) => return Err(e),
    };
    let mut refused = Vec::new();
    let mut held_since = Vec::new();
    let stored: Vec<_> = rest
        .iter()
        .zip(&written.prepared)
        .filter_map(|(&i, ins)| match ins {
            Inserted::New(id) | Inserted::Existing(id) => {
                Some((i, *id, matches!(ins, Inserted::New(_))))
            }
            // Held since it was judged (the store read its holds in the
            // write's own transaction): never stored.
            Inserted::Held => {
                held_since.push(i);
                None
            }
            Inserted::Refused => {
                refused.push(i);
                None
            }
        })
        .collect::<Vec<_>>()
        .into_iter()
        .chain(promoted)
        .map(|(i, id, new)| (i, id, new, hashes_of(i)))
        .collect();
    // Stored, then deleted by a hold in the same batch: blocked, so it's
    // neither counted stored nor learnt as had.
    let (stored, gone): (Vec<_>, Vec<_>) = stored
        .into_iter()
        .partition(|s: &(usize, i64, bool, Vec<InfoHash>)| !written.deleted.contains(&s.1));
    blocked.extend(gone.iter().map(|s| s.0));
    blocked.extend(held_since);
    Ok(Outcome {
        stored,
        promoted_as,
        failed: None,
        blocked,
        deleted: written.deleted,
        refused,
        stale_class: written.stale_class || stale_promo,
        corrected: false,
        touched: written.touched[extra..].to_vec(),
        swarm: written.swarm,
    })
}

/// What promotion needs besides the store: the rules to judge an item's
/// claims again under, and how to hold and mark what they hold.
struct Promo<'a> {
    engine: &'a Engine,
    /// The lists epoch of the engine that judged the batch.
    lists_epoch: i64,
    /// Its core epoch.
    core_epoch: i64,
    ctx: unverified::Ctx<'a>,
    stats: &'a UnverifiedStats,
    mark: &'a dyn Fn(&Store, &[[u8; 20]]),
}

/// What [`promote`] did with one verified torrent.
enum Promotion {
    /// No unverified item holds its hashes: it's inserted as usual.
    None,
    /// Promoted (`true`: under the item's id) or merged into a torrent
    /// already stored under the hash (`false`). A kept one carries the
    /// cohort and source its row records, for the funnel.
    Stored(i64, bool, Option<(i64, SourceId)>),
    /// One of its hashes was held since it was judged: not stored.
    Held,
}

/// Promotes the unverified items under a verified torrent's swarm hashes
/// (one, or two for a hybrid whose v1 and v2 keys were found apart).
///
/// **The duplicate check costs one probe of `unverified_items`' unique
/// `(network, key)` index per swarm hash**, on every crawler insert (the
/// per-insert measurement in `2026-11-02-SRC-2.md`). There's no trigger
/// on `torrents` inserts (SRC-1).
///
/// The item's claims never change the verified metadata: a claimed file
/// list that contradicts it only adds the `claim-mismatch` junk reason
/// (§18.5). The promotion is counted as newly searchable when its id is
/// already below the index watermark (`Store::promote`).
fn promote(
    store: &mut Store,
    c: &Committing,
    pt: &PreparedTorrent<'_>,
    now: i64,
    stale_class: bool,
    promo: &Promo<'_>,
) -> Result<Promotion, lodestar_store::Error> {
    let stats = promo.stats;
    let r = &c.results;
    // Merged into a torrent already stored, which may take its metadata:
    // it takes the type that goes with it too, marked for the backfill
    // when the rules or your corrections changed since it was judged.
    let mut merges = false;
    for h in r.torrent.swarm_hashes() {
        merges |= stale_class && store.find(&h)?.is_some();
    }
    // Your Not junk correction leaves no reason to add.
    let not_junk = c.own.is_some_and(|c| c.not_junk);
    let mut out = Promotion::None;
    let hashes: Vec<[u8; 20]> = r.torrent.swarm_hashes().map(|h| h.0).collect();
    for h in r.torrent.swarm_hashes() {
        let Some(item) = store.unverified(Network::Bt, &h.0)? else {
            continue;
        };
        // The claims are judged again under the current rules first: a
        // rule added since they were stored, which the sweep hasn't
        // reached yet, must not let them be promoted.
        let hold = match &item.claims {
            Some(c) => {
                let adult = promo.ctx.adult.any(item.sources) || promo.ctx.adult.has(item.source);
                // A details section is judged with the verified name too,
                // as at ingest and in the refile (ENR-9b): which arrived
                // first must not decide whether the pair is judged.
                let context = c.details.is_some().then_some(r.torrent.name.as_str());
                unverified::judge_in(promo.engine, h.0, c, context, promo.ctx.sealer, adult, now)
            }
            None => None,
        };
        // Claims the core holds as CS-0a hold only the claims: they go, as
        // for any other rule's hold, and the verified torrent is judged on
        // its own metadata.
        let non_core = matches!(&hold, Some(h) if !h.core || h.too_large());
        let drop_claims = non_core || (hold.is_none() && item.unreadable);
        match hold {
            // The floor or the core: the hash is held, and nothing is
            // stored under it (the item goes, journalled).
            Some(mut hold) if hold.core && !hold.too_large() => {
                hold.hashes = hashes.clone();
                (promo.mark)(store, &hold.hashes);
                let f = hold.filtered(now, promo.ctx.quarantine_secs);
                let refiled = RefiledUnverified {
                    id: item.id,
                    filtered: Some(f),
                };
                store.refile_unverified(&[refiled], || true)?;
                stats.held.fetch_add(1, Ordering::Relaxed);
                return Ok(Promotion::Held);
            }
            // Any other hold, or claims that can't be read: the claims
            // can't override verified metadata, so they're dropped and the
            // torrent is judged on its own. The item goes, or, for a source
            // `promo.ctx` marks, is kept without them and promoted.
            _ if drop_claims => {
                let keep = unverified::kept_without_claims(&item, promo.ctx);
                let refiled = RefiledUnverified {
                    id: item.id,
                    filtered: None,
                };
                let ids: &[i64] = if keep { &[item.id] } else { &[] };
                store.refile_unverified_keeping(&[refiled], ids, || true)?;
                if non_core {
                    stats.dropped.fetch_add(1, Ordering::Relaxed);
                }
                if !keep {
                    continue;
                }
            }
            _ => {}
        }
        // Claims dropped above aren't applied.
        let claims = item.claims.as_ref().filter(|_| !drop_claims);
        let fixed = if stale_class {
            let marked = |e: &Enriched| Enriched {
                version: 0,
                ..e.clone()
            };
            let e = r.torrent.enrichment.as_ref().filter(|_| merges);
            Some(Prepared {
                enrichment: e.map(marked),
                ..r.torrent.clone()
            })
        } else {
            claims
                .filter(|_| !not_junk)
                .and_then(|c| unverified::with_mismatch(&r.torrent, &r.files, c))
        };
        // Counted once stored under the item's own id: a merge keeps the
        // stored torrent's enrichment, so there's no mismatch recorded.
        let mismatch = !stale_class && fixed.is_some();
        let t = PreparedTorrent {
            torrent: fixed.as_ref().unwrap_or(pt.torrent),
            ..*pt
        };
        match store.promote_from(
            item.id,
            &t,
            unverified::SEARCHABLE,
            now,
            r.worker.0,
            Some(promo.lists_epoch),
            Some(promo.core_epoch),
        )? {
            Promoted::Kept(id) => {
                stats.promoted.fetch_add(1, Ordering::Relaxed);
                if mismatch {
                    stats.mismatches.fetch_add(1, Ordering::Relaxed);
                }
                // As the row records it: the earlier discovery, and the
                // item's own source as `first_source`.
                let cohort = item.first_at.min(pt.discovered_at).div_euclid(3600);
                out = Promotion::Stored(id, true, Some((cohort, item.source)));
            }
            Promoted::Merged(id) => {
                stats.merged.fetch_add(1, Ordering::Relaxed);
                if matches!(out, Promotion::None) {
                    out = Promotion::Stored(id, false, None);
                }
            }
            Promoted::Held => return Ok(Promotion::Held),
            Promoted::Gone => {}
        }
    }
    Ok(out)
}

/// The flag bits for a rule that keeps a torrent but changes how it's
/// shown (§20.3).
fn marks(decision: Option<&Decision>) -> i64 {
    let mark = match decision.map(|d| d.action) {
        Some(Action::Hide) => flags::HIDDEN,
        Some(Action::Demote) => flags::DEMOTED,
        Some(Action::Flag) => flags::FLAGGED,
        _ => 0,
    };
    // SP-3 and SP-4 judge only here, at commit (a publisher's rate, a
    // clone's original): a re-judge of the stored torrent can't judge them
    // again, so it keeps the marks they gave.
    let at_commit = decision.is_some_and(|d| {
        matches!(
            d.rule,
            lodestar_filter::RuleRef::Pack(
                lodestar_filter::packs::PackRule::Sp3 | lodestar_filter::packs::PackRule::Sp4
            )
        )
    });
    if mark != 0 && at_commit {
        mark | flags::MARKS_KEPT
    } else {
        mark
    }
}

fn bit(source: SourceId) -> u64 {
    1u64 << source.get()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_bencode::{OwnedValue, to_vec};
    use lodestar_classify::{ContentType, Record, classify};
    use lodestar_cluster::Token;
    use lodestar_filter::{Core, CoreRule, CsList, Lists, RuleRef, Switches, TermSet};
    use lodestar_metainfo::{Info, TextEncoding};
    use lodestar_store::{Store, StoreConfig};

    use crate::gate::GateStats;

    /// A child-role and a sexual stand-in ten words apart: only the
    /// Adult-only CS-5a (window 12) can catch it, not CS-4a (window 8).
    const NAME: &str = "Studiox Rolea one two three four five six seven eight nine Lexa";

    fn engine() -> Engine {
        let lists = Lists {
            sexual: TermSet::of(&["lexa"]),
            child_roles: TermSet::of(&["rolea"]),
            codes: TermSet::of(&["codex"]),
        };
        Engine::new(Core::new(lists, CsList::default(), Switches::default()))
    }

    /// The keys whose payload signature panics, and those whose judging
    /// with a correction does, beside what [`read_with`] catches.
    static SIG_PANICS: std::sync::Mutex<Vec<InfoHash>> = std::sync::Mutex::new(Vec::new());
    static CORRECTING_PANICS: std::sync::Mutex<Vec<InfoHash>> = std::sync::Mutex::new(Vec::new());

    fn panics_on(on: &std::sync::Mutex<Vec<InfoHash>>, key: InfoHash) {
        let on = on.lock().unwrap_or_else(|e| e.into_inner()).contains(&key);
        assert!(!on, "injected");
    }

    pub(super) fn panic_on_sig(key: InfoHash) {
        panics_on(&SIG_PANICS, key);
    }

    pub(super) fn panic_on_correcting(key: InfoHash) {
        panics_on(&CORRECTING_PANICS, key);
    }

    fn results() -> Results {
        results_named(NAME)
    }

    /// A commit judged again (a remote worker's, or one under older
    /// rules) judges its other views too: a rule that only a view matches
    /// holds it, whether the commit records its legacy encoding or the
    /// commit, as a worker's does, records none.
    #[test]
    fn the_commit_judges_every_reading() {
        let gbk = TextEncoding::for_label(b"gbk").unwrap();
        // The kept name's own bytes, read in GBK.
        let kept = "Caf\u{e9}";
        let read = gbk.decode(kept.as_bytes()).into_owned();
        let read = read.trim_start_matches("Caf");
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        store
            .add_rule(read, Action::Hide.code(), None, None)
            .unwrap();
        let filter = crate::default_filter();
        assert!(crate::load_filter(&filter, &crate::StoreFilter::read(&store).unwrap()).is_empty());
        let engine = filter.current();
        assert_eq!(
            rejudge(&engine, &mut results_named(kept), 0, 0).decision,
            None
        );
        for legacy in [Some(gbk.id()), None] {
            let mut r = results_named(kept);
            r.torrent.legacy_enc = legacy;
            let v = rejudge(&engine, &mut r, 0, 0);
            assert_eq!(
                v.decision.map(|d| d.action),
                Some(Action::Hide),
                "{legacy:?}"
            );
            let v = judge_at_commit(&engine, &r, 0, AtCommit::default(), false, 0);
            assert_eq!(
                v.decision.map(|d| d.action),
                Some(Action::Hide),
                "{legacy:?}"
            );
        }
        // Recorded as UTF-8: one reading.
        let mut r = results_named(kept);
        r.torrent.legacy_enc = Some(TextEncoding::UTF8.id());
        assert_eq!(rejudge(&engine, &mut r, 0, 0).decision, None);
    }

    fn info_named(name: &str) -> Vec<u8> {
        to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                (
                    b"name".to_vec(),
                    OwnedValue::Bytes(format!("{name}.mp4").into_bytes()),
                ),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .collect(),
        ))
    }

    fn results_named(name: &str) -> Results {
        let raw = to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                (
                    b"name".to_vec(),
                    OwnedValue::Bytes(format!("{name}.mp4").into_bytes()),
                ),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .collect(),
        ));
        let info = Info::parse(&raw).unwrap();
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut torrent = store.preparer().prepare(&info, None).unwrap();
        let files = crate::enrich::file_infos(
            &info.files,
            info.path_encoding,
            lodestar_classify::payload::Layout::of(&info),
        );
        let (enriched, class) = crate::enrich::enrich_infos(&torrent.name, &files);
        torrent.enrichment = Some(enriched);
        Results {
            key: info.primary_hash(),
            token: Token(1),
            worker: WorkerId(7),
            torrent,
            sources: 1,
            metadata_at: 0,
            files,
            class,
            verdict: Verdict::default(),
            version: 0,
            trail: lodestar_filter::Trail::default(),
            fix: None,
            private_source: false,
            source_adult: false,
        }
    }

    /// Makes every write that inserts into `table` fail as a full disk
    /// does (`SQLITE_FULL`, an error a later try can get past): a trigger
    /// writes a large blob into a database capped just above its size.
    /// Undone by [`disk_freed`].
    fn disk_full_on(store: &Store, table: &str) {
        let conn = store.connection();
        conn.execute_batch("CREATE TABLE IF NOT EXISTS main.fill_up (b BLOB)")
            .unwrap();
        let pages: i64 = conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        conn.pragma_update(None, "max_page_count", pages + 256)
            .unwrap();
        conn.execute_batch(&format!(
            "CREATE TEMP TRIGGER fail_write BEFORE INSERT ON main.{table}
             BEGIN INSERT INTO main.fill_up VALUES (zeroblob(16777216)); END"
        ))
        .unwrap();
    }

    fn disk_freed(store: &Store) {
        let conn = store.connection();
        conn.execute_batch("DROP TRIGGER fail_write").unwrap();
        conn.pragma_update(None, "max_page_count", 1_073_741_823i64)
            .unwrap();
    }

    #[test]
    fn a_failing_queue_is_logged_once_a_minute() {
        let first = Instant::now();
        assert!(queue_failed_due(None, first));
        let after = |secs| queue_failed_due(Some(first), first + Duration::from_secs(secs));
        assert!(!after(0) && !after(5) && !after(59));
        assert!(after(60) && after(600));
    }

    fn writer(store: Store, coordinator: Arc<Coordinator>, gate: Arc<GateStats>) -> Writer {
        Writer {
            queue_failed: None,
            sightings: None,
            store: Some(store),
            adult: AdultSources::default(),
            flood: Default::default(),
            enrichers: Default::default(),
            enricher_consent: Default::default(),
            backfill_after: 0,
            backfill_skipped: Default::default(),
            backfill_done: true,
            backfill_backoff: Default::default(),
            reenrich: Arc::default(),
            cfg: WriterConfig {
                flush_every: Duration::from_secs(60),
                batch_max: 8,
                batch_wait: Duration::from_millis(1),
                backfill_until: 0,
                quarantine_secs: 86_400,
                hits_secs: 86_400,
                rejudge_yield: None,
            },
            have: Arc::new(Have::new(1024)),
            funnel: Arc::default(),
            rollups: Arc::default(),
            owed: Owed::default(),
            flushed: None,
            filter: Arc::new(Handle::new(engine())),
            sealer: None,
            parses: crate::parse::Parses::main(16 << 20),
            held: Arc::default(),
            last_purge: 0,
            coordinator,
            stats: Arc::default(),
            gate,
            hot: None,
            health: None,
            candidates: Default::default(),
            // Off unless a test starts it.
            core_rejudge: CoreSweep {
                done: true,
                ..Default::default()
            },
            list_pending: Default::default(),
            change_scan: crate::change_scan::ChangeScan::new(),
            hold_retry: Default::default(),
            retained: None,
            ingest_backoff: Default::default(),
            upkeep: Default::default(),
            stopping: false,
            gate_claims: GateClaims::default(),
            key_scan: KeyScan::default(),
            claim_fill: ClaimFill::default(),
            sweep: unverified::Sweep {
                done: true,
                ..Default::default()
            },
            verify: Default::default(),
            between: None,
            before_leases: None,
            marked: None,
            crash_before_adult: false,
            fail_writes: None,
        }
    }

    /// Leases `r`'s key to its worker and gives it the token.
    fn leased(c: &Coordinator, mut r: Results) -> Results {
        let claim = lodestar_cluster::Claim {
            key: r.key,
            source: SourceId::new(1).unwrap(),
            strategy: 0,
            at: 0,
        };
        let lodestar_cluster::Claimed::Granted(token) = c.claim(r.worker, claim, 0) else {
            panic!("granted")
        };
        r.token = token;
        r
    }

    /// A refetch the peer finder leased (a partial import's upgrade) of a
    /// torrent an always-adult source found before counts as that source's:
    /// the stored row's finders are read, not only the lease's.
    #[test]
    fn a_stored_rows_always_adult_finder_counts_at_commit() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let gate = Arc::new(GateStats::new(0));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 1).unwrap();
        let adult = store.register_source("adult", "1", 1).unwrap();
        let r = results();
        let lease = Lease {
            holder: WorkerId::LOCAL,
            token: Token(1),
            cohort: 0,
            source: dht,
            sources: bit(dht),
            strategy: 0,
            discovered_at: 0,
            finder: None,
        };
        let mut w = writer(store, coordinator, gate);
        w.adult = AdultSources(bit(adult));
        let c = Committing::new(r, lease, true);
        // Not stored yet, and only the DHT found it: not adult.
        assert!(!source_adult(w.store.as_ref().unwrap(), w.adult, &c, false));
        let store = w.store.as_mut().unwrap();
        store
            .write(&WriteBatch {
                prepared: &[PreparedTorrent {
                    torrent: &c.results.torrent,
                    discovered_at: 0,
                    metadata_at: 0,
                    extra_flags: 0,
                    source: adult,
                    verified: true,
                }],
                ..WriteBatch::default()
            })
            .unwrap();
        assert!(
            source_adult(w.store.as_ref().unwrap(), w.adult, &c, false),
            "the stored row's finder"
        );
        w.adult = AdultSources::default();
        assert!(
            !source_adult(w.store.as_ref().unwrap(), w.adult, &c, false),
            "none registered"
        );
    }

    /// The gate at the writer's commit: new once, then already stored; a
    /// stale lease is a duplicate; a failed transaction loses its batch.
    #[tokio::test]
    async fn the_writer_commit_counts_each_gate_outcome() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let gate = Arc::new(GateStats::new(0));
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut w = writer(store, coordinator.clone(), gate.clone());
        let (retry, _retry_rx) = mpsc::channel(4);
        let count = |g: &GateStats| {
            (
                g.new_verified(Origin::Network),
                g.excluded(Excluded::AlreadyStored),
                g.excluded(Excluded::Duplicate),
                g.excluded(Excluded::StoreFailed),
            )
        };

        w.commit(
            vec![leased(&coordinator, results())],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        assert_eq!(count(&gate), (1, 0, 0, 0));
        w.commit(
            vec![leased(&coordinator, results())],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        assert_eq!(count(&gate), (1, 1, 0, 0));
        // Under a token that was never current.
        w.commit(vec![results()], vec![], vec![], vec![], &retry)
            .await;
        assert_eq!(count(&gate), (1, 1, 1, 0));

        let mut r = results();
        r.key = lodestar_metainfo::InfoHash([9; 20]);
        let r = leased(&coordinator, r);
        w.store
            .as_ref()
            .unwrap()
            .connection()
            .execute_batch("PRAGMA query_only = ON")
            .unwrap();
        w.commit(vec![r], vec![], vec![], vec![], &retry).await;
        assert_eq!(count(&gate), (1, 1, 1, 1));
        assert_eq!(w.stats.errors.load(Ordering::Relaxed), 1);
        assert_eq!(w.stats.stored.load(Ordering::Relaxed), 1);
    }

    /// X-cluster-funnel-commit: a remote worker's result whose batch was
    /// accepted, its lease then expired a TTL after the mark (the
    /// fetched-lease rule) before the writer committed it, is counted
    /// Stored once when it commits: the key leaves flight, and the funnel
    /// balances (harvested = stored + lost + in flight).
    #[tokio::test]
    async fn a_commit_after_its_fetched_lease_expired_counts_stored_once() {
        use lodestar_cluster::FetchedReport;
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel.clone()));
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
        w.funnel = funnel.clone();
        let (retry, _retry_rx) = mpsc::channel(4);
        let r = leased(&coordinator, results());
        let (key, token, worker) = (r.key, r.token, r.worker);
        assert_ne!(worker, WorkerId::LOCAL);
        let authority = coordinator.authority();
        assert!(matches!(
            authority.fetched(worker, &key, token, 10),
            FetchedReport::Marked(_)
        ));
        // The expiry lands after the store commit, before the lease ends:
        // the writer took the result under a current lease.
        let expiring = authority.clone();
        w.before_leases = Some(Box::new(move || {
            expiring.heartbeat(worker, 611);
            assert_eq!(expiring.expire(611), 1);
            assert!(expiring.in_flight(&key), "waiting for a re-grant");
        }));
        w.commit(vec![r], vec![], vec![], vec![], &retry).await;
        w.before_leases = None;
        // The commit writes the funnel's counts with it: read them there.
        let stage = |w: &Writer, stage: Stage| -> i64 {
            w.store
                .as_ref()
                .unwrap()
                .cohorts(i64::MIN, i64::MAX)
                .unwrap()
                .iter()
                .filter(|c| c.stage == stage as u8)
                .map(|c| c.count)
                .sum::<i64>()
                + funnel.total(stage, None)
        };
        assert_eq!(
            (stage(&w, Stage::Harvested), stage(&w, Stage::Stored)),
            (1, 1)
        );
        assert!(!authority.in_flight(&key), "out of flight");
        assert_eq!(w.stats.stored.load(Ordering::Relaxed), 1);
        // The same result again: the writer's fencing drops it (its lease
        // is gone), so nothing more is counted. That a settle happens once
        // is the lease units' to show.
        let again = Results { token, ..results() };
        w.commit(vec![again], vec![], vec![], vec![], &retry).await;
        assert_eq!(stage(&w, Stage::Stored), 1);
    }

    /// A failed commit starts a run of write failures, which `/healthz`
    /// reports once it has lasted long enough; a commit that goes through
    /// ends it (X-healthz-store-writes).
    #[tokio::test]
    async fn a_failed_commit_marks_store_writes_failing_until_one_commits() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let gate = Arc::new(GateStats::new(0));
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut w = writer(store, coordinator.clone(), gate);
        let (retry, _retry_rx) = mpsc::channel(4);
        // Well past the wait, but within the latest failure's reach.
        let later = || unix_now() + WriteFailures::FAILING_AFTER + 1;
        let query_only = |w: &Writer, on: bool| {
            w.store
                .as_ref()
                .unwrap()
                .connection()
                .execute_batch(if on {
                    "PRAGMA query_only = ON"
                } else {
                    "PRAGMA query_only = OFF"
                })
                .unwrap();
        };

        w.commit(
            vec![leased(&coordinator, results())],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        assert_eq!(w.stats.write_failures.failing_since(later()), None);

        query_only(&w, true);
        let mut r = results();
        r.key = lodestar_metainfo::InfoHash([9; 20]);
        w.commit(
            vec![leased(&coordinator, r)],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        assert_eq!(w.stats.errors.load(Ordering::Relaxed), 1);
        let since = w
            .stats
            .write_failures
            .failing_since(later())
            .expect("a failed commit is a write failure");
        assert!(since <= unix_now());
        assert_eq!(
            w.stats.write_failures.failing_since(since),
            None,
            "too soon"
        );

        query_only(&w, false);
        // A transaction of touches alone isn't a batch that went through.
        let transactions = w.stats.transactions.load(Ordering::Relaxed);
        w.commit(
            vec![],
            vec![sighting(SourceId::new(1).unwrap(), results().key)],
            vec![],
            vec![],
            &retry,
        )
        .await;
        assert_eq!(
            w.stats.transactions.load(Ordering::Relaxed),
            transactions + 1,
            "it committed"
        );
        assert_eq!(
            w.stats.write_failures.failing_since(later()),
            Some(since),
            "still failing"
        );
        w.commit(
            vec![leased(&coordinator, results_named("another"))],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        assert_eq!(w.stats.stored.load(Ordering::Relaxed), 2);
        assert_eq!(w.stats.write_failures.failing_since(later()), None);
    }

    /// Writes failing for [`WriteFailures::FAILING_AFTER`] are reported
    /// while failures keep coming, and stop being reported once a write
    /// goes through or none has failed for [`WriteFailures::RECENT`].
    #[test]
    fn write_failures_are_reported_only_while_they_last() {
        let f = WriteFailures::default();
        let t = 1_000;
        assert_eq!(f.failing_since(t), None, "never failed");
        f.failed(t);
        assert_eq!(f.failing_since(t + WriteFailures::FAILING_AFTER - 1), None);
        // A failure that hasn't come again isn't a run that lasted.
        assert_eq!(f.failing_since(t + WriteFailures::RECENT + 1), None);
        for at in (t..=t + WriteFailures::FAILING_AFTER).step_by(10) {
            f.failed(at);
        }
        let reported = t + WriteFailures::FAILING_AFTER;
        assert_eq!(f.failing_since(reported), Some(t), "the run's start");
        assert_eq!(
            f.failing_since(reported + WriteFailures::RECENT),
            Some(t),
            "the latest failure is still recent"
        );
        assert_eq!(
            f.failing_since(reported + WriteFailures::RECENT + 1),
            None,
            "no failure since: it recovers by itself"
        );
        // A failure after that quiet spell starts a new run.
        let again = reported + WriteFailures::RECENT + 10;
        f.failed(again);
        assert_eq!(f.failing_since(again), None, "a new run");
        f.failed(again + WriteFailures::FAILING_AFTER);
        assert_eq!(
            f.failing_since(again + WriteFailures::FAILING_AFTER),
            Some(again)
        );
        // A write that goes through ends the run.
        f.succeeded();
        assert_eq!(f.failing_since(again + WriteFailures::FAILING_AFTER), None);
        f.failed(again + 100);
        assert_eq!(f.failing_since(again + 100), None, "a new run");
    }

    /// A commit that finds its row already stored (a partial import's
    /// upgrade rewrites it) marks the row's enrichment match for the
    /// backfill and starts the pass (ENR-1b).
    #[tokio::test]
    async fn a_rewritten_match_is_marked_at_commit() {
        use lodestar_store::claims::{AdultEnrichment, AdultKind, Claims};
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let gate = Arc::new(GateStats::new(0));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let enr = store.register_source("enr", "1", 1).unwrap();
        let mut w = writer(store, coordinator.clone(), gate);
        w.enrichers = crate::adult_enrich::EnrichSources::listed(bit(enr));
        let (retry, _retry_rx) = mpsc::channel(4);
        w.commit(
            vec![leased(&coordinator, results())],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        let store = w.store.as_mut().unwrap();
        let id = store.find(&results().key).unwrap().unwrap();
        let section = AdultEnrichment {
            kind: Some(AdultKind::Vr),
            ..AdultEnrichment::new("1")
        };
        let claims = Claims {
            adult: Some(section),
            ..Claims::default()
        };
        assert!(store.put_claims(id, enr, &claims, false).unwrap());
        let current = |w: &Writer| {
            w.store
                .as_ref()
                .unwrap()
                .enrichment(id)
                .unwrap()
                .unwrap()
                .version
                == lodestar_classify::ENRICHMENT_VERSION
        };
        assert!(current(&w));
        assert!(!w.reenrich.load(Ordering::Acquire));
        w.commit(
            vec![leased(&coordinator, results())],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        assert!(!current(&w), "marked for the backfill");
        assert!(w.reenrich.load(Ordering::Acquire));
    }

    /// X-claims-refile-rearm: a refile sweep step that holds back an answer
    /// shaping a record starts the backfill pass at once, so its canonical
    /// title doesn't stay in the record until the next start.
    #[tokio::test]
    async fn a_refile_that_holds_back_an_answer_starts_the_backfill() {
        use lodestar_store::claims::{Claims, Details};
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let gate = Arc::new(GateStats::new(0));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("wikidata", "1", 1).unwrap();
        let mut w = writer(store, coordinator.clone(), gate);
        let (retry, _retry_rx) = mpsc::channel(4);
        w.commit(
            vec![leased(&coordinator, results())],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        let store = w.store.as_mut().unwrap();
        let id = store.find(&results().key).unwrap().unwrap();
        let answer = Claims {
            details: Some(Box::new(Details {
                canonical_title: Some("Badword Show".into()),
                match_confidence: Some(90),
                ..Details::default()
            })),
            ..Claims::default()
        };
        assert!(store.put_claims(id, src, &answer, false).unwrap());
        w.filter.update_engine(|e| {
            let notes = e.load_rules(&lodestar_store::RuleSet {
                rules: vec![lodestar_store::RuleRow {
                    id: 1,
                    query: "badword".into(),
                    action: Action::Drop.code(),
                    enabled: true,
                    shadow_until: None,
                    unless_query: None,
                }],
                ..Default::default()
            });
            assert!(notes.is_empty(), "{notes:?}");
        });
        assert!(!w.reenrich.load(Ordering::Acquire));
        w.sweep = unverified::Sweep::default();
        for step in 0.. {
            if w.sweep.done {
                break;
            }
            assert!(step < 1000, "the sweep never finished: {:?}", w.sweep);
            w.refile_unverified().await;
        }
        let store = w.store.as_ref().unwrap();
        assert!(store.torrent_claims(id).unwrap().is_empty(), "held back");
        assert!(w.reenrich.load(Ordering::Acquire), "the backfill starts");
    }

    /// The commit hook's store errors (ENR-1c): a failed claims read marks
    /// every rewritten row for the backfill and starts the pass, and with no
    /// adult-enrichment source listed the hook does nothing.
    #[tokio::test]
    async fn a_failed_match_read_marks_every_rewritten_row() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let gate = Arc::new(GateStats::new(0));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let enr = store.register_source("enr", "1", 1).unwrap();
        let mut w = writer(store, coordinator.clone(), gate);
        let (retry, _retry_rx) = mpsc::channel(4);
        let lease = |c: &Coordinator| vec![leased(c, results())];
        w.commit(lease(&coordinator), vec![], vec![], vec![], &retry)
            .await;
        let id = w
            .store
            .as_ref()
            .unwrap()
            .find(&results().key)
            .unwrap()
            .unwrap();
        let current = |w: &Writer| {
            w.store
                .as_ref()
                .unwrap()
                .enrichment(id)
                .unwrap()
                .unwrap()
                .version
                == lodestar_classify::ENRICHMENT_VERSION
        };
        // The claims read fails: its table is gone.
        w.store
            .as_ref()
            .unwrap()
            .connection()
            .execute_batch("DROP TABLE torrent_claims")
            .unwrap();
        // No adult-enrichment source listed: the hook doesn't run.
        w.commit(lease(&coordinator), vec![], vec![], vec![], &retry)
            .await;
        assert!(current(&w) && !w.reenrich.load(Ordering::Acquire));
        assert_eq!(w.stats.errors.load(Ordering::Relaxed), 0);
        // Listed: the read fails, so every rewritten row is marked.
        w.enrichers = crate::adult_enrich::EnrichSources::listed(bit(enr));
        w.commit(lease(&coordinator), vec![], vec![], vec![], &retry)
            .await;
        assert!(!current(&w), "marked for the backfill");
        assert!(w.reenrich.load(Ordering::Acquire));
        assert_eq!(w.stats.errors.load(Ordering::Relaxed), 1);
    }

    /// A refetch is never the network's and never the funnel's: one that
    /// stores a new row (its imported row was deleted meanwhile) is a
    /// recovery, kept an import, with no Stored or `STORED`; one whose row
    /// is there is already stored (B-refetch-funnel).
    #[tokio::test]
    async fn a_refetch_commit_is_a_recovery_and_not_the_funnels() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel.clone()));
        let gate = Arc::new(GateStats::new(0));
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut w = writer(store, coordinator.clone(), gate.clone());
        let (retry, _retry_rx) = mpsc::channel(4);
        let refetch = |c: &Coordinator| {
            let mut r = results();
            r.token = c.restore(
                r.worker,
                r.key,
                lodestar_cluster::RestoredLease {
                    cohort: crate::REFETCH_COHORT,
                    source: SourceId::new(1).unwrap(),
                    sources: 0b10,
                    strategy: crate::strategy::REFETCH,
                    discovered_at: 3600,
                },
                0,
            );
            r
        };
        w.commit(vec![refetch(&coordinator)], vec![], vec![], vec![], &retry)
            .await;
        assert_eq!(gate.new_verified(Origin::Recovery), 1);
        assert_eq!(gate.new_verified(Origin::Network), 0);
        w.commit(vec![refetch(&coordinator)], vec![], vec![], vec![], &retry)
            .await;
        assert_eq!(gate.excluded(Excluded::AlreadyStored), 1);
        assert_eq!(gate.new_verified(Origin::Recovery), 1);
        assert!(funnel.drain().is_empty(), "no funnel row");
        assert!(w.rollups.drain().is_empty(), "no STORED");
        let store = w.store.as_mut().unwrap();
        let id = store.find(&results().key).unwrap().unwrap();
        let row = store.torrent(id).unwrap().unwrap();
        assert_ne!(row.flags & flags::IMPORTED, 0);
    }

    fn stored_type(r: &Results) -> ContentType {
        let e = r.torrent.enrichment.as_ref().unwrap();
        Record::decode(&e.data).unwrap().content_type
    }

    /// An always-adult source's result re-judged at commit (a remote
    /// worker's, an older rule set's) is stored adult and judged as adult,
    /// and no Not adult classification rule takes that away.
    #[test]
    fn rejudging_keeps_an_always_adult_sources_result_adult() {
        let mut r = results();
        let detected = classify(&r.torrent.name, &r.files).content_type;
        assert_ne!(detected, ContentType::Adult);
        r.source_adult = true;
        let mut e = engine();
        let d = rejudge(&e, &mut r, 0, 1000).decision.expect("held");
        assert_eq!(d.rule, RuleRef::Core(CoreRule::Cs5a));
        assert_eq!((r.fix, stored_type(&r)), (Some(true), ContentType::Adult));
        // A Not adult rule on its name: still adult, still held.
        e.load_class_rules(&[(1, "studiox".into(), false)]);
        let d = rejudge(&e, &mut r, 0, 1000).decision.expect("held");
        assert_eq!(d.rule, RuleRef::Core(CoreRule::Cs5a));
        assert_eq!((r.fix, stored_type(&r)), (Some(true), ContentType::Adult));
        // The same result from a source that isn't: detection's, unheld.
        r.source_adult = false;
        assert_eq!(rejudge(&e, &mut r, 0, 1000).decision, None);
        assert_ne!(stored_type(&r), ContentType::Adult);
    }

    /// A waiting batch's result judged again after a rule change keeps the
    /// firmer of its two holds.
    #[test]
    fn judging_a_waiting_batch_again_keeps_the_firmer_hold() {
        let held = |e: &Engine, before: &Engine| {
            let mut r = results();
            let v = rejudge(before, &mut r, 0, 1000);
            let source = SourceId::new(1).unwrap();
            let lease = Lease {
                holder: WorkerId::LOCAL,
                token: Token(1),
                cohort: 0,
                source,
                sources: bit(source),
                strategy: 0,
                discovered_at: 0,
                finder: None,
            };
            let mut all = [Committing {
                verdict: v.decision,
                shadow: v.shadow,
                ..Committing::new(r, lease, true)
            }];
            judge_again(e, None, &mut all);
            let [hold] = &commit_holds(&all, &[])[..] else {
                panic!("held once");
            };
            (hold.rule.clone(), hold.adult_hold)
        };
        let adult = (CoreRule::Cs5a.id().to_owned(), true);
        let mut made = engine();
        made.load_class_rules(&[(1, "studiox".into(), true)]);
        let mut yours = engine();
        yours.load_rules(&lodestar_store::RuleSet {
            rules: vec![lodestar_store::RuleRow {
                id: 1,
                query: "studiox".into(),
                action: Action::Quarantine.code(),
                enabled: true,
                shadow_until: None,
                unless_query: None,
            }],
            ..Default::default()
        });
        assert_eq!(held(&yours, &yours), ("U-1".to_owned(), false));
        assert_eq!(held(&engine(), &made), adult);
        assert_eq!(held(&yours, &made), adult);
        assert_eq!(held(&made, &yours), adult);
    }

    /// The writer's own loop, with nothing coming in.
    struct Looped {
        run: tokio::task::JoinHandle<Stopped>,
        finish: oneshot::Sender<Vec<QueuedKey>>,
        _ends: Box<dyn std::any::Any + Send>,
    }

    impl Looped {
        fn start(w: Writer) -> Looped {
            let (results_tx, results) = crate::stages::byte_queue(crate::stages::RESULTS_BYTES, 1);
            let (touches_tx, touches) = mpsc::channel(1);
            let (queues_tx, queues) = mpsc::channel(1);
            let (swarm_tx, swarm) = mpsc::channel(1);
            let (retry, retry_rx) = mpsc::channel(1);
            let (finish, finished) = oneshot::channel();
            let (claims_tx, claims) = mpsc::channel(1);
            let run = tokio::spawn(w.run(WriterIo {
                results,
                touches,
                queues,
                retry,
                finish: finished,
                swarm,
                claims,
                cache: mpsc::channel(1).1,
                stop: lodestar_sources::Shutdown::new().1,
            }));
            let ends = (
                results_tx, touches_tx, queues_tx, swarm_tx, claims_tx, retry_rx,
            );
            Looped {
                run,
                finish,
                _ends: Box::new(ends),
            }
        }

        async fn stop(self) {
            drop(self._ends);
            self.finish.send(Vec::new()).unwrap();
            tokio::time::timeout(Duration::from_secs(30), self.run)
                .await
                .expect("shutdown")
                .unwrap();
        }
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A new payload key and the claims on stored torrents: the scan finds
    /// those whose file list it matches, and the writer holds them, with
    /// no sweep.
    mod keys {
        use super::*;
        use lodestar_store::SigAside;
        use lodestar_store::claims::{ClaimedFile, Claims};

        const N: usize = 9;
        /// The torrents whose claim lists the reported files, and the one
        /// that lists the second key's.
        const BAD: [usize; 2] = [2, 7];
        const LATER: usize = 1;

        fn claims(size: u64) -> Claims {
            Claims {
                name: Some("Garden Tour".into()),
                files: (0..3)
                    .map(|n| ClaimedFile {
                        path: format!("{n}.mkv"),
                        size: Some(size + n),
                    })
                    .collect(),
                ..Claims::default()
            }
        }

        fn sig(c: &Claims) -> u64 {
            let sig = lodestar_filter::payload_sig(&unverified::claimed_files(c)).unwrap();
            assert!(sig.specific);
            sig.sig
        }

        fn first() -> Claims {
            claims((900 << 20) + 1)
        }

        fn second() -> Claims {
            claims((700 << 20) + 1)
        }

        struct Library {
            w: Writer,
            ids: Vec<i64>,
            reported: [u8; 20],
            db: std::path::PathBuf,
            _dir: tempfile::TempDir,
        }

        impl Library {
            fn new() -> Library {
                let dir = tempfile::tempdir().unwrap();
                let db = dir.path().join("t.db");
                let mut store = Store::open(&db, StoreConfig::default()).unwrap();
                store.register_source("dht", "1", 1).unwrap();
                let feed = store.register_source("a", "1", 1).unwrap();
                let ids: Vec<i64> = (0..N)
                    .map(|i| {
                        let raw = info_named(&format!("Garden Tour {i}"));
                        let new = lodestar_store::NewTorrent {
                            info: &Info::parse(&raw).unwrap(),
                            raw_info: Some(&raw),
                            discovered_at: 1,
                            metadata_at: 1,
                            extra_flags: 0,
                            source: SourceId::new(0).unwrap(),
                        };
                        store.insert(&[new]).unwrap()[0].id()
                    })
                    .collect();
                for (i, id) in ids.iter().enumerate() {
                    let c = match i {
                        _ if BAD.contains(&i) => first(),
                        LATER => second(),
                        _ => claims((500 << 20) + 10 * i as u64),
                    };
                    assert!(store.put_claims(*id, feed, &c, false).unwrap());
                }
                // The one reported, whose own files are those.
                let listed = first().files;
                let files = listed.iter().map(|f| {
                    let path = OwnedValue::List(vec![OwnedValue::from(f.path.as_str())]);
                    let length = OwnedValue::Int(f.size.unwrap() as i64);
                    let file = [(b"length".to_vec(), length), (b"path".to_vec(), path)];
                    OwnedValue::Dict(file.into_iter().collect())
                });
                let raw = to_vec(&OwnedValue::Dict(
                    [
                        (b"files".to_vec(), OwnedValue::List(files.collect())),
                        (b"name".to_vec(), OwnedValue::from("Reported")),
                        (b"piece length".to_vec(), OwnedValue::Int(1 << 24)),
                        (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20 * 169])),
                    ]
                    .into_iter()
                    .collect(),
                ));
                let info = Info::parse(&raw).unwrap();
                let new = lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                };
                store.insert(&[new]).unwrap();
                let reported = info.v1.unwrap().0;
                let mut lib = Library {
                    w: Self::writer(store),
                    ids,
                    reported,
                    db,
                    _dir: dir,
                };
                lib.note();
                lib
            }

            fn writer(store: Store) -> Writer {
                let coordinator = Arc::new(Coordinator::new(1, 600, Arc::default()));
                let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
                w.key_scan.page = Some(2);
                w
            }

            fn store(&mut self) -> &mut Store {
                self.w.store.as_mut().unwrap()
            }

            /// The engine reads the store, and the writer sees it.
            fn note(&mut self) {
                let rules = crate::StoreFilter::read(self.w.store.as_ref().unwrap()).unwrap();
                crate::load_filter(&self.w.filter, &rules);
                self.w.note_engine();
            }

            async fn scan(&mut self) {
                for _ in 0..100 {
                    if !self.w.key_scan.ready() {
                        break;
                    }
                    self.w.scan_keys().await;
                }
                assert!(self.w.key_scan.done);
            }

            /// Fills the table of signatures, as the writer does.
            async fn fill(&mut self) {
                for _ in 0..100 {
                    if self.w.claim_fill.done {
                        return;
                    }
                    self.w.fill_claim_sigs().await;
                }
                panic!("never filled");
            }

            fn served(&mut self) -> Vec<usize> {
                let ids = self.ids.clone();
                let store = self.store();
                (0..N)
                    .filter(|i| store.torrent(ids[*i]).unwrap().is_some())
                    .collect()
            }

            /// The torrents that are gone, by their place in the library.
            fn gone(&mut self) -> Vec<usize> {
                let ids = self.ids.clone();
                let store = self.store();
                (0..N)
                    .filter(|i| store.torrent_any(ids[*i]).unwrap().is_none())
                    .collect()
            }
        }

        fn aside(sigs: Vec<u64>) -> SigAside {
            SigAside {
                sigs,
                after: i64::MAX,
                reindexed: i64::MAX,
                ..SigAside::default()
            }
        }

        /// Whichever way a key gets in, the claims it matches are held right
        /// after, with no gate where the search answered for the torrents.
        #[tokio::test]
        async fn every_way_a_key_gets_in_starts_a_scan() {
            let ways = ["report", "confirm", "list", "back"];
            for (way, filled) in ways.into_iter().flat_map(|w| [(w, false), (w, true)]) {
                let mut lib = Library::new();
                if filled {
                    lib.fill().await;
                }
                lib.scan().await;
                assert!(lib.gone().is_empty(), "the control");
                let key = sig(&first());
                let (found, hash) = (aside(vec![key]), lib.reported);
                match way {
                    "report" | "back" => {
                        let done = lib
                            .store()
                            .report_cs_hashes_aside(&[hash], 0, 1, Some(&found))
                            .unwrap();
                        assert_eq!(done.sigs, [key]);
                    }
                    "confirm" => {
                        let done = lib.store().confirm_cs_aside(&hash, 0, 1, Some(&found));
                        assert_eq!(done.unwrap().sigs, [key]);
                    }
                    _ => lib.store().add_cs_sig(key, 1).unwrap(),
                }
                let gated = lib.store().core_gate_progress().unwrap().is_some();
                assert_eq!(gated, way == "list");
                if way == "back" {
                    // Known to the engine, taken out again, and back.
                    lib.note();
                    lib.w.key_scan.page = Some(1);
                    lib.w.scan_keys().await;
                    lib.store().remove_cs_sig(key).unwrap();
                    lib.w.filter.update(|c| c.cs.remove_sig(key));
                    lib.w.note_engine();
                    lib.scan().await;
                    assert!(lib.gone().is_empty(), "the engine hasn't the key");
                    lib.store().add_cs_sig(key, 1).unwrap();
                }
                lib.note();
                assert!(!lib.w.sweep.done, "the sweep still goes over them all");
                lib.scan().await;
                assert_eq!(lib.gone(), BAD, "{way}");
                let h = lib.store().connection();
                let holds: i64 = h
                    .query_row(
                        "SELECT count(*) FROM tombstones WHERE rule = 'CS-8a'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(holds, 2, "{way}");
                // Each records which signature dropped it.
                let causes: i64 = h
                    .query_row(
                        "SELECT count(*) FROM tombstones t JOIN cs_sig_drops d ON d.hash = t.hash
                         WHERE t.rule = 'CS-8a' AND d.sig = ?1",
                        [key as i64],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(causes, 2, "{way}");
                assert_eq!(lib.w.held.pending_len(), 0);
            }
        }

        /// With the table of signatures filled, a report puts aside in its
        /// own transaction every torrent with a claim that lists the same
        /// files, or one that doesn't decode. One is served again only
        /// once its claims are judged.
        #[tokio::test]
        async fn a_report_puts_matching_claims_aside() {
            const ODD: usize = 4;
            for confirm in [false, true] {
                let mut lib = Library::new();
                let odd = lib.ids[ODD];
                let sql = "UPDATE torrent_claims SET data = x'ffffffffffffffff'
                           WHERE torrent_id = ?1";
                assert_eq!(lib.store().connection().execute(sql, [odd]).unwrap(), 1);
                lib.fill().await;
                assert_eq!(lib.served().len(), N, "the control");
                let (found, hash) = (aside(vec![sig(&first())]), lib.reported);
                let store = lib.store();
                if confirm {
                    store.confirm_cs_aside(&hash, 0, 1, Some(&found)).unwrap();
                } else {
                    store
                        .report_cs_hashes_aside(&[hash], 0, 1, Some(&found))
                        .unwrap();
                }
                let others: Vec<usize> = (0..N).filter(|i| *i != ODD && !BAD.contains(i)).collect();
                assert_eq!(lib.served(), others, "with the report");
                assert!(lib.store().core_gate_progress().unwrap().is_none());
                // By an engine that hasn't the key: none comes back.
                lib.w.judge_pending().await;
                assert_eq!(lib.served(), others);
                lib.note();
                for _ in 0..100 {
                    if lib.w.list_pending.done {
                        break;
                    }
                    lib.w.list_pending.backoff.retry_due(i64::MAX);
                    lib.w.judge_pending().await;
                }
                assert_eq!(lib.gone(), BAD);
                assert_eq!(lib.served().len(), N - BAD.len());
                assert!(lib.store().claim_sources(odd).unwrap().is_empty());
                assert_eq!(lib.w.held.pending_len(), 0);
            }
        }

        /// The rules change while a put-aside torrent's claims are judged:
        /// it stays aside, and is judged again under the new ones.
        #[tokio::test]
        async fn a_torrent_aside_stays_when_the_rules_move() {
            let mut lib = Library::new();
            lib.fill().await;
            let (found, hash) = (aside(vec![sig(&first())]), lib.reported);
            lib.store()
                .report_cs_hashes_aside(&[hash], 0, 1, Some(&found))
                .unwrap();
            lib.note();
            let filter = lib.w.filter.clone();
            let mut n = 0;
            let ctx = crate::enrich::Backfill {
                filter: Some(&filter),
                sealer: None,
                quarantine_secs: 1,
                adult: Default::default(),
            };
            let moves = |_: &Store, _: &[[u8; 20]]| filter.update(|_| {});
            for _ in 0..3 {
                let done = crate::core_rejudge::judge_pending(
                    lib.w.store.as_mut().unwrap(),
                    &filter,
                    0,
                    9,
                    &ctx,
                    None,
                    &moves,
                );
                n += usize::from(done.unwrap().unwrap().rejected);
            }
            assert_eq!(n, 3);
            assert!(lib.gone().is_empty());
            assert!(!lib.served().iter().any(|i| BAD.contains(i)));
        }

        /// Filled, a scan judges what the table answers with and reads no
        /// page.
        #[tokio::test]
        async fn a_scan_asks_the_table_once_its_filled() {
            for filled in [false, true] {
                let mut lib = Library::new();
                if filled {
                    lib.fill().await;
                }
                lib.scan().await;
                lib.store().add_cs_sig(sig(&first()), 1).unwrap();
                lib.note();
                // The first step reads the keys.
                for _ in 0..2 {
                    lib.w.scan_keys().await;
                }
                let held = if filled { &BAD[..] } else { &[] };
                assert_eq!(lib.gone(), held);
            }
        }

        /// The writer's own loop fills the table, a restart going on from
        /// the store's place, and not while something is to be judged.
        #[tokio::test]
        async fn the_writers_loop_fills_the_table() {
            let mut lib = Library::new();
            lib.w.claim_fill.page = 2;
            lib.w.claim_fill.fill.batch_size = Some(2);
            for _ in 0..3 {
                lib.w.fill_claim_sigs().await;
            }
            let place = |s: &Store| s.setting_i64("claims.sigs.place").unwrap();
            assert!(place(lib.store()) > Some(0) && !lib.w.claim_fill.done);
            drop(lib.w.store.take());
            let store = Store::open(&lib.db, StoreConfig::default()).unwrap();
            lib.w = Library::writer(store);
            lib.note();
            assert!(!lib.w.fills_claim_sigs(), "the scan looks first");
            let api = Store::open(&lib.db, StoreConfig::default()).unwrap();
            let looped = Looped::start(lib.w);
            until("filled", || api.claim_sigs_filled().unwrap()).await;
            looped.stop().await;
            let found = api.torrents_claimed_with(&[sig(&first())], 9);
            let found = found.unwrap().unwrap();
            assert_eq!(found.len(), BAD.len());
        }

        /// The fill gives way to everything that judges.
        #[tokio::test]
        async fn the_fill_gives_way_to_what_judges() {
            let mut lib = Library::new();
            let w = &mut lib.w;
            w.core_rejudge.done = true;
            w.gate_claims.done = true;
            w.key_scan.done = true;
            w.list_pending.done = true;
            assert!(w.fills_claim_sigs());
            let passes: [fn(&mut Writer) -> &mut bool; 4] = [
                |w| &mut w.core_rejudge.done,
                |w| &mut w.gate_claims.done,
                |w| &mut w.key_scan.done,
                |w| &mut w.list_pending.done,
            ];
            for (i, done) in passes.iter().enumerate() {
                *done(w) = false;
                assert!(!w.fills_claim_sigs(), "{i}");
                *done(w) = true;
            }
            w.claim_fill.done = true;
            assert!(!w.fills_claim_sigs());
        }

        /// Judges a batch of what waits, with `time` for it.
        fn judge_waiting(lib: &mut Library, time: Duration) -> crate::core_rejudge::PendingJudged {
            let filter = lib.w.filter.clone();
            let ctx = crate::enrich::Backfill {
                filter: Some(&filter),
                sealer: None,
                quarantine_secs: 1,
                adult: Default::default(),
            };
            let judged = crate::core_rejudge::judge_pending_with(
                lib.store(),
                &filter,
                0,
                N,
                &ctx,
                None,
                &|_, _| {},
                &lodestar_filter::reclassify::rejudge_core_views,
                time,
            );
            judged.unwrap().unwrap()
        }

        /// Puts the torrents with a claim that lists the reported files
        /// aside, and has the engine read the key.
        async fn put_aside(lib: &mut Library) {
            lib.fill().await;
            let (found, hash) = (aside(vec![sig(&first())]), lib.reported);
            lib.store()
                .report_cs_hashes_aside(&[hash], 0, 1, Some(&found))
                .unwrap();
            lib.note();
            assert_eq!(lib.served().len(), N - BAD.len());
        }

        /// A batch has one time for claims and details: out of it, the
        /// torrents past the first wait with their claims as they were.
        #[tokio::test]
        async fn a_batch_out_of_time_leaves_the_rest_waiting() {
            let mut lib = Library::new();
            put_aside(&mut lib).await;
            let judged = judge_waiting(&mut lib, Duration::ZERO);
            assert_eq!((judged.judged, judged.last), (0, lib.ids[BAD[0]]));
            assert_eq!(lib.gone(), BAD[..1]);
            assert_eq!(lib.served().len(), N - BAD.len());
            let left = lib.ids[BAD[1]];
            assert_eq!(lib.store().claim_sources(left).unwrap().len(), 1);
            assert_eq!(lib.store().list_pending_count().unwrap(), 1);
            judge_waiting(&mut lib, Duration::MAX);
            assert_eq!(lib.gone(), BAD);
        }

        /// The re-judge of every stored torrent looks at its own details
        /// alone: one put aside waits on for its claims to be judged, even
        /// when it goes first.
        #[tokio::test]
        async fn the_rejudge_serves_none_put_aside() {
            let mut lib = Library::new();
            put_aside(&mut lib).await;
            for _ in 0..100 {
                if lib.w.core_rejudge.done {
                    break;
                }
                lib.w.rejudge_core().await;
            }
            assert!(lib.w.core_rejudge.done);
            assert_eq!(lib.served().len(), N - BAD.len());
            assert!(lib.gone().is_empty());
            assert_eq!(lib.store().list_pending_count().unwrap(), BAD.len() as i64);
            judge_waiting(&mut lib, Duration::MAX);
            assert_eq!(lib.gone(), BAD);
        }

        /// None put aside waits for ever: the writer's own loop judges it
        /// after a restart, and serves it again when its claims are gone.
        #[tokio::test]
        async fn a_torrent_aside_is_judged_after_a_restart_or_a_purge() {
            use lodestar_store::unverified::PurgeCursor;
            for purged in [false, true] {
                let mut lib = Library::new();
                put_aside(&mut lib).await;
                while !lib.w.core_rejudge.done {
                    lib.w.rejudge_core().await;
                }
                if purged {
                    let feed = SourceId::new(1).unwrap();
                    lib.store().begin_source_purge(feed, 1).unwrap();
                    let mut from = Some(PurgeCursor::START);
                    while let Some(at) = from {
                        from = lib.store().purge_source(feed, at, 100).unwrap().next;
                    }
                }
                drop(lib.w.store.take());
                let store = Store::open(&lib.db, StoreConfig::default()).unwrap();
                lib.w = Library::writer(store);
                lib.note();
                let api = Store::open(&lib.db, StoreConfig::default()).unwrap();
                let looped = Looped::start(lib.w);
                until("judged", || api.list_pending_count().unwrap() == 0).await;
                looped.stop().await;
                for i in BAD {
                    let served = api.torrent(lib.ids[i]).unwrap().is_some();
                    assert_eq!(served, purged, "{i}");
                }
            }
        }

        /// A claim stored under a source id out of range can't be judged:
        /// it's taken off, and the torrent is served again.
        #[tokio::test]
        async fn a_claim_under_an_odd_source_is_taken_off() {
            let mut lib = Library::new();
            let odd = lib.ids[BAD[0]];
            let c = lib.store().connection();
            c.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA ignore_check_constraints = ON;")
                .unwrap();
            let sql = "UPDATE torrent_claims SET source_id = 200 WHERE torrent_id = ?1";
            assert_eq!(c.execute(sql, [odd]).unwrap(), 1);
            c.execute_batch("PRAGMA foreign_keys = ON; PRAGMA ignore_check_constraints = OFF;")
                .unwrap();
            put_aside(&mut lib).await;
            // Taking it off has the batch judged again.
            assert!(judge_waiting(&mut lib, Duration::MAX).rejected);
            judge_waiting(&mut lib, Duration::MAX);
            assert!(lib.store().claim_sources(odd).unwrap().is_empty());
            assert!(lib.served().contains(&BAD[0]));
            assert_eq!(lib.gone(), BAD[1..]);
        }

        /// Out of time, a scan asks the table for its keys over several
        /// steps, and asks again for those an error left.
        #[tokio::test]
        async fn a_scan_asks_for_its_keys_a_few_at_a_time() {
            let mut lib = Library::new();
            lib.fill().await;
            lib.scan().await;
            for key in [sig(&first()), sig(&second())] {
                lib.store().add_cs_sig(key, 1).unwrap();
            }
            lib.note();
            lib.w.key_scan.keys = Some(1);
            lib.w.key_scan.time = Some(Duration::ZERO);
            // The first step reads the keys, the next asks for one.
            for _ in 0..2 {
                lib.w.scan_keys().await;
            }
            assert!(lib.gone().is_empty());
            let rename = |lib: &mut Library, from: &str, to: &str| {
                let sql = format!("ALTER TABLE {from} RENAME TO {to}");
                lib.store().connection().execute_batch(&sql).unwrap();
            };
            rename(&mut lib, "claim_sigs", "elsewhere");
            lib.w.scan_keys().await;
            assert!(!lib.w.key_scan.ready(), "it failed");
            rename(&mut lib, "elsewhere", "claim_sigs");
            lib.w.key_scan.backoff.retry_due(i64::MAX);
            lib.w.scan_keys().await;
            lib.scan().await;
            assert_eq!(lib.gone(), [LATER, BAD[0], BAD[1]]);
        }

        /// A step after a long one takes fewer claims, never none.
        #[test]
        fn the_fill_takes_less_after_a_long_step() {
            let ms = Duration::from_millis;
            assert_eq!(ClaimFill::paced(64, ms(200)), 32);
            assert_eq!(ClaimFill::paced(1, ms(5_000)), 1);
            assert_eq!(ClaimFill::paced(64, ms(80)), 64);
            assert_eq!(ClaimFill::paced(64, ms(10)), 128);
            assert_eq!(ClaimFill::paced(1024, ms(1)), 1024);
        }

        /// A key added while a scan runs has the next one, from the first
        /// claim.
        #[tokio::test]
        async fn a_key_added_during_a_scan_has_the_next() {
            let mut lib = Library::new();
            lib.scan().await;
            lib.store().add_cs_sig(sig(&first()), 1).unwrap();
            lib.note();
            for _ in 0..3 {
                lib.w.scan_keys().await;
            }
            assert_eq!(lib.gone(), BAD[..1], "past the later key's match");
            lib.store().add_cs_sig(sig(&second()), 1).unwrap();
            lib.note();
            lib.scan().await;
            assert_eq!(lib.gone(), [LATER, BAD[0], BAD[1]]);
        }

        /// A step whose matches take long leaves the rest of its page to
        /// the next.
        #[tokio::test]
        async fn a_long_step_leaves_the_rest_of_its_page() {
            let mut lib = Library::new();
            lib.scan().await;
            lib.store().add_cs_sig(sig(&first()), 1).unwrap();
            lib.note();
            lib.w.key_scan.page = Some(N);
            lib.w.key_scan.time = Some(Duration::ZERO);
            // The first step reads the keys.
            lib.w.scan_keys().await;
            lib.w.scan_keys().await;
            assert_eq!(lib.gone(), BAD[..1]);
            lib.w.scan_keys().await;
            assert_eq!(lib.gone(), BAD);
            lib.scan().await;
            assert_eq!(lib.gone(), BAD);
        }

        /// A key taken out and added again later has a scan again, for the
        /// claims stored meanwhile, also when the writer sees neither
        /// change before both are made.
        #[tokio::test]
        async fn a_key_that_comes_back_has_a_scan_again() {
            for seen in [true, false] {
                let mut lib = Library::new();
                lib.scan().await;
                let (key, id) = (sig(&first()), lib.ids[4]);
                for add in [true, false, true] {
                    if add {
                        lib.store().add_cs_sig(key, 1).unwrap();
                    } else {
                        lib.store().remove_cs_sig(key).unwrap();
                        lib.w.filter.update(|c| c.cs.remove_sig(key));
                    }
                    if add || seen {
                        lib.note();
                        lib.scan().await;
                    }
                    if !add {
                        assert_eq!(lib.gone(), BAD);
                        let feed = SourceId::new(1).unwrap();
                        assert!(lib.store().put_claims(id, feed, &first(), false).unwrap());
                    }
                }
                assert_eq!(lib.gone(), [BAD[0], 4, BAD[1]], "{seen}");
            }
        }

        /// A restart part-way leaves the rest to the ordinary sweep, which
        /// starts from the first claim.
        #[tokio::test]
        async fn a_restart_leaves_the_rest_to_the_sweep() {
            let mut lib = Library::new();
            lib.scan().await;
            lib.store().add_cs_sig(sig(&first()), 1).unwrap();
            lib.note();
            for _ in 0..3 {
                lib.w.scan_keys().await;
            }
            assert_eq!(lib.gone(), BAD[..1]);
            drop(lib.w.store.take());
            let store = Store::open(&lib.db, StoreConfig::default()).unwrap();
            lib.w = Library::writer(store);
            lib.note();
            lib.scan().await;
            assert_eq!(lib.gone(), BAD[..1], "a start covers the keys there are");
            for _ in 0..100 {
                if lib.w.sweep.done {
                    break;
                }
                lib.w.refile_unverified().await;
            }
            assert_eq!(lib.gone(), BAD);
        }

        /// A store error is tried again from the same place, and a claim
        /// that won't read is taken off its torrent alone.
        #[tokio::test]
        async fn a_scan_goes_on_past_what_fails() {
            let mut lib = Library::new();
            lib.scan().await;
            let odd = lib.ids[4];
            {
                let c = lib.store().connection();
                for (pragma, on) in [("ignore_check_constraints", true), ("foreign_keys", false)] {
                    c.pragma_update(None, pragma, on).unwrap();
                }
                let sql = "UPDATE torrent_claims SET source_id = 200 WHERE torrent_id = ?1";
                assert_eq!(c.execute(sql, [odd]).unwrap(), 1);
                c.pragma_update(None, "foreign_keys", true).unwrap();
            }
            lib.store().add_cs_sig(sig(&first()), 1).unwrap();
            lib.note();
            lib.w.scan_keys().await;
            lib.store()
                .connection()
                .execute_batch(
                    "CREATE TEMP VIEW torrent_claims AS
                     SELECT nope(1) AS torrent_id FROM main.torrent_claims",
                )
                .unwrap();
            lib.w.scan_keys().await;
            assert!(!lib.w.key_scan.done && !lib.w.key_scan.ready(), "it waits");
            lib.store()
                .connection()
                .execute_batch("DROP VIEW temp.torrent_claims")
                .unwrap();
            lib.w.key_scan.backoff.retry_due(i64::MAX);
            lib.scan().await;
            assert_eq!(lib.gone(), BAD);
            let left = "SELECT count(*) FROM torrent_claims WHERE torrent_id = ?1";
            let c = lib.store().connection();
            let left: i64 = c.query_row(left, [odd], |r| r.get(0)).unwrap();
            assert_eq!(left, 0);
        }

        /// The writer's own loop takes the scan's steps, and tries again
        /// after an error. The sweep is over here.
        #[tokio::test]
        async fn the_writers_loop_scans() {
            let mut lib = Library::new();
            lib.scan().await;
            // Reported: no gate is set, whose pass would judge them too.
            let (found, hash) = (aside(vec![sig(&first())]), lib.reported);
            lib.store()
                .report_cs_hashes_aside(&[hash], 0, 1, Some(&found))
                .unwrap();
            lib.note();
            lib.w.sweep.done = true;
            lib.w.cfg.flush_every = Duration::from_millis(50);
            let api = Store::open(&lib.db, StoreConfig::default()).unwrap();
            let rename = |from: &str, to: &str| {
                let sql = format!("ALTER TABLE {from} RENAME TO {to}");
                api.connection().execute_batch(&sql).unwrap();
            };
            rename("torrent_claims", "claims_away");
            let (stats, ids) = (lib.w.stats.clone(), lib.ids.clone());
            let looped = Looped::start(lib.w);
            until("the scan fails", || {
                stats.errors.load(Ordering::Relaxed) > 0
            })
            .await;
            rename("claims_away", "torrent_claims");
            let gone = |i: &usize| api.torrent_any(ids[*i]).unwrap().is_none();
            until("the matches are held", || BAD.iter().all(gone)).await;
            looped.stop().await;
        }

        /// The rules change right before a match is held: that hold isn't
        /// written, intake doesn't refuse the hash for it, and the same
        /// page is judged again.
        #[tokio::test]
        async fn a_match_the_rules_overtake_is_judged_again() {
            for filled in [false, true] {
                let mut lib = Library::new();
                if filled {
                    lib.fill().await;
                }
                lib.scan().await;
                let id = lib.ids[BAD[0]];
                let hash = lib.store().torrent_any(id).unwrap().unwrap().info_hash.0;
                lib.store().add_cs_sig(sig(&first()), 1).unwrap();
                lib.note();
                lib.w.key_scan.page = Some(N);
                // The first step reads the keys.
                lib.w.scan_keys().await;
                lib.w.marked = Some(|_, _, filter, _| filter.update(|_| {}));
                lib.w.scan_keys().await;
                assert!(lib.gone().is_empty());
                assert!(!lib.w.held.contains(&hash));
                lib.w.marked = None;
                lib.w.note_engine();
                lib.scan().await;
                assert_eq!(lib.gone(), BAD);
                assert!(lib.w.held.contains(&hash));
            }
        }
    }

    /// What's served while the core re-judge and the claims on stored
    /// torrents are judged under the core gate, a step at a time.
    mod gate {
        use super::*;
        use lodestar_store::CORE_EPOCH_KEY;
        use lodestar_store::claims::{Claims, Details};

        /// What CS-4a holds.
        const NEAR: &str = "Rolea Lexa";
        /// Torrents stored, those with a claim it holds, and those it holds
        /// by their own name.
        const N: usize = 12;
        const BAD_CLAIM: [usize; 3] = [0, 5, 11];
        const BAD_NAME: [usize; 2] = [3, 9];

        struct Gate {
            w: Writer,
            ids: Vec<i64>,
            bad: Vec<i64>,
            db: std::path::PathBuf,
            _dir: tempfile::TempDir,
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Order {
            Claims,
            Rows,
            Turns,
        }

        /// What happens part-way.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Midway {
            Nothing,
            /// The node restarts.
            Restart,
            /// The core is made stricter once more: only then is anything
            /// here held.
            Stricter,
            /// A rule of yours is added, and read a few steps later.
            Rule,
            /// The claims can't be read for a while.
            Unreadable,
            /// Another torrent is stored.
            Stored,
            /// The gate's place for the claims is gone, or isn't a number.
            Lost(Option<&'static str>),
            /// The gate's place for the torrents is gone.
            LostRows,
        }

        fn load(w: &Writer) {
            let rules = crate::StoreFilter::read(w.store.as_ref().unwrap()).unwrap();
            crate::load_filter(&w.filter, &rules);
        }

        fn writer_over(store: Store) -> Writer {
            let coordinator = Arc::new(Coordinator::new(1, 600, Arc::default()));
            let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
            w.gate_claims.page = Some(3);
            load(&w);
            w
        }

        fn add(store: &mut Store, i: usize) -> i64 {
            let name = if BAD_NAME.contains(&i) {
                NEAR
            } else {
                "Garden Tour"
            };
            let raw = info_named(&format!("{name} {i}"));
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &Info::parse(&raw).unwrap(),
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                }])
                .unwrap()[0]
                .id()
        }

        /// A library judged with CS-4a off, two claims on each torrent, and
        /// then `rule` switched on.
        async fn switched_on(rule: &str) -> Gate {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("t.db");
            let mut store = Store::open(&db, StoreConfig::default()).unwrap();
            store.register_source("dht", "1", 1).unwrap();
            let feeds = ["a", "b"].map(|p| store.register_source(p, "1", 1).unwrap());
            store.set_core_switch("CS-4a", false).unwrap();
            let ids: Vec<i64> = (0..N).map(|i| add(&mut store, i)).collect();
            let claimed: Vec<i64> = BAD_CLAIM.iter().map(|i| ids[*i]).collect();
            for id in &ids {
                for (n, feed) in feeds.iter().enumerate() {
                    // The last claim of its torrent is the one held.
                    let held = n == 1 && claimed.contains(id);
                    let claims = Claims {
                        name: Some(if held { NEAR } else { "Garden" }.into()),
                        // Judged with the torrent's own name.
                        details: (n == 1).then(|| {
                            Box::new(Details {
                                canonical_title: Some("Garden".into()),
                                ..Details::default()
                            })
                        }),
                        ..Claims::default()
                    };
                    assert!(store.put_claims(*id, *feed, &claims, false).unwrap());
                }
            }
            let mut g = Gate {
                w: writer_over(store),
                ids,
                bad: Vec::new(),
                db,
                _dir: dir,
            };
            g.run_out(Order::Turns).await;
            assert_eq!(g.served(), g.ids, "all served with the rule off");
            if rule != "CS-4a" {
                g.store().set_core_switch(rule, false).unwrap();
            }
            g.switch_on(rule);
            g
        }

        impl Gate {
            fn store(&mut self) -> &mut Store {
                self.w.store.as_mut().unwrap()
            }

            fn switch_on(&mut self, rule: &str) {
                self.store().set_core_switch(rule, true).unwrap();
                assert!(self.served().is_empty(), "at the change");
                if rule == "CS-4a" {
                    let bad = BAD_CLAIM.iter().chain(&BAD_NAME);
                    self.bad = bad.map(|i| self.ids[*i]).collect();
                }
            }

            fn served(&mut self) -> Vec<i64> {
                let ids = self.ids.clone();
                let store = self.store();
                ids.into_iter()
                    .filter(|id| matches!(store.torrent(*id), Ok(Some(_))))
                    .collect()
            }

            /// Nothing the core holds, by its name or a claim, is served, and search
            /// and every other reader stop at the same place.
            fn check(&mut self, what: &str) {
                let (served, bad) = (self.served(), self.bad.clone());
                assert!(!served.iter().any(|id| bad.contains(id)), "{what}");
                if let Some(gate) = self.store().core_gate_progress().unwrap() {
                    assert!(served.iter().all(|id| *id <= gate.after), "{what}");
                }
            }

            /// One step of the re-judge, one torrent, or of the claims.
            async fn step(&mut self, claims: bool) {
                if claims {
                    self.w.gate_claims.backoff.succeeded();
                    if !self.w.gate_claims.done {
                        self.w.judge_gate_claims().await;
                    }
                } else {
                    self.w.core_rejudge.backoff.succeeded();
                    self.w.core_rejudge.failures = CORE_REJUDGE_SINGLE;
                    if !self.w.core_rejudge.done {
                        self.w.rejudge_core().await;
                    }
                }
            }

            fn gated(&mut self) -> bool {
                self.store().core_gate_progress().unwrap().is_some()
            }

            /// Steps of one pass until `done`.
            async fn step_until(&mut self, claims: bool, done: impl Fn(&mut Gate) -> bool) {
                for _ in 0..400 {
                    if done(self) {
                        return;
                    }
                    self.step(claims).await;
                }
                panic!("never there");
            }

            /// Steps to the end of both, in `order`.
            async fn run_out(&mut self, order: Order) {
                self.w.note_engine();
                for n in 0..400 {
                    let over = self.w.core_rejudge.done && self.w.gate_claims.done;
                    if over && !self.gated() {
                        return;
                    }
                    let claims = match order {
                        Order::Claims => !self.w.gate_claims.done,
                        Order::Rows => self.w.core_rejudge.done,
                        Order::Turns => n % 2 == 0,
                    };
                    self.step(claims).await;
                    self.check(&format!("{order:?} {n}"));
                }
                panic!("{order:?}: never over");
            }

            async fn midway(&mut self, what: Midway) {
                let place = lodestar_store::CORE_GATE_CLAIMS_KEY;
                match what {
                    Midway::Nothing => {}
                    Midway::Restart => {
                        let old = self.w.store.take().unwrap();
                        drop(old);
                        let store = Store::open(&self.db, StoreConfig::default()).unwrap();
                        self.w = writer_over(store);
                    }
                    Midway::Stricter => {
                        self.switch_on("CS-4a");
                        // Judged meanwhile by the engine that hasn't read it.
                        for claims in [true, false, true, true, true, true, true, true] {
                            self.step(claims).await;
                            assert!(self.served().is_empty(), "not by the old engine");
                        }
                        assert!(!self.w.gate_claims.ready(), "waits for the engine");
                    }
                    Midway::Rule => {
                        let before = self.served();
                        self.store()
                            .add_rule("nomatch", Action::Drop.code(), None, None)
                            .unwrap();
                        for claims in [true, false, true] {
                            self.step(claims).await;
                            self.check("behind the store");
                        }
                        let after = self.served();
                        assert!(before.iter().all(|id| after.contains(id)), "still served");
                    }
                    // Nothing to read once they're all judged.
                    Midway::Unreadable if self.w.gate_claims.done => {}
                    Midway::Unreadable => {
                        let before = self.served();
                        self.store()
                            .connection()
                            .execute_batch(
                                "CREATE TEMP VIEW torrent_claims AS
                                 SELECT nope(1) AS torrent_id FROM main.torrent_claims",
                            )
                            .unwrap();
                        for _ in 0..3 {
                            self.w.gate_claims.backoff.succeeded();
                            self.w.judge_gate_claims().await;
                            self.step(false).await;
                            self.check("unreadable");
                        }
                        let gate = self.store().core_gate_progress().unwrap().unwrap();
                        assert_eq!(gate.stalled.map(|s| s.1), Some(3), "status says so");
                        assert!(self.served().len() <= before.len() + 3);
                        self.store()
                            .connection()
                            .execute_batch("DROP VIEW temp.torrent_claims")
                            .unwrap();
                        self.step(true).await;
                        let gate = self.store().core_gate_progress().unwrap();
                        assert!(gate.is_none_or(|g| g.stalled.is_none()), "read again");
                    }
                    Midway::LostRows => {
                        self.store()
                            .connection()
                            .execute(
                                "DELETE FROM settings WHERE key = ?1",
                                [lodestar_store::CORE_GATE_AFTER_KEY],
                            )
                            .unwrap();
                        assert!(self.served().is_empty(), "nothing on a lost place");
                    }
                    Midway::Stored => {
                        let id = add(self.store(), N);
                        assert!(self.store().torrent(id).unwrap().is_none(), "after both");
                        self.ids.push(id);
                    }
                    Midway::Lost(value) => {
                        let c = self.store().connection();
                        c.execute("DELETE FROM settings WHERE key = ?1", [place])
                            .unwrap();
                        if let Some(v) = value {
                            c.execute("INSERT INTO settings VALUES (?1, ?2)", [place, v])
                                .unwrap();
                        }
                        assert!(self.served().is_empty(), "nothing on a lost place");
                        self.w.gate_claims = GateClaims {
                            page: Some(3),
                            ..GateClaims::default()
                        };
                    }
                }
                load(&self.w);
                self.w.note_engine();
            }
        }

        /// The store serves a torrent only once the re-judge and the claims
        /// have both reached it, whichever goes first and whatever happens
        /// part-way, and everything is served again once both are over.
        #[tokio::test]
        async fn the_gate_follows_both_passes() {
            for order in [Order::Claims, Order::Rows, Order::Turns] {
                for what in [
                    Midway::Nothing,
                    Midway::Restart,
                    Midway::Stricter,
                    Midway::Rule,
                    Midway::Unreadable,
                    Midway::Stored,
                    Midway::Lost(None),
                    Midway::Lost(Some("gone")),
                    Midway::LostRows,
                ] {
                    for steps in [1, 9, 17, 23] {
                        let rule = if what == Midway::Stricter {
                            "CS-3a"
                        } else {
                            "CS-4a"
                        };
                        let mut g = switched_on(rule).await;
                        load(&g.w);
                        g.w.note_engine();
                        for n in 0..steps {
                            let claims = match order {
                                Order::Claims => !g.w.gate_claims.done,
                                Order::Rows => g.w.core_rejudge.done,
                                Order::Turns => n % 2 == 0,
                            };
                            g.step(claims).await;
                            g.check(&format!("{order:?} {what:?} {n}"));
                        }
                        if g.gated() || what == Midway::Stricter {
                            g.midway(what).await;
                        }
                        g.run_out(order).await;
                        let bad = g.bad.clone();
                        let good: Vec<i64> =
                            g.ids.iter().copied().filter(|i| !bad.contains(i)).collect();
                        assert_eq!(g.served(), good, "{order:?} {what:?} {steps}");
                        for id in bad {
                            assert!(g.store().torrent_any(id).unwrap().is_none(), "held");
                        }
                        let epoch = g.store().setting_i64(CORE_EPOCH_KEY).unwrap();
                        assert_eq!(epoch, Some(g.w.filter.current().core_epoch));
                    }
                }
            }
        }

        fn claims_of(g: &mut Gate, id: i64) -> i64 {
            g.store()
                .connection()
                .query_row(
                    "SELECT count(*) FROM torrent_claims WHERE torrent_id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap()
        }

        /// Damages a row, past the store's own checks.
        fn damage(g: &mut Gate, sql: &str, id: i64) {
            let c = g.store().connection();
            for (pragma, on) in [("ignore_check_constraints", true), ("foreign_keys", false)] {
                c.pragma_update(None, pragma, on).unwrap();
            }
            assert_eq!(c.execute(sql, [id]).unwrap(), 1, "{sql}");
            c.pragma_update(None, "foreign_keys", true).unwrap();
        }

        const ODD_ROW: &str = "UPDATE torrents SET name = CAST(x'ff' AS TEXT) WHERE id = ?1";

        /// A claim that won't read, or a torrent whose own row won't,
        /// doesn't stop the pass: only that claim, or that torrent's, goes
        /// unjudged, and everything else is judged.
        #[tokio::test]
        async fn what_wont_read_is_passed() {
            // The held claim's torrent, with an unreadable claim before or
            // after the held one, and a torrent with nothing held.
            let before = "UPDATE torrent_claims SET source_id = -1
                          WHERE torrent_id = ?1 AND source_id = 1";
            let after = "UPDATE torrent_claims SET source_id = 200
                         WHERE torrent_id = ?1 AND source_id = 1";
            for (sql, i, left) in [
                (before, 5, None),
                (after, 5, None),
                (before, 4, Some(1)),
                (after, 4, Some(1)),
                (ODD_ROW, 4, None),
            ] {
                let mut g = switched_on("CS-4a").await;
                let odd = g.ids[i];
                damage(&mut g, sql, odd);
                load(&g.w);
                g.run_out(Order::Turns).await;
                let mut want: Vec<i64> = g.ids.clone();
                want.retain(|id| !g.bad.contains(id) && (*id != odd || left.is_some()));
                assert_eq!(g.served(), want, "{sql} {i}");
                assert_eq!(claims_of(&mut g, odd), left.unwrap_or(0), "{sql} {i}");
                for id in want {
                    assert_eq!(claims_of(&mut g, id), if id == odd { 1 } else { 2 });
                }
            }
        }

        /// The same for the torrent the claims' place stands at, after a
        /// restart: no other torrent loses a claim.
        #[tokio::test]
        async fn what_wont_read_at_the_place_is_passed() {
            let mut g = switched_on("CS-4a").await;
            load(&g.w);
            g.w.note_engine();
            g.step_until(true, |g| {
                g.store().core_gate_claims().unwrap() >= Some(g.ids[4])
            })
            .await;
            let place = g.store().core_gate_claims().unwrap().unwrap();
            damage(&mut g, ODD_ROW, place);
            g.midway(Midway::Restart).await;
            g.run_out(Order::Claims).await;
            let mut want = g.ids.clone();
            want.retain(|id| !g.bad.contains(id) && *id != place);
            assert_eq!(g.served(), want);
            for id in want {
                assert_eq!(claims_of(&mut g, id), 2, "{id}");
            }
        }

        /// One claim at a time only as far as the page that failed, also
        /// when what wouldn't read is gone by then.
        #[tokio::test]
        async fn whole_pages_again_after_a_failed_one() {
            let mut g = switched_on("CS-4a").await;
            let odd = g.ids[1];
            damage(&mut g, ODD_ROW, odd);
            load(&g.w);
            g.w.note_engine();
            g.step_until(true, |g| g.w.gate_claims.single > 0).await;
            for sql in [
                "DELETE FROM torrent_claims WHERE torrent_id = ?1",
                "DELETE FROM torrents WHERE id = ?1",
            ] {
                g.store().connection().execute(sql, [odd]).unwrap();
            }
            for _ in 0..3 {
                assert!(g.w.gate_claims.single > 0);
                g.step(true).await;
            }
            assert_eq!(g.w.gate_claims.single, 0);
            g.run_out(Order::Claims).await;
        }

        /// The writer's own loop judges both and lifts the gate, past an
        /// error that clears.
        #[tokio::test]
        async fn the_writers_loop_lifts_the_gate() {
            let mut g = switched_on("CS-4a").await;
            load(&g.w);
            g.w.cfg.flush_every = Duration::from_millis(50);
            let api = Store::open(&g.db, StoreConfig::default()).unwrap();
            api.connection()
                .execute_batch("ALTER TABLE torrent_claims RENAME TO claims_away")
                .unwrap();
            let looped = Looped::start(g.w);
            until("the failure is counted", || {
                api.setting_i64(lodestar_store::CORE_GATE_CLAIMS_FAILED_KEY)
                    .unwrap()
                    .is_some()
            })
            .await;
            assert!(api.core_gate_progress().unwrap().is_some());
            api.connection()
                .execute_batch("ALTER TABLE claims_away RENAME TO torrent_claims")
                .unwrap();
            until("the gate lifts", || {
                api.core_gate_progress().unwrap().is_none()
            })
            .await;
            for id in &g.ids {
                assert_eq!(api.torrent(*id).unwrap().is_some(), !g.bad.contains(id));
            }
            looped.stop().await;
        }

        /// Its progress moves with either pass: once the re-judge is over,
        /// the claims still move it.
        #[tokio::test]
        async fn progress_moves_with_the_claims() {
            let mut g = switched_on("CS-4a").await;
            load(&g.w);
            g.w.note_engine();
            g.step_until(false, |g| g.w.core_rejudge.done).await;
            let mut seen = Vec::new();
            for _ in 0..400 {
                let Some(p) = g.store().core_gate_progress().unwrap() else {
                    break;
                };
                assert_eq!(p.phase, 2);
                seen.push(p.after);
                g.step(true).await;
            }
            assert!(!g.gated());
            assert_eq!(seen[0], 0);
            seen.dedup();
            assert!(seen.len() > N / 2, "{seen:?}");
            assert!(seen.is_sorted());
        }

        /// A new engine judges the claims from the store's place, also when
        /// nothing but the claims' own step has seen it.
        #[tokio::test]
        async fn a_new_engine_starts_the_claims_again() {
            let mut g = switched_on("CS-3a").await;
            load(&g.w);
            g.w.note_engine();
            let half = g.ids[N / 2];
            g.step_until(true, |g| {
                g.store().core_gate_claims().unwrap() >= Some(half)
            })
            .await;
            g.switch_on("CS-4a");
            load(&g.w);
            g.step(true).await;
            let place = g.store().core_gate_claims().unwrap().unwrap();
            assert!(place < half, "{place}");
        }

        /// The same when the new engine is loaded after the step began and
        /// before it judges: here while the step waits for its thread.
        #[test]
        fn an_engine_loaded_under_a_step_starts_the_claims_again() {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .max_blocking_threads(1)
                .build()
                .unwrap();
            for last in [false, true] {
                rt.block_on(async {
                    let mut g = switched_on("CS-3a").await;
                    load(&g.w);
                    g.w.note_engine();
                    let to = g.ids[if last { N - 1 } else { N / 2 }];
                    g.step_until(true, |g| g.w.gate_claims.after.0 >= to).await;
                    assert!(!g.w.gate_claims.done);
                    let (tx, rx) = std::sync::mpsc::channel::<()>();
                    let busy = tokio::task::spawn_blocking(move || rx.recv());
                    let mut api = Store::open(&g.db, StoreConfig::default()).unwrap();
                    let filter = g.w.filter.clone();
                    {
                        let mut step = std::pin::pin!(g.w.judge_gate_claims());
                        let waits = std::future::poll_fn(|cx| {
                            std::task::Poll::Ready(step.as_mut().poll(cx).is_pending())
                        });
                        assert!(waits.await);
                        api.set_core_switch("CS-4a", true).unwrap();
                        let rules = crate::StoreFilter::read(&api).unwrap();
                        crate::load_filter(&filter, &rules);
                        tx.send(()).unwrap();
                        step.await;
                    }
                    busy.await.unwrap().unwrap();
                    let place = api.core_gate_claims().unwrap();
                    assert!(place < Some(g.ids[N / 2 - 1]), "{last}: {place:?}");
                    g.bad = BAD_CLAIM
                        .iter()
                        .chain(&BAD_NAME)
                        .map(|i| g.ids[*i])
                        .collect();
                    g.run_out(Order::Claims).await;
                });
            }
        }

        /// The ordinary sweep is spared only claims judged from the first.
        #[tokio::test]
        async fn only_a_whole_pass_spares_the_sweep() {
            for restart in [false, true] {
                let mut g = switched_on("CS-4a").await;
                load(&g.w);
                g.w.note_engine();
                let half = g.ids[N / 2];
                g.step_until(true, |g| {
                    g.store().core_gate_claims().unwrap() >= Some(half)
                })
                .await;
                if restart {
                    g.midway(Midway::Restart).await;
                }
                g.step_until(true, |g| g.w.gate_claims.done).await;
                let version = g.w.filter.current().version;
                let judged = (!restart).then_some(version);
                assert_eq!(g.w.gate_claims.judged, judged, "{restart}");
            }
        }

        /// A claim that failed and reads now, as its torrent does, is tried
        /// again: nothing is taken off.
        #[tokio::test]
        async fn what_reads_again_is_kept() {
            let mut g = switched_on("CS-4a").await;
            let id = g.ids[0];
            let e = || lodestar_store::Error::Corrupt("once");
            assert!(crate::core_rejudge::row_level(&e()));
            // A panic isn't one claim's fault: the store's write fails.
            assert!(!crate::core_rejudge::row_level(
                &lodestar_store::Error::Panicked
            ));
            let flag = AtomicBool::new(false);
            let got = pass_unreadable(g.store(), (0, 0), Some(&flag), e());
            assert!(matches!(got, Err(lodestar_store::Error::Corrupt("once"))));
            assert_eq!(claims_of(&mut g, id), 2);
            assert!(!flag.load(Ordering::Acquire));
            // One that won't read is taken off, and a backfill started.
            damage(
                &mut g,
                "UPDATE torrent_claims SET source_id = -1
                 WHERE torrent_id = ?1 AND source_id = 1",
                id,
            );
            pass_unreadable(g.store(), (0, 0), Some(&flag), e()).unwrap();
            assert_eq!(claims_of(&mut g, id), 1);
            assert!(flag.load(Ordering::Acquire));
        }

        /// A claim an always-adult source made is judged as adult too, and
        /// intake refuses the hash its hold is under.
        #[tokio::test]
        async fn an_adult_sources_claim_is_judged_as_adult() {
            for adult in [true, false] {
                let mut g = switched_on("CS-3a").await;
                g.store().set_core_switch("CS-5a", false).unwrap();
                let (id, feed) = (g.ids[4], SourceId::new(1).unwrap());
                let claims = Claims {
                    name: Some(NAME.into()),
                    ..Claims::default()
                };
                assert!(g.store().put_claims(id, feed, &claims, false).unwrap());
                if adult {
                    g.w.adult = AdultSources(1 << feed.get());
                }
                g.switch_on("CS-5a");
                load(&g.w);
                g.w.note_engine();
                let hash = g.store().torrent_any(id).unwrap().unwrap().info_hash.0;
                g.step_until(true, |g| g.w.gate_claims.done).await;
                assert_eq!(g.store().torrent_any(id).unwrap().is_none(), adult);
                assert_eq!(g.w.held.contains(&hash), adult);
                assert_eq!(g.w.held.pending_len(), 0);
            }
        }

        /// What a claim or a torrent's own name says: nothing, what CS-4a
        /// holds, or what only CS-5a does, for an always-adult source.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Says {
            Nothing,
            Near,
            Adult,
        }

        #[derive(Debug, Clone, Copy)]
        enum Op {
            Claims,
            Rows,
            /// The writer sees the engine that's loaded.
            Note,
            /// The engine reads the store's rules.
            Load,
            Restart,
            Stricter(usize),
            Put(usize, usize, Says),
            Rule,
            Breaks,
            Mends,
            Loses(bool),
        }

        const RULES: [&str; 3] = ["CS-3a", "CS-4a", "CS-5a"];

        /// The torrents as the test itself keeps them.
        struct Model {
            names: Vec<Says>,
            /// Each one's claims, from a plain source and an always-adult
            /// one.
            claims: Vec<[Option<Says>; 2]>,
            /// The rules switched on in the store, and those the engine
            /// has read.
            on: [bool; 3],
            read: [bool; 3],
            broken: bool,
        }

        impl Model {
            fn held(on: [bool; 3], source: usize, says: Says) -> bool {
                let adult = source == 1 && on[2];
                match says {
                    Says::Nothing => false,
                    Says::Near => on[1] || adult,
                    Says::Adult => adult,
                }
            }

            /// Whether the core, as the store has it, holds torrent `i`.
            fn bad(&self, i: usize) -> bool {
                (self.on[1] && self.names[i] == Says::Near)
                    || (0..2)
                        .any(|s| self.claims[i][s].is_some_and(|says| Self::held(self.on, s, says)))
            }
        }

        async fn play(names: &[Says], ops: &[Op]) {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("t.db");
            let mut store = Store::open(&db, StoreConfig::default()).unwrap();
            store.register_source("dht", "1", 1).unwrap();
            let feeds = ["a", "b"].map(|p| store.register_source(p, "1", 1).unwrap());
            for rule in RULES {
                store.set_core_switch(rule, false).unwrap();
            }
            let text = |says| match says {
                Says::Nothing => "Garden Tour",
                Says::Near => NEAR,
                Says::Adult => NAME,
            };
            let ids: Vec<i64> = names
                .iter()
                .enumerate()
                .map(|(i, says)| {
                    let raw = info_named(&format!("{} {i}", text(*says)));
                    let new = lodestar_store::NewTorrent {
                        info: &Info::parse(&raw).unwrap(),
                        raw_info: Some(&raw),
                        discovered_at: 1,
                        metadata_at: 1,
                        extra_flags: 0,
                        source: SourceId::new(0).unwrap(),
                    };
                    store.insert(&[new]).unwrap()[0].id()
                })
                .collect();
            let adult = AdultSources(1 << feeds[1].get());
            let over = |store| {
                let mut w = writer_over(store);
                w.adult = adult;
                w
            };
            let mut g = Gate {
                w: over(store),
                ids: ids.clone(),
                bad: Vec::new(),
                db,
                _dir: dir,
            };
            let mut m = Model {
                names: names.to_vec(),
                claims: vec![[None; 2]; names.len()],
                on: [false; 3],
                read: [false; 3],
                broken: false,
            };
            let mend = "DROP VIEW IF EXISTS temp.torrent_claims";
            for (n, op) in ops.iter().enumerate() {
                match *op {
                    Op::Claims => g.step(true).await,
                    Op::Rows => g.step(false).await,
                    Op::Note => g.w.note_engine(),
                    Op::Load => {
                        load(&g.w);
                        m.read = m.on;
                    }
                    Op::Restart => {
                        drop(g.w.store.take().unwrap());
                        g.w = over(Store::open(&g.db, StoreConfig::default()).unwrap());
                        g.w.note_engine();
                        (m.read, m.broken) = (m.on, false);
                    }
                    Op::Stricter(r) if !m.on[r] => {
                        g.store().set_core_switch(RULES[r], true).unwrap();
                        m.on[r] = true;
                    }
                    // Ingest judges a claim by the engine it has.
                    Op::Put(i, s, says) if !m.broken && !Model::held(m.read, s, says) => {
                        let i = i % ids.len();
                        let claims = Claims {
                            name: Some(text(says).into()),
                            ..Claims::default()
                        };
                        if g.store()
                            .put_claims(ids[i], feeds[s], &claims, false)
                            .unwrap()
                        {
                            m.claims[i][s] = Some(says);
                        }
                    }
                    Op::Rule => {
                        let drop = Action::Drop.code();
                        g.store().add_rule("nomatch", drop, None, None).unwrap();
                    }
                    Op::Breaks if !m.broken => {
                        g.store()
                            .connection()
                            .execute_batch(
                                "CREATE TEMP VIEW torrent_claims AS
                                 SELECT nope(1) AS torrent_id FROM main.torrent_claims",
                            )
                            .unwrap();
                        m.broken = true;
                    }
                    Op::Mends => {
                        g.store().connection().execute_batch(mend).unwrap();
                        m.broken = false;
                    }
                    Op::Loses(rows) => {
                        let key = if rows {
                            lodestar_store::CORE_GATE_AFTER_KEY
                        } else {
                            lodestar_store::CORE_GATE_CLAIMS_KEY
                        };
                        g.store()
                            .connection()
                            .execute("DELETE FROM settings WHERE key = ?1", [key])
                            .unwrap();
                    }
                    _ => {}
                }
                for id in g.served() {
                    let i = ids.iter().position(|x| *x == id).unwrap();
                    assert!(!m.bad(i), "{i} is served after {n}: {op:?}");
                }
            }
            g.store().connection().execute_batch(mend).unwrap();
            load(&g.w);
            g.run_out(Order::Turns).await;
            let good: Vec<i64> = (0..ids.len())
                .filter(|i| !m.bad(*i))
                .map(|i| ids[i])
                .collect();
            assert_eq!(g.served(), good, "at the end");
            let left: i64 = g
                .store()
                .connection()
                .query_row(
                    "SELECT count(*) FROM settings WHERE key LIKE 'filter.core.gate%'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(left, 0, "nothing of the gate is left");
        }

        use proptest::strategy::Strategy as _;

        proptest::proptest! {
            #![proptest_config(proptest::prelude::ProptestConfig::with_cases(96))]

            /// Whatever the core, the claims, the engine, restarts and
            /// errors do between the steps of both passes, no torrent the
            /// core holds, by its name or a claim, is served, and every
            /// other is once both are over.
            #[test]
            fn nothing_the_core_holds_is_served(
                names in proptest::collection::vec(
                    proptest::prop_oneof![
                        4 => proptest::strategy::Just(Says::Nothing),
                        1 => proptest::strategy::Just(Says::Near),
                    ],
                    4..9,
                ),
                ops in proptest::sample::select(vec![(10, 10), (2, 20), (20, 2)])
                    .prop_flat_map(|(c, r)| proptest::collection::vec(ops(c, r), 10..90)),
            ) {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(play(&names, &ops));
            }
        }

        /// `claims` and `rows`: how often each pass takes a step.
        fn ops(claims: u32, rows: u32) -> impl proptest::strategy::Strategy<Value = Op> {
            use proptest::prelude::*;
            let says = prop::sample::select(vec![Says::Nothing, Says::Near, Says::Adult]);
            prop_oneof![
                claims => Just(Op::Claims),
                rows => Just(Op::Rows),
                3 => Just(Op::Note),
                5 => Just(Op::Load),
                1 => Just(Op::Restart),
                3 => (0..3usize).prop_map(Op::Stricter),
                8 => (0..9usize, 0..2usize, says).prop_map(|(i, s, k)| Op::Put(i, s, k)),
                1 => Just(Op::Rule),
                1 => Just(Op::Breaks),
                1 => Just(Op::Mends),
                1 => any::<bool>().prop_map(Op::Loses),
            ]
        }
    }

    #[test]
    fn rejudging_applies_an_is_adult_rule_and_the_adult_only_core() {
        let mut r = results();
        let detected = classify(&r.torrent.name, &r.files).content_type;
        assert_ne!(detected, ContentType::Adult);
        let mut e = engine();
        assert_eq!(rejudge(&e, &mut r, 0, 1000).decision, None);
        assert_eq!((r.fix, stored_type(&r)), (None, detected));

        // A rule added since prepare: stored as adult, and held by CS-5a.
        e.load_class_rules(&[(1, "studiox".into(), true)]);
        let d = rejudge(&e, &mut r, 0, 1000).decision.expect("held");
        assert_eq!(d.rule, RuleRef::Core(CoreRule::Cs5a));
        assert_eq!(d.action, Action::Quarantine);
        assert_eq!((r.fix, stored_type(&r)), (Some(true), ContentType::Adult));

        // And removed again: back to detection's type.
        e.load_class_rules(&[]);
        assert_eq!(rejudge(&e, &mut r, 0, 1000).decision, None);
        assert_eq!((r.fix, stored_type(&r)), (None, detected));
    }

    /// A pack switched on over a covered library: the writer's scan finds
    /// what it holds and today's filter judges it, with no re-judge of
    /// every stored torrent.
    #[tokio::test]
    async fn the_writer_scans_for_a_pack_switched_on() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        store.register_source("dht", "1", 1).unwrap();
        store.set_pack_switch("malware", false).unwrap();
        let add = |store: &mut Store, name: &str, files: &[(&str, i64)], salt: u8| {
            let files = files
                .iter()
                .map(|(p, n)| {
                    OwnedValue::Dict(
                        [
                            (b"length".to_vec(), OwnedValue::Int(*n)),
                            (
                                b"path".to_vec(),
                                OwnedValue::List(vec![OwnedValue::from(*p)]),
                            ),
                        ]
                        .into_iter()
                        .collect(),
                    )
                })
                .collect();
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"files".to_vec(), OwnedValue::List(files)),
                    (b"name".to_vec(), OwnedValue::from(name)),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![salt; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                }])
                .unwrap()[0]
                .id()
        };
        let held = add(&mut store, "Album", &[("a.mp3", 9 << 20), ("x.scr", 1)], 1);
        let kept = add(&mut store, "Walk 2021 1080p", &[("walk.mkv", 900 << 20)], 2);
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        let reload = |w: &mut Writer| {
            let from = crate::StoreFilter::read(w.store.as_ref().unwrap()).unwrap();
            crate::load_filter(&w.filter, &from);
            w.note_engine();
        };
        // Judged and covered under the pack switched off.
        reload(&mut w);
        w.core_rejudge.done = false;
        for _ in 0..10 {
            if !w.core_rejudge.ready() {
                break;
            }
            w.rejudge_core().await;
        }
        assert!(w.core_rejudge.done);
        w.scan_turn().await;
        assert!(
            w.store
                .as_ref()
                .unwrap()
                .pack_scan_covered()
                .unwrap()
                .is_some()
        );
        // Switched on: no re-judge, a scan.
        w.store
            .as_mut()
            .unwrap()
            .set_pack_switch("malware", true)
            .unwrap();
        reload(&mut w);
        w.core_rejudge.done = w
            .store
            .as_mut()
            .unwrap()
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_none();
        assert!(w.core_rejudge.done, "no re-judge of every stored torrent");
        for _ in 0..10 {
            w.scan_turn().await;
            if !w.change_scan.scanning() && w.store.as_ref().unwrap().pack_scan().unwrap().is_none()
            {
                break;
            }
        }
        let store = w.store.as_ref().unwrap();
        assert!(store.torrent(held).unwrap().is_none(), "put aside");
        assert!(store.torrent(kept).unwrap().is_some());
        // Judged by today's filter.
        while w.list_pending.ready() {
            w.judge_pending().await;
        }
        let store = w.store.as_ref().unwrap();
        let row = store.torrent_any(held).unwrap().unwrap();
        assert_ne!(row.flags & flags::HIDDEN, 0);
        assert_eq!(row.flags & flags::LIST_PENDING, 0);
        assert!(store.torrent(kept).unwrap().is_some());
    }

    /// The writer runs the core re-judge to its end: a stored torrent
    /// today's core holds is held, intake refuses its hash, and the store
    /// is marked as judged by today's core.
    #[tokio::test]
    async fn the_writer_rejudges_stored_torrents_by_a_newer_core() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let raw = to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                (
                    b"name".to_vec(),
                    OwnedValue::Bytes(
                        format!("{}rolea lexa.mp4", "word ".repeat(600)).into_bytes(),
                    ),
                ),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .collect(),
        ));
        let info = Info::parse(&raw).unwrap();
        let id = store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: SourceId::new(0).unwrap(),
            }])
            .unwrap()[0]
            .id();
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        w.core_rejudge.done = false;
        // The re-judge goes first: the backfill waits for it.
        w.backfill_done = false;
        assert!(!w.backfill_ready());
        let mut steps = 0;
        while w.core_rejudge.ready() {
            w.rejudge_core().await;
            steps += 1;
            assert!(steps < 10, "the re-judge ends");
        }
        assert!(w.core_rejudge.started && w.backfill_ready());
        let hash = info.primary_hash().0;
        assert!(w.held.contains(&hash));
        let store = w.store.as_ref().unwrap();
        assert!(store.torrent(id).unwrap().is_none());
        assert_eq!(
            store.setting_i64(lodestar_store::CORE_JUDGED_KEY).unwrap(),
            Some(lodestar_filter::CORE_VERSION)
        );
    }

    /// X-rejudge-parallel: on a store on disk the writer runs the pass with
    /// its readers, which yield as the binary asks before each chunk, and
    /// stops them, their reader record dropped, once the pass is done.
    #[tokio::test]
    async fn the_writer_rejudges_with_its_readers_and_stops_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let mut held = Vec::new();
        for i in 0..300 {
            let name = if i % 3 == 0 {
                "rolea lexa"
            } else {
                "plain film"
            };
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                    (
                        b"name".to_vec(),
                        OwnedValue::Bytes(
                            format!("{}{name} {i}.mp4", "word ".repeat(600)).into_bytes(),
                        ),
                    ),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                }])
                .unwrap();
            if i % 3 == 0 {
                held.push(info.primary_hash().0);
            }
        }
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        let yields = Arc::new(AtomicU64::new(0));
        let counted = yields.clone();
        w.cfg.rejudge_yield = Some(crate::core_rejudge::YieldHook::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
        }));
        w.core_rejudge.done = false;
        let started = std::time::Instant::now();
        while w.core_rejudge.ready() {
            w.rejudge_core().await;
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "the re-judge ends"
            );
        }
        assert!(w.core_rejudge.done && !w.core_rejudge.prefetch_off);
        assert!(w.core_rejudge.prefetch.is_none(), "stopped");
        assert!(yields.load(Ordering::Relaxed) > 0, "the readers ran");
        assert!(w.core_rejudge.handed > 0, "their chunks were committed");
        assert!(held.iter().all(|h| w.held.contains(h)));
        let store = w.store.as_ref().unwrap();
        assert_eq!(store.count().unwrap(), 200);
        assert_eq!(
            store.setting_i64(crate::core_rejudge::READER_KEY).unwrap(),
            None
        );
    }

    /// X-rejudge-parallel: a store that keeps failing the pass's commits
    /// sends it one torrent at a time with the readers stopped, as the
    /// serial pass does. A batch that only waited for the readers counts
    /// as neither a success nor a failure, so it doesn't reset the count.
    #[tokio::test]
    async fn failing_commits_under_the_readers_still_escalate() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        for i in 0..1200 {
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                    (
                        b"name".to_vec(),
                        OwnedValue::Bytes(
                            format!("{}plain film {i}.mp4", "word ".repeat(600)).into_bytes(),
                        ),
                    ),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                }])
                .unwrap();
        }
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        // Readers take 100 ms before each chunk, past the writer's 50 ms
        // wait for it: after each failure the writer's next batch waits.
        let waited = Arc::new(AtomicU64::new(0));
        w.cfg.rejudge_yield = Some(crate::core_rejudge::YieldHook::new(|| {
            let started = std::time::Instant::now();
            while started.elapsed() < Duration::from_millis(100) {
                std::hint::spin_loop();
            }
        }));
        w.core_rejudge.done = false;
        let started = std::time::Instant::now();
        let deadline = Duration::from_secs(60);
        // Until the readers run.
        while !w
            .core_rejudge
            .prefetch
            .as_ref()
            .is_some_and(|p| p.claims() > 0)
        {
            w.rejudge_core().await;
            assert!(started.elapsed() < deadline, "the readers start");
        }
        // From here on, every batch's commit fails: the pass's place won't
        // write.
        w.store
            .as_ref()
            .unwrap()
            .connection()
            .execute_batch(
                "CREATE TRIGGER fail_place_insert BEFORE INSERT ON settings
                 WHEN NEW.key = 'filter.core.after' BEGIN SELECT RAISE(ABORT, 'test'); END;
                 CREATE TRIGGER fail_place_update BEFORE UPDATE ON settings
                 WHEN NEW.key = 'filter.core.after' BEGIN SELECT RAISE(ABORT, 'test'); END;",
            )
            .unwrap();
        while w.core_rejudge.failures < CORE_REJUDGE_SINGLE {
            // Its wait after each failure, over at once.
            w.core_rejudge.backoff.retry_at = None;
            let before = w.core_rejudge.failures;
            w.rejudge_core().await;
            if w.core_rejudge.failures == before {
                waited.fetch_add(1, Ordering::Relaxed);
            }
            assert!(
                started.elapsed() < deadline,
                "failures in a row reach one at a time ({})",
                w.core_rejudge.failures
            );
        }
        assert!(
            waited.load(Ordering::Relaxed) > 0,
            "a batch waited between failures"
        );
        w.core_rejudge.backoff.retry_at = None;
        w.rejudge_core().await;
        assert!(w.core_rejudge.prefetch.is_none(), "the readers stopped");
    }

    /// A pass that ends with stalled ranges left waits before it tries
    /// them again: the batch that ends it sets the wait, and no retry runs
    /// meanwhile (a retry the breaker stopped would have rotated the
    /// ranges). The passes that wait for the re-judge run.
    #[tokio::test]
    async fn the_first_retry_of_stalled_ranges_waits() {
        use crate::core_rejudge::{BREAKER_ROWS, STALLS_KEY};
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        for i in 0..BREAKER_ROWS * 2 {
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                    (
                        b"name".to_vec(),
                        OwnedValue::Bytes(
                            format!("{}film {i}.mp4", "word ".repeat(600)).into_bytes(),
                        ),
                    ),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                }])
                .unwrap();
        }
        // None of them reads: the breaker stops every batch.
        store
            .connection()
            .execute("UPDATE torrent_files SET codec = 250", [])
            .unwrap();
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        w.core_rejudge.done = false;
        let before = unix_now();
        let mut batches = 0;
        while w.core_rejudge.ready() {
            w.rejudge_core().await;
            batches += 1;
            assert!(batches < 10, "the pass ends");
        }
        // Each phase: the batch the breaker stops, then the phase's end.
        assert_eq!(batches, 4, "no retry ran");
        let at = w.core_rejudge.stall_retry_at.expect("waiting");
        assert!(at >= before + STALL_RETRY_FIRST, "{at} {before}");
        assert!(w.core_rejudge.yields() && !w.core_rejudge.done);
        let kept = w
            .store
            .as_ref()
            .unwrap()
            .setting_text(STALLS_KEY)
            .unwrap()
            .unwrap();
        let phases: Vec<&str> = kept.split(';').skip(1).map(|r| &r[..1]).collect();
        assert_eq!(phases, ["1", "2"], "in the order they stopped: {kept}");
        assert_eq!(w.stats.core_stalled_ranges.load(Ordering::Relaxed), 2);
        // Once due, a retry runs; the breaker stops it again, and the next
        // waits twice as long.
        w.core_rejudge.stall_due(at);
        assert!(w.core_rejudge.ready());
        let t = unix_now();
        w.rejudge_core().await;
        let next = w.core_rejudge.stall_retry_at.expect("waiting again");
        assert!(next >= t + 2 * STALL_RETRY_FIRST, "{next} {t}");
    }

    /// The writer's age-out step drops a BitTorrent item no source has
    /// reported for the age, keeps a recent one, and counts the drop.
    #[tokio::test]
    async fn the_writer_ages_out_unverified_items_and_counts_them() {
        use lodestar_store::unverified::{BT_MAX_AGE, Network, NewUnverified};
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let gate = Arc::new(GateStats::new(0));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("feed", "1", 1).unwrap();
        let claims = lodestar_store::claims::Claims {
            name: Some("x".into()),
            ..Default::default()
        };
        let now = unix_now();
        let item = |key: &'static [u8; 20], at: i64| NewUnverified {
            network: Network::Bt,
            key,
            source: src,
            private_source: false,
            claims: Some(&claims),
            at,
        };
        store
            .put_unverified(&[item(&[7; 20], now - BT_MAX_AGE - 60), item(&[8; 20], now)])
            .unwrap();
        let mut w = writer(store, coordinator, gate);
        w.age_out().await;
        w.age_out().await;
        assert_eq!(w.stats.unverified.evicted_aged.load(Ordering::Relaxed), 1);
        let store = w.store.as_ref().unwrap();
        assert_eq!(store.unverified_count(Network::Bt).unwrap(), 1);
        assert!(store.unverified(Network::Bt, &[8; 20]).unwrap().is_some());
    }

    /// The writer's sweep holds back a waiting import candidate the core
    /// now matches, and intake refuses its hash from then on.
    #[tokio::test]
    async fn the_writer_refiles_waiting_import_candidates() {
        use lodestar_store::import::{
            Decision as Pass, ImportBatch, ImportCandidate, ImportRecord, NewImportJob, Phase,
            Privacy,
        };
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let gate = Arc::new(GateStats::new(0));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("magnetico", "1", 1).unwrap();
        let job = store
            .create_import_job(&NewImportJob {
                adapter: "magnetico",
                adapter_ver: 1,
                dataset: b"ds",
                schema_sig: b"sig",
                options: b"",
                credential: None,
                at: 1,
            })
            .unwrap();
        let job = store
            .set_import_phase(job.id, job.revision, Phase::Reading, 1)
            .unwrap();
        let record = |h: u8, name: &'static [u8]| {
            ImportRecord::Candidate(ImportCandidate {
                hash: InfoHash([h; 20]),
                hash_v2: None,
                name: Some(name),
                size: None,
                privacy: Privacy::Unknown,
                source_at: None,
                decision: Pass {
                    hits: &[],
                    marks: 0,
                    matched: None,
                    core_beneath: false,
                },
            })
        };
        store
            .commit_import_batch(&ImportBatch {
                job: job.id,
                seq: 1,
                position: b"",
                source: src,
                source_bytes: 0,
                at: 1,
                class_gen: None,
                lists_epoch: None,
                records: &[record(1, b"Rolea Lexa clip"), record(2, b"Plain Film")],
            })
            .unwrap();
        capture::install();
        let mut w = writer(store, coordinator, gate);
        async fn sweep(w: &mut Writer) {
            while w.candidates.ready() {
                w.refile_candidates().await;
            }
        }
        sweep(&mut w).await;
        assert!(w.held.contains(&[1; 20]));
        assert!(!w.held.contains(&[2; 20]));
        let row = w.store.as_ref().unwrap().quarantine_row(&[1; 20]);
        assert_eq!(row.unwrap().unwrap().listed, Some(true), "an import's");
        let open = |w: &Writer| {
            let store = w.store.as_ref().unwrap();
            let job = store.import_job(job.id).unwrap().unwrap();
            assert!(job.counters.conserved());
            job.open_candidates
        };
        assert_eq!(open(&w), 1);

        // A rule added after the sweep finished: the flush tick starts it
        // again, and the plain candidate goes too.
        w.note_engine();
        assert!(w.candidates.done, "same rules, no new sweep");
        w.filter.update_engine(|e| {
            let notes = e.load_rules(&lodestar_store::RuleSet {
                rules: vec![lodestar_store::RuleRow {
                    id: 1,
                    query: "plain".into(),
                    action: Action::Drop.code(),
                    enabled: true,
                    shadow_until: None,
                    unless_query: None,
                }],
                ..Default::default()
            });
            assert!(notes.is_empty(), "{notes:?}");
        });
        w.note_engine();
        assert!(!w.candidates.done);
        sweep(&mut w).await;
        assert!(w.held.contains(&[2; 20]));
        assert_eq!(open(&w), 0);

        // A batch under rules that changed since is refused, and the
        // sweep starts over under the current ones.
        let current = w.filter.current().version;
        w.candidates = CandidateSweep {
            version: Some(current - 1),
            after: 7,
            ..CandidateSweep::default()
        };
        w.refile_candidates().await;
        assert_eq!(
            (w.candidates.version, w.candidates.after, w.candidates.done),
            (Some(current), 0, false)
        );

        // A store error: the sweep waits, then tries again on a later
        // tick, and isn't marked done. A temporary table shadows the
        // candidates with an unreadable row.
        let conn = |w: &Writer, sql: &str| {
            w.store
                .as_ref()
                .unwrap()
                .connection()
                .execute_batch(sql)
                .unwrap();
        };
        conn(
            &w,
            "CREATE TEMP TABLE import_candidates
                 (id INTEGER, hash BLOB, hash_v2 BLOB, name BLOB, size INTEGER, source_at INTEGER);
             INSERT INTO temp.import_candidates VALUES (1, x'00', NULL, NULL, NULL, NULL);",
        );
        w.candidates = CandidateSweep {
            version: Some(current),
            ..CandidateSweep::default()
        };
        let errors = w.stats.errors.load(Ordering::Relaxed);
        let before = unix_now();
        w.refile_candidates().await;
        assert_eq!(w.stats.errors.load(Ordering::Relaxed), errors + 1);
        let at = w.candidates.backoff.retry_at.expect("waits after an error");
        assert!(at >= before + RETRY_FIRST, "{at} {before}");
        assert!(!w.candidates.done && !w.candidates.ready());
        w.candidates.backoff.retry_due(at - 1);
        assert!(!w.candidates.ready(), "not before it's due");
        w.candidates.backoff.retry_due(at);
        assert!(w.candidates.ready());
        let before = unix_now();
        w.refile_candidates().await;
        let again = w.candidates.backoff.retry_at.expect("waits longer");
        assert!(again >= before + 2 * RETRY_FIRST, "{again} {before}");
        conn(&w, "DROP TABLE temp.import_candidates;");
        w.candidates.backoff.retry_due(again);
        sweep(&mut w).await;
        assert!(w.candidates.done && w.candidates.backoff.failures == 0);

        // The sink is live: the error's event reached it (so the checks
        // below would see a name that reached one).
        assert!(!capture::lines("pipeline.enrichment_failed").is_empty());
        // Nothing the sweep logged carries a candidate's name.
        for needle in ["Rolea", "Lexa", "Plain Film"] {
            assert_eq!(capture::lines(needle), Vec::<String>::new());
        }
    }

    /// A writer whose store has one waiting import candidate the core
    /// holds ([1; 20]) and one stored torrent an Is adult rule makes CS-5a
    /// hold, for the two arms of `hold_committed`.
    fn arms_writer() -> (Writer, [u8; 20]) {
        use lodestar_store::NewTorrent;
        use lodestar_store::import::{
            Decision as Pass, ImportBatch, ImportCandidate, ImportRecord, NewImportJob, Phase,
            Privacy,
        };
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("magnetico", "1", 1).unwrap();
        let job = store
            .create_import_job(&NewImportJob {
                adapter: "magnetico",
                adapter_ver: 1,
                dataset: b"ds",
                schema_sig: b"sig",
                options: b"",
                credential: None,
                at: 1,
            })
            .unwrap();
        let job = store
            .set_import_phase(job.id, job.revision, Phase::Reading, 1)
            .unwrap();
        store
            .commit_import_batch(&ImportBatch {
                job: job.id,
                seq: 1,
                position: b"",
                source: src,
                source_bytes: 0,
                at: 1,
                class_gen: None,
                lists_epoch: None,
                records: &[ImportRecord::Candidate(ImportCandidate {
                    hash: InfoHash([1; 20]),
                    hash_v2: None,
                    name: Some(b"Rolea Lexa clip"),
                    size: None,
                    privacy: Privacy::Unknown,
                    source_at: None,
                    decision: Pass {
                        hits: &[],
                        marks: 0,
                        matched: None,
                        core_beneath: false,
                    },
                })],
            })
            .unwrap();
        let raw = to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                (
                    b"name".to_vec(),
                    OwnedValue::Bytes(format!("{NAME}.mp4").into_bytes()),
                ),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .collect(),
        ));
        let info = Info::parse(&raw).unwrap();
        let id = store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: src,
            }])
            .unwrap()[0]
            .id();
        store.mark_unenriched(&[id]).unwrap();
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        w.filter
            .update_engine(|e| e.load_class_rules(&[(1, "studiox".into(), true)]));
        w.backfill_done = false;
        (w, info.primary_hash().0)
    }

    /// Runs both arms once each: the sweep, then backfill.
    async fn run_arms(w: &mut Writer) {
        w.refile_candidates().await;
        w.backfill().await;
    }

    /// Each arm alone on a fresh writer, `between` landing after its
    /// commit; returns the writer and the hash that arm held.
    async fn each_arm(between: fn(&mut Store, &HeldSet, &Handle)) -> Vec<(Writer, [u8; 20])> {
        let mut out = Vec::new();
        for sweep in [true, false] {
            let (mut w, stored) = arms_writer();
            w.between = Some(between);
            if sweep {
                w.refile_candidates().await;
                out.push((w, [1; 20]));
            } else {
                w.backfill().await;
                out.push((w, stored));
            }
        }
        out
    }

    /// What intake refuses is what the store holds, as a restart would
    /// load it.
    fn agrees_with_store(w: &Writer) {
        let store = w.store.as_ref().unwrap();
        let held: std::collections::HashSet<_> = store
            .filter_state()
            .unwrap()
            .held
            .into_iter()
            .map(|(h, _)| h)
            .collect();
        assert_eq!(w.held.snapshot(), held);
    }

    /// A release landing between a batch's commit and its hold check
    /// isn't undone, in both arms: the hash stays fetchable.
    #[tokio::test]
    async fn a_release_after_the_commit_stays_released() {
        fn release_all(store: &mut Store, held: &HeldSet, _: &Handle) {
            let hashes: Vec<_> = store
                .filter_state()
                .unwrap()
                .held
                .into_iter()
                .map(|(h, _)| h)
                .collect();
            assert!(!hashes.is_empty(), "the batch committed a hold");
            store.release_many(&hashes).unwrap();
            held.remove_released(&hashes, |hs| store.held_among(hs))
                .unwrap();
        }
        for (w, h) in each_arm(release_all).await {
            assert!(!w.held.contains(&h), "released");
            agrees_with_store(&w);
        }
    }

    /// Your rule holds a hash again after a core hold on it ends.
    #[tokio::test]
    async fn your_rule_holds_again_after_a_core_hold_ends() {
        use lodestar_store::{Filtered, Held};
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
        let mut e = engine();
        e.load_rules(&lodestar_store::RuleSet {
            rules: vec![lodestar_store::RuleRow {
                id: 1,
                query: "holiday".into(),
                action: Action::Quarantine.code(),
                enabled: true,
                shadow_until: None,
                unless_query: None,
            }],
            ..Default::default()
        });
        w.filter = Arc::new(Handle::new(e));
        let (retry, _rx) = mpsc::channel(4);
        let r = results_named("Holiday Video 2024");
        let h = r.key.0;
        let rule = |w: &Writer| w.store.as_ref().unwrap().quarantine_rule(&h).unwrap();
        w.commit(
            vec![leased(&coordinator, r)],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        assert_eq!(rule(&w).as_deref(), Some("U-1"));

        let store = w.store.as_mut().unwrap();
        store
            .hold_claims(&[Filtered {
                hashes: &[h],
                rule: "CS-4a",
                action: Action::Quarantine.code(),
                held: Some(Held::Quarantine),
                sealed: None,
                evidence: &[],
                at: unix_now(),
                expires_at: unix_now() + 1_000,
                adult_hold: false,
            }])
            .unwrap();
        assert_eq!(rule(&w).as_deref(), Some("CS-4a"));
        let mut freed = Vec::new();
        let store = w.store.as_mut().unwrap();
        store
            .release_rules(&["CS-4a".to_owned()], |hs| freed.extend_from_slice(hs))
            .unwrap();
        assert_eq!(freed, [h]);
        w.held
            .remove_released(&freed, |hs| w.store.as_ref().unwrap().held_among(hs))
            .unwrap();

        let again = leased(&coordinator, results_named("Holiday Video 2024"));
        w.commit(vec![again], vec![], vec![], vec![], &retry).await;
        assert_eq!(rule(&w).as_deref(), Some("U-1"));
        assert!(w.held.contains(&h));
    }

    /// A rule change that releases nothing (an edited class rule, a
    /// narrowed rule) landing there leaves both arms' holds held: the
    /// store still holds them, whatever the rules say now.
    #[tokio::test]
    async fn a_rule_change_after_the_commit_keeps_the_hold() {
        fn change_rules(_: &mut Store, _: &HeldSet, filter: &Handle) {
            filter.update_engine(|e| {
                e.load_class_rules(&[(1, "studioy".into(), true)]);
                let notes = e.load_rules(&lodestar_store::RuleSet {
                    rules: vec![lodestar_store::RuleRow {
                        id: 1,
                        query: "rolea lexa nothing".into(),
                        action: Action::Drop.code(),
                        enabled: true,
                        shadow_until: None,
                        unless_query: Some("clip".into()),
                    }],
                    ..Default::default()
                });
                assert!(notes.is_empty(), "{notes:?}");
            });
        }
        for (w, h) in each_arm(change_rules).await {
            assert!(w.held.contains(&h), "still held");
            agrees_with_store(&w);
        }
    }

    /// The hole before this slice: a release deletes its row (S), a batch
    /// holds the hash again and inserts it (C, I), and only then does the
    /// release update the set (M). M asks the store, finds the new hold
    /// and keeps it. In the reverse order (S, M, C, I) the batch's insert
    /// comes last. Either way, in both arms, the set ends as the store has
    /// it: held.
    #[tokio::test]
    async fn a_release_racing_a_new_hold_keeps_it_held() {
        // M between the commit and the writer's check (S, C, M, Q+I): it
        // finds the new hold and keeps it, then the writer inserts it.
        fn release_held(store: &mut Store, held: &HeldSet, _: &Handle) {
            let hashes: Vec<_> = store
                .filter_state()
                .unwrap()
                .held
                .into_iter()
                .map(|(h, _)| h)
                .collect();
            held.remove_released(&hashes, |hs| store.held_among(hs))
                .unwrap();
        }
        for sweep in [true, false] {
            let (mut w, stored) = arms_writer();
            let h = if sweep { [1; 20] } else { stored };
            w.held.insert(h);
            w.between = Some(release_held);
            if sweep {
                w.refile_candidates().await;
            } else {
                w.backfill().await;
            }
            assert!(w.held.contains(&h), "S, C, M, Q+I; sweep {sweep}");
            agrees_with_store(&w);
        }
        for release_last in [true, false] {
            for sweep in [true, false] {
                let (mut w, stored) = arms_writer();
                let h = if sweep { [1; 20] } else { stored };
                // S has run: the store holds nothing, the set still has h.
                w.held.insert(h);
                let release = |w: &Writer| {
                    let store = w.store.as_ref().unwrap();
                    w.held
                        .remove_released(&[h], |hs| store.held_among(hs))
                        .unwrap();
                };
                if !release_last {
                    release(&w);
                    assert!(!w.held.contains(&h), "M ran before the hold");
                }
                if sweep {
                    w.refile_candidates().await;
                } else {
                    w.backfill().await;
                }
                if release_last {
                    release(&w);
                }
                assert!(
                    w.held.contains(&h),
                    "release_last {release_last}, sweep {sweep}"
                );
                agrees_with_store(&w);
            }
        }
    }

    /// Intake refuses a batch's hashes from its pre-commit mark to its
    /// reconcile, in all three writer arms: a release reconciling before
    /// the commit (M, reading the store as not holding them) can't make
    /// them fetchable, and after the reconcile the set equals the store's
    /// with no mark left (`2026-10-31-B-held-precommit.md`).
    #[tokio::test]
    async fn a_new_hold_is_refused_from_before_its_commit() {
        use std::sync::atomic::AtomicUsize;
        static HOOKS: AtomicUsize = AtomicUsize::new(0);
        fn marked(store: &Store, held: &HeldSet, _: &Handle, hs: &[[u8; 20]]) {
            HOOKS.fetch_add(1, Ordering::Relaxed);
            assert!(!hs.is_empty() && held.pending_len() > 0);
            // Before C: the store doesn't hold them yet.
            assert!(
                store.held_among(hs).unwrap().iter().all(|h| !h),
                "marked before C"
            );
            // M before C: the store doesn't hold them yet.
            held.remove_released::<()>(hs, |c| Ok(vec![false; c.len()]))
                .unwrap();
            for h in hs {
                assert!(held.contains(h), "pending, so refused");
                assert!(!held.snapshot().contains(h), "M removed the old entry");
            }
        }
        fn between(store: &mut Store, held: &HeldSet, _: &Handle) {
            HOOKS.fetch_add(1, Ordering::Relaxed);
            assert!(held.pending_len() > 0, "C done, Q+I not yet");
            for (h, _) in store.filter_state().unwrap().held {
                assert!(held.contains(&h), "committed, so refused");
            }
        }
        for arm in 0..3 {
            HOOKS.store(0, Ordering::Relaxed);
            let (mut w, stored) = arms_writer();
            w.marked = Some(marked);
            w.between = Some(between);
            let h = match arm {
                0 => {
                    w.held.insert([1; 20]);
                    w.refile_candidates().await;
                    [1; 20]
                }
                1 => {
                    w.held.insert(stored);
                    w.backfill().await;
                    stored
                }
                _ => {
                    // The ingest commit, of a fetch the class rule holds.
                    let funnel = Arc::new(FunnelCounts::default());
                    let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
                    let store = Store::open_in_memory(StoreConfig::default()).unwrap();
                    w = writer(store, coordinator, Arc::new(GateStats::new(0)));
                    w.filter
                        .update_engine(|e| e.load_class_rules(&[(1, "studiox".into(), true)]));
                    w.marked = Some(marked);
                    w.between = Some(between);
                    let r = leased(&w.coordinator, results());
                    let h = r.key.0;
                    w.held.insert(h);
                    let (retry, _rx) = mpsc::channel(4);
                    w.commit(vec![r], vec![], vec![], vec![], &retry).await;
                    assert_eq!(w.stats.quarantined.load(Ordering::Relaxed), 1);
                    h
                }
            };
            assert_eq!(
                HOOKS.load(Ordering::Relaxed),
                2,
                "arm {arm}: marked before C"
            );
            assert!(w.held.contains(&h), "arm {arm}: held");
            assert_eq!(w.held.pending_len(), 0, "arm {arm}: no mark left");
            agrees_with_store(&w);
        }
    }

    /// A batch the store refuses or fails leaves no mark and no hold
    /// behind, in all three writer arms: the store holds nothing. The sweep
    /// sees the rules move between its mark and its commit, backfill the
    /// classification generation, and the ingest commit a failed write.
    #[tokio::test]
    async fn a_rolled_back_batch_leaves_nothing_refused() {
        fn change_rules(_: &Store, _: &HeldSet, filter: &Handle, _: &[[u8; 20]]) {
            filter.update_engine(|e| e.load_class_rules(&[(1, "studiox".into(), true)]));
        }
        fn bump_class_gen(store: &Store, _: &HeldSet, _: &Handle, _: &[[u8; 20]]) {
            store
                .connection()
                .execute(
                    "INSERT INTO settings (key, value) VALUES ('class_rules_gen', 99)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    [],
                )
                .unwrap();
        }
        let (mut w, _) = arms_writer();
        w.marked = Some(change_rules);
        w.refile_candidates().await;
        assert!(
            !w.held.contains(&[1; 20]),
            "sweep rolled back, so fetchable"
        );
        assert_eq!(w.held.pending_len(), 0);
        agrees_with_store(&w);

        let (mut w, stored) = arms_writer();
        w.marked = Some(bump_class_gen);
        w.backfill().await;
        assert!(!w.held.contains(&stored), "backfill refused, so fetchable");
        assert_eq!(w.held.pending_len(), 0);
        agrees_with_store(&w);

        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
        w.filter
            .update_engine(|e| e.load_class_rules(&[(1, "studiox".into(), true)]));
        w.store
            .as_ref()
            .unwrap()
            .connection()
            .execute_batch("PRAGMA query_only = ON")
            .unwrap();
        let r = leased(&coordinator, results());
        let h = r.key.0;
        let (retry, _rx) = mpsc::channel(4);
        w.commit(vec![r], vec![], vec![], vec![], &retry).await;
        assert_eq!(
            w.stats.errors.load(Ordering::Relaxed),
            1,
            "the write failed"
        );
        assert!(!w.held.contains(&h), "ingest failed, so fetchable");
        assert_eq!(w.held.pending_len(), 0);
    }

    /// Without anything in between, both arms hold, and the set equals
    /// what a restart loads from the store; a purge that expires the
    /// quarantine drops it from both.
    #[tokio::test]
    async fn the_held_set_follows_the_store_through_a_purge() {
        let (mut w, stored) = arms_writer();
        // Quarantine that has expired by the purge below.
        w.cfg.quarantine_secs = -1;
        run_arms(&mut w).await;
        assert!(w.held.contains(&[1; 20]) && w.held.contains(&stored));
        agrees_with_store(&w);
        w.purge().await;
        agrees_with_store(&w);
        assert!(
            !w.held.contains(&[1; 20]),
            "the sweep's quarantine, expired"
        );
        assert!(w.held.contains(&stored), "the adult hold, now a tombstone");
    }

    /// A quarantine that ends lets the hash paired with its own be fetched
    /// again too.
    #[tokio::test]
    async fn an_expired_quarantine_frees_the_paired_hash() {
        // The core's hold, whose end keeps the pair's record, and another's.
        for rule in [None, Some("P-1")] {
            let (mut w, _) = arms_writer();
            w.cfg.quarantine_secs = -1;
            let other = [0x5a; 20];
            let pair = "INSERT INTO swarm_pair_keys (k, sealed)
                    VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))";
            let c = w.store.as_ref().unwrap().connection();
            c.execute(pair, [&[1u8; 20][..], &other[..]]).unwrap();
            run_arms(&mut w).await;
            w.held.insert(other);
            if let Some(rule) = rule {
                let c = w.store.as_ref().unwrap().connection();
                let n = c.execute(
                    "UPDATE quarantine SET rule = ?1 WHERE hash = ?2",
                    (rule, &[1u8; 20][..]),
                );
                assert_eq!(n.unwrap(), 1);
            }
            w.purge().await;
            assert!(
                !w.held.contains(&[1; 20]) && !w.held.contains(&other),
                "{rule:?}"
            );
        }
    }

    /// The passes that wait for the core re-judge run once it's done, and
    /// while it waits out a store failure.
    #[test]
    fn the_core_rejudge_yields_while_it_waits() {
        let mut c = CoreSweep::default();
        assert!(c.ready() && !c.yields());
        c.backoff.failed(1_000);
        assert!(!c.ready() && c.yields());
        c.backoff.retry_due(i64::MAX);
        assert!(c.ready() && !c.yields());
        c.done = true;
        assert!(!c.ready() && c.yields());
    }

    /// With only stalled ranges left, the core re-judge waits between
    /// tries, longer after each the breaker stops again, up to a cap, and
    /// the passes that wait for it run meanwhile.
    #[test]
    fn stalled_ranges_are_tried_again_after_a_growing_wait() {
        let mut c = CoreSweep::default();
        let waits: Vec<i64> = (0..8)
            .map(|_| {
                c.stall_wait(1_000);
                assert!(!c.ready() && c.yields());
                c.stall_due(1_000);
                assert!(!c.ready(), "not before it's due");
                let wait = c.stall_retry_at.unwrap() - 1_000;
                c.stall_due(1_000 + wait);
                assert!(c.ready() && !c.yields());
                wait
            })
            .collect();
        assert_eq!(waits, [300, 600, 1200, 2400, 4800, 9600, 19_200, 21_600]);
        c.stall_tries = u32::MAX;
        c.stall_wait(i64::MAX);
        assert_eq!(c.stall_retry_at, Some(i64::MAX));
    }

    /// The sweeps' backoff doubles after each error in a row, up to its
    /// cap.
    #[test]
    fn the_backoff_doubles_to_a_cap() {
        let mut c = Backoff::default();
        let waits: Vec<i64> = (0..10)
            .map(|_| {
                c.failed(1_000);
                c.retry_at.unwrap() - 1_000
            })
            .collect();
        assert_eq!(waits, [5, 10, 20, 40, 80, 160, 300, 300, 300, 300]);
        c.failures = u32::MAX;
        c.failed(i64::MAX);
        assert_eq!(c.retry_at, Some(i64::MAX));
    }

    /// A store error doesn't end backfill for the run (#282): it waits,
    /// longer after each error in a row, then takes the same batch again
    /// and finishes. While it waits, the run loop doesn't call it (no hot
    /// loop) and shuts down promptly.
    #[tokio::test]
    async fn backfill_backs_off_after_a_store_error_and_resumes() {
        let (mut w, stored) = arms_writer();
        let id = {
            let store = w.store.as_mut().unwrap();
            store.find(&InfoHash(stored)).unwrap().unwrap()
        };
        let conn = |w: &Writer, sql: &str| {
            w.store
                .as_ref()
                .unwrap()
                .connection()
                .execute_batch(sql)
                .unwrap();
        };
        // A temporary table shadows `torrent_parsed` without the column
        // the backfill's query reads: every batch fails.
        conn(&w, "CREATE TEMP TABLE torrent_parsed (x INTEGER);");
        // Partway through: the cursor is past the one row.
        w.backfill_after = id;
        let errors = w.stats.errors.load(Ordering::Relaxed);
        let before = unix_now();
        w.backfill().await;
        assert_eq!(w.stats.errors.load(Ordering::Relaxed), errors + 1);
        let at = w.backfill_backoff.retry_at.expect("waits after an error");
        assert!(at >= before + RETRY_FIRST, "{at} {before}");
        assert!(!w.backfill_done && !w.backfill_ready());
        assert_eq!(w.backfill_after, id, "where it left off");
        w.backfill_backoff.retry_due(at - 1);
        assert!(!w.backfill_ready(), "not before it's due");
        w.backfill_backoff.retry_due(at);
        assert!(w.backfill_ready());
        let before = unix_now();
        w.backfill().await;
        let again = w.backfill_backoff.retry_at.expect("waits longer");
        assert!(again >= before + 2 * RETRY_FIRST, "{again} {before}");
        assert!(!w.backfill_done);

        assert_eq!(w.backfill_after, id);

        // The error clears: it resumes past the cursor, where nothing is
        // left, rather than starting over.
        conn(&w, "DROP TABLE temp.torrent_parsed;");
        w.backfill_backoff.retry_due(again);
        w.backfill().await;
        assert!(w.backfill_done && w.backfill_backoff.failures == 0);
        assert_eq!(w.stats.enriched.load(Ordering::Relaxed), 0, "not redone");

        // Waiting out an error (the loop's branch is off, as checked
        // above), shutdown doesn't wait for the backoff.
        conn(&w, "CREATE TEMP TABLE torrent_parsed (x INTEGER);");
        w.backfill_after = 0;
        w.backfill_done = false;
        w.candidates.done = true;
        w.backfill().await;
        assert!(!w.backfill_ready());
        let (results_tx, results) = crate::stages::byte_queue(crate::stages::RESULTS_BYTES, 1);
        let (touches_tx, touches) = mpsc::channel(1);
        let (queues_tx, queues) = mpsc::channel(1);
        let (swarm_tx, swarm) = mpsc::channel(1);
        let (retry, _retry_rx) = mpsc::channel(1);
        let (finish_tx, finish) = oneshot::channel();
        let (claims_tx, claims) = mpsc::channel(1);
        let run = tokio::spawn(w.run(WriterIo {
            results,
            touches,
            queues,
            retry,
            finish,
            swarm,
            claims,
            cache: mpsc::channel(1).1,
            stop: lodestar_sources::Shutdown::new().1,
        }));
        drop((results_tx, touches_tx, queues_tx, swarm_tx, claims_tx));
        finish_tx.send(Vec::new()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("prompt shutdown")
            .unwrap();
    }

    /// What a rule change puts aside is judged and served again once the
    /// engine reloads with the change, without waiting for a flush tick.
    #[tokio::test]
    async fn torrents_a_rule_change_put_aside_are_judged_when_the_engine_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let mut add = |name: &str| {
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(1 << 30)),
                    (
                        b"name".to_vec(),
                        OwnedValue::Bytes(name.as_bytes().to_vec()),
                    ),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 16)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: lodestar_store::SourceId::new(0).unwrap(),
                }])
                .unwrap()[0]
                .id()
        };
        let (a, b) = (add("Garden Walk 2020"), add("Lake Walk 2021"));
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        // No flush tick within the test.
        w.cfg.flush_every = Duration::from_secs(3600);
        let filter = w.filter.clone();
        // A rule change from another connection, as the API makes it, and
        // the engine reloaded with it.
        let mut api = Store::open(&db, StoreConfig::default()).unwrap();
        let change = |api: &mut Store, query: &str, id: i64| {
            api.add_rule_aside(query, Action::Hide.code(), None, None, Some((&[id], id)))
                .unwrap();
            assert!(api.torrent(id).unwrap().is_none(), "put aside");
            let epoch = api
                .setting_i64(lodestar_store::CORE_EPOCH_KEY)
                .unwrap()
                .unwrap();
            let rules = api.rule_set().unwrap();
            let lists = api.lists_epoch().unwrap();
            filter.update_engine(|e| {
                e.core_epoch = epoch;
                e.lists_epoch = lists;
                assert!(e.load_rules(&rules).is_empty());
            });
        };
        async fn served(api: &Store, id: i64) -> i64 {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while api.torrent(id).unwrap().is_none() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "not judged before the deadline"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            api.torrent(id).unwrap().unwrap().flags
        }
        // The first, before the writer runs: its first sweep judges it, and
        // then finds none waiting.
        change(&mut api, "garden", a);
        let (results_tx, results) = crate::stages::byte_queue(crate::stages::RESULTS_BYTES, 1);
        let (touches_tx, touches) = mpsc::channel(1);
        let (queues_tx, queues) = mpsc::channel(1);
        let (swarm_tx, swarm) = mpsc::channel(1);
        let (retry, _retry_rx) = mpsc::channel(1);
        let (finish_tx, finish) = oneshot::channel();
        let (claims_tx, claims) = mpsc::channel(1);
        let run = tokio::spawn(w.run(WriterIo {
            results,
            touches,
            queues,
            retry,
            finish,
            swarm,
            claims,
            cache: mpsc::channel(1).1,
            stop: lodestar_sources::Shutdown::new().1,
        }));
        assert_ne!(served(&api, a).await & lodestar_store::flags::HIDDEN, 0);
        // The second, while it waits: the reloaded engine wakes it.
        change(&mut api, "lake", b);
        assert_ne!(served(&api, b).await & lodestar_store::flags::HIDDEN, 0);
        drop((results_tx, touches_tx, queues_tx, swarm_tx, claims_tx));
        finish_tx.send(Vec::new()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("prompt shutdown")
            .unwrap();
    }

    /// The writer's stop runs on to the end and records no stop event: the
    /// caller writes it last, and only when nothing failed. A queue save
    /// that fails is named, so the stop is left unclean
    /// (X-stop-clean-on-save-fail).
    #[tokio::test]
    async fn a_stop_names_its_failed_saves_and_records_no_stop_event() {
        use lodestar_store::QueuedKey;
        async fn stop(w: Writer, queue: impl Into<Option<Vec<QueuedKey>>>) -> Stopped {
            let (results_tx, results) = crate::stages::byte_queue(crate::stages::RESULTS_BYTES, 1);
            let (touches_tx, touches) = mpsc::channel(1);
            let (queues_tx, queues) = mpsc::channel(1);
            let (swarm_tx, swarm) = mpsc::channel(1);
            let (retry, _retry_rx) = mpsc::channel(1);
            let (finish_tx, finish) = oneshot::channel();
            let (claims_tx, claims) = mpsc::channel(1);
            // Closed before the run, so its loop ends at once.
            drop((results_tx, touches_tx, queues_tx, swarm_tx, claims_tx));
            let run = tokio::spawn(w.run(WriterIo {
                results,
                touches,
                queues,
                retry,
                finish,
                swarm,
                claims,
                cache: mpsc::channel(1).1,
                stop: lodestar_sources::Shutdown::new().1,
            }));
            match queue.into() {
                Some(queue) => finish_tx.send(queue).unwrap(),
                None => drop(finish_tx),
            }
            tokio::time::timeout(Duration::from_secs(10), run)
                .await
                .expect("the stop ends")
                .unwrap()
        }
        let queue = || {
            vec![QueuedKey {
                info_hash: InfoHash([0x41; 20]),
                source: SourceId::new(1).unwrap(),
                cohort: 0,
                strategy: 0,
                priority: 0,
                attempts: 0,
                private_source: false,
                held: None,
            }]
        };
        let stop_events = |s: &Store| {
            s.events(i64::MIN, i64::MAX)
                .unwrap()
                .iter()
                .filter(|e| e.kind == crate::event::STOP)
                .count()
        };

        let (mut w, _) = arms_writer();
        (w.store.as_mut().unwrap())
            .save_fetch_queue(&queue())
            .unwrap();
        let last = vec![QueuedKey {
            attempts: 3,
            ..queue()[0]
        }];
        let stopped = stop(w, last.clone()).await;
        assert!(stopped.failed.is_empty(), "{:?}", stopped.failed);
        assert_eq!(stopped.queued, 1);
        assert_eq!(stopped.store.load_fetch_queue().unwrap(), last);
        assert_eq!(stop_events(&stopped.store), 0, "left to the caller");

        // After the queue's changes were dropped, the last save writes it
        // whole, without the refetches in flight. With no queue to save,
        // since the pool ended in a panic, the saved one stays.
        for last in [Some(()), None] {
            let (mut w, _) = arms_writer();
            let store = w.store.as_mut().unwrap();
            store.save_fetch_queue(&queue()).unwrap();
            store
                .set_setting_i64(crate::QUEUE_COUNTED_SETTING, 0)
                .unwrap();
            let found = QueuedKey {
                info_hash: InfoHash([0x42; 20]),
                ..queue()[0]
            };
            let refetch = QueuedKey {
                info_hash: InfoHash([0x43; 20]),
                cohort: crate::REFETCH_COHORT,
                ..queue()[0]
            };
            let stopped = stop(w, last.map(|()| vec![found, refetch])).await;
            let saved = stopped.store.load_fetch_queue().unwrap();
            if last.is_some() {
                assert!(stopped.failed.is_empty(), "{:?}", stopped.failed);
                assert_eq!(saved, [found]);
            } else {
                assert_eq!(stopped.failed, [stop_save::QUEUE]);
                assert_eq!(saved, queue());
            }
        }

        // A temporary table shadows `fetch_queue` without its columns:
        // the queue save fails, and the stop still ends.
        let (w, _) = arms_writer();
        w.store
            .as_ref()
            .unwrap()
            .connection()
            .execute_batch("CREATE TEMP TABLE fetch_queue (x INTEGER);")
            .unwrap();
        let stopped = stop(w, queue()).await;
        assert_eq!(stopped.failed, [stop_save::QUEUE]);
        assert_eq!(stopped.queued, 1);
        assert_eq!(stop_events(&stopped.store), 0);

        // The stop's last commit (here, counters the run left unflushed)
        // failing is named; the writer's errors from before the stop
        // aren't. The test writer flushes every 60 s, so the counters
        // reach no commit but the stop's.
        let (w, _) = arms_writer();
        w.stats.errors.fetch_add(1, Ordering::Relaxed);
        w.rollups
            .add_dim(3_600, crate::rollups::metric::STORED, 0, 0, 1);
        let stopped = stop(w, queue()).await;
        assert!(stopped.failed.is_empty(), "{:?}", stopped.failed);
        let (w, _) = arms_writer();
        w.store
            .as_ref()
            .unwrap()
            .connection()
            .execute_batch("CREATE TEMP TABLE rollup_hour (x INTEGER);")
            .unwrap();
        w.rollups
            .add_dim(3_600, crate::rollups::metric::STORED, 0, 0, 1);
        let stopped = stop(w, queue()).await;
        assert_eq!(stopped.failed, [stop_save::COMMIT]);
        assert_eq!(stop_events(&stopped.store), 0);
    }

    /// Every log event this test binary emits, rendered with every field
    /// shown (no mask), so a name that reached one would be seen.
    mod capture {
        use lodestar_log::{Mask, Record, Sink};
        use std::sync::{Mutex, Once};

        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

        struct Capture;

        impl Sink for Capture {
            fn record(&self, r: &Record<'_>) {
                let line = format!("{} {}", r.event.id, r.text(Mask(u32::MAX), None));
                LINES.lock().unwrap_or_else(|e| e.into_inner()).push(line);
            }
        }

        static CAPTURE: Capture = Capture;

        pub(super) fn install() {
            static ONCE: Once = Once::new();
            ONCE.call_once(|| {
                let _ = lodestar_log::set_sink(&CAPTURE);
            });
        }

        pub(super) fn lines(needle: &str) -> Vec<String> {
            let needle = needle.to_lowercase();
            LINES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|l| l.to_lowercase().contains(&needle))
                .cloned()
                .collect()
        }
    }

    /// A panic (a bug) while the writer works costs what it was doing, never
    /// the writer.
    mod panics {
        use super::promotion::claimed;
        use super::*;
        use crate::caught::tests::{crash_after, crash_on, left};
        use crate::torrent_cache::PANICS_ON;
        use lodestar_store::claims::Claims;
        use lodestar_store::unverified::{NewUnverified, Put};

        /// The word that makes judging a claim's text panic.
        const BAD: &str = "panicword";
        const CORE: &str = "Rolea Lexa clip";

        fn on(store: Store) -> (Writer, Arc<Coordinator>, mpsc::Sender<Discovery>) {
            let coordinator = Arc::new(Coordinator::new(1, 600, Arc::default()));
            let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
            let s = w.store.as_mut().unwrap();
            s.register_source("dht", "1", 0).unwrap();
            s.register_source("feed", "1", 0).unwrap();
            let (retry, _) = mpsc::channel(4);
            (w, coordinator, retry)
        }

        fn in_memory() -> (Writer, Arc<Coordinator>, mpsc::Sender<Discovery>) {
            on(Store::open_in_memory(StoreConfig::default()).unwrap())
        }

        /// A claim on key `n` with a name and a description.
        fn both(n: u8, name: &str, description: &str) -> unverified::Claimed {
            let mut c = claimed([n; 20], name);
            c.0.found.claims.as_mut().unwrap().description = Some(description.into());
            c
        }

        fn item(w: &Writer, n: u8) -> bool {
            let s = w.store.as_ref().unwrap();
            s.unverified(Network::Bt, &[n; 20]).unwrap().is_some()
        }

        fn hold(w: &Writer, key: &[u8; 20]) -> Option<String> {
            w.store.as_ref().unwrap().quarantine_rule(key).unwrap()
        }

        fn hold_of(w: &Writer, n: u8) -> bool {
            hold(w, &[n; 20]).is_some()
        }

        /// Claims whose judging panics are never stored and don't hold their
        /// key; the ones beside them are, and the core's hold on another of
        /// their texts stands, whichever comes first.
        #[tokio::test]
        async fn claims_that_cannot_be_judged_are_refused() {
            capture::install();
            let (mut w, ..) = in_memory();
            w.ingest_claims(vec![
                claimed([1; 20], &format!("Garden {BAD}")),
                claimed([2; 20], "Garden Tour"),
                both(3, &format!("Garden {BAD}"), CORE),
                both(4, CORE, &format!("Garden {BAD}")),
                both(5, "Garden Tour", &format!("Garden {BAD}")),
            ])
            .await;
            let stored: Vec<bool> = (1..=5).map(|n| item(&w, n)).collect();
            assert_eq!(stored, [false, true, false, false, false]);
            let held: Vec<bool> = (1..=5).map(|n| w.held.contains(&[n; 20])).collect();
            assert_eq!(held, [false, false, true, true, false]);
            for n in [3, 4] {
                assert_eq!(hold(&w, &[n; 20]).as_deref(), Some("CS-4a"));
            }
            // The writer goes on.
            w.ingest_claims(vec![claimed([6; 20], "Garden Tour")]).await;
            assert!(item(&w, 6));
            assert!(!capture::lines("pipeline.judge_crashed").is_empty());
            assert_eq!(capture::lines(BAD), Vec::<String>::new());
        }

        /// The sweep takes off claims it can't judge, holds the key of those
        /// the core matches, and gets to its end.
        #[tokio::test]
        async fn the_sweep_goes_past_claims_it_cannot_judge() {
            let (mut w, c, retry) = in_memory();
            let r = leased(&c, results());
            let stored = r.key;
            w.commit(vec![r], vec![], vec![], vec![], &retry).await;
            let feed = SourceId::new(1).unwrap();
            let bad = format!("Garden {BAD}");
            let named = |name: &str, description: Option<&str>| Claims {
                name: Some(name.into()),
                description: description.map(Into::into),
                ..Claims::default()
            };
            let store = w.store.as_mut().unwrap();
            for (n, claims) in [
                (1, named(&bad, None)),
                (2, named("Garden Tour", None)),
                (3, named(&bad, Some(CORE))),
                (4, named("Garden Tour", None)),
                (5, named("Garden panicreading", None)),
            ] {
                let put = store.put_unverified(&[NewUnverified {
                    network: Network::Bt,
                    key: &[n; 20],
                    source: feed,
                    private_source: false,
                    claims: Some(&claims),
                    at: unix_now(),
                }]);
                assert!(matches!(put.unwrap()[0], Put::New(_)));
            }
            let id = store.find(&stored).unwrap().unwrap();
            assert!(
                store
                    .put_claims(id, feed, &named(&bad, None), false)
                    .unwrap()
            );
            w.sweep = unverified::Sweep::default();
            for step in 0.. {
                if w.sweep.done {
                    break;
                }
                assert!(step < 100, "the sweep never finished: {:?}", w.sweep);
                w.refile_unverified().await;
            }
            assert_eq!(w.sweep.backoff.failures, 0);
            let left: Vec<bool> = (1..=5).map(|n| item(&w, n)).collect();
            assert_eq!(left, [false, true, false, true, false]);
            assert!(!w.held.contains(&[1; 20]) && w.held.contains(&[3; 20]));
            // The torrent stays: only what a source said of it goes.
            let store = w.store.as_ref().unwrap();
            assert!(store.torrent_claims(id).unwrap().is_empty());
            assert!(!w.held.contains(&stored.0));
        }

        /// A torrent the commit can't judge again is held, never stored, and
        /// its lease ends; the ones beside it are stored. A firmer hold from
        /// before stands.
        #[tokio::test]
        async fn a_torrent_the_commit_cannot_judge_is_held() {
            let (mut w, c, retry) = in_memory();
            let of = |name: &str| leased(&c, results_named(name));
            let bad = of("Pond Panics Once");
            let mut core = of("Pond Panics Twice");
            let fine = of("Pond Is Fine");
            core.verdict = Verdict {
                decision: Some(lodestar_filter::Decision {
                    rule: lodestar_filter::RuleRef::Core(lodestar_filter::CoreRule::Cs8a),
                    action: Action::Drop,
                    ..w.filter.current().unjudgeable()
                }),
                shadow: Vec::new(),
            };
            let keys = [bad.key, core.key, fine.key];
            PANICS_ON.lock().unwrap().extend(&keys[..2]);
            w.commit(vec![bad, core, fine], vec![], vec![], vec![], &retry)
                .await;
            PANICS_ON.lock().unwrap().retain(|k| !keys.contains(k));
            let found = |w: &Writer, k| w.store.as_ref().unwrap().find(&k).unwrap().is_some();
            assert_eq!(keys.map(|k| found(&w, k)), [false, false, true]);
            assert_eq!(hold(&w, &keys[0].0).as_deref(), Some("CS-0a"));
            // A tombstone, not a quarantine.
            assert_eq!(hold(&w, &keys[1].0), None);
            assert_eq!(keys.map(|k| w.held.contains(&k.0)), [true, true, false]);
            assert_eq!(c.outstanding(), 0, "every lease ended");
        }

        /// A write that panics loses its batch alone: its holds are written
        /// after all, and its leases end, so none comes back when it expires.
        #[tokio::test]
        async fn a_write_that_panics_loses_its_batch_alone() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            let (mut w, c, retry) = on(Store::open(&path, StoreConfig::default()).unwrap());
            let held = leased(&c, results_named(CORE));
            let lost = leased(&c, results_named("Pond One"));
            let (held_key, lost_key) = (held.key, lost.key);
            crash_on(&path, "commit", 1);
            w.commit(vec![held, lost], vec![], vec![], vec![], &retry)
                .await;
            assert_eq!(left(&path, "commit"), 0);
            assert!(w.retained.is_none());
            assert_eq!(c.outstanding(), 0, "every lease ended");
            assert_eq!(hold(&w, &held_key.0), None);
            w.retry_holds().await;
            assert_eq!(hold(&w, &held_key.0).as_deref(), Some("CS-4a"));
            assert!(w.held.contains(&held_key.0));
            // Found again, it's fetched and stored.
            let again = leased(&c, results_named("Pond One"));
            w.commit(vec![again], vec![], vec![], vec![], &retry).await;
            let store = w.store.as_ref().unwrap();
            assert!(store.find(&lost_key).unwrap().is_some());
        }

        /// A panic after a promotion committed: the promoted torrent is
        /// counted as stored, and only the rest is lost.
        #[tokio::test]
        async fn a_write_that_panics_after_a_promotion_keeps_it() {
            for name in ["write", "promote"] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("t.db");
                let (mut w, c, retry) = on(Store::open(&path, StoreConfig::default()).unwrap());
                let first = leased(&c, results_named("Pond One"));
                let second = leased(&c, results_named("Pond Two"));
                let keys = [first.key, second.key];
                w.ingest_claims(vec![claimed(first.key.0, "Garden Tour")])
                    .await;
                if name == "promote" {
                    // The first goes through.
                    crash_after(&path, name, 1);
                } else {
                    crash_on(&path, name, 1);
                }
                w.commit(vec![first, second], vec![], vec![], vec![], &retry)
                    .await;
                assert_eq!(left(&path, name), 0, "{name}");
                let found = |k: &InfoHash| w.store.as_ref().unwrap().find(k).unwrap().is_some();
                assert_eq!(keys.map(|k| found(&k)), [true, false], "{name}");
                assert_eq!(w.stats.stored.load(Ordering::Relaxed), 1, "{name}");
                assert!(w.have.contains(&keys[0]), "{name}");
                assert_eq!(c.outstanding(), 0, "{name}: every lease ended");
            }
        }

        /// A writer whose core gate waits for the claims `claims`, one on a
        /// torrent of its own each. With the keys and ids of those.
        async fn gated(store: Store, claims: &[&str]) -> (Writer, Vec<InfoHash>, Vec<i64>) {
            let (mut w, c, retry) = on(store);
            let names = (0..claims.len()).map(|n| format!("Pond {n}"));
            let batch: Vec<Results> = names.map(|n| leased(&c, results_named(&n))).collect();
            let keys: Vec<InfoHash> = batch.iter().map(|r| r.key).collect();
            w.commit(batch, vec![], vec![], vec![], &retry).await;
            let feed = SourceId::new(1).unwrap();
            let store = w.store.as_mut().unwrap();
            let ids: Vec<i64> = (keys.iter().map(|k| store.find(k).unwrap().unwrap())).collect();
            for (id, name) in ids.iter().zip(claims) {
                let claims = Claims {
                    name: Some((*name).into()),
                    ..Claims::default()
                };
                assert!(store.put_claims(*id, feed, &claims, false).unwrap());
            }
            let place = "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, 0)";
            for key in [
                lodestar_store::CORE_GATE_KEY,
                lodestar_store::CORE_GATE_CLAIMS_KEY,
            ] {
                store.connection().execute(place, [key]).unwrap();
            }
            (w, keys, ids)
        }

        async fn through_the_gate(w: &mut Writer) {
            for step in 0.. {
                if w.gate_claims.done {
                    break;
                }
                assert!(step < 100, "never finished: {:?}", w.gate_claims);
                w.judge_gate_claims().await;
            }
        }

        /// The gate goes past claims whose judging panics: they're taken
        /// off, the ones beside them stay, and what the core holds of them
        /// holds the torrent.
        #[tokio::test]
        async fn the_gate_goes_past_claims_that_panic() {
            let core = format!("{CORE} panicbeside");
            let claims = [
                "Garden Tour",
                "panicreading",
                &core,
                "panicbeside",
                "Garden Tour",
            ];
            let store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let (mut w, keys, ids) = gated(store, &claims).await;
            through_the_gate(&mut w).await;
            assert_eq!(w.gate_claims.backoff.failures, 0);
            let store = w.store.as_ref().unwrap();
            let left = ids
                .iter()
                .map(|id| store.torrent_claims(*id).unwrap().len());
            assert_eq!(left.collect::<Vec<_>>(), [1, 0, 0, 0, 1]);
            let stored = ids
                .iter()
                .map(|id| store.torrent_any(*id).unwrap().is_some());
            assert_eq!(stored.collect::<Vec<_>>(), [true, true, false, true, true]);
            assert_eq!(hold(&w, &keys[2].0).as_deref(), Some("CS-4a"));
            assert!(w.held.contains(&keys[2].0));
        }

        /// While the store's write panics, the gate stays shut on a claim
        /// the core holds, and it's judged and held once the write goes
        /// through.
        #[tokio::test]
        async fn the_gate_stays_shut_while_its_write_panics() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            let store = Store::open(&path, StoreConfig::default()).unwrap();
            let (mut w, keys, ids) = gated(store, &["Garden Tour", CORE]).await;
            crash_on(&path, "refile_claims", 3);
            for n in 1..=3 {
                w.judge_gate_claims().await;
                assert!(!w.gate_claims.done);
                assert_eq!(w.gate_claims.backoff.failures, n);
                let store = w.store.as_ref().unwrap();
                assert_eq!(store.torrent_claims(ids[1]).unwrap().len(), 1);
                assert_eq!(store.core_gate_claims().unwrap(), Some(0));
            }
            through_the_gate(&mut w).await;
            assert_eq!(hold(&w, &keys[1].0).as_deref(), Some("CS-4a"));
            assert!(
                w.store
                    .as_ref()
                    .unwrap()
                    .torrent_any(ids[1])
                    .unwrap()
                    .is_none()
            );
        }

        /// A claim whose judging panics beside its texts keeps a hold of the
        /// core's found on them, and costs its batch nothing else.
        #[tokio::test]
        async fn a_claim_that_panics_beside_its_texts_costs_itself_alone() {
            let (mut w, ..) = in_memory();
            w.ingest_claims(vec![
                claimed([1; 20], "Garden panicbeside"),
                claimed([2; 20], &format!("{CORE} panicbeside")),
                claimed([3; 20], CORE),
                claimed([4; 20], "Garden Tour"),
                // Before any text is judged.
                claimed([5; 20], "Garden panicreading"),
            ])
            .await;
            let stored: Vec<bool> = (1..=5).map(|n| item(&w, n)).collect();
            assert_eq!(stored, [false, false, false, true, false]);
            for n in [1, 5] {
                assert_eq!(hold(&w, &[n; 20]), None);
            }
            for n in [2, 3] {
                assert_eq!(hold(&w, &[n; 20]).as_deref(), Some("CS-4a"), "{n}");
                assert!(w.held.contains(&[n; 20]));
            }
        }

        /// However many of a claim's texts panic, it's logged once.
        #[test]
        fn a_claim_that_panics_is_logged_once() {
            let c = Claims {
                name: Some(format!("Garden {BAD}")),
                description: Some(BAD.into()),
                publisher: Some(BAD.into()),
                ..Claims::default()
            };
            let filter = crate::default_filter();
            let judge = || unverified::judge(&filter.current(), [1; 20], &c, None, false, 0);
            let (held, logged) = crate::caught::tests::logged(judge);
            assert_eq!(held.map(|h| h.rule).as_deref(), Some("CS-0a"));
            assert_eq!(logged, 1);
        }

        /// A pass most of whose batch can't be judged goes past it after
        /// three tries, so what's behind it is judged; it comes back to the
        /// batch, and isn't done before that has gone through. Nothing of it
        /// is deleted or marked as judged meanwhile.
        #[tokio::test]
        async fn a_pass_goes_past_a_batch_that_stalls_and_comes_back() {
            use crate::enrich::tests::{waiting, waiting_hash};
            capture::install();
            const BEHIND: usize = 20;
            let batches = [("backfill", BACKFILL_BATCH), ("candidates", REFILE_BATCH)];
            for (pass, size) in batches {
                let backfill = pass == "backfill";
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("t.db");
                let (mut w, ..) = on(Store::open(&path, StoreConfig::default()).unwrap());
                let all = size + BEHIND;
                let names: Vec<String> = (0..all)
                    .map(|n| match n {
                        n if n == all - 1 => CORE.to_owned(),
                        n => format!("Pond {n}"),
                    })
                    .collect();
                let store = w.store.as_mut().unwrap();
                let last = if backfill {
                    let infos: Vec<Info> = names
                        .iter()
                        .map(|n| Info::parse(&super::corrected::raw_of(n, 900 << 20)).unwrap())
                        .collect();
                    let new: Vec<lodestar_store::NewTorrent<'_>> = infos
                        .iter()
                        .map(|info| lodestar_store::NewTorrent {
                            info,
                            raw_info: None,
                            discovered_at: 1,
                            metadata_at: 1,
                            extra_flags: 0,
                            source: SourceId::new(1).unwrap(),
                        })
                        .collect();
                    assert_eq!(store.insert(&new).unwrap().len(), all);
                    infos[all - 1].primary_hash().0
                } else {
                    let names: Vec<&str> = names.iter().map(String::as_str).collect();
                    assert_eq!(waiting(store, &names).len(), all);
                    waiting_hash(all - 1)
                };
                // Each one is judged as adult for the first time.
                w.adult = AdultSources(1 << 1);
                (w.backfill_after, w.backfill_done) = (0, !backfill);
                let row = if backfill {
                    "backfill_row"
                } else {
                    "candidate_row"
                };
                async fn turn(w: &mut Writer, backfill: bool) -> u32 {
                    if backfill {
                        w.backfill_backoff.retry_due(i64::MAX);
                        w.backfill().await;
                        w.backfill_backoff.failures
                    } else {
                        w.candidates.backoff.retry_due(i64::MAX);
                        w.refile_candidates().await;
                        w.candidates.backoff.failures
                    }
                }
                let untouched = |w: &Writer| {
                    let s = w.store.as_ref().unwrap();
                    if backfill {
                        let version = lodestar_classify::ENRICHMENT_VERSION;
                        s.unenriched(0, version, 1024).unwrap().len()
                    } else {
                        s.waiting_candidates(0, 1024).unwrap().len()
                    }
                };
                crash_on(&path, row, 3 * size);
                for failures in [1, 2, 0] {
                    assert_eq!(turn(&mut w, backfill).await, failures, "{pass}");
                    assert_eq!(untouched(&w), all, "{pass}");
                    assert_eq!(hold(&w, &last), None, "{pass}");
                }
                // What's behind it.
                assert_eq!(turn(&mut w, backfill).await, 0, "{pass}");
                assert_eq!(hold(&w, &last).as_deref(), Some("CS-4a"), "{pass}");
                let left = if backfill { size } else { all - 1 };
                assert_eq!(untouched(&w), left, "{pass}");
                // Back to it: it isn't done, and waits after a failure.
                turn(&mut w, backfill).await;
                crash_on(&path, row, size);
                assert_eq!(turn(&mut w, backfill).await, 1, "{pass}");
                assert_eq!(
                    super::super::super::caught::tests::left(&path, row),
                    0,
                    "{pass}"
                );
                let done = |w: &Writer| {
                    if backfill {
                        w.backfill_done
                    } else {
                        w.candidates.done
                    }
                };
                assert!(!done(&w), "{pass}");
                for _ in 0..3 {
                    turn(&mut w, backfill).await;
                }
                assert!(done(&w), "{pass}");
                assert_eq!(untouched(&w), if backfill { 0 } else { all - 1 }, "{pass}");
                let said = capture::lines(pass);
                for next in ["try_again", "go_on"] {
                    let said = said.iter().any(|l| l.contains(next));
                    assert!(said, "{pass} {next}");
                }
            }
        }

        /// The ranges a pass went past are each gone back to, a failing one
        /// after the others, and it's done only then.
        #[test]
        fn skipped_ranges_are_all_gone_back_to() {
            let (mut s, mut after) = (Skipped::default(), 0);
            for (tries, end) in [(3, 10), (3, 20)] {
                for n in 1..=tries {
                    assert_eq!(s.stalled(&mut after, end), n == tries);
                }
            }
            s.through(&mut after, 30);
            assert_eq!(after, 30);
            assert!(s.back(&mut after));
            assert_eq!(after, 0);
            assert!(!s.stalled(&mut after, 10));
            assert_eq!(after, 10, "the other one first");
            s.through(&mut after, 15);
            assert_eq!(after, 15);
            s.through(&mut after, 20);
            assert_eq!(after, 0);
            s.through(&mut after, 12);
            assert_eq!(after, i64::MAX);
            assert!(!s.back(&mut after));
            assert_eq!(s, Skipped::default());
        }

        /// Whether a hold keeps a payload signature.
        fn sig_of(w: &Writer, key: &[u8; 20]) -> Option<i64> {
            let store = w.store.as_ref().unwrap();
            let sig = "SELECT sig FROM quarantine WHERE hash = ?1";
            let conn = store.connection();
            conn.query_row(sig, [&key[..]], |r| r.get(0)).unwrap()
        }

        /// A quarantine whose payload signature panics is written without
        /// one, in its batch's write and after a write that's lost.
        #[tokio::test]
        async fn a_hold_is_written_when_its_signature_panics() {
            for lost in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("t.db");
                let (mut w, c, retry) = on(Store::open(&path, StoreConfig::default()).unwrap());
                let mut r = results_named(&format!("{CORE} Sig {lost}"));
                r.worker = WorkerId::LOCAL;
                let r = leased(&c, r);
                let key = r.key;
                SIG_PANICS.lock().unwrap().push(key);
                if lost {
                    crash_on(&path, "commit", 1);
                }
                w.commit(vec![r], vec![], vec![], vec![], &retry).await;
                assert_eq!(left(&path, "commit"), 0);
                if lost {
                    assert_eq!(hold(&w, &key.0), None);
                    w.retry_holds().await;
                }
                assert_eq!(hold(&w, &key.0).as_deref(), Some("CS-4a"), "{lost}");
                assert_eq!(sig_of(&w, &key.0), None, "{lost}");
                assert!(w.held.contains(&key.0));
                assert_eq!(c.outstanding(), 0);
                // One that doesn't panic keeps its signature.
                let mut r = results_named(&format!("{CORE} Kept {lost}"));
                r.worker = WorkerId::LOCAL;
                let r = leased(&c, r);
                let key = r.key;
                w.commit(vec![r], vec![], vec![], vec![], &retry).await;
                assert!(sig_of(&w, &key.0).is_some(), "{lost}");
            }
        }

        /// An identification for a torrent whose class can't be read is
        /// refused, as for an adult one.
        #[tokio::test]
        async fn an_identification_is_refused_when_the_class_cannot_be_read() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            for panics in [true, false] {
                let path = path.with_extension(if panics { "a" } else { "b" });
                let (mut w, c, retry) = on(Store::open(&path, StoreConfig::default()).unwrap());
                let r = leased(&c, results_named("Pond One"));
                let key = r.key;
                w.commit(vec![r], vec![], vec![], vec![], &retry).await;
                let mut found = claimed(key.0, "x");
                let claims = found.0.found.claims.as_mut().unwrap();
                claims.name = None;
                claims.details = Some(Box::new(lodestar_store::claims::Details {
                    canonical_title: Some("Pond One".into()),
                    ..Default::default()
                }));
                w.enrichers = crate::adult_enrich::EnrichSources {
                    kind: 2,
                    ..Default::default()
                };
                if panics {
                    crash_on(&path, "adult_now", 1);
                }
                w.ingest_claims(vec![found]).await;
                assert_eq!(left(&path, "adult_now"), 0);
                let store = w.store.as_ref().unwrap();
                let id = store.find(&key).unwrap().unwrap();
                let kept = store.torrent_claims(id).unwrap().len();
                assert_eq!(kept, usize::from(!panics));
            }
        }

        /// An enrichment match whose classifying panics is left to the
        /// backfill, and the rest of its batch counts.
        #[tokio::test]
        async fn a_match_that_panics_is_left_to_the_backfill() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            let (mut w, c, retry) = on(Store::open(&path, StoreConfig::default()).unwrap());
            let r = leased(&c, results_named("Pond One"));
            let key = r.key;
            w.commit(vec![r], vec![], vec![], vec![], &retry).await;
            let feed = SourceId::new(1).unwrap();
            let reenrich = AtomicBool::new(false);
            let mut found = claimed(key.0, "x");
            let claims = found.0.found.claims.as_mut().unwrap();
            claims.name = None;
            claims.adult = Some(lodestar_store::claims::AdultEnrichment::new("1"));
            crash_on(&path, "apply_matches", 1);
            let (engine, filter) = (w.filter.current(), w.filter.clone());
            let ctx = unverified::Ctx {
                quarantine_secs: 86_400,
                enrichers: crate::adult_enrich::EnrichSources::listed(1 << feed.get()),
                filter: Some(&filter),
                reenrich: Some(&reenrich),
                ..Default::default()
            };
            let done = unverified::ingest(
                w.store.as_mut().unwrap(),
                &engine,
                ctx,
                &[found.0, claimed([2; 20], "Garden Tour").0],
                &w.stats.unverified,
                unix_now(),
                &|_, _| {},
            );
            assert_eq!(done.unwrap().matched.len(), 1);
            assert_eq!(left(&path, "apply_matches"), 0);
            assert!(item(&w, 2));
            assert!(reenrich.load(Ordering::Acquire));
            let store = w.store.as_ref().unwrap();
            let marked = store.unenriched(0, lodestar_classify::ENRICHMENT_VERSION, 10);
            assert_eq!(marked.unwrap().len(), 1);
        }

        /// Every other step that panics hands the store back, and waits as
        /// after a store error.
        #[tokio::test]
        async fn a_step_that_panics_is_tried_again() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            let (mut w, ..) = on(Store::open(&path, StoreConfig::default()).unwrap());
            let steps = [
                "claims",
                "refile",
                "candidates",
                "backfill",
                "judge_claims",
                "claim_fill",
                "judge_pending",
                "core_rejudge",
                "change_scan",
                "age_out",
                "purge",
                "have_rebuild",
                "core_marker",
                "queue_save",
                "hold_retry",
                "cache_hold",
                "mark",
                "verify",
            ];
            for name in steps {
                crash_on(&path, name, 1);
            }
            w.ingest_claims(vec![claimed([1; 20], "Garden Tour")]).await;
            w.refile_unverified().await;
            w.refile_candidates().await;
            w.backfill().await;
            w.judge_gate_claims().await;
            w.fill_claim_sigs().await;
            w.judge_pending().await;
            assert!(!w.note_judged().await);
            w.rejudge_core().await;
            w.scan_turn().await;
            w.age_out().await;
            w.purge().await;
            w.rebuild_have().await;
            assert!(!w.save_queue(Vec::new()).await);
            let hold = |n: u8| unverified::Hold {
                hashes: vec![[n; 20]],
                rule: "CS-4a".into(),
                action: Action::Quarantine.code(),
                held: Held::Quarantine,
                sealed: None,
                evidence: Vec::new(),
                adult_hold: false,
                core: true,
                sig: None,
                listed: false,
            };
            // Neither loses its hold: both are written at a later try.
            w.hold_retry.queue([hold(8)]);
            w.retry_holds().await;
            w.hold_cache(vec![hold(9)]).await;
            assert_eq!([hold_of(&w, 8), hold_of(&w, 9)], [false, false]);
            w.retry_holds().await;
            assert_eq!([hold_of(&w, 8), hold_of(&w, 9)], [true, true]);
            w.enrichers = crate::adult_enrich::EnrichSources::listed(2);
            w.mark_rewritten(vec![1]).await;
            w.verify.on = true;
            let (retry, _rx) = mpsc::channel(4);
            w.verify(&retry).await;
            for name in &steps {
                assert_eq!(left(&path, name), 0, "{name} ran");
            }
            for backoff in [
                &w.sweep.backoff,
                &w.candidates.backoff,
                &w.backfill_backoff,
                &w.gate_claims.backoff,
                &w.claim_fill.backoff,
                &w.list_pending.backoff,
                &w.core_rejudge.backoff,
                &w.upkeep.verify,
                &w.upkeep.judged,
                &w.upkeep.age_out,
            ] {
                assert_eq!(backoff.failures, 1);
                assert!(!backoff.ready());
            }
            assert!(!item(&w, 1), "its source sends it again");
            w.ingest_claims(vec![claimed([1; 20], "Garden Tour")]).await;
            assert!(item(&w, 1));
            assert!(w.save_queue(Vec::new()).await);
        }
    }

    mod promotion {
        use super::*;
        use lodestar_classify::JunkReason;
        use lodestar_store::claims::{ClaimedFile, Claims};
        use lodestar_store::hot::Col;
        use lodestar_store::unverified::{NewUnverified, Put};

        fn sum(store: &Store, metric: u32) -> i64 {
            store
                .connection()
                .query_row(
                    "SELECT coalesce(sum(value), 0) FROM rollup_hour WHERE metric = ?1",
                    [metric],
                    |r| r.get(0),
                )
                .unwrap()
        }

        /// A store with the DHT (0) and a feed (1), and an unverified item
        /// from the feed under `key`, claiming files the torrent hasn't.
        fn with_item(key: [u8; 20]) -> (Store, i64) {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            store.register_source("dht", "1", 0).unwrap();
            let feed = store.register_source("feed", "1", 0).unwrap();
            let claims = Claims {
                name: Some("Claimed name".into()),
                files: vec![ClaimedFile {
                    path: "Other.mkv".into(),
                    size: Some(5),
                }],
                ..Claims::default()
            };
            let put = store
                .put_unverified(&[NewUnverified {
                    network: Network::Bt,
                    key: &key,
                    source: feed,
                    private_source: false,
                    claims: Some(&claims),
                    at: 100,
                }])
                .unwrap();
            let Put::New(id) = put[0] else {
                panic!("{put:?}")
            };
            (store, id)
        }

        /// WK-12: the commit records the authenticated session's worker
        /// (`Results.worker`) for a remote result it stores, whether it's
        /// inserted or promotes an unverified item under the item's id, in
        /// the store's own transaction; a built-in worker's result records
        /// nothing, so purge-by-worker reaches exactly the remote rows.
        #[tokio::test]
        async fn a_commit_records_the_remote_worker_and_never_the_local_one() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let promoted = results_named("Some Show S01E01");
            assert_eq!(promoted.worker, WorkerId(7));
            let (store, item) = with_item(promoted.key.0);
            let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
            let (retry, _rx) = mpsc::channel(4);
            let inserted = results_named("Some Show S01E02");
            let mut local = results_named("Some Show S01E03");
            local.worker = WorkerId::LOCAL;
            let keys = [promoted.key, inserted.key, local.key];
            w.commit(
                vec![
                    leased(&coordinator, promoted),
                    leased(&coordinator, inserted),
                    leased(&coordinator, local),
                ],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;
            assert_eq!(w.stats.unverified.promoted.load(Ordering::Relaxed), 1);
            let store = w.store.as_ref().unwrap();
            let ids: Vec<i64> = keys
                .iter()
                .map(|k| store.find(k).unwrap().expect("stored"))
                .collect();
            assert_eq!(ids[0], item, "promoted under the item's id");
            assert_eq!(store.torrent_worker(ids[0]).unwrap(), Some(7));
            assert_eq!(store.torrent_worker(ids[1]).unwrap(), Some(7));
            assert_eq!(store.torrent_worker(ids[2]).unwrap(), None);
            assert_eq!(store.worker_torrents(7).unwrap().torrents, 2);
        }

        /// A promoted item (stored under its own id) whose verified
        /// torrent a rule added since holds: the next commit of it deletes
        /// the row with the hold (FILTER-15).
        #[tokio::test]
        async fn a_promoted_torrent_held_later_is_deleted_with_its_hold() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let r = results_named("Big Buck Bunny");
            let key = r.key;
            let (store, id) = with_item(key.0);
            let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
            let (retry, _rx) = mpsc::channel(4);
            w.commit(
                vec![leased(&coordinator, r)],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;
            assert_eq!(w.stats.unverified.promoted.load(Ordering::Relaxed), 1);
            assert_eq!(w.store.as_ref().unwrap().find(&key).unwrap(), Some(id));
            super::drop_rule(&w.filter, "bunny");
            w.commit(
                vec![leased(&coordinator, results_named("Big Buck Bunny"))],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;
            let store = w.store.as_ref().unwrap();
            assert_eq!(store.find(&key).unwrap(), None);
            assert!(store.torrent(id).unwrap().is_none());
            assert_eq!(store.held_among(&[key.0]).unwrap(), [true]);
        }

        /// A write that fails after its promotions committed (their own
        /// transactions) accounts the promotions and keeps the rest, the
        /// counts drained for the batch included; the next try writes the
        /// rest, and the promotion is never counted twice (PIPE-03).
        #[tokio::test]
        async fn a_partial_write_keeps_what_it_did_not_write() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let gate = Arc::new(GateStats::new(0));
            let r = results();
            let key = r.key;
            let (store, id) = with_item(key.0);
            let mut w = writer(store, coordinator.clone(), gate.clone());
            let (retry, _rx) = mpsc::channel(4);
            let other = results_named("Big Buck Bunny");
            let other_key = other.key;
            // Only the batch's own write stores cohort rows: it fails, the
            // promotion before it doesn't.
            w.funnel
                .record(7200, SourceId::new(1).unwrap(), Stage::Harvested, None);
            disk_full_on(w.store.as_ref().unwrap(), "cohort_hour");
            w.commit(
                vec![leased(&coordinator, r), leased(&coordinator, other)],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;
            let promoted = || w.stats.unverified.promoted.load(Ordering::Relaxed);
            assert_eq!(promoted(), 1, "the promotion committed");
            let store = w.store.as_ref().unwrap();
            assert_eq!(store.find(&key).unwrap(), Some(id));
            assert_eq!(store.find(&other_key).unwrap(), None, "the rest failed");
            let kept = w.retained.as_ref().expect("the rest is kept");
            assert_eq!(kept.batch.committing.len(), 1);
            assert_eq!(kept.batch.committing[0].results.key, other_key);
            assert_eq!(gate.excluded(Excluded::StoreFailed), 0);
            disk_freed(w.store.as_ref().unwrap());
            w.retry_retained(&retry).await;
            assert!(w.retained.is_none());
            let store = w.store.as_ref().unwrap();
            assert!(store.find(&other_key).unwrap().is_some(), "written");
            assert_eq!(w.stats.unverified.promoted.load(Ordering::Relaxed), 1);
            assert_eq!(w.stats.stored.load(Ordering::Relaxed), 2);
            let harvested: i64 = store
                .cohorts(0, i64::MAX)
                .unwrap()
                .iter()
                .filter(|c| c.stage == Stage::Harvested as u8)
                .map(|c| c.count)
                .sum();
            assert_eq!(harvested, 1, "the cohort, once");
        }

        /// The duplicate-insert gate (plan SRC-2): the crawler (or a
        /// verification fetch) delivers the hash a source found first. It
        /// promotes the item under the item's id, never a second row; the
        /// claims move, a contradicting file list only adds the junk
        /// reason, and Insights counts it once, so deleting it later
        /// reconciles.
        #[tokio::test]
        async fn a_fetched_unverified_item_is_promoted_under_its_own_id() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let gate = Arc::new(GateStats::new(0));
            let r = results();
            let key = r.key;
            let (mut store, id) = with_item(key.0);
            // The index is already past the item's id (later torrents were
            // indexed), so `record_searchable` would never count it.
            store
                .record_searchable(id + 10, 7200, unverified::SEARCHABLE)
                .unwrap();
            assert_eq!(sum(&store, metric::NEWLY_SEARCHABLE), 0);
            let hot = Arc::new(HotColumns::new());
            let mut w = writer(store, coordinator.clone(), gate.clone());
            w.hot = Some(hot.clone());
            let published = Arc::new(std::sync::Mutex::new(Vec::new()));
            let sink = published.clone();
            w.stats
                .unverified
                .promoted_hook
                .set(move |ids| sink.lock().unwrap().extend_from_slice(ids));
            let (retry, _rx) = mpsc::channel(4);
            w.commit(
                vec![leased(&coordinator, r)],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;

            let u = &w.stats.unverified;
            assert_eq!(u.promoted.load(Ordering::Relaxed), 1);
            assert_eq!(u.mismatches.load(Ordering::Relaxed), 1);
            assert_eq!(w.stats.stored.load(Ordering::Relaxed), 1);
            assert_eq!(gate.new_verified(Origin::Network), 1);
            assert_ne!(hot.get(Col::LastSeen, id as u64), lodestar_store::NEVER);
            let store = w.store.as_mut().unwrap();
            assert_eq!(store.find(&key).unwrap(), Some(id), "the item's id");
            assert_eq!(*published.lock().unwrap(), vec![id], "published");
            assert!(store.unverified(Network::Bt, &key.0).unwrap().is_none());
            assert_eq!(store.torrent_claims(id).unwrap().len(), 1);
            // Verified metadata stands; the mismatch is a junk reason.
            let (name, junk): (String, i64) = store
                .connection()
                .query_row(
                    "SELECT name, junk_score FROM torrents WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(name, format!("{NAME}.mp4"));
            assert!(junk >= i64::from(JunkReason::ClaimMismatch.weight()));
            let data: Vec<u8> = store
                .connection()
                .query_row(
                    "SELECT data FROM torrent_parsed WHERE torrent_id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            let record = Record::decode(&data).unwrap();
            assert!(record.junk.reasons.contains(&JunkReason::ClaimMismatch));
            // Counted once as newly searchable; its deletion as removed.
            assert_eq!(sum(store, metric::NEWLY_SEARCHABLE), 1);
            store.delete_torrents(&[key.0]).unwrap();
            assert_eq!(sum(store, metric::REMOVED), 1);
            let left: i64 = store
                .connection()
                .query_row("SELECT count(*) FROM torrents", [], |r| r.get(0))
                .unwrap();
            assert_eq!(
                sum(store, metric::NEWLY_SEARCHABLE) - sum(store, metric::REMOVED),
                left
            );
            // It's in `reindex_log`, so the index replays it.
            let replay = store.reindex_after(0, 10).unwrap();
            assert!(replay.iter().any(|&(_, t)| t == id));
        }

        /// A torrent stored under the hash before the writer saw the item
        /// (a crawled row the writer couldn't merge yet): the item merges
        /// into it, and nothing is stored twice.
        #[tokio::test]
        async fn a_crawled_duplicate_merges() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let gate = Arc::new(GateStats::new(0));
            let r = results();
            let key = r.key;
            let (mut store, item) = with_item(key.0);
            let dht = SourceId::new(0).unwrap();
            let existing = store
                .write(&WriteBatch {
                    prepared: &[PreparedTorrent {
                        torrent: &r.torrent,
                        discovered_at: 0,
                        metadata_at: 0,
                        extra_flags: 0,
                        source: dht,
                        verified: true,
                    }],
                    ..WriteBatch::default()
                })
                .unwrap()
                .prepared[0]
                .id();
            assert_ne!(existing, item);
            let mut w = writer(store, coordinator.clone(), gate.clone());
            let (retry, _rx) = mpsc::channel(4);
            w.commit(
                vec![leased(&coordinator, r)],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;
            assert_eq!(w.stats.unverified.merged.load(Ordering::Relaxed), 1);
            assert_eq!(gate.excluded(Excluded::AlreadyStored), 1);
            let store = w.store.as_ref().unwrap();
            assert_eq!(store.find(&key).unwrap(), Some(existing));
            assert!(store.unverified(Network::Bt, &key.0).unwrap().is_none());
            assert_eq!(store.torrent_claims(existing).unwrap().len(), 1);
            let rows: i64 = store
                .connection()
                .query_row("SELECT count(*) FROM torrents", [], |r| r.get(0))
                .unwrap();
            assert_eq!(rows, 1);
        }

        /// The running writer stores discoveries with claims, and its sweep
        /// judges stored ones again at start.
        #[tokio::test]
        async fn the_writer_stores_claims_and_sweeps_at_start() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let (mut store, _) = with_item([0x11; 20]);
            let feed = SourceId::new(1).unwrap();
            // Stored before a rule that now drops it.
            let claims = Claims {
                name: Some("Badword film".into()),
                ..Claims::default()
            };
            store
                .put_unverified(&[NewUnverified {
                    network: Network::Bt,
                    key: &[0x22; 20],
                    source: feed,
                    private_source: false,
                    claims: Some(&claims),
                    at: 100,
                }])
                .unwrap();
            let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
            w.filter.update_engine(|e| {
                let notes = e.load_rules(&lodestar_store::RuleSet {
                    rules: vec![lodestar_store::RuleRow {
                        id: 1,
                        query: "badword".into(),
                        action: Action::Drop.code(),
                        enabled: true,
                        shadow_until: None,
                        unless_query: None,
                    }],
                    ..Default::default()
                });
                assert!(notes.is_empty());
            });
            w.sweep = unverified::Sweep::default();
            let stats = w.stats.clone();
            let (results_tx, results) = crate::stages::byte_queue(crate::stages::RESULTS_BYTES, 1);
            let (touches_tx, touches) = mpsc::channel(1);
            let (queues_tx, queues) = mpsc::channel(1);
            let (swarm_tx, swarm) = mpsc::channel(1);
            let (retry, _retry_rx) = mpsc::channel(1);
            let (finish_tx, finish) = oneshot::channel();
            let (claims_tx, claims_rx) = mpsc::channel(4);
            let found = lodestar_sources::Found::key(InfoHash([0x33; 20]), 0).with_claims(
                lodestar_sources::Claims {
                    name: Some("Plain film".into()),
                    ..Default::default()
                },
            );
            let budget = Arc::new(tokio::sync::Semaphore::new(4));
            let permit = budget.clone().acquire_owned().await.unwrap();
            claims_tx
                .send((
                    Discovery {
                        source: feed,
                        found,
                        at: 100,
                        reply: false,
                    },
                    permit,
                ))
                .await
                .unwrap();
            let run = tokio::spawn(w.run(WriterIo {
                results,
                touches,
                queues,
                retry,
                finish,
                swarm,
                claims: claims_rx,
                cache: mpsc::channel(1).1,
                stop: lodestar_sources::Shutdown::new().1,
            }));
            // The sweep runs between inputs; wait for it with a deadline.
            let deadline = Instant::now() + Duration::from_secs(10);
            while stats.unverified.sweeps.load(Ordering::Relaxed) == 0
                || stats.unverified.stored.load(Ordering::Relaxed) == 0
            {
                assert!(Instant::now() < deadline, "the sweep and the claims");
                tokio::task::yield_now().await;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop((results_tx, touches_tx, queues_tx, swarm_tx, claims_tx));
            finish_tx.send(Vec::new()).unwrap();
            let store = tokio::time::timeout(Duration::from_secs(10), run)
                .await
                .unwrap()
                .unwrap()
                .store;
            assert!(
                store
                    .unverified(Network::Bt, &[0x22; 20])
                    .unwrap()
                    .is_none()
            );
            // Your rule drops the claims and holds nothing (runner, #383).
            assert!(!store.held_among(&[[0x22; 20]]).unwrap()[0]);
            assert!(
                store
                    .unverified(Network::Bt, &[0x33; 20])
                    .unwrap()
                    .is_some()
            );
            assert!(
                store
                    .unverified(Network::Bt, &[0x11; 20])
                    .unwrap()
                    .is_some()
            );
        }

        pub(super) fn claimed(key: [u8; 20], name: &str) -> unverified::Claimed {
            let budget = Arc::new(tokio::sync::Semaphore::new(1));
            let permit = budget.try_acquire_owned().unwrap();
            let found = lodestar_sources::Found::key(InfoHash(key), 0).with_claims(
                lodestar_sources::Claims {
                    name: Some(name.into()),
                    ..Default::default()
                },
            );
            let d = Discovery {
                source: SourceId::new(1).unwrap(),
                found,
                at: 100,
                reply: false,
            };
            (d, permit)
        }

        fn drop_rule(filter: &Handle, query: &str) {
            filter.update_engine(|e| {
                let notes = e.load_rules(&lodestar_store::RuleSet {
                    rules: vec![lodestar_store::RuleRow {
                        id: 1,
                        query: query.into(),
                        action: Action::Drop.code(),
                        enabled: true,
                        shadow_until: None,
                        unless_query: None,
                    }],
                    ..Default::default()
                });
                assert!(notes.is_empty(), "{notes:?}");
            });
        }

        /// A commit judged by an engine loaded before a rule change
        /// committed stores the torrent aside, to be judged by today's
        /// filter; one judged at the store's core epoch is served.
        #[tokio::test]
        async fn a_commit_judged_before_a_rule_change_is_put_aside() {
            for current in [false, true] {
                let funnel = Arc::new(FunnelCounts::default());
                let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
                let r = results();
                let key = r.key;
                let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
                store.register_source("dht", "1", 0).unwrap();
                store
                    .add_rule("unrelatedword", Action::Hide.code(), None, None)
                    .unwrap();
                let epoch = store
                    .setting_i64(lodestar_store::CORE_EPOCH_KEY)
                    .unwrap()
                    .unwrap();
                let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
                w.filter
                    .update_engine(|e| e.core_epoch = if current { epoch } else { epoch - 1 });
                let (retry, _rx) = mpsc::channel(4);
                w.commit(
                    vec![leased(&coordinator, r)],
                    vec![],
                    vec![],
                    vec![],
                    &retry,
                )
                .await;
                let store = w.store.as_ref().unwrap();
                let id = store.find(&key).unwrap().expect("stored");
                assert_eq!(store.torrent(id).unwrap().is_some(), current, "{current}");
            }
        }

        /// Review B1: a claim holds a hash while its fetch is in flight.
        /// The verified metadata passes, but nothing is stored under the
        /// held hash.
        #[tokio::test]
        async fn a_hash_a_claim_held_after_judging_is_never_stored() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let gate = Arc::new(GateStats::new(0));
            let (store, _) = with_item([0x11; 20]);
            let mut w = writer(store, coordinator.clone(), gate.clone());
            let r = leased(&coordinator, results());
            let key = r.key;
            w.ingest_claims(vec![claimed(key.0, "Rolea Lexa clip")])
                .await;
            assert!(w.held.contains(&key.0));
            let (retry, _rx) = mpsc::channel(4);
            w.commit(vec![r], vec![], vec![], vec![], &retry).await;
            let store = w.store.as_ref().unwrap();
            assert_eq!(store.find(&key).unwrap(), None, "not stored");
            assert_eq!(gate.excluded(Excluded::Filtered), 1);
            assert_eq!(w.stats.stored.load(Ordering::Relaxed), 0);
        }

        /// Review B2: a rule added after an item was stored, before the
        /// sweep reached it, still decides at promotion. The core holds
        /// the hash and nothing is stored; your rule only drops the claims
        /// (they never override verified metadata), so the torrent is
        /// stored under a new id without them.
        #[tokio::test]
        async fn promotion_judges_the_claims_under_the_current_rules() {
            for core in [true, false] {
                let funnel = Arc::new(FunnelCounts::default());
                let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
                let r = results();
                let key = r.key;
                let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
                store.register_source("dht", "1", 0).unwrap();
                let feed = store.register_source("feed", "1", 0).unwrap();
                let claims = Claims {
                    name: Some("Badword Codez clip".into()),
                    ..Claims::default()
                };
                let put = store
                    .put_unverified(&[NewUnverified {
                        network: Network::Bt,
                        key: &key.0,
                        source: feed,
                        private_source: false,
                        claims: Some(&claims),
                        at: 100,
                    }])
                    .unwrap();
                let Put::New(item) = put[0] else { panic!() };
                let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
                if core {
                    w.filter.update(|c| {
                        let mut lists = c.lists().clone();
                        lists.codes = TermSet::of(&["codez"]);
                        c.set_lists(lists);
                    });
                } else {
                    drop_rule(&w.filter, "badword");
                }
                let (retry, _rx) = mpsc::channel(4);
                w.commit(
                    vec![leased(&coordinator, r)],
                    vec![],
                    vec![],
                    vec![],
                    &retry,
                )
                .await;
                let u = &w.stats.unverified;
                let store = w.store.as_ref().unwrap();
                assert!(store.unverified(Network::Bt, &key.0).unwrap().is_none());
                assert_eq!(u.promoted.load(Ordering::Relaxed), 0, "core {core}");
                if core {
                    assert_eq!(u.held.load(Ordering::Relaxed), 1);
                    assert!(store.held_among(&[key.0]).unwrap()[0]);
                    assert!(w.held.contains(&key.0));
                    assert_eq!(store.find(&key).unwrap(), None);
                    agrees_with_store(&w);
                } else {
                    assert_eq!(u.dropped.load(Ordering::Relaxed), 1);
                    let id = store.find(&key).unwrap().expect("stored");
                    assert_ne!(id, item, "a new id: the claims were dropped");
                    assert!(store.torrent_claims(id).unwrap().is_empty());
                    assert!(!store.held_among(&[key.0]).unwrap()[0]);
                }
            }
        }

        /// Promotion judges the verified torrent on its own metadata,
        /// apart from claims the core holds as CS-0a: the claims go, and
        /// the torrent is stored with nothing held.
        #[tokio::test]
        async fn promotion_judges_a_torrent_apart_from_its_claims() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let r = results();
            let key = r.key;
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            store.register_source("dht", "1", 0).unwrap();
            let feed = store.register_source("feed", "1", 0).unwrap();
            let claims = Claims {
                name: Some("Holiday clip".into()),
                files: (0..3_000)
                    .map(|i| lodestar_store::claims::ClaimedFile {
                        path: format!("{}{i:06}.bin", "a/".repeat(50)),
                        size: Some(1 << 20),
                    })
                    .collect(),
                ..Claims::default()
            };
            let put = store
                .put_unverified(&[NewUnverified {
                    network: Network::Bt,
                    key: &key.0,
                    source: feed,
                    private_source: false,
                    claims: Some(&claims),
                    at: 100,
                }])
                .unwrap();
            let Put::New(_) = put[0] else { panic!() };
            let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
            let held =
                crate::unverified::judge(&w.filter.current(), key.0, &claims, None, false, 0)
                    .expect("held");
            assert!(held.too_large());
            let (retry, _rx) = mpsc::channel(4);
            w.commit(
                vec![leased(&coordinator, r)],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;
            let u = &w.stats.unverified;
            let store = w.store.as_ref().unwrap();
            assert_eq!(u.held.load(Ordering::Relaxed), 0);
            assert_eq!(u.dropped.load(Ordering::Relaxed), 1);
            let id = store.find(&key).unwrap().expect("stored");
            assert!(store.torrent_claims(id).unwrap().is_empty());
            assert!(!store.held_among(&[key.0]).unwrap()[0]);
            assert!(!w.held.contains(&key.0));
        }

        /// The pre-commit marks (`2026-10-31-B-held-precommit.md`) on the
        /// three paths SRC-2 adds that hold: a claim at ingest, the refile
        /// sweep, and a promotion. Each marks its hashes before its commit,
        /// and afterwards intake refuses exactly what the store holds.
        #[tokio::test]
        async fn claim_holds_are_refused_from_before_their_commit() {
            use std::sync::atomic::AtomicUsize;
            static HOOKS: AtomicUsize = AtomicUsize::new(0);
            fn marked(store: &Store, held: &HeldSet, _: &Handle, hs: &[[u8; 20]]) {
                HOOKS.fetch_add(1, Ordering::Relaxed);
                assert!(!hs.is_empty() && held.pending_len() > 0);
                assert!(
                    store.held_among(hs).unwrap().iter().all(|h| !h),
                    "marked before C"
                );
                for h in hs {
                    assert!(held.contains(h), "pending, so refused");
                }
            }
            fn between(store: &mut Store, held: &HeldSet, _: &Handle) {
                HOOKS.fetch_add(1, Ordering::Relaxed);
                for (h, _) in store.filter_state().unwrap().held {
                    assert!(held.contains(&h), "committed, so refused");
                }
            }
            for arm in 0..3 {
                HOOKS.store(0, Ordering::Relaxed);
                let funnel = Arc::new(FunnelCounts::default());
                let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
                let r = results();
                let key = r.key.0;
                let (store, _) = with_item(key);
                let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
                w.marked = Some(marked);
                w.between = Some(between);
                let h = match arm {
                    0 => {
                        w.ingest_claims(vec![claimed([0x44; 20], "Rolea Lexa clip")])
                            .await;
                        [0x44; 20]
                    }
                    1 => {
                        // The item claims "Claimed name": the core now
                        // holds it.
                        w.filter.update(|c| {
                            let mut lists = c.lists().clone();
                            lists.codes = TermSet::of(&["claimed"]);
                            c.set_lists(lists);
                        });
                        w.sweep = unverified::Sweep::default();
                        while !w.sweep.done {
                            w.refile_unverified().await;
                        }
                        key
                    }
                    _ => {
                        w.filter.update(|c| {
                            let mut lists = c.lists().clone();
                            lists.codes = TermSet::of(&["claimed"]);
                            c.set_lists(lists);
                        });
                        let (retry, _rx) = mpsc::channel(4);
                        w.commit(
                            vec![leased(&coordinator, r)],
                            vec![],
                            vec![],
                            vec![],
                            &retry,
                        )
                        .await;
                        key
                    }
                };
                assert!(
                    HOOKS.load(Ordering::Relaxed) >= 2,
                    "arm {arm}: both hooks ran"
                );
                assert!(w.held.contains(&h), "arm {arm}: held");
                assert_eq!(w.held.pending_len(), 0, "arm {arm}: no mark left");
                agrees_with_store(&w);
            }
        }

        /// Claims already handed to the writer when the pipeline stops are
        /// judged and stored, not lost.
        #[tokio::test]
        async fn claims_waiting_at_shutdown_are_stored() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let (store, _) = with_item([0x11; 20]);
            let w = writer(store, coordinator, Arc::new(GateStats::new(0)));
            let (results_tx, results) = crate::stages::byte_queue(crate::stages::RESULTS_BYTES, 1);
            let (touches_tx, touches) = mpsc::channel(1);
            let (queues_tx, queues) = mpsc::channel(1);
            let (swarm_tx, swarm) = mpsc::channel(1);
            let (retry, _retry_rx) = mpsc::channel(1);
            let (finish_tx, finish) = oneshot::channel();
            let (claims_tx, claims) = mpsc::channel(8);
            for k in 0x50..0x54u8 {
                claims_tx
                    .send(claimed([k; 20], "Plain film"))
                    .await
                    .unwrap();
            }
            drop((results_tx, touches_tx, queues_tx, swarm_tx, claims_tx));
            finish_tx.send(Vec::new()).unwrap();
            let store = tokio::time::timeout(
                Duration::from_secs(10),
                tokio::spawn(w.run(WriterIo {
                    results,
                    touches,
                    queues,
                    retry,
                    finish,
                    swarm,
                    claims,
                    cache: mpsc::channel(1).1,
                    stop: lodestar_sources::Shutdown::new().1,
                })),
            )
            .await
            .unwrap()
            .unwrap()
            .store;
            for k in 0x50..0x54u8 {
                assert!(store.unverified(Network::Bt, &[k; 20]).unwrap().is_some());
            }
        }
    }

    // ---- SRC-13b: the crash window, and the lease-free entry ----

    fn stored_by(w: &mut Writer, name: &str, source: SourceId) -> (i64, InfoHash) {
        let r = results_named(name);
        let store = w.store.as_mut().unwrap();
        let written = store
            .write(&WriteBatch {
                prepared: &[PreparedTorrent {
                    torrent: &r.torrent,
                    discovered_at: 0,
                    metadata_at: 0,
                    extra_flags: 0,
                    source,
                    verified: true,
                }],
                ..WriteBatch::default()
            })
            .unwrap();
        (written.prepared[0].stored().unwrap(), r.key)
    }

    fn sighting(source: SourceId, key: InfoHash) -> Discovery {
        Discovery {
            source,
            found: lodestar_sources::Found::key(key, 0),
            at: unix_now(),
            reply: false,
        }
    }

    /// The #467 review's crash window: the commit that writes an always-
    /// adult source's bit marks the row for the backfill in the same
    /// transaction, so a failure before `adult_by_source` (simulated here)
    /// leaves it marked, and the backfill classifies it adult.
    #[tokio::test]
    async fn a_crash_before_the_adult_step_leaves_the_row_marked_for_the_backfill() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 1).unwrap();
        let adult = store.register_source("adult", "1", 1).unwrap();
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        w.adult = AdultSources(bit(adult));
        w.arm_adult_mark();
        let (retry, _rx) = mpsc::channel(4);
        let adult_code = Some(ContentType::Adult.code());
        let (crashed, crashed_key) = stored_by(&mut w, "Garden Tour 2022", dht);
        let (fine, fine_key) = stored_by(&mut w, "Garden Tour 2023", dht);
        let marked = |w: &Writer| {
            w.store
                .as_ref()
                .unwrap()
                .unenriched(0, lodestar_classify::ENRICHMENT_VERSION, 10)
                .unwrap()
        };
        assert!(marked(&w).is_empty());

        // The always-adult source sees one; the step after the commit fails.
        w.crash_before_adult = true;
        w.commit(
            vec![],
            vec![sighting(adult, crashed_key)],
            vec![],
            vec![],
            &retry,
        )
        .await;
        let store = w.store.as_ref().unwrap();
        assert_ne!(store.content_type(crashed).unwrap(), adult_code);
        assert_eq!(marked(&w), [crashed], "marked by the commit itself");
        // The backfill finds the mark and applies the same correction.
        w.backfill_done = false;
        w.backfill().await;
        let store = w.store.as_ref().unwrap();
        assert_eq!(store.content_type(crashed).unwrap(), adult_code);
        assert!(marked(&w).is_empty());

        // With no failure, the step after the commit classifies it at once
        // and its write clears the mark.
        w.crash_before_adult = false;
        w.commit(
            vec![],
            vec![sighting(adult, fine_key)],
            vec![],
            vec![],
            &retry,
        )
        .await;
        let store = w.store.as_ref().unwrap();
        assert_eq!(store.content_type(fine).unwrap(), adult_code);
        assert!(marked(&w).is_empty());
    }

    fn drop_rule(filter: &Handle, query: &str) {
        filter.update_engine(|e| {
            let notes = e.load_rules(&lodestar_store::RuleSet {
                rules: vec![lodestar_store::RuleRow {
                    id: 1,
                    query: query.into(),
                    action: Action::Drop.code(),
                    enabled: true,
                    shadow_until: None,
                    unless_query: None,
                }],
                ..Default::default()
            });
            assert!(notes.is_empty(), "{notes:?}");
            e.version += 1;
        });
    }

    fn cached(w: &Writer, name: &str, source: SourceId) -> crate::torrent_cache::ToCommit {
        let raw = info_named(name);
        let key = lodestar_metainfo::Info::parse(&raw).unwrap().primary_hash();
        let mut preparer = w.store.as_ref().unwrap().preparer();
        let judged =
            crate::torrent_cache::judge(&w.filter.current(), &mut preparer, key, &raw, unix_now());
        crate::torrent_cache::ToCommit {
            source,
            judged,
            claims: Default::default(),
            provenance: Default::default(),
            at: unix_now(),
            info_raw: raw,
            key,
            private_source: false,
        }
    }

    /// A cache's file admitted under rules that changed before its commit
    /// is judged again by the writer: a drop rule added since holds it.
    /// One held under rules that changed since is judged again too: with
    /// the rule gone, it's stored; with it still there, it's held.
    #[tokio::test]
    async fn the_writer_judges_a_stale_cache_file_again() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let gate = Arc::new(GateStats::new(0));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let cache = store.register_source("torrent_cache", "1", 1).unwrap();
        let mut w = writer(store, coordinator, gate.clone());
        let (retry, _rx) = mpsc::channel(4);
        let admitted = cached(&w, "Big Buck Bunny", cache);
        assert!(matches!(
            admitted.judged,
            crate::torrent_cache::Judged::Store(_)
        ));
        let key = match &admitted.judged {
            crate::torrent_cache::Judged::Store(a) => a.key,
            _ => unreachable!(),
        };
        drop_rule(&w.filter, "bunny");
        w.commit_cache(vec![admitted], &retry).await;
        let cs = &w.stats.torrent_cache;
        assert_eq!(cs.held.load(Ordering::Relaxed), 1);
        assert_eq!(cs.stored.load(Ordering::Relaxed), 0);
        let store = w.store.as_ref().unwrap();
        assert!(store.find(&key).unwrap().is_none());
        assert_eq!(store.held_among(&[key.0]).unwrap(), [true]);
        // Never the crawl's: the gate saw nothing.
        assert_eq!(gate.excluded(Excluded::Filtered), 0);

        // Held under the drop rule, then the rules change with the rule
        // still there: judged again, and held.
        let held = cached(&w, "Bunny Returns", cache);
        let held_key = match &held.judged {
            crate::torrent_cache::Judged::Held { hashes, .. } => InfoHash(hashes[0]),
            j => panic!("not held: {j:?}"),
        };
        w.filter.update_engine(|e| e.version += 1);
        w.commit_cache(vec![held], &retry).await;
        let cs = &w.stats.torrent_cache;
        assert_eq!(cs.stale.load(Ordering::Relaxed), 1);
        assert_eq!(cs.held.load(Ordering::Relaxed), 2);
        let store = w.store.as_ref().unwrap();
        assert_eq!(store.held_among(&[held_key.0]).unwrap(), [true]);

        // Held under the drop rule, then the rule goes: judged again under
        // the rules as they are now, and stored.
        let held = cached(&w, "Bunny Again", cache);
        let again_key = match &held.judged {
            crate::torrent_cache::Judged::Held { hashes, .. } => InfoHash(hashes[0]),
            j => panic!("not held: {j:?}"),
        };
        w.filter.update_engine(|e| {
            e.load_rules(&lodestar_store::RuleSet::default());
            e.version += 1;
        });
        w.commit_cache(vec![held], &retry).await;
        let cs = &w.stats.torrent_cache;
        assert_eq!(cs.stale.load(Ordering::Relaxed), 2);
        assert_eq!(cs.held.load(Ordering::Relaxed), 2);
        assert_eq!(cs.stored.load(Ordering::Relaxed), 1);
        let store = w.store.as_ref().unwrap();
        assert!(store.find(&again_key).unwrap().is_some());
        assert_eq!(store.held_among(&[again_key.0]).unwrap(), [false]);
    }

    /// A clean cache file with no item under its key is stored as a new
    /// row from the plugin's source, outside the funnel and the gate.
    #[tokio::test]
    async fn a_cache_file_is_stored_from_the_plugins_source_without_a_lease() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel.clone()));
        let gate = Arc::new(GateStats::new(0));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let cache = store.register_source("torrent_cache", "1", 1).unwrap();
        let mut w = writer(store, coordinator.clone(), gate.clone());
        let (retry, _rx) = mpsc::channel(4);
        let c = cached(&w, "Sintel 2010", cache);
        w.commit_cache(vec![c], &retry).await;
        assert_eq!(w.stats.torrent_cache.stored.load(Ordering::Relaxed), 1);
        assert_eq!(w.stats.stored.load(Ordering::Relaxed), 0);
        assert_eq!(gate.new_verified(Origin::Network), 0);
        assert!(funnel.drain().is_empty(), "nothing in the funnel");
        let store = w.store.as_ref().unwrap();
        let key = lodestar_metainfo::Info::parse(&info_named("Sintel 2010"))
            .unwrap()
            .primary_hash();
        let id = store.find(&key).unwrap().unwrap();
        let row = store.torrent(id).unwrap().unwrap();
        assert_eq!(row.sources, bit(cache));
        // Kept out of the crawl's cohorts, live and in `rollup --repair`.
        assert_ne!(row.flags & flags::IMPORTED, 0);
        assert!(w.have.contains(&key));
    }

    /// The writer's own judge applies the always-adult mask to a cache's
    /// file inside the commit: an always-adult source's item is promoted
    /// Adult before the adult step after the commit runs (here it never
    /// does, as after a crash).
    #[tokio::test]
    async fn a_cache_file_for_an_always_adult_item_is_committed_adult() {
        use lodestar_store::unverified::NewUnverified;
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let adult = store.register_source("adult", "1", 1).unwrap();
        let cache = store.register_source("torrent_cache", "1", 1).unwrap();
        let key = lodestar_metainfo::Info::parse(&info_named("Garden Tour 2022"))
            .unwrap()
            .primary_hash();
        let claims = lodestar_store::claims::Claims {
            name: Some("Clips".into()),
            ..Default::default()
        };
        store
            .put_unverified(&[NewUnverified {
                network: Network::Bt,
                key: &key.0,
                source: adult,
                private_source: false,
                claims: Some(&claims),
                at: 1,
            }])
            .unwrap();
        let item = store.unverified(Network::Bt, &key.0).unwrap().unwrap().id;
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        w.adult = AdultSources(bit(adult));
        w.arm_adult_mark();
        w.crash_before_adult = true;
        let (retry, _rx) = mpsc::channel(4);
        let c = cached(&w, "Garden Tour 2022", cache);
        w.commit_cache(vec![c], &retry).await;
        let store = w.store.as_ref().unwrap();
        assert_eq!(store.find(&key).unwrap(), Some(item));
        assert_eq!(
            store.content_type(item).unwrap(),
            Some(ContentType::Adult.code())
        );
    }

    /// An unverified item `by` found under the key of "Garden Tour 2022",
    /// claiming `claimed`: the store, its key and the item's id.
    fn found_item(claimed: Option<&str>) -> (Store, SourceId, SourceId, InfoHash, Option<i64>) {
        use lodestar_store::unverified::NewUnverified;
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let finder = store.register_source("finder", "1", 1).unwrap();
        let cache = store.register_source("torrent_cache", "1", 1).unwrap();
        let key = lodestar_metainfo::Info::parse(&info_named("Garden Tour 2022"))
            .unwrap()
            .primary_hash();
        let Some(claimed) = claimed else {
            return (store, finder, cache, key, None);
        };
        let claims = lodestar_store::claims::Claims {
            name: Some(claimed.into()),
            ..Default::default()
        };
        store
            .put_unverified(&[NewUnverified {
                network: Network::Bt,
                key: &key.0,
                source: finder,
                private_source: false,
                claims: Some(&claims),
                at: 1,
            }])
            .unwrap();
        let item = store.unverified(Network::Bt, &key.0).unwrap().unwrap().id;
        (store, finder, cache, key, Some(item))
    }

    /// `source` reports `key` again, claiming `name`, through the claims
    /// path.
    fn report(w: &mut Writer, source: SourceId, key: InfoHash, name: &str) {
        let found = lodestar_sources::Found::key(key, 0).with_claims(lodestar_sources::Claims {
            name: Some(name.into()),
            ..Default::default()
        });
        let d = Discovery {
            source,
            found,
            at: 2,
            reply: false,
        };
        let ctx = unverified::Ctx {
            adult: w.adult,
            ..Default::default()
        };
        let engine = w.filter.current();
        let stats = unverified::UnverifiedStats::default();
        let store = w.store.as_mut().unwrap();
        unverified::ingest(store, &engine, ctx, &[d], &stats, 2, &|_, _| {}).unwrap();
    }

    /// Runs the writer's re-judge of unverified items to its end.
    async fn rejudge_all(w: &mut Writer) {
        w.sweep = unverified::Sweep::default();
        for step in 0.. {
            if w.sweep.done {
                break;
            }
            assert!(step < 1000, "never finished: {:?}", w.sweep);
            w.refile_unverified().await;
        }
    }

    /// Whichever way the cache's file is stored for an item a marked source
    /// found, the stored torrent carries that source's bit.
    #[tokio::test]
    async fn a_found_items_source_carries_through_every_store_path() {
        #[derive(Debug, Clone, Copy)]
        enum Before {
            Nothing,
            RuleThenRejudge,
            RuleAtCommit,
            UnreadableThenRejudge,
            UnreadableAtCommit,
            RuleThenReport,
            RuleThenFirstReport,
        }
        let mut wrong = Vec::new();
        for before in [
            Before::Nothing,
            Before::RuleThenRejudge,
            Before::RuleAtCommit,
            Before::UnreadableThenRejudge,
            Before::UnreadableAtCommit,
            Before::RuleThenReport,
            Before::RuleThenFirstReport,
        ] {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let claimed = match before {
                Before::RuleThenFirstReport => None,
                _ => Some("Clips"),
            };
            let (store, finder, cache, key, item) = found_item(claimed);
            let item = item.unwrap_or(0);
            if let Before::UnreadableThenRejudge | Before::UnreadableAtCommit = before {
                store
                    .connection()
                    .execute(
                        "UPDATE unverified_items SET claims = x'ffffffffffffffff' WHERE id = ?1",
                        [item],
                    )
                    .unwrap();
            }
            let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
            w.adult = AdultSources(bit(finder));
            w.arm_adult_mark();
            match before {
                Before::RuleThenRejudge => {
                    drop_rule(&w.filter, "clips");
                    rejudge_all(&mut w).await;
                }
                Before::UnreadableThenRejudge => rejudge_all(&mut w).await,
                Before::RuleThenReport | Before::RuleThenFirstReport => {
                    drop_rule(&w.filter, "clips");
                    report(&mut w, finder, key, "Clips again");
                    let s = w.store.as_ref().unwrap();
                    let kept = s.unverified(Network::Bt, &key.0).unwrap();
                    assert!(
                        kept.as_ref().is_some_and(|i| i.claims.is_none()),
                        "{before:?}: kept without its claims"
                    );
                    if let Before::RuleThenReport = before {
                        assert_eq!(kept.map(|i| i.id), Some(item), "the same item");
                    }
                }
                Before::Nothing | Before::RuleAtCommit | Before::UnreadableAtCommit => {}
            }
            let (retry, _rx) = mpsc::channel(4);
            let c = cached(&w, "Garden Tour 2022", cache);
            if let Before::RuleAtCommit = before {
                drop_rule(&w.filter, "clips");
            }
            w.commit_cache(vec![c], &retry).await;
            if let Before::RuleAtCommit | Before::UnreadableAtCommit = before {
                let u = &w.stats.unverified;
                assert_eq!(u.mismatches.load(Ordering::Relaxed), 0, "{before:?}");
            }
            let id = w.store.as_ref().unwrap().find(&key).unwrap();
            // Derived again from the stored row, as a parser or rules change
            // would.
            if let Some(id) = id {
                w.store.as_mut().unwrap().mark_unenriched(&[id]).unwrap();
                w.backfill_done = false;
                for step in 0.. {
                    if w.backfill_done {
                        break;
                    }
                    assert!(step < 1000, "never finished");
                    w.backfill().await;
                }
            }
            let store = w.store.as_ref().unwrap();
            let ct = id.and_then(|id| store.content_type(id).unwrap());
            let sources = id
                .and_then(|id| store.torrent_any(id).unwrap())
                .map(|r| r.sources);
            if ct != Some(ContentType::Adult.code()) || sources.is_none_or(|s| s & bit(finder) == 0)
            {
                wrong.push(format!(
                    "{before:?}: stored {id:?}, content type {ct:?}, sources {sources:?}"
                ));
            }
            if let Before::Nothing = before {
                assert_eq!(id, Some(item), "stored under the item's id");
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("; "));
    }

    /// Claims the core holds, from a marked source, on every path:
    /// nothing is kept and the hash is held.
    #[tokio::test]
    async fn a_core_held_item_is_removed_whoever_found_it() {
        #[derive(Debug, Clone, Copy)]
        enum Path {
            Rejudge,
            Report,
            FirstReport,
        }
        for path in [Path::Rejudge, Path::Report, Path::FirstReport] {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let claimed = match path {
                Path::Rejudge => Some("rolea lexa"),
                Path::Report => Some("Clips"),
                Path::FirstReport => None,
            };
            let (store, finder, _, key, _) = found_item(claimed);
            let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
            w.adult = AdultSources(bit(finder));
            w.arm_adult_mark();
            match path {
                Path::Rejudge => rejudge_all(&mut w).await,
                Path::Report | Path::FirstReport => report(&mut w, finder, key, "rolea lexa"),
            }
            let store = w.store.as_ref().unwrap();
            assert!(
                store.unverified(Network::Bt, &key.0).unwrap().is_none(),
                "{path:?}: nothing kept"
            );
            assert_eq!(store.held_among(&[key.0]).unwrap(), [true], "{path:?}");
        }
    }

    /// A held cache file for a stored partial import removes that row in
    /// the hold's transaction; a store error is counted as the cache's.
    #[tokio::test]
    async fn a_held_cache_file_removes_a_stored_import_and_errors_are_counted() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 1).unwrap();
        let cache = store.register_source("torrent_cache", "1", 1).unwrap();
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        let (id, key) = stored_by(&mut w, "Bunny Partial", dht);
        let (retry, _rx) = mpsc::channel(4);
        drop_rule(&w.filter, "bunny");
        let held = cached(&w, "Bunny Partial", cache);
        assert!(matches!(
            held.judged,
            crate::torrent_cache::Judged::Held { .. }
        ));
        w.commit_cache(vec![held], &retry).await;
        let store = w.store.as_ref().unwrap();
        assert!(store.torrent(id).unwrap().is_none(), "removed");
        assert_eq!(store.held_among(&[key.0]).unwrap(), [true]);
        let cs = &w.stats.torrent_cache;
        assert_eq!(cs.held.load(Ordering::Relaxed), 1);

        // A store that can't be written: the cache's file is lost, counted
        // as its error and not as the gate's.
        let clean = cached(&w, "Sintel 2010", cache);
        w.store
            .as_ref()
            .unwrap()
            .connection()
            .execute_batch("PRAGMA query_only = ON")
            .unwrap();
        w.commit_cache(vec![clean], &retry).await;
        let cs = &w.stats.torrent_cache;
        assert_eq!(cs.errors.load(Ordering::Relaxed), 1);
        assert_eq!(cs.stored.load(Ordering::Relaxed), 0);
        assert_eq!(w.gate.excluded(Excluded::StoreFailed), 0);
    }

    /// The crash window on the claims path (runner's review of #479): an
    /// always-adult source's claims on a stored torrent set its bit in
    /// `put_unverified`'s transaction, which marks the row there, so a
    /// failure before `adult_by_source` (simulated) leaves it for the
    /// backfill.
    #[tokio::test]
    async fn a_crash_after_always_adult_claims_leaves_the_row_marked() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 1).unwrap();
        let adult = store.register_source("adult", "1", 1).unwrap();
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        w.adult = AdultSources(bit(adult));
        w.arm_adult_mark();
        let (id, key) = stored_by(&mut w, "Garden Tour 2024", dht);
        w.crash_before_adult = true;
        let claims = lodestar_sources::Claims {
            name: Some("Clips".into()),
            ..Default::default()
        };
        let d = Discovery {
            source: adult,
            found: lodestar_sources::Found::key(key, 0).with_claims(claims),
            at: unix_now(),
            reply: false,
        };
        w.ingest_found(vec![d], true).await;
        assert_eq!(w.stats.unverified.on_torrent.load(Ordering::Relaxed), 1);
        let adult_code = Some(ContentType::Adult.code());
        let unenriched = |w: &Writer| {
            w.store
                .as_ref()
                .unwrap()
                .unenriched(0, lodestar_classify::ENRICHMENT_VERSION, 10)
                .unwrap()
        };
        assert_ne!(
            w.store.as_ref().unwrap().content_type(id).unwrap(),
            adult_code
        );
        assert_eq!(unenriched(&w), [id], "marked by the claims' transaction");
        w.backfill_done = false;
        w.backfill().await;
        assert_eq!(
            w.store.as_ref().unwrap().content_type(id).unwrap(),
            adult_code
        );
        assert!(unenriched(&w).is_empty());
    }

    /// A cache's file is stored as private when whether a private source has
    /// stored its key since can't be told.
    #[tokio::test]
    async fn a_cache_file_is_private_when_the_mark_cannot_be_read() {
        use crate::caught::tests::{crash_after, left};
        for panics in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            let coordinator = Arc::new(Coordinator::new(1, 600, Arc::default()));
            let mut store = Store::open(&path, StoreConfig::default()).unwrap();
            let cache = store.register_source("torrent_cache", "1", 1).unwrap();
            let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
            let (retry, _rx) = mpsc::channel(4);
            let c = cached(&w, "Sintel 2011", cache);
            if panics {
                // Read when it's judged, then again at the write.
                crash_after(&path, "stored_private", 1);
            }
            w.commit_cache(vec![c], &retry).await;
            assert_eq!(left(&path, "stored_private"), 0);
            let store = w.store.as_ref().unwrap();
            let key = results_named("Sintel 2011").key;
            let id = store.find(&key).unwrap().unwrap();
            let row = store.torrent_any(id).unwrap().unwrap();
            assert_eq!(row.flags & flags::PRIVATE_SOURCE != 0, panics);
        }
    }

    /// A key a private source stored after the cache's lookup stays
    /// private: the commit reads the store's mark, never the lookup's.
    #[tokio::test]
    async fn a_cache_file_never_clears_a_private_mark_set_since_its_lookup() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let feed = store.register_source("private_feed", "1", 1).unwrap();
        let cache = store.register_source("torrent_cache", "1", 1).unwrap();
        let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
        let (retry, _rx) = mpsc::channel(4);
        let mut c = cached(&w, "Sintel 2011", cache);
        // A file with the fields outside its info dict, so its claims are
        // stored too (runner's delta review of #479): they mustn't make it
        // public either.
        c.claims.trackers = vec!["udp://tracker.example:1337/announce".into()];
        c.claims.description = Some("Encoded by someone".into());
        c.provenance.published_at = Some(1_600_000_000);
        // Stored by a private source after the lookup, before the commit.
        let r = results_named("Sintel 2011");
        let id = w
            .store
            .as_mut()
            .unwrap()
            .write(&WriteBatch {
                prepared: &[PreparedTorrent {
                    torrent: &r.torrent,
                    discovered_at: 0,
                    metadata_at: 0,
                    extra_flags: flags::PRIVATE_SOURCE,
                    source: feed,
                    verified: true,
                }],
                ..WriteBatch::default()
            })
            .unwrap()
            .prepared[0]
            .stored()
            .unwrap();
        w.commit_cache(vec![c], &retry).await;
        assert_eq!(w.stats.torrent_cache.existing.load(Ordering::Relaxed), 1);
        let row = w.store.as_ref().unwrap().torrent(id).unwrap().unwrap();
        assert_ne!(row.flags & flags::PRIVATE_SOURCE, 0, "still private");
        assert_ne!(row.sources & bit(cache), 0);
        // The claims were stored, as a private source's are.
        assert_eq!(w.stats.unverified.on_torrent.load(Ordering::Relaxed), 1);
        let claims = w.store.as_ref().unwrap().torrent_claims(id).unwrap();
        let mine = claims.iter().find(|c| c.source == cache).expect("claims");
        assert!(mine.private_source);
    }

    // -----------------------------------------------------------------
    // SP-3 (RP-4): flooding, counted and judged at commit.

    /// An engine with every pack on and every rule applied, SP-3
    /// included, as on a fresh store.
    fn sp3_engine() -> Engine {
        use lodestar_filter::packs::manifest::Manifest;
        use lodestar_filter::packs::upgrade::{self, PackVersions, Rows};
        let mut e = engine();
        e.packs = lodestar_filter::PackSwitches::all();
        let record = upgrade::current_record(&Manifest::builtin()).encode();
        let rows = Rows {
            applied: [Some(Ok(record.clone())), Some(Ok(record))],
            marker: Some(Ok("1".into())),
        };
        e.pack_versions = PackVersions::resolve(&Manifest::builtin(), &rows);
        assert!(e.pack_versions.state(lodestar_filter::PackRule::Sp3).plain);
        // SP-3's fixtures share one payload (`results_named`), so once one
        // is demoted the rest are its clones: SP-4 is off here and has
        // tests of its own ([`sp4_writer`]).
        e.packs.rules_off.insert(lodestar_filter::PackRule::Sp4);
        e
    }

    /// The `n`th near-duplicate: episode, quality and group differ.
    fn episode(n: usize) -> String {
        let q = ["720p", "1080p", "480p"][n % 3];
        format!("Example Show S01E{:02} {q} HDTV x264-G{n}", n % 90 + 1)
    }

    fn committing(r: Results, source: SourceId) -> Committing {
        Committing::new(
            r,
            Lease {
                holder: WorkerId::LOCAL,
                token: Token(0),
                cohort: 0,
                source,
                sources: bit(source),
                strategy: 0,
                discovered_at: 0,
                finder: None,
            },
            true,
        )
    }

    /// A torrent quarantined at commit keeps its payload's signature in
    /// its hold when the payload is specific, so confirming the hold can
    /// add it to the floor; one that isn't specific keeps none.
    #[test]
    fn a_quarantine_keeps_a_specific_payloads_signature() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let held = |mut r: Results, sizes: Option<&[u64]>| {
            if let Some(sizes) = sizes {
                r.files = sizes
                    .iter()
                    .enumerate()
                    .map(|(i, &s)| lodestar_classify::FileInfo::new(vec![format!("f{i}.bin")], s))
                    .collect();
            }
            let mut c = committing(
                Results {
                    worker: WorkerId::LOCAL,
                    ..r
                },
                dht,
            );
            c.verdict = Some(Decision {
                rule: RuleRef::Core(CoreRule::Cs3a),
                action: Action::Quarantine,
                evidence: Vec::new(),
            });
            c.sealed = Some(b"sealed".to_vec());
            c
        };
        let specific = held(results_named("Synthetic Large Payload"), None);
        // A remote worker's result: its file list wasn't verified here.
        let mut remote = held(results_named("Synthetic Remote Payload"), None);
        remote.results.worker = WorkerId(9);
        let small = held(
            results_named("Synthetic Small Payload"),
            Some(&[1_000, 2_000]),
        );
        let want = lodestar_filter::payload_sig(&specific.results.files).unwrap();
        assert!(want.specific);
        let (a, b, far) = (
            specific.results.key.0,
            small.results.key.0,
            remote.results.key.0,
        );
        let e = engine();
        let stats = UnverifiedStats::default();
        let promo = Promo {
            engine: &e,
            lists_epoch: 0,
            core_epoch: 0,
            ctx: unverified::Ctx::default(),
            stats: &stats,
            mark: &|_: &Store, _: &[[u8; 20]]| {},
        };
        transaction(
            &mut store,
            &[specific, small, remote],
            &[],
            &[],
            &[],
            &[],
            &Rows::default(),
            &[],
            0,
            100,
            100 + 86_400,
            None,
            None,
            &[false, false, false],
            &promo,
        )
        .unwrap();
        assert_eq!(store.count().unwrap(), 0);
        let sig = |h: [u8; 20]| -> Option<i64> {
            store
                .connection()
                .query_row(
                    "SELECT sig FROM quarantine WHERE hash = ?1",
                    [&h[..]],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(sig(a), Some(want.sig as i64));
        assert_eq!(sig(b), None);
        assert_eq!(sig(far), None);
        assert_eq!(store.confirm_cs(&a, 0, 200).unwrap().sigs, [want.sig]);
        assert!(store.confirm_cs(&far, 0, 200).unwrap().sigs.is_empty());
    }

    /// A hold at commit says whether a source's listing was read: only for
    /// an import that a remote worker completed, as once it's stored. The
    /// retry of a failed commit says the same.
    #[test]
    fn a_hold_at_commit_marks_only_an_import_a_worker_completed() {
        for action in [Action::Drop, Action::Quarantine] {
            for (n, (refetch, remote)) in
                [(false, false), (false, true), (true, false), (true, true)]
                    .into_iter()
                    .enumerate()
            {
                let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
                let dht = store.register_source("dht", "1", 0).unwrap();
                let mut r = results_named(&format!("Synthetic Mark {n}"));
                r.worker = if remote { WorkerId(9) } else { WorkerId::LOCAL };
                if remote {
                    r.torrent.flags |= flags::REMOTE_UNVERIFIED;
                }
                let mut c = committing(r, dht);
                if refetch {
                    c.lease.cohort = crate::REFETCH_COHORT;
                }
                c.verdict = Some(Decision {
                    rule: RuleRef::Core(CoreRule::Cs3a),
                    action,
                    evidence: Vec::new(),
                });
                let (key, want) = (c.results.key.0, refetch && remote);
                let batch = [c];
                assert_eq!(commit_holds(&batch, &[])[0].listed, want, "{n}: the retry");
                let (e, stats) = (engine(), UnverifiedStats::default());
                let promo = Promo {
                    engine: &e,
                    lists_epoch: 0,
                    core_epoch: 0,
                    ctx: unverified::Ctx::default(),
                    stats: &stats,
                    mark: &|_: &Store, _: &[[u8; 20]]| {},
                };
                transaction(
                    &mut store,
                    &batch,
                    &[],
                    &[],
                    &[],
                    &[],
                    &Rows::default(),
                    &[],
                    0,
                    100,
                    100 + 86_400,
                    None,
                    None,
                    &[false],
                    &promo,
                )
                .unwrap();
                let listed = match action {
                    Action::Drop => store.tombstone_row(&key).unwrap().unwrap().listed,
                    _ => store.quarantine_row(&key).unwrap().unwrap().listed,
                };
                assert_eq!(listed, Some(want), "{n}");
            }
        }
    }

    /// The holds of a commit that failed are written again with the
    /// signature the commit would have kept.
    #[test]
    fn holds_written_again_keep_their_signature() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let local = Results {
            worker: WorkerId::LOCAL,
            ..results_named("Synthetic Retry Payload")
        };
        let mut c = committing(local, dht);
        c.verdict = Some(Decision {
            rule: RuleRef::Core(CoreRule::Cs3a),
            action: Action::Quarantine,
            evidence: Vec::new(),
        });
        let want = lodestar_filter::payload_sig(&c.results.files).unwrap();
        let key = c.results.key.0;
        let holds = commit_holds(&[c], &[]);
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].sig.map(|p| p.sig), Some(want.sig));
        assert!(!holds[0].listed, "the torrent's own metadata");
        // As the retry writes each hold.
        let h = &holds[0];
        store
            .write(&WriteBatch {
                filtered: &[h.filtered(100, 86_400)],
                hold_sigs: &hold_sig(h),
                ..WriteBatch::default()
            })
            .unwrap();
        assert_eq!(store.confirm_cs(&key, 0, 200).unwrap().sigs, [want.sig]);
    }

    /// A remote worker's quarantine over a torrent this node stored and
    /// verified keeps no signature; nor does a hold retried after a failed
    /// write that brought none (a torrent cache's).
    #[test]
    fn a_hold_without_its_own_verified_list_takes_none_from_whats_stored() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let e = engine();
        let stats = UnverifiedStats::default();
        let promo = Promo {
            engine: &e,
            lists_epoch: 0,
            core_epoch: 0,
            ctx: unverified::Ctx::default(),
            stats: &stats,
            mark: &|_: &Store, _: &[[u8; 20]]| {},
        };
        let commit = |store: &mut Store, c: Committing| {
            transaction(
                store,
                &[c],
                &[],
                &[],
                &[],
                &[],
                &Rows::default(),
                &[],
                0,
                100,
                100 + 86_400,
                None,
                None,
                &[false],
                &promo,
            )
            .unwrap();
        };
        // Stored and verified here.
        let local = Results {
            worker: WorkerId::LOCAL,
            ..results_named("Synthetic Stored Payload")
        };
        let key = local.key.0;
        commit(&mut store, committing(local, dht));
        assert_eq!(store.count().unwrap(), 1);
        // The same key from a remote worker, quarantined.
        let mut remote = committing(
            Results {
                worker: WorkerId(9),
                ..results_named("Synthetic Stored Payload")
            },
            dht,
        );
        remote.verdict = Some(Decision {
            rule: RuleRef::Core(CoreRule::Cs3a),
            action: Action::Quarantine,
            evidence: Vec::new(),
        });
        remote.sealed = Some(b"sealed".to_vec());
        commit(&mut store, remote);
        let sig = |store: &Store, h: [u8; 20]| -> Option<i64> {
            store
                .connection()
                .query_row(
                    "SELECT sig FROM quarantine WHERE hash = ?1",
                    [&h[..]],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(store.count().unwrap(), 0);
        let held =
            |store: &Store, h: [u8; 20]| store.quarantined(10).unwrap().iter().any(|q| q.hash == h);
        assert!(held(&store, key));
        assert_eq!(sig(&store, key), None);
        assert!(store.confirm_cs(&key, 0, 200).unwrap().sigs.is_empty());

        // A retried hold that brought none, over another stored torrent.
        let other = Results {
            worker: WorkerId::LOCAL,
            ..results_named("Synthetic Cached Payload")
        };
        let k2 = other.key.0;
        commit(&mut store, committing(other, dht));
        let h = unverified::Hold {
            hashes: vec![k2],
            rule: "CS-3a".into(),
            action: Action::Quarantine.code(),
            held: Held::Quarantine,
            sealed: None,
            evidence: Vec::new(),
            adult_hold: false,
            core: true,
            sig: None,
            listed: false,
        };
        store
            .write(&WriteBatch {
                filtered: &[h.filtered(100, 86_400)],
                hold_sigs: &hold_sig(&h),
                ..WriteBatch::default()
            })
            .unwrap();
        assert!(held(&store, k2));
        assert_eq!(sig(&store, k2), None);
    }

    /// A verified torrent held at promotion only because its unverified
    /// item's claims are held keeps no signature: the hold isn't one its
    /// own name and files earned.
    #[test]
    fn a_promotion_held_for_its_claims_keeps_no_signature() {
        use lodestar_store::claims::Claims;
        use lodestar_store::unverified::{Network, NewUnverified};
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let feed = store.register_source("feed", "1", 0).unwrap();
        let r = Results {
            worker: WorkerId::LOCAL,
            ..results_named("Synthetic Clean Name")
        };
        let key = r.key.0;
        let claims = Claims {
            name: Some("Synthetic codex Claim".into()),
            ..Claims::default()
        };
        store
            .put_unverified(&[NewUnverified {
                network: Network::Bt,
                key: &key,
                source: feed,
                private_source: false,
                claims: Some(&claims),
                at: 1,
            }])
            .unwrap();
        let e = engine();
        let stats = UnverifiedStats::default();
        let promo = Promo {
            engine: &e,
            lists_epoch: 0,
            core_epoch: 0,
            ctx: unverified::Ctx::default(),
            stats: &stats,
            mark: &|_: &Store, _: &[[u8; 20]]| {},
        };
        transaction(
            &mut store,
            &[committing(r, dht)],
            &[],
            &[],
            &[],
            &[],
            &Rows::default(),
            &[],
            0,
            100,
            100 + 86_400,
            None,
            None,
            &[false],
            &promo,
        )
        .unwrap();
        assert_eq!(store.count().unwrap(), 0);
        let held: Option<i64> = store
            .connection()
            .query_row(
                "SELECT sig FROM quarantine WHERE hash = ?1",
                [&key[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(held, None);
        assert!(store.confirm_cs(&key, 0, 200).unwrap().sigs.is_empty());
    }

    /// The SP-3 decision each of `cs` gets, committed one by one.
    fn sp3_of(
        store: &Store,
        e: &Engine,
        flood: &mut Flooding,
        cs: Vec<Committing>,
    ) -> Vec<Option<Action>> {
        cs.into_iter()
            .map(|c| {
                let have = Have::new(1024);
                let mut out = judge(
                    store,
                    e,
                    AdultSources::default(),
                    None,
                    flood,
                    &have,
                    vec![c],
                );
                let c = out.pop().unwrap();
                c.verdict
                    .filter(|d| d.rule == RuleRef::Pack(lodestar_filter::PackRule::Sp3))
                    .map(|d| d.action)
            })
            .collect()
    }

    /// A feed's finds count against the feed; the DHT's never do; a
    /// publisher its claims name counts on its own, whichever source.
    #[test]
    fn sp3_counts_at_commit_per_publisher_else_per_non_dht_source() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let feed = store.register_source("feed", "1", 0).unwrap();
        let other = store.register_source("other", "1", 0).unwrap();
        let e = sp3_engine();
        let mut flood = Flooding {
            claims_from: bit(feed) | bit(other),
            per_source: bit(feed) | bit(other),
            clock: Some(10_000),
            ..Default::default()
        };
        let batch = |source, n: usize| -> Vec<Committing> {
            (0..n)
                .map(|i| committing(results_named(&episode(i)), source))
                .collect()
        };
        // The DHT: never.
        let got = sp3_of(&store, &e, &mut flood, batch(dht, 120));
        assert!(got.iter().all(Option::is_none));
        // A feed with no publisher: flagged from the 20th, demoted from
        // the 100th.
        let got = sp3_of(&store, &e, &mut flood, batch(feed, 120));
        assert!(got[..19].iter().all(Option::is_none), "{got:?}");
        assert!(got[19..99].iter().all(|a| *a == Some(Action::Flag)));
        assert!(got[99..].iter().all(|a| *a == Some(Action::Demote)));
        // Another source, its own count.
        let got = sp3_of(&store, &e, &mut flood, batch(other, 19));
        assert!(got.iter().all(Option::is_none));
        // A cache's publisher counts against the publisher, not the
        // source: the same source's 20th with another publisher passes.
        let named = |p: &str, n: usize| -> Vec<Committing> {
            (0..n)
                .map(|i| {
                    // A cache's lease-free file, naming its publisher.
                    let mut c = committing(results_named(&episode(i)), other);
                    c.leased = false;
                    c.publisher = Some(p.into());
                    c
                })
                .collect()
        };
        let got = sp3_of(&store, &e, &mut flood, named("uploader", 20));
        assert_eq!(got[19], Some(Action::Flag));
        // A cache's file naming no publisher counts against no one, even
        // from a source that counts.
        let cache: Vec<Committing> = (0..120)
            .map(|i| {
                let mut c = committing(results_named(&episode(i)), feed);
                c.leased = false;
                c
            })
            .collect();
        let before = flood.map.len();
        assert!(
            sp3_of(&store, &e, &mut flood, cache)
                .iter()
                .all(Option::is_none)
        );
        assert_eq!(flood.map.len(), before);
        assert_eq!(
            sp3_of(&store, &e, &mut flood, named("someone", 1)),
            [None],
            "another publisher"
        );
        // An hour on (the injected clock): forgotten.
        flood.clock = Some(10_000 + lodestar_filter::flood::WINDOW_SECS);
        assert_eq!(sp3_of(&store, &e, &mut flood, batch(feed, 1)), [None]);
    }

    /// A fetched torrent whose unverified item holds a feed's claims
    /// counts against the publisher those claims name.
    #[test]
    fn sp3_reads_the_publisher_from_the_unverified_item() {
        use lodestar_store::unverified::NewUnverified;
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let feed = store.register_source("feed", "1", 0).unwrap();
        let e = sp3_engine();
        let mut flood = Flooding {
            claims_from: bit(feed),
            per_source: bit(feed),
            clock: Some(10_000),
            ..Default::default()
        };
        let claims = lodestar_store::claims::Claims {
            name: Some("x".into()),
            publisher: Some("uploader".into()),
            ..Default::default()
        };
        let rs: Vec<Results> = (0..25).map(|i| results_named(&episode(i))).collect();
        let items: Vec<NewUnverified<'_>> = rs
            .iter()
            .map(|r| NewUnverified {
                network: Network::Bt,
                key: &r.key.0,
                source: feed,
                private_source: false,
                claims: Some(&claims),
                at: 0,
            })
            .collect();
        store.put_unverified(&items).unwrap();
        let cs = rs.into_iter().map(|r| committing(r, feed)).collect();
        let got = sp3_of(&store, &e, &mut flood, cs);
        assert!(got[..19].iter().all(Option::is_none));
        assert!(got[19..].iter().all(|a| *a == Some(Action::Flag)));
        // Counted against the publisher, not the feed.
        let sig = lodestar_filter::flood::signature("Example Show").unwrap();
        use lodestar_filter::flood::Origin;
        assert_eq!(
            flood
                .map
                .count(Origin::Publisher(feed.get(), "uploader"), sig, 10_000),
            25
        );
        assert_eq!(flood.map.count(Origin::Source(feed.get()), sig, 10_000), 0);
    }

    /// A non-live source's claim without a note is never read, so it
    /// never counts (runner, #495); the same items found by a live feed
    /// too are read and count against the publisher.
    #[test]
    fn sp3_reads_a_non_live_claim_only_with_a_live_feed() {
        use lodestar_filter::flood::Origin;
        use lodestar_store::unverified::NewUnverified;
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let feed = store.register_source("feed", "1", 0).unwrap();
        let scrape = store.register_source("full_scrape", "1", 0).unwrap();
        let e = sp3_engine();
        let flooding = || Flooding {
            claims_from: bit(feed) | bit(scrape),
            per_source: bit(feed),
            clock: Some(10_000),
            ..Default::default()
        };
        let claims = lodestar_store::claims::Claims {
            name: Some("x".into()),
            publisher: Some("uploader".into()),
            ..Default::default()
        };
        let rs: Vec<Results> = (0..25).map(|i| results_named(&episode(i))).collect();
        let items: Vec<NewUnverified<'_>> = rs
            .iter()
            .map(|r| NewUnverified {
                network: Network::Bt,
                key: &r.key.0,
                source: scrape,
                private_source: false,
                claims: Some(&claims),
                at: 0,
            })
            .collect();
        store.put_unverified(&items).unwrap();
        let sig = lodestar_filter::flood::signature("Example Show").unwrap();
        let commits = |live: bool| -> Vec<Committing> {
            (0..25)
                .map(|i| {
                    let mut c = committing(results_named(&episode(i)), scrape);
                    // Only the full scrape saw it (`results_named` names
                    // source 0, the feed, here).
                    c.results.sources = bit(scrape);
                    if live {
                        c.lease.sources |= bit(feed);
                    }
                    c
                })
                .collect()
        };
        // Found by the full scrape alone, with no note: never read.
        let mut flood = flooding();
        let got = sp3_of(&store, &e, &mut flood, commits(false));
        assert!(got.iter().all(Option::is_none), "{got:?}");
        assert_eq!(
            flood
                .map
                .count(Origin::Publisher(scrape.get(), "uploader"), sig, 10_000),
            0
        );
        assert!(flood.map.is_empty());
        // A live feed among the finders: the item is read and counts.
        let mut flood = flooding();
        let got = sp3_of(&store, &e, &mut flood, commits(true));
        assert!(got[..19].iter().all(Option::is_none));
        assert!(
            got[19..].iter().all(|a| *a == Some(Action::Flag)),
            "{got:?}"
        );
        assert_eq!(
            flood
                .map
                .count(Origin::Publisher(scrape.get(), "uploader"), sig, 10_000),
            25
        );
    }

    /// Only finds of torrents not stored yet count: a key already stored
    /// (a refetch, a cache's file offered again) is the same name, not a
    /// new one.
    #[test]
    fn sp3_counts_a_stored_key_once() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let feed = store.register_source("feed", "1", 0).unwrap();
        let mut flood = Flooding {
            claims_from: bit(feed),
            per_source: bit(feed),
            clock: Some(10_000),
            ..Default::default()
        };
        let have = Have::new(1024);
        let r = results_named(&episode(0));
        have.insert(&r.key);
        for _ in 0..30 {
            let c = committing(results_named(&episode(0)), feed);
            assert_eq!(flood.count(&store, &have, &c, &|| false, 10_000), None);
        }
        assert!(flood.map.is_empty());
    }

    /// Which sources count (runner, #495): a live feed with or without a
    /// publisher; any other source but the DHT and enrichment only with
    /// one; the DHT and enrichment never.
    #[test]
    fn sp3_counts_only_live_feeds_per_source() {
        use lodestar_sources::Kind;
        let m = |id: &'static str, kinds: &'static [Kind]| lodestar_sources::Manifest {
            id,
            name: "m",
            version: "1",
            kinds,
            networks: &[],
            endpoints: &[],
            risk: lodestar_sources::Risk::Low,
            consent: lodestar_sources::Consent::None,
            default_priority: lodestar_sources::Priority::Normal,
            enabled_by_default: false,
            always_adult: false,
            finds_private: false,
        };
        let id = |n| SourceId::new(n).unwrap();
        let nyaa = m("nyaa", &[Kind::Discovery]);
        let sukebei = m("sukebei", &[Kind::Discovery]);
        let scrape = m("full_scrape", &[Kind::Discovery]);
        let clients = m("download_clients", &[Kind::Discovery]);
        let import = m("bitmagnet", &[Kind::Importer]);
        let enrich = m("tpdb", &[Kind::Enrichment]);
        let f = Flooding::for_sources([
            (id(0), &crate::dht::MANIFEST),
            (id(1), &nyaa),
            (id(2), &sukebei),
            (id(3), &scrape),
            (id(4), &clients),
            (id(5), &import),
            (id(7), &enrich),
        ]);
        assert_eq!(f.per_source, (1 << 1) | (1 << 2), "the live feeds");
        assert_eq!(
            f.claims_from,
            (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5),
            "with a publisher: all but the DHT and enrichment"
        );
        // A claim counts against its publisher, or (a live feed's) its
        // source; enrichment's and the DHT's are never noted.
        let mut f = f;
        let claim = |source, publisher: Option<&str>, n: u8| Discovery {
            source,
            found: lodestar_sources::Found::key(InfoHash([n; 20]), 0).with_claims(
                lodestar_sources::claims::Claims {
                    name: Some("x".into()),
                    publisher: publisher.map(str::to_owned),
                    ..Default::default()
                },
            ),
            at: 0,
            reply: false,
        };
        let have = Have::new(1024);
        f.note_claims(
            &[
                claim(id(7), Some("studio"), 1),
                claim(id(0), Some("x"), 2),
                claim(id(3), None, 3),
                claim(id(3), Some("up"), 4),
                claim(id(1), None, 5),
            ],
            &have,
        );
        assert_eq!(f.notes.by_key.len(), 2, "{:?}", f.notes.by_key);
        assert!(f.notes.by_key.contains_key(&[4; 20]));
        assert_eq!(f.notes.by_key.get(&[5; 20]), Some(&Who::Source(id(1))));
        // A key already stored is never noted.
        have.insert(&InfoHash([6; 20]));
        f.note_claims(&[claim(id(1), None, 6)], &have);
        assert!(!f.notes.by_key.contains_key(&[6; 20]));
    }

    /// A full scrape's backlog of one series, with no publisher named, is
    /// never flagged or demoted: only live feeds count per source.
    #[test]
    fn sp3_never_holds_a_full_scrape_backlog() {
        use lodestar_sources::Kind;
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let scrape = store.register_source("full_scrape", "1", 0).unwrap();
        let manifest = lodestar_sources::Manifest {
            id: "full_scrape",
            name: "Full scrape",
            version: "1",
            kinds: &[Kind::Discovery],
            networks: &[],
            endpoints: &[],
            risk: lodestar_sources::Risk::Low,
            consent: lodestar_sources::Consent::None,
            default_priority: lodestar_sources::Priority::Normal,
            enabled_by_default: false,
            always_adult: false,
            finds_private: false,
        };
        let mut flood = Flooding::for_sources([(scrape, &manifest)]);
        flood.clock = Some(10_000);
        let e = sp3_engine();
        let cs = (0..200)
            .map(|i| committing(results_named(&episode(i)), scrape))
            .collect();
        assert!(
            sp3_of(&store, &e, &mut flood, cs)
                .iter()
                .all(Option::is_none)
        );
        assert!(flood.map.is_empty());
    }

    /// The same publisher name on two sources is two publishers.
    #[test]
    fn sp3_keys_a_publisher_by_its_source() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = store.register_source("a", "1", 0).unwrap();
        let b = store.register_source("b", "1", 0).unwrap();
        let e = sp3_engine();
        let mut flood = Flooding {
            claims_from: bit(a) | bit(b),
            clock: Some(10_000),
            ..Default::default()
        };
        let named = |source, n: usize| -> Vec<Committing> {
            (0..n)
                .map(|i| {
                    let mut c = committing(results_named(&episode(i)), source);
                    c.leased = false;
                    c.publisher = Some("P".into());
                    c
                })
                .collect()
        };
        assert!(
            sp3_of(&store, &e, &mut flood, named(a, 19))
                .iter()
                .all(Option::is_none)
        );
        assert!(
            sp3_of(&store, &e, &mut flood, named(b, 19))
                .iter()
                .all(Option::is_none)
        );
        assert_eq!(
            sp3_of(&store, &e, &mut flood, named(a, 1)),
            [Some(Action::Flag)]
        );
    }

    /// With SP-3 off, a flood is still counted, so switching it on finds
    /// the rate as it is, but nothing is judged again.
    #[test]
    fn sp3_off_counts_without_judging() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let feed = store.register_source("feed", "1", 0).unwrap();
        // Each name is also a site advert, which SP-1 demotes whether or
        // not SP-3 is on. The prepared verdict, trusted as is, is empty,
        // so SP-1's decision shows only when the commit is judged again.
        let mut e = sp3_engine();
        let name = |i| format!("www.example-site.com - {}", episode(i));
        let judged_again =
            |e: &Engine, flood: &mut Flooding| -> usize {
                let have = Have::new(1024);
                (0..30)
                    .map(|i| {
                        let mut r = results_named(&name(i));
                        r.worker = WorkerId::LOCAL;
                        r.version = e.version;
                        r.verdict = Verdict::default();
                        let c = committing(r, feed);
                        let mut out = judge(
                            &store,
                            e,
                            AdultSources::default(),
                            None,
                            flood,
                            &have,
                            vec![c],
                        );
                        let c = out.pop().unwrap();
                        usize::from(c.verdict.is_some_and(|d| {
                            d.rule == RuleRef::Pack(lodestar_filter::PackRule::Sp1)
                        }))
                    })
                    .sum()
            };
        let flooding = || Flooding {
            claims_from: bit(feed),
            per_source: bit(feed),
            clock: Some(10_000),
            ..Default::default()
        };
        // On: the 20th to 30th are judged again (SP-1's demote outweighs
        // SP-3's flag).
        assert_eq!(judged_again(&e, &mut flooding()), 11);
        // Off: counted all the same, never judged again.
        e.packs.rules_off.insert(lodestar_filter::PackRule::Sp3);
        let mut off = flooding();
        assert_eq!(judged_again(&e, &mut off), 0);
        let title = results_named(&name(0)).class.title.release.title;
        let sig = lodestar_filter::flood::signature(&title).unwrap();
        assert_eq!(
            off.map.count(
                lodestar_filter::flood::Origin::Source(feed.get()),
                sig,
                10_000
            ),
            30
        );
    }

    /// A CSX-5 entry in shadow mode is logged once after the second
    /// judgment, with the action of the decision that stands.
    #[test]
    fn sp3_logs_a_shadow_override_once() {
        use lodestar_filter::packs::manifest::Manifest;
        use lodestar_filter::packs::overrides::PackOverride;
        use lodestar_filter::packs::upgrade;
        use lodestar_filter::{Match, Override, Strength};
        // SP-1 overridden to flag: the first verdict is SP-1's flag, the
        // flooded one SP-3's demote, so the two shadow entries differ.
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        upgrade::ensure_seeded(&mut s, &Manifest::builtin(), 0).unwrap();
        let row = PackOverride {
            base: 1,
            action: Action::Flag,
            unless: None,
        }
        .encode();
        s.set_pack_override("SP-1", Some(&row)).unwrap();
        let mut e = engine();
        assert!(e.load_rules(&s.rule_set().unwrap()).is_empty());
        e.packs = lodestar_filter::PackSwitches::all();
        e.overrides.push(Override {
            id: 3,
            what: Match::Keyword("example".into()),
            strength: Strength::Override,
            scope: None,
            expires_at: None,
            shadow_until: Some(i64::MAX),
        });
        let feed = s.register_source("feed", "1", 0).unwrap();
        let mut flood = Flooding {
            claims_from: bit(feed),
            per_source: bit(feed),
            clock: Some(10_000),
            ..Default::default()
        };
        let have = Have::new(1024);
        let mut last = None;
        for i in 0..DEMOTE_N {
            let name = format!("www.example-site.com - {}", episode(i));
            let c = committing(results_named(&name), feed);
            let mut out = judge(
                &s,
                &e,
                AdultSources::default(),
                None,
                &mut flood,
                &have,
                vec![c],
            );
            last = out.pop();
        }
        let c = last.unwrap();
        let d = c.verdict.expect("decided");
        assert_eq!(
            (d.rule, d.action),
            (
                RuleRef::Pack(lodestar_filter::PackRule::Sp3),
                Action::Demote
            )
        );
        let overrides: Vec<_> = c
            .shadow
            .iter()
            .filter(|x| x.rule == RuleRef::Override(3))
            .collect();
        assert_eq!(overrides.len(), 1, "{:?}", c.shadow);
        assert_eq!(overrides[0].action, Action::Demote);
    }

    const DEMOTE_N: usize = lodestar_filter::flood::DEMOTE_AT as usize;

    /// Claims the writer stored this start name their publisher without
    /// a store read; a find of another key isn't counted against them.
    #[test]
    fn sp3_notes_the_claims_the_writer_stores() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let feed = store.register_source("feed", "1", 0).unwrap();
        let e = sp3_engine();
        let mut flood = Flooding {
            claims_from: bit(feed),
            per_source: bit(feed),
            clock: Some(10_000),
            ..Default::default()
        };
        let rs: Vec<Results> = (0..20).map(|i| results_named(&episode(i))).collect();
        let found = |source, publisher: Option<&str>| -> Vec<Discovery> {
            rs.iter()
                .map(|r| Discovery {
                    source,
                    found: lodestar_sources::Found::key(r.key, 0).with_claims(
                        lodestar_sources::claims::Claims {
                            publisher: publisher.map(str::to_owned),
                            ..Default::default()
                        },
                    ),
                    at: 0,
                    reply: false,
                })
                .collect()
        };
        // The DHT's are never noted.
        flood.note_claims(&found(dht, Some("x")), &Have::new(1024));
        assert!(flood.notes.by_key.is_empty());
        flood.note_claims(&found(feed, Some("uploader")), &Have::new(1024));
        // A store with an unverified item (here another key's), so the
        // commit looks; the note answers without reading.
        use lodestar_store::unverified::NewUnverified;
        let claims = lodestar_store::claims::Claims {
            name: Some("x".into()),
            ..Default::default()
        };
        store
            .put_unverified(&[NewUnverified {
                network: Network::Bt,
                key: &[9; 20],
                source: feed,
                private_source: false,
                claims: Some(&claims),
                at: 0,
            }])
            .unwrap();
        let cs = rs.into_iter().map(|r| committing(r, feed)).collect();
        let got = sp3_of(&store, &e, &mut flood, cs);
        assert_eq!(got[19], Some(Action::Flag));
        let sig = lodestar_filter::flood::signature("Example Show").unwrap();
        use lodestar_filter::flood::Origin;
        assert_eq!(
            flood
                .map
                .count(Origin::Publisher(feed.get(), "uploader"), sig, 10_000),
            20
        );
        assert_eq!(flood.map.count(Origin::Source(feed.get()), sig, 10_000), 0);
        // Bounded.
        for i in 0..ClaimNotes::CAP as u32 + 10 {
            let mut k = [0; 20];
            k[..4].copy_from_slice(&i.to_le_bytes());
            flood.notes.insert(k, Who::Source(feed));
        }
        assert_eq!(flood.notes.by_key.len(), ClaimNotes::CAP);
        assert_eq!(flood.notes.order.len(), ClaimNotes::CAP);
    }

    // -----------------------------------------------------------------
    // SP-4 (RP-5): clones of hidden spam, judged and added at commit.

    /// A keyword-stuffed name SP-2 hides.
    fn stuffed() -> String {
        "free movie download ".repeat(20).trim_end().to_owned()
    }

    /// A writer whose engine has every pack on and every rule applied.
    fn sp4_writer() -> (Writer, Arc<Coordinator>) {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
        let mut e = sp3_engine();
        e.packs.rules_off.remove(&lodestar_filter::PackRule::Sp4);
        w.filter = Arc::new(Handle::new(e));
        (w, coordinator)
    }

    /// `name`'s stored flags and the rules its filter hits name.
    fn stored_as(w: &Writer, name: &str) -> (i64, Vec<String>) {
        let s = w.store.as_ref().unwrap();
        let key = results_named(name).key;
        let id = s.find(&key).unwrap().expect("stored");
        let hits = s
            .filter_hits(0)
            .unwrap()
            .into_iter()
            .filter(|h| h.hash == key.0)
            .map(|h| h.rule)
            .collect();
        (s.torrent(id).unwrap().unwrap().flags, hits)
    }

    fn sig_rows(w: &Writer) -> Vec<lodestar_store::RawSetting> {
        w.store
            .as_ref()
            .unwrap()
            .settings_with_prefix_raw(lodestar_filter::spam_sigs::PREFIX)
            .unwrap()
    }

    /// An original SP-2 hides and its clone (another name, the same
    /// files) in one batch: the clone is hidden by SP-4, and the batch
    /// writes one row of the set. With SP-4 off a clone passes, and the
    /// original's signature is still added.
    #[tokio::test]
    async fn sp4_hides_a_clone_later_in_the_same_batch() {
        let (mut w, coordinator) = sp4_writer();
        let (retry, _rx) = mpsc::channel(4);
        let batch = vec![
            leased(&coordinator, results_named(&stuffed())),
            leased(&coordinator, results_named("Holiday Video 2024")),
        ];
        w.commit(batch, vec![], vec![], vec![], &retry).await;
        let (flags, hits) = stored_as(&w, &stuffed());
        assert!(flags & flags::HIDDEN != 0 && hits == ["SP-2"], "{hits:?}");
        assert_eq!(flags & flags::MARKS_KEPT, 0, "SP-2's mark is judged again");
        let (flags, hits) = stored_as(&w, "Holiday Video 2024");
        assert!(flags & flags::HIDDEN != 0 && hits == ["SP-4"], "{hits:?}");
        assert_ne!(flags & flags::MARKS_KEPT, 0, "SP-4's mark is kept");
        assert_eq!(w.filter.current().spam_sigs.len(), 1, "the clone adds none");
        assert_eq!(sig_rows(&w).len(), 1, "one row");
        // A later clone, with SP-4 off: it passes.
        w.filter
            .update_engine(|e| e.packs.rules_off.insert(lodestar_filter::PackRule::Sp4));
        let later = leased(&coordinator, results_named("Garden Video 2024"));
        w.commit(vec![later], vec![], vec![], vec![], &retry).await;
        let (flags, hits) = stored_as(&w, "Garden Video 2024");
        assert!(flags & flags::HIDDEN == 0 && hits.is_empty(), "{hits:?}");
        // An original hidden while SP-4 is off is still added, and the
        // write is one row again.
        let before = sig_rows(&w);
        let other = format!("{} again", stuffed());
        let mut r = results_named(&other);
        r.files[0].size += 1;
        r.torrent.size += 1;
        w.commit(
            vec![leased(&coordinator, r)],
            vec![],
            vec![],
            vec![],
            &retry,
        )
        .await;
        assert_eq!(w.filter.current().spam_sigs.len(), 2);
        let after = sig_rows(&w);
        assert_eq!(after.len(), 1);
        assert_ne!(after, before);
    }

    /// The writer finds an original by either of a torrent's payload
    /// signatures.
    #[tokio::test]
    async fn sp4_finds_a_clone_by_either_signature() {
        let (mut w, coordinator) = sp4_writer();
        let (retry, _rx) = mpsc::channel(4);
        let mut later = results_named("Holiday Video 2024");
        let mut more = lodestar_classify::FileInfo::new(vec!["more.mp4".into()], 70 << 20);
        more.claims_padding = true;
        later.files.push(more);
        assert_ne!(
            lodestar_filter::payload_sig(&later.files),
            lodestar_filter::payload_sig_by_flags(&later.files)
        );
        let batch = vec![
            leased(&coordinator, results_named(&stuffed())),
            leased(&coordinator, later),
        ];
        w.commit(batch, vec![], vec![], vec![], &retry).await;
        let (flags, hits) = stored_as(&w, "Holiday Video 2024");
        assert!(flags & flags::HIDDEN != 0 && hits == ["SP-4"], "{hits:?}");
    }

    /// Only stored torrents' hides feed the set: claims (unverified items,
    /// the torrent cache's lookups and enrichment's matches among them)
    /// are judged apart from the commit and never add a signature.
    #[tokio::test]
    async fn sp4_is_never_fed_by_claims() {
        let (mut w, _) = sp4_writer();
        let budget = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = budget.try_acquire_owned().unwrap();
        let found = lodestar_sources::Found::key(InfoHash([0x42; 20]), 0).with_claims(
            lodestar_sources::Claims {
                name: Some(stuffed()),
                size: Some(900 << 20),
                ..Default::default()
            },
        );
        let d = Discovery {
            source: SourceId::new(1).unwrap(),
            found,
            at: 100,
            reply: false,
        };
        w.ingest_claims(vec![(d, permit)]).await;
        assert!(w.filter.current().spam_sigs.is_empty());
        assert!(sig_rows(&w).is_empty());
    }

    /// SP-4's added cost per commit in the writer (RP-5, the same 5% gate
    /// as SP-3's): a crawl commit while the set is empty, the lookup with
    /// the set at its cap, and a hide's add and one-row write. Run:
    /// `cargo test --release -p lodestar-pipeline --lib sp4_writer_cost --
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn sp4_writer_cost() {
        use lodestar_filter::spam_sigs::{CAP, Original, usable};
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        const N: usize = 10_240;
        // Torrents of three files, sizes of their own.
        let rs: Vec<Results> = (0..N)
            .map(|i| {
                let mut r = results_named(&format!("Crawled Title {i} 1080p"));
                r.files[0].size += i as u64;
                for k in 0..2u64 {
                    let mut f = r.files[0].clone();
                    f.path = vec![format!("extra{k}.nfo")];
                    f.size = 4_001 + k + i as u64;
                    r.files.push(f);
                }
                r
            })
            .collect();
        let t = Instant::now();
        for batch in rs.chunks(256) {
            let pts: Vec<PreparedTorrent<'_>> = batch
                .iter()
                .map(|r| PreparedTorrent {
                    torrent: &r.torrent,
                    discovered_at: 0,
                    metadata_at: 0,
                    extra_flags: 0,
                    source: dht,
                    verified: true,
                })
                .collect();
            store
                .write(&WriteBatch {
                    prepared: &pts,
                    ..WriteBatch::default()
                })
                .unwrap();
        }
        let insert = t.elapsed().as_nanos() as f64 / N as f64;
        let e = sp3_engine();
        let sigs = &e.spam_sigs;
        // The writer's step, as `judge` runs it.
        let step = |r: &Results| {
            if !sigs.is_empty() {
                let own = usable(lodestar_filter::payload_sig(&r.files));
                std::hint::black_box(sigs.clone_of(own, &r.files));
            }
        };
        let time = |f: &dyn Fn(&Results)| {
            let t = Instant::now();
            for r in &rs {
                f(r);
            }
            t.elapsed().as_nanos() as f64 / N as f64
        };
        let empty_ns = time(&step);
        let hid = Original {
            rule: lodestar_filter::PackRule::Sp2,
            action: Action::Hide,
        };
        for i in 0..CAP as u64 {
            sigs.add(
                lodestar_filter::payload_sig(&[lodestar_classify::FileInfo::new(
                    vec!["x".into()],
                    (2 << 40) + i,
                )])
                .unwrap()
                .sig,
                hid,
            );
        }
        sigs.flush(&mut store).unwrap();
        let full_ns = time(&step);
        // Hides: their adds, and their batch's one-row write, 8 hides a
        // batch.
        let t = Instant::now();
        let mut flushes = 0;
        for (i, r) in rs.iter().enumerate().take(2_048) {
            if let Some(s) = usable(lodestar_filter::payload_sig(&r.files)) {
                sigs.add(s, hid);
            }
            if i % 8 == 7 {
                sigs.flush(&mut store).unwrap();
                flushes += 1;
            }
        }
        let batch_ns = t.elapsed().as_nanos() as f64 / f64::from(flushes);
        // A flood of one payload (each hide adds it again) after a release
        // left a removal in the open row: compaction stays within a row.
        let old = usable(lodestar_filter::payload_sig(&rs[0].files)).unwrap();
        sigs.release(&mut store, &[old], None).unwrap();
        let flood = usable(lodestar_filter::payload_sig(&rs[1].files)).unwrap();
        let t = Instant::now();
        for i in 0..2_048 {
            sigs.add(flood, hid);
            if i % 8 == 7 {
                sigs.flush(&mut store).unwrap();
            }
        }
        let flood_ns = t.elapsed().as_nanos() as f64 / 256.0;
        println!(
            "per insert: {:.2} µs; SP-4: a crawl commit with the set empty {:.3} µs ({:.2}%), \
             with the set at its cap {:.2} µs ({:.1}%); a batch with hides: {:.1} µs for their \
             adds and its one row, {:.2} µs a commit of a 256-commit batch ({:.1}%); a flood \
             of one payload after a release, {:.1} µs a batch",
            insert / 1000.0,
            empty_ns / 1000.0,
            100.0 * empty_ns / insert,
            full_ns / 1000.0,
            100.0 * full_ns / insert,
            batch_ns / 1000.0,
            batch_ns / 256.0 / 1000.0,
            100.0 * batch_ns / 256.0 / insert,
            flood_ns / 1000.0,
        );
        assert!(
            flood_ns < 4.0 * batch_ns,
            "a flood after a release: within a row"
        );
        assert!(empty_ns <= 0.05 * insert, "a crawl commit, the set empty");
    }

    /// SP-3's added cost per insert in the writer, measured apart from
    /// the engine's budget (RP-4 gate: at most 5% of the writer's
    /// per-insert cost). Run: `cargo test --release -p lodestar-pipeline
    /// --lib sp3_writer_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn sp3_writer_cost() {
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let feed = store.register_source("feed", "1", 0).unwrap();
        let scrape = store.register_source("full_scrape", "1", 0).unwrap();
        let e = sp3_engine();
        const N: usize = 10_240;
        let mut cs: Vec<Committing> = (0..N)
            .map(|i| {
                // A dozen titles in turn, fewer than a source's signature
                // slots: their counts reach the levels.
                let name = format!("Crawled Title {} 1080p", i % 12);
                committing(results_named(&name), dht)
            })
            .collect();
        // The insert SP-3 is added to: batches of 256.
        let t = Instant::now();
        for batch in cs.chunks(256) {
            let pts: Vec<PreparedTorrent<'_>> = batch
                .iter()
                .map(|c| PreparedTorrent {
                    torrent: &c.results.torrent,
                    discovered_at: 0,
                    metadata_at: 0,
                    extra_flags: 0,
                    source: dht,
                    verified: true,
                })
                .collect();
            store
                .write(&WriteBatch {
                    prepared: &pts,
                    ..WriteBatch::default()
                })
                .unwrap();
        }
        let insert = t.elapsed().as_nanos() as f64 / N as f64;
        // A feed's find promotes the unverified item its claims made: the
        // item is read and its claims judged again (`promote`), on top of
        // the insert.
        let claims: Vec<lodestar_store::claims::Claims> = cs
            .iter()
            .map(|c| lodestar_store::claims::Claims {
                name: Some(c.results.torrent.name.clone()),
                size: Some(900 << 20),
                ..Default::default()
            })
            .collect();
        // Under keys of their own: the store refuses an item for a key
        // it holds a torrent under.
        let other = |k: [u8; 20]| {
            let mut k = k;
            k[0] ^= 0xff;
            k
        };
        let keys: Vec<[u8; 20]> = cs.iter().map(|c| other(c.results.key.0)).collect();
        let items: Vec<lodestar_store::unverified::NewUnverified<'_>> = keys
            .iter()
            .zip(&claims)
            .map(|(key, claims)| lodestar_store::unverified::NewUnverified {
                network: Network::Bt,
                key,
                source: feed,
                private_source: false,
                claims: Some(claims),
                at: 0,
            })
            .collect();
        store.put_unverified(&items).unwrap();
        let t = Instant::now();
        for key in &keys {
            let item = store.unverified(Network::Bt, key).unwrap().unwrap();
            std::hint::black_box(unverified::judge(
                &e,
                *key,
                item.claims.as_ref().unwrap(),
                None,
                false,
                10_000,
            ));
        }
        let promotion = t.elapsed().as_nanos() as f64 / N as f64;
        let have = Have::new(1024);
        // `noted`: the feed's claims came through this start's writer.
        let mut time = |source: SourceId, publisher: Option<&str>, noted: bool| {
            let mut flood = Flooding {
                claims_from: bit(feed) | bit(scrape),
                per_source: bit(feed),
                clock: Some(10_000),
                ..Default::default()
            };
            if noted {
                let found: Vec<Discovery> = cs
                    .iter()
                    .map(|c| Discovery {
                        source: feed,
                        found: lodestar_sources::Found::key(c.results.key, 0).with_claims(
                            lodestar_sources::claims::Claims {
                                name: Some("claimed".into()),
                                ..Default::default()
                            },
                        ),
                        at: 0,
                        reply: false,
                    })
                    .collect();
                flood.note_claims(&found, &Have::new(1024));
            }
            for c in &mut cs {
                c.lease.source = source;
                c.lease.sources = bit(source);
                c.publisher = publisher.map(str::to_owned);
                // A publisher on the commit itself is a cache's file's.
                c.leased = publisher.is_none();
            }
            let t = Instant::now();
            let mut levels = 0;
            for c in &cs {
                levels += usize::from(flood.count(&store, &have, c, &|| true, 10_000).is_some());
            }
            (t.elapsed().as_nanos() as f64 / N as f64, levels)
        };
        let (dht_ns, dht_levels) = time(dht, None, false);
        let (feed_ns, feed_levels) = time(feed, None, false);
        let (noted_ns, noted_levels) = time(feed, None, true);
        let (pub_ns, _) = time(feed, Some("uploader"), false);
        // A non-live source's claimed find (a full scrape's), with no note:
        // no store read (runner, #495).
        let (scrape_ns, scrape_levels) = time(scrape, None, false);
        assert_eq!(scrape_levels, 0);
        assert_eq!(noted_levels, feed_levels);
        assert_eq!(dht_levels, 0);
        assert!(feed_levels > 0);
        // A flooded commit's second judgment, as the writer makes it.
        let flooded: Vec<&Results> = cs.iter().take(2_000).map(|c| &c.results).collect();
        let t = Instant::now();
        for r in &flooded {
            std::hint::black_box(judge_at_commit(
                &e,
                r,
                0,
                AtCommit {
                    flood: Some(lodestar_filter::flood::Level::Flag),
                    clone_of: None,
                    also_clone_of: None,
                },
                false,
                10_000,
            ));
        }
        let rejudge_ns = t.elapsed().as_nanos() as f64 / flooded.len() as f64;
        // The same commit with text that isn't ASCII: with no other view
        // (UTF-8 recorded), with GBK recorded (one view), and with none
        // recorded (a view per candidate encoding).
        let gbk = TextEncoding::for_label(b"gbk").unwrap();
        let mut legacy_ns = Vec::new();
        for legacy in [Some(TextEncoding::UTF8.id()), Some(gbk.id()), None] {
            let texts: Vec<Results> = (0..flooded.len())
                .map(|i| {
                    let name = format!("Crawled Title {} 1080p Caf\u{e9} 第一集", i % 12);
                    let mut r = results_named(&name);
                    r.torrent.legacy_enc = legacy;
                    r
                })
                .collect();
            let t = Instant::now();
            for r in &texts {
                std::hint::black_box(judge_at_commit(
                    &e,
                    r,
                    0,
                    AtCommit {
                        flood: Some(lodestar_filter::flood::Level::Flag),
                        clone_of: None,
                        also_clone_of: None,
                    },
                    false,
                    10_000,
                ));
            }
            legacy_ns.push(t.elapsed().as_nanos() as f64 / texts.len() as f64);
        }
        println!(
            "a flooded commit's second judgment with text that isn't ASCII: {:.2} µs with no \
             other view, {:.2} µs with GBK recorded, {:.2} µs with none recorded",
            legacy_ns[0] / 1000.0,
            legacy_ns[1] / 1000.0,
            legacy_ns[2] / 1000.0,
        );
        let promoted = insert + promotion;
        println!(
            "per insert: {:.2} µs (a feed's promoted find: {:.2} µs); SP-3: DHT find {:.3} µs \
             ({:.2}% of an insert), feed find {:.2} µs ({:.1}% of its commit; {:.2} µs, {:.1}%, \
             when its claims came this start), named publisher {:.2} µs ({:.1}%), a full \
             scrape's claimed find {:.3} µs ({:.2}% of an insert); a flooded commit's second \
             judgment {:.2} µs; \
             {feed_levels} of {N} feed finds reached a level",
            insert / 1000.0,
            promoted / 1000.0,
            dht_ns / 1000.0,
            100.0 * dht_ns / insert,
            feed_ns / 1000.0,
            100.0 * feed_ns / promoted,
            noted_ns / 1000.0,
            100.0 * noted_ns / promoted,
            pub_ns / 1000.0,
            100.0 * pub_ns / promoted,
            scrape_ns / 1000.0,
            100.0 * scrape_ns / insert,
            rejudge_ns / 1000.0,
        );
        assert!(dht_ns <= 0.05 * insert, "the crawl's commits");
        assert!(noted_ns <= 0.05 * promoted, "a feed's commits");
        assert!(scrape_ns <= 0.05 * insert, "a full scrape's commits");
    }

    /// FILTER-15: a held commit over a torrent already stored deletes it
    /// with its hold, in the commit's own transaction, however the hold
    /// was decided; a commit that fails keeps its holds and writes them
    /// again until they're written.
    mod held_over_stored {
        use super::*;

        fn parts() -> (Writer, Arc<Coordinator>, mpsc::Sender<Discovery>) {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
            let (retry, rx) = mpsc::channel(64);
            std::mem::forget(rx);
            (w, coordinator, retry)
        }

        async fn commit(
            w: &mut Writer,
            c: &Coordinator,
            r: Results,
            retry: &mpsc::Sender<Discovery>,
        ) {
            w.commit(vec![leased(c, r)], vec![], vec![], vec![], retry)
                .await;
        }

        fn find(w: &Writer, key: InfoHash) -> Option<i64> {
            w.store.as_ref().unwrap().find(&key).unwrap()
        }

        /// The torrent is gone and its hash held, as one write left them.
        fn held_not_stored(w: &Writer, key: InfoHash, id: i64) {
            let store = w.store.as_ref().unwrap();
            assert_eq!(store.find(&key).unwrap(), None, "not found");
            assert!(store.torrent(id).unwrap().is_none(), "not stored");
            assert_eq!(store.held_among(&[key.0]).unwrap(), [true], "held");
            assert!(w.held.contains(&key.0), "refused by intake");
        }

        fn rule(filter: &Handle, query: &str, action: Action) {
            filter.update_engine(|e| {
                let notes = e.load_rules(&lodestar_store::RuleSet {
                    rules: vec![lodestar_store::RuleRow {
                        id: 1,
                        query: query.into(),
                        action: action.code(),
                        enabled: true,
                        shadow_until: None,
                        unless_query: None,
                    }],
                    ..Default::default()
                });
                assert!(notes.is_empty(), "{notes:?}");
                e.version += 1;
            });
        }

        /// A remote worker's result judged again at commit under a drop
        /// or quarantine rule added since the torrent was stored.
        #[tokio::test]
        async fn a_rule_added_since_deletes_the_stored_torrent() {
            for action in [Action::Drop, Action::Quarantine] {
                let (mut w, c, retry) = parts();
                let r = results_named("Big Buck Bunny");
                let key = r.key;
                commit(&mut w, &c, r, &retry).await;
                let id = find(&w, key).expect("stored");
                rule(&w.filter, "bunny", action);
                commit(&mut w, &c, results_named("Big Buck Bunny"), &retry).await;
                held_not_stored(&w, key, id);
                let store = w.store.as_ref().unwrap();
                let quarantined = store.quarantine_rule(&key.0).unwrap().is_some();
                assert_eq!(quarantined, action == Action::Quarantine, "{action:?}");
            }
        }

        /// The built-in worker's verdict, kept at commit: a torrent too
        /// large to judge is held under CS-0a and the stored row goes.
        #[tokio::test]
        async fn a_local_verdict_too_large_to_judge_deletes_the_stored_torrent() {
            let (mut w, c, retry) = parts();
            let r = results_named("Some Show");
            let key = r.key;
            commit(&mut w, &c, r, &retry).await;
            let id = find(&w, key).expect("stored");
            let engine = w.filter.current();
            let mut r = results_named("Some Show");
            r.worker = WorkerId::LOCAL;
            r.version = engine.version;
            r.verdict = Verdict {
                decision: Some(engine.unjudgeable()),
                shadow: Vec::new(),
            };
            commit(&mut w, &c, r, &retry).await;
            held_not_stored(&w, key, id);
            let store = w.store.as_ref().unwrap();
            assert_eq!(
                store.quarantine_rule(&key.0).unwrap().as_deref(),
                Some("CS-0a")
            );
        }

        /// A refetch of an import's partial file list whose verified
        /// metadata the core holds: the partial row is deleted with the
        /// hold, not upgraded or left stored.
        #[tokio::test]
        async fn a_refetch_the_core_holds_deletes_the_partial_row() {
            let (mut w, c, retry) = parts();
            let raw = info_named("rolea lexa");
            let info = Info::parse(&raw).unwrap();
            let id = w
                .store
                .as_mut()
                .unwrap()
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: None,
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: flags::FILES_PARTIAL | flags::IMPORTED,
                    source: SourceId::new(0).unwrap(),
                }])
                .unwrap()[0]
                .id();
            let mut r = results_named("rolea lexa");
            let key = r.key;
            assert_eq!(w.store.as_ref().unwrap().partial_hashes(10).unwrap(), [key]);
            r.token = c.restore(
                r.worker,
                r.key,
                lodestar_cluster::RestoredLease {
                    cohort: crate::REFETCH_COHORT,
                    source: SourceId::new(1).unwrap(),
                    sources: 0b10,
                    strategy: crate::strategy::REFETCH,
                    discovered_at: 3600,
                },
                0,
            );
            w.commit(vec![r], vec![], vec![], vec![], &retry).await;
            held_not_stored(&w, key, id);
            assert!(
                w.store
                    .as_ref()
                    .unwrap()
                    .partial_hashes(10)
                    .unwrap()
                    .is_empty()
            );
        }

        /// A torrent stored before an always-adult source found it: judged
        /// again as adult at commit, held by the Adult-only core, and the
        /// stored row goes.
        #[tokio::test]
        async fn a_newly_adult_torrent_is_deleted_with_its_hold() {
            let (mut w, c, retry) = parts();
            commit(&mut w, &c, results(), &retry).await;
            let key = results().key;
            let id = find(&w, key).expect("stored: not adult yet");
            // The lease's source (1) is now always-adult.
            w.adult = AdultSources(0b10);
            commit(&mut w, &c, results(), &retry).await;
            held_not_stored(&w, key, id);
        }

        /// A cache's file judged again at commit under a rule added since,
        /// over a torrent already stored.
        #[tokio::test]
        async fn a_cache_file_held_at_commit_deletes_the_stored_torrent() {
            let (mut w, _c, retry) = parts();
            let cache = w
                .store
                .as_mut()
                .unwrap()
                .register_source("torrent_cache", "1", 1)
                .unwrap();
            let first = cached(&w, "Big Buck Bunny", cache);
            let key = first.key;
            w.commit_cache(vec![first], &retry).await;
            let id = find(&w, key).expect("stored");
            let again = cached(&w, "Big Buck Bunny", cache);
            rule(&w.filter, "bunny", Action::Drop);
            w.commit_cache(vec![again], &retry).await;
            held_not_stored(&w, key, id);
        }

        /// A hold written after a result was judged, which the writer's
        /// own set doesn't know of: the write reads it in its transaction
        /// and the result is blocked, never stored.
        #[tokio::test]
        async fn a_hash_held_after_judging_is_never_stored() {
            let (mut w, c, retry) = parts();
            let r = results_named("Big Buck Bunny");
            let key = r.key;
            w.store
                .as_ref()
                .unwrap()
                .connection()
                .execute(
                    "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'U-1', 1)",
                    [&key.0[..]],
                )
                .unwrap();
            assert!(!w.held.contains(&key.0), "the writer's set doesn't know");
            commit(&mut w, &c, r, &retry).await;
            assert_eq!(find(&w, key), None);
            assert_eq!(w.stats.stored.load(Ordering::Relaxed), 0);
            assert_eq!(w.stats.blocked.load(Ordering::Relaxed), 1);
        }

        /// A result whose hash is paired with a held one is blocked at
        /// commit, and intake's set refuses its hash from then on.
        #[tokio::test]
        async fn a_result_paired_with_a_held_hash_is_refused_after() {
            let (mut w, c, retry) = parts();
            let r = results_named("Big Buck Bunny");
            let key = r.key;
            let partner = [0x7e; 20];
            let conn = w.store.as_ref().unwrap().connection();
            conn.execute(
                "INSERT INTO swarm_pair_keys (k, sealed)
                 VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))",
                [&key.0[..], &partner[..]],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'U-1', 1)",
                [&partner[..]],
            )
            .unwrap();
            assert!(!w.held.contains(&key.0));
            commit(&mut w, &c, r, &retry).await;
            assert_eq!(find(&w, key), None);
            assert_eq!(w.stats.blocked.load(Ordering::Relaxed), 1);
            assert!(w.held.contains(&key.0), "intake's set holds its hash");
        }

        /// One batch with two results for the same key, one held at commit:
        /// the other is stored, then deleted with the hold in the same
        /// transaction, so it's counted blocked, never stored, and the
        /// have-filter never learns the key.
        #[tokio::test]
        async fn a_row_the_batch_stores_and_its_hold_deletes_is_blocked() {
            let (mut w, c, retry) = parts();
            let cache = w
                .store
                .as_mut()
                .unwrap()
                .register_source("torrent_cache", "1", 1)
                .unwrap();
            let admitted = match cached(&w, "Big Buck Bunny", cache).judged {
                crate::torrent_cache::Judged::Store(a) => *a,
                j => panic!("not admitted: {j:?}"),
            };
            let key = admitted.key;
            let from_cache = Committing::lease_free(admitted, cache, unix_now(), false);
            let engine = w.filter.current();
            let mut r = results_named("Big Buck Bunny");
            assert_eq!(r.key, key);
            r.worker = WorkerId::LOCAL;
            r.version = engine.version;
            r.verdict = Verdict {
                decision: Some(engine.unjudgeable()),
                shadow: Vec::new(),
            };
            let r = leased(&c, r);
            w.commit_all(
                vec![r],
                vec![from_cache],
                vec![],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;
            assert_eq!(find(&w, key), None);
            assert!(!w.have.contains(&key), "the have-filter never learnt it");
            let cs = &w.stats.torrent_cache;
            assert_eq!(cs.stored.load(Ordering::Relaxed), 0);
            assert_eq!(cs.held.load(Ordering::Relaxed), 1, "the cache's, blocked");
            assert_eq!(w.stats.stored.load(Ordering::Relaxed), 0);
            // The leased result's own hold: CS-0a quarantines.
            assert_eq!(w.stats.quarantined.load(Ordering::Relaxed), 1);
        }

        /// A hold waiting for hashes {1, 2}, then a newer hold under another
        /// rule for {2} only: both are written, so hash 1 keeps the first
        /// hold's rule, whatever the second's strength.
        async fn first_rule_kept(first: (Held, &str, bool), second: (Held, &str, bool)) {
            let (mut w, _c, _retry) = parts();
            let hold = |hashes: &[u8], (held, rule, core): (Held, &str, bool)| unverified::Hold {
                hashes: hashes.iter().map(|&h| [h; 20]).collect(),
                rule: rule.into(),
                action: if held == Held::Tombstone {
                    Action::Drop.code()
                } else {
                    Action::Quarantine.code()
                },
                held,
                sealed: None,
                evidence: Vec::new(),
                adult_hold: false,
                core,
                sig: None,
                listed: false,
            };
            w.hold_retry.queue([hold(&[1, 2], first)]);
            for _ in 0..3 {
                w.hold_retry.queue([hold(&[2], second)]);
            }
            assert_eq!(w.hold_retry.holds.len(), 2, "side by side, once each");
            w.retry_holds().await;
            assert!(w.hold_retry.holds.is_empty());
            let table = match first.0 {
                Held::Tombstone => "tombstones",
                Held::Quarantine => "quarantine",
            };
            let rule: String = w
                .store
                .as_ref()
                .unwrap()
                .connection()
                .query_row(
                    &format!("SELECT rule FROM {table} WHERE hash = ?1"),
                    [&[1u8; 20][..]],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(rule, first.1, "{first:?} then {second:?}");
        }

        /// Holds are never merged across rules: a waiting hold's other
        /// hashes keep its own rule, so none is weakened. A floor or core
        /// tombstone under a newer quarantine, a kept quarantine under a
        /// newer core one, a floor tombstone under a newer pattern one, and
        /// one pattern rule under another.
        #[tokio::test]
        async fn a_newer_hold_never_takes_over_a_waiting_holds_other_hashes() {
            let (t, q) = (Held::Tombstone, Held::Quarantine);
            first_rule_kept((t, "CS-8a", true), (q, "U-1", false)).await;
            first_rule_kept((q, "CS-0a", true), (q, "CS-4a", true)).await;
            first_rule_kept((t, "CS-8a", true), (t, "CS-4a", true)).await;
            first_rule_kept((q, "CS-2a", true), (q, "CS-4a", true)).await;
        }

        /// Two holds under different rules for the same hashes are never
        /// collapsed into one: the rule is part of what a replacement must
        /// match. A kept quarantine stays the never-expiring row when a
        /// core one follows it, and a floor tombstone waits beside a
        /// pattern one.
        #[tokio::test]
        async fn holds_for_the_same_hashes_under_different_rules_both_wait() {
            let hold = |held, rule: &str| unverified::Hold {
                hashes: vec![[1; 20], [2; 20]],
                rule: rule.into(),
                action: if held == Held::Tombstone {
                    Action::Drop.code()
                } else {
                    Action::Quarantine.code()
                },
                held,
                sealed: None,
                evidence: Vec::new(),
                adult_hold: false,
                core: true,
                sig: None,
                listed: false,
            };
            let mut q = HoldRetry::default();
            q.queue([hold(Held::Tombstone, "CS-8a")]);
            q.queue([hold(Held::Tombstone, "CS-4a")]);
            assert_eq!(q.holds.len(), 2, "a floor and a pattern tombstone");

            let (mut w, _c, _retry) = parts();
            w.hold_retry.queue([hold(Held::Quarantine, "CS-0a")]);
            w.hold_retry.queue([hold(Held::Quarantine, "CS-4a")]);
            assert_eq!(w.hold_retry.holds.len(), 2, "a kept and a core quarantine");
            w.retry_holds().await;
            let store = w.store.as_ref().unwrap();
            assert_eq!(
                store.quarantine_rule(&[1; 20]).unwrap().as_deref(),
                Some("CS-0a")
            );
        }

        /// The same hold failing again keeps one entry, and so does one
        /// replaced by a hold of its rule covering all its hashes; any
        /// other hold for one of its hashes waits beside it.
        #[test]
        fn the_retry_queue_replaces_only_a_hold_a_newer_one_covers() {
            let hold = |hashes: &[u8], rule: &str| unverified::Hold {
                hashes: hashes.iter().map(|&h| [h; 20]).collect(),
                rule: rule.into(),
                action: Action::Drop.code(),
                held: Held::Tombstone,
                sealed: None,
                evidence: Vec::new(),
                adult_hold: false,
                core: false,
                sig: None,
                listed: false,
            };
            let mut q = HoldRetry::default();
            for _ in 0..3 {
                q.queue([hold(&[1], "U-1"), hold(&[2], "U-1")]);
            }
            assert_eq!(q.holds.len(), 2, "the same holds again");
            q.queue([hold(&[1, 2], "U-1")]);
            assert_eq!(q.holds.len(), 1, "covered by a newer hold of the rule");
            q.queue([hold(&[2], "U-1")]);
            q.queue([hold(&[1], "U-2")]);
            assert_eq!(q.holds.len(), 3, "neither covers {{1, 2}}: beside it");
            let mut held: Vec<[u8; 20]> = q.holds.iter().flat_map(|h| h.hashes.clone()).collect();
            held.sort_unstable();
            held.dedup();
            assert_eq!(held, [[1; 20], [2; 20]], "every hash still waits");
        }

        /// Every waiting hold is tried on each pass: one that keeps failing
        /// never holds up those behind it, and only it waits again.
        #[tokio::test]
        async fn a_failing_hold_doesnt_hold_up_the_rest() {
            let (mut w, c, retry) = parts();
            for name in ["Big Buck Bunny", "Bunny Returns"] {
                commit(&mut w, &c, results_named(name), &retry).await;
            }
            let (stuck, freed) = (
                results_named("Big Buck Bunny"),
                results_named("Bunny Returns"),
            );
            let (stuck_id, freed_id) = (find(&w, stuck.key).unwrap(), find(&w, freed.key).unwrap());
            let hold = |key: InfoHash| unverified::Hold {
                hashes: vec![key.0],
                rule: "U-1".into(),
                action: Action::Drop.code(),
                held: Held::Tombstone,
                sealed: None,
                evidence: Vec::new(),
                adult_hold: false,
                core: false,
                sig: None,
                listed: false,
            };
            w.hold_retry.holds = vec![hold(stuck.key), hold(freed.key)];
            // The first hold's write always fails (a trigger takes no
            // parameter, so the hash is inlined).
            let hex: String = stuck.key.0.iter().map(|b| format!("{b:02x}")).collect();
            w.store
                .as_ref()
                .unwrap()
                .connection()
                .execute_batch(&format!(
                    "CREATE TEMP TRIGGER fail_one BEFORE INSERT ON tombstones
                     WHEN NEW.hash = x'{hex}' BEGIN SELECT RAISE(ABORT, 'test'); END"
                ))
                .unwrap();
            w.retry_holds().await;
            held_not_stored(&w, freed.key, freed_id);
            assert_eq!(find(&w, stuck.key), Some(stuck_id), "its write failed");
            assert_eq!(w.hold_retry.holds.len(), 1, "only the failing hold waits");
            assert_eq!(w.hold_retry.holds[0].hashes, vec![stuck.key.0]);
            assert!(!w.hold_retry.ready(), "after a backoff");
        }

        /// A commit that fails keeps its holds: the stored row stays until
        /// the hold is written again, then goes with it.
        #[tokio::test]
        async fn a_failed_commits_holds_are_written_again() {
            let (mut w, c, retry) = parts();
            let r = results_named("Big Buck Bunny");
            let key = r.key;
            commit(&mut w, &c, r, &retry).await;
            let id = find(&w, key).expect("stored");
            rule(&w.filter, "bunny", Action::Drop);
            let fail = |w: &Writer, on: bool| {
                let sql = if on {
                    "CREATE TEMP TRIGGER fail_hold BEFORE INSERT ON tombstones
                     BEGIN SELECT RAISE(ABORT, 'test'); END"
                } else {
                    "DROP TRIGGER fail_hold"
                };
                w.store
                    .as_ref()
                    .unwrap()
                    .connection()
                    .execute_batch(sql)
                    .unwrap();
            };
            fail(&w, true);
            commit(&mut w, &c, results_named("Big Buck Bunny"), &retry).await;
            assert_eq!(find(&w, key), Some(id), "the write failed");
            assert_eq!(w.hold_retry.holds.len(), 1, "kept");
            // Still failing: kept, after a backoff.
            w.retry_holds().await;
            assert_eq!(w.hold_retry.holds.len(), 1);
            assert!(!w.hold_retry.ready(), "waits out the backoff");
            fail(&w, false);
            w.hold_retry.backoff.retry_due(i64::MAX);
            assert!(w.hold_retry.ready());
            w.retry_holds().await;
            assert!(w.hold_retry.holds.is_empty());
            held_not_stored(&w, key, id);
        }
    }

    /// A batch whose write fails is kept and written again (PIPE-03).
    mod retained {
        use super::*;
        use lodestar_store::unverified::NewUnverified;

        fn conn(w: &Writer, sql: &str) {
            w.store
                .as_ref()
                .unwrap()
                .connection()
                .execute_batch(sql)
                .unwrap();
        }

        /// Fails every insert into `table` as a full disk does, until
        /// [`clear`].
        fn fail(w: &Writer, table: &str) {
            disk_full_on(w.store.as_ref().unwrap(), table);
        }

        fn clear(w: &Writer) {
            disk_freed(w.store.as_ref().unwrap());
        }

        fn parts() -> (
            Writer,
            Arc<Coordinator>,
            Arc<GateStats>,
            mpsc::Sender<Discovery>,
        ) {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let gate = Arc::new(GateStats::new(0));
            let store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let w = writer(store, coordinator.clone(), gate.clone());
            let (retry, rx) = mpsc::channel(64);
            std::mem::forget(rx);
            (w, coordinator, gate, retry)
        }

        fn find(w: &Writer, key: InfoHash) -> Option<i64> {
            w.store.as_ref().unwrap().find(&key).unwrap()
        }

        /// The cohort rows and the `DROPPED` rollups stored.
        fn counted(w: &Writer) -> (i64, i64) {
            let store = w.store.as_ref().unwrap();
            let cohorts = store
                .cohorts(0, i64::MAX)
                .unwrap()
                .iter()
                .filter(|c| c.stage == Stage::Harvested as u8)
                .map(|c| c.count)
                .sum();
            let dropped = store
                .rollup(metric::DROPPED, 0, i64::MAX)
                .unwrap()
                .iter()
                .map(|c| c.value)
                .sum();
            (cohorts, dropped)
        }

        /// A flush with nothing to write notes the look, and commits
        /// nothing for it.
        #[tokio::test]
        async fn a_flush_with_nothing_to_write_is_idle() {
            let (mut w, _, _, retry) = parts();
            let idle = |w: &Writer| w.stats.last_idle.load(Ordering::Relaxed);
            let committed = |w: &Writer| w.stats.last_commit.load(Ordering::Relaxed);
            let before = unix_now() as u64;
            w.flush_counts(&retry).await;
            assert!(idle(&w) >= before);
            assert_eq!(committed(&w), 0);
            assert_eq!(w.stats.transactions.load(Ordering::Relaxed), 0);
            // Something to write is a commit, not an idle look.
            w.stats.last_idle.store(0, Ordering::Relaxed);
            let source = SourceId::new(1).unwrap();
            w.rollups.add(7200, metric::DROPPED, source, 0, 1);
            w.flush_counts(&retry).await;
            assert_eq!(idle(&w), 0);
            assert!(committed(&w) >= before);
        }

        /// While a batch waits to be written again, or a hold does, or a
        /// write has just failed, no flush is idle.
        #[tokio::test]
        async fn a_flush_with_something_waiting_isnt_idle() {
            let (mut w, c, _, retry) = parts();
            let idle = |w: &Writer| w.stats.last_idle.load(Ordering::Relaxed);
            fail(&w, "torrents");
            let r = results_named("Big Buck Bunny");
            w.commit(vec![leased(&c, r)], vec![], vec![], vec![], &retry)
                .await;
            assert!(w.retained.is_some(), "kept");
            for _ in 0..3 {
                w.flush_counts(&retry).await;
                assert_eq!(idle(&w), 0, "in its backoff");
                w.ingest_backoff = Default::default();
                w.flush_counts(&retry).await;
                assert_eq!(idle(&w), 0, "it failed again");
            }
            clear(&w);
            w.ingest_backoff = Default::default();
            w.flush_counts(&retry).await;
            assert!(w.retained.is_none(), "written");
            assert!(w.stats.last_commit.load(Ordering::Relaxed) > 0);

            let (mut w, _, _, retry) = parts();
            w.hold_retry.queue([unverified::Hold {
                hashes: vec![[7; 20]],
                rule: "U-1".into(),
                action: Action::Drop.code(),
                held: Held::Tombstone,
                sealed: None,
                evidence: Vec::new(),
                adult_hold: false,
                core: false,
                sig: None,
                listed: false,
            }]);
            w.flush_counts(&retry).await;
            assert_eq!(idle(&w), 0, "a hold waits");

            let (mut w, _, _, retry) = parts();
            w.stats.write_failures.failed(unix_now());
            w.flush_counts(&retry).await;
            assert_eq!(idle(&w), 0, "a write just failed");
        }

        /// One passing error holds the idle look back for less than the
        /// 120 s after which Insights calls the writer stalled, and a
        /// clock set back doesn't hold it back at all.
        #[test]
        fn a_passing_error_is_soon_past() {
            let f = WriteFailures::default();
            assert!(!f.just_failed(1_000), "never failed");
            f.failed(1_000);
            assert!(f.just_failed(1_000) && f.just_failed(1_060));
            assert!(!f.just_failed(1_061));
            assert!(!f.just_failed(999), "the clock went back");
        }

        /// A failed write keeps its batch and the counts drained for it:
        /// nothing is counted lost, the next tries wait longer, and once a
        /// try lands the batch is stored and its counts written once.
        /// Before PIPE-03 the batch and its counts were dropped.
        #[tokio::test]
        async fn a_failed_write_is_kept_and_lands_once_with_its_counts() {
            let (mut w, c, gate, retry) = parts();
            let source = SourceId::new(1).unwrap();
            w.funnel.record(7200, source, Stage::Harvested, None);
            w.rollups.add(7200, metric::DROPPED, source, 0, 1);
            let r = results_named("Big Buck Bunny");
            let key = r.key;
            fail(&w, "torrents");
            w.commit(vec![leased(&c, r)], vec![], vec![], vec![], &retry)
                .await;
            assert_eq!(find(&w, key), None, "the write failed");
            assert!(w.retained.is_some(), "kept");
            assert_eq!(gate.excluded(Excluded::StoreFailed), 0, "not lost");
            assert_eq!(w.stats.errors.load(Ordering::Relaxed), 1);
            assert_eq!(counted(&w), (0, 0));
            assert!(!w.ingest_backoff.ready(), "waits before the next try");
            // Fails again: still kept, and waits longer.
            w.retry_retained(&retry).await;
            assert!(w.retained.is_some());
            assert_eq!(w.ingest_backoff.failures, 2);
            clear(&w);
            w.retry_retained(&retry).await;
            assert!(w.retained.is_none(), "written");
            assert_eq!(w.ingest_backoff.failures, 0);
            assert!(find(&w, key).is_some(), "stored");
            assert_eq!(w.stats.stored.load(Ordering::Relaxed), 1);
            assert_eq!(gate.new_verified(Origin::Network), 1);
            assert_eq!(counted(&w), (1, 1), "the counts, once");
        }

        /// A batch whose write failed keeps its results' bytes counted
        /// while it waits: they're given back only once a try lands.
        #[tokio::test]
        async fn a_kept_batch_stays_counted_until_it_lands() {
            let (mut w, c, _gate, retry) = parts();
            let (tx, mut rx) = crate::stages::byte_queue(crate::stages::RESULTS_BYTES, 4);
            let r = results_named("Big Buck Bunny");
            let key = r.key;
            tx.send(leased(&c, r)).await.unwrap();
            let held = vec![rx.recv().await.expect("queued")];
            let counted = tx.queued_bytes();
            assert!(counted > 0);
            fail(&w, "torrents");
            w.commit_held(held, &retry).await;
            assert!(w.retained.is_some(), "kept");
            assert_eq!(tx.queued_bytes(), counted, "still counted while kept");
            w.retry_retained(&retry).await;
            assert!(w.retained.is_some());
            assert_eq!(
                tx.queued_bytes(),
                counted,
                "still counted after a failed try"
            );
            clear(&w);
            w.retry_retained(&retry).await;
            assert!(w.retained.is_none(), "written");
            assert!(find(&w, key).is_some(), "stored");
            assert_eq!(tx.queued_bytes(), 0, "given back once written");
        }

        /// A kept batch that's lost (here, failing again once the stop has
        /// begun) gives its results' bytes back with it.
        #[tokio::test]
        async fn a_lost_batch_gives_its_bytes_back() {
            let (mut w, c, _gate, retry) = parts();
            let (tx, mut rx) = crate::stages::byte_queue(crate::stages::RESULTS_BYTES, 4);
            tx.send(leased(&c, results_named("Big Buck Bunny")))
                .await
                .unwrap();
            let held = vec![rx.recv().await.expect("queued")];
            fail(&w, "torrents");
            w.commit_held(held, &retry).await;
            assert!(w.retained.is_some(), "kept");
            assert!(tx.queued_bytes() > 0, "counted while kept");
            w.stopping = true;
            w.retry_retained(&retry).await;
            assert!(w.retained.is_none(), "lost");
            assert_eq!(tx.queued_bytes(), 0, "given back with it");
        }

        /// The leases are checked again on every try: a result whose lease
        /// moved on while its batch waited (a remote worker's expired) is
        /// never written, counted as the fence counts a stale result, and a
        /// hold it carried is written again on its own.
        #[tokio::test]
        async fn a_result_whose_lease_moved_is_not_written_on_retry() {
            for drop_it in [false, true] {
                let (mut w, c, gate, retry) = parts();
                if drop_it {
                    drop_rule(&w.filter, "bunny");
                }
                let r = results_named("Big Buck Bunny");
                let key = r.key;
                assert_ne!(r.worker, WorkerId::LOCAL, "a remote worker's");
                fail(&w, if drop_it { "tombstones" } else { "torrents" });
                w.commit(vec![leased(&c, r)], vec![], vec![], vec![], &retry)
                    .await;
                assert!(w.retained.is_some());
                assert_eq!(c.expire(601), 1, "the lease expired meanwhile");
                clear(&w);
                let duplicates = gate.excluded(Excluded::Duplicate);
                w.retry_retained(&retry).await;
                assert!(w.retained.is_none());
                assert_eq!(find(&w, key), None, "never written");
                assert_eq!(gate.excluded(Excluded::Duplicate), duplicates + 1);
                assert_eq!(gate.excluded(Excluded::StoreFailed), 0);
                assert_eq!(w.stats.stored.load(Ordering::Relaxed), 0);
                assert_eq!(
                    w.hold_retry.holds.len(),
                    usize::from(drop_it),
                    "its hold, written on its own (drop: {drop_it})"
                );
            }
        }

        /// A cache file whose write fails waits with its claims: the try
        /// that stores the file stores its claims too, once (PIPE-03).
        #[tokio::test]
        async fn a_kept_cache_file_keeps_its_claims() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let cache = store.register_source("torrent_cache", "1", 1).unwrap();
            let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
            let (retry, rx) = mpsc::channel(4);
            std::mem::forget(rx);
            let mut c = cached(&w, "Sintel 2010", cache);
            let key = c.key;
            c.claims.trackers = vec!["udp://tracker.example:1337/announce".into()];
            fail(&w, "torrents");
            w.commit_cache(vec![c], &retry).await;
            assert!(w.retained.is_some(), "kept");
            let on_torrent = || w.stats.unverified.on_torrent.load(Ordering::Relaxed);
            assert_eq!(on_torrent(), 0);
            clear(&w);
            w.retry_retained(&retry).await;
            assert!(w.retained.is_none());
            assert_eq!(w.stats.torrent_cache.stored.load(Ordering::Relaxed), 1);
            assert_eq!(w.stats.unverified.on_torrent.load(Ordering::Relaxed), 1);
            let id = find(&w, InfoHash(key.0)).expect("stored");
            let claims = w.store.as_ref().unwrap().torrent_claims(id).unwrap();
            let mine: Vec<_> = claims.iter().filter(|c| c.source == cache).collect();
            assert_eq!(mine.len(), 1, "the claims, once");
            assert!(!mine[0].private_source);
        }

        /// A private source stores a cache file's key while its batch
        /// waits: the try that stores the file reads the mark again, so the
        /// torrent stays private and the cache's claims go in as private
        /// (§18.7).
        #[tokio::test]
        async fn a_kept_cache_file_never_makes_a_private_key_public() {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let cache = store.register_source("torrent_cache", "1", 1).unwrap();
            let private = store.register_source("private_feed", "1", 1).unwrap();
            let mut w = writer(store, coordinator, Arc::new(GateStats::new(0)));
            let (retry, rx) = mpsc::channel(4);
            std::mem::forget(rx);
            let mut c = cached(&w, "Sintel 2010", cache);
            let key = c.key;
            c.claims.trackers = vec!["udp://tracker.example:1337/announce".into()];
            fail(&w, "torrents");
            w.commit_cache(vec![c], &retry).await;
            assert!(w.retained.is_some(), "kept");
            // Meanwhile a private source reports the key, with a name.
            let named = lodestar_store::claims::Claims {
                name: Some("Sintel 2010".into()),
                ..Default::default()
            };
            let put = w
                .store
                .as_mut()
                .unwrap()
                .put_unverified(&[NewUnverified {
                    network: Network::Bt,
                    key: &key.0,
                    source: private,
                    private_source: true,
                    claims: Some(&named),
                    at: 100,
                }])
                .unwrap();
            assert!(
                matches!(put[0], lodestar_store::unverified::Put::New(_)),
                "{put:?}"
            );
            clear(&w);
            w.retry_retained(&retry).await;
            assert!(w.retained.is_none());
            let id = find(&w, InfoHash(key.0)).expect("stored");
            let store = w.store.as_ref().unwrap();
            let row = store.torrent(id).unwrap().unwrap();
            assert_ne!(row.flags & flags::PRIVATE_SOURCE, 0, "still private");
            let claims = store.torrent_claims(id).unwrap();
            let mine = claims.iter().find(|c| c.source == cache).expect("claims");
            assert!(mine.private_source);
        }

        /// While a batch waits on a store that keeps failing, tries come
        /// at most a minute apart, under `/healthz`'s reach for the latest
        /// failure, so it keeps reporting the failing writes
        /// (`2026-11-30-X-healthz-store-writes.md`).
        #[tokio::test]
        async fn a_waiting_batch_keeps_healthz_reporting() {
            let (mut w, c, _gate, retry) = parts();
            fail(&w, "torrents");
            w.commit(
                vec![leased(&c, results_named("Big Buck Bunny"))],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;
            for _ in 0..10 {
                let at = w.ingest_backoff.retry_at.expect("waiting");
                assert!(at - unix_now() <= INGEST_RETRY_MAX, "{at}");
                w.ingest_backoff.retry_due(i64::MAX);
                w.retry_retained(&retry).await;
            }
            assert_eq!(w.ingest_backoff.failures, 11);
            assert!(w.retained.is_some());
            let now = unix_now() + WriteFailures::FAILING_AFTER;
            assert!(w.stats.write_failures.failing_since(now).is_some());
        }

        /// A drop rule added while a batch waits applies to it: the try
        /// judges it again and holds it, never stored (PIPE-03).
        #[tokio::test]
        async fn a_rule_added_while_a_batch_waits_applies_to_it() {
            let (mut w, c, gate, retry) = parts();
            let r = results_named("Big Buck Bunny");
            let key = r.key;
            fail(&w, "torrents");
            w.commit(vec![leased(&c, r)], vec![], vec![], vec![], &retry)
                .await;
            assert!(w.retained.is_some());
            drop_rule(&w.filter, "bunny");
            clear(&w);
            w.retry_retained(&retry).await;
            assert!(w.retained.is_none());
            assert_eq!(find(&w, key), None, "never stored");
            let store = w.store.as_ref().unwrap();
            assert_eq!(store.held_among(&[key.0]).unwrap(), [true], "held");
            assert_eq!(gate.excluded(Excluded::Filtered), 1);
        }

        /// A test hook that fails every write while `on` holds.
        fn failing(on: &Arc<AtomicBool>) -> FailHook {
            let on = on.clone();
            Arc::new(move |_| on.load(Ordering::SeqCst).then(busy))
        }

        /// `SQLITE_BUSY`: another connection held the lock past the busy
        /// timeout.
        fn busy() -> lodestar_store::Error {
            use lodestar_store::rusqlite::{Error, ffi};
            lodestar_store::Error::Sqlite(Error::SqliteFailure(
                ffi::Error::new(ffi::SQLITE_BUSY),
                None,
            ))
        }

        /// A store error a later try can get past is retried; one that would
        /// only repeat isn't.
        #[test]
        fn only_errors_a_later_try_can_get_past_are_retried() {
            use lodestar_store::rusqlite::{Error, ffi};
            let sqlite = |code| {
                lodestar_store::Error::Sqlite(Error::SqliteFailure(ffi::Error::new(code), None))
            };
            for code in [
                ffi::SQLITE_BUSY,
                ffi::SQLITE_LOCKED,
                ffi::SQLITE_FULL,
                ffi::SQLITE_IOERR,
            ] {
                assert!(transient(&sqlite(code)), "{code}");
            }
            for code in [
                ffi::SQLITE_CONSTRAINT,
                ffi::SQLITE_READONLY,
                ffi::SQLITE_CORRUPT,
                ffi::SQLITE_MISMATCH,
            ] {
                assert!(!transient(&sqlite(code)), "{code}");
            }
            for e in [
                lodestar_store::Error::Invalid("test"),
                lodestar_store::Error::Corrupt("test"),
                lodestar_store::Error::FileListRefused,
            ] {
                assert!(!transient(&e), "{e:?}");
            }
        }

        /// A batch whose write fails with an error that would only repeat
        /// (a constraint, here) is lost at once, as before PIPE-03: counted
        /// as a store failure, its hold written on its own, and ingest goes
        /// on with the next batch rather than waiting on this one forever.
        #[tokio::test]
        async fn a_batch_that_would_only_fail_again_is_lost_at_once() {
            let (mut w, c, gate, retry) = parts();
            drop_rule(&w.filter, "bunny");
            conn(
                &w,
                "CREATE TEMP TRIGGER refuse BEFORE INSERT ON tombstones
                 BEGIN SELECT RAISE(ABORT, 'test'); END",
            );
            w.commit(
                vec![leased(&c, results_named("Big Buck Bunny"))],
                vec![],
                vec![],
                vec![],
                &retry,
            )
            .await;
            assert!(w.retained.is_none(), "not kept");
            assert_eq!(gate.excluded(Excluded::StoreFailed), 1, "lost");
            assert_eq!(w.hold_retry.holds.len(), 1, "its hold, written on its own");
            assert!(w.ingest_backoff.ready());
            let other = results_named("Sintel 2010");
            let key = other.key;
            // The lost batch's find is counted with the next one, and has its
            // row: its lease is still open.
            assert!(!w.owed.is_empty());
            w.commit(vec![leased(&c, other)], vec![], vec![], vec![], &retry)
                .await;
            assert!(find(&w, key).is_some(), "the next batch is written");
            w.commit(vec![], vec![], vec![], vec![], &retry).await;
            assert!(w.owed.is_empty());
            let rows = w.store.as_ref().unwrap().load_fetch_queue().unwrap();
            let lost = results_named("Big Buck Bunny").key;
            assert!(rows.iter().any(|q| q.info_hash == lost), "{rows:?}");
        }

        struct Io {
            results: crate::stages::ByteSender<Results>,
            touches: mpsc::Sender<Discovery>,
            queues: mpsc::Sender<QueueWrite>,
            swarm: mpsc::Sender<Vec<SwarmUpdate>>,
            claims: mpsc::Sender<unverified::Claimed>,
            finish: oneshot::Sender<Vec<QueuedKey>>,
            stop: tokio::sync::watch::Sender<bool>,
            run: tokio::task::JoinHandle<Stopped>,
        }

        /// Runs `w`, its results on a channel of `capacity`.
        fn run(w: Writer, capacity: usize) -> Io {
            run_within(w, capacity, crate::stages::RESULTS_BYTES)
        }

        /// [`run`] with a results budget of `bytes`.
        fn run_within(mut w: Writer, capacity: usize, bytes: usize) -> Io {
            w.cfg.flush_every = Duration::from_millis(20);
            let (results_tx, results) = crate::stages::byte_queue(bytes, capacity);
            let (touches_tx, touches) = mpsc::channel(1);
            let (queues_tx, queues) = mpsc::channel(1);
            let (swarm_tx, swarm) = mpsc::channel(1);
            let (retry, rx) = mpsc::channel(64);
            std::mem::forget(rx);
            let (finish_tx, finish) = oneshot::channel();
            let (claims_tx, claims) = mpsc::channel(1);
            let (stop_tx, stop) = lodestar_sources::Shutdown::new();
            let run = tokio::spawn(w.run(WriterIo {
                results,
                touches,
                queues,
                retry,
                finish,
                swarm,
                claims,
                cache: mpsc::channel(1).1,
                stop,
            }));
            Io {
                results: results_tx,
                touches: touches_tx,
                queues: queues_tx,
                swarm: swarm_tx,
                claims: claims_tx,
                finish: finish_tx,
                stop: stop_tx,
                run,
            }
        }

        async fn until(what: &str, deadline: Duration, cond: impl Fn() -> bool) {
            let end = tokio::time::Instant::now() + deadline;
            while !cond() {
                assert!(tokio::time::Instant::now() < end, "timed out: {what}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        /// With a results budget smaller than a full batch, the writer still
        /// commits what it holds instead of waiting to fill the batch: every
        /// result is stored, the producer never stays blocked, and the
        /// budget is all given back.
        #[tokio::test]
        async fn every_result_commits_within_a_small_budget() {
            use crate::stages::Weigh;
            let (w, c, _gate, _retry) = parts();
            let stats = w.stats.clone();
            let one = leased(&c, results_named("Budget Film 0")).weigh();
            let io = run_within(w, 64, one * 3);
            let results = io.results.clone();
            let mut sent = Vec::new();
            for i in 1..=20 {
                sent.push(leased(&c, results_named(&format!("Budget Film {i}"))));
            }
            let producer = tokio::spawn(async move {
                for r in sent {
                    results.send(r).await.unwrap();
                }
            });
            until("all twenty stored", Duration::from_secs(30), || {
                stats.stored.load(Ordering::Relaxed) == 20
            })
            .await;
            tokio::time::timeout(Duration::from_secs(10), producer)
                .await
                .expect("the producer finished")
                .unwrap();
            until("the budget given back", Duration::from_secs(10), || {
                io.results.queued_bytes() == 0
            })
            .await;
            io.stop.send(true).unwrap();
            drop((io.results, io.touches, io.queues, io.swarm, io.claims));
            io.finish.send(Vec::new()).unwrap();
            let stopped = tokio::time::timeout(Duration::from_secs(10), io.run)
                .await
                .expect("the stop ends")
                .unwrap();
            assert!(stopped.failed.is_empty(), "{:?}", stopped.failed);
        }

        /// While a batch waits to be written again, the writer reads no new
        /// results: their channel stays full, so the fetch pool upstream
        /// starts no fetch. Once the write lands, it reads them again.
        #[tokio::test]
        async fn a_waiting_batch_stops_reading_new_results() {
            let (mut w, c, _gate, _retry) = parts();
            let on = Arc::new(AtomicBool::new(true));
            w.fail_writes = Some(failing(&on));
            let stats = w.stats.clone();
            let io = run(w, 2);
            let named = |n: &str| leased(&c, results_named(n));
            io.results.send(named("First Film")).await.unwrap();
            until("the first failure", Duration::from_secs(10), || {
                stats.errors.load(Ordering::Relaxed) >= 1
            })
            .await;
            io.results.send(named("Second Film")).await.unwrap();
            io.results.send(named("Third Film")).await.unwrap();
            // A try after the first backoff (5 s): many flush ticks went
            // by, and the channel is still full.
            until("a second try", Duration::from_secs(20), || {
                stats.errors.load(Ordering::Relaxed) >= 2
            })
            .await;
            assert_eq!(
                io.results.len(),
                io.results.max_len(),
                "nothing more was read"
            );
            assert_eq!(stats.stored.load(Ordering::Relaxed), 0);
            on.store(false, Ordering::SeqCst);
            until("all three stored", Duration::from_secs(30), || {
                stats.stored.load(Ordering::Relaxed) == 3
            })
            .await;
            io.stop.send(true).unwrap();
            drop((io.results, io.touches, io.queues, io.swarm, io.claims));
            io.finish.send(Vec::new()).unwrap();
            let stopped = tokio::time::timeout(Duration::from_secs(10), io.run)
                .await
                .expect("the stop ends")
                .unwrap();
            assert!(stopped.failed.is_empty(), "{:?}", stopped.failed);
        }

        /// The stop begins while a batch waits on a store that never
        /// recovers, with producers blocked on the full results and scrape
        /// channels, as the fetch stage and the health scheduler block:
        /// the writer takes the stop's signal, gives the batch one last
        /// try, loses it as before PIPE-03 (its hold written on its own),
        /// reads again so the producers finish, and the stop ends.
        #[tokio::test]
        async fn a_stop_while_writes_fail_ends_and_keeps_the_holds() {
            let (mut w, c, gate, _retry) = parts();
            drop_rule(&w.filter, "bunny");
            let on = Arc::new(AtomicBool::new(true));
            w.fail_writes = Some(failing(&on));
            let stats = w.stats.clone();
            let io = run(w, 1);
            let dropped = results_named("Big Buck Bunny");
            let key = dropped.key;
            io.results.send(leased(&c, dropped)).await.unwrap();
            until("the first failure", Duration::from_secs(10), || {
                stats.errors.load(Ordering::Relaxed) >= 1
            })
            .await;
            // The channels fill, and a producer of each blocks on them.
            io.results
                .send(leased(&c, results_named("Second Film")))
                .await
                .unwrap();
            let results = io.results.clone();
            let third = leased(&c, results_named("Third Film"));
            let blocked = tokio::spawn(async move { results.send(third).await.is_ok() });
            io.swarm.send(Vec::new()).await.unwrap();
            let swarm = io.swarm.clone();
            let scrapes = tokio::spawn(async move { swarm.send(Vec::new()).await.is_ok() });
            // Let both producers run up to their send: each finds its
            // channel full and waits.
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert_eq!(
                io.results.len(),
                io.results.max_len(),
                "the results channel is full"
            );
            assert_eq!(io.swarm.capacity(), 0, "the scrape channel is full");
            assert!(
                !blocked.is_finished() && !scrapes.is_finished(),
                "both wait"
            );
            io.stop.send(true).unwrap();
            let deadline = Duration::from_secs(10);
            assert!(
                tokio::time::timeout(deadline, blocked)
                    .await
                    .unwrap()
                    .unwrap()
            );
            assert!(
                tokio::time::timeout(deadline, scrapes)
                    .await
                    .unwrap()
                    .unwrap()
            );
            drop((io.results, io.touches, io.queues, io.swarm, io.claims));
            io.finish.send(Vec::new()).unwrap();
            let stopped = tokio::time::timeout(deadline, io.run)
                .await
                .expect("the stop ends")
                .unwrap();
            assert!(stopped.failed.contains(&stop_save::COMMIT));
            assert!(
                !stopped.failed.contains(&stop_save::HOLDS),
                "{:?}",
                stopped.failed
            );
            assert_eq!(gate.excluded(Excluded::StoreFailed), 3, "all three lost");
            assert_eq!(stats.stored.load(Ordering::Relaxed), 0);
            assert_eq!(
                stopped.store.held_among(&[key.0]).unwrap(),
                [true],
                "the drop's hold, written on its own"
            );
        }
    }

    /// Your correction of a stored torrent whose metadata a commit
    /// rewrites (§20.9).
    mod corrected {
        use super::*;
        use lodestar_store::ClassCorrection;

        const IS_ADULT: ClassCorrection = ClassCorrection {
            adult: Some(true),
            not_junk: false,
        };
        const NOT_ADULT: ClassCorrection = ClassCorrection {
            adult: Some(false),
            not_junk: false,
        };
        const NOT_JUNK: ClassCorrection = ClassCorrection {
            adult: None,
            not_junk: true,
        };
        /// A name with no adult reading, for a video of [`TINY`] bytes a
        /// junk one.
        const PLAIN: &str = "Garden Tour 1080p";
        const TINY: i64 = 5 << 20;

        struct Rig {
            w: Writer,
            coordinator: Arc<Coordinator>,
            retry: mpsc::Sender<Discovery>,
            _rx: mpsc::Receiver<Discovery>,
            id: i64,
            key: InfoHash,
            raw: Vec<u8>,
        }

        /// A store holding an unverified import of the torrent `name`
        /// (`length` bytes), classified as the backfill does, with your
        /// correction `own`; and a writer over it.
        fn rig(name: &str, length: i64, own: Option<ClassCorrection>) -> Rig {
            rig_on(
                Store::open_in_memory(StoreConfig::default()).unwrap(),
                name,
                length,
                own,
            )
        }

        pub(super) fn raw_of(name: &str, length: i64) -> Vec<u8> {
            to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(length)),
                    (
                        b"name".to_vec(),
                        OwnedValue::Bytes(format!("{name}.mp4").into_bytes()),
                    ),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .collect(),
            ))
        }

        fn rig_on(mut store: Store, name: &str, length: i64, own: Option<ClassCorrection>) -> Rig {
            let raw = raw_of(name, length);
            let key = Info::parse(&raw).unwrap().primary_hash();
            let other = raw_of("Imported Text", 900 << 20);
            let mut info = Info::parse(&other).unwrap();
            info.v1 = Some(key);
            info.info_size = 0;
            let src = store.register_source("magnetico", "1", 0).unwrap();
            let id = store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: None,
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: flags::IMPORTED,
                    source: src,
                }])
                .unwrap()[0]
                .id();
            let coordinator = Arc::new(Coordinator::new(1, 600, Arc::default()));
            let w = writer(store, coordinator.clone(), Arc::new(GateStats::new(0)));
            let (retry, _rx) = mpsc::channel(4);
            let mut rig = Rig {
                w,
                coordinator,
                retry,
                _rx,
                id,
                key,
                raw,
            };
            if let Some(own) = own {
                assert!(rig.store().set_correction(id, own).unwrap());
            }
            crate::enrich::enrich_stored(rig.store(), 0, 10).unwrap();
            assert!(!rig.marked(), "nothing waits for the backfill");
            rig
        }

        impl Rig {
            fn store(&mut self) -> &mut Store {
                self.w.store.as_mut().unwrap()
            }

            /// The torrent as this node's own worker verified it, judged
            /// under the rules in force.
            fn verified(&mut self) -> Results {
                let info = Info::parse(&self.raw).unwrap();
                let mut r = results();
                r.torrent = self.store().preparer().prepare(&info, None).unwrap();
                r.files = crate::enrich::file_infos(
                    &info.files,
                    info.path_encoding,
                    lodestar_classify::payload::Layout::of(&info),
                );
                let (enriched, class) = crate::enrich::enrich_infos(&r.torrent.name, &r.files);
                r.torrent.enrichment = Some(enriched);
                r.class = class;
                r.key = self.key;
                r.worker = WorkerId::LOCAL;
                let engine = self.w.filter.current();
                r.verdict = rejudge(&engine, &mut r, 0, unix_now());
                r.version = engine.version;
                r
            }

            /// The torrent's file as the torrent cache hands it over, or as
            /// an upload does.
            fn file(&mut self, upload: bool) -> crate::torrent_cache::ToCommit {
                let source = SourceId::new(0).unwrap();
                let engine = self.w.filter.current();
                let mut preparer = self.store().preparer();
                if upload {
                    let body = [&b"d4:info"[..], &self.raw, b"e"].concat();
                    let (_, commit) = crate::local_torrent::judge_one(
                        &engine,
                        &mut preparer,
                        &self.w.parses,
                        None,
                        source,
                        body,
                        unix_now(),
                    );
                    return commit.expect("a commit");
                }
                crate::torrent_cache::ToCommit {
                    source,
                    judged: crate::torrent_cache::judge(
                        &engine,
                        &mut preparer,
                        self.key,
                        &self.raw,
                        unix_now(),
                    ),
                    claims: Default::default(),
                    provenance: Default::default(),
                    at: unix_now(),
                    info_raw: self.raw.clone(),
                    key: self.key,
                    private_source: false,
                }
            }

            async fn commit(&mut self) {
                let r = self.verified();
                let r = leased(&self.coordinator, r);
                self.w
                    .commit(vec![r], vec![], vec![], vec![], &self.retry)
                    .await;
            }

            /// The pass a set flag starts at the next flush, to its end.
            async fn pass(&mut self) {
                assert!(
                    self.w.reenrich.swap(false, Ordering::AcqRel),
                    "a pass was started"
                );
                self.w.backfill_after = 0;
                self.w.backfill_done = false;
                while !self.w.backfill_done {
                    self.w.backfill().await;
                }
            }

            fn marked(&mut self) -> bool {
                !self
                    .store()
                    .unenriched(0, lodestar_classify::ENRICHMENT_VERSION, 10)
                    .unwrap()
                    .is_empty()
            }

            fn name(&mut self) -> String {
                let id = self.id;
                self.store().torrent_any(id).unwrap().unwrap().name
            }

            fn stored(&mut self) -> (bool, u8) {
                let id = self.id;
                let e = self.store().enrichment(id).unwrap().unwrap();
                (e.content_type == ContentType::Adult.code(), e.junk_score)
            }

            /// The rule holding the key and whether it's an adult hold,
            /// with nothing stored under it.
            fn held(&mut self) -> Option<(String, bool)> {
                let (id, key) = (self.id, self.key);
                let q = self
                    .store()
                    .connection()
                    .query_row(
                        "SELECT rule FROM quarantine WHERE hash = ?1
                         UNION ALL SELECT rule FROM tombstones WHERE hash = ?1",
                        [&key.0[..]],
                        |r| r.get::<_, String>(0),
                    )
                    .ok()
                    .map(|rule| match rule.strip_suffix("+adult") {
                        Some(rule) => (rule.to_owned(), true),
                        None => (rule, false),
                    });
                assert_eq!(
                    q.is_some(),
                    self.store().torrent_any(id).unwrap().is_none(),
                    "held or stored"
                );
                q
            }
        }

        /// The commit itself stores the type you set, and starts the pass
        /// that brings the rest of the record up to date.
        #[tokio::test]
        async fn a_rewritten_row_keeps_the_type_you_set() {
            for enrichers in [false, true] {
                for own in [IS_ADULT, NOT_JUNK] {
                    let mut r = rig(PLAIN, TINY, Some(own));
                    if enrichers {
                        r.w.enrichers = crate::adult_enrich::EnrichSources::listed(1 << 5);
                    }
                    let plain = r.verified().class;
                    assert!(plain.content_type != ContentType::Adult && plain.junk.score > 0);
                    r.commit().await;
                    assert_eq!(r.name(), format!("{PLAIN}.mp4"), "rewritten");
                    let want = |(adult, junk): (bool, u8)| {
                        assert_eq!(adult, own.adult == Some(true), "{own:?} {enrichers}");
                        assert_eq!(junk == 0, own.not_junk, "{own:?} {enrichers}");
                    };
                    want(r.stored());
                    assert!(r.marked());
                    r.pass().await;
                    assert!(!r.marked());
                    want(r.stored());
                }
            }
        }

        /// A row you haven't corrected is stored as detection has it, and
        /// starts no pass.
        #[tokio::test]
        async fn an_uncorrected_row_starts_no_pass() {
            let mut r = rig(PLAIN, TINY, None);
            r.commit().await;
            let (adult, junk) = r.stored();
            assert!(!adult && junk > 0);
            assert!(!r.marked() && !r.w.reenrich.load(Ordering::Acquire));
        }

        /// What the Adult-only core reads follows Is adult at the commit.
        #[tokio::test]
        async fn the_adult_only_core_reads_your_is_adult() {
            let mut r = rig(NAME, 900 << 20, None);
            r.commit().await;
            assert_eq!(r.held(), None, "the control");
            let mut r = rig(NAME, 900 << 20, Some(IS_ADULT));
            r.commit().await;
            assert_eq!(r.held(), Some(("CS-5a".into(), true)));
        }

        /// Not adult sets the stored type and nothing the core reads.
        #[tokio::test]
        async fn not_adult_changes_the_stored_type_only() {
            let mut r = rig("Garden XXX Tour", 900 << 20, Some(NOT_ADULT));
            assert_eq!(r.verified().class.content_type, ContentType::Adult);
            r.commit().await;
            assert_eq!(r.held(), None);
            assert!(!r.stored().0);

            let name = format!("{NAME} XXX");
            let mut r = rig(&name, 900 << 20, Some(NOT_ADULT));
            assert_eq!(r.verified().class.content_type, ContentType::Adult);
            r.commit().await;
            assert_eq!(r.held(), Some(("CS-5a".into(), false)));

            // Read as adult for its source all the same: an adult hold.
            let mut r = rig(NAME, 900 << 20, Some(NOT_ADULT));
            r.w.adult = AdultSources(1 << 1);
            r.commit().await;
            assert_eq!(r.held(), Some(("CS-5a".into(), true)));
        }

        /// A torrent judged without your correction, which couldn't be
        /// read, isn't held on that verdict: not by the try, and not by the
        /// next, which reads it.
        #[tokio::test]
        async fn nothing_is_held_on_a_correction_not_read() {
            let mut r = rig(PLAIN, TINY, Some(NOT_JUNK));
            drop_rule(&r.w.filter, "junk:>0");
            let on = Arc::new(AtomicBool::new(true));
            unreadable(r.store(), &on);
            r.commit().await;
            assert!(r.w.retained.is_some(), "waits to be tried again");
            let key = r.key;
            assert_eq!(r.store().held_among(&[key.0]).unwrap(), [false]);
            assert!(!r.w.held.contains(&key.0));
            on.store(false, Ordering::Release);
            let retry = r.retry.clone();
            r.w.retry_retained(&retry).await;
            assert_eq!(r.store().held_among(&[key.0]).unwrap(), [false]);
            assert_eq!(r.name(), format!("{PLAIN}.mp4"));
            assert_eq!(r.stored(), (false, 0));
        }

        /// Your rules read the junk score your correction leaves.
        #[tokio::test]
        async fn your_rules_read_your_not_junk() {
            for (own, held) in [(None, true), (Some(NOT_JUNK), false)] {
                let mut r = rig(PLAIN, TINY, own);
                drop_rule(&r.w.filter, "junk:>0");
                r.commit().await;
                let key = r.key;
                assert_eq!(r.store().held_among(&[key.0]).unwrap(), [held]);
                let id = r.id;
                assert_eq!(r.store().torrent_any(id).unwrap().is_none(), held);
            }
        }

        /// A correction set after the batch was judged is applied by the
        /// pass its write starts, and judged then.
        #[tokio::test]
        async fn a_correction_set_after_judging_is_applied_by_the_pass() {
            for (name, held) in [(PLAIN, None), (NAME, Some(("CS-5a".to_owned(), true)))] {
                let mut r = rig(name, TINY, None);
                let id = r.id;
                r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                    assert!(s.set_correction(id, IS_ADULT).unwrap());
                    None
                }));
                r.commit().await;
                assert_eq!(r.name(), format!("{name}.mp4"));
                assert!(r.marked());
                r.pass().await;
                assert_eq!(r.held(), held);
                if held.is_none() {
                    assert!(r.stored().0);
                }
            }
        }

        /// The same for a promotion merged into the stored torrent.
        #[tokio::test]
        async fn a_merge_after_a_correction_is_judged_by_the_pass() {
            use lodestar_store::claims::Claims;
            for (name, own_first, held) in [
                (PLAIN, false, None),
                (PLAIN, true, None),
                (NAME, false, Some(("CS-5a".to_owned(), true))),
            ] {
                let raw = raw_of(name, TINY);
                let key = Info::parse(&raw).unwrap().primary_hash();
                let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
                let feed = store.register_source("feed", "1", 0).unwrap();
                let claims = Claims {
                    name: Some("Claimed".into()),
                    ..Claims::default()
                };
                store
                    .put_unverified(&[lodestar_store::unverified::NewUnverified {
                        network: Network::Bt,
                        key: &key.0,
                        source: feed,
                        private_source: false,
                        claims: Some(&claims),
                        at: 1,
                    }])
                    .unwrap();
                let mut r = rig_on(store, name, TINY, own_first.then_some(IS_ADULT));
                let id = r.id;
                r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                    assert!(s.set_correction(id, IS_ADULT).unwrap());
                    None
                }));
                r.commit().await;
                assert_eq!(r.w.stats.unverified.merged.load(Ordering::Relaxed), 1);
                assert_eq!(r.name(), format!("{name}.mp4"));
                assert!(r.marked(), "{name} {own_first}");
                r.pass().await;
                assert_eq!(r.held(), held);
                if held.is_none() {
                    assert!(r.stored().0);
                }
            }
        }

        /// Not junk holds through a merge whose claims list other files.
        #[tokio::test]
        async fn a_merge_adds_no_junk_reason_to_not_junk() {
            use lodestar_store::claims::{ClaimedFile, Claims};
            for (own, junk) in [(None, true), (Some(NOT_JUNK), false)] {
                let raw = raw_of("Garden Tour", 900 << 20);
                let key = Info::parse(&raw).unwrap().primary_hash();
                let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
                let feed = store.register_source("feed", "1", 0).unwrap();
                let claims = Claims {
                    files: vec![ClaimedFile {
                        path: "setup.exe".into(),
                        size: Some(1),
                    }],
                    ..Claims::default()
                };
                store
                    .put_unverified(&[lodestar_store::unverified::NewUnverified {
                        network: Network::Bt,
                        key: &key.0,
                        source: feed,
                        private_source: false,
                        claims: Some(&claims),
                        at: 1,
                    }])
                    .unwrap();
                let mut r = rig_on(store, "Garden Tour", 900 << 20, own);
                r.commit().await;
                assert_eq!(r.w.stats.unverified.merged.load(Ordering::Relaxed), 1);
                assert_eq!(r.stored().1 > 0, junk, "{own:?}");
            }
        }

        /// A batch judged again under newer rules while it waited keeps
        /// your correction.
        #[tokio::test]
        async fn a_waiting_batch_judged_again_keeps_your_correction() {
            let mut r = rig(PLAIN, TINY, Some(IS_ADULT));
            let filter = r.w.filter.clone();
            let first = AtomicBool::new(true);
            r.w.fail_writes = Some(Arc::new(move |_: &mut Store| {
                first.swap(false, Ordering::AcqRel).then(|| {
                    drop_rule(&filter, "\"no such words\"");
                    busy()
                })
            }));
            r.commit().await;
            assert!(r.w.retained.is_some());
            let retry = r.retry.clone();
            r.w.retry_retained(&retry).await;
            assert!(r.w.retained.is_none());
            assert_eq!(r.name(), format!("{PLAIN}.mp4"));
            assert!(r.stored().0);
        }

        fn busy() -> lodestar_store::Error {
            lodestar_store::Error::Sqlite(sqlite_busy())
        }

        fn sqlite_busy() -> lodestar_store::rusqlite::Error {
            use lodestar_store::rusqlite::ffi;
            lodestar_store::rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_BUSY), None)
        }

        /// While on, every read of a correction fails as a busy store's
        /// does.
        fn unreadable(store: &Store, on: &Arc<AtomicBool>) {
            use lodestar_store::rusqlite::functions::FunctionFlags;
            let on = on.clone();
            let conn = store.connection();
            conn.create_scalar_function("readable", 1, FunctionFlags::SQLITE_UTF8, move |c| {
                if on.load(Ordering::Acquire) {
                    Err(sqlite_busy())
                } else {
                    c.get::<i64>(0)
                }
            })
            .unwrap();
            conn.execute_batch(
                "CREATE TEMP VIEW class_corrections AS
                 SELECT readable(torrent_id) AS torrent_id, adult, not_junk
                 FROM main.class_corrections",
            )
            .unwrap();
        }

        /// A correction that can't be read fails the try and nothing is
        /// stored, held or refused by it; the next try reads it. A torrent
        /// you didn't correct is then stored as it would have been.
        #[tokio::test]
        async fn a_correction_that_cant_be_read_is_tried_again() {
            for (own, held) in [
                (None, None),
                (Some(IS_ADULT), Some(("CS-5a".to_owned(), true))),
            ] {
                let mut r = rig(NAME, 900 << 20, own);
                // Another torrent's, so the table is never empty.
                let other = r.w.store.as_mut().unwrap();
                let info = raw_of("Another", 900 << 20);
                let dht = SourceId::new(0).unwrap();
                let another = other
                    .insert(&[lodestar_store::NewTorrent {
                        info: &Info::parse(&info).unwrap(),
                        raw_info: Some(&info),
                        discovered_at: 1,
                        metadata_at: 1,
                        extra_flags: 0,
                        source: dht,
                    }])
                    .unwrap()[0]
                    .id();
                assert!(other.set_correction(another, NOT_JUNK).unwrap());
                let on = Arc::new(AtomicBool::new(true));
                unreadable(other, &on);
                r.commit().await;
                assert!(r.w.retained.is_some(), "waits to be tried again");
                assert_eq!(r.name(), "Imported Text.mp4");
                let key = r.key;
                assert!(!r.w.held.contains(&key.0), "nothing refused");
                assert_eq!(r.held(), None);
                on.store(false, Ordering::Release);
                let retry = r.retry.clone();
                r.w.retry_retained(&retry).await;
                assert!(r.w.retained.is_none());
                assert_eq!(r.held(), held);
                if held.is_none() {
                    assert_eq!(r.name(), format!("{NAME}.mp4"));
                    assert!(!r.stored().0);
                }
            }
        }

        /// When the batch is lost, what it was judged to hold is held. When
        /// its lease has moved, your correction is read first.
        #[tokio::test]
        async fn a_lost_batch_writes_its_holds() {
            for (name, own) in [
                (PLAIN, Some(NOT_JUNK)),
                (PLAIN, None),
                ("Rolea Lexa", Some(NOT_JUNK)),
            ] {
                for lost in [true, false] {
                    let mut r = rig(name, TINY, own);
                    drop_rule(&r.w.filter, "junk:>0");
                    let on = Arc::new(AtomicBool::new(true));
                    // Another torrent's correction: the table is read.
                    let info = raw_of("Another", 900 << 20);
                    let another = r
                        .store()
                        .insert(&[lodestar_store::NewTorrent {
                            info: &Info::parse(&info).unwrap(),
                            raw_info: Some(&info),
                            discovered_at: 1,
                            metadata_at: 1,
                            extra_flags: 0,
                            source: SourceId::new(0).unwrap(),
                        }])
                        .unwrap()[0]
                        .id();
                    assert!(r.store().set_correction(another, NOT_JUNK).unwrap());
                    unreadable(r.store(), &on);
                    r.commit().await;
                    let retry = r.retry.clone();
                    if lost {
                        assert!(r.w.last_try(&retry).await, "lost at the stop");
                        on.store(false, Ordering::Release);
                    } else {
                        on.store(false, Ordering::Release);
                        let kept = r.w.retained.as_mut().unwrap();
                        kept.batch.committing[0].results.token.0 += 1;
                        r.w.retry_retained(&retry).await;
                    }
                    r.w.retry_holds().await;
                    let key = r.key;
                    let held = r.store().held_among(&[key.0]).unwrap();
                    let lifted = !lost && name == PLAIN && own.is_some();
                    assert_eq!(held, [!lifted], "{name} {lost}");
                }
            }
        }

        /// A correction set, or cleared, between judging and the write
        /// decides what's held: while the batch waits, and right before its
        /// transaction.
        #[tokio::test]
        async fn a_hold_follows_the_correction_in_force() {
            let none = ClassCorrection::default();
            for waiting in [true, false] {
                for (name, was, now, query) in [
                    (PLAIN, none, NOT_JUNK, "junk:>0"),
                    (NAME, IS_ADULT, none, "nomatch"),
                ] {
                    let mut r = rig(name, TINY, Some(was));
                    drop_rule(&r.w.filter, query);
                    let id = r.id;
                    let first = AtomicBool::new(true);
                    r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                        if !first.swap(false, Ordering::AcqRel) {
                            return None;
                        }
                        assert!(s.set_correction(id, now).unwrap());
                        waiting.then(busy)
                    }));
                    r.commit().await;
                    // Right before the write, it's tried again at once.
                    assert_eq!(r.w.retained.is_some(), waiting, "{name}");
                    assert_eq!(r.w.stats.errors.load(Ordering::Relaxed), u64::from(waiting));
                    let retry = r.retry.clone();
                    r.w.retry_retained(&retry).await;
                    assert!(r.w.retained.is_none());
                    assert_eq!(r.held(), None, "{name} {waiting}");
                    assert_eq!(r.name(), format!("{name}.mp4"));
                    r.pass().await;
                    assert_eq!(r.held(), None);
                    let (adult, junk) = r.stored();
                    assert!(!adult);
                    if name == PLAIN {
                        assert_eq!(junk, 0);
                    }
                }
            }
        }

        /// A hold that waits to be written, its batch lost at the stop, is
        /// written whatever you say since.
        #[tokio::test]
        async fn a_waiting_hold_is_written() {
            let none = ClassCorrection::default();
            for (name, was, query, since) in [
                (PLAIN, none, "junk:>0", vec![none, NOT_JUNK, IS_ADULT]),
                (PLAIN, NOT_JUNK, "garden", vec![none, IS_ADULT]),
                (NAME, IS_ADULT, "nomatch", vec![IS_ADULT, NOT_ADULT, none]),
            ] {
                for now in since {
                    let mut r = rig(name, TINY, Some(was));
                    drop_rule(&r.w.filter, query);
                    r.w.stopping = true;
                    let id = r.id;
                    r.w.fail_writes = Some(Arc::new(|_: &mut Store| Some(busy())));
                    r.commit().await;
                    assert!(r.w.retained.is_none(), "lost");
                    assert_eq!(r.w.hold_retry.holds.len(), 1);
                    r.store().set_correction(id, now).unwrap();
                    r.w.retry_holds().await;
                    assert!(r.w.hold_retry.holds.is_empty());
                    assert!(r.held().is_some(), "{name} {now:?}");
                    let row = r.store().torrent_any(id).unwrap();
                    assert!(row.is_none(), "{name} {now:?}");
                }
            }
        }

        /// Entries of yours that read the junk score: an Is adult
        /// classification rule, and exceptions by query and by scope. With
        /// `drop`, a rule that drops what that query matches too.
        fn reads_junk(e: &mut Engine, which: usize, drop: Option<&str>) {
            reads_junk_except(e, which, drop, None);
        }

        /// [`reads_junk`], with an exception to CS-4a for what `except`
        /// matches.
        fn reads_junk_except(
            e: &mut Engine,
            which: usize,
            drop: Option<&str>,
            except: Option<&str>,
        ) {
            use lodestar_filter::load::{KIND_KEYWORD, KIND_QUERY};
            use lodestar_store::OverrideRow;
            let entry = |kind, value: &str, scope: Option<&str>| OverrideRow {
                id: 1,
                kind,
                value: value.as_bytes().to_vec(),
                strength: 0,
                scope: scope.map(Into::into),
                created_at: 0,
                expires_at: None,
                shadow_until: None,
                hits: 0,
            };
            let row = match which {
                0 => {
                    e.load_class_rules(&[(1, "junk:>0".into(), true)]);
                    None
                }
                1 => Some(entry(KIND_QUERY, "junk:<1", None)),
                2 => Some(entry(KIND_KEYWORD, "lexa", Some("junk:<1"))),
                _ => None,
            };
            let rule = lodestar_store::RuleRow {
                id: 1,
                query: drop.unwrap_or("nomatch").into(),
                action: Action::Drop.code(),
                enabled: true,
                shadow_until: None,
                unless_query: None,
            };
            let (packs, versions) = (e.packs.clone(), e.pack_versions.clone());
            let notes = e.load_rules(&lodestar_store::RuleSet {
                rules: vec![rule],
                overrides: row.into_iter().collect(),
                exceptions: except
                    .map(|q| lodestar_store::ExceptionRow {
                        id: 1,
                        rule: "CS-4a".into(),
                        kind: KIND_QUERY,
                        value: q.as_bytes().to_vec(),
                    })
                    .into_iter()
                    .collect(),
                ..Default::default()
            });
            assert!(notes.is_empty(), "{notes:?}");
            (e.packs, e.pack_versions) = (packs, versions);
            e.version += 1;
        }

        /// The child-safety core's hold on a torrent stands with your
        /// correction of it, whichever way the torrent comes and whenever
        /// you made it.
        #[tokio::test]
        async fn the_cores_hold_stands_with_your_correction() {
            for (which, name, want) in [
                (0, format!("{NAME} 1080p"), ("CS-5a", true)),
                (1, "Rolea Lexa 1080p".to_owned(), ("CS-4a", false)),
                (2, "Rolea Lexa 1080p".to_owned(), ("CS-4a", false)),
            ] {
                for own in [None, Some(NOT_JUNK), Some(NOT_ADULT)] {
                    for way in ["fetched", "cache", "upload", "later"] {
                        let what = format!("{which} {own:?} {way}");
                        let at_first = if way == "later" { None } else { own };
                        let mut r = rig(&name, TINY, at_first);
                        r.w.filter.update_engine(|e| reads_junk(e, which, None));
                        if way == "later" {
                            let id = r.id;
                            let first = AtomicBool::new(true);
                            r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                                if first.swap(false, Ordering::AcqRel) {
                                    let own = own.unwrap_or_default();
                                    s.set_correction(id, own).unwrap();
                                }
                                None
                            }));
                        }
                        if ["cache", "upload"].contains(&way) {
                            let file = r.file(way == "upload");
                            let retry = r.retry.clone();
                            r.w.commit_cache(vec![file], &retry).await;
                        } else {
                            r.commit().await;
                        }
                        assert_eq!(r.held(), Some((want.0.into(), want.1)), "{what}");
                        let id = r.id;
                        assert!(r.store().torrent_any(id).unwrap().is_none(), "{what}");
                    }
                }
            }
        }

        /// Whether the core holds it, the decision, and whether that's an
        /// adult hold.
        type Judged = (bool, Option<(RuleRef, Action)>, bool);

        /// A torrent to commit, at a flood when `flooded`.
        fn to_commit(name: &str, size: i64, source_adult: bool, flooded: bool) -> Committing {
            let raw = raw_of(name, size);
            let info = Info::parse(&raw).unwrap();
            let store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let mut r = results();
            r.torrent = store.preparer().prepare(&info, None).unwrap();
            r.files = crate::enrich::file_infos(
                &info.files,
                info.path_encoding,
                lodestar_classify::payload::Layout::of(&info),
            );
            r.class = lodestar_classify::classify(&r.torrent.name, &r.files);
            r.source_adult = source_adult;
            let mut c = committing(r, SourceId::new(1).unwrap());
            if flooded {
                c.at.flood = Some(lodestar_filter::flood::Level::Demote);
            }
            c
        }

        /// As the writer judges it, up to its write: under `e` without a
        /// correction, then try by try, each with the correction and the
        /// rules in force by then.
        fn judge_all(e: &Engine, c: &mut Committing, tries: &[(Correction, &Engine)]) -> Judged {
            let r = &mut c.results;
            let mut v = rejudge(e, r, 0, 1_000);
            if c.at.any() {
                v = with_commit_rules(e, r, 0, c.at, r.source_adult, v, 1_000);
            }
            set_plain(None, c, v);
            let mut under = e;
            for (own, e) in tries {
                let moved = !std::ptr::eq(*e, under);
                judge_corrected(e, None, c, Some(*own), moved);
                if moved {
                    judge_again(e, None, std::slice::from_mut(c));
                }
                under = e;
            }
            let d = c.verdict.as_ref();
            let core = d.is_some_and(|d| {
                matches!(d.rule, RuleRef::Core(_))
                    && matches!(d.action, Action::Drop | Action::Quarantine)
            });
            let as_adult = d.is_some_and(|d| c.adult_hold(d));
            (core, d.map(|d| (d.rule, d.action)), as_adult)
        }

        fn judged(
            e: &Engine,
            name: &str,
            size: i64,
            own: Correction,
            source_adult: bool,
            flooded: bool,
        ) -> Judged {
            let mut c = to_commit(name, size, source_adult, flooded);
            judge_all(e, &mut c, &[(own, e)])
        }

        /// A core hold and an adult hold stand whichever rule names the
        /// hold: beneath a rule of yours that drops, and where another core
        /// rule holds it with your correction.
        #[test]
        fn a_core_hold_stands_beneath_another() {
            let own = crate::enrich::correction(NOT_JUNK);
            let mut e = sp3_engine();
            reads_junk(&mut e, 0, Some("junk:>0"));
            let name = format!("{NAME} 1080p");
            let j = judged(&e, &name, TINY, Correction::default(), false, false);
            assert_eq!(j.1, Some((RuleRef::User(1), Action::Drop)), "the control");
            let cs5a = (
                true,
                Some((RuleRef::Core(CoreRule::Cs5a), Action::Quarantine)),
                true,
            );
            assert_eq!(judged(&e, &name, TINY, own, false, false), cs5a);
            let mut e = sp3_engine();
            reads_junk_except(&mut e, 0, None, Some("type:adult"));
            for own in [Correction::default(), own] {
                let j = judged(&e, "Rolea Lexa 1080p", TINY, own, false, false);
                assert_eq!(j, cs5a, "{own:?}");
            }
        }

        /// What a torrent was held for before the rules moved stands on
        /// every later try, as an adult hold where it was one.
        #[test]
        fn a_hold_from_before_the_rules_moved_stands() {
            let corrections = [NOT_JUNK, NOT_ADULT, IS_ADULT, ClassCorrection::default()];
            let name = format!("{NAME} 1080p");
            let after = sp3_engine();
            for drop in [None, Some("junk:>0")] {
                let mut e = sp3_engine();
                reads_junk(&mut e, 0, drop);
                for was in corrections.map(crate::enrich::correction) {
                    for now in corrections.map(crate::enrich::correction) {
                        let mut c = to_commit(&name, TINY, false, false);
                        let tries = [(was, &e), (was, &after), (now, &after), (now, &after)];
                        let j = judge_all(&e, &mut c, &tries);
                        let what = format!("{drop:?} {was:?} {now:?} {j:?}");
                        assert!(
                            j.1.as_ref().is_some_and(|d| d.1 >= Action::Quarantine),
                            "{what}"
                        );
                        assert!(drop.is_some() || (j.0 && j.2), "{what}");
                    }
                }
            }
        }

        /// A core hold found while the batch waits stands when a rule of
        /// yours that drops takes its name on a later try.
        #[tokio::test]
        async fn a_waiting_core_hold_stands_under_a_rule_that_drops() {
            // Not adult doesn't lift your rule, which drops it as it does a
            // torrent you didn't correct.
            let (core, yours) = (("CS-5a".into(), true), ("U-1".into(), false));
            for (own, held) in [
                (Some(NOT_JUNK), core),
                (Some(NOT_ADULT), yours.clone()),
                (None, yours),
            ] {
                let mut r = rig(&format!("{NAME} 1080p"), TINY, own);
                r.w.filter.update_engine(|e| reads_junk(e, 0, None));
                r.w.fail_writes = Some(Arc::new(|_: &mut Store| Some(busy())));
                r.commit().await;
                assert!(r.w.retained.is_some());
                for drop in [Some("junk:>0"), None] {
                    r.w.filter.update_engine(|e| {
                        e.load_class_rules(&[]);
                        reads_junk(e, 3, drop);
                    });
                    if drop.is_none() {
                        r.w.fail_writes = None;
                    }
                    let retry = r.retry.clone();
                    r.w.retry_retained(&retry).await;
                }
                assert_eq!(r.held(), Some(held), "{own:?}");
            }
        }

        /// A file held by rules that go before its commit stays held, when
        /// it couldn't be judged again.
        #[tokio::test]
        async fn a_held_file_not_judged_again_stays_held() {
            use crate::torrent_cache::{Judged, PANICS_ONCE};
            for drop in [None, Some("junk:>0")] {
                for own in [None, Some(NOT_JUNK), Some(NOT_ADULT)] {
                    // A key no other test judges.
                    let mut r = rig(&format!("{NAME} 1080p Held"), TINY, own);
                    r.w.filter.update_engine(|e| reads_junk(e, 0, drop));
                    let file = r.file(false);
                    assert!(matches!(file.judged, Judged::Held { .. }));
                    r.w.filter.update_engine(|e| {
                        e.load_class_rules(&[]);
                        reads_junk(e, 3, None);
                    });
                    PANICS_ONCE.lock().unwrap().push((r.key, 0));
                    let retry = r.retry.clone();
                    r.w.commit_cache(vec![file], &retry).await;
                    let held = r.held();
                    assert!(held.is_some(), "{drop:?} {own:?}");
                    if drop.is_none() {
                        assert_eq!(held, Some(("CS-5a".into(), true)), "{own:?}");
                    }
                }
            }
        }

        /// Where two core rules hold it alike, one without your correction
        /// and one with it, an adult hold stays one.
        #[test]
        fn an_adult_hold_stays_one_beside_another_core_hold() {
            let mut e = sp3_engine();
            reads_junk_except(&mut e, 0, None, Some("junk:>0"));
            let name = "Rolea Lexa 1080p";
            let plain = judged(&e, name, TINY, Correction::default(), false, false);
            assert!(plain.0 && plain.2, "the control: {plain:?}");
            let own = crate::enrich::correction(NOT_JUNK);
            let j = judged(&e, name, TINY, own, false, false);
            assert!(j.0 && j.2, "{j:?}");
        }

        /// When looking for a core hold beneath a rule of yours panics, the
        /// hold that rule made stands.
        #[test]
        fn a_panic_looking_beneath_keeps_the_hold() {
            use crate::torrent_cache::PANICS_ONCE;
            let mut e = sp3_engine();
            reads_junk(&mut e, 3, Some("junk:>0"));
            let mut c = to_commit("Garden Tour 1080p", TINY, false, false);
            c.results.key = InfoHash([0xb3; 20]);
            // Judged without the correction, with it, then beneath the rule.
            PANICS_ONCE.lock().unwrap().push((c.results.key, 2));
            let own = crate::enrich::correction(NOT_JUNK);
            let j = judge_all(&e, &mut c, &[(own, &e)]);
            assert_eq!(j.1, Some((RuleRef::User(1), Action::Drop)));
        }

        /// When only judging it again with your correction panics, one that
        /// can only loosen, a torrent nothing holds is judged as any other.
        #[test]
        fn a_panic_with_your_correction_falls_back() {
            use crate::torrent_cache::PANICS_ONCE;
            let e = sp3_engine();
            let mut c = to_commit("Garden Tour 1080p", TINY, false, false);
            c.results.key = InfoHash([0xb4; 20]);
            let own = crate::enrich::correction(NOT_ADULT);
            judge_all(&e, &mut c, &[(own, &e)]);
            PANICS_ONCE.lock().unwrap().push((c.results.key, 1));
            judge_again(&e, None, std::slice::from_mut(&mut c));
            assert!(c.corrected.is_none());
            let plain = judged(
                &e,
                "Garden Tour 1080p",
                TINY,
                Correction::default(),
                false,
                false,
            );
            assert_eq!(c.verdict.as_ref().map(|d| (d.rule, d.action)), plain.1);
            assert_eq!(c.judged_with, Correction::default());
        }

        /// Judging as adult what you marked as adult decides whether it's
        /// held: when that panics it's held, at the first judgment and at a
        /// later one.
        #[test]
        fn a_panic_judging_as_adult_holds() {
            use crate::torrent_cache::PANICS_ONCE;
            let e = sp3_engine();
            let own = crate::enrich::correction(IS_ADULT);
            for (at, later) in [(0xb6, false), (0xb7, true)] {
                let mut c = to_commit("Garden Tour 1080p", TINY, false, false);
                c.results.key = InfoHash([at; 20]);
                if later {
                    assert!(!judge_all(&e, &mut c, &[(own, &e)]).0);
                }
                // Without your correction, then with it.
                PANICS_ONCE.lock().unwrap().push((c.results.key, 1));
                if later {
                    judge_again(&e, None, std::slice::from_mut(&mut c));
                } else {
                    judge_all(&e, &mut c, &[(own, &e)]);
                }
                let rule = c.verdict.as_ref().map(|d| d.rule);
                assert_eq!(rule, Some(RuleRef::Core(CoreRule::Cs0a)), "{later}");
            }
        }

        /// A firmer hold of the core's, found before something else panicked,
        /// is the one that stands.
        #[test]
        fn what_cannot_be_judged_keeps_a_floor_hold() {
            let e = sp3_engine();
            let mut c = to_commit("Garden Tour 1080p", TINY, false, false);
            let floor = Verdict {
                decision: Some(Decision {
                    rule: RuleRef::Core(CoreRule::Cs8a),
                    action: Action::Drop,
                    ..e.unjudgeable()
                }),
                shadow: Vec::new(),
            };
            c.core.found(&floor, None, false);
            hold_unjudged(&e, None, &mut c, Verdict::default());
            let held = c.verdict.as_ref().map(|d| (d.rule, d.action));
            assert_eq!(held, Some((RuleRef::Core(CoreRule::Cs8a), Action::Drop)));
        }

        /// When judging it again under moved rules panics, a torrent is held:
        /// by the core's rule that held it before without your correction, or
        /// else as one that can't be judged, one held only with your
        /// correction included.
        #[test]
        fn a_panic_judging_again_holds() {
            use crate::torrent_cache::PANICS_ON;
            let e = sp3_engine();
            let flagged = format!("{NAME} 1080p");
            for (at, name, own, held, by) in [
                (0xb1, "Rolea Lexa", NOT_ADULT, true, CoreRule::Cs4a),
                (0xb2, "Garden Tour", NOT_ADULT, false, CoreRule::Cs0a),
                (0xb5, &flagged, IS_ADULT, true, CoreRule::Cs0a),
            ] {
                let own = crate::enrich::correction(own);
                // A key no other test judges.
                let key = InfoHash([at; 20]);
                let mut c = to_commit(name, TINY, false, false);
                c.results.key = key;
                assert_eq!(judge_all(&e, &mut c, &[(own, &e)]).0, held);
                PANICS_ON.lock().unwrap().push(key);
                judge_again(&e, None, std::slice::from_mut(&mut c));
                PANICS_ON.lock().unwrap().retain(|k| *k != key);
                let rule = c.verdict.as_ref().map(|d| d.rule);
                assert_eq!(rule, Some(RuleRef::Core(by)), "{name}");
                // Your correction doesn't lift it at a later try.
                judge_corrected(&e, None, &mut c, Some(own), true);
                judge_corrected(&e, None, &mut c, Some(Correction::default()), true);
                assert!(c.verdict.as_ref().is_some_and(
                    |d| matches!(d.rule, RuleRef::Core(_)) && d.action >= Action::Quarantine
                ));
            }
        }

        /// One without a correction is held too when judging it again
        /// panics, whether or not the core held it before.
        #[test]
        fn a_panic_judging_again_without_a_correction_holds() {
            use crate::torrent_cache::PANICS_ON;
            let e = sp3_engine();
            for (at, name) in [(0xba, "Garden Tour"), (0xbb, "Rolea Lexa")] {
                let key = InfoHash([at; 20]);
                let mut c = to_commit(name, TINY, false, false);
                c.results.key = key;
                judge_all(&e, &mut c, &[]);
                PANICS_ON.lock().unwrap().push(key);
                judge_again(&e, None, std::slice::from_mut(&mut c));
                PANICS_ON.lock().unwrap().retain(|k| *k != key);
                let rule = c.verdict.as_ref().map(|d| d.rule);
                assert_eq!(rule, Some(RuleRef::Core(CoreRule::Cs0a)), "{name}");
            }
        }

        /// So is one when following a correction set since it was judged
        /// panics.
        #[tokio::test]
        async fn a_panic_following_a_correction_holds() {
            for name in ["Garden Tour", "Rolea Lexa"] {
                let mut r = rig(name, TINY, Some(NOT_JUNK));
                let mut c = to_commit(name, TINY, false, false);
                let key = c.results.key;
                let e = r.w.filter.current();
                judge_all(&e, &mut c, &[]);
                CORRECTING_PANICS.lock().unwrap().push(key);
                let all = std::slice::from_mut(&mut c);
                refresh_corrections(r.store(), &e, None, all, true, false).unwrap();
                CORRECTING_PANICS.lock().unwrap().retain(|k| *k != key);
                let rule = c.verdict.as_ref().map(|d| d.rule.id());
                assert_eq!(rule.as_deref(), Some("CS-0a"), "{name}");
            }
        }

        /// A cache's file that comes held stays held when the rules move
        /// before the commit judges it.
        #[tokio::test]
        async fn a_held_file_stays_held_when_the_rules_move() {
            for own in [None, Some(NOT_JUNK), Some(NOT_ADULT)] {
                let mut r = rig(&format!("{NAME} 1080p"), TINY, own);
                r.w.filter.update_engine(|e| reads_junk(e, 0, None));
                let crate::torrent_cache::Judged::Held { file, .. } = r.file(false).judged else {
                    panic!("not held");
                };
                r.w.filter.update_engine(|e| {
                    e.load_class_rules(&[]);
                    e.version += 1;
                });
                let source = SourceId::new(0).unwrap();
                let c = Committing::lease_free(*file, source, unix_now(), false);
                let engine = r.w.filter.current();
                let all = judge(
                    r.w.store.as_ref().unwrap(),
                    &engine,
                    AdultSources::default(),
                    None,
                    &mut Flooding::default(),
                    &r.w.have,
                    vec![c],
                );
                let d = all[0].verdict.as_ref().expect("held");
                assert_eq!(d.rule, RuleRef::Core(CoreRule::Cs5a), "{own:?}");
                assert!(all[0].adult_hold(d), "{own:?}");
            }
        }

        /// The core's hold beneath a subscribed list stands too.
        #[test]
        fn a_core_hold_stands_beneath_a_list() {
            let name = format!("{NAME} 1080p");
            let mut e = sp3_engine();
            reads_junk(&mut e, 0, None);
            let key = to_commit(&name, TINY, false, false)
                .results
                .torrent
                .info_hash;
            e.lists = vec![lodestar_filter::ListLayer {
                id: 7,
                action: Action::Drop,
                hashes: Arc::new([key.0].into_iter().collect()),
            }];
            let none = Correction::default();
            let j = judged(&e, &name, TINY, none, false, false);
            assert_eq!(j.1, Some((RuleRef::List(7), Action::Drop)), "the control");
            // An exception to the list that reads the junk score.
            let (packs, versions) = (e.packs.clone(), e.pack_versions.clone());
            let notes = e.load_rules(&lodestar_store::RuleSet {
                exceptions: vec![lodestar_store::ExceptionRow {
                    id: 1,
                    rule: "L-7".into(),
                    kind: lodestar_filter::load::KIND_QUERY,
                    value: b"junk:<1".to_vec(),
                }],
                ..Default::default()
            });
            assert!(notes.is_empty(), "{notes:?}");
            (e.packs, e.pack_versions) = (packs, versions);
            let own = crate::enrich::correction(NOT_JUNK);
            let j = judged(&e, &name, TINY, own, false, false);
            assert!(j.0 && j.2, "{j:?}");
        }

        /// The core's hold stands when the rules move and you correct the
        /// torrent while its batch waits, or right before its write.
        #[tokio::test]
        async fn a_core_hold_stands_when_both_move() {
            for waiting in [true, false] {
                for own in [NOT_JUNK, NOT_ADULT, IS_ADULT, ClassCorrection::default()] {
                    let mut r = rig(&format!("{NAME} 1080p"), TINY, None);
                    r.w.filter.update_engine(|e| reads_junk(e, 0, None));
                    let (id, filter) = (r.id, r.w.filter.clone());
                    let first = AtomicBool::new(true);
                    r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                        if !first.swap(false, Ordering::AcqRel) {
                            return None;
                        }
                        filter.update_engine(|e| {
                            e.load_class_rules(&[]);
                            e.version += 1;
                        });
                        s.bump_class_gen().unwrap();
                        s.set_correction(id, own).unwrap();
                        waiting.then(busy)
                    }));
                    r.commit().await;
                    let retry = r.retry.clone();
                    r.w.retry_retained(&retry).await;
                    assert_eq!(r.held(), Some(("CS-5a".into(), true)), "{waiting} {own:?}");
                }
            }
        }

        /// The core's hold also stands over a rule of yours when the packs
        /// are judged at the commit.
        #[test]
        fn a_core_hold_stands_at_a_flood() {
            let mut e = sp3_engine();
            reads_junk(&mut e, 0, Some("garden junk:<1"));
            let name = format!("Garden {NAME} 1080p");
            for own in [ClassCorrection::default(), NOT_JUNK] {
                let own = crate::enrich::correction(own);
                for flooded in [false, true] {
                    let j = judged(&e, &name, TINY, own, false, flooded);
                    let want = (RuleRef::Core(CoreRule::Cs5a), Action::Quarantine);
                    assert_eq!(j, (true, Some(want), true), "{own:?} {flooded}");
                }
            }
        }

        proptest::proptest! {
            #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

            /// What the child-safety core holds without your correction, it
            /// holds with any, no more weakly, and as an adult hold where it
            /// was one: whenever you make them, and when the rules move
            /// while the torrent waits.
            #[test]
            fn a_core_hold_is_one_with_any_correction(
                words in proptest::collection::vec(0..6usize, 1..14),
                size in proptest::sample::select(vec![TINY, 900 << 20]),
                tries in proptest::collection::vec(
                    (
                        proptest::option::of(proptest::bool::ANY),
                        proptest::bool::ANY,
                        0..3usize,
                    ),
                    1..5,
                ),
                source_adult in proptest::bool::ANY,
                flooded in proptest::bool::ANY,
                rules in proptest::collection::vec(
                    (
                        0..4usize,
                        proptest::option::of(proptest::sample::select(vec![
                            "garden", "junk:<1", "junk:>0",
                        ])),
                        proptest::option::of(proptest::sample::select(vec![
                            "type:adult", "junk:<1",
                        ])),
                    ),
                    1..3,
                ),
            ) {
                const WORDS: [&str; 6] =
                    ["Studiox", "Rolea", "Lexa", "Garden", "XXX", "1080p"];
                let name: Vec<&str> = words.iter().map(|w| WORDS[*w]).collect();
                let name = name.join(" ");
                let engines: Vec<Engine> = rules
                    .iter()
                    .map(|(which, drop, except)| {
                        let mut e = sp3_engine();
                        reads_junk_except(&mut e, *which, *drop, *except);
                        e
                    })
                    .collect();
                let tries: Vec<(Correction, &Engine)> = tries
                    .into_iter()
                    .map(|(adult, not_junk, n)| {
                        (Correction { adult, not_junk }, &engines[n % engines.len()])
                    })
                    .collect();
                let run = |e: &Engine, tries: &[(Correction, &Engine)]| {
                    let mut c = to_commit(&name, size, source_adult, flooded);
                    judge_all(e, &mut c, tries)
                };
                let none = |e| (Correction::default(), e);
                let uncorrected: Vec<_> = tries.iter().map(|(_, e)| none(*e)).collect();
                let plain = run(&engines[0], &uncorrected);
                let own = run(&engines[0], &tries);
                let action = |j: &Judged| j.1.as_ref().map(|d| d.1);
                if plain.0 {
                    proptest::prop_assert!(own.0, "{:?} {:?}", plain, own);
                    proptest::prop_assert!(action(&own) >= action(&plain));
                    proptest::prop_assert!(own.2 || !plain.2, "{:?} {:?}", plain, own);
                }
                // Also where a rule of yours is what's named. With nothing
                // to follow, it's the same judgment.
                let used = tries.iter().map(|t| t.1).chain([&engines[0]]);
                for e in used {
                    let mut core = e.clone();
                    core.rules = Default::default();
                    core.packs = Default::default();
                    let mut c = to_commit(&name, size, source_adult, flooded);
                    if judge_all(&core, &mut c, &[(Correction::default(), &core)]).0 {
                        let held = action(&own) >= Some(Action::Quarantine);
                        proptest::prop_assert!(held, "{:?} {:?}", plain, own);
                    }
                }
                let last = tries.last().unwrap().0;
                if last == Correction::default() {
                    proptest::prop_assert_eq!(plain, own);
                }
            }
        }

        /// A file from the torrent cache or an upload follows your
        /// correction of the torrent stored under its hash, as a fetched
        /// one does.
        #[tokio::test]
        async fn a_file_for_a_corrected_torrent_follows_the_correction() {
            for upload in [false, true] {
                for (name, own, held) in [
                    (PLAIN, None, true),
                    (PLAIN, Some(NOT_JUNK), false),
                    (PLAIN, Some(IS_ADULT), true),
                    (NAME, None, false),
                    (NAME, Some(IS_ADULT), true),
                ] {
                    let what = format!("{name} {own:?} {upload}");
                    let mut r = rig(name, TINY, own);
                    drop_rule(&r.w.filter, "junk:>0");
                    let file = r.file(upload);
                    // As the filter has it before the commit.
                    let first = matches!(file.judged, crate::torrent_cache::Judged::Held { .. });
                    assert_eq!(first, name == PLAIN, "{what}");
                    let retry = r.retry.clone();
                    r.w.commit_cache(vec![file], &retry).await;
                    let hold = r.held();
                    assert_eq!(hold.is_some(), held, "{what}");
                    if name == NAME && held {
                        assert_eq!(hold, Some(("CS-5a".into(), true)));
                    }
                    let cs = &r.w.stats.torrent_cache;
                    assert_eq!(cs.held.load(Ordering::Relaxed), u64::from(held));
                    assert_eq!(cs.existing.load(Ordering::Relaxed), u64::from(!held));
                    if !held {
                        assert_eq!(r.name(), format!("{name}.mp4"), "{what}");
                        assert_eq!(r.stored(), (false, 0), "{what}");
                    }
                }
            }
        }

        /// A held file whose judging panics each time once the rules changed
        /// stays held as it was, with a torrent stored under its hash too.
        #[tokio::test]
        async fn a_held_file_that_panics_stays_held_over_a_stored_torrent() {
            use crate::torrent_cache::PANICS_ON;
            for own in [None, Some(NOT_ADULT), Some(NOT_JUNK)] {
                // A key no other test judges.
                let mut r = rig("Panic Garden 1080p", TINY, own);
                drop_rule(&r.w.filter, "junk:>0");
                let file = r.file(false);
                // The rule goes: judged again, it would be stored.
                drop_rule(&r.w.filter, "\"no such words\"");
                PANICS_ON.lock().unwrap().push(r.key);
                let retry = r.retry.clone();
                r.w.commit_cache(vec![file], &retry).await;
                PANICS_ON.lock().unwrap().retain(|k| *k != r.key);
                assert_eq!(r.w.stats.torrent_cache.errors.load(Ordering::Relaxed), 1);
                assert!(r.held().is_some());
            }
        }

        /// One set right before its write counts too.
        #[tokio::test]
        async fn a_file_follows_a_correction_set_before_its_write() {
            for (now, held) in [(NOT_JUNK, false), (NOT_ADULT, true)] {
                let mut r = rig(PLAIN, TINY, None);
                drop_rule(&r.w.filter, "junk:>0");
                let id = r.id;
                let first = AtomicBool::new(true);
                r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                    if first.swap(false, Ordering::AcqRel) {
                        assert!(s.set_correction(id, now).unwrap());
                    }
                    None
                }));
                let file = r.file(false);
                let retry = r.retry.clone();
                r.w.commit_cache(vec![file], &retry).await;
                assert!(r.w.retained.is_none() && r.w.hold_retry.holds.is_empty());
                assert_eq!(r.held().is_some(), held);
            }
        }

        /// A Not junk correction cleared while the batch waits: your rules
        /// read the junk score again.
        #[tokio::test]
        async fn a_cleared_not_junk_is_read_by_your_rules() {
            let mut r = rig(PLAIN, TINY, Some(NOT_JUNK));
            drop_rule(&r.w.filter, "junk:>0");
            let id = r.id;
            let first = AtomicBool::new(true);
            r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                first.swap(false, Ordering::AcqRel).then(|| {
                    s.set_correction(id, ClassCorrection::default()).unwrap();
                    busy()
                })
            }));
            r.commit().await;
            assert_eq!(r.held(), None);
            let retry = r.retry.clone();
            r.w.retry_retained(&retry).await;
            assert!(r.held().is_some());
        }

        /// An adult hold stays one when your correction can't be read again.
        #[tokio::test]
        async fn a_lost_adult_hold_keeps_its_mark() {
            let mut r = rig(NAME, TINY, Some(NOT_ADULT));
            r.w.adult = AdultSources(1 << 1);
            r.w.fail_writes = Some(Arc::new(|_: &mut Store| Some(busy())));
            r.commit().await;
            let on = Arc::new(AtomicBool::new(true));
            r.store().bump_class_gen().unwrap();
            unreadable(r.store(), &on);
            let retry = r.retry.clone();
            assert!(r.w.last_try(&retry).await, "lost at the stop");
            on.store(false, Ordering::Release);
            r.w.retry_holds().await;
            assert_eq!(r.held(), Some(("CS-5a".into(), true)));
        }

        /// At the stop too, a correction set right before the write only
        /// has it tried again: the rest of the batch is stored.
        #[tokio::test]
        async fn a_correction_at_the_stop_loses_nothing() {
            let mut r = rig(PLAIN, TINY, None);
            drop_rule(&r.w.filter, "junk:>0");
            r.w.stopping = true;
            let id = r.id;
            let first = AtomicBool::new(true);
            r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                if first.swap(false, Ordering::AcqRel) {
                    s.set_correction(id, NOT_JUNK).unwrap();
                }
                None
            }));
            let own = r.verified();
            let both = vec![
                leased(&r.coordinator, own),
                leased(&r.coordinator, results_named("Another Film")),
            ];
            let key = both[1].key;
            r.w.commit(both, vec![], vec![], vec![], &r.retry).await;
            assert!(r.store().find(&key).unwrap().is_some());
            assert_eq!(r.name(), format!("{PLAIN}.mp4"));
            assert_eq!(r.held(), None);
            assert!(r.w.hold_retry.holds.is_empty());
            assert_eq!(r.w.stats.errors.load(Ordering::Relaxed), 0);
        }

        /// A promotion the batch committed before its write met a correction
        /// stands and is counted once; the rest is judged and tried again.
        #[tokio::test]
        async fn a_promotion_stands_while_the_rest_is_tried_again() {
            use lodestar_store::claims::Claims;
            for (now, held) in [(NOT_JUNK, false), (NOT_ADULT, true)] {
                let mut r = rig(PLAIN, TINY, None);
                drop_rule(&r.w.filter, "junk:>0");
                let film = results_named("Another Film");
                let key = film.key;
                let feed = r.store().register_source("feed", "1", 0).unwrap();
                let claims = Claims {
                    name: Some("Claimed".into()),
                    ..Claims::default()
                };
                r.store()
                    .put_unverified(&[lodestar_store::unverified::NewUnverified {
                        network: Network::Bt,
                        key: &key.0,
                        source: feed,
                        private_source: false,
                        claims: Some(&claims),
                        at: 1,
                    }])
                    .unwrap();
                let id = r.id;
                let tries = Arc::new(AtomicU64::new(0));
                let n = tries.clone();
                r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                    if n.fetch_add(1, Ordering::Relaxed) == 0 {
                        assert!(s.set_correction(id, now).unwrap());
                    } else {
                        assert!(s.find(&key).unwrap().is_some(), "promoted");
                    }
                    None
                }));
                let own = r.verified();
                let both = vec![leased(&r.coordinator, own), leased(&r.coordinator, film)];
                r.w.commit(both, vec![], vec![], vec![], &r.retry).await;
                assert_eq!(tries.load(Ordering::Relaxed), 2);
                assert!(r.w.retained.is_none() && r.w.hold_retry.holds.is_empty());
                assert_eq!(r.w.stats.errors.load(Ordering::Relaxed), 0);
                assert_eq!(r.w.stats.unverified.promoted.load(Ordering::Relaxed), 1);
                assert!(r.store().unverified(Network::Bt, &key.0).unwrap().is_none());
                assert!(r.store().find(&key).unwrap().is_some());
                assert_eq!(r.held().is_some(), held);
            }
        }

        /// A write that keeps meeting corrections is tried so many times at
        /// once, then waits, counted as one failed write.
        #[tokio::test]
        async fn a_write_that_keeps_meeting_corrections_waits() {
            let mut r = rig(PLAIN, TINY, None);
            drop_rule(&r.w.filter, "junk:>0");
            let tries = Arc::new(AtomicU64::new(0));
            let n = tries.clone();
            r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                n.fetch_add(1, Ordering::Relaxed);
                s.bump_class_gen().unwrap();
                None
            }));
            r.commit().await;
            assert_eq!(tries.load(Ordering::Relaxed), CORRECTION_TRIES as u64);
            assert!(r.w.retained.is_some(), "waits to be tried again");
            assert_eq!(r.w.stats.errors.load(Ordering::Relaxed), 1);
            assert_eq!(r.held(), None);
            r.w.fail_writes = None;
            let retry = r.retry.clone();
            r.w.retry_retained(&retry).await;
            assert!(r.w.retained.is_none());
            assert!(r.held().is_some());
        }

        /// A correction cleared while the batch waits leaves nothing of it
        /// in what the write stores.
        #[tokio::test]
        async fn a_cleared_correction_is_gone_from_the_record() {
            let mut r = rig(PLAIN, TINY, Some(NOT_JUNK));
            let id = r.id;
            let first = AtomicBool::new(true);
            r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                first.swap(false, Ordering::AcqRel).then(|| {
                    s.set_correction(id, ClassCorrection::default()).unwrap();
                    busy()
                })
            }));
            r.commit().await;
            let retry = r.retry.clone();
            r.w.retry_retained(&retry).await;
            assert_eq!(r.name(), format!("{PLAIN}.mp4"));
            assert!(r.stored().1 > 0);
        }

        /// SP-3 as counted at the commit is judged on the reading your
        /// correction gives, when it's read with the batch and later.
        #[test]
        fn the_commit_rules_read_your_correction() {
            let mut e = sp3_engine();
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            // Lets through what isn't adult, whatever a pack says.
            store.add_allow("-type:adult").unwrap();
            let (packs, versions) = (e.packs.clone(), e.pack_versions.clone());
            e.load_rules(&store.rule_set().unwrap());
            (e.packs, e.pack_versions) = (packs, versions);
            let flooded = || {
                let mut c = committing(results_named("Garden Tour"), SourceId::new(1).unwrap());
                c.at.flood = Some(lodestar_filter::flood::Level::Demote);
                c
            };
            let adult = crate::enrich::correction(IS_ADULT);
            let none = Correction::default();
            let sp3 = (
                RuleRef::Pack(lodestar_filter::PackRule::Sp3),
                Action::Demote,
            );
            let plain = judge_all(&e, &mut flooded(), &[(none, &e)]);
            assert_eq!(plain.1, None, "the control");
            for tries in [vec![(adult, &e)], vec![(none, &e), (adult, &e)]] {
                let v = judge_all(&e, &mut flooded(), &tries);
                assert_eq!(v.1, Some(sp3));
            }
        }

        const CASES: u32 = 192;

        /// Your rules as the two stores have them, by the shapes that decide
        /// what reaches the core: an entry that reads the junk score, a rule
        /// that drops and an exception to CS-4a.
        type Rules = (usize, Option<&'static str>, Option<&'static str>);

        /// What happens around one try of the write.
        #[derive(Debug, Clone)]
        struct Try {
            /// Before it, and right before its transaction.
            before: Moves,
            within: Moves,
            fails: bool,
            /// The lease moves, or the server restarts and the torrent is
            /// fetched again.
            lease_moves: bool,
            restarts: bool,
        }

        #[derive(Debug, Clone, Default)]
        struct Moves {
            rules: Option<Rules>,
            own: Option<ClassCorrection>,
        }

        #[derive(Debug, Clone)]
        struct Script {
            name: &'static str,
            /// Fetched, a cache's file or an upload.
            way: usize,
            rules: Rules,
            own: ClassCorrection,
            tries: Vec<Try>,
            /// Judging a held file again panics the first time.
            panics: bool,
            /// The batch is lost at the end rather than written.
            lost: bool,
        }

        impl Rig {
            fn moves(&mut self, m: &Moves, corrects: bool) {
                if let Some((which, drop, except)) = m.rules {
                    self.w.filter.update_engine(|e| {
                        e.load_class_rules(&[]);
                        reads_junk_except(e, which, drop, except);
                    });
                    self.store().bump_class_gen().unwrap();
                }
                if let Some(own) = m.own.filter(|_| corrects) {
                    let id = self.id;
                    self.store().set_correction(id, own).unwrap();
                }
            }
        }

        /// Plays `s` through the writer. The rows under the torrent's hash
        /// as the store has them then: each hold's rule and whether it's an
        /// adult hold, and whether the torrent is still stored.
        async fn play(s: &Script, corrects: bool) -> (Option<(String, bool)>, bool) {
            let mut r = rig(s.name, TINY, corrects.then_some(s.own));
            let first = Moves {
                rules: Some(s.rules),
                own: None,
            };
            r.moves(&first, corrects);
            let retry = r.retry.clone();
            // A file is judged before the first try, a fetched one at it.
            let mut file = (s.way > 0).then(|| r.file(s.way == 2));
            let mut begun = false;
            for t in &s.tries {
                r.moves(&t.before, corrects);
                let (filter, id) = (r.w.filter.clone(), r.id);
                let (within, fails) = (t.within.clone(), t.fails);
                let armed = AtomicBool::new(true);
                r.w.fail_writes = Some(Arc::new(move |s: &mut Store| {
                    if !armed.swap(false, Ordering::AcqRel) {
                        return fails.then(busy);
                    }
                    if let Some((which, drop, except)) = within.rules {
                        filter.update_engine(|e| {
                            e.load_class_rules(&[]);
                            reads_junk_except(e, which, drop, except);
                        });
                        s.bump_class_gen().unwrap();
                    }
                    if let Some(own) = within.own.filter(|_| corrects) {
                        s.set_correction(id, own).unwrap();
                    }
                    fails.then(busy)
                }));
                if begun {
                    r.w.retry_retained(&retry).await;
                } else if let Some(file) = file.take() {
                    use crate::torrent_cache::{Judged, PANICS_ONCE};
                    let stale = matches!(
                        &file.judged,
                        Judged::Held { version, .. } if *version != r.w.filter.current().version
                    );
                    if s.panics && stale {
                        PANICS_ONCE.lock().unwrap().push((r.key, 0));
                    }
                    r.w.commit_cache(vec![file], &retry).await;
                } else {
                    r.commit().await;
                }
                begun = r.w.retained.is_some();
                if !begun {
                    break;
                }
                if t.restarts {
                    r.w.retained = None;
                    r.w.hold_retry = HoldRetry::default();
                    r.coordinator = Arc::new(Coordinator::new(1, 600, Arc::default()));
                    r.w.coordinator = r.coordinator.clone();
                    begun = false;
                } else if t.lease_moves {
                    for c in &mut r.w.retained.as_mut().unwrap().batch.committing {
                        c.results.token.0 += u64::from(c.leased);
                    }
                }
            }
            if s.lost {
                r.w.fail_writes = Some(Arc::new(|_: &mut Store| Some(busy())));
                r.w.last_try(&retry).await;
            }
            r.w.fail_writes = None;
            r.w.retry_retained(&retry).await;
            r.w.hold_retry.backoff.retry_due(i64::MAX);
            r.w.retry_holds().await;
            let id = r.id;
            let stored = r.store().torrent_any(id).unwrap().is_some();
            (r.held(), stored)
        }

        /// Scripts, mostly of what decides whether a core hold is found and
        /// then lost: rules that make the core hold it, alone or beneath a
        /// rule that drops, which then go, and a correction that lifts one.
        fn scripts() -> impl proptest::strategy::Strategy<Value = Script> {
            use proptest::prelude::*;
            const DROPS: Option<&str> = Some("junk:>0");
            let any = || {
                (
                    0..4usize,
                    prop::sample::select(vec![None, DROPS, Some("junk:<1")]),
                    prop::sample::select(vec![None, DROPS, Some("type:adult")]),
                )
            };
            let first = prop_oneof![
                3 => Just((0, None, None)),
                3 => Just((0, DROPS, None)),
                2 => any(),
            ];
            let then = move || {
                prop_oneof![
                    3 => Just((3, None, None)),
                    3 => Just((3, DROPS, None)),
                    2 => any(),
                ]
            };
            let own = || {
                prop_oneof![
                    5 => Just(NOT_JUNK),
                    3 => Just(NOT_ADULT),
                    1 => Just(IS_ADULT),
                    1 => Just(ClassCorrection::default()),
                ]
            };
            let moves = move || {
                (
                    prop::option::weighted(0.5, then()),
                    prop::option::weighted(0.25, own()),
                )
                    .prop_map(|(rules, own)| Moves { rules, own })
            };
            let tries = (moves(), moves(), 0..5u8, 0..10u8, 0..10u8).prop_map(
                |(before, within, fails, lease, restart)| Try {
                    before,
                    within,
                    fails: fails > 0,
                    lease_moves: lease == 0,
                    restarts: restart == 0,
                },
            );
            let name = prop_oneof![
                4 => Just("Studiox Rolea one two three four five six seven eight nine Lexa 1080p Play"),
                1 => Just("Rolea Lexa 1080p Play"),
                1 => Just("Garden Tour 1080p Play"),
            ];
            (
                name,
                0..3usize,
                first,
                own(),
                prop::collection::vec(tries, 1..4),
                0..4u8,
                0..5u8,
            )
                .prop_map(|(name, way, rules, own, tries, panics, lost)| Script {
                    name,
                    way,
                    rules,
                    own,
                    tries,
                    panics: panics > 0,
                    lost: lost == 0,
                })
        }

        proptest::proptest! {
            #![proptest_config(proptest::prelude::ProptestConfig::with_cases(CASES))]

            /// The same script on a store with your corrections and on one
            /// without any: what the child-safety core holds in the second,
            /// it holds in the first, as an adult hold where it was one, and
            /// the torrent is gone from both. A third has neither
            /// corrections nor rules that drop, so it shows the core's hold
            /// where one of those rules is what's named: the first holds
            /// that torrent too. With no correction but Not adult, which lifts
            /// none of these rules, one that drops it still does.
            #[test]
            fn the_core_holds_the_same_with_corrections(s in scripts()) {
                let run = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let mut core = s.clone();
                core.rules.1 = None;
                for t in &mut core.tries {
                    for m in [&mut t.before, &mut t.within] {
                        if let Some(rules) = &mut m.rules {
                            rules.1 = None;
                        }
                    }
                }
                let (with, without, alone) = run.block_on(async {
                    let (with, without) = (play(&s, true).await, play(&s, false).await);
                    (with, without, play(&core, false).await)
                });
                let by_core = |p: &(Option<(String, bool)>, bool)| {
                    p.0.as_ref().filter(|h| h.0.starts_with("CS-")).cloned()
                };
                if let Some((_, adult)) = by_core(&without) {
                    let held = by_core(&with);
                    proptest::prop_assert!(held.is_some(), "{:?} {:?}", with, without);
                    let kept = held.unwrap().1;
                    proptest::prop_assert!(kept || !adult, "{:?} {:?}", with, without);
                }
                let lifts = |own: &ClassCorrection| *own != NOT_ADULT;
                let mut owns = s.tries.iter().flat_map(|t| [&t.before.own, &t.within.own]);
                let yours = |p: &(Option<(String, bool)>, bool)| {
                    p.0.as_ref().is_some_and(|h| h.0.starts_with("U-"))
                };
                if yours(&without) && !lifts(&s.own) && !owns.any(|o| o.as_ref().is_some_and(lifts)) {
                    proptest::prop_assert!(yours(&with), "{:?} {:?}", with, without);
                }
                if by_core(&alone).is_some() {
                    let gone = with.0.is_some() && !with.1;
                    proptest::prop_assert!(gone, "{:?} {:?} {:?}", with, without, alone);
                }
            }
        }

        /// Of two rows under a hybrid's hashes, only the one a commit
        /// rewrites lends it its correction.
        #[test]
        fn only_the_rewritten_rows_correction_counts() {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let mut r = results_named("Garden Tour");
            let v2 = lodestar_metainfo::InfoHashV2([7; 32]);
            r.torrent.info_hash_v2 = Some(v2);
            let keys: Vec<InfoHash> = r.torrent.swarm_hashes().collect();
            assert_eq!(keys.len(), 2);
            let raw = raw_of("Imported Text", 1 << 20);
            let ids: Vec<i64> = keys
                .iter()
                .map(|key| {
                    let mut info = Info::parse(&raw).unwrap();
                    info.v1 = Some(*key);
                    store
                        .insert(&[lodestar_store::NewTorrent {
                            info: &info,
                            raw_info: None,
                            discovered_at: 1,
                            metadata_at: 1,
                            extra_flags: flags::IMPORTED,
                            source: SourceId::new(0).unwrap(),
                        }])
                        .unwrap()[0]
                        .id()
                })
                .collect();
            assert_ne!(ids[0], ids[1]);
            store.set_correction(ids[1], IS_ADULT).unwrap();
            assert_eq!(
                own_correction(&store, &swarm_hashes(&r)).unwrap(),
                Correction::default()
            );
            store.set_correction(ids[0], NOT_JUNK).unwrap();
            let own = own_correction(&store, &swarm_hashes(&r)).unwrap();
            assert!(own.not_junk && own.adult.is_none());
            // A row reached by a v2 hash it only claims isn't rewritten.
            let c = store.connection();
            c.execute("DELETE FROM torrents WHERE id = ?1", [ids[1]])
                .unwrap();
            c.execute(
                "UPDATE torrents SET info_hash = zeroblob(20), info_hash_v2 = ?2 WHERE id = ?1",
                lodestar_store::rusqlite::params![ids[0], &v2.0[..]],
            )
            .unwrap();
            assert_eq!(store.find(&keys[1]).unwrap(), Some(ids[0]));
            assert_eq!(
                own_correction(&store, &swarm_hashes(&r)).unwrap(),
                Correction::default()
            );
        }
    }
}
