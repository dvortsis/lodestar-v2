//! M8-CHAOS-2 and -2b (architecture §19.8): exactly-once, fencing, spool
//! replay and version skew under worker kills, partitions and coordinator
//! crashes, on M8-CHAOS-1's harness. `chaos_x2/mod.rs` describes it. Clean
//! coordinator restarts are in the long seeds, not the smoke set.
//!
//! Long seeds: `LODESTAR_CHAOS_SEEDS=<first>..<end>` (hexadecimal or
//! decimal, end exclusive) with `cargo test -p lodestar-crawler-sim --test
//! chaos_exactly_once -- --ignored`, as `chaos_smoke`'s.

#[path = "chaos/mod.rs"]
mod chaos;
mod chaos_x2;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use lodestar_cluster::proto::{MINOR_ENDED, PROTOCOL_MINOR};

use chaos::plan::{Cut, Shape, Step as BaseStep};
use chaos_x2::Report;
use chaos_x2::plan::{During, KillAt, Plan, Skew, Step};

/// The smoke set, chosen so together they interrupt a batch at every kill
/// point and cover version skew, lease expiries and keys that change
/// hands. Whether a crash lands between a commit and its count depends on
/// timing here, so it's only printed: the pipeline's `funnel_crash.rs`
/// forces it.
const SMOKE_SEEDS: [u64; 5] = [0x12, 0x16, 0x36, 0x4e, 0x9a];

/// This target's part of CI's 60 s for both chaos smoke sets.
const SMOKE_BUDGET: Duration = Duration::from_secs(40);

