//! M8-CHAOS-2: exactly-once, fencing and spool replay under worker kills,
//! partitions, and clean and crashed coordinator restarts (architecture
//! §19.8), on M8-CHAOS-1's coordinator, workers and relays.
//!
//! The plan ([`plan`]) is a pure function of the seed, base time moves only
//! on a step, and every wait is on a condition with a deadline, as in
//! M8-CHAOS-1's harness. What's new:
//! - **the spool** ([`spool`]): the real one, with kills between its write,
//!   the send, the answer and the segment's removal, and during a write;
//! - **coordinator crashes** ([`coord`]): nothing is flushed or stopped,
//!   and nobody has saved who holds what since the fetch queue's last save.
//!   In some, a key has changed hands since that save;
//! - **the ledger** ([`ledger`]): every lease the coordinator ends is
//!   recorded with what ended it, and only a recorded end excuses a second
//!   fetch;
//! - **version skew** ([`skew`]): a worker of another protocol minor, and
//!   `Hello`s of another major.
//!
//! After every step the store's counts equal the run's own: finds,
//! committed rows and losses, the saved queue holds the keys in flight, and
//! the funnel reconciles. So it does on disk at each crash, with the queue's
//! rows as the keys in flight ([`ledger::adds_up`]).

pub mod coord;
pub mod ledger;
pub mod plan;
pub mod skew;
pub mod spool;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lodestar_cluster::proto::{GrantItem, Outcome, OutcomeItem};
use lodestar_cluster::{
    Clock, JoinToken, LeaseAuthority, ManualClock, NoEvents, SystemClock, Token, WorkerId,
};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_pipeline::remote::INTAKE_SHARE;
use lodestar_pipeline::wire::ResultRecord;
use lodestar_pipeline::{event, metric};
use lodestar_sources::{Loss, Stage};
use lodestar_store::{
    Prepared, QueuedKey, RepairCodes, RepairOptions, SearchableCodes, Store, StoreConfig,
};

use super::chaos;
use chaos::check::{FetchRecord, Funnel};
use chaos::coord::{Swarm, reader};
use chaos::plan::{Cut, Fate, Shape, Step as Base};
use chaos::relay::Relay;
use chaos::worker::Worker;
use chaos::{DEADLINE, wait_until};
use coord::Running;
use ledger::{Cause, CrashView, Hash, Ledger, Made, Since, Table, Uncounted, Why};
use plan::{Crash, During, KillAt, Moved, Plan, Step};
use spool::Spooled;

/// §19.3's lease TTL, the server's default.
const TTL_SECS: i64 = 600;
/// Keys in one results batch, so a segment often holds several.
const BATCH: usize = 2;

