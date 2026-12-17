//! The crawler gate's counters (owner-decisions §2.25): unique infohashes
//! whose info dictionary was fetched and verified from the network in
//! this run and committed as new, the same records once the search index
//! has committed them, and every excluded outcome on its own, so a
//! stricter filter can't pass for a faster crawler.
//!
//! - **Counted at commit points only:** the writer's transaction (new,
//!   already stored, filtered, quarantined, rediscovered, duplicate,
//!   store failed), the prepare stage's terminal losses (invalid
//!   metainfo, the floor's hash list) and the pool's terminal loss of a
//!   key to bad data (failed verification). Never per fetch attempt.
//! - **Searchable** is known only at the index's commit, which reports
//!   the highest id it made searchable ([`GateStats::searchable`]). The
//!   writer hands each new id and its first sighting over a bounded
//!   channel; the commit drains it into a bounded queue and counts the
//!   ids at or below its watermark. Memory never grows with the DHT: at
//!   either bound the latency measurement is dropped and counted
//!   ([`GateStats::dropped`]), but the record still counts as searchable
//!   once a commit passes the highest id dropped.
//! - **A record can be counted one index commit late:** one handed over
//!   while a commit is draining waits for the next commit that adds
//!   documents. Never twice, and never lost.
//! - **Backlog regime** (X-latency-searchable, owner-decisions §2.115):
//!   a second histogram, [`GateStats::backlog_latency`], holds the samples
//!   that met the pool's admission backlog: first seen while it held, or
//!   one began before they became searchable, by the pool's
//!   [`BacklogTimeline`] as it stands when each is counted. The clear
//!   regime, samples that never met one, is the total less it. Dropped
//!   measurements split the same way ([`GateStats::backlog_dropped`]). A
//!   backlog's start is dated back to when its oldest waiter was queued,
//!   about 120 s before the pool notices it, so a record that became
//!   searchable in between was counted as clear: at most one such window
//!   per backlog, which can move the clear p95 either way. The timeline is the local
//!   pool's: with remote workers, their own backlogs don't show here.
//! - **Observation only:** one relaxed atomic per event, and the writer
//!   never takes the gate's queue lock (the channel is lock-free). Only
//!   when it counts a record the index already reached, or drops one at a
//!   full channel, does it take the backlog timeline's lock, briefly and
//!   without copying. The queue's lock is taken once per index commit, on
//!   the indexer's thread, and nothing else contends for it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use lodestar_sources::pool::backlog::{BacklogTimeline, met_backlog};

/// Where a new verified record came from. Imports get their own origin
/// when the server's writer commits them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Origin {
    /// A key the crawl discovered: the gate's numerator.
    Network = 0,
    /// A start-time refetch of an incomplete import that stored a new row
    /// because the imported row was deleted before the fetch committed.
    Recovery = 1,
}

/// Every origin, with its label.
pub const ORIGINS: [(Origin, &str); 2] =
    [(Origin::Network, "network"), (Origin::Recovery, "recovery")];

/// An outcome that doesn't count towards the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Excluded {
    /// Fetched and verified, but the store already had it.
    AlreadyStored = 0,
    /// A stored torrent seen again (not fetched).
    Rediscovered = 1,
    /// Dropped by a content filter rule or the floor's hash list.
    Filtered = 2,
    /// Held in quarantine by a content filter rule.
    Quarantined = 3,
    /// Hashed to the key but isn't usable metainfo.
    InvalidMetainfo = 4,
    /// The pool gave the key up, and its last fetch failure was metadata
    /// that didn't hash to it (`FailureKind::HashMismatch`). A protocol or
    /// handshake violation is the same funnel loss but not counted here.
    FailedVerification = 5,
    /// A result under a lease that was no longer current: the key's
    /// current holder delivers it.
    Duplicate = 6,
    /// The store transaction failed; the batch was lost.
    StoreFailed = 7,
    /// Fetched, but every source that found it was disabled or purged by
    /// the time it was written, so it wasn't stored (SRC-14b,
    /// `Inserted::Refused`).
    SourceStopped = 8,
}

