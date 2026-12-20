//! The §19.8 workers gate (WK-G; architecture §19.8, workers plan WK-G
//! and Q6, Q7, Q9, Q11; build-plan §0.6 "§19.8 chaos gates (workers)").
//!
//! Each test is one §19.8 item, run end to end on WK-20's harness: the
//! real coordinator (pipeline, store, cluster server, intake) and real
//! worker runtimes over mutual TLS. Where a §19.8 item is already pinned
//! by a lower-level test, that test is cited in the decisions file
//! (`docs/decisions/2026-12-13-WK-G.md`) and not repeated here; these add
//! what only the whole fleet shows. The four budgets are benches, added
//! by WK-G-bench: `bench/tests/cluster_ingest.rs`,
//! `bench/tests/cluster_grant_latency.rs` and
//! `crates/lodestar/tests/worker_rss.rs`.
//!
//! Compiled into the binary's tests as a child of `src/cluster/testing.rs`
//! (`#[path]`), like `cluster_chaos/scenarios.rs`, so it can reach the
//! harness's private parts. This folder has no `main.rs` on purpose, so
//! cargo doesn't also build the file as a test target of its own (where
//! it can't compile); don't add one. Run with
//! `cargo test -p lodestar --bin lodestar cluster::testing::gate`.
//!
//! No fixed sleeps: every wait is a condition with a deadline of at least
//! 10 s (owner §2.24), and "within one heartbeat" is counted in the
//! server's ticks, not in wall time.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use lodestar_cluster::proto::{
    self, AckEcho, Capabilities, ClaimBatch, ClaimItem, DenyReason, GrantBatch, GrantItem,
    HeartbeatAck, Hello, HintItem, Outcome, OutcomeBatch, OutcomeItem, Payload, ReverifyReply,
    ReverifyRequest, SnapshotAck, SnapshotChunk, SnapshotKind, Stats, StopReason, ToCoordinator,
    ToWorker, Welcome,
};
use lodestar_cluster::{ClientError, Token, WorkerConfig, WorkerSession, frame};
use lodestar_pipeline::reverify::{Mismatch, Verdicts};
use lodestar_pipeline::wire::ResultsBatch;
use lodestar_pipeline::wire::filter_snapshot::SealedRecord;
use lodestar_pipeline::wire::results::ResultRecord;
use lodestar_store::Preparer;

use super::*;
use crate::cluster::filter::{day_of, wire_key};
use crate::worker::spool::SpoolConfig;

/// Fresh torrents in the swarm, named after the test.
fn torrents(h: &Harness, what: &str, n: usize) -> Vec<InfoHash> {
    (0..n)
        .map(|i| h.swarm.add(&format!("{what} {i}")))
        .collect()
}

fn stale(h: &Harness) -> u64 {
    h.remote_stats().stale.load(Ordering::Relaxed)
}

// ── A scripted worker: real credentials, hand-written messages ──────────

/// A worker joined through the real join path whose messages the test
/// writes itself: the old holder that reports under a stale token, the
/// worker that lies in its results, the worker of another major version.
struct Scripted {
    creds: Credentials,
    clock: Arc<NodeClock>,
}

impl Scripted {
    async fn join(h: &Harness, name: &str) -> Scripted {
        let clock = NodeClock::new(&h.base);
        let token = h.server().create_join_token(name).await.unwrap();
        let joining = Joining::new(JoinToken::parse(&token.expose()).unwrap()).unwrap();
        let creds = lodestar_cluster::join(
            &h.coord().addr().to_string(),
            joining,
            clock.clone(),
            DEADLINE,
        )
        .await
        .unwrap();
        Scripted { creds, clock }
    }

    fn worker(&self) -> WorkerId {
        self.creds.worker()
    }

    /// A session that says it speaks `major`.
    async fn session_as(&self, h: &Harness, major: u16) -> Result<WorkerSession, ClientError> {
        let clock: Arc<dyn Clock> = self.clock.clone();
        let link = lodestar_cluster::connect(
            &h.coord().addr().to_string(),
            &self.creds,
            clock.clone(),
            DEADLINE,
        )
        .await?;
        let hello = Hello {
            major,
            ..Hello::new(
                self.worker().0,
                Capabilities {
                    cores: 2,
                    ram_mb: 256,
                    ..Capabilities::default()
                },
            )
        };
        WorkerSession::start(link, hello, clock, WorkerConfig::default()).await
    }

    async fn session(&self, h: &Harness) -> WorkerSession {
        let s = self
            .session_as(h, proto::PROTOCOL_MAJOR)
            .await
            .expect("a session");
        let w = self.worker();
        h.wait("the scripted worker connected", DEADLINE, || {
            h.fleet()
                .workers
                .iter()
                .any(|s| s.worker == w && s.connected)
        })
        .await;
        s
    }
}

