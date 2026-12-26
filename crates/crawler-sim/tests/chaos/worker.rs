//! A worker: the real join, mutual TLS, `WorkerSession` and wire codec,
//! driven step by step by the plan instead of by a DHT and a fetch pool.
//! The binary's worker runtime is WK-20's harness; this one drives the
//! protocol directly so each message can be delayed, repeated or sent
//! under a stale token.
//!
//! What survives a kill is what a worker keeps on disk: its credentials,
//! its batch counter and its outbox (the results not yet accepted and the
//! outcome reports not yet sent: the spool's job). Leases it held but
//! hadn't fetched are memory: they survive a reconnect, not a kill. On
//! every new session it lists every lease it still answers for (held,
//! results and losses not yet acknowledged)
//! ([`SessionHandle::holding`], WK-11b), so the coordinator gives the rest
//! back for re-grant at once.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use lodestar_cluster::proto::{
    Capabilities, ClaimItem, GrantItem, HeldLease, Hello, MINOR_ENDED, Outcome, OutcomeItem,
    PROTOCOL_MINOR, Payload, ReconcileAnswer, ToCoordinator,
};
use lodestar_cluster::{
    Clock, Credentials, JoinToken, Joining, SessionHandle, Token, WorkerConfig, WorkerEvent,
    WorkerId, WorkerSession, connect, join,
};
use lodestar_metainfo::InfoHash;
use lodestar_pipeline::wire::ResultRecord;
use lodestar_pipeline::wire::ResultsBatch;
use lodestar_pipeline::wire::filter_snapshot::SealedRecord;
use lodestar_sources::Loss;
use lodestar_store::Prepared;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::coord::wire_key;
use super::relay::Relay;

/// A connect, join or request that takes longer has failed.
const WITHIN: Duration = Duration::from_secs(15);

/// How long the runtime keeps listing an accepted result's lease
/// (`lodestar_pipeline::worker::FINISHED_GRACE`, crate-private there).
const FINISHED_GRACE_MS: i64 = 180_000;

/// Every claim's source (any id the coordinator has no plugin for).
pub const SOURCE: u8 = 5;

/// A results batch not yet accepted.
#[derive(Debug, Clone)]
pub struct Pending {
    pub payload: Payload,
    pub leases: Vec<([u8; 20], u64)>,
    /// On the wire, waiting for its answer.
    pub sent: bool,
}

/// A worker's state, shared with its session's event task.
#[derive(Debug, Default)]
pub struct State {
    /// Granted, not yet fetched: memory only.
    pub held: BTreeMap<[u8; 20], u64>,
    /// Results batches not yet accepted (kept across a kill).
    pub outbox: BTreeMap<u64, Pending>,
    /// Outcome reports not yet sent (kept across a kill).
    pub reports: Vec<OutcomeItem>,
    /// Every lease this worker ever held, for stale-token injection.
    pub history: Vec<([u8; 20], u64)>,
    /// The last batch and reports sent, for a replay.
    pub last: Option<(Payload, Vec<OutcomeItem>)>,
    /// Batches the coordinator accepted.
    pub accepted: BTreeSet<u64>,
    /// The leases those batches carried.
    pub accepted_leases: Vec<([u8; 20], u64)>,
    /// Each accepted lease, with the base time it was accepted at.
    pub accepted_at: Vec<([u8; 20], u64, i64)>,
    /// Each lease granted to this worker, with the base time of the grant.
    pub granted_at: std::collections::HashMap<([u8; 20], u64), i64>,
    /// Each accepted lease with the base time of its acceptance: listed on
    /// a reconnect for [`FINISHED_GRACE`], as the runtime keeps its out
    /// entries.
    pub finished: Vec<([u8; 20], u64, i64)>,
    /// Accepted batches whose `Fetched` reports aren't on the wire yet.
    pub reporting: u32,
    /// Batches it refused for now (backpressure).
    pub refused: u64,
    /// The session ended (closed by either side).
    pub ended: bool,
    pub next_batch: u64,
    /// Sessions started so far.
    pub connects: u64,
    /// Each lease listed on a reconnect, with that session's number.
    pub listed: std::collections::HashMap<([u8; 20], u64), u64>,
    /// The accepted leases this session's first list named, and when it
    /// went out (base time): the second list leaves them out.
    pub finished_listed: (std::collections::HashSet<([u8; 20], u64)>, i64),
    /// Held leases dropped because an `Ended` named them.
    pub leases_ended: u64,
    /// Listed leases the coordinator only counted as ended, naming none: a
    /// worker below minor 4 isn't told which.
    pub unnamed: u64,
}

