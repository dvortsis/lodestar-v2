//! The worker side of the boundary (architecture §19.4): what a worker
//! does between finding a key and handing a finished torrent to the
//! coordinator. M3 runs one built-in worker ([`WorkerId::LOCAL`]) in this
//! process; remote workers run the same stages behind the network, built
//! without a store by [`crate::stages::WorkerStages`].
//!
//! - Intake claims each new key from the coordinator (see `intake`) and
//!   keeps the lease's token here.
//! - The fetch pool reports its losses through [`WorkerFunnel`], which
//!   hands them to the coordinator under that token ([`Reports`]).
//! - The prepare stage parses each fetched info dict, builds the row and
//!   blob, enriches it (release parse, classification) and runs the
//!   content filter (§20.4) into [`Results`], so the writer only commits.

use std::borrow::Borrow;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_classify::{Classification, FileInfo};

use crate::source_adult::{AdultSources, TooHeavy};
use lodestar_cluster::{Token, WorkerId};
use lodestar_filter::{Engine, Facts, Handle, Item, Trail, Verdict};
use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::FailureKind;
use lodestar_sources::{FetchedKey, Funnel, FunnelCounts, Loss, Stage};
use lodestar_store::{Prepared, Preparer, SourceId};
use tokio::time::{Instant, timeout_at};

use crate::gate::{Excluded, GateStats};
use crate::parse::{Parses, Refused};
use crate::readings::Other;
use crate::stages::{Charge, Closed, Inbox, Outbox, Reports};
use crate::unix_now;
use crate::writer::WriterStats;

/// The tokens of the leases this worker holds, and, when it tracks them,
/// of its results out under them (X-wk-own-lease-lost).
///
/// Once a key is fetched and prepared, [`PrepareStage`] moves its token
/// out of *held* ([`send_out`](Self::send_out)): the token now rides in the
/// `Results` record (and the spool) until the coordinator commits it. A
/// remote worker's leases track it there ([`tracking_out`]), under the same
/// lock: a claim the worker makes for the key meanwhile is answered with
/// that same lease, and [`insert`](Self::insert) says so
/// ([`Insert::Out`]), so it's never taken for a new lease.
///
/// An out entry is marked finished once its result is committed, released
/// or lost, and kept: tokens are never reissued, so a finished entry still
/// answers `Out`. How long it's kept depends on how it finished:
/// - **committed** ([`committed`](Self::committed)): for
///   [`FINISHED_GRACE`] only. `Accepted` means the batch is in the
///   coordinator's intake queue, not that it's written: the coordinator
///   keeps the lease (and answers the holder's claims with it) until its
///   writer commits, so the grace covers the writer's lag.
/// - **released or lost** ([`done`](Self::done)): until the horizon, as
///   while out. The coordinator keeps the lease until the loss report
///   lands, which can be minutes away (a session down, then back), and
///   answers the holder's claims with it meanwhile.
///
/// An entry still out goes at the horizon. At most [`MAX_OUT`] entries are
/// kept, finished ones going first. Either way a forgotten lease coming
/// back counts as new again, as it did before this was tracked, and a
/// worker restart forgets them all. The coordinator's built-in worker
/// doesn't track out ([`Default`]): its intake never asks.
///
/// [`tracking_out`]: Self::tracking_out
#[derive(Debug, Default)]
pub struct WorkerLeases {
    inner: Mutex<Leases>,
    /// How long an out entry is kept while its result is out; `None`: out
    /// isn't tracked.
    horizon: Option<Duration>,
    #[cfg(test)]
    gap: GapHook,
}

/// How long a committed out entry is kept: the coordinator's writer lag
/// it covers. The coordinator ends the lease only when its writer commits
/// the batch, behind up to 16 batches in intake and 64 in the writer's
/// queue; 180 s holds while the writer clears a batch every 2.25 s or
/// faster. A writer lagging longer still lets the holder's own lease come
/// back as new, and end as lost (X-wk-out-set-polish's decisions; the
/// follow-up X-wk-fetched-lease closes that at the coordinator).
pub const FINISHED_GRACE: Duration = Duration::from_secs(180);

/// Out entries kept at most: the worker pool's key cap (plan Q5), about
/// 10 MB at about 190 B an entry.
pub(crate) const MAX_OUT: usize = 50_000;

#[derive(Debug, Default)]
struct Leases {
    held: HashMap<InfoHash, Token>,
    out: HashMap<InfoHash, Out>,
    /// `out`'s entries by when they expire, for the prune.
    expiry: std::collections::BTreeMap<(std::time::Instant, u64), InfoHash>,
    /// `out`'s finished entries by when they expire, for the cap: a
    /// committed entry (a short grace) goes before a lost one.
    finished: std::collections::BTreeMap<(std::time::Instant, u64), InfoHash>,
    /// Out entries kept and not finished yet.
    pending: usize,
    next_seq: u64,
    /// Keys whose lease the coordinator ended while this worker was away
    /// ([`WorkerLeases::drop_if`]): a fetch of one that finishes later
    /// finds no lease, and is dropped quietly rather than logged as a
    /// missing lease. Gone when the key is granted again or its fetch
    /// ends; at most [`MAX_ENDED`].
    ended: std::collections::HashSet<InfoHash>,
}

/// Keys [`Leases::ended`] keeps at most; past it a late fetch logs
/// `LEASE_MISSING`, as before.
const MAX_ENDED: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Out {
    token: Token,
    expires: std::time::Instant,
    /// Tells two entries expiring at the same instant apart.
    seq: u64,
    finished: bool,
}

impl Leases {
    fn remove_out(&mut self, key: &InfoHash) -> Option<Out> {
        let o = self.out.remove(key)?;
        self.unindex(&o);
        Some(o)
    }

    fn unindex(&mut self, o: &Out) {
        self.expiry.remove(&(o.expires, o.seq));
        if o.finished {
            self.finished.remove(&(o.expires, o.seq));
        } else {
            self.pending -= 1;
        }
    }

    /// Drops what has expired, then, past the cap, finished entries due to
    /// expire first, then the entry due to expire first.
    fn prune(&mut self, now: std::time::Instant) {
        while let Some((&(at, _), _)) = self.expiry.first_key_value() {
            if at > now {
                break;
            }
            let ((_, seq), key) = self.expiry.pop_first().expect("a first entry");
            self.drop_indexed(key, seq);
        }
        while self.out.len() > MAX_OUT {
            let key = match self.finished.first_key_value() {
                Some((_, &key)) => key,
                None => *self.expiry.first_key_value().expect("indexed").1,
            };
            self.remove_out(&key);
        }
        debug_assert_eq!(self.out.len(), self.expiry.len());
        // A peak's capacity isn't kept for ever.
        if self.out.capacity() > 1024 && self.out.capacity() > 4 * self.out.len() {
            self.out.shrink_to(2 * self.out.len());
        }
    }

    /// The index entry `seq` for `key` is gone: drops `key`'s entry if
    /// it's that one (it always is, but progress mustn't rest on that).
    fn drop_indexed(&mut self, key: InfoHash, seq: u64) {
        if self.out.get(&key).is_some_and(|o| o.seq == seq) {
            let o = self.out.remove(&key).expect("present");
            if o.finished {
                self.finished.remove(&(o.expires, o.seq));
            } else {
                self.pending -= 1;
            }
        }
    }

    fn track(&mut self, key: InfoHash, token: Token, expires: std::time::Instant, finished: bool) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let o = Out {
            token,
            expires,
            seq,
            finished,
        };
        if let Some(old) = self.out.insert(key, o) {
            self.unindex(&old);
        }
        if finished {
            self.finished.insert((expires, seq), key);
        } else {
            self.pending += 1;
        }
        self.expiry.insert((expires, seq), key);
    }
}

/// What [`WorkerLeases::insert`] made of a grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Insert {
    /// A lease the worker didn't hold under this token: held now.
    New,
    /// Held already under this token: nothing changed.
    Held,
    /// Its result went out under this token: nothing changed, and the key
    /// isn't held again.
    Out,
}

/// A test's probe, run at the move out with the lock held.
#[cfg(test)]
type Probe = Box<dyn Fn(&Mutex<Leases>) + Send>;

/// Runs a test's probe at the move out, while the lock is held (tests).
#[cfg(test)]
#[derive(Default)]
struct GapHook(Mutex<Option<Probe>>);

#[cfg(test)]
impl std::fmt::Debug for GapHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GapHook")
    }
}