/// Claims `keys` (with peers) and returns each one's token. A key denied
/// as busy ("claim again later": the writer is behind, or the store check
/// couldn't answer) is claimed again, as a worker does; any other denial
/// fails the test.
async fn claim_all(s: &WorkerSession, h: &Harness, keys: &[InfoHash]) -> Vec<u64> {
    let mut tokens: HashMap<InfoHash, u64> = HashMap::new();
    let start = Instant::now();
    while tokens.len() < keys.len() {
        assert!(start.elapsed() < DEADLINE, "claims still busy: {tokens:?}");
        let now = h.base.now_ms();
        let items = keys
            .iter()
            .filter(|k| !tokens.contains_key(k))
            .map(|k| ClaimItem {
                key: k.0,
                source: 1,
                strategy: 0,
                discovered_ms: now,
                hints: (1..=4).map(peer).collect(),
            })
            .collect();
        let grants = tokio::time::timeout(DEADLINE, s.claim(items))
            .await
            .expect("a claim answered in time")
            .expect("claim answered");
        for g in grants {
            match g {
                GrantItem::Granted { key, token, .. } => {
                    tokens.insert(InfoHash(key), token);
                }
                GrantItem::Denied {
                    reason: DenyReason::Busy,
                    ..
                } => {}
                other => panic!("not granted: {other:?}"),
            }
        }
        if tokens.len() < keys.len() {
            // Paces the next claim, as a worker's busy retry does; the loop
            // ends on the condition (or the deadline), not on the pause.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    keys.iter().map(|k| tokens[k]).collect()
}

/// `key`'s info dict prepared as a worker would, under `token`, and
/// sealed under today's wire key for `worker`. `tamper` changes its name:
/// a worker that lies in its results.
fn sealed(h: &Harness, key: InfoHash, token: u64, worker: WorkerId, tamper: bool) -> SealedRecord {
    let info = lock(&h.swarm.infos)
        .get(&key)
        .cloned()
        .expect("in the swarm");
    let parsed = lodestar_metainfo::Info::parse(&info).unwrap();
    let mut torrent = Preparer::from_dict(None, 3, false)
        .prepare(&parsed, None)
        .unwrap();
    if tamper {
        torrent.name.push_str(" (tampered)");
    }
    let now = SystemClock.now_secs();
    let record = ResultRecord {
        key,
        token: Token(token),
        torrent,
        sources: 0,
        metadata_at: now,
        action: None,
        rule_version: 0,
        fix: None,
        private_source: false,
        source_adult: false,
    };
    SealedRecord::seal(&record, &wire_key(&SEAL_KEY, day_of(now)), worker).unwrap()
}

/// Sends `records` as one `Results` batch numbered `batch`.
async fn send_results(s: &WorkerSession, batch: u64, records: &[SealedRecord]) {
    let rb = ResultsBatch {
        batch,
        records: Vec::new(),
    };
    let bytes = rb.encode_with(records).unwrap();
    s.send(ToCoordinator::Results(Payload { batch, bytes }))
        .await
        .unwrap();
}

/// Waits for the coordinator's `Accepted` for `batch`, answering nothing
/// else.
async fn wait_accepted(s: &mut WorkerSession, batch: u64) {
    let wait = async {
        loop {
            match s.next_event().await {
                Some(WorkerEvent::Accepted {
                    batch: b,
                    accepted: true,
                }) if b == batch => return,
                Some(WorkerEvent::Ended(r)) => panic!("session ended: {r:?}"),
                None => panic!("session closed"),
                _ => {}
            }
        }
    };
    tokio::time::timeout(DEADLINE, wait)
        .await
        .expect("the batch accepted in time");
}

// ── Exactly-once and the funnel ─────────────────────────────────────────

/// §19.8 exactly-once: one run with a worker kill, a partition and a
/// coordinator restart, each while keys are leased. No key is fetched by
/// two nodes outside a lease expiry, a restart or a recorded hand-back;
/// each key is stored and harvested once; the funnel reconciles at the
/// end with nothing in flight. The smoke scenarios run each injector
/// alone; this is the gate's combination.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exactly_once_through_a_kill_a_partition_and_a_coordinator_restart() {
    let mut h = Harness::start(Options::workers(4)).await;

    // Worker 0 dies holding A; worker 1 is cut off holding B.
    let a = torrents(&h, "Gate killed", 2);
    let b = torrents(&h, "Gate partitioned", 2);
    h.swarm.hold(0);
    h.swarm.hold(1);
    for &k in &a {
        h.find(0, k);
    }
    for &k in &b {
        h.find(1, k);
    }
    h.wait_fetched(0, &a).await;
    h.wait_fetched(1, &b).await;
    h.kill(0).await;
    h.partition(1, Cut::Both);
    h.wait_reconciled(|f| f.harvested == 4 && f.in_flight == 4)
        .await;

    // Both expire and go to workers 2 and 3, which store them.
    h.advance(h.lease_ttl() + Duration::from_secs(1));
    h.wait_leased(4).await;
    let ab: Vec<InfoHash> = a.iter().chain(&b).copied().collect();
    h.wait_stored_sighting(&ab, DEADLINE).await;

    // The cut-off worker's link heals: its reconcile names both leases
    // ended (`Ended`, minor 4, X-cluster-reconcile-keys-b) and it drops
    // them, so its fetches then finish with nothing sent under the tokens
    // the re-grants replaced.
    let before = stale(&h);
    h.heal(1);
    let counts = h.counts(1).expect("worker 1 runs");
    h.wait("worker 1's ended leases dropped", DEADLINE, || {
        counts.leases_ended.load(Ordering::Relaxed) >= 2
    })
    .await;
    let leases = h.leases(1).expect("worker 1 runs");
    h.swarm.release(1);
    h.wait("worker 1's fetches finished", DEADLINE, || {
        leases.ended_len() == 0
    })
    .await;
    assert_eq!(stale(&h), before, "nothing sent under an ended lease");
    h.wait_reconciled(|f| f.stored == 4 && f.in_flight == 0)
        .await;

    // C is in flight on worker 2 across a coordinator restart.
    let c = torrents(&h, "Gate restarted", 2);
    h.swarm.hold(2);
    for &k in &c {
        h.find(2, k);
    }
    h.wait_fetched(2, &c).await;
    h.wait_reconciled(|f| f.harvested == 6 && f.in_flight == 2)
        .await;
    h.restart_coordinator().await;
    h.wait_all_connected().await;
    h.swarm.release(2);
    h.wait_stored_sighting(&c, DEADLINE).await;

    // Worker 0 comes back and works in the new epoch.
    h.swarm.release(0);
    h.restart(0).await;
    h.wait_connected(0).await;
    let d = torrents(&h, "Gate after", 2);
    for &k in &d {
        h.find(0, k);
    }
    h.wait_stored(&d).await;

    let f = h
        .wait_reconciled(|f| f.stored == 8 && f.in_flight == 0)
        .await;
    assert_eq!(
        (f.harvested, f.lost, f.late),
        (8, 0, 0),
        "each key harvested and stored once: {}",
        h.diagnosis()
    );
    assert_eq!(h.fetch_violations(), Vec::<String>::new());
    h.shutdown().await;
}

// ── Fencing ─────────────────────────────────────────────────────────────

/// §19.8 fencing, for outcomes as well as results: the old holder of a
/// re-granted key reports it lost and sends a result, both under its old
/// token, while the new holder's lease is live. The outcome never ends
/// the new lease and the result is never stored; the new holder then
/// stores the key once and the funnel reconciles.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_outcomes_and_results_never_touch_the_new_lease() {
    let h = Harness::start(Options::workers(2)).await;
    let old = Scripted::join(&h, "old-holder").await;
    let key = h.swarm.add("Gate fenced");
    let s = old.session(&h).await;
    let t1 = claim_all(&s, &h, &[key]).await[0];
    // The old holder goes silent; its lease expires.
    drop(s);
    h.swarm.hold(0);
    h.swarm.hold(1);
    h.advance(h.lease_ttl() + Duration::from_secs(1));
    h.wait_sighting("re-granted to a harness worker", &[key], DEADLINE, || {
        h.server()
            .lease(&key)
            .is_some_and(|l| l.holder == h.worker_id(0) || l.holder == h.worker_id(1))
            && (h.swarm.fetched_by(0).contains(&key) || h.swarm.fetched_by(1).contains(&key))
    })
    .await;
    let new = h.server().lease(&key).unwrap();
    assert_ne!(new.token.0, t1);

    // The old holder is back, with its old token.
    let mut s = old.session(&h).await;
    let (reports, results) = (h.fleet().stale_reports, stale(&h));
    s.report(vec![OutcomeItem {
        key: key.0,
        token: t1,
        outcome: Outcome::Lost { reason: 0 },
    }])
    .await
    .unwrap();
    send_results(&s, 1, &[sealed(&h, key, t1, old.worker(), false)]).await;
    wait_accepted(&mut s, 1).await;
    h.wait("the stale outcome and result ignored", DEADLINE, || {
        h.fleet().stale_reports > reports && stale(&h) > results
    })
    .await;
    assert_eq!(h.server().lease(&key), Some(new), "the new lease stands");
    assert_eq!(h.stored(&[key]), 0, "a stale result was stored");

    h.swarm.release(0);
    h.swarm.release(1);
    h.wait_stored(&[key]).await;
    let f = h.wait_reconciled(|f| f.in_flight == 0).await;
    assert_eq!(
        (f.harvested, f.stored, f.lost, f.late),
        (1, 1, 0, 0),
        "{f:?}"
    );
    drop(s);
    h.shutdown().await;
}

