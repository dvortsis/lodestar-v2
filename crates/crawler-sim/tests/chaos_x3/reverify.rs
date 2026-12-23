//! Re-verification (§19.8: "re-verification sampling catches a
//! deliberately corrupted worker"): honest and lying workers side by side,
//! their reports interrupted by kills and cuts and sent twice.
//!
//! The coordinator checks one result in [`ONE_IN`] by fetching the info
//! dict itself. The test holds the sampler's key, so it knows which:
//! - every checked lie names the worker that told it and what it's about,
//!   and no honest worker is ever named, nor for a torrent a liar
//!   reported differently;
//! - only a checked, true row loses the unverified mark;
//! - a named worker, paused as `serve` pauses one, has its claims refused;
//! - a pick whose dict nobody has changes nothing and names nobody.
//!
//! WK-G's gate has one liar at the real rate of 1 in 200. The quarantine
//! itself is `serve`'s, tested beside it (`lodestar`'s `cluster/ops.rs`).
//! [`Pauses`] does what its fallback does (`reverify_failed`): it takes
//! the worker's leases and its new work, but unlike a quarantine it doesn't
//! refuse results already on their way. M8-CHAOS-1's coordinator has no peer finder,
//! without which nothing can be checked, so this starts its own.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use lodestar_cluster::proto::GrantItem;
use lodestar_cluster::{
    Clock, ClusterServer, Coordinator, ManualClock, Pki, ServerConfig, ServerHooks, StoredKeys,
    WorkerId,
};
use lodestar_integrations::SecretStore;
use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::remote::{Clocks, RemoteSink, SinkParts, Standing};
use lodestar_pipeline::reverify::{Mismatch, Sampler, Verdicts};
use lodestar_pipeline::wire::filter_snapshot::WireKeys;
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_sources::{
    BoxFuture, Consent, Fetcher, Kind, Manifest, Network, PluginError, Priority, Risk, SourceCtx,
    SourcePlugin,
};
use lodestar_store::{Prepared, Store, StoreConfig, flags};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::chaos::coord::{reader, wire_key};
use super::chaos::plan::{Cut, Rng};
use super::chaos::relay::Relay;
use super::chaos::worker::Worker;
use super::chaos::{DEADLINE, wait_until};
use super::{Folder, accepted, ensure, lock, prep, prepared, stored, token};

/// One result in this many is checked here (1 in 200 in production).
const ONE_IN: u64 = 2;
/// From an offer to its check, which looks for the row once: the longest
/// a commit may take here. It's 60 s in production.
const SETTLE: Duration = Duration::from_secs(10);
const HONEST: usize = 2;
const LIARS: usize = 2;
/// Each worker's own keys, and those two workers report differently.
const EACH: usize = 8;

/// At most this many of a worker's results are picked, so every pick is
/// checked.
const CHECKS_EACH: usize = 4;

/// What a lie is about.
pub const LIES: [Mismatch; 5] = [
    Mismatch::Name,
    Mismatch::Size,
    Mismatch::Private,
    Mismatch::Files,
    Mismatch::Pieces,
];

/// What interrupts or repeats a worker's report.
pub const FAULTS: [&str; 4] = ["killed before", "killed after", "cut off", "sent twice"];

fn dict(name: &str, files: [(&str, u64); 2], piece: u32, private: bool) -> Vec<u8> {
    let list: String = (files.iter())
        .map(|(p, n)| format!("d6:lengthi{n}e4:pathl{}:{p}ee", p.len()))
        .collect();
    let private = if private { "7:privatei1e" } else { "" };
    format!(
        "d5:filesl{list}e4:name{}:{name}12:piece lengthi{piece}e6:pieces20:{}{private}e",
        name.len(),
        "\0".repeat(20)
    )
    .into_bytes()
}

/// A torrent: its true dict, and what its reporter says of it.
struct Torrent {
    raw: Vec<u8>,
    hash: InfoHash,
    truth: Prepared,
    said: Prepared,
    lie: Option<Mismatch>,
}

