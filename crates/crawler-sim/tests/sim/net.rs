//! The scripted DHT network the real node talks to.
//!
//! Every simulated node is a row in one table, not a task: the network
//! task takes each datagram the node sends, decides (from the seeded RNG)
//! whether it's lost, rate-limited or answered, and schedules the reply on
//! a virtual-time heap.
//!
//! Routing is modelled on node ids sorted numerically. A node far from a
//! target (by rank) answers with nodes about an eighth of the way closer,
//! so lookups take about log₈(N) hops; a node within the target's
//! neighbourhood answers with the 8 XOR-closest ids it knows there. The 8
//! closest to a live hash hold its swarm and return it as `values`.
//!
//! A reply carries at most K nodes, as a real node's does. Near a
//! target:
//! - [`NetConfig::stale_permille`] puts stale contacts in the responder's
//!   table: addresses that never answer, with ids beside live nodes', so
//!   they compete for the K places and, once listed, sit in a lookup's
//!   closest set and must time out before it ends.
//! - [`NetConfig::stale_known_permille`] and
//!   [`NetConfig::near_known_permille`] make responders' tables differ, so
//!   each closer responder can list contacts the lookup hasn't met.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use lodestar_dht::NodeId;
use lodestar_dht::compact::{CompactNodes, NodeInfo, encode_nodes};
use lodestar_dht::krpc::{self, Body, ErrorBody, Message, Method, Response, Samples, error_code};
use lodestar_dht::node::testing::SimPort;
use lodestar_dht::secure_id;
use lodestar_metainfo::InfoHash;
use tokio::sync::watch;
use tokio::time::{Duration, Instant, sleep_until};

use crate::rng::{Rng, hash};
use crate::scenario::{NetConfig, SwarmConfig};

/// Nodes a reply carries, and the holders of a hash (BEP 5's K).
const K: usize = 8;
/// Ranks either side of a target searched for the XOR-closest.
const WINDOW: usize = 16;

/// Public /8s the simulator draws addresses from (outside every special
/// range, so the node's real endpoint policy applies unchanged).
const PREFIXES: [u8; 12] = [24, 31, 37, 46, 62, 77, 80, 85, 91, 109, 178, 212];

struct SimNode {
    id: NodeId,
    addr: SocketAddr,
    alive: bool,
    bep51: bool,
    /// What it holds, as indices into [`Net::catalogue`] (a 4-byte index
    /// in place of a 20-byte hash keeps a large network small).
    held: Vec<u32>,
    /// Start of the window of `held` this node currently samples, and when
    /// it moves on: until then it answers with the same window (BEP 51).
    window: usize,
    refresh_at: Option<Instant>,
    /// This node's BEP 51 interval (the scenario's, jittered ±25%).
    interval_s: u32,
    /// Queries it has had from us: the index its random decisions key on.
    asked: u64,
    /// (virtual second, queries answered in it).
    rate: (u64, u32),
}

#[derive(Debug, Default, Clone)]
pub struct NetStats {
    pub queries: u64,
    pub ping: u64,
    pub find_node: u64,
    pub get_peers: u64,
    pub sample: u64,
    pub other: u64,
    pub to_dead: u64,
    pub to_unknown: u64,
    pub lost: u64,
    pub rate_limited: u64,
    /// KRPC 202 replies (the scripted error rate).
    pub errors: u64,
    /// KRPC 204 replies to `sample_infohashes` from non-BEP 51 nodes.
    pub unsupported: u64,
    /// `sample_infohashes` asked again before the node's interval: answered
    /// with the same window, as a real node would.
    pub sample_early: u64,
    pub replies: u64,
    pub values_replies: u64,
}

/// One `sample_infohashes` the node sent (CR-SIM-restart's record).
#[derive(Debug, Clone, Copy)]
pub struct SampleAsk {
    pub to: SocketAddr,
    pub sent: Instant,
    /// When the reply reaches the node, and the BEP 51 `interval` it
    /// carries (`None` for a KRPC error). `None` when nothing comes back:
    /// lost, rate-limited, a dead or unknown address, or sent after the
    /// network stopped.
    pub reply: Option<(Instant, Option<u32>)>,
    /// The reply is a KRPC 204 from a non-BEP 51 node, which the sampler
    /// cools in full at once (CR-SAMPLE-BACKOFF-ESCALATE).
    pub unknown: bool,
    /// The reply's place in the in-flight heap.
    seq: u64,
}

