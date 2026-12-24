//! A remote worker's prepare stage and sealing, run over generated file
//! lists, for the two tests that measure what it holds (`worker_room.rs`
//! its live bytes, `worker_room_rss.rs` its resident set).
//!
//! Each case runs in a process of its own (the test binary run again for
//! one case), so nothing an earlier one freed is reused unseen.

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
const CASE: &str = "LODESTAR_WORKER_ROOM_CASE";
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
/// pairs, single bytes past ASCII, and UTF-8 Chinese, Latin and Cyrillic.
type Text = [u64; 7];

const LETTERS: Text = [1, 0, 0, 0, 0, 0, 0];
const GBK: Text = [0, 0, 1, 0, 0, 0, 0];
const BYTES: Text = [0, 0, 0, 1, 0, 0, 0];
const CHINESE: Text = [0, 0, 0, 0, 1, 0, 0];
const EUROPEAN: Text = [1, 0, 0, 0, 0, 1, 1];
const MIXED: Text = [2, 1, 2, 1, 2, 1, 1];
const MIXED_UTF8: Text = [2, 1, 0, 0, 2, 1, 1];

/// One generated torrent's file list.
#[derive(Clone, Copy)]
pub struct Shape {
    text: Text,
    /// Random words of this many characters, so nearly each is distinct.
    word: [u64; 2],
    files: u64,
    segments: u64,
    /// Bytes a path segment has at least.
    segment: u64,
    /// The name's text. Any but ASCII letters has another reading to judge.
    name: Text,
    layout: Layout,
}

/// How the file list is written.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    /// A v1 list, every folder of its own.
    Listed = 0,
    /// The same, each file a link with a target as deep as its path.
    Links = 1,
    /// A v2 tree: every file in the same folder, `segments` deep.
    Tree = 2,
}

/// The heaviest cases a random search found (2026-12-24): alone, in a row,
/// and the heaviest that are sent.
const HEAVIEST: [&str; 9] = [
    "1;0,0,5,0,0,0,2,2,3,202,64,4,0,0,0,0,1,0,0,0;2,0,2,0,2,0,1,6,7,18122,30,1,0,0,1,0,0,0,0,2;0,2,0,2,5,2,2,13,14,1150,30,8,1,0,0,0,0,0,0,0;1,5,0,5,0,0,1,8,8,30215,2,8,1,0,0,0,0,0,0,0",
    "0;0,1,2,2,0,0,0,3,7,16393,40,20,2,1,2,1,2,1,1,2",
    "1;2,5,1,1,0,0,2,6,9,11264,3,4,0,0,0,0,1,0,0,0;2,1,0,0,1,0,1,2,2,8387,64,24,0,0,0,0,1,0,0,2",
    "1;2,5,1,1,0,0,1,6,9,14316,3,4,0,0,1,0,0,0,0,0;5,1,0,0,0,0,0,3,3,8554,64,12,1,0,0,0,0,0,0,2",
    "0;1,1,2,0,0,0,0,8,8,8676,60,8,1,0,0,0,0,0,0,2;1,1,0,2,1,1,0,8,11,1050,2,8,0,0,0,1,0,0,0,0;5,2,1,0,2,0,2,12,15,574,2,1,2,1,2,1,2,1,1,1",
    "0;1,0,0,1,0,0,2,6,7,134,12,250,1,0,0,0,0,0,0,0;0,1,0,1,0,0,5,12,12,10650,12,12,0,0,1,0,0,0,0,0",
    "0;2,1,0,1,0,0,5,12,12,10680,12,12,0,0,1,0,0,0,0,0;1,0,0,1,0,0,2,7,7,144,24,125,2,1,2,1,2,1,1,0",
    "0;0,0,1,1,0,0,0,2,5,1929,64,12,0,0,1,0,0,0,0,0",
    "1;2,1,5,1,0,0,2,2,12,909,1,400,0,0,0,0,1,0,0,0;0,2,5,0,0,5,0,6,6,5970,63,1,0,0,1,0,0,0,0,0;0,5,2,0,5,0,1,4,4,50041,1,1,2,1,2,1,2,1,1,0",
];

/// Torrents a worker prepares in a row, each its own. `again`: their
/// results are judged again before they're sealed, as under a newer filter.
#[derive(Clone)]
pub struct Case {
    torrents: Vec<Shape>,
    again: bool,
}

