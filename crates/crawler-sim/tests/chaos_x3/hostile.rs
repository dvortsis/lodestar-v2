//! What a worker can reach (§19.8: "a worker can't reach anything but the
//! cluster protocol"): one with a good certificate that misbehaves, act by
//! act in a seeded order, while an honest worker holds leases.
//!
//! After each act the whole store and every lease are as they were, and
//! the honest worker's session is the same one and answers. An act may end
//! the hostile worker's own session, nothing else. Its answers are only
//! ever the protocol's: `101` on the cluster path, a `4xx` or a closed
//! connection for anything else.
//!
//! WK-G's gate asks seven fixed requests, and `fuzz_targets/cluster_frame`
//! fuzzes the decoder; this adds the acts between them, on a coordinator
//! with work under way.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use lodestar_cluster::proto::{
    Capabilities, ClaimBatch, ClaimItem, Heartbeat, HeldLease, HeldList, Hello, Holding, Outcome,
    OutcomeBatch, OutcomeItem, Payload, ReverifyReply, SnapshotAck, SnapshotKind, Stats,
    ToCoordinator, ToWorker,
};
use lodestar_cluster::{
    CLUSTER_PATH, COORDINATOR_NAME, Clock, Credentials, Joining, LEAF_LIFETIME_SECS, WorkerConfig,
    WorkerId, WorkerLink, WorkerSession, connect, coordinator_server_name, join,
};
use lodestar_pipeline::wire::filter_snapshot::SealedRecord;
use lodestar_pipeline::wire::{ResultRecord, ResultsBatch};
use lodestar_sources::Loss;

use super::chaos::DEADLINE;
use super::chaos::coord::wire_key;
use super::chaos::plan::Rng;
use super::chaos::worker::Worker;
use super::revoke::record;
use super::state::{State, Taken};
use super::{Base, Key, ensure, finish, keys, prep};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Act {
    /// `Hello` under the honest worker's id.
    AnothersId,
    /// A message before any `Hello`.
    BeforeHello,
    /// Outcomes for the honest worker's leases, under their real tokens.
    AnothersOutcomes,
    /// Results for them, sealed as its own and as the honest worker's.
    AnothersResults,
    /// A list claiming to hold them.
    AnothersLeases,
    /// Payloads that are no results, counters, replies or acknowledgements.
    /// The coordinator here does nothing with the last two.
    Payloads,
    /// A second `Hello`, as the honest worker.
    SecondHello,
    /// Requests for other paths, and other requests for the cluster's.
    Requests,
    /// The cluster path, then frames that are no protocol.
    Frames,
}

pub const ACTS: [Act; 9] = [
    Act::AnothersId,
    Act::BeforeHello,
    Act::AnothersOutcomes,
    Act::AnothersResults,
    Act::AnothersLeases,
    Act::Payloads,
    Act::SecondHello,
    Act::Requests,
    Act::Frames,
];

const LEASES: usize = 3;
/// Repeats of the acts that draw something each time.
const DRAWS: usize = 6;

#[derive(Debug, Default)]
pub struct Report {
    pub acts: BTreeSet<Act>,
    /// Messages, requests and frame runs sent.
    pub sent: usize,
    /// How often it lost its own session.
    pub ended: usize,
}

struct Run {
    base: Base,
    honest: Vec<Worker>,
    keys: Vec<Key>,
    creds: Credentials,
    rng: Rng,
    report: Report,
}

fn bytes(rng: &mut Rng, n: usize) -> Vec<u8> {
    (0..n).map(|_| rng.next_u64() as u8).collect()
}

fn heartbeat(now_ms: i64) -> ToCoordinator {
    ToCoordinator::Heartbeat(Heartbeat {
        seq: 77,
        sent_ms: now_ms,
        last_ack: None,
        leases: 0,
        stats: Stats::default(),
    })
}

fn hello(as_: WorkerId) -> ToCoordinator {
    ToCoordinator::Hello(Hello::new(as_.0, Capabilities::default()))
}

