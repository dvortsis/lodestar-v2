//! Runs one scenario: the real DHT node actor and the real fetch pool,
//! wired the way `crates/pipeline/src/dht.rs` wires them, against the
//! scripted network and peers, in tokio's paused clock.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_dht::node::testing::{self, SimPort};
use lodestar_dht::node::{
    Config, Harvest, LedgerEnd, LookupEnd, Node, NodeHandle, QueryPurpose, SessionAdmit,
    SessionEnd, Source, StatsSnapshot,
};
use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::FailureKind;
use lodestar_sources::pool::{WANTED, WANTED_COHORT, spawn, wanted_ceiling};
use lodestar_sources::{
    Discovery, FetchedKey, Found, FunnelCounts, LookupSession, Loss, PeerRequest, PoolConfig,
    PoolHandle, PoolIo, PoolStats, SessionAdmission, Shutdown, Stage, Terminal,
};
use lodestar_store::{QueuedKey, SourceId};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};

use crate::fetch::{SimFetcher, hex};
use crate::log::Log;
use crate::net::{Net, NetStats};
use crate::rng::{Rng, hash};
use crate::scenario::{FetchConfig, Scenario};

/// The node's own (simulated) public address.
pub const ME: ([u8; 4], u16) = ([81, 2, 3, 4], 6881);
/// Unix time at virtual zero, for discovery stamps.
pub const T0: i64 = 1_700_000_000;
/// Gauges are sampled once per virtual second.
const SAMPLE: Duration = Duration::from_secs(1);

/// What a run measured. `text` is the golden.
#[derive(Debug)]
pub struct Report {
    pub text: String,
    /// The full outcome log, when `CRAWLER_SIM_LOG` asked for it.
    pub log: Option<String>,
    pub dht: StatsSnapshot,
    pub net: NetStats,
    /// Metadata stored by the end of the run.
    pub stored: u64,
    /// Metadata stored per minute after warmup: what screening compares.
    pub steady_stored: f64,
    pub pool: PoolEnd,
    /// The capacity ledger after warmup.
    pub ledger: Ledger,
    /// Per minute: samples sent, and the frontier's and cooldowns' means
    /// (X-sampler-frontier-starve). Not in the report text.
    pub sampling: Vec<SamplingMinute>,
    /// How the lookups were shared after warmup (X-verify-feed-share). Not
    /// in the report text.
    pub share: Share,
    /// Every `sample_infohashes` the node sent, both legs' in a restart
    /// (CR-SAMPLE-BACKOFF-ESCALATE). Not in the report text.
    pub asks: Vec<crate::net::SampleAsk>,
    /// Each peer request that ended after the warmup, its slot residence
    /// in ms (the dht's `testing` seam). Not in the report text.
    pub lookup_ms: Vec<u64>,
    /// X-latency-searchable: each stored key's first discovery and its
    /// wait to storage, in virtual unix seconds (the writer stands in for
    /// the index here). Not in the report text.
    pub latency: Vec<(i64, i64)>,
    /// The pool's admission backlog regime, sampled each virtual second:
    /// its transitions as (virtual unix seconds, in backlog), backdated
    /// as the pool's own timeline is. Not in the report text.
    pub backlog: Vec<(i64, bool)>,
    /// When each of [`Report::backlog`]'s transitions was noticed (virtual
    /// unix seconds): a backlog's start is dated back, so the gate, which
    /// classifies a key when it counts it, sees only those noticed by
    /// then.
    pub backlog_noticed: Vec<i64>,
}

/// Waits to storage split by whether each key met a backlog.
#[derive(Debug, Default)]
pub struct Regimes {
    pub backlog: Vec<i64>,
    pub clear: Vec<i64>,
}

impl Report {
    /// The stored keys' waits by regime, the way the gate splits them: by
    /// the transitions noticed when each key was stored.
    pub fn regimes(&self) -> Regimes {
        let mut r = Regimes::default();
        for &(found, waited) in &self.latency {
            let stored = found + waited;
            let known = self.backlog_noticed.partition_point(|&at| at <= stored);
            if lodestar_sources::pool::backlog::met_backlog(&self.backlog[..known], found, stored) {
                r.backlog.push(waited);
            } else {
                r.clear.push(waited);
            }
        }
        r
    }
}

/// The nearest-rank `q` quantile (0 < q ≤ 1), or `None` with no samples.
pub fn quantile(waits: &[i64], q: f64) -> Option<i64> {
    let mut v = waits.to_vec();
    v.sort_unstable();
    let rank = ((v.len() as f64) * q).ceil() as usize;
    v.get(rank.max(1) - 1).copied()
}

/// The crawl's and the imports' lookups after warmup, a minute.
#[derive(Debug, Default, Clone, Copy)]
pub struct Share {
    /// Lookups that ended: the crawl's, and the wanted keys' (one each).
    pub crawl_lookups: f64,
    pub wanted_lookups: f64,
    /// Torrents stored: new ones, and imports verified.
    pub crawl_stored: f64,
    pub wanted_stored: f64,
    /// Mean slots in use, and those of wanted keys.
    pub slots: f64,
    pub wanted_slots: f64,
    /// Seconds a lookup held its slot.
    pub residence: f64,
}

impl Share {
    fn of(minutes: &[Minute]) -> Share {
        let steady = minutes.get(WARMUP_MINUTES..).unwrap_or_default();
        let n = steady.len().max(1) as f64;
        let mean = |f: fn(&Minute) -> u64| steady.iter().map(f).sum::<u64>() as f64 / n;
        let ended = mean(|m| m.ended);
        let wanted_lookups = mean(|m| m.wanted_ended);
        let wanted_stored = mean(|m| m.wanted_stored);
        Share {
            crawl_lookups: ended - wanted_lookups,
            wanted_lookups,
            crawl_stored: mean(|m| m.stored) - wanted_stored,
            wanted_stored,
            slots: mean(|m| m.dht_active.sum) / 60.0,
            wanted_slots: mean(|m| m.wanted_lookups.sum) / 60.0,
            residence: mean(|m| m.residence_millis) / 1000.0 / ended.max(1.0),
        }
    }
}

/// One minute of the sampler, from [`Minute`].
#[derive(Debug, Clone, Copy)]
pub struct SamplingMinute {
    pub samples: u64,
    pub frontier: f64,
    pub cooling: f64,
}