impl WorkerLeases {
    /// A remote worker's leases: a result out is tracked for `horizon`
    /// after it went out.
    pub fn tracking_out(horizon: Duration) -> WorkerLeases {
        WorkerLeases {
            horizon: Some(horizon),
            ..WorkerLeases::default()
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Leases> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a grant of `key` under `token`, unless it's the lease the
    /// worker holds or the one a result of its went out under.
    pub fn insert(&self, key: InfoHash, token: Token) -> Insert {
        self.insert_at(key, token, std::time::Instant::now())
    }

    fn insert_at(&self, key: InfoHash, token: Token, now: std::time::Instant) -> Insert {
        let mut l = self.lock();
        if self.horizon.is_some() {
            l.prune(now);
            if l.out.get(&key).is_some_and(|o| o.token == token) {
                return Insert::Out;
            }
        }
        l.ended.remove(&key);
        match l.held.insert(key, token) {
            Some(t) if t == token => Insert::Held,
            _ => Insert::New,
        }
    }

    /// Forgets `keys` as ended: the pool withdrew them, so no fetch of
    /// theirs will end here.
    pub fn forget_ended(&self, keys: &[InfoHash]) {
        let mut l = self.lock();
        for k in keys {
            l.ended.remove(k);
        }
    }

    /// Keys an `Ended` dropped whose fetch hasn't ended here yet (for
    /// tests and stats).
    pub fn ended_len(&self) -> usize {
        self.lock().ended.len()
    }

    /// Whether `key` is held under any token.
    pub fn holds(&self, key: &InfoHash) -> bool {
        self.lock().held.contains_key(key)
    }

    /// Whether `key`'s lease ended while this worker was away
    /// ([`drop_if`](Self::drop_if)); forgets it either way, as its fetch
    /// ends here.
    pub fn ended(&self, key: &InfoHash) -> bool {
        self.lock().ended.remove(key)
    }

    /// Gives a held key `token` in place of the one it's held under;
    /// `false`, and nothing changed, when the key isn't held. One lock, so
    /// the key's result goes out under one token or the other, never
    /// neither.
    pub fn retoken(&self, key: InfoHash, token: Token) -> bool {
        match self.lock().held.get_mut(&key) {
            Some(t) => {
                *t = token;
                true
            }
            None => false,
        }
    }

    /// The key's token, removed: the lease ends with this report.
    pub fn take(&self, key: &InfoHash) -> Option<Token> {
        self.lock().held.remove(key)
    }

    /// Removes `key` from held only if it's held under `token`: the
    /// coordinator ended that lease while this worker was away
    /// (X-cluster-reconcile-keys-b). Its fetch, if one is under way, then
    /// finds no lease and sends nothing. `false`, and nothing changed, for
    /// a key held under another token or not held.
    pub fn drop_if(&self, key: &InfoHash, token: Token) -> bool {
        let mut l = self.lock();
        if l.held.get(key) != Some(&token) {
            return false;
        }
        l.held.remove(key);
        if l.ended.len() < MAX_ENDED {
            l.ended.insert(*key);
        }
        true
    }

    /// The key's token, removed from held: its result carries the lease
    /// from here. Tracked as out, under the same lock, when out is tracked.
    pub fn send_out(&self, key: &InfoHash) -> Option<Token> {
        self.send_out_at(key, std::time::Instant::now())
    }

    fn send_out_at(&self, key: &InfoHash, now: std::time::Instant) -> Option<Token> {
        let mut l = self.lock();
        let token = l.held.remove(key)?;
        #[cfg(test)]
        if let Some(probe) = &*self.gap.0.lock().unwrap() {
            probe(&self.inner);
        }
        if let Some(horizon) = self.horizon {
            l.track(*key, token, later(now, horizon), false);
            l.prune(now);
        }
        Some(token)
    }

    /// The result under `token` was released or lost: its entry stays,
    /// finished, until the horizon (the coordinator keeps the lease until
    /// the loss report lands).
    pub fn done(&self, key: &InfoHash, token: Token) {
        self.finish(key, token, None);
    }

    /// The result under `token` was committed: its entry stays, finished,
    /// for [`FINISHED_GRACE`].
    pub fn committed(&self, key: &InfoHash, token: Token) {
        self.committed_at(key, token, std::time::Instant::now());
    }

    fn committed_at(&self, key: &InfoHash, token: Token, now: std::time::Instant) {
        let until = later(now, FINISHED_GRACE);
        // A replayed result (after a restart) never went out through
        // `send_out`, so it has no entry: it gets a finished one, so the
        // reconcile list still names its lease until its `Fetched` report
        // lands (WK-11b). An entry under another token is left alone.
        if self.horizon.is_some() {
            let mut l = self.lock();
            if !l.out.contains_key(key) {
                l.track(*key, token, until, true);
                l.prune(now);
                return;
            }
        }
        self.finish(key, token, Some(until));
    }

    fn finish(&self, key: &InfoHash, token: Token, until: Option<std::time::Instant>) {
        let mut l = self.lock();
        let Some(o) = l.out.get(key).copied() else {
            return;
        };
        if o.token == token && !o.finished {
            let expires = until.map_or(o.expires, |u| o.expires.min(u));
            l.track(*key, token, expires, true);
        }
    }

    /// Leases held.
    pub fn len(&self) -> usize {
        self.lock().held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Out entries kept whose result's commit, release or loss hasn't been
    /// seen (one past the horizon or the cap is no longer kept, so no
    /// longer counted).
    pub fn pending_len(&self) -> usize {
        self.lock().pending
    }

    /// Every lease the worker still holds, as the coordinator may have it
    /// on record (WK-11b's reconcile list): keys held, and every out entry
    /// kept, finished or not, read under one lock. A committed entry is in
    /// it too: the runtime marks an accepted batch's entries committed
    /// before its `Fetched` report goes out, so a list built in between
    /// must still name them, or the coordinator could give back a lease
    /// whose result is already in its intake.
    pub fn tokens(&self) -> Vec<(InfoHash, Token)> {
        let l = self.lock();
        l.held
            .iter()
            .map(|(k, t)| (*k, *t))
            .chain(l.out.iter().map(|(k, o)| (*k, o.token)))
            .collect()
    }

    /// The leases in [`tokens`](Self::tokens) the worker is done with: their
    /// results were committed, released or lost.
    pub fn finished_tokens(&self) -> std::collections::HashSet<Token> {
        let l = self.lock();
        l.out
            .values()
            .filter(|o| o.finished)
            .map(|o| o.token)
            .collect()
    }

    /// Out entries kept, finished or not.
    #[cfg(test)]
    pub(crate) fn out_len(&self) -> usize {
        self.lock().out.len()
    }
}

/// `now + by`, or far in the future rather than a panic under the lock.
fn later(now: std::time::Instant, by: Duration) -> std::time::Instant {
    // Past what an `Instant` can hold: a century, or less where the
    // platform's clock can't hold that, and never a panic.
    now.checked_add(by)
        .or_else(|| now.checked_add(Duration::from_secs(100 * 365 * 24 * 3600)))
        .unwrap_or(now)
}

/// The pool's funnel on a worker: progress stages count directly, the
/// harvest was counted at grant, and losses go to the coordinator under
/// the lease's token.
pub(crate) struct WorkerFunnel {
    pub counts: Arc<FunnelCounts>,
    pub reports: Arc<dyn Reports>,
    pub leases: Arc<WorkerLeases>,
    pub gate: Arc<GateStats>,
    pub oversize: Arc<OversizeCounts>,
}

impl Funnel for WorkerFunnel {
    fn record(&self, cohort: i64, source: SourceId, stage: Stage, loss: Option<Loss>) {
        if crate::in_funnel(cohort) {
            self.counts.record(cohort, source, stage, loss);
        }
    }

    fn admitted(&self, _key: &InfoHash, _cohort: i64, _source: SourceId) {}

    fn lost(
        &self,
        key: &InfoHash,
        _cohort: i64,
        _source: SourceId,
        loss: Loss,
        cause: Option<FailureKind>,
    ) {
        match self.leases.take(key) {
            Some(token) => {
                if loss == Loss::Oversize {
                    self.oversize.fetch.fetch_add(1, Ordering::Relaxed);
                }
                // Counted where the lease ends, once per key: the pool
                // gave it up on data that didn't hash to it. A protocol
                // violation is an `Invalid` loss too, but not this.
                if self.reports.lost(key, token, loss)
                    && loss == Loss::Invalid
                    && cause == Some(FailureKind::HashMismatch)
                {
                    self.gate.exclude(Excluded::FailedVerification, 1);
                }
            }
            // Its lease ended while this worker was away: nothing to
            // report it under.
            None if self.leases.ended(key) => {}
            // Every key enters the pool under a lease; one without is a
            // bug, and counting it would unbalance the funnel.
            None => lodestar_log::log_event!(
                crate::log_events::LEASE_MISSING,
                key = lodestar_log::Torrent(&key.0),
                stage = "lost"
            ),
        }
    }

    /// Intake granted the sighting a new lease (a reply would have been
    /// held), and the pool fetched the key lately but didn't store it.
    /// Without this nothing ends the lease, and the lease tables grow by
    /// one entry per such sighting (R-mem-triage).
    ///
    /// The lease ends as `Invalid` whatever the first fetch's outcome was.
    /// Prepare rejecting the dictionary is the common case, but a key also
    /// gets here after the writer refused it for a stopped source
    /// (`Evicted`), after a Drop rule at commit (`Blocked`, which puts it
    /// in neither the held set nor the blocklist), or through the writer's
    /// retry channel, which skips the have-filter for a key committed in
    /// the meantime. Insights' loss-reason share therefore overcounts
    /// `invalid` slightly; that's accepted, since the lease has to end and
    /// tracking the first loss isn't worth it. Each such sighting within
    /// the pool's recent window is its own harvest and loss, possibly more
    /// than once per key.
    fn duplicate(&self, key: &InfoHash, _cohort: i64, _source: SourceId) {
        if let Some(token) = self.leases.take(key) {
            self.reports.lost(key, token, Loss::Invalid);
        }
    }
}

/// A prepared torrent on its way to the coordinator (the `Results`
/// record, §19.4). Provenance beyond what the worker saw comes from the
/// coordinator's lease.
#[derive(Debug)]
pub struct Results {
    pub key: InfoHash,
    pub token: Token,
    pub worker: WorkerId,
    pub torrent: Prepared,
    /// Sources the worker saw for the key (peer finders included).
    pub sources: u64,
    pub metadata_at: i64,
    /// What the filter needs to judge again at commit.
    pub files: Vec<FileInfo>,
    pub class: Classification,
    /// The worker's filter verdict, and the rule-set version it used.
    pub verdict: Verdict,
    pub version: u64,
    /// What the verdict's judgment found above the pack layer, for the
    /// writer's second judgment with SP-3 or SP-4 matching
    /// ([`lodestar_filter::Engine::judge_at_commit_reusing`]).
    pub trail: Trail,
    /// The classification rule applied to the stored enrichment (§20.9):
    /// Is adult or Not adult, where it differs from detection.
    pub fix: Option<bool>,
    /// Only private sources reported the key.
    pub private_source: bool,
    /// An always-adult source found it (X-source-adult): stored adult and
    /// judged as adult too, whatever the classification rules say.
    pub source_adult: bool,
}

pub(crate) struct PrepareStage {
    /// Who the results come from.
    pub worker: WorkerId,
    pub preparer: Preparer,
    pub filter: Arc<Handle>,
    pub reports: Arc<dyn Reports>,
    pub leases: Arc<WorkerLeases>,
    pub stats: Arc<WriterStats>,
    pub gate: Arc<GateStats>,
    /// The sources whose every find is adult.
    pub adult: AdultSources,
    /// How fetched dicts are parsed: this node's limits and parse pool.
    pub parses: Parses,
    pub oversize: Arc<OversizeCounts>,
    pub batch_max: usize,
    pub batch_wait: Duration,
}

impl PrepareStage {
    /// Runs until the pool's output closes. Waiting on `out` passes the
    /// writer's (or the link's) backpressure on to the pool. An item from
    /// a byte-capped queue keeps its bytes until its result is sent.
    ///
    /// Each result is charged to `out`'s byte budget as soon as it's
    /// prepared: a batch stops preparing when the budget has no room,
    /// sends what it has, and waits for room for the one prepared since,
    /// so the results this stage holds are within the budget but for that
    /// one.
    pub async fn run<I, O>(mut self, mut fetched: I, out: O)
    where
        I: Inbox,
        I::Item: Borrow<FetchedKey>,
        O: Outbox<Results>,
    {
        let out = Arc::new(out);
        while let Some(first) = fetched.recv().await {
            let mut pending: VecDeque<I::Item> =
                collect(first, &mut fetched, self.batch_max, self.batch_wait)
                    .await
                    .into();
            while !pending.is_empty() {
                let preparer = self.preparer;
                let engine = self.filter.current();
                let adult = self.adult;
                let parses = self.parses.clone();
                let oversize = self.oversize.clone();
                let budget = Arc::clone(&out);
                let (preparer, done, waiting, rest) = tokio::task::spawn_blocking(move || {
                    let mut preparer = preparer;
                    let mut done = Vec::new();
                    let mut waiting = None;
                    while let Some(item) = pending.pop_front() {
                        let fk: &FetchedKey = item.borrow();
                        let source_adult = adult.any(fk.sources);
                        match prepare_caught(
                            &mut preparer,
                            &engine,
                            &parses,
                            &oversize,
                            fk,
                            source_adult,
                        ) {
                            Ok(d) => {
                                let n = d.weigh();
                                match budget.try_charge(n) {
                                    Ok(Some(charge)) => {
                                        done.push((item, Ok((d, charge, n))));
                                        // Full: these go before the next
                                        // torrent is read.
                                        if !budget.has_room() {
                                            break;
                                        }
                                    }
                                    // No room: send what's charged first.
                                    Ok(None) => {
                                        waiting = Some((item, d, n));
                                        break;
                                    }
                                    // Closed: the send below fails and ends
                                    // the stage, so prepare no more.
                                    Err(Closed) => {
                                        done.push((item, Ok((d, Charge::none(), n))));
                                        break;
                                    }
                                }
                            }
                            Err(loss) => done.push((item, Err(loss))),
                        }
                    }
                    (preparer, done, waiting, pending)
                })
                .await
                .expect("prepare task");
                self.preparer = preparer;
                pending = rest;
                for (item, result) in done {
                    if !self.deliver(&*out, item, result).await {
                        return;
                    }
                }
                if let Some((item, d, n)) = waiting {
                    // This stage's own results can drain meanwhile: the
                    // wait is for the writer (or the link), never for us.
                    let result = match out.charge(n).await {
                        Ok(charge) => Ok((d, charge, n)),
                        Err(Closed) => Ok((d, Charge::none(), n)),
                    };
                    if !self.deliver(&*out, item, result).await {
                        return;
                    }
                }
            }
        }
    }

    /// Sends one prepared result under its charge, or reports its loss.
    /// False once `out` is closed: the stage ends.
    async fn deliver<T, O>(
        &self,
        out: &O,
        item: T,
        result: Result<(Done, Charge, usize), Loss>,
    ) -> bool
    where
        T: Borrow<FetchedKey>,
        O: Outbox<Results>,
    {
        let fk: &FetchedKey = item.borrow();
        // A result carries its lease out (in one step, so the worker's own
        // claim meanwhile is known for what it is); a loss ends it here.
        let token = if result.is_ok() {
            self.leases.send_out(&fk.key)
        } else {
            self.leases.take(&fk.key)
        };
        let Some(token) = token else {
            // Its lease ended while this worker was away (an `Ended`, X-
            // cluster-reconcile-keys-b): the fetch was under way, and its
            // result has no lease to go out under.
            if self.leases.ended(&fk.key) {
                return true;
            }
            lodestar_log::log_event!(
                crate::log_events::LEASE_MISSING,
                key = lodestar_log::Torrent(&fk.key.0),
                stage = "fetched"
            );
            return true;
        };
        match result {
            Ok((done, charge, n)) => {
                let r = Results {
                    key: fk.key,
                    token,
                    worker: self.worker,
                    torrent: done.torrent,
                    sources: fk.sources,
                    metadata_at: unix_now(),
                    files: done.files,
                    class: done.class,
                    verdict: done.verdict,
                    version: done.version,
                    trail: done.trail,
                    fix: done.fix,
                    private_source: fk.private_source,
                    source_adult: done.source_adult,
                };
                let (key, token) = (r.key, r.token);
                let sent = out.send_charged(r, charge, n).await;
                drop(item);
                if sent.is_err() {
                    // Never sent: nothing will finish it.
                    self.leases.done(&key, token);
                    return false;
                }
            }
            // Too large to read here: a funnel loss as a fetch's oversize
            // is, which a remote worker's coordinator hands back to the
            // main node.
            Err(Loss::Oversize) => {
                self.reports.lost(&fk.key, token, Loss::Oversize);
            }
            Err(loss) => {
                let (counter, excluded) = match loss {
                    Loss::Blocked => (&self.stats.blocked, Excluded::Filtered),
                    _ => (&self.stats.invalid, Excluded::InvalidMetainfo),
                };
                counter.fetch_add(1, Ordering::Relaxed);
                if self.reports.lost(&fk.key, token, loss) {
                    self.gate.exclude(excluded, 1);
                }
            }
        }
        true
    }
}

/// The dict's file list, and the dict let go: it isn't held beside the
/// list while the torrent is judged.
fn file_list(info: lodestar_metainfo::Info) -> Vec<FileInfo> {
    crate::enrich::file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(&info),
    )
}

/// Torrents too large for this worker, by where that showed. No keys, no
/// names.
#[derive(Debug, Default)]
pub struct OversizeCounts {
    /// The fetch: the info dict is larger than this worker fetches.
    pub fetch: AtomicU64,
    /// The parse: reading it would take more than this node's room, or no
    /// room came free in time.
    pub parse: AtomicU64,
    /// The judgment: too heavy to judge in each of its readings.
    pub judgment: AtomicU64,
    /// The judgment too: it would have held more than its share of memory.
    pub memory: AtomicU64,
    /// The result: more than one message to the main node holds.
    pub result: AtomicU64,
}

impl OversizeCounts {
    /// Where a torrent this node didn't judge is counted.
    pub fn not_judged(&self, why: TooHeavy) -> &AtomicU64 {
        match why {
            TooHeavy::Weight | TooHeavy::Budget => &self.judgment,
            TooHeavy::Memory => &self.memory,
        }
    }
}

/// A prepared torrent with what the filter made of it.
struct Done {
    torrent: Prepared,
    files: Vec<FileInfo>,
    class: Classification,
    verdict: Verdict,
    version: u64,
    trail: Trail,
    fix: Option<bool>,
    source_adult: bool,
}

impl Done {
    /// What its [`Results`] will weigh ([`crate::stages::Weigh`]).
    fn weigh(&self) -> usize {
        size_of::<Results>()
            + crate::stages::prepared_weight(&self.torrent, &self.files, &self.class, &self.verdict)
    }
}

/// [`prepare_one`], with a panic in it (a bug) kept to its own torrent: an
/// `Invalid` loss, so the stage and every other key go on. The loss ends
/// the key's lease, and nothing tries it again: found once more while the
/// pool remembers it, it's a loss without a fetch
/// ([`WorkerFunnel::duplicate`]), and after that one fetch and one loss.
fn prepare_caught(
    preparer: &mut Preparer,
    engine: &Engine,
    parses: &Parses,
    oversize: &OversizeCounts,
    fk: &FetchedKey,
    source_adult: bool,
) -> Result<Done, Loss> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        prepare_one(preparer, engine, parses, oversize, fk, source_adult)
    }))
    .unwrap_or_else(|_| {
        // Neither the preparer nor the thread's buffers are used again as
        // the panic left them.
        *preparer = preparer.renewed();
        lodestar_filter::memory::start_over();
        lodestar_log::log_event!(
            crate::log_events::PREPARE_CRASHED,
            key = lodestar_log::Torrent(&fk.key.0)
        );
        Err(Loss::Invalid)
    })
}

