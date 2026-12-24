//! A remote worker's prepare stage and sealing, run over generated file
//! lists, for the two tests that measure what it holds (`worker_room.rs`
//! its live bytes, `worker_room_rss.rs` its resident set).
//!
//! Each shape runs in a process of its own (the test binary run again for
//! one shape), so nothing an earlier one freed is reused unseen.

use std::collections::HashMap;
use std::fmt;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_cluster::{Token, WorkerId};
use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::StoreFilter;
use lodestar_pipeline::gate::GateStats;
use lodestar_pipeline::parse::{Parses, WORKER_RESULTS};
use lodestar_pipeline::stages::{
    ByteBudget, Charge, Closed, Outbox, OversizeCounts, Queues, Reports, Results, WorkerLeases,
    WorkerStages,
};
use lodestar_pipeline::wire::filter_snapshot::{FilterSnapshot, Judge, Judged, WireKey};
use lodestar_sources::{
    BoxFuture, Discovery, Fetcher, Found, FunnelCounts, Loss, PoolConfig, Shutdown,
};
use lodestar_store::{FilterState, Preparer, RuleSet, SourceId};
use tokio::sync::mpsc;

pub const MIB: usize = 1 << 20;
/// A worker's fetch budget (`worker::runtime::HELD_BYTES`).
const HELD: usize = 4 * MIB;
const SHAPE: &str = "LODESTAR_WORKER_ROOM_SHAPE";
const WORKER: WorkerId = WorkerId(7);

struct Seeded(u64);

impl Seeded {
    fn next(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % below
    }
}

/// How often each kind of character is written: ASCII letters, digits, GBK
/// pairs, and UTF-8 Chinese, Latin and Cyrillic.
type Text = [u64; 6];

const LETTERS: Text = [1, 0, 0, 0, 0, 0];
const GBK: Text = [0, 0, 1, 0, 0, 0];
const CHINESE: Text = [0, 0, 0, 1, 0, 0];
const EUROPEAN: Text = [1, 0, 0, 0, 1, 1];
const MIXED: Text = [2, 1, 2, 2, 1, 1];
const MIXED_UTF8: Text = [2, 1, 0, 2, 1, 1];

/// One generated torrent, `count` times (each its own).
#[derive(Clone, Copy)]
pub struct Shape {
    text: Text,
    /// Random words of this many characters, so nearly each is distinct.
    word: [u64; 2],
    files: u64,
    segments: u64,
    /// Bytes a path segment has at least.
    segment: u64,
    /// The name is GBK, else UTF-8 beyond ASCII: either way there's another
    /// reading to judge.
    legacy: bool,
    pub count: u64,
    /// The results are judged again before they're sealed, as under a newer
    /// filter.
    again: bool,
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for n in self.text.iter().chain(&self.word) {
            write!(f, "{n},")?;
        }
        write!(f, "{},{},{},", self.files, self.segments, self.segment)?;
        let (legacy, again) = (u8::from(self.legacy), u8::from(self.again));
        write!(f, "{legacy},{},{again}", self.count)
    }
}

impl Shape {
    /// The shape this process is to measure, if it was started for one.
    pub fn asked() -> Option<Shape> {
        let asked = std::env::var(SHAPE).ok()?;
        let n: Vec<u64> = asked.split(',').map(|n| n.parse().unwrap()).collect();
        Some(Shape {
            text: n[..6].try_into().unwrap(),
            word: [n[6], n[7]],
            files: n[8],
            segments: n[9],
            segment: n[10],
            legacy: n[11] == 1,
            count: n[12],
            again: n[13] == 1,
        })
    }

    /// Shapes of every text: words short and long, paths short, long and
    /// deep, from small lists to the largest a worker fetches, alone and
    /// three in a row, judged once and again.
    pub fn all() -> Vec<Shape> {
        let largest = lodestar_sources::pool::largest_dict(HELD) as u64;
        let texts = [LETTERS, GBK, CHINESE, EUROPEAN, MIXED, MIXED_UTF8];
        let words = [[2, 6], [3, 3], [6, 9], [12, 12]];
        let paths = [(1, 8), (3, 20), (1, 40), (2, 250), (1, 4000)];
        // Bytes of the info dict, about.
        let sizes = [60_000, 250_000, 1_000_000, 2_000_000, largest - 100_000];
        let mut all = Vec::new();
        for i in 0..60 {
            let (segments, segment) = paths[i % 5];
            let each = 34 + segments * (segment + 8);
            all.push(Shape {
                text: texts[i % 6],
                word: words[(i / 6 + i) % 4],
                files: (sizes[(i / 5) % 5] / each).max(1),
                segments,
                segment,
                legacy: i % 2 == 0,
                count: [1, 3][(i / 2) % 2],
                again: i % 3 == 0,
            });
        }
        all
    }

