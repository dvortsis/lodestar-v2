//! Version skew (architecture §19.8, M8-CHAOS-2b). A worker of another
//! protocol major is refused at its `Hello` and nothing changes; one of
//! another minor works, and one below minor 4, which can't be told which of
//! its leases ended, is fenced where it fetches under one.
//!
//! The harness's worker lists its leases on a reconnect at any minor. A
//! real one of minor 0 can't (the list came with minor 1), so minor 0 tests
//! that the coordinator takes such a worker, not its own reconnect.

use std::collections::HashSet;
use std::time::Duration;

use lodestar_cluster::proto::{Capabilities, Hello, MINOR_ENDED, PROTOCOL_MAJOR, StopReason};
use lodestar_cluster::{ClientError, WorkerConfig, WorkerSession, connect};

use super::ledger::{self, Hash, Shown, Table};
use super::plan::Skew;
use super::{Driver, Stale, TTL_SECS, counts};
use crate::chaos::DEADLINE;
use crate::chaos::plan::Fate;

/// What an older worker's reconnect is checked against: the leases before
/// it, the ended ones it had been told the number of, and those the
/// coordinator had named to anyone.
pub struct Before {
    table: Table,
    unnamed: u64,
    named: u64,
}

impl Driver {
    /// The leases it dropped because an `Ended` named them.
    fn dropped(&self, w: usize) -> u64 {
        self.workers[w].w.state().leases_ended
    }

    pub(super) fn told_before(&self, w: usize) -> Before {
        Before {
            table: self.table(),
            unnamed: self.workers[w].w.state().unnamed,
            named: self.run().coord.server.snapshot().reconcile_ended,
        }
    }

    /// A worker below minor 4 gets the right number of ended leases, and no
    /// `Ended` message.
    pub(super) fn told(
        &mut self,
        w: usize,
        before: &Before,
        listed: &HashSet<(Hash, u64)>,
    ) -> Result<(), String> {
        if self.workers[w].w.minor >= MINOR_ENDED {
            return Ok(());
        }
        let worker = &self.workers[w].w;
        let told = worker.state().unnamed - before.unnamed;
        // By the coordinator's count, and by what reached the worker.
        let named = self.run().coord.server.snapshot().reconcile_ended - before.named;
        let named = named + self.dropped(w);
        let after = self.table();
        ledger::told_right(worker.id, listed, &before.table, &after, told, named)?;
        self.report.unnamed += told;
        Ok(())
    }

    /// At the end: nothing ever named an ended lease to a worker too old for
    /// it, however late the message came.
    pub(super) fn never_named(&self) -> Result<(), String> {
        for (i, w) in self.workers.iter().enumerate() {
            if w.w.minor < MINOR_ENDED && self.dropped(i) > 0 {
                return Err(format!("version skew: worker {i} was sent `Ended`"));
            }
        }
        Ok(())
    }

    /// An older worker fetched these under leases that had ended. Each result
    /// and loss must be stale, whether another worker has the key now, it
    /// waits for a re-grant, or a crash forgot it. Kept out of
    /// the fetch log: the overlap is known, and counted here instead.
    pub(super) async fn overlapped(
        &mut self,
        w: usize,
        leases: Vec<(Hash, u64)>,
    ) -> Result<(), String> {
        self.send(w).await?;
        let sent: Vec<Stale> = (leases.into_iter())
            .map(|(key, token)| {
                let record = self.keys[self.by_hash[&key]].fate == Fate::Fetches;
                Stale {
                    key,
                    token,
                    report: !record,
                    record,
                }
            })
            .collect();
        self.send_stale(w, &sent).await?;
        let results = sent.iter().filter(|s| s.record).count();
        self.report.overlap_results += results;
        self.report.overlap_losses += sent.len() - results;
        Ok(())
    }

    fn shown(&self) -> Shown {
        let s = self.run().coord.server.snapshot();
        Shown {
            leases: self.table(),
            waiting: s.pending,
            counts: counts(&self.db()),
            sessions: s.sessions,
            version_refused: s.version_refused,
            workers: format!("{:?}", s.workers),
        }
    }