/// Sends `msgs`, then a heartbeat: once that's answered, or the session has
/// ended, the coordinator has handled them. Returns whether it's alive, and
/// whether it was ever welcomed.
async fn say(
    l: &mut WorkerLink,
    msgs: Vec<ToCoordinator>,
    now: i64,
) -> Result<(bool, bool), String> {
    let mut welcomed = false;
    for m in msgs.into_iter().chain([heartbeat(now)]) {
        if l.send(m).await.is_err() {
            break;
        }
    }
    let alive = tokio::time::timeout(DEADLINE, async {
        loop {
            match l.recv().await {
                Ok(Some(ToWorker::HeartbeatAck(_))) => return true,
                Ok(Some(ToWorker::Welcome(_))) => welcomed = true,
                Ok(Some(ToWorker::Stop(_)) | None) | Err(_) => return false,
                Ok(Some(_)) => {}
            }
        }
    })
    .await
    .map_err(|_| "neither answered nor closed".to_owned())?;
    Ok((alive, welcomed))
}

/// Writes `parts` over mutual TLS as this worker, each after the first
/// once the one before has its answer's headers. Then it ends its side and
/// returns all that came back until the coordinator ended its own.
fn raw(
    addr: SocketAddr,
    config: Arc<rustls::ClientConfig>,
    parts: &[Vec<u8>],
) -> Result<Vec<u8>, String> {
    let conn = rustls::ClientConnection::new(config, coordinator_server_name())
        .map_err(|e| format!("a TLS client: {e}"))?;
    let tcp = std::net::TcpStream::connect(addr).map_err(|e| format!("a connection: {e}"))?;
    tcp.set_read_timeout(Some(DEADLINE))
        .map_err(|e| format!("a deadline: {e}"))?;
    let mut tls = rustls::StreamOwned::new(conn, tcp);
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        while i > 0 && !out.ends_with(b"\r\n\r\n") {
            let mut b = [0];
            match tls.read(&mut b) {
                Ok(1) => out.push(b[0]),
                _ => return Err("no answer to its first part".to_owned()),
            }
        }
        // It may hang up on an earlier part.
        if tls.write_all(p).and_then(|()| tls.flush()).is_err() {
            break;
        }
    }
    tls.conn.send_close_notify();
    let _ = tls.flush();
    match tls.read_to_end(&mut out) {
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Err("the coordinator kept the connection open".to_owned())
        }
        _ => Ok(out),
    }
}

fn request(method: &str, path: &str, upgrade: bool) -> Vec<u8> {
    let upgrade = if upgrade {
        "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    } else {
        "Connection: close\r\n"
    };
    format!("{method} {path} HTTP/1.1\r\nHost: {COORDINATOR_NAME}\r\n{upgrade}\r\n").into_bytes()
}

fn status(answer: &[u8]) -> Option<u16> {
    let line = answer.split(|b| *b == b'\r').next()?;
    let line = std::str::from_utf8(line).ok()?;
    line.strip_prefix("HTTP/1.1 ")?.get(..3)?.parse().ok()
}

