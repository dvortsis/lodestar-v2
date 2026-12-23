//! Ingest and grants together, over the real connection (M8-PERF-2;
//! architecture §19.8 and §3; owner §1.6.5).
//!
//! `tests/cluster_ingest.rs` and `tests/cluster_grant_latency.rs` (WK-G)
//! measure the parts: the intake with nothing in front of it, and grants
//! with nothing ingested. This measures the whole. The coordinator is the
//! real pipeline, store, live index and cluster server; four workers join
//! through the real join path and talk mutual TLS on loopback. Each claims
//! batches of up to 512 keys, half of them already stored, and sends the
//! granted ones back as sealed results.
//!
//! ```text
//! ingest-bench [--gate] [--json PATH] [--scale N] [--smoke]
//! ```
//!
//! - **Two phases,** each from its own new store: `paced` offers 1,000 new
//!   torrents/s in all, a claim every 250 ms as a worker does; `max` claims
//!   as fast as the coordinator answers, with at most 8 MiB of results a
//!   worker unanswered. The grant budget is judged in the first, the ingest
//!   budget in the second. Together about a minute is timed; `--scale N`
//!   makes both N times longer.
//! - **Two rates:** the store takes torrents several times faster than the
//!   index makes them searchable. `ingest.rate` is both, so the index's;
//!   `store.rate` is the store's alone. Claims end when the store has
//!   everything, so the grants of `max` are answered while it's busiest,
//!   and `claims.lasted` says for how much of that time.
//! - **Whose cost:** the workers run in a second process (this program,
//!   started with `worker`), so the CPU time reported is the coordinator's
//!   own. The torrents are made and prepared before the clock starts. Both
//!   processes still share the machine's cores. A calibration that runs no
//!   Lodestar code, before and after, says how fast the machine was.
//! - **Checked, whatever the speed:** every key gets the right answer, and
//!   every torrent is stored, indexed and committed, with none dropped.
//! - **Not the 10M case:** the store starts with 20,000 torrents, so its
//!   B-trees and index are small.
//! - **Not the worker's memory:** these workers are stand-ins. The real one
//!   is measured by `crates/lodestar/tests/worker_rss.rs`.
//! - **The allocator is the system's,** as in WK-G's benches; `serve` uses
//!   mimalloc.
//!
//! `--gate` exits 1 unless the report's verdict is `pass`: a budget was
//! missed (`fail`) or couldn't be judged (`incomplete`). It means something
//! only on a known machine: CI runs `--smoke` (`tests/ingest_bench.rs`),
//! which judges the record size and no time.
//!
//! **Credentials** are made for each phase and never printed: the secret
//! store's key and the key results are sealed with are random, and the CA
//! and join tokens are the server's own. The worker process gets the tokens
//! and the sealing key on its standard input. The coordinator's database
//! holds only the CA key, sealed, and the tokens' hashes. It's in a
//! temporary folder (`lodestar-ingest-bench-*`): on Unix only this user can
//! open it (mode 0700), on Windows it has the temporary folder's own
//! permissions. It's deleted at the end. **A run that's killed, or on
//! Windows one that fails, can leave it behind:** delete it by hand; no run
//! touches another's.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_bench::dataset::{Row, Status, report, write_report};
use lodestar_bench::synth::Generator;
use lodestar_cluster::proto::{
    Capabilities, ClaimItem, DenyReason, GrantItem, Hello, MAX_CLAIM_BATCH, MAX_OPAQUE, Payload,
    ToCoordinator,
};
use lodestar_cluster::{
    Clock, ClusterServer, Coordinator, JoinToken, Joining, Pki, ServerConfig, ServerHooks,
    StoredKeys, SystemClock, Token, WorkerConfig, WorkerEvent, WorkerId, WorkerSession, connect,
    join,
};
use lodestar_integrations::SecretStore;
use lodestar_metainfo::{Info, InfoHash};
use lodestar_pipeline::remote::{Clocks, NoStanding, SinkParts};
use lodestar_pipeline::wire::filter_snapshot::{SealedRecord, WireKey, WireKeys};
use lodestar_pipeline::wire::{ResultRecord, ResultsBatch};
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_search::{LiveConfig, Ranking, Serving, ServingConfig};
use lodestar_store::{NewTorrent, Prepared, Store, StoreConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::{Barrier, mpsc};

const USAGE: &str = "usage: ingest-bench [--gate] [--json PATH] [--scale N] [--smoke]";
const WORKERS: usize = 4;
/// The §3 budgets, and the rate the grant budget is judged at.
const RATE: f64 = 1_000.0;
const GRANT_P95_MS: f64 = 50.0;
const RECORD_BYTES: f64 = 3.0 * 1024.0;
const WORKER_RSS: f64 = 256_000_000.0;
/// A worker's claim cadence (§19.2).
const EVERY: Duration = Duration::from_millis(250);
/// Results a worker sends ahead of their answers: the real one's cap.
const UNANSWERED: usize = 8 << 20;
/// How long anything may take, or go without progress.
const WAIT: Duration = Duration::from_secs(60);
/// Seeds: the torrents already stored, and the new ones.
const STORED_SEED: u64 = 3;
const NEW_SEED: u64 = 11;

type Res<T> = Result<T, String>;

/// Names what failed, for `map_err`.
fn at<E: std::fmt::Display>(what: &str) -> impl Fn(E) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// A temporary folder: on Unix, only this user can open it.
fn private_dir() -> Res<tempfile::TempDir> {
    let mut b = tempfile::Builder::new();
    b.prefix("lodestar-ingest-bench-");
    #[cfg(unix)]
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    #[cfg(unix)]
    b.permissions(mode);
    b.tempdir().map_err(at("a temporary folder"))
}

/// `n` synthetic torrents of `seed`, each hash once. Ones with a second
/// swarm hash are left out: the built-in worker takes those.
fn torrents(seed: u64, n: usize) -> impl Iterator<Item = Info> {
    let mut generator = Generator::new(seed);
    let mut seen = HashSet::new();
    std::iter::repeat_with(move || Info::parse(&generator.next_torrent().info).ok())
        .flatten()
        .filter(|i| {
            let v2 = i.v2.map(|v2| v2.truncated());
            i.v1.is_none() || v2.is_none_or(|v2| v2 == i.primary_hash())
        })
        .filter(move |i| seen.insert(i.primary_hash()))
        .take(n)
}

async fn send_line(to: &mut (impl AsyncWrite + Unpin), line: &Value) -> Res<()> {
    let line = format!("{line}\n");
    to.write_all(line.as_bytes()).await.map_err(at("a pipe"))?;
    to.flush().await.map_err(at("a pipe"))
}

/// The workers' next line.
async fn read_line(from: &mut (impl AsyncBufRead + Unpin), within: Duration) -> Res<Value> {
    let mut line = String::new();
    let read = tokio::time::timeout(within, from.read_line(&mut line)).await;
    let read = read.map_err(|_| "the workers said nothing in time")?;
    parsed(read.is_ok_and(|n| n > 0), &line)
}

/// A line from the other process, if there was one. What it says is never
/// put in an error: one of these lines holds the credentials.
fn parsed(any: bool, line: &str) -> Res<Value> {
    if !any {
        return Err("the other process has ended".into());
    }
    serde_json::from_str(line).map_err(|_| "a line that isn't ours".into())
}

// ── The coordinator ─────────────────────────────────────────────────────

/// The store check, on a reader of its own (as `serve`'s is).
struct Reader(Mutex<Store>);
impl StoredKeys for Reader {
    fn stored(&self, keys: &[InfoHash]) -> Vec<bool> {
        let r = self.0.lock().expect("the reader");
        let found = |k| r.find(k).expect("a store read").is_some();
        keys.iter().map(found).collect()
    }
}

/// Every worker's clock is this machine's.
struct InSync;
impl Clocks for InSync {
    fn offset_ms(&self, _: WorkerId) -> i64 {
        0
    }
}

/// What one phase asks for.
#[derive(Clone, Copy)]
struct Load {
    /// New torrents.
    new: usize,
    /// Torrents stored before it starts.
    stored: usize,
    /// New torrents offered a second, by all workers; `None`: no limit.
    rate: Option<f64>,
}

/// What one phase measured.
struct Phase {
    /// Torrents a second, from 10% to 99% stored and indexed. `None` when
    /// too few landed between: the index commits every 2 s or so.
    rate: Option<f64>,
    /// The coordinator's CPU time per torrent, in ms (Linux).
    cpu_ms: Option<f64>,
    /// Claim round trips in ms, sorted.
    grants: Vec<f64>,
    /// Torrents stored a second, from the start to the last.
    store_rate: f64,
    /// How far into the storing the last claim was answered, as a share.
    claiming: f64,
    record_median: f64,
    payload_mean: f64,
    stored_share: f64,
}

fn seed(store: &mut Store, n: usize) -> Res<()> {
    let source = store.register_source("seed", "1", 0);
    let source = source.map_err(at("a source"))?;
    let infos: Vec<Info> = torrents(STORED_SEED, n).collect();
    for chunk in infos.chunks(500) {
        let batch = chunk.iter().map(|info| NewTorrent {
            info,
            raw_info: None,
            discovered_at: 0,
            metadata_at: 0,
            extra_flags: 0,
            source,
        });
        let batch: Vec<_> = batch.collect();
        store.insert(&batch).map_err(at("the stored torrents"))?;
    }
    Ok(())
}

/// This process's CPU time so far, in seconds. Linux only: `/proc` counts
/// it in hundredths, whatever the kernel's own tick.
fn cpu_secs() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let (_, after_name) = stat.rsplit_once(')')?;
    let mut fields = after_name.split_whitespace().skip(11);
    let mut next = || fields.next()?.parse::<f64>().ok();
    Some((next()? + next()?) / 100.0)
}