/// Parses, prepares, enriches and judges one fetched info dict. A key in
/// the floor's hash list is refused before parsing; every other verdict
/// goes to the writer, which records it and re-checks it (§19.4).
/// `source_adult`: an always-adult source found it, so it's stored adult
/// and judged as adult too ([`crate::source_adult`]).
fn prepare_one(
    preparer: &mut Preparer,
    engine: &Engine,
    parses: &Parses,
    oversize: &OversizeCounts,
    fk: &FetchedKey,
    source_adult: bool,
) -> Result<Done, Loss> {
    if engine.blocked_hash(&[fk.key.0]).is_some() {
        return Err(Loss::Blocked);
    }
    // Hashes to the key but isn't usable metainfo: invalid. Too large to
    // read within this node's limits and pool: oversize. The reserve is
    // held until the torrent is prepared and judged.
    let (info, _held) = parses.info(&fk.fetched.info).map_err(|r| {
        if r == Refused::Busy {
            lodestar_log::log_event!(
                crate::log_events::PREPARE_FAILED,
                key = lodestar_log::Torrent(&fk.key.0),
                error = lodestar_log::Error::kind(r.reason())
            );
        }
        match r {
            Refused::Invalid => Loss::Invalid,
            Refused::Oversize | Refused::Busy => {
                oversize.parse.fetch_add(1, Ordering::Relaxed);
                Loss::Oversize
            }
        }
    })?;
    if let Some(room) = parses.counted_room()
        && crate::stages::torrent_bytes(&info.list_size(), info.other_bytes()) > room
    {
        oversize.parse.fetch_add(1, Ordering::Relaxed);
        return Err(Loss::Oversize);
    }
    let mut prepared = preparer
        .prepare(&info, Some(&fk.fetched.info))
        .map_err(|e| {
            lodestar_log::log_event!(
                crate::log_events::PREPARE_FAILED,
                key = lodestar_log::Torrent(&fk.key.0),
                error = lodestar_log::Error::new(&e)
            );
            Loss::Invalid
        })?;
    #[cfg(test)]
    tests::panic_if_asked(&prepared.name);
    // Enrichment runs here, on the worker side (§19.4).
    let files = file_list(info);
    let (enriched, class) = crate::enrich::enrich_infos(&prepared.name, &files);
    prepared.enrichment = Some(enriched);
    let hashes: Vec<[u8; 20]> = prepared.swarm_hashes().map(|h| h.0).collect();
    let now = unix_now();
    let facts = Facts {
        class: &class,
        size: prepared.size,
        piece_len: prepared.piece_len,
        flags: prepared.flags,
        discovered_at: now,
        now,
    };
    let item = Item {
        hashes: &hashes,
        name: &prepared.name,
        files: &files,
        content_type: class.content_type,
    };
    // Your classification rules change what's stored; an Is adult one
    // also makes the torrent meet the Adult-only core (§20.9). So does an
    // always-adult source, which no Not adult rule undoes.
    let mut trail = Trail::default();
    let other = Other::of(&prepared.name, &files, prepared.legacy_encoding());
    let weighs = crate::stages::prepared_weight(
        &prepared,
        &files,
        &class,
        &lodestar_filter::Verdict::default(),
    );
    let (verdict, fix) = crate::source_adult::judge_within(
        engine,
        &item,
        &facts,
        source_adult,
        now,
        Some(&mut trail),
        &other,
        (weighs, parses.judged_cap()),
    )
    .map_err(|why| {
        oversize.not_judged(why).fetch_add(1, Ordering::Relaxed);
        Loss::Oversize
    })?;
    if fix.is_some() {
        prepared.enrichment = Some(crate::enrich::enrich_with_rule(&prepared.name, &files, fix));
    }
    Ok(Done {
        torrent: prepared,
        files,
        class,
        verdict,
        version: engine.version,
        trail,
        fix,
        source_adult,
    })
}