impl fmt::Display for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", u8::from(self.again))?;
        for t in &self.torrents {
            let counts = [t.files, t.segments, t.segment];
            let all = t.text.iter().chain(&t.word).chain(&counts).chain(&t.name);
            let all: Vec<String> = all.map(u64::to_string).collect();
            write!(f, ";{},{}", all.join(","), t.layout as u8)?;
        }
        Ok(())
    }
}

impl Case {
    /// The case this process is to measure, if it was started for one.
    pub fn asked() -> Option<Case> {
        std::env::var(CASE).ok().map(|c| Case::read(&c))
    }

    /// A case as it's written.
    fn read(asked: &str) -> Case {
        let (again, torrents) = asked.split_once(';').unwrap();
        let torrent = |t: &str| {
            let n: Vec<u64> = t.split(',').map(|n| n.parse().unwrap()).collect();
            Shape {
                text: n[..7].try_into().unwrap(),
                word: n[7..9].try_into().unwrap(),
                files: n[9],
                segments: n[10],
                segment: n[11],
                name: n[12..19].try_into().unwrap(),
                layout: [Layout::Listed, Layout::Links, Layout::Tree][n[19] as usize],
            }
        };
        Case {
            torrents: torrents.split(';').map(torrent).collect(),
            again: again == "1",
        }
    }

    /// Cases of every text: words short and long, paths from one segment to
    /// 64, from small lists to the largest a worker fetches, alone, in a row
    /// and a large one beside a small one, judged once and again.
    pub fn all() -> Vec<Case> {
        let largest = lodestar_sources::pool::largest_dict(HELD) as u64;
        let texts = [LETTERS, GBK, BYTES, CHINESE, EUROPEAN, MIXED, MIXED_UTF8];
        let words = [[2, 6], [3, 3], [6, 9], [12, 12]];
        let paths = [
            (1, 8),
            (3, 20),
            (1, 40),
            (8, 12),
            (64, 1),
            (2, 250),
            (24, 16),
            (1, 4000),
            (48, 10),
        ];
        // Bytes of the info dict, about.
        let sizes = [60_000, 250_000, 1_000_000, 2_000_000, largest - 200_000];
        let mut all: Vec<Case> = HEAVIEST.iter().map(|c| Case::read(c)).collect();
        for i in 0..90 {
            let (segments, segment) = paths[i % 9];
            let shape = |bytes: u64| Shape {
                text: texts[i % 7],
                word: words[(i / 7 + i) % 4],
                files: (bytes / (34 + segments * (segment + 8))).max(1),
                segments,
                segment,
                name: [GBK, CHINESE, BYTES, LETTERS][i % 4],
                layout: match i % 11 {
                    3 => Layout::Links,
                    7 | 10 => Layout::Tree,
                    _ => Layout::Listed,
                },
            };
            let bytes = sizes[(i / 9) % 5];
            let small = Shape {
                files: 17_000,
                segments: 1,
                segment: 8,
                text: LETTERS,
                layout: Layout::Listed,
                ..shape(bytes)
            };
            all.push(Case {
                torrents: match (i / 2) % 3 {
                    0 => vec![shape(bytes)],
                    1 => vec![shape(bytes); 3],
                    _ => vec![small, shape(bytes), small],
                },
                again: i % 3 == 0,
            });
        }
        all
    }

    /// What the allocator can't show: the smaller copy of the list of
    /// folders while it grows (24 bytes each).
    fn hidden(&self) -> usize {
        let folders = |t: &Shape| match t.layout {
            Layout::Tree => t.segments,
            _ => t.files * (t.segments - 1),
        };
        self.torrents.iter().map(folders).max().unwrap_or(0) as usize * 24
    }

    /// Runs the test `name` of this binary in a process of its own for this
    /// case; returns the numbers it printed after `MEASURED`.
    pub fn measured(&self, name: &str) -> Vec<usize> {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(CASE, self.to_string())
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
}

impl Shape {
    fn write(&self, text: &Text, rng: &mut Seeded, t: &mut Vec<u8>, least: u64) {
        let sum: u64 = text.iter().sum();
        let utf8 = |t: &mut Vec<u8>, c: u32| {
            let c = char::from_u32(c).unwrap();
            t.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        };
        while (t.len() as u64) < least.max(1) {
            for _ in 0..self.word[0] + rng.next(self.word[1] - self.word[0] + 1) {
                let mut at = rng.next(sum);
                let kind = text.iter().position(|&w| {
                    let here = at < w;
                    at = at.saturating_sub(w);
                    here
                });
                match kind.unwrap() {
                    0 => t.push(b'a' + rng.next(26) as u8),
                    1 => t.push(b'0' + rng.next(10) as u8),
                    2 => t.extend([0xb0 + rng.next(39) as u8, 0xa1 + rng.next(94) as u8]),
                    3 => t.push(0xa1 + rng.next(63) as u8),
                    4 => utf8(t, 0x4e00 + rng.next(20_000) as u32),
                    5 => utf8(t, 0xc0 + rng.next(300) as u32),
                    _ => utf8(t, 0x410 + rng.next(64) as u32),
                }
                // Short segments stay short.
                if t.len() as u64 >= least.max(1) {
                    return;
                }
            }
            t.push(b' ');
        }
    }

