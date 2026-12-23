//! M8-CHAOS-3 (architecture §19.8, §18.9): what a fleet of workers may do
//! together, and what one bad worker can't, on M8-CHAOS-1's harness.
//! `chaos_x3/mod.rs` describes it.
//!
//! 1.0 has no source plugin on a worker, so three of §19.8's checks are
//! made on what 1.0 has instead, until 1.1's PL-2 and PL-3:
//! - **request rates per host** (PL-2): what the workers behind one public
//!   address do together to one peer address, and their BEP 51 rate;
//! - **singleton failover** (PL-3): a lost worker's DHT share goes to the
//!   others within one heartbeat timeout;
//! - **overlay plugins and companions** (PL-3): nothing that names a
//!   plugin is ever given to a worker, whatever it says it has.
//!
//! Join tokens (single use, expiry) are `crates/cluster/src/tests.rs`'s.
//!
//! Long seeds: `LODESTAR_CHAOS_SEEDS=<first>..<end>` (hexadecimal or
//! decimal, end exclusive) with `cargo test -p lodestar-crawler-sim --test
//! chaos_fleet -- --ignored`, as `chaos_smoke`'s.

#[path = "chaos/mod.rs"]
mod chaos;
mod chaos_x3;

use std::collections::BTreeSet;
use std::future::Future;

use chaos_x3::{fleet, hostile, reverify, revoke};

/// Together these draw every step a fleet can take.
const FLEET_SEEDS: std::ops::Range<u64> = 0..6;
/// Each revokes a worker at every moment.
const REVOKE_SEEDS: [u64; 1] = [0x1];
/// Each has the worker do every act.
const HOSTILE_SEEDS: [u64; 1] = [0x1];
/// Together these check a lie of every kind, and draw every fault.
const REVERIFY_SEEDS: [u64; 2] = [0x1, 0x2];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fleet_stays_polite_and_covers_a_lost_workers_share() {
    let mut steps = BTreeSet::new();
    let mut shared = 0;
    for seed in FLEET_SEEDS {
        let r = fleet::run(seed).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(r.plans > 0, "seed {seed:#x} planned nothing");
        steps.extend(r.steps);
        shared = shared.max(r.most_shared);
    }
    assert_eq!(steps, BTreeSet::from(fleet::STEP_NAMES));
    assert!(shared >= 3, "at most {shared} workers shared an address");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_worker_is_out_at_once_and_loses_no_work() {
    for seed in REVOKE_SEEDS {
        let r = revoke::run(seed).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.moments, BTreeSet::from(revoke::MOMENTS));
        assert!(r.returned > 0, "seed {seed:#x}: no lease came back");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_breaks_the_protocol_changes_nothing() {
    for seed in HOSTILE_SEEDS {
        let r = hostile::run(seed).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.acts, BTreeSet::from(hostile::ACTS));
        assert!(r.sent > 0 && r.ended > 0, "seed {seed:#x}: {r:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn re_verification_names_every_checked_lie_and_no_honest_worker() {
    let (mut faults, mut caught) = (BTreeSet::new(), BTreeSet::new());
    // At once: most of a run is the wait before a check.
    let [a, b] = REVERIFY_SEEDS;
    let (ra, rb) = tokio::join!(reverify::run(a), reverify::run(b));
    for (seed, r) in [(a, ra), (b, rb)] {
        let r = r.unwrap_or_else(|e| panic!("{e}"));
        assert!(r.cleared > 0, "seed {seed:#x} checked no true row");
        faults.extend(r.faults.into_keys());
        caught.extend(r.caught.into_keys());
    }
    assert_eq!(faults, BTreeSet::from(reverify::FAULTS));
    assert_eq!(caught, reverify::LIES.map(|m| m.as_str()).into());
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

async fn long<R: std::fmt::Debug, F: Future<Output = Result<R, String>>>(run: fn(u64) -> F) {
    let mut failed = Vec::new();
    for seed in long_seeds() {
        match run(seed).await {
            Ok(r) => println!("seed {seed:#x}: {r:?}"),
            Err(e) => {
                eprintln!("{e}");
                failed.push(seed);
            }
        }
    }
    assert!(failed.is_empty(), "failing seeds: {failed:#x?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long seeds: M8-CI runs them with LODESTAR_CHAOS_SEEDS"]
async fn long_seeds_fleet() {
    long(fleet::run).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long seeds: M8-CI runs them with LODESTAR_CHAOS_SEEDS"]
async fn long_seeds_revoke() {
    long(revoke::run).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long seeds: M8-CI runs them with LODESTAR_CHAOS_SEEDS"]
async fn long_seeds_hostile() {
    long(hostile::run).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long seeds: M8-CI runs them with LODESTAR_CHAOS_SEEDS"]
async fn long_seeds_reverify() {
    long(reverify::run).await;
}