    /// Runs the test `name` of this binary in a process of its own for this
    /// shape; returns the numbers it printed after `MEASURED`.
    pub fn measured(&self, name: &str) -> Vec<usize> {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(SHAPE, self.to_string())
            // As a worker runs (`lodestar`'s `thp.rs`).
            .env("MIMALLOC_ALLOW_THP", "0")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{self}: {stdout}{stderr}");
        let line = (stdout.lines())
            .find_map(|l| l.split_once("MEASURED "))
            .unwrap_or_else(|| panic!("{self}: {stdout}"));
        let numbers = line.1.split_whitespace();
        numbers.map(|w| w.parse().unwrap()).collect()
    }

    fn write(&self, rng: &mut Seeded, t: &mut Vec<u8>, least: u64) {
        let sum: u64 = self.text.iter().sum();
        let utf8 = |t: &mut Vec<u8>, c: u32| {
            let c = char::from_u32(c).unwrap();
            t.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        };
        while (t.len() as u64) < least.max(1) {
            for _ in 0..self.word[0] + rng.next(self.word[1] - self.word[0] + 1) {
                let mut at = rng.next(sum);
                let kind = (self.text.iter()).position(|&w| {
                    let here = at < w;
                    at = at.saturating_sub(w);
                    here
                });
                match kind.unwrap() {
                    0 => t.push(b'a' + rng.next(26) as u8),
                    1 => t.push(b'0' + rng.next(10) as u8),
                    2 => t.extend([0xb0 + rng.next(39) as u8, 0xa1 + rng.next(94) as u8]),
                    3 => utf8(t, 0x4e00 + rng.next(20_000) as u32),
                    4 => utf8(t, 0xc0 + rng.next(300) as u32),
                    _ => utf8(t, 0x410 + rng.next(64) as u32),
                }
            }
            t.push(b' ');
        }
    }

    /// The `n`th torrent's v1 info dict, written straight to bytes.
    fn dict(&self, n: u64) -> Vec<u8> {
        let mut rng = Seeded(0x9e37_79b9_7f4a_7c15 + n);
        let mut out = b"d5:filesl".to_vec();
        for i in 0..self.files {
            out.extend_from_slice(b"d6:lengthi1e4:pathl");
            for s in 0..self.segments {
                let mut t = Vec::new();
                if s == 0 {
                    t = format!("{i} ").into_bytes();
                }
                self.write(&mut rng, &mut t, self.segment);
                out.extend_from_slice(format!("{}:", t.len()).as_bytes());
                out.extend_from_slice(&t);
            }
            out.extend_from_slice(b"ee");
        }
        let mut name = format!("n{n} ").into_bytes();
        let of = |text| Shape { text, ..*self };
        of(if self.legacy { GBK } else { CHINESE }).write(&mut rng, &mut name, 20);
        out.extend_from_slice(format!("e4:name{}:", name.len()).as_bytes());
        out.extend_from_slice(&name);
        out.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        out.extend_from_slice(&[0; 20]);
        out.push(b'e');
        out
    }
}

/// Hands each dict over once: its bytes were there before the measuring
/// began, as they're the fetch pool's and not the room's.
struct FromMemory(Mutex<HashMap<InfoHash, Vec<u8>>>);

impl Fetcher for FromMemory {
    fn fetch(
        &self,
        _: std::net::SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let info = self.0.lock().unwrap().remove(&key);
        Box::pin(async move {
            Ok(Fetched {
                info: info.ok_or(FailureKind::Refused)?,
                v2: false,
                encrypted: false,
                pex: Vec::new(),
                client: None,
            })
        })
    }
}

/// Where each key ended: sent, or lost.
type Ended = Arc<Mutex<HashMap<InfoHash, Option<Loss>>>>;

struct Told(Ended);

impl Reports for Told {
    fn lost(&self, key: &InfoHash, _: Token, loss: Loss) -> bool {
        self.0.lock().unwrap().insert(*key, Some(loss));
        true
    }
}

/// A worker's outbox: its results' budget, and the judge that seals them.
struct Sealing(Ended, ByteBudget, Arc<Judge>);

impl Outbox<Results> for Sealing {
    async fn send(&self, r: Results) -> Result<(), Closed> {
        let key = r.key;
        let ended = match self.2.judge(r) {
            Judged::Send(record) => {
                drop(record);
                None
            }
            Judged::TooHeavy { .. } => Some(Loss::Oversize),
            Judged::Invalid { .. } => Some(Loss::Invalid),
            other => panic!("{other:?}"),
        };
        self.0.lock().unwrap().insert(key, ended);
        Ok(())
    }

    fn try_charge(&self, bytes: usize) -> Result<Option<Charge>, Closed> {
        Ok(self.1.try_charge(bytes))
    }

