//! Revocation (§19.8: "revocation stops a worker within one heartbeat"),
//! at every kind of moment, in a seeded order.
//!
//! Each round a new worker joins, is brought to a moment and is revoked.
//! Then:
//! - its session is told, or finds itself closed, before another tick
//!   (one heartbeat); one that can't be told is off the books all the same;
//! - its leases are back in the same call, and it never holds one again;
//! - nothing of its that arrives after that, held up by a cut link,
//!   changes a row or a lease ([`super::hostile`] has one that keeps
//!   talking on an open connection);
//! - it can't connect again, before a coordinator restart or after one,
//!   while an honest worker can.

use std::collections::BTreeSet;

use lodestar_cluster::proto::{GrantItem, Outcome, OutcomeItem, Payload};
use lodestar_metainfo::InfoHash;
use lodestar_pipeline::wire::ResultRecord;
use lodestar_sources::Loss;

use super::chaos::plan::{Cut, Rng};
use super::chaos::worker::Worker;
use super::chaos::{DEADLINE, wait_until};
use super::state::{State, Taken};
use super::{Base, Key, ensure, finish, keys, prep, work};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Moment {
    Idle,
    /// Holding leases it hasn't fetched.
    Holding,
    /// Its results and a loss are on their way, unanswered.
    Unanswered,
    /// Cut off one way or both, with messages of its own held up.
    CutUp,
    CutDown,
    CutBoth,
    /// Between two sessions.
    Between,
    /// The coordinator restarts right after.
    ThenRestart,
    /// The coordinator has just restarted, and it isn't back yet.
    AfterRestart,
}

pub const MOMENTS: [Moment; 9] = [
    Moment::Idle,
    Moment::Holding,
    Moment::Unanswered,
    Moment::CutUp,
    Moment::CutDown,
    Moment::CutBoth,
    Moment::Between,
    Moment::ThenRestart,
    Moment::AfterRestart,
];

/// Keys the revoked worker finds, the honest ones', and one it only tries
/// to claim afterwards.
const ITS: usize = 3;
const PER_ROUND: usize = ITS + 2;

#[derive(Debug, Default)]
pub struct Report {
    pub moments: BTreeSet<Moment>,
    /// Leases the revoked workers had been given, and those that came back.
    pub given: usize,
    pub returned: usize,
}

struct Run {
    base: Base,
    honest: Vec<Worker>,
    revoked: Vec<Worker>,
    keys: Vec<Key>,
    found: usize,
    report: Report,
}

fn lost(key: [u8; 20], token: u64) -> OutcomeItem {
    OutcomeItem {
        key,
        token,
        outcome: Outcome::Lost {
            reason: Loss::TimedOut as u8,
        },
    }
}

async fn ended(w: &Worker) -> Result<(), String> {
    wait_until("the revoked session to end", DEADLINE, || {
        let ended = super::lock(&w.state).ended;
        (ended, ended)
    })
    .await
    .map(drop)
}

impl Run {
    async fn find(&mut self, w: &Worker, keys: &[InfoHash]) -> Result<(), String> {
        let grants = w.find(keys, &[]).await?;
        let granted = |g: &GrantItem| matches!(g, GrantItem::Granted { .. });
        ensure(grants.iter().all(granted), || {
            format!("worker {} wasn't granted new keys: {grants:?}", w.index)
        })?;
        self.found += keys.len();
        Ok(())
    }

    /// The honest workers follow the coordinator to its new port.
    async fn restart(&mut self) -> Result<(), String> {
        self.base.restart().await;
        let to = self.base.coord().addr;
        for w in self.revoked.iter().chain(&self.honest) {
            w.relay.retarget(to);
        }
        for w in &mut self.honest {
            w.forget_session();
            w.connect().await?;
        }
        Ok(())
    }

