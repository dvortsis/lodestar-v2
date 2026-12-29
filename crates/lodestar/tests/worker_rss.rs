//! The worker's memory budget (WK-G; architecture §19.8: "Worker
//! steady-state **RSS ≤ 256 MB** at defaults"; owner §1.6.5; plan Q6,
//! decided as the runner's recommendation: a separate worker have-filter
//! that keeps the budget flat to 50M stored).
//!
//! The real `lodestar worker` binary, joined through the real join path
//! to a scripted coordinator (the real `ClusterServer`, its PKI and lease
//! authority) on loopback. The coordinator loads the worker the way a
//! busy coordinator at the owner's corpus would:
//! - an `Assign` at the defaults (fetch and prepare, the default pool cap
//!   of 50,000 keys, the default budget and intensity), with the DHT off;
//! - the filter snapshot of a store seeded as `serve` seeds one;
//! - the have-filter sized for 50,000,000 stored keys under Q6 (62.5 MB);
//! - 50,000 granted keys, which wait in the pool: no peer finder answers
//!   them, so they stay there for the lookup and back-off.
//!
//! Only once both snapshots are acknowledged in full and the coordinator
//! still has all 50,000 leases out with no loss reported does the 30 s
//! window start; the worker's `VmRSS` is read every 200 ms through it, and
//! the leases are checked again at its end.
//!
//! **The DHT stays off** (no live network in tests), so its memory is
//! added: 55 MB, what `lodestar-dht`'s `dht_memory` test holds the same node
//! to with its tables full, on a scripted network and with a worker's
//! settings (`lodestar_dht::node::Config::worker`, which the binary builds a
//! worker's node from: `config.rs`'s tests hold it to that). The gate: peak + 55 MB
//! ≤ 256 MB, read as 256,000,000 bytes (the architecture says MB; the
//! decimal reading is the stricter one).
//!
//! **A clean stop isn't measured here.** The DHT node writes its tables down
//! then and adds up to 81 MB, which leaves a stop within the line
//! (`docs/decisions/2026-12-25-X-sampler-table-compact.md`).
//!
//! Linux only (`/proc/<pid>/status`), and a measurement: ignored in the
//! workspace run. Run it in release:
//!
//! ```text
//! cargo test --release -p lodestar --test worker_rss -- --ignored --nocapture
//! ```
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_cluster::assign::{Assignment, Budget, DEFAULT_POOL_CAP, Intensity, Politeness};
use lodestar_cluster::have::{HaveHeader, HaveKey, chunk_range, chunks_for};
use lodestar_cluster::proto::{ReverifyReply, SnapshotAck, SnapshotKind, ToWorker};
use lodestar_cluster::{
    BatchAnswer, Claim, Claimed, Clock, ClusterServer, Coordinator, InboundSink, LeaseAuthority,
    NoEvents, Pki, ServerConfig, ServerHooks, SystemClock, WorkerId,
};
use lodestar_integrations::SecretStore;
use lodestar_metainfo::InfoHash;
use lodestar_pipeline::wire::filter_snapshot::{
    FilterSnapshot, WireKey, chunk, chunk_count, version_of,
};
use lodestar_store::{SourceId, Store, StoreConfig};

const DEADLINE: Duration = Duration::from_secs(60);
/// Far longer than the worker takes to answer a grant on loopback.
const SETTLED: Duration = Duration::from_secs(3);
const WINDOW: Duration = Duration::from_secs(30);
const KEYS: u32 = DEFAULT_POOL_CAP;
/// Q6: the owner's corpus.
const STORED: u64 = 50_000_000;
/// The budget, in the architecture's unit (MB), as bytes.
const BUDGET: u64 = 256_000_000;
/// The most a DHT node adds while it runs: `PEAK` in `lodestar-dht`'s
/// `tests/dht_memory.rs`, which measures it.
const DHT: u64 = 55_000_000;

/// What the worker acknowledged, per snapshot kind and version: the
/// chunks seen.
#[derive(Default)]
struct Acks(Mutex<HashMap<(SnapshotKind, u64), u32>>);

impl InboundSink for Acks {
    fn snapshot_ack(&self, _worker: WorkerId, ack: SnapshotAck) {
        let mut acks = self.0.lock().unwrap();
        let n = acks.entry((ack.kind, ack.version)).or_default();
        *n = (*n).max(ack.seq + 1);
    }
    fn reverified(&self, _worker: WorkerId, _reply: ReverifyReply) {}
    fn refuses_worker(&self, _worker: WorkerId) -> bool {
        false
    }
}

impl Acks {
    fn upto(&self, kind: SnapshotKind, version: u64) -> u32 {
        self.0
            .lock()
            .unwrap()
            .get(&(kind, version))
            .copied()
            .unwrap_or(0)
    }
}

