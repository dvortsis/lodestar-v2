//! The chaos harness (M8-CHAOS-1, architecture §19.8): a coordinator and N
//! workers in one test process, a seeded fault plan, and the funnel and
//! exactly-once checks after every step and at the end.
//!
//! # What runs
//! - **The coordinator** ([`coord`]) is the real pipeline (store, writer,
//!   funnel accounting, lease authority, remote intake) with the real
//!   cluster server on its authority, serving mutual TLS on loopback.
//! - **Each worker** ([`worker`]) joins through the real join path and
//!   talks the real protocol through the real `WorkerSession`, sealing its
//!   results with the real wire codec. It is driven by the plan instead of
//!   a DHT and a fetch pool, so each message can be delayed, repeated or
//!   sent under a stale token.
//! - **The network** ([`relay`]): each worker dials the coordinator
//!   through its own TCP relay, which partitions, heals and severs.
//!
//! WK-20's harness (`crates/lodestar/src/cluster/testing.rs`) is the other
//! half: it runs the binary's worker runtime and `serve`'s wiring, which a
//! test here can't link. This one covers the library stack and the
//! message-level faults.
//!
//! # Determinism
//! The plan ([`plan::Plan`]) is a pure function of the seed: workers, keys,
//! each key's fate and every step. Base time is one `ManualClock` that
//! moves only on a step. Steps run one at a time and each waits for its
//! effect (a condition with a deadline of at least 10 s, never a fixed
//! sleep). Inside a step the real stack's interleaving isn't controlled
//! (which session a re-grant reaches, when the writer flushes), so the
//! checks are invariants that hold under any of it. Each run prints its
//! plan first; cargo shows it when the test fails.
//!
//! # Checks
//! - After every step: the funnel reconciles (harvested = Σ terminal −
//!   late results + in flight, [`check::Funnel`]).
//! - After the drain (every partition healed, every killed worker back,
//!   rounds of work and expiry until nothing is in flight): it reconciles
//!   with nothing in flight, harvested is exactly the keys granted on their
//!   first claim, no key whose fetch always fails is stored, and the fetch
//!   log has no key fetched by two workers outside a lease expiry or a
//!   coordinator restart ([`check::violations`]).
//! - Fencing: every stale-token report and record a `Stale` step sends is
//!   counted stale by the coordinator, and changes nothing the end checks
//!   would see.
//!
//! # Frozen
//! Later chaos targets (M8-CHAOS-2, -3, -4) add their own helper files
//! beside their tests and include this module by `#[path]`; they don't
//! change it.

#![allow(dead_code)]

pub mod check;
pub mod coord;
pub mod plan;
pub mod relay;
pub mod worker;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lodestar_cluster::proto::{GrantItem, Outcome, OutcomeItem};
use lodestar_cluster::{Clock, ManualClock, SystemClock, Token, WorkerId};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_pipeline::wire::ResultRecord;
use lodestar_sources::Loss;
use lodestar_store::{Prepared, Store, StoreConfig};

use check::{FetchRecord, Funnel, violations};
use coord::Coord;
use plan::{Fate, Plan, Step};
use relay::Relay;
use worker::Worker;

/// The shortest deadline a wait may have (standards §2).
pub const DEADLINE: Duration = Duration::from_secs(15);

/// §19.3's lease TTL, the server's default.
const TTL_SECS: i64 = 600;