impl SampleAsk {
    pub fn new(to: SocketAddr, sent: Instant, reply: Option<(Instant, Option<u32>)>) -> SampleAsk {
        SampleAsk {
            to,
            sent,
            reply,
            unknown: false,
            seq: 0,
        }
    }
}

/// A reply on its way: (due, tie-break, bytes, from).
type InFlight = Reverse<(Instant, u64, Vec<u8>, SocketAddr)>;

pub struct Net {
    cfg: NetConfig,
    /// Keys every per-packet decision, with the node and its query index,
    /// so a change in what the crawler sends elsewhere doesn't reshuffle
    /// this node's luck (A/B arms share their random numbers).
    seed: u64,
    start: Instant,
    /// Sorted by id.
    nodes: Vec<SimNode>,
    by_addr: HashMap<SocketAddr, usize>,
    swarms: HashMap<InfoHash, Vec<SocketAddr>>,
    /// Every hash a node can hold.
    catalogue: Vec<InfoHash>,
    me: SocketAddr,
    heap: BinaryHeap<InFlight>,
    seq: u64,
    pub stats: NetStats,
    /// Every `sample_infohashes` the node sent, in order.
    pub asks: Vec<SampleAsk>,
}

/// A fresh public address no one else has.
pub fn address(rng: &mut Rng, taken: &mut HashMap<SocketAddr, usize>, slot: usize) -> SocketAddr {
    loop {
        let ip = Ipv4Addr::new(
            PREFIXES[rng.below(PREFIXES.len() as u64) as usize],
            rng.below(256) as u8,
            rng.below(256) as u8,
            1 + rng.below(254) as u8,
        );
        let addr = SocketAddr::from((ip, 1024 + rng.below(64_000) as u16));
        if lodestar_network_policy::allows(addr, false) && !taken.contains_key(&addr) {
            taken.insert(addr, slot);
            return addr;
        }
    }
}

/// A fresh port on `ip`, an address no one else has.
fn shared(
    rng: &mut Rng,
    taken: &mut HashMap<SocketAddr, usize>,
    slot: usize,
    ip: IpAddr,
) -> SocketAddr {
    loop {
        let addr = SocketAddr::new(ip, 1024 + rng.below(64_000) as u16);
        if let std::collections::hash_map::Entry::Vacant(e) = taken.entry(addr) {
            e.insert(slot);
            return addr;
        }
    }
}

fn xor(a: &[u8; 20], b: &[u8; 20]) -> [u8; 20] {
    std::array::from_fn(|i| a[i] ^ b[i])
}

