//! X-sampler-streak-metrics: every streak event counts once, on its own
//! transition, and the counts balance: `started` is the others' sum plus
//! the streaks still held. Explicit instants: the sampler takes `now` as
//! an argument.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::time::Instant;

use super::*;
use crate::compact::NodeId;

const FULL: Duration = MAX_INTERVAL;

fn wide(i: u32) -> SocketAddr {
    SocketAddr::from((((0x0B00_0000 + (i << 8)) | 1).to_be_bytes(), 6881))
}

fn node(addr: SocketAddr) -> NodeInfo {
    NodeInfo {
        id: NodeId([1; 20]),
        addr,
    }
}

/// Offers, takes and reserves `addr` at `now`, as the actor does.
fn sample(s: &mut Sampler, addr: SocketAddr, token: u64, now: Instant) {
    assert!(s.offer(node(addr), now), "offered at {now:?}");
    assert_eq!(s.next(now), Some(node(addr)));
    assert!(s.reserve(addr, token, now));
}

/// The events by label, so a failure names the one that moved.
fn events(s: &Sampler) -> Vec<(&'static str, u64)> {
    StreakEvent::ALL
        .iter()
        .map(|e| e.as_str())
        .zip(s.streak_events())
        .collect()
}

/// The counts with `want` set and every other event at 0.
fn only(want: &[(StreakEvent, u64)]) -> Vec<(&'static str, u64)> {
    StreakEvent::ALL
        .iter()
        .map(|e| {
            let n = want.iter().find(|(w, _)| w == e).map_or(0, |(_, n)| *n);
            (e.as_str(), n)
        })
        .collect()
}

/// `started` = every ending + the streaks still held.
fn balances(s: &Sampler) -> bool {
    let [started, rest @ ..] = s.streak_events();
    started == rest.iter().sum::<u64>() + s.live_streaks() as u64
}

/// A node whose first failure at `t0` made a streak.
fn struck_at(s: &mut Sampler, a: SocketAddr, token: u64, t0: Instant) {
    sample(s, a, token, t0);
    assert!(s.fail(a, token, FULL, t0));
}

#[test]
fn the_labels_are_fixed_and_distinct() {
    let labels: Vec<_> = StreakEvent::ALL.iter().map(|e| e.as_str()).collect();
    assert_eq!(
        labels,
        [
            "started",
            "escalated",
            "answered",
            "expired",
            "spilled",
            "sealed",
            "dropped"
        ]
    );
    for (i, e) in StreakEvent::ALL.iter().enumerate() {
        assert_eq!(*e as usize, i, "ALL is in declaration order");
    }
}

#[test]
fn a_first_failure_starts_a_streak_and_a_second_escalates_it() {
    let mut s = Sampler::default().with_escalation(true);
    let t0 = Instant::now();
    let a = wide(1);
    struck_at(&mut s, a, 1, t0);
    assert_eq!(events(&s), only(&[(StreakEvent::Started, 1)]));
    assert_eq!(s.live_streaks(), 1);
    assert!(balances(&s));
    let t1 = t0 + FIRST_FAILURE_BACKOFF;
    s.prune(t1);
    assert_eq!(events(&s), only(&[(StreakEvent::Started, 1)]), "unchanged");
    sample(&mut s, a, 2, t1);
    assert!(s.fail_reply(a, 2, FULL, t1));
    assert_eq!(
        events(&s),
        only(&[(StreakEvent::Started, 1), (StreakEvent::Escalated, 1)])
    );
    assert_eq!(s.live_streaks(), 0);
    assert!(balances(&s));
}