/// §19.8 fencing by token, not only by holder: a worker's lease expires
/// and the key is granted to the same worker again under a new token.
/// That worker's late outcome and result under the old token change
/// nothing: the new lease stands and nothing is stored. Its result under
/// the new token is then stored, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_token_from_the_same_holder_changes_nothing() {
    // No harness workers: the scripted one is the only worker, so the
    // re-grant can only go back to it.
    let h = Harness::start(Options::workers(0)).await;
    let a = Scripted::join(&h, "same-holder").await;
    let key = h.swarm.add("Gate same holder");
    let s = a.session(&h).await;
    let t1 = claim_all(&s, &h, &[key]).await[0];
    // It goes silent; its lease expires and waits for a re-grant.
    drop(s);
    h.advance(h.lease_ttl() + Duration::from_secs(1));
    h.wait("the lease expired, waiting", DEADLINE, || {
        h.server().lease(&key).is_none() && h.fleet().pending == 1
    })
    .await;

    // Back on a new session, it is given the key again, under a new token.
    let mut s = a.session(&h).await;
    let regrant = async {
        loop {
            match s.next_event().await {
                Some(WorkerEvent::Regranted(items)) => {
                    if let Some(t) = items.iter().find_map(|g| match *g {
                        GrantItem::Granted { key: k, token, .. } if k == key.0 => Some(token),
                        _ => None,
                    }) {
                        return t;
                    }
                }
                Some(WorkerEvent::Ended(r)) => panic!("session ended: {r:?}"),
                None => panic!("session closed"),
                _ => {}
            }
        }
    };
    let t2 = tokio::time::timeout(DEADLINE, regrant)
        .await
        .expect("re-granted in time");
    assert_ne!(t2, t1);
    let lease = h.server().lease(&key).expect("leased again");
    assert_eq!((lease.holder, lease.token.0), (a.worker(), t2));

    // Its late outcome and result under the old token.
    let (reports, results) = (h.fleet().stale_reports, stale(&h));
    s.report(vec![OutcomeItem {
        key: key.0,
        token: t1,
        outcome: Outcome::Lost { reason: 0 },
    }])
    .await
    .unwrap();
    send_results(&s, 1, &[sealed(&h, key, t1, a.worker(), false)]).await;
    wait_accepted(&mut s, 1).await;
    h.wait(
        "the old token's outcome and result ignored",
        DEADLINE,
        || h.fleet().stale_reports > reports && stale(&h) > results,
    )
    .await;
    assert_eq!(h.server().lease(&key), Some(lease), "the new lease stands");
    assert_eq!(h.stored(&[key]), 0, "a stale result was stored");

    // Under the new token, its result is stored, once.
    send_results(&s, 2, &[sealed(&h, key, t2, a.worker(), false)]).await;
    wait_accepted(&mut s, 2).await;
    h.wait_stored(&[key]).await;
    let f = h.wait_reconciled(|f| f.in_flight == 0).await;
    assert_eq!(
        (f.harvested, f.stored, f.lost, f.late),
        (1, 1, 0, 0),
        "{f:?}"
    );
    drop(s);
    h.shutdown().await;
}

// ── Global politeness and placement ─────────────────────────────────────

/// §19.8 global politeness and placement, as plan Q9 checks them in v1.
/// The coordinator and three workers share one (unknown) public address,
/// as workers behind one home router do. With every fetch held open, so
/// that the fetch log is exactly the connections open now, no worker ever
/// dials a peer IP outside its planned share, and the connections the
/// whole fleet has open to any one remote peer IP never pass one
/// install's limit. The members' planned connections per peer IP and BEP
/// 51 sampling rates, the coordinator's included, sum to at most one
/// install's. No worker is assigned anything but fetch, prepare and its
/// DHT shard, so no capped or overlay plugin can land on one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fleet_stays_within_one_installs_limits_per_remote_ip() {
    use lodestar_cluster::assign::Politeness;
    let h = Harness::start(Options::workers(3)).await;
    h.wait("every worker planned", DEADLINE, || {
        (0..3).all(|i| h.planned(i).is_some_and(|a| a.fetch))
    })
    .await;
    for i in 0..3 {
        h.swarm.hold(i);
    }
    let limit = u32::from(Politeness::ALONE.per_peer_ip);
    // Far more keys than the fleet may have open at once.
    let keys = torrents(&h, "Gate politeness", 4 * usize::from(PEERS));
    for (n, &k) in keys.iter().enumerate() {
        h.find(n % 3, k);
    }
    h.wait_reconciled(|f| f.harvested == keys.len() as i64)
        .await;
    let plans: Vec<Politeness> = (0..3).map(|i| h.planned(i).unwrap().politeness).collect();
    // Open connections by (node, peer IP), checked on every poll.
    let check = |h: &Harness| -> (u32, Vec<String>) {
        let mut by: HashMap<(usize, std::net::IpAddr), u32> = HashMap::new();
        for r in h.swarm.log() {
            *by.entry((r.node, r.peer.ip())).or_default() += 1;
        }
        let mut wrong = Vec::new();
        let mut per_ip: HashMap<std::net::IpAddr, u32> = HashMap::new();
        for (&(node, ip), &n) in &by {
            *per_ip.entry(ip).or_default() += n;
            let share = if node == COORDINATOR {
                h.coord().placement.coordinator().politeness
            } else {
                plans[node]
            };
            if n > u32::from(share.connections_to(ip)) {
                wrong.push(format!(
                    "node {node}: {n} open to {ip}, its share {share:?}"
                ));
            }
        }
        for (ip, n) in per_ip {
            if n > limit {
                wrong.push(format!("the fleet: {n} open to {ip}"));
            }
        }
        (by.values().sum(), wrong)
    };
    // Until every worker has its connections open (each has far more keys
    // than it may dial), the limits hold at every look.
    h.wait("every worker dialling", DEADLINE, || {
        let (_, wrong) = check(&h);
        assert_eq!(wrong, Vec::<String>::new());
        (0..3).all(|i| h.swarm.fetched_by(i).len() >= 2)
    })
    .await;
    let (open, wrong) = check(&h);
    assert_eq!(wrong, Vec::<String>::new());
    assert!(
        (open as usize) < keys.len(),
        "nothing held keys back: {open} open for {} keys",
        keys.len()
    );

    // Planned: per peer IP and for BEP 51, the members together are one
    // install, the coordinator included.
    let all: Vec<Politeness> = plans
        .iter()
        .copied()
        .chain(std::iter::once(
            h.coord().placement.coordinator().politeness,
        ))
        .collect();
    for n in 1..=PEERS {
        let ip = peer(n).ip();
        let sum: u32 = all.iter().map(|p| u32::from(p.connections_to(ip))).sum();
        assert!(sum <= limit, "{sum} planned to {ip}");
    }
    let coordinator = h.coord().placement.coordinator();
    let rate: f64 = (0..3)
        .filter_map(|i| h.planned(i))
        .filter(|a| a.dht.is_some())
        .map(|a| 1.0 / f64::from(a.politeness.bep51_interval_scale))
        .chain(
            coordinator
                .dht
                .map(|_| 1.0 / f64::from(coordinator.politeness.bep51_interval_scale)),
        )
        .sum();
    assert!(rate <= 1.0 + 1e-9, "BEP 51 rate {rate} from one address");
    // No source plugin is placed on a worker in v1 (Q9): an assignment
    // carries fetch, prepare and a DHT shard, with no field for a plugin,
    // and the planner refuses them
    // (`cluster::placement::tests::no_source_plugin_runs_on_a_worker`).
    for i in 0..3 {
        let a = h.planned(i).unwrap();
        assert!(a.fetch && a.prepare, "{a:?}");
    }

    for i in 0..3 {
        h.swarm.release(i);
    }
    h.wait_stored(&keys).await;
    let f = h.wait_reconciled(|f| f.in_flight == 0).await;
    assert_eq!(f.stored, keys.len() as i64, "{f:?}");
    assert_eq!(h.fetch_violations(), Vec::<String>::new());
    h.shutdown().await;
}

// ── Security ────────────────────────────────────────────────────────────