fn torrent(prep: &Store, name: &str, lie: Option<Mismatch>) -> Torrent {
    let files = [("feature.mkv", 2_000), ("subs.srt", 100)];
    let private = lie == Some(Mismatch::Private);
    let truth = prepared(prep, dict(name, files, 16_384, private));
    let hash = truth.torrent.info_hash;
    // The dict of another torrent, passed off as this one's.
    let other = match lie {
        None => None,
        Some(Mismatch::Name) => Some(dict(&name.replace("Chaos", "Cheat"), files, 16_384, false)),
        Some(Mismatch::Size) => {
            let bigger = [files[0], ("subs.srt", 900)];
            Some(dict(name, bigger, 16_384, false))
        }
        Some(Mismatch::Files) => {
            let renamed = [("trailer.mkv", 2_000), files[1]];
            Some(dict(name, renamed, 16_384, false))
        }
        Some(Mismatch::Pieces) => Some(dict(name, files, 32_768, false)),
        Some(_) => Some(dict(name, files, 16_384, false)),
    };
    let said = other.map_or(truth.torrent.clone(), |raw| {
        let mut t = prepared(prep, raw).torrent;
        t.info_hash = hash;
        t
    });
    Torrent {
        raw: truth.raw,
        hash,
        truth: truth.torrent,
        said,
        lie,
    }
}

/// The swarm as the coordinator's own fetches see it: every true dict.
struct Swarm(HashMap<InfoHash, Vec<u8>>);

impl Fetcher for Swarm {
    fn fetch(
        &self,
        _: SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let info = self.0.get(&key).cloned();
        Box::pin(async move {
            Ok(Fetched {
                info: info.ok_or(FailureKind::Unreachable)?,
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            })
        })
    }
}

/// The coordinator's peer finder: every key has one peer.
struct Finder;

static FINDER: Manifest = Manifest {
    id: "chaos-peers",
    name: "chaos peers",
    version: "1",
    kinds: &[Kind::PeerFinder],
    networks: &[Network::Bt],
    endpoints: &[],
    risk: Risk::Low,
    consent: Consent::None,
    default_priority: Priority::Normal,
    enabled_by_default: true,
    always_adult: false,
    finds_private: false,
};

impl SourcePlugin for Finder {
    fn manifest(&self) -> &Manifest {
        &FINDER
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async move {
            let mut requests = ctx.peer_requests.take().expect("a peer finder");
            loop {
                tokio::select! {
                    () = ctx.shutdown.requested() => return Ok(()),
                    Some(request) = requests.recv() => {
                        let (done, rx) = oneshot::channel();
                        let _ = request.admit.send(Some(rx));
                        let _ = done.send(vec![SocketAddr::from(([203, 0, 114, 1], 6881))]);
                    }
                }
            }
        })
    }
}

/// Nobody is quarantined or purged, and every clock is the coordinator's.
struct Plain;

impl Standing for Plain {
    fn refuses_late(&self, _: WorkerId) -> bool {
        false
    }
    fn last_purge(&self, _: WorkerId) -> Option<i64> {
        None
    }
}

impl Clocks for Plain {
    fn offset_ms(&self, _: WorkerId) -> i64 {
        0
    }
}

struct Reader(Mutex<Store>);

impl StoredKeys for Reader {
    fn stored(&self, keys: &[InfoHash]) -> Vec<bool> {
        let r = lock(&self.0);
        (keys.iter())
            .map(|k| r.find(k).ok().flatten().is_some())
            .collect()
    }
}

/// Records each verdict, and pauses the worker it names.
struct Pauses {
    server: Weak<ClusterServer>,
    named: Mutex<Vec<(WorkerId, Mismatch)>>,
}

impl Verdicts for Pauses {
    fn failed(&self, worker: WorkerId, mismatch: Mismatch) -> BoxFuture<'static, ()> {
        lock(&self.named).push((worker, mismatch));
        if let Some(s) = self.server.upgrade() {
            s.pause(worker);
            s.authority().evict(worker);
        }
        Box::pin(async {})
    }
}