async fn phase(load: Load) -> Res<Phase> {
    let dir = private_dir()?;
    let db = dir.path().join("lodestar.db");
    let open = || Store::open(&db, StoreConfig::default()).map_err(at("the store"));
    let reader = || Store::open_reader(&db, StoreConfig::default()).map_err(at("a reader"));
    let mut store = open()?;
    seed(&mut store, load.stored)?;

    // The live index and the pipeline, as `serve` runs them.
    let (hot, _) =
        lodestar_pipeline::open_hot(&mut store, dir.path()).map_err(at("hot columns"))?;
    let hot = Arc::new(hot);
    let config = ServingConfig {
        live: LiveConfig::default(),
        ranking: Ranking {
            hot: Some(hot.clone()),
            ..Ranking::default()
        },
        ..ServingConfig::default()
    };
    let serving = Serving::open_or_rebuild(&dir.path().join("index"), &db, config);
    let serving = serving.map_err(at("the index"))?;
    let config = PipelineConfig {
        hot: Some(hot),
        gate_follows_index: true,
        remote_workers: true,
        ..PipelineConfig::default()
    };
    let pipeline = Pipeline::start(config, store, vec![]).await;
    let pipeline = pipeline.map_err(at("the pipeline"))?;
    let monitor = pipeline.monitor();
    let gate = monitor.gate().clone();
    let hook = move |c: lodestar_search::Committed| gate.searchable(c.max_torrent_id, c.at as i64);
    serving.commit_hook().add(hook);

    // The cluster server on the pipeline's leases and intake.
    let sealing: [u8; 32] = rand::random();
    let keys = Arc::new(WireKeys::default());
    keys.set(vec![WireKey::new(1, sealing)]);
    let sink = monitor.remote().sink(SinkParts {
        preparer: Mutex::new(reader()?.preparer()),
        standing: Arc::new(NoStanding),
        keys,
        stored: Arc::new(Reader(Mutex::new(reader()?))),
        clocks: Arc::new(InSync),
        hints_allow_private: false,
    });
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let mut pki_store = open()?;
    let secrets = SecretStore::from_key(&rand::random());
    let coordinator = Coordinator::open(&mut pki_store, &secrets, clock.now_secs());
    let pki = Pki {
        coordinator: coordinator.map_err(at("the cluster CA"))?,
        store: pki_store,
        secrets,
    };
    let hooks = ServerHooks {
        authority: monitor.lease_authority().clone(),
        stored: Some(Arc::new(Reader(Mutex::new(reader()?)))),
        sink: Some(sink),
        admission: None,
    };
    let server = ClusterServer::with_hooks(pki, clock, ServerConfig::default(), hooks);
    let server = server.map_err(at("the cluster server"))?;
    monitor.remote().serving(Some(&server), false);
    let listener = TcpListener::bind("127.0.0.1:0").await;
    let listener = listener.map_err(at("a loopback port"))?;
    let addr = listener.local_addr().map_err(at("its address"))?;
    let listening = tokio::spawn(server.clone().serve(listener));

    // The workers' process. Its error output is ours.
    let mut child = tokio::process::Command::new(std::env::current_exe().map_err(at("this file"))?)
        .arg("worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(at("the workers' process"))?;
    let mut to = child.stdin.take().ok_or("no pipe to the workers")?;
    let mut from = BufReader::new(child.stdout.take().ok_or("no pipe from the workers")?);
    let mut tokens = Vec::new();
    for w in 0..WORKERS {
        let token = server.create_join_token(&format!("w{w}")).await;
        tokens.push(token.map_err(at("a join token"))?.expose().to_string());
    }
    let setup = json!({
        "addr": addr.to_string(), "tokens": tokens, "sealing": sealing,
        "new": load.new, "stored": load.stored, "rate": load.rate,
    });
    send_line(&mut to, &setup).await?;
    // Preparing the torrents is most of this.
    read_line(&mut from, 10 * WAIT).await?;

    let new = load.new as u64;
    let indexed_before = serving.stats().watermark.load(Ordering::Relaxed);
    let stats = monitor.remote().stats.clone();
    let dropped = || -> Vec<(&str, u64)> {
        let counts = [
            ("stale", &stats.stale),
            ("late", &stats.late_refused),
            ("purged", &stats.purged),
            ("clear", &stats.clear),
            ("unopened", &stats.unopened),
            ("refused", &stats.refused),
            ("undecodable", &stats.undecodable),
        ];
        let counts = counts.map(|(what, n)| (what, n.load(Ordering::Relaxed)));
        counts.into_iter().filter(|(_, n)| *n > 0).collect()
    };
    let landed = || {
        let indexed = serving.stats().watermark.load(Ordering::Relaxed) - indexed_before;
        let stored = pipeline.writer_stats().stored.load(Ordering::Relaxed);
        let committed = stats.committed.load(Ordering::Relaxed);
        stored.min(committed).min(indexed.max(0) as u64)
    };
    let cpu = cpu_secs();
    let started = Instant::now();
    send_line(&mut to, &json!("go")).await?;
    let (mut from_10, mut rate) = (None, None);
    let mut last = (Instant::now(), 0);
    let mut stored_in = None;
    while last.1 < new {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let (now, done) = (Instant::now(), landed());
        if stats.committed.load(Ordering::Relaxed) >= new {
            stored_in.get_or_insert((now - started).as_secs_f64());
        }
        if done > last.1 {
            last = (now, done);
        } else if now - last.0 > WAIT {
            return Err(format!("stalled with {done} of {new} torrents landed"));
        }
        if !dropped().is_empty() {
            return Err(format!("records were dropped: {:?}", dropped()));
        }
        if done >= new / 10 && from_10.is_none() {
            from_10 = Some(last);
        }
        if let (Some((t, n)), None) = (from_10, rate)
            && done >= new * 99 / 100
        {
            let counted = done - n;
            let each = || counted as f64 / (now - t).as_secs_f64();
            rate = Some((counted >= new / 2).then(each));
        }
    }
    let cpu = cpu.zip(cpu_secs()).map(|(a, b)| (b - a) * 1e3 / new as f64);
    let stored_in = stored_in.ok_or("not all were stored")?;
    let result = read_line(&mut from, WAIT).await?;

    // The workers stay until told: a session's end would hand leases back.
    drop(to);
    let ended = tokio::time::timeout(WAIT, child.wait()).await;
    match ended.map_err(|_| "the workers didn't end")? {
        Ok(s) if s.success() => {}
        _ => return Err("the workers' process failed".into()),
    }
    monitor.remote().serving(None, false);
    server.shutdown();
    let _ = listening.await;
    drop(pipeline.shutdown().await.map_err(at("the stop"))?);

    let number = |k: &str| result[k].as_f64().ok_or(format!("the workers gave no {k}"));
    let grants = result["grants_ms"].as_array().into_iter().flatten();
    let mut grants: Vec<f64> = grants.filter_map(Value::as_f64).collect();
    grants.sort_by(f64::total_cmp);
    Ok(Phase {
        rate: rate.flatten(),
        cpu_ms: cpu,
        grants,
        store_rate: new as f64 / stored_in,
        claiming: number("claimed_for")? / stored_in,
        record_median: number("record_median")?,
        payload_mean: number("payload_mean")?,
        stored_share: number("stored_share")?,
    })
}

// ── The workers' process ────────────────────────────────────────────────

/// What the four sessions counted, all together.
#[derive(Default)]
struct Sent {
    grants_ms: Vec<f64>,
    records: Vec<usize>,
    payloads: usize,
    /// Keys claimed, and those answered as already stored.
    claimed: usize,
    stored: usize,
    /// When the last claim was answered, from the start.
    claimed_for: Duration,
}

/// A record's size on the wire: a batch of it alone, as the golden-corpus
/// check counts it (`crates/pipeline/tests/wire.rs`), sealed.
fn wire_len(record: &SealedRecord) -> Option<usize> {
    let alone = ResultsBatch {
        batch: 0,
        records: Vec::new(),
    };
    let bytes = alone.encode_with(std::slice::from_ref(record));
    bytes.ok().map(|b| b.len())
}

/// A result batch on its way: the payload, and the leases it settles.
type Batch = (Payload, Vec<([u8; 20], u64)>);

struct Worker {
    id: WorkerId,
    session: lodestar_cluster::SessionHandle,
    answers: mpsc::UnboundedReceiver<(u64, bool)>,
    sealing: WireKey,
    stored: Arc<Vec<InfoHash>>,
    unanswered: HashMap<u64, Batch>,
    bytes: usize,
    next_batch: u64,
    sent: Sent,
}

/// The coordinator's next line, waited for as long as it lives: its end
/// closes the pipe.
fn told() -> Res<Value> {
    let mut line = String::new();
    let read = tokio::task::block_in_place(|| std::io::stdin().read_line(&mut line));
    parsed(read.is_ok_and(|n| n > 0), &line)
}

/// The other half of `phase`: joins, prepares, says it's ready, runs.
async fn workers() -> Res<()> {
    let setup = told()?;
    let field = |k: &str| setup.get(k).ok_or(format!("no {k}"));
    let count = |k: &str| Ok::<_, String>(field(k)?.as_u64().ok_or("not a count")? as usize);
    let addr = field("addr")?.as_str().ok_or("no address")?;
    let sealing: Vec<u8> = serde_json::from_value(field("sealing")?.clone()).unwrap_or_default();
    let sealing: [u8; 32] = sealing.try_into().map_err(|_| "no sealing key")?;
    let tokens = field("tokens")?.as_array().ok_or("no tokens")?;
    let rate = field("rate")?.as_f64().map(|r| r / WORKERS as f64);

    let stored: Vec<_> = torrents(STORED_SEED, count("stored")?).collect();
    let stored: Arc<Vec<_>> = Arc::new(stored.iter().map(Info::primary_hash).collect());
    let store = Store::open_in_memory(StoreConfig::default()).map_err(at("a store"))?;
    let mut preparer = store.preparer();
    let mut shares: Vec<VecDeque<(InfoHash, Prepared)>> = vec![VecDeque::new(); WORKERS];
    for (i, info) in torrents(NEW_SEED, count("new")?).enumerate() {
        let prepared = preparer.prepare(&info, None).map_err(at("a torrent"))?;
        shares[i % WORKERS].push_back((info.primary_hash(), prepared));
    }

    let start = Arc::new(Barrier::new(WORKERS + 1));
    let mut tasks = Vec::new();
    let mut readers = Vec::new();
    for (token, new) in tokens.iter().zip(shares) {
        let token = JoinToken::parse(token.as_str().unwrap_or_default());
        let joining = Joining::new(token.map_err(|_| "a bad token")?).map_err(at("joining"))?;
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let creds = join(addr, joining, clock.clone(), WAIT).await;
        let creds = creds.map_err(at("the join"))?;
        let link = connect(addr, &creds, clock.clone(), WAIT).await;
        let hello = Hello::new(creds.worker().0, Capabilities::default());
        let config = WorkerConfig::default();
        let session = WorkerSession::start(link.map_err(at("the link"))?, hello, clock, config);
        let mut session = session.await.map_err(at("the session"))?;
        let (tx, answers) = mpsc::unbounded_channel();
        let mut worker = Worker {
            id: creds.worker(),
            session: session.handle(),
            answers,
            sealing: WireKey::new(1, sealing),
            stored: stored.clone(),
            unanswered: HashMap::new(),
            bytes: 0,
            next_batch: 1,
            sent: Sent::default(),
        };
        // Events are always read: an unread queue would stall the session.
        readers.push(tokio::spawn(async move {
            while let Some(event) = session.next_event().await {
                if let WorkerEvent::Accepted { batch, accepted } = event {
                    let _ = tx.send((batch, accepted));
                }
            }
        }));
        let start = start.clone();
        tasks.push(tokio::spawn(async move {
            start.wait().await;
            worker.run(new, rate).await?;
            Ok::<_, String>(worker)
        }));
    }
    println!("{}", json!("ready"));
    told()?;
    start.wait().await;

    // Kept, so the sessions stay open until the coordinator is done.
    let mut done = Vec::new();
    let mut all = Sent::default();
    for t in tasks {
        let mut worker = t.await.map_err(at("a worker"))??;
        let sent = std::mem::take(&mut worker.sent);
        all.grants_ms.extend(sent.grants_ms);
        all.records.extend(sent.records);
        all.payloads += sent.payloads;
        all.claimed += sent.claimed;
        all.stored += sent.stored;
        all.claimed_for = all.claimed_for.max(sent.claimed_for);
        done.push(worker);
    }
    all.records.sort_unstable();
    let result = json!({
        "grants_ms": all.grants_ms,
        "claimed_for": all.claimed_for.as_secs_f64(),
        "record_median": all.records.get(all.records.len() / 2),
        "payload_mean": all.payloads as f64 / all.records.len() as f64,
        "stored_share": all.stored as f64 / all.claimed as f64,
    });
    println!("{result}");
    // Until the coordinator closes the pipe.
    let _ = told();
    readers.iter().for_each(|r| r.abort());
    Ok(())
}

impl Worker {
    /// Claims, seals and sends all of `new`, at `rate` a second or as fast
    /// as it's answered, until every batch is taken.
    async fn run(&mut self, mut new: VecDeque<(InfoHash, Prepared)>, rate: Option<f64>) -> Res<()> {
        let started = Instant::now();
        let mut tick = tokio::time::interval(EVERY);
        let mut offered = 0;
        while !new.is_empty() || !self.unanswered.is_empty() {
            if let Ok(answer) = self.answers.try_recv() {
                self.answered(answer).await?;
                continue;
            }
            if new.is_empty() || self.bytes > UNANSWERED {
                let answer = tokio::time::timeout(WAIT, self.answers.recv()).await;
                let answer = answer.map_err(|_| "a batch wasn't answered in time")?;
                self.answered(answer.ok_or("the session ended")?).await?;
                continue;
            }
            let mut n = MAX_CLAIM_BATCH / 2;
            if let Some(rate) = rate {
                // The pace of the load (standards §2: a pause that paces a
                // writer).
                tick.tick().await;
                let due = (started.elapsed() + EVERY).as_secs_f64() * rate;
                n = n.min((due as usize).saturating_sub(offered));
            }
            offered += n;
            let n = n.min(new.len());
            if n > 0 {
                let batch = new.drain(..n).collect();
                self.claim(batch).await?;
                self.sent.claimed_for = started.elapsed();
            }
        }
        Ok(())
    }

    /// Claims `new` with as many stored keys between them, checks every
    /// answer, and sends the granted ones' results.
    async fn claim(&mut self, new: Vec<(InfoHash, Prepared)>) -> Res<()> {
        let now = SystemClock.now_ms();
        let item = |key: InfoHash| ClaimItem {
            key: key.0,
            source: 1,
            strategy: 0,
            discovered_ms: now,
            hints: Vec::new(),
        };
        let first = self.sent.stored + self.id.0 as usize * 7919;
        let old = |i: usize| self.stored[(first + i) % self.stored.len()];
        let items = new.iter().enumerate();
        let items: Vec<_> = items
            .flat_map(|(i, (key, _))| [item(*key), item(old(i))])
            .collect();
        let asked: Vec<_> = items.iter().map(|i| i.key).collect();
        let sent = Instant::now();
        let grants = self.session.claim(items).await.map_err(at("a claim"))?;
        let took = sent.elapsed().as_secs_f64() * 1e3;
        self.sent.grants_ms.push(took);
        self.sent.claimed += asked.len();
        if !grants.iter().map(GrantItem::key).eq(asked) {
            return Err("a claim's answers aren't for the keys asked".into());
        }
        let mut records = Vec::new();
        for ((key, torrent), answers) in new.into_iter().zip(grants.chunks(2)) {
            let [
                GrantItem::Granted { token, .. },
                GrantItem::Denied {
                    reason: DenyReason::Stored,
                    ..
                },
            ] = answers
            else {
                return Err(format!("a new and a stored key answered {answers:?}"));
            };
            self.sent.stored += 1;
            let record = ResultRecord {
                key,
                token: Token(*token),
                torrent,
                sources: 1,
                metadata_at: SystemClock.now_secs(),
                action: None,
                rule_version: 0,
                fix: None,
                private_source: false,
                source_adult: false,
            };
            let sealed = SealedRecord::seal(&record, &self.sealing, self.id);
            records.push(((key.0, *token), sealed.map_err(at("sealing"))?));
        }
        self.send(records).await
    }

    /// Sends `records` in batches that fit the wire's cap, halving one that
    /// doesn't, as the real worker does.
    async fn send(&mut self, records: Vec<(([u8; 20], u64), SealedRecord)>) -> Res<()> {
        let mut todo = vec![records];
        while let Some(mut records) = todo.pop() {
            let (leases, sealed): (Vec<_>, Vec<_>) = records.iter().cloned().unzip();
            let batch = ResultsBatch {
                batch: self.next_batch,
                records: Vec::new(),
            };
            match batch.encode_with(&sealed) {
                Ok(bytes) if bytes.len() <= MAX_OPAQUE => {
                    self.next_batch += 1;
                    self.bytes += bytes.len();
                    self.sent.payloads += bytes.len();
                    self.sent.records.extend(sealed.iter().filter_map(wire_len));
                    let payload = Payload {
                        batch: batch.batch,
                        bytes,
                    };
                    self.unanswered
                        .insert(batch.batch, (payload.clone(), leases));
                    let sent = self.session.send(ToCoordinator::Results(payload)).await;
                    sent.map_err(at("sending results"))?;
                }
                _ if records.len() > 1 => {
                    let rest = records.split_off(records.len() / 2);
                    todo.extend([rest, records]);
                }
                _ => return Err("one record is over the wire's cap".into()),
            }
        }
        Ok(())
    }

    /// The coordinator took a batch, or is behind and wants it again.
    async fn answered(&mut self, (batch, taken): (u64, bool)) -> Res<()> {
        if !taken {
            let Some((payload, _)) = self.unanswered.get(&batch) else {
                return Err("an answer to no batch of ours".into());
            };
            // Paces the resend.
            tokio::time::sleep(Duration::from_millis(20)).await;
            let again = self.session.send(ToCoordinator::Results(payload.clone()));
            return again.await.map_err(at("sending results again"));
        }
        let taken = self.unanswered.remove(&batch);
        let (payload, leases) = taken.ok_or("an answer to no batch of ours")?;
        self.bytes -= payload.bytes.len();
        let told = self.session.committed(leases).await;
        told.map_err(at("releasing leases"))
    }
}

// ── The report ──────────────────────────────────────────────────────────

/// A fixed job without Lodestar code (hash 32 MiB, sort a million numbers):
/// the fastest of five passes, in ms.
fn calibrate() -> f64 {
    let bytes = vec![7u8; 32 << 20];
    let pass = |_| {
        let mut x = 1u64;
        let mut numbers: Vec<u64> = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        })
        .take(1 << 20)
        .collect();
        let start = Instant::now();
        numbers.sort_unstable();
        std::hint::black_box((&numbers, Sha256::digest(&bytes)));
        start.elapsed().as_secs_f64() * 1e3
    };
    (0..5).map(pass).fold(f64::INFINITY, f64::min)
}

