//! X-latency-searchable: the admission backlog regime (owner-decisions
//! §2.115, runner's step-0 ruling). While discoveries outrun lookups, the
//! crawl's latency target is that half of new torrents become searchable
//! within 120 s; with no backlog, the 600 s p95 stands. This decides which
//! regime the install is in, from the signals the pool already exports,
//! with hysteresis so the regime doesn't flap:
//!
//! - **Enter** when the oldest admission waiter has waited [`ENTER_WAIT`]
//!   (`fetch_admission_oldest_wait_seconds`), or a waiting key is evicted
//!   (`fetch_admission_wait_cancelled_total{reason="evicted"}`): demand has
//!   passed the pool's cap.
//! - **Leave** only once the oldest wait has stayed under [`LEAVE_WAIT`]
//!   for [`LEAVE_HOLD`] in a row with no waiting key evicted. An eviction
//!   restarts that window, so evicting old waiters, which lowers the
//!   oldest wait, can't end a backlog on paper.
//!
//! Each transition goes on a [`BacklogTimeline`] in unix seconds, which
//! the gate reads to tell whether a key met a backlog between its
//! discovery and becoming searchable. A backlog
//! is dated from when the waiter that showed it was queued, not from when
//! it was noticed 120 s later: the keys discovered in between are the
//! ones the burst holds longest, and they belong to it. Its end is dated
//! when it's decided, as the hysteresis defines it.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// The oldest wait that starts a backlog.
pub const ENTER_WAIT: Duration = Duration::from_secs(120);
/// The oldest wait a backlog must stay under to end.
pub const LEAVE_WAIT: Duration = Duration::from_secs(30);
/// How long it must stay there, with no waiting key evicted.
pub const LEAVE_HOLD: Duration = Duration::from_secs(300);
/// Transitions the timeline keeps at most.
pub const TIMELINE_MAX: usize = 1024;
/// How far back the timeline answers, in seconds: past this only the
/// state at its start is kept.
pub const TIMELINE_SPAN: i64 = 3 * 3600;

/// The regime's state machine, run on the pool's task each loop turn.
#[derive(Debug, Default)]
pub(super) struct Detector {
    in_backlog: bool,
    /// Since when the leave condition has held, while in backlog.
    clear_since: Option<Instant>,
    /// The eviction counter's value at the last look.
    evicted_seen: u64,
    /// The last look, and the time spent in backlog between looks.
    last: Option<Instant>,
    in_backlog_for: Duration,
    /// When the last backlog ended: a new one is never dated before it.
    left_at: Option<Instant>,
}

impl Detector {
    /// One look: the oldest admission wait now, and the running count of
    /// waiting keys evicted. Returns the new state on a transition, with how
    /// long ago it took effect: a backlog began when its oldest waiter was
    /// queued, but never before the last one ended (so a quick re-entry
    /// isn't counted twice); its end, now.
    pub fn observe(
        &mut self,
        now: Instant,
        oldest: Duration,
        evicted_total: u64,
    ) -> Option<(bool, Duration)> {
        let evicted = evicted_total != self.evicted_seen;
        self.evicted_seen = evicted_total;
        if let Some(last) = self.last.replace(now)
            && self.in_backlog
        {
            self.in_backlog_for += now.saturating_duration_since(last);
        }
        if !self.in_backlog {
            if oldest >= ENTER_WAIT || evicted {
                self.in_backlog = true;
                self.clear_since = None;
                let ago = self.left_at.map_or(oldest, |left| {
                    oldest.min(now.saturating_duration_since(left))
                });
                // Counted from when it's dated, as the timeline dates it.
                self.in_backlog_for += ago;
                return Some((true, ago));
            }
            return None;
        }
        if evicted || oldest >= LEAVE_WAIT {
            self.clear_since = None;
            return None;
        }
        let since = *self.clear_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= LEAVE_HOLD {
            self.in_backlog = false;
            self.clear_since = None;
            self.left_at = Some(now);
            return Some((false, Duration::ZERO));
        }
        None
    }
}

