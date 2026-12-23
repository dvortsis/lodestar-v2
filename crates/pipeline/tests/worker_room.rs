//! A remote worker's prepare stage, measured: from the parse to the verdict,
//! with the results not sent yet, it grows the process's peak resident set
//! by no more than a worker's room ([`WORKER_ROOM`]), for generated file
//! lists of mixed count, depth, name length and encoding, one torrent and
//! several in a row. What's too much for it is reported oversize, for the
//! main node. Linux only (`/proc/self`), as `parse_reserve.rs` is.
//!
//! Each shape is measured in a process of its own (this binary run again
//! for one shape), so no memory an earlier one freed is reused unseen.

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_cluster::{Token, WorkerId};
use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::gate::GateStats;
use lodestar_pipeline::parse::{Parses, WORKER_RESULTS, WORKER_ROOM};
use lodestar_pipeline::stages::{
    ByteBudget, Charge, Closed, FETCHED_BYTES, Outbox, OversizeCounts, Queues, Reports, Results,
    WorkerLeases, WorkerStages,
};
use lodestar_sources::{
    BoxFuture, Discovery, Fetcher, Found, FunnelCounts, Loss, PoolConfig, Shutdown,
};
use lodestar_store::{Preparer, SourceId};
use tokio::sync::mpsc;

const MIB: usize = 1 << 20;
/// Growth allowed past the room: the allocator's and the runtime's.
const SLACK: usize = 8 * MIB;
/// A worker's fetch budget (`worker::runtime::HELD_BYTES`).
const HELD: usize = 4 * MIB;
const SHAPE: &str = "LODESTAR_WORKER_ROOM_SHAPE";

struct Seeded(u64);

impl Seeded {
    fn next(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % below
    }
}

/// How the names are written.
const ASCII: usize = 0;
const GBK: usize = 1;
const UTF8: usize = 2;

/// A v1 info dict written straight to bytes: `files` files of `segs` path
/// segments of about `seg` bytes in `text`, named `name`.
fn dict(name: usize, files: usize, segs: usize, seg: usize, text: usize) -> Vec<u8> {
    let mut rng = Seeded(0x9e37_79b9_7f4a_7c15 + name as u64);
    let mut out = Vec::with_capacity(files * (30 + segs * (seg + 6)) + 128);
    out.extend_from_slice(b"d5:filesl");
    for i in 0..files {
        out.extend_from_slice(b"d6:lengthi1e4:pathl");
        for s in 0..segs {
            let mut t: Vec<u8> = Vec::with_capacity(seg + 8);
            if s == 0 {
                t.extend_from_slice(i.to_string().as_bytes());
            }
            while t.len() < seg.max(1) {
                match text {
                    ASCII => t.push(b"abcdefghijklmnopqrstuvwxyz .-01"[rng.next(31) as usize]),
                    GBK => t.extend([0xb0 + rng.next(39) as u8, 0xa1 + rng.next(94) as u8]),
                    _ => {
                        let c = char::from_u32(0x4e00 + rng.next(20_000) as u32).unwrap();
                        t.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                    }
                }
            }
            out.extend_from_slice(format!("{}:", t.len()).as_bytes());
            out.extend_from_slice(&t);
        }
        out.extend_from_slice(b"ee");
    }
    let name = format!("n{name}");
    out.extend_from_slice(format!("e4:name{}:{name}", name.len()).as_bytes());
    out.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
    out.extend_from_slice(&[0; 20]);
    out.push(b'e');
    out
}

fn status(key: &str) -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with(key)).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<usize>()
        .unwrap()
        * 1024
}

struct FromMemory(HashMap<InfoHash, Vec<u8>>);