impl Net {
    /// Builds the network and the swarms; returns it with the addresses
    /// to bootstrap from.
    pub fn build(
        cfg: &NetConfig,
        swarm: &SwarmConfig,
        seed: u64,
        me: SocketAddr,
        start: Instant,
    ) -> (Net, Vec<SocketAddr>) {
        assert!(
            cfg.nodes >= 2 * WINDOW,
            "a network needs at least {} nodes",
            2 * WINDOW
        );
        let mut rng = Rng::new(seed);
        let mut taken = HashMap::from([(me, usize::MAX)]);
        let catalogue: Vec<InfoHash> = (0..swarm.catalogue)
            .map(|_| InfoHash(rng.bytes20()))
            .collect();
        let mut prev = None;
        let mut nodes: Vec<SimNode> = (0..cfg.nodes)
            .map(|i| {
                let alive = !rng.chance(cfg.dead_permille);
                let bep51 = alive && rng.chance(cfg.bep51_permille);
                let held = if bep51 && !catalogue.is_empty() {
                    (0..cfg.held_per_node)
                        .map(|_| {
                            u32::try_from(rng.below(catalogue.len() as u64))
                                .expect("a catalogue under 2³² hashes")
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let mut id = NodeId(rng.bytes20());
                let addr = match prev {
                    Some(ip)
                        if cfg.shared_ip_permille > 0 && rng.chance(cfg.shared_ip_permille) =>
                    {
                        shared(&mut rng, &mut taken, i, ip)
                    }
                    _ => address(&mut rng, &mut taken, i),
                };
                prev = Some(addr.ip());
                if cfg.bep42_permille > 0 && rng.chance(cfg.bep42_permille) {
                    id = secure_id::with_filler(&addr.ip(), id.0[19], id.0);
                }
                let quarter = u64::from(cfg.sample_interval_s / 4);
                let interval_s = (u64::from(cfg.sample_interval_s) - quarter
                    + rng.below(2 * quarter + 1)) as u32;
                SimNode {
                    id,
                    addr,
                    alive,
                    bep51,
                    held,
                    window: 0,
                    refresh_at: None,
                    interval_s,
                    asked: 0,
                    rate: (u64::MAX, 0),
                }
            })
            .collect();
        nodes.sort_by_key(|n| n.id.0);
        let by_addr = nodes.iter().enumerate().map(|(i, n)| (n.addr, i)).collect();
        let mut peer_addrs = HashMap::new();
        let mut swarms = HashMap::new();
        for h in &catalogue {
            if rng.chance(swarm.live_permille) && !swarms.contains_key(h) {
                let n = 1 + rng.below(swarm.max_peers.max(1) as u64) as usize;
                let peers = (0..n)
                    .map(|_| address(&mut rng, &mut peer_addrs, 0))
                    .collect();
                swarms.insert(*h, peers);
            }
        }
        let bootstrap = nodes
            .iter()
            .filter(|n| n.alive)
            .step_by((cfg.nodes / 16).max(1))
            .take(8)
            .map(|n| n.addr)
            .collect();
        let net = Net {
            cfg: cfg.clone(),
            seed: rng.next_u64(),
            start,
            nodes,
            by_addr,
            swarms,
            catalogue,
            me,
            heap: BinaryHeap::new(),
            seq: 0,
            stats: NetStats::default(),
            asks: Vec::new(),
        };
        (net, bootstrap)
    }

    /// `n` hashes no node samples, with swarms as often as the catalogue's.
    /// From a generator of their own, so the rest of the network is the
    /// same with and without them.
    pub fn add_hashes(&mut self, swarm: &SwarmConfig, n: usize, seed: u64) -> Vec<InfoHash> {
        let mut rng = Rng::new(seed);
        let mut taken = HashMap::new();
        (0..n)
            .map(|_| {
                let h = InfoHash(rng.bytes20());
                if rng.chance(swarm.live_permille) {
                    let peers = 1 + rng.below(swarm.max_peers.max(1) as u64) as usize;
                    let peers = (0..peers)
                        .map(|_| address(&mut rng, &mut taken, 0))
                        .collect();
                    self.swarms.insert(h, peers);
                }
                h
            })
            .collect()
    }

    /// Hashes with a swarm, for the report.
    pub fn live_hashes(&self) -> usize {
        self.swarms.len()
    }

    /// Serves the node until `stop` fires; gives back the network and the
    /// port, for [`Net::drain`] and a restart.
    pub async fn run(
        mut self,
        mut port: SimPort,
        mut stop: watch::Receiver<bool>,
    ) -> (Net, SimPort) {
        loop {
            let next = self.heap.peek().map(|Reverse((at, ..))| *at);
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                Some((to, bytes)) = port.outbound.recv() => self.on_packet(to, &bytes),
                _ = sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => {
                    let now = Instant::now();
                    while self.heap.peek().is_some_and(|Reverse((at, ..))| *at <= now) {
                        let Reverse((_, _, bytes, from)) = self.heap.pop().expect("peeked");
                        let _ = port.inbound.send((bytes, from));
                    }
                }
            }
        }
        (self, port)
    }

    /// After the node has stopped: records the samples it sent once the
    /// network had stopped serving, which go unanswered.
    pub fn drain(&mut self, port: &mut SimPort) {
        while let Ok((to, bytes)) = port.outbound.try_recv() {
            if let Ok(msg) = krpc::parse(&bytes)
                && let Body::Query(q) = &msg.body
                && matches!(q.method, Method::SampleInfohashes { .. })
            {
                self.asks.push(SampleAsk::new(to, Instant::now(), None));
            }
        }
    }

    /// The node's process ended: replies still on their way have nowhere
    /// to go.
    pub fn cut(&mut self) {
        let flying: HashSet<u64> = self.heap.drain().map(|Reverse((_, seq, ..))| seq).collect();
        for ask in &mut self.asks {
            if ask.reply.is_some() && flying.contains(&ask.seq) {
                ask.reply = None;
                ask.unknown = false;
            }
        }
    }

    fn on_packet(&mut self, to: SocketAddr, bytes: &[u8]) {
        let Ok(msg) = krpc::parse(bytes) else {
            return;
        };
        let Body::Query(query) = &msg.body else {
            // The node answering a simulated node's query: none are sent.
            return;
        };
        self.stats.queries += 1;
        match query.method {
            Method::Ping => self.stats.ping += 1,
            Method::FindNode { .. } => self.stats.find_node += 1,
            Method::GetPeers { .. } => self.stats.get_peers += 1,
            Method::SampleInfohashes { .. } => {
                self.stats.sample += 1;
                self.asks.push(SampleAsk::new(to, Instant::now(), None));
            }
            _ => self.stats.other += 1,
        }
        let ask =
            matches!(query.method, Method::SampleInfohashes { .. }).then(|| self.asks.len() - 1);
        let Some(&i) = self.by_addr.get(&to) else {
            self.stats.to_unknown += 1;
            return;
        };
        if !self.nodes[i].alive {
            self.stats.to_dead += 1;
            return;
        }
        let n = self.nodes[i].asked;
        self.nodes[i].asked += 1;
        let seed = self.seed;
        let roll = move |purpose: u64| hash(&[seed, i as u64, n, purpose]);
        let chance = move |purpose: u64, permille: u32| roll(purpose) % 1000 < u64::from(permille);
        if chance(1, self.cfg.loss_permille) {
            self.stats.lost += 1;
            return;
        }
        let second = Instant::now().duration_since(self.start).as_secs();
        if let Some(limit) = self.cfg.rate_limit_qps {
            let rate = &mut self.nodes[i].rate;
            if rate.0 != second {
                *rate = (second, 0);
            }
            if rate.1 >= limit {
                self.stats.rate_limited += 1;
                return;
            }
            rate.1 += 1;
        }
        let errored = chance(2, self.cfg.error_permille);
        let reply = if errored {
            self.stats.errors += 1;
            error(msg.transaction_id, error_code::SERVER, b"busy")
        } else {
            self.answer(i, msg.transaction_id, &query.method)
        };
        let interval = (!errored && self.nodes[i].bep51).then_some(self.nodes[i].interval_s);
        let unknown = !errored && !self.nodes[i].bep51;
        // The reply can be lost on the way back too.
        if roll(3) % 1000 < u64::from(self.cfg.loss_permille) {
            self.stats.lost += 1;
            return;
        }
        let l = self.cfg.latency;
        let ms = if roll(4) % 1000 < u64::from(l.slow_permille) {
            l.slow_ms
        } else {
            l.base_ms + roll(5) % (l.jitter_ms + 1)
        };
        self.seq += 1;
        self.stats.replies += 1;
        let at = Instant::now() + Duration::from_millis(ms);
        if let Some(k) = ask {
            self.asks[k].reply = Some((at, interval));
            self.asks[k].unknown = unknown;
            self.asks[k].seq = self.seq;
        }
        self.heap.push(Reverse((at, self.seq, reply, to)));
    }

    fn answer(&mut self, i: usize, tid: &[u8], method: &Method<'_>) -> Vec<u8> {
        let (nodes, values, samples);
        let mut response = Response {
            id: self.nodes[i].id,
            ..Default::default()
        };
        match method {
            Method::Ping | Method::AnnouncePeer { .. } => {}
            Method::FindNode { target, .. } => {
                nodes = encode_nodes(&self.closer(&target.0, i), false);
                response.nodes = CompactNodes::v4(&nodes).expect("whole entries");
            }
            Method::GetPeers { info_hash, .. } => {
                response.token = Some(b"simtoken");
                // With `samplers_hold`, a node answers for what it samples.
                let holder = self.is_holder(&info_hash.0, i)
                    || (self.cfg.samplers_hold
                        && self.nodes[i]
                            .held
                            .iter()
                            .any(|&h| self.catalogue[h as usize] == *info_hash));
                values = if holder {
                    self.swarms.get(info_hash).cloned().unwrap_or_default()
                } else {
                    Vec::new()
                };
                if values.is_empty() || self.cfg.nodes_with_values {
                    nodes = encode_nodes(&self.closer(&info_hash.0, i), false);
                    response.nodes = CompactNodes::v4(&nodes).expect("whole entries");
                }
                if !values.is_empty() {
                    self.stats.values_replies += 1;
                    response.values = values;
                }
            }
            Method::SampleInfohashes { target, .. } => {
                if !self.nodes[i].bep51 {
                    self.stats.unsupported += 1;
                    return error(tid, error_code::METHOD_UNKNOWN, b"unknown method");
                }
                let now = Instant::now();
                let node = &mut self.nodes[i];
                let take = self.cfg.sample_size.min(node.held.len());
                match node.refresh_at {
                    Some(at) if now < at => self.stats.sample_early += 1,
                    Some(_) => {
                        node.window = (node.window + take) % node.held.len().max(1);
                        node.refresh_at = Some(now + Duration::from_secs(node.interval_s.into()));
                    }
                    None => {
                        node.refresh_at = Some(now + Duration::from_secs(node.interval_s.into()));
                    }
                }
                samples = (0..take)
                    .flat_map(|k| {
                        self.catalogue[node.held[(node.window + k) % node.held.len()] as usize].0
                    })
                    .collect::<Vec<u8>>();
                response.samples = Samples::new(&samples);
                response.interval = Some(node.interval_s);
                response.num = Some(node.held.len() as u32);
                nodes = encode_nodes(&self.closer(&target.0, i), false);
                response.nodes = CompactNodes::v4(&nodes).expect("whole entries");
            }
            _ => return error(tid, error_code::METHOD_UNKNOWN, b"unknown method"),
        }
        Message {
            transaction_id: tid,
            version: Some(b"SM01"),
            ip: Some(self.me),
            read_only: false,
            body: Body::Response(response),
        }
        .encode()
    }

    /// The rank a target would have among the sorted ids.
    fn rank(&self, target: &[u8; 20]) -> usize {
        self.nodes.partition_point(|n| n.id.0 < *target)
    }

    /// The K XOR-closest ids in the target's neighbourhood.
    fn closest(&self, target: &[u8; 20]) -> Vec<usize> {
        let pos = self.rank(target);
        let lo = pos.saturating_sub(WINDOW);
        let hi = (pos + WINDOW).min(self.nodes.len());
        let mut near: Vec<usize> = (lo..hi).collect();
        near.sort_by_key(|&j| xor(&self.nodes[j].id.0, target));
        near.truncate(K);
        near
    }

    fn is_holder(&self, target: &[u8; 20], i: usize) -> bool {
        self.closest(target).contains(&i)
    }

    /// What node `i` knows nearer `target`.
    fn closer(&self, target: &[u8; 20], i: usize) -> Vec<NodeInfo> {
        let pos = self.rank(target);
        let d = i.abs_diff(pos);
        let info = |j: usize| NodeInfo {
            id: self.nodes[j].id,
            addr: self.nodes[j].addr,
        };
        if d > WINDOW {
            let step = d / 8;
            let centre = if i >= pos { pos + step } else { pos - step };
            let lo = centre.saturating_sub(K / 2).min(self.nodes.len() - K);
            return (lo..lo + K).map(info).collect();
        }
        // Near the target: the K XOR-closest of what `i`'s table holds in
        // the neighbourhood, live and stale. Only here: the closest set is
        // where stale entries pile up, and far hops' answers come from
        // well-kept buckets.
        let known = u64::from(self.cfg.near_known_permille);
        let lo = pos.saturating_sub(WINDOW);
        let hi = (pos + WINDOW).min(self.nodes.len());
        let mut out: Vec<NodeInfo> = (lo..hi)
            .filter(|&j| hash(&[self.seed, i as u64, j as u64, 11]) % 1000 < known)
            .map(info)
            .collect();
        if self.cfg.stale_permille > 0 {
            out.extend((lo..hi).flat_map(|j| self.stale(i, j)));
        }
        out.sort_by_key(|n| xor(&n.id.0, target));
        out.truncate(K);
        out
    }

    /// The stale contacts beside node `j` in id space that responder `i`'s
    /// table holds. `j` has `stale_permille / 1000` of them on average,
    /// fixed per node, so the network holds a bounded set, and `i` holds
    /// each with `stale_known_permille`, fixed per (`i`, `j`, contact).
    /// Each keeps `j`'s first 8 bytes, so it's as near any target as `j`
    /// is.
    fn stale(&self, i: usize, j: usize) -> Vec<NodeInfo> {
        let key = |k: u64, purpose: u64| hash(&[self.seed, j as u64, k, purpose]);
        let p = u64::from(self.cfg.stale_permille);
        let n = p / 1000 + u64::from(key(0, 6) % 1000 < p % 1000);
        let known = u64::from(self.cfg.stale_known_permille);
        (1..=n)
            .filter(|&k| hash(&[self.seed, i as u64, j as u64, k, 10]) % 1000 < known)
            .filter_map(|k| {
                let mut id = self.nodes[j].id.0;
                id[8..16].copy_from_slice(&key(k, 7).to_be_bytes());
                id[16..].copy_from_slice(&key(k, 8).to_be_bytes()[..4]);
                let r = key(k, 9);
                let ip = Ipv4Addr::new(
                    PREFIXES[(r % PREFIXES.len() as u64) as usize],
                    (r >> 8) as u8,
                    (r >> 16) as u8,
                    1 + ((r >> 24) % 254) as u8,
                );
                let addr = SocketAddr::from((ip, 1024 + ((r >> 32) % 64_000) as u16));
                // A clash with a live address would answer as that node.
                (lodestar_network_policy::allows(addr, false)
                    && addr != self.me
                    && !self.by_addr.contains_key(&addr))
                .then_some(NodeInfo {
                    id: NodeId(id),
                    addr,
                })
            })
            .collect()
    }

    /// Hashes held per node, for a sanity line in the report.
    pub fn sample_overlap(&self) -> (usize, usize) {
        let mut distinct = BTreeMap::new();
        let mut held = 0;
        for n in &self.nodes {
            held += n.held.len();
            for &h in &n.held {
                distinct.insert(h, ());
            }
        }
        (held, distinct.len())
    }
}

fn error(tid: &[u8], code: i64, message: &[u8]) -> Vec<u8> {
    Message {
        transaction_id: tid,
        version: Some(b"SM01"),
        ip: None,
        read_only: false,
        body: Body::Error(ErrorBody { code, message }),
    }
    .encode()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario;

    fn net() -> Net {
        let s = scenario::healthy();
        let me = SocketAddr::from(([81, 2, 3, 4], 6881));
        Net::build(&s.net, &s.swarm, 9, me, Instant::now()).0
    }

    /// Following `closer` from any node reaches the target's holders in
    /// about log₈(N) hops, getting nearer in rank every hop.
    #[tokio::test]
    async fn lookups_converge_on_the_holders() {
        let n = net();
        let mut rng = Rng::new(5);
        let bound = (n.nodes.len() as f64).log(8.0).ceil() as usize + 2;
        for _ in 0..200 {
            let target = rng.bytes20();
            let pos = n.rank(&target);
            let mut at = rng.below(n.nodes.len() as u64) as usize;
            let mut hops = 0;
            while !n.is_holder(&target, at) {
                let next = n.closer(&target, at);
                assert_eq!(next.len(), K);
                let best = next
                    .iter()
                    .map(|ni| n.by_addr[&ni.addr])
                    .min_by_key(|&j| j.abs_diff(pos))
                    .expect("nodes");
                assert!(
                    best.abs_diff(pos) < at.abs_diff(pos) || n.closest(&target).contains(&best),
                    "hop {hops} did not get closer"
                );
                at = best;
                hops += 1;
                assert!(hops <= bound, "{hops} hops > {bound}");
            }
        }
    }

    /// The holders are the XOR-closest in the target's window.
    #[tokio::test]
    async fn holders_are_xor_closest_in_the_window() {
        let n = net();
        let target = [0x5a; 20];
        let holders = n.closest(&target);
        assert_eq!(holders.len(), K);
        let worst = holders
            .iter()
            .map(|&j| xor(&n.nodes[j].id.0, &target))
            .max()
            .unwrap();
        let pos = n.rank(&target);
        let lo = pos.saturating_sub(WINDOW);
        let hi = (pos + WINDOW).min(n.nodes.len());
        for (j, node) in n.nodes.iter().enumerate().take(hi).skip(lo) {
            if !holders.contains(&j) {
                assert!(xor(&node.id.0, &target) > worst);
            }
        }
    }

    /// A cut forgets only the replies still on their way.
    #[tokio::test(start_paused = true)]
    async fn a_cut_drops_only_replies_in_flight() {
        let mut n = net();
        let now = Instant::now();
        let to = n.nodes[0].addr;
        for (seq, due) in [(1, now), (2, now + Duration::from_secs(1))] {
            n.asks.push(SampleAsk {
                seq,
                ..SampleAsk::new(to, now, Some((due, Some(300))))
            });
        }
        n.asks.push(SampleAsk::new(to, now, None));
        // Reply 1 was delivered; reply 2 is still in the heap.
        n.heap
            .push(Reverse((now + Duration::from_secs(1), 2, Vec::new(), to)));
        n.cut();
        assert!(n.heap.is_empty());
        let replies: Vec<bool> = n.asks.iter().map(|a| a.reply.is_some()).collect();
        assert_eq!(replies, [true, false, false]);
    }

    /// Stale contacts are off by default, listed only near the target,
    /// fixed per node, beside a node in id space and never a live address.
    /// A reply is the K XOR-closest of both kinds, so stale contacts take
    /// places live nodes would have had.
    #[tokio::test]
    async fn near_replies_are_the_k_closest_of_both_kinds() {
        let mut n = net();
        let target = [0x5a; 20];
        let pos = n.rank(&target);
        let near = pos.min(n.nodes.len() - 1);
        let far = (pos + n.nodes.len() / 2) % n.nodes.len();
        let in_net = |r: &[NodeInfo]| r.iter().filter(|x| n.by_addr.contains_key(&x.addr)).count();
        let off = n.closer(&target, near);
        assert_eq!(off.len(), K);
        assert_eq!(in_net(&off), K, "off: no stale contacts");
        n.cfg.stale_permille = 1_750;
        let reply = n.closer(&target, near);
        assert_eq!(reply, n.closer(&target, near), "fixed per node");
        assert_eq!(reply.len(), K, "at most K");
        assert!(in_net(&reply) < K, "stale contacts displace live nodes");
        let dist: Vec<_> = reply.iter().map(|x| xor(&x.id.0, &target)).collect();
        assert!(dist.is_sorted(), "closest first");
        let lo = pos.saturating_sub(WINDOW);
        let hi = (pos + WINDOW).min(n.nodes.len());
        for s in reply.iter().filter(|x| !n.by_addr.contains_key(&x.addr)) {
            assert!((lo..hi).any(|j| n.nodes[j].id.0[..8] == s.id.0[..8]));
        }
        // Every neighbour left out is farther than the farthest listed.
        for node in &n.nodes[lo..hi] {
            if !reply.iter().any(|x| x.id == node.id) {
                assert!(xor(&node.id.0, &target) > dist[K - 1]);
            }
        }
        assert!(far.abs_diff(pos) > WINDOW);
        assert_eq!(in_net(&n.closer(&target, far)), K, "far replies list none");
    }

    /// With every table whole, every responder near a target lists the
    /// same K. With partial tables, responders differ, each one's reply
    /// is fixed, and the stale contacts they list all come from the
    /// network's bounded set.
    #[tokio::test]
    async fn partial_tables_make_near_replies_differ() {
        let mut n = net();
        n.cfg.stale_permille = 3_000;
        let target = [0x5a; 20];
        let pos = n.rank(&target);
        let lo = pos.saturating_sub(WINDOW);
        let hi = (pos + WINDOW).min(n.nodes.len());
        let replies =
            |n: &Net| -> Vec<Vec<NodeInfo>> { (lo..hi).map(|i| n.closer(&target, i)).collect() };
        let whole = replies(&n);
        assert!(whole.iter().all(|r| *r == whole[0]), "whole tables agree");
        // Every stale contact the neighbourhood holds, from whole tables.
        let pool: HashSet<SocketAddr> = (lo..hi)
            .flat_map(|j| n.stale(lo, j))
            .map(|x| x.addr)
            .collect();
        n.cfg.stale_known_permille = 500;
        n.cfg.near_known_permille = 150;
        let partial = replies(&n);
        assert_eq!(partial, replies(&n), "fixed per responder");
        let distinct: HashSet<&Vec<NodeInfo>> = partial.iter().collect();
        assert!(distinct.len() > partial.len() / 2, "responders differ");
        let listed: HashSet<SocketAddr> = partial
            .iter()
            .flatten()
            .filter(|x| !n.by_addr.contains_key(&x.addr))
            .map(|x| x.addr)
            .collect();
        assert!(
            listed.is_subset(&pool),
            "stale contacts from the bounded set"
        );
        let first: HashSet<SocketAddr> = whole[0].iter().map(|x| x.addr).collect();
        assert!(!listed.is_subset(&first), "partial tables reach deeper");
        // A responder holds about half of the pool.
        let held: usize = (lo..hi).map(|j| n.stale(lo, j).len()).sum();
        assert!(
            (pool.len() / 4..pool.len() * 3 / 4).contains(&held),
            "{held} of {}",
            pool.len()
        );
    }

    /// With `nodes_with_values`, a holder's `get_peers` reply lists nodes
    /// beside its values; off, values alone.
    #[tokio::test]
    async fn holders_list_nodes_with_values_when_asked() {
        let mut n = net();
        // Catalogue order, not the swarms map's: the same pick every run.
        let hash = *n
            .catalogue
            .iter()
            .find(|h| n.swarms.contains_key(*h))
            .expect("a live hash");
        let i = n.closest(&hash.0)[0];
        let ask = |n: &mut Net| {
            let reply = n.answer(
                i,
                b"t1",
                &Method::GetPeers {
                    info_hash: hash,
                    want: Default::default(),
                    scrape: false,
                    noseed: false,
                },
            );
            let Body::Response(r) = krpc::parse(&reply).unwrap().body else {
                panic!("expected a response")
            };
            (r.values.len(), r.nodes.raw().len() / 26)
        };
        let (values, nodes) = ask(&mut n);
        assert!(values > 0);
        assert_eq!(nodes, 0, "off: values alone");
        n.cfg.nodes_with_values = true;
        let (values, nodes) = ask(&mut n);
        assert!(values > 0);
        assert_eq!(nodes, K, "on: nodes beside the values");
    }

    /// Samples rotate through what a node holds once per interval, and
    /// wrap around; asking early gets the same window back.
    #[tokio::test(start_paused = true)]
    async fn samples_rotate_per_interval_and_wrap() {
        let mut n = net();
        let i = n.nodes.iter().position(|x| x.bep51).expect("a BEP 51 node");
        let held = n.nodes[i].held.len();
        let size = n.cfg.sample_size;
        let target = Method::SampleInfohashes {
            target: NodeId([0; 20]),
            want: Default::default(),
        };
        let mut seen = Vec::new();
        let interval = n.nodes[i].interval_s;
        let base = n.cfg.sample_interval_s;
        assert!((base - base / 4..=base + base / 4).contains(&interval));
        let ask = |n: &mut Net| {
            let reply = n.answer(i, b"t1", &target);
            let msg = krpc::parse(&reply).unwrap();
            let Body::Response(r) = msg.body else {
                panic!("expected a response")
            };
            assert_eq!(r.interval, Some(interval));
            assert_eq!(r.num, Some(held as u32));
            r.samples.unwrap().iter().collect::<Vec<_>>()
        };
        for _ in 0..(held / size + 2) {
            let window = ask(&mut n);
            // Early: the same window, counted.
            tokio::time::advance(Duration::from_secs(u64::from(interval) - 1)).await;
            assert_eq!(ask(&mut n), window);
            tokio::time::advance(Duration::from_secs(1)).await;
            seen.extend(window);
        }
        assert_eq!(n.stats.sample_early, (held / size + 2) as u64);
        let hash = |k: usize| n.catalogue[n.nodes[i].held[k] as usize];
        assert_eq!(seen[..held], (0..held).map(hash).collect::<Vec<_>>());
        assert_eq!(seen[held], hash(0), "wraps to the start");
    }
}
