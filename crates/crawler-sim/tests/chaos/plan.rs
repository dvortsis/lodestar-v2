//! The fault plan: a pure function of the seed (M8-CHAOS-1).
//!
//! [`Plan::new`] draws every step up front from one SplitMix64 stream, so a
//! seed always gives the same plan, on any machine; the run only follows
//! it. A failing run prints the whole plan ([`Plan`]'s `Display`), so the
//! seed alone reproduces the schedule. What happens inside a step (which
//! session a re-grant lands on, when the writer flushes) is the real
//! stack's interleaving and isn't controlled: the checks are invariants
//! that hold under any of it.

use std::fmt;

/// SplitMix64: tiny, seedable and the same on every platform.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (`n > 0`).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    /// True `percent` times in a hundred.
    pub fn chance(&mut self, percent: u64) -> bool {
        self.next_u64() % 100 < percent
    }
}

/// Which way a partition holds bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// Worker to coordinator.
    Up,
    /// Coordinator to worker.
    Down,
    Both,
}

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The worker finds these keys and claims them, in order. A key may
    /// also be found by another worker in the same step (`also`), which is
    /// then told it's held elsewhere.
    Find {
        worker: usize,
        keys: Vec<usize>,
        also: Option<(usize, usize)>,
    },
    /// The worker fetches every lease it holds and reports: results for
    /// keys that fetch, `Lost` for the rest. `delay` keeps the messages in
    /// its outbox until its next `Work` (a delayed message).
    Work { worker: usize, delay: bool },
    /// The worker sends its last results batch and outcome reports again,
    /// byte for byte (a duplicated message).
    Replay { worker: usize },
    /// The worker reports outcomes and sends results under tokens that
    /// aren't current: ones it held before, and guessed ones.
    Stale { worker: usize },
    /// Abrupt: the link is cut both ways, the session dropped, the
    /// connection closed. Leases stay with the coordinator; the outbox
    /// (its spool) survives.
    Kill { worker: usize },
    /// A killed worker starts again from its saved credentials and outbox.
    Restart { worker: usize },
    /// Bytes stop in `cut`'s direction, connection kept.
    Partition { worker: usize, cut: Cut },
    /// A partition ends; held bytes go through in order.
    Heal { worker: usize },
    /// The worker's connection closes (both ends see it drop).
    Sever { worker: usize },
    /// The coordinator shuts down cleanly and starts again on its store.
    RestartCoordinator,
    /// Base time jumps a lease TTL and a second: live workers heartbeat
    /// first, then the coordinator ticks, so only silent workers' leases
    /// expire and wait for re-grant.
    Expire,
    /// One heartbeat of base time, with heartbeats and a tick.
    Tick,
}

/// The shape of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub workers: usize,
    pub keys: usize,
    /// Steps drawn after the first finds (the drain isn't counted).
    pub steps: usize,
    /// At most this many coordinator restarts (each waits for the wall
    /// second to change, for a new epoch).
    pub coordinator_restarts: usize,
}

impl Shape {
    /// The smoke shape `cargo test` runs.
    pub const SMOKE: Shape = Shape {
        workers: 3,
        keys: 18,
        steps: 22,
        coordinator_restarts: 1,
    };

    /// The long shape M8-CI's seed ranges run.
    pub const LONG: Shape = Shape {
        workers: 4,
        keys: 48,
        steps: 80,
        coordinator_restarts: 3,
    };
}

/// What happens to a key's fetch: every holder sees the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Fetches,
    Lost,
}

/// A seed's whole schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub seed: u64,
    pub shape: Shape,
    pub fates: Vec<Fate>,
    pub steps: Vec<Step>,
}

/// A worker as the generator tracks it, so it only draws steps that make
/// sense (no work on a dead or cut-off worker).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Up {
    Live,
    Dead,
    Cut,
}