    /// Worker `w` says `Hello` with a major below and one above the
    /// coordinator's: each is refused by name, and nothing else changes.
    async fn hello_refused(&mut self, w: usize) -> Result<(), String> {
        let before = self.shown();
        let majors = [0, PROTOCOL_MAJOR + 1];
        for major in majors {
            let worker = &self.workers[w].w;
            let addr = worker.relay.addr.to_string();
            let link = connect(&addr, worker.creds(), self.clock.clone(), DEADLINE)
                .await
                .map_err(|e| format!("worker {w}'s connection: {e:?}"))?;
            let hello = Hello {
                major,
                ..Hello::new(worker.id.0, Capabilities::default())
            };
            let got =
                WorkerSession::start(link, hello, self.clock.clone(), WorkerConfig::default());
            match got.await {
                Err(ClientError::Stopped(StopReason::VersionMismatch { coordinator_major }))
                    if coordinator_major == PROTOCOL_MAJOR => {}
                Err(e) => return Err(format!("version skew: major {major} got {e:?}")),
                Ok(_) => return Err(format!("version skew: major {major} got a session")),
            }
        }
        ledger::refused_cleanly(&before, &self.shown(), majors.len() as u64)
    }

    pub(super) async fn refused(&mut self, worker: usize, skew: Skew) -> Result<(), String> {
        let live = self.reachable();
        let w = if live.contains(&worker) {
            worker
        } else {
            live[0]
        };
        self.ensure_connected(w).await?;
        // Nothing of anyone's on its way, so a change is the refusal's.
        self.send(w).await?;
        self.wait_commits().await?;
        self.wait_counted().await?;
        let id = self.workers[w].w.id;
        let held: Vec<(Hash, u64)> = (self.ledger.table().iter())
            .filter(|(_, l)| l.0 == id)
            .map(|(&k, l)| (k, l.1))
            .collect();
        // Time has moved since the worker was heard, so being heard shows.
        let half = Duration::from_secs(TTL_SECS as u64 / 2);
        let name = match skew {
            Skew::Live => {
                self.clock.advance(Duration::from_secs(1));
                self.hello_refused(w).await?;
                if !self.heartbeat(w).await {
                    return Err(format!("version skew: worker {w}'s good session ended"));
                }
                "live"
            }
            Skew::Away => {
                self.end_session(w).await?;
                self.gone(w).await?;
                self.clock.advance(Duration::from_secs(1));
                self.hello_refused(w).await?;
                self.connect(w).await?;
                "away"
            }
            Skew::Silent => {
                self.end_session(w).await?;
                self.gone(w).await?;
                self.clock.advance(half);
                self.hello_refused(w).await?;
                self.advance(half + Duration::from_secs(1)).await?;
                "silent"
            }
        };
        // Its leases are its own under the same tokens, and it finishes
        // them; or, silent for a TTL, it has lost them all.
        let any = !held.is_empty();
        for (key, token) in held {
            let kept = self.ledger.table().get(&key) == Some(&(id, token));
            let why = self.ledger.why(token);
            let lost = self.lost_accepted.contains(&(key, token));
            ledger::after_refusal(skew, kept, why, lost)?;
        }
        self.work(w).await?;
        // With no lease held, there was nothing for a refusal to cost.
        *self.report.refused.entry(name).or_default() += u64::from(any);
        Ok(())
    }

    /// Waits until the coordinator has seen the worker's session end.
    async fn gone(&self, w: usize) -> Result<(), String> {
        let server = self.run().coord.server.clone();
        let id = self.workers[w].w.id;
        crate::chaos::wait_until("the session to be gone", DEADLINE, || {
            let s = server.snapshot();
            let up = s.workers.iter().any(|x| x.worker == id && x.connected);
            (!up, up)
        })
        .await
        .map(drop)
    }
}