/// The capacity ledger (`docs/reviews/2026-11-20-path-to-100-review.md`
/// §1) over the minutes after warmup, as CR-0's numbers were read: per
/// admitted lookup, from counter deltas and the per-second slot gauge.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Ledger {
    /// `L`: mean occupied peer-request slots (`peer_active`, each second).
    pub slots: f64,
    /// Admitted lookups per second.
    pub admitted_per_s: f64,
    /// `W`: mean slot residence by Little's law, `L / λ` (CR-0's method).
    pub w: f64,
    /// CR-LEDGER's `W`: `lookup_residence_seconds_total /
    /// lookup_ended_total`, every reason. `w` stays the calibrated `W`.
    pub w_residence: f64,
    /// `q`: CR-LEDGER's `queries_sent_total{purpose=peer_lookup|hint}`
    /// per ended lookup. It counts owned requests' queries only (harvest
    /// `get_peers` aren't sent as peer lookups here).
    pub q: f64,
    /// Every DHT query per admitted lookup: CR-0's upper bound on `q`.
    pub q_all: f64,
    /// `y`: metadata stored per admitted lookup.
    pub y: f64,
    /// Fetch attempts (peers tried) per admitted lookup.
    pub fetches: f64,
    /// Keys whose peers were found (funnel `PeerFound`) per admitted
    /// lookup: about the share of lookups that return peers.
    pub found: f64,
    pub stored_per_min: f64,
    pub queries_per_s: f64,
    /// Mean queries awaiting an answer (each second); over `queries_per_s`
    /// it's the mean time a query is held, answered or not.
    pub outstanding: f64,
    /// Queries that timed out (`timeouts / queries_out`).
    pub unanswered: f64,
    /// Lookup deadlines per completed request. Counts every lookup leg
    /// that ran into a deadline: the node's own find_node lookups and
    /// non-owned `get_peers` lookups too, so it can pass 1, as CR-0's did
    /// (1.05).
    pub deadlines_per_completed: f64,
    /// CR-LEDGER's `lookup_ended_total{reason}` over its sum: each end
    /// reason's share, by [`LedgerEnd::ALL`].
    pub ended_share: [f64; LedgerEnd::ALL.len()],
}

/// Pool counters at the measurement boundary, for screening reports.
#[derive(Debug, Default, Clone, Copy)]
pub struct PoolEnd {
    pub lookup_unaccepted: u64,
    /// Furthest service before eviction: unaccepted, lookup, peers, fetch.
    pub evicted_service: [u64; 4],
    /// Coordinated admission (CR-ADM): waits, grants, refusals, holds.
    pub admission: [u64; 4],
    /// Streaming peers (CR-1a-S): batches read, terminals by kind, and
    /// the first-batch-to-fetch time's sum (ms) and count.
    pub stream_batches: u64,
    pub stream_terminals: [u64; 4],
    pub stream_first_fetch_millis: u64,
    pub stream_first_fetches: u64,
}

#[derive(Default, Clone, Copy)]
pub struct Gauge {
    sum: u64,
    max: u64,
}

impl Gauge {
    fn add(&mut self, v: u64) {
        self.sum += v;
        self.max = self.max.max(v);
    }

    /// The mean over a minute of once-a-second readings.
    pub fn mean(&self) -> f64 {
        self.sum as f64 / 60.0
    }
}

/// One simulated minute: counter deltas and gauge means/maxima.
#[derive(Default)]
pub struct Minute {
    pub admitted: u64,
    pub rejected: u64,
    pub completed: u64,
    pub peers_found: u64,
    pub fetch_started: u64,
    pub fetched: u64,
    pub stored: u64,
    pub harvested: u64,
    pub queries_out: u64,
    pub timeouts: u64,
    /// CR-LEDGER's peer lookup and hint queries.
    pub lookup_queries: u64,
    /// CR-LEDGER's ends, every reason, and their residence in ms.
    pub ended: u64,
    pub residence_millis: u64,
    /// CR-LEDGER's ends by [`LedgerEnd::ALL`].
    pub ended_by: [u64; LedgerEnd::ALL.len()],
    pub deadlines: u64,
    pub dht_active: Gauge,
    pub dht_queued: Gauge,
    /// The node's `outstanding` gauge: queries awaiting an answer.
    pub outstanding: Gauge,
    pub pool_lookups: Gauge,
    pub pool_active: Gauge,
    /// X-sampler-frontier-starve: BEP 51 samples sent, and the sampler's
    /// frontier and cooldown gauges. Read by `sampler_starve`; no report
    /// or golden prints them.
    pub samples_sent: u64,
    pub sample_frontier: Gauge,
    pub sample_cooling: Gauge,
    /// X-verify-feed-share: wanted keys that ended, those of them stored,
    /// and the pool's gauge of their lookups. Printed by its screen only.
    pub wanted_ended: u64,
    pub wanted_stored: u64,
    pub wanted_lookups: Gauge,
}

/// Cumulative counters the per-minute rows are deltas of.
#[derive(Default, Clone, Copy)]
pub struct Totals {
    admitted: u64,
    rejected: u64,
    completed: u64,
    peers_found: u64,
    fetch_started: u64,
    fetched: u64,
    stored: u64,
    harvested: u64,
    queries_out: u64,
    timeouts: u64,
    lookup_queries: u64,
    residence_millis: u64,
    ended_by: [u64; LedgerEnd::ALL.len()],
    deadlines: u64,
    wanted_ended: u64,
    wanted_stored: u64,
}

/// `crates/pipeline/src/dht.rs`'s strategy codes.
fn strategy(source: Source) -> u8 {
    match source {
        Source::Sample => 0,
        Source::GetPeers => 1,
        Source::Announce => 2,
        Source::Lookup => 3,
    }
}

/// `crates/pipeline/src/dht.rs`'s session adapter (CR-1a-S), repeated
/// here because the simulator doesn't depend on the pipeline: without it a
/// streaming request would fall back to the final answer and the screen's
/// "on" arm would silently run the old path.
struct SimSession(SessionAdmission);

impl SessionAdmit for SimSession {
    fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    fn admit(
        self: Box<Self>,
        batches: mpsc::Receiver<Vec<SocketAddr>>,
    ) -> Option<Box<dyn SessionEnd>> {
        let (tx, terminal) = oneshot::channel();
        self.0
            .send(Some(LookupSession { batches, terminal }))
            .ok()
            .map(|()| Box::new(SimEnd(tx)) as Box<dyn SessionEnd>)
    }

    fn refuse(self: Box<Self>) {
        let _ = self.0.send(None);
    }
}

struct SimEnd(oneshot::Sender<Terminal>);

impl SessionEnd for SimEnd {
    fn end(self: Box<Self>, end: LookupEnd) {
        let _ = self.0.send(match end {
            LookupEnd::Complete => Terminal::Complete,
            LookupEnd::Deadline => Terminal::Deadline,
            LookupEnd::Cancelled => Terminal::Cancelled,
        });
    }
}