impl Detector {
    /// Time spent in backlog so far (`fetch_admission_backlog_seconds_total`),
    /// counted between looks.
    pub fn in_backlog_for(&self) -> Duration {
        self.in_backlog_for
    }
}

/// The regime's transitions as (unix seconds, in backlog), oldest first,
/// shared between the pool, which records them, and the gate, which
/// classifies by them. Bounded by [`TIMELINE_MAX`] and [`TIMELINE_SPAN`].
#[derive(Debug, Default)]
pub struct BacklogTimeline {
    transitions: Mutex<VecDeque<(i64, bool)>>,
}

impl BacklogTimeline {
    /// Records a transition to `in_backlog` at `at` (unix seconds), never
    /// before the last one: a backdated start can't reorder the timeline.
    /// The same clamp keeps it ordered if the wall clock steps back, at the
    /// cost of dating that transition late.
    pub fn record(&self, at: i64, in_backlog: bool) {
        let mut t = self
            .transitions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let at = t.back().map_or(at, |&(last, _)| at.max(last));
        t.push_back((at, in_backlog));
        // Keep the last transition at or before the span's start, so a time
        // inside the span still has its state.
        let start = at.saturating_sub(TIMELINE_SPAN);
        while t.len() > TIMELINE_MAX || t.get(1).is_some_and(|&(next, _)| next <= start) {
            t.pop_front();
        }
    }

    /// [`met_backlog`] against the transitions now, under the lock and
    /// without copying them: for one key at a time.
    pub fn met(&self, from: i64, to: i64) -> bool {
        let mut t = self
            .transitions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        met_backlog(t.make_contiguous(), from, to)
    }

    /// A copy of the transitions, for classifying many keys at once.
    pub fn snapshot(&self) -> Vec<(i64, bool)> {
        self.transitions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .copied()
            .collect()
    }
}

/// Whether `transitions` (as [`BacklogTimeline::snapshot`] gives them) put
/// unix second `t` in backlog. Before the first one, the state is the
/// opposite of what it changed to; with none at all, clear.
pub fn in_backlog_at(transitions: &[(i64, bool)], t: i64) -> bool {
    match transitions.iter().rev().find(|&&(at, _)| at <= t) {
        Some(&(_, state)) => state,
        None => transitions.first().is_some_and(|&(_, state)| !state),
    }
}

