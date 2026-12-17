//! The coordinator's ingest budget with remote workers, and single-machine
//! parity (WK-G; architecture §19.8 and §3's "Coordinator ingest" row:
//! "≥ 1,000 new verified torrents/s sustained (commit + index)"; owner
//! §1.6.5).
//!
//! **Remote ingest.** Four simulated workers hand the coordinator's intake
//! sealed `Results` batches, as their sessions do (`RemoteSink`, the
//! server's `InboundSink`). Every key is leased to its worker first, as a
//! grant does, and every batch is prepared and sealed before the clock
//! starts, so only the coordinator's work is timed: opening and
//! re-judging each record, the coordinator's own enrichment (it never
//! keeps a worker's), the store's commit and the live search index
//! following it. The rate is taken from 10% to 99% stored and indexed,
//! so the start-up isn't in it: the sustained rate. **Each run starts
//! from an empty store and index**, so it measures the commit path, not
//! a coordinator already holding a corpus (bigger B-trees, index merges):
//! M8-PERF-3 re-measures at scale in `bench-10m`.
//!
//! **Parity** (§19.8 "single-machine parity", plan WK-G): the built-in
//! worker's own path (pool, fetch, prepare, writer, index) with
//! `remote_workers` on and no worker joined, against workers off, in
//! five interleaved pairs in one sitting. The runner's threshold
//! (2026-12-13): the median of the five on/off ratios is at least 95%.
//! "On" here is the pipeline's side of "Allow workers"
//! (`PipelineConfig::remote_workers`: the remote intake, Q7's late-result
//! record, re-verification's refetch). The binary's cluster module (the
//! bound `ClusterServer`, its ticks, the have-filter observer) isn't in
//! the arm: a bench can't link the bin-only `lodestar` crate.
//!
//! The ≤ 3 KB median record size is gated on its golden corpus by
//! `crates/pipeline/tests/wire.rs` (`results_median_is_at_most_3_kb_on_the_golden_corpus`); the
//! grant latency by `cluster_grant_latency.rs`; the worker's RSS by
//! `crates/lodestar/tests/worker_rss.rs`.
//!
//! The smoke tests run in the workspace run and check only that
//! everything lands. The measurements are ignored there: run them in
//! release, where the budgets apply:
//!
//! ```text
//! cargo test --release -p lodestar-bench --test cluster_ingest -- --ignored --nocapture
//! ```

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_bench::synth::Generator;
use lodestar_cluster::proto::Payload;
use lodestar_cluster::{BatchAnswer, Claim, Claimed, InboundSink, StoredKeys, WorkerId};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::remote::{Clocks, NoStanding, SinkParts};
use lodestar_pipeline::wire::filter_snapshot::{SealedRecord, WireKey, WireKeys};
use lodestar_pipeline::wire::{ResultRecord, ResultsBatch};
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_search::{LiveConfig, Ranking, Serving, ServingConfig};
use lodestar_sources::{
    BoxFuture, Consent, Fetcher, Found, Kind, Manifest, Network, PluginError, Priority, Risk,
    SourceCtx, SourcePlugin,
};
use lodestar_store::{HotColumns, SourceId, Store, StoreConfig};

/// The §3 budget, torrents per second.
const BUDGET: f64 = 1_000.0;
/// Simulated workers.
const WORKERS: u32 = 4;
/// Records per `Results` batch: the codec's cap.
const BATCH: usize = 1024;
/// The runner's parity threshold: on ≥ 95% of off.
const PARITY: f64 = 0.95;

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// The live index on the store, as `serve` runs it, with the gate's
/// searchable count following its commits.
fn open_serving(dir: &std::path::Path, store: &mut Store) -> (Serving, Arc<HotColumns>) {
    let db = dir.join("lodestar.db");
    let (hot, _) = lodestar_pipeline::open_hot(store, dir).unwrap();
    let hot = Arc::new(hot);
    let serving = Serving::open_or_rebuild(
        &dir.join("index"),
        &db,
        ServingConfig {
            live: LiveConfig::default(),
            ranking: Ranking {
                hot: Some(hot.clone()),
                ..Ranking::default()
            },
            ..ServingConfig::default()
        },
    )
    .unwrap();
    (serving, hot)
}