/// §19.8 security: a worker revoked while it holds leases is told and
/// stops (its task ends as revoked) before the server's next tick, one
/// heartbeat. Its leases come back at once and go to the other workers
/// without a fetch violation. Dialling again with its saved certificate
/// is refused at the handshake and gets no session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_worker_is_cut_off_within_one_heartbeat() {
    // Three, so a re-granted key's new holder has another live worker
    // whose sightings bring it peers.
    let mut h = Harness::start(Options::workers(3)).await;
    let keys = torrents(&h, "Gate revoked", 3);
    h.swarm.hold(0);
    for &k in &keys {
        h.find(0, k);
    }
    h.wait_fetched(0, &keys).await;
    h.wait_reconciled(|f| f.harvested == 3 && f.in_flight == 3)
        .await;

    let ticks = h.fleet().ticks;
    let w = h.worker_id(0);
    let (_, returned) = h.server().revoke_worker(w).await.unwrap();
    assert_eq!(returned, 3, "its leases come back at once");
    h.swarm.handed_back(0);
    // The worker's own side: it is told, stops, and doesn't redial.
    h.wait("the revoked worker stopped", DEADLINE, || !h.running(0))
        .await;
    let f = h.fleet();
    assert!(
        f.ticks <= ticks + 1,
        "stopped only after {} ticks",
        f.ticks - ticks
    );
    let run = h.nodes[0].run.take().expect("its task");
    let exit = run.task.await.expect("the worker's task");
    assert_eq!(exit, Exit::Revoked);

    // Its keys go to the other workers.
    h.wait_stored_sighting(&keys, DEADLINE).await;
    let others: HashSet<InfoHash> = h
        .swarm
        .fetched_by(1)
        .union(&h.swarm.fetched_by(2))
        .copied()
        .collect();
    assert!(keys.iter().all(|k| others.contains(k)));
    let f = h.wait_reconciled(|f| f.in_flight == 0).await;
    assert_eq!((f.harvested, f.stored), (3, 3), "{f:?}");
    assert_eq!(h.fetch_violations(), Vec::<String>::new());

    // Dialling again with its saved certificate gets no session.
    let creds = Layout::new(h.node(0).dir.path())
        .load()
        .unwrap()
        .expect("saved credentials");
    let clock: Arc<dyn Clock> = h.node(0).clock.clone();
    let (refused, sessions) = (h.fleet().handshake_failures, h.fleet().sessions);
    let dialled = lodestar_cluster::connect(
        &h.coord().addr().to_string(),
        &creds,
        clock.clone(),
        DEADLINE,
    )
    .await;
    // Under TLS 1.3 the client can finish its side before the server
    // refuses the certificate; the session then never starts.
    if let Ok(link) = dialled {
        let hello = Hello::new(creds.worker().0, Capabilities::default());
        let started = WorkerSession::start(link, hello, clock, WorkerConfig::default()).await;
        assert!(started.is_err(), "a revoked certificate got a session");
    }
    h.wait("the refused handshake counted", DEADLINE, || {
        h.fleet().handshake_failures > refused
    })
    .await;
    assert_eq!(h.fleet().sessions, sessions, "it got a session");
    h.shutdown().await;
}

/// §19.8 security: join tokens are single-use and expire after 15
/// minutes on the coordinator's clock, through the real join path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn join_tokens_are_single_use_and_expire() {
    let h = Harness::start(Options::workers(0)).await;
    let addr = h.coord().addr().to_string();
    let clock = NodeClock::new(&h.base);
    let join = |text: &str| {
        let joining = Joining::new(JoinToken::parse(text).unwrap()).unwrap();
        lodestar_cluster::join(&addr, joining, clock.clone(), DEADLINE)
    };

    let used = h.server().create_join_token("once").await.unwrap();
    join(&used.expose()).await.expect("the first redeem joins");
    assert!(
        matches!(join(&used.expose()).await, Err(ClientError::Refused)),
        "a token joins once"
    );

    let late = h.server().create_join_token("late").await.unwrap();
    h.advance(Duration::from_secs(15 * 60 + 1));
    assert!(
        matches!(join(&late.expose()).await, Err(ClientError::Refused)),
        "a token past 15 minutes"
    );
    let fresh = h.server().create_join_token("fresh").await.unwrap();
    join(&fresh.expose()).await.expect("a fresh token joins");
    h.shutdown().await;
}

/// One HTTP request over mutual TLS with `creds`, as a client that isn't
/// a worker session would send it; the response's first line.
fn http_with(
    addr: std::net::SocketAddr,
    config: Arc<rustls::ClientConfig>,
    request: &str,
) -> String {
    let name = lodestar_cluster::coordinator_server_name();
    let conn = rustls::ClientConnection::new(config, name).unwrap();
    let tcp = std::net::TcpStream::connect(addr).unwrap();
    // A deadline on each read, never a pause: the answer comes or the
    // test fails.
    tcp.set_read_timeout(Some(DEADLINE)).unwrap();
    let mut tls = rustls::StreamOwned::new(conn, tcp);
    tls.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = tls.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out);
    text.lines().next().unwrap_or("").to_owned()
}

/// §19.8 security: a worker can reach nothing but the cluster protocol.
/// With a valid worker certificate, the cluster port upgrades only its
/// own path (the control: the same raw client gets `101` there). An
/// upgrade to any other path gets `404`, and a plain HTTP request (an API
/// path, or the cluster path without the upgrade) gets a `4xx` or a
/// closed connection, never a session or data. The cluster port serves
/// nothing else: there is no API on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cluster_port_answers_nothing_but_the_protocol() {
    let h = Harness::start(Options::workers(0)).await;
    let w = Scripted::join(&h, "prober").await;
    let addr = h.coord().addr();
    let upgrade = |path: &str| {
        format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            lodestar_cluster::COORDINATOR_NAME
        )
    };
    let plain = |path: &str| {
        format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            lodestar_cluster::COORDINATOR_NAME
        )
    };
    let config = w.creds.client_config(None).unwrap();
    let ask = |request: String| {
        let config = config.clone();
        tokio::task::spawn_blocking(move || http_with(addr, config, &request))
    };
    // The control: this client, certificate and TLS reach the server.
    let control = ask(upgrade(lodestar_cluster::CLUSTER_PATH)).await.unwrap();
    assert!(control.starts_with("HTTP/1.1 101"), "control: {control:?}");
    let sessions_after_control = h.fleet().sessions;
    for path in ["/api/v1/search?q=x", "/", "/api/v1/workers"] {
        let line = ask(upgrade(path)).await.unwrap();
        assert!(line.starts_with("HTTP/1.1 404"), "{path}: {line:?}");
    }
    for request in [
        plain("/api/v1/torrents"),
        plain("/api/v1/workers"),
        plain(lodestar_cluster::CLUSTER_PATH),
    ] {
        let line = ask(request.clone()).await.unwrap();
        assert!(
            line.starts_with("HTTP/1.1 4") || line.is_empty(),
            "{request:?}: {line:?}"
        );
    }
    assert_eq!(
        h.fleet().sessions,
        sessions_after_control,
        "no session came of the probes"
    );
    h.shutdown().await;
}

// ── Re-verification ─────────────────────────────────────────────────────

/// The coordinator's peer finder for re-verification: every key's peers
/// are the swarm's, as the coordinator's DHT would find them. The harness
/// coordinator runs no DHT, so without it every check is unverifiable.
struct SwarmPeers;

static SWARM_PEERS: lodestar_sources::Manifest = lodestar_sources::Manifest {
    id: "swarm-peers",
    name: "swarm peers",
    version: "1",
    kinds: &[lodestar_sources::Kind::PeerFinder],
    networks: &[lodestar_sources::Network::Bt],
    endpoints: &[],
    risk: lodestar_sources::Risk::Low,
    consent: lodestar_sources::Consent::None,
    default_priority: lodestar_sources::Priority::Normal,
    enabled_by_default: true,
    always_adult: false,
    finds_private: false,
};