/// M8-CHAOS-1's `Coord::start`, with [`Finder`].
struct Checked {
    dir: Folder,
    clock: Arc<ManualClock>,
    pipeline: Pipeline,
    server: Arc<ClusterServer>,
    addr: SocketAddr,
    serving: tokio::task::JoinHandle<()>,
    _sink: Arc<RemoteSink>,
}

impl Checked {
    async fn start(name: &str, swarm: Swarm) -> Checked {
        let dir = Folder::new(name);
        let clock = Arc::new(ManualClock::starting_now());
        let db = dir.0.join("lodestar.db");
        let config = PipelineConfig {
            remote_workers: true,
            flush_every: Duration::from_millis(50),
            batch_wait: Duration::from_millis(10),
            ..PipelineConfig::default()
        };
        let store = Store::open(&db, StoreConfig::default()).expect("the store");
        let pipeline = Pipeline::start_with(config, store, vec![Arc::new(Finder)], Arc::new(swarm))
            .await
            .expect("the pipeline");
        let monitor = pipeline.monitor();
        let keys = Arc::new(WireKeys::default());
        keys.set(vec![wire_key()]);
        let stored = || Arc::new(Reader(Mutex::new(reader(&db))));
        let sink = monitor.remote().sink(SinkParts {
            preparer: Mutex::new(reader(&db).preparer()),
            standing: Arc::new(Plain),
            keys,
            stored: stored(),
            clocks: Arc::new(Plain),
            hints_allow_private: false,
        });
        let mut store = Store::open(&db, StoreConfig::default()).expect("the PKI's store");
        let secrets = SecretStore::from_key(&[3; 32]);
        let coordinator =
            Coordinator::open(&mut store, &secrets, clock.now_secs()).expect("the cluster CA");
        let server = ClusterServer::with_hooks(
            Pki {
                coordinator,
                store,
                secrets,
            },
            clock.clone(),
            ServerConfig {
                auto_tick: false,
                ..ServerConfig::default()
            },
            ServerHooks {
                authority: monitor.lease_authority().clone(),
                stored: Some(stored()),
                sink: Some(sink.clone()),
                admission: None,
            },
        )
        .expect("the server");
        monitor.remote().serving(Some(&server), false);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let addr = listener.local_addr().expect("its address");
        let serving = tokio::spawn(server.clone().serve(listener));
        Checked {
            dir,
            clock,
            pipeline,
            server,
            addr,
            serving,
            _sink: sink,
        }
    }

    fn db(&self) -> std::path::PathBuf {
        self.dir.0.join("lodestar.db")
    }

    async fn worker(&self, i: usize) -> Result<Worker, String> {
        let t = token(&self.server, &format!("chaos-{i}")).await;
        Worker::join(i, t, Relay::start(self.addr).await, self.clock.clone()).await
    }

    /// How many records the intake has read.
    fn read(&self) -> u64 {
        let remote = self.pipeline.monitor().remote().clone();
        remote.stats.records.load(Ordering::Acquire)
    }

    async fn stop(self) {
        let remote = self.pipeline.monitor().remote().clone();
        remote.stop_reverify();
        remote.serving(None, false);
        self.server.shutdown();
        let _ = self.serving.await;
        drop(
            self.pipeline
                .shutdown()
                .await
                .expect("a clean pipeline stop"),
        );
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub faults: BTreeMap<&'static str, usize>,
    /// Lies told, those checked, and the kinds those were.
    pub lies: usize,
    pub caught: BTreeMap<&'static str, usize>,
    /// True rows checked.
    pub cleared: usize,
    /// Picks nobody has the dict of.
    pub dark: usize,
}

struct Run {
    c: Checked,
    /// The honest workers, then the liars.
    workers: Vec<Worker>,
    torrents: Vec<Torrent>,
    /// Who reports each torrent first.
    by: Vec<usize>,
    /// Two torrents each reported again, and differently, by another.
    contested: [(usize, usize); 2],
    /// A pick whose dict nobody has.
    dark: usize,
    sampler: [u8; 16],
    rng: Rng,
    report: Report,
    /// Records sent so far, those sent again included.
    sent: u64,
}

impl Run {
    fn picked(&self) -> Vec<bool> {
        let s = Sampler::new(self.sampler, ONE_IN);
        self.torrents.iter().map(|t| s.picks(&t.hash)).collect()
    }