#[test]
fn a_completion_within_a_streak_counts_as_answered() {
    for unsupported in [false, true] {
        let mut s = Sampler::default().with_escalation(true);
        let t0 = Instant::now();
        let a = wide(1);
        struck_at(&mut s, a, 1, t0);
        let t1 = t0 + FIRST_FAILURE_BACKOFF;
        s.prune(t1);
        sample(&mut s, a, 2, t1);
        if unsupported {
            assert!(s.complete_unsupported(a, 2, t1));
        } else {
            assert!(s.complete(a, 2, Duration::from_secs(300), t1));
        }
        assert_eq!(
            events(&s),
            only(&[(StreakEvent::Started, 1), (StreakEvent::Answered, 1)]),
            "unsupported: {unsupported}"
        );
        assert!(balances(&s));
        // An answer with no streak counts nothing.
        let t2 = t1 + FULL;
        s.prune(t2);
        sample(&mut s, a, 3, t2);
        assert!(s.complete(a, 3, Duration::from_secs(300), t2));
        assert_eq!(s.streak_events()[StreakEvent::Answered as usize], 1);
    }
}

#[test]
fn a_streak_that_runs_out_counts_as_expired_once() {
    // Pruned at its `forget`, whether or not its short cooldown was
    // pruned first.
    for early in [false, true] {
        let mut s = Sampler::default().with_escalation(true);
        let t0 = Instant::now();
        struck_at(&mut s, wide(1), 1, t0);
        if early {
            s.prune(t0 + FIRST_FAILURE_BACKOFF);
            assert_eq!(s.struck(), 1);
        }
        s.prune(t0 + FULL - Duration::from_nanos(1));
        assert_eq!(s.streak_events()[StreakEvent::Expired as usize], 0);
        s.prune(t0 + FULL);
        assert_eq!(s.known(), 0);
        assert_eq!(
            events(&s),
            only(&[(StreakEvent::Started, 1), (StreakEvent::Expired, 1)]),
            "early: {early}"
        );
        s.prune(t0 + FULL + FULL);
        assert_eq!(s.streak_events()[StreakEvent::Expired as usize], 1);
        assert!(balances(&s));
    }
}

#[test]
fn a_streak_ended_but_not_yet_pruned_expires_at_its_next_sample() {
    let mut s = Sampler::default().with_escalation(true);
    let t0 = Instant::now();
    let a = wide(1);
    struck_at(&mut s, a, 1, t0);
    s.prune(t0 + FIRST_FAILURE_BACKOFF);
    // Its `forget` passed between ticks: the sample carries no streak.
    let t1 = t0 + FULL;
    sample(&mut s, a, 2, t1);
    assert_eq!(
        events(&s),
        only(&[(StreakEvent::Started, 1), (StreakEvent::Expired, 1)])
    );
    assert!(balances(&s));
    // So its failure is a first failure again.
    assert!(s.fail(a, 2, FULL, t1));
    assert_eq!(
        events(&s),
        only(&[(StreakEvent::Started, 2), (StreakEvent::Expired, 1)])
    );
    assert!(balances(&s));
}

#[test]
fn an_abort_keeps_the_streak_and_counts_nothing() {
    let mut s = Sampler::default().with_escalation(true);
    let t0 = Instant::now();
    let a = wide(1);
    struck_at(&mut s, a, 1, t0);
    let t1 = t0 + FIRST_FAILURE_BACKOFF;
    s.prune(t1);
    sample(&mut s, a, 2, t1);
    assert!(s.abort(a, 2));
    assert_eq!(events(&s), only(&[(StreakEvent::Started, 1)]));
    assert_eq!(s.live_streaks(), 1);
    assert!(balances(&s));
    // Stale completions don't count either.
    assert!(!s.fail(a, 2, FULL, t1));
    assert!(!s.complete(a, 2, Duration::from_secs(300), t1));
    assert_eq!(events(&s), only(&[(StreakEvent::Started, 1)]));
}