/// The DHT plugin's loop (`DhtSource::run`), minus its stats mirror: owned
/// peer requests go to the node; lookup harvests answer as replies and the
/// rest are discoveries. Discovery times are virtual.
async fn glue(
    node: lodestar_dht::node::NodeHandle,
    mut requests: mpsc::Receiver<PeerRequest>,
    mut harvests: mpsc::Receiver<Harvest>,
    discoveries: mpsc::Sender<Discovery>,
    log: Arc<Mutex<Log>>,
    start: Instant,
    mut stop: watch::Receiver<bool>,
) -> u64 {
    let source = SourceId::new(1).expect("valid source id");
    let mut dropped = 0;
    let mut requests_open = true;
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            req = requests.recv(), if requests_open => match req {
                Some(r) => match r.session {
                    Some(session) => {
                        drop(r.admit);
                        node.request_session(r.key, Box::new(SimSession(session)), r.permit);
                    }
                    None => {
                        node.request_peers_with(r.key, r.admit, r.permit);
                    }
                },
                None => requests_open = false,
            },
            Some(h) = harvests.recv() => {
                log.lock().expect("log lock").event(format_args!(
                    "harvest {} {:?} peers={}",
                    hex(&h.info_hash),
                    h.source,
                    h.peers.len()
                ));
                let at = T0 + Instant::now().duration_since(start).as_secs() as i64;
                let mut found = Found::key(h.info_hash, strategy(h.source)).with_peers(h.peers);
                // CR-HINT-FIRST's mark, as the pipeline's DHT plugin passes it.
                found.hint = h.hint;
                let d = Discovery {
                    source,
                    reply: h.source == Source::Lookup,
                    found,
                    at,
                };
                if discoveries.try_send(d).is_err() {
                    dropped += 1;
                }
            }
        }
    }
    dropped
}

