//! A worker: the real join, mutual TLS, `WorkerSession` and wire codec,
//! driven step by step by the plan instead of by a DHT and a fetch pool.
//! The binary's worker runtime is WK-20's harness; this one drives the
//! protocol directly so each message can be delayed, repeated or sent
//! under a stale token.
//!
//! What survives a kill is what a worker keeps on disk: its credentials,
//! its batch counter and its outbox (the results not yet accepted and the
//! outcome reports not yet sent: the spool's job). Leases it held but
//! hadn't fetched are memory and go with the process. On every new
//! session it lists the leases its outbox still answers for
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
    /// Batches it refused for now (backpressure).
    pub refused: u64,
    /// The session ended (closed by either side).
    pub ended: bool,
    pub next_batch: u64,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One live session: its handle and the task reading its events.
struct Live {
    handle: SessionHandle,
    events: JoinHandle<()>,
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
    pub async fn join(index: usize, token: JoinToken, relay: Relay, clock: Arc<dyn Clock>) -> Worker {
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
        let mut session = WorkerSession::start(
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
            // Leases granted to an earlier session and never fetched:
            // forgotten, so the coordinator gives them back.
            s.held.clear();
            for p in s.outbox.values_mut() {
                p.sent = false;
            }
            s.outbox
                .values()
                .flat_map(|p| p.leases.iter())
                .map(|&(key, token)| HeldLease { key, token })
                .collect()
        };
        let state = self.state.clone();
        let h = handle.clone();
        let events = tokio::spawn(async move {
            while let Some(event) = session.next_event().await {
                on_event(&state, &h, event).await;
            }
            lock(&state).ended = true;
        });
        self.live = Some(Live {
            handle: handle.clone(),
            events,
        });
        // The answer is only counted: a refusal leaves the leases with the
        // coordinator, to expire.
        let _ = handle.holding(listed).await;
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
            Some(live) => live.handle.heartbeat().await.is_ok(),
            None => false,
        }
    }

    /// Claims `keys` (found now, with no peers). Returns how many were
    /// granted; each granted one is held.
    pub async fn find(&self, keys: &[InfoHash]) -> Vec<GrantItem> {
        let Some(live) = &self.live else {
            return Vec::new();
        };
        let now = self.clock.now_ms();
        let items = keys
            .iter()
            .map(|k| ClaimItem {
                key: k.0,
                source: SOURCE,
                strategy: 0,
                discovered_ms: now,
                hints: Vec::new(),
            })
            .collect();
        let grants = live.handle.claim(items).await.expect("the claim's answer");
        let mut s = self.state();
        for g in &grants {
            if let GrantItem::Granted { key, token, .. } = *g {
                s.held.insert(key, token);
                s.history.push((key, token));
            }
        }
        grants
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
        let mut s = self.state();
        let mut last_payload = None;
        if !fetched.is_empty() {
            let batch = s.next_batch;
            s.next_batch += 1;
            let leases = fetched.iter().map(|(k, t, _)| (*k, *t)).collect();
            let records: Vec<ResultRecord> = fetched
                .into_iter()
                .map(|(key, token, torrent)| self.record(key, token, torrent))
                .collect();
            let payload = self.seal(batch, &records);
            last_payload = Some(payload.clone());
            s.outbox.insert(
                batch,
                Pending {
                    payload,
                    leases,
                    sent: false,
                },
            );
        }
        s.reports.extend(reports.iter().cloned());
        if let Some(p) = last_payload {
            s.last = Some((p, reports));
        } else if !reports.is_empty() {
            let p = s.last.take().map(|(p, _)| p).unwrap_or(Payload {
                batch: 0,
                bytes: Vec::new(),
            });
            s.last = Some((p, reports));
        }
        drop(s);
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
                    Some(p) => p.leases,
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
