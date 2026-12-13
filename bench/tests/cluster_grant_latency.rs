//! The grant latency budget (WK-G; architecture §19.8 and §3's
//! "Coordinator ingest" row: "grant latency p95 < 50 ms (LAN)").
//!
//! The real cluster server on the pipeline's lease authority, as `serve`
//! wires it, with a store check on its own reader of a store that already
//! holds torrents. Four workers, joined through the real join path, talk
//! mutual TLS over loopback (the LAN case). Each claims as a worker does:
//! a batch of up to 512 keys every 250 ms, half of them already stored
//! (denied as stored) and half new (granted), and reports the granted ones
//! lost, so leases don't pile up past what a pool would hold. The latency
//! is each claim's round trip, from the batch leaving the worker to its
//! answer arriving.
//!
//! Every answer is checked, key by key: each new key granted, each stored
//! one denied as stored, nothing busy. `grant_latency_smoke` runs in the
//! workspace run with those checks and no timing assert. The measurement
//! is ignored there: run it in release, where the budget applies:
//!
//! ```text
//! cargo test --release -p lodestar-bench --test cluster_grant_latency -- --ignored --nocapture
//! ```

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_bench::synth::Generator;
use lodestar_cluster::proto::{
    Capabilities, ClaimItem, DenyReason, GrantItem, Hello, MAX_CLAIM_BATCH, Outcome, OutcomeItem,
};
use lodestar_cluster::{
    Clock, ClusterServer, Coordinator, JoinToken, Joining, Pki, ServerConfig, ServerHooks,
    StoredKeys, SystemClock, WorkerConfig, WorkerSession, connect, join,
};
use lodestar_integrations::SecretStore;
use lodestar_metainfo::{Info, InfoHash};
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_store::{NewTorrent, Store, StoreConfig};
use tokio::net::TcpListener;

/// The §3 budget.
const BUDGET: Duration = Duration::from_millis(50);
const WORKERS: usize = 4;
/// A worker's claim cadence (§19.2: "≤ 512 or every 250 ms").
const EVERY: Duration = Duration::from_millis(250);
const WAIT: Duration = Duration::from_secs(30);

/// The store check, on a reader of its own (as `serve`'s is).
struct Reader(Mutex<Store>);
impl StoredKeys for Reader {
    fn stored(&self, keys: &[InfoHash]) -> Vec<bool> {
        let r = self.0.lock().unwrap();
        keys.iter().map(|k| r.find(k).unwrap().is_some()).collect()
    }
}

/// `n` synthetic torrents stored; their keys.
fn seed(store: &mut Store, n: usize) -> Vec<InfoHash> {
    let source = store.register_source("seed", "1", 0).unwrap();
    let mut generator = Generator::new(3);
    let infos: Vec<Info> = (0..n)
        .filter_map(|_| Info::parse(&generator.next_torrent().info).ok())
        .collect();
    for chunk in infos.chunks(500) {
        let batch: Vec<NewTorrent<'_>> = chunk
            .iter()
            .map(|info| NewTorrent {
                info,
                raw_info: None,
                discovered_at: 0,
                metadata_at: 0,
                extra_flags: 0,
                source,
            })
            .collect();
        store.insert(&batch).unwrap();
    }
    infos.iter().map(Info::primary_hash).collect()
}

/// A key nobody stored: `worker`'s `n`th.
fn fresh(worker: usize, n: u64) -> [u8; 20] {
    let mut k = [0x5A; 20];
    k[0] = worker as u8;
    k[1..9].copy_from_slice(&n.to_be_bytes());
    k
}

