//! What a worker's DHT node holds in memory once its tables are full.
//!
//! The real node on an in-memory socket, on tokio's paused clock, against
//! a scripted network: about ten million nodes, none of them stored. Each
//! one's id follows from its address, so the network is worked out from
//! the question alone. Two in five never answer, and the others lose one
//! packet in ten. Seven simulated hours: the sampler's table is full
//! within the first, and after six the first cooldowns end and are
//! replaced.
//!
//! A worker's node runs with the settings the app gives a worker,
//! `Config::worker`: a switch that's turned on for workers shows here.
//!
//! It runs with production's hash maps (feature `testing-maps`), since
//! `testing` alone swaps in ordered ones of another size, and with the
//! binary's allocator and a worker's purge delay.
//!
//! Linux only (`/proc/self/status`), and a measurement of minutes: ignored
//! unless asked for. CI runs only [`the_table_fills`]. One node a run, each
//! in its own process, as the highest resident size is the process's:
//!
//! ```text
//! MIMALLOC_PURGE_DELAY=10 cargo test --release -p lodestar-dht \
//!   --features testing-maps --test dht_memory -- --ignored --nocapture ipv4
//! ```
//!
//! and the same with `ipv6`, and with `main_node`: the main process's, on
//! IPv4, which answers with what it stores.
#![cfg(target_os = "linux")]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use lodestar_dht::compact::{CompactNodes, NodeId, NodeInfo, encode_nodes};
use lodestar_dht::krpc::{Body, Message, Method, Query, Response, Samples, Want, parse};
use lodestar_dht::node::{Config, HeldFilter, RestartConfig, Source, testing};
use lodestar_metainfo::InfoHash;
use lodestar_network_policy::allows;

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The most a node may add to the process while running. Measured
/// 2026-12-25: 49 MB (IPv6).
/// `lodestar`'s `worker_rss` test counts the same for a worker's DHT.
const PEAK: u64 = 55_000_000;

const HOURS: u64 = 7;
/// One address in this many is a node.
const DENSITY: u64 = 400;
/// Queries from others, a second.
const INCOMING: u64 = 100;
const STEP: Duration = Duration::from_millis(50);

/// SplitMix64: every choice the network makes follows from one number.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// An address's first four id bytes, one to one (a Feistel network)...
fn id_of(ip: u32) -> u32 {
    let (mut l, mut r) = ((ip >> 16) as u16, ip as u16);
    for k in 0..4u64 {
        (l, r) = (r, l ^ mix(u64::from(r) | k << 32) as u16);
    }
    u32::from(l) << 16 | u32::from(r)
}

/// ...and back.
fn ip_of(id: u32) -> u32 {
    let (mut l, mut r) = ((id >> 16) as u16, id as u16);
    for k in (0..4u64).rev() {
        (l, r) = (r ^ mix(u64::from(l) | k << 32) as u16, l);
    }
    u32::from(l) << 16 | u32::from(r)
}

fn public(ip: u32) -> bool {
    allows(SocketAddr::from((Ipv4Addr::from(ip), 1)), false)
}

/// The scripted network. A node is named by an IPv4 address; on IPv6 the
/// same number is part of its /48.
#[derive(Clone, Copy)]
struct Net {
    v6: bool,
}

impl Net {
    fn id(self, ip: u32) -> NodeId {
        let mut id = [0; 20];
        id[..4].copy_from_slice(&id_of(ip).to_be_bytes());
        id[4..12].copy_from_slice(&mix(u64::from(ip)).to_be_bytes());
        id[12..].copy_from_slice(&mix(u64::from(!ip)).to_be_bytes());
        NodeId(id)
    }

    fn addr(self, ip: u32) -> SocketAddr {
        let port = 1024 + (mix(u64::from(ip) | 3 << 40) % 60_000) as u16;
        if self.v6 {
            let (hi, lo) = ((ip >> 16) as u16, ip as u16);
            SocketAddr::from((Ipv6Addr::new(0x2a01, hi, lo, 0, 0, 0, 0, 1), port))
        } else {
            SocketAddr::from((Ipv4Addr::from(ip), port))
        }
    }