/// The writer: counts what reaches storage, and when.
async fn writer(
    mut out: mpsc::Receiver<FetchedKey>,
    log: Arc<Mutex<Log>>,
    stored: Arc<AtomicU64>,
    wanted: Arc<AtomicU64>,
    latency: Arc<Mutex<Vec<(i64, i64)>>>,
    start: Instant,
) {
    while let Some(f) = out.recv().await {
        stored.fetch_add(1, Ordering::Relaxed);
        if (f.strategy, f.cohort) == (WANTED, WANTED_COHORT) {
            wanted.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let now = T0 + Instant::now().duration_since(start).as_secs() as i64;
        latency
            .lock()
            .expect("latency lock")
            .push((f.discovered_at, now - f.discovered_at));
        log.lock()
            .expect("log lock")
            .event(format_args!("stored {}", hex(&f.key)));
    }
}

/// The verify feeder, as `crates/pipeline/src/verify_feed.rs`: every two
/// seconds it fills its window with the next wanted keys.
async fn feed(
    keys: Vec<InfoHash>,
    window: u64,
    pool: PoolHandle,
    stored: Arc<AtomicU64>,
    to_pool: mpsc::WeakSender<Discovery>,
) {
    let source = SourceId::new(1).expect("valid source id");
    for (sent, key) in (0u64..).zip(keys) {
        loop {
            let lost = pool.stats().wanted_lost.load(Ordering::Relaxed);
            let ended = lost + stored.load(Ordering::Relaxed);
            if sent - ended < window {
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let d = Discovery {
            source,
            reply: false,
            found: Found::key(key, WANTED),
            at: WANTED_COHORT * 3600,
        };
        let Some(to_pool) = to_pool.upgrade() else {
            return;
        };
        if to_pool.send(d).await.is_err() {
            return;
        }
    }
}

/// One run of the node and the pipeline around it, wired the way
/// `crates/pipeline/src/dht.rs` wires them. A restart scenario runs two.
pub struct Leg {
    pub node: Node,
    pub handle: NodeHandle,
    pub pool: PoolHandle,
    pub pool_task: JoinHandle<Vec<QueuedKey>>,
    pub glue_task: JoinHandle<u64>,
    pub writer_task: JoinHandle<()>,
    pub net_task: JoinHandle<(Net, SimPort)>,
    pub stop_tx: watch::Sender<bool>,
    pub pool_stop: watch::Sender<bool>,
    pub funnel: Arc<FunnelCounts>,
    pub fetcher: Arc<SimFetcher>,
    pub stored: Arc<AtomicU64>,
    /// Of those, the verify feeder's.
    pub wanted_stored: Arc<AtomicU64>,
    /// The pool's discoveries, for the verify feeder.
    pub discoveries: mpsc::WeakSender<Discovery>,
    /// See [`Report::latency`].
    pub latency: Arc<Mutex<Vec<(i64, i64)>>>,
    /// See [`Report::backlog`] and [`Report::backlog_noticed`].
    pub backlog: Mutex<Backlog>,
    /// The leg's start, which virtual unix time counts from ([`T0`]).
    pub start: Instant,
}

/// A leg's backlog transitions and when each was noticed
/// ([`Report::backlog`], [`Report::backlog_noticed`]).
pub type Backlog = (Vec<(i64, bool)>, Vec<i64>);

/// What a stopped leg leaves.
pub struct Stopped {
    /// The node's stats after shutdown.
    pub dht: StatsSnapshot,
    pub queued: Vec<QueuedKey>,
    pub dropped: u64,
    pub net: Net,
    pub port: SimPort,
    pub fetched: u64,
    pub funnel_fetched: i64,
    pub stored: u64,
}

#[derive(Clone, Copy)]
pub struct Seeds {
    pub node: u64,
    pub fetch: u64,
}

impl Leg {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        dht: Config,
        pool_cfg: PoolConfig,
        fetch: FetchConfig,
        net: Net,
        seeds: Seeds,
        log: &Arc<Mutex<Log>>,
        start: Instant,
        restore: Vec<QueuedKey>,
    ) -> Leg {
        let (harvest_tx, harvest_rx) = mpsc::channel(4096);
        let (node, port) = testing::start(dht, SocketAddr::from(ME), seeds.node, Some(harvest_tx));
        let (stop_tx, stop_rx) = watch::channel(false);
        let net_task = tokio::spawn(net.run(port, stop_rx.clone()));

        // The pipeline's channel sizes (`crates/pipeline/src/lib.rs`).
        let (disc_tx, disc_rx) = mpsc::channel(16_384);
        let (finder_tx, finder_rx) = mpsc::channel(1024);
        let (out_tx, out_rx) = mpsc::channel(64);
        let funnel = Arc::new(FunnelCounts::default());
        let fetcher = Arc::new(SimFetcher {
            seed: seeds.fetch,
            cfg: fetch,
            log: log.clone(),
            started: Default::default(),
        });
        let (pool_stop, pool_shutdown) = Shutdown::new();
        let (pool, pool_task) = spawn(
            pool_cfg,
            fetcher.clone(),
            PoolIo {
                discoveries: disc_rx,
                peer_finders: vec![finder_tx],
                out: out_tx,
                funnel: funnel.clone(),
                shutdown: pool_shutdown,
            },
            HashMap::new(),
            restore,
        );
        let discoveries = disc_tx.downgrade();
        let glue_task = tokio::spawn(glue(
            node.handle(),
            finder_rx,
            harvest_rx,
            disc_tx,
            log.clone(),
            start,
            stop_rx,
        ));
        let stored = Arc::new(AtomicU64::new(0));
        let wanted_stored = Arc::new(AtomicU64::new(0));
        let latency = Arc::new(Mutex::new(Vec::new()));
        let writer_task = tokio::spawn(writer(
            out_rx,
            log.clone(),
            stored.clone(),
            wanted_stored.clone(),
            latency.clone(),
            start,
        ));
        Leg {
            handle: node.handle(),
            node,
            pool,
            pool_task,
            glue_task,
            writer_task,
            net_task,
            stop_tx,
            pool_stop,
            funnel,
            fetcher,
            stored,
            wanted_stored,
            discoveries,
            latency,
            backlog: Mutex::new((Vec::new(), Vec::new())),
            start,
        }
    }

    pub fn totals(&self, d: &StatsSnapshot, p: &PoolStats) -> Totals {
        Totals {
            admitted: d.peer_admitted,
            rejected: d.peer_rejected,
            completed: d.lookups_completed,
            peers_found: self.funnel.total(Stage::PeerFound, None) as u64,
            fetch_started: self.fetcher.started.load(Ordering::Relaxed),
            fetched: p.fetched.load(Ordering::Relaxed),
            stored: self.stored.load(Ordering::Relaxed),
            harvested: d.harvested_sample + d.harvested_get_peers + d.harvested_announce,
            queries_out: d.queries_out,
            timeouts: d.timeouts,
            lookup_queries: d.ledger.queries[QueryPurpose::PeerLookup as usize]
                + d.ledger.queries[QueryPurpose::Hint as usize],
            residence_millis: d.ledger.residence_millis.iter().sum(),
            ended_by: d.ledger.ended,
            deadlines: d.lookup_deadlines,
            wanted_ended: p.wanted_lost.load(Ordering::Relaxed)
                + self.wanted_stored.load(Ordering::Relaxed),
            wanted_stored: self.wanted_stored.load(Ordering::Relaxed),
        }
    }

    /// Runs `minutes` from `from`, sampling the gauges each second.
    pub async fn minutes(&self, from: Instant, minutes: u32) -> Vec<Minute> {
        let mut out = Vec::new();
        let mut minute = Minute::default();
        let mut last = Totals::default();
        let mut last_samples = 0;
        let seconds = u64::from(minutes) * 60;
        for sec in 1..=seconds {
            sleep_until(from + SAMPLE * sec as u32).await;
            let d = self.node.stats();
            let p = self.pool.stats();
            minute.dht_active.add(d.peer_active);
            minute.dht_queued.add(d.peer_queued);
            minute.outstanding.add(d.outstanding);
            minute.pool_lookups.add(p.lookups.load(Ordering::Relaxed));
            minute.pool_active.add(p.active.load(Ordering::Relaxed));
            (minute.wanted_lookups).add(p.wanted_lookups.load(Ordering::Relaxed));
            minute.sample_frontier.add(d.sample_frontier);
            minute.sample_cooling.add(d.sample_cooling);
            self.sample_backlog(p);
            if sec % 60 == 0 {
                minute.samples_sent = d.samples_sent - last_samples;
                last_samples = d.samples_sent;
                let t = self.totals(&d, p);
                minute.admitted = t.admitted - last.admitted;
                minute.rejected = t.rejected - last.rejected;
                minute.completed = t.completed - last.completed;
                minute.peers_found = t.peers_found - last.peers_found;
                minute.fetch_started = t.fetch_started - last.fetch_started;
                minute.fetched = t.fetched - last.fetched;
                minute.stored = t.stored - last.stored;
                minute.harvested = t.harvested - last.harvested;
                minute.queries_out = t.queries_out - last.queries_out;
                minute.timeouts = t.timeouts - last.timeouts;
                minute.lookup_queries = t.lookup_queries - last.lookup_queries;
                minute.residence_millis = t.residence_millis - last.residence_millis;
                minute.ended_by = std::array::from_fn(|i| t.ended_by[i] - last.ended_by[i]);
                minute.ended = minute.ended_by.iter().sum();
                minute.deadlines = t.deadlines - last.deadlines;
                minute.wanted_ended = t.wanted_ended - last.wanted_ended;
                minute.wanted_stored = t.wanted_stored - last.wanted_stored;
                last = t;
                out.push(std::mem::take(&mut minute));
            }
        }
        out
    }

    /// Notes a change of the pool's backlog regime, dated as the pool dates
    /// it: a backlog from when its oldest waiter was queued.
    fn sample_backlog(&self, p: &PoolStats) {
        let now = T0 + Instant::now().duration_since(self.start).as_secs() as i64;
        let in_backlog = p.admission_backlog.load(Ordering::Relaxed) == 1;
        let mut b = self.backlog.lock().expect("backlog lock");
        let (b, noticed) = &mut *b;
        if b.last().map_or(in_backlog, |&(_, s)| s != in_backlog) {
            let oldest = p.admission_oldest_wait_secs.load(Ordering::Relaxed) as i64;
            let at = if in_backlog { now - oldest } else { now };
            let at = b.last().map_or(at, |&(last, _)| at.max(last));
            b.push((at, in_backlog));
            noticed.push(now);
        }
    }

    /// Pool counters at the measurement boundary.
    pub fn pool_end(&self) -> PoolEnd {
        let p = self.pool.stats();
        let l = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let sum = |a: &[AtomicU64]| a.iter().map(l).sum::<u64>();
        PoolEnd {
            lookup_unaccepted: l(&p.lookup_unaccepted),
            evicted_service: std::array::from_fn(|i| l(&p.evicted_service[i])),
            admission: [
                sum(&p.admission_waits),
                p.admission_grants.iter().map(|g| sum(g)).sum(),
                sum(&p.admission_refusals),
                l(&p.admission_holds),
            ],
            stream_batches: l(&p.stream_batches),
            stream_terminals: std::array::from_fn(|i| l(&p.stream_terminals[i])),
            stream_first_fetch_millis: l(&p.stream_first_fetch_millis),
            stream_first_fetches: l(&p.stream_first_fetches),
        }
    }

    /// Stops everything: the pool and the glue, then the node (a clean
    /// shutdown, which commits the restart proof), then the network.
    pub async fn stop(self) -> Stopped {
        let _ = self.pool_stop.send(true);
        let _ = self.stop_tx.send(true);
        let queued = self.pool_task.await.expect("pool task");
        let dropped = self.glue_task.await.expect("glue task");
        self.node.shutdown().await.expect("node shutdown");
        let (net, port) = self.net_task.await.expect("net task");
        let _ = self.writer_task.await;
        Stopped {
            dht: testing::stats(&self.handle),
            queued,
            dropped,
            net,
            port,
            fetched: self.pool.stats().fetched.load(Ordering::Relaxed),
            funnel_fetched: self.funnel.total(Stage::Fetched, None),
            stored: self.stored.load(Ordering::Relaxed),
        }
    }
}

pub async fn run(s: &Scenario) -> Report {
    // The node runs on this thread's runtime, so the guard covers it.
    let _capacity = s
        .sampler_capacity
        .map(lodestar_dht::node::testing::SamplerCapacity::set);
    let start = Instant::now();
    let mut seeds = Rng::new(s.seed);
    let (net_seed, node_seed, fetch_seed) = (seeds.next_u64(), seeds.next_u64(), seeds.next_u64());
    let me = SocketAddr::from(ME);
    let (mut net, bootstrap) = Net::build(&s.net, &s.swarm, net_seed, me, start);
    let (mut waiting, mut wanted) = (Vec::new(), Vec::new());
    if let Some(i) = s.imports {
        let seed = |of: u64| hash(&[net_seed, of]);
        waiting = net.add_hashes(&s.swarm, i.backlog, seed(1));
        wanted = net.add_hashes(&s.swarm, i.wanted, seed(2));
    }
    let live = net.live_hashes();
    let (held, distinct) = net.sample_overlap();

    let mut dht = Config {
        intensity: s.intensity,
        bootstrap: bootstrap.iter().map(|a| a.to_string()).collect(),
        state_path: None,
        sample_start_delay: Some(Duration::ZERO),
        save_every: Duration::from_secs(1 << 30),
        ..Config::default()
    };
    let mut pool_cfg = s.pool.clone();
    s.switches.apply(&mut dht, &mut pool_cfg);

    let keep = std::env::var_os("CRAWLER_SIM_LOG").is_some();
    let log = Arc::new(Mutex::new(Log::new(start, keep)));
    let mut text = header(s, live, held, distinct);
    let seeds = Seeds {
        node: node_seed,
        fetch: fetch_seed,
    };
    if let Some(r) = s.restart {
        return crate::restart::run(s, r, dht, pool_cfg, net, seeds, log, start, text).await;
    }

    let window = 2 * wanted_ceiling(&pool_cfg) as u64;
    let restore = waiting.into_iter().map(|info_hash| QueuedKey {
        info_hash,
        source: SourceId::new(1).expect("valid source id"),
        cohort: T0 / 3600,
        strategy: strategy(Source::Sample),
        priority: 0,
        attempts: 0,
        private_source: false,
        held: None,
    });
    let leg = Leg::start(
        dht,
        pool_cfg,
        s.swarm.fetch,
        net,
        seeds,
        &log,
        start,
        restore.collect(),
    );
    if !wanted.is_empty() {
        tokio::spawn(feed(
            wanted,
            window,
            leg.pool.clone(),
            leg.wanted_stored.clone(),
            leg.discoveries.clone(),
        ));
    }
    let minutes = leg.minutes(start, s.minutes).await;

    // Measure at the boundary, then stop everything.
    let dht_final = leg.node.stats();
    let warm = start + Duration::from_secs(WARMUP_MINUTES as u64 * 60);
    let lookup_ms = leg
        .node
        .residences()
        .into_iter()
        .filter(|(at, _)| *at >= warm)
        .map(|(_, ms)| ms)
        .collect();
    let stored_at_end = leg.stored.load(Ordering::Relaxed);
    let pool_end = leg.pool_end();
    write_minutes(&mut text, &minutes);
    if s.ledger {
        write_ledger(&mut text, &ledger(&minutes));
    }
    write_totals(&mut text, &dht_final, leg.pool.stats(), &leg.funnel);
    let latency = std::mem::take(&mut *leg.latency.lock().expect("latency lock"));
    let (backlog, backlog_noticed) =
        std::mem::take(&mut *leg.backlog.lock().expect("backlog lock"));
    let end = leg.stop().await;
    conservation(&dht_final, end.fetched, end.funnel_fetched, end.stored);
    write_net(&mut text, &end.net.stats, end.dropped, end.queued.len());
    Report {
        asks: end.net.asks,
        lookup_ms,
        latency,
        backlog,
        backlog_noticed,
        ..finish(
            text,
            &log,
            dht_final,
            end.net.stats,
            stored_at_end,
            &minutes,
            pool_end,
        )
    }
}

/// The outcome log's digest, the fingerprint, and the report.
pub fn finish(
    mut text: String,
    log: &Mutex<Log>,
    dht: StatsSnapshot,
    net: NetStats,
    stored: u64,
    minutes: &[Minute],
    pool: PoolEnd,
) -> Report {
    let mut log = log.lock().expect("log lock");
    let _ = writeln!(
        text,
        "\noutcome_log events={} fnv64={:016x}",
        log.events, log.fnv.0
    );
    let _ = writeln!(text, "fingerprint={:016x}", hash(&[log.fnv.0, stored]));
    Report {
        text,
        log: log.take_lines(),
        dht,
        net,
        stored,
        steady_stored: steady(minutes, |m| m.stored),
        pool,
        ledger: ledger(minutes),
        sampling: minutes
            .iter()
            .map(|m| SamplingMinute {
                samples: m.samples_sent,
                frontier: m.sample_frontier.mean(),
                cooling: m.sample_cooling.mean(),
            })
            .collect(),
        share: Share::of(minutes),
        asks: Vec::new(),
        lookup_ms: Vec::new(),
        latency: Vec::new(),
        backlog: Vec::new(),
        backlog_noticed: Vec::new(),
    }
}

/// Counters that must agree in every run, whatever a candidate changes.
pub fn conservation(d: &StatsSnapshot, fetched: u64, funnel_fetched: i64, stored: u64) {
    // After shutdown every fetch has reached the writer.
    assert_eq!(fetched, stored, "fetched vs stored");
    assert_eq!(
        funnel_fetched, fetched as i64,
        "funnel Fetched vs PoolStats::fetched"
    );
    // Every admitted request ends once at most: completed, cancelled
    // while active (exclusive since CR-0f) or dropped while queued. The
    // harness never starts legacy `get_peers` lookups, which also count
    // as completed.
    let done = d.lookups_completed + d.peer_cancelled + d.peer_queued_dropped.iter().sum::<u64>();
    assert!(
        d.peer_admitted >= done,
        "admitted {} < done {done}",
        d.peer_admitted
    );
    // The active/queued gauges refresh on the 1 s tick, so at the boundary
    // they may still count up to the slots (32, or more with CR-1c's
    // `dht.preset_slots`) that have since finished.
    let held = d.peer_active + d.peer_queued;
    let slots = d.ledger.slots_capacity;
    assert!(
        d.peer_admitted + slots >= done + held,
        "admitted {} < done {done} + held {held} - {slots}",
        d.peer_admitted
    );
}

/// The per-minute mean of `f` after warmup.
pub fn steady(minutes: &[Minute], f: fn(&Minute) -> u64) -> f64 {
    let steady = minutes.get(WARMUP_MINUTES..).unwrap_or_default();
    steady.iter().map(f).sum::<u64>() as f64 / steady.len().max(1) as f64
}

/// The ledger over the minutes after warmup, from the node's own
/// CR-LEDGER counters and the per-second slot gauge.
pub fn ledger(minutes: &[Minute]) -> Ledger {
    let steady = minutes.get(WARMUP_MINUTES..).unwrap_or_default();
    let sum = |f: fn(&Minute) -> u64| steady.iter().map(f).sum::<u64>() as f64;
    let secs = 60.0 * steady.len().max(1) as f64;
    let admitted = sum(|m| m.admitted).max(1.0);
    let slots = sum(|m| m.dht_active.sum) / secs;
    let admitted_per_s = sum(|m| m.admitted) / secs;
    let queries = sum(|m| m.queries_out);
    let ended = sum(|m| m.ended);
    Ledger {
        slots,
        admitted_per_s,
        w: slots * secs / admitted,
        w_residence: sum(|m| m.residence_millis) / 1000.0 / ended.max(1.0),
        q: sum(|m| m.lookup_queries) / ended.max(1.0),
        q_all: queries / admitted,
        y: sum(|m| m.stored) / admitted,
        fetches: sum(|m| m.fetch_started) / admitted,
        found: sum(|m| m.peers_found) / admitted,
        stored_per_min: sum(|m| m.stored) * 60.0 / secs,
        queries_per_s: queries / secs,
        outstanding: sum(|m| m.outstanding.sum) / secs,
        unanswered: sum(|m| m.timeouts) / queries.max(1.0),
        deadlines_per_completed: sum(|m| m.deadlines) / sum(|m| m.completed).max(1.0),
        ended_share: std::array::from_fn(|i| {
            steady.iter().map(|m| m.ended_by[i]).sum::<u64>() as f64 / ended.max(1.0)
        }),
    }
}

/// One figure a line, each named after the CR-LEDGER metric (or ratio of
/// metrics) it stands for, then what the sim reads it from.
pub fn write_ledger(t: &mut String, l: &Ledger) {
    let _ = writeln!(
        t,
        "\n# capacity ledger after {WARMUP_MINUTES} warmup min, named after CR-LEDGER's metrics (README, \"The calibrated scenario\")"
    );
    for (name, v, from) in [
        (
            "lookup_slots_occupied",
            format!("{:.2}", l.slots),
            "L: peer_active each second, of lookup_slots_capacity=32",
        ),
        (
            "peer_admitted_per_s",
            format!("{:.3}", l.admitted_per_s),
            "λ",
        ),
        ("W_little", format!("{:.2}s", l.w), "L / λ, CR-0's method"),
        (
            "lookup_residence_seconds_total/lookup_ended_total",
            format!("{:.2}s", l.w_residence),
            "W per ended lookup, every reason",
        ),
        (
            "queries_sent_total{purpose=peer_lookup|hint}/lookup_ended_total",
            format!("{:.1}", l.q),
            "q",
        ),
        (
            "queries_out_total/admitted",
            format!("{:.1}", l.q_all),
            "q_all",
        ),
        (
            "stored/admitted",
            format!("{:.3}", l.y),
            "y: what reached the writer",
        ),
        (
            "fetches/admitted",
            format!("{:.2}", l.fetches),
            "peers tried",
        ),
        (
            "peers_found/admitted",
            format!("{:.3}", l.found),
            "lookups that found peers",
        ),
        ("stored/min", format!("{:.2}", l.stored_per_min), ""),
        ("queries_out_total/s", format!("{:.1}", l.queries_per_s), ""),
        (
            "outstanding",
            format!("{:.1}", l.outstanding),
            "mean, each second",
        ),
        (
            "timeouts/queries_out",
            format!("{:.3}", l.unanswered),
            "unanswered",
        ),
        (
            "lookup_deadlines/completed",
            format!("{:.2}", l.deadlines_per_completed),
            "includes find_node and non-owned get_peers lookups",
        ),
    ] {
        let note = if from.is_empty() {
            String::new()
        } else {
            format!("  ({from})")
        };
        let _ = writeln!(t, "{name}={v}{note}");
    }
    for (why, share) in LedgerEnd::ALL.iter().zip(l.ended_share) {
        let _ = writeln!(
            t,
            "lookup_ended_total{{reason={}}}={share:.3}  (share of ends)",
            why.as_str()
        );
    }
}

fn header(s: &Scenario, live: usize, held: usize, distinct: usize) -> String {
    let mut t = String::new();
    let _ = writeln!(t, "# crawler-sim scenario `{}`", s.name);
    let _ = writeln!(
        t,
        "# Golden output. Regenerate: CRAWLER_SIM_BLESS=1 cargo test -p lodestar-crawler-sim --test sim"
    );
    let _ = writeln!(
        t,
        "seed={} minutes={} intensity={:?} switches={}",
        s.seed,
        s.minutes,
        s.intensity,
        s.switches.describe()
    );
    if let Some(r) = s.restart {
        let _ = writeln!(
            t,
            "restart: leg1_minutes={} gap={}s safe_restart={}",
            r.leg1_minutes, r.gap_s, r.safe_restart
        );
    }
    let n = &s.net;
    let _ = writeln!(
        t,
        "net: nodes={} dead={}‰ loss={}‰ error={}‰ rate_limit={:?} latency={}+U({})ms slow={}‰@{}ms bep51={}‰ interval={}s sample_size={}",
        n.nodes,
        n.dead_permille,
        n.loss_permille,
        n.error_permille,
        n.rate_limit_qps,
        n.latency.base_ms,
        n.latency.jitter_ms,
        n.latency.slow_permille,
        n.latency.slow_ms,
        n.bep51_permille,
        n.sample_interval_s,
        n.sample_size
    );
    if n.samplers_hold {
        let _ = writeln!(t, "net: samplers_hold=true");
    }
    if n.stale_permille > 0 || n.near_known_permille < 1_000 || n.nodes_with_values {
        let _ = writeln!(
            t,
            "net: stale={}‰ stale_known={}‰ near_known={}‰ nodes_with_values={}",
            n.stale_permille, n.stale_known_permille, n.near_known_permille, n.nodes_with_values
        );
    }
    if let Some(c) = s.sampler_capacity {
        let _ = writeln!(t, "node: sampler_capacity={c}");
    }
    if n.shared_ip_permille > 0 || n.bep42_permille > 0 {
        let _ = writeln!(
            t,
            "net: shared_ip={}‰ bep42={}‰",
            n.shared_ip_permille, n.bep42_permille
        );
    }
    let w = &s.swarm;
    let _ = writeln!(
        t,
        "swarm: catalogue={} live={} held={} distinct_held={} max_peers={}",
        w.catalogue, live, held, distinct, w.max_peers
    );
    let f = &w.fetch;
    let _ = writeln!(
        t,
        "fetch: unreachable={}‰ ok={}‰@{}ms slow={}‰@{}ms refuse={}‰@{}ms connect_timeout={}ms timeout={}ms",
        f.unreachable_permille,
        f.success_permille,
        f.success_ms,
        f.slow_permille,
        f.slow_ms,
        f.refuse_permille,
        f.refuse_ms,
        f.connect_timeout_ms,
        f.timeout_ms
    );
    let p = &s.pool;
    let _ = writeln!(
        t,
        "pool: sockets={} per_ip={} max_pending={} max_lookups={} lookup_wait={:?} retry_backoff={:?} max_attempts={}",
        p.max_sockets,
        p.per_ip,
        p.max_pending,
        p.max_lookups,
        p.lookup_wait,
        p.retry_backoff,
        p.max_attempts
    );
    t
}

/// Minutes before this are warmup: the first BEP 51 sweep and its
/// synchronized retries. The steady-state line averages the rest.
const WARMUP_MINUTES: usize = 3;

pub fn write_minutes(t: &mut String, minutes: &[Minute]) {
    let _ = writeln!(
        t,
        "\n# per minute: counter deltas; gauges sampled each second as mean/max\nmin admitted rejected completed peers_found fetch_started fetched stored harvested dht_active dht_queued pool_lookups pool_active"
    );
    let g = |g: Gauge| format!("{}/{}", g.sum / 60, g.max);
    for (i, m) in minutes.iter().enumerate() {
        let _ = writeln!(
            t,
            "{:>3} {} {} {} {} {} {} {} {} {} {} {} {}",
            i + 1,
            m.admitted,
            m.rejected,
            m.completed,
            m.peers_found,
            m.fetch_started,
            m.fetched,
            m.stored,
            m.harvested,
            g(m.dht_active),
            g(m.dht_queued),
            g(m.pool_lookups),
            g(m.pool_active)
        );
    }
    let mean = |f: fn(&Minute) -> u64| steady(minutes, f);
    let _ = writeln!(
        t,
        "steady (after {WARMUP_MINUTES} warmup min), per min: admitted={:.1} rejected={:.1} completed={:.1} fetched={:.1} stored={:.1}",
        mean(|m| m.admitted),
        mean(|m| m.rejected),
        mean(|m| m.completed),
        mean(|m| m.fetched),
        mean(|m| m.stored)
    );
}

pub fn write_totals(t: &mut String, d: &StatsSnapshot, p: &PoolStats, funnel: &FunnelCounts) {
    let _ = writeln!(
        t,
        "\n# DHT node stats at the end (node::StatsSnapshot), one per line"
    );
    // An explicit list, not `Debug`: a candidate adding a counter must not
    // move the golden with its switch off (a new `name=0` line is ignored).
    let dht = [
        ("packets_in", d.packets_in),
        ("packets_out", d.packets_out),
        ("malformed_in", d.malformed_in),
        ("queries_in", d.queries_in),
        ("responses_in", d.responses_in),
        ("errors_in", d.errors_in),
        ("queries_out", d.queries_out),
        ("timeouts", d.timeouts),
        ("throttled", d.throttled),
        ("send_errors", d.send_errors),
        ("spoofed", d.spoofed),
        ("routing_nodes", d.routing_nodes),
        ("outstanding", d.outstanding),
        ("harvested_sample", d.harvested_sample),
        ("harvest_dropped", d.harvest_dropped),
        ("lookups_completed", d.lookups_completed),
        ("samples_sent", d.samples_sent),
        ("sample_failures", d.sample_failures),
        ("sample_cooling", d.sample_cooling),
        ("sample_inflight", d.sample_inflight),
        ("sample_stale", d.sample_stale),
        ("sample_frontier", d.sample_frontier),
        ("sample_deferred", d.sample_deferred),
        ("peer_admitted", d.peer_admitted),
        ("peer_rejected", d.peer_rejected),
        ("peer_rejected_capacity", d.peer_rejected_capacity),
        ("peer_rejected_paused", d.peer_rejected_paused),
        ("peer_rejected_caller_closed", d.peer_rejected_caller_closed),
        ("peer_ack_failed", d.peer_ack_failed),
        ("peer_command_full", d.peer_command_full),
        ("peer_command_closed", d.peer_command_closed),
        ("peer_cancelled", d.peer_cancelled),
        (
            "peer_queued_dropped_caller_closed",
            d.peer_queued_dropped[0],
        ),
        ("peer_queued_dropped_paused", d.peer_queued_dropped[1]),
        ("peer_active", d.peer_active),
        ("peer_queued", d.peer_queued),
        ("lookup_scheduled", d.lookup_scheduled),
        ("lookup_deadlines", d.lookup_deadlines),
        ("denied", d.denied),
    ];
    for (name, v) in dht {
        let _ = writeln!(t, "{name}={v}");
    }
    let l = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    let _ = writeln!(t, "\n# fetch pool stats at the end (PoolStats)");
    let _ = writeln!(
        t,
        "pending={} active={} waiting={} lookups={} lookup_backlog={}",
        l(&p.pending),
        l(&p.active),
        l(&p.waiting),
        l(&p.lookups),
        l(&p.lookup_backlog)
    );
    let _ = writeln!(
        t,
        "fetched={} duplicates={} finder_full={} finder_closed={} lookup_unaccepted={} retry_unaccepted={}",
        l(&p.fetched),
        l(&p.duplicates),
        l(&p.finder_full),
        l(&p.finder_closed),
        l(&p.lookup_unaccepted),
        l(&p.retry_unaccepted)
    );
    let kinds = [
        FailureKind::Unreachable,
        FailureKind::TimedOut,
        FailureKind::Refused,
        FailureKind::EncryptionFailed,
        FailureKind::Invalid,
        FailureKind::Oversize,
        FailureKind::HashMismatch,
    ];
    let failures: Vec<String> = kinds
        .iter()
        .map(|k| format!("{k:?}={}", p.failure_count(*k)))
        .collect();
    let _ = writeln!(t, "failures: {}", failures.join(" "));
    let losses = [
        Loss::NoPeers,
        Loss::TimedOut,
        Loss::Refused,
        Loss::EncryptionFailed,
        Loss::Oversize,
        Loss::Invalid,
        Loss::Blocked,
        Loss::Evicted,
        Loss::GaveUp,
        Loss::Unreachable,
    ];
    let lost: Vec<String> = losses
        .iter()
        .map(|loss| format!("{loss:?}={}", p.lost_count(*loss)))
        .collect();
    let _ = writeln!(t, "lost: {}", lost.join(" "));
    let service: Vec<String> = ["unaccepted", "lookup", "peers", "fetch"]
        .iter()
        .zip(&p.evicted_service)
        .map(|(n, c)| format!("{n}={}", l(c)))
        .collect();
    let _ = writeln!(t, "evicted_service: {}", service.join(" "));
    // Coordinated admission (CR-ADM). One counter a line, so with the
    // switch off they're new zero counters the goldens ignore.
    let sum = |a: &[std::sync::atomic::AtomicU64]| a.iter().map(l).sum::<u64>();
    for (name, v) in [
        ("admission_waits", sum(&p.admission_waits)),
        ("admission_wait_cancelled", sum(&p.admission_wait_cancelled)),
        ("admission_wakeups", l(&p.admission_wakeups)),
        (
            "admission_grants",
            p.admission_grants.iter().map(|g| sum(g)).sum(),
        ),
        ("admission_refusals", sum(&p.admission_refusals)),
        ("admission_holds", l(&p.admission_holds)),
        ("admission_permit_returns", sum(&p.admission_permit_returns)),
        (
            "dht_permit_returns",
            d.peer_permit_returns.iter().sum::<u64>(),
        ),
        // Streaming peers (CR-1a-S), likewise.
        ("stream_batches", l(&p.stream_batches)),
        ("stream_peers_capped", l(&p.stream_peers_capped)),
        ("stream_terminals", sum(&p.stream_terminals)),
        ("stream_source_failed", l(&p.stream_terminals[3])),
        ("stream_first_fetches", l(&p.stream_first_fetches)),
        ("stream_first_fetch_millis", l(&p.stream_first_fetch_millis)),
        ("dht_stream_batches", d.peer_stream_batches),
        ("dht_stream_backpressure", d.peer_stream_backpressure),
        ("dht_stream_seen_full", d.peer_stream_seen_full),
        (
            "dht_stream_terminals",
            d.peer_stream_terminals.iter().sum::<u64>(),
        ),
        ("dht_stream_first_batches", d.peer_stream_first_batches),
        (
            "dht_stream_first_batch_millis",
            d.peer_stream_first_batch_millis,
        ),
    ] {
        let _ = writeln!(t, "{name}={v}");
    }
    let stages = [
        Stage::Harvested,
        Stage::PeerFound,
        Stage::Fetched,
        Stage::Lost,
    ];
    let funnel: Vec<String> = stages
        .iter()
        .map(|s| format!("{s:?}={}", funnel.total(*s, None)))
        .collect();
    let _ = writeln!(t, "funnel: {}", funnel.join(" "));
}

pub fn write_net(t: &mut String, n: &NetStats, glue_dropped: u64, queued_at_end: usize) {
    let _ = writeln!(t, "\n# scripted network");
    let _ = writeln!(
        t,
        "queries={} ping={} find_node={} get_peers={} sample={} other={}",
        n.queries, n.ping, n.find_node, n.get_peers, n.sample, n.other
    );
    let _ = writeln!(
        t,
        "to_dead={} to_unknown={} lost={} rate_limited={} errors={} unsupported={} sample_early={} replies={} values_replies={}",
        n.to_dead,
        n.to_unknown,
        n.lost,
        n.rate_limited,
        n.errors,
        n.unsupported,
        n.sample_early,
        n.replies,
        n.values_replies
    );
    let _ = writeln!(
        t,
        "discoveries_dropped={glue_dropped} pool_queue_at_end={queued_at_end}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ledger leaves warmup out and reads `W` by Little's law.
    #[test]
    fn ledger_skips_warmup_and_applies_littles_law() {
        let minute = |admitted: u64, active: u64| Minute {
            admitted,
            stored: admitted / 6,
            lookup_queries: admitted * 25,
            ended: admitted,
            ended_by: {
                let mut by = [0; LedgerEnd::ALL.len()];
                by[LedgerEnd::Deadline as usize] = admitted;
                by
            },
            queries_out: admitted * 60,
            timeouts: admitted * 20,
            dht_active: Gauge {
                sum: active * 60,
                max: active,
            },
            ..Minute::default()
        };
        let mut minutes: Vec<Minute> = (0..WARMUP_MINUTES).map(|_| minute(1_000, 1)).collect();
        minutes.extend((0..2).map(|_| minute(78, 30)));
        let l = ledger(&minutes);
        assert_eq!(l.slots, 30.0);
        assert!((l.admitted_per_s - 1.3).abs() < 1e-9);
        assert!((l.w - 30.0 / 1.3).abs() < 1e-9);
        assert_eq!((l.q, l.q_all, l.y), (25.0, 60.0, 13.0 / 78.0));
        assert!((l.unanswered - 1.0 / 3.0).abs() < 1e-9);
        // Nothing admitted: finite, not NaN.
        let none = ledger(&(0..5).map(|_| minute(0, 0)).collect::<Vec<_>>());
        assert!(none.w.is_finite() && none.q.is_finite());
        assert_eq!(l.ended_share[LedgerEnd::Deadline as usize], 1.0);
    }
}