    /// Waits until the intake has read everything sent so far.
    async fn caught_up(&self) -> Result<(), String> {
        wait_until("what was sent before to be read", DEADLINE, || {
            let now = self.c.read();
            (now >= self.sent, (now, self.sent))
        })
        .await
        .map(drop)
    }

    /// Worker `w` finds its torrents and reports them, with one fault.
    async fn turn(&mut self, w: usize) -> Result<(), String> {
        let mine: Vec<usize> = (0..self.by.len()).filter(|&t| self.by[t] == w).collect();
        let hashes: Vec<InfoHash> = mine.iter().map(|&t| self.torrents[t].hash).collect();
        let grants = self.workers[w].find(&hashes, &[]).await?;
        let held: BTreeMap<_, _> = self.workers[w].take_held().into_iter().collect();
        ensure(held.len() == mine.len(), || {
            format!("worker {w} holds {held:?}: {grants:?}")
        })?;
        let says: Vec<([u8; 20], u64, Prepared)> = (mine.iter())
            .map(|&t| {
                let t = &self.torrents[t];
                (t.hash.0, held[&t.hash.0], t.said.clone())
            })
            .collect();
        let worker = &mut self.workers[w];
        let fault = match self.rng.below(4) {
            0 => {
                // Killed with its results unsent; they go on its return.
                worker.report(says, Vec::new(), true).await;
                worker.kill();
                worker.dead = false;
                worker.connect().await?;
                "killed before"
            }
            1 => {
                // Killed once they're stored but not answered: they go
                // again on its return, under leases that ended.
                worker.relay.cut(Cut::Down);
                worker.report(says, Vec::new(), false).await;
                stored(&self.c.db(), &hashes).await?;
                worker.kill();
                worker.dead = false;
                worker.connect().await?;
                "killed after"
            }
            2 => {
                // Until the cut has held something back.
                let cut = [Cut::Up, Cut::Down, Cut::Both][self.rng.below(3)];
                self.caught_up().await?;
                let read = self.c.read();
                let worker = &self.workers[w];
                worker.relay.cut(cut);
                worker.report(says, Vec::new(), false).await;
                if cut == Cut::Down {
                    stored(&self.c.db(), &hashes).await?;
                } else {
                    // Another worker's heartbeat gets through meanwhile.
                    let other = (w + 1) % self.workers.len();
                    ensure(self.workers[other].heartbeat().await, || {
                        format!("worker {other} is gone")
                    })?;
                    ensure(self.c.read() == read, || "a cut let results by".to_owned())?;
                }
                let worker = &self.workers[w];
                ensure(!worker.answered(), || "a cut let an answer by".to_owned())?;
                worker.relay.heal();
                "cut off"
            }
            _ => {
                worker.report(says, Vec::new(), false).await;
                accepted(worker).await?;
                let last = worker.state().last.clone();
                let (payload, _) = last.expect("its last batch");
                worker.send_raw(Some(payload), Vec::new()).await;
                "sent twice"
            }
        };
        let times = 1 + u64::from(matches!(fault, "killed after" | "sent twice"));
        self.sent += times * mine.len() as u64;
        *self.report.faults.entry(fault).or_default() += 1;
        accepted(&self.workers[w]).await?;
        ensure(self.workers[w].heartbeat().await, || {
            format!("worker {w} is gone")
        })
    }