/// The `p`th percentile of `sorted`.
fn pct(sorted: &[f64], p: usize) -> f64 {
    let at = (sorted.len() * p).div_ceil(100).saturating_sub(1);
    sorted.get(at).copied().unwrap_or(f64::NAN)
}

const INGEST: &str = "Coordinator ingest";
const WORKER: &str = "Worker";

/// The rows of both phases. `timed`: judge the times too.
fn rows(paced: &Phase, max: &Phase, timed: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let budget = |b: f64| timed.then_some(b);
    let too_short = || {
        let why = "too few torrents landed between the first and the last index commit";
        match timed {
            true => Status::Unmeasured(why.into()),
            false => Status::Off("a smoke judges no time".into()),
        }
    };
    for (name, p) in [("paced", paced), ("max", max)] {
        let id = |what: &str| format!("{name}.{what}");
        let plain = |what: &str, v, unit| Row::measured(id(what), INGEST, v, unit, None);
        rows.push(match p.rate {
            Some(rate) => plain("ingest.rate", rate, "torrents/s"),
            None => Row::without(id("ingest.rate"), INGEST, "torrents/s", None, too_short()),
        });
        rows.push(plain("grant.p50", pct(&p.grants, 50), "ms"));
        let (what, p95) = (id("grant.p95"), pct(&p.grants, 95));
        rows.push(if name == "max" {
            Row::measured(what, INGEST, p95, "ms", None)
        } else if timed && p.rate.is_none_or(|r| r < 0.95 * RATE) {
            // Slower than the load the budget is for: no verdict.
            let why = format!("p95 {p95:.1} ms, but at {:.0?} torrents/s", p.rate);
            Row::without(
                what,
                INGEST,
                "ms",
                budget(GRANT_P95_MS),
                Status::Unmeasured(why),
            )
        } else {
            Row::measured(what, INGEST, p95, "ms", budget(GRANT_P95_MS))
        });
        rows.push(plain("grant.max", pct(&p.grants, 100), "ms"));
        rows.push(plain("claims.stored_share", p.stored_share, "of keys"));
        rows.push(plain("claims.lasted", p.claiming, "of storing"));
        rows.push(plain("store.rate", p.store_rate, "torrents/s"));
        rows.push(match p.cpu_ms {
            Some(ms) => plain("coordinator.cpu", ms, "ms/torrent"),
            None => {
                let why = Status::Off("read from /proc, which only Linux has".into());
                Row::without(id("coordinator.cpu"), INGEST, "ms/torrent", None, why)
            }
        });
    }
    // At least 1,000 a second is at most 1 ms each.
    let id = "ingest.time";
    let each = match max.rate {
        Some(rate) => Row::measured(id, INGEST, 1e3 / rate, "ms/torrent", budget(1e3 / RATE)),
        None => Row::without(id, INGEST, "ms/torrent", budget(1e3 / RATE), too_short()),
    };
    let record = Some(RECORD_BYTES);
    // Not this bench's, so it doesn't count towards the verdict.
    let rss = Status::Off("measured by crates/lodestar/tests/worker_rss.rs".into());
    rows.extend([
        each,
        Row::measured("wire.record.median", WORKER, max.record_median, "B", record),
        Row::measured(
            "wire.payload.mean",
            WORKER,
            max.payload_mean,
            "B/torrent",
            None,
        ),
        Row::without("worker.rss", WORKER, "B", Some(WORKER_RSS), rss),
    ]);
    rows
}

