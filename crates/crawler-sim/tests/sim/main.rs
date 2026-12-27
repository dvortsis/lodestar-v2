//! CR-SIM: a deterministic replay harness for crawler candidates.
//!
//! Drives the real DHT node actor and the real fetch pool in tokio's
//! paused clock against a scripted network (`net.rs`) and scripted
//! metadata peers (`fetch.rs`). The same seed gives a byte-identical
//! report; the baselines' reports are checked in under `golden/`.
//! See `README.md` for regenerating them and for A/B-ing a candidate.

mod escalate;
mod fetch;
mod log;
mod net;
mod restart;
mod rng;
mod run;
mod scenario;

use std::path::PathBuf;

use scenario::{Scenario, Switches};

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/sim/golden")
        .join(format!("{name}.txt"))
}

/// A fresh current-thread runtime with the clock paused: the only
/// scheduler shape whose task order is reproducible.
fn simulate(s: &Scenario) -> run::Report {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("runtime");
    let wall = std::time::Instant::now();
    let report = rt.block_on(run::run(s));
    eprintln!(
        "crawler-sim `{}`: {} simulated min in {:.2?} wall, stored {}",
        s.name,
        s.minutes,
        wall.elapsed(),
        report.stored
    );
    if let Some(dir) = std::env::var_os("CRAWLER_SIM_LOG") {
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{}-seed{}.log", s.name, s.seed));
        std::fs::write(&path, report.log.as_deref().unwrap_or_default()).expect("write log");
        eprintln!("crawler-sim: outcome log at {}", path.display());
    }
    report
}

/// Compares a report with its golden, or rewrites the golden when
/// `CRAWLER_SIM_BLESS=1`.
fn check_golden(s: &Scenario) {
    let report = simulate(s);
    let path = golden_path(s.name);
    if std::env::var("CRAWLER_SIM_BLESS").is_ok_and(|v| v == "1") {
        std::fs::write(&path, &report.text).expect("write golden");
        eprintln!("crawler-sim: blessed {}", path.display());
        return;
    }
    let golden = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| {
            panic!(
                "no golden at {} ({e}); run with CRAWLER_SIM_BLESS=1",
                path.display()
            )
        })
        // A Windows checkout may have turned LF into CRLF.
        .replace("\r\n", "\n");
    let now = comparable(&golden, &report.text);
    if golden != now {
        let first = golden
            .lines()
            .zip(now.lines())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| golden.lines().count().min(now.lines().count()));
        panic!(
            "`{}` differs from {} at line {}:\n  golden: {:?}\n  now:    {:?}\n\nfull report:\n{}\n\
             If the change is intended, regenerate with CRAWLER_SIM_BLESS=1 and explain it in the PR.",
            s.name,
            path.display(),
            first + 1,
            golden.lines().nth(first).unwrap_or("<end>"),
            now.lines().nth(first).unwrap_or("<end>"),
            report.text
        );
    }
}

