//! The shared fetch pool against a scripted fetcher, in paused time.
//!
//! Every test here is `start_paused`, so each `sleep` advances the virtual clock the pool
//! reads: it simulates time passing for the code under test and waits for nothing.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_sources::pool::{
    MAX_VOUCHED_PER_IP, OVERSIZE_AGREE, Reservation, SHUTDOWN_DRAIN, WANTED, WANTED_COHORT,
    address_caps, spawn, wait_caps, wanted_ceiling, wanted_floor,
};
use lodestar_sources::{
    BoxFuture, DialGate, Discovery, FetchedKey, Fetcher, Found, Funnel, FunnelCounts, Loss,
    Outside, PeerIpCap, PoolConfig, PoolHandle, PoolIo, Shutdown, Stage,
};
use lodestar_store::{QueuedKey, SourceId};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep};

const T0: i64 = 1_700_000_000;
const COHORT: i64 = T0 / 3600;

fn src(n: u8) -> SourceId {
    SourceId::new(n).unwrap()
}

fn key(n: u32) -> InfoHash {
    let mut h = [0u8; 20];
    h[..4].copy_from_slice(&n.to_be_bytes());
    InfoHash(h)
}

fn peer(ip: u8, port: u16) -> SocketAddr {
    SocketAddr::from(([192, 0, 2, ip], port))
}

fn found(source: u8, n: u32, peers: Vec<SocketAddr>) -> Discovery {
    Discovery {
        source: src(source),
        found: Found::key(key(n), 0).with_peers(peers),
        at: T0,
        reply: false,
    }
}

/// How a scripted peer answers, and after how long.
#[derive(Clone, Copy)]
struct Script {
    delay: Duration,
    result: Result<(), FailureKind>,
}

#[derive(Default)]
struct FakeState {
    scripts: Mutex<HashMap<SocketAddr, Script>>,
    active: AtomicUsize,
    max_active: AtomicUsize,
    per_ip: Mutex<HashMap<IpAddr, usize>>,
    max_per_ip: AtomicUsize,
    started: Mutex<Vec<(InfoHash, SocketAddr)>>,
    /// The length of every info dict served; 0 serves the key's 20 bytes.
    info_len: AtomicUsize,
    /// Reserve the dict's bytes 100 ms in, as peer-wire does at the
    /// extended handshake, before the rest of the script's delay.
    reserving: AtomicBool,
    /// With `reserving`: how long a fetch may wait for its reservation
    /// before it times out, as peer-wire's deadline would end it. Zero
    /// waits for ever.
    reserve_deadline_ms: AtomicU64,
    /// Bytes reserved by fetches downloading now, and the most at once.
    reserved: AtomicU64,
    max_reserved: AtomicU64,
    /// With `reserving`: peers that announce this many bytes, reserve their
    /// first request as peer-wire does ([`first_reservation`]), then send
    /// nothing until peer-wire's 8 s deadline ends them.
    silent: Mutex<HashMap<SocketAddr, usize>>,
    /// Peers whose fetch panics once its delay is over.
    panics: Mutex<Vec<SocketAddr>>,
}

/// Peer-wire's first window (`FIRST_WINDOW`, 4 pieces), and its deadline.
const WINDOW: usize = 64 << 10;
const DEADLINE: Duration = Duration::from_secs(8);
/// Room for a full PEX list in a result, as peer-wire's `result_bound`
/// has it: 200 peers.
const PEX_BOUND: usize = 200 * std::mem::size_of::<SocketAddr>();

/// What peer-wire reserves first for a dict of `size` bytes, with no
/// client name, and in all (CR-UTP-FIRST-WINDOW): the window and one more
/// piece for a dict over five pieces, the window alone for one of five,
/// and all of a smaller dict, each with the result's bound.
/// [`peer_wire_reserves_these_first`] pins it to the real fetch, as
/// `pool_budget_model.rs` pins its own constants: change them together.
fn first_reservation(size: usize) -> (usize, usize) {
    let piece = WINDOW / 4;
    let first = if size > 5 * piece {
        5 * piece
    } else {
        size.min(WINDOW)
    };
    (first + PEX_BOUND, size + PEX_BOUND)
}

struct Fake(Arc<FakeState>);

impl Fetcher for Fake {
    fn fetch(
        &self,
        peer: SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        Box::pin(serve(self.0.clone(), peer, key, None))
    }

    fn fetch_reserving(
        &self,
        peer: SocketAddr,
        key: InfoHash,
        reservation: Reservation,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let reserving = self.0.reserving.load(Ordering::SeqCst);
        Box::pin(serve(
            self.0.clone(),
            peer,
            key,
            reserving.then_some(reservation),
        ))
    }
}

async fn serve(
    s: Arc<FakeState>,
    peer: SocketAddr,
    key: InfoHash,
    reservation: Option<Reservation>,
) -> Result<Fetched, FailureKind> {
    let script = s
        .scripts
        .lock()
        .unwrap()
        .get(&peer)
        .copied()
        .unwrap_or(Script {
            delay: Duration::from_secs(1),
            result: Ok(()),
        });
    s.started.lock().unwrap().push((key, peer));
    let now = s.active.fetch_add(1, Ordering::SeqCst) + 1;
    s.max_active.fetch_max(now, Ordering::SeqCst);
    let on_ip = {
        let mut m = s.per_ip.lock().unwrap();
        let n = m.entry(peer.ip()).or_insert(0);
        *n += 1;
        *n
    };
    s.max_per_ip.fetch_max(on_ip, Ordering::SeqCst);
    let len = s.info_len.load(Ordering::SeqCst).max(20);
    let mut delay = script.delay;
    let mut reserved = 0;
    if let Some(r) = &reservation {
        let handshake = Duration::from_millis(100);
        sleep(handshake).await;
        delay = delay.saturating_sub(handshake);
        let silent = s.silent.lock().unwrap().get(&peer).copied();
        if let Some(size) = silent {
            // Waiting for room counts against the deadline too.
            let _ = tokio::time::timeout(DEADLINE - handshake, async {
                let (now, total) = first_reservation(size);
                r.reserve(now, total).await;
                s.reserved.fetch_add(r.bytes(), Ordering::SeqCst);
                std::future::pending::<()>().await
            })
            .await;
            if r.bytes() > 0 {
                s.reserved.fetch_sub(r.bytes(), Ordering::SeqCst);
            }
            s.active.fetch_sub(1, Ordering::SeqCst);
            *s.per_ip.lock().unwrap().get_mut(&peer.ip()).unwrap() -= 1;
            return Err(FailureKind::TimedOut);
        }
        let deadline = s.reserve_deadline_ms.load(Ordering::SeqCst);
        let done = if deadline == 0 {
            r.reserve(len, len).await;
            true
        } else {
            tokio::time::timeout(Duration::from_millis(deadline), r.reserve(len, len))
                .await
                .is_ok()
        };
        if !done {
            s.active.fetch_sub(1, Ordering::SeqCst);
            *s.per_ip.lock().unwrap().get_mut(&peer.ip()).unwrap() -= 1;
            return Err(FailureKind::TimedOut);
        }
        reserved = r.bytes();
        let now = s.reserved.fetch_add(reserved, Ordering::SeqCst) + reserved;
        s.max_reserved.fetch_max(now, Ordering::SeqCst);
    }
    sleep(delay).await;
    s.reserved.fetch_sub(reserved, Ordering::SeqCst);
    s.active.fetch_sub(1, Ordering::SeqCst);
    *s.per_ip.lock().unwrap().get_mut(&peer.ip()).unwrap() -= 1;
    assert!(!s.panics.lock().unwrap().contains(&peer), "a fetch's bug");
    let mut info = vec![0u8; len];
    info[..20].copy_from_slice(&key.0);
    script.result.map(|()| Fetched {
        info,
        v2: false,
        encrypted: true,
        pex: Vec::new(),
        client: None,
    })
}

/// The funnel's counts, plus each loss's cause as the pool reported it.
struct Causes {
    counts: Arc<FunnelCounts>,
    lost: Mutex<Vec<(InfoHash, Loss, Option<FailureKind>)>>,
}

impl Funnel for Causes {
    fn record(&self, cohort: i64, source: SourceId, stage: Stage, loss: Option<Loss>) {
        self.counts.record(cohort, source, stage, loss);
    }

    fn lost(
        &self,
        key: &InfoHash,
        cohort: i64,
        source: SourceId,
        loss: Loss,
        cause: Option<FailureKind>,
    ) {
        self.lost.lock().unwrap().push((*key, loss, cause));
        self.record(cohort, source, Stage::Lost, Some(loss));
    }
}

struct Harness {
    disc: mpsc::Sender<Discovery>,
    lookups: mpsc::Receiver<InfoHash>,
    out: mpsc::Receiver<FetchedKey>,
    funnel: Arc<FunnelCounts>,
    causes: Arc<Causes>,
    handle: PoolHandle,
    stop: watch::Sender<bool>,
    task: JoinHandle<Vec<QueuedKey>>,
    fake: Arc<FakeState>,
}

impl Harness {
    fn start(config: PoolConfig, weights: &[(u8, u32)], restore: Vec<QueuedKey>) -> Harness {
        let fake = Arc::new(FakeState::default());
        Harness::with_fake(config, weights, restore, fake)
    }

    fn with_fake(
        config: PoolConfig,
        weights: &[(u8, u32)],
        restore: Vec<QueuedKey>,
        fake: Arc<FakeState>,
    ) -> Harness {
        Harness::with_output(config, weights, restore, fake, 4096)
    }

    /// With an output channel of `capacity` slots.
    fn with_output(
        config: PoolConfig,
        weights: &[(u8, u32)],
        restore: Vec<QueuedKey>,
        fake: Arc<FakeState>,
        capacity: usize,
    ) -> Harness {
        Harness::with_parts(config, weights, restore, fake, capacity, true)
    }

    /// A pool with no peer finder, as a worker that runs no DHT has.
    fn without_finders(config: PoolConfig) -> Harness {
        let fake = Arc::new(FakeState::default());
        Harness::with_parts(config, &[], vec![], fake, 4096, false)
    }

    fn with_parts(
        config: PoolConfig,
        weights: &[(u8, u32)],
        restore: Vec<QueuedKey>,
        fake: Arc<FakeState>,
        capacity: usize,
        finders: bool,
    ) -> Harness {
        let (disc, discoveries) = mpsc::channel(4096);
        let (finder, mut requests) = mpsc::channel::<lodestar_sources::PeerRequest>(4096);
        let (keys, lookups) = mpsc::channel(4096);
        tokio::spawn(async move {
            let mut held = Vec::<tokio::sync::oneshot::Sender<Vec<SocketAddr>>>::new();
            while let Some(request) = requests.recv().await {
                held.retain(|tx| !tx.is_closed());
                let (done, rx) = tokio::sync::oneshot::channel();
                if request.admit.send(Some(rx)).is_ok() {
                    held.push(done);
                    let _ = keys.send(request.key).await;
                }
            }
        });
        let (out_tx, out) = mpsc::channel(capacity);
        let (stop, shutdown) = Shutdown::new();
        let funnel = Arc::new(FunnelCounts::default());
        let causes = Arc::new(Causes {
            counts: funnel.clone(),
            lost: Mutex::default(),
        });
        let (handle, task) = spawn(
            config,
            Arc::new(Fake(fake.clone())),
            PoolIo {
                discoveries,
                peer_finders: if finders { vec![finder] } else { Vec::new() },
                out: out_tx,
                funnel: causes.clone(),
                shutdown,
            },
            weights.iter().map(|&(s, w)| (src(s), w)).collect(),
            restore,
        );
        Harness {
            disc,
            lookups,
            out,
            funnel,
            causes,
            handle,
            stop,
            task,
            fake,
        }
    }

    fn script(&self, peer: SocketAddr, delay_ms: u64, result: Result<(), FailureKind>) {
        self.fake.scripts.lock().unwrap().insert(
            peer,
            Script {
                delay: Duration::from_millis(delay_ms),
                result,
            },
        );
    }

    fn send(&self, d: Discovery) {
        self.disc.try_send(d).unwrap();
    }

    fn drain_lookups(&mut self) -> Vec<InfoHash> {
        std::iter::from_fn(|| self.lookups.try_recv().ok()).collect()
    }

    async fn stop(self) -> Vec<QueuedKey> {
        self.stop.send(true).unwrap();
        self.task.await.unwrap()
    }
}

fn config() -> PoolConfig {
    PoolConfig {
        lookup_wait: Duration::from_secs(10),
        retry_backoff: Duration::from_secs(60),
        max_attempts: 3,
        ..PoolConfig::default()
    }
}

