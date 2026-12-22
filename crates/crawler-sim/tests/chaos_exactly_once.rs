//! M8-CHAOS-2 (architecture §19.8): exactly-once, fencing and spool replay
//! under worker kills, partitions, and clean and crashed coordinator
//! restarts, on M8-CHAOS-1's harness. `chaos_x2/mod.rs` describes it.
//!
//! Long seeds: `LODESTAR_CHAOS_SEEDS=<first>..<end>` (hexadecimal or
//! decimal, end exclusive) with `cargo test -p lodestar-crawler-sim --test
//! chaos_exactly_once -- --ignored`, as `chaos_smoke`'s.

#[path = "chaos/mod.rs"]
mod chaos;
mod chaos_x2;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use chaos::plan::Shape;
use chaos_x2::Report;
use chaos_x2::plan::Plan;

/// The smoke set, chosen so together they interrupt a batch at
/// every kill point and cover lease expiries, and crashes with leases unsaved and
/// with saved leases that ended since.
const SMOKE_SEEDS: [u64; 7] = [0x5, 0x7, 0xd, 0x13, 0x15, 0x16, 0x1b];

/// This target's part of CI's 60 s for both chaos smoke sets.
const SMOKE_BUDGET: Duration = Duration::from_secs(40);

fn line(seed: u64, r: &Report) -> String {
    let u = &r.uncounted;
    format!(
        "seed {seed:#x}: CRASHES {} UNSAVED {} ENDED_SINCE {} UNCOUNTED_ROWS {} \
         UNCOUNTED_LOSSES {} UNCOUNTED_FINDS {} STRANDED {} REPLAYED {} SEGMENTS {} SKIPPED {} \
         AT_END {} STALE {} STALE_AT_END {} STALE_SKIPPED {} kills {:?} ends {:?} in {:?}",
        r.crashes,
        r.unsaved,
        r.ended_since,
        u.rows,
        u.losses,
        u.finds,
        r.stranded,
        r.replayed,
        r.segments_replayed,
        r.segments_skipped,
        r.segments_at_end,
        r.stale_sent,
        r.stale_at_end,
        r.stale_skipped,
        r.kills,
        r.ends,
        r.elapsed,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn smoke_seeds_stay_exactly_once_through_crashes_and_replays() {
    let start = Instant::now();
    let (mut segments, mut stale, mut expired) = (0, 0, 0);
    let mut kills: HashMap<&str, u64> = HashMap::new();
    let (mut unsaved, mut ended_since) = (0, 0);
    for seed in SMOKE_SEEDS {
        let r = (chaos_x2::run(seed, Shape::SMOKE).await).unwrap_or_else(|e| panic!("{e}"));
        println!("{}", line(seed, &r));
        assert!(r.finds > 0, "seed {seed:#x} found nothing");
        assert!(r.crashes > 0, "seed {seed:#x} crashed nothing");
        assert!(r.stale_at_end > 0, "seed {seed:#x} fenced nothing");
        for (at, n) in &r.kills {
            *kills.entry(at).or_default() += n;
        }
        stale += r.stale_sent;
        segments += r.segments_replayed;
        unsaved += r.unsaved;
        ended_since += r.ended_since;
        expired += r.ends.get("expired").copied().unwrap_or(0);
    }
    for at in ["spooled", "sent", "answered", "torn"] {
        assert!(kills.contains_key(at), "no kill interrupted a batch: {at}");
    }
    assert!(stale > 0, "no plan's own step fenced anything");
    assert!(segments > 0, "no smoke seed replayed a stored segment");
    assert!(expired > 0, "no smoke seed expired a lease");
    assert!(unsaved > 0, "no crash found a lease unsaved");
    assert!(ended_since > 0, "no crash brought a lost key's lease back");
    let took = start.elapsed();
    assert!(
        took < SMOKE_BUDGET,
        "the smoke seeds took {took:?}, over {SMOKE_BUDGET:?}"
    );
}

#[test]
fn a_seed_always_gives_the_same_plan() {
    for seed in SMOKE_SEEDS {
        for shape in [Shape::SMOKE, Shape::LONG] {
            assert_eq!(Plan::new(seed, shape), Plan::new(seed, shape));
        }
    }
    assert_ne!(Plan::new(1, Shape::SMOKE), Plan::new(2, Shape::SMOKE));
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long seeds: M8-CI runs them with LODESTAR_CHAOS_SEEDS"]
async fn long_seeds_stay_exactly_once_through_crashes_and_replays() {
    let mut failed = Vec::new();
    for seed in long_seeds() {
        match chaos_x2::run(seed, Shape::LONG).await {
            Ok(r) => println!("{}", line(seed, &r)),
            Err(e) => {
                eprintln!("{e}");
                failed.push(seed);
            }
        }
    }
    assert!(failed.is_empty(), "failing seeds: {failed:#x?}");
}
