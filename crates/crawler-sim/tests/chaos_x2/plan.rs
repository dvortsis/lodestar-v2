//! This target's fault plan: M8-CHAOS-1's plan for the same seed, with
//! spool kill points, replayed segments and coordinator crashes laid over
//! it. Like it, a pure function of the seed.

use std::fmt;

use lodestar_cluster::proto::PROTOCOL_MINOR;

use super::chaos::plan::{Fate, Plan as Base, Rng, Shape, Step as BaseStep};

/// Where a worker is killed while it sends results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillAt {
    /// Spooled, nothing sent.
    Spooled,
    /// The coordinator has read the batches; no answer arrives.
    Sent,
    /// The answers arrived; the spooled segments are still there.
    Answered,
    /// During the last append: its frame is cut short on disk.
    Torn,
}

/// What a coordinator crash interrupts. Its fetch queue is always saved
/// first, as its saver does on a timer; the rest happens after that save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crash {
    /// The worker whose messages it interrupts.
    pub worker: usize,
    /// Found before the save (one key that fetches, one that's lost).
    pub before: [usize; 2],
    /// Found and granted after the save, and not fetched.
    pub after: Option<usize>,
    /// Whether the find of `after` is counted on disk by the crash.
    pub counted: bool,
    /// The worker sends its outcomes after that, and the crash comes:
    pub work: Option<During>,
    /// A key that changes hands after the save.
    pub moved: Option<Moved>,
}

/// A key `from` holds when the queue is saved. `from` is killed and starts
/// again without it, and another worker gets it and fetches it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    pub from: usize,
    pub key: usize,
}

/// When a crash comes, while results are being taken in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum During {
    /// Every outcome is counted on disk.
    Settled,
    /// A result's row is in the store.
    Stored,
    /// The intake has read the results.
    Read,
}

/// A worker's state when it says `Hello` with another protocol major.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skew {
    /// Its good session is up.
    Live,
    /// It has no session, and comes back with the right major at once.
    Away,
    /// It has no session, and its leases' TTL runs out, counted from
    /// before the refused `Hello`.
    Silent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A step of M8-CHAOS-1's plan (its `Replay` and `RestartCoordinator`
    /// may have become the steps below).
    Base(BaseStep),
    /// Fetch, spool and send, killed at a point, then started again.
    WorkKilled {
        worker: usize,
        at: KillAt,
    },
    /// The last removed segment is back in the spool folder, and replayed
    /// after a restart.
    ReplaySegment {
        worker: usize,
    },
    Crash(Crash),
    /// The worker is refused twice: a major below and one above.
    Refused {
        worker: usize,
        skew: Skew,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub seed: u64,
    pub shape: Shape,
    /// The base plan's keys, then the crashes' own.
    pub fates: Vec<Fate>,
    pub steps: Vec<Step>,
    /// A worker of another protocol minor, and which.
    pub other_minor: Option<(usize, u16)>,
}

impl Plan {
    pub fn new(seed: u64, shape: Shape) -> Plan {
        let base = Base::new(seed, shape);
        // A stream of its own, so the base plan stays the seed's.
        let mut rng = Rng::new(seed ^ 0x6368_616f_735f_7832);
        let mut fates = base.fates;
        let mut steps = Vec::new();
        let mut crash = |rng: &mut Rng, worker: usize| {
            let first = fates.len();
            fates.extend([Fate::Fetches, Fate::Lost, Fate::Fetches]);
            Step::Crash(Crash {
                worker,
                before: [first, first + 1],
                after: rng.chance(60).then_some(first + 2),
                counted: rng.chance(50),
                work: rng
                    .chance(75)
                    .then(|| [During::Settled, During::Stored, During::Read][rng.below(3)]),
                moved: None,
            })
        };
        let mut crashed = false;
        for s in base.steps {
            steps.push(match s {
                BaseStep::Work { worker, .. } if rng.chance(35) => Step::WorkKilled {
                    worker,
                    at: [
                        KillAt::Spooled,
                        KillAt::Sent,
                        KillAt::Answered,
                        KillAt::Torn,
                    ][rng.below(4)],
                },
                BaseStep::Replay { worker } => Step::ReplaySegment { worker },
                BaseStep::RestartCoordinator if rng.chance(75) => {
                    crashed = true;
                    let w = rng.below(shape.workers);
                    crash(&mut rng, w)
                }
                s => Step::Base(s),
            });
        }
        // Every plan crashes at least once.
        if !crashed {
            let w = rng.below(shape.workers);
            steps.push(crash(&mut rng, w));
        }
        // Version skew, from a third stream.
        let mut rng = Rng::new(seed ^ 0x736b_6577);
        let minors = [0, 1, 2, 3, PROTOCOL_MINOR + 1];
        let other_minor = (rng.chance(60)).then(|| {
            let worker = rng.below(shape.workers);
            (worker, minors[rng.below(minors.len())])
        });
        let refused = Step::Refused {
            worker: rng.below(shape.workers),
            skew: [Skew::Live, Skew::Away, Skew::Silent][rng.below(3)],
        };
        steps.insert(rng.below(steps.len() + 1), refused);
        // Keys that change hands, from a fourth.
        let mut rng = Rng::new(seed ^ 0x6d_6f76_6564);
        for s in &mut steps {
            if let Step::Crash(c) = s
                && rng.chance(50)
            {
                let others = shape.workers - 1;
                c.moved = Some(Moved {
                    from: (c.worker + 1 + rng.below(others)) % shape.workers,
                    key: fates.len(),
                });
                fates.push(Fate::Fetches);
            }
        }
        Plan {
            seed,
            shape,
            fates,
            steps,
            other_minor,
        }
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "seed {:#x} with {:?}", self.seed, self.shape)?;
        let fates: String = (self.fates.iter())
            .map(|x| if *x == Fate::Fetches { 'F' } else { 'L' })
            .collect();
        writeln!(f, "  fates {fates}, other minor {:?}", self.other_minor)?;
        for (i, s) in self.steps.iter().enumerate() {
            writeln!(f, "  {i:>3} {s:?}")?;
        }
        Ok(())
    }
}