    fn has_room(&self) -> bool {
        self.1.has_room()
    }

    async fn charge(&self, bytes: usize) -> Result<Charge, Closed> {
        Ok(self.1.charge(bytes).await)
    }

    async fn send_charged(&self, r: Results, charge: Charge, _: usize) -> Result<(), Closed> {
        let sent = self.send(r).await;
        drop(charge);
        sent
    }
}

fn judge() -> Arc<Judge> {
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let judge = Judge::new(WORKER);
    let snapshot = FilterSnapshot {
        // Tomorrow's, for a run past midnight.
        key: WireKey::new((now / 86_400 + 1) as u32, [9; 32]),
        filter: StoreFilter {
            state: FilterState {
                core_epoch: i64::MAX,
                ..FilterState::default()
            },
            rules: RuleSet::default(),
            class_rules: Vec::new(),
            spam_sigs: Vec::new(),
        },
        lists: Vec::new(),
    };
    assert!(judge.install(&snapshot, 1).is_empty());
    Arc::new(judge)
}

/// Runs a worker's stages over `raws`, and returns how many were sent and
/// how many were left to the main node.
async fn run(raws: Vec<Vec<u8>>, again: bool) -> [usize; 2] {
    let ended = Ended::default();
    let key =
        |raw: &Vec<u8>| InfoHash(lodestar_peer_wire::testing::Seed::v1(raw.clone()).info_hash);
    let infos: HashMap<InfoHash, Vec<u8>> = raws.into_iter().map(|r| (key(&r), r)).collect();
    let keys: Vec<InfoHash> = infos.keys().copied().collect();
    let leases = Arc::new(WorkerLeases::default());
    let (tx, rx) = mpsc::channel(64);
    let (_stop, shutdown) = Shutdown::new();
    let judge = judge();
    let filter = if again {
        Arc::new(lodestar_pipeline::default_filter())
    } else {
        judge.filter()
    };
    assert_eq!(
        filter.current().version != judge.filter().current().version,
        again
    );
    let running = WorkerStages {
        worker: WORKER,
        pool: PoolConfig {
            max_held_bytes: HELD,
            ..PoolConfig::default()
        },
        fetcher: Arc::new(FromMemory(Mutex::new(infos))),
        peer_finders: Vec::new(),
        weights: HashMap::new(),
        restore: Vec::new(),
        preparer: Preparer::from_dict(None, 3, false),
        filter,
        reports: Arc::new(Told(ended.clone())),
        leases: leases.clone(),
        funnel: Arc::new(FunnelCounts::default()),
        gate: Arc::new(GateStats::new(0)),
        stats: Arc::default(),
        adult: Default::default(),
        parses: Parses::worker(lodestar_sources::pool::largest_dict(HELD)),
        oversize: Arc::new(OversizeCounts::default()),
        queues: Queues::worker(),
    }
    .spawn(
        rx,
        shutdown,
        Sealing(ended.clone(), ByteBudget::new(WORKER_RESULTS), judge),
    );
    for (n, k) in keys.iter().enumerate() {
        leases.insert(*k, Token(n as u64 + 1));
        let mut found = Found::key(*k, 0);
        found.peers = vec![([0x2001, 0xdb8, n as u16, 0, 0, 0, 0, 1], 6881).into()];
        let d = Discovery {
            source: SourceId::new(1).unwrap(),
            found,
            at: 1_700_000_000,
            reply: false,
        };
        tx.send(d).await.unwrap();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while ended.lock().unwrap().len() < keys.len() {
        assert!(tokio::time::Instant::now() < deadline, "not all ended");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(running);
    let ended = ended.lock().unwrap();
    let (mut sent, mut left) = (0, 0);
    for e in ended.values() {
        match e {
            None => sent += 1,
            Some(Loss::Oversize) => left += 1,
            // Past what a record on the wire may hold.
            Some(Loss::Invalid) => {}
            other => panic!("{other:?}"),
        }
    }
    [sent, left]
}

/// Runs `shape`, with what `start` returns alive meanwhile, and prints what
/// `grew` makes of it, how many were sent and how many were left to the
/// main node. What's set up once isn't the torrents': done before `start`.
pub fn measure<T>(shape: Shape, start: impl FnOnce() -> T, grew: impl FnOnce(T) -> usize) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let small = Shape { files: 2, ..shape };
    let small = Shape {
        segments: 1,
        segment: 4,
        ..small
    };
    rt.block_on(run(vec![small.dict(9_999)], shape.again));
    let raws = (0..shape.count).map(|n| shape.dict(n)).collect();
    let started = start();
    let [sent, left] = rt.block_on(run(raws, shape.again));
    println!("MEASURED {} {sent} {left}", grew(started));
}