    fn ip(self, addr: SocketAddr) -> u32 {
        match addr.ip() {
            IpAddr::V4(ip) => ip.into(),
            IpAddr::V6(ip) => {
                let s = ip.segments();
                u32::from(s[1]) << 16 | u32::from(s[2])
            }
        }
    }

    /// The `n` nodes next to `target`.
    fn near(self, target: &[u8; 20], n: usize) -> Vec<NodeInfo> {
        let first = u32::from_be_bytes([target[0], target[1], target[2], target[3]]);
        (0..=u32::MAX)
            .map(|step| ip_of(first ^ step))
            .filter(|&ip| mix(u64::from(ip) ^ 7 << 40).is_multiple_of(DENSITY) && public(ip))
            .take(n)
            .map(|ip| NodeInfo {
                id: self.id(ip),
                addr: self.addr(ip),
            })
            .collect()
    }

    /// The answer to one query, `None` for silence. `seq` numbers it.
    fn answer(self, bytes: &[u8], to: SocketAddr, me: SocketAddr, seq: u64) -> Option<Vec<u8>> {
        let msg = parse(bytes).ok()?;
        let Body::Query(q) = msg.body else {
            return None;
        };
        let mut r = Response {
            id: self.id(self.ip(to)),
            ..Response::default()
        };
        let mut nodes = Vec::new();
        let mut samples = Vec::new();
        match &q.method {
            Method::FindNode { target, .. } => nodes = self.near(&target.0, 8),
            Method::GetPeers { info_hash, .. } => {
                nodes = self.near(&info_hash.0, 8);
                r.token = Some(b"tokentok");
                if mix(seq ^ 5).is_multiple_of(8) {
                    r.values = (0..20)
                        .map(|k| ip_of(mix(seq * 64 + k) as u32))
                        .filter(|&ip| public(ip))
                        .map(|ip| self.addr(ip))
                        .collect();
                }
            }
            Method::SampleInfohashes { target, .. } => {
                nodes = self.near(&target.0, 8);
                samples = (0..20)
                    .flat_map(|k| self.id(mix(seq * 32 + k) as u32).0)
                    .collect();
                r.interval = Some(6 * 3600);
                r.num = Some(2_000);
            }
            _ => {}
        }
        if !samples.is_empty() {
            r.samples = Samples::new(&samples);
        }
        let nodes = encode_nodes(&nodes, self.v6);
        if self.v6 {
            r.nodes6 = CompactNodes::v6(&nodes)?;
        } else {
            r.nodes = CompactNodes::v4(&nodes)?;
        }
        let msg = Message {
            transaction_id: msg.transaction_id,
            version: None,
            ip: Some(me),
            read_only: false,
            body: Body::Response(r),
        };
        Some(msg.encode())
    }

    /// A `get_peers` from a node anywhere, `None` for an address that
    /// isn't public.
    fn question(self, seq: u64) -> Option<(Vec<u8>, SocketAddr)> {
        let ip = ip_of(mix(seq) as u32);
        let msg = Message {
            transaction_id: b"aa",
            version: None,
            ip: None,
            read_only: false,
            body: Body::Query(Query {
                id: self.id(ip),
                method: Method::GetPeers {
                    info_hash: InfoHash(self.id(mix(seq ^ 77) as u32).0),
                    want: Want::default(),
                    scrape: false,
                    noseed: false,
                },
            }),
        };
        public(ip).then(|| (msg.encode(), self.addr(ip)))
    }
}

/// A line of `/proc/self/status`, in bytes.
fn status(key: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .expect(key);
    kib * 1024
}

/// How far a line of `/proc/self/status` is above `before`. The kernel keeps
/// its high-water mark from rougher counters than the resident size, so the
/// mark can read a little below a size just taken: that's no growth.
fn above(key: &str, before: u64) -> u64 {
    status(key).saturating_sub(before)
}

