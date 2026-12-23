//! What it costs other workers when many leases change hands at once
//! (§19.8: grant latency p95 < 50 ms): the real cluster server on the real
//! pipeline and store, its fetch queue saved as `serve` saves it. A worker
//! that holds a full set of saved leases disappears while four others
//! claim keys over mutual TLS on loopback, 512 every 250 ms: half of them
//! new, and half of them the gone worker's, as finders of the same keys.
//!
//! `handover_smoke` runs in the workspace run and asserts no time. The
//! measurement is ignored there; run it in release:
//!
//! ```text
//! cargo test --release -p lodestar-pipeline --test lease_handover -- --ignored --nocapture
//! ```

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_cluster::proto::{
    Capabilities, ClaimItem, DenyReason, GrantItem, Hello, MAX_CLAIM_BATCH,
};
use lodestar_cluster::{
    BatchAnswer, Claim, Claimed, Clock, ClusterServer, Coordinator, JoinToken, Joining, Pki,
    ServerConfig, ServerHooks, StoredKeys, SystemClock, WorkerConfig, WorkerId, WorkerSession,
    connect, join,
};
use lodestar_integrations::SecretStore;
use lodestar_metainfo::InfoHash;
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_store::{SourceId, Store, StoreConfig};
use tokio::net::TcpListener;

const WAIT: Duration = Duration::from_secs(60);
const WORKERS: usize = 4;
const EVERY: Duration = Duration::from_millis(250);
/// The worker that disappears.
const GONE: WorkerId = WorkerId(900);

struct Reader(Mutex<Store>);
impl StoredKeys for Reader {
    fn stored(&self, keys: &[InfoHash]) -> Vec<bool> {
        let r = self.0.lock().unwrap();
        keys.iter().map(|k| r.find(k).unwrap().is_some()).collect()
    }
}