/// The sustained rate: how many torrents were stored and indexed between
/// the 10% and 99% marks, and how long that took.
struct Window {
    /// Torrents per second over the window.
    rate: f64,
    /// Torrents stored and indexed within it.
    counted: u64,
}

/// Waits until 99% of `torrents` are stored and indexed, and measures
/// the rate from the 10% mark to there, so the start-up isn't in it.
async fn timed(pipeline: &Pipeline, serving: &Serving, torrents: u64) -> Window {
    // Scaled to the run: a stall in a smoke fails in a minute, not 15.
    let deadline = Instant::now() + Duration::from_secs((torrents / 100).clamp(60, 900));
    let mut from = None;
    loop {
        let stored = pipeline.writer_stats().stored.load(Ordering::Relaxed);
        let indexed = serving.stats().indexed.load(Ordering::Relaxed);
        let done = stored.min(indexed);
        if from.is_none() && done >= torrents / 10 {
            from = Some((Instant::now(), done));
        }
        if done >= torrents * 99 / 100 {
            let (t, n) = from.unwrap();
            let counted = done - n;
            return Window {
                rate: counted as f64 / t.elapsed().as_secs_f64().max(1e-3),
                counted,
            };
        }
        assert!(
            Instant::now() < deadline,
            "stalled: {stored} of {torrents} stored, {indexed} indexed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ── Remote ingest ───────────────────────────────────────────────────────

/// The store check, on a reader of its own (as `serve`'s is).
struct Reader(Mutex<Store>);
impl StoredKeys for Reader {
    fn stored(&self, keys: &[InfoHash]) -> Vec<bool> {
        let r = self.0.lock().unwrap();
        keys.iter().map(|k| r.find(k).unwrap().is_some()).collect()
    }
}

/// No worker's clock is off.
struct InSync;
impl Clocks for InSync {
    fn offset_ms(&self, _: WorkerId) -> i64 {
        0
    }
}

/// The day's wire key the simulated workers seal with.
fn wire_key() -> WireKey {
    WireKey::new(1, [7; 32])
}

/// `torrents` synthetic records, leased to the workers in turn and sealed
/// in batches: (worker, payload).
fn prepared_batches(
    pipeline: &Pipeline,
    worker_store: &Store,
    torrents: u64,
    seed: u64,
) -> Vec<(WorkerId, Payload)> {
    let authority = pipeline.monitor().lease_authority().clone();
    let source = SourceId::new(1).unwrap();
    let mut generator = Generator::new(seed);
    let mut preparer = worker_store.preparer();
    let mut per_worker: HashMap<u32, Vec<SealedRecord>> = HashMap::new();
    let mut out = Vec::new();
    let mut next_batch = 1;
    for n in 0..torrents {
        let t = generator.next_torrent();
        let Ok(info) = Info::parse(&t.info) else {
            continue;
        };
        // A record with a second swarm hash goes to the built-in worker;
        // this measures remote commits.
        if info.v1.is_some()
            && info
                .v2
                .is_some_and(|v2| v2.truncated() != info.primary_hash())
        {
            continue;
        }
        let w = WorkerId(1 + (n % u64::from(WORKERS)) as u32);
        let key = info.primary_hash();
        let claim = Claim {
            key,
            source,
            strategy: 0,
            at: now() - 1,
        };
        let token = match authority.claim_batch(w, &[claim], now(), None, None)[0] {
            BatchAnswer::Claimed {
                claimed: Claimed::Granted(t),
                ..
            } => t,
            // A synthetic duplicate: skipped, as a worker's claim would be.
            _ => continue,
        };
        let torrent = preparer.prepare(&info, None).unwrap();
        let record = ResultRecord {
            key,
            token,
            torrent,
            sources: 1,
            metadata_at: now(),
            action: None,
            rule_version: 0,
            fix: None,
            private_source: false,
            source_adult: false,
        };
        let sealed = SealedRecord::seal(&record, &wire_key(), w).unwrap();
        let pending = per_worker.entry(w.0).or_default();
        pending.push(sealed);
        if pending.len() == BATCH {
            out.extend(
                encode(&mut next_batch, std::mem::take(pending))
                    .into_iter()
                    .map(|p| (w, p)),
            );
        }
    }
    for (w, pending) in per_worker {
        if !pending.is_empty() {
            out.extend(
                encode(&mut next_batch, pending)
                    .into_iter()
                    .map(|p| (WorkerId(w), p)),
            );
        }
    }
    out
}

/// `sealed` as `Results` payloads, split in halves until each fits the
/// wire's cap (`MAX_OPAQUE`), as a worker's runtime splits them.
fn encode(next: &mut u64, sealed: Vec<SealedRecord>) -> Vec<Payload> {
    let rb = ResultsBatch {
        batch: *next,
        records: Vec::new(),
    };
    match rb.encode_with(&sealed) {
        Ok(bytes) if bytes.len() <= lodestar_cluster::proto::MAX_OPAQUE => {
            *next += 1;
            vec![Payload {
                batch: rb.batch,
                bytes,
            }]
        }
        _ => {
            assert!(sealed.len() > 1, "one record over the wire's cap");
            let mut first = sealed;
            let rest = first.split_off(first.len() / 2);
            let mut out = encode(next, first);
            out.extend(encode(next, rest));
            out
        }
    }
}

struct Ingest {
    /// The sustained rate ([`timed`]).
    window: Window,
    /// Torrents stored by the end.
    torrents: u64,
}

impl Ingest {
    fn per_sec(&self) -> f64 {
        self.window.rate
    }

    /// For a measurement: the window covered at least half the run, so
    /// the rate isn't from a handful of polls.
    fn covered(&self, torrents: u64) {
        assert!(
            self.window.counted >= torrents / 2,
            "the window counted only {} of {torrents}",
            self.window.counted
        );
    }
}

/// Stores `torrents` synthetic torrents sent by the simulated workers.
async fn remote(torrents: u64) -> Ingest {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let (serving, hot) = open_serving(dir.path(), &mut store);
    let pipeline = Pipeline::start(
        PipelineConfig {
            hot: Some(hot),
            gate_follows_index: true,
            remote_workers: true,
            ..PipelineConfig::default()
        },
        store,
        vec![],
    )
    .await
    .unwrap();
    let gate = pipeline.monitor().gate().clone();
    serving
        .commit_hook()
        .add(move |c| gate.searchable(c.max_torrent_id, c.at as i64));
    let keys = Arc::new(WireKeys::default());
    keys.set(vec![wire_key()]);
    let reader = || Store::open_reader(&db, StoreConfig::default()).unwrap();
    let sink = pipeline.monitor().remote().sink(SinkParts {
        preparer: Mutex::new(reader().preparer()),
        standing: Arc::new(NoStanding),
        keys,
        stored: Arc::new(Reader(Mutex::new(reader()))),
        clocks: Arc::new(InSync),
        hints_allow_private: false,
    });
    let worker_store = Store::open(dir.path().join("worker.db"), StoreConfig::default()).unwrap();
    let batches = prepared_batches(&pipeline, &worker_store, torrents, 11);
    let total: u64 = pipeline.monitor().lease_authority().len() as u64;

    // The workers' sessions, all at once; a batch refused for now
    // (backpressure) is sent again, as a worker's retry tick does. The
    // pause only paces the resend (standards §2).
    // A batch refused for longer than RESEND fails the run: backpressure
    // passes; a permanent refusal is a bug.
    const RESEND: Duration = Duration::from_secs(30);
    let feeder = tokio::spawn(async move {
        let mut queue: std::collections::VecDeque<_> = batches.into();
        let mut refused_since: Option<Instant> = None;
        while let Some((w, p)) = queue.pop_front() {
            if sink.results(w, p.clone()) {
                refused_since = None;
            } else {
                let since = *refused_since.get_or_insert_with(Instant::now);
                assert!(
                    since.elapsed() < RESEND,
                    "the intake refused every batch for {RESEND:?}"
                );
                queue.push_back((w, p));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        sink
    });
    let window = timed(&pipeline, &serving, total).await;
    drop(feeder.await.unwrap());
    // Every record landed, not 99%: all stored and indexed, each one
    // taken and committed, none dropped for any reason.
    let deadline = Instant::now() + Duration::from_secs(60);
    let stats = pipeline.monitor().remote().stats.clone();
    let n = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    loop {
        let stored = pipeline.writer_stats().stored.load(Ordering::Relaxed);
        let indexed = serving.stats().indexed.load(Ordering::Relaxed);
        if stored >= total && indexed >= total && n(&stats.committed) >= total {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "not all landed: {stored} stored, {indexed} indexed, {} committed of {total}",
            n(&stats.committed)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let dropped = [
        ("stale", n(&stats.stale)),
        ("late_refused", n(&stats.late_refused)),
        ("purged", n(&stats.purged)),
        ("clear", n(&stats.clear)),
        ("unopened", n(&stats.unopened)),
        ("refused", n(&stats.refused)),
        ("undecodable", n(&stats.undecodable)),
    ];
    assert!(dropped.iter().all(|(_, c)| *c == 0), "dropped: {dropped:?}");
    assert_eq!((n(&stats.records), n(&stats.committed)), (total, total));
    let stored = pipeline.writer_stats().stored.load(Ordering::Relaxed);
    drop(pipeline.shutdown().await.unwrap());
    Ingest {
        window,
        torrents: stored,
    }
}

// ── Single-machine parity ───────────────────────────────────────────────

static SYNTH: Manifest = Manifest {
    id: "synth",
    name: "Synthetic torrents",
    version: "1",
    kinds: &[Kind::Discovery],
    networks: &[Network::Bt],
    endpoints: &[],
    risk: Risk::Low,
    consent: Consent::None,
    default_priority: Priority::Normal,
    enabled_by_default: true,
    always_adult: false,
    finds_private: false,
};

type Pending = Arc<Mutex<HashMap<InfoHash, Vec<u8>>>>;

/// Emits `total` synthetic keys, each with one (fake) peer.
struct Synth {
    total: u64,
    pending: Pending,
}

impl SourcePlugin for Synth {
    fn manifest(&self) -> &Manifest {
        &SYNTH
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async move {
            let mut generator = Generator::new(7);
            let peer: SocketAddr = "198.51.100.7:6881".parse().expect("addr");
            for _ in 0..self.total {
                let t = generator.next_torrent();
                let Ok(info) = Info::parse(&t.info) else {
                    continue;
                };
                let key = info.primary_hash();
                self.pending.lock().expect("pending").insert(key, t.info);
                ctx.emitter
                    .emit(Found::key(key, 0).with_peers(vec![peer]))
                    .await
                    .map_err(|_| PluginError("closed".into()))?;
            }
            ctx.shutdown.requested().await;
            Ok(())
        })
    }
}

/// Hands back the dictionary the source made.
struct Serves(Pending);

impl Fetcher for Serves {
    fn fetch(
        &self,
        _peer: SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let info = self.0.lock().expect("pending").remove(&key);
        Box::pin(async move {
            let info = info.ok_or(FailureKind::Refused)?;
            Ok(Fetched {
                info,
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            })
        })
    }
}

/// Stores `torrents` through the built-in worker alone, with
/// `remote_workers` as given and no worker joined.
async fn local(torrents: u64, remote_workers: bool) -> Ingest {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    let (serving, hot) = open_serving(dir.path(), &mut store);
    let pending: Pending = Arc::default();
    let pipeline = Pipeline::start_with(
        PipelineConfig {
            hot: Some(hot),
            gate_follows_index: true,
            remote_workers,
            ..PipelineConfig::default()
        },
        store,
        vec![Arc::new(Synth {
            total: torrents,
            pending: pending.clone(),
        })],
        Arc::new(Serves(pending)),
    )
    .await
    .unwrap();
    let gate = pipeline.monitor().gate().clone();
    serving
        .commit_hook()
        .add(move |c| gate.searchable(c.max_torrent_id, c.at as i64));
    let window = timed(&pipeline, &serving, torrents).await;
    let stored = pipeline.writer_stats().stored.load(Ordering::Relaxed);
    drop(pipeline.shutdown().await.unwrap());
    Ingest {
        window,
        torrents: stored,
    }
}

fn median(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

// ── Tests ───────────────────────────────────────────────────────────────

/// Everything the workers send lands: every record taken and committed,
/// all of them stored and indexed, none dropped for any reason (checked
/// inside `remote`). Both parity arms store at least 99%. No timing is
/// asserted (debug builds, shared runners).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cluster_ingest_smoke() {
    let r = remote(3_000).await;
    assert!(r.torrents >= 2_970, "{} stored", r.torrents);
    let off = local(400, false).await;
    let on = local(400, true).await;
    assert!(off.torrents >= 396 && on.torrents >= 396);
    // The local runs are too short for a rate window: not measured.
    println!(
        "smoke: remote {:.0}/s; local off {} and on {} stored (rates not measured)",
        r.per_sec(),
        off.torrents,
        on.torrents
    );
}

/// The §3 budget: three runs of 100,000 torrents from four workers; the
/// median sustained rate is at least 1,000 new verified torrents/s,
/// commit + index.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; run in release"]
async fn coordinator_ingest_budget() {
    let mut rates = Vec::new();
    for run in 1..=3 {
        let r = remote(100_000).await;
        r.covered(100_000);
        println!(
            "remote run {run}: {} stored; {:.0}/s sustained over {} of them",
            r.torrents,
            r.per_sec(),
            r.window.counted
        );
        rates.push(r.per_sec());
    }
    let m = median(&rates);
    println!("coordinator ingest: median {m:.0}/s over {rates:?}");
    assert!(m >= BUDGET, "§3 coordinator ingest: {m:.0}/s < {BUDGET}/s");
}

/// §19.8 single-machine parity: five interleaved pairs of 20,000 torrents
/// through the built-in worker in one sitting, with workers off and with
/// them on and none joined. The order alternates (off then on in odd
/// pairs, on then off in even ones), so an effect of run order doesn't
/// land on one arm every time. The figure is the median of the five
/// on/off ratios; the runner's gate is at least 95%.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; run in release"]
async fn single_machine_parity() {
    let mut ratios = Vec::new();
    for pair in 1..=5 {
        let (off, on) = if pair % 2 == 1 {
            let off = local(20_000, false).await;
            (off, local(20_000, true).await)
        } else {
            let on = local(20_000, true).await;
            (local(20_000, false).await, on)
        };
        off.covered(20_000);
        on.covered(20_000);
        let (off, on) = (off.per_sec(), on.per_sec());
        let ratio = on / off;
        println!(
            "parity pair {pair}: off {off:.0}/s, on {on:.0}/s, ratio {:.1}%",
            100.0 * ratio
        );
        ratios.push(ratio);
    }
    let m = median(&ratios);
    println!(
        "parity: median on/off ratio {:.1}% over {ratios:.3?}",
        100.0 * m
    );
    assert!(
        m >= PARITY,
        "parity: median on/off ratio {:.1}% < 95%",
        100.0 * m
    );
}