    /// The `n`th torrent's info dict, written straight to bytes.
    fn dict(&self, n: u64) -> Vec<u8> {
        let mut rng = Seeded(0x9e37_79b9_7f4a_7c15 + n);
        let string = |out: &mut Vec<u8>, t: &[u8]| {
            out.extend_from_slice(format!("{}:", t.len()).as_bytes());
            out.extend_from_slice(t);
        };
        let mut out = b"d".to_vec();
        if self.layout == Layout::Tree {
            out.extend_from_slice(b"9:file treed");
            for _ in 1..self.segments {
                let mut t = Vec::new();
                self.write(&self.text, &mut rng, &mut t, self.segment);
                string(&mut out, &t);
                out.push(b'd');
            }
            for i in 0..self.files {
                let mut t = format!("{i:06} ").into_bytes();
                self.write(&self.text, &mut rng, &mut t, self.segment);
                string(&mut out, &t);
                out.extend_from_slice(b"d0:d6:lengthi1e11:pieces root32:");
                out.extend_from_slice(&[7; 32]);
                out.extend_from_slice(b"ee");
            }
            out.extend((0..self.segments).map(|_| b'e'));
            out.extend_from_slice(b"12:meta versioni2e");
        } else {
            out.extend_from_slice(b"5:filesl");
            for i in 0..self.files {
                let links = self.layout == Layout::Links;
                let keys: &[&[u8]] = if links {
                    &[b"d4:attr1:l6:lengthi0e4:pathl", b"e12:symlink pathl"]
                } else {
                    &[b"d6:lengthi1e4:pathl"]
                };
                for key in keys {
                    out.extend_from_slice(key);
                    for s in 0..self.segments {
                        let mut t = Vec::new();
                        if s == 0 {
                            t = format!("{i} ").into_bytes();
                        }
                        self.write(&self.text, &mut rng, &mut t, self.segment);
                        string(&mut out, &t);
                    }
                }
                out.extend_from_slice(b"ee");
            }
            out.push(b'e');
        }
        let mut name = format!("n{n} ").into_bytes();
        self.write(&self.name, &mut rng, &mut name, 20);
        out.extend_from_slice(b"4:name");
        string(&mut out, &name);
        out.extend_from_slice(b"12:piece lengthi16384e");
        if self.layout != Layout::Tree {
            out.extend_from_slice(b"6:pieces20:");
            out.extend_from_slice(&[0; 20]);
        }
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

/// The info dicts by the hash each is found under.
fn by_key(raws: impl Iterator<Item = Vec<u8>>) -> HashMap<InfoHash, Vec<u8>> {
    let key = |raw: &[u8]| lodestar_metainfo::Info::parse(raw).unwrap().primary_hash();
    raws.map(|raw| (key(&raw), raw)).collect()
}

/// Runs a worker's stages over `infos`, and returns how many were sent and
/// how many were left to the main node.
async fn run(infos: HashMap<InfoHash, Vec<u8>>, again: bool) -> [usize; 2] {
    let ended = Ended::default();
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

/// Runs `case`, with what `start` returns alive meanwhile, and prints what
/// `grew` makes of it, how many were sent, how many were left to the
/// main node, and [`Case::hidden`]. What's set up once isn't the torrents': done before `start`.
pub fn measure<T>(case: Case, start: impl FnOnce() -> T, grew: impl FnOnce(T) -> usize) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let small = Shape {
        files: 2,
        segments: 1,
        segment: 4,
        ..case.torrents[0]
    };
    rt.block_on(run(by_key([small.dict(9_999)].into_iter()), case.again));
    let infos = by_key((0..).zip(&case.torrents).map(|(n, t)| t.dict(n)));
    let started = start();
    let [sent, left] = rt.block_on(run(infos, case.again));
    println!("MEASURED {} {sent} {left} {}", grew(started), case.hidden());
}
