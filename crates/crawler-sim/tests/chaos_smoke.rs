//! The chaos harness's smoke seeds (M8-CHAOS-1, architecture §19.8): a
//! coordinator and three workers on the real pipeline and cluster stack,
//! each seed a different schedule of worker kills, partitions, severed
//! links, a coordinator restart, lease expiries, and delayed, duplicated
//! and stale-token messages. After every step the funnel reconciles; at
//! the end nothing is in flight, every key was harvested once, no key was
//! fetched by two workers outside a lease expiry, and every stale-token
//! message was fenced. `chaos/mod.rs` describes the harness.
//!
//! Long seeds: `LODESTAR_CHAOS_SEEDS=<first>..<end>` (hexadecimal or
//! decimal, end exclusive) with `cargo test -p lodestar-crawler-sim --test
//! chaos_smoke -- --ignored`, M8-CI's job.

mod chaos;

use std::time::{Duration, Instant};

use chaos::plan::{Plan, Shape, Step};

/// The smoke set. Chosen so together they draw every kind of step (a
/// test below checks that), not tuned to pass.
/// 0x8 is F2's regression seed (X-cluster-funnel-commit): a lease
/// expiry racing the writer's commit, which it showed about one run in
/// four while the harness still waited for commits before moving time.
/// 0x48 has workers reconnect after their leases expired, so `Ended`
/// names some (X-cluster-reconcile-keys-b).
const SMOKE_SEEDS: [u64; 8] = [0x1, 0x2, 0x3, 0x4, 0x5, 0x6, 0x8, 0x48];

/// CI's budget for the whole smoke set (the brief: under 60 s).
const SMOKE_BUDGET: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn smoke_seeds_reconcile_and_stay_exactly_once() {
    let start = Instant::now();
    let mut replays = 0;
    let mut ended = 0;
    for seed in SMOKE_SEEDS {
        let report = chaos::run(seed, Shape::SMOKE)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(report.granted > 0, "seed {seed:#x} granted nothing");
        assert!(report.stale_sent > 0, "seed {seed:#x} fenced nothing");
        replays += report.replays;
        // F1 has no allowance any more (X-cluster-reconcile-keys-b): a
        // fetch under a lease a fault ended fails the seed. What `Ended`
        // dropped is reported.
        println!(
            "seed {seed:#x}: LEASES_ENDED {} RETRY_AFTER_LOSS {}",
            report.leases_ended, report.retry_after_loss
        );
        ended += report.leases_ended;
        println!("seed {seed:#x}: {report:?}");
    }
    assert!(replays > 0, "no smoke seed repeated a message");
    println!("LEASES_ENDED total across the smoke set: {ended}");
    assert!(ended > 0, "no smoke seed exercised `Ended`");
    let took = start.elapsed();
    assert!(
        took < SMOKE_BUDGET,
        "the smoke seeds took {took:?}, over CI's {SMOKE_BUDGET:?}"
    );
}

#[test]
fn a_seed_always_gives_the_same_plan() {
    for seed in SMOKE_SEEDS.into_iter().chain([0, u64::MAX, 0xdead_beef]) {
        for shape in [Shape::SMOKE, Shape::LONG] {
            assert_eq!(Plan::new(seed, shape), Plan::new(seed, shape));
            assert_eq!(
                Plan::new(seed, shape).to_string(),
                Plan::new(seed, shape).to_string()
            );
        }
    }
    assert_ne!(Plan::new(1, Shape::SMOKE), Plan::new(2, Shape::SMOKE));
}

#[test]
fn every_plan_finds_every_key_once_and_the_smoke_set_draws_every_fault() {
    let mut kinds = Vec::new();
    let mut delayed = false;
    for seed in SMOKE_SEEDS {
        let plan = Plan::new(seed, Shape::SMOKE);
        let mut found: Vec<usize> = Vec::new();
        for s in &plan.steps {
            if let Step::Find { keys, .. } = s {
                found.extend(keys);
            }
            kinds.push(std::mem::discriminant(s));
            delayed |= matches!(s, Step::Work { delay: true, .. });
        }
        found.sort_unstable();
        assert_eq!(
            found,
            (0..Shape::SMOKE.keys).collect::<Vec<_>>(),
            "seed {seed:#x}"
        );
    }
    let every = [
        Step::Find {
            worker: 0,
            keys: vec![],
            also: None,
        },
        Step::Work {
            worker: 0,
            delay: false,
        },
        Step::Replay { worker: 0 },
        Step::Stale { worker: 0 },
        Step::Kill { worker: 0 },
        Step::Restart { worker: 0 },
        Step::Partition {
            worker: 0,
            cut: chaos::plan::Cut::Both,
        },
        Step::Heal { worker: 0 },
        Step::Sever { worker: 0 },
        Step::RestartCoordinator,
        Step::Expire,
        Step::Tick,
    ];
    assert!(delayed, "no smoke seed delays a message");
    for s in every {
        assert!(
            kinds.contains(&std::mem::discriminant(&s)),
            "no smoke seed draws {s:?}"
        );
    }
}

/// The seeds in `LODESTAR_CHAOS_SEEDS` (`a..b`), or none.
fn long_seeds() -> std::ops::Range<u64> {
    let parse = |s: &str| {
        let s = s.trim();
        match s.strip_prefix("0x") {
            Some(hex) => u64::from_str_radix(hex, 16),
            None => s.parse(),
        }
        .expect("LODESTAR_CHAOS_SEEDS is <first>..<end>")
    };
    match std::env::var("LODESTAR_CHAOS_SEEDS") {
        Ok(v) => {
            let (a, b) = v
                .split_once("..")
                .expect("LODESTAR_CHAOS_SEEDS is <first>..<end>");
            parse(a)..parse(b)
        }
        // Run with --ignored but no range: refuse, rather than pass having
        // run nothing.
        Err(_) => panic!("set LODESTAR_CHAOS_SEEDS=<first>..<end> to run the long seeds"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long seeds: M8-CI runs them with LODESTAR_CHAOS_SEEDS"]
async fn long_seeds_reconcile_and_stay_exactly_once() {
    let mut failed = Vec::new();
    for seed in long_seeds() {
        match chaos::run(seed, Shape::LONG).await {
            Ok(r) => println!(
                "seed {seed:#x}: LEASES_ENDED {} RETRY_AFTER_LOSS {}",
                r.leases_ended, r.retry_after_loss
            ),
            Err(e) => {
                eprintln!("{e}");
                failed.push(seed);
            }
        }
    }
    assert!(failed.is_empty(), "failing seeds: {failed:#x?}");
}
