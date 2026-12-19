//! The checks: the funnel read from the coordinator's store, and the
//! fetch log's exactly-once rule.

use std::collections::HashMap;
use std::path::Path;

use lodestar_cluster::LeaseAuthority;
use lodestar_metainfo::InfoHash;
use lodestar_sources::Stage;

use super::coord::reader;

/// The funnel, all cohorts together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Funnel {
    pub harvested: i64,
    pub stored: i64,
    pub lost: i64,
    /// Late results committed (plan Q7): each also has an earlier
    /// terminal outcome.
    pub late: i64,
    /// Leases held or waiting for a re-grant now.
    pub in_flight: i64,
}

impl Funnel {
    /// §19.8 with plan Q7's correction: harvested = Σ terminal − late
    /// results + in flight.
    pub fn reconciles(&self) -> bool {
        self.harvested == self.stored + self.lost - self.late + self.in_flight
    }

    /// Reads the store's cohorts and rollups and the authority's in-flight
    /// count. Two reads, not one snapshot: a poll that catches a lease
    /// between held and waiting is off by one, and the next poll isn't.
    pub fn read(db: &Path, authority: &LeaseAuthority) -> Funnel {
        let store = reader(db);
        let mut f = Funnel::default();
        for c in store.cohorts(i64::MIN, i64::MAX).expect("the cohorts") {
            let n = match c.stage {
                s if s == Stage::Harvested as u8 => &mut f.harvested,
                s if s == Stage::Stored as u8 => &mut f.stored,
                s if s == Stage::Lost as u8 => &mut f.lost,
                _ => continue,
            };
            *n += c.count;
        }
        f.late = store
            .rollup(lodestar_pipeline::metric::LATE_RESULTS, i64::MIN, i64::MAX)
            .expect("the late-results rollup")
            .iter()
            .map(|c| c.value)
            .sum();
        f.in_flight = i64::try_from(authority.pending() + authority.len()).expect("a count");
        f
    }
}

/// The coordinator's built-in worker in the fetch log.
pub const COORDINATOR: usize = usize::MAX;

/// One fetch, as the fetching node saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FetchRecord {
    pub key: InfoHash,
    pub node: usize,
    /// The lease it fetched under.
    pub token: u64,
    /// Coordinator restarts so far.
    pub generation: u32,
    /// Base time.
    pub at_ms: i64,
    /// Finding F1: a fault the harness injected ended this lease while
    /// its worker was cut off or before it reconnected, the worker listed
    /// the token on that reconnect, and fetched after it.
    pub f1: bool,
    /// This attempt ended in a loss (the worker reported `Lost`).
    pub lost: bool,
}

/// What the exactly-once rule found.
#[derive(Debug, Default)]
pub struct Fetches {
    /// Each key fetched by two nodes with no lease expiry between them.
    pub violations: Vec<String>,
    /// Finding F1's allowance, counted on its own and never folded into
    /// `violations` (the runner's rulings, 2026-12-19Z): after a coordinator
    /// restart or a lease expiry, a worker still fetches under a lease the
    /// coordinator ended, because the reconcile answer names no keys. Only
    /// a fetch the harness marked [`FetchRecord::f1`] from its own fault
    /// log qualifies. The fix slice removes this allowance.
    pub f1_ended_lease: Vec<String>,
    /// A retry after a loss (the runner's ruling): a node's attempt ended
    /// in a loss, and another node then fetched under a newer token. The
    /// first attempt produced no result, so it isn't a §19.8 double fetch.
    pub retry_after_loss: Vec<String>,
}