impl lodestar_sources::SourcePlugin for SwarmPeers {
    fn manifest(&self) -> &lodestar_sources::Manifest {
        &SWARM_PEERS
    }

    fn run(
        &self,
        mut ctx: lodestar_sources::SourceCtx,
    ) -> BoxFuture<'_, Result<(), lodestar_sources::PluginError>> {
        Box::pin(async move {
            let mut requests = ctx.peer_requests.take().expect("a peer finder");
            loop {
                tokio::select! {
                    () = ctx.shutdown.requested() => return Ok(()),
                    Some(request) = requests.recv() => {
                        let (done, rx) = oneshot::channel();
                        let _ = request.admit.send(Some(rx));
                        let _ = done.send((1..=PEERS).map(peer).collect());
                    }
                }
            }
        })
    }
}

impl Harness {
    /// [`Harness::start`] with a coordinator that has [`SwarmPeers`].
    async fn start_with_peer_finder(options: Options) -> Harness {
        let base = Arc::new(ManualClock::starting_now());
        let coord_clock = NodeClock::new(&base);
        let coord_dir = tempfile::tempdir().unwrap();
        let swarm = Swarm::new(base.clone());
        let coord = coordinator_with_finder(
            coord_dir.path(),
            coord_clock.clone(),
            options.max_skew_ms,
            &swarm,
        )
        .await;
        let mut h = Harness {
            swarm,
            base,
            coord_clock,
            coord_dir,
            coord: Some(coord),
            nodes: Vec::new(),
            options: options.clone(),
        };
        for _ in 0..options.workers {
            h.add_worker().await;
        }
        h.wait_all_connected().await;
        h
    }
}

/// `Coordinator::start` with [`SwarmPeers`] among the pipeline's plugins.
async fn coordinator_with_finder(
    dir: &Path,
    clock: Arc<dyn Clock>,
    max_skew_ms: i64,
    swarm: &Arc<Swarm>,
) -> Coordinator {
    let db = dir.join("lodestar.db");
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    let config = PipelineConfig {
        remote_workers: true,
        flush_every: Duration::from_millis(100),
        batch_wait: Duration::from_millis(20),
        ..PipelineConfig::default()
    };
    let filter = config.filter.clone();
    let fetch = Arc::new(NodeFetch {
        node: COORDINATOR,
        swarm: swarm.clone(),
    });
    let pipeline = Pipeline::start_with(config, store, vec![Arc::new(SwarmPeers)], fetch)
        .await
        .unwrap();
    let monitor = pipeline.monitor();
    *lock(&swarm.authority) = Some(monitor.lease_authority().clone());
    let placement = Arc::new(Placement::new(false));
    let cluster = Cluster::start(Wiring {
        db,
        store: StoreConfig::default(),
        data_dir: dir.to_path_buf(),
        authority: monitor.lease_authority().clone(),
        remote: Some(monitor.remote().clone()),
        settings: crate::config::Cluster {
            enabled: true,
            listen: "127.0.0.1:0".parse().unwrap(),
            max_skew_ms,
            ..crate::config::Cluster::default()
        },
        clock,
        placement: placement.clone(),
        coordinator_dht: None,
        coordinator_share: None,
        held: None,
        fleet: Some(Fleet {
            stored: Arc::new(monitor),
            filter,
            seal_key: SEAL_KEY,
        }),
    })
    .await
    .unwrap();
    Coordinator {
        pipeline,
        cluster,
        placement,
    }
}

/// Records the re-verification verdicts.
#[derive(Default, Clone)]
struct Caught(Arc<Mutex<Vec<(WorkerId, Mismatch)>>>);

impl Verdicts for Caught {
    fn failed(
        &self,
        worker: WorkerId,
        mismatch: Mismatch,
    ) -> lodestar_sources::BoxFuture<'static, ()> {
        lock(&self.0).push((worker, mismatch));
        Box::pin(async {})
    }
}

/// §19.8 re-verification: a deliberately corrupted worker, one that
/// renames every torrent it sends, is caught by the coordinator's 0.5%
/// sample (WK-13): the coordinator re-fetches a picked key through its
/// own peer finder and compares. Every verdict names the liar and the
/// name, and the honest workers' work still lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reverification_catches_a_corrupted_worker() {
    let h = Harness::start_with_peer_finder(Options::workers(2)).await;
    let caught = Caught::default();
    h.coord()
        .handle()
        .on_reverify_failed(Arc::new(caught.clone()));
    let liar = Scripted::join(&h, "liar").await;
    let mut s = liar.session(&h).await;
    // The sampler picks about one key in 200 under a key nobody knows:
    // send rounds until it has picked a lie. 40 rounds of 64 keys miss
    // with a chance of about 3e-6.
    let mut batch = 0;
    let mut sent = Vec::new();
    for round in 0..40 {
        if !lock(&caught.0).is_empty() {
            break;
        }
        let keys = torrents(&h, &format!("Gate liar {round}"), 64);
        let tokens = claim_all(&s, &h, &keys).await;
        let records: Vec<SealedRecord> = keys
            .iter()
            .zip(&tokens)
            .map(|(&k, &t)| sealed(&h, k, t, liar.worker(), true))
            .collect();
        batch += 1;
        send_results(&s, batch, &records).await;
        wait_accepted(&mut s, batch).await;
        sent.extend(keys);
    }
    // A picked result is checked `reverify::SETTLE` (60 s) after its
    // offer, once the writer has committed it.
    let settle = lodestar_pipeline::reverify::SETTLE;
    h.wait("the liar caught", settle + DEADLINE * 2, || {
        !lock(&caught.0).is_empty()
    })
    .await;
    let verdicts = lock(&caught.0).clone();
    assert!(
        verdicts
            .iter()
            .all(|&(w, m)| w == liar.worker() && m == Mismatch::Name),
        "{verdicts:?}"
    );
    // The honest workers' work still lands, and every verdict so far is
    // the liar's.
    let honest = torrents(&h, "Gate honest", 8);
    for (n, &k) in honest.iter().enumerate() {
        h.find(n % 2, k);
    }
    h.wait_stored(&honest).await;
    assert!(lock(&caught.0).iter().all(|&(w, _)| w == liar.worker()));
    assert!(h.stored(&sent) > 0, "the liar's results were committed");
    drop(s);
    h.shutdown().await;
}

// ── Spool replay ────────────────────────────────────────────────────────

/// Worker `i` started as `lodestar worker` starts it, with its on-disk
/// spool (the harness's own `run` has none).
fn run_spooled(h: &mut Harness, i: usize) {
    let creds = Layout::new(h.node(i).dir.path())
        .load()
        .unwrap()
        .expect("saved credentials");
    let fetch = Arc::new(NodeFetch {
        node: i,
        swarm: h.swarm.clone(),
    });
    let layout = Layout::new(h.node(i).dir.path());
    let spool = SpoolConfig::for_layout(&layout).unwrap();
    let node = &mut h.nodes[i];
    let base = Config::new(creds.worker(), fetch);
    let rt = Runtime::start(Config {
        allow_private: true,
        seed: Some(i as u64 + 1),
        drain_deadline: Duration::from_secs(2),
        spool: Some(spool),
        pool: PoolConfig {
            lookup_wait: POOL_RETRY,
            retry_backoff: POOL_RETRY,
            ..base.pool.clone()
        },
        ..base
    });
    let (finds, counts, leases) = (rt.finds(), rt.counts(), rt.leases());
    let clock: Arc<dyn Clock> = node.clock.clone();
    let lines = node.lines.clone();
    let worker = Worker {
        layout,
        creds,
        connect: Tcp {
            addr: node.relay.addr().to_string(),
            clock: clock.clone(),
            within: DEADLINE,
        },
        clock,
        settings: Settings {
            backoff_base: Duration::from_millis(10),
            backoff_cap: Duration::from_millis(200),
            connect_timeout: DEADLINE,
            ..Settings::default()
        },
        report: Arc::new(move |l: &str| lock(&lines).push(l.to_owned())),
        jitter: || 0,
        wait: sleep(),
    };
    let (stop, stopped) = oneshot::channel::<()>();
    let probe = Probe {
        rt,
        seen: node.seen.clone(),
    };
    let task = tokio::spawn(worker.run(probe, async move {
        let _ = stopped.await;
    }));
    node.starts += 1;
    node.run = Some(Running {
        task,
        _stop: stop,
        finds,
        counts,
        leases,
    });
}