impl Plan {
    pub fn new(seed: u64, shape: Shape) -> Plan {
        assert!(shape.workers >= 2 && shape.keys > 0);
        let mut rng = Rng::new(seed);
        let fates = (0..shape.keys)
            .map(|_| {
                if rng.chance(70) {
                    Fate::Fetches
                } else {
                    Fate::Lost
                }
            })
            .collect();
        let mut state = vec![Up::Live; shape.workers];
        let mut unfound: Vec<usize> = (0..shape.keys).collect();
        let mut restarts = 0;
        let mut steps = Vec::new();
        let mut drawn = 0;
        // Every key is found, most before the faults start.
        while drawn < shape.steps || !unfound.is_empty() {
            let live: Vec<usize> = (0..shape.workers)
                .filter(|&w| state[w] == Up::Live)
                .collect();
            let roll = rng.below(100);
            let step = if !unfound.is_empty() && (roll < 30 || drawn >= shape.steps) {
                if live.is_empty() {
                    // Bring one back first.
                    let w = rng.below(shape.workers);
                    let s = if state[w] == Up::Dead {
                        Step::Restart { worker: w }
                    } else {
                        Step::Heal { worker: w }
                    };
                    state[w] = Up::Live;
                    s
                } else {
                    let worker = live[rng.below(live.len())];
                    let n = (1 + rng.below(4)).min(unfound.len());
                    let keys: Vec<usize> = (0..n)
                        .map(|_| unfound.remove(rng.below(unfound.len())))
                        .collect();
                    let others: Vec<usize> =
                        live.iter().copied().filter(|&o| o != worker).collect();
                    let also = (!others.is_empty() && rng.chance(35))
                        .then(|| (others[rng.below(others.len())], keys[rng.below(keys.len())]));
                    Step::Find { worker, keys, also }
                }
            } else {
                let w = rng.below(shape.workers);
                match (state[w], rng.below(100)) {
                    (Up::Live, 0..=29) => Step::Work {
                        worker: w,
                        delay: rng.chance(20),
                    },
                    (Up::Live, 30..=37) => Step::Replay { worker: w },
                    (Up::Live, 38..=45) => Step::Stale { worker: w },
                    (Up::Live, 46..=53) if live.len() > 1 => {
                        state[w] = Up::Dead;
                        Step::Kill { worker: w }
                    }
                    (Up::Live, 54..=61) if live.len() > 1 => {
                        state[w] = Up::Cut;
                        let cut = [Cut::Up, Cut::Down, Cut::Both][rng.below(3)];
                        Step::Partition { worker: w, cut }
                    }
                    (Up::Live, 62..=67) => Step::Sever { worker: w },
                    (_, 68..=71) if restarts < shape.coordinator_restarts => {
                        restarts += 1;
                        Step::RestartCoordinator
                    }
                    (_, 72..=81) => Step::Expire,
                    (Up::Dead, _) => {
                        state[w] = Up::Live;
                        Step::Restart { worker: w }
                    }
                    (Up::Cut, _) => {
                        state[w] = Up::Live;
                        Step::Heal { worker: w }
                    }
                    _ => Step::Tick,
                }
            };
            steps.push(step);
            drawn += 1;
        }
        // Every plan fences and repeats at least once, on a worker that is
        // up by then (the drain brings the rest back after).
        for make in [
            (|worker| Step::Stale { worker }) as fn(usize) -> Step,
            |worker| Step::Replay { worker },
        ] {
            let probe = make(0);
            let has = steps
                .iter()
                .any(|s| std::mem::discriminant(s) == std::mem::discriminant(&probe));
            if !has {
                let live: Vec<usize> = (0..shape.workers)
                    .filter(|&w| state[w] == Up::Live)
                    .collect();
                let w = match live.first() {
                    Some(&w) => w,
                    None => {
                        let w = rng.below(shape.workers);
                        steps.push(if state[w] == Up::Dead {
                            Step::Restart { worker: w }
                        } else {
                            Step::Heal { worker: w }
                        });
                        state[w] = Up::Live;
                        w
                    }
                };
                steps.push(make(w));
            }
        }
        Plan {
            seed,
            shape,
            fates,
            steps,
        }
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "seed {} with {:?}", self.seed, self.shape)?;
        let fates: String = self
            .fates
            .iter()
            .map(|x| if *x == Fate::Fetches { 'F' } else { 'L' })
            .collect();
        writeln!(f, "  fates {fates}")?;
        for (i, s) in self.steps.iter().enumerate() {
            writeln!(f, "  {i:>3} {s:?}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix_matches_its_reference_values() {
        // The first outputs for seed 0 (Vigna's reference implementation).
        let mut r = Rng::new(0);
        assert_eq!(r.next_u64(), 0xe220_a839_7b1d_cdaf);
        assert_eq!(r.next_u64(), 0x6e78_9e6a_a1b9_65f4);
    }
}
