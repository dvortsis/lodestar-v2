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
    Capabilities, ClaimItem, GrantItem, HeldLease, Hello, Outcome, OutcomeItem, Payload,
    ToCoordinator,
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
    /// Batches it refused for now (backpressure).
    pub refused: u64,
    /// The session ended (closed by either side).
    pub ended: bool,
    pub next_batch: u64,
    /// Sessions started so far.
    pub connects: u64,
    /// Each lease listed on a reconnect, with that session's number.
    pub listed: std::collections::HashMap<([u8; 20], u64), u64>,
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

/// Owns the session until it ends.
async fn own(mut session: WorkerSession, state: Arc<Mutex<State>>, mut asks: mpsc::Receiver<Ask>) {
    let handle = session.handle();
    loop {
        tokio::select! {
            event = session.next_event() => match event {
                Some(e) => on_event(&state, &handle, e).await,
                None => break,
            },
            Some(ask) = asks.recv() => match ask {
                Ask::Heartbeat(tx) => {
                    let _ = tx.send(session.heartbeat().await.is_ok());
                }
                Ask::Holding(leases, tx) => {
                    // The answer is only counted: a refusal leaves the
                    // leases with the coordinator, to expire.
                    let _ = session.holding(leases).await;
                    let _ = tx.send(());
                }
            },
        }
    }
    lock(&state).ended = true;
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
}

impl Worker {
    /// Joins through `relay` with a fresh join token, then connects.
    pub async fn join(
        index: usize,
        token: JoinToken,
        relay: Relay,
        clock: Arc<dyn Clock>,
    ) -> Worker {
        let joining = Joining::new(token).expect("a joining key");
        let creds = join(&relay.addr.to_string(), joining, clock.clone(), WITHIN)
            .await
            .expect("the join");
        let mut w = Worker {
            index,
            id: creds.worker(),
            relay,
            creds,
            clock,
            state: Arc::default(),
            live: None,
            dead: false,
        };
        w.state().next_batch = 1;
        w.connect().await;
        w
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub fn connected(&self) -> bool {
        self.live.is_some() && !self.state().ended
    }

    /// A new session: says `Hello`, lists what the outbox answers for,
    /// then sends the outbox again.
    pub async fn connect(&mut self) {
        let link = connect(
            &self.relay.addr.to_string(),
            &self.creds,
            self.clock.clone(),
            WITHIN,
        )
        .await
        .expect("a connection to the coordinator");
        let config = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        let session = WorkerSession::start(
            link,
            Hello::new(self.id.0, Capabilities::default()),
            self.clock.clone(),
            config,
        )
        .await
        .expect("the session's welcome");
        let handle = session.handle();
        let listed: Vec<HeldLease> = {
            let mut s = self.state();
            s.ended = false;
            s.connects += 1;
            for p in s.outbox.values_mut() {
                p.sent = false;
            }
            // Every lease it still answers for, as the worker runtime lists
            // them: held and not yet fetched (kept across a reconnect, gone
            // after a kill), results waiting for an answer, and losses not
            // yet sent.
            s.held
                .iter()
                .map(|(&k, &t)| (k, t))
                .chain(s.outbox.values().flat_map(|p| p.leases.iter().copied()))
                .chain(s.reports.iter().map(|r| (r.key, r.token)))
                .map(|(key, token)| HeldLease { key, token })
                .collect::<Vec<_>>()
        };
        {
            let mut s = self.state();
            let n = s.connects;
            for l in &listed {
                s.listed.insert((l.key, l.token), n);
            }
        }
        let (asks, rx) = mpsc::channel(4);
        let events = tokio::spawn(own(session, self.state.clone(), rx));
        let live = Live {
            handle,
            asks,
            events,
        };
        live.ask(|tx| Ask::Holding(listed, tx)).await;
        self.live = Some(live);
        self.flush().await;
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
        self.state().outbox.values().all(|p| !p.sent)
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

/// What the session's event task does with each event.
async fn on_event(state: &Mutex<State>, handle: &SessionHandle, event: WorkerEvent) {
    match event {
        WorkerEvent::Regranted(items) => {
            let mut s = lock(state);
            for g in items {
                if let GrantItem::Granted { key, token, .. } = g {
                    s.held.insert(key, token);
                    s.history.push((key, token));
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
                        p.leases
                    }
                    None => return,
                }
            };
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
        WorkerEvent::Ended(_) => lock(state).ended = true,
        // Hints need peers to dial and nothing here dials; snapshots,
        // drains and re-verification are later targets' (CHAOS-2, -3).
        _ => {}
    }
}