/// Whether a key first seen at `from` and searchable at `to` (unix
/// seconds) met the backlog regime on the way: in it at `from`, or one
/// began before `to`. The clear regime is the keys that never met one.
pub fn met_backlog(transitions: &[(i64, bool)], from: i64, to: i64) -> bool {
    in_backlog_at(transitions, from)
        || transitions
            .iter()
            .any(|&(at, state)| state && at > from && at <= to)
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn it_enters_on_the_oldest_wait_and_leaves_only_after_the_hold() {
        let t0 = Instant::now();
        let mut d = Detector::default();
        assert_eq!(d.observe(t0, ENTER_WAIT - S, 0), None);
        assert_eq!(d.observe(t0, ENTER_WAIT, 0), Some((true, ENTER_WAIT)));
        assert_eq!(d.observe(t0, ENTER_WAIT * 10, 0), None);
        // Under 120 s isn't enough: the leave threshold is 30 s.
        assert_eq!(d.observe(t0 + S, LEAVE_WAIT, 0), None);
        let clear = t0 + 2 * S;
        assert_eq!(d.observe(clear, LEAVE_WAIT - S, 0), None);
        assert_eq!(d.observe(clear + LEAVE_HOLD - S, Duration::ZERO, 0), None);
        // The wait rises again: the hold restarts.
        assert_eq!(d.observe(clear + LEAVE_HOLD - S, LEAVE_WAIT, 0), None);
        let again = clear + LEAVE_HOLD;
        assert_eq!(d.observe(again, Duration::ZERO, 0), None);
        assert_eq!(d.observe(again + LEAVE_HOLD - S, Duration::ZERO, 0), None);
        assert_eq!(
            d.observe(again + LEAVE_HOLD, Duration::ZERO, 0),
            Some((false, Duration::ZERO))
        );
        let left = again + LEAVE_HOLD;
        assert_eq!(d.observe(again + LEAVE_HOLD, ENTER_WAIT - S, 0), None);
        // In backlog from t0 (dated ENTER_WAIT earlier) until
        // again + LEAVE_HOLD, counted between looks.
        let counted = again + LEAVE_HOLD - t0 + ENTER_WAIT;
        assert_eq!(d.in_backlog_for(), counted);
        // A re-entry 10 s after the exit, its oldest waiter queued 120 s
        // ago: dated, and counted, from the exit only.
        assert_eq!(
            d.observe(left + 10 * S, ENTER_WAIT, 0),
            Some((true, 10 * S))
        );
        assert_eq!(d.in_backlog_for(), counted + 10 * S);
    }

    /// An eviction enters a backlog and restarts the hold, so evicting the
    /// old waiters can't end one, however low the oldest wait drops.
    #[test]
    fn an_eviction_enters_and_holds_a_backlog() {
        let t0 = Instant::now();
        let mut d = Detector::default();
        assert_eq!(d.observe(t0, Duration::ZERO, 0), None);
        assert_eq!(
            d.observe(t0, Duration::ZERO, 1),
            Some((true, Duration::ZERO))
        );
        let clear = t0 + S;
        assert_eq!(d.observe(clear, Duration::ZERO, 1), None);
        assert_eq!(d.observe(clear + LEAVE_HOLD - S, Duration::ZERO, 2), None);
        assert_eq!(d.observe(clear + LEAVE_HOLD, Duration::ZERO, 2), None);
        // The hold restarted at clear + LEAVE_HOLD.
        let after = clear + 2 * LEAVE_HOLD;
        assert_eq!(d.observe(after - S, Duration::ZERO, 2), None);
        assert_eq!(
            d.observe(after, Duration::ZERO, 2),
            Some((false, Duration::ZERO))
        );
    }

    #[test]
    fn the_timeline_answers_by_transition_and_stays_bounded() {
        let t = BacklogTimeline::default();
        assert!(!in_backlog_at(&t.snapshot(), 1_000));
        t.record(1_000, true);
        t.record(2_000, false);
        t.record(3_000, true);
        let s = t.snapshot();
        assert!(!in_backlog_at(&s, 999), "before the first: clear");
        assert!(in_backlog_at(&s, 1_000));
        assert!(in_backlog_at(&s, 1_999));
        assert!(!in_backlog_at(&s, 2_000));
        assert!(in_backlog_at(&s, 9_999));
        // A backdated start never lands before the last transition.
        let u = BacklogTimeline::default();
        u.record(5_000, false);
        u.record(4_900, true);
        assert_eq!(u.snapshot(), [(5_000, false), (5_000, true)]);
        // Past the span, only the last transition before its start stays,
        // and a time before that one reads its opposite.
        t.record(3_000 + TIMELINE_SPAN + 10, false);
        let s = t.snapshot();
        assert_eq!(s, [(3_000, true), (3_000 + TIMELINE_SPAN + 10, false)]);
        assert!(!in_backlog_at(&s, 2_500));
        // The count bound holds whatever the times.
        for n in 0..(TIMELINE_MAX as i64 + 10) {
            t.record(20_000 + n, n % 2 == 0);
        }
        assert_eq!(t.snapshot().len(), TIMELINE_MAX);
        // `met` answers as `met_backlog` on a snapshot does.
        let s = t.snapshot();
        for (from, to) in [
            (19_000, 19_500),
            (20_000, 20_000),
            (20_001, 20_002),
            (21_100, 21_100),
        ] {
            assert_eq!(t.met(from, to), met_backlog(&s, from, to), "{from}..{to}");
        }
    }
}