/// The report minus counters the golden doesn't know that read 0: a new
/// counter added by a candidate stays 0 with its switch off, so the
/// golden still proves the switch inert.
fn comparable(golden: &str, report: &str) -> String {
    let known: std::collections::HashSet<&str> = golden
        .lines()
        .filter_map(|l| l.split_once('=').map(|(name, _)| name))
        .collect();
    let mut out = String::new();
    for line in report.lines() {
        let new_zero = line
            .split_once('=')
            .is_some_and(|(name, v)| v == "0" && !name.contains(' ') && !known.contains(name));
        if !new_zero {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Runs `s` on every [`SCREEN_SEEDS`] seed, one thread each (each run
/// has its own runtime, so the threads don't change any run's result).
fn over_seeds(s: &Scenario) -> Vec<run::Report> {
    std::thread::scope(|scope| {
        let runs: Vec<_> = SCREEN_SEEDS
            .map(|seed| {
                let mut s = s.clone();
                s.seed = seed;
                scope.spawn(move || simulate(&s))
            })
            .collect();
        runs.into_iter()
            .map(|r| r.join().expect("sim thread"))
            .collect()
    })
}

/// The seeds every screening uses. Fixed, so a candidate can't pick the
/// seeds it wins on.
pub const SCREEN_SEEDS: std::ops::Range<u64> = 1..9;

/// A screening result: the sign of every paired difference agrees, or not.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub outcome: Outcome,
    /// Steady-state stored per minute, "on" minus "off", per seed in
    /// [`SCREEN_SEEDS`] order.
    pub diffs: Vec<f64>,
    /// Each seed's capacity ledger, `[off, on]`: `W`, `q` and `y` for a
    /// lookup-cost change (README, "The calibrated scenario").
    pub ledgers: Vec<[run::Ledger; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// "On" stored more on every seed.
    Better,
    /// "On" stored less on every seed.
    Worse,
    /// Mixed signs, or a tie on any seed.
    Inconclusive,
}

/// Screens a candidate: runs both arms on each of [`SCREEN_SEEDS`] (the
/// arms of a seed share their network luck, since the network keys it per
/// node and query) and applies a sign test to the post-warmup stored rate.
/// A tie on any seed counts against. This is the only comparison
/// candidates use (README, "A/B a candidate").
#[allow(dead_code)] // Called by candidates' A/B tests.
pub fn screen(off: &Scenario, on: &Scenario) -> Verdict {
    let (a, b) = (over_seeds(off), over_seeds(on));
    let pairs = || a.iter().zip(&b);
    let diffs: Vec<f64> = pairs()
        .map(|(a, b)| b.steady_stored - a.steady_stored)
        .collect();
    Verdict {
        outcome: sign_test(&diffs),
        diffs,
        ledgers: pairs().map(|(a, b)| [a.ledger, b.ledger]).collect(),
    }
}

fn sign_test(diffs: &[f64]) -> Outcome {
    if !diffs.is_empty() && diffs.iter().all(|d| *d > 0.0) {
        Outcome::Better
    } else if !diffs.is_empty() && diffs.iter().all(|d| *d < 0.0) {
        Outcome::Worse
    } else {
        Outcome::Inconclusive
    }
}

/// One scenario's steady-state stored rate over [`SCREEN_SEEDS`]:
/// (mean, min, max), for the noise floor.
fn steady_over_seeds(s: &Scenario) -> (f64, f64, f64) {
    let stored: Vec<f64> = SCREEN_SEEDS
        .map(|seed| {
            let mut s = s.clone();
            s.seed = seed;
            simulate(&s).steady_stored
        })
        .collect();
    let mean = stored.iter().sum::<f64>() / stored.len().max(1) as f64;
    let min = stored.iter().copied().fold(f64::INFINITY, f64::min);
    let max = stored.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (mean, min, max)
}

#[test]
fn sign_test_needs_every_seed_and_fails_ties() {
    assert_eq!(sign_test(&[1.0, 0.5, 2.0]), Outcome::Better);
    assert_eq!(sign_test(&[-1.0, -0.5]), Outcome::Worse);
    assert_eq!(sign_test(&[1.0, -0.5, 2.0]), Outcome::Inconclusive);
    assert_eq!(sign_test(&[1.0, 0.0, 2.0]), Outcome::Inconclusive);
    assert_eq!(sign_test(&[]), Outcome::Inconclusive);
}

/// A switch that changes nothing ties on every seed, which fails the
/// screen. One seed shows it; all of `SCREEN_SEEDS` would cost the ignored
/// `noise_floor`'s run time.
#[test]
fn an_inert_switch_screens_inconclusive() {
    let mut s = scenario::healthy();
    s.minutes = 4;
    s.seed = SCREEN_SEEDS.start;
    let (off, on) = (simulate(&s), simulate(&s));
    assert_eq!(
        sign_test(&[on.steady_stored - off.steady_stored]),
        Outcome::Inconclusive
    );
}

/// X-crawler-sim-calibrate: the calibrated live-lookup scenario, seed 1.
#[test]
fn live_lookup_matches_golden() {
    check_golden(&scenario::live_lookup());
}

#[test]
fn healthy_matches_golden() {
    check_golden(&scenario::healthy());
}

#[test]
fn high_latency_matches_golden() {
    check_golden(&scenario::high_latency());
}

/// X-sec-cr-dht: shared addresses and BEP 42-valid ids, so the per-prefix
/// limits and the BEP 42 preference act on the crawl.
#[test]
fn shared_prefix_matches_golden() {
    check_golden(&scenario::shared_prefix());
}

#[test]
fn admission_pressure_matches_golden() {
    check_golden(&scenario::admission_pressure());
}

/// CR-SIM-restart: a clean restart with `dht.safe_restart` on. The run
/// itself asserts that no node is sampled before its restored obligation
/// expires, that sampling resumes at once, and that the counters add up.
#[test]
fn restart_honoured_matches_golden() {
    check_golden(&scenario::restart_honoured());
}

/// X-split-resume-gate (owner §2.77): the same restart with
/// `dht.sampler_cooldown_split` on and a table small enough that leg 1
/// moves cooldowns to the spill filter. Leg 2 rebuilds the filter from the
/// snapshot, so the run's own checks hold as with the split off: sampling
/// resumes within 60 s of the start, and no node is sampled before its
/// restored cooldown ends, listed or spilled. Before this slice the next
/// run sampled no one until the last spilled cooldown could have ended.
#[test]
fn restart_from_a_spilled_state_samples_at_once() {
    let mut s = scenario::restart_honoured();
    s.minutes = 20;
    s.switches.sampler_cooldown_split = true;
    let _capacity = lodestar_dht::node::testing::SamplerCapacity::set(200);
    let r = simulate(&s);
    assert_eq!(
        r.dht.sample_suppression_reason,
        lodestar_dht::restart::Reason::Resumed,
        "{}",
        r.text
    );
    let spilled: u64 = r
        .text
        .split("spill_slots_at_stop=")
        .nth(1)
        .and_then(|t| t.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .expect("the leg 1 line");
    assert!(spilled > 0, "leg 1 never spilled:\n{}", r.text);
    assert!(
        r.dht.sample_spill_slots > 0,
        "leg 2 kept no spilled cooldown"
    );
}

/// The unproven restart (CR-0w, owner §2.77): the same restart with
/// `dht.safe_restart` off in leg 2. It restores nothing and samples at
/// once, so some nodes leg 1 left cooling are asked again early: the cost
/// the owner accepted, re-asks instead of a six-hour wait.
#[test]
fn restart_without_safe_restart_samples_at_once() {
    let mut s = scenario::restart_honoured();
    s.minutes = 10;
    if let Some(r) = &mut s.restart {
        r.safe_restart = false;
    }
    let r = simulate(&s);
    assert_eq!(
        r.dht.sample_suppression_reason,
        lodestar_dht::restart::Reason::Off,
        "{}",
        r.text
    );
    assert!(r.dht.samples_sent > 0, "{}", r.text);
    assert_eq!(r.dht.sample_suppression_seconds, 0, "{}", r.text);
    assert_eq!(r.dht.restart_obligations_restored, 0, "{}", r.text);
    let early: u64 = r
        .text
        .split("sampled_before_expiry=")
        .nth(1)
        .and_then(|t| t.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .expect("the restart line");
    assert!(early > 0, "nothing was re-asked early:\n{}", r.text);
}

/// CR-SAMPLE-BACKOFF-ESCALATE: the same restart with
/// `dht.sample_backoff_escalate` on. The run asserts its checks against the
/// escalating model (`restart::earliest_resample`): no node sampled before
/// its lower bound, and sampling resuming at once. This checks the switch
/// was exercised: some node was sampled again after a failure, before the
/// 6 h it would have waited with the switch off.
#[test]
fn restart_with_escalation_honours_the_bound() {
    let mut s = scenario::restart_honoured();
    s.switches.sample_backoff_escalate = true;
    let r = simulate(&s);
    assert_eq!(
        r.dht.sample_suppression_reason,
        lodestar_dht::restart::Reason::Resumed,
        "{}",
        r.text
    );
    // The escalating model assumes every reply arrives within the query
    // timeout (`restart::earliest_resample`).
    let timeout = lodestar_dht::node::Config::default().query_timeout;
    for a in &r.asks {
        if let Some((at, _)) = a.reply {
            assert!(at - a.sent < timeout, "a reply after the query timeout");
        }
    }
    let ceiling = lodestar_dht::node::testing::SAMPLE_MAX_INTERVAL;
    let mut last: std::collections::HashMap<_, &net::SampleAsk> = Default::default();
    let mut early = 0;
    for a in &r.asks {
        if let Some(p) = last.insert(a.to, a)
            && !matches!(p.reply, Some((_, Some(_))))
            && !p.unknown
            && a.sent < p.sent + ceiling
        {
            early += 1;
        }
    }
    assert!(early > 0, "no node was sampled again after a first failure");
}

/// Two runs of one seed in one process are byte-identical, and a different
/// seed changes the outcome (so the seed really drives the run).
#[test]
fn same_seed_is_byte_identical() {
    let mut s = scenario::healthy();
    s.minutes = 3;
    let a = simulate(&s);
    let b = simulate(&s);
    assert_eq!(a.text, b.text);
    s.seed = 2;
    let c = simulate(&s);
    assert_ne!(a.text, c.text);
}

/// The harness measures what it claims: the healthy network stores
/// metadata, admits owned lookups and respects the actor's 32-request cap.
#[test]
fn healthy_run_is_plausible() {
    let mut s = scenario::healthy();
    s.minutes = 3;
    let r = simulate(&s);
    assert!(r.stored > 0, "nothing stored:\n{}", r.text);
    assert!(r.dht.peer_admitted > 0, "no lookups admitted:\n{}", r.text);
    assert!(r.dht.samples_sent > 0, "no BEP 51 samples:\n{}", r.text);
    assert!(r.dht.peer_active + r.dht.peer_queued <= 32, "{}", r.text);
}

/// A golden check ignores new zero counters but nothing else.
#[test]
fn comparison_tolerates_only_new_zero_counters() {
    let golden = "a=1\nb=2\n";
    assert_eq!(comparable(golden, "a=1\nnew=0\nb=2\n"), golden);
    assert_ne!(comparable(golden, "a=1\nnew=3\nb=2\n"), golden);
    assert_ne!(comparable(golden, "a=0\nb=2\n"), golden);
}

/// A remote rate limit drops our queries, and the node sees them time out.
#[test]
fn rate_limits_drop_queries() {
    let mut s = scenario::healthy();
    s.minutes = 2;
    s.net.rate_limit_qps = None;
    let open = simulate(&s);
    s.net.rate_limit_qps = Some(1);
    let limited = simulate(&s);
    assert_eq!(open.net.rate_limited, 0);
    assert!(limited.net.rate_limited > 0, "{}", limited.text);
    assert!(limited.dht.timeouts > open.dht.timeouts, "{}", limited.text);
}

/// An hour of the admission-pressure network: too slow for every CI run.
/// `cargo test -p lodestar-crawler-sim --test sim -- --ignored`
#[test]
#[ignore = "stress: about a minute of wall time"]
fn admission_pressure_hour() {
    let mut s = scenario::admission_pressure();
    s.minutes = 60;
    let r = simulate(&s);
    println!("{}", r.text);
    assert!(r.stored > 0, "{}", r.text);
    assert!(r.dht.peer_active + r.dht.peer_queued <= 32, "{}", r.text);
}

/// The noise floor A/B comparisons have to clear: each baseline's stored
/// count over seeds 1..=8. `cargo test -p lodestar-crawler-sim --test sim noise_floor -- --ignored --nocapture`
#[test]
#[ignore = "measurement: about 15 s of wall time"]
fn noise_floor() {
    for s in [
        scenario::healthy(),
        scenario::high_latency(),
        scenario::admission_pressure(),
    ] {
        let (mean, min, max) = steady_over_seeds(&s);
        println!(
            "noise {}: steady stored/min mean={mean:.1} min={min:.1} max={max:.1} spread={:.1}%",
            s.name,
            100.0 * (max - min) / mean.max(1.0)
        );
    }
}

/// CR-ADM's switch on the H2 baseline, one short seed: the actor stops
/// refusing for capacity, and the run still conserves and stores.
#[test]
fn coordinated_admission_stops_capacity_refusals() {
    let mut off = scenario::admission_pressure();
    off.minutes = 4;
    let on = Scenario {
        switches: Switches {
            coordinated_admission: true,
            ..Switches::default()
        },
        ..off.clone()
    };
    let (a, b) = (simulate(&off), simulate(&on));
    assert!(a.dht.peer_rejected_capacity > 1_000, "{}", a.text);
    assert_eq!(b.dht.peer_rejected_capacity, 0, "{}", b.text);
    assert!(b.text.contains("coordinated_admission=true"));
    assert!(b.pool.admission[1] > 0, "grants:\n{}", b.text);
    assert!(b.stored > 0, "{}", b.text);
    assert!(b.dht.peer_active + b.dht.peer_queued <= 32, "{}", b.text);
}

/// The CR-ADM screen: both arms on every `SCREEN_SEEDS` seed, per scenario,
/// with what the brief asks the PR to report.
/// `cargo test -p lodestar-crawler-sim --test sim coordinated_admission_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: a few minutes of wall time"]
fn coordinated_admission_screen() {
    let mut production = scenario::admission_pressure();
    production.name = "admission-pressure@defaults";
    production.pool.max_pending = lodestar_sources::PoolConfig::default().max_pending;
    production.pool.retry_backoff = lodestar_sources::PoolConfig::default().retry_backoff;
    for off in [
        scenario::admission_pressure(),
        production,
        scenario::healthy(),
        scenario::high_latency(),
    ] {
        let on = Scenario {
            switches: Switches {
                coordinated_admission: true,
                ..Switches::default()
            },
            ..off.clone()
        };
        println!("\n## {}", off.name);
        println!(
            "seed | arm | actor rejected | pool unaccepted | admitted | completed | evicted (unserved/lookup/peers/fetch) | stored | steady/min"
        );
        let mut diffs = Vec::new();
        let mut steady = [Vec::new(), Vec::new()];
        for seed in SCREEN_SEEDS {
            let mut row = [0.0; 2];
            for (arm, s) in [(0, &off), (1, &on)] {
                let mut s = s.clone();
                s.seed = seed;
                let r = simulate(&s);
                let e = r.pool.evicted_service;
                println!(
                    "{seed} | {} | {} | {} | {} | {} | {}/{}/{}/{} | {} | {:.1}",
                    ["off", "on"][arm],
                    r.dht.peer_rejected,
                    r.pool.lookup_unaccepted,
                    r.dht.peer_admitted,
                    r.dht.lookups_completed,
                    e[0],
                    e[1],
                    e[2],
                    e[3],
                    r.stored,
                    r.steady_stored
                );
                row[arm] = r.steady_stored;
                steady[arm].push(r.steady_stored);
            }
            diffs.push(row[1] - row[0]);
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let spread = |v: &[f64]| {
            let (lo, hi) = v
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| {
                    (a.min(*x), b.max(*x))
                });
            100.0 * (hi - lo) / mean(v).max(1.0)
        };
        println!(
            "steady stored/min: off mean {:.1} (spread {:.1}%), on mean {:.1} (spread {:.1}%), change {:+.1}%; sign test {:?}; diffs {:?}",
            mean(&steady[0]),
            spread(&steady[0]),
            mean(&steady[1]),
            spread(&steady[1]),
            100.0 * (mean(&steady[1]) - mean(&steady[0])) / mean(&steady[0]).max(1.0),
            sign_test(&diffs),
            diffs
                .iter()
                .map(|d| (d * 10.0).round() / 10.0)
                .collect::<Vec<_>>()
        );
    }
}

/// CR-1a-H's switch on a short healthy run whose samplers hold what they
/// list: hinted queries go out and find peers, the guard stays bounded,
/// and the same seed is still byte-identical.
#[test]
fn responder_hints_send_hinted_queries_deterministically() {
    let mut off = scenario::healthy();
    off.minutes = 4;
    off.net.samplers_hold = true;
    let on = Scenario {
        switches: Switches {
            responder_hints: true,
            ..Switches::default()
        },
        ..off.clone()
    };
    let (a, b) = (simulate(&off), simulate(&on));
    assert_eq!(a.dht.hint_queries + a.dht.hints_captured, 0, "{}", a.text);
    assert!(b.text.contains("responder_hints=true"));
    assert!(b.dht.hints_captured > 0, "{}", b.text);
    assert!(b.dht.hint_queries > 0, "{}", b.text);
    assert!(b.dht.hint_useful > 0, "{}", b.text);
    assert!(b.dht.hint_useful <= b.dht.hint_queries);
    assert!(b.dht.hint_guard_entries <= 20_000);
    assert!(b.stored > 0, "{}", b.text);
    assert!(b.dht.peer_active + b.dht.peer_queued <= 32, "{}", b.text);
    assert_eq!(simulate(&on).text, b.text);
}

/// The CR-1a-H screen: hints off against on over `SCREEN_SEEDS`, both arms
/// on a network whose samplers answer `get_peers` for what they list.
/// `cargo test -p lodestar-crawler-sim --test sim responder_hints_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: a few minutes of wall time"]
fn responder_hints_screen() {
    for mut off in [
        scenario::high_latency(),
        scenario::healthy(),
        scenario::admission_pressure(),
    ] {
        off.net.samplers_hold = true;
        let on = Scenario {
            switches: Switches {
                responder_hints: true,
                ..Switches::default()
            },
            ..off.clone()
        };
        println!("\n## {}", off.name);
        println!(
            "seed | arm | admitted | completed | lookup ms | captured | expired unused | queries | useful | fallbacks (expired/throttled/guard_full/other) | guard skips | stored | steady/min"
        );
        let mut diffs = Vec::new();
        let mut steady = [Vec::new(), Vec::new()];
        let mut ms = [Vec::new(), Vec::new()];
        for seed in SCREEN_SEEDS {
            let mut row = [0.0; 2];
            for (arm, s) in [(0, &off), (1, &on)] {
                let mut s = s.clone();
                s.seed = seed;
                let r = simulate(&s);
                let d = &r.dht;
                let f = d.hint_fallbacks;
                let lookup_ms = d.peer_lookup_millis as f64 / d.peer_lookups_answered.max(1) as f64;
                println!(
                    "{seed} | {} | {} | {} | {:.0} | {} | {} | {} | {} | {}/{}/{}/{} | {} | {} | {:.1}",
                    ["off", "on"][arm],
                    d.peer_admitted,
                    d.lookups_completed,
                    lookup_ms,
                    d.hints_captured,
                    d.hints_expired,
                    d.hint_queries,
                    d.hint_useful,
                    f[0],
                    f[4],
                    f[5],
                    f[1] + f[2] + f[3] + f[6],
                    d.hint_guard_skips,
                    r.stored,
                    r.steady_stored
                );
                row[arm] = r.steady_stored;
                steady[arm].push(r.steady_stored);
                ms[arm].push(lookup_ms);
            }
            diffs.push(row[1] - row[0]);
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let spread = |v: &[f64]| {
            let (lo, hi) = v
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| {
                    (a.min(*x), b.max(*x))
                });
            100.0 * (hi - lo) / mean(v).max(1.0)
        };
        println!(
            "steady stored/min: off mean {:.1} (spread {:.1}%), on mean {:.1}, change {:+.1}%; lookup ms: off {:.0}, on {:.0}; sign test {:?}; diffs {:?}",
            mean(&steady[0]),
            spread(&steady[0]),
            mean(&steady[1]),
            100.0 * (mean(&steady[1]) - mean(&steady[0])) / mean(&steady[0]).max(1.0),
            mean(&ms[0]),
            mean(&ms[1]),
            sign_test(&diffs),
            diffs
                .iter()
                .map(|d| (d * 10.0).round() / 10.0)
                .collect::<Vec<_>>()
        );
    }
}

/// CR-1a-S's switch on a short healthy run: sessions really stream (the
/// glue forwards them; without it the "on" arm would quietly run the old
/// path), the off arm counts nothing, and the same seed is byte-identical.
#[test]
fn streaming_peers_stream_batches_deterministically() {
    let mut off = scenario::healthy();
    off.minutes = 4;
    let on = Scenario {
        switches: Switches {
            streaming_peers: true,
            ..Switches::default()
        },
        ..off.clone()
    };
    let (a, b) = (simulate(&off), simulate(&on));
    assert_eq!(a.dht.peer_stream_batches, 0, "{}", a.text);
    assert_eq!(a.pool.stream_batches, 0, "{}", a.text);
    assert!(b.text.contains("streaming_peers=true"));
    assert!(b.dht.peer_stream_batches > 0, "{}", b.text);
    assert!(b.pool.stream_batches > 0, "{}", b.text);
    assert!(
        b.pool.stream_terminals.iter().sum::<u64>() > 0,
        "{}",
        b.text
    );
    assert!(b.pool.stream_first_fetches > 0, "{}", b.text);
    assert!(b.stored > 0, "{}", b.text);
    assert!(b.dht.peer_active + b.dht.peer_queued <= 32, "{}", b.text);
    assert_eq!(simulate(&on).text, b.text);
}

/// The CR-1a-S screen: streaming off against on over `SCREEN_SEEDS`, on
/// each baseline scenario. Conversion is stored per admitted lookup. Time
/// to first fetch is, off, the lookup's run time (peers arrive only at its
/// end) and, on, the time to the first batch plus the pool's wait from
/// that batch to the fetch.
/// `cargo test -p lodestar-crawler-sim --test sim streaming_peers_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: a few minutes of wall time"]
fn streaming_peers_screen() {
    for off in [
        scenario::healthy(),
        scenario::high_latency(),
        scenario::admission_pressure(),
    ] {
        let on = Scenario {
            switches: Switches {
                streaming_peers: true,
                ..Switches::default()
            },
            ..off.clone()
        };
        println!("\n## {}", off.name);
        println!(
            "seed | arm | admitted | completed | stored | conversion | first fetch ms | batches | backpressure | capped | source failed | steady/min"
        );
        let mut diffs = Vec::new();
        let [mut steady, mut conv, mut first] = <[[Vec<f64>; 2]; 3]>::default();
        for seed in SCREEN_SEEDS {
            let mut row = [0.0; 2];
            for (arm, s) in [(0, &off), (1, &on)] {
                let mut s = s.clone();
                s.seed = seed;
                let r = simulate(&s);
                let d = &r.dht;
                let per = |sum: u64, n: u64| sum as f64 / n.max(1) as f64;
                let first_ms = if arm == 0 {
                    per(d.peer_lookup_millis, d.peer_lookups_answered)
                } else {
                    per(
                        d.peer_stream_first_batch_millis,
                        d.peer_stream_first_batches,
                    ) + per(
                        r.pool.stream_first_fetch_millis,
                        r.pool.stream_first_fetches,
                    )
                };
                let conversion = r.stored as f64 / d.peer_admitted.max(1) as f64;
                println!(
                    "{seed} | {} | {} | {} | {} | {:.3} | {:.0} | {} | {} | {} | {} | {:.1}",
                    ["off", "on"][arm],
                    d.peer_admitted,
                    d.lookups_completed,
                    r.stored,
                    conversion,
                    first_ms,
                    d.peer_stream_batches,
                    d.peer_stream_backpressure,
                    r.text
                        .lines()
                        .find_map(|l| l.strip_prefix("stream_peers_capped="))
                        .unwrap_or("0"),
                    r.pool.stream_terminals[3],
                    r.steady_stored
                );
                row[arm] = r.steady_stored;
                steady[arm].push(r.steady_stored);
                conv[arm].push(conversion);
                first[arm].push(first_ms);
            }
            diffs.push(row[1] - row[0]);
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let spread = |v: &[f64]| {
            let (lo, hi) = v
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| {
                    (a.min(*x), b.max(*x))
                });
            100.0 * (hi - lo) / mean(v).max(1.0)
        };
        println!(
            "steady stored/min: off mean {:.1} (spread {:.1}%), on mean {:.1}, change {:+.1}%; conversion: off {:.3}, on {:.3}; first fetch ms: off {:.0}, on {:.0}; sign test {:?}; diffs {:?}",
            mean(&steady[0]),
            spread(&steady[0]),
            mean(&steady[1]),
            100.0 * (mean(&steady[1]) - mean(&steady[0])) / mean(&steady[0]).max(1.0),
            mean(&conv[0]),
            mean(&conv[1]),
            mean(&first[0]),
            mean(&first[1]),
            sign_test(&diffs),
            diffs
                .iter()
                .map(|d| (d * 10.0).round() / 10.0)
                .collect::<Vec<_>>()
        );
    }
}

/// CR-1b's switch on a short healthy run: sample and exploration targets
/// really take the cursors' prefixes, the off arm counts none, the query
/// rate and BEP 51 intervals hold, and the same seed is byte-identical.
#[test]
fn target_prefixes_sweep_deterministically() {
    let mut off = scenario::healthy();
    off.minutes = 4;
    let on = Scenario {
        switches: Switches {
            target_prefixes: true,
            ..Switches::default()
        },
        ..off.clone()
    };
    let (a, b) = (simulate(&off), simulate(&on));
    assert_eq!(a.dht.target_prefix_queries, [0, 0], "{}", a.text);
    assert_eq!(a.dht.target_prefix_cycles, 0);
    assert!(b.text.contains("target_prefixes=true"));
    let [explore, sample] = b.dht.target_prefix_queries;
    assert!(explore > 0, "{}", b.text);
    assert_eq!(sample, b.dht.samples_sent, "every sample took a prefix");
    assert!(b.dht.target_prefix_cycles > 0, "{}", b.text);
    // Both arms count novelty, so the A/B compares like with like.
    assert!(a.dht.target_novel_nodes[1] > 0 && b.dht.target_novel_nodes[1] > 0);
    // Politeness: the query rate's bucket and the BEP 51 intervals.
    let secs = 60 * u64::from(on.minutes);
    let qps = u64::from(on.intensity.queries_per_sec());
    assert!(b.dht.queries_out <= qps * (secs + 1), "{}", b.text);
    assert_eq!(b.net.sample_early, 0, "{}", b.text);
    assert!(b.net.rate_limited <= a.net.rate_limited, "{}", b.text);
    assert_eq!(simulate(&on).text, b.text);
}

/// The CR-1b screen: random targets against the 256-prefix sweep over
/// `SCREEN_SEEDS`. Stored per minute is the primary metric; new sample
/// hashes, new frontier contacts and the per-call yield are discovery's.
/// `cargo test -p lodestar-crawler-sim --test sim target_prefixes_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: a few minutes of wall time"]
fn target_prefixes_screen() {
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let spread = |v: &[f64]| {
        let (lo, hi) = v
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| {
                (a.min(*x), b.max(*x))
            });
        100.0 * (hi - lo) / mean(v).max(1.0)
    };
    let change = |v: &[Vec<f64>; 2]| 100.0 * (mean(&v[1]) - mean(&v[0])) / mean(&v[0]).max(1.0);
    for off in [
        scenario::healthy(),
        scenario::high_latency(),
        scenario::admission_pressure(),
    ] {
        let on = Scenario {
            switches: Switches {
                target_prefixes: true,
                ..Switches::default()
            },
            ..off.clone()
        };
        println!("\n## {}", off.name);
        println!(
            "seed | arm | samples | new hashes | hashes/sample | novel sample/explore | cycles | early | rate limited | stored | steady/min"
        );
        let mut steady: [Vec<f64>; 2] = Default::default();
        let mut hashes: [Vec<f64>; 2] = Default::default();
        let mut novel: [Vec<f64>; 2] = Default::default();
        let (mut d_stored, mut d_hashes) = (Vec::new(), Vec::new());
        for seed in SCREEN_SEEDS {
            let mut row = [(0.0, 0.0); 2];
            for (arm, s) in [(0, &off), (1, &on)] {
                let mut s = s.clone();
                s.seed = seed;
                let r = simulate(&s);
                let d = &r.dht;
                println!(
                    "{seed} | {} | {} | {} | {:.2} | {}/{} | {} | {} | {} | {} | {:.1}",
                    ["off", "on"][arm],
                    d.samples_sent,
                    d.harvested_sample,
                    d.harvested_sample as f64 / d.samples_sent.max(1) as f64,
                    d.target_novel_nodes[1],
                    d.target_novel_nodes[0],
                    d.target_prefix_cycles,
                    r.net.sample_early,
                    r.net.rate_limited,
                    r.stored,
                    r.steady_stored
                );
                let h = d.harvested_sample as f64;
                row[arm] = (r.steady_stored, h);
                steady[arm].push(r.steady_stored);
                hashes[arm].push(h);
                novel[arm].push(d.target_novel_nodes.iter().sum::<u64>() as f64);
            }
            d_stored.push(row[1].0 - row[0].0);
            d_hashes.push(row[1].1 - row[0].1);
        }
        println!(
            "steady stored/min: off {:.1} (spread {:.1}%), on {:.1}, change {:+.1}%, sign {:?}; new hashes: off {:.0} (spread {:.1}%), on {:.0}, change {:+.1}%, sign {:?}; novel contacts: off {:.0}, on {:.0}, change {:+.1}%",
            mean(&steady[0]),
            spread(&steady[0]),
            mean(&steady[1]),
            change(&steady),
            sign_test(&d_stored),
            mean(&hashes[0]),
            spread(&hashes[0]),
            mean(&hashes[1]),
            change(&hashes),
            sign_test(&d_hashes),
            mean(&novel[0]),
            mean(&novel[1]),
            change(&novel),
        );
    }
}

/// CR-0's 24 h figures the `live-lookup` scenario is calibrated to, each
/// with its tolerance: (name, target, tolerance, value). The 8-seed mean
/// must meet the tolerance, and each seed 1.5 times it. README, "The
/// calibrated scenario".
fn calibration(l: &run::Ledger) -> [(&'static str, f64, f64, f64); 10] {
    [
        ("unanswered", 0.382, 0.03, l.unanswered),
        ("L slots", 30.68, 1.0, l.slots),
        ("W s", 23.86, 1.5, l.w),
        ("admitted/s", 1.286, 0.1, l.admitted_per_s),
        ("y", 0.160, 0.04, l.y),
        ("fetches", 3.66, 0.6, l.fetches),
        ("stored/min", 12.34, 3.1, l.stored_per_min),
        ("queries/s", 76.1, 7.6, l.queries_per_s),
        ("q_all", 59.2, 6.0, l.q_all),
        ("outstanding", 160.0, 24.0, l.outstanding),
    ]
}

/// X-crawler-sim-calibrate: `live-lookup` lands within tolerance of CR-0
/// on every `SCREEN_SEEDS` seed, and on their mean. Prints the table the
/// README quotes:
/// `cargo test -p lodestar-crawler-sim --test sim live_lookup_is_calibrated -- --nocapture`
#[test]
fn live_lookup_is_calibrated() {
    let reports = over_seeds(&scenario::live_lookup());
    let ledgers: Vec<run::Ledger> = reports.iter().map(|r| r.ledger).collect();
    println!(
        "seed | L | admitted/s | W s | W_residence s | q | q_all | y | fetches | stored/min | queries/s | outstanding | unanswered | deadlines/completed"
    );
    let row = |name: String, l: &run::Ledger| {
        println!(
            "{name} | {:.2} | {:.3} | {:.2} | {:.2} | {:.1} | {:.1} | {:.3} | {:.2} | {:.2} | {:.1} | {:.1} | {:.3} | {:.2}",
            l.slots,
            l.admitted_per_s,
            l.w,
            l.w_residence,
            l.q,
            l.q_all,
            l.y,
            l.fetches,
            l.stored_per_min,
            l.queries_per_s,
            l.outstanding,
            l.unanswered,
            l.deadlines_per_completed
        );
    };
    for (seed, l) in SCREEN_SEEDS.zip(&ledgers) {
        row(seed.to_string(), l);
    }
    let n = ledgers.len() as f64;
    let mean = |f: fn(&run::Ledger) -> f64| ledgers.iter().map(f).sum::<f64>() / n;
    let m = run::Ledger {
        slots: mean(|l| l.slots),
        admitted_per_s: mean(|l| l.admitted_per_s),
        w: mean(|l| l.w),
        w_residence: mean(|l| l.w_residence),
        q: mean(|l| l.q),
        q_all: mean(|l| l.q_all),
        y: mean(|l| l.y),
        fetches: mean(|l| l.fetches),
        found: mean(|l| l.found),
        stored_per_min: mean(|l| l.stored_per_min),
        queries_per_s: mean(|l| l.queries_per_s),
        outstanding: mean(|l| l.outstanding),
        unanswered: mean(|l| l.unanswered),
        deadlines_per_completed: mean(|l| l.deadlines_per_completed),
        ended_share: std::array::from_fn(|i| {
            ledgers.iter().map(|l| l.ended_share[i]).sum::<f64>() / n
        }),
    };
    row("mean".into(), &m);
    let mut misses = Vec::new();
    // Each seed is a short run, so it varies more than the 24 h aggregate;
    // the mean carries the calibration (±tol).
    let seeds = SCREEN_SEEDS.map(|s| (format!("seed {s}"), 1.5));
    for ((who, scale), l) in seeds
        .chain([("mean".to_string(), 1.0)])
        .zip(ledgers.iter().chain([&m]))
    {
        for (name, target, tol, v) in calibration(l) {
            let tol = tol * scale;
            if (v - target).abs() > tol {
                misses.push(format!("{who}: {name}={v:.3}, target {target}±{tol}"));
            }
        }
    }
    assert!(
        misses.is_empty(),
        "outside tolerance:\n{}",
        misses.join("\n")
    );
}

/// CR-LOOKUP-END runs deterministically on the calibrated scenario, and
/// with the switch on some lookups end on enough values.
#[test]
fn lookup_end_runs_deterministically() {
    let on = Scenario {
        switches: Switches {
            lookup_end: true,
            ..Switches::default()
        },
        ..scenario::live_lookup()
    };
    let (a, b) = (simulate(&on), simulate(&on));
    assert_eq!(a.text, b.text, "same seed, same run");
    assert!(a.text.contains("lookup_end=true"));
    assert!(a.ledger.ended_share[lodestar_dht::node::LedgerEnd::EnoughValues as usize] > 0.0);
}

/// CR-HINT-FIRST's switch on the calibrated scenario whose samplers hold
/// what they list: hashes are marked one per responder, hinted queries go
/// out, and the same seed is still byte-identical.
#[test]
fn hint_first_marks_and_sends_deterministically() {
    let mut off = scenario::live_lookup();
    off.minutes = 4;
    off.net.samplers_hold = true;
    let on = Scenario {
        switches: Switches {
            hint_first: true,
            ..Switches::default()
        },
        ..off.clone()
    };
    let (a, b) = (simulate(&off), simulate(&on));
    assert_eq!(
        a.dht.hint_first_marked + a.dht.hint_queries,
        0,
        "{}",
        a.text
    );
    assert!(b.text.contains("hint_first=true"));
    assert!(b.dht.hint_first_marked > 0, "{}", b.text);
    assert!(b.dht.hint_queries > 0, "{}", b.text);
    // One hash per reply at most, so no more hints than marks.
    assert!(
        b.dht.hints_captured <= b.dht.hint_first_marked,
        "{}",
        b.text
    );
    assert!(b.dht.peer_active + b.dht.peer_queued <= 32, "{}", b.text);
    assert_eq!(simulate(&on).text, b.text);
}

/// The CR-HINT-FIRST screen: the calibrated `live-lookup` scenario with
/// samplers that hold what they list, off against on over
/// `SCREEN_SEEDS`: as is; with CR-ADM on in both arms (so keys wait for a
/// lookup in the pool, where T1 orders them, not in the actor's queue);
/// and with CR-ADM and CR-LOOKUP-END on in both arms (a hinted request
/// finishes on values only through its end rule).
/// Reports `W`, `q`, `y` and stored per minute, the two figures the change
/// is kept on (stored per slot-second, stored per query), and the hint
/// counts; the off arm's spread is the noise floor.
/// `cargo test -p lodestar-crawler-sim --test sim hint_first_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: a few minutes of wall time"]
fn hint_first_screen() {
    use lodestar_dht::node::LedgerEnd;
    for (coordinated, lookup_end) in [(false, false), (true, false), (true, true)] {
        let mut off = scenario::live_lookup();
        off.net.samplers_hold = true;
        off.switches.coordinated_admission = coordinated;
        off.switches.lookup_end = lookup_end;
        let on = Scenario {
            switches: Switches {
                hint_first: true,
                ..off.switches
            },
            ..off.clone()
        };
        println!("\n## coordinated_admission={coordinated}, lookup_end={lookup_end} in both arms");
        println!(
            "seed | arm | L | W s | q | y | stored/min | stored/slot-s | stored/query | enough_values | marked | expired unused | hint queries | useful | fallbacks expired/throttled | steady/min"
        );
        let per_slot_s = |l: &run::Ledger| l.stored_per_min / 60.0 / l.slots.max(1e-9);
        let per_query = |l: &run::Ledger| l.stored_per_min / 60.0 / l.queries_per_s.max(1e-9);
        let mut rows: Vec<[run::Report; 2]> = Vec::new();
        for seed in SCREEN_SEEDS {
            let pair = [&off, &on].map(|s| {
                let mut s = s.clone();
                s.seed = seed;
                simulate(&s)
            });
            for (arm, r) in pair.iter().enumerate() {
                let (l, d) = (&r.ledger, &r.dht);
                let f = d.hint_fallbacks;
                println!(
                    "{seed} | {} | {:.2} | {:.2} | {:.1} | {:.3} | {:.2} | {:.5} | {:.6} | {:.3} | {} | {} | {} | {} | {}/{} | {:.2}",
                    ["off", "on"][arm],
                    l.slots,
                    l.w,
                    l.q,
                    l.y,
                    l.stored_per_min,
                    per_slot_s(l),
                    per_query(l),
                    l.ended_share[LedgerEnd::EnoughValues as usize],
                    d.hint_first_marked,
                    d.hints_expired,
                    d.hint_queries,
                    d.hint_useful,
                    f[0],
                    f[4],
                    r.steady_stored,
                );
            }
            rows.push(pair);
        }
        let n = rows.len() as f64;
        let mean = |arm: usize, f: &dyn Fn(&run::Report) -> f64| {
            rows.iter().map(|p| f(&p[arm])).sum::<f64>() / n
        };
        for arm in 0..2 {
            println!(
                "mean | {} | W {:.2} | q {:.1} | y {:.3} | stored/min {:.2} | stored/slot-s {:.5} | stored/query {:.6} | steady/min {:.2}",
                ["off", "on"][arm],
                mean(arm, &|r| r.ledger.w),
                mean(arm, &|r| r.ledger.q),
                mean(arm, &|r| r.ledger.y),
                mean(arm, &|r| r.ledger.stored_per_min),
                mean(arm, &|r| per_slot_s(&r.ledger)),
                mean(arm, &|r| per_query(&r.ledger)),
                mean(arm, &|r| r.steady_stored),
            );
        }
        let off_steady: Vec<f64> = rows.iter().map(|p| p[0].steady_stored).collect();
        let (lo, hi) = off_steady
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| {
                (a.min(*x), b.max(*x))
            });
        let diffs: Vec<f64> = rows
            .iter()
            .map(|p| p[1].steady_stored - p[0].steady_stored)
            .collect();
        let rises = |f: &dyn Fn(&run::Ledger) -> f64| {
            rows.iter()
                .filter(|p| f(&p[1].ledger) > f(&p[0].ledger))
                .count()
        };
        println!(
            "off spread {:.1}% of the mean; steady diffs {diffs:.2?}: {:?}; stored/slot-s rose on {}/8 seeds, stored/query on {}/8",
            100.0 * (hi - lo) / mean(0, &|r| r.steady_stored).max(1e-9),
            sign_test(&diffs),
            rises(&per_slot_s),
            rises(&per_query),
        );
    }
}

/// CR-SOFT-TIMEOUT runs deterministically on the calibrated scenario, and
/// with the switch on queries go soft and some soft ones answer late. Off,
/// nothing goes soft.
#[test]
fn soft_timeout_runs_deterministically() {
    let on = Scenario {
        switches: Switches {
            soft_timeout: Some(1),
            ..Switches::default()
        },
        ..scenario::live_lookup()
    };
    let (a, b) = (simulate(&on), simulate(&on));
    assert_eq!(a.text, b.text, "same seed, same run");
    assert!(a.text.contains("soft_timeout=true(after=1s)"));
    assert!(a.dht.soft_timeouts > 0, "queries went soft");
    assert!(a.dht.soft_timeout_late > 0, "the 3 s replies answered late");
    assert!(a.dht.soft_timeout_late <= a.dht.soft_timeouts);
    let off = simulate(&scenario::live_lookup());
    assert_eq!((off.dht.soft_timeouts, off.dht.soft_timeout_late), (0, 0));
}

/// The CR-SOFT-TIMEOUT screen: the calibrated `live-lookup` scenario, the
/// switch off against on at 1 s and at 2 s, over `SCREEN_SEEDS`, with
/// `dht.lookup_end` off and then on in every arm. Reports `W`, `q`, `y`,
/// stored per minute, stored per slot-second and stored per DHT query,
/// late ÷ soft (soft-expired queries answered before the query timeout),
/// and lookup duration p50, p90 and p99 (slot residence). A value
/// passes only if stored per slot-second and stored per query both rise on
/// 8/8 seeds (build-plan §0.5's standing rule) and p90 and p99 are no
/// worse than off, meaned over the seeds (the runner's distribution rule,
/// 2026-11-23).
/// `cargo test -p lodestar-crawler-sim --test sim soft_timeout_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: several minutes of wall time"]
fn soft_timeout_screen() {
    let per_slot_s = |l: &run::Ledger| l.stored_per_min / 60.0 / l.slots.max(1e-9);
    let per_query = |l: &run::Ledger| l.stored_per_min / 60.0 / l.queries_per_s.max(1e-9);
    let late =
        |r: &run::Report| r.dht.soft_timeout_late as f64 / (r.dht.soft_timeouts.max(1) as f64);
    for lookup_end in [false, true] {
        let arm = |soft_timeout| Scenario {
            switches: Switches {
                lookup_end,
                soft_timeout,
                ..Switches::default()
            },
            ..scenario::live_lookup()
        };
        let off = over_seeds(&arm(None));
        for secs in [1, 2] {
            let on = over_seeds(&arm(Some(secs)));
            println!("\n## lookup_end={lookup_end}, soft_timeout off against on (after={secs}s)");
            println!(
                "seed | arm | L | W_little s | W s | q | y | stored/min | stored/slot-s | stored/query | unanswered | soft/lookup | late/soft"
            );
            let mut sums = [[0.0f64; 11]; 2];
            for (seed, pair) in SCREEN_SEEDS.zip(off.iter().zip(&on)) {
                for (i, r) in [pair.0, pair.1].into_iter().enumerate() {
                    let l = &r.ledger;
                    let ended: u64 = r.dht.ledger.ended.iter().sum();
                    let row = [
                        l.slots,
                        l.w,
                        l.w_residence,
                        l.q,
                        l.y,
                        l.stored_per_min,
                        per_slot_s(l),
                        per_query(l),
                        l.unanswered,
                        r.dht.soft_timeouts as f64 / (ended.max(1) as f64),
                        late(r),
                    ];
                    for (s, x) in sums[i].iter_mut().zip(row) {
                        *s += x;
                    }
                    println!(
                        "{seed} | {} | {:.2} | {:.2} | {:.2} | {:.1} | {:.3} | {:.2} | {:.5} | {:.6} | {:.3} | {:.2} | {:.3}",
                        ["off", "on"][i],
                        row[0],
                        row[1],
                        row[2],
                        row[3],
                        row[4],
                        row[5],
                        row[6],
                        row[7],
                        row[8],
                        row[9],
                        row[10],
                    );
                }
            }
            let n = off.len() as f64;
            for (i, s) in sums.iter().enumerate() {
                println!(
                    "mean | {} | {}",
                    ["off", "on"][i],
                    s.iter()
                        .map(|x| format!("{:.4}", x / n))
                        .collect::<Vec<_>>()
                        .join(" | ")
                );
            }
            let rises = |f: &dyn Fn(&run::Ledger) -> f64| {
                off.iter()
                    .zip(&on)
                    .filter(|(a, b)| f(&b.ledger) > f(&a.ledger))
                    .count()
            };
            let diffs: Vec<f64> = off
                .iter()
                .zip(&on)
                .map(|(a, b)| b.steady_stored - a.steady_stored)
                .collect();
            let (slot_up, query_up) = (rises(&per_slot_s), rises(&per_query));
            println!(
                "stored/min diffs {diffs:?}: {:?}; stored/slot-s rose on {slot_up}/8 seeds, stored/query on {query_up}/8",
                sign_test(&diffs),
            );
            // The runner's distribution rule (2026-11-23): lookup duration
            // (each request's slot residence, start to end, after the
            // warmup), each seed's percentiles, meaned over the seeds.
            let mean_pct = |runs: &[run::Report], p: f64| {
                runs.iter()
                    .map(|r| percentile(&r.lookup_ms, p))
                    .sum::<f64>()
                    / runs.len() as f64
            };
            let mut tail_ok = true;
            for p in [0.5, 0.9, 0.99] {
                let (a, b) = (mean_pct(&off, p), mean_pct(&on, p));
                if p > 0.5 && b > a {
                    tail_ok = false;
                }
                println!("lookup ms p{:.0}: off {a:.0}, on {b:.0}", p * 100.0);
            }
            let n_off: usize = off.iter().map(|r| r.lookup_ms.len()).sum();
            let n_on: usize = on.iter().map(|r| r.lookup_ms.len()).sum();
            println!(
                "lookups timed: off {n_off}, on {n_on}; passes: {}",
                slot_up == 8 && query_up == 8 && tail_ok
            );
        }
    }
}

/// The `p` quantile (nearest rank) of `ms`, or 0 when empty.
fn percentile(ms: &[u64], p: f64) -> f64 {
    if ms.is_empty() {
        return 0.0;
    }
    let mut v = ms.to_vec();
    v.sort_unstable();
    let rank = ((p * v.len() as f64).ceil() as usize).clamp(1, v.len());
    v[rank - 1] as f64
}

/// The CR-LOOKUP-END screen: the calibrated `live-lookup` scenario, the
/// switch off against on, over `SCREEN_SEEDS`. Reports `W`, `q` and `y`
/// beside stored per minute, and the two figures the change is kept on:
/// stored per slot-second (`stored/s ÷ L`) and stored per DHT query
/// (`stored ÷ queries_out`). Kept only if both rise.
/// `cargo test -p lodestar-crawler-sim --test sim lookup_end_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: a few minutes of wall time"]
fn lookup_end_screen() {
    let off = scenario::live_lookup();
    let on = Scenario {
        switches: Switches {
            lookup_end: true,
            ..Switches::default()
        },
        ..off.clone()
    };
    print_screen(&off, &on);
}

/// The CR-1c screen: as [`lookup_end_screen`], with `dht.lookup_end` on
/// in both arms (the pair is one treatment, r5.1 A1) and
/// `dht.preset_slots` off against on.
/// `cargo test -p lodestar-crawler-sim --test sim preset_slots_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: a few minutes of wall time"]
fn preset_slots_screen() {
    let lookup_end = Switches {
        lookup_end: true,
        ..Switches::default()
    };
    let off = Scenario {
        switches: lookup_end,
        ..scenario::live_lookup()
    };
    let on = Scenario {
        switches: Switches {
            preset_slots: true,
            ..lookup_end
        },
        ..off.clone()
    };
    print_screen(&off, &on);
}

/// Runs `off` against `on` over `SCREEN_SEEDS` and prints each seed's
/// ledger, the means, and the keep figures.
fn print_screen(off: &Scenario, on: &Scenario) {
    use lodestar_dht::node::LedgerEnd;
    let v = screen(off, on);
    let per_slot_s = |l: &run::Ledger| l.stored_per_min / 60.0 / l.slots.max(1e-9);
    let per_query = |l: &run::Ledger| l.stored_per_min / 60.0 / l.queries_per_s.max(1e-9);
    let share = |l: &run::Ledger, why: LedgerEnd| l.ended_share[why as usize];
    println!(
        "seed | arm | L | admitted/s | W_little s | W s | q | q_all | y | stored/min | stored/slot-s | stored/query | deadline | enough_values | values"
    );
    let mut sums = [[0.0f64; 12]; 2];
    for (seed, pair) in SCREEN_SEEDS.zip(&v.ledgers) {
        for (arm, l) in pair.iter().enumerate() {
            let row = [
                l.slots,
                l.admitted_per_s,
                l.w,
                l.w_residence,
                l.q,
                l.q_all,
                l.y,
                l.stored_per_min,
                per_slot_s(l),
                per_query(l),
                share(l, LedgerEnd::Deadline),
                share(l, LedgerEnd::EnoughValues),
            ];
            for (s, x) in sums[arm].iter_mut().zip(row) {
                *s += x;
            }
            println!(
                "{seed} | {} | {:.2} | {:.3} | {:.2} | {:.2} | {:.1} | {:.1} | {:.3} | {:.2} | {:.5} | {:.6} | {:.3} | {:.3} | {:.3}",
                ["off", "on"][arm],
                row[0],
                row[1],
                row[2],
                row[3],
                row[4],
                row[5],
                row[6],
                row[7],
                row[8],
                row[9],
                row[10],
                row[11],
                share(l, LedgerEnd::Values),
            );
        }
    }
    let n = v.ledgers.len() as f64;
    for (arm, s) in sums.iter().enumerate() {
        println!(
            "mean | {} | {}",
            ["off", "on"][arm],
            s.iter()
                .map(|x| format!("{:.4}", x / n))
                .collect::<Vec<_>>()
                .join(" | ")
        );
    }
    let rises =
        |f: &dyn Fn(&run::Ledger) -> f64| v.ledgers.iter().filter(|p| f(&p[1]) > f(&p[0])).count();
    println!(
        "stored/min diffs {:?}: {:?}; stored/slot-s rose on {}/8 seeds, stored/query on {}/8",
        v.diffs,
        v.outcome,
        rises(&per_slot_s),
        rises(&per_query),
    );
}

/// X-sampler-frontier-starve's reproduction: why the sampler's rate falls
/// once every known node is cooling. `base` at 20,000 nodes, Balanced, 90
/// simulated minutes, seed 1, in four arms:
/// - **A**, `dht.sampler_cooldown_split` on, with `base`'s loss (2 % each
///   way), error replies (0.5 %) and remote rate limit (20 a second per
///   remote node, which our sampling never reaches);
/// - **B**, the same with the split off;
/// - **C**, the split on, without loss, error replies or the rate limit;
/// - **D** (CR-SAMPLE-BACKOFF-ESCALATE), A with
///   `dht.sample_backoff_escalate` on: a node's first failed sample in a
///   row cools for `FIRST_FAILURE_BACKOFF`, a second for 6 h, and a KRPC
///   204 for 6 h at once.
///
/// It prints samples a minute and the frontier's and cooldowns' means,
/// per 10 minutes, and each arm's samples, failed samples, timeouts and
/// repeat samples to nodes that never answered (by whether any reply came
/// back: none, or only errors). Expect the frontier near 0 in every arm
/// after the first pass; A's samples a minute falling steadily (about
/// 1,540 to 860), B equal to A (the 200,000-entry table never fills at
/// this size, so the split is inert), C flat (about 1,730), and D close to
/// C. The difference is the 6 h cooldown after one failed sample:
/// `docs/decisions/2026-11-21-X-sampler-frontier-starve.md` and
/// `docs/decisions/2026-11-21-CR-SAMPLE-BACKOFF-ESCALATE.md`.
/// About 21 s of wall time per arm, about 90 s in all.
/// `cargo test -p lodestar-crawler-sim --test sim sampler_starve -- --ignored --nocapture`
#[test]
#[ignore = "measurement: about a minute and a half of wall time"]
fn sampler_starve() {
    let mut a = scenario::base("sampler-starve");
    a.minutes = 90;
    a.net.nodes = 20_000;
    a.switches.sampler_cooldown_split = true;
    let mut b = a.clone();
    b.switches.sampler_cooldown_split = false;
    let mut c = a.clone();
    c.net.loss_permille = 0;
    c.net.error_permille = 0;
    c.net.rate_limit_qps = None;
    let mut d = a.clone();
    d.switches.sample_backoff_escalate = true;
    println!(
        "first failure backoff {} s",
        lodestar_dht::node::testing::SAMPLE_FIRST_FAILURE_BACKOFF.as_secs()
    );
    println!("arm | minutes | samples/min | frontier mean | cooling mean");
    for (arm, s) in [("A", &a), ("B", &b), ("C", &c), ("D", &d)] {
        let r = simulate(s);
        for (k, block) in r.sampling.chunks(10).enumerate() {
            let n = block.len() as f64;
            println!(
                "{arm} | {}-{} | {:.0} | {:.1} | {:.0}",
                k * 10 + 1,
                k * 10 + block.len(),
                block.iter().map(|m| m.samples as f64).sum::<f64>() / n,
                block.iter().map(|m| m.frontier).sum::<f64>() / n,
                block.iter().map(|m| m.cooling).sum::<f64>() / n,
            );
        }
        let rep = repeats(&r.asks);
        println!(
            "{arm} | total | samples {} | failed samples {} | timeouts {} | \
             never answered: nodes {} repeats {} (silent {}, errors only {})",
            r.dht.samples_sent,
            r.dht.sample_failures,
            r.dht.timeouts,
            rep.nodes,
            rep.silent + rep.errors_only,
            rep.silent,
            rep.errors_only
        );
    }
}

/// Samples to nodes that never answered a sample with a BEP 51 interval.
#[derive(Debug, Default, PartialEq, Eq)]
struct Repeats {
    /// Nodes sampled, none of whose samples got an interval back.
    nodes: u64,
    /// Samples after the first to those of them no reply ever came from...
    silent: u64,
    /// ...and to those that sent only KRPC errors.
    errors_only: u64,
}

fn repeats(asks: &[net::SampleAsk]) -> Repeats {
    // Per node: samples, and whether any reply or any interval came back.
    let mut by: std::collections::HashMap<std::net::SocketAddr, (u64, bool, bool)> =
        std::collections::HashMap::new();
    for a in asks {
        let e = by.entry(a.to).or_default();
        e.0 += 1;
        e.1 |= a.reply.is_some();
        e.2 |= matches!(a.reply, Some((_, Some(_))));
    }
    let mut r = Repeats::default();
    for (n, replied, answered) in by.into_values() {
        if answered {
            continue;
        }
        r.nodes += 1;
        if replied {
            r.errors_only += n - 1;
        } else {
            r.silent += n - 1;
        }
    }
    r
}

#[test]
fn repeats_count_only_nodes_that_never_answered() {
    let t = tokio::time::Instant::now();
    let at = |n: u8| std::net::SocketAddr::from(([24, 0, 0, n], 6881));
    let ask = |n, reply| net::SampleAsk::new(at(n), t, reply);
    let asks = [
        // Answered once: never counted.
        ask(1, None),
        ask(1, Some((t, Some(300)))),
        ask(1, None),
        // Silent three times: two repeats.
        ask(2, None),
        ask(2, None),
        ask(2, None),
        // Errors only: one repeat.
        ask(3, Some((t, None))),
        ask(3, None),
        // Sampled once: a node, no repeat.
        ask(4, None),
    ];
    assert_eq!(
        repeats(&asks),
        Repeats {
            nodes: 3,
            silent: 2,
            errors_only: 1
        }
    );
}

/// X-latency-searchable: the switches both round-1 arms ran with, under
/// which the fresh band acts (it needs coordinated admission).
fn latency_switches() -> Switches {
    Switches {
        coordinated_admission: true,
        responder_hints: true,
        hint_first: true,
        streaming_peers: true,
        target_prefixes: true,
        lookup_end: true,
        soft_timeout: Some(1),
        preset_slots: true,
        ..Switches::default()
    }
}

/// `s` under [`latency_switches`], with the fresh band or the old FIFO.
fn latency_arm(s: Scenario, band: bool) -> Scenario {
    let mut s = Scenario {
        switches: latency_switches(),
        ..s
    };
    s.pool.fresh_band = band.then_some(lodestar_sources::pool::FreshBand::DEFAULT);
    s
}

/// One arm's latency numbers: (stored, backlog p50, clear p95, backlog
/// samples, clear samples), quantiles in seconds.
fn latency_row(r: &run::Report) -> (u64, Option<i64>, Option<i64>, usize, usize) {
    let g = r.regimes();
    (
        r.stored,
        run::quantile(&g.backlog, 0.5),
        run::quantile(&g.clear, 0.95),
        g.backlog.len(),
        g.clear.len(),
    )
}

/// Runs each scenario on its own thread (each has its own runtime, so the
/// threads don't change any run's result).
fn simulate_all(arms: &[Scenario]) -> Vec<run::Report> {
    std::thread::scope(|scope| {
        let runs: Vec<_> = arms
            .iter()
            .map(|s| scope.spawn(move || simulate(s)))
            .collect();
        runs.into_iter()
            .map(|r| r.join().expect("sim thread"))
            .collect()
    })
}

/// X-latency-searchable (owner-decisions §2.115): under a steady overload
/// the fresh band puts half of the keys that met the backlog in storage
/// within 120 s, and stores no fewer than the FIFO did beyond the seeds'
/// noise: at least 95 % of it (the screen's stored spread is 4.7 % for
/// the FIFO and 5.5 % for the band, in the decisions file). One seed
/// here; `latency_regimes_screen` runs them all.
#[test]
fn the_backlog_regime_meets_its_target_under_steady_overload() {
    let base = scenario::steady_overload();
    let runs = simulate_all(&[latency_arm(base.clone(), true), latency_arm(base, false)]);
    let (band, fifo) = (latency_row(&runs[0]), latency_row(&runs[1]));
    println!("steady-overload band {band:?} fifo {fifo:?}");
    assert!(
        band.3 > 1_000,
        "the run spent its time in backlog: {band:?}"
    );
    let p50 = band.1.expect("backlog samples");
    assert!(p50 <= 120, "backlog-regime p50 {p50} s: {band:?}");
    assert!(
        band.0 as f64 >= 0.95 * fifo.0 as f64,
        "stored {} against the FIFO's {}",
        band.0,
        fifo.0
    );
}

/// X-latency-searchable: on the baselines, the keys that never met a
/// backlog are stored within 600 s at p95, with the band on. Asserted on
/// healthy, which never enters one, and on any scenario with at least 100
/// clear samples; the rest are printed with their counts (runner's
/// ruling). admission-pressure and high-latency spend most of the run in
/// backlog. high-latency's burst (thousands of keys a minute against a
/// few hundred lookups) can't put half its backlog within 120 s under any
/// order; its backlog p50 is printed for the decisions file, not asserted.
#[test]
fn the_clear_regime_meets_its_target_on_the_baselines() {
    let mut arms = Vec::new();
    for mut s in [
        scenario::healthy(),
        scenario::admission_pressure(),
        scenario::high_latency(),
    ] {
        s.minutes = 60;
        arms.push(latency_arm(s, true));
    }
    let runs = simulate_all(&arms);
    for (s, r) in arms.iter().zip(&runs) {
        let row = latency_row(r);
        println!(
            "{} band (stored, backlog p50, clear p95, backlog n, clear n) {row:?}",
            s.name
        );
        if s.name == "healthy" || row.4 >= 100 {
            let p95 = row.2.expect("clear samples");
            assert!(p95 <= 600, "{}: clear-regime p95 {p95} s: {row:?}", s.name);
        }
    }
}

/// X-latency-searchable's screen: FIFO against the band on every
/// [`SCREEN_SEEDS`] seed, steady overload and the baselines, for the
/// decisions file.
/// `cargo test -p lodestar-crawler-sim --test sim latency_regimes_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: about ten minutes of wall time"]
fn latency_regimes_screen() {
    let mut bases = vec![scenario::steady_overload()];
    for mut s in [
        scenario::healthy(),
        scenario::admission_pressure(),
        scenario::high_latency(),
    ] {
        s.minutes = 60;
        bases.push(s);
    }
    println!(
        "scenario | arm | seed | stored | backlog p50 | clear p95 | backlog n | clear n | mean wait | stored/harvested | backlog p50 by discovery only | samples_sent | harvested"
    );
    for base in bases {
        for band in [false, true] {
            let arms: Vec<Scenario> = SCREEN_SEEDS
                .map(|seed| Scenario {
                    seed,
                    ..latency_arm(base.clone(), band)
                })
                .collect();
            for (s, r) in arms.iter().zip(simulate_all(&arms)) {
                let row = latency_row(&r);
                let mean = r.latency.iter().map(|&(_, w)| w as f64).sum::<f64>()
                    / r.latency.len().max(1) as f64;
                // The rule approved at step 0, for comparison: in backlog
                // when discovered, by the transitions noticed by storage.
                let at_discovery: Vec<i64> = r
                    .latency
                    .iter()
                    .filter(|&&(found, waited)| {
                        let known = r
                            .backlog_noticed
                            .partition_point(|&at| at <= found + waited);
                        lodestar_sources::pool::backlog::in_backlog_at(&r.backlog[..known], found)
                    })
                    .map(|&(_, w)| w)
                    .collect();
                println!(
                    "{} | {} | {} | {} | {:?} | {:?} | {} | {} | {:.0} | {:.3} | {:?} | {} | {}",
                    s.name,
                    ["fifo", "band"][usize::from(band)],
                    s.seed,
                    row.0,
                    row.1,
                    row.2,
                    row.3,
                    row.4,
                    mean,
                    row.0 as f64 / r.dht.harvested_sample.max(1) as f64,
                    run::quantile(&at_discovery, 0.5),
                    r.dht.samples_sent,
                    r.dht.harvested_sample
                );
            }
        }
    }
}

/// X-cr-balanced-rate: what Balanced's rate, slots and sampling share give
/// with every switch of the 1.0 defaults on, where lookups can't keep up
/// (`live-lookup`, `steady-overload`) and where they can (`healthy`). One
/// row a seed, then the mean. To compare two builds, run it on each.
/// `cargo test -p lodestar-crawler-sim --test sim balanced_rate_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: minutes of wall time"]
fn balanced_rate_screen() {
    use lodestar_dht::node::LedgerEnd;
    let mut live = scenario::live_lookup();
    live.minutes = 30;
    let mut overload = scenario::steady_overload();
    overload.minutes = 60;
    overload.ledger = true;
    let mut healthy = scenario::healthy();
    healthy.minutes = 30;
    healthy.ledger = true;
    println!(
        "scenario | seed | stored/min | steady/min | queries/s | samples/s | lookups/s | L | W s | q | y | ended on values | on enough | hinted/lookup | useful hints/lookup | stored/1,000 queries | backlog p50 s | clear p95 s | found/min | spill"
    );
    for base in [live, overload, healthy] {
        let arms: Vec<Scenario> = SCREEN_SEEDS
            .map(|seed| {
                let mut s = latency_arm(base.clone(), true);
                s.switches.sampler_cooldown_split = true;
                s.switches.sample_backoff_escalate = true;
                Scenario { seed, ..s }
            })
            .collect();
        let rows: Vec<Vec<f64>> = simulate_all(&arms)
            .iter()
            .map(|r| {
                let (l, d) = (&r.ledger, &r.dht);
                let secs = r.sampling.len() as f64 * 60.0;
                let per_lookup = |n: u64| n as f64 / d.peer_admitted.max(1) as f64;
                let g = r.regimes();
                let q = |v: &[i64], at| run::quantile(v, at).map_or(f64::NAN, |s| s as f64);
                vec![
                    l.stored_per_min,
                    r.steady_stored,
                    l.queries_per_s,
                    d.samples_sent as f64 / secs,
                    l.admitted_per_s,
                    l.slots,
                    l.w,
                    l.q,
                    l.y,
                    l.ended_share[LedgerEnd::Values as usize],
                    l.ended_share[LedgerEnd::EnoughValues as usize],
                    per_lookup(d.hint_queries),
                    per_lookup(d.hint_useful),
                    l.stored_per_min / 60.0 / l.queries_per_s.max(1e-9) * 1000.0,
                    q(&g.backlog, 0.5),
                    q(&g.clear, 0.95),
                    d.harvested_sample as f64 / secs * 60.0,
                    d.sample_spill_slots as f64,
                ]
            })
            .collect();
        let line = |who: String, row: &[f64]| {
            let row: Vec<String> = row.iter().map(|v| format!("{v:.3}")).collect();
            println!("{} | {who} | {}", base.name, row.join(" | "));
        };
        for (s, row) in arms.iter().zip(&rows) {
            line(s.seed.to_string(), row);
        }
        let mean: Vec<f64> = (0..rows[0].len())
            .map(|i| rows.iter().map(|r| r[i]).sum::<f64>() / rows.len() as f64)
            .collect();
        line("mean".to_owned(), &mean);
    }
}

/// X-latency-searchable: the band's age, for the runner's §2.26 call. The
/// band at 300 s, 900 s and with no aging (`Duration::MAX`), on every
/// [`SCREEN_SEEDS`] seed and the four scenarios.
/// `cargo test -p lodestar-crawler-sim --test sim band_age_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: about half an hour of wall time"]
fn band_age_screen() {
    let mut bases = vec![scenario::steady_overload()];
    for mut s in [
        scenario::healthy(),
        scenario::admission_pressure(),
        scenario::high_latency(),
    ] {
        s.minutes = 60;
        bases.push(s);
    }
    println!("scenario | age | seed | stored | backlog p50 | clear p95 | backlog n | clear n");
    for base in bases {
        for age in [300, 900, u64::MAX] {
            let arms: Vec<Scenario> = SCREEN_SEEDS
                .map(|seed| {
                    let mut s = Scenario {
                        seed,
                        ..latency_arm(base.clone(), true)
                    };
                    s.pool.fresh_band = Some(lodestar_sources::pool::FreshBand {
                        age: std::time::Duration::from_secs(age),
                        ..lodestar_sources::pool::FreshBand::DEFAULT
                    });
                    s
                })
                .collect();
            for (s, r) in arms.iter().zip(simulate_all(&arms)) {
                let row = latency_row(&r);
                println!(
                    "{} | {} | {} | {} | {:?} | {:?} | {} | {}",
                    s.name,
                    if age == u64::MAX {
                        "none".to_string()
                    } else {
                        age.to_string()
                    },
                    s.seed,
                    row.0,
                    row.1,
                    row.2,
                    row.3,
                    row.4
                );
            }
        }
    }
}

/// X-verify-feed-share: a crawl that never catches up, on the calibrated
/// live lookup, with 80,000 keys waiting from the start, beside a library
/// the verify feeder works through (or none, `wanted` 0).
fn imports(switches: Switches, wanted: usize) -> Scenario {
    let mut s = Scenario {
        switches,
        ..scenario::live_lookup()
    };
    s.minutes = 20;
    s.imports = Some(scenario::Imports {
        backlog: 80_000,
        wanted,
    });
    s
}

/// X-verify-feed-share: beside a crawl that never catches up, imports hold
/// about an eighth of the slots the DHT has, not of the pool's own limit,
/// and the crawl keeps the rest: with the switches off (32 slots) and on
/// (128). One seed here; the screen below runs them all.
#[test]
fn imports_hold_an_eighth_of_a_saturated_crawl() {
    let arms = [Switches::default(), latency_switches()].map(|switches| Scenario {
        minutes: 8,
        ..imports(switches, 20_000)
    });
    for (r, slots) in simulate_all(&arms).iter().zip([32.0, 128.0]) {
        let r = r.share;
        println!("{slots} slots: {r:?}");
        assert!(r.slots > 0.9 * slots, "the crawl is saturated: {r:?}");
        let share = r.wanted_slots / slots;
        assert!((0.09..=0.13).contains(&share), "{share}: {r:?}");
        let ended = r.wanted_lookups / (r.wanted_lookups + r.crawl_lookups);
        assert!((0.08..=0.17).contains(&ended), "{ended}: {r:?}");
        assert!(r.wanted_stored > 0.0, "{r:?}");
    }
}

/// The crawl with and without a library, the switches off and on, over
/// every [`SCREEN_SEEDS`] seed: who gets the lookups, and what each side
/// stores. For the decisions file.
/// `cargo test -p lodestar-crawler-sim --test sim verify_feed_share_screen -- --ignored --nocapture`
#[test]
#[ignore = "measurement: minutes of wall time"]
fn verify_feed_share_screen() {
    println!(
        "switches | library | seed | crawl lookups/min | wanted lookups/min | new/min | verified/min | slots | wanted slots | s a lookup"
    );
    for (name, switches) in [("off", Switches::default()), ("on", latency_switches())] {
        for wanted in [0, 200_000] {
            let mut sum = [0.0; 7];
            let arms: Vec<Scenario> = SCREEN_SEEDS
                .map(|seed| Scenario {
                    seed,
                    ..imports(switches, wanted)
                })
                .collect();
            for (seed, r) in SCREEN_SEEDS.zip(simulate_all(&arms)) {
                let r = r.share;
                let row = [
                    r.crawl_lookups,
                    r.wanted_lookups,
                    r.crawl_stored,
                    r.wanted_stored,
                    r.slots,
                    r.wanted_slots,
                    r.residence,
                ];
                println!("{name} | {wanted} | {seed} | {}", figures(&row));
                sum.iter_mut().zip(row).for_each(|(s, x)| *s += x);
            }
            let mean = sum.map(|s| s / SCREEN_SEEDS.count() as f64);
            println!("{name} | {wanted} | mean | {}", figures(&mean));
        }
    }
}

fn figures(row: &[f64]) -> String {
    let row: Vec<String> = row.iter().map(|x| format!("{x:.1}")).collect();
    row.join(" | ")
}