/// A masked WebSocket frame: `opcode`, a length it claims, and what it has.
fn frame(rng: &mut Rng, opcode: u8, claimed: u64, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0x80 | opcode];
    match claimed {
        0..=125 => out.push(0x80 | claimed as u8),
        126..=0xffff => {
            out.push(0x80 | 126);
            out.extend((claimed as u16).to_be_bytes());
        }
        _ => {
            out.push(0x80 | 127);
            out.extend(claimed.to_be_bytes());
        }
    }
    let mask = bytes(rng, 4);
    out.extend(&mask);
    out.extend(body.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

impl Run {
    fn id(&self) -> WorkerId {
        self.creds.worker()
    }

    fn clock(&self) -> Arc<dyn Clock> {
        self.base.clock.clone()
    }

    async fn link(&self) -> Result<WorkerLink, String> {
        connect(
            &self.base.coord().addr.to_string(),
            &self.creds,
            self.clock(),
            DEADLINE,
        )
        .await
        .map_err(|e| format!("its connection: {e:?}"))
    }

    async fn session(&self) -> Result<WorkerLink, String> {
        let mut l = self.link().await?;
        let now = self.base.clock.now_ms();
        let (alive, welcomed) = say(&mut l, vec![hello(self.id())], now).await?;
        ensure(alive && welcomed, || {
            "its own session wasn't welcomed".to_owned()
        })?;
        Ok(l)
    }

    async fn tell(&mut self, l: &mut WorkerLink, msgs: Vec<ToCoordinator>) -> Result<bool, String> {
        self.report.sent += msgs.len();
        let (alive, _) = say(l, msgs, self.base.clock.now_ms()).await?;
        self.report.ended += usize::from(!alive);
        Ok(alive)
    }

    fn leases(&self) -> Vec<([u8; 20], u64)> {
        (self.honest[0].state().held.iter())
            .map(|(k, t)| (*k, *t))
            .collect()
    }

    fn results(&self, batch: u64, sealed_as: WorkerId) -> ToCoordinator {
        let sealed: Vec<SealedRecord> = (self.leases().iter())
            .map(|&(k, t)| {
                let mut r: ResultRecord = record(&self.base, &self.keys, k, t);
                r.torrent.name.push_str(" (hostile)");
                SealedRecord::seal(&r, &wire_key(), sealed_as).expect("a sealed record")
            })
            .collect();
        let bytes = ResultsBatch {
            batch,
            records: Vec::new(),
        }
        .encode_with(&sealed)
        .expect("a batch");
        ToCoordinator::Results(Payload { batch, bytes })
    }

    fn claim(&self, key: usize) -> ToCoordinator {
        ToCoordinator::Claim(ClaimBatch {
            batch: 5,
            items: vec![ClaimItem {
                key: self.keys[key].torrent.info_hash.0,
                source: 5,
                strategy: 0,
                discovered_ms: self.base.clock.now_ms(),
                hints: vec![],
            }],
        })
    }

    /// Every kind of outcome for each of the honest worker's leases, the
    /// losses the coordinator treats apart among them.
    fn outcomes(&self) -> ToCoordinator {
        let lost = |l: Loss| Outcome::Lost { reason: l as u8 };
        let kinds = [
            Outcome::Fetched,
            Outcome::PeerFound { reason: 0 },
            lost(Loss::TimedOut),
            lost(Loss::Oversize),
            lost(Loss::Blocked),
        ];
        let leases = self.leases();
        let items = (kinds.into_iter())
            .flat_map(|outcome| {
                (leases.iter()).map(move |&(key, token)| OutcomeItem {
                    key,
                    token,
                    outcome,
                })
            })
            .collect();
        ToCoordinator::Outcome(OutcomeBatch { items })
    }

    async fn ask(&mut self, parts: Vec<Vec<u8>>) -> Result<Vec<u8>, String> {
        self.report.sent += 1;
        let addr = self.base.coord().addr;
        let config =
            (self.creds.client_config(None)).map_err(|e| format!("a TLS configuration: {e}"))?;
        tokio::task::spawn_blocking(move || raw(addr, config, &parts))
            .await
            .map_err(|e| format!("a raw request: {e}"))?
    }

    async fn act(&mut self, act: Act) -> Result<(), String> {
        let now = self.base.clock.now_ms();
        let honest = self.honest[0].id;
        match act {
            Act::AnothersId => {
                let mut l = self.link().await?;
                self.report.sent += 1;
                let (alive, welcomed) = say(&mut l, vec![hello(honest)], now).await?;
                ensure(!alive && !welcomed, || {
                    "it was taken for another".to_owned()
                })?;
            }
            Act::BeforeHello => {
                for m in [self.claim(LEASES), self.results(1, honest), self.outcomes()] {
                    let mut l = self.link().await?;
                    let alive = self.tell(&mut l, vec![m]).await?;
                    ensure(!alive, || "answered before a Hello".to_owned())?;
                }
            }
            Act::AnothersOutcomes => {
                let mut l = self.session().await?;
                let outcomes = self.outcomes();
                let ToCoordinator::Outcome(OutcomeBatch { items }) = &outcomes else {
                    unreachable!("outcomes")
                };
                let sent = items.len() as u64;
                let before = self.base.server().snapshot().stale_reports;
                self.tell(&mut l, vec![outcomes]).await?;
                // Each refused: a lease's "fetched" mark shows nowhere else.
                let refused = self.base.server().snapshot().stale_reports - before;
                ensure(refused == sent, || {
                    format!("{refused} of {sent} outcomes were refused")
                })?;
            }
            Act::AnothersResults => {
                let mut l = self.session().await?;
                let msgs = vec![self.results(1, self.id()), self.results(2, honest)];
                let read = Taken::now(self.base.coord());
                self.tell(&mut l, msgs).await?;
                let more = Taken {
                    records: 2 * LEASES as u64,
                    others: 0,
                };
                read.and(self.base.coord(), more).await?;
            }
            Act::AnothersLeases => {
                let mut l = self.session().await?;
                let leases = (self.leases().iter())
                    .map(|&(key, token)| HeldLease { key, token })
                    .collect();
                let list = Holding {
                    round: 9,
                    part: 0,
                    last: true,
                    leases: HeldList(leases),
                };
                self.tell(&mut l, vec![ToCoordinator::Holding(list)])
                    .await?;
            }
            Act::Payloads => {
                for batch in 1..=DRAWS as u64 {
                    let n = self.rng.below(2_000);
                    let bytes = bytes(&mut self.rng, n);
                    // Each kind in turn.
                    let kind = batch % 4;
                    let msg = match kind {
                        0 => ToCoordinator::Results(Payload { batch, bytes }),
                        1 => ToCoordinator::Counters(Payload { batch, bytes }),
                        2 => ToCoordinator::Reverified(ReverifyReply {
                            id: self.rng.next_u64(),
                            payload: bytes,
                        }),
                        _ => ToCoordinator::SnapshotAck(SnapshotAck {
                            kind: SnapshotKind::Filter,
                            version: self.rng.next_u64(),
                            seq: self.rng.next_u64() as u32,
                        }),
                    };
                    let mut l = self.session().await?;
                    let read = Taken::now(self.base.coord());
                    self.tell(&mut l, vec![msg]).await?;
                    let more = Taken {
                        records: 0,
                        others: u64::from(kind < 2),
                    };
                    read.and(self.base.coord(), more).await?;
                }
            }
            Act::SecondHello => {
                let mut l = self.session().await?;
                let alive = self
                    .tell(&mut l, vec![hello(honest), self.outcomes()])
                    .await?;
                ensure(!alive, || "a second Hello was taken".to_owned())?;
            }
            Act::Requests => {
                let control = self.ask(vec![request("GET", CLUSTER_PATH, true)]).await?;
                ensure(status(&control) == Some(101), || {
                    format!("the control got {:?}", status(&control))
                })?;
                // One letter past the path.
                let near = format!("{CLUSTER_PATH}x");
                let got = self.ask(vec![request("GET", &near, true)]).await?;
                ensure(
                    status(&got).is_some_and(|s| (400..500).contains(&s)),
                    || format!("{near} got {:?}", status(&got)),
                )?;
                for _ in 0..DRAWS {
                    let method = ["GET", "POST", "PUT", "DELETE", "OPTIONS"][self.rng.below(5)];
                    let tail: String = (0..self.rng.below(12))
                        .map(|_| char::from(b"abc/.%?=0"[self.rng.below(9)]))
                        .collect();
                    let root = [
                        "/api/v1/",
                        "/",
                        "/cluster/",
                        "/cluster",
                        "//cluster",
                        "/metrics",
                    ];
                    let root = root[self.rng.below(root.len())];
                    let path = format!("{root}{tail}");
                    let upgrade = self.rng.chance(50);
                    // A query leaves the path what it is.
                    let ours = path.split('?').next() == Some(CLUSTER_PATH);
                    if ours && upgrade && method == "GET" {
                        continue;
                    }
                    let got = self.ask(vec![request(method, &path, upgrade)]).await?;
                    let s = status(&got);
                    ensure(
                        got.is_empty() || s.is_some_and(|s| (400..500).contains(&s)),
                        || format!("{method} {path} (upgrade: {upgrade}) got {s:?}"),
                    )?;
                }
            }
            Act::Frames => {
                for kind in 0..DRAWS {
                    let n = self.rng.below(300);
                    let body = bytes(&mut self.rng, n);
                    let n = body.len() as u64;
                    let f = match kind % 5 {
                        // Text, which the protocol never uses.
                        0 => frame(&mut self.rng, 1, n, &body),
                        // Bytes that are no message.
                        1 => frame(&mut self.rng, 2, n, &body),
                        // A reserved opcode.
                        2 => frame(&mut self.rng, 3, n, &body),
                        // A terabyte, claimed.
                        3 => frame(&mut self.rng, 2, 1 << 40, &body),
                        // Less than it claims.
                        _ => frame(&mut self.rng, 2, n + 50, &body),
                    };
                    let got = self
                        .ask(vec![request("GET", CLUSTER_PATH, true), f])
                        .await?;
                    ensure(status(&got) == Some(101), || {
                        format!("a run of frames got {:?}", status(&got))
                    })?;
                }
            }
        }
        self.report.acts.insert(act);
        Ok(())
    }

    /// Whether `creds` gets a session now.
    async fn admitted(&self, creds: &Credentials) -> bool {
        let clock = self.clock();
        let addr = self.base.coord().addr.to_string();
        let Ok(link) = connect(&addr, creds, clock.clone(), DEADLINE).await else {
            return false;
        };
        let hello = Hello::new(creds.worker().0, Capabilities::default());
        let config = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        // Under TLS 1.3 the client can finish its side before it's refused.
        match WorkerSession::start(link, hello, clock, config).await {
            Ok(s) => s.heartbeat().await.is_ok(),
            Err(_) => false,
        }
    }

    async fn join(&self, name: &str) -> Result<Credentials, String> {
        let joining =
            Joining::new(self.base.token(name).await).map_err(|e| format!("a key: {e}"))?;
        join(
            &self.base.coord().addr.to_string(),
            joining,
            self.clock(),
            DEADLINE,
        )
        .await
        .map_err(|e| format!("a join: {e:?}"))
    }

    async fn all(&mut self, order: &[Act]) -> Result<(), String> {
        let its: Vec<_> = (self.keys[..LEASES].iter())
            .map(|k| k.torrent.info_hash)
            .collect();
        self.honest[0].find(&its, &[]).await?;
        ensure(self.leases().len() == LEASES, || {
            "no leases to start with".to_owned()
        })?;
        let session = |r: &Run| {
            (r.base.server().snapshot().workers.iter())
                .find(|w| w.worker == r.honest[0].id)
                .and_then(|w| w.session)
        };
        let before = session(self);
        let mut state = State::settled(self.base.coord()).await?;
        for &a in order {
            self.act(a).await.map_err(|e| format!("{a:?}: {e}"))?;
            state
                .unchanged(self.base.coord(), &format!("{a:?}"))
                .await?;
            ensure(
                session(self) == before && self.honest[0].heartbeat().await,
                || format!("{a:?} ended the honest worker's session"),
            )?;
        }

        // Revoked with its connection open and in use.
        let mut l = self.session().await?;
        (self.base.server().revoke_worker(self.id()).await)
            .map_err(|e| format!("a revoke: {e}"))?;
        state = State::settled(self.base.coord()).await?;
        let msgs = vec![
            self.claim(LEASES),
            self.outcomes(),
            self.results(3, self.id()),
        ];
        let alive = self.tell(&mut l, msgs).await?;
        ensure(!alive, || {
            "a revoked worker's open connection still answers".to_owned()
        })?;
        state
            .unchanged(self.base.coord(), "a revoked worker's open connection")
            .await?;

        finish(&self.base, &self.honest, &self.keys[..LEASES], LEASES, 0).await?;

        // A certificate past its life, with a fresh one as the control.
        let old = self.join("expiring").await?;
        ensure(self.admitted(&old).await, || {
            "a new certificate was refused".to_owned()
        })?;
        self.base
            .clock
            .advance(Duration::from_secs(LEAF_LIFETIME_SECS as u64 + 3600));
        self.base.server().tick().await;
        let fresh = self.join("fresh").await?;
        ensure(self.admitted(&fresh).await, || {
            "the control was refused".to_owned()
        })?;
        ensure(!self.admitted(&old).await, || {
            "an expired certificate got a session".to_owned()
        })
    }
}

pub async fn run(seed: u64) -> Result<Report, String> {
    let mut rng = Rng::new(seed);
    let mut order = ACTS;
    for i in (1..order.len()).rev() {
        order.swap(i, rng.below(i + 1));
    }
    let scratch = super::Folder::new(&format!("hostile-prep-{seed:x}"));
    let keys = keys(&prep(&scratch), &format!("Hostile {seed:x}"), LEASES + 1);
    let base = Base::start(&format!("hostile-{seed:x}"), &keys).await;
    let honest = base.worker(0).await?;
    let joining = Joining::new(base.token("hostile").await).map_err(|e| format!("a key: {e}"))?;
    let creds = join(
        &base.coord().addr.to_string(),
        joining,
        base.clock.clone(),
        DEADLINE,
    )
    .await
    .map_err(|e| format!("a join: {e:?}"))?;
    let mut r = Run {
        base,
        honest: vec![honest],
        keys,
        creds,
        rng,
        report: Report::default(),
    };
    let out = r.all(&order).await;
    r.honest.clear();
    r.base.stop().await;
    out.map(|()| r.report)
        .map_err(|e| format!("hostile seed {seed:#x}, {order:?}: {e}"))
}