/// Each claim's round trip, from every worker, over `rounds` rounds.
async fn measure(stored: usize, rounds: usize) -> Vec<Duration> {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let stored_keys = Arc::new(seed(&mut store, stored));
    let pipeline = Pipeline::start(
        PipelineConfig {
            remote_workers: true,
            ..PipelineConfig::default()
        },
        store,
        vec![],
    )
    .await
    .unwrap();

    // The cluster server, as `serve` builds it.
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let mut pki_store = Store::open(&db, StoreConfig::default()).unwrap();
    let secrets = SecretStore::from_key(&[7; 32]);
    let coordinator = Coordinator::open(&mut pki_store, &secrets, clock.now_secs()).unwrap();
    let hooks = ServerHooks {
        authority: pipeline.monitor().lease_authority().clone(),
        stored: Some(Arc::new(Reader(Mutex::new(
            Store::open_reader(&db, StoreConfig::default()).unwrap(),
        )))),
        sink: None,
        admission: None,
    };
    let server = ClusterServer::with_hooks(
        Pki {
            coordinator,
            store: pki_store,
            secrets,
        },
        clock.clone(),
        ServerConfig::default(),
        hooks,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(server.clone().serve(listener));

    let mut tasks = Vec::new();
    for w in 0..WORKERS {
        let token = server.create_join_token(&format!("w{w}")).await.unwrap();
        let joining = Joining::new(JoinToken::parse(&token.expose()).unwrap()).unwrap();
        let creds = join(&addr, joining, clock.clone(), WAIT).await.unwrap();
        let link = connect(&addr, &creds, clock.clone(), WAIT).await.unwrap();
        let caps = Capabilities {
            cores: 4,
            ram_mb: 256,
            ..Capabilities::default()
        };
        let session = WorkerSession::start(
            link,
            Hello::new(creds.worker().0, caps),
            clock.clone(),
            WorkerConfig::default(),
        )
        .await
        .unwrap();
        let stored_keys = stored_keys.clone();
        let clock = clock.clone();
        tasks.push(tokio::spawn(async move {
            let mut out = Vec::with_capacity(rounds);
            let mut tick = tokio::time::interval(EVERY);
            let mut n = 0u64;
            for round in 0..rounds {
                // Paces the claims as a worker's batching does (standards
                // §2: a pause that paces a writer).
                tick.tick().await;
                let now = clock.now_ms();
                let items: Vec<ClaimItem> = (0..MAX_CLAIM_BATCH)
                    .map(|i| {
                        let key = if i % 2 == 0 {
                            n += 1;
                            fresh(w, n)
                        } else {
                            let at = (round * MAX_CLAIM_BATCH + i + w * 7919) % stored_keys.len();
                            stored_keys[at].0
                        };
                        ClaimItem {
                            key,
                            source: 1,
                            strategy: 0,
                            discovered_ms: now,
                            hints: Vec::new(),
                        }
                    })
                    .collect();
                // What each key should get: new keys (even places) a grant,
                // stored ones (odd places) a "stored" denial.
                let asked: Vec<([u8; 20], bool)> = items
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (c.key, i % 2 == 0))
                    .collect();
                let sent = Instant::now();
                let grants = tokio::time::timeout(WAIT, session.claim(items))
                    .await
                    .expect("a claim answered in time")
                    .expect("answered");
                out.push(sent.elapsed());
                // A real answer, key by key, not a fast refusal: in the
                // order asked, every new key granted, every stored one
                // denied as stored, nothing busy.
                assert_eq!(grants.len(), asked.len(), "one answer per key");
                let (mut granted, mut stored) = (0, 0);
                for (g, &(key, new)) in grants.iter().zip(&asked) {
                    assert_eq!(g.key(), key, "answers in the order asked");
                    match g {
                        GrantItem::Granted { .. } if new => granted += 1,
                        GrantItem::Denied {
                            reason: DenyReason::Stored,
                            ..
                        } if !new => stored += 1,
                        other => panic!(
                            "{} key answered {other:?}",
                            if new { "a new" } else { "a stored" }
                        ),
                    }
                }
                assert_eq!(
                    (granted, stored),
                    (MAX_CLAIM_BATCH / 2, MAX_CLAIM_BATCH / 2)
                );
                let lost: Vec<OutcomeItem> = grants
                    .iter()
                    .filter_map(|g| match *g {
                        GrantItem::Granted { key, token, .. } => Some(OutcomeItem {
                            key,
                            token,
                            outcome: Outcome::Lost { reason: 1 },
                        }),
                        GrantItem::Denied { .. } => None,
                    })
                    .collect();
                for part in lost.chunks(lodestar_cluster::proto::MAX_OUTCOME_BATCH) {
                    session.report(part.to_vec()).await.expect("reported");
                }
            }
            drop(session);
            out
        }));
    }
    let mut all = Vec::new();
    for t in tasks {
        all.extend(t.await.unwrap());
    }
    server.shutdown();
    drop(pipeline.shutdown().await.unwrap());
    all
}

fn p95(v: &[Duration]) -> Duration {
    let mut v = v.to_vec();
    v.sort();
    v[(v.len() * 95).div_ceil(100).saturating_sub(1)]
}

/// Every claim is answered. No timing is asserted (debug builds, shared
/// runners).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grant_latency_smoke() {
    let lat = measure(1_000, 4).await;
    assert_eq!(lat.len(), WORKERS * 4);
    println!("smoke: p95 {:?} over {} claims", p95(&lat), lat.len());
}

/// The §3 budget: four workers claiming for 30 s each against a store of
/// 100,000 torrents; the p95 claim round trip is under 50 ms.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; run in release"]
async fn grant_latency_budget() {
    let lat = measure(100_000, 120).await;
    let (p, max) = (p95(&lat), *lat.iter().max().unwrap());
    let mut sorted = lat.clone();
    sorted.sort();
    println!(
        "grant latency over {} claims of {MAX_CLAIM_BATCH} keys: p50 {:?}, p95 {p:?}, max {max:?}",
        lat.len(),
        sorted[sorted.len() / 2]
    );
    assert!(p < BUDGET, "§3 grant latency p95 {p:?} ≥ {BUDGET:?}");
}