/// Every excluded outcome, with its `reason` label.
pub const EXCLUDED: [(Excluded, &str); 9] = [
    (Excluded::AlreadyStored, "already_stored"),
    (Excluded::Rediscovered, "rediscovered"),
    (Excluded::Filtered, "filtered"),
    (Excluded::Quarantined, "quarantined"),
    (Excluded::InvalidMetainfo, "invalid_metainfo"),
    (Excluded::FailedVerification, "failed_verification"),
    (Excluded::Duplicate, "duplicate"),
    (Excluded::StoreFailed, "store_failed"),
    (Excluded::SourceStopped, "source_stopped"),
];

/// Discovery-to-searchable bucket bounds, in seconds (`le`). The
/// timestamps are whole unix seconds, so the lowest bucket is 1 s.
pub const LATENCY_BUCKETS: [u64; 12] = [1, 2, 5, 10, 30, 60, 120, 300, 600, 1800, 3600, 7200];

/// New ids handed from the writer and not yet drained.
const CHANNEL: usize = 4096;
/// New ids waiting for the index: 24 bytes each, about 1.5 MiB at most.
const WAITING: usize = 65_536;

/// A fixed-bucket histogram; each bucket counts its own range (the
/// render makes them cumulative).
#[derive(Debug, Default)]
pub struct Histogram {
    /// Per bound in [`LATENCY_BUCKETS`], then the overflow.
    buckets: [AtomicU64; LATENCY_BUCKETS.len() + 1],
    sum: AtomicU64,
}

impl Histogram {
    pub fn observe(&self, secs: u64) {
        self.observe_with(secs, Ordering::Relaxed);
    }

    /// [`Histogram::observe`] for a histogram that holds a subset of
    /// another's samples, observed after them: with Release here and
    /// [`Histogram::cumulative_acquire`] on the reader, who reads this one
    /// first, the subset never reads larger than the whole.
    pub fn observe_release(&self, secs: u64) {
        self.observe_with(secs, Ordering::Release);
    }

    fn observe_with(&self, secs: u64, order: Ordering) {
        let i = LATENCY_BUCKETS.partition_point(|&le| le < secs);
        self.buckets[i].fetch_add(1, order);
        self.sum.fetch_add(secs, order);
    }

    /// Cumulative counts per bound in [`LATENCY_BUCKETS`], then `+Inf`.
    pub fn cumulative(&self) -> [u64; LATENCY_BUCKETS.len() + 1] {
        self.cumulative_with(Ordering::Relaxed)
    }

    /// [`Histogram::cumulative`], pairing [`Histogram::observe_release`].
    pub fn cumulative_acquire(&self) -> [u64; LATENCY_BUCKETS.len() + 1] {
        self.cumulative_with(Ordering::Acquire)
    }

    fn cumulative_with(&self, order: Ordering) -> [u64; LATENCY_BUCKETS.len() + 1] {
        let mut out = [0; LATENCY_BUCKETS.len() + 1];
        let mut total = 0;
        for (o, b) in out.iter_mut().zip(&self.buckets) {
            total += b.load(order);
            *o = total;
        }
        out
    }

    /// [`Histogram::sum`], pairing [`Histogram::observe_release`].
    pub fn sum_acquire(&self) -> u64 {
        self.sum.load(Ordering::Acquire)
    }

    pub fn sum(&self) -> u64 {
        self.sum.load(Ordering::Relaxed)
    }
}

/// A new record waiting to become searchable.
#[derive(Debug, Clone, Copy)]
struct Pending {
    id: i64,
    first_seen: i64,
    origin: Origin,
}

#[derive(Debug)]
struct Waiting {
    rx: Receiver<Pending>,
    queue: VecDeque<Pending>,
    limit: usize,
}