/// Runs the node for `time` and gives how many nodes the sampler's table
/// held at the end, and the most the process grew by meanwhile.
async fn run(v6: bool, worker: bool, time: Duration) -> (usize, u64) {
    let dir = std::env::temp_dir().join(format!("lodestar-dht-memory-{}", std::process::id()));
    let (state, witness) = (dir.join("state"), dir.join("witness"));
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&witness).unwrap();

    let net = Net { v6 };
    let routers = net.near(&[0x55; 20], 4);
    let me = if v6 {
        "[2a02:1234::1]:6881"
    } else {
        "93.184.216.34:6881"
    };
    let me: SocketAddr = me.parse().unwrap();
    let settings = if worker {
        Config::worker()
    } else {
        Config::default()
    };
    // A worker's node holds every hash, so it gives none out. Both keep
    // their state.
    let config = Config {
        bootstrap: routers.iter().map(|n| n.addr.to_string()).collect(),
        state_path: Some(state.join("dht-state.bin")),
        restart: Some(RestartConfig::new(Some(witness))),
        held: worker.then(|| HeldFilter::new(|_| true)),
        sample_start_delay: Some(Duration::ZERO),
        ..settings
    };

    let before = status("VmRSS:");
    let (tx, mut harvests) = tokio::sync::mpsc::channel(4096);
    let (node, mut port) = testing::start(config, me, 1, Some(tx));
    let start = tokio::time::Instant::now();
    let mut step = tokio::time::interval(STEP);
    let (mut seq, mut sampled, mut hour) = (0u64, 0u64, 0);
    while start.elapsed() < time {
        step.tick().await;
        // One new hash in four is looked up, as many as the node takes.
        while let Ok(h) = harvests.try_recv() {
            if h.source == Source::Sample {
                sampled += 1;
                if sampled.is_multiple_of(4) {
                    node.get_peers(h.info_hash);
                }
            }
        }
        while let Ok((to, bytes)) = port.outbound.try_recv() {
            seq += 1;
            let silent = mix(u64::from(net.ip(to)) ^ 9 << 40) % 100 < 40;
            let lost = mix(seq).is_multiple_of(10);
            if (silent || lost) && !routers.iter().any(|r| r.addr == to) {
                continue;
            }
            if let Some(answer) = net.answer(&bytes, to, me, seq) {
                port.inbound.send((answer, to)).unwrap();
            }
        }
        for _ in 0..INCOMING * STEP.as_millis() as u64 / 1000 {
            seq += 1;
            if let Some(question) = net.question(seq) {
                port.inbound.send(question).unwrap();
            }
        }
        if start.elapsed().as_secs() / 3600 > hour {
            hour += 1;
            let s = node.snapshot().await.expect("the node runs");
            println!(
                "{hour} h: {:.1} MB resident, {:.1} MB at most, {} nodes cooling",
                above("VmRSS:", before) as f64 / 1e6,
                above("VmHWM:", before) as f64 / 1e6,
                s.sample_known
            );
        }
    }
    let known = node.snapshot().await.expect("the node runs").sample_known;
    let peak = above("VmHWM:", before);
    node.shutdown().await.unwrap();
    println!(
        "a clean stop included: {:.1} MB at most",
        above("VmHWM:", before) as f64 / 1e6
    );
    let _ = std::fs::remove_dir_all(&dir);
    (known, peak)
}

async fn measure(v6: bool, worker: bool) {
    let (known, peak) = run(v6, worker, Duration::from_secs(HOURS * 3600)).await;
    assert!(peak <= PEAK, "{peak} bytes at most while running");
    assert_eq!(known, 200_000, "the table is full");
}

/// The scripted network answers and the table fills, on both families, so
/// the measurements below still measure something. Two simulated minutes:
/// CI runs this one, and says nothing of memory.
#[tokio::test(start_paused = true)]
async fn the_table_fills() {
    for v6 in [false, true] {
        let (known, _) = run(v6, true, Duration::from_secs(120)).await;
        assert!(known > 1_000, "{known} nodes, IPv6: {v6}");
    }
}

#[tokio::test(start_paused = true)]
#[ignore = "a measurement of minutes, in release"]
async fn ipv4() {
    measure(false, true).await;
}

#[tokio::test(start_paused = true)]
#[ignore = "a measurement of minutes, in release"]
async fn ipv6() {
    measure(true, true).await;
}

#[tokio::test(start_paused = true)]
#[ignore = "a measurement of minutes, in release"]
async fn main_node() {
    measure(false, false).await;
}