impl Fetcher for FromMemory {
    fn fetch(
        &self,
        _: std::net::SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let info = self.0.get(&key).cloned();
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

/// A worker's outbox, but for the sealing.
struct Out(Ended, ByteBudget);

impl Outbox<Results> for Out {
    async fn send(&self, item: Results) -> Result<(), Closed> {
        self.0.lock().unwrap().insert(item.key, None);
        Ok(())
    }

    fn try_charge(&self, bytes: usize) -> Result<Option<Charge>, Closed> {
        Ok(self.1.try_charge(bytes))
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

/// Runs a worker's stages over `raws`, and returns how many were sent and
/// how many were lost as oversize; the rest fails the test.
async fn run(raws: Vec<Vec<u8>>) -> (usize, usize) {
    let ended = Ended::default();
    let key =
        |raw: &Vec<u8>| InfoHash(lodestar_peer_wire::testing::Seed::v1(raw.clone()).info_hash);
    let infos: HashMap<InfoHash, Vec<u8>> = raws.into_iter().map(|r| (key(&r), r)).collect();
    let keys: Vec<InfoHash> = infos.keys().copied().collect();
    let leases = Arc::new(WorkerLeases::default());
    let (tx, rx) = mpsc::channel(64);
    let (_stop, shutdown) = Shutdown::new();
    let filter = Arc::new(lodestar_pipeline::default_filter());
    let oversize = Arc::new(OversizeCounts::default());
    let running = WorkerStages {
        worker: WorkerId(7),
        pool: PoolConfig {
            max_held_bytes: HELD,
            ..PoolConfig::default()
        },
        fetcher: Arc::new(FromMemory(infos)),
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
        oversize: oversize.clone(),
        queues: Queues::worker(),
    }
    .spawn(
        rx,
        shutdown,
        Out(ended.clone(), ByteBudget::new(WORKER_RESULTS)),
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
    let sent = ended.values().filter(|e| e.is_none()).count();
    let over = (ended.values())
        .filter(|e| **e == Some(Loss::Oversize))
        .count();
    assert_eq!(sent + over, keys.len(), "{ended:?}");
    (sent, over)
}

/// Run by [`a_worker_keeps_to_its_room`] in a process of its own.
#[test]
fn measure_one_shape() {
    let Ok(shape) = std::env::var(SHAPE) else {
        return;
    };
    let v: Vec<usize> = shape.split(',').map(|n| n.parse().unwrap()).collect();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    // What's set up once isn't the torrents': done first.
    rt.block_on(run(vec![dict(9_999, 2, 1, 4, GBK)]));
    let raws: Vec<Vec<u8>> = (0..v[4]).map(|n| dict(n, v[0], v[1], v[2], v[3])).collect();
    let total: usize = raws.iter().map(Vec::len).sum();
    let before = status("VmRSS:");
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let (sent, over) = rt.block_on(run(raws));
    let grew = status("VmHWM:").saturating_sub(before);
    println!("GREW {grew} RAW {total} SENT {sent} OVER {over}");
}

#[test]
fn a_worker_keeps_to_its_room() {
    if std::env::var(SHAPE).is_ok() || std::fs::metadata("/proc/self/clear_refs").is_err() {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let largest = lodestar_sources::pool::largest_dict(HELD) as u64;
    let mut rng = Seeded(0x2545_f491_4f6c_dd1d);
    for i in 0..24 {
        // One torrent up to the largest a worker fetches, or six in a row.
        let many = [1, 1, 6][i % 3];
        let text = [GBK, GBK, UTF8, ASCII][i % 4];
        let segs = 1 + rng.next(6);
        let seg = 1 + rng.next(130);
        let most = largest / many / (34 + segs * (seg + 8));
        // Near the largest, but every fourth, which is any size.
        let least = if i % 4 == 3 { most / 8 } else { most * 7 / 8 };
        let files = (least + rng.next(most - least)).max(1);
        let shape = format!("{files},{segs},{seg},{text},{many}");
        let out = Command::new(&exe)
            .args([
                "--exact",
                "measure_one_shape",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(SHAPE, &shape)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{shape}: {stdout}{stderr}");
        let line = stdout
            .lines()
            .find_map(|l| l.find("GREW ").map(|i| &l[i..]))
            .unwrap_or_else(|| panic!("{shape}: {stdout}"));
        let n: Vec<usize> = (line.split_whitespace())
            .filter_map(|w| w.parse().ok())
            .collect();
        let (grew, raw) = (n[0], n[1]);
        // The dicts themselves are the fetch pool's and the stage's queue.
        let dicts = raw.min(HELD + FETCHED_BYTES);
        println!("{shape}: {line}");
        assert!(
            grew <= WORKER_ROOM + dicts + SLACK,
            "{shape}: {line}, of {} MiB",
            WORKER_ROOM / MIB
        );
    }
}