/// Rows that keep the verdict from `pass`, and so the gate: missed, or not
/// judged though this bench should have.
fn blocking(rows: &[Row]) -> Vec<&Row> {
    let blocks = |r: &&Row| matches!(r.status, Status::Fail | Status::Unmeasured(_));
    rows.iter().filter(blocks).collect()
}

struct Args {
    gate: bool,
    smoke: bool,
    json: Option<PathBuf>,
    scale: usize,
}

fn args(mut it: impl Iterator<Item = String>) -> Option<Args> {
    let mut a = Args {
        gate: false,
        smoke: false,
        json: None,
        scale: 1,
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--gate" => a.gate = true,
            "--smoke" => a.smoke = true,
            "--json" => a.json = Some(it.next()?.into()),
            "--scale" => a.scale = it.next()?.parse().ok().filter(|n| (1..=100).contains(n))?,
            _ => return None,
        }
    }
    // A smoke judges no time, so it can't pass the gate.
    (!(a.gate && a.smoke)).then_some(a)
}

async fn bench(a: &Args) -> Res<bool> {
    let (stored, paced, max) = match a.smoke {
        true => (500, 500, 1_000),
        false => (20_000, 25_000 * a.scale, 50_000 * a.scale),
    };
    let load = |new, rate| Load { new, stored, rate };
    let before = calibrate();
    let paced = phase(load(paced, Some(RATE))).await?;
    let max = phase(load(max, None)).await?;
    let mut rows = rows(&paced, &max, !a.smoke);
    for (id, ms) in [("before", before), ("after", calibrate())] {
        let id = format!("machine.calibration.{id}");
        rows.push(Row::measured(id, "none", ms, "ms", None));
    }
    let mode = if a.smoke { "smoke" } else { "default" };
    let mut out = report(
        "ingest-bench",
        mode,
        None,
        Some(&std::env::temp_dir()),
        &rows,
    );
    let note = format!(
        "Each phase starts with {stored} torrents stored: this isn't the 10M case. \
         Half the keys claimed are stored ones."
    );
    println!("{note}");
    out["note"] = json!(note);
    out["scale"] = json!(a.scale);
    for r in &rows {
        let value = r.value.map_or("-".into(), |v| format!("{v:.2}"));
        let budget = r.budget.map_or(String::new(), |b| format!(" (budget {b})"));
        println!("{:<28}{value:>12} {}{budget}  {:?}", r.id, r.unit, r.status);
    }
    if let Some(path) = &a.json {
        write_report(path, &out).map_err(at("the report"))?;
    }
    let blocking = blocking(&rows);
    for r in &blocking {
        eprintln!("ingest-bench: {} is {:?}", r.id, r.status);
    }
    Ok(!a.gate || blocking.is_empty())
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> ExitCode {
    let mut given = std::env::args().skip(1).peekable();
    let done = if given.next_if(|a| a == "worker").is_some() {
        workers().await.map(|()| true)
    } else if let Some(a) = args(given) {
        bench(&a).await
    } else {
        Err(USAGE.into())
    };
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("ingest-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_bench::dataset::verdict;

    fn phase(rate: Option<f64>, grant_ms: f64) -> Phase {
        Phase {
            rate,
            cpu_ms: None,
            grants: vec![grant_ms; 20],
            store_rate: 5_000.0,
            claiming: 1.0,
            record_median: 400.0,
            payload_mean: 600.0,
            stored_share: 0.5,
        }
    }

    /// The gate blocks on a missed budget and on a load that was never
    /// reached. `max`'s grants are reported, not judged.
    #[test]
    fn the_gate_blocks_what_it_should() {
        let blocked = |paced: Phase, max: Phase| -> Vec<String> {
            let rows = rows(&paced, &max, true);
            assert_eq!(verdict(&rows) == "pass", blocking(&rows).is_empty());
            blocking(&rows).iter().map(|r| r.id.clone()).collect()
        };
        let paced = |ms| phase(Some(1_000.0), ms);
        let max = || phase(Some(1_800.0), 80.0);
        assert_eq!(blocked(paced(10.0), max()), [""; 0]);
        assert_eq!(blocked(paced(51.0), max()), ["paced.grant.p95"]);
        assert_eq!(
            blocked(phase(Some(900.0), 10.0), max()),
            ["paced.grant.p95"]
        );
        assert_eq!(
            blocked(phase(None, 10.0), max()),
            ["paced.ingest.rate", "paced.grant.p95"]
        );
        assert_eq!(
            blocked(paced(10.0), phase(Some(999.0), 10.0)),
            ["ingest.time"]
        );
        assert_eq!(
            blocked(paced(10.0), phase(None, 10.0)),
            ["max.ingest.rate", "ingest.time"]
        );
        let big = Phase {
            record_median: 3_073.0,
            ..max()
        };
        assert_eq!(blocked(paced(10.0), big), ["wire.record.median"]);
    }
}