#[tokio::test(start_paused = true)]
async fn finder_channel_failures_do_not_consume_attempts() {
    for closed in [false, true] {
        let (disc, discoveries) = mpsc::channel(4);
        let (finder, requests) = mpsc::channel::<lodestar_sources::PeerRequest>(1);
        // Either leave a full channel with its receiver alive, or close it.
        let (admit, _admission) = tokio::sync::oneshot::channel();
        finder
            .try_send(lodestar_sources::PeerRequest {
                key: key(99),
                admit,
                session: None,
                permit: None,
                ask: None,
            })
            .unwrap();
        let _requests = if closed {
            drop(requests);
            None
        } else {
            Some(requests)
        };
        let (out, _results) = mpsc::channel(4);
        let (stop, shutdown) = Shutdown::new();
        let (handle, task) = spawn(
            config(),
            Arc::new(Fake(Arc::new(FakeState::default()))),
            PoolIo {
                discoveries,
                peer_finders: vec![finder],
                out,
                funnel: Arc::new(FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            vec![],
        );
        disc.send(found(0, 1, vec![])).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while handle.stats().lookup_unaccepted.load(Ordering::Relaxed) == 0 {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            handle.stats().finder_closed.load(Ordering::Relaxed),
            u64::from(closed)
        );
        assert_eq!(
            handle.stats().finder_full.load(Ordering::Relaxed),
            u64::from(!closed)
        );
        assert_eq!(handle.stats().lookup_unaccepted.load(Ordering::Relaxed), 1);
        assert_eq!(handle.stats().lookups.load(Ordering::Relaxed), 0);
        assert_eq!(handle.snapshot().await.unwrap()[0].attempts, 0);
        stop.send(true).unwrap();
        assert_eq!(task.await.unwrap()[0].attempts, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn eviction_diagnostics_distinguish_unserved_and_fetch_work() {
    for fetched in [false, true] {
        let h = Harness::start(
            PoolConfig {
                max_pending: 1,
                paused: !fetched,
                ..config()
            },
            &[],
            vec![],
        );
        h.script(peer(1, 1), 1, Err(FailureKind::Refused));
        if fetched {
            h.send(found(0, 1, vec![peer(1, 1)]));
            tokio::time::timeout(Duration::from_secs(10), async {
                while h
                    .handle
                    .stats()
                    .failures
                    .iter()
                    .all(|n| n.load(Ordering::Relaxed) == 0)
                {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        } else {
            h.send(found(0, 1, vec![]));
        }
        h.send(found(0, 2, vec![]));
        tokio::time::timeout(Duration::from_secs(10), async {
            while h.handle.stats().lost[Loss::Evicted as usize].load(Ordering::Relaxed) == 0 {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let stages: Vec<_> = h
            .handle
            .stats()
            .evicted_service
            .iter()
            .map(|n| n.load(Ordering::Relaxed))
            .collect();
        assert_eq!(
            stages,
            if fetched {
                vec![0, 0, 0, 1]
            } else {
                vec![1, 0, 0, 0]
            }
        );
        assert_eq!(h.stop().await[0].info_hash, key(2));
    }
}

#[tokio::test(start_paused = true)]
async fn rejected_rediscovery_is_distinct_from_a_retained_entry_retry() {
    for rediscover in [true, false] {
        let (disc, discoveries) = mpsc::channel(16);
        let (finder, mut requests) = mpsc::channel::<lodestar_sources::PeerRequest>(1);
        let (out, _results) = mpsc::channel(16);
        let (stop, shutdown) = Shutdown::new();
        let (handle, task) = spawn(
            PoolConfig {
                max_pending: 2,
                ..config()
            },
            Arc::new(Fake(Arc::new(FakeState::default()))),
            PoolIo {
                discoveries,
                peer_finders: vec![finder],
                out,
                funnel: Arc::new(FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            vec![],
        );
        let arrivals: &[u32] = if rediscover { &[1, 2, 3, 1] } else { &[1, 1] };
        for (index, &id) in arrivals.iter().enumerate() {
            if rediscover || index == 0 {
                disc.send(found(0, id, vec![])).await.unwrap();
            }
            // In the retained case paused time advances to the existing retry
            // timer. No second discovery is sent, so this is an actual retry.
            let request = tokio::time::timeout(Duration::from_secs(120), requests.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(request.key, key(id));
            request.admit.send(None).unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                while handle.stats().lookup_unaccepted.load(Ordering::Relaxed) != (index + 1) as u64
                {
                    sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            assert!(
                handle
                    .snapshot()
                    .await
                    .unwrap()
                    .iter()
                    .all(|row| row.attempts == 0)
            );
        }
        assert_eq!(
            handle.stats().retry_unaccepted.load(Ordering::Relaxed),
            u64::from(!rediscover)
        );
        let evictions = if rediscover { 2 } else { 0 };
        assert_eq!(handle.stats().lost_count(Loss::Evicted), evictions);
        assert_eq!(
            handle.stats().evicted_service[0].load(Ordering::Relaxed),
            evictions
        );
        assert_eq!(handle.stats().lookups.load(Ordering::Relaxed), 0);
        assert_eq!(handle.stats().active.load(Ordering::Relaxed), 0);
        stop.send(true).unwrap();
        let saved = task.await.unwrap();
        let expected = if rediscover {
            vec![key(1), key(3)]
        } else {
            vec![key(1)]
        };
        assert_eq!(
            saved.iter().map(|row| row.info_hash).collect::<Vec<_>>(),
            expected
        );
        assert!(requests.recv().await.is_none(), "finder ownership drains");
    }
}

#[tokio::test(start_paused = true)]
async fn churn_evicts_an_accepted_lookup_and_cancels_its_ownership() {
    let (disc, discoveries) = mpsc::channel(16);
    let (finder, mut requests) = mpsc::channel::<lodestar_sources::PeerRequest>(1);
    let (out, _results) = mpsc::channel(16);
    let (stop, shutdown) = Shutdown::new();
    let (handle, task) = spawn(
        PoolConfig {
            max_pending: 2,
            ..config()
        },
        Arc::new(Fake(Arc::new(FakeState::default()))),
        PoolIo {
            discoveries,
            peer_finders: vec![finder],
            out,
            funnel: Arc::new(FunnelCounts::default()),
            shutdown,
        },
        HashMap::new(),
        vec![],
    );
    disc.send(found(0, 1, vec![])).await.unwrap();
    let request = requests.recv().await.unwrap();
    assert_eq!(request.key, key(1));
    let (mut done, rx) = tokio::sync::oneshot::channel();
    request.admit.send(Some(rx)).unwrap();
    // A repeat sighting polls A's admission before mutating the entry. Waiting
    // for its duplicate counter is an explicit acknowledgment-processing fence.
    disc.send(found(0, 1, vec![])).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while handle.stats().duplicates.load(Ordering::Relaxed) != 1 {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    for (index, id) in [2, 3].into_iter().enumerate() {
        disc.send(found(0, id, vec![])).await.unwrap();
        let request = requests.recv().await.unwrap();
        assert_eq!(request.key, key(id));
        request.admit.send(None).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while handle.stats().lookup_unaccepted.load(Ordering::Relaxed) != (index + 1) as u64 {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(10), done.closed())
        .await
        .unwrap();
    assert!(done.send(vec![peer(1, 1)]).is_err());
    assert_eq!(handle.stats().lost_count(Loss::Evicted), 1);
    assert_eq!(handle.stats().evicted_service[1].load(Ordering::Relaxed), 1);
    assert_eq!(handle.stats().evicted_service[0].load(Ordering::Relaxed), 0);
    assert_eq!(handle.stats().retry_unaccepted.load(Ordering::Relaxed), 0);
    assert_eq!(handle.stats().lookups.load(Ordering::Relaxed), 0);
    assert_eq!(handle.stats().active.load(Ordering::Relaxed), 0);
    stop.send(true).unwrap();
    let saved = task.await.unwrap();
    assert_eq!(saved.len(), 2);
    assert!(saved.iter().all(|row| row.attempts == 0));
    assert!(requests.recv().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn admission_rejection_empty_completion_and_cancellation_are_owned() {
    let (disc, discoveries) = mpsc::channel(16);
    let (finder, mut requests) = mpsc::channel::<lodestar_sources::PeerRequest>(1);
    let (out, _results) = mpsc::channel(16);
    let (stop, shutdown) = Shutdown::new();
    let (handle, task) = spawn(
        config(),
        Arc::new(Fake(Arc::new(FakeState::default()))),
        PoolIo {
            discoveries,
            peer_finders: vec![finder],
            out,
            funnel: Arc::new(FunnelCounts::default()),
            shutdown,
        },
        HashMap::new(),
        vec![],
    );
    disc.send(found(0, 55, vec![])).await.unwrap();
    let request = requests.recv().await.unwrap();
    request.admit.send(None).unwrap();
    async fn drained(handle: &PoolHandle) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while handle.stats().lookups.load(Ordering::Relaxed) != 0 {
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
    }
    drained(&handle).await;
    assert_eq!(
        handle.snapshot().await.unwrap()[0].attempts,
        0,
        "rejected work is not attempted"
    );
    assert_eq!(handle.stats().lookup_unaccepted.load(Ordering::Relaxed), 1);
    let request = requests.recv().await.unwrap();
    assert_eq!(handle.stats().retry_unaccepted.load(Ordering::Relaxed), 1);
    let (done, rx) = tokio::sync::oneshot::channel();
    request.admit.send(Some(rx)).unwrap();
    done.send(vec![]).unwrap();
    drained(&handle).await;
    assert_eq!(
        handle.snapshot().await.unwrap()[0].attempts,
        1,
        "empty accepted result counts once"
    );
    let request = requests.recv().await.unwrap();
    let (mut done, rx) = tokio::sync::oneshot::channel();
    request.admit.send(Some(rx)).unwrap();
    // An alternate peer cancels the still-owned lookup.
    disc.send(found(0, 55, vec![peer(1, 1)])).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), done.closed())
        .await
        .unwrap();
    assert!(
        done.send(vec![peer(2, 2)]).is_err(),
        "old completions cannot reach a new generation"
    );
    disc.send(found(0, 56, vec![])).await.unwrap();
    let request = requests.recv().await.unwrap();
    assert_eq!(request.key, key(56));
    let (mut done, rx) = tokio::sync::oneshot::channel();
    request.admit.send(Some(rx)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), done.closed())
        .await
        .unwrap();
    assert_eq!(
        handle
            .snapshot()
            .await
            .unwrap()
            .iter()
            .find(|q| q.info_hash == key(56))
            .unwrap()
            .attempts,
        1
    );
    disc.send(found(0, 57, vec![])).await.unwrap();
    let request = requests.recv().await.unwrap();
    assert_eq!(request.key, key(57));
    let (mut done, rx) = tokio::sync::oneshot::channel();
    request.admit.send(Some(rx)).unwrap();
    stop.send(true).unwrap();
    task.await.unwrap();
    assert!(
        done.is_closed(),
        "shutdown cancels owned completion receivers"
    );
    done.closed().await;
}

#[tokio::test(start_paused = true)]
async fn multiple_finders_share_one_attempt_and_all_cancel_on_timeout() {
    let (disc, discoveries) = mpsc::channel(16);
    let (finder_a, mut requests_a) = mpsc::channel::<lodestar_sources::PeerRequest>(1);
    let (finder_b, mut requests_b) = mpsc::channel::<lodestar_sources::PeerRequest>(1);
    let (out, _results) = mpsc::channel(16);
    let (stop, shutdown) = Shutdown::new();
    let (handle, task) = spawn(
        config(),
        Arc::new(Fake(Arc::new(FakeState::default()))),
        PoolIo {
            discoveries,
            peer_finders: vec![finder_a, finder_b],
            out,
            funnel: Arc::new(FunnelCounts::default()),
            shutdown,
        },
        HashMap::new(),
        vec![],
    );
    disc.send(found(0, 58, vec![])).await.unwrap();
    let a = tokio::time::timeout(Duration::from_secs(10), requests_a.recv())
        .await
        .unwrap()
        .unwrap();
    let b = tokio::time::timeout(Duration::from_secs(10), requests_b.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((a.key, b.key), (key(58), key(58)));
    let (mut done_a, rx_a) = tokio::sync::oneshot::channel();
    let (mut done_b, rx_b) = tokio::sync::oneshot::channel();
    a.admit.send(Some(rx_a)).unwrap();
    b.admit.send(Some(rx_b)).unwrap();
    // Persistence snapshots deliberately exclude the in-progress attempt.
    // Its single charge becomes visible once both finder receivers time out.
    assert_eq!(handle.snapshot().await.unwrap()[0].attempts, 0);
    assert_eq!(handle.stats().lookups.load(Ordering::Relaxed), 1);
    tokio::time::timeout(Duration::from_secs(30), async {
        done_a.closed().await;
        done_b.closed().await;
    })
    .await
    .unwrap();
    assert_eq!(handle.stats().lookups.load(Ordering::Relaxed), 0);
    assert_eq!(handle.snapshot().await.unwrap()[0].attempts, 1);
    assert!(done_a.send(vec![peer(1, 1)]).is_err());
    assert!(done_b.send(vec![peer(2, 2)]).is_err());
    stop.send(true).unwrap();
    let queued = task.await.unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].attempts, 1);
}

#[tokio::test(start_paused = true)]
async fn fetches_with_the_next_peer_and_records_the_funnel() {
    let mut h = Harness::start(config(), &[], vec![]);
    h.script(peer(1, 1), 100, Err(FailureKind::Refused));
    h.send(found(0, 1, vec![peer(1, 1), peer(2, 1)]));
    h.send(found(3, 1, vec![])); // a second source reports it too
    let got = h.out.recv().await.unwrap();
    assert_eq!(got.key, key(1));
    assert_eq!(got.source, src(0));
    assert_eq!(got.sources, 0b1001);
    assert_eq!((got.cohort, got.discovered_at), (COHORT, T0));
    assert_eq!(h.handle.stats().failure_count(FailureKind::Refused), 1);
    for stage in [Stage::Harvested, Stage::PeerFound, Stage::Fetched] {
        assert_eq!(h.funnel.get(COHORT, src(0), stage, None), 1, "{stage:?}");
    }
    assert!(h.drain_lookups().is_empty(), "had peers, no lookup needed");
    // A rediscovery right after the fetch isn't fetched again.
    h.send(found(0, 1, vec![peer(9, 9)]));
    sleep(Duration::from_secs(5)).await;
    assert_eq!(h.fake.started.lock().unwrap().len(), 2);
    assert_eq!(h.handle.stats().duplicates.load(Ordering::Relaxed), 2);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn looks_up_peers_with_backoff_then_gives_up() {
    let mut h = Harness::start(config(), &[], vec![]);
    let start = Instant::now();
    h.send(found(0, 7, vec![]));
    let mut asks = Vec::new();
    // Lookups at 0, 10+60 and 80+240 seconds; given up at 330.
    for _ in 0..3 {
        assert_eq!(h.lookups.recv().await, Some(key(7)));
        asks.push(start.elapsed().as_secs());
    }
    assert_eq!(asks, vec![0, 70, 320]);
    sleep(Duration::from_secs(11)).await;
    assert_eq!(
        h.funnel
            .get(COHORT, src(0), Stage::Lost, Some(Loss::NoPeers)),
        1
    );
    assert_eq!(h.handle.stats().lost_count(Loss::NoPeers), 1);
    assert!(h.stop().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn lookup_peers_resume_the_fetch_and_the_last_failure_is_the_loss() {
    let mut h = Harness::start(config(), &[], vec![]);
    h.script(peer(1, 1), 50, Err(FailureKind::TimedOut));
    h.script(peer(2, 1), 50, Err(FailureKind::Refused));
    h.send(found(0, 1, vec![]));
    h.send(found(0, 2, vec![]));
    assert_eq!(h.lookups.recv().await, Some(key(1)));
    assert_eq!(h.lookups.recv().await, Some(key(2)));
    // The DHT answers: key 1 has a good peer, key 2 only a bad one.
    h.send(found(0, 1, vec![peer(3, 1)]));
    h.send(found(0, 2, vec![peer(1, 1)]));
    assert_eq!(h.out.recv().await.unwrap().key, key(1));
    // Key 2 fails, looks again, gets another bad peer, and so on.
    for bad in [peer(2, 1)] {
        assert_eq!(h.lookups.recv().await, Some(key(2)));
        h.send(found(0, 2, vec![bad]));
    }
    assert_eq!(h.lookups.recv().await, Some(key(2)));
    sleep(Duration::from_secs(20)).await;
    // Three lookups used; the last attempt failed with Refused.
    assert_eq!(
        h.funnel
            .get(COHORT, src(0), Stage::Lost, Some(Loss::Refused)),
        1
    );
    assert_eq!(h.funnel.total(Stage::PeerFound, None), 2);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn sockets_are_shared_by_weight() {
    let cfg = PoolConfig {
        max_sockets: 1,
        ..config()
    };
    let h = Harness::start(cfg, &[(0, 1), (1, 3)], vec![]);
    for n in 0..40 {
        h.send(found(0, n, vec![peer(1, n as u16)]));
        h.send(found(1, 1000 + n, vec![peer(2, n as u16)]));
    }
    sleep(Duration::from_millis(20_500)).await;
    let started = h.fake.started.lock().unwrap().clone();
    let order: String = started
        .iter()
        .take(20)
        .map(|(k, _)| {
            if k.0[..4] < 1000u32.to_be_bytes()[..] {
                'L'
            } else {
                'H'
            }
        })
        .collect();
    assert_eq!(order, "LHHH".repeat(5));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn interest_jumps_the_queue() {
    let cfg = PoolConfig {
        max_sockets: 1,
        ..config()
    };
    let h = Harness::start(cfg, &[], vec![]);
    for n in 0..10 {
        h.send(found(0, n, vec![peer(1, n as u16)]));
    }
    sleep(Duration::from_millis(500)).await;
    assert!(h.handle.interest(key(9)).await);
    assert!(!h.handle.interest(key(99)).await);
    let mut user = found(0, 50, vec![peer(5, 5)]);
    user.found.interest = true;
    h.send(user);
    sleep(Duration::from_millis(2_600)).await;
    let started: Vec<InfoHash> = h.fake.started.lock().unwrap().iter().map(|s| s.0).collect();
    assert_eq!(&started[..4], &[key(0), key(9), key(50), key(1)]);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn caps_sockets_and_connections_per_ip() {
    let cfg = PoolConfig {
        max_sockets: 5,
        per_ip: 2,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    for n in 0..20 {
        h.send(found(0, n, vec![peer(1, 1), peer(1, 2), peer(2, 1)]));
    }
    for _ in 0..20 {
        h.out.recv().await.unwrap();
    }
    // Two IPs at two connections each: the IP cap binds before the socket cap.
    assert_eq!(h.fake.max_active.load(Ordering::SeqCst), 4);
    assert_eq!(h.fake.max_per_ip.load(Ordering::SeqCst), 2);
    h.stop().await;
}

/// Longer than anything in a test takes.
const PATIENT: Duration = Duration::from_secs(600);

/// `n`'s dict as [`serve`] gives it.
fn dict_of(n: u32) -> Outside {
    Outside::Fetched(key(n).0.to_vec())
}

/// Starts [`PoolHandle::fetch_outside`] in a task of its own.
fn outside(h: &Harness, n: u32, peer: SocketAddr, wait: Duration) -> JoinHandle<Outside> {
    let handle = h.handle.clone();
    tokio::spawn(async move { handle.fetch_outside(peer, key(n), wait).await })
}

fn keys_started(h: &Harness) -> Vec<InfoHash> {
    let started = h.fake.started.lock().unwrap();
    started.iter().map(|(k, _)| *k).collect()
}

/// With one socket and a full queue, a fetch from outside gets the next
/// one freed, and the crawl goes on after it: never two at once.
#[tokio::test(start_paused = true)]
async fn an_outside_fetch_gets_the_next_freed_socket() {
    let cfg = PoolConfig {
        max_sockets: 1,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    for n in 0..20u8 {
        h.send(found(0, u32::from(n), vec![peer(n + 1, 1)]));
    }
    until("the first fetch", || keys_started(&h).len() == 1).await;
    for n in [100, 101] {
        let got = outside(&h, n, peer(200, 1), PATIENT);
        assert_eq!(got.await.unwrap(), dict_of(n));
    }
    for _ in 0..20 {
        h.out.recv().await.unwrap();
    }
    let order = keys_started(&h);
    assert_eq!(order[1], key(100), "{order:?}");
    // One of the crawl's own between the two: the second asked after the
    // first was done.
    assert!(order[2] == key(101) || order[3] == key(101), "{order:?}");
    assert_eq!(h.fake.max_active.load(Ordering::SeqCst), 1);
    h.stop().await;
}

/// With one socket, however many fetches from outside wait, the crawl's
/// keys go between them; with no key of the crawl's ready, they don't wait.
#[tokio::test(start_paused = true)]
async fn one_socket_is_shared_in_turns() {
    let cfg = PoolConfig {
        max_sockets: 1,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    for n in 0..4u8 {
        h.send(found(0, u32::from(n), vec![peer(n + 1, 1)]));
    }
    until("the first fetch", || keys_started(&h).len() == 1).await;
    let mut waiting = Vec::new();
    for n in 100..106u32 {
        waiting.push(outside(&h, n, peer(n as u8, 1), PATIENT));
        h.handle.queued().await;
    }
    for (n, got) in (100..).zip(waiting) {
        assert_eq!(got.await.unwrap(), dict_of(n));
    }
    for _ in 0..4 {
        h.out.recv().await.unwrap();
    }
    let crawls: Vec<bool> = keys_started(&h)
        .iter()
        .map(|k| (0..4).any(|n| *k == key(n)))
        .collect();
    let turns = [
        true, false, true, false, true, false, true, false, false, false,
    ];
    assert_eq!(crawls, turns);
    assert_eq!(h.fake.max_active.load(Ordering::SeqCst), 1);
    h.stop().await;
}

/// The one socket goes to a fetch from outside while the crawl can't use
/// its turn: its results aren't read, so it starts nothing.
#[tokio::test(start_paused = true)]
async fn an_outside_fetch_has_the_socket_a_waiting_crawl_leaves() {
    let cfg = PoolConfig {
        max_sockets: 1,
        ..config()
    };
    // Room for one result: the crawl waits with the second.
    let mut h = Harness::with_parts(cfg, &[], vec![], Arc::default(), 1, true);
    for n in 0..4u8 {
        h.send(found(0, u32::from(n), vec![peer(n + 1, 1)]));
    }
    until("the crawl's last start", || keys_started(&h).len() == 2).await;
    sleep(Duration::from_secs(60)).await;
    assert_eq!(keys_started(&h).len(), 2, "the crawl waits");
    let waiting: Vec<_> = (100..104u32)
        .map(|n| outside(&h, n, peer(n as u8, 1), Duration::from_secs(30)))
        .collect();
    for (n, got) in (100..).zip(waiting) {
        assert_eq!(got.await.unwrap(), dict_of(n));
    }
    for _ in 0..4 {
        h.out.recv().await.unwrap();
    }
    h.stop().await;
}

/// With more sockets there are no turns: whoever waits gets the next one
/// freed, however many of the crawl's keys are ready.
#[tokio::test(start_paused = true)]
async fn more_sockets_arent_shared_in_turns() {
    for max_sockets in [2, 4] {
        let cfg = PoolConfig {
            max_sockets,
            ..config()
        };
        let mut h = Harness::start(cfg, &[], vec![]);
        // Every one that may be lent is.
        let waiting: Vec<_> = (100..108u32)
            .map(|n| outside(&h, n, peer(n as u8, 1), PATIENT))
            .collect();
        let lent = || h.handle.stats().outside.load(Ordering::Relaxed);
        until("half are lent", || lent() == max_sockets as u64 / 2).await;
        // The crawl's would each hold a socket long past the test's wait.
        for n in 0..8u8 {
            h.script(peer(n + 1, 1), 600_000, Ok(()));
            h.send(found(0, u32::from(n), vec![peer(n + 1, 1)]));
        }
        let start = Instant::now();
        for (n, got) in (100..).zip(waiting) {
            assert_eq!(got.await.unwrap(), dict_of(n));
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{max_sockets}");
        for _ in 0..8 {
            h.out.recv().await.unwrap();
        }
        h.stop().await;
    }
}

/// However a fetch from outside ends, its connection goes back: the one
/// socket then fetches the crawl's next key.
#[tokio::test(start_paused = true)]
async fn an_outside_fetch_always_gives_its_socket_back() {
    let cfg = PoolConfig {
        max_sockets: 1,
        per_ip: 1,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(3, 1), 1_000, Err(FailureKind::TimedOut));
    h.fake.panics.lock().unwrap().push(peer(4, 1));
    let out = |h: &Harness| h.handle.stats().outside.load(Ordering::Relaxed);
    for (way, at) in [
        ("fetched", 2),
        ("failed", 3),
        ("panicked", 4),
        ("cancelled", 5),
        ("cancelled while waiting", 6),
    ] {
        let n = 100 + u32::from(at);
        if way == "cancelled while waiting" {
            h.script(peer(7, 1), 60_000, Ok(()));
            h.send(found(0, 50, vec![peer(7, 1)]));
            until("the socket taken", || keys_started(&h).contains(&key(50))).await;
        }
        let task = outside(&h, n, peer(at, 1), PATIENT);
        match way {
            "fetched" => assert_eq!(task.await.unwrap(), dict_of(n)),
            "failed" => {
                assert_eq!(task.await.unwrap(), Outside::Failed(FailureKind::TimedOut));
            }
            "panicked" => assert!(task.await.unwrap_err().is_panic()),
            "cancelled" => {
                until("its dial", || keys_started(&h).contains(&key(n))).await;
                assert_eq!(out(&h), 1);
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            }
            _ => {
                h.handle.queued().await;
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
                assert_eq!(h.out.recv().await.unwrap().key, key(50));
                assert!(!keys_started(&h).contains(&key(n)), "never dialled");
            }
        }
        let own = u32::from(at);
        h.send(found(0, own, vec![peer(at, 2)]));
        assert_eq!(h.out.recv().await.unwrap().key, key(own), "after {way}");
        until("none lent", || out(&h) == 0).await;
    }
    // One under way at the stop doesn't hold it up.
    h.script(peer(8, 1), 3_600_000, Ok(()));
    let task = outside(&h, 200, peer(8, 1), PATIENT);
    until("its dial", || keys_started(&h).contains(&key(200))).await;
    let handle = h.handle.clone();
    h.stop().await;
    task.abort();
    let after = handle.fetch_outside(peer(9, 1), key(201), PATIENT).await;
    assert_eq!(after, Outside::NotNow, "a stopped pool lends none");
}

/// A fetch from outside counts at its address like the crawl's own, waits
/// there without holding up another address, and never dials one that
/// isn't this install's.
#[tokio::test(start_paused = true)]
async fn an_outside_fetch_keeps_to_the_address_caps() {
    let mut h = Harness::start(config(), &[], vec![]);
    set_cap(&h, Some(ByIp::new(&[(1, 1), (3, 0)]))).await;
    h.script(peer(1, 1), 30_000, Ok(()));
    h.send(found(0, 1, vec![peer(1, 1)]));
    until("the address taken", || keys_started(&h) == [key(1)]).await;
    let waits = outside(&h, 100, peer(1, 2), PATIENT);
    let passes = outside(&h, 101, peer(2, 1), PATIENT);
    assert_eq!(passes.await.unwrap(), dict_of(101));
    let never = outside(&h, 102, peer(3, 1), PATIENT);
    assert_eq!(never.await.unwrap(), Outside::NotAllowed);
    let short = outside(&h, 103, peer(1, 4), Duration::from_secs(1));
    assert_eq!(short.await.unwrap(), Outside::AtCap);
    assert!(!keys_started(&h).contains(&key(100)));
    // The crawl's own next key at that address comes after it.
    h.send(found(0, 2, vec![peer(1, 3)]));
    assert_eq!(waits.await.unwrap(), dict_of(100));
    for n in [1, 2] {
        assert_eq!(h.out.recv().await.unwrap().key, key(n));
    }
    let order = keys_started(&h);
    assert_eq!(order, [key(1), key(101), key(100), key(2)]);
    assert_eq!(h.fake.max_per_ip.load(Ordering::SeqCst), 1);
    h.stop().await;
}

/// At most half of the sockets are lent at once, and the crawl has the
/// rest; one that waited for that is no address's doing.
#[tokio::test(start_paused = true)]
async fn at_most_half_the_sockets_are_lent() {
    let cfg = PoolConfig {
        max_sockets: 4,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    let lent: Vec<_> = (0..2u8)
        .map(|n| {
            h.script(peer(100 + n, 1), 60_000, Ok(()));
            outside(&h, 100 + u32::from(n), peer(100 + n, 1), PATIENT)
        })
        .collect();
    until("both dialled", || keys_started(&h).len() == 2).await;
    let third = outside(&h, 102, peer(102, 1), Duration::from_secs(5));
    assert_eq!(third.await.unwrap(), Outside::NotNow);
    h.send(found(0, 1, vec![peer(1, 1)]));
    assert_eq!(h.out.recv().await.unwrap().key, key(1));
    for (n, task) in lent.into_iter().enumerate() {
        assert_eq!(task.await.unwrap(), dict_of(100 + n as u32));
    }
    let next = outside(&h, 103, peer(103, 1), Duration::from_secs(5));
    assert_eq!(next.await.unwrap(), dict_of(103));
    h.stop().await;
}

/// Paused, the pool dials nobody for anyone, whoever waited since before
/// it included, and says it was; no socket in time is no socket.
#[tokio::test(start_paused = true)]
async fn a_paused_pool_dials_nothing_for_an_outside_fetch() {
    let cfg = PoolConfig {
        max_sockets: 1,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 30_000, Ok(()));
    h.send(found(0, 1, vec![peer(1, 1)]));
    until("the socket taken", || keys_started(&h) == [key(1)]).await;
    let late = outside(&h, 100, peer(2, 1), Duration::from_secs(5));
    assert_eq!(late.await.unwrap(), Outside::NotNow);
    let waiting = outside(&h, 101, peer(2, 1), PATIENT);
    h.handle.queued().await;
    assert_eq!(h.handle.pauses(), (false, 0));
    let paused_at = tokio::time::Instant::now();
    h.handle.set_paused(true).await;
    assert_eq!(waiting.await.unwrap(), Outside::NotNow);
    assert!(paused_at.elapsed() < PATIENT / 2, "told at the pause");
    assert_eq!(h.handle.pauses(), (true, 1));
    assert_eq!(h.out.recv().await.unwrap().key, key(1));
    let paused = outside(&h, 102, peer(2, 1), PATIENT);
    assert_eq!(paused.await.unwrap(), Outside::NotNow);
    assert_eq!(keys_started(&h), [key(1)], "nothing else dialled");
    h.handle.set_paused(false).await;
    let again = outside(&h, 103, peer(2, 1), PATIENT);
    assert_eq!(again.await.unwrap(), dict_of(103));
    assert_eq!(h.handle.pauses(), (false, 2));
    h.stop().await;
}

/// A per-peer-IP policy (WK-10e): each listed IP's cap, 2 for the rest.
struct ByIp(Mutex<HashMap<IpAddr, usize>>);

impl ByIp {
    fn new(caps: &[(u8, usize)]) -> Arc<ByIp> {
        Arc::new(ByIp(Mutex::new(
            caps.iter().map(|&(ip, n)| (peer(ip, 0).ip(), n)).collect(),
        )))
    }
}

impl PeerIpCap for ByIp {
    fn connections_to(&self, ip: IpAddr) -> usize {
        self.0.lock().unwrap().get(&ip).copied().unwrap_or(2)
    }
}

/// Sets the pool's policy and waits until the pool has taken it (its
/// commands are handled in order).
async fn set_cap(h: &Harness, cap: Option<Arc<dyn PeerIpCap>>) {
    h.handle.set_ip_cap(cap).await;
    h.handle.queued().await;
}

/// WK-10e: a peer IP the policy gives 0 (another same-IP member's bucket)
/// is never dialled; one it gives 1 gets at most one connection; a key
/// whose only peers are in another bucket asks for more peers instead.
#[tokio::test(start_paused = true)]
async fn a_peer_ip_outside_our_share_is_never_dialled() {
    let mut h = Harness::start(config(), &[], vec![]);
    set_cap(&h, Some(ByIp::new(&[(1, 0), (2, 1)]))).await;
    for n in 0..6 {
        h.send(found(0, n, vec![peer(1, 1), peer(1, 2), peer(2, 1)]));
    }
    h.send(found(0, 99, vec![peer(1, 3)]));
    for _ in 0..6 {
        h.out.recv().await.unwrap();
    }
    // At once, not after a back-off: its peer was never queued.
    until_within("a lookup for the key with no peer of ours", 10, || {
        h.drain_lookups().contains(&key(99))
    })
    .await;
    let started = h.fake.started.lock().unwrap().clone();
    assert!(
        started.iter().all(|(_, p)| p.ip() == peer(2, 0).ip()),
        "{started:?}"
    );
    assert_eq!(h.fake.max_per_ip.load(Ordering::SeqCst), 1);
    h.stop().await;
}

/// WK-10e: a single install's policy (2 for every IP) is today's `per_ip`.
#[tokio::test(start_paused = true)]
async fn a_single_installs_policy_dials_as_today() {
    let cfg = PoolConfig {
        max_sockets: 5,
        per_ip: 2,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    set_cap(&h, Some(ByIp::new(&[]))).await;
    for n in 0..20 {
        h.send(found(0, n, vec![peer(1, 1), peer(1, 2), peer(2, 1)]));
    }
    for _ in 0..20 {
        h.out.recv().await.unwrap();
    }
    assert_eq!(h.fake.max_active.load(Ordering::SeqCst), 4);
    assert_eq!(h.fake.max_per_ip.load(Ordering::SeqCst), 2);
    h.stop().await;
}

/// WK-10e: a policy change applies to the next dial. Fetches already out
/// to an IP that's no longer ours finish; peers on it that were already
/// queued are skipped from then on, and a key left with none asks again.
#[tokio::test(start_paused = true)]
async fn a_lowered_cap_stops_new_dials_and_lets_open_ones_finish() {
    let cfg = PoolConfig {
        max_sockets: 8,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 5_000, Ok(()));
    h.script(peer(1, 2), 5_000, Ok(()));
    // Two fetches out to IP 1, which then fills its cap of 2.
    h.send(found(0, 1, vec![peer(1, 1)]));
    h.send(found(0, 2, vec![peer(1, 2)]));
    until("two fetches out", || {
        h.fake.active.load(Ordering::SeqCst) == 2
    })
    .await;
    // Queued behind them: keys whose peers are on IP 1, one with IP 2 too.
    h.send(found(0, 3, vec![peer(1, 3), peer(2, 3)]));
    h.send(found(0, 4, vec![peer(1, 4)]));
    until("key 3 dialled on IP 2", || {
        h.fake
            .started
            .lock()
            .unwrap()
            .iter()
            .any(|(k, _)| *k == key(3))
    })
    .await;
    set_cap(&h, Some(ByIp::new(&[(1, 0)]))).await;
    // The open fetches finish and are sent on.
    let mut done = Vec::new();
    for _ in 0..3 {
        done.push(h.out.recv().await.unwrap().key);
    }
    done.sort_by_key(|k| k.0);
    assert_eq!(done, vec![key(1), key(2), key(3)]);
    // Key 4's queued peer on IP 1 is skipped: it asks for peers instead.
    until("a lookup for key 4", || h.drain_lookups().contains(&key(4))).await;
    let started = h.fake.started.lock().unwrap().clone();
    let on_ip1: Vec<InfoHash> = started
        .iter()
        .filter(|(_, p)| p.ip() == peer(1, 0).ip())
        .map(|(k, _)| *k)
        .collect();
    assert_eq!(on_ip1, vec![key(1), key(2)], "{started:?}");
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn private_keys_never_reach_peer_finders() {
    let mut h = Harness::start(config(), &[], vec![]);
    let mut private = found(5, 1, vec![]);
    private.found.private_source = true;
    h.send(private.clone());
    h.send(Discovery {
        found: Found {
            key: key(2),
            ..private.found.clone()
        },
        ..private.clone()
    });
    sleep(Duration::from_secs(15)).await;
    assert!(h.drain_lookups().is_empty());
    // A public sighting makes key 2 public: its next lookup goes out.
    h.send(found(0, 2, vec![]));
    sleep(Duration::from_secs(60)).await;
    assert_eq!(h.drain_lookups(), vec![key(2)]);
    // Private keys wait for their own source without fictitious attempts.
    sleep(Duration::from_secs(400)).await;
    assert!(h.drain_lookups().iter().all(|k| *k != key(1)));
    assert_eq!(
        h.funnel
            .get(COHORT, src(5), Stage::Lost, Some(Loss::NoPeers)),
        1
    );
    let remaining = h.stop().await;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].info_hash, key(1));
    assert_eq!(remaining[0].attempts, 0);
}

#[tokio::test(start_paused = true)]
async fn a_full_queue_evicts_the_oldest_idle_key() {
    let cfg = PoolConfig {
        max_pending: 3,
        ..config()
    };
    let h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 60_000, Ok(()));
    h.send(found(0, 1, vec![peer(1, 1)])); // has peers: kept
    h.send(found(0, 2, vec![]));
    h.send(found(0, 3, vec![]));
    h.send(found(0, 4, vec![]));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(
        h.funnel
            .get(COHORT, src(0), Stage::Lost, Some(Loss::Evicted)),
        1
    );
    let left: Vec<InfoHash> = h.stop().await.iter().map(|q| q.info_hash).collect();
    assert_eq!(left, vec![key(1), key(3), key(4)]);
}

/// One address has peers in a bounded number of keys at once. Past that, a
/// key goes without its peer there, however often it is found with it, and
/// is looked up like any other, so it gives way to newer keys when the
/// queue is full.
#[tokio::test(start_paused = true)]
async fn one_address_has_peers_in_a_bounded_number_of_keys() {
    // A small queue, so the test can fill it: the limit is its share.
    let queue = 2048;
    let (max, _) = address_caps(queue);
    assert!((2..MAX_VOUCHED_PER_IP).contains(&max), "a scaled limit");
    let max = max as u32;
    let extra = queue as u32 - max;
    let cfg = PoolConfig {
        max_pending: queue,
        max_lookups: 4096,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    // The address never finishes a fetch while the test runs.
    for port in 1..=4u16 {
        h.script(peer(1, port), 3_600_000, Ok(()));
    }
    let at = |n: u32| vec![peer(1, 1 + (n % 4) as u16)];
    for n in 1..=max {
        h.send(found(0, n, at(n)));
    }
    // Past the limit: found with the peer twice, or first with none and
    // then with it.
    for n in max + 1..=max + extra {
        h.send(found(0, n, if n % 2 == 0 { vec![] } else { at(n) }));
        h.send(found(0, n, at(n)));
    }
    sleep(Duration::from_millis(10)).await;
    // The keys past the limit, and only they, went to a lookup.
    let mut looked = h.drain_lookups();
    looked.sort();
    looked.dedup();
    let want: Vec<InfoHash> = (max + 1..=max + extra).map(key).collect();
    assert_eq!(looked, want);
    // The queue is full. Nearly all new keys still get in: the ones looked
    // up make room, and none of the address's first keys is touched.
    let new = extra;
    for n in 0..new {
        h.send(found(0, 900_000 + n, vec![]));
    }
    sleep(Duration::from_millis(10)).await;
    // No fetch was started for a key past the limit.
    let past: Vec<InfoHash> = h
        .fake
        .started
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.0)
        .filter(|k| want.contains(k))
        .collect();
    assert!(past.is_empty(), "{past:?}");
    let left: Vec<InfoHash> = h.stop().await.iter().map(|q| q.info_hash).collect();
    for n in 1..=max {
        assert!(left.contains(&key(n)), "key {n} kept");
    }
    let admitted = (0..new)
        .filter(|n| left.contains(&key(900_000 + n)))
        .count();
    assert!(
        admitted >= new as usize - 5,
        "{admitted} of {new} new keys admitted"
    );
}

/// One network (an IPv4 /24, an IPv6 /48) has peers in a bounded number of
/// keys at once too, however many addresses inside it they are spread
/// over; another network has its own share.
#[tokio::test(start_paused = true)]
async fn one_network_has_peers_in_a_bounded_number_of_keys() {
    let queue = 12_800;
    let (per_address, max) = address_caps(queue);
    assert!(per_address < max && max < 200, "{per_address} {max}");
    let extra = 20;
    let v4 = |net: u8, host: u16| {
        let net = [[192, 0, 2], [198, 51, 100]][net as usize];
        SocketAddr::from(([net[0], net[1], net[2], host as u8], 6881))
    };
    let v6 = |net: u8, host: u16| {
        SocketAddr::from(([0x2001, 0xdb8, u16::from(net), host, 0, 0, 0, 1], 6881))
    };
    type At = dyn Fn(u8, u16) -> SocketAddr;
    let families: [(&str, &At); 2] = [("a /24", &v4), ("a /48", &v6)];
    for (i, (what, at)) in families.into_iter().enumerate() {
        let cfg = PoolConfig {
            max_pending: queue,
            max_lookups: 4096,
            ..config()
        };
        let mut h = Harness::start(cfg, &[], vec![]);
        let base = i as u32 * 100_000;
        // One key at each of many addresses inside one network.
        for n in 1..=(max + extra) as u32 {
            let peer = at(0, n as u16);
            h.script(peer, 3_600_000, Ok(()));
            h.send(found(0, base + n, vec![peer]));
        }
        sleep(Duration::from_millis(10)).await;
        let mut looked = h.drain_lookups();
        looked.sort();
        let want: Vec<InfoHash> = (max as u32 + 1..=(max + extra) as u32)
            .map(|n| key(base + n))
            .collect();
        assert_eq!(looked, want, "{what}: the keys past its limit");
        // Another network is not full.
        let other = at(1, 1);
        h.script(other, 3_600_000, Ok(()));
        h.send(found(0, base + 90_000, vec![other]));
        sleep(Duration::from_millis(10)).await;
        assert!(h.drain_lookups().is_empty(), "{what}: another has room");
        h.stop().await;
    }
}

/// A fetched key gives its place back, and a key counts at each address
/// its peers are at.
#[tokio::test(start_paused = true)]
async fn a_finished_key_gives_its_place_back() {
    let max = MAX_VOUCHED_PER_IP as u32;
    let cfg = PoolConfig {
        max_lookups: 4096,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 1, Ok(()));
    for ip in 2..=4 {
        h.script(peer(ip, 1), 3_600_000, Ok(()));
    }
    for round in 0..3u32 {
        for n in 1..=max {
            h.send(found(0, round * 10_000 + n, vec![peer(1, 1)]));
        }
        // Every one is fetched before the next round arrives.
        let mut fetched = 0;
        while fetched < max {
            tokio::time::timeout(Duration::from_secs(600), h.out.recv())
                .await
                .expect("fetched in time")
                .expect("a fetched key");
            fetched += 1;
        }
    }
    assert!(h.drain_lookups().is_empty(), "none was past the limit");
    // Peers at two addresses take a place at each.
    for n in 1..=max {
        h.send(found(0, 500_000 + n, vec![peer(2, 1), peer(3, 1)]));
    }
    // One more keeps the peer it has at an address with room, and needs
    // no lookup; one with a peer at a full address alone is looked up.
    h.send(found(0, 600_001, vec![peer(2, 1), peer(4, 1)]));
    h.send(found(0, 600_002, vec![peer(3, 1)]));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(h.drain_lookups(), vec![key(600_002)]);
    h.stop().await;
}

/// A key that is lost gives its place back too.
#[tokio::test(start_paused = true)]
async fn a_lost_key_gives_its_place_back() {
    let max = MAX_VOUCHED_PER_IP as u32;
    let cfg = PoolConfig {
        max_lookups: 4096,
        max_attempts: 1,
        ..config()
    };
    let h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 1, Err(FailureKind::Refused));
    for round in 0..2u32 {
        for n in 1..=max {
            h.send(found(0, round * 10_000 + n, vec![peer(1, 1)]));
        }
        // Every one is lost before the next round arrives.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
        while h.causes.lost.lock().unwrap().len() < ((round + 1) * max) as usize {
            assert!(tokio::time::Instant::now() < deadline, "round {round}");
            sleep(Duration::from_millis(5)).await;
        }
        // Each had its peer: none went without it to a lookup first.
        let started = h.fake.started.lock().unwrap().len();
        assert_eq!(started, ((round + 1) * max) as usize);
    }
    h.stop().await;
}

/// A private source's peers are the user's own: never counted. Once a
/// public source finds the key too, the peers it has count like any other.
#[tokio::test(start_paused = true)]
async fn a_private_keys_peers_count_once_it_is_public() {
    let max = MAX_VOUCHED_PER_IP as u32;
    let cfg = PoolConfig {
        max_lookups: 4096,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 3_600_000, Ok(()));
    for n in 1..=max + 10 {
        let mut d = found(0, n, vec![peer(1, 1)]);
        d.found.private_source = true;
        h.send(d);
    }
    // They took none of the address's places: a public key still has one.
    h.send(found(0, 700_001, vec![peer(1, 1)]));
    sleep(Duration::from_millis(10)).await;
    assert!(h.drain_lookups().is_empty());
    // A public source finds them too. They keep their peers, which count
    // from here: the address is full for the next public key.
    for n in 1..=max + 10 {
        h.send(found(0, n, vec![]));
    }
    h.send(found(0, 700_002, vec![peer(1, 1)]));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(h.drain_lookups(), vec![key(700_002)]);
    h.stop().await;
}

/// A key that turns private gives its places back, and takes them again
/// when a public source next finds it.
#[tokio::test(start_paused = true)]
async fn a_key_that_turns_private_gives_its_places_back() {
    let max = MAX_VOUCHED_PER_IP as u32;
    let cfg = PoolConfig {
        max_lookups: 4096,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 3_600_000, Ok(()));
    // Found by a public source with the peer, and by a private one.
    for n in 1..=max {
        h.send(found(1, n, vec![peer(1, 1)]));
        let mut private = found(2, n, vec![]);
        private.found.private_source = true;
        h.send(private);
    }
    sleep(Duration::from_millis(10)).await;
    assert!(h.drain_lookups().is_empty());
    // The public source goes: the keys are private, and the address has
    // room for a public key again.
    assert_eq!(h.handle.drop_source(src(1)).await, 0);
    h.send(found(3, 800_001, vec![peer(1, 1)]));
    sleep(Duration::from_millis(10)).await;
    assert!(h.drain_lookups().is_empty());
    // A public sighting of each: they count again, and the address is
    // full for the next key.
    for n in 1..=max {
        h.send(found(3, n, vec![]));
    }
    h.send(found(3, 800_002, vec![peer(1, 1)]));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(h.drain_lookups(), vec![key(800_002)]);
    h.stop().await;
}

/// A key whose peers the policy no longer lets this install dial gives
/// their places back with them.
#[tokio::test(start_paused = true)]
async fn dropped_peers_give_their_places_back() {
    let max = MAX_VOUCHED_PER_IP as u32;
    let cfg = PoolConfig {
        max_lookups: 4096,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 5_000, Ok(()));
    h.script(peer(1, 2), 3_600_000, Ok(()));
    for n in 1..=max {
        h.send(found(0, n, vec![peer(1, 1)]));
    }
    until("two fetches out", || {
        h.fake.active.load(Ordering::SeqCst) == 2
    })
    .await;
    // The address is no longer ours to dial: once the two open fetches
    // finish, every key still waiting drops its peer and asks for others.
    set_cap(&h, Some(ByIp::new(&[(1, 0)]))).await;
    let mut asked = 0;
    // (After the retry back-off, which is why this waits longer.)
    until_within("the waiting keys ask for peers", 600, || {
        asked += h.drain_lookups().len();
        asked >= max as usize - 2
    })
    .await;
    // Ours again: new keys keep their peers there, more of them than the
    // two finished fetches alone made room for.
    set_cap(&h, None).await;
    let new: Vec<InfoHash> = (0..10).map(|n| key(800_010 + n)).collect();
    for n in 0..10 {
        h.send(found(0, 800_010 + n, vec![peer(1, 2)]));
    }
    sleep(Duration::from_millis(10)).await;
    let looked = h.drain_lookups();
    assert!(new.iter().all(|k| !looked.contains(k)), "{looked:?}");
    h.stop().await;
}

/// The keys fetches were started for at `peer`, in the order they started.
fn started_at(h: &Harness, peer: SocketAddr) -> Vec<InfoHash> {
    let started = h.fake.started.lock().unwrap();
    started
        .iter()
        .filter(|s| s.1 == peer)
        .map(|s| s.0)
        .collect()
}

/// The keys lost so far, with the loss.
fn lost(h: &Harness) -> Vec<(InfoHash, Loss)> {
    let lost = h.causes.lost.lock().unwrap();
    lost.iter().map(|l| (l.0, l.1)).collect()
}

/// A small queue, so a test can fill an address: 4 keys an address, and
/// 32 waiting at one.
fn small_queue() -> PoolConfig {
    let queue = 2048;
    assert_eq!(address_caps(queue).0, 4);
    assert_eq!(wait_caps(queue), (32, 512));
    PoolConfig {
        max_pending: queue,
        max_lookups: 4096,
        ..config()
    }
}

/// A peer that has been tried holds no place: keys whose fetch from an
/// address failed, and which wait in back-off, don't keep another key's
/// peer there out.
#[tokio::test(start_paused = true)]
async fn a_peer_that_was_tried_holds_no_place() {
    let mut h = Harness::start(small_queue(), &[], vec![]);
    h.script(peer(1, 1), 1, Err(FailureKind::Refused));
    h.script(peer(1, 2), 1, Ok(()));
    for n in 1..=4 {
        h.send(found(0, n, vec![peer(1, 1)]));
    }
    until("each has tried its peer", || {
        h.fake.started.lock().unwrap().len() == 4 && h.fake.active.load(Ordering::SeqCst) == 0
    })
    .await;
    // All four are still in the pool, backing off.
    assert_eq!(h.handle.snapshot().await.unwrap().len(), 4);
    assert!(lost(&h).is_empty());
    // Four more keep their peer at the address, and are fetched from it
    // with no lookup.
    for n in 11..=14 {
        h.send(found(0, n, vec![peer(1, 2)]));
    }
    for _ in 0..4 {
        let got = tokio::time::timeout(Duration::from_secs(10), h.out.recv()).await;
        assert!(got.expect("fetched in time").is_some());
    }
    let looked = h.drain_lookups();
    assert!((11..=14).all(|n| !looked.contains(&key(n))), "{looked:?}");
    h.stop().await;
}

/// Keys found with a peer at a full address wait for a place there, and
/// are fetched in the order they came as places free, ahead of everything
/// that came after them, however often the keys ahead of them fail. A
/// waiting key that uses up its lookups meanwhile is not given up while
/// the address keeps giving places.
#[tokio::test(start_paused = true)]
async fn a_key_waiting_for_a_full_address_is_fetched_in_its_turn() {
    // One lookup a key, so every waiting key runs out of them (after
    // 10 s) long before its turn.
    let cfg = PoolConfig {
        max_attempts: 1,
        ..small_queue()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    // Fetches from the first port fail, slowly; from the second, they work.
    h.script(peer(1, 1), 50_000, Err(FailureKind::Refused));
    h.script(peer(1, 2), 1, Ok(()));
    // The address's places are taken by keys whose fetches will fail.
    for n in 1..=4 {
        h.send(found(0, n, vec![peer(1, 1)]));
    }
    // Ten keys whose only peer is at that address, then twenty more that
    // will fail.
    let waiting: Vec<InfoHash> = (101..=110).map(key).collect();
    for n in 101..=110 {
        h.send(found(0, n, vec![peer(1, 2)]));
    }
    for n in 201..=220 {
        h.send(found(0, n, vec![peer(1, 1)]));
    }
    let mut fetched = Vec::new();
    while fetched.len() < waiting.len() {
        let got = tokio::time::timeout(Duration::from_secs(600), h.out.recv()).await;
        fetched.push(got.expect("fetched in time").expect("a fetched key").key);
    }
    // In the order they came.
    assert_eq!(fetched, waiting);
    assert_eq!(started_at(&h, peer(1, 2)), waiting);
    // Only the four keys ahead of them were tried before the last of
    // them: none that came after took a place first.
    let started: Vec<InfoHash> = h.fake.started.lock().unwrap().iter().map(|s| s.0).collect();
    let last = started.iter().rposition(|k| waiting.contains(k)).unwrap();
    let mut before_them = started[..last].to_vec();
    before_them.retain(|k| !waiting.contains(k));
    assert_eq!(before_them, (1..=4).map(key).collect::<Vec<_>>());
    // Each had used its one lookup, and none was given up.
    let looked = h.drain_lookups();
    assert!(waiting.iter().all(|k| looked.contains(k)), "{looked:?}");
    let lost = lost(&h);
    assert!(waiting.iter().all(|k| lost.iter().all(|l| l.0 != *k)));
    // The rest get their turns after them.
    until_within("the later keys are tried", 3600, || {
        started_at(&h, peer(1, 1)).len() == 24
    })
    .await;
    h.stop().await;
}

/// An address's wait list is bounded: when it is full, the newest key is
/// turned away, does without the peer as before, and the keys already
/// waiting keep their turns.
#[tokio::test(start_paused = true)]
async fn a_full_wait_list_turns_the_newest_away() {
    let mut h = Harness::start(small_queue(), &[], vec![]);
    h.script(peer(1, 1), 5_000, Ok(()));
    h.script(peer(1, 2), 1, Ok(()));
    for n in 1..=4 {
        h.send(found(0, n, vec![peer(1, 1)]));
    }
    // Forty-two keys for a list of thirty-two.
    for n in 101..=142 {
        h.send(found(0, n, vec![peer(1, 2)]));
    }
    let waited: Vec<InfoHash> = (101..=132).map(key).collect();
    let turned_away: Vec<InfoHash> = (133..=142).map(key).collect();
    for _ in 0..36 {
        let got = tokio::time::timeout(Duration::from_secs(600), h.out.recv()).await;
        assert!(got.expect("fetched in time").is_some());
    }
    assert_eq!(started_at(&h, peer(1, 2)), waited);
    // The ten turned away are looked up like any key with no peer, and
    // given up as one when no lookup finds them another.
    until_within("the keys turned away are given up", 3600, || {
        lost(&h).len() == turned_away.len()
    })
    .await;
    let mut lost = lost(&h);
    lost.sort_by_key(|l| l.0);
    let want: Vec<(InfoHash, Loss)> = turned_away.iter().map(|k| (*k, Loss::NoPeers)).collect();
    assert_eq!(lost, want);
    assert_eq!(started_at(&h, peer(1, 2)), waited);
    h.stop().await;
}

/// The wait lists are bounded together too: with a quarter of the queue
/// waiting, a key at one more full address is turned away.
#[tokio::test(start_paused = true)]
async fn the_wait_lists_are_bounded_in_all() {
    let cfg = PoolConfig {
        per_ip: 4,
        ..small_queue()
    };
    let h = Harness::start(cfg, &[], vec![]);
    // Each address in a network of its own (documentation addresses).
    let at = |net: u8, port: u16| {
        SocketAddr::from(([0x2001, 0xdb8, u16::from(net), 0, 0, 0, 0, 1], port))
    };
    // Addresses whose places are held by fetches that don't end while the
    // test runs, each with a full list, up to the bound in all.
    // (The first address's do end, after 5 s, to show its keys wait.)
    for ip in 1..=16u8 {
        h.script(at(ip, 1), if ip == 1 { 5_000 } else { 3_600_000 }, Ok(()));
        for n in 0..36 {
            let port = if n < 4 { 1 } else { 2 };
            h.send(found(0, u32::from(ip) * 1000 + n, vec![at(ip, port)]));
        }
    }
    // One more, whose places come free after 5 s.
    h.script(at(17, 1), 5_000, Ok(()));
    h.script(at(17, 2), 1, Ok(()));
    h.script(at(1, 2), 1, Ok(()));
    for n in 0..9 {
        let port = if n < 4 { 1 } else { 2 };
        h.send(found(0, 17_000 + n, vec![at(17, port)]));
    }
    // The keys at the first address waited, and all have their turns.
    let waited: Vec<InfoHash> = (1004..1036).map(key).collect();
    until("the first address's waiters are fetched", || {
        started_at(&h, at(1, 2)).len() == waited.len()
    })
    .await;
    assert_eq!(started_at(&h, at(1, 2)), waited);
    // At the last address the places came free at the same time, and
    // nobody was waiting for them.
    sleep(Duration::from_secs(1)).await;
    assert_eq!(started_at(&h, at(17, 1)).len(), 4);
    assert!(started_at(&h, at(17, 2)).is_empty());
    // A key found there now has room.
    h.send(found(0, 17_100, vec![at(17, 2)]));
    until("a new key is fetched there", || {
        started_at(&h, at(17, 2)) == [key(17_100)]
    })
    .await;
    h.stop().await;
}

/// A key a user asked for waits ahead of the others, whether it was asked
/// for before it waited or while it did.
#[tokio::test(start_paused = true)]
async fn a_key_a_user_asked_for_waits_at_the_front() {
    let h = Harness::start(small_queue(), &[], vec![]);
    h.script(peer(1, 1), 5_000, Ok(()));
    h.script(peer(1, 2), 1, Ok(()));
    for n in 1..=4 {
        h.send(found(0, n, vec![peer(1, 1)]));
    }
    for n in 101..=104 {
        h.send(found(0, n, vec![peer(1, 2)]));
    }
    let mut asked = found(0, 105, vec![peer(1, 2)]);
    asked.found.interest = true;
    h.send(asked);
    until("all are in", || {
        h.handle.stats().pending.load(Ordering::Relaxed) == 9
    })
    .await;
    assert!(h.handle.interest(key(103)).await);
    until_within("all are fetched", 600, || {
        started_at(&h, peer(1, 2)).len() == 5
    })
    .await;
    assert_eq!(
        started_at(&h, peer(1, 2)),
        [105, 103, 101, 102, 104].map(key)
    );
    h.stop().await;
}

/// A waiting key that is out of lookups is kept only while its address
/// gives places: once a whole back-off passes with none given, it is
/// given up like any key with no peer.
#[tokio::test(start_paused = true)]
async fn a_waiting_key_is_given_up_once_its_address_stops_giving_places() {
    let cfg = PoolConfig {
        max_attempts: 1,
        ..small_queue()
    };
    let h = Harness::start(cfg, &[], vec![]);
    // The address's fetches don't end while the test runs.
    h.script(peer(1, 1), 3_600_000, Ok(()));
    for n in 1..=4 {
        h.send(found(0, n, vec![peer(1, 1)]));
    }
    h.send(found(0, 101, vec![peer(1, 2)]));
    // Its one lookup ends after 10 s. It is kept for one back-off (60 s)
    // more, in which the address gives no place.
    sleep(Duration::from_secs(60)).await;
    assert!(lost(&h).is_empty());
    until("it is given up", || !lost(&h).is_empty()).await;
    assert_eq!(lost(&h), [(key(101), Loss::NoPeers)]);
    assert!(started_at(&h, peer(1, 2)).is_empty());
    h.stop().await;
}

/// A waiting key that turns private has the peers it waited with: a
/// private key's peers are never limited.
#[tokio::test(start_paused = true)]
async fn a_waiting_key_that_turns_private_gets_its_peer() {
    let cfg = PoolConfig {
        per_ip: 8,
        ..small_queue()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 3_600_000, Ok(()));
    h.script(peer(1, 2), 1, Ok(()));
    for n in 1..=4 {
        h.send(found(3, n, vec![peer(1, 1)]));
    }
    h.send(found(1, 101, vec![peer(1, 2)]));
    let mut private = found(2, 101, vec![]);
    private.found.private_source = true;
    h.send(private);
    sleep(Duration::from_secs(1)).await;
    assert!(started_at(&h, peer(1, 2)).is_empty());
    assert_eq!(h.handle.drop_source(src(1)).await, 0);
    let got = tokio::time::timeout(Duration::from_secs(10), h.out.recv()).await;
    assert_eq!(got.expect("fetched in time").expect("a key").key, key(101));
    h.stop().await;
}

/// A waiter that needs a place in a full network too is passed over, and
/// the next that can use the address's place gets it; the one passed over
/// keeps its turn, and has it when the network has room.
#[tokio::test(start_paused = true)]
async fn a_waiter_its_network_has_no_room_for_is_passed_over() {
    let queue = 12_800;
    assert_eq!(address_caps(queue), (25, 100));
    let cfg = PoolConfig {
        max_pending: queue,
        max_lookups: 4096,
        per_ip: 64,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    let at = |host: u8, port: u16| SocketAddr::from(([192, 0, 2, host], port));
    let never = 3_600_000;
    // One address with 25 keys, one of which also has a peer at another
    // address of the network; its fetch from this one fails after 1 s.
    h.script(at(1, 1), 1_000, Err(FailureKind::Refused));
    h.script(at(1, 2), 1, Ok(()));
    h.script(at(1, 3), never, Ok(()));
    h.script(at(2, 9), 30_000, Err(FailureKind::Refused));
    for n in 1..=24 {
        h.send(found(0, n, vec![at(1, 3)]));
    }
    h.send(found(0, 25, vec![at(1, 1), at(2, 9)]));
    // A key with a peer elsewhere in the network, fetching from it.
    h.send(found(0, 102, vec![at(2, 9)]));
    // The rest of the network's hundred places.
    let mut n = 1000;
    for (host, keys) in [(2u8, 23), (3, 25), (4, 25), (5, 1)] {
        h.script(at(host, 3), never, Ok(()));
        for _ in 0..keys {
            n += 1;
            h.send(found(0, n, vec![at(host, 3)]));
        }
    }
    sleep(Duration::from_millis(10)).await;
    assert!(h.drain_lookups().is_empty(), "every key has a place");
    // Two wait at the first address: one with no peer in the network,
    // then the one that has a place in it already.
    h.send(found(0, 101, vec![at(1, 2)]));
    h.send(found(0, 102, vec![at(1, 2)]));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(h.drain_lookups(), [key(101)]);
    // The address's place frees after 1 s, and the network is still full:
    // the second waiter has the peer, and is fetched from it once its
    // other fetch has failed.
    let got = tokio::time::timeout(Duration::from_secs(60), h.out.recv()).await;
    assert_eq!(got.expect("fetched in time").expect("a key").key, key(102));
    // Its places, and the network's, are free now: the first has its turn.
    let got = tokio::time::timeout(Duration::from_secs(60), h.out.recv()).await;
    assert_eq!(got.expect("fetched in time").expect("a key").key, key(101));
    assert_eq!(started_at(&h, at(1, 2)), [102, 101].map(key));
    h.stop().await;
}

/// A place that frees while fetches are being started (here, as keys
/// drop peers the policy no longer lets this install dial) goes to a
/// waiter in the same step, with nothing else to wake the pool.
#[tokio::test(start_paused = true)]
async fn a_place_freed_as_fetches_start_goes_to_a_waiter_at_once() {
    let cfg = PoolConfig {
        max_attempts: 1,
        ..small_queue()
    };
    let h = Harness::start(cfg, &[], vec![]);
    // Two IPs of one address (an IPv6 /64).
    let held: SocketAddr = "[2001:db8::1]:6881".parse().unwrap();
    let free: SocketAddr = "[2001:db8::2]:6881".parse().unwrap();
    h.script(held, 3_600_000, Ok(()));
    h.script(free, 1, Ok(()));
    for n in 1..=4 {
        h.send(found(0, n, vec![held]));
    }
    h.send(found(0, 101, vec![free]));
    // The waiting key's one lookup has ended, and it rests until 70 s:
    // nothing is due in the pool before then.
    sleep(Duration::from_secs(20)).await;
    assert!(lost(&h).is_empty() && started_at(&h, free).is_empty());
    // The first IP is no longer ours to dial: the two keys not yet
    // fetching from it drop it, and their places go to the waiter.
    // (Sent alone: a second command would wake the pool again.)
    let policy = ByIp(Mutex::new(HashMap::from([(held.ip(), 0)])));
    h.handle.set_ip_cap(Some(Arc::new(policy))).await;
    until_within("the waiter is fetched", 10, || {
        started_at(&h, free) == [key(101)]
    })
    .await;
    h.stop().await;
}

/// A key turned away from a full wait list tries again at its next
/// lookup, and waits once the list has room.
#[tokio::test(start_paused = true)]
async fn a_key_turned_away_waits_once_the_list_has_room() {
    let mut h = Harness::start(small_queue(), &[], vec![]);
    // Slow fetches, so the address stays full while its list drains.
    h.script(peer(1, 1), 40_000, Ok(()));
    h.script(peer(1, 2), 40_000, Ok(()));
    for n in 1..=4 {
        h.send(found(0, n, vec![peer(1, 1)]));
    }
    // A full list, and one key more.
    let waited: Vec<InfoHash> = (101..=132).map(key).collect();
    for n in 101..=133 {
        h.send(found(0, n, vec![peer(1, 2)]));
    }
    // Its second lookup comes after its back-off, by when the first
    // places have turned over and the list has room.
    let mut lookups = 0;
    until_within("its second lookup", 600, || {
        lookups += h.drain_lookups().iter().filter(|k| **k == key(133)).count();
        lookups == 2
    })
    .await;
    let mut answer = found(0, 133, vec![peer(1, 2)]);
    answer.reply = true;
    h.send(answer);
    // The address is still full: it waits, behind the others.
    sleep(Duration::from_secs(1)).await;
    assert!(!started_at(&h, peer(1, 2)).contains(&key(133)));
    until_within("all are fetched", 3600, || {
        started_at(&h, peer(1, 2)).len() == 33
    })
    .await;
    let mut order = waited;
    order.push(key(133));
    assert_eq!(started_at(&h, peer(1, 2)), order);
    assert!(lost(&h).is_empty());
    h.stop().await;
}

/// A fetch's result is its own key's: if the key was lost while the fetch
/// ran and has been found again since, the late result changes nothing
/// about the new entry, its peers or its places.
#[tokio::test(start_paused = true)]
async fn a_late_result_leaves_a_key_found_again_alone() {
    // Key 0 fills the budget and stays held; later fetches wait 2 s for
    // a reservation and time out.
    let h = reserving(4, MIB, MIB - 4096, 4, 1, 2_000);
    until("key 0 held", || held(&h) > 0).await;
    let (first, second) = (peer(50, 1), peer(51, 1));
    let started = |h: &Harness, at: SocketAddr| started_at(h, at).contains(&key(500));
    h.send(found(1, 500, vec![first]));
    until("the first fetch starts", || started(&h, first)).await;
    let first_started = Instant::now();
    sleep(Duration::from_millis(60)).await;
    // Its only source goes: the key is lost while the fetch still runs.
    assert_eq!(h.handle.drop_source(src(1)).await, 1);
    // Found again with another peer: a new entry, fetching from it.
    h.send(found(2, 500, vec![second]));
    until("the second fetch starts", || started(&h, second)).await;
    // The first fetch ends, out of time: 100 ms to its reservation and
    // 2 s waiting for it. The second is still waiting for its own. The
    // key keeps its fetch and its place (the counts are compared with the
    // entries at each snapshot).
    tokio::time::sleep_until(first_started + Duration::from_millis(2_130)).await;
    let queue = h.handle.snapshot().await.unwrap();
    assert!(queue.iter().any(|q| q.info_hash == key(500)));
    assert_eq!(h.handle.stats().reserve_timeouts.load(Ordering::Relaxed), 0);
    h.stop().await;
}

/// A pool with no peer finder can't look a key up, so it keeps the peers
/// its keys came with, however many are at one address.
#[tokio::test(start_paused = true)]
async fn a_pool_with_no_finder_keeps_every_peer() {
    let total = MAX_VOUCHED_PER_IP as u32 + 20;
    let mut h = Harness::without_finders(config());
    h.script(peer(1, 1), 1, Ok(()));
    for n in 1..=total {
        h.send(found(0, n, vec![peer(1, 1)]));
    }
    for n in 1..=total {
        tokio::time::timeout(Duration::from_secs(600), h.out.recv())
            .await
            .unwrap_or_else(|_| panic!("key {n} of {total} fetched in time"))
            .expect("a fetched key");
    }
    h.stop().await;
}

/// A peer in network `net` (each its own /24), for tests that count
/// networks.
fn peer_in(net: u8, host: u8) -> SocketAddr {
    SocketAddr::from(([198, 51, net, host], 6881))
}

fn lost_as(h: &Harness, loss: Loss) -> i64 {
    h.funnel.get(COHORT, src(0), Stage::Lost, Some(loss))
}

/// One peer saying the dict is over the size limit is that peer's failure:
/// the key goes on to its next peer.
#[tokio::test(start_paused = true)]
async fn one_peers_word_on_the_size_does_not_end_a_key() {
    let h = Harness::start(config(), &[], vec![]);
    h.script(peer_in(1, 1), 10, Err(FailureKind::Oversize));
    h.script(peer_in(2, 1), 10, Ok(()));
    h.send(found(0, 1, vec![peer_in(1, 1), peer_in(2, 1)]));
    until("the key's fetch from its second peer", || {
        h.funnel.get(COHORT, src(0), Stage::Fetched, None) == 1
    })
    .await;
    assert_eq!(lost_as(&h, Loss::Oversize), 0);
    assert_eq!(h.fake.started.lock().unwrap().len(), 2);
    h.stop().await;
}

/// Peers in three networks saying so end the key, with peers left untried.
#[tokio::test(start_paused = true)]
async fn peers_in_three_networks_agreeing_on_the_size_end_a_key() {
    assert_eq!(OVERSIZE_AGREE, 3);
    let h = Harness::start(config(), &[], vec![]);
    let peers: Vec<SocketAddr> = (1..=4).map(|net| peer_in(net, 1)).collect();
    for p in &peers[..3] {
        h.script(*p, 10, Err(FailureKind::Oversize));
    }
    h.script(peers[3], 10, Ok(()));
    h.send(found(0, 1, peers));
    until("the key's loss", || lost_as(&h, Loss::Oversize) == 1).await;
    assert_eq!(h.fake.started.lock().unwrap().len(), 3);
    assert_eq!(h.funnel.get(COHORT, src(0), Stage::Fetched, None), 0);
    h.stop().await;
}

/// However many peers of one network say so, they count once.
#[tokio::test(start_paused = true)]
async fn one_networks_peers_agreeing_on_the_size_count_once() {
    let h = Harness::start(config(), &[], vec![]);
    let mut peers: Vec<SocketAddr> = (1..=4).map(|host| peer_in(1, host)).collect();
    peers.push(peer_in(2, 1));
    for p in &peers {
        h.script(*p, 10, Err(FailureKind::Oversize));
    }
    peers.push(peer_in(3, 1));
    h.script(peer_in(3, 1), 10, Ok(()));
    h.send(found(0, 1, peers));
    until("the key's fetch from its last peer", || {
        h.funnel.get(COHORT, src(0), Stage::Fetched, None) == 1
    })
    .await;
    assert_eq!(lost_as(&h, Loss::Oversize), 0);
    assert_eq!(h.fake.started.lock().unwrap().len(), 6);
    h.stop().await;
}

/// A key whose peers and attempts run out with the size as its last
/// failure is lost for the size, as before.
#[tokio::test(start_paused = true)]
async fn a_key_out_of_peers_is_lost_for_the_size_its_last_peer_gave() {
    let h = Harness::start(config(), &[], vec![]);
    h.script(peer_in(1, 1), 10, Err(FailureKind::Oversize));
    h.send(found(0, 1, vec![peer_in(1, 1)]));
    until_within("the key's loss", 7200, || lost_as(&h, Loss::Oversize) == 1).await;
    assert_eq!(lost(&h).len(), 1);
    h.stop().await;
}

/// A hash mismatch and a protocol violation are both the funnel's
/// `invalid` loss; only the cause passed with it tells them apart.
#[tokio::test(start_paused = true)]
async fn an_invalid_loss_carries_its_cause() {
    let cfg = PoolConfig {
        max_attempts: 1,
        ..config()
    };
    let h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 10, Err(FailureKind::HashMismatch));
    h.script(peer(2, 1), 10, Err(FailureKind::Invalid));
    h.send(found(0, 1, vec![peer(1, 1)]));
    h.send(found(0, 2, vec![peer(2, 1)]));
    // Each fails, backs off, looks again (no peers) and gives up.
    sleep(Duration::from_secs(600)).await;
    let mut lost = h.causes.lost.lock().unwrap().clone();
    lost.sort_by_key(|l| l.0);
    assert_eq!(
        lost,
        vec![
            (key(1), Loss::Invalid, Some(FailureKind::HashMismatch)),
            (key(2), Loss::Invalid, Some(FailureKind::Invalid)),
        ]
    );
    assert_eq!(
        h.funnel
            .get(COHORT, src(0), Stage::Lost, Some(Loss::Invalid)),
        2
    );
    let stats = h.handle.stats();
    assert_eq!(stats.failure_count(FailureKind::HashMismatch), 1);
    assert_eq!(stats.failure_count(FailureKind::Invalid), 1);
    h.stop().await;
}

/// A key evicted after a hash mismatch was lost to the full queue, not to
/// bad data: its loss carries no cause, so the gate can't count it.
#[tokio::test(start_paused = true)]
async fn an_evicted_key_carries_no_cause() {
    let cfg = PoolConfig {
        max_pending: 1,
        ..config()
    };
    let h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 10, Err(FailureKind::HashMismatch));
    h.send(found(0, 1, vec![peer(1, 1)]));
    // It fails and backs off with attempts left, so it's evictable.
    sleep(Duration::from_secs(1)).await;
    assert_eq!(h.handle.stats().failure_count(FailureKind::HashMismatch), 1);
    h.send(found(0, 2, vec![]));
    sleep(Duration::from_secs(1)).await;
    assert_eq!(
        h.causes.lost.lock().unwrap().clone(),
        vec![(key(1), Loss::Evicted, None)]
    );
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn the_queue_survives_a_restart() {
    let mut h = Harness::start(config(), &[], vec![]);
    let mut wanted = found(2, 2, vec![]);
    wanted.found.interest = true;
    wanted.found.strategy = 4;
    h.send(found(1, 1, vec![]));
    h.send(wanted);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(h.drain_lookups().len(), 2);
    let saved = h.stop().await;
    assert_eq!(saved.len(), 2);
    assert_eq!(
        (
            saved[0].info_hash,
            saved[0].priority,
            saved[0].strategy,
            saved[0].attempts
        ),
        (key(2), 1, 4, 0),
        "interest first; the lookup in progress isn't counted"
    );
    let mut h = Harness::start(config(), &[], saved);
    sleep(Duration::from_secs(1)).await;
    let mut asked = h.drain_lookups();
    asked.sort_by_key(|k| k.0);
    assert_eq!(asked, vec![key(1), key(2)]);
    assert_eq!(
        h.funnel.total(Stage::Harvested, None),
        0,
        "counted before the restart"
    );
    h.send(found(1, 1, vec![peer(1, 1)]));
    let got = h.out.recv().await.unwrap();
    assert_eq!((got.key, got.cohort), (key(1), COHORT));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn late_peer_replies_are_ignored() {
    let mut h = Harness::start(config(), &[], vec![]);
    let mut reply = found(0, 9, vec![peer(1, 1)]);
    reply.reply = true;
    // A reply for a key the pool never held (or already finished).
    h.send(reply.clone());
    sleep(Duration::from_secs(2)).await;
    assert!(h.fake.started.lock().unwrap().is_empty());
    assert_eq!(h.funnel.total(Stage::Harvested, None), 0);
    // While the pool holds the key, the reply's peers are used.
    h.send(found(0, 9, vec![]));
    assert_eq!(h.lookups.recv().await, Some(key(9)));
    h.send(reply);
    assert_eq!(h.out.recv().await.unwrap().key, key(9));
    assert_eq!(h.funnel.total(Stage::Harvested, None), 1);
    h.stop().await;
}

/// A gate that shuts stops the dials at once, before any pause arrives, and
/// loses nothing; once it's open again the pool goes on by itself.
#[tokio::test(start_paused = true)]
async fn a_shut_gate_dials_nothing_and_loses_nothing() {
    let open = Arc::new(AtomicBool::new(false));
    let gate = open.clone();
    let cfg = PoolConfig {
        gate: DialGate(Some(Arc::new(move || gate.load(Ordering::Acquire)))),
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    for round in 0..3u8 {
        open.store(false, Ordering::Release);
        for n in 0..2 {
            let key = u32::from(10 * round + n);
            h.send(found(0, key, vec![peer(n + 1, 1)]));
        }
        sleep(Duration::from_secs(3_600)).await;
        h.send(found(0, 100 + u32::from(round), vec![]));
        sleep(Duration::from_secs(60)).await;
        let before = 2 * usize::from(round);
        assert_eq!(h.fake.started.lock().unwrap().len(), before, "dialled");
        assert!(h.drain_lookups().is_empty(), "looked up");
        open.store(true, Ordering::Release);
        // Nobody says so: it finds out.
        sleep(Duration::from_secs(2)).await;
        // An earlier round's key may be asked for again beside it.
        let asked = h.drain_lookups();
        assert!(asked.contains(&key(100 + u32::from(round))), "{asked:?}");
        for _ in 0..2 {
            h.out.recv().await.unwrap();
        }
    }
    let stats = h.handle.stats();
    let lost: u64 = stats.lost.iter().map(|n| n.load(Ordering::Relaxed)).sum();
    assert_eq!(lost, 0);
    h.stop().await;
}

/// A shut gate is a pause for a fetch from outside too: none is dialled, one
/// that waited since before is told, and it counts in
/// [`PoolHandle::pauses`], beside the crawler's own.
#[tokio::test(start_paused = true)]
async fn a_shut_gate_lends_no_connection() {
    let open = Arc::new(AtomicBool::new(true));
    let gate = open.clone();
    let cfg = PoolConfig {
        gate: DialGate(Some(Arc::new(move || gate.load(Ordering::Acquire)))),
        max_sockets: 1,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 30_000, Ok(()));
    h.send(found(0, 1, vec![peer(1, 1)]));
    until("the socket taken", || keys_started(&h) == [key(1)]).await;
    let waiting = outside(&h, 100, peer(2, 1), PATIENT);
    h.handle.queued().await;
    assert_eq!(h.handle.pauses(), (false, 0));
    open.store(false, Ordering::Release);
    // Something it hears of has it look.
    h.handle.queued().await;
    let start = Instant::now();
    assert_eq!(waiting.await.unwrap(), Outside::NotNow);
    assert!(start.elapsed() < PATIENT / 2, "told at the pause");
    assert_eq!(h.handle.pauses(), (true, 1));
    let late = outside(&h, 101, peer(2, 1), PATIENT);
    assert_eq!(late.await.unwrap(), Outside::NotNow);
    // Paused as well, and resumed: still shut, and one pause in all.
    for paused in [true, false] {
        h.handle.set_paused(paused).await;
        h.handle.queued().await;
        assert_eq!(h.handle.pauses(), (true, 1));
    }
    assert_eq!(h.out.recv().await.unwrap().key, key(1));
    // Nor with a connection free.
    let free = outside(&h, 103, peer(2, 1), PATIENT);
    assert_eq!(free.await.unwrap(), Outside::NotNow);
    assert_eq!(keys_started(&h), [key(1)], "nothing else dialled");
    open.store(true, Ordering::Release);
    until("it finds out", || h.handle.pauses() == (false, 2)).await;
    let again = outside(&h, 102, peer(2, 1), PATIENT);
    assert_eq!(again.await.unwrap(), dict_of(102));
    h.stop().await;
}

/// The crawler's pause: nothing new starts, nothing queued is lost, and
/// resuming picks up where it stopped. A fetch already out finishes.
#[tokio::test(start_paused = true)]
async fn a_paused_pool_starts_nothing_and_loses_nothing() {
    let mut h = Harness::start(config(), &[], vec![]);
    h.script(peer(1, 1), 5_000, Ok(()));
    h.send(found(0, 1, vec![peer(1, 1)]));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(h.fake.started.lock().unwrap().len(), 1);
    h.handle.set_paused(true).await;
    // Pausing twice is the same as once.
    h.handle.set_paused(true).await;
    h.send(found(0, 2, vec![peer(2, 1)]));
    h.send(found(0, 3, vec![]));
    // Far past every lookup wait and back-off: still queued, not lost.
    sleep(Duration::from_secs(3_600)).await;
    assert_eq!(h.fake.started.lock().unwrap().len(), 1, "no new fetch");
    assert!(h.drain_lookups().is_empty(), "no new lookup");
    let first = h.out.recv().await.unwrap();
    assert_eq!(first.key, key(1), "the fetch in flight finished");
    let lost: u64 = h
        .handle
        .stats()
        .lost
        .iter()
        .map(|n| n.load(Ordering::Relaxed))
        .sum();
    assert_eq!(lost, 0);
    assert_eq!(h.handle.stats().pending.load(Ordering::Relaxed), 2);

    h.handle.set_paused(false).await;
    let second = h.out.recv().await.unwrap();
    assert_eq!(second.key, key(2));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(h.drain_lookups(), vec![key(3)], "the held lookup goes out");
    let queue = h.stop().await;
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].attempts, 0, "waiting used no attempt");
}

#[tokio::test(start_paused = true)]
async fn a_pool_can_start_paused() {
    let restore = vec![QueuedKey {
        info_hash: key(9),
        source: src(0),
        cohort: COHORT,
        strategy: 0,
        priority: 0,
        attempts: 0,
        private_source: false,
        held: None,
    }];
    let mut h = Harness::start(
        PoolConfig {
            paused: true,
            ..config()
        },
        &[],
        restore,
    );
    sleep(Duration::from_secs(60)).await;
    assert!(h.drain_lookups().is_empty());
    h.handle.set_paused(false).await;
    sleep(Duration::from_millis(10)).await;
    assert_eq!(h.drain_lookups(), vec![key(9)]);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_stale_timer_cannot_expire_a_rediscovered_keys_lookup() {
    // A's first lifetime leaves its lookup timer behind when B evicts it.
    // A found again is a new entry; the old timer, due first, must not
    // expire the new lifetime's lookup.
    let (disc, discoveries) = mpsc::channel(16);
    let (finder, mut requests) = mpsc::channel::<lodestar_sources::PeerRequest>(4);
    let (out, _results) = mpsc::channel(16);
    let (stop, shutdown) = Shutdown::new();
    let (handle, task) = spawn(
        PoolConfig {
            max_pending: 1,
            ..config()
        },
        Arc::new(Fake(Arc::new(FakeState::default()))),
        PoolIo {
            discoveries,
            peer_finders: vec![finder],
            out,
            funnel: Arc::new(FunnelCounts::default()),
            shutdown,
        },
        HashMap::new(),
        vec![],
    );
    let t0 = Instant::now();
    let mut accept = async |n: u32| {
        let request = requests.recv().await.unwrap();
        assert_eq!(request.key, key(n));
        let (done, rx) = tokio::sync::oneshot::channel::<Vec<SocketAddr>>();
        request.admit.send(Some(rx)).unwrap();
        done
    };
    disc.send(found(0, 1, vec![])).await.unwrap();
    let mut first = accept(1).await;
    disc.send(found(0, 2, vec![])).await.unwrap();
    let mut second = accept(2).await;
    tokio::time::timeout(Duration::from_secs(10), first.closed())
        .await
        .expect("B evicts A");
    sleep(Duration::from_secs(5)).await;
    disc.send(found(0, 1, vec![])).await.unwrap();
    let mut again = accept(1).await;
    tokio::time::timeout(Duration::from_secs(10), second.closed())
        .await
        .expect("A evicts B");
    // Past the first lifetime's `lookup_wait` (10 s from t0).
    tokio::time::sleep_until(t0 + Duration::from_millis(10_500)).await;
    assert!(
        !again.is_closed(),
        "the first lifetime's timer expired the new lookup"
    );
    assert_eq!(handle.stats().lookups.load(Ordering::Relaxed), 1);
    assert_eq!(handle.stats().lookup_unaccepted.load(Ordering::Relaxed), 0);
    // Its own `lookup_wait`, 10 s from t0 + 5 s, still ends it.
    tokio::time::timeout(Duration::from_secs(10), again.closed())
        .await
        .expect("its own timer ends it");
    assert!(Instant::now() >= t0 + Duration::from_secs(15));
    assert_eq!(handle.stats().lost_count(Loss::Evicted), 2);
    stop.send(true).unwrap();
    let saved = task.await.unwrap();
    assert_eq!(saved.len(), 1);
}

/// A purge drops what only its source found, in any state, and keeps what
/// others found too under them (SRC-14b).
#[tokio::test(start_paused = true)]
async fn drop_source_drops_its_own_keys_and_keeps_shared_ones() {
    let mut h = Harness::start(config(), &[], vec![]);
    // Key 1 is fetching, key 2 is looking for peers, key 3 is shared.
    h.script(peer(1, 1), 5_000, Ok(()));
    h.send(found(1, 1, vec![peer(1, 1)]));
    h.send(found(1, 2, vec![]));
    h.send(found(1, 3, vec![]));
    h.send(found(2, 3, vec![]));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(h.fake.started.lock().unwrap().len(), 1);

    assert_eq!(h.handle.drop_source(src(1)).await, 2);
    let queue = h.handle.snapshot().await.unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].info_hash, key(3));
    assert_eq!(queue[0].source, src(2), "the remaining finder takes it");
    // The fetch in flight ends unseen: nothing comes out for key 1.
    sleep(Duration::from_secs(10)).await;
    assert!(h.out.try_recv().is_err());
    // Nothing left of the source's: a second drop finds none.
    assert_eq!(h.handle.drop_source(src(1)).await, 0);
    let queue = h.stop().await;
    assert_eq!(queue.len(), 1);
}

/// A withdraw (X-cluster-reconcile-keys-b: the worker's lease ended
/// elsewhere) forgets each key held and not being fetched, with no loss
/// counted or reported; a key being fetched finishes and comes out as
/// usual (its consumer drops it), and a key the pool doesn't hold is
/// skipped.
#[tokio::test(start_paused = true)]
async fn withdraw_forgets_unfetched_keys_and_lets_a_fetch_finish() {
    let mut h = Harness::start(config(), &[], vec![]);
    // Key 1 is fetching, key 2 is looking for peers.
    h.script(peer(1, 1), 5_000, Ok(()));
    h.script(peer(3, 1), 5_000, Ok(()));
    h.send(found(1, 1, vec![peer(1, 1)]));
    h.send(found(1, 2, vec![]));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(h.fake.started.lock().unwrap().len(), 1);
    let stats = h.handle.stats();
    let lost_before = stats
        .lost
        .iter()
        .map(|l| l.load(Ordering::Relaxed))
        .sum::<u64>();
    let withdrawn = h
        .handle
        .withdraw(vec![key(1), key(2), key(9)], Box::new(|_: &InfoHash| false))
        .await;
    assert_eq!(withdrawn, [key(2)], "key 2 only");
    assert_eq!(stats.withdrawn.load(Ordering::Relaxed), 1);
    let queue = h.handle.snapshot().await.unwrap();
    assert_eq!(
        queue.iter().map(|q| q.info_hash).collect::<Vec<_>>(),
        [key(1)]
    );
    // The fetch under way finishes and comes out.
    let out = tokio::time::timeout(Duration::from_secs(60), h.out.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out.key, key(1));
    // Nothing was lost, and key 2 was never fetched.
    assert!(h.causes.lost.lock().unwrap().is_empty());
    let lost_after = stats
        .lost
        .iter()
        .map(|l| l.load(Ordering::Relaxed))
        .sum::<u64>();
    assert_eq!(lost_after, lost_before);
    assert!(started_at(&h, peer(1, 1)).iter().all(|k| *k == key(1)));
    // A new key after the withdraw is taken as usual.
    h.send(found(1, 3, vec![peer(3, 1)]));
    until("key 3 fetching", || started_at(&h, peer(3, 1)) == [key(3)]).await;
    assert!(
        h.handle
            .withdraw(vec![], Box::new(|_: &InfoHash| false))
            .await
            .is_empty()
    );
    h.stop().await;
}

/// A withdraw forgets a key in each waiting state: ready (its peer's
/// address is busy), waiting for a lookup slot, looking, and backing off
/// after a lookup found nothing. The pool's own checks (`snapshot`) hold
/// after each, no loss is counted, and nothing withdrawn is looked up or
/// fetched later.
#[tokio::test(start_paused = true)]
async fn withdraw_forgets_a_key_in_every_waiting_state() {
    let cfg = PoolConfig {
        per_ip: 1,
        max_lookups: 1,
        ..config()
    };
    let mut h = Harness::start(cfg, &[], vec![]);
    h.script(peer(1, 1), 3_600_000, Ok(()));
    h.send(found(1, 1, vec![peer(1, 1)]));
    h.send(found(1, 2, vec![peer(1, 2)]));
    h.send(found(1, 7, vec![]));
    h.send(found(1, 8, vec![]));
    assert_eq!(h.lookups.recv().await, Some(key(7)));
    sleep(Duration::from_millis(10)).await;
    assert_eq!(started_at(&h, peer(1, 1)), [key(1)]);
    assert!(started_at(&h, peer(1, 2)).is_empty(), "key 2 waits, ready");
    let stats = h.handle.stats();
    let none = || Box::new(|_: &InfoHash| false) as Box<dyn Fn(&InfoHash) -> bool + Send>;
    // Ready and waiting for a lookup slot.
    assert_eq!(
        h.handle.withdraw(vec![key(2), key(8)], none()).await,
        [key(2), key(8)]
    );
    assert_eq!(h.handle.snapshot().await.unwrap().len(), 2, "keys 1 and 7");
    // Key 7's lookup finds nothing: it backs off (no lookup out, still
    // queued).
    sleep(Duration::from_secs(15)).await;
    until("key 7 backing off", || {
        stats.lookups.load(Ordering::Relaxed) == 0
    })
    .await;
    assert!(
        h.handle
            .snapshot()
            .await
            .unwrap()
            .iter()
            .any(|q| q.info_hash == key(7))
    );
    // Kept: the caller holds it again.
    let kept = Box::new(|k: &InfoHash| *k == key(7)) as Box<dyn Fn(&InfoHash) -> bool + Send>;
    assert!(h.handle.withdraw(vec![key(7)], kept).await.is_empty());
    assert_eq!(h.handle.withdraw(vec![key(7)], none()).await, [key(7)]);
    let left: Vec<InfoHash> = h
        .handle
        .snapshot()
        .await
        .unwrap()
        .iter()
        .map(|q| q.info_hash)
        .collect();
    assert_eq!(left, [key(1)]);
    assert_eq!(stats.withdrawn.load(Ordering::Relaxed), 3);
    // Nothing withdrawn is looked up or fetched later, and nothing lost.
    sleep(Duration::from_secs(600)).await;
    assert!(h.drain_lookups().is_empty());
    assert!(started_at(&h, peer(1, 2)).is_empty());
    assert!(h.causes.lost.lock().unwrap().is_empty());
    h.stop().await;
}

/// Results fetched but still waiting for an output slot are dropped by
/// their source like any of its keys, and shared ones pass to the rest.
#[tokio::test(start_paused = true)]
async fn drop_source_drops_its_results_waiting_for_the_consumer() {
    let fake = Arc::new(FakeState::default());
    let mut h = Harness::with_output(config(), &[], vec![], fake, 1);
    // Key 1 fills the channel; keys 2 (source 1 only) and 3 (shared) wait.
    h.script(peer(1, 1), 100, Ok(()));
    h.script(peer(2, 1), 1_000, Ok(()));
    h.script(peer(3, 1), 1_000, Ok(()));
    h.send(found(1, 1, vec![peer(1, 1)]));
    h.send(found(1, 2, vec![peer(2, 1)]));
    h.send(found(1, 3, vec![peer(3, 1)]));
    h.send(found(2, 3, vec![]));
    let stats = h.handle.stats();
    until("all three fetched", || {
        stats.fetched.load(Ordering::Relaxed) == 3 && stats.active.load(Ordering::Relaxed) == 0
    })
    .await;
    assert_eq!(h.handle.drop_source(src(1)).await, 1);
    assert_eq!(
        h.causes.lost.lock().unwrap()[..],
        [(key(2), Loss::Evicted, None)]
    );
    let first = h.out.recv().await.unwrap();
    assert_eq!(first.key, key(1));
    let shared = tokio::time::timeout(Duration::from_secs(60), h.out.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shared.key, key(3));
    assert_eq!(shared.source, src(2), "the remaining finder takes it");
    assert_eq!(shared.sources, 1 << 2);
    assert!(shared.private_source);
    sleep(Duration::from_secs(10)).await;
    assert!(h.out.try_recv().is_err(), "nothing for key 2");
    h.stop().await;
}

/// A key the dropped source saw publicly and another saw privately is
/// private from then on: whether it was public came from both (SRC-14b).
#[tokio::test(start_paused = true)]
async fn drop_source_leaves_a_shared_key_private() {
    let h = Harness::start(config(), &[], vec![]);
    h.send(found(1, 9, vec![]));
    let mut private = found(2, 9, vec![]);
    private.found.private_source = true;
    h.send(private);
    sleep(Duration::from_millis(10)).await;
    assert!(
        !h.handle.snapshot().await.unwrap()[0].private_source,
        "public: one public sighting"
    );
    assert_eq!(h.handle.drop_source(src(1)).await, 0);
    let queue = h.handle.snapshot().await.unwrap();
    assert_eq!(queue[0].source, src(2));
    assert!(
        queue[0].private_source,
        "the public sighting went with its source"
    );
    // A live public sighting makes it public again.
    h.send(found(2, 9, vec![]));
    sleep(Duration::from_millis(10)).await;
    assert!(!h.handle.snapshot().await.unwrap()[0].private_source);
    h.stop().await;
}

// X-fetch-pool-bytes: the byte budget on finished fetches.

const MIB: usize = 1 << 20;

/// What one served dict of `len` bytes weighs in the pool's budget.
fn weight(len: usize) -> u64 {
    lodestar_sources::pool::weigh(&Fetched {
        info: vec![0; len],
        v2: false,
        encrypted: true,
        pex: Vec::new(),
        client: None,
    })
}

/// Polls `done` on the paused clock until it holds, for at most 60 s.
async fn until(what: &str, done: impl FnMut() -> bool) {
    until_within(what, 60, done).await;
}

/// [`until`], for at most `secs` seconds of the paused clock.
async fn until_within(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(Duration::from_millis(10)).await;
    }
}

/// Starts a pool whose fetches all serve `len`-byte dicts after 1 s,
/// each key with a peer of its own, and queues `keys` keys.
fn budgeted(sockets: usize, budget: usize, len: usize, capacity: usize, keys: u32) -> Harness {
    let fake = Arc::new(FakeState::default());
    fake.info_len.store(len, Ordering::SeqCst);
    let h = Harness::with_output(
        PoolConfig {
            max_sockets: sockets,
            max_held_bytes: budget,
            ..config()
        },
        &[],
        vec![],
        fake,
        capacity,
    );
    for n in 0..keys {
        h.send(found(0, n, vec![peer(n as u8 + 1, 6881)]));
    }
    h
}

fn started(h: &Harness) -> usize {
    h.fake.started.lock().unwrap().len()
}

fn held(h: &Harness) -> u64 {
    h.handle.stats().held_bytes.load(Ordering::Relaxed)
}

/// A stalled consumer: the pool fills its budget, stops starting fetches
/// and stays there; the held bytes never pass the budget by more than the
/// fetches in flight when it filled. Once the consumer moves, every key
/// arrives exactly once.
#[tokio::test(start_paused = true)]
async fn a_stalled_consumer_pauses_fetching_within_the_budget() {
    const SOCKETS: usize = 8;
    const KEYS: u32 = 64;
    let budget = 4 * MIB;
    let w = weight(MIB);
    let bound = budget as u64 + SOCKETS as u64 * w;
    let mut h = budgeted(SOCKETS, budget, MIB, 16, KEYS);

    until("the budget to stop fetching", || {
        h.handle.stats().held_full.load(Ordering::Relaxed) > 0
            && h.handle.stats().active.load(Ordering::Relaxed) == 0
    })
    .await;
    let paused_at = started(&h);
    assert!(held(&h) >= budget as u64, "{} held", held(&h));
    assert!(held(&h) <= bound, "{} held, bound {bound}", held(&h));
    // Time passes with the consumer stalled: nothing more starts.
    sleep(Duration::from_secs(120)).await;
    assert_eq!(started(&h), paused_at, "fetching paused");
    assert!(paused_at < KEYS as usize, "{paused_at} fetches");
    assert!(held(&h) <= bound, "{} held, bound {bound}", held(&h));
    assert!(h.causes.lost.lock().unwrap().is_empty(), "nothing lost");

    // The consumer moves: every key arrives once, within the bound.
    let mut seen = std::collections::HashSet::new();
    while seen.len() < KEYS as usize {
        let got = tokio::time::timeout(Duration::from_secs(60), h.out.recv())
            .await
            .expect("the next result")
            .expect("the pool is running");
        assert!(seen.insert(got.key), "{:?} twice", got.key);
        assert!(held(&h) <= bound, "{} held, bound {bound}", held(&h));
    }
    assert_eq!(started(&h), KEYS as usize, "each key fetched once");
    assert!(h.causes.lost.lock().unwrap().is_empty(), "nothing lost");
    h.stop().await;
}

/// A dict larger than the whole budget is delivered, not lost, and passes
/// alone: nothing else starts while it's held.
#[tokio::test(start_paused = true)]
async fn a_dict_over_the_budget_passes_alone() {
    let mut h = budgeted(1, MIB, 4 * MIB, 1, 3);
    until("the first dict to be held", || held(&h) >= weight(4 * MIB)).await;
    sleep(Duration::from_secs(120)).await;
    assert_eq!(started(&h), 1, "nothing else starts");
    let mut seen = std::collections::HashSet::new();
    while seen.len() < 3 {
        let got = tokio::time::timeout(Duration::from_secs(60), h.out.recv())
            .await
            .expect("the next result")
            .expect("the pool is running");
        assert_eq!(got.fetched.info.len(), 4 * MIB);
        assert!(seen.insert(got.key), "once each");
    }
    assert!(h.causes.lost.lock().unwrap().is_empty(), "nothing lost");
    h.stop().await;
}

/// Shutdown with the budget full: what was fetched is drained to the
/// consumer, and every other key is saved with the queue or reported lost;
/// each key exactly once.
#[tokio::test(start_paused = true)]
async fn shutdown_with_the_budget_full_drains_or_saves_every_key() {
    const KEYS: u32 = 64;
    let h = budgeted(8, 4 * MIB, MIB, 2, KEYS);
    until("the budget to stop fetching", || {
        h.handle.stats().held_full.load(Ordering::Relaxed) > 0
            && h.handle.stats().active.load(Ordering::Relaxed) == 0
    })
    .await;
    let fetched = started(&h);
    let Harness {
        mut out,
        stop,
        task,
        causes,
        ..
    } = h;
    stop.send(true).unwrap();
    // The consumer runs until the pool ends, as the pipeline's does.
    let consumer = tokio::spawn(async move {
        let mut got = Vec::new();
        while let Some(r) = out.recv().await {
            got.push(r.key);
        }
        got
    });
    let queue = tokio::time::timeout(Duration::from_secs(60), task)
        .await
        .expect("the pool stops")
        .unwrap();
    let got = consumer.await.unwrap();
    assert_eq!(got.len(), fetched, "every fetched dict delivered");
    let lost: Vec<InfoHash> = causes.lost.lock().unwrap().iter().map(|l| l.0).collect();
    let mut all: Vec<InfoHash> = got
        .iter()
        .copied()
        .chain(queue.iter().map(|q| q.info_hash))
        .chain(lost)
        .collect();
    all.sort_by_key(|k| k.0);
    let mut want: Vec<InfoHash> = (0..KEYS).map(key).collect();
    want.sort_by_key(|k| k.0);
    assert_eq!(all, want, "each key delivered, saved or lost, once");
}

/// Shutdown with no consumer left: what the pool fetched and couldn't
/// hand over goes back into the saved queue instead of vanishing.
#[tokio::test(start_paused = true)]
async fn shutdown_without_a_consumer_saves_what_it_fetched() {
    const KEYS: u32 = 16;
    let h = budgeted(4, 64 * MIB, 20, 1, KEYS);
    // One result fills the channel; the rest of the first round waits.
    until("a round to finish", || {
        started(&h) >= 4 && h.handle.stats().active.load(Ordering::Relaxed) == 0
    })
    .await;
    let Harness {
        out,
        stop,
        task,
        causes,
        ..
    } = h;
    // The receiver takes the one in the channel with it.
    drop(out);
    stop.send(true).unwrap();
    let queue = tokio::time::timeout(Duration::from_secs(60), task)
        .await
        .expect("the pool stops")
        .unwrap();
    assert!(causes.lost.lock().unwrap().is_empty());
    assert_eq!(
        queue.len(),
        KEYS as usize - 1,
        "all but the one handed over"
    );
    let keys: std::collections::HashSet<_> = queue.iter().map(|q| q.info_hash.0).collect();
    assert_eq!(keys.len(), queue.len(), "once each");
}

/// Shutdown with fetches still running and results waiting for the
/// consumer: the running fetches are saved with their attempts unchanged,
/// the waiting results are delivered, and each key appears once.
#[tokio::test(start_paused = true)]
async fn shutdown_saves_running_fetches_and_delivers_waiting_results() {
    let h = budgeted(4, 64 * MIB, 20, 1, 4);
    // Keys 0 and 1 finish (one fills the channel, one waits); 2 and 3 run on.
    h.script(peer(1, 6881), 500, Ok(()));
    h.script(peer(2, 6881), 500, Ok(()));
    h.script(peer(3, 6881), 100_000, Ok(()));
    h.script(peer(4, 6881), 100_000, Ok(()));
    let stats = h.handle.stats();
    until("two results", || {
        stats.fetched.load(Ordering::Relaxed) == 2 && stats.active.load(Ordering::Relaxed) == 2
    })
    .await;
    // A periodic save meanwhile holds the waiting result too.
    let saved: Vec<InfoHash> = h
        .handle
        .snapshot()
        .await
        .unwrap()
        .iter()
        .map(|q| q.info_hash)
        .collect();
    assert_eq!(saved.len(), 3, "two running, one waiting: {saved:?}");
    let before: HashMap<InfoHash, u16> = h
        .handle
        .snapshot()
        .await
        .unwrap()
        .iter()
        .map(|q| (q.info_hash, q.attempts))
        .collect();
    let Harness {
        mut out,
        stop,
        task,
        causes,
        handle,
        ..
    } = h;
    stop.send(true).unwrap();
    let consumer = tokio::spawn(async move {
        let mut got = Vec::new();
        while let Some(r) = out.recv().await {
            got.push(r.key);
        }
        got
    });
    let queue = tokio::time::timeout(Duration::from_secs(60), task)
        .await
        .expect("the pool stops")
        .unwrap();
    let mut got = consumer.await.unwrap();
    got.sort_by_key(|k| k.0);
    assert_eq!(got, vec![key(0), key(1)], "both results delivered");
    let mut saved: Vec<(InfoHash, u16)> = queue.iter().map(|q| (q.info_hash, q.attempts)).collect();
    saved.sort_by_key(|(k, _)| k.0);
    assert_eq!(
        saved,
        vec![(key(2), before[&key(2)]), (key(3), before[&key(3)])],
        "the running fetches saved, attempts unchanged"
    );
    assert!(causes.lost.lock().unwrap().is_empty(), "nothing lost");
    for kind in [FailureKind::Invalid, FailureKind::TimedOut] {
        assert_eq!(
            handle.stats().failure_count(kind),
            0,
            "a cancel isn't a failure"
        );
    }
}

/// The held-bytes gauge falls as the consumer takes results, even while
/// others still wait for a slot.
#[tokio::test(start_paused = true)]
async fn held_bytes_fall_as_the_consumer_takes_results() {
    let mut h = budgeted(4, 64 * MIB, MIB, 1, 4);
    let w = weight(MIB);
    let stats = h.handle.stats();
    until("four results held", || {
        stats.fetched.load(Ordering::Relaxed) == 4 && held(&h) == 4 * w
    })
    .await;
    for left in (0..4u64).rev() {
        tokio::time::timeout(Duration::from_secs(60), h.out.recv())
            .await
            .unwrap()
            .unwrap();
        until("the gauge to follow", || held(&h) == left * w).await;
    }
    h.stop().await;
}

// X-fetch-meta-reserve: fetches reserve their result's bytes before they
// download them.

fn reserved(h: &Harness) -> u64 {
    h.handle.stats().reserved_bytes.load(Ordering::Relaxed)
}

/// Like [`budgeted`], with fetches that reserve their dict's bytes 100 ms
/// in, waiting at most `deadline_ms` (0: for ever).
fn reserving(
    sockets: usize,
    budget: usize,
    len: usize,
    capacity: usize,
    keys: u32,
    deadline_ms: u64,
) -> Harness {
    let fake = Arc::new(FakeState::default());
    fake.info_len.store(len, Ordering::SeqCst);
    fake.reserving.store(true, Ordering::SeqCst);
    fake.reserve_deadline_ms
        .store(deadline_ms, Ordering::SeqCst);
    let h = Harness::with_output(
        PoolConfig {
            max_sockets: sockets,
            max_held_bytes: budget,
            ..config()
        },
        &[],
        vec![],
        fake,
        capacity,
    );
    for n in 0..keys {
        h.send(found(0, n, vec![peer(n as u8 + 1, 6881)]));
    }
    h
}

/// Many fetches with large dicts against a small budget: they wait for
/// room instead of downloading, so what's reserved and held together never
/// passes the budget, even with the consumer stalled. While a reservation
/// waits, the pool starts nothing more. Once the consumer moves, every key
/// arrives once, and no peer was charged for waiting.
#[tokio::test(start_paused = true)]
async fn reservations_keep_held_and_reserved_bytes_within_the_budget() {
    const SOCKETS: usize = 16;
    const KEYS: u32 = 48;
    let budget = 4 * MIB;
    let w = weight(MIB);
    let mut h = reserving(SOCKETS, budget, MIB, 16, KEYS, 0);
    let within = |h: &Harness| {
        let (held, reserved) = (held(h), reserved(h));
        assert!(
            held + reserved <= budget as u64,
            "{held} held + {reserved} reserved over {budget}"
        );
        assert!(
            h.fake.max_reserved.load(Ordering::SeqCst) <= budget as u64,
            "downloads reserved too much at once"
        );
    };

    until("the budget to stop fetching", || {
        within(&h);
        h.handle.stats().held_full.load(Ordering::Relaxed) > 0
            && h.fake.reserved.load(Ordering::SeqCst) == 0
            && held(&h) > 0
    })
    .await;
    // Only what fits is held: the old bound let every socket's dict in.
    assert!(held(&h) <= budget as u64, "{} held", held(&h));
    assert_eq!(held(&h), held(&h) / w * w, "whole dicts");
    let paused_at = started(&h);
    assert!(paused_at <= SOCKETS, "{paused_at} started");
    // Waiting reservations hold their sockets, and nothing else starts.
    sleep(Duration::from_secs(120)).await;
    within(&h);
    assert_eq!(started(&h), paused_at, "fetching paused");
    assert!(h.handle.stats().active.load(Ordering::Relaxed) > 0);

    let mut seen = std::collections::HashSet::new();
    while seen.len() < KEYS as usize {
        let got = tokio::time::timeout(Duration::from_secs(60), h.out.recv())
            .await
            .expect("the next result")
            .expect("the pool is running");
        assert!(seen.insert(got.key), "{:?} twice", got.key);
        within(&h);
    }
    assert_eq!(started(&h), KEYS as usize, "each key fetched once");
    assert!(h.causes.lost.lock().unwrap().is_empty(), "nothing lost");
    let stats = h.handle.stats();
    assert_eq!(stats.reserve_timeouts.load(Ordering::Relaxed), 0);
    until("the reservations released", || reserved(&h) == 0).await;
    h.stop().await;
}

/// A fetch whose deadline runs out while it waits for a reservation frees
/// its place in the queue and holds nothing. Its peer isn't charged: the
/// key is fetched from the same peer later, and nothing counts as failed.
#[tokio::test(start_paused = true)]
async fn a_reservation_that_waits_out_its_deadline_is_freed_and_retried() {
    const KEYS: u32 = 4;
    let budget = 2 * MIB;
    // Two fit; the other two wait 2 s, then time out, while the consumer
    // is stalled.
    let mut h = reserving(4, budget, MIB - 4096, 4, KEYS, 2_000);
    let stats = h.handle.stats();
    until("a reservation to time out", || {
        stats.reserve_timeouts.load(Ordering::Relaxed) >= 2
    })
    .await;
    assert!(held(&h) + reserved(&h) <= budget as u64);
    for kind in [FailureKind::TimedOut, FailureKind::Invalid] {
        assert_eq!(stats.failure_count(kind), 0, "not the peer's failure");
    }
    let mut seen = std::collections::HashSet::new();
    while seen.len() < KEYS as usize {
        // A key whose only peer waited out backs off `retry_backoff`
        // (60 s here) before it's retried.
        let got = tokio::time::timeout(Duration::from_secs(300), h.out.recv())
            .await
            .expect("the next result")
            .expect("the pool is running");
        assert!(seen.insert(got.key), "{:?} twice", got.key);
    }
    assert!(h.causes.lost.lock().unwrap().is_empty(), "nothing lost");
    assert!(h.drain_lookups().is_empty(), "no lookup: no attempt used");
    // Retried with the same peer each time, as it was never charged.
    let started = h.fake.started.lock().unwrap().clone();
    for (k, p) in &started {
        let n = u32::from_be_bytes(k.0[..4].try_into().unwrap());
        assert_eq!(*p, peer(n as u8 + 1, 6881));
    }
    assert!(started.len() > KEYS as usize, "some were started again");
    until("the reservations released", || reserved(&h) == 0).await;
    h.stop().await;
}

/// The reservation gate: a waiting reservation stops new fetches, and a
/// dict larger than the whole budget reserves alone once nothing else is
/// reserved or held.
#[tokio::test(start_paused = true)]
async fn a_reservation_over_the_budget_waits_for_the_budget_to_empty() {
    let mut h = reserving(4, MIB, 2 * MIB, 4, 3, 0);
    until("one dict held", || held(&h) >= weight(2 * MIB)).await;
    sleep(Duration::from_secs(60)).await;
    // The others started before the first reserved, and wait for room.
    assert!(started(&h) <= 3);
    assert_eq!(held(&h), weight(2 * MIB), "only one at a time");
    let mut seen = std::collections::HashSet::new();
    while seen.len() < 3 {
        let got = tokio::time::timeout(Duration::from_secs(60), h.out.recv())
            .await
            .expect("the next result")
            .expect("the pool is running");
        assert!(seen.insert(got.key));
        assert!(held(&h) <= weight(2 * MIB), "{} held", held(&h));
    }
    h.stop().await;
}

/// The receiver goes away while the pool runs: the pool stops fetching,
/// keeps what it fetched, and saves it with the queue at shutdown.
#[tokio::test(start_paused = true)]
async fn a_receiver_closing_while_the_pool_runs_stops_fetching() {
    const KEYS: u32 = 32;
    let h = budgeted(4, 64 * MIB, 20, 1, KEYS);
    let stats = h.handle.stats();
    until("some fetched", || {
        stats.fetched.load(Ordering::Relaxed) >= 4
    })
    .await;
    let Harness {
        out,
        stop,
        task,
        causes,
        fake,
        handle,
        ..
    } = h;
    drop(out);
    // Whatever was running finishes; then nothing more starts.
    until("the running fetches to end", || {
        handle.stats().active.load(Ordering::Relaxed) == 0
    })
    .await;
    let after = fake.started.lock().unwrap().len();
    sleep(Duration::from_secs(120)).await;
    assert_eq!(fake.started.lock().unwrap().len(), after, "no more fetches");
    stop.send(true).unwrap();
    let queue = tokio::time::timeout(Duration::from_secs(60), task)
        .await
        .expect("the pool stops")
        .unwrap();
    assert!(causes.lost.lock().unwrap().is_empty());
    let keys: std::collections::HashSet<_> = queue.iter().map(|q| q.info_hash.0).collect();
    assert_eq!(keys.len(), queue.len(), "once each");
    // The one in the channel went with the receiver; the rest are saved.
    assert_eq!(queue.len(), KEYS as usize - 1);
}

/// A consumer that's alive but stalled at shutdown: the pool waits for it
/// at most `SHUTDOWN_DRAIN`, then saves what's left with the queue.
#[tokio::test(start_paused = true)]
async fn shutdown_with_a_stalled_consumer_saves_the_rest_after_the_deadline() {
    const KEYS: u32 = 8;
    let h = budgeted(4, 64 * MIB, 20, 1, KEYS);
    until("a round to finish", || {
        started(&h) >= 4 && h.handle.stats().active.load(Ordering::Relaxed) == 0
    })
    .await;
    let Harness {
        out,
        stop,
        task,
        causes,
        ..
    } = h;
    let stopped_at = Instant::now();
    stop.send(true).unwrap();
    let queue = tokio::time::timeout(Duration::from_secs(60), task)
        .await
        .expect("the pool stops despite the stalled consumer")
        .unwrap();
    let waited = Instant::now() - stopped_at;
    assert!(waited >= SHUTDOWN_DRAIN, "waited {waited:?}");
    assert!(
        waited < SHUTDOWN_DRAIN + Duration::from_secs(1),
        "{waited:?}"
    );
    assert!(causes.lost.lock().unwrap().is_empty());
    // The receiver still holds the one in the channel; every other key
    // is saved, once.
    assert_eq!(out.len(), 1);
    let keys: std::collections::HashSet<_> = queue.iter().map(|q| q.info_hash.0).collect();
    assert_eq!(keys.len(), queue.len(), "once each");
    assert_eq!(queue.len(), KEYS as usize - 1);
}

/// A result purged while it waits for the consumer leaves the recently
/// fetched order too, so the key fetched again later stays remembered
/// for its whole turn there.
#[tokio::test(start_paused = true)]
async fn a_purged_result_leaves_the_recent_order() {
    let fake = Arc::new(FakeState::default());
    let mut h = Harness::with_output(
        PoolConfig {
            recent: 2,
            ..config()
        },
        &[],
        vec![],
        fake,
        1,
    );
    // Key 1 fills the channel; key 2 (source 1 only) waits and is purged.
    h.script(peer(1, 1), 100, Ok(()));
    h.script(peer(2, 1), 1_000, Ok(()));
    h.send(found(1, 1, vec![peer(1, 1)]));
    h.send(found(1, 2, vec![peer(2, 1)]));
    let stats = h.handle.stats();
    until("both fetched", || {
        stats.fetched.load(Ordering::Relaxed) == 2 && stats.active.load(Ordering::Relaxed) == 0
    })
    .await;
    assert_eq!(h.handle.drop_source(src(1)).await, 1);
    assert_eq!(h.out.recv().await.unwrap().key, key(1));
    // Source 2 finds key 2 again: fetched afresh, then key 3.
    h.send(found(2, 2, vec![peer(2, 1)]));
    let again = tokio::time::timeout(Duration::from_secs(60), h.out.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.key, key(2));
    h.send(found(2, 3, vec![peer(3, 1)]));
    let third = tokio::time::timeout(Duration::from_secs(60), h.out.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(third.key, key(3));
    // Key 2 is among the two most recent, so a new sighting is a duplicate.
    let before = stats.duplicates.load(Ordering::Relaxed);
    h.send(found(0, 2, vec![peer(2, 1)]));
    until("the sighting counted", || {
        stats.duplicates.load(Ordering::Relaxed) > before
    })
    .await;
    sleep(Duration::from_secs(10)).await;
    assert_eq!(
        stats.fetched.load(Ordering::Relaxed),
        4,
        "not fetched again"
    );
    h.stop().await;
}

/// Silent peers that announce a dict and send nothing pin only their first
/// request each, as peer-wire reserves it: 80 KiB of dict and the bound
/// (about 87 KiB with the key) when they announce 1 MiB (a partial claim),
/// and 64 KiB and the bound when they announce 64 KiB (a whole one).
/// Against a 4 MiB worker budget, 20 of each don't stop small dicts
/// flowing (runner, 2026-11-07; CR-UTP-FIRST-WINDOW).
#[tokio::test(start_paused = true)]
async fn silent_claimers_pin_one_small_window_and_small_dicts_still_flow() {
    const SILENT: u32 = 20;
    const SMALL: u32 = 64;
    let budget = 4 * MIB;
    let fake = Arc::new(FakeState::default());
    fake.info_len.store(30_000, Ordering::SeqCst);
    fake.reserving.store(true, Ordering::SeqCst);
    let mut h = Harness::with_output(
        PoolConfig {
            max_sockets: 2 * SILENT as usize + 16,
            per_ip: 64,
            max_held_bytes: budget,
            ..config()
        },
        &[],
        vec![],
        fake,
        4096,
    );
    // Silent peers first, so they hold their windows when the small ones
    // come: half announcing the old 1 MiB window, half the new 64 KiB. Each
    // in a network of its own, as a network's partial claims keep to a
    // share of the room.
    for n in 0..2 * SILENT {
        let p = SocketAddr::from(([10, 1, n as u8, 1], 6881));
        let announced = if n < SILENT { MIB } else { WINDOW };
        h.fake.silent.lock().unwrap().insert(p, announced);
        h.send(found(0, 10_000 + n, vec![p]));
    }
    let stats = h.handle.stats();
    // Each pins its first request, with the bound, and the key.
    let one = |size| (first_reservation(size).0 + std::mem::size_of::<FetchedKey>()) as u64;
    let all = SILENT as u64 * (one(MIB) + one(WINDOW));
    until("the silent peers to reserve", || {
        h.fake.reserved.load(Ordering::SeqCst) >= all
    })
    .await;
    let pinned = h.fake.reserved.load(Ordering::SeqCst);
    assert_eq!(pinned, all);
    for n in 0..SMALL {
        h.send(found(0, n, vec![peer(n as u8 + 1, 6881)]));
    }
    // Every small dict arrives well inside the silent peers' deadline.
    let started = Instant::now();
    let mut seen = std::collections::HashSet::new();
    while seen.len() < SMALL as usize {
        let got = tokio::time::timeout(Duration::from_secs(60), h.out.recv())
            .await
            .expect("the next small dict")
            .expect("the pool is running");
        assert!(seen.insert(got.key));
        assert!(held(&h) + reserved(&h) <= budget as u64);
    }
    assert!(
        Instant::now() - started < DEADLINE,
        "they didn't wait for the liars"
    );
    assert_eq!(stats.reserve_timeouts.load(Ordering::Relaxed), 0);
    h.stop().await;
}

/// A key that keeps waiting out its reservation is charged on the
/// `RESERVE_WAITS_FREE`th time: the timeout counts as a failed fetch, so
/// it can't cycle for ever on waits alone.
#[tokio::test(start_paused = true)]
async fn the_third_reserve_timeout_is_charged() {
    use lodestar_sources::pool::RESERVE_WAITS_FREE;
    // Key 0 fills the budget and stays held (the consumer is stalled);
    // key 1 waits 2 s each time and times out.
    let mut h = reserving(2, MIB, MIB - 4096, 4, 2, 2_000);
    let stats = h.handle.stats();
    until("the first wait out", || {
        stats.reserve_timeouts.load(Ordering::Relaxed) == 1
    })
    .await;
    // Backing off with its peer still to try, interest makes it ready at
    // once: no lookup.
    assert!(h.handle.interest(key(1)).await);
    until("it waits out again", || {
        stats.reserve_timeouts.load(Ordering::Relaxed) == 2
    })
    .await;
    assert!(
        h.lookups.try_recv().is_err(),
        "no lookup for a key with a peer"
    );
    // The third wait, `retry_backoff` (60 s) later, is charged.
    until_within("the waits to be charged", 600, || {
        stats.failure_count(FailureKind::TimedOut) > 0
    })
    .await;
    assert_eq!(
        stats.reserve_timeouts.load(Ordering::Relaxed),
        u64::from(RESERVE_WAITS_FREE)
    );
    assert_eq!(stats.failure_count(FailureKind::TimedOut), 1);
    // Charged, its only peer is spent: it looks for more.
    until("a lookup for key 1", || {
        h.lookups.try_recv().is_ok_and(|k| k == key(1))
    })
    .await;
    h.stop().await;
}

/// With streaming peers on, a fetch that waits out its reservation while
/// the key's stream is still open leaves the stream to bring the key back:
/// no second lookup (raising interest included), and the lookup count
/// returns to 0 when the stream ends.
#[tokio::test(start_paused = true)]
async fn a_reserve_timeout_under_a_live_stream_starts_no_second_lookup() {
    reserve_timeout_under_a_live_stream(3).await;
}

/// The same on the key's last attempt: when the stream ends, the key is
/// ready with its untried peer, not lost, and the lookup count is
/// decremented once (runner's review: it underflowed).
#[tokio::test(start_paused = true)]
async fn a_reserve_timeout_under_a_stream_on_the_last_attempt_keeps_the_key() {
    reserve_timeout_under_a_live_stream(1).await;
}

async fn reserve_timeout_under_a_live_stream(max_attempts: u16) {
    use lodestar_sources::{LookupSession, PeerRequest, Terminal};
    let len = MIB - 4096;
    let fake = Arc::new(FakeState::default());
    fake.info_len.store(len, Ordering::SeqCst);
    fake.reserving.store(true, Ordering::SeqCst);
    fake.reserve_deadline_ms.store(2_000, Ordering::SeqCst);
    let (disc, discoveries) = mpsc::channel(64);
    let (finder, mut requests) = mpsc::channel::<PeerRequest>(64);
    let (out_tx, mut out) = mpsc::channel(4);
    let (stop, shutdown) = Shutdown::new();
    let (handle, task) = spawn(
        PoolConfig {
            max_sockets: 4,
            // Room left, but not a third dict's.
            max_held_bytes: 2 * weight(len) as usize + 1000,
            streaming_peers: true,
            max_attempts,
            ..config()
        },
        Arc::new(Fake(fake.clone())),
        PoolIo {
            discoveries,
            peer_finders: vec![finder],
            out: out_tx,
            funnel: Arc::new(FunnelCounts::default()),
            shutdown,
        },
        HashMap::new(),
        Vec::new(),
    );
    let stats = handle.stats();
    // Keys 1 and 2 fill the budget, held while the consumer is stalled.
    disc.try_send(found(0, 1, vec![peer(1, 6881)])).unwrap();
    disc.try_send(found(0, 2, vec![peer(2, 6881)])).unwrap();
    until("the budget full", || {
        stats.held_bytes.load(Ordering::Relaxed) == 2 * weight(len)
    })
    .await;
    // Key 3 has no peers: its lookup streams one peer and stays open.
    disc.try_send(found(0, 3, vec![])).unwrap();
    let request = tokio::time::timeout(Duration::from_secs(60), requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.key, key(3));
    let (batches_tx, batches) = mpsc::channel(4);
    let (terminal_tx, terminal) = tokio::sync::oneshot::channel();
    request
        .session
        .expect("a streaming request")
        .send(Some(LookupSession { batches, terminal }))
        .unwrap();
    batches_tx.send(vec![peer(3, 6881)]).await.unwrap();
    until("key 3 to wait out its reservation", || {
        stats.reserve_timeouts.load(Ordering::Relaxed) == 1
    })
    .await;
    assert_eq!(stats.lookups.load(Ordering::Relaxed), 1, "the stream's one");
    // It waits for the stream, as after a failure, rather than redialling:
    // interest neither starts a second lookup nor a fetch.
    let starts = |fake: &FakeState| {
        fake.started
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k == key(3))
            .count()
    };
    let before = starts(&fake);
    assert!(handle.interest(key(3)).await);
    sleep(Duration::from_secs(1)).await;
    assert!(requests.try_recv().is_err(), "no second lookup");
    assert_eq!(starts(&fake), before, "the stream brings it back");
    assert_eq!(stats.lookups.load(Ordering::Relaxed), 1);
    // The stream ends; the consumer moves; key 3 is fetched with its peer.
    drop(batches_tx);
    terminal_tx.send(Terminal::Complete).unwrap();
    let mut seen = std::collections::HashSet::new();
    while seen.len() < 3 {
        let got = tokio::time::timeout(Duration::from_secs(600), out.recv())
            .await
            .expect("the next result")
            .unwrap();
        seen.insert(got.key);
    }
    until("the lookup count back to 0", || {
        stats.lookups.load(Ordering::Relaxed) == 0
    })
    .await;
    drop(requests);
    drop(disc);
    stop.send(true).unwrap();
    task.await.unwrap();
}

/// A stream that ends empty on the key's last attempt loses the key as
/// "no peers", once, and gives its lookup slot back once. CR-1a-S counted
/// it twice, which underflowed `lookups` (runner's review, a bug already on
/// `main`).
#[tokio::test(start_paused = true)]
async fn a_stream_that_ends_empty_on_the_last_attempt_counts_its_lookup_once() {
    use lodestar_sources::{LookupSession, PeerRequest, Terminal};
    let (disc, discoveries) = mpsc::channel(8);
    let (finder, mut requests) = mpsc::channel::<PeerRequest>(8);
    let (out_tx, _out) = mpsc::channel(4);
    let (stop, shutdown) = Shutdown::new();
    let causes = Arc::new(Causes {
        counts: Arc::new(FunnelCounts::default()),
        lost: Mutex::default(),
    });
    let (handle, task) = spawn(
        PoolConfig {
            streaming_peers: true,
            max_attempts: 1,
            ..config()
        },
        Arc::new(Fake(Arc::new(FakeState::default()))),
        PoolIo {
            discoveries,
            peer_finders: vec![finder],
            out: out_tx,
            funnel: causes.clone(),
            shutdown,
        },
        HashMap::new(),
        Vec::new(),
    );
    disc.try_send(found(0, 1, vec![])).unwrap();
    let request = tokio::time::timeout(Duration::from_secs(60), requests.recv())
        .await
        .unwrap()
        .unwrap();
    let (batches_tx, batches) = mpsc::channel(4);
    let (terminal_tx, terminal) = tokio::sync::oneshot::channel();
    request
        .session
        .expect("a streaming request")
        .send(Some(LookupSession { batches, terminal }))
        .unwrap();
    let stats = handle.stats();
    until("the lookup to start", || {
        stats.lookups.load(Ordering::Relaxed) == 1
    })
    .await;
    drop(batches_tx);
    terminal_tx.send(Terminal::Complete).unwrap();
    until("the key to be lost", || {
        !causes.lost.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        causes.lost.lock().unwrap()[..],
        [(key(1), Loss::NoPeers, None)]
    );
    // A round of the pool publishes its stats.
    handle.queued().await;
    assert_eq!(stats.lookups.load(Ordering::Relaxed), 0);
    stop.send(true).unwrap();
    task.await.unwrap();
}

/// The first `(now, total)` peer-wire's real fetch reserves for a dict of
/// `size` bytes, from a scripted peer over an in-memory pipe that
/// announces `size` and the client name "Lodestar".
/// `pool_budget_model.rs` has the same peer: change them together.
async fn first_reserved(size: usize) -> (usize, usize) {
    use lodestar_peer_wire::message::{self, HANDSHAKE_LEN};
    use lodestar_peer_wire::{FetchOptions, Reserve, fetch_on_stream};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let key = InfoHash([7; 20]);
    let (ours, mut theirs) = tokio::io::duplex(1 << 16);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = Mutex::new(Some(tx));
    let opts = FetchOptions {
        reserve: Some(Reserve(Arc::new(move |now, total| {
            if let Some(tx) = tx.lock().unwrap().take() {
                let _ = tx.send((now, total));
            }
            // Never granted: the fetch stops here, before any request.
            Box::pin(std::future::pending())
        }))),
        ..FetchOptions::default()
    };
    let fetch = tokio::spawn(async move { fetch_on_stream(ours, &key, &opts, false).await });
    // One deadline for the whole exchange, so a fetch that stops
    // talking fails the test instead of hanging it.
    let got = tokio::time::timeout(Duration::from_secs(10), async {
        let mut hello = [0u8; HANDSHAKE_LEN];
        theirs.read_exact(&mut hello).await.unwrap();
        theirs
            .write_all(&message::handshake(&key.0, b"-PW0001-firstrequest", true))
            .await
            .unwrap();
        let ext = message::our_extended_handshake(Some(size));
        let mut frame = ((ext.len() + 2) as u32).to_be_bytes().to_vec();
        frame.extend([20, 0]);
        frame.extend(ext);
        theirs.write_all(&frame).await.unwrap();
        rx.await.unwrap()
    })
    .await
    .expect("peer-wire reserves at the extended handshake, within 10 s");
    fetch.abort();
    got
}

/// `first_reservation` is peer-wire's: what the real fetch reserves first
/// for dicts of 1 KiB, of 4, 5 and 6 pieces, of 5 pieces and a byte, and of
/// 64 pieces (1 MiB), less the
/// scripted peer's 8-byte client name.
#[tokio::test]
async fn peer_wire_reserves_these_first() {
    let name = "Lodestar".len();
    for size in [
        1 << 10,
        WINDOW,
        5 * WINDOW / 4,
        5 * WINDOW / 4 + 1,
        6 * WINDOW / 4,
        MIB,
    ] {
        let (now, total) = first_reserved(size).await;
        assert_eq!(
            (now, total),
            (
                first_reservation(size).0 + name,
                first_reservation(size).1 + name
            ),
            "a dict of {size}"
        );
    }
}

// X-import-verify-refetch: wanted keys (an import's verified dict, the
// verify feeder's `WANTED` strategy) get one lookup and a bounded share
// of the lookup slots: a floor they always get, and up to a ceiling while
// no crawl key waits. Time here is the pool's paused clock.

fn wanted(n: u32) -> Discovery {
    Discovery {
        source: src(0),
        found: Found::key(key(n), WANTED),
        // The verify feeder's: the refetch cohort's hour.
        at: WANTED_COHORT * 3600,
        reply: false,
    }
}

/// 16 lookup slots: a floor of 2 and a ceiling of 4 for wanted keys.
fn sixteen() -> PoolConfig {
    PoolConfig {
        max_lookups: 16,
        ..config()
    }
}

/// Lets the pool take what was sent, then the lookups it asked for.
async fn settle(h: &mut Harness) -> Vec<InfoHash> {
    sleep(Duration::from_millis(5)).await;
    h.drain_lookups()
}

fn is_wanted_key(k: &InfoHash) -> bool {
    u32::from_be_bytes(k.0[..4].try_into().unwrap()) >= 1_000
}

#[test]
fn the_floor_and_ceiling_are_whole_slots() {
    let share = |max_lookups, finder_capacity| {
        let cfg = PoolConfig {
            max_lookups,
            finder_capacity,
            ..PoolConfig::default()
        };
        (wanted_floor(&cfg), wanted_ceiling(&cfg))
    };
    // Of what the finder runs at once: its 32 slots as shipped, 128 at
    // Balanced with `dht.preset_slots`.
    assert_eq!(share(256, 32), (4, 8));
    assert_eq!(share(256, 80), (10, 20));
    assert_eq!(share(256, 128), (16, 32));
    // Or of the pool's own limit, when that's the smaller.
    assert_eq!(share(256, 1_000), (32, 64));
    assert_eq!(share(16, 32), (2, 4));
    // A low preset still makes progress.
    assert_eq!(share(4, 32), (1, 1));
    assert_eq!(share(1, 32), (1, 1));
    assert_eq!(share(256, 1), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn a_wanted_key_gets_one_lookup_then_is_lost() {
    let mut h = Harness::start(config(), &[], vec![]);
    h.send(wanted(1_000));
    assert_eq!(h.lookups.recv().await, Some(key(1_000)));
    // A crawl key would look up again after `retry_backoff`; this one is
    // given up once its one lookup times out.
    sleep(Duration::from_secs(11 + 60 + 11)).await;
    assert!(h.drain_lookups().is_empty(), "no second lookup");
    assert_eq!(h.handle.stats().lost_count(Loss::NoPeers), 1);
    assert_eq!(h.handle.stats().wanted_lost.load(Ordering::Relaxed), 1);
    assert_eq!(h.handle.stats().wanted_lookups.load(Ordering::Relaxed), 0);
    assert!(h.stop().await.is_empty());
}

/// A plugin's own strategy codes are its own: its 200, from a real
/// discovery hour, is a crawl key, with every attempt and no share.
#[tokio::test(start_paused = true)]
async fn a_plugins_own_strategy_200_is_a_crawl_key() {
    let mut h = Harness::start(config(), &[], vec![]);
    h.send(Discovery {
        source: src(0),
        found: Found::key(key(1_000), WANTED),
        at: T0,
        reply: false,
    });
    assert_eq!(h.lookups.recv().await, Some(key(1_000)));
    assert_eq!(h.handle.stats().wanted_lookups.load(Ordering::Relaxed), 0);
    // Looked up again after its back-off, as a crawl key is.
    assert_eq!(h.lookups.recv().await, Some(key(1_000)));
    assert_eq!(h.handle.stats().wanted_lost.load(Ordering::Relaxed), 0);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn wanted_keys_borrow_only_up_to_the_ceiling_while_the_crawl_is_idle() {
    let mut h = Harness::start(sixteen(), &[], vec![]);
    for n in 0..10 {
        h.send(wanted(1_000 + n));
    }
    let asked = settle(&mut h).await;
    assert_eq!(asked.len(), 4, "the ceiling, though 12 slots are free");
    assert!(asked.iter().all(is_wanted_key));
    assert_eq!(h.handle.stats().wanted_lookups.load(Ordering::Relaxed), 4);
    // As they end, the next ones take their place, never past it.
    sleep(Duration::from_secs(11)).await;
    assert_eq!(h.drain_lookups().len(), 4);
    assert_eq!(h.handle.stats().wanted_lookups.load(Ordering::Relaxed), 4);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn wanted_keys_keep_their_floor_under_a_saturated_crawl() {
    let mut h = Harness::start(sixteen(), &[], vec![]);
    for n in 0..40 {
        h.send(found(0, n, vec![]));
    }
    for n in 0..10 {
        h.send(wanted(1_000 + n));
    }
    let asked = settle(&mut h).await;
    assert_eq!(asked.len(), 16);
    assert!(
        asked.iter().all(|k| !is_wanted_key(k)),
        "every slot was taken before they came"
    );
    // The slots free together: the floor's two go to wanted keys though
    // 24 crawl keys still wait, and no more than two.
    sleep(Duration::from_secs(11)).await;
    let asked = h.drain_lookups();
    assert_eq!(asked.len(), 16);
    assert_eq!(asked.iter().filter(|k| is_wanted_key(k)).count(), 2);
    assert!(
        is_wanted_key(&asked[0]) && is_wanted_key(&asked[1]),
        "first"
    );
    assert_eq!(h.handle.stats().wanted_lookups.load(Ordering::Relaxed), 2);
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_crawl_key_takes_a_free_slot_ahead_of_a_wanted_key_at_its_floor() {
    let mut h = Harness::start(sixteen(), &[], vec![]);
    for n in 0..14 {
        h.send(found(0, n, vec![]));
    }
    settle(&mut h).await;
    // Five seconds on: two wanted keys take the last slots (their floor),
    // two more wait.
    sleep(Duration::from_secs(5)).await;
    for n in 0..4 {
        h.send(wanted(1_000 + n));
    }
    let asked = settle(&mut h).await;
    assert_eq!(asked, [key(1_000), key(1_001)]);
    // A crawl key arrives and waits behind them for a slot.
    sleep(Duration::from_secs(1)).await;
    h.send(found(0, 99, vec![]));
    assert!(settle(&mut h).await.is_empty(), "every slot is out");
    // The crawl's first fourteen time out: the crawl key goes first,
    // then the waiting wanted keys borrow, as no crawl key waits now.
    sleep(Duration::from_secs(5)).await;
    let asked = h.drain_lookups();
    assert_eq!(asked, [key(99), key(1_002), key(1_003)]);
    h.stop().await;
}

/// One step of [`the_count_of_held_peers_follows_the_entries`].
#[derive(Debug, Clone)]
enum Step {
    /// Source, key, its peers, private, wanted by the user.
    Find(u8, u32, Vec<u8>, bool, bool),
    /// The oldest lookup still open answers with these peers.
    Answer(Vec<u8>),
    /// A user asks for this key.
    Interest(u32),
    DropSource(u8),
    Withdraw(u32),
    /// Whether peers whose address ends below 8 may be dialled from here.
    Policy(bool),
    Wait(u64),
}

fn steps() -> impl proptest::strategy::Strategy<Value = Vec<Step>> {
    use proptest::prelude::*;
    let peers = || proptest::collection::vec(1u8..16, 0..6);
    let step = prop_oneof![
        8 => (0u8..3, 0u32..24, peers(), any::<bool>(), any::<bool>())
            .prop_map(|(s, k, p, private, interest)| Step::Find(s, k, p, private, interest)),
        4 => peers().prop_map(Step::Answer),
        1 => (0u32..24).prop_map(Step::Interest),
        1 => (0u8..3).prop_map(Step::DropSource),
        1 => (0u32..24).prop_map(Step::Withdraw),
        1 => any::<bool>().prop_map(Step::Policy),
        4 => (1u64..90_000).prop_map(Step::Wait),
    ];
    proptest::collection::vec(step, 1..60)
}

/// Doesn't let this install dial the low addresses.
struct NotLow;

impl PeerIpCap for NotLow {
    fn connections_to(&self, ip: IpAddr) -> usize {
        usize::from(!matches!(ip, IpAddr::V4(v4) if v4.octets()[3] < 8))
    }
}

/// Peer `n`, in one of four networks.
fn spread(n: u8) -> SocketAddr {
    SocketAddr::from(([198, 51, 100 + n % 4, n], 6881))
}

async fn run_steps(steps: Vec<Step>) {
    let (disc, discoveries) = mpsc::channel(64);
    let (finder, mut requests) = mpsc::channel::<lodestar_sources::PeerRequest>(64);
    let (out, mut results) = mpsc::channel(4096);
    let (stop, shutdown) = Shutdown::new();
    let fake = Arc::new(FakeState::default());
    // Every third address answers, the others refuse; some take longer.
    for n in 1..16u8 {
        fake.scripts.lock().unwrap().insert(
            spread(n),
            Script {
                delay: Duration::from_millis(u64::from(n) * 700),
                result: if n.is_multiple_of(3) {
                    Ok(())
                } else {
                    Err(FailureKind::Refused)
                },
            },
        );
    }
    let config = PoolConfig {
        // Small enough that keys are evicted, lists fill up and peers wait
        // for a place at their address.
        max_pending: 12,
        max_peers_per_key: 5,
        max_sockets: 2,
        ..config()
    };
    let (handle, task) = spawn(
        config,
        Arc::new(Fake(fake)),
        PoolIo {
            discoveries,
            peer_finders: vec![finder],
            out,
            funnel: Arc::new(FunnelCounts::default()),
            shutdown,
        },
        HashMap::new(),
        vec![],
    );
    let addresses = |ns: Vec<u8>| ns.into_iter().map(spread).collect::<Vec<_>>();
    let mut open = std::collections::VecDeque::new();
    for step in steps {
        match step {
            Step::Find(source, n, peers, private, interest) => {
                let mut d = found(source, n, addresses(peers));
                d.found.private_source = private;
                d.found.interest = interest;
                disc.send(d).await.unwrap();
            }
            Step::Answer(peers) => {
                while let Ok(r) = requests.try_recv() {
                    let (done, rx) = tokio::sync::oneshot::channel();
                    if r.admit.send(Some(rx)).is_ok() {
                        open.push_back(done);
                    }
                }
                if let Some(done) = open.pop_front() {
                    let _ = done.send(addresses(peers));
                }
            }
            Step::Interest(n) => {
                handle.interest(key(n)).await;
            }
            Step::DropSource(source) => {
                handle.drop_source(src(source)).await;
            }
            Step::Withdraw(n) => {
                handle.withdraw(vec![key(n)], Box::new(|_| false)).await;
            }
            Step::Policy(all) => {
                let cap: Option<Arc<dyn PeerIpCap>> =
                    if all { None } else { Some(Arc::new(NotLow)) };
                handle.set_ip_cap(cap).await;
            }
            Step::Wait(ms) => sleep(Duration::from_millis(ms)).await,
        }
        while results.try_recv().is_ok() {}
        // In builds with debug assertions the pool compares its count with
        // its entries before it answers, and stops if they differ. A find
        // may be taken in only after this: the next answer checks it.
        handle.snapshot().await.expect("the count was right");
    }
    // With every key gone nothing is held.
    for source in 0..3 {
        handle.drop_source(src(source)).await;
    }
    handle.snapshot().await.expect("the count was right");
    let stats = handle.stats();
    let held = || {
        let of = |n: &AtomicU64| n.load(Ordering::Relaxed);
        (of(&stats.pending), of(&stats.pending_peers))
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while held() != (0, 0) {
        assert!(Instant::now() < deadline, "left behind: {:?}", held());
        sleep(Duration::from_millis(10)).await;
    }
    stop.send(true).unwrap();
    task.await.unwrap();
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

    /// X-fetch-peers-gauge: the running count of the peers held by the
    /// pool's keys is their sum, after any mix of finds, answers,
    /// evictions, retries, withdrawals and changes of the policy.
    #[test]
    fn the_count_of_held_peers_follows_the_entries(steps in steps()) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(run_steps(steps));
    }
}

/// The gauge counts every peer a key holds, once.
#[tokio::test(start_paused = true)]
async fn the_gauge_counts_the_peers_keys_hold() {
    let h = Harness::start(config(), &[], vec![]);
    for ip in 1..=4 {
        h.script(peer(ip, 1), 5_000, Err(FailureKind::Refused));
    }
    h.send(found(0, 1, vec![peer(1, 1), peer(2, 1), peer(1, 1)]));
    h.send(found(0, 2, vec![peer(3, 1)]));
    h.send(found(1, 1, vec![peer(2, 1), peer(4, 1)]));
    sleep(Duration::from_secs(2)).await;
    let peers = || h.handle.stats().pending_peers.load(Ordering::Relaxed);
    assert_eq!(peers(), 4, "three for key 1, one for key 2");
    // A tried peer stays in its key's list.
    sleep(Duration::from_secs(20)).await;
    assert_eq!(peers(), 4);
    assert_eq!(h.handle.drop_source(src(0)).await, 1, "key 2");
    sleep(Duration::from_secs(1)).await;
    assert_eq!(peers(), 3);
    h.stop().await;
}