/// The gate's counters (see the module docs).
#[derive(Debug)]
pub struct GateStats {
    /// Unix seconds this run started: a key first seen in an earlier run
    /// (restored from the fetch queue) was first seen in this one then.
    started_at: i64,
    new_verified: [AtomicU64; ORIGINS.len()],
    searchable_new: [AtomicU64; ORIGINS.len()],
    excluded: [AtomicU64; EXCLUDED.len()],
    pub latency: Histogram,
    /// Measurements dropped because a bound was full.
    pub dropped: AtomicU64,
    /// Of [`GateStats::latency`], the samples that met a backlog.
    pub backlog_latency: Histogram,
    /// Of [`GateStats::dropped`], those that had met a backlog when dropped.
    pub backlog_dropped: AtomicU64,
    /// The pool's backlog timeline, once the pipeline hands it over;
    /// without it every sample is the clear regime's.
    backlog: OnceLock<Arc<BacklogTimeline>>,
    /// Whether an index reports its commits; until one does, the writer
    /// hands nothing over (with search off nothing becomes searchable).
    following: AtomicBool,
    /// The highest id an index commit has reported searchable.
    through: AtomicI64,
    /// Records whose measurement was dropped, per origin, not yet
    /// counted searchable, and the highest id among them.
    dropped_pending: [AtomicU64; ORIGINS.len()],
    dropped_max_id: AtomicI64,
    tx: SyncSender<Pending>,
    waiting: Mutex<Waiting>,
}

impl Default for GateStats {
    fn default() -> Self {
        GateStats::new(0)
    }
}

impl GateStats {
    pub fn new(started_at: i64) -> GateStats {
        GateStats::with_bounds(started_at, CHANNEL, WAITING)
    }

    fn with_bounds(started_at: i64, channel: usize, waiting: usize) -> GateStats {
        let (tx, rx) = sync_channel(channel);
        GateStats {
            started_at,
            new_verified: Default::default(),
            searchable_new: Default::default(),
            excluded: Default::default(),
            latency: Histogram::default(),
            dropped: AtomicU64::new(0),
            backlog_latency: Histogram::default(),
            backlog_dropped: AtomicU64::new(0),
            backlog: OnceLock::new(),
            following: AtomicBool::new(false),
            tx,
            waiting: Mutex::new(Waiting {
                rx,
                queue: VecDeque::with_capacity(waiting.min(1024)),
                limit: waiting,
            }),
            through: AtomicI64::new(i64::MIN),
            dropped_pending: Default::default(),
            dropped_max_id: AtomicI64::new(i64::MIN),
        }
    }

    pub fn new_verified(&self, origin: Origin) -> u64 {
        self.new_verified[origin as usize].load(Ordering::Relaxed)
    }

    pub fn searchable_new(&self, origin: Origin) -> u64 {
        self.searchable_new[origin as usize].load(Ordering::Relaxed)
    }

    pub fn excluded(&self, reason: Excluded) -> u64 {
        self.excluded[reason as usize].load(Ordering::Relaxed)
    }

    pub fn exclude(&self, reason: Excluded, n: u64) {
        if n > 0 {
            self.excluded[reason as usize].fetch_add(n, Ordering::Relaxed);
        }
    }

    /// The writer committed `id` as new at `now`; its key was first
    /// discovered at `discovered_at` (both unix seconds).
    pub fn committed_new(&self, origin: Origin, id: i64, discovered_at: i64, now: i64) {
        self.new_verified[origin as usize].fetch_add(1, Ordering::Relaxed);
        if !self.following.load(Ordering::Relaxed) {
            return;
        }
        let pending = Pending {
            id,
            first_seen: discovered_at.max(self.started_at),
            origin,
        };
        // The index may have committed it before the writer got here (it
        // follows SQLite, not this channel): searchable now.
        if id <= self.through.load(Ordering::Relaxed) {
            let met = self.met(pending.first_seen, now);
            self.count_searchable(pending, now, met);
            return;
        }
        match self.tx.try_send(pending) {
            Ok(()) => {}
            Err(TrySendError::Full(p)) => {
                let met = self.met(p.first_seen, now);
                self.drop_measurement(p, met);
            }
            // The receiver lives in `self`.
            Err(TrySendError::Disconnected(_)) => unreachable!("gate receiver dropped"),
        }
    }

    /// X-latency-searchable: classify samples by the pool's backlog
    /// timeline from now on. The first call wins.
    pub fn watch_backlog(&self, timeline: Arc<BacklogTimeline>) {
        let _ = self.backlog.set(timeline);
    }

    /// The backlog timeline's transitions now, or none: one copy per index
    /// commit.
    fn regime(&self) -> Vec<(i64, bool)> {
        self.backlog.get().map_or_else(Vec::new, |t| t.snapshot())
    }