/// The spool's segment files and their sizes.
fn segments(dir: &Path) -> Vec<(PathBuf, u64)> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, u64)> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "lsp"))
        .map(|p| {
            let len = std::fs::metadata(&p).map_or(0, |m| m.len());
            (p, len)
        })
        .collect();
    out.sort();
    out
}

/// §19.8 spool replay is idempotent, end to end. A worker cut off
/// mid-batch spools its results to disk and is killed; started again, it
/// replays them and they're stored. Its spool is then put back as it was
/// (a replay whose acceptance was lost), the coordinator restarts (so the
/// records are from an earlier epoch, plan Q7), and the worker replays
/// the same records again: nothing is stored or counted twice, and the
/// funnel reconciles.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spool_replay_is_idempotent_across_restarts() {
    let mut h = Harness::start(Options::workers(2)).await;
    h.kill(0).await;
    run_spooled(&mut h, 0);
    h.wait_connected(0).await;
    let spool = h.node(0).dir.path().join("spool");
    let keys = torrents(&h, "Gate spooled", 3);
    h.swarm.hold(0);
    for &k in &keys {
        h.find(0, k);
    }
    h.wait_fetched(0, &keys).await;
    // Cut off: the results go nowhere; then the connection drops, and
    // what was in flight is spooled.
    h.partition(0, Cut::Both);
    h.swarm.release(0);
    let header = segments(&spool).iter().map(|s| s.1).max().unwrap_or(0);
    h.wait("the worker's results sent", DEADLINE, || {
        h.counts(0)
            .is_some_and(|c| c.sent.load(Ordering::Relaxed) >= 1)
    })
    .await;
    h.sever(0);
    h.wait("the batch spooled", DEADLINE, || {
        segments(&spool).iter().any(|s| s.1 > header.max(64))
    })
    .await;
    h.kill(0).await;
    h.heal(0);
    assert_eq!(h.stored(&keys), 0);
    let saved = tempfile::tempdir().unwrap();
    for (p, _) in segments(&spool) {
        std::fs::copy(&p, saved.path().join(p.file_name().unwrap())).unwrap();
    }

    // Started again: the spool replays and the keys are stored.
    run_spooled(&mut h, 0);
    h.wait_stored(&keys).await;
    h.wait("the replayed segment removed", DEADLINE, || {
        segments(&spool).is_empty()
    })
    .await;
    let once = h
        .wait_reconciled(|f| f.stored == 3 && f.in_flight == 0)
        .await;

    // The same records again, after a coordinator restart.
    h.kill(0).await;
    for (p, _) in segments(saved.path()) {
        std::fs::copy(&p, spool.join(p.file_name().unwrap())).unwrap();
    }
    h.restart_coordinator().await;
    let before = stale(&h);
    run_spooled(&mut h, 0);
    h.wait("the second replay dropped as stale", DEADLINE, || {
        stale(&h) >= before + 3 && segments(&spool).is_empty()
    })
    .await;
    let twice = h.wait_reconciled(|f| f.in_flight == 0).await;
    assert_eq!(once, twice, "a replay twice counts once");
    assert_eq!(
        (twice.harvested, twice.stored, twice.lost, twice.late),
        (3, 3, 0, 0)
    );
    assert_eq!(h.fetch_violations(), Vec::<String>::new());
    h.shutdown().await;
}

// ── Version skew ────────────────────────────────────────────────────────

/// §19.8 version skew: a worker of another protocol major is refused
/// cleanly at its `Hello`. It gets no session and no lease, the refusal
/// is counted, and the rest of the fleet keeps working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_major_version_is_refused_cleanly() {
    let h = Harness::start(Options::workers(1)).await;
    let other = Scripted::join(&h, "future").await;
    let refused = h.fleet().version_refused;
    let sessions = h.fleet().sessions;
    for major in [0, proto::PROTOCOL_MAJOR + 1] {
        let got = other.session_as(&h, major).await;
        match got {
            Err(ClientError::Stopped(StopReason::VersionMismatch { coordinator_major })) => {
                assert_eq!(coordinator_major, proto::PROTOCOL_MAJOR);
            }
            other => panic!("major {major}: {:?}", other.map(|s| s.welcome().clone())),
        }
    }
    h.wait("both refusals counted", DEADLINE, || {
        h.fleet().version_refused >= refused + 2
    })
    .await;
    assert_eq!(h.fleet().sessions, sessions, "no session for another major");
    assert!(
        h.fleet()
            .workers
            .iter()
            .all(|s| s.worker != other.worker() || (!s.connected && s.leases == 0))
    );
    // The fleet keeps working.
    let keys = torrents(&h, "Gate skew", 2);
    for &k in &keys {
        h.find(0, k);
    }
    h.wait_stored(&keys).await;
    h.shutdown().await;
}

// ── Protocol 1 is frozen (plan Q11) ─────────────────────────────────────