fn line(seed: u64, r: &Report) -> String {
    let u = &r.uncounted;
    format!(
        "seed {seed:#x}: CRASHES {} UNSAVED {} ENDED_SINCE {} MOVED {} MOVES_SKIPPED {} UNCOUNTED_ROWS {} \
         UNCOUNTED_LOSSES {} UNCOUNTED_FINDS {} UNFOUND {} STRANDED {} RELISTED {} REPLAYED {} SEGMENTS {} SKIPPED {} \
         AT_END {} STALE {} STALE_AT_END {} STALE_SKIPPED {} \
         MINOR {:?} OVERLAP_RESULTS {} OVERLAP_LOSSES {} UNNAMED {} \
         refused {:?} kills {:?} ends {:?} in {:?}",
        r.crashes,
        r.unsaved,
        r.ended_since,
        r.moved,
        r.moves_skipped,
        u.rows,
        u.losses,
        u.finds,
        r.unfound,
        r.stranded,
        r.relisted,
        r.replayed,
        r.segments_replayed,
        r.segments_skipped,
        r.segments_at_end,
        r.stale_sent,
        r.stale_at_end,
        r.stale_skipped,
        r.minor,
        r.overlap_results,
        r.overlap_losses,
        r.unnamed,
        r.refused,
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
    let mut refused: HashMap<&str, u64> = HashMap::new();
    let (mut results, mut losses, mut unnamed) = (0, 0, 0);
    let mut minors = Vec::new();
    let mut moved = 0;
    for seed in SMOKE_SEEDS {
        let r = (chaos_x2::run(seed, Shape::SMOKE).await).unwrap_or_else(|e| panic!("{e}"));
        println!("{}", line(seed, &r));
        assert!(r.finds > 0, "seed {seed:#x} found nothing");
        assert!(r.crashes > 0, "seed {seed:#x} crashed nothing");
        assert!(r.stale_at_end > 0, "seed {seed:#x} fenced nothing");
        for (at, n) in &r.kills {
            *kills.entry(at).or_default() += n;
        }
        for (at, n) in &r.refused {
            *refused.entry(at).or_default() += n;
        }
        results += r.overlap_results;
        losses += r.overlap_losses;
        minors.extend(r.minor);
        unnamed += r.unnamed;
        stale += r.stale_sent;
        segments += r.segments_replayed;
        moved += r.moved;
        expired += r.ends.get("expired").copied().unwrap_or(0);
    }
    for at in ["spooled", "sent", "answered", "torn"] {
        assert!(kills.contains_key(at), "no kill interrupted a batch: {at}");
    }
    for at in ["live", "away", "silent"] {
        assert!(
            refused.get(at).is_some_and(|n| *n > 0),
            "no other major refused: {at}"
        );
    }
    assert!(unnamed > 0, "no older worker had a lease end meanwhile");
    assert!(results > 0, "no older worker's stale result was sent");
    assert!(losses > 0, "no older worker's stale loss was sent");
    // The newest that isn't sent `Ended`, and one newer than this build.
    for minor in [MINOR_ENDED - 1, PROTOCOL_MINOR + 1] {
        assert!(minors.contains(&minor), "no worker of minor {minor}");
    }
    assert!(stale > 0, "no plan's own step fenced anything");
    assert!(segments > 0, "no smoke seed replayed a stored segment");
    assert!(expired > 0, "no smoke seed expired a lease");
    assert!(moved > 0, "no key changed hands between a save and a crash");
    let took = start.elapsed();
    assert!(
        took < SMOKE_BUDGET,
        "the smoke seeds took {took:?}, over {SMOKE_BUDGET:?}"
    );
}

/// Results the coordinator accepted and lost in a crash leave their leases
/// with a worker that's done with them. Each goes back once the worker's
/// second list is due, with no new session, and its key is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leases_a_crash_left_with_a_worker_done_with_them_go_back() {
    let (keys, r) =
        (chaos_x2::accepted_and_lost(SMOKE_SEEDS[0]).await).unwrap_or_else(|e| panic!("{e}"));
    assert!(keys > 0);
    assert_eq!(r.stranded, keys, "each was with a worker done with it");
    assert_eq!(r.relisted, 1);
    assert_eq!(r.ends.get("returned"), Some(&(keys as u64)), "{:?}", r.ends);
    assert_eq!(r.ends.get("stored"), Some(&(keys as u64)), "{:?}", r.ends);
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

/// Every fault a plan can hold is in some smoke plan, so changing the seeds
/// can't quietly drop one. All but a clean coordinator restart, which is
/// left to the long seeds.
#[test]
fn the_smoke_seeds_hold_every_kind_of_fault() {
    let mut seen = HashSet::new();
    for seed in SMOKE_SEEDS {
        for step in Plan::new(seed, Shape::SMOKE).steps {
            match step {
                Step::Base(BaseStep::Partition { cut, .. }) => {
                    seen.insert(format!("cut {cut:?}"));
                }
                Step::WorkKilled { at, .. } => {
                    seen.insert(format!("kill {at:?}"));
                }
                Step::Crash(c) => {
                    seen.insert(format!("crash {:?}", c.work));
                    if c.after.is_some() {
                        seen.insert(format!("unsaved lease, counted {}", c.counted));
                    }
                    if c.moved.is_some() {
                        seen.insert("a key that changes hands".into());
                    }
                }
                Step::Refused { skew, .. } => {
                    seen.insert(format!("refused {skew:?}"));
                }
                Step::ReplaySegment { .. } => {
                    seen.insert("replay".into());
                }
                Step::Base(BaseStep::Kill { .. }) => {
                    seen.insert("kill between steps".into());
                }
                Step::Base(BaseStep::Sever { .. }) => {
                    seen.insert("sever".into());
                }
                Step::Base(BaseStep::Expire) => {
                    seen.insert("expiry".into());
                }
                Step::Base(BaseStep::Stale { .. }) => {
                    seen.insert("stale send".into());
                }
                Step::Base(_) => {}
            }
        }
    }
    let mut want = [
        "replay",
        "kill between steps",
        "sever",
        "expiry",
        "stale send",
        "a key that changes hands",
    ]
    .map(String::from)
    .to_vec();
    want.extend([Cut::Up, Cut::Down, Cut::Both].map(|c| format!("cut {c:?}")));
    want.extend(
        [
            KillAt::Spooled,
            KillAt::Sent,
            KillAt::Answered,
            KillAt::Torn,
        ]
        .map(|k| format!("kill {k:?}")),
    );
    want.extend(
        [
            None,
            Some(During::Settled),
            Some(During::Stored),
            Some(During::Read),
        ]
        .map(|d| format!("crash {d:?}")),
    );
    want.extend([true, false].map(|c| format!("unsaved lease, counted {c}")));
    want.extend([Skew::Live, Skew::Away, Skew::Silent].map(|k| format!("refused {k:?}")));
    let missing: Vec<_> = want.iter().filter(|k| !seen.contains(*k)).collect();
    assert!(missing.is_empty(), "no smoke seed has: {missing:?}");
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