    /// Ticks until no key waits for a holder.
    async fn hand_out(&self) -> Result<(), String> {
        let authority = self.base.coord().authority();
        let start = std::time::Instant::now();
        while authority.pending() > 0 {
            self.base.server().tick().await;
            ensure(start.elapsed() < DEADLINE, || {
                format!("{} keys still waiting for a holder", authority.pending())
            })?;
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        Ok(())
    }

    /// A result and a loss under each lease in `leases`, sent as they are.
    async fn say(&self, w: &Worker, leases: &[([u8; 20], u64)]) {
        let records: Vec<ResultRecord> = (leases.iter())
            .map(|&(key, token)| record(&self.base, &self.keys, key, token))
            .collect();
        let payload = (!records.is_empty()).then(|| w.seal(9_000, &records));
        let reports = leases.iter().map(|&(k, t)| lost(k, t)).collect();
        w.send_raw(payload, reports).await;
    }

    /// Waits until the intake has read all that `w`, whose session ends,
    /// had sent. It reads one batch at a time, so once it has read one an
    /// honest worker sends after that, there's none of `w`'s left. That one
    /// holds nothing: it's counted as undecodable.
    async fn read(&self, w: &Worker) -> Result<(), String> {
        ended(w).await?;
        let before = Taken::now(self.base.coord());
        let nothing = Payload {
            batch: 9_001,
            bytes: vec![0xff],
        };
        self.honest[0].send_raw(Some(nothing), Vec::new()).await;
        let one = Taken {
            records: 0,
            others: 1,
        };
        before.and(self.base.coord(), one).await
    }

    /// It's refused, and an honest worker isn't.
    async fn refused(&mut self, w: &mut Worker) -> Result<(), String> {
        w.forget_session();
        // Where the coordinator is now: refused, not unreachable.
        w.relay.retarget(self.base.coord().addr);
        ensure(w.connect().await.is_err(), || {
            "a revoked worker got a session".to_owned()
        })?;
        self.honest[0].forget_session();
        self.honest[0].connect().await?;
        ensure(self.honest[0].heartbeat().await, || {
            "the honest worker's new session is dead".to_owned()
        })
    }

    async fn round(&mut self, n: usize, moment: Moment) -> Result<(), String> {
        let mine: Vec<InfoHash> = (self.keys[n * PER_ROUND..(n + 1) * PER_ROUND].iter())
            .map(|k| k.torrent.info_hash)
            .collect();
        let (its, others) = mine.split_at(ITS);
        let mut w = self.base.worker(100 + n).await?;
        let id = w.id;
        if moment != Moment::Idle {
            self.find(&w, its).await?;
        }
        let h = self.honest.remove(1);
        self.find(&h, &others[..1]).await?;
        self.honest.insert(1, h);
        let leases: Vec<([u8; 20], u64)> = w.state().held.iter().map(|(k, t)| (*k, *t)).collect();

        match moment {
            Moment::Idle | Moment::Holding | Moment::ThenRestart => {}
            Moment::Unanswered => {
                let held = w.take_held();
                let fetched = (held[..2].iter())
                    .map(|&(k, t)| (k, t, record(&self.base, &self.keys, k, t).torrent))
                    .collect();
                w.report(fetched, vec![held[2]], false).await;
            }
            Moment::CutUp | Moment::CutBoth => {
                w.relay.cut(if moment == Moment::CutUp {
                    Cut::Up
                } else {
                    Cut::Both
                });
                // On its way while it's cut, and arriving after the revoke.
                self.say(&w, &leases).await;
            }
            Moment::CutDown => w.relay.cut(Cut::Down),
            Moment::Between => {
                w.forget_session();
                w.relay.sever();
                let server = self.base.server().clone();
                wait_until("the coordinator to see it gone", DEADLINE, || {
                    let on =
                        (server.snapshot().workers.iter()).any(|s| s.worker == id && s.connected);
                    (!on, on)
                })
                .await?;
            }
            Moment::AfterRestart => {
                w.forget_session();
                self.restart().await?;
            }
        }

        let server = self.base.server().clone();
        let authority = self.base.coord().authority();
        let before = authority.held_by(id);
        let (certificates, returned) =
            (server.revoke_worker(id).await).map_err(|e| format!("the revoke failed: {e}"))?;
        ensure(certificates >= 1, || {
            "no certificate was revoked".to_owned()
        })?;
        // A commit under way may still end one of an unanswered batch's.
        let raced = moment == Moment::Unanswered;
        ensure(returned == before || raced && returned <= before, || {
            format!("{returned} of {before} leases came back")
        })?;
        ensure(raced || before == leases.len(), || {
            format!("it held {before} of {} leases", leases.len())
        })?;
        self.report.given += leases.len();
        self.report.returned += returned;
        ensure(authority.held_by(id) == 0, || {
            "it still holds a lease".to_owned()
        })?;
        let listed = server.snapshot().workers.iter().any(|s| s.worker == id);
        ensure(!listed, || "it's still listed".to_owned())?;

        if moment == Moment::ThenRestart {
            w.forget_session();
            self.restart().await?;
        }
        // Whatever goes back to the others has gone, and what was in is in.
        // After a restart a tick hands the waiting keys out.
        if matches!(moment, Moment::ThenRestart | Moment::AfterRestart) {
            self.hand_out().await?;
        }
        if moment == Moment::Unanswered {
            self.read(&w).await?;
        }
        let before = State::settled(self.base.coord()).await?;
        if matches!(moment, Moment::CutUp | Moment::CutDown | Moment::CutBoth) {
            // Its messages arrive now, and more with them.
            self.say(&w, &leases).await;
            w.relay.heal();
        }
        if !matches!(
            moment,
            Moment::Between | Moment::ThenRestart | Moment::AfterRestart
        ) {
            // Nothing ticks here: the revoke itself ends it.
            ended(&w).await?;
        }
        ensure(w.find(&others[1..], &[]).await.is_err(), || {
            "a revoked worker's claim was answered".to_owned()
        })?;
        ensure(!w.heartbeat().await, || {
            "a revoked worker's heartbeat was answered".to_owned()
        })?;
        self.refused(&mut w).await?;
        before
            .unchanged(self.base.coord(), "a revoked worker")
            .await?;
        ensure(self.base.coord().authority().held_by(id) == 0, || {
            "it holds a lease again".to_owned()
        })?;
        self.report.moments.insert(moment);
        self.revoked.push(w);
        for w in &self.honest {
            work(&self.base, w, &self.keys).await?;
        }
        Ok(())
    }

    async fn all(&mut self, order: &[Moment]) -> Result<(), String> {
        for i in 0..2 {
            self.honest.push(self.base.worker(i).await?);
        }
        for (n, &m) in order.iter().enumerate() {
            (self.round(n, m).await).map_err(|e| format!("round {n}, {m:?}: {e}"))?;
        }
        // None of them after a last restart either.
        self.restart().await?;
        for mut w in std::mem::take(&mut self.revoked) {
            self.refused(&mut w).await?;
        }
        // The loss in `Unanswered`'s batch may be in before the revoke. Its
        // lease then didn't come back: with every lease back, nothing may
        // be lost.
        let may_lose = (self.report.given - self.report.returned).min(1);
        finish(
            &self.base,
            &self.honest,
            &self.keys,
            self.found,
            may_lose as i64,
        )
        .await
    }
}

pub(super) fn record(b: &Base, keys: &[Key], key: [u8; 20], token: u64) -> ResultRecord {
    use lodestar_cluster::Clock;
    let torrent = (keys.iter())
        .find(|k| k.torrent.info_hash.0 == key)
        .expect("a known key")
        .torrent
        .clone();
    ResultRecord {
        key: InfoHash(key),
        token: lodestar_cluster::Token(token),
        torrent,
        sources: 0,
        metadata_at: b.clock.now_secs(),
        action: None,
        rule_version: 0,
        fix: None,
        private_source: false,
        source_adult: false,
    }
}

pub async fn run(seed: u64) -> Result<Report, String> {
    let mut rng = Rng::new(seed);
    let mut order = MOMENTS;
    for i in (1..order.len()).rev() {
        order.swap(i, rng.below(i + 1));
    }
    let scratch = super::Folder::new(&format!("revoke-prep-{seed:x}"));
    let keys = keys(
        &prep(&scratch),
        &format!("Revoke {seed:x}"),
        PER_ROUND * order.len(),
    );
    let base = Base::start(&format!("revoke-{seed:x}"), &keys).await;
    let mut r = Run {
        base,
        honest: Vec::new(),
        revoked: Vec::new(),
        keys,
        found: 0,
        report: Report::default(),
    };
    let out = r.all(&order).await;
    r.honest.clear();
    r.revoked.clear();
    r.base.stop().await;
    out.map(|()| r.report)
        .map_err(|e| format!("revoke seed {seed:#x}, {order:?}: {e}"))
}
