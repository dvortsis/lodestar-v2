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
}

/// §19.8 exactly-once: each key fetched by two nodes with no lease expiry
/// between them. A second node may fetch a key only after a coordinator
/// restart or a TTL of base time; two fetches under one lease are a
/// violation at any gap. The coordinator's own lease records never excuse
/// a fetch, so a bug there can't hide behind them.
pub fn violations(log: &[FetchRecord], ttl_ms: i64) -> Vec<String> {
    let mut by_key: HashMap<InfoHash, Vec<FetchRecord>> = HashMap::new();
    for r in log {
        by_key.entry(r.key).or_default().push(*r);
    }
    let mut out = Vec::new();
    let mut keys: Vec<_> = by_key.into_iter().collect();
    keys.sort_by_key(|(k, _)| k.0);
    for (key, fetches) in keys {
        for (j, b) in fetches.iter().enumerate() {
            for a in &fetches[..j] {
                let same_lease = a.token == b.token;
                let other_node = a.node != b.node;
                let handed_over = a.generation != b.generation || b.at_ms - a.at_ms > ttl_ms;
                if same_lease || (other_node && !handed_over) {
                    out.push(format!(
                        "{key:?}: node {} (token {:#x}) at {} ms, then node {} (token {:#x}) at {} ms",
                        a.node, a.token, a.at_ms, b.node, b.token, b.at_ms
                    ));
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
        }
    }

    #[test]
    fn a_second_fetch_needs_an_expiry_or_a_restart_between() {
        let ttl = 600_000;
        // Within the TTL, another node: a violation.
        assert_eq!(
            violations(&[at(0, 1, 0, 0), at(1, 2, 0, ttl)], ttl).len(),
            1
        );
        // Past it, or after a restart: allowed.
        assert!(violations(&[at(0, 1, 0, 0), at(1, 2, 0, ttl + 1)], ttl).is_empty());
        assert!(violations(&[at(0, 1, 0, 0), at(1, 2, 1, 5)], ttl).is_empty());
        // One lease fetched twice: a violation at any gap.
        assert_eq!(
            violations(&[at(0, 1, 0, 0), at(1, 1, 1, 10 * ttl)], ttl).len(),
            1
        );
        // The same node again under a new lease: allowed.
        assert!(violations(&[at(0, 1, 0, 0), at(0, 2, 0, 5)], ttl).is_empty());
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