/// Gathers more items for the same batch, briefly: at most `max`, for at
/// most `wait` after the first. Not cancel-safe: dropped while it waits,
/// the items gathered so far are lost.
pub(crate) async fn collect<I: Inbox>(
    first: I::Item,
    rx: &mut I,
    max: usize,
    wait: Duration,
) -> Vec<I::Item> {
    let mut batch = vec![first];
    let deadline = Instant::now() + wait;
    while batch.len() < max {
        match rx.try_recv() {
            Ok(x) => batch.push(x),
            Err(true) => break,
            Err(false) => match timeout_at(deadline, rx.recv()).await {
                Ok(Some(x)) => batch.push(x),
                Ok(None) | Err(_) => break,
            },
        }
    }
    batch
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: InfoHash = InfoHash([1; 20]);
    const H: Duration = Duration::from_secs(1200);

    /// A torrent of this name makes `prepare_one` panic, as a bug would.
    const CRASHES: &str = "The prepare stage fails on this one";

    pub(super) fn panic_if_asked(name: &str) {
        assert!(name != CRASHES, "asked to fail by a test");
    }

    fn tracking() -> WorkerLeases {
        WorkerLeases::tracking_out(H)
    }

    /// X-cluster-reconcile-keys-b: an `Ended` drops a held key only under
    /// the token it names. After it, the key's fetch, if one finishes,
    /// finds no lease (`send_out`, or `take` for a loss), so nothing is
    /// sent or reported under the ended token; nothing is listed for it
    /// either.
    #[test]
    fn an_ended_lease_drops_only_under_its_token() {
        let l = tracking();
        assert_eq!(l.insert(K, Token(7)), Insert::New);
        assert!(!l.drop_if(&K, Token(8)), "another token");
        assert!(!l.drop_if(&InfoHash([2; 20]), Token(7)), "not held");
        assert_eq!(l.tokens(), [(K, Token(7))]);
        assert!(l.drop_if(&K, Token(7)));
        assert!(!l.drop_if(&K, Token(7)), "once");
        assert_eq!(l.send_out(&K), None, "a finished fetch sends nothing");
        assert_eq!(l.take(&K), None, "nor reports a loss");
        assert!(l.ended(&K), "known as ended, so dropped quietly");
        // One the pool withdrew instead: no fetch will end it, so it's
        // forgotten, and the set doesn't keep it for good.
        assert_eq!(l.insert(InfoHash([3; 20]), Token(5)), Insert::New);
        assert!(l.drop_if(&InfoHash([3; 20]), Token(5)));
        assert_eq!(l.ended_len(), 1);
        l.forget_ended(&[InfoHash([3; 20])]);
        assert_eq!(l.ended_len(), 0);
        assert!(!l.ended(&K), "once");
        assert!(l.tokens().is_empty());
        // Granted again: held, and no longer known as ended.
        assert_eq!(l.insert(K, Token(7)), Insert::New);
        assert!(l.drop_if(&K, Token(7)));
        assert_eq!(l.insert(K, Token(8)), Insert::New);
        assert!(l.holds(&K));
        assert!(!l.ended(&K));
        assert!(l.drop_if(&K, Token(8)));
        assert!(l.ended(&K));
        // A result already out under the token isn't touched: it's late.
        assert_eq!(l.insert(K, Token(9)), Insert::New);
        assert_eq!(l.send_out(&K), Some(Token(9)));
        assert!(!l.drop_if(&K, Token(9)));
        assert_eq!(l.tokens(), [(K, Token(9))], "still listed as out");
    }

    #[test]
    fn a_grant_is_new_held_again_or_out() {
        let l = tracking();
        assert_eq!(l.insert(K, Token(7)), Insert::New);
        assert_eq!(l.insert(K, Token(7)), Insert::Held);
        assert_eq!(l.send_out(&K), Some(Token(7)));
        // Its result is out: the same lease coming back isn't held again.
        assert_eq!(l.insert(K, Token(7)), Insert::Out);
        assert_eq!((l.len(), l.pending_len()), (0, 1));
        // A new lease is held as before; the old result stays tracked.
        assert_eq!(l.insert(K, Token(8)), Insert::New);
        assert_eq!((l.len(), l.pending_len()), (1, 1));
        assert_eq!(l.take(&K), Some(Token(8)));
    }

    #[test]
    fn retoken_replaces_the_token_only_for_a_held_key() {
        let l = tracking();
        assert!(!l.retoken(K, Token(9)), "not held");
        assert_eq!(l.len(), 0);
        assert_eq!(l.insert(K, Token(7)), Insert::New);
        assert!(l.retoken(K, Token(9)));
        assert_eq!(l.len(), 1);
        assert_eq!(l.send_out(&K), Some(Token(9)));
        // Out, no longer held: nothing to re-token.
        assert!(!l.retoken(K, Token(10)));
        assert_eq!(l.len(), 0);
    }

    /// The reconcile list (WK-11b) names keys held and every out entry,
    /// finished or not: a committed one stays listed through the gap
    /// before its `Fetched` report goes out.
    #[test]
    fn tokens_list_held_keys_and_every_out_entry() {
        let l = tracking();
        let [a, b, c] = [2, 3, 4].map(|n| InfoHash([n; 20]));
        l.insert(K, Token(7));
        l.insert(a, Token(8));
        l.insert(b, Token(9));
        l.insert(c, Token(10));
        l.send_out(&a);
        l.send_out(&b);
        l.send_out(&c);
        l.committed(&b, Token(9));
        l.done(&c, Token(10));
        // A new lease for a key whose old result is still out: both.
        l.insert(a, Token(11));
        let mut listed = l.tokens();
        listed.sort_by_key(|&(_, t)| t);
        assert_eq!(
            listed,
            [
                (K, Token(7)),
                (a, Token(8)),
                (b, Token(9)),
                (c, Token(10)),
                (a, Token(11))
            ]
        );
        assert_eq!(l.len(), 2, "the count is still keys held only");
        // Done with: the committed one and the lost one, not the one still
        // out or the keys held.
        assert_eq!(l.finished_tokens(), [Token(9), Token(10)].into());
    }

    /// A replayed result's lease (no out entry: it was spooled before a
    /// restart) is listed once its batch is committed, for the grace, and
    /// its own lease coming back isn't new (WK-11b's review).
    #[test]
    fn a_replayed_results_commit_keeps_it_listed() {
        let l = tracking();
        l.committed(&K, Token(5));
        assert_eq!(l.tokens(), [(K, Token(5))]);
        assert_eq!(l.pending_len(), 0, "finished");
        assert_eq!(l.insert(K, Token(5)), Insert::Out);
        // An entry under another token is left as it is.
        let other = InfoHash([9; 20]);
        l.insert(other, Token(6));
        l.send_out(&other);
        l.committed(&other, Token(7));
        assert_eq!(l.pending_len(), 1);
        // Untracked leases (the built-in worker) keep nothing.
        let plain = WorkerLeases::default();
        plain.committed(&K, Token(5));
        assert!(plain.tokens().is_empty());
    }

    /// The coordinator's built-in worker: nothing is tracked out, and the
    /// answers are as before this fix.
    #[test]
    fn untracked_leases_behave_as_before() {
        let l = WorkerLeases::default();
        assert_eq!(l.insert(K, Token(7)), Insert::New);
        assert_eq!(l.send_out(&K), Some(Token(7)));
        assert_eq!(l.pending_len(), 0);
        assert_eq!(l.insert(K, Token(7)), Insert::New);
    }

    /// Committed, released or lost: finished, but still known, so the
    /// same lease coming back after its commit is still not new.
    #[test]
    fn done_finishes_only_its_own_result_and_keeps_it_known() {
        let l = tracking();
        l.insert(K, Token(7));
        l.send_out(&K);
        l.done(&K, Token(6));
        assert_eq!(l.pending_len(), 1, "another token's result");
        l.done(&K, Token(7));
        l.done(&K, Token(7));
        assert_eq!(l.pending_len(), 0, "finished once");
        assert_eq!(l.insert(K, Token(7)), Insert::Out, "after the commit");
        assert_eq!(l.len(), 0);
        // A loss before the result goes out leaves nothing out.
        assert_eq!(l.insert(K, Token(9)), Insert::New);
        assert_eq!(l.take(&K), Some(Token(9)));
        assert_eq!(l.send_out(&K), None);
        assert_eq!((l.len(), l.pending_len()), (0, 0));
    }

    #[test]
    fn out_entries_older_than_the_horizon_are_pruned() {
        let l = tracking();
        let t0 = std::time::Instant::now();
        l.insert_at(K, Token(7), t0);
        l.send_out_at(&K, t0);
        let just_before = t0 + H - Duration::from_millis(1);
        assert_eq!(l.insert_at(K, Token(7), just_before), Insert::Out);
        // Past the horizon, still out: forgotten, so its own lease coming
        // back counts as new, as before this was tracked.
        assert_eq!(
            l.insert_at(K, Token(7), t0 + H + Duration::from_millis(1)),
            Insert::New
        );
        assert_eq!((l.out_len(), l.pending_len()), (0, 0));
    }

    /// Committed, an entry is kept for the grace only, from its commit.
    #[test]
    fn committed_entries_go_after_the_grace() {
        let l = tracking();
        let t0 = std::time::Instant::now();
        l.insert_at(K, Token(7), t0);
        l.send_out_at(&K, t0);
        let t1 = t0 + Duration::from_secs(5);
        l.committed_at(&K, Token(7), t1);
        let k2 = InfoHash([2; 20]);
        let just_before = t1 + FINISHED_GRACE - Duration::from_millis(1);
        assert_eq!(l.insert_at(k2, Token(1), just_before), Insert::New);
        assert_eq!(l.insert_at(K, Token(7), just_before), Insert::Out);
        // Expired at its expiry instant.
        assert_eq!(l.insert_at(K, Token(7), t1 + FINISHED_GRACE), Insert::New);
        assert_eq!(l.out_len(), 0);
        // An entry committed and sent out again keeps its new expiry.
        let l = tracking();
        l.insert_at(K, Token(7), t0);
        l.send_out_at(&K, t0);
        l.committed_at(&K, Token(7), t0);
        l.insert_at(K, Token(8), t0);
        l.send_out_at(&K, t0);
        assert_eq!((l.out_len(), l.pending_len()), (1, 1));
        let past_grace = t0 + FINISHED_GRACE + Duration::from_secs(1);
        assert_eq!(l.insert_at(K, Token(8), past_grace), Insert::Out);
    }

    /// Released or lost, an entry is kept until the horizon: the
    /// coordinator holds the lease until the loss report lands, and may
    /// answer the holder's claims with it meanwhile.
    #[test]
    fn a_lost_entry_is_kept_until_the_horizon() {
        let l = tracking();
        let t0 = std::time::Instant::now();
        l.insert_at(K, Token(7), t0);
        l.send_out_at(&K, t0);
        l.done(&K, Token(7));
        assert_eq!(l.pending_len(), 0);
        let well_past_grace = t0 + FINISHED_GRACE + Duration::from_secs(1);
        assert_eq!(l.insert_at(K, Token(7), well_past_grace), Insert::Out);
        assert_eq!(l.insert_at(K, Token(7), t0 + H), Insert::New);
    }

    /// A writer lagging less than the grace (the coordinator still holds
    /// the lease, and answers the holder's claim with it) never makes that
    /// lease look new, so nothing ends it; past the grace it does, the
    /// window this grace leaves (on the injected clock).
    #[test]
    fn a_writer_lagging_less_than_the_grace_ends_no_lease() {
        let l = tracking();
        let t0 = std::time::Instant::now();
        assert_eq!(l.insert_at(K, Token(7), t0), Insert::New);
        l.send_out_at(&K, t0);
        // `Accepted`: in the coordinator's intake, not yet written.
        l.committed_at(&K, Token(7), t0);
        for lag in [1, 60, 120, 179] {
            let at = t0 + Duration::from_secs(lag);
            assert_eq!(l.insert_at(K, Token(7), at), Insert::Out, "{lag} s");
        }
        assert_eq!(l.len(), 0, "never held again, so never fed to the pool");
        assert_eq!(l.take(&K), None, "and nothing for a loss to end");
        assert_eq!(l.insert_at(K, Token(7), t0 + FINISHED_GRACE), Insert::New);
    }

    /// Past the cap, finished entries go first, then the entry due to
    /// expire first; and the map gives back a peak's capacity.
    #[test]
    fn out_entries_are_capped_and_the_map_shrinks() {
        let l = tracking();
        let t0 = std::time::Instant::now();
        let key = |n: usize| {
            let mut k = [0u8; 20];
            k[..8].copy_from_slice(&(n as u64).to_le_bytes());
            InfoHash(k)
        };
        let send = |n: usize| {
            l.insert_at(key(n), Token(n as u64), t0);
            l.send_out_at(&key(n), t0 + Duration::from_millis(n as u64));
        };
        for n in 0..MAX_OUT {
            send(n);
        }
        // Key 10 finished (lost): it goes before key 0, which is still out.
        l.done(&key(10), Token(10));
        send(MAX_OUT);
        assert_eq!(l.out_len(), MAX_OUT, "a hard cap");
        assert_eq!(l.insert_at(key(10), Token(10), t0), Insert::New);
        assert_eq!(l.insert_at(key(0), Token(0), t0), Insert::Out);
        // Then the earliest to expire.
        send(MAX_OUT + 1);
        assert_eq!(l.insert_at(key(0), Token(0), t0), Insert::New);
        assert_eq!(l.out_len(), MAX_OUT);
        // Among finished entries, the one due to expire first: key 30,
        // committed (a short grace), goes before key 20, lost earlier but
        // kept to the horizon.
        l.done(&key(20), Token(20));
        l.committed_at(&key(30), Token(30), t0);
        send(MAX_OUT + 2);
        assert_eq!(l.insert_at(key(30), Token(30), t0), Insert::New);
        assert_eq!(l.insert_at(key(20), Token(20), t0), Insert::Out);
        assert_eq!(l.out_len(), MAX_OUT);
        // Most committed: past the grace, the map gives back its capacity
        // but keeps room for what's left.
        for n in 1..=MAX_OUT + 1 {
            if n % 50 != 0 {
                l.committed_at(&key(n), Token(n as u64), t0);
            }
        }
        l.insert_at(InfoHash([9; 20]), Token(1), t0 + FINISHED_GRACE);
        let (len, cap) = {
            let g = l.lock();
            (g.out.len(), g.out.capacity())
        };
        assert!(len > 900 && len < 1_100, "{len} left");
        assert!(cap <= 4 * len, "capacity kept: {cap} for {len}");
    }

    /// The horizon's TTL (the runtime reads the protocol's default) is the
    /// one the coordinator's lease authority enforces.
    #[test]
    fn the_protocols_lease_ttl_is_the_one_enforced() {
        assert_eq!(
            lodestar_cluster::ServerConfig::default().lease_ttl_secs,
            crate::LEASE_TTL_SECS
        );
    }

    /// At the instant held no longer has the token, the lock is still held,
    /// so no `insert` can run between the two halves of the move out. A
    /// change that lets the lock go at that point fails this.
    #[test]
    fn the_move_out_happens_under_one_lock() {
        let l = tracking();
        l.insert(K, Token(7));
        let seen = Arc::new(Mutex::new(None));
        let probe_seen = seen.clone();
        *l.gap.0.lock().unwrap() = Some(Box::new(move |inner: &Mutex<Leases>| {
            let locked = std::thread::scope(|sc| {
                sc.spawn(|| matches!(inner.try_lock(), Err(std::sync::TryLockError::WouldBlock)))
                    .join()
                    .unwrap()
            });
            *probe_seen.lock().unwrap() = Some(locked);
        }));
        assert_eq!(l.send_out(&K), Some(Token(7)));
        assert_eq!(
            *seen.lock().unwrap(),
            Some(true),
            "the lock was let go mid-move (None: the probe never ran)"
        );
        assert_eq!(l.insert(K, Token(7)), Insert::Out);
    }

    /// The prepare stage moving a key out (then, in half the rounds, its
    /// commit) racing the same lease coming back on another thread. Both
    /// start from one spinning flag, and the side given a head start
    /// alternates, so both orders come up: the grant lands first (`Held`)
    /// or after the move (`Out`). Either way the key is never held again
    /// once its result went out. Rounds go on until both orders were seen
    /// (at least 2,000), the head start doubling while one is missing, up
    /// to a deadline.
    #[test]
    fn a_grant_racing_the_move_out_or_the_commit_is_never_held_twice() {
        use std::sync::atomic::AtomicBool;
        let start = std::time::Instant::now();
        let mut spins = 1_000u32;
        let (mut held, mut out) = (0u32, 0u32);
        let mut round = 0u32;
        while round < 2_000 || held == 0 || out == 0 {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "one order only after {round} rounds: held {held}, out {out}"
            );
            if round > 0 && round.is_multiple_of(200) && (held == 0 || out == 0) {
                spins = spins.saturating_mul(2);
            }
            let commit = round % 4 >= 2;
            let mover_first = round.is_multiple_of(2);
            let l = Arc::new(tracking());
            l.insert(K, Token(7));
            let go = Arc::new(AtomicBool::new(false));
            let wait = move |go: &AtomicBool, late: bool| {
                while !go.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
                if late {
                    for _ in 0..spins {
                        std::hint::spin_loop();
                    }
                }
            };
            let mover = {
                let (l, go) = (l.clone(), go.clone());
                std::thread::spawn(move || {
                    wait(&go, !mover_first);
                    let moved = l.send_out(&K);
                    if commit {
                        l.committed(&K, Token(7));
                    }
                    moved
                })
            };
            let granter = {
                let (l, go) = (l.clone(), go.clone());
                std::thread::spawn(move || {
                    wait(&go, mover_first);
                    l.insert(K, Token(7))
                })
            };
            go.store(true, Ordering::Release);
            let again = granter.join().unwrap();
            assert_eq!(mover.join().unwrap(), Some(Token(7)));
            match again {
                Insert::Held => held += 1,
                Insert::Out => out += 1,
                Insert::New => panic!("held twice in round {round}"),
            }
            assert_eq!(l.len(), 0, "held twice in round {round}");
            assert_eq!(l.pending_len(), usize::from(!commit));
            assert_eq!(l.insert(K, Token(7)), Insert::Out);
            round += 1;
        }
    }

    use lodestar_bencode::{OwnedValue, to_vec};
    use lodestar_cluster::{Claim, Claimed};
    use lodestar_peer_wire::Fetched;
    use lodestar_store::{Store, StoreConfig};
    use tokio::sync::mpsc;

    use crate::coordinator::Coordinator;
    use crate::gate::Origin;

    fn info(name: &str) -> Vec<u8> {
        to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"name".to_vec(), OwnedValue::from(name)),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 18)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 80])),
            ]
            .into_iter()
            .collect(),
        ))
    }

    /// The child half of [`prepared_work_stays_within_its_budget`]: set in
    /// its environment, it runs the stage and prints what the peak grew.
    const HELD_SHAPE: &str = "LODESTAR_PREPARE_PEAK_CHILD";

    fn vm(key: &str) -> Option<usize> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|l| l.starts_with(key))?;
        Some(line.split_whitespace().nth(1)?.parse::<usize>().ok()? * 1024)
    }

    /// What the prepare stage holds between fetching and the writer stays
    /// within its output's byte budget, but for the one result waiting for
    /// room and the parse under way, whatever the torrents: with the
    /// output never read, the process's peak grows by no more than that.
    /// Linux only (`/proc/self`); measured in a process of its own, this
    /// test binary run again.
    #[test]
    fn prepared_work_stays_within_its_budget() {
        if std::env::var(HELD_SHAPE).is_ok() {
            prepared_work_child();
            return;
        }
        if std::fs::metadata("/proc/self/clear_refs").is_err() {
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "worker::tests::prepared_work_stays_within_its_budget",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(HELD_SHAPE, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{stdout}");
        let line = stdout
            .lines()
            .find_map(|l| l.find("GREW ").map(|i| &l[i..]))
            .unwrap_or_else(|| panic!("{stdout}"));
        let n: Vec<usize> = line
            .split_whitespace()
            .filter_map(|w| w.parse().ok())
            .collect();
        let (grew, bound) = (n[0], n[1]);
        assert!(
            grew <= bound,
            "grew {} MiB, bound {} MiB",
            grew >> 20,
            bound >> 20
        );
    }

    fn prepared_work_child() {
        use crate::parse::tests::dict;
        use crate::stages::Weigh;
        const KEYS: usize = 24;
        const BUDGET: usize = 1 << 20;
        /// The allocator's and the runtime's own growth.
        const SLACK: usize = 16 << 20;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let funnel = Arc::new(FunnelCounts::default());
            let coordinator = Arc::new(Coordinator::new(1, 600, funnel));
            let leases = Arc::new(WorkerLeases::default());
            // Same-shaped torrents with distinct names, so any one's
            // result weighs what the first delivered does.
            let keys: Vec<FetchedKey> = (0..KEYS)
                .map(|i| {
                    let raw = dict(20_000, 4, 1, 8 + i, 20);
                    FetchedKey {
                        key: InfoHash(lodestar_peer_wire::testing::Seed::v1(raw.clone()).info_hash),
                        fetched: Fetched {
                            info: raw,
                            v2: false,
                            encrypted: false,
                            pex: Vec::new(),
                            client: None,
                        },
                        source: SourceId::new(1).unwrap(),
                        sources: 2,
                        cohort: 0,
                        strategy: 0,
                        discovered_at: 0,
                        private_source: false,
                    }
                })
                .collect();
            for k in &keys {
                let claim = Claim {
                    key: k.key,
                    source: k.source,
                    strategy: 0,
                    at: 0,
                };
                let Claimed::Granted(token) = coordinator.claim(WorkerId::LOCAL, claim, 0) else {
                    panic!("granted")
                };
                leases.insert(k.key, token);
            }
            let parses = Parses::main(16 << 20);
            let reserve = crate::parse::reserve(parses.limits(), keys[0].fetched.info.len());
            let store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let stage = PrepareStage {
                oversize: Arc::default(),
                parses,
                worker: WorkerId::LOCAL,
                preparer: store.preparer(),
                filter: Arc::new(crate::default_filter()),
                reports: coordinator.clone(),
                leases,
                stats: Arc::new(WriterStats::default()),
                gate: Arc::new(GateStats::new(0)),
                adult: AdultSources::default(),
                batch_max: 64,
                batch_wait: Duration::from_millis(50),
            };
            let (in_tx, in_rx) = mpsc::channel(KEYS);
            for k in keys {
                in_tx.send(k).await.unwrap();
            }
            let (out_tx, mut out_rx) = crate::stages::byte_queue::<Results>(BUDGET, 64);
            let before = vm("VmRSS:").unwrap();
            assert!(std::fs::write("/proc/self/clear_refs", "5").is_ok());
            let task = tokio::spawn(stage.run(in_rx, out_tx));
            // The first result arrives once the stage has prepared all it
            // will before waiting for room: the rest wait unprepared.
            let first = tokio::time::timeout(Duration::from_secs(60), out_rx.recv())
                .await
                .expect("a result in time")
                .expect("a result");
            let grew = vm("VmHWM:").unwrap().saturating_sub(before);
            let one = first.get().weigh();
            // The budget, the result waiting for room, one more just
            // prepared, and the parse under way.
            let bound = BUDGET + 2 * one + reserve + SLACK;
            println!("GREW {grew} BOUND {bound}");
            drop((first, out_rx, in_tx));
            task.abort();
        });
    }

    /// What doesn't fit the room for one torrent is oversize, and counted as
    /// too large to read, whether the parse finds that or the count of what
    /// it read does. Without such a room the same torrent is prepared.
    #[test]
    fn past_the_room_for_one_torrent_is_oversize() {
        let mut raw = b"d5:filesl".to_vec();
        for i in 0..100 {
            raw.extend(format!("d6:lengthi1000e4:pathl6:season12:part {i:03}.mkvee").bytes());
        }
        raw.extend(b"e4:name4:show12:piece lengthi16384e6:pieces140:");
        raw.extend([0; 140]);
        raw.push(b'e');

        let engine = crate::default_filter().current();
        let mut preparer = Preparer::from_dict(None, 3, false);
        let key = lodestar_metainfo::Info::parse(&raw).unwrap().primary_hash();
        let fk = FetchedKey {
            key,
            fetched: Fetched {
                info: raw,
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            },
            source: SourceId::new(1).unwrap(),
            sources: 2,
            cohort: 0,
            strategy: 0,
            discovered_at: 0,
            private_source: false,
        };
        let main = Parses::main(16 << 20);
        for (parses, reads, want) in [
            (main.clone(), true, Ok(())),
            // The parse alone needs more.
            (main.clone().counting(1 << 10), false, Err(Loss::Oversize)),
            // The parse fits, the steps after it don't.
            (main.clone().counting(1 << 20), true, Err(Loss::Oversize)),
            (main.counting(crate::parse::WORKER_TORRENT), true, Ok(())),
        ] {
            assert_eq!(parses.info(&fk.fetched.info).is_ok(), reads);
            let counts = OversizeCounts::default();
            let got = prepare_one(&mut preparer, &engine, &parses, &counts, &fk, false);
            assert_eq!(got.map(|_| ()), want);
            let oversize = u64::from(want.is_err());
            assert_eq!(counts.parse.load(Ordering::Relaxed), oversize);
            assert_eq!(counts.judgment.load(Ordering::Relaxed), 0);
        }
    }

    /// A fetched dict is parsed under this node's limits: one over the
    /// default 16 MiB but within the node's own bound prepares, and one
    /// too large to read (by bytes, or by a decode that needs more room
    /// than the node's pool) is lost as oversize, never as invalid, and
    /// isn't counted at the gate.
    #[tokio::test]
    async fn too_large_to_read_is_oversize_and_the_nodes_bound_applies() {
        use crate::parse::tests::dict;
        let big = dict(2, 1, 4, 8, 20 * (1 << 20));
        assert!(big.len() > lodestar_metainfo::Limits::DEFAULT.max_info_bytes);
        let fk = |raw: Vec<u8>| FetchedKey {
            key: InfoHash(lodestar_peer_wire::testing::Seed::v1(raw.clone()).info_hash),
            fetched: Fetched {
                info: raw,
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            },
            source: SourceId::new(1).unwrap(),
            sources: 2,
            cohort: 0,
            strategy: 0,
            discovered_at: 0,
            private_source: false,
        };
        let engine = crate::default_filter().current();
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut preparer = store.preparer();
        let at_32 = Parses::main(32 << 20);
        let big = fk(big);
        assert!(
            prepare_one(
                &mut preparer,
                &engine,
                &at_32,
                &Default::default(),
                &big,
                false
            )
            .is_ok()
        );
        let at_16 = Parses::main(16 << 20);
        let counts = OversizeCounts::default();
        assert!(matches!(
            prepare_one(&mut preparer, &engine, &at_16, &counts, &big, false),
            Err(Loss::Oversize)
        ));
        assert_eq!(counts.parse.load(Ordering::Relaxed), 1);
        assert_eq!(at_32.pool().used() + at_16.pool().used(), 0);

        // A small pool: piece hashes fit it, a long file list doesn't.
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel.clone()));
        let leases = Arc::new(WorkerLeases::default());
        let gate = Arc::new(GateStats::new(0));
        let stats = Arc::new(WriterStats::default());
        let keys = [
            fk(dict(2, 1, 4, 8, 20 * 100_000)),
            fk(dict(20_000, 4, 1, 8, 20)),
        ];
        for k in &keys {
            let claim = Claim {
                key: k.key,
                source: k.source,
                strategy: 0,
                at: 0,
            };
            let Claimed::Granted(token) = coordinator.claim(WorkerId::LOCAL, claim, 0) else {
                panic!("granted")
            };
            leases.insert(k.key, token);
        }
        let stage = PrepareStage {
            oversize: Arc::default(),
            parses: Parses::within(16 << 20, 4 << 20),
            worker: WorkerId::LOCAL,
            preparer: store.preparer(),
            filter: Arc::new(crate::default_filter()),
            reports: coordinator.clone(),
            leases,
            stats: stats.clone(),
            gate: gate.clone(),
            adult: AdultSources::default(),
            batch_max: 8,
            batch_wait: Duration::from_millis(1),
        };
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let first = keys[0].key;
        for k in keys {
            in_tx.send(k).await.unwrap();
        }
        drop(in_tx);
        stage.run(in_rx, out_tx).await;
        assert_eq!(out_rx.recv().await.expect("the one that fits").key, first);
        assert!(out_rx.recv().await.is_none());
        assert_eq!(funnel.total(Stage::Lost, Some(Loss::Oversize)), 1);
        assert_eq!(funnel.total(Stage::Lost, Some(Loss::Invalid)), 0);
        assert_eq!(stats.invalid.load(Ordering::Relaxed), 0);
        assert_eq!(gate.excluded(Excluded::InvalidMetainfo), 0);
    }

    /// The prepare stage's terminal losses reach the gate once each: the
    /// floor's hash list as filtered, unusable metainfo as invalid, and a
    /// usable one goes on to the writer uncounted.
    #[tokio::test]
    async fn prepare_losses_count_as_filtered_and_invalid_metainfo() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel.clone()));
        let leases = Arc::new(WorkerLeases::default());
        let gate = Arc::new(GateStats::new(0));
        let filter = Arc::new(crate::default_filter());
        let source = SourceId::new(1).unwrap();
        // A dictionary that hashes to its key but isn't metainfo.
        let raws = [info("Floor"), b"de".to_vec(), info("Fine")];
        let keys: Vec<InfoHash> = raws
            .iter()
            .map(|r| InfoHash(lodestar_peer_wire::testing::Seed::v1(r.clone()).info_hash))
            .collect();
        filter.update(|core| {
            core.cs
                .add_hash(keys[0].0, lodestar_filter::Origin::Imported)
        });
        for k in &keys {
            let claim = Claim {
                key: *k,
                source,
                strategy: 0,
                at: 0,
            };
            let Claimed::Granted(token) = coordinator.claim(WorkerId::LOCAL, claim, 0) else {
                panic!("granted")
            };
            leases.insert(*k, token);
        }
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let stage = PrepareStage {
            oversize: Arc::default(),
            parses: Parses::main(16 << 20),
            worker: WorkerId::LOCAL,
            preparer: store.preparer(),
            filter,
            reports: coordinator.clone(),
            leases,
            stats: Arc::default(),
            gate: gate.clone(),
            adult: AdultSources::default(),
            batch_max: 8,
            batch_wait: Duration::from_millis(1),
        };
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        for (key, raw) in keys.iter().zip(raws) {
            in_tx
                .send(FetchedKey {
                    key: *key,
                    fetched: Fetched {
                        info: raw,
                        v2: false,
                        encrypted: false,
                        pex: Vec::new(),
                        client: None,
                    },
                    source,
                    sources: 1 << source.get(),
                    cohort: 0,
                    strategy: 0,
                    discovered_at: 0,
                    private_source: false,
                })
                .await
                .unwrap();
        }
        drop(in_tx);
        stage.run(in_rx, out_tx).await;
        let r = out_rx.recv().await.expect("the usable one");
        assert_eq!(r.key, keys[2]);
        assert_eq!(gate.excluded(Excluded::Filtered), 1);
        assert_eq!(gate.excluded(Excluded::InvalidMetainfo), 1);
        assert_eq!(gate.excluded(Excluded::FailedVerification), 0);
        assert_eq!(gate.new_verified(Origin::Network), 0);
    }

    /// A torrent whose preparing panics is one loss, once per lease: the
    /// torrents before and after it, in its batch and in later ones, are
    /// prepared as ever, and the stage ends only when its input does. The
    /// same torrent again, under a new lease, is one loss again.
    #[tokio::test]
    async fn a_torrent_that_panics_is_lost_alone() {
        let raws = [
            info("Before"),
            info(CRASHES),
            info("After"),
            info(CRASHES),
            info("Last"),
        ];
        let source = SourceId::new(1).unwrap();
        // All in one batch, then one at a time.
        for batch_max in [8, 1] {
            let coordinator = Arc::new(Coordinator::new(1, 600, Arc::new(FunnelCounts::default())));
            let leases = Arc::new(WorkerLeases::default());
            let gate = Arc::new(GateStats::new(0));
            let stats = Arc::new(WriterStats::default());
            let store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let stage = PrepareStage {
                oversize: Arc::default(),
                parses: Parses::main(16 << 20),
                worker: WorkerId::LOCAL,
                preparer: store.preparer(),
                filter: Arc::new(crate::default_filter()),
                reports: coordinator.clone(),
                leases: leases.clone(),
                stats: stats.clone(),
                gate: gate.clone(),
                adult: AdultSources::default(),
                batch_max,
                batch_wait: Duration::from_millis(1),
            };
            let (in_tx, in_rx) = mpsc::channel(8);
            let (out_tx, mut out_rx) = mpsc::channel(8);
            let task = tokio::spawn(stage.run(in_rx, out_tx));
            for (n, raw) in raws.iter().enumerate() {
                let key = InfoHash(lodestar_peer_wire::testing::Seed::v1(raw.clone()).info_hash);
                // The same torrent again only once its first loss ended
                // its lease, as a source would find it again.
                tokio::time::timeout(Duration::from_secs(30), async {
                    while leases.holds(&key) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("the loss ended the lease");
                let claim = Claim {
                    key,
                    source,
                    strategy: 0,
                    at: 0,
                };
                let Claimed::Granted(token) = coordinator.claim(WorkerId::LOCAL, claim, 0) else {
                    panic!("granted: torrent {n}")
                };
                leases.insert(key, token);
                let fk = FetchedKey {
                    key,
                    fetched: Fetched {
                        info: raw.clone(),
                        v2: false,
                        encrypted: false,
                        pex: Vec::new(),
                        client: None,
                    },
                    source,
                    sources: 1 << source.get(),
                    cohort: 0,
                    strategy: 0,
                    discovered_at: 0,
                    private_source: false,
                };
                in_tx.send(fk).await.unwrap();
            }
            drop(in_tx);
            let mut names = Vec::new();
            while let Some(r) = out_rx.recv().await {
                names.push(r.torrent.name);
            }
            task.await.expect("the stage ended with its input");
            assert_eq!(names, ["Before", "After", "Last"]);
            assert_eq!(stats.invalid.load(Ordering::Relaxed), 2, "one a lease");
            assert_eq!(gate.excluded(Excluded::InvalidMetainfo), 2);
            assert!(leases.is_empty(), "no lease is left behind");
        }
    }

    /// Prepare judges a fetched torrent's other view too: a rule that only
    /// the view matches holds it.
    #[test]
    fn prepare_judges_every_reading() {
        let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
        let seg = |t: &str| OwnedValue::List(vec![OwnedValue::Bytes(gbk.encode_exact(t).unwrap())]);
        let file = |t: &str| {
            OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"path".to_vec(), seg(t)),
                ]
                .into_iter()
                .collect(),
            )
        };
        let kept = "Caf\u{e9}";
        let raw = to_vec(&OwnedValue::Dict(
            [
                (
                    b"files".to_vec(),
                    OwnedValue::List(vec![
                        file("第一集 高清中文字幕 电视剧合集"),
                        file("第二集 高清中文字幕 电视剧合集"),
                    ]),
                ),
                (b"name".to_vec(), OwnedValue::from(kept)),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 18)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 160])),
            ]
            .into_iter()
            .collect(),
        ));
        let legacy = lodestar_metainfo::Info::parse(&raw)
            .unwrap()
            .legacy_encoding;
        assert_eq!(legacy, gbk);
        // The kept name's own bytes, read in the legacy encoding.
        let read = legacy.decode(kept.as_bytes()).into_owned();
        let read = read.trim_start_matches("Caf");
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let filter = crate::default_filter();
        let mut preparer = store.preparer();
        let key = InfoHash(lodestar_peer_wire::testing::Seed::v1(raw.clone()).info_hash);
        let source = SourceId::new(2).unwrap();
        let fk = FetchedKey {
            key,
            fetched: Fetched {
                info: raw,
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            },
            source,
            sources: 1 << source.get(),
            cohort: 0,
            strategy: 0,
            discovered_at: 0,
            private_source: false,
        };
        let parses = Parses::main(16 << 20);
        let engine = filter.current();
        let d = prepare_one(
            &mut preparer,
            &engine,
            &parses,
            &Default::default(),
            &fk,
            false,
        )
        .unwrap();
        assert_eq!(d.verdict.decision, None);
        store
            .add_rule(read, lodestar_filter::Action::Hide.code(), None, None)
            .unwrap();
        assert!(crate::load_filter(&filter, &crate::StoreFilter::read(&store).unwrap()).is_empty());
        let engine = filter.current();
        let d = prepare_one(
            &mut preparer,
            &engine,
            &parses,
            &Default::default(),
            &fk,
            false,
        )
        .unwrap();
        assert_eq!(
            d.verdict.decision.map(|d| d.action),
            Some(lodestar_filter::Action::Hide)
        );
        // Too heavy for this node to judge in both: it's no result, unless
        // the name it's kept under is held.
        let capped = Parses::main(16 << 20).judging_within(crate::parse::JudgedCap {
            most: 1,
            twice: 1,
            ..crate::parse::JudgedCap::WORKER
        });
        let counts = OversizeCounts::default();
        let past = |preparer: &mut Preparer, engine: &Engine| {
            prepare_one(preparer, engine, &capped, &counts, &fk, false)
                .map(|d| d.verdict.decision.map(|d| d.action))
        };
        assert_eq!(past(&mut preparer, &engine), Err(Loss::Oversize));
        assert_eq!(counts.judgment.load(Ordering::Relaxed), 1);
        let hold = lodestar_filter::Action::Quarantine;
        store.add_rule(kept, hold.code(), None, None).unwrap();
        assert!(crate::load_filter(&filter, &crate::StoreFilter::read(&store).unwrap()).is_empty());
        assert_eq!(past(&mut preparer, &filter.current()), Ok(Some(hold)));
        assert_eq!(counts.judgment.load(Ordering::Relaxed), 1);
        assert_eq!(counts.parse.load(Ordering::Relaxed), 0);
    }

    /// A fetch an always-adult source found is stored adult, as an Is
    /// adult correction makes it, and says so to the writer; the same
    /// torrent from another source is detection's.
    #[test]
    fn a_fetch_an_always_adult_source_found_is_prepared_adult() {
        use lodestar_classify::{ContentType, Record};
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut preparer = store.preparer();
        let engine = crate::default_filter().current();
        let raw = info("Garden.Tour.2022.1080p.mkv");
        let key = InfoHash(lodestar_peer_wire::testing::Seed::v1(raw.clone()).info_hash);
        let source = SourceId::new(2).unwrap();
        let fk = FetchedKey {
            key,
            fetched: Fetched {
                info: raw,
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            },
            source,
            sources: 1 << source.get(),
            cohort: 0,
            strategy: 0,
            discovered_at: 0,
            private_source: false,
        };
        let stored = |d: &Done| {
            let e = d.torrent.enrichment.as_ref().unwrap();
            let r = Record::decode(&e.data).unwrap();
            (ContentType::from_code(e.content_type), r.content_type)
        };
        let plain = prepare_one(
            &mut preparer,
            &engine,
            &Parses::main(16 << 20),
            &Default::default(),
            &fk,
            false,
        )
        .unwrap();
        assert_ne!(plain.class.content_type, ContentType::Adult);
        assert_ne!(stored(&plain).0, Some(ContentType::Adult));
        assert!(!plain.source_adult && plain.fix.is_none());
        let adult = prepare_one(
            &mut preparer,
            &engine,
            &Parses::main(16 << 20),
            &Default::default(),
            &fk,
            true,
        )
        .unwrap();
        assert_eq!(
            stored(&adult),
            (Some(ContentType::Adult), ContentType::Adult)
        );
        assert!(adult.source_adult);
        assert_eq!(adult.fix, Some(true));
        // Detection's own reading is kept for filtering beside it.
        assert_eq!(adult.class.content_type, plain.class.content_type);
    }

    /// The pool's terminal loss to data that didn't hash to the key counts
    /// once, under the current lease only. A protocol violation is the
    /// same funnel loss but not a failed verification, and other losses
    /// don't count.
    #[test]
    fn a_verification_loss_counts_once_under_its_lease() {
        let funnel = Arc::new(FunnelCounts::default());
        let coordinator = Arc::new(Coordinator::new(1, 600, funnel.clone()));
        let leases = Arc::new(WorkerLeases::default());
        let gate = Arc::new(GateStats::new(0));
        let wf = WorkerFunnel {
            oversize: Arc::default(),
            counts: funnel.clone(),
            reports: coordinator.clone(),
            leases: leases.clone(),
            gate: gate.clone(),
        };
        let source = SourceId::new(1).unwrap();
        let cases = [
            (Loss::Invalid, Some(FailureKind::HashMismatch)),
            (Loss::Invalid, Some(FailureKind::Invalid)),
            (Loss::NoPeers, None),
            // Not a cause the pool passes, but the gate doesn't rely on it.
            (Loss::Evicted, Some(FailureKind::HashMismatch)),
            (Loss::Oversize, Some(FailureKind::Oversize)),
        ];
        for (i, (loss, cause)) in cases.into_iter().enumerate() {
            let key = InfoHash([i as u8 + 1; 20]);
            let claim = Claim {
                key,
                source,
                strategy: 0,
                at: 0,
            };
            let Claimed::Granted(token) = coordinator.claim(WorkerId::LOCAL, claim, 0) else {
                panic!("granted")
            };
            leases.insert(key, token);
            wf.lost(&key, 0, source, loss, cause);
            // A second report has no lease left.
            wf.lost(&key, 0, source, loss, cause);
            // Only the hash mismatch, the first case, counts.
            assert_eq!(
                gate.excluded(Excluded::FailedVerification),
                1,
                "after {cause:?}"
            );
        }
        // Too large to fetch counts once too, and apart.
        assert_eq!(wf.oversize.fetch.load(Ordering::Relaxed), 1);
        // Both invalid keys are still the funnel's `invalid` losses.
        assert_eq!(funnel.total(Stage::Lost, Some(Loss::Invalid)), 2);
        assert_eq!(funnel.total(Stage::Lost, Some(Loss::NoPeers)), 1);
        assert_eq!(funnel.total(Stage::Lost, Some(Loss::Evicted)), 1);
    }
}