fn key(tag: u8, worker: usize, n: u64) -> [u8; 20] {
    let mut k = [tag; 20];
    k[0] = worker as u8;
    k[1..9].copy_from_slice(&n.to_be_bytes());
    k
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

struct Measured {
    claims: Vec<Duration>,
    /// The gone worker's leases, and how many of its keys the others were
    /// given on a claim, on a re-grant, or told to claim again.
    leases: usize,
    given: usize,
    regranted: u64,
    busy: usize,
}

async fn measure(leases: usize, rounds: usize) -> Measured {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    let pipeline = Pipeline::start(
        PipelineConfig {
            remote_workers: true,
            save_queue_every: Duration::from_secs(1),
            ..PipelineConfig::default()
        },
        store,
        vec![],
    )
    .await
    .unwrap();
    let authority = pipeline.monitor().lease_authority().clone();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let mut pki_store = Store::open(&db, StoreConfig::default()).unwrap();
    let secrets = SecretStore::from_key(&[7; 32]);
    let coordinator = Coordinator::open(&mut pki_store, &secrets, clock.now_secs()).unwrap();
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let hooks = ServerHooks {
        authority: authority.clone(),
        stored: Some(Arc::new(Reader(Mutex::new(reader)))),
        sink: None,
        admission: None,
    };
    let pki = Pki {
        coordinator,
        store: pki_store,
        secrets,
    };
    let server =
        ClusterServer::with_hooks(pki, clock.clone(), ServerConfig::default(), hooks).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(server.clone().serve(listener));

    // The worker that will disappear holds `leases` saved leases.
    let now = clock.now_secs();
    authority.set_worker_cap(GONE, Some(leases * 4));
    let claims: Vec<Claim> = (0..leases as u64)
        .map(|n| Claim {
            key: InfoHash(key(0xEE, 200, n)),
            source: SourceId::new(0).unwrap(),
            strategy: 0,
            at: now,
        })
        .collect();
    for part in claims.chunks(MAX_CLAIM_BATCH) {
        for a in authority.claim_batch(GONE, part, now, None, None) {
            assert!(matches!(
                a,
                BatchAnswer::Claimed {
                    claimed: Claimed::Granted(_),
                    ..
                }
            ));
        }
    }
    let saved = Store::open_reader(&db, StoreConfig::default()).unwrap();
    until("the leases are saved", || {
        saved.load_fetch_queue().unwrap().len() >= leases
    })
    .await;

    let rounds_done = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for w in 0..WORKERS {
        let token = server.create_join_token(&format!("w{w}")).await.unwrap();
        let joining = Joining::new(JoinToken::parse(&token.expose()).unwrap()).unwrap();
        let creds = join(&addr, joining, clock.clone(), WAIT).await.unwrap();
        let link = connect(&addr, &creds, clock.clone(), WAIT).await.unwrap();
        let session = WorkerSession::start(
            link,
            Hello::new(creds.worker().0, Capabilities::default()),
            clock.clone(),
            WorkerConfig::default(),
        )
        .await
        .unwrap();
        let clock = clock.clone();
        let rounds_done = rounds_done.clone();
        tasks.push(tokio::spawn(async move {
            let mut out = Vec::with_capacity(rounds);
            let (mut given, mut busy) = (0, 0);
            let mut tick = tokio::time::interval(EVERY);
            for round in 0..rounds {
                // Paces the claims as a worker's batching does.
                tick.tick().await;
                let items: Vec<ClaimItem> = (0..MAX_CLAIM_BATCH)
                    .map(|i| ClaimItem {
                        key: if i % 2 == 0 || leases == 0 {
                            key(0x5A, w, (round * MAX_CLAIM_BATCH + i) as u64)
                        } else {
                            let at = (round * MAX_CLAIM_BATCH + i) * WORKERS + w;
                            key(0xEE, 200, (at % leases) as u64)
                        },
                        source: 1,
                        strategy: 0,
                        discovered_ms: clock.now_ms(),
                        hints: Vec::new(),
                    })
                    .collect();
                let sent = Instant::now();
                let grants = session.claim(items).await.expect("answered");
                out.push(sent.elapsed());
                rounds_done.fetch_add(1, Ordering::Relaxed);
                assert_eq!(grants.len(), MAX_CLAIM_BATCH);
                for g in &grants {
                    let got = matches!(g, GrantItem::Granted { .. });
                    if g.key()[19] == 0x5A {
                        assert!(got, "a new key waits for nothing: {g:?}");
                    } else if got {
                        given += 1;
                    } else if matches!(
                        g,
                        GrantItem::Denied {
                            reason: DenyReason::Busy,
                            ..
                        }
                    ) {
                        busy += 1;
                    }
                }
            }
            (out, given, busy, session)
        }));
    }
    // It disappears a quarter of the way through.
    until("a quarter of the claims", || {
        rounds_done.load(Ordering::Relaxed) >= WORKERS * rounds / 4
    })
    .await;
    let held = authority.held_by(GONE);
    authority.evict(GONE);
    let (mut all, mut given, mut busy) = (Vec::new(), 0, 0);
    let mut sessions = Vec::new();
    for t in tasks {
        let (claims, g, b, session) = t.await.unwrap();
        sessions.push(session);
        all.extend(claims);
        given += g;
        busy += b;
    }
    // Their sessions are still open, so a waiting key can go to them.
    until("a key changes hands", || {
        held == 0 || given > 0 || server.snapshot().regrants > 0
    })
    .await;
    let regranted = server.snapshot().regrants;
    drop(sessions);
    until("no key waits for its saved row", || {
        authority.ended_unsaved() == 0
    })
    .await;
    server.shutdown();
    drop(pipeline.shutdown().await.unwrap());
    Measured {
        claims: all,
        leases: held,
        given,
        regranted,
        busy,
    }
}

fn report(name: &str, m: &mut Measured) -> Duration {
    m.claims.sort();
    let at = |p: usize| m.claims[(m.claims.len() * p).div_ceil(100).saturating_sub(1)];
    println!(
        "{name}: a worker with {} leases gone; {} of its keys re-granted, {} given on a claim, {} answered busy; {} claims of {MAX_CLAIM_BATCH}: p50 {:?}, p95 {:?}, max {:?}",
        m.leases,
        m.regranted,
        m.given,
        m.busy,
        m.claims.len(),
        at(50),
        at(95),
        at(100)
    );
    at(95)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handover_smoke() {
    let mut m = measure(2_000, 6).await;
    assert_eq!(m.leases, 2_000);
    assert!(m.regranted + m.given as u64 > 0, "none changed hands");
    report("smoke", &mut m);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; run in release"]
async fn handover_latency_budget() {
    for leases in [0, 50_000, 200_000] {
        let mut m = measure(leases, 60).await;
        let p95 = report("handover", &mut m);
        assert!(p95 < Duration::from_millis(50), "p95 {p95:?}");
    }
}

/// What remembering ended leases costs in memory when every lease of the
/// last save ends at once, at the fetch queue's maximum (200,000 keys).
#[cfg(target_os = "linux")]
#[test]
#[ignore = "a measurement; run in release, alone"]
fn ended_leases_memory() {
    let rss = || {
        let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
        let pages: u64 = statm.split(' ').nth(1).unwrap().parse().unwrap();
        pages * 4
    };
    // One case a process: memory freed by an earlier one would be used again.
    let follow = std::env::var_os("LODESTAR_BASELINE").is_none();
    let (grew, entries) = {
        let a = lodestar_cluster::LeaseAuthority::new(1, 600, Arc::new(lodestar_cluster::NoEvents));
        if follow {
            a.follow_saves(&[]);
        }
        let claims: Vec<Claim> = (0..200_000)
            .map(|n| Claim {
                key: InfoHash(key(0xEE, 200, n)),
                source: SourceId::new(0).unwrap(),
                strategy: 0,
                at: 0,
            })
            .collect();
        a.claim_batch(GONE, &claims, 0, None, None);
        drop(claims);
        drop(a.begin_save());
        a.end_save(true);
        let before = rss();
        a.evict(GONE);
        (rss().saturating_sub(before), a.ended_unsaved())
    };
    println!("handover: {entries} ended leases remembered: +{grew} KiB");
}