    /// Whether a key first seen at `from` had met a backlog by `to`, for
    /// the writer's one key: no timeline, no lock.
    fn met(&self, from: i64, to: i64) -> bool {
        self.backlog.get().is_some_and(|t| t.met(from, to))
    }

    /// From now on the writer hands new ids over for
    /// [`GateStats::searchable`]. Call it once an index reports commits.
    pub fn follow(&self) {
        self.following.store(true, Ordering::Relaxed);
    }

    /// An index commit made every id up to `through` searchable at `at`
    /// (unix seconds). Runs on the indexer's thread; it never waits on
    /// the writer.
    pub fn searchable(&self, through: i64, at: i64) {
        let regime = self.regime();
        let mut w = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let Waiting { rx, queue, limit } = &mut *w;
        while let Ok(p) = rx.try_recv() {
            // The oldest gives way: the measurement is lost, not the
            // memory bound.
            if queue.len() == *limit
                && let Some(old) = queue.pop_front()
            {
                self.drop_measurement(old, met_backlog(&regime, old.first_seen, at));
            }
            queue.push_back(p);
        }
        queue.retain(|&p| {
            if p.id > through {
                return true;
            }
            self.count_searchable(p, at, met_backlog(&regime, p.first_seen, at));
            false
        });
        self.through.fetch_max(through, Ordering::Relaxed);
        // Dropped measurements still count, once the index passes them.
        // A record dropped while this runs may be counted one commit
        // early; never twice.
        if self.dropped_max_id.load(Ordering::Relaxed) <= through {
            for (pending, total) in self.dropped_pending.iter().zip(&self.searchable_new) {
                let n = pending.swap(0, Ordering::Relaxed);
                if n > 0 {
                    total.fetch_add(n, Ordering::Relaxed);
                }
            }
        }
    }