    /// The other worker's word on a torrent that's been reported: a liar's
    /// lie about an honest worker's, the truth about a liar's.
    async fn contradict(&mut self, t: usize, by: usize) -> Result<(), String> {
        let torrent = &self.torrents[t];
        let first = &self.workers[self.by[t]];
        let token = (first.state().history.iter())
            .find(|h| h.0 == torrent.hash.0)
            .map(|h| h.1)
            .expect("its lease");
        let mut said = torrent.truth.clone();
        if torrent.lie.is_none() {
            said.name = "Another name".to_owned();
        }
        let worker = &self.workers[by];
        let record = lodestar_pipeline::wire::ResultRecord {
            key: torrent.hash,
            token: lodestar_cluster::Token(token),
            torrent: said,
            sources: 0,
            metadata_at: self.c.clock.now_secs(),
            action: None,
            rule_version: 0,
            fix: None,
            private_source: false,
            source_adult: false,
        };
        let payload = worker.seal(9_000, &[record]);
        let stats = self.c.pipeline.monitor().remote().stats.clone();
        let n = || {
            let n = |c: &AtomicU64| c.load(Ordering::Acquire);
            (n(&stats.records), n(&stats.stale))
        };
        self.caught_up().await?;
        let before = n();
        self.sent += 1;
        worker.send_raw(Some(payload), Vec::new()).await;
        wait_until("the other word to be read", DEADLINE, || {
            let now = n();
            (now.0 > before.0, now)
        })
        .await?;
        ensure(n() == (before.0 + 1, before.1 + 1), || {
            format!("it wasn't refused as stale: {before:?}, then {:?}", n())
        })
    }

    /// Each row's name and whether it's still marked unverified.
    fn row(&self, t: usize) -> Option<(String, bool)> {
        let row = reader(&self.c.db())
            .find(&self.torrents[t].hash)
            .expect("a lookup")?;
        let row = reader(&self.c.db()).torrent(row).expect("a row")?;
        Some((row.name, row.flags & flags::REMOTE_UNVERIFIED != 0))
    }