/// §19.8 exactly-once: each key fetched by two nodes with no lease expiry
/// between them. A second node may fetch a key only after a coordinator
/// restart or a TTL of base time; two fetches under one lease are a
/// violation at any gap. The coordinator's own lease records never excuse
/// a fetch, so a bug there can't hide behind them.
///
/// Two buckets take a pair out of the violations, each only in token
/// order (tokens are `epoch << 32 | seq`, so the order holds across
/// restarts), so a fetch under an older, still-live lease can't hide in
/// either:
/// - [`Fetches::f1_ended_lease`]: one fetch is marked [`FetchRecord::f1`]
///   and the other's token is newer than the marked one's;
/// - [`Fetches::retry_after_loss`]: one attempt ended in a loss and the
///   other's token is newer than the lost one's.
///
/// Two fetches under one lease are never bucketed.
pub fn violations(log: &[FetchRecord], ttl_ms: i64) -> Fetches {
    let mut by_key: HashMap<InfoHash, Vec<FetchRecord>> = HashMap::new();
    for r in log {
        by_key.entry(r.key).or_default().push(*r);
    }
    let mut out = Fetches::default();
    let mut keys: Vec<_> = by_key.into_iter().collect();
    keys.sort_by_key(|(k, _)| k.0);
    for (key, fetches) in keys {
        for (j, b) in fetches.iter().enumerate() {
            for a in &fetches[..j] {
                let same_lease = a.token == b.token;
                let other_node = a.node != b.node;
                let handed_over = a.generation != b.generation || b.at_ms - a.at_ms > ttl_ms;
                if !same_lease && (!other_node || handed_over) {
                    continue;
                }
                let line = format!(
                    "{key:?}: node {} (token {:#x}) at {} ms, then node {} (token {:#x}) at {} ms",
                    a.node, a.token, a.at_ms, b.node, b.token, b.at_ms
                );
                let newer_than = |x: &FetchRecord, y: &FetchRecord| y.token > x.token;
                if !same_lease && ((a.f1 && newer_than(a, b)) || (b.f1 && newer_than(b, a))) {
                    out.f1_ended_lease.push(line);
                } else if !same_lease
                    && ((a.lost && newer_than(a, b)) || (b.lost && newer_than(b, a)))
                {
                    out.retry_after_loss.push(line);
                } else {
                    out.violations.push(line);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(node: usize, token: u64, generation: u32, at_ms: i64) -> FetchRecord {
        FetchRecord {
            key: InfoHash([1; 20]),
            node,
            token,
            generation,
            at_ms,
            f1: false,
            lost: false,
        }
    }

    #[test]
    fn a_second_fetch_needs_an_expiry_or_a_restart_between() {
        let ttl = 600_000;
        // Within the TTL, another node: a violation.
        assert_eq!(
            violations(&[at(0, 1, 0, 0), at(1, 2, 0, ttl)], ttl)
                .violations
                .len(),
            1
        );
        // Past it, or after a restart: allowed.
        assert!(
            violations(&[at(0, 1, 0, 0), at(1, 2, 0, ttl + 1)], ttl)
                .violations
                .is_empty()
        );
        assert!(
            violations(&[at(0, 1, 0, 0), at(1, 2, 1, 5)], ttl)
                .violations
                .is_empty()
        );
        // One lease fetched twice: a violation at any gap.
        assert_eq!(
            violations(&[at(0, 1, 0, 0), at(1, 1, 1, 10 * ttl)], ttl)
                .violations
                .len(),
            1
        );
        // The same node again under a new lease: allowed.
        assert!(
            violations(&[at(0, 1, 0, 0), at(0, 2, 0, 5)], ttl)
                .violations
                .is_empty()
        );
    }

    #[test]
    fn only_a_fetch_marked_f1_is_counted_apart() {
        let ttl = 600_000;
        let marked = FetchRecord {
            f1: true,
            ..at(0, 3, 1, 0)
        };
        // Another node under a newer token: F1.
        let f = violations(&[marked, at(1, 4, 1, 5)], ttl);
        assert_eq!((f.violations.len(), f.f1_ended_lease.len()), (0, 1));
        // The same pair unmarked stays a violation.
        let f = violations(&[at(0, 3, 1, 0), at(1, 4, 1, 5)], ttl);
        assert_eq!((f.violations.len(), f.f1_ended_lease.len()), (1, 0));
        // One lease fetched twice is never F1.
        let f = violations(&[marked, at(1, 3, 1, 5)], ttl);
        assert_eq!((f.violations.len(), f.f1_ended_lease.len()), (1, 0));
        // A marked fetch under token 4 and another node's under the older
        // token 3: the older lease may be live (a double grant), so it's a
        // violation (the runner's review, B1).
        let marked4 = FetchRecord {
            f1: true,
            ..at(0, 4, 1, 0)
        };
        let f = violations(&[marked4, at(1, 3, 1, 5)], ttl);
        assert_eq!((f.violations.len(), f.f1_ended_lease.len()), (1, 0));
        // Across a restart the epoch orders the tokens.
        let old_epoch = FetchRecord {
            f1: true,
            ..at(0, 7 << 32 | 9, 1, 0)
        };
        let f = violations(&[old_epoch, at(usize::MAX, 8 << 32 | 1, 1, 5)], ttl);
        assert_eq!((f.violations.len(), f.f1_ended_lease.len()), (0, 1));
    }

    #[test]
    fn a_retry_after_a_loss_is_counted_apart_in_token_order() {
        let ttl = 600_000;
        let lost = FetchRecord {
            lost: true,
            ..at(0, 3, 0, 0)
        };
        // Lost under 3, then another node under the newer 4: a retry.
        let f = violations(&[lost, at(1, 4, 0, 5)], ttl);
        assert_eq!((f.violations.len(), f.retry_after_loss.len()), (0, 1));
        // Another node under the older 2: a violation.
        let f = violations(&[lost, at(1, 2, 0, 5)], ttl);
        assert_eq!((f.violations.len(), f.retry_after_loss.len()), (1, 0));
        // One lease fetched twice: a violation.
        let f = violations(&[lost, at(1, 3, 0, 5)], ttl);
        assert_eq!((f.violations.len(), f.retry_after_loss.len()), (1, 0));
    }

    #[test]
    fn the_funnel_identity_counts_late_results_once() {
        let f = Funnel {
            harvested: 2,
            stored: 1,
            lost: 1,
            late: 1,
            in_flight: 1,
        };
        assert!(f.reconciles());
        assert!(!Funnel { late: 0, ..f }.reconciles());
    }
}