/// Polls `cond` until it holds, failing past `within` (at least 10 s).
async fn wait_async(what: &str, within: Duration, mut cond: impl FnMut() -> bool) {
    assert!(within >= Duration::from_secs(10));
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < within, "{what}: not after {within:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The process's resident memory, in bytes.
fn rss(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let kib: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .expect("VmRSS");
    kib * 1024
}

/// Q6's worker filter for `stored` keys: 25% headroom, 8 bits and 6
/// hashes per key above 30M stored (`cluster::have::worker_params` in the
/// binary, which this test can't link).
fn worker_filter(stored: u64) -> (u64, u64, u8) {
    let capacity = stored + stored / 4;
    let (per_key, hashes) = if stored <= 30_000_000 {
        (10, 7)
    } else {
        (8, 6)
    };
    let bits = (capacity * per_key).div_ceil(64) * 64;
    (capacity, bits, hashes)
}

struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement; run in release"]
async fn worker_rss_at_defaults_and_the_owners_corpus() {
    // The coordinator: its store seeded as `serve` seeds one, its PKI, a
    // lease authority, and the cluster server on loopback.
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    lodestar_pipeline::core_rejudge::seed_if_empty(&mut store).unwrap();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let secrets = SecretStore::from_key(&[7; 32]);
    let coordinator = Coordinator::open(&mut store, &secrets, clock.now_secs()).unwrap();
    let mut filter = lodestar_pipeline::StoreFilter::read(&store).unwrap();
    filter.state.held = Vec::new();
    let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
    let acks = Arc::new(Acks::default());
    let server = ClusterServer::with_hooks(
        Pki {
            coordinator,
            store,
            secrets,
        },
        clock.clone(),
        ServerConfig::default(),
        ServerHooks {
            authority: authority.clone(),
            stored: None,
            sink: Some(acks.clone()),
            admission: None,
        },
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(server.clone().serve(listener));

    // The real binary joins and connects.
    let token = server.create_join_token("rss").await.unwrap();
    let token_file = dir.path().join("join-token");
    std::fs::write(&token_file, format!("{}\n", token.expose().as_str())).unwrap();
    let data = tempfile::tempdir().unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .arg("worker")
        .arg("--join")
        .arg(format!("https://127.0.0.1:{port}"))
        .arg("--token-file")
        .arg(&token_file)
        .arg("--data")
        .arg(data.path())
        .env("LODESTAR_DATA_DIR", data.path())
        .env("LODESTAR_LOG", "warn")
        .env_remove("LODESTAR_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut worker = Worker(child);
    let pid = worker.0.id();
    let connected = || {
        server
            .snapshot()
            .workers
            .iter()
            .find(|w| w.connected)
            .map(|w| w.worker)
    };
    wait_async("the worker connected", DEADLINE, || connected().is_some()).await;
    let w = connected().unwrap();

    // The filter snapshot under today's wire key, and the Assign naming it.
    let day = u32::try_from(clock.now_secs().div_euclid(86_400)).unwrap();
    let snapshot = FilterSnapshot {
        key: WireKey::new(day, [4; 32]),
        filter,
        lists: Vec::new(),
    }
    .encode()
    .unwrap();
    let filter_version = version_of(&snapshot);
    let assignment = Assignment {
        revision: 1,
        dht: None,
        fetch: true,
        prepare: true,
        intensity: Intensity::default(),
        budget: Budget::default(),
        pool_cap: KEYS,
        dict_version: 0,
        filter_version,
        politeness: Politeness::ALONE,
    };
    server
        .send(w, ToWorker::Assign(assignment.to_message().unwrap()))
        .unwrap();
    let total = chunk_count(snapshot.len());
    for seq in 0..total {
        server
            .send(
                w,
                ToWorker::Snapshot(chunk(SnapshotKind::Filter, filter_version, &snapshot, seq)),
            )
            .unwrap();
    }
    wait_async("the filter snapshot acknowledged", DEADLINE, || {
        acks.upto(SnapshotKind::Filter, filter_version) == total
    })
    .await;

    // The have-filter at the owner's corpus, a few chunks ahead of the
    // worker's acknowledgements (the coordinator paces it the same way).
    let (capacity, bits, hashes) = worker_filter(STORED);
    // Q6's figure for 50M stored: 62.5 MB (500,000,000 bits).
    assert_eq!(bits, 500_000_000);
    let chunks = chunks_for(bits);
    let header = HaveHeader {
        generation: 1,
        serial: 1,
        next_delta: 0,
        key: HaveKey::from_bytes([9; 16]),
        bits,
        hashes,
        capacity,
        count: STORED,
        chunks,
    };
    server
        .send(w, ToWorker::HaveSnapshot(header.encode()))
        .unwrap();
    let mut sent = 0;
    while acks.upto(SnapshotKind::HaveFilter, 1) < chunks {
        let acked = acks.upto(SnapshotKind::HaveFilter, 1);
        while sent < chunks && sent < acked + 8 {
            let r = chunk_range(bits, sent);
            server
                .send(
                    w,
                    ToWorker::Snapshot(lodestar_cluster::proto::SnapshotChunk {
                        kind: SnapshotKind::HaveFilter,
                        version: 1,
                        seq: sent,
                        total: chunks,
                        bytes: vec![0x55; r.len()],
                    }),
                )
                .unwrap();
            sent += 1;
        }
        let before = acked;
        wait_async("a have-filter chunk acknowledged", DEADLINE, || {
            acks.upto(SnapshotKind::HaveFilter, 1) > before
        })
        .await;
    }

    // 50,000 keys granted to it, as re-grants: leased first to the
    // built-in worker, handed back (so they wait for a re-grant), then
    // re-granted by the server's ticks to the only worker connected.
    let source = SourceId::new(1).unwrap();
    let now = clock.now_secs();
    let claims: Vec<Claim> = (0..KEYS)
        .map(|n| {
            let mut k = [0xC3; 20];
            k[..4].copy_from_slice(&n.to_be_bytes());
            Claim {
                key: InfoHash(k),
                source,
                strategy: 0,
                at: now,
            }
        })
        .collect();
    let offer = |claims: &[Claim]| {
        for part in claims.chunks(4096) {
            for a in authority.claim_batch(WorkerId::LOCAL, part, now, None, None) {
                assert!(
                    matches!(
                        a,
                        BatchAnswer::Claimed {
                            claimed: Claimed::Granted(_),
                            ..
                        }
                    ),
                    "{a:?}"
                );
            }
        }
        assert_eq!(authority.evict(WorkerId::LOCAL), claims.len());
    };
    offer(&claims);
    assert_eq!(authority.pending(), KEYS as usize);
    // Ticks come far faster here than `serve`'s, so the queue into the
    // worker's pool fills, and the worker answers what doesn't fit as lost.
    // Those keys are offered again, until it has held them all for longer
    // than an answer takes.
    let start = Instant::now();
    let mut whole: Option<Instant> = None;
    while whole.is_none_or(|t| t.elapsed() < SETTLED) {
        assert!(
            start.elapsed() < DEADLINE * 3,
            "the worker holds {} keys",
            authority.held_by(w)
        );
        // Each tick re-grants what waits, as far as the worker's queue
        // takes it; the next waits for room.
        wait_async("room in the worker's queue", DEADLINE, || {
            server.queued_bytes(w).is_some_and(|b| b < 1 << 20)
        })
        .await;
        if authority.held_by(w) == KEYS as usize {
            whole.get_or_insert_with(Instant::now);
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        }
        whole = None;
        server.tick().await;
        if authority.pending() == 0 {
            let lost = |c: &&Claim| authority.get(&c.key).is_none();
            let lost: Vec<Claim> = claims.iter().filter(lost).cloned().collect();
            offer(&lost);
        }
    }
    // The worker's leases as the coordinator has them, and the losses and
    // hand-backs reported since the re-grants: a key the worker dropped
    // from its pool would show as one or the other.
    let base = {
        let f = server.snapshot();
        (f.outcomes, f.handed_back)
    };
    let loaded = |server: &ClusterServer| {
        let f = server.snapshot();
        let held = f
            .workers
            .iter()
            .find(|s| s.worker == w)
            .map_or(0, |s| s.leases);
        (held, f.outcomes - base.0, f.handed_back - base.1)
    };
    wait_async("every grant delivered", DEADLINE, || {
        server.queued_bytes(w) == Some(0)
    })
    .await;
    // The coordinator's view (its lease authority): all 50,000 leased to
    // the worker, none lost or handed back. A key the worker refused or
    // dropped from its pool would come back as one or the other.
    wait_async("all 50,000 leased to the worker", DEADLINE, || {
        loaded(&server) == (KEYS as usize, 0, 0)
    })
    .await;
    assert_eq!(
        loaded(&server),
        (KEYS as usize, 0, 0),
        "the worker holds all 50,000 keys"
    );

    // The window: the worker's resident memory, every 200 ms, for 30 s.
    // The pause paces the sampler; the window's end is its length.
    let start = Instant::now();
    let mut peak = 0;
    let mut samples = 0;
    while start.elapsed() < WINDOW {
        if let Some(status) = worker.0.try_wait().unwrap() {
            panic!("the worker exited mid-window: {status}");
        }
        peak = peak.max(rss(pid));
        samples += 1;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(
        loaded(&server),
        (KEYS as usize, 0, 0),
        "the worker still holds all 50,000 keys at the window's end"
    );
    let total = peak + DHT;
    println!(
        "worker RSS: peak {} B ({:.1} MiB, {:.1} MB) over {samples} samples; \
         + the DHT's {DHT} B = {} B ({:.1} MB) against {BUDGET} B (256 MB)",
        peak,
        peak as f64 / f64::from(1 << 20),
        peak as f64 / 1e6,
        total,
        total as f64 / 1e6
    );
    assert!(
        total <= BUDGET,
        "§19.8 worker RSS: {total} B with the DHT > {BUDGET} B"
    );
    server.shutdown();
}