    /// The bound was full: the latency is lost, the count is kept.
    /// `met`: whether it had met a backlog by the time it was dropped.
    fn drop_measurement(&self, p: Pending, met: bool) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        // After the total, Release: a reader that loads this first, with
        // Acquire, never sees it larger than the total.
        if met {
            self.backlog_dropped.fetch_add(1, Ordering::Release);
        }
        self.dropped_max_id.fetch_max(p.id, Ordering::Relaxed);
        self.dropped_pending[p.origin as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// `met`: whether it had met a backlog by `at`.
    fn count_searchable(&self, p: Pending, at: i64, met: bool) {
        self.searchable_new[p.origin as usize].fetch_add(1, Ordering::Relaxed);
        // The crawl's latency only. A clock stepped back reads as 0, never
        // as a huge wait.
        if p.origin == Origin::Network {
            let waited = u64::try_from(at - p.first_seen).unwrap_or(0);
            self.latency.observe(waited);
            if met {
                self.backlog_latency.observe_release(waited);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_lands_in_the_first_bucket_at_or_above_it() {
        // Virtual time: the first sighting and the commit are given.
        let g = GateStats::new(1_000);
        g.follow();
        for (id, waited) in [
            (1, 0),
            (2, 1),
            (3, 2),
            (4, 3),
            (5, 3600),
            (6, 3601),
            (7, 99_999),
        ] {
            g.committed_new(Origin::Network, id, 1_000, 1_000);
            g.searchable(id, 1_000 + waited);
        }
        let c = g.latency.cumulative();
        let at = |le: u64| c[LATENCY_BUCKETS.iter().position(|&b| b == le).unwrap()];
        assert_eq!(at(1), 2, "0 s and 1 s");
        assert_eq!(at(2), 3);
        assert_eq!(at(5), 4);
        assert_eq!(at(1800), 4);
        assert_eq!(at(3600), 5);
        assert_eq!(at(7200), 6);
        assert_eq!(c[LATENCY_BUCKETS.len()], 7, "+Inf");
        assert_eq!(g.latency.sum(), 1 + 2 + 3 + 3600 + 3601 + 99_999);
        assert_eq!(g.searchable_new(Origin::Network), 7);
    }

    #[test]
    fn a_recovered_record_is_counted_apart_from_the_network() {
        let g = GateStats::new(1_000);
        g.follow();
        g.committed_new(Origin::Network, 1, 1_000, 1_000);
        g.committed_new(Origin::Recovery, 2, 1_000, 1_000);
        g.searchable(2, 1_010);
        assert_eq!(g.new_verified(Origin::Network), 1);
        assert_eq!(g.new_verified(Origin::Recovery), 1);
        assert_eq!(g.searchable_new(Origin::Network), 1);
        assert_eq!(g.searchable_new(Origin::Recovery), 1);
        // The latency is the crawl's only.
        assert_eq!(g.latency.cumulative()[LATENCY_BUCKETS.len()], 1);
    }

    #[test]
    fn a_key_from_an_earlier_run_is_first_seen_at_this_runs_start() {
        let g = GateStats::new(5_000);
        g.follow();
        // Restored from the fetch queue: discovered in the last run.
        g.committed_new(Origin::Network, 1, 10, 5_001);
        g.searchable(1, 5_004);
        assert_eq!(g.latency.sum(), 4);
        // A clock stepped back reads 0.
        g.committed_new(Origin::Network, 2, 6_000, 6_000);
        g.searchable(2, 5_500);
        assert_eq!(g.latency.sum(), 4);
        assert_eq!(g.latency.cumulative()[0], 1);
    }

    #[test]
    fn only_ids_the_index_reached_are_searchable() {
        let g = GateStats::new(0);
        g.follow();
        for id in [3, 1, 2, 5] {
            g.committed_new(Origin::Network, id, 0, 0);
        }
        g.searchable(2, 10);
        assert_eq!(g.searchable_new(Origin::Network), 2);
        g.searchable(4, 10);
        assert_eq!(g.searchable_new(Origin::Network), 3);
        // Committed after the index already reached it: searchable at once.
        g.committed_new(Origin::Network, 4, 0, 7);
        assert_eq!(g.searchable_new(Origin::Network), 4);
        g.searchable(5, 10);
        assert_eq!(g.searchable_new(Origin::Network), 5);
        assert_eq!(g.new_verified(Origin::Network), 5);
        assert_eq!(g.latency.sum(), 10 * 4 + 7);
    }

    #[test]
    fn without_an_index_nothing_waits() {
        let g = GateStats::with_bounds(0, 1, 1);
        for id in 1..=10 {
            g.committed_new(Origin::Network, id, 0, 0);
        }
        assert_eq!(g.new_verified(Origin::Network), 10);
        assert_eq!(g.dropped.load(Ordering::Relaxed), 0);
        g.searchable(10, 1);
        assert_eq!(g.searchable_new(Origin::Network), 0);
    }

    #[test]
    fn both_bounds_drop_and_count() {
        let g = GateStats::with_bounds(0, 2, 3);
        g.follow();
        // The channel holds two; the third is dropped.
        for id in 1..=3 {
            g.committed_new(Origin::Network, id, 0, 0);
        }
        assert_eq!(g.dropped.load(Ordering::Relaxed), 1);
        g.searchable(0, 0);
        // Drained to the queue (2 of 3), then two more: the oldest gives way.
        for id in 4..=5 {
            g.committed_new(Origin::Network, id, 0, 0);
        }
        g.searchable(0, 0);
        assert_eq!(g.dropped.load(Ordering::Relaxed), 2);
        // Dropped ids 3 (channel) and 1 (evicted): counted only once a
        // commit passes the highest of them, without a latency.
        g.searchable(2, 0);
        assert_eq!(g.searchable_new(Origin::Network), 1, "id 2 only");
        g.searchable(5, 0);
        assert_eq!(g.searchable_new(Origin::Network), 5);
        assert_eq!(g.latency.cumulative()[LATENCY_BUCKETS.len()], 3);
        assert_eq!(g.new_verified(Origin::Network), 5);
        g.searchable(9, 0);
        assert_eq!(g.searchable_new(Origin::Network), 5, "counted once");
    }

    /// X-latency-searchable: a sample goes to the backlog histogram when it
    /// met a backlog by the pool's timeline (seen in one, or one began
    /// before it was searchable); the clear regime is the total less it,
    /// buckets, sum and count alike.
    #[test]
    fn samples_that_met_a_backlog_count_in_both_histograms() {
        let g = GateStats::new(1_000);
        g.follow();
        let timeline = Arc::new(BacklogTimeline::default());
        // Before the timeline is handed over, everything is clear.
        g.committed_new(Origin::Network, 1, 1_000, 1_000);
        g.searchable(1, 1_010);
        g.watch_backlog(timeline.clone());
        timeline.record(2_000, true);
        timeline.record(3_000, false);
        for (id, seen, waited) in [
            (2, 1_500, 30),  // clear
            (3, 2_000, 60),  // backlog from its first second
            (4, 2_999, 700), // backlog, searchable after it ended
            (5, 3_000, 5),   // clear again
            (7, 1_900, 200), // clear when seen, but a backlog began first
        ] {
            g.committed_new(Origin::Network, id, seen, seen);
            g.searchable(id, seen + waited);
        }
        // A recovery is never a latency sample, in either histogram.
        g.committed_new(Origin::Recovery, 6, 2_500, 2_500);
        g.searchable(6, 2_600);
        let (all, backlog) = (g.latency.cumulative(), g.backlog_latency.cumulative());
        let at = |c: &[u64], le: u64| c[LATENCY_BUCKETS.iter().position(|&b| b == le).unwrap()];
        assert_eq!(all[LATENCY_BUCKETS.len()], 6);
        assert_eq!(backlog[LATENCY_BUCKETS.len()], 3, "ids 3, 4 and 7");
        assert_eq!(
            (at(&backlog, 60), at(&backlog, 300), at(&backlog, 1800)),
            (1, 2, 3)
        );
        assert_eq!(g.backlog_latency.sum(), 60 + 700 + 200);
        // Clear = total - backlog: ids 1, 2 and 5.
        assert_eq!(at(&all, 30) - at(&backlog, 30), 3);
        assert_eq!(g.latency.sum() - g.backlog_latency.sum(), 10 + 30 + 5);
    }

    /// The writer's own path: a record the index reached before the writer
    /// got to it is counted there, and split by regime the same way.
    #[test]
    fn a_record_the_index_reached_first_is_split_by_regime_too() {
        let g = GateStats::new(0);
        g.follow();
        let timeline = Arc::new(BacklogTimeline::default());
        timeline.record(100, true);
        g.watch_backlog(timeline);
        g.searchable(10, 50);
        // Seen at 80, counted at 120, after the backlog began: backlog.
        g.committed_new(Origin::Network, 3, 80, 120);
        // Seen and counted before it: clear.
        g.committed_new(Origin::Network, 4, 20, 40);
        assert_eq!(g.latency.cumulative()[LATENCY_BUCKETS.len()], 2);
        assert_eq!(g.backlog_latency.cumulative()[LATENCY_BUCKETS.len()], 1);
        assert_eq!(g.backlog_latency.sum(), 40);
    }

    /// Dropped measurements split by regime too, so the clear count is the
    /// total less the backlog's there as well.
    #[test]
    fn dropped_measurements_split_by_regime() {
        let g = GateStats::with_bounds(0, 1, 8);
        g.follow();
        let timeline = Arc::new(BacklogTimeline::default());
        timeline.record(100, true);
        g.watch_backlog(timeline);
        // The channel holds one: the rest are dropped. Id 2 was dropped
        // before the backlog began, id 3 after it began, id 4 inside it.
        g.committed_new(Origin::Network, 1, 50, 50);
        g.committed_new(Origin::Network, 2, 50, 60);
        g.committed_new(Origin::Network, 3, 50, 150);
        g.committed_new(Origin::Network, 4, 150, 150);
        assert_eq!(g.dropped.load(Ordering::Relaxed), 3);
        assert_eq!(g.backlog_dropped.load(Ordering::Relaxed), 2, "ids 3 and 4");
    }

    #[test]
    fn exclusions_count_by_reason() {
        let g = GateStats::default();
        for (i, (reason, _)) in EXCLUDED.iter().enumerate() {
            g.exclude(*reason, i as u64 + 1);
        }
        g.exclude(Excluded::Filtered, 0);
        for (i, (reason, _)) in EXCLUDED.iter().enumerate() {
            assert_eq!(g.excluded(*reason), i as u64 + 1, "{reason:?}");
        }
        assert_eq!(g.new_verified(Origin::Network), 0);
    }
}