/// The recount after a crash, over everything there is.
const REPAIR: RepairOptions = RepairOptions {
    codes: RepairCodes {
        searchable: SearchableCodes {
            stage: Stage::Searchable as u8,
            newly: metric::NEWLY_SEARCHABLE,
            delay: metric::TIME_TO_SEARCHABLE,
        },
        stored_stage: Stage::Stored as u8,
        stored: metric::STORED,
    },
    since_hour: 0,
    recount_imported: false,
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A folder removed on drop.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(name: &str) -> Folder {
        // Tests of one process run side by side, on the same seeds.
        static MADE: AtomicU64 = AtomicU64::new(0);
        let n = MADE.fetch_add(1, Ordering::Relaxed);
        let ms = SystemClock.now_ms();
        let p = std::env::temp_dir().join(format!(
            "lodestar-chaos-x2-{}-{name}-{ms}-{n}",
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

/// A message under a token that isn't current: a loss reported, a result
/// sent, or both.
struct Stale {
    key: Hash,
    token: u64,
    report: bool,
    record: bool,
}

struct Key {
    hash: Hash,
    torrent: Prepared,
    fate: Fate,
}

/// What a passing run saw.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub finds: i64,
    pub fetches: usize,
    /// Stale messages sent, by the plan's steps and after the drain.
    pub stale_sent: u64,
    pub stale_at_end: u64,
    pub stale_skipped: u64,
    /// Kills that interrupted at least one batch, by point.
    pub kills: HashMap<&'static str, u64>,
    /// Batches sent again from the spool after a kill.
    pub replayed: usize,
    /// Whole segments replayed after all of them had been committed.
    pub segments_replayed: u64,
    pub segments_at_end: u64,
    /// The plan's segment replays with no segment to replay.
    pub segments_skipped: u64,
    pub torn: u64,
    pub crashes: u64,
    /// Refused `Hello`s, by the worker's state.
    pub refused: HashMap<&'static str, u64>,
    /// Keys an older worker fetched under a lease that had ended, because
    /// nobody told it which: each result or loss was stale.
    pub overlap_results: usize,
    pub overlap_losses: usize,
    /// The other minor a worker said, if one did.
    pub minor: Option<u16>,
    /// Ended leases an older worker was only told the number of.
    pub unnamed: u64,
    /// The crashes' views, counted and summed.
    pub unsaved: usize,
    pub ended_since: usize,
    /// Keys a remote worker held at a crash whose saved row named no
    /// holder: the plan's own, and any other that changed hands with it.
    pub moved: usize,
    /// The plan's moves with no second worker to take the key.
    pub moves_skipped: u64,
    pub uncounted: Uncounted,
    /// Stored keys a crash left with neither their find nor their end
    /// counted.
    pub unfound: i64,
    /// Leases left with a worker that's done with them: their results were
    /// accepted, and lost with a crash.
    pub stranded: usize,
    /// Second lists sent: one per session whose first named accepted leases.
    pub relisted: usize,
    /// Leases ended, by why.
    pub ends: HashMap<&'static str, u64>,
    pub elapsed: Duration,
}

pub struct Driver {
    plan: Plan,
    dir: Folder,
    clock: Arc<ManualClock>,
    run: Option<Running>,
    workers: Vec<Spooled>,
    keys: Vec<Key>,
    by_hash: HashMap<Hash, usize>,
    swarm: Arc<Swarm>,
    log: Arc<Mutex<Vec<FetchRecord>>>,
    generation: u32,
    ledger: Ledger,
    /// When each worker last reached the coordinator (base time).
    heard: HashMap<WorkerId, i64>,
    /// Leases accepted before the coordinator's last start, by worker.
    accepted_before: Vec<usize>,
    /// Records read since the coordinator's last start that no worker knows
    /// were accepted: sent outside any outbox, or the answer lost to a kill.
    unanswered: u64,
    /// Leases accepted before a crash, whose results it may have lost.
    lost_accepted: HashSet<(Hash, u64)>,
    /// Keys found so far, and what the store should count: finds that were
    /// harvests, and losses.
    found: BTreeSet<usize>,
    finds: i64,
    losses: i64,
    report: Report,
    trace: Vec<String>,
}

fn torrent(prep: &Store, seed: u64, i: usize) -> (Vec<u8>, Prepared) {
    let name = format!("Chaos Depth {seed:016x} Key {i:03}.mkv");
    let raw = format!(
        "d6:lengthi{}e4:name{}:{name}12:piece lengthi1048576e6:pieces20:{}e",
        1_048_576 * (i + 1),
        name.len(),
        "\0".repeat(20)
    )
    .into_bytes();
    let info = Info::parse(&raw).expect("an info dict");
    let p = (prep.preparer().prepare(&info, Some(&raw))).expect("a prepared torrent");
    (raw, p)
}

/// The counts on disk (nothing in flight: there's no coordinator to ask).
fn counts(db: &std::path::Path) -> Funnel {
    Funnel::read(db, &LeaseAuthority::new(1, TTL_SECS, Arc::new(NoEvents)))
}

fn queue_rows(db: &std::path::Path) -> Vec<QueuedKey> {
    (reader(db).load_fetch_queue()).expect("the saved queue")
}

impl Driver {
    async fn start(plan: Plan) -> Result<Driver, String> {
        let dir = Folder::new(&format!("{:x}", plan.seed));
        let clock = Arc::new(ManualClock::starting_now());
        let prep = Store::open(dir.0.join("prep.db"), StoreConfig::default()).expect("a store");
        let mut keys = Vec::new();
        let mut torrents = HashMap::new();
        for (i, &fate) in plan.fates.iter().enumerate() {
            let (raw, torrent) = torrent(&prep, plan.seed, i);
            let info = (fate == Fate::Fetches).then_some(raw);
            torrents.insert(torrent.info_hash, info);
            keys.push(Key {
                hash: torrent.info_hash.0,
                torrent,
                fate,
            });
        }
        drop(prep);
        let by_hash = keys.iter().enumerate().map(|(i, k)| (k.hash, i)).collect();
        let log: Arc<Mutex<Vec<FetchRecord>>> = Arc::default();
        let swarm = Arc::new(Swarm {
            torrents,
            log: log.clone(),
            clock: clock.clone(),
            generation: AtomicU32::new(0),
            authority: Mutex::new(None),
            unleased: Mutex::new(Vec::new()),
        });
        let run = Running::start(&dir.0, clock.clone(), swarm.clone()).await;
        let n = plan.shape.workers;
        Ok(Driver {
            plan,
            dir,
            clock,
            run: Some(run),
            workers: Vec::new(),
            keys,
            by_hash,
            swarm,
            log,
            generation: 0,
            ledger: Ledger::default(),
            heard: HashMap::new(),
            accepted_before: vec![0; n],
            unanswered: 0,
            lost_accepted: HashSet::new(),
            found: BTreeSet::new(),
            finds: 0,
            losses: 0,
            report: Report::default(),
            trace: Vec::new(),
        })
    }

    /// Every worker joins, and one says its other minor. Part of the run,
    /// so a failure here is reported like any step's.
    async fn join(&mut self) -> Result<(), String> {
        let n = self.plan.shape.workers;
        for i in 0..n {
            let server = self.run().coord.server.clone();
            let token = self
                .run()
                .on(async move { server.create_join_token(&format!("chaos-{i}")).await })
                .await
                .expect("a join token");
            let token = JoinToken::parse(&token.expose()).expect("its text");
            let relay = Relay::start(self.run().coord.addr).await;
            let w = Worker::join(i, token, relay, self.clock.clone()).await?;
            self.heard.insert(w.id, self.clock.now_ms());
            let w = Spooled::new(w, &self.dir.0)?;
            self.workers.push(w);
            // Its joining session said this build's minor.
            if let Some((_, minor)) = self.plan.other_minor.filter(|o| o.0 == i) {
                self.workers[i].w.minor = minor;
                self.sever(i).await?;
            }
        }
        Ok(())
    }

    fn run(&self) -> &Running {
        self.run.as_ref().expect("a running coordinator")
    }

    fn authority(&self) -> Arc<LeaseAuthority> {
        self.run().coord.authority()
    }

    fn db(&self) -> PathBuf {
        self.dir.0.join("lodestar.db")
    }

    /// The keys with a row in the store.
    fn stored(&self) -> HashSet<Hash> {
        let store = reader(&self.db());
        (self.keys.iter().map(|k| k.hash))
            .filter(|&h| store.find(&InfoHash(h)).expect("a lookup").is_some())
            .collect()
    }

    fn table(&self) -> Table {
        let a = self.authority();
        (self.keys.iter())
            .filter_map(|k| Some((k.hash, a.get(&InfoHash(k.hash))?)))
            .map(|(k, l)| (k, (l.holder, l.token.0)))
            .collect()
    }

    /// Records what ended since the last look. The leases first: a commit
    /// ends its lease after its row is in.
    fn observe(&mut self, cause: &Cause) -> Result<Vec<Why>, String> {
        let table = self.table();
        let stored = self.stored();
        let fetches = lock(&self.log).len();
        let ended = (self.ledger).observe(table, |k| stored.contains(k), cause, fetches)?;
        for w in &self.workers {
            for &(key, token) in &w.w.state().history {
                let lease = (key, w.w.id, token);
                (self.ledger).handed(lease, stored.contains(&key), fetches)?;
            }
        }
        for why in &ended {
            self.losses += i64::from(*why == Why::Lost);
            let name = match why {
                Why::Expired => "expired",
                Why::Returned => "returned",
                Why::Lost => "lost",
                Why::Stored => "stored",
                Why::Restart => "restart",
            };
            *self.report.ends.entry(name).or_default() += 1;
        }
        Ok(ended)
    }

    fn made(&self) -> Made {
        Made {
            finds: self.finds,
            rows: self.stored().len() as i64,
            losses: self.losses,
        }
    }

    /// Waits until the store counts exactly what the run did: each find
    /// once, each row and each loss once. Then the funnel must reconcile,
    /// and the saved queue must hold the keys in flight and no other.
    async fn wait_counted(&self) -> Result<(), String> {
        let (db, authority) = (self.db(), self.authority());
        let seen = wait_until("the store to count what happened, once", DEADLINE, || {
            let f = Funnel::read(&db, &authority);
            let made = self.made();
            let saved: BTreeSet<Hash> = (queue_rows(&db).iter()).map(|q| q.info_hash.0).collect();
            let flying: BTreeSet<Hash> = (self.keys.iter().map(|k| k.hash))
                .filter(|&k| authority.in_flight(&InfoHash(k)))
                .collect();
            let right = ledger::counted_once(&f, &made) && saved == flying;
            (right, (f, made, saved, flying))
        });
        seen.await.map(drop)
    }

    fn reachable(&self) -> Vec<usize> {
        (0..self.workers.len())
            .filter(|&i| !self.workers[i].w.dead && !self.workers[i].w.relay.is_cut())
            .collect()
    }

    async fn heartbeat(&mut self, w: usize) -> bool {
        let ok = self.workers[w].w.heartbeat().await;
        if ok {
            self.heard.insert(self.workers[w].w.id, self.clock.now_ms());
        }
        ok
    }

    /// A new session: it lists its leases, then sends what its spool holds.
    async fn connect(&mut self, w: usize) -> Result<(), String> {
        let before = self.told_before(w);
        let worker = &mut self.workers[w].w;
        worker.forget_session();
        worker.connect().await?;
        let id = worker.id;
        let listed: HashSet<(Hash, u64)> = {
            let s = worker.state();
            (s.listed.iter())
                .filter(|&(_, &n)| n == s.connects)
                .map(|(&l, _)| l)
                .collect()
        };
        if !self.heartbeat(w).await {
            return Err(format!("worker {w} can't reach the coordinator"));
        }
        let cause = Cause::Connect {
            worker: id,
            listed: &listed,
        };
        self.observe(&cause)?;
        self.told(w, &before, &listed)?;
        self.answered(w).await
    }

    async fn ensure_connected(&mut self, w: usize) -> Result<(), String> {
        let worker = &self.workers[w].w;
        if worker.dead || worker.relay.is_cut() {
            return Ok(());
        }
        if !worker.connected() || !self.heartbeat(w).await {
            self.connect(w).await?;
        }
        Ok(())
    }

    /// Waits for every batch sent to be answered (one refused for now goes
    /// again), then removes the spooled segments that are done.
    async fn answered(&mut self, w: usize) -> Result<(), String> {
        let start = Instant::now();
        loop {
            let worker = &self.workers[w].w;
            let refused = worker.state().refused;
            let state = worker.state.clone();
            wait_until("the results' answers", DEADLINE, || {
                let s = lock(&state);
                let answered = s.outbox.values().all(|p| !p.sent) && s.reporting == 0;
                (answered || s.refused > refused || s.ended, s.outbox.len())
            })
            .await?;
            if worker.state().ended {
                return Err(format!("worker {w}'s session ended while sending"));
            }
            if worker.answered() && worker.state().outbox.is_empty() {
                break;
            }
            if start.elapsed() > DEADLINE {
                return Err(format!("worker {w}'s results kept being refused"));
            }
            worker.resend().await;
        }
        self.heartbeat(w).await;
        self.workers[w].tidy(self.clock.now_secs())
    }

    async fn find(&mut self, w: usize, keys: &[usize], hints: &[SocketAddr]) -> Result<(), String> {
        let hashes: Vec<InfoHash> = (keys.iter())
            .map(|&k| InfoHash(self.keys[k].hash))
            .collect();
        // A key waiting for a re-grant is granted without a new harvest.
        let authority = self.authority();
        let waiting: Vec<bool> = hashes.iter().map(|h| authority.in_flight(h)).collect();
        let stored = self.stored();
        let grants = self.workers[w].w.find(&hashes, hints).await?;
        for g in grants {
            if let GrantItem::Granted { key, .. } = g {
                let at = hashes.iter().position(|h| h.0 == key);
                let at = at.ok_or("a grant nobody asked for")?;
                if stored.contains(&key) {
                    return Err(format!("exactly-once: a stored key granted: {key:02x?}"));
                }
                self.finds += i64::from(!waiting[at]);
            }
        }
        self.found.extend(keys);
        self.observe(&Cause::Nothing).map(drop)
    }

    /// Fetches every lease held, then queues and spools what came of it, a
    /// few keys to a batch, unsent. Returns the leases with results.
    async fn fetch(&mut self, w: usize) -> Result<Vec<(Hash, u64)>, String> {
        // Taken first, so the look covers every lease it had.
        let held = self.workers[w].w.take_held();
        self.observe(&Cause::Nothing)?;
        let (id, minor) = (self.workers[w].w.id, self.workers[w].w.minor);
        let (mut fetched, mut lost, mut overlap) = (Vec::new(), Vec::new(), Vec::new());
        for (key, token) in held {
            match self.ledger.may_fetch(&key, id, token) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(_) if self.ledger.untold(minor, token) => {
                    overlap.push((key, token));
                    continue;
                }
                Err(e) => return Err(e),
            }
            let k = &self.keys[self.by_hash[&key]];
            lock(&self.log).push(FetchRecord {
                key: InfoHash(key),
                node: w,
                token,
                generation: self.generation,
                at_ms: self.clock.now_ms(),
                lost: k.fate == Fate::Lost,
            });
            match k.fate {
                Fate::Fetches => fetched.push((key, token, k.torrent.clone())),
                Fate::Lost => lost.push((key, token)),
            }
        }
        if !overlap.is_empty() {
            self.overlapped(w, overlap).await?;
        }
        let leases = fetched.iter().map(|f| (f.0, f.1)).collect();
        let worker = &self.workers[w].w;
        if !lost.is_empty() {
            worker.report(Vec::new(), lost, true).await;
        }
        for part in fetched.chunks(BATCH) {
            worker.report(part.to_vec(), Vec::new(), true).await;
        }
        self.workers[w].write(self.clock.now_secs())?;
        Ok(leases)
    }

    /// The losses waiting to be reported.
    fn unreported(&self, w: usize) -> HashSet<(Hash, u64)> {
        let s = self.workers[w].w.state();
        s.reports.iter().map(|r| (r.key, r.token)).collect()
    }

    /// Waits until the intake has read every record sent to this run of the
    /// coordinator, and the commits under way are done, so what it counts
    /// next is only what's sent next. More read than sent means this count
    /// is wrong, and a wait on it could end early.
    async fn wait_read(&mut self) -> Result<(), String> {
        let accepted: usize = (self.workers.iter().zip(&self.accepted_before))
            .map(|(w, &from)| w.w.state().accepted_leases.len() - from)
            .sum();
        let sent = accepted as u64 + self.unanswered;
        let read = wait_until("every record sent to be read", DEADLINE, || {
            let n = self.records_read();
            (n >= sent, n)
        })
        .await?;
        if read > sent {
            return Err(format!(
                "the harness sent {sent} records, yet {read} were read"
            ));
        }
        self.wait_commits().await
    }

    fn records_read(&self) -> u64 {
        (self.run().coord.remote().stats.records).load(Ordering::Acquire)
    }

    /// Sends what's queued and waits until the coordinator has read some
    /// of the results, if there are any. Reports go first on the same
    /// session, so they've been handled by then.
    async fn send_until_read(&mut self, w: usize) -> Result<(), String> {
        let lost = self.unreported(w);
        let before = self.records_read();
        let any = !self.workers[w].w.state().outbox.is_empty();
        self.workers[w].w.resend().await;
        if any {
            wait_until("the results to be read", DEADLINE, || {
                let n = self.records_read();
                (n > before, n)
            })
            .await?;
        } else {
            self.heartbeat(w).await;
        }
        self.observe(&Cause::Losses(&lost)).map(drop)
    }

    async fn work(&mut self, w: usize) -> Result<(), String> {
        self.fetch(w).await?;
        self.send(w).await
    }

    /// Sends everything queued, a delayed step's too, and waits for it.
    async fn send(&mut self, w: usize) -> Result<(), String> {
        let lost = self.unreported(w);
        self.workers[w].w.resend().await;
        self.answered(w).await?;
        self.observe(&Cause::Losses(&lost)).map(drop)
    }

    /// Sends what's queued with the answers held back, and waits until all
    /// of it is read. At most [`INTAKE_SHARE`] batches go out, which an idle
    /// intake always takes: how much was read is then known exactly.
    async fn send_unanswered(&mut self, w: usize) -> Result<(), String> {
        self.wait_read().await?;
        let lost = self.unreported(w);
        let before = self.records_read();
        self.workers[w].w.relay.cut(Cut::Down);
        let records: usize = {
            let mut s = self.workers[w].w.state();
            // Marked as sent, the rest stay behind, in the spool.
            for p in s.outbox.values_mut().skip(INTAKE_SHARE) {
                p.sent = true;
            }
            let sent = s.outbox.values().take(INTAKE_SHARE);
            sent.map(|p| p.leases.len()).sum()
        };
        self.workers[w].w.resend().await;
        wait_until("the results to be read", DEADLINE, || {
            let n = self.records_read() - before;
            (n >= records as u64, n)
        })
        .await?;
        self.unanswered += records as u64;
        self.observe(&Cause::Losses(&lost)).map(drop)
    }

    /// Sends what's queued until one batch is accepted and none waits for
    /// its answer, sending those refused for now again.
    async fn an_answer(&mut self, w: usize) -> Result<(), String> {
        let start = Instant::now();
        let state = self.workers[w].w.state.clone();
        let before = lock(&state).accepted.len();
        loop {
            self.workers[w].w.resend().await;
            let accepted = wait_until("every answer", DEADLINE, || {
                let s = lock(&state);
                let waiting = s.outbox.values().filter(|p| p.sent).count();
                (waiting == 0 && s.reporting == 0, s.accepted.len())
            })
            .await?;
            if accepted > before {
                return Ok(());
            }
            if start.elapsed() > DEADLINE {
                return Err(format!("worker {w}'s results kept being refused"));
            }
        }
    }

    async fn work_killed(&mut self, w: usize, at: KillAt) -> Result<(), String> {
        let fetched = self.fetch(w).await?;
        let spooled = self.workers[w].w.state().outbox.len();
        match at {
            KillAt::Spooled | KillAt::Torn => {}
            KillAt::Sent if spooled > 0 => self.send_unanswered(w).await?,
            KillAt::Sent => self.send_until_read(w).await?,
            KillAt::Answered => {
                let lost = self.unreported(w);
                if spooled > 0 {
                    self.an_answer(w).await?;
                } else {
                    self.workers[w].w.resend().await;
                }
                self.heartbeat(w).await;
                self.observe(&Cause::Losses(&lost))?;
            }
        }
        self.workers[w].kill();
        let torn = at == KillAt::Torn && !fetched.is_empty();
        if torn {
            self.workers[w].tear()?;
        }
        let back = self.restart_worker(w).await?;
        // Only a kill with something to interrupt counts.
        let name = match at {
            KillAt::Spooled => "spooled",
            KillAt::Sent => "sent",
            KillAt::Answered => "answered",
            KillAt::Torn => "torn",
        };
        if spooled > 0 && (at != KillAt::Torn || torn) {
            *self.report.kills.entry(name).or_default() += 1;
        }
        self.report.replayed += back.batches;
        self.report.torn += u64::from(torn);
        Ok(())
    }

    async fn restart_worker(&mut self, w: usize) -> Result<spool::Reloaded, String> {
        let back = self.workers[w].reload(self.clock.now_secs())?;
        self.connect(w).await?;
        Ok(back)
    }

    /// The worker is killed, its last removed segment is back on disk, and
    /// it starts again: once each key is stored and its lease ended, every
    /// record of the replay is stale and the store counts nothing more.
    /// `false` if there was no such segment.
    async fn replay_segment(&mut self, w: usize) -> Result<bool, String> {
        // Everything it has goes out first, so what's replayed is the
        // segment alone. Committed too: an accepted batch isn't stored yet,
        // and the look below would skip this step by luck.
        self.work(w).await?;
        self.wait_commits().await?;
        let Some(removed) = self.workers[w].removed.clone() else {
            return Ok(false);
        };
        // A crash may have lost an accepted result, whose replay then
        // rightly counts: not this step's case.
        let stored = self.stored();
        if !removed.leases.iter().all(|(k, _)| stored.contains(k)) {
            return Ok(false);
        }
        let authority = self.authority();
        wait_until("the leases of stored keys to end", DEADLINE, || {
            let held = (removed.leases.iter())
                .filter(|(k, _)| authority.in_flight(&InfoHash(*k)))
                .count();
            (held == 0, held)
        })
        .await?;
        if !self.workers[w].is_empty() {
            return Err(format!(
                "worker {w} sent everything, yet its spool isn't empty"
            ));
        }
        self.workers[w].kill();
        self.workers[w].put_back()?;
        self.wait_read().await?;
        let stats = self.run().coord.remote().stats.clone();
        let read =
            || [&stats.records, &stats.committed, &stats.stale].map(|n| n.load(Ordering::Acquire));
        let before = read();
        let records = removed.leases.len() as u64;
        self.restart_worker(w).await?;
        wait_until("the replay to be read", DEADLINE, || {
            let n = stats.records.load(Ordering::Acquire) - before[0];
            (n >= records, n)
        })
        .await?;
        let after = read();
        ledger::replayed_once(records, after[1] - before[1], after[2] - before[2])?;
        Ok(true)
    }

    /// Reports and results under superseded tokens and guessed ones: each
    /// is counted stale, exactly, and changes no lease.
    async fn stale(&mut self, w: usize) -> Result<u64, String> {
        self.send(w).await?;
        self.wait_commits().await?;
        let history = self.workers[w].w.state().history.clone();
        let stored = self.stored();
        let mut sent: Vec<Stale> = Vec::new();
        for (i, &(key, token)) in history.iter().enumerate() {
            let later = |&(k, t): &(Hash, u64)| k == key && t != token;
            if history[i + 1..].iter().any(later) {
                // A result too, for a key that's stored or held under
                // another token now.
                let held = self.ledger.table().contains_key(&key);
                sent.push(Stale {
                    key,
                    token,
                    report: true,
                    record: held || stored.contains(&key),
                });
            }
        }
        let epoch = u64::from(self.authority().epoch());
        let mut guessed: Vec<Hash> = history.iter().rev().map(|h| h.0).collect();
        guessed.extend(self.found.iter().map(|&k| self.keys[k].hash));
        let mut seen = HashSet::new();
        guessed.retain(|k| seen.insert(*k));
        for (n, key) in guessed.into_iter().take(3).enumerate() {
            sent.push(Stale {
                key,
                token: (epoch << 32) | (1 << 31) | n as u64,
                report: true,
                record: true,
            });
        }
        self.send_stale(w, &sent).await
    }

    /// Sends these, all under tokens that aren't current, and checks that
    /// each was counted stale, exactly, and changed no lease. Nothing else
    /// of this worker's may be on its way.
    async fn send_stale(&mut self, w: usize, sent: &[Stale]) -> Result<u64, String> {
        if sent.is_empty() {
            return Ok(0);
        }
        let reports: Vec<OutcomeItem> = (sent.iter())
            .filter(|s| s.report)
            .map(|s| OutcomeItem {
                key: s.key,
                token: s.token,
                outcome: Outcome::Lost {
                    reason: Loss::TimedOut as u8,
                },
            })
            .collect();
        // A batch carries a key once.
        let mut once = HashSet::new();
        let records: Vec<ResultRecord> = (sent.iter())
            .filter(|s| s.record && once.insert(s.key))
            .map(|s| ResultRecord {
                key: InfoHash(s.key),
                token: Token(s.token),
                torrent: self.keys[self.by_hash[&s.key]].torrent.clone(),
                sources: 0,
                metadata_at: self.clock.now_secs(),
                action: None,
                rule_version: 0,
                fix: None,
                private_source: false,
                source_adult: false,
            })
            .collect();
        self.wait_read().await?;
        let server = self.run().coord.server.clone();
        let stats = self.run().coord.remote().stats.clone();
        let before = (
            server.snapshot().stale_reports,
            stats.stale.load(Ordering::Acquire),
            stats.committed.load(Ordering::Acquire),
        );
        let worker = &self.workers[w].w;
        let batch = {
            let mut s = worker.state();
            s.next_batch += 1;
            s.next_batch - 1
        };
        let (n_reports, n_records) = (reports.len() as u64, records.len() as u64);
        let payload = (!records.is_empty()).then(|| worker.seal(batch, &records));
        worker.send_raw(payload, reports).await;
        if !self.heartbeat(w).await {
            return Err(format!("worker {w}'s session ended on stale tokens"));
        }
        let reported = server.snapshot().stale_reports - before.0;
        self.unanswered += n_records;
        // Read, whatever became of them: a record's outcome is counted
        // before the record is.
        self.wait_read().await?;
        let counted = stats.stale.load(Ordering::Acquire) - before.1;
        let committed = stats.committed.load(Ordering::Acquire) - before.2;
        ledger::all_stale((n_reports, n_records), (reported, counted), committed)?;
        self.observe(&Cause::Nothing)?;
        Ok(n_reports + n_records)
    }

    /// One tick, checked against the coordinator's own expiry count, read
    /// right before and after it.
    async fn tick(&mut self) -> Result<(), String> {
        self.observe(&Cause::Nothing)?;
        let monitor = self.run().coord.pipeline.monitor();
        let count = || monitor.lease_stats().expired.load(Ordering::Relaxed);
        // Only those since the coordinator's start: it marks a lease fetched
        // in memory.
        let accepted: HashMap<(Hash, u64), i64> = (self.workers.iter().zip(&self.accepted_before))
            .flat_map(|(w, &from)| w.w.state().accepted_at[from..].to_vec())
            .map(|(k, t, at)| ((k, t), at))
            .collect();
        let server = self.run().coord.server.clone();
        let before = count();
        self.run().on(async move { server.tick().await }).await;
        let counted = count() - before;
        let heard = self.heard.clone();
        let ended = self.observe(&Cause::Tick {
            now_ms: self.clock.now_ms(),
            ttl_ms: TTL_SECS * 1000,
            heard: &heard,
            accepted: &accepted,
        })?;
        ledger::expiries_agree(&ended, counted)
    }

    async fn advance(&mut self, by: Duration) -> Result<(), String> {
        self.clock.advance(by);
        for w in self.reachable() {
            if self.workers[w].w.connected() {
                self.heartbeat(w).await;
            }
        }
        self.tick().await?;
        for w in self.reachable() {
            self.ensure_connected(w).await?;
        }
        self.tick().await?;
        for w in self.reachable() {
            self.heartbeat(w).await;
        }
        Ok(())
    }

    async fn restart_coordinator(&mut self) -> Result<(), String> {
        self.observe(&Cause::Nothing)?;
        let run = self.run.take().expect("a running coordinator");
        run.stop().await?;
        self.start_again(&HashSet::new(), &HashSet::new()).await
    }

    /// Starts a coordinator on the store the last one left. `forgotten` and
    /// `revived` are the keys a crash may do that to ([`Cause::Restart`]).
    async fn start_again(
        &mut self,
        forgotten: &HashSet<Hash>,
        revived: &HashSet<Hash>,
    ) -> Result<(), String> {
        self.generation += 1;
        self.unanswered = 0;
        (self.swarm.generation).store(self.generation, Ordering::Release);
        // A restored lease's TTL starts at the pipeline's start, by the
        // wall clock, which base time may be ahead of.
        let started = SystemClock.now_ms();
        for at in self.heard.values_mut() {
            *at = started;
        }
        let clock: Arc<dyn Clock> = self.clock.clone();
        let run = Running::start(&self.dir.0, clock, self.swarm.clone()).await;
        for (i, w) in self.workers.iter().enumerate() {
            w.w.relay.retarget(run.coord.addr);
            self.accepted_before[i] = w.w.state().accepted_leases.len();
        }
        self.run = Some(run);
        self.ledger.starts_in(self.authority().epoch())?;
        self.observe(&Cause::Restart { forgotten, revived })?;
        for w in self.reachable() {
            let state = self.workers[w].w.state.clone();
            wait_until("the old session to end", DEADLINE, || {
                let ended = lock(&state).ended;
                (ended, ended)
            })
            .await?;
            // An answer of the last run may have come since.
            self.accepted_before[w] = self.workers[w].w.state().accepted_leases.len();
            self.connect(w).await?;
        }
        Ok(())
    }

    /// Saves the fetch queue as the pipeline's saver does every few
    /// minutes of wall time, through the same calls: the authority knows
    /// what the saved rows say.
    async fn save_queue(&self) {
        let monitor = self.run().coord.pipeline.monitor();
        let mut queue = monitor.remote().begin_save();
        queue.extend(monitor.pool().snapshot().await.unwrap());
        let mut store = Store::open(self.db(), StoreConfig::default()).expect("the store");
        store.refresh_fetch_queue(&queue).expect("a saved queue");
        self.authority().end_save(true);
    }

    /// Waits until one of these results is stored, sending batches refused
    /// for now again.
    async fn a_row_of(&self, w: usize, results: &[(Hash, u64)]) -> Result<(), String> {
        let start = Instant::now();
        let state = self.workers[w].w.state.clone();
        loop {
            let (rows, _) = wait_until("a result's row", DEADLINE, || {
                let stored = self.stored();
                let rows = results.iter().filter(|r| stored.contains(&r.0)).count();
                let refused = lock(&state).outbox.values().any(|p| !p.sent);
                (rows > 0 || refused, (rows, refused))
            })
            .await?;
            if rows > 0 {
                return Ok(());
            }
            if start.elapsed() > DEADLINE {
                return Err(format!("worker {w}'s results kept being refused"));
            }
            self.workers[w].w.resend().await;
        }
    }

    /// The worker a planned move takes the key from: the plan's, or another
    /// that's reachable, but never `w`, who can take it.
    fn mover(&self, m: Moved, w: usize) -> Option<usize> {
        let live = self.reachable();
        (live.iter().copied())
            .find(|&i| i == m.from && i != w)
            .or_else(|| live.into_iter().find(|&i| i != w))
    }

    /// `from` is killed and starts again without `key`, then goes offline,
    /// so another worker gets the key. Given back to `from` before its
    /// session's end is seen, the key is taken from it again. Returns the
    /// worker that has it, and the results it then fetched, unsent. One the
    /// coordinator can't reach never hears of it, and fetches nothing.
    async fn change_hands(
        &mut self,
        from: usize,
        key: Hash,
    ) -> Result<(usize, Vec<(Hash, u64)>), String> {
        let start = Instant::now();
        loop {
            self.workers[from].kill();
            self.restart_worker(from).await?;
            self.end_session(from).await?;
            self.regrants().await?;
            let authority = self.authority();
            let to = wait_until("the key to reach a worker", DEADLINE, || {
                let lease = authority.get(&InfoHash(key));
                let to = lease.and_then(|l| {
                    let i = self.workers.iter().position(|w| w.w.id == l.holder)?;
                    let has = self.workers[i].w.state().held.get(&key) == Some(&l.token.0);
                    (has || i == from || self.workers[i].w.relay.is_cut()).then_some(i)
                });
                (to.is_some(), (lease, to))
            })
            .await?;
            drop(authority);
            self.observe(&Cause::Nothing)?;
            match to.1 {
                Some(to) if to != from && self.workers[to].w.relay.is_cut() => {
                    return Ok((to, Vec::new()));
                }
                Some(to) if to != from => return Ok((to, self.fetch(to).await?)),
                _ if start.elapsed() > DEADLINE => {
                    return Err(format!("the key kept going back to worker {from}"));
                }
                _ => {}
            }
        }
    }

    async fn crash(&mut self, c: &Crash) -> Result<(), String> {
        let live = self.reachable();
        let w = if live.contains(&c.worker) {
            c.worker
        } else {
            live[0]
        };
        self.ensure_connected(w).await?;
        self.find(w, &c.before, &[]).await?;
        let mover = c.moved.and_then(|m| Some((m, self.mover(m, w)?)));
        self.report.moves_skipped += u64::from(c.moved.is_some() && mover.is_none());
        if let Some((m, from)) = mover {
            self.ensure_connected(from).await?;
            // What it has fetched goes out before the save.
            self.send(from).await?;
            self.find(from, &[m.key], &[]).await?;
        }
        // Earlier steps' commits aren't this crash's to lose.
        self.wait_commits().await?;
        self.wait_counted().await?;
        self.save_queue().await;
        let (finds, rows, losses) = (self.finds, self.stored().len() as i64, self.losses);
        let held = self.ledger.table().clone();
        let mut fetched = Vec::new();
        if let Some((m, from)) = mover {
            let (to, results) = self.change_hands(from, self.keys[m.key].hash).await?;
            if to == w {
                fetched = results;
            }
        }
        let regranted = self.ledger.table().clone();
        if c.work.is_some() {
            fetched.extend(self.fetch(w).await?);
        }
        if let Some(k) = c.after {
            self.find(w, &[k], &[]).await?;
            if c.counted {
                self.wait_counted().await?;
            }
        }
        if let Some(during) = c.work {
            if during == During::Settled {
                self.send(w).await?;
                // The commits first: until then, the counts still match
                // the rows there are.
                self.wait_commits().await?;
                self.wait_counted().await?;
            } else {
                self.send_until_read(w).await?;
            }
            if during == During::Stored && !fetched.is_empty() {
                self.a_row_of(w, &fetched).await?;
            }
        }
        self.observe(&Cause::Nothing)?;
        let authority = self.authority();
        let in_flight: HashSet<Hash> = (self.keys.iter().map(|k| k.hash))
            .filter(|&k| authority.in_flight(&InfoHash(k)))
            .collect();
        drop(authority);
        (self.run.take().expect("a running coordinator"))
            .crash()
            .await?;
        for w in &self.workers {
            (self.lost_accepted).extend(w.w.state().accepted_leases.iter().copied());
        }
        let view = self.crash_view(&in_flight)?;
        let key = |k: usize| self.keys[k].hash;
        let settled = c.work == Some(During::Settled);
        let made = Uncounted {
            rows: self.stored().len() as i64 - rows,
            losses: self.losses - losses,
            finds: self.finds - finds,
        };
        let since = Since {
            found: c.after.map(key).into_iter().collect(),
            lost: (held.iter().chain(&regranted))
                .filter(|(_, l)| self.ledger.why(l.1) == Some(Why::Lost))
                .map(|(&k, _)| k)
                .collect(),
            kept: ledger::kept(&held, self.ledger.table()),
            // Settled, every count was seen on disk.
            made: if settled { Uncounted::default() } else { made },
        };
        view.explained_by(&since)?;
        self.report.unsaved += view.unsaved.len();
        self.report.ended_since += view.ended_since.len();
        let moved: HashSet<Hash> = (self.ledger.table().iter())
            .filter(|(k, l)| l.0 != WorkerId::LOCAL && view.unnamed.contains(*k))
            .map(|(&k, _)| k)
            .collect();
        self.report.moved += moved.len();
        let u = &mut self.report.uncounted;
        u.rows += view.uncounted.rows;
        u.losses += view.uncounted.losses;
        u.finds += view.uncounted.finds;
        self.report.unfound += view.unfound;
        self.report.crashes += 1;
        self.trace.push(format!("   {view:x?}"));
        // As the server does after a crash, before the pipeline starts.
        (Store::open(self.db(), StoreConfig::default()).expect("the store"))
            .repair_rollups(REPAIR)
            .expect("a recount");
        // From here on, the store's counts go on from what's on disk.
        let disk = Funnel {
            in_flight: queue_rows(&self.db()).len() as i64,
            ..counts(&self.db())
        };
        ledger::adds_up(&disk)?;
        let stored = self.stored().len() as i64;
        if disk.stored != stored {
            return Err(format!(
                "{stored} stored after a crash, recounted as {disk:?}"
            ));
        }
        self.finds = disk.harvested;
        self.losses = disk.lost;
        let forgotten = since.found.union(&moved).copied().collect();
        let revived = self.ledger.may_come_back(&view.named);
        self.start_again(&forgotten, &revived).await
    }

    /// What the crash left, from the store alone and what the run did.
    fn crash_view(&self, in_flight: &HashSet<Hash>) -> Result<CrashView, String> {
        let store = reader(&self.db());
        if !(store.stopped_uncleanly(event::START, event::STOP)).expect("the last event") {
            return Err("the coordinator stopped cleanly: no crash".into());
        }
        let stored = self.stored();
        let mut queue = queue_rows(&self.db());
        let all = queue.len() as i64;
        queue.retain(|q| !stored.contains(&q.info_hash.0));
        let ended = all - queue.len() as i64;
        let saved: HashSet<Hash> = queue.iter().map(|q| q.info_hash.0).collect();
        let unnamed = (queue.iter().filter(|q| q.held.is_none()))
            .map(|q| q.info_hash.0)
            .collect();
        let disk = counts(&self.db());
        let disk = Funnel {
            in_flight: all,
            ..disk
        };
        ledger::adds_up(&disk)?;
        let rows = stored.len() as i64 - disk.stored;
        Ok(CrashView {
            unsaved: (in_flight.iter().copied())
                .filter(|k| !stored.contains(k) && !saved.contains(k))
                .collect(),
            ended_since: saved.difference(in_flight).copied().collect(),
            unnamed,
            named: (queue.iter())
                .filter_map(|q| Some((q.info_hash.0, q.held?.token)))
                .collect(),
            uncounted: Uncounted {
                rows,
                losses: self.losses - disk.lost,
                finds: self.finds - disk.harvested,
            },
            unfound: rows - ended,
        })
    }

    async fn step(&mut self, step: &Step) -> Result<(), String> {
        match step {
            Step::Base(s) => self.base(s).await,
            &Step::WorkKilled { worker, at } => {
                self.ensure_connected(worker).await?;
                self.work_killed(worker, at).await
            }
            &Step::ReplaySegment { worker } => {
                let mut done = false;
                if self.reachable().contains(&worker) {
                    self.ensure_connected(worker).await?;
                    done = self.replay_segment(worker).await?;
                }
                self.report.segments_replayed += u64::from(done);
                self.report.segments_skipped += u64::from(!done);
                Ok(())
            }
            Step::Crash(c) => self.crash(c).await,
            &Step::Refused { worker, skew } => self.refused(worker, skew).await,
        }
    }

    async fn base(&mut self, step: &Base) -> Result<(), String> {
        match *step {
            Base::Find {
                worker,
                ref keys,
                also,
            } => {
                self.ensure_connected(worker).await?;
                self.find(worker, keys, &[]).await?;
                if let Some((other, key)) = also {
                    self.ensure_connected(other).await?;
                    self.find(other, &[key], &[]).await?;
                }
            }
            Base::Work { worker, delay } => {
                self.ensure_connected(worker).await?;
                if delay {
                    self.fetch(worker).await?;
                } else {
                    self.work(worker).await?;
                }
            }
            Base::Stale { worker } => {
                if self.reachable().contains(&worker) {
                    self.ensure_connected(worker).await?;
                    self.report.stale_sent += self.stale(worker).await?;
                } else {
                    self.report.stale_skipped += 1;
                }
            }
            Base::Kill { worker } => self.workers[worker].kill(),
            Base::Restart { worker } => {
                self.restart_worker(worker).await?;
            }
            Base::Partition { worker, cut } => self.workers[worker].w.relay.cut(cut),
            Base::Heal { worker } => {
                self.workers[worker].w.relay.heal();
                self.ensure_connected(worker).await?;
            }
            Base::Sever { worker } => {
                self.sever(worker).await?;
            }
            Base::RestartCoordinator => self.restart_coordinator().await?,
            Base::Expire => {
                self.advance(Duration::from_secs(TTL_SECS as u64 + 1))
                    .await?;
            }
            Base::Tick => {
                let beat = self.run().coord.server.heartbeat_interval();
                self.advance(beat).await?;
            }
            Base::Replay { .. } => unreachable!("a segment replay in this plan"),
        }
        Ok(())
    }

    async fn sever(&mut self, w: usize) -> Result<(), String> {
        self.end_session(w).await?;
        self.connect(w).await
    }

    /// The worker's second list, if one is due.
    async fn relist(&mut self, w: usize) -> Result<(), String> {
        let before = self.told_before(w);
        let worker = &mut self.workers[w].w;
        let Some(listed) = worker.relist().await else {
            return Ok(());
        };
        let worker = worker.id;
        let listed = listed.iter().map(|l| (l.key, l.token)).collect();
        self.report.relisted += 1;
        self.observe(&Cause::Connect {
            worker,
            listed: &listed,
        })?;
        self.told(w, &before, &listed)
    }

    async fn end_session(&mut self, w: usize) -> Result<(), String> {
        self.workers[w].w.relay.sever();
        let state = self.workers[w].w.state.clone();
        wait_until("the severed session to end", DEADLINE, || {
            let ended = lock(&state).ended;
            (ended, ended)
        })
        .await
        .map(drop)
    }

    /// Every worker back, then rounds of work, finds of what a crash lost
    /// and expiry, until every key found has ended.
    async fn drain(&mut self) -> Result<(), String> {
        self.trace.push("drain".into());
        for w in 0..self.workers.len() {
            self.workers[w].w.relay.heal();
            if self.workers[w].w.dead {
                self.restart_worker(w).await?;
            }
            self.ensure_connected(w).await?;
        }
        for round in 0..8 {
            self.sight_local().await?;
            for w in 0..self.workers.len() {
                self.ensure_connected(w).await?;
                self.work(w).await?;
            }
            self.wait_commits().await?;
            self.stranded().await?;
            // Neither in flight nor ended: a crash forgot it.
            let (stored, authority) = (self.stored(), self.authority());
            let again: Vec<usize> = (self.found.iter().copied())
                .filter(|&k| {
                    let key = &self.keys[k];
                    let done = match key.fate {
                        Fate::Fetches => stored.contains(&key.hash),
                        Fate::Lost => true,
                    };
                    !done && !authority.in_flight(&InfoHash(key.hash))
                })
                .collect();
            let left = authority.len() + authority.pending();
            drop(authority);
            if again.is_empty() && left == 0 {
                self.wait_counted().await?;
                // Once more, now that every key has ended.
                for w in 0..self.workers.len() {
                    self.report.segments_at_end += u64::from(self.replay_segment(w).await?);
                    self.report.stale_at_end += self.stale(w).await?;
                    // A stored key found again isn't granted.
                    let stored: Vec<usize> = (self.found.iter().copied())
                        .filter(|&k| self.keys[k].fate == Fate::Fetches)
                        .collect();
                    self.find(w, &stored, &[]).await?;
                }
                return self.wait_counted().await;
            }
            if !again.is_empty() {
                let w = round % self.workers.len();
                self.find(w, &again, &[]).await?;
                continue;
            }
            self.advance(Duration::from_secs(TTL_SECS as u64 + 1))
                .await?;
            self.regrants().await?;
            // A result the coordinator accepted and lost in a crash leaves
            // its lease with a worker that's done with it: past the grace,
            // its second list leaves it out, on the same session.
            for w in 0..self.workers.len() {
                self.relist(w).await?;
            }
            let left = self.unheld(&HashSet::new()).await?;
            assert_eq!(left, 0, "none is allowed");
        }
        Err("still in flight after 8 rounds of work and expiry".into())
    }

    /// Lets the keys an expiry ended be granted again. Their saved rows are
    /// updated first, which takes real time, however fast base time moves.
    async fn regrants(&mut self) -> Result<(), String> {
        let authority = self.authority();
        wait_until("the saved rows of keys to grant again", DEADLINE, || {
            let left = authority.regrants_unsaved();
            (left.is_empty(), left)
        })
        .await?;
        drop(authority);
        self.tick().await
    }

    /// Every lease reaches its holder, but for those a crash left with a
    /// worker that's done with them. A re-grant reaches the worker's own
    /// queue a moment after its session has it, so this waits for it.
    async fn stranded(&mut self) -> Result<(), String> {
        let lost = self.lost_accepted.clone();
        self.report.stranded += self.unheld(&lost).await?;
        Ok(())
    }

    /// Waits until every lease has reached its holder, but for those in
    /// `lost`, and returns how many of these haven't.
    async fn unheld(&mut self, lost: &HashSet<(Hash, u64)>) -> Result<usize, String> {
        let left = wait_until("every lease to reach its holder", DEADLINE, || {
            let mut held = HashSet::new();
            for w in &self.workers {
                let s = w.w.state();
                held.extend(s.held.iter().map(|(&k, &t)| (w.w.id, k, t)));
            }
            let left = ledger::stranded(&self.table(), &held, lost);
            (left.is_ok(), left)
        })
        .await?;
        self.observe(&Cause::Nothing)?;
        Ok(left.unwrap_or_default())
    }

    /// Waits for the commits under way: leases whose results this run of
    /// the coordinator accepted.
    async fn wait_commits(&mut self) -> Result<(), String> {
        let accepted: Vec<(Hash, u64)> = (self.workers.iter().zip(&self.accepted_before))
            .flat_map(|(w, &from)| w.w.state().accepted_leases[from..].to_vec())
            .collect();
        wait_until("the accepted results to commit", DEADLINE, || {
            let table = self.table();
            let left = (accepted.iter())
                .filter(|(k, t)| table.get(k).is_some_and(|l| l.1 == *t))
                .count();
            (left == 0, left)
        })
        .await?;
        self.observe(&Cause::Nothing).map(drop)
    }

    /// The built-in worker's keys (restored at a restart) get a peer by a
    /// worker's sighting. A key whose fetch always fails has none, and its
    /// lease ends as the pool's give-up would end it (as in M8-CHAOS-1).
    async fn sight_local(&mut self) -> Result<(), String> {
        let start = Instant::now();
        self.observe(&Cause::Nothing)?;
        loop {
            let (mut sight, mut give_up) = (Vec::new(), HashSet::new());
            for (key, &(holder, token)) in self.ledger.table() {
                let k = self.by_hash[key];
                if holder == WorkerId::LOCAL && self.keys[k].fate == Fate::Lost {
                    give_up.insert((*key, token));
                } else if holder == WorkerId::LOCAL {
                    sight.push(k);
                }
            }
            for &(key, token) in &give_up {
                let reason = Loss::Unreachable as u8;
                (self.authority()).lost(&InfoHash(key), Token(token), reason);
            }
            self.observe(&Cause::Losses(&give_up))?;
            if sight.is_empty() {
                return Ok(());
            }
            if start.elapsed() > DEADLINE {
                return Err(format!(
                    "the built-in worker still holds {} sighted keys",
                    sight.len()
                ));
            }
            // A public address, dialled only through the swarm.
            let peer = SocketAddr::from(([203, 0, 114, 1], 6881));
            let w = self.reachable()[0];
            self.find(w, &sight, &[peer]).await?;
            // Pacing only: a hint counts once its key is in the pool.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn end_checks(&mut self) -> Result<(), String> {
        let log = lock(&self.log).clone();
        let twice = self.ledger.double_fetches(&log);
        if !twice.is_empty() {
            return Err(format!(
                "exactly-once: fetched twice:\n  {}",
                twice.join("\n  ")
            ));
        }
        let unleased = lock(&self.swarm.unleased).clone();
        if !unleased.is_empty() {
            return Err(format!("exactly-once: {}", unleased.join("\n  ")));
        }
        let found: Vec<(Hash, bool)> = (self.found.iter())
            .map(|&k| (self.keys[k].hash, self.keys[k].fate == Fate::Fetches))
            .collect();
        ledger::ended_right(&found, &self.stored())?;
        self.report.finds = self.finds;
        self.report.fetches = log.len();
        Ok(())
    }

    async fn run_plan(&mut self) -> Result<(), String> {
        if self.workers.is_empty() {
            self.join().await.map_err(|e| format!("joining: {e}"))?;
        }
        for (i, step) in self.plan.steps.clone().iter().enumerate() {
            self.trace.push(format!("{i}: {step:?}"));
            let at = |e| format!("step {i} {step:?}: {e}");
            self.step(step).await.map_err(at)?;
            self.wait_counted().await.map_err(at)?;
        }
        self.drain().await.map_err(|e| format!("drain: {e}"))?;
        self.report.minor = self.plan.other_minor.map(|o| o.1);
        self.never_named()?;
        self.end_checks()
    }

    /// What went wrong, the plan, and what the run saw.
    fn failure(&self, what: &str) -> String {
        let mut s = format!(
            "chaos seed {:#x} failed: {what}\n\n{}\n",
            self.plan.seed, self.plan
        );
        let _ = writeln!(s, "{:?}", self.report);
        if let Some(run) = &self.run {
            let _ = writeln!(s, "server: {:?}", run.coord.server.snapshot());
            let _ = writeln!(s, "intake: {:?}", run.coord.remote().stats);
            let log = lock(&self.log);
            for (key, lease) in self.table() {
                let k = self.by_hash[&key];
                let f: Vec<_> = log.iter().filter(|f| f.key.0 == key).collect();
                let _ = writeln!(s, "in flight: key {k} {lease:?}; fetches {f:?}");
            }
        }
        for w in &self.workers {
            let st = w.w.state();
            let _ = writeln!(
                s,
                "worker {} ({:?}): dead {} cut {} ended {} held {:?} outbox {}",
                w.w.index,
                w.w.id,
                w.w.dead,
                w.w.relay.is_cut(),
                st.ended,
                st.held,
                st.outbox.len(),
            );
        }
        let _ = writeln!(s, "steps run:\n  {}", self.trace.join("\n  "));
        s
    }

    /// Runs the plan, the drain and the end checks. Everything stops either
    /// way, so a failed seed leaves nothing running into the next one.
    async fn finish(mut self) -> Result<Report, String> {
        let started = Instant::now();
        let result = self.run_plan().await.map_err(|e| self.failure(&e));
        for w in &mut self.workers {
            w.w.forget_session();
        }
        if let Some(run) = self.run.take() {
            let stopped = run.stop().await;
            result.and(stopped)?;
        } else {
            result?;
        }
        // The stop flushed every count still in memory: read once more, so
        // one made too many can't have come after the last look.
        let (f, made) = (counts(&self.db()), self.made());
        if !ledger::counted_once(&f, &made) {
            return Err(self.failure(&format!("counted after the end: {f:?}, not {made:?}")));
        }
        self.report.elapsed = started.elapsed();
        Ok(self.report.clone())
    }
}

/// A crash with every result accepted and none written: the workers are
/// done with the leases, and the coordinator has them back. Returns how many
/// there were, and the report of a drain that must end every one.
pub async fn accepted_and_lost(seed: u64) -> Result<(usize, Report), String> {
    let mut plan = Plan::new(seed, Shape::SMOKE);
    (plan.steps, plan.other_minor) = (Vec::new(), None);
    let mut d = Driver::start(plan).await?;
    d.join().await?;
    let keys: Vec<usize> = (0..d.keys.len())
        .filter(|&k| d.keys[k].fate == Fate::Fetches)
        .collect();
    d.find(0, &keys, &[]).await?;
    d.wait_counted().await?;
    d.save_queue().await;
    let lock = Store::open(d.db(), StoreConfig::default()).expect("the store");
    (lock.connection().execute_batch("BEGIN IMMEDIATE")).expect("the write lock");
    d.fetch(0).await?;
    d.send(0).await?;
    let run = d.run.take().expect("a running coordinator");
    run.crash_holding(Some(lock)).await?;
    if !d.stored().is_empty() {
        return Err("a result was written before the crash".into());
    }
    d.lost_accepted = (d.workers[0].w.state().accepted_leases.iter().copied()).collect();
    d.start_again(&HashSet::new(), &HashSet::new()).await?;
    Ok((keys.len(), d.finish().await?))
}

/// Runs one seed: prints its plan (cargo shows it on failure), runs it.
pub async fn run(seed: u64, shape: Shape) -> Result<Report, String> {
    let plan = Plan::new(seed, shape);
    println!("{plan}");
    Driver::start(plan).await?.finish().await
}