/// One of each message the protocol has, with fixed values.
fn every_message() -> (Vec<ToCoordinator>, Vec<ToWorker>) {
    let key = [7u8; 20];
    let hint: std::net::SocketAddr = "203.0.113.9:6881".parse().unwrap();
    let to_c = vec![
        ToCoordinator::Hello(Hello::new(
            3,
            Capabilities {
                cores: 4,
                ram_mb: 256,
                external_ips: vec!["198.51.100.4".parse().unwrap()],
                companions: 1,
                egress: 2,
            },
        )),
        ToCoordinator::Heartbeat(proto::Heartbeat {
            seq: 9,
            sent_ms: 1_700_000_000_000,
            last_ack: Some(AckEcho {
                seq: 8,
                received_ms: 1_700_000_000_100,
            }),
            leases: 5,
            stats: Stats {
                claimed: 1,
                fetched: 2,
                processed: 3,
                cpu_permille: 400,
                rss_mb: 120,
                spool_bytes: 4096,
            },
        }),
        ToCoordinator::Claim(ClaimBatch {
            batch: 1,
            items: vec![ClaimItem {
                key,
                source: 1,
                strategy: 2,
                discovered_ms: 1_700_000_000_000,
                hints: vec![hint],
            }],
        }),
        ToCoordinator::Outcome(OutcomeBatch {
            items: vec![
                OutcomeItem {
                    key,
                    token: 11,
                    outcome: Outcome::Fetched,
                },
                OutcomeItem {
                    key,
                    token: 12,
                    outcome: Outcome::PeerFound { reason: 1 },
                },
                OutcomeItem {
                    key,
                    token: 13,
                    outcome: Outcome::Lost { reason: 2 },
                },
            ],
        }),
        ToCoordinator::Renew {
            public_key: [5; 32],
        },
        ToCoordinator::Drained,
        ToCoordinator::Results(Payload {
            batch: 2,
            bytes: vec![1, 2, 3],
        }),
        ToCoordinator::Counters(Payload {
            batch: 3,
            bytes: vec![4],
        }),
        ToCoordinator::SnapshotAck(SnapshotAck {
            kind: SnapshotKind::HaveFilter,
            version: 4,
            seq: 1,
        }),
        ToCoordinator::Reverified(ReverifyReply {
            id: 6,
            payload: vec![9, 9],
        }),
        ToCoordinator::Holding(proto::Holding {
            round: 1,
            part: 0,
            last: true,
            leases: proto::HeldList(vec![proto::HeldLease { key, token: 14 }]),
        }),
        ToCoordinator::About {
            version: "1.0.0".into(),
        },
        ToCoordinator::CrawlInterface { down: true },
        // Every snapshot kind.
        ToCoordinator::SnapshotAck(SnapshotAck {
            kind: SnapshotKind::Filter,
            version: 4,
            seq: 1,
        }),
        ToCoordinator::SnapshotAck(SnapshotAck {
            kind: SnapshotKind::Dictionary,
            version: 4,
            seq: 1,
        }),
    ];
    let to_w = vec![
        ToWorker::Welcome(Welcome {
            major: 1,
            minor: proto::PROTOCOL_MINOR,
            worker: 3,
            heartbeat_ms: 5000,
            lease_ttl_secs: 600,
            renew_now: false,
        }),
        ToWorker::Assign(
            lodestar_cluster::assign::Assignment {
                revision: 2,
                dht: lodestar_cluster::assign::ShardSpec::new(0..128, 0x0f),
                fetch: true,
                prepare: true,
                intensity: lodestar_cluster::assign::Intensity::Balanced,
                budget: lodestar_cluster::assign::Budget::default(),
                pool_cap: lodestar_cluster::assign::DEFAULT_POOL_CAP,
                dict_version: 3,
                filter_version: 9,
                politeness: lodestar_cluster::assign::Politeness::ALONE,
            }
            .to_message()
            .unwrap(),
        ),
        ToWorker::HeartbeatAck(HeartbeatAck {
            seq: 9,
            coordinator_ms: 1_700_000_000_050,
            offset_ms: -20,
            skewed: false,
            leases: 5,
        }),
        ToWorker::Grants(GrantBatch {
            batch: 1,
            items: vec![
                GrantItem::Granted {
                    key,
                    token: 11,
                    ttl_secs: 600,
                },
                GrantItem::Denied {
                    key,
                    reason: DenyReason::HeldElsewhere,
                },
            ],
        }),
        ToWorker::Renewed(Box::new(proto::WireGrant {
            worker: 3,
            name: "w3".into(),
            cert: vec![1, 2],
            not_after: 1_800_000_000,
            cas: vec![vec![3]],
        })),
        ToWorker::RenewRefused(proto::RenewRefusal::Revoked),
        ToWorker::Drain,
        ToWorker::Stop(StopReason::Drained),
        ToWorker::HaveSnapshot(
            lodestar_cluster::have::HaveHeader {
                generation: 1,
                serial: 2,
                next_delta: 0,
                key: lodestar_cluster::have::HaveKey::from_bytes([9; 16]),
                bits: 1 << 20,
                hashes: 7,
                capacity: 1 << 17,
                count: 1000,
                chunks: lodestar_cluster::have::chunks_for(1 << 20),
            }
            .encode(),
        ),
        ToWorker::HaveDelta(vec![2]),
        ToWorker::Update(vec![3]),
        ToWorker::Hints(vec![HintItem {
            key,
            token: 11,
            hints: vec![hint],
        }]),
        ToWorker::Accepted {
            batch: 2,
            accepted: true,
        },
        ToWorker::Snapshot(SnapshotChunk {
            kind: SnapshotKind::Dictionary,
            version: 4,
            seq: 0,
            total: 1,
            bytes: vec![8],
        }),
        ToWorker::Reverify(ReverifyRequest {
            id: 6,
            keys: vec![key],
        }),
        ToWorker::Reconciled(proto::Reconciled {
            round: 1,
            answer: proto::ReconcileAnswer::Done {
                returned: 1,
                unknown: 0,
                leases: 4,
            },
        }),
        // Every variant of the enums inside the messages.
        ToWorker::Reconciled(proto::Reconciled {
            round: 2,
            answer: proto::ReconcileAnswer::Refused,
        }),
        ToWorker::Grants(GrantBatch {
            batch: 2,
            items: [
                DenyReason::Stored,
                DenyReason::HeldElsewhere,
                DenyReason::Draining,
                DenyReason::Busy,
            ]
            .into_iter()
            .map(|reason| GrantItem::Denied { key, reason })
            .collect(),
        }),
        ToWorker::RenewRefused(proto::RenewRefusal::TooSoon),
        ToWorker::RenewRefused(proto::RenewRefusal::Expired),
        ToWorker::RenewRefused(proto::RenewRefusal::Failed),
        ToWorker::Stop(StopReason::Revoked),
        ToWorker::Stop(StopReason::VersionMismatch {
            coordinator_major: 1,
        }),
        ToWorker::Stop(StopReason::IdentityMismatch),
        ToWorker::Stop(StopReason::Protocol),
        ToWorker::Stop(StopReason::HeartbeatTimeout),
        ToWorker::Stop(StopReason::Replaced),
        ToWorker::Stop(StopReason::Shutdown),
        // Minor 4 (X-cluster-reconcile-keys-b).
        ToWorker::Ended(proto::Ended {
            round: 1,
            leases: proto::HeldList(vec![proto::HeldLease { key, token: 11 }]),
        }),
    ];
    (to_c, to_w)
}

/// Each message's variant, by a match with no wildcard: a new variant
/// (here or in an enum inside a message) doesn't compile until it's
/// named here, and the test then fails until `every_message` has it.
fn variant(m: &ToCoordinator) -> String {
    let name = match m {
        ToCoordinator::Hello(_) => "Hello",
        ToCoordinator::Heartbeat(_) => "Heartbeat",
        ToCoordinator::Claim(_) => "Claim",
        ToCoordinator::Outcome(o) => {
            for i in &o.items {
                match i.outcome {
                    Outcome::Fetched | Outcome::PeerFound { .. } | Outcome::Lost { .. } => {}
                }
            }
            "Outcome"
        }
        ToCoordinator::Renew { .. } => "Renew",
        ToCoordinator::Drained => "Drained",
        ToCoordinator::Results(_) => "Results",
        ToCoordinator::Counters(_) => "Counters",
        ToCoordinator::SnapshotAck(a) => {
            return format!(
                "SnapshotAck/{}",
                match a.kind {
                    SnapshotKind::Filter => "Filter",
                    SnapshotKind::Dictionary => "Dictionary",
                    SnapshotKind::HaveFilter => "HaveFilter",
                }
            );
        }
        ToCoordinator::Reverified(_) => "Reverified",
        ToCoordinator::Holding(_) => "Holding",
        ToCoordinator::About { .. } => "About",
        ToCoordinator::CrawlInterface { .. } => "CrawlInterface",
    };
    name.to_owned()
}