    async fn all(&mut self) -> Result<(), String> {
        let remote = self.c.pipeline.monitor().remote().clone();
        let verdicts = Arc::new(Pauses {
            server: Arc::downgrade(&self.c.server),
            named: Mutex::default(),
        });
        let store = Store::open(self.c.db(), StoreConfig::default()).expect("its store");
        let sampler = Sampler::new(self.sampler, ONE_IN);
        ensure(
            remote.start_reverify(store, sampler, verdicts.clone(), SETTLE),
            || "re-verification didn't start".to_owned(),
        )?;
        for i in 0..HONEST + LIARS {
            self.workers.push(self.c.worker(i).await?);
        }
        let mut order: Vec<usize> = (0..self.workers.len()).collect();
        for i in (1..order.len()).rev() {
            order.swap(i, self.rng.below(i + 1));
        }
        for w in order {
            self.turn(w).await.map_err(|e| format!("worker {w}: {e}"))?;
        }
        for (t, by) in self.contested {
            self.contradict(t, by).await?;
        }

        let stats = remote.reverify_stats.clone();
        let n = |c: &AtomicU64| c.load(Ordering::Acquire);
        let picked = self.picked();
        // A check of a row verified already ends as `gone`.
        let want = picked.iter().filter(|p| **p).count() as u64;
        let done = wait_until("every check to be done", SETTLE + DEADLINE, || {
            let ended =
                n(&stats.passed) + n(&stats.failed) + n(&stats.gone) + n(&stats.unverifiable);
            let seen = (ended, n(&stats.sampled));
            (seen.1 >= want && seen.0 >= seen.1, seen)
        })
        .await;
        ensure(done.is_ok(), || format!("{done:?}: {stats:?}"))?;
        ensure(n(&stats.dropped) == 0, || format!("dropped: {stats:?}"))?;

        ensure(n(&stats.unverifiable) > 0, || {
            format!("the dict nobody has: {stats:?}")
        })?;
        let mut expected: Vec<(WorkerId, &str)> = Vec::new();
        for (t, torrent) in self.torrents.iter().enumerate() {
            self.report.lies += usize::from(torrent.lie.is_some());
            let Some((name, unverified)) = self.row(t) else {
                return Err(format!("torrent {t} has no row"));
            };
            ensure(name == torrent.said.name, || {
                format!("torrent {t} is stored as {name:?}")
            })?;
            let checked = picked[t] && t != self.dark;
            self.report.dark += usize::from(t == self.dark);
            let cleared = checked && torrent.lie.is_none();
            ensure(unverified != cleared, || {
                format!(
                    "torrent {t} (checked: {}) is unverified: {unverified}",
                    picked[t]
                )
            })?;
            self.report.cleared += usize::from(cleared);
            if let (true, Some(m)) = (checked, torrent.lie) {
                expected.push((self.workers[self.by[t]].id, m.as_str()));
                *self.report.caught.entry(m.as_str()).or_default() += 1;
            }
        }
        let mut named: Vec<(WorkerId, &str)> = (lock(&verdicts.named).iter())
            .map(|(w, m)| (*w, m.as_str()))
            .collect();
        named.sort();
        named.dedup();
        expected.sort();
        expected.dedup();
        ensure(named == expected, || {
            format!("named {named:?}, but the checked lies were {expected:?}")
        })?;

        // Named: no more work. Honest: as before.
        for (i, w) in self.workers.iter().enumerate() {
            let key = InfoHash([0xc0 + i as u8; 20]);
            let grants = w.find(&[key], &[]).await?;
            let granted = matches!(grants[..], [GrantItem::Granted { .. }]);
            let caught = named.iter().any(|(id, _)| *id == w.id);
            ensure(granted != caught, || {
                format!("worker {i} (caught: {caught}) was granted a key: {granted}")
            })?;
        }
        Ok(())
    }
}

pub async fn run(seed: u64) -> Result<Report, String> {
    let mut rng = Rng::new(seed);
    let scratch = Folder::new(&format!("reverify-prep-{seed:x}"));
    let prep = prep(&scratch);
    let mut by = Vec::new();
    let mut torrents = Vec::new();
    for w in 0..HONEST + LIARS {
        for i in 0..EACH {
            // A liar's first is a lie, of the kinds in turn; most others.
            let lie = (w >= HONEST && (i == 0 || rng.chance(70)))
                .then(|| LIES[(i + w * 3 + seed as usize) % LIES.len()]);
            by.push(w);
            torrents.push(torrent(
                &prep,
                &format!("Chaos Check {seed:x} {w} {i}"),
                lie,
            ));
        }
    }
    // An honest worker's torrent a liar disputes, and the other way round.
    let contested = [(0, HONEST), (HONEST * EACH, 0)];
    // A sampler key under which both are picked, and each worker has a pick
    // and few enough that every one is checked.
    let sampler = loop {
        let mut key = [0; 16];
        key[..8].copy_from_slice(&rng.next_u64().to_le_bytes());
        key[8..].copy_from_slice(&rng.next_u64().to_le_bytes());
        let s = Sampler::new(key, ONE_IN);
        let mut n = [0; HONEST + LIARS];
        for (t, w) in torrents.iter().zip(&by) {
            n[*w] += usize::from(s.picks(&t.hash));
        }
        if contested.iter().all(|c| s.picks(&torrents[c.0].hash))
            && n.iter().all(|n| (1..=CHECKS_EACH).contains(n))
        {
            break key;
        }
    };
    let picks: Vec<usize> = (0..torrents.len())
        .filter(|&t| Sampler::new(sampler, ONE_IN).picks(&torrents[t].hash))
        .filter(|&t| contested.iter().all(|c| c.0 != t))
        .collect();
    let dark = picks[rng.below(picks.len())];
    let dicts = (torrents.iter().enumerate())
        .filter(|(t, _)| *t != dark)
        .map(|(_, t)| (t.hash, t.raw.clone()))
        .collect();
    let swarm = Swarm(dicts);
    let mut r = Run {
        c: Checked::start(&format!("reverify-{seed:x}"), swarm).await,
        workers: Vec::new(),
        torrents,
        by,
        contested,
        dark,
        sampler,
        rng,
        report: Report::default(),
        sent: 0,
    };
    let out = r.all().await;
    r.workers.clear();
    r.c.stop().await;
    out.map(|()| r.report)
        .map_err(|e| format!("reverify seed {seed:#x}: {e}"))
}