/// Polls `what` until it holds; `Err` with what it last saw after
/// `within` (at least 10 s).
pub async fn wait_until<T: std::fmt::Debug>(
    name: &str,
    within: Duration,
    mut what: impl FnMut() -> (bool, T),
) -> Result<T, String> {
    assert!(
        within >= Duration::from_secs(10),
        "{name}: deadline under 10 s"
    );
    let start = Instant::now();
    loop {
        let (ok, seen) = what();
        if ok {
            return Ok(seen);
        }
        if start.elapsed() > within {
            return Err(format!("timed out waiting for {name}; last saw {seen:?}"));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A folder removed on drop (no `tempfile` dependency).
struct Folder(PathBuf);

impl Folder {
    fn new(seed: u64) -> Folder {
        let ms = SystemClock.now_ms();
        let p = std::env::temp_dir().join(format!(
            "lodestar-chaos-{}-{seed:x}-{ms}",
            std::process::id()
        ));
        std::fs::create_dir_all(&p).expect("a scratch folder");
        Folder(p)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One key: its info hash, info dict, prepared torrent and fate.
struct Key {
    hash: InfoHash,
    raw: Vec<u8>,
    torrent: Prepared,
    fate: Fate,
}

/// The peer a sighting names: a public address (the coordinator relays
/// none from private or documentation ranges), dialled only through the
/// [`coord::Swarm`].
fn peer() -> SocketAddr {
    SocketAddr::from(([203, 0, 114, 1], 6881))
}

/// What a passing run saw, for the smoke tests' own checks.
#[derive(Debug, Clone)]
pub struct Report {
    pub funnel: Funnel,
    pub granted: i64,
    pub fetches: usize,
    /// Held leases the workers dropped because an `Ended` named them
    /// (X-cluster-reconcile-keys-b).
    pub leases_ended: u64,
    /// Held leases the coordinator ended because their key was stored
    /// meanwhile, by an earlier accepted batch's late commit
    /// (X-cluster-funnel-commit).
    pub ended_by_commit: u64,
    /// Retries after a loss ([`check::Fetches::retry_after_loss`]).
    pub retry_after_loss: usize,
    pub stale_sent: u64,
    pub replays: u64,
    pub elapsed: Duration,
}

pub struct Harness {
    plan: Plan,
    dir: Folder,
    clock: Arc<ManualClock>,
    coord: Option<Coord>,
    workers: Vec<Worker>,
    keys: Vec<Key>,
    by_hash: HashMap<[u8; 20], usize>,
    /// Who was granted each key on its first claim.
    first: HashMap<usize, usize>,
    /// Grants to the drain's sightings: keys whose lease ended between
    /// the look and the claim, harvested again.
    refound: i64,
    swarm: Arc<coord::Swarm>,
    log: Arc<Mutex<Vec<FetchRecord>>>,
    /// Finding F1's fault log: per worker, each lease an injected fault
    /// ended (an expiry while the worker was cut off or between sessions,
    /// or a coordinator restart that didn't give it back to its holder),
    /// with the worker's session count then.
    orphans: Vec<HashMap<([u8; 20], u64), u64>>,
    generation: u32,
    /// Held leases ended because their key was stored meanwhile ([`Report::ended_by_commit`]).
    ended_by_commit: u64,
    /// The token epoch of grants since the last coordinator start.
    epoch: Option<u64>,
    stale_sent: u64,
    replays: u64,
    trace: Vec<String>,
}

/// A torrent named after the seed and key, so every key is distinct.
fn torrent(prep: &Store, seed: u64, i: usize) -> (Vec<u8>, Prepared) {
    let name = format!("Chaos Seed {seed:016x} Key {i:03}.mkv");
    let raw = format!(
        "d6:lengthi{}e4:name{}:{name}12:piece lengthi1048576e6:pieces20:{}e",
        1_048_576 * (i + 1),
        name.len(),
        "\0".repeat(20)
    )
    .into_bytes();
    let info = Info::parse(&raw).expect("an info dict");
    let p = prep
        .preparer()
        .prepare(&info, Some(&raw))
        .expect("a prepared torrent");
    (raw, p)
}

impl Harness {
    pub async fn start(plan: Plan) -> Result<Harness, String> {
        let dir = Folder::new(plan.seed);
        // Base time starts at the wall clock and only moves forward: the
        // pipeline's own heartbeat task expires remote leases by the wall
        // clock, so base time behind it would expire them early.
        let clock = Arc::new(ManualClock::starting_now());
        let prep = Store::open(dir.0.join("prep.db"), StoreConfig::default()).expect("a store");
        let keys: Vec<Key> = plan
            .fates
            .iter()
            .enumerate()
            .map(|(i, &fate)| {
                let (raw, torrent) = torrent(&prep, plan.seed, i);
                Key {
                    hash: torrent.info_hash,
                    raw,
                    torrent,
                    fate,
                }
            })
            .collect();
        drop(prep);
        let by_hash = keys
            .iter()
            .enumerate()
            .map(|(i, k)| (k.hash.0, i))
            .collect();
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let log: Arc<Mutex<Vec<FetchRecord>>> = Arc::default();
        let swarm = Arc::new(coord::Swarm {
            torrents: keys
                .iter()
                .map(|k| (k.hash, (k.fate == Fate::Fetches).then(|| k.raw.clone())))
                .collect(),
            log: log.clone(),
            clock: dyn_clock.clone(),
            generation: AtomicU32::new(0),
            authority: Mutex::new(None),
            unleased: Mutex::new(Vec::new()),
        });
        let coord = Coord::start(&dir.0, dyn_clock.clone(), TTL_SECS, swarm.clone()).await;
        let n_workers = plan.shape.workers;
        let mut workers = Vec::new();
        for i in 0..plan.shape.workers {
            let token = coord
                .server
                .create_join_token(&format!("chaos-{i}"))
                .await
                .expect("a join token");
            let token = lodestar_cluster::JoinToken::parse(&token.expose()).expect("its text");
            let relay = Relay::start(coord.addr).await;
            match Worker::join(i, token, relay, dyn_clock.clone()).await {
                Ok(w) => workers.push(w),
                Err(e) => {
                    drop(workers);
                    coord.stop().await;
                    return Err(format!(
                        "chaos seed {:#x} failed to start: {e}\n\n{plan}",
                        plan.seed
                    ));
                }
            }
        }
        Ok(Harness {
            plan,
            dir,
            clock,
            coord: Some(coord),
            workers,
            keys,
            by_hash,
            first: HashMap::new(),
            refound: 0,
            swarm,
            log,
            orphans: vec![HashMap::new(); n_workers],
            generation: 0,
            ended_by_commit: 0,
            epoch: None,
            stale_sent: 0,
            replays: 0,
            trace: Vec::new(),
        })
    }

    fn coord(&self) -> &Coord {
        self.coord.as_ref().expect("a running coordinator")
    }

    fn db(&self) -> PathBuf {
        self.coord().db.clone()
    }

    pub fn funnel(&self) -> Funnel {
        let c = self.coord();
        Funnel::read(&c.db, &c.authority())
    }

    async fn wait_reconciled(&self, also: impl Fn(&Funnel) -> bool) -> Result<Funnel, String> {
        let c = self.coord();
        let db: &Path = &c.db;
        let authority = c.authority();
        wait_until("the funnel to reconcile", DEADLINE, || {
            let f = Funnel::read(db, &authority);
            (f.reconciles() && also(&f), f)
        })
        .await
    }

    /// Workers that can talk now: not killed, not cut off.
    fn reachable(&self) -> Vec<usize> {
        (0..self.workers.len())
            .filter(|&w| !self.workers[w].dead && !self.workers[w].relay.is_cut())
            .collect()
    }

    /// Reconnects a reachable worker whose session has ended.
    async fn ensure_connected(&mut self, w: usize) -> Result<(), String> {
        let worker = &mut self.workers[w];
        if worker.dead || worker.relay.is_cut() {
            return Ok(());
        }
        if !worker.connected() || !worker.heartbeat().await {
            worker.forget_session();
            worker.connect().await?;
            if !worker.heartbeat().await {
                return Err(format!("worker {w} can't reach the coordinator"));
            }
        }
        Ok(())
    }

    /// Runs the plan, then the drain and the end checks. The coordinator
    /// and workers stop either way, so a failed seed leaves nothing running
    /// into the next one.
    pub async fn run(mut self) -> Result<Report, String> {
        let result = self.run_inner().await;
        self.shutdown().await;
        result
    }

    async fn run_inner(&mut self) -> Result<Report, String> {
        let started = Instant::now();
        let steps = self.plan.steps.clone();
        for (i, step) in steps.iter().enumerate() {
            self.trace.push(format!("{i}: {step:?}"));
            if let Err(e) = self.step(step).await {
                return Err(self.failure(&format!("step {i} {step:?}: {e}")));
            }
            if let Err(e) = self.wait_reconciled(|_| true).await {
                return Err(self.failure(&format!("after step {i} {step:?}: {e}")));
            }
        }
        if let Err(e) = self.drain().await {
            return Err(self.failure(&format!("drain: {e}")));
        }
        self.end_checks(started).await.map_err(|e| self.failure(&e))
    }

    async fn step(&mut self, step: &Step) -> Result<(), String> {
        match *step {
            Step::Find {
                worker,
                ref keys,
                also,
            } => {
                self.ensure_connected(worker).await?;
                self.find(worker, keys).await?;
                if let Some((other, key)) = also {
                    self.ensure_connected(other).await?;
                    self.find(other, &[key]).await?;
                }
            }
            Step::Work { worker, delay } => {
                self.ensure_connected(worker).await?;
                self.work(worker, delay).await?;
            }
            Step::Replay { worker } => {
                self.ensure_connected(worker).await?;
                self.replay(worker).await?;
            }
            Step::Stale { worker } => {
                self.ensure_connected(worker).await?;
                self.stale(worker).await?;
            }
            Step::Kill { worker } => self.workers[worker].kill(),
            Step::Restart { worker } => {
                let w = &mut self.workers[worker];
                w.dead = false;
                w.forget_session();
                w.connect().await?;
            }
            Step::Partition { worker, cut } => self.workers[worker].relay.cut(cut),
            Step::Heal { worker } => {
                self.workers[worker].relay.heal();
                self.ensure_connected(worker).await?;
            }
            Step::Sever { worker } => {
                self.workers[worker].relay.sever();
                let state = self.workers[worker].state.clone();
                wait_until("the severed session to end", DEADLINE, || {
                    let ended = state.lock().map(|s| s.ended).unwrap_or(true);
                    (ended, ended)
                })
                .await?;
                self.ensure_connected(worker).await?;
            }
            Step::RestartCoordinator => self.restart_coordinator().await?,
            Step::Expire => {
                self.advance(Duration::from_secs(TTL_SECS as u64 + 1))
                    .await?
            }
            Step::Tick => {
                let beat = self.coord().server.heartbeat_interval();
                self.advance(beat).await?;
            }
        }
        Ok(())
    }

    async fn find(&mut self, w: usize, keys: &[usize]) -> Result<(), String> {
        let hashes: Vec<InfoHash> = keys.iter().map(|&k| self.keys[k].hash).collect();
        let grants = self.workers[w].find(&hashes, &[]).await?;
        if grants.len() != keys.len() {
            return Err(format!(
                "worker {w}: {} answers to {} claims",
                grants.len(),
                keys.len()
            ));
        }
        for g in grants {
            if let GrantItem::Granted { key, token, .. } = g {
                let k = self.by_hash[&key];
                self.epoch = Some(token >> 32);
                if let Some(earlier) = self.first.insert(k, w) {
                    // Each key is found only before any work on it, so a
                    // second grant means two live leases at once.
                    return Err(format!(
                        "key {k} granted to worker {w} while worker {earlier} holds it"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Fetches every lease held, logs each fetch, reports.
    async fn work(&mut self, w: usize, delay: bool) -> Result<(), String> {
        let held = self.workers[w].take_held();
        let now = self.clock.now_ms();
        let mut fetched = Vec::new();
        let mut lost = Vec::new();
        let authority = self.coord().authority();
        for (key, token) in held {
            // F1, from the harness's own fault log: an injected fault ended
            // this lease, the worker listed it on a later reconnect, and is
            // fetching after it. Since X-cluster-reconcile-keys-b the
            // reconcile names such a lease (`Ended`) and the worker drops
            // it, so any such fetch fails the seed: no allowance.
            let f1 = self.orphans[w].get(&(key, token)).is_some_and(|&at| {
                self.workers[w]
                    .state()
                    .listed
                    .get(&(key, token))
                    .is_some_and(|&n| n > at)
            });
            let current = authority.current(&InfoHash(key), Token(token)).is_some();
            if f1 && current {
                return Err(format!(
                    "worker {w}: the harness ended lease {token:#x} by a fault, \
                     yet the coordinator still has it current"
                ));
            }
            if f1 {
                return Err(format!(
                    "F1: worker {w} fetches under lease {token:#x}, which a fault ended \
                     and its reconcile should have named in `Ended`"
                ));
            }
            // Its key was stored meanwhile by an earlier accepted batch's
            // commit, which came after that batch's fetched lease expired
            // and the key was granted again, and ended the re-grant
            // (X-cluster-funnel-commit; time no longer waits for commits).
            // The worker isn't told: a real one fetches it and is refused
            // as stale. Dropped here unfetched, and counted. Only that
            // exact case (`check::ended_by_late_commit`): any other lease
            // ended under a connected worker still fails below.
            let accepted: Vec<([u8; 20], u64, i64)> = self
                .workers
                .iter()
                .flat_map(|x| x.state().accepted_at.clone())
                .collect();
            let granted = self.workers[w]
                .state()
                .granted_at
                .get(&(key, token))
                .copied();
            let stored = || {
                coord::reader(&self.db())
                    .find(&InfoHash(key))
                    .expect("a lookup")
                    .is_some()
            };
            if !current
                && check::ended_by_late_commit(&accepted, key, token, granted, TTL_SECS * 1000)
                && stored()
            {
                self.ended_by_commit += 1;
                continue;
            }
            // No fault of the harness's ended it, so the coordinator must
            // still have it: one it ended under a connected worker is a
            // coordinator bug, not F1 (the runner's review, I2).
            if !current {
                return Err(format!(
                    "worker {w} holds lease {token:#x} of key {:02x}{:02x}.., which the \
                     coordinator ended with no injected fault to end it",
                    key[0], key[1]
                ));
            }
            let Some(&k) = self.by_hash.get(&key) else {
                return Err(format!("worker {w} was granted a key nobody found"));
            };
            lock(&self.log).push(FetchRecord {
                key: InfoHash(key),
                node: w,
                token,
                generation: self.generation,
                at_ms: now,
                lost: self.keys[k].fate == Fate::Lost,
            });
            match self.keys[k].fate {
                Fate::Fetches => fetched.push((key, token, self.keys[k].torrent.clone())),
                Fate::Lost => lost.push((key, token)),
            }
        }
        let worker = &self.workers[w];
        worker.report(fetched, lost, delay).await;
        if !delay {
            self.wait_answered(w).await?;
        }
        Ok(())
    }

    /// Waits for every batch on the wire to be answered, sending refused
    /// ones again (backpressure).
    async fn wait_answered(&self, w: usize) -> Result<(), String> {
        let worker = &self.workers[w];
        let start = Instant::now();
        loop {
            let refused = worker.state().refused;
            let state = worker.state.clone();
            let done = wait_until("the results' answers", DEADLINE, || {
                let s = state.lock().unwrap_or_else(|e| e.into_inner());
                let answered = s.outbox.values().all(|p| !p.sent);
                (answered || s.refused > refused || s.ended, s.outbox.len())
            })
            .await;
            done?;
            if worker.answered() && worker.state().outbox.is_empty() || worker.state().ended {
                break;
            }
            if start.elapsed() > DEADLINE {
                return Err(format!("worker {w}'s results kept being refused"));
            }
            worker.resend().await;
        }
        worker.heartbeat().await;
        Ok(())
    }

    /// Sends the last batch and reports again, byte for byte.
    async fn replay(&mut self, w: usize) -> Result<(), String> {
        let worker = &self.workers[w];
        let Some((payload, reports)) = worker.state().last.clone() else {
            return Ok(());
        };
        let records_before = self.coord().remote().stats.records.load(Ordering::Acquire);
        let has_records = !payload.bytes.is_empty();
        if !has_records && reports.is_empty() {
            return Ok(());
        }
        worker.send_raw(Some(payload), reports).await;
        worker.heartbeat().await;
        self.replays += 1;
        if has_records {
            let stats = self.coord().remote().stats.clone();
            wait_until("the replayed batch to be read", DEADLINE, || {
                let n = stats.records.load(Ordering::Acquire);
                (n > records_before, n)
            })
            .await?;
        }
        Ok(())
    }

    /// Reports and results under tokens that aren't current: leases this
    /// worker held before a later grant of the same key, and guessed ones
    /// (a sequence number no grant reaches). Each must be counted stale.
    async fn stale(&mut self, w: usize) -> Result<(), String> {
        let history = self.workers[w].state().history.clone();
        let mut reports = Vec::new();
        let mut records = Vec::new();
        for (i, &(key, token)) in history.iter().enumerate() {
            if history[i + 1..]
                .iter()
                .any(|&(k, t)| k == key && t != token)
            {
                reports.push(OutcomeItem {
                    key,
                    token,
                    outcome: Outcome::Lost {
                        reason: Loss::TimedOut as u8,
                    },
                });
            }
        }
        // Guessed tokens in this coordinator's epoch: never issued. Before
        // any grant since a restart, the epoch is the authority's own. Not
        // a restored lease's: a remote worker's keeps its earlier run's
        // token (X-cluster-reconcile-keys), so a guess in that epoch reads
        // as a late result, not a stale one.
        let authority = self.coord().authority();
        let epoch = self.epoch.or(Some(u64::from(authority.epoch())));
        if let Some(epoch) = epoch {
            // Keys this worker held, newest first, then any key granted so
            // far: three distinct ones.
            let mut keys: Vec<[u8; 20]> = Vec::new();
            let granted = self.first.keys().map(|&k| self.keys[k].hash.0);
            for key in history.iter().rev().map(|&(k, _)| k).chain(granted) {
                if keys.len() < 3 && !keys.contains(&key) {
                    keys.push(key);
                }
            }
            for (n, key) in keys.into_iter().enumerate() {
                let guess = (epoch << 32) | (1 << 31) | n as u64;
                reports.push(OutcomeItem {
                    key,
                    token: guess,
                    outcome: Outcome::Lost {
                        reason: Loss::TimedOut as u8,
                    },
                });
                // Keys whose fetch always fails get records too: if one
                // were ever committed, the end checks find it stored.
                let k = self.by_hash[&key];
                records.push(ResultRecord {
                    key: InfoHash(key),
                    token: Token(guess),
                    torrent: self.keys[k].torrent.clone(),
                    sources: 0,
                    metadata_at: self.clock.now_secs(),
                    action: None,
                    rule_version: 0,
                    fix: None,
                    private_source: false,
                    source_adult: false,
                });
            }
        }
        if reports.is_empty() {
            return Ok(());
        }
        let server = self.coord().server.clone();
        let stats = self.coord().remote().stats.clone();
        // Nothing else of this worker's in flight, so the deltas below are
        // this step's alone (no other worker sends during a step).
        let state = self.workers[w].state.clone();
        wait_until("the worker's earlier reports to go out", DEADLINE, || {
            let n = state.lock().map(|s| s.reporting).unwrap_or(0);
            (n == 0, n)
        })
        .await?;
        self.workers[w].heartbeat().await;
        let stale_reports = server.snapshot().stale_reports;
        let stale_records = stats.stale.load(Ordering::Acquire);
        let worker = &self.workers[w];
        let payload = (!records.is_empty()).then(|| {
            let batch = {
                let mut s = worker.state();
                s.next_batch += 1;
                s.next_batch - 1
            };
            worker.seal(batch, &records)
        });
        let (n_reports, n_records) = (reports.len() as u64, records.len() as u64);
        worker.send_raw(payload, reports).await;
        if !worker.heartbeat().await {
            return Err(format!("worker {w}'s session ended on stale tokens"));
        }
        self.stale_sent += n_reports + n_records;
        let seen = server.snapshot().stale_reports - stale_reports;
        if seen != n_reports {
            return Err(format!(
                "fencing: {n_reports} stale reports sent, {seen} counted stale"
            ));
        }
        let counted = wait_until("the stale records to be counted stale", DEADLINE, || {
            let n = stats.stale.load(Ordering::Acquire) - stale_records;
            (n >= n_records, n)
        })
        .await
        .map_err(|e| format!("fencing: {e}"))?;
        if counted != n_records {
            return Err(format!(
                "fencing: {n_records} stale records sent, {counted} counted stale"
            ));
        }
        Ok(())
    }

    /// Moves base time; workers that can heartbeat do, then the server
    /// ticks (twice: expiry, then re-grants to the sessions left).
    async fn advance(&mut self, by: Duration) -> Result<(), String> {
        // No wait for accepted results to commit first: a commit whose
        // fetched lease expired meanwhile still counts once
        // (X-cluster-funnel-commit, F2), so time may move while the writer
        // is behind.
        // An expiry ends the leases of workers that can't heartbeat now:
        // cut off, or between sessions.
        if by >= Duration::from_secs(TTL_SECS as u64) {
            let silent: Vec<bool> = self
                .workers
                .iter()
                .map(|w| w.relay.is_cut() || !w.connected())
                .collect();
            self.orphan(|w| silent[w]);
        }
        self.clock.advance(by);
        for w in self.reachable() {
            if self.workers[w].connected() {
                self.workers[w].heartbeat().await;
            }
        }
        let server = self.coord().server.clone();
        server.tick().await;
        for w in self.reachable() {
            self.ensure_connected(w).await?;
        }
        server.tick().await;
        for w in self.reachable() {
            self.workers[w].heartbeat().await;
        }
        Ok(())
    }

    /// Records, for the workers `which` picks, every lease an injected
    /// fault is about to end (F1's fault log): those the worker holds
    /// unfetched, and those the coordinator holds for it that the worker
    /// hasn't seen yet (a grant still on the wire to a cut-off worker).
    fn orphan(&mut self, which: impl Fn(usize) -> bool) {
        for (w, lease, at) in self.leases_of(which) {
            self.orphans[w].insert(lease, at);
        }
    }

    /// The leases of the workers `which` names, each with the worker's
    /// session count: those it holds unfetched, and those the coordinator
    /// holds for it.
    fn leases_of(&self, which: impl Fn(usize) -> bool) -> Vec<(usize, ([u8; 20], u64), u64)> {
        let authority = self.coord().authority();
        let mut out = Vec::new();
        for (w, worker) in self.workers.iter().enumerate() {
            if !which(w) {
                continue;
            }
            let s = worker.state();
            let at = s.connects;
            let on_record = self.keys.iter().filter_map(|k| {
                authority
                    .get(&k.hash)
                    .filter(|l| l.holder == worker.id)
                    .map(|l| (k.hash.0, l.token.0))
            });
            for lease in s.held.iter().map(|(&k, &t)| (k, t)).chain(on_record) {
                out.push((w, lease, at));
            }
        }
        out
    }

    async fn restart_coordinator(&mut self) -> Result<(), String> {
        // A clean restart gives each lease back to its holder under the
        // same token (X-cluster-reconcile-keys). One the new run doesn't
        // have current for that holder (the vet sent it back, or it was
        // never saved) ended with this run: F1's fault log.
        let before = self.leases_of(|_| true);
        let coord = self.coord.take().expect("a running coordinator");
        coord.stop().await;
        // A new epoch needs a new wall second (the pipeline's start second).
        let stopped = SystemClock.now_secs();
        wait_until("a new wall second", DEADLINE, || {
            let now = SystemClock.now_secs();
            (now > stopped, now)
        })
        .await?;
        self.generation += 1;
        self.epoch = None;
        let dyn_clock: Arc<dyn Clock> = self.clock.clone();
        self.swarm
            .generation
            .store(self.generation, Ordering::Release);
        let coord = Coord::start(&self.dir.0, dyn_clock, TTL_SECS, self.swarm.clone()).await;
        for w in &self.workers {
            w.relay.retarget(coord.addr);
        }
        self.coord = Some(coord);
        let authority = self.coord().authority();
        for (w, (key, token), at) in before {
            let id = self.workers[w].id;
            let kept = authority
                .get(&InfoHash(key))
                .is_some_and(|l| l.holder == id && l.token.0 == token);
            if !kept {
                self.orphans[w].insert((key, token), at);
            }
        }
        for w in self.reachable() {
            let state = self.workers[w].state.clone();
            wait_until("the old session to end", DEADLINE, || {
                let ended = state.lock().map(|s| s.ended).unwrap_or(true);
                (ended, ended)
            })
            .await?;
            self.ensure_connected(w).await?;
        }
        Ok(())
    }

    /// Every partition healed, every killed worker back, then rounds of
    /// work and expiry until nothing is in flight.
    async fn drain(&mut self) -> Result<(), String> {
        self.trace.push("drain".into());
        for w in 0..self.workers.len() {
            if self.workers[w].relay.is_cut() {
                self.workers[w].relay.heal();
            }
            if self.workers[w].dead {
                self.workers[w].dead = false;
                self.workers[w].forget_session();
                self.workers[w].connect().await?;
            }
            self.ensure_connected(w).await?;
        }
        for _ in 0..8 {
            self.sight_local().await?;
            for w in 0..self.workers.len() {
                self.ensure_connected(w).await?;
                self.work(w, false).await?;
            }
            // Everything left in flight is now a result the coordinator
            // took and its writer is committing, or something only an
            // expiry moves (a lease waiting for a re-grant, a fetched mark
            // whose commit never came). Wait only for the first kind.
            if self.settling() {
                self.wait_reconciled(|f| f.in_flight == 0).await?;
                return Ok(());
            }
            self.advance(Duration::from_secs(TTL_SECS as u64 + 1))
                .await?;
            self.regrants().await?;
        }
        Err("still in flight after 8 rounds of work and expiry".into())
    }

    /// Lets the keys an expiry ended be granted again. Their saved rows are
    /// updated first, which takes real time, however fast base time moves.
    async fn regrants(&mut self) -> Result<(), String> {
        let authority = self.coord().authority();
        wait_until("the saved rows of keys to grant again", DEADLINE, || {
            let left = authority.regrants_unsaved();
            (left.is_empty(), left)
        })
        .await?;
        drop(authority);
        self.coord().server.clone().tick().await;
        Ok(())
    }

    /// Whether every lease in flight is one whose results a worker's
    /// accepted batch carried (its commit is on the way). The key's results
    /// under an earlier lease don't count: a new one still needs its fetch.
    fn settling(&self) -> bool {
        let authority = self.coord().authority();
        if authority.pending() > 0 {
            return false;
        }
        let accepted: std::collections::HashSet<([u8; 20], u64)> = self
            .workers
            .iter()
            .flat_map(|w| w.state().accepted_leases.clone())
            .collect();
        self.keys.iter().all(|k| match authority.get(&k.hash) {
            None => true,
            Some(l) => l.holder != WorkerId::LOCAL && accepted.contains(&(k.hash.0, l.token.0)),
        })
    }

    /// Keys the coordinator's built-in worker holds (leases restored at a
    /// restart) have no peers: a worker sights each, and its claim's hint
    /// goes to the built-in worker, which fetches.
    async fn sight_local(&mut self) -> Result<(), String> {
        let authority = self.coord().authority();
        let local: Vec<InfoHash> = self
            .keys
            .iter()
            .map(|k| k.hash)
            .filter(|h| {
                authority
                    .get(h)
                    .is_some_and(|l| l.holder == WorkerId::LOCAL)
            })
            .collect();
        // A key whose fetch always fails has no peer to hint: the built-in
        // worker, with no DHT to look it up, would wait for one forever.
        // Its lease ends as the pool's give-up would end it.
        let (doomed, local): (Vec<InfoHash>, Vec<InfoHash>) = local
            .into_iter()
            .partition(|h| self.keys[self.by_hash[&h.0]].fate == Fate::Lost);
        for h in doomed {
            if let Some(l) = authority.get(&h).filter(|l| l.holder == WorkerId::LOCAL) {
                authority.lost(&h, l.token, Loss::Unreachable as u8);
            }
        }
        // A hint reaches the pool only once the key is in it, which a
        // restored lease may not be yet: sight again (pacing only) until
        // the built-in worker has finished with every key.
        let w = self.reachable()[0];
        let start = Instant::now();
        loop {
            let left: Vec<InfoHash> = local
                .iter()
                .copied()
                .filter(|h| {
                    authority
                        .get(h)
                        .is_some_and(|l| l.holder == WorkerId::LOCAL)
                })
                .collect();
            if left.is_empty() {
                return Ok(());
            }
            if start.elapsed() > DEADLINE {
                return Err(format!(
                    "the built-in worker still holds {} sighted keys",
                    left.len()
                ));
            }
            let grants = self.workers[w].find(&left, &[peer()]).await?;
            for g in grants {
                if let GrantItem::Granted { key, token, .. } = g {
                    // Lost between the look and the claim: found again.
                    self.refound += 1;
                    self.workers[w].state().held.insert(key, token);
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn end_checks(&self, started: Instant) -> Result<Report, String> {
        self.wait_reconciled(|f| f.in_flight == 0).await?;
        self.coord().written().await?;
        let f = self.wait_reconciled(|f| f.in_flight == 0).await?;
        let granted = self.first.len() as i64 + self.refound;
        if f.harvested != granted {
            return Err(format!(
                "exactly-once: harvested {} for {granted} keys granted on their first claim",
                f.harvested
            ));
        }
        let ttl_ms = TTL_SECS * 1000;
        let fetches = violations(&lock(&self.log), ttl_ms);
        if !fetches.violations.is_empty() {
            return Err(format!(
                "exactly-once: fetched twice:\n  {}",
                fetches.violations.join("\n  ")
            ));
        }
        let unleased = lock(&self.swarm.unleased).clone();
        if !unleased.is_empty() {
            return Err(format!("exactly-once: {}", unleased.join("\n  ")));
        }
        let store = coord::reader(&self.db());
        for (i, k) in self.keys.iter().enumerate() {
            if k.fate == Fate::Lost && store.find(&k.hash).expect("a lookup").is_some() {
                return Err(format!("key {i} never fetched, yet it's stored"));
            }
        }
        Ok(Report {
            funnel: f,
            granted,
            fetches: lock(&self.log).len(),
            leases_ended: self.workers.iter().map(|w| w.state().leases_ended).sum(),
            ended_by_commit: self.ended_by_commit,
            retry_after_loss: fetches.retry_after_loss.len(),
            stale_sent: self.stale_sent,
            replays: self.replays,
            elapsed: started.elapsed(),
        })
    }

    /// The failure text: what went wrong, the plan, and what the run saw.
    fn failure(&self, what: &str) -> String {
        let mut s = format!(
            "chaos seed {:#x} failed: {what}\n\n{}\n",
            self.plan.seed, self.plan
        );
        if let Some(c) = &self.coord {
            let _ = writeln!(s, "funnel: {:?}", Funnel::read(&c.db, &c.authority()));
            let _ = writeln!(s, "server: {:?}", c.server.snapshot());
            let r = &c.remote().stats;
            let _ = writeln!(
                s,
                "intake: records {} committed {} stale {} late {}",
                r.records.load(Ordering::Relaxed),
                r.committed.load(Ordering::Relaxed),
                r.stale.load(Ordering::Relaxed),
                r.late.load(Ordering::Relaxed),
            );
        }
        if let Some(c) = &self.coord {
            let authority = c.authority();
            let log = lock(&self.log);
            for (i, k) in self.keys.iter().enumerate() {
                if let Some(l) = authority.get(&k.hash) {
                    let fetches: Vec<_> = log.iter().filter(|r| r.key == k.hash).collect();
                    let _ = writeln!(
                        s,
                        "in flight: key {i} ({:?}) holder {:?} token {:#x}; fetches {fetches:?}",
                        k.fate, l.holder, l.token.0
                    );
                }
            }
        }
        for w in &self.workers {
            let st = w.state();
            let _ = writeln!(
                s,
                "worker {} ({:?}): dead {} cut {} ended {} held {} outbox {} reports {} accepted {} refused {}",
                w.index,
                w.id,
                w.dead,
                w.relay.is_cut(),
                st.ended,
                st.held.len(),
                st.outbox.len(),
                st.reports.len(),
                st.accepted.len(),
                st.refused,
            );
        }
        let _ = writeln!(s, "steps run:\n  {}", self.trace.join("\n  "));
        s
    }

    async fn shutdown(&mut self) {
        for w in &mut self.workers {
            w.forget_session();
        }
        if let Some(c) = self.coord.take() {
            c.stop().await;
        }
    }
}

/// Runs one seed: prints its plan (cargo shows it on failure), runs it.
pub async fn run(seed: u64, shape: plan::Shape) -> Result<Report, String> {
    let plan = Plan::new(seed, shape);
    println!("{plan}");
    Harness::start(plan).await?.run().await
}