fn variant_w(m: &ToWorker) -> Vec<String> {
    let one = |s: &str| vec![s.to_owned()];
    match m {
        ToWorker::Welcome(_) => one("Welcome"),
        ToWorker::Assign(_) => one("Assign"),
        ToWorker::HeartbeatAck(_) => one("HeartbeatAck"),
        ToWorker::Grants(g) => g
            .items
            .iter()
            .map(|i| match i {
                GrantItem::Granted { .. } => "Grants/Granted".to_owned(),
                GrantItem::Denied { reason, .. } => format!(
                    "Grants/{}",
                    match reason {
                        DenyReason::Stored => "Stored",
                        DenyReason::HeldElsewhere => "HeldElsewhere",
                        DenyReason::Draining => "Draining",
                        DenyReason::Busy => "Busy",
                    }
                ),
            })
            .collect(),
        ToWorker::Renewed(_) => one("Renewed"),
        ToWorker::RenewRefused(r) => one(match r {
            proto::RenewRefusal::TooSoon => "RenewRefused/TooSoon",
            proto::RenewRefusal::Revoked => "RenewRefused/Revoked",
            proto::RenewRefusal::Expired => "RenewRefused/Expired",
            proto::RenewRefusal::Failed => "RenewRefused/Failed",
        }),
        ToWorker::Drain => one("Drain"),
        ToWorker::Stop(r) => one(match r {
            StopReason::Revoked => "Stop/Revoked",
            StopReason::VersionMismatch { .. } => "Stop/VersionMismatch",
            StopReason::IdentityMismatch => "Stop/IdentityMismatch",
            StopReason::Protocol => "Stop/Protocol",
            StopReason::HeartbeatTimeout => "Stop/HeartbeatTimeout",
            StopReason::Drained => "Stop/Drained",
            StopReason::Replaced => "Stop/Replaced",
            StopReason::Shutdown => "Stop/Shutdown",
        }),
        ToWorker::HaveSnapshot(_) => one("HaveSnapshot"),
        ToWorker::HaveDelta(_) => one("HaveDelta"),
        ToWorker::Update(_) => one("Update"),
        ToWorker::Hints(_) => one("Hints"),
        ToWorker::Accepted { .. } => one("Accepted"),
        ToWorker::Snapshot(_) => one("Snapshot"),
        ToWorker::Reverify(_) => one("Reverify"),
        ToWorker::Reconciled(r) => one(match r.answer {
            proto::ReconcileAnswer::Done { .. } => "Reconciled/Done",
            proto::ReconcileAnswer::Refused => "Reconciled/Refused",
        }),
        ToWorker::Ended(_) => one("Ended"),
    }
}

/// Every variant name `variant` and `variant_w` can give: kept beside them.
const VARIANTS: &[&str] = &[
    "Hello",
    "Heartbeat",
    "Claim",
    "Outcome",
    "Renew",
    "Drained",
    "Results",
    "Counters",
    "SnapshotAck/Filter",
    "SnapshotAck/Dictionary",
    "SnapshotAck/HaveFilter",
    "Reverified",
    "Holding",
    "About",
    "CrawlInterface",
    "Welcome",
    "Assign",
    "HeartbeatAck",
    "Grants/Granted",
    "Grants/Stored",
    "Grants/HeldElsewhere",
    "Grants/Draining",
    "Grants/Busy",
    "Renewed",
    "RenewRefused/TooSoon",
    "RenewRefused/Revoked",
    "RenewRefused/Expired",
    "RenewRefused/Failed",
    "Drain",
    "Stop/Revoked",
    "Stop/VersionMismatch",
    "Stop/IdentityMismatch",
    "Stop/Protocol",
    "Stop/HeartbeatTimeout",
    "Stop/Drained",
    "Stop/Replaced",
    "Stop/Shutdown",
    "HaveSnapshot",
    "HaveDelta",
    "Update",
    "Hints",
    "Accepted",
    "Snapshot",
    "Reverify",
    "Reconciled/Done",
    "Reconciled/Refused",
    "Ended",
];

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Plan Q11: WK-G froze protocol 2 at minor 3 (results payload version
/// 2); minor 4 (X-cluster-reconcile-keys-b) adds `ToWorker::Ended` last,
/// and only the minor in `Hello` and `Welcome` changed with it. The
/// version and the bytes of every variant of every message, and of every
/// enum inside one, are pinned, with `Assign` and the have-filter
/// header carrying real payloads (the `Results` and `Counters` payloads are
/// pinned by `pipeline/tests/wire.rs`). A change shows here and must go out
/// as a compatible minor bump (new variants last, old ones byte for byte as
/// they are) or a new major. Regenerate the list only for such a bump, with
/// the reason in that PR's decisions file.
#[test]
fn protocol_2_is_frozen() {
    assert_eq!(proto::PROTOCOL_MAJOR, 2);
    assert_eq!(proto::PROTOCOL_MINOR, 4);
    let (to_c, to_w) = every_message();
    // Every variant has a frame below.
    let covered: std::collections::BTreeSet<String> = to_c
        .iter()
        .map(variant)
        .chain(to_w.iter().flat_map(variant_w))
        .collect();
    let all: std::collections::BTreeSet<String> =
        VARIANTS.iter().map(|v| (*v).to_owned()).collect();
    assert_eq!(covered, all, "a variant has no frame in every_message");
    let got: Vec<String> = to_c
        .iter()
        .map(|m| hex(&frame::encode(m).unwrap()))
        .chain(to_w.iter().map(|m| hex(&frame::encode(m).unwrap())))
        .collect();
    let want: &[&str] = &FROZEN;
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert_eq!(g, w, "message {i} changed");
    }
    assert_eq!(
        got.len(),
        want.len(),
        "a message was added or removed: {got:#?}"
    );
    // And each decodes back to itself.
    for m in &to_c {
        let back = frame::decode_to_coordinator(&frame::encode(m).unwrap()).unwrap();
        assert_eq!(&back, m);
    }
    for m in &to_w {
        let back = frame::decode_to_worker(&frame::encode(m).unwrap()).unwrap();
        assert_eq!(&back, m);
    }
}

/// Protocol 2.4's frames, in `every_message`'s order: ToCoordinator, then
/// ToWorker.
const FROZEN: [&str; 44] = [
    "00000204030480020100c63364040102",
    "00010980a0abfef9620108c8a1abfef962050102039003788020",
    "000201010707070707070707070707070707070707070707010280a0abfef9620100cb007109e135",
    "00030307070707070707070707070707070707070707070b0007070707070707070707070707070707070707070c010107070707070707070707070707070707070707070d0202",
    "00040505050505050505050505050505050505050505050505050505050505050505",
    "0005",
    "00060203010203",
    "0007030104",
    "0008020401",
    "000906020909",
    "000a0100010107070707070707070707070707070707070707070e",
    "000b05312e302e30",
    "000c01",
    "0008000401",
    "0008010401",
    "00000104038827d80400",
    "0001023801020000000000000007000080000f01e80300000000000000000000000050c3000003000000000000000900000000000000010000000201",
    "000209e4a0abfef962270005",
    "000301020007070707070707070707070707070707070707070bd80401070707070707070707070707070707070707070701",
    "00040302773302010280c8ceb40d010103",
    "000501",
    "0006",
    "000705",
    "00084601010000000000000002000000000000000000000000000000090909090909090909090909090909090000100000000000070000020000000000e80300000000000001000000",
    "00090102",
    "000a0103",
    "000b0107070707070707070707070707070707070707070b0100cb007109e135",
    "000c0201",
    "000d010400010108",
    "000e06010707070707070707070707070707070707070707",
    "000f0100010004",
    "000f0201",
    "0003020401070707070707070707070707070707070707070700010707070707070707070707070707070707070707010107070707070707070707070707070707070707070201070707070707070707070707070707070707070703",
    "000500",
    "000502",
    "000503",
    "000700",
    "00070101",
    "000702",
    "000703",
    "000704",
    "000706",
    "000707",
    "0010010107070707070707070707070707070707070707070b",
];