impl State {
    /// Keys held, results waiting for an answer, and accepted ones kept for
    /// the grace.
    fn holding(&self) -> Vec<HeldLease> {
        (self.held.iter().map(|(&k, &t)| (k, t)))
            .chain(self.outbox.values().flat_map(|p| p.leases.iter().copied()))
            .chain(self.finished.iter().map(|&(k, t, _)| (k, t)))
            .map(|(key, token)| HeldLease { key, token })
            .collect()
    }
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What only the session itself can do (its handle can't): asked of the
/// task that owns it.
enum Ask {
    Heartbeat(oneshot::Sender<bool>),
    Holding(Vec<HeldLease>, oneshot::Sender<()>),
}

/// One live session: its handle, and the task that owns it, reads its
/// events and answers [`Ask`]s.
struct Live {
    handle: SessionHandle,
    asks: mpsc::Sender<Ask>,
    events: JoinHandle<()>,
}

impl Live {
    async fn ask<T>(&self, make: impl FnOnce(oneshot::Sender<T>) -> Ask) -> Option<T> {
        let (tx, rx) = oneshot::channel();
        self.asks.send(make(tx)).await.ok()?;
        rx.await.ok()
    }
}

/// Owns the session until it ends. `number` is its place among the
/// worker's sessions: one that ends after the next has started, as when a
/// cut link heals, says nothing about that one.
async fn own(
    mut session: WorkerSession,
    state: Arc<Mutex<State>>,
    clock: Arc<dyn Clock>,
    minor: u16,
    number: u64,
    mut asks: mpsc::Receiver<Ask>,
) {
    let handle = session.handle();
    loop {
        tokio::select! {
            event = session.next_event() => match event {
                Some(e) => on_event(&state, &handle, clock.now_ms(), e).await,
                None => break,
            },
            Some(ask) = asks.recv() => match ask {
                Ask::Heartbeat(tx) => {
                    let _ = tx.send(session.heartbeat().await.is_ok());
                }
                Ask::Holding(leases, tx) => {
                    // The answer is only counted: a refusal leaves the
                    // leases with the coordinator, to expire.
                    let answer = session.holding(leases).await;
                    // The round's ended leases follow its answer: as many
                    // as it counted `unknown` (the listed pairs not held).
                    // Applied before the reconnect returns, as the runtime
                    // drops them before its pool could start them
                    // (X-cluster-reconcile-keys-b).
                    let mut due = match answer {
                        Ok(Some(ReconcileAnswer::Done { unknown, .. })) => unknown as usize,
                        _ => 0,
                    };
                    if minor < MINOR_ENDED {
                        lock(&state).unnamed += due as u64;
                        due = 0;
                    }
                    while due > 0 {
                        let Ok(Some(e)) = tokio::time::timeout(WITHIN, session.next_event()).await
                        else {
                            break;
                        };
                        if let WorkerEvent::LeasesEnded(l) = &e {
                            due = due.saturating_sub(l.len());
                        }
                        on_event(&state, &handle, clock.now_ms(), e).await;
                    }
                    let _ = tx.send(());
                }
            },
        }
    }
    let mut s = lock(&state);
    if s.connects == number {
        s.ended = true;
    }
}

pub struct Worker {
    pub index: usize,
    pub id: WorkerId,
    pub relay: Relay,
    creds: Credentials,
    clock: Arc<dyn Clock>,
    pub state: Arc<Mutex<State>>,
    live: Option<Live>,
    /// Killed and not restarted.
    pub dead: bool,
    /// The protocol minor its next `Hello` says.
    pub minor: u16,
}

impl Worker {
    /// Joins through `relay` with a fresh join token, then connects.
    pub async fn join(
        index: usize,
        token: JoinToken,
        relay: Relay,
        clock: Arc<dyn Clock>,
    ) -> Result<Worker, String> {
        let joining =
            Joining::new(token).map_err(|e| format!("worker {index}'s joining key: {e}"))?;
        let creds = join(&relay.addr.to_string(), joining, clock.clone(), WITHIN)
            .await
            .map_err(|e| format!("worker {index}'s join: {e:?}"))?;
        let mut w = Worker {
            index,
            id: creds.worker(),
            relay,
            creds,
            clock,
            state: Arc::default(),
            live: None,
            dead: false,
            minor: PROTOCOL_MINOR,
        };
        w.state().next_batch = 1;
        w.connect().await?;
        Ok(w)
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub fn creds(&self) -> &Credentials {
        &self.creds
    }

    pub fn connected(&self) -> bool {
        self.live.is_some() && !self.state().ended
    }

    /// A new session: says `Hello`, lists what the outbox answers for,
    /// then sends the outbox again.
    pub async fn connect(&mut self) -> Result<(), String> {
        let link = connect(
            &self.relay.addr.to_string(),
            &self.creds,
            self.clock.clone(),
            WITHIN,
        )
        .await
        .map_err(|e| format!("worker {}'s connection: {e:?}", self.index))?;
        let config = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        let session = WorkerSession::start(
            link,
            Hello {
                minor: self.minor,
                ..Hello::new(self.id.0, Capabilities::default())
            },
            self.clock.clone(),
            config,
        )
        .await
        .map_err(|e| format!("worker {}'s welcome: {e:?}", self.index))?;
        let handle = session.handle();
        let listed: Vec<HeldLease> = {
            let mut s = self.state();
            s.ended = false;
            s.connects += 1;
            for p in s.outbox.values_mut() {
                p.sent = false;
            }
            // What the worker runtime lists (`WorkerLeases::tokens`): keys
            // held and not yet fetched (kept across a reconnect, gone after
            // a kill), results waiting for an answer, and accepted ones for
            // the grace. Not a lease with a loss waiting to be sent: the
            // runtime takes it from its leases before reporting, so the
            // coordinator returns it and the late report arrives stale.
            let now = self.clock.now_ms();
            s.finished
                .retain(|&(_, _, at)| now - at < FINISHED_GRACE_MS);
            s.finished_listed = (s.finished.iter().map(|&(k, t, _)| (k, t)).collect(), now);
            s.holding()
        };
        let number = {
            let mut s = self.state();
            let n = s.connects;
            for l in &listed {
                s.listed.insert((l.key, l.token), n);
            }
            n
        };
        let (asks, rx) = mpsc::channel(4);
        let events = tokio::spawn(own(
            session,
            self.state.clone(),
            self.clock.clone(),
            self.minor,
            number,
            rx,
        ));
        let live = Live {
            handle,
            asks,
            events,
        };
        live.ask(|tx| Ask::Holding(listed, tx)).await;
        self.live = Some(live);
        self.flush().await;
        Ok(())
    }

    /// The session's second list, as the worker runtime sends it: once the
    /// grace is over, if the first named accepted leases, and without them.
    /// Returns what it listed.
    pub async fn relist(&mut self) -> Option<Vec<HeldLease>> {
        let live = self.live.as_ref()?;
        let listed = {
            let mut s = self.state();
            let (named, at) = &s.finished_listed;
            if named.is_empty() || self.clock.now_ms() - at < FINISHED_GRACE_MS {
                return None;
            }
            let named = std::mem::take(&mut s.finished_listed.0);
            s.finished.retain(|&(k, t, _)| !named.contains(&(k, t)));
            s.holding()
        };
        let sent = listed.clone();
        live.ask(|tx| Ask::Holding(sent, tx)).await?;
        Some(listed)
    }

    /// Sends what the outbox holds: reports, then batches not on the wire.
    async fn flush(&self) {
        let Some(live) = &self.live else { return };
        let (reports, batches) = {
            let mut s = self.state();
            let reports = std::mem::take(&mut s.reports);
            let batches: Vec<Payload> = s
                .outbox
                .values_mut()
                .filter(|p| !p.sent)
                .map(|p| {
                    p.sent = true;
                    p.payload.clone()
                })
                .collect();
            (reports, batches)
        };
        if !reports.is_empty() && live.handle.report(reports.clone()).await.is_err() {
            self.state().reports.extend(reports);
        }
        for b in batches {
            let batch = b.batch;
            if live.handle.send(ToCoordinator::Results(b)).await.is_err()
                && let Some(p) = self.state().outbox.get_mut(&batch)
            {
                p.sent = false;
            }
        }
    }

    /// A heartbeat round trip: everything sent before it has been handled
    /// once it returns. `false` if the session is gone.
    pub async fn heartbeat(&self) -> bool {
        match &self.live {
            Some(live) => live.ask(Ask::Heartbeat).await.unwrap_or(false),
            None => false,
        }
    }

    /// Claims `keys` (found now, with no peers). Returns how many were
    /// granted; each granted one is held.
    pub async fn find(
        &self,
        keys: &[InfoHash],
        hints: &[std::net::SocketAddr],
    ) -> Result<Vec<GrantItem>, String> {
        let Some(live) = &self.live else {
            return Err(format!("worker {} has no session to claim on", self.index));
        };
        let now = self.clock.now_ms();
        let items = keys
            .iter()
            .map(|k| ClaimItem {
                key: k.0,
                source: SOURCE,
                strategy: 0,
                discovered_ms: now,
                hints: hints.to_vec(),
            })
            .collect();
        let grants = live
            .handle
            .claim(items)
            .await
            .map_err(|e| format!("worker {}'s claim: {e:?}", self.index))?;
        let mut s = self.state();
        for g in &grants {
            if let GrantItem::Granted { key, token, .. } = *g {
                s.held.insert(key, token);
                s.history.push((key, token));
                s.granted_at.insert((key, token), now);
            }
        }
        Ok(grants)
    }

    /// Takes every lease held for fetching, in key order.
    pub fn take_held(&self) -> Vec<([u8; 20], u64)> {
        std::mem::take(&mut self.state().held).into_iter().collect()
    }

    /// Queues one batch of results and the losses' reports; sends them
    /// unless `delay`. `fetched` is each lease with its prepared torrent.
    pub async fn report(
        &self,
        fetched: Vec<([u8; 20], u64, Prepared)>,
        lost: Vec<([u8; 20], u64)>,
        delay: bool,
    ) {
        let reports: Vec<OutcomeItem> = lost
            .iter()
            .map(|&(key, token)| OutcomeItem {
                key,
                token,
                outcome: Outcome::Lost {
                    reason: Loss::TimedOut as u8,
                },
            })
            .collect();
        let payload = (!fetched.is_empty()).then(|| {
            let batch = {
                let mut s = self.state();
                s.next_batch += 1;
                s.next_batch - 1
            };
            let leases = fetched.iter().map(|(k, t, _)| (*k, *t)).collect();
            let records: Vec<ResultRecord> = fetched
                .into_iter()
                .map(|(key, token, torrent)| self.record(key, token, torrent))
                .collect();
            (self.seal(batch, &records), leases)
        });
        {
            let mut s = self.state();
            s.reports.extend(reports.iter().cloned());
            // A replay sends this batch (or none) and these reports again.
            let last = payload.as_ref().map_or_else(
                || Payload {
                    batch: 0,
                    bytes: Vec::new(),
                },
                |(p, _)| p.clone(),
            );
            if let Some((payload, leases)) = payload {
                s.outbox.insert(
                    payload.batch,
                    Pending {
                        payload,
                        leases,
                        sent: false,
                    },
                );
            }
            s.last = Some((last, reports));
        }
        if !delay {
            self.flush().await;
        }
    }

    fn record(&self, key: [u8; 20], token: u64, torrent: Prepared) -> ResultRecord {
        ResultRecord {
            key: InfoHash(key),
            token: Token(token),
            torrent,
            sources: 0,
            metadata_at: self.clock.now_secs(),
            action: None,
            rule_version: 0,
            fix: None,
            private_source: false,
            source_adult: false,
        }
    }

    /// A `Results` payload, every record sealed for this worker (WK-8).
    pub fn seal(&self, batch: u64, records: &[ResultRecord]) -> Payload {
        let key = wire_key();
        let sealed: Vec<SealedRecord> = records
            .iter()
            .map(|r| SealedRecord::seal(r, &key, self.id).expect("a sealed record"))
            .collect();
        let bytes = ResultsBatch {
            batch,
            records: Vec::new(),
        }
        .encode_with(&sealed)
        .expect("an encoded batch");
        Payload { batch, bytes }
    }

    /// Sends a results batch and reports outside the outbox (replays and
    /// stale tokens): nothing waits for their answers.
    pub async fn send_raw(&self, payload: Option<Payload>, reports: Vec<OutcomeItem>) {
        let Some(live) = &self.live else { return };
        if !reports.is_empty() {
            let _ = live.handle.report(reports).await;
        }
        if let Some(p) = payload.filter(|p| !p.bytes.is_empty()) {
            let _ = live.handle.send(ToCoordinator::Results(p)).await;
        }
    }

    /// Whether every batch on the wire has had its answer.
    pub fn answered(&self) -> bool {
        let s = self.state();
        s.outbox.values().all(|p| !p.sent) && s.reporting == 0
    }

    /// Batches refused for now go out again.
    pub async fn resend(&self) {
        self.flush().await;
    }

    /// Abrupt: no drain, no outcomes. The link is cut both ways first so
    /// nothing said while dying gets out, then the session and its task
    /// go, then the connection closes. The outbox and counter survive.
    pub fn kill(&mut self) {
        self.relay.cut(super::plan::Cut::Both);
        if let Some(live) = self.live.take() {
            live.events.abort();
        }
        self.relay.sever();
        self.relay.heal();
        let mut s = self.state();
        s.held.clear();
        // The aborted task's guard gives its count back; reset anyway.
        s.reporting = 0;
        // The runtime's out entries are memory too.
        s.finished.clear();
        s.ended = true;
        for p in s.outbox.values_mut() {
            p.sent = false;
        }
        drop(s);
        self.dead = true;
    }

    /// Drops the session (after its connection is gone).
    pub fn forget_session(&mut self) {
        if let Some(live) = self.live.take() {
            live.events.abort();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.forget_session();
    }
}

/// Holds one count in [`State::reporting`] and gives it back on drop.
struct Reporting<'a>(&'a Mutex<State>);

impl Drop for Reporting<'_> {
    fn drop(&mut self) {
        let mut s = lock(self.0);
        s.reporting = s.reporting.saturating_sub(1);
    }
}

/// What the session's event task does with each event.
async fn on_event(state: &Mutex<State>, handle: &SessionHandle, now_ms: i64, event: WorkerEvent) {
    match event {
        WorkerEvent::Regranted(items) => {
            let mut s = lock(state);
            for g in items {
                if let GrantItem::Granted { key, token, .. } = g {
                    s.held.insert(key, token);
                    s.history.push((key, token));
                    s.granted_at.insert((key, token), now_ms);
                }
            }
        }
        WorkerEvent::Accepted { batch, accepted } => {
            let leases = {
                let mut s = lock(state);
                if !accepted {
                    s.refused += 1;
                    if let Some(p) = s.outbox.get_mut(&batch) {
                        p.sent = false;
                    }
                    return;
                }
                s.accepted.insert(batch);
                match s.outbox.remove(&batch) {
                    Some(p) => {
                        s.accepted_leases.extend(p.leases.iter().copied());
                        s.accepted_at
                            .extend(p.leases.iter().map(|&(k, t)| (k, t, now_ms)));
                        s.finished
                            .extend(p.leases.iter().map(|&(k, t)| (k, t, now_ms)));
                        s.reporting += 1;
                        p.leases
                    }
                    None => return,
                }
            };
            // Lowers `reporting` when the reports are out, or when the event
            // task is aborted mid-way (a kill or a dropped session): the
            // guard's drop runs either way, so the count can't stick above
            // zero and stall a later step's wait.
            let _reporting = Reporting(state);
            // As the worker runtime does: `Fetched`, then forgotten.
            let fetched = leases
                .iter()
                .map(|&(key, token)| OutcomeItem {
                    key,
                    token,
                    outcome: Outcome::Fetched,
                })
                .collect();
            let _ = handle.report(fetched).await;
            let _ = handle.committed(leases).await;
        }
        // The session's own task marks its end, right after this.
        WorkerEvent::Ended(_) => {}
        // Listed leases the coordinator ended while this worker was away
        // (minor 4): out of the queue if still held under that token, as
        // the runtime's pool withdraws them.
        WorkerEvent::LeasesEnded(leases) => {
            let mut s = lock(state);
            for l in leases {
                if s.held.get(&l.key) == Some(&l.token) {
                    s.held.remove(&l.key);
                    s.leases_ended += 1;
                }
            }
        }
        // Hints need peers to dial and nothing here dials; snapshots,
        // drains and re-verification are later targets' (CHAOS-2, -3).
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use lodestar_cluster::ManualClock;

    use super::super::Folder;
    use super::super::coord::{Coord, Swarm};
    use super::super::plan::Cut;
    use super::*;

    /// An event task aborted while its reports are awaiting still gives
    /// its `reporting` count back.
    #[tokio::test]
    async fn an_aborted_report_gives_its_count_back() {
        let state: Arc<Mutex<State>> = Arc::default();
        let (started, ready) = oneshot::channel();
        let task = {
            let state = state.clone();
            tokio::spawn(async move {
                lock(&state).reporting += 1;
                let _guard = Reporting(&state);
                let _ = started.send(());
                std::future::pending::<()>().await;
            })
        };
        ready.await.expect("the task started");
        assert_eq!(lock(&state).reporting, 1);
        task.abort();
        let _ = task.await;
        assert_eq!(lock(&state).reporting, 0);
    }

    /// A cut link keeps a session's end from the worker until after it has
    /// connected again. That late end leaves the newer session alone, and
    /// the newer one's own end still counts.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_late_end_leaves_the_newer_session_alone() {
        let dir = Folder::new(0);
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::starting_now());
        let swarm = Arc::new(Swarm {
            torrents: Default::default(),
            log: Arc::default(),
            clock: clock.clone(),
            generation: AtomicU32::new(0),
            authority: Mutex::new(None),
            unleased: Mutex::new(Vec::new()),
        });
        let coord = Coord::start(&dir.0, clock.clone(), 600, swarm).await;
        let token = (coord.server.create_join_token("late").await).expect("a join token");
        let token = JoinToken::parse(&token.expose()).expect("its text");
        let relay = Relay::start(coord.addr).await;
        let mut w = Worker::join(0, token, relay, clock)
            .await
            .expect("a worker");

        // The first session's link is cut, so nothing tells it that it's over.
        let old = w.live.take().expect("the first session");
        let old_relay = std::mem::replace(&mut w.relay, Relay::start(coord.addr).await);
        old_relay.cut(Cut::Both);
        w.connect().await.expect("a second session");
        assert!(!old.events.is_finished(), "the first session ended early");

        old_relay.sever();
        (tokio::time::timeout(WITHIN, old.events).await)
            .expect("the first session ends")
            .expect("its task");
        assert!(w.connected(), "a late end marked the newer session ended");

        w.relay.sever();
        let events = &mut w.live.as_mut().expect("the second session").events;
        (tokio::time::timeout(WITHIN, events).await)
            .expect("the second session ends")
            .expect("its task");
        assert!(!w.connected(), "the latest session's end wasn't counted");
        coord.stop().await;
    }
}