#[test]
fn a_streak_moved_to_the_filter_counts_as_spilled() {
    let mut s = Sampler::split_with_capacity(1).with_escalation(true);
    let t0 = Instant::now();
    struck_at(&mut s, wide(1), 1, t0);
    // A newcomer needs the one place: the streak moves out.
    sample(&mut s, wide(2), 2, t0);
    assert!(!s.states.contains_key(&wide(1)));
    assert_eq!(
        events(&s),
        only(&[(StreakEvent::Started, 1), (StreakEvent::Spilled, 1)])
    );
    assert!(balances(&s));
    // A plain cooldown that moves isn't a streak.
    assert!(s.complete(wide(2), 2, Duration::from_secs(300), t0));
    sample(&mut s, wide(3), 3, t0);
    assert!(!s.states.contains_key(&wide(2)));
    assert_eq!(s.streak_events()[StreakEvent::Spilled as usize], 1);
}

#[test]
fn a_sealed_streak_counts_as_sealed() {
    let mut s = Sampler::default().with_escalation(true);
    let t0 = Instant::now();
    struck_at(&mut s, wide(1), 1, t0);
    let t1 = t0 + FIRST_FAILURE_BACKOFF;
    s.prune(t1);
    sample(&mut s, wide(1), 2, t1);
    // A sample in flight with no streak is sealed too, but isn't counted.
    sample(&mut s, wide(2), 3, t1);
    s.seal_in_flight(t1 + FULL);
    assert_eq!(
        events(&s),
        only(&[(StreakEvent::Started, 1), (StreakEvent::Sealed, 1)])
    );
    assert_eq!(s.live_streaks(), 0);
    assert!(balances(&s));
}

#[test]
fn a_restore_over_a_streak_counts_as_dropped() {
    // Over its short cooldown, and over the remembered streak.
    for prune in [false, true] {
        let mut s = Sampler::default().with_escalation(true);
        let t0 = Instant::now();
        struck_at(&mut s, wide(1), 1, t0);
        let t1 = t0 + FIRST_FAILURE_BACKOFF;
        if prune {
            s.prune(t1);
        }
        s.restore(wide(1), t1 + FULL);
        assert_eq!(
            events(&s),
            only(&[(StreakEvent::Started, 1), (StreakEvent::Dropped, 1)]),
            "prune: {prune}"
        );
        assert!(balances(&s));
    }
    // A restore that ends sooner than the short cooldown leaves it.
    let mut s = Sampler::default().with_escalation(true);
    let t0 = Instant::now();
    struck_at(&mut s, wide(1), 1, t0);
    s.restore(wide(1), t0 + Duration::from_secs(1));
    assert_eq!(events(&s), only(&[(StreakEvent::Started, 1)]));
    assert!(balances(&s));
}

#[test]
fn a_sample_refused_on_an_overfull_table_drops_its_streak() {
    // Split off, one place: a streak holds it, and a restore (never
    // refused for capacity) takes the table past its bound.
    let mut s = Sampler::with_capacity(1).with_escalation(true);
    let t0 = Instant::now();
    let a = wide(1);
    struck_at(&mut s, a, 1, t0);
    let t1 = t0 + FIRST_FAILURE_BACKOFF;
    s.prune(t1);
    s.restore(wide(2), t1 + FULL);
    assert_eq!(s.known(), 2);
    assert!(s.offer(node(a), t1));
    assert_eq!(s.next(t1), Some(node(a)));
    assert!(!s.reserve(a, 2, t1));
    assert_eq!(
        events(&s),
        only(&[(StreakEvent::Started, 1), (StreakEvent::Dropped, 1)])
    );
    assert!(balances(&s));
}

#[test]
fn with_the_switch_off_no_streak_event_counts() {
    let mut s = Sampler::default();
    let t0 = Instant::now();
    let a = wide(1);
    struck_at(&mut s, a, 1, t0);
    let t1 = t0 + FULL;
    s.prune(t1);
    sample(&mut s, a, 2, t1);
    assert!(s.fail_reply(a, 2, FULL, t1));
    let t2 = t1 + FULL;
    s.prune(t2);
    sample(&mut s, a, 3, t2);
    assert!(s.complete(a, 3, Duration::from_secs(300), t2));
    sample(&mut s, wide(2), 4, t2);
    s.seal_in_flight(t2 + FULL);
    assert_eq!(events(&s), only(&[]));
    assert_eq!(s.live_streaks(), 0);
}
