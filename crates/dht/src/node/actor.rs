//! The node's event loop. See the module docs in `node/mod.rs`.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rand::RngExt;
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use lodestar_metainfo::InfoHash;

use super::hints::{self, Hint, Hints};
use super::ledger::{self, HintOutcome, LedgerEnd, QueryPurpose};
use super::limits::{Network, SourceBuckets, network, source};
use super::lookup::{Lookup, MAX_VALUES, SentBy, Values};
use super::peers::PeerStore;
use super::prefixes::Prefixes;
use super::proof::Proof;
use super::sampler::{self, Sampler};
use super::seen::SeenFilter;
use super::shard::Shard;
use super::stream::{LookupEnd, SessionAdmit, Stream, stream_source};
use super::tids::TxIds;
use super::tokens::Tokens;
use super::transport::{Map, MapEntry, RecvSocket, SendSocket, Set};
use super::{
    Ask, CapacitySource, Command, Config, DhtEstimate, ExternalVotes, Harvest, HintFallback,
    HintFirstSkip, HintReject, Intensity, PeerAdmission, PeerPermit, PermitReturn, QueuedDrop,
    Snapshot, Source, Stats, TargetKind,
};
use crate::compact::{self, CompactNodes, NodeId, NodeInfo};
use crate::krpc::{self, Body, ErrorBody, Message, Method, Query, Response, Want, error_code};
use crate::routing::{Contact, Inserted, K, RoutingTable, Status};
use crate::secure_id;
use crate::state::{State, StateError};

/// Our client version (`v`): "LD" + version.
const VERSION: &[u8] = b"LD\x00\x01";
/// BEP 51: how long others should wait before sampling us again.
const SAMPLE_INTERVAL: u32 = 6 * 3600;
/// Concurrent maintenance lookups (bootstrap and bucket refresh).
const MAX_LOOKUPS: usize = 16;
/// Questionable nodes pinged per tick.
const PINGS_PER_TICK: usize = 16;
/// Below this many nodes the table is thin: keep re-running the self-lookup
/// (every [`REBOOTSTRAP_TICKS`] ticks, i.e. 30 s by default) until it fills.
const HEALTHY_NODES: usize = 32;
const REBOOTSTRAP_TICKS: u32 = 30;
/// DHT-07: the longest wait between one thin family's bootstrap rounds
/// (and DHT-06: between router-name lookups), in ticks: 15 minutes by
/// default, the bucket refresh interval. The wait doubles from
/// [`REBOOTSTRAP_TICKS`] (30 s, 1, 2, 4, 8 min) up to it.
const MAX_REBOOTSTRAP_TICKS: u32 = 900;
/// Seen-filter generation size: ~1.2 MB per generation at 1% false positives.
const SEEN_CAPACITY: usize = 1_000_000;
/// Hashes we offer when sampled ourselves (BEP 51 allows about 20 per reply).
const RECENT_SAMPLES: usize = 20;
/// Concurrent get_peers lookups, and how many requests may wait, with
/// `dht.preset_slots` off (the tests' default; `Actor::peer_slots`).
#[cfg(test)]
const MAX_GET_PEERS: usize = super::PEER_REQUEST_CAPACITY;
const LOOKUP_DEADLINE: Duration = Duration::from_secs(25);
/// The join refresh's levels at most, from the farthest: 2^32 nodes is
/// far more than the DHT holds (about 2^23), so deeper levels would only
/// cost queries.
const JOIN_LEVELS: usize = 32;
/// How long after a start owned get_peers requests may wait for the
/// first self-lookup ([`Actor::parks_lookups`]).
const PARK_DEADLINE: Duration = Duration::from_secs(30);
const MAX_PEER_QUERIES: usize = 64;
/// CR-LOOKUP-END: distinct, validated values that end a peer request early
/// (with [`VALUE_RESPONDERS`]); see docs/decisions/2026-11-20-CR-LOOKUP-END.md.
const ENOUGH_VALUES: usize = 8;
/// CR-LOOKUP-END: the fewest distinct sources (an IPv4 /24 or an IPv6
/// /48, as [`source`] keys them: one operator's usual allocation) whose
/// values can end a request, since each counts for at most
/// `ENOUGH_VALUES / VALUE_RESPONDERS` of them (see
/// [`Actor::has_enough_values`]); and the sources a leg's closest set must
/// span before it converges early. One responder, however many addresses
/// it answers from in a network, can't end a lookup on its own.
const VALUE_RESPONDERS: usize = 2;
/// Share of the query budget spent on BEP 51 sampling; the rest stays
/// free for routing maintenance and lookups.
const SAMPLE_SHARE: f64 = 0.5;
/// Its share while the peer lookups are busy ([`Actor::lookups_busy`]):
/// it finds several times what they can ask for even so.
const SAMPLE_SHARE_BUSY: f64 = 0.15;
/// Share of the query budget BEP 33 scrapes may use. It's spent when a
/// scrape lookup starts, at [`QUERIES_PER_SCRAPE`] each, never by failing
/// queries mid-lookup.
const SCRAPE_SHARE: f64 = 0.1;
/// What a scrape lookup costs at most: 2K answers plus a few that time out.
const QUERIES_PER_SCRAPE: f64 = 20.0;
/// Concurrent scrape lookups, and how many requests may wait.
const MAX_SCRAPES: usize = 16;
const MAX_SCRAPE_QUEUE: usize = 1024;
/// A scrape lookup still running after this answers with what it has.
const SCRAPE_DEADLINE: Duration = Duration::from_secs(30);
/// Below this frontier size, refill it and explore a random region.
const LOW_FRONTIER: usize = 64;
/// Backoff for a sample query that timed out (CR-0: six hours, which the
/// restart proof relies on as an upper bound: H = `MAX_INTERVAL` plus the
/// query timeout). With `dht.sample_backoff_escalate` on, a node's first
/// failure in a row cools for the shorter `sampler::FIRST_FAILURE_BACKOFF`
/// (CR-SAMPLE-BACKOFF-ESCALATE), still inside H.
const SAMPLE_TIMEOUT_BACKOFF: Duration = sampler::MAX_INTERVAL;
/// The most contacts one reply offers to sampling; an honest reply holds
/// 8 per family. Ping replies offer none.
const NODES_PER_REPLY: usize = 16;
/// The most infohashes taken from one `sample_infohashes` reply; a full
/// honest reply in one datagram holds well under this.
const SAMPLES_PER_REPLY: usize = 100;
/// The most peers one `get_peers` reply lists.
const VALUES_PER_REPLY: usize = 16;
/// Infohashes from samples one block's (/24, IPv6 /48) nodes answer that
/// may reach the pipeline. Per second, and at once.
const SAMPLES_PER_NETWORK_RATE: f64 = 1.0;
const SAMPLES_PER_NETWORK_BURST: f64 = 400.0;
/// Get_peers and announces from one block's hosts that may be harvested
/// or stored. Per second, and at once.
const PASSIVE_PER_NETWORK_RATE: f64 = 4.0;
const PASSIVE_PER_NETWORK_BURST: f64 = 100.0;
/// Blocks remembered by each per-source table ([`SourceBuckets`]).
const SOURCE_TABLE: usize = 4096;
/// IPs we sent to (queries, replies, errors), remembered so a query from
/// them isn't counted as unsolicited. One generation lasts at least ~3
/// minutes at Aggressive even if every packet went to a new IP (1000
/// queries plus 2000 replies a second), about the longest a home router
/// keeps a UDP mapping open; ~1.4 MB for both generations.
const CONTACTED_CAPACITY: usize = 600_000;
/// Distinct networks (/24 or /64) whose last unsolicited query is kept,
/// newest first; the reachability check needs only a few.
const UNSOLICITED_SOURCES: usize = 64;

#[derive(Debug, Clone, Copy)]
enum Purpose {
    Ping,
    Lookup(u32),
    Sample,
    /// CR-SOFT-TIMEOUT: a soft-expired lookup query that outlived its
    /// lookup. It keeps its place against the outstanding cap until it's
    /// answered (only the routing table hears of it) or times out. It no
    /// longer names the lookup, whose id may be reused.
    Detached,
}

#[derive(Debug)]
struct Pending {
    to: SocketAddr,
    id: Option<NodeId>,
    sent: Instant,
    family: usize,
    purpose: Purpose,
    /// A responder-hint query (CR-1a-H), which holds its IP's guard.
    hinted: bool,
}

/// What happened to a query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    Yes,
    /// Over the rate limit or the outstanding cap: try again later.
    Throttled,
    /// The socket refused it.
    Failed,
}

struct TokenBucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    last: Instant,
}

/// Outbound queries at `intensity`'s rate.
fn query_bucket(intensity: Intensity, now: Instant) -> TokenBucket {
    TokenBucket::new(intensity.queries_per_sec(), now)
}

/// Replies are capped too, so we can't be used as an amplifier.
fn reply_bucket(intensity: Intensity, now: Instant) -> TokenBucket {
    TokenBucket::new(intensity.queries_per_sec() * 2, now)
}

/// Each block's share of the reply rate, taken before the global bucket:
/// a thirty-second of it, so one block can't spend it all.
fn reply_sources(intensity: Intensity) -> SourceBuckets<Network> {
    let rate = (f64::from(intensity.queries_per_sec()) * 2.0 / 32.0).max(2.0);
    SourceBuckets::new(rate, (rate * 2.0).max(8.0), SOURCE_TABLE)
}

/// Passive harvest (get_peers and announces from others), outside the
/// reply rate: the query rate overall, and a share per block.
fn passive_bucket(intensity: Intensity, now: Instant) -> TokenBucket {
    TokenBucket::new(intensity.queries_per_sec(), now)
}

fn sample_sources() -> SourceBuckets<Network> {
    SourceBuckets::new(
        SAMPLES_PER_NETWORK_RATE,
        SAMPLES_PER_NETWORK_BURST,
        SOURCE_TABLE,
    )
}

/// New infohashes from samples, from all blocks together, that may reach
/// the pipeline: a quarter of the query rate per second, and a minute of
/// that at once.
fn sample_bucket(intensity: Intensity, now: Instant) -> TokenBucket {
    let rate = f64::from(intensity.queries_per_sec()) / 4.0;
    TokenBucket::with_burst(rate, rate * 60.0, now)
}

fn passive_sources() -> SourceBuckets<Network> {
    SourceBuckets::new(
        PASSIVE_PER_NETWORK_RATE,
        PASSIVE_PER_NETWORK_BURST,
        SOURCE_TABLE,
    )
}

/// The share of the query rate that pings to queriers may use. A querier's
/// address isn't proven until it answers one, so what arrives decides how
/// many are wanted; this is the most of our own budget it can spend.
const VERIFY_SHARE: f64 = 0.05;

/// The share of the outstanding-query cap those pings may hold at once.
const VERIFY_OUTSTANDING_DIV: usize = 16;

/// Pings to queriers: [`VERIFY_SHARE`] of the query rate.
fn verify_bucket(intensity: Intensity, now: Instant) -> TokenBucket {
    let per_sec = f64::from(intensity.queries_per_sec()) * VERIFY_SHARE;
    TokenBucket::with_burst(per_sec, per_sec, now)
}

/// Scrape lookups: [`SCRAPE_SHARE`] of the query rate.
fn scrape_bucket(intensity: Intensity, now: Instant) -> TokenBucket {
    let qps = f64::from(intensity.queries_per_sec());
    let per_sec = qps * SCRAPE_SHARE / QUERIES_PER_SCRAPE;
    TokenBucket::with_burst(per_sec, per_sec, now)
}

impl TokenBucket {
    fn new(per_sec: u32, now: Instant) -> TokenBucket {
        let rate = f64::from(per_sec);
        TokenBucket::with_burst(rate, rate, now)
    }

    /// A bucket holding up to `burst` tokens (at least one), full at start.
    fn with_burst(rate: f64, burst: f64, now: Instant) -> TokenBucket {
        let burst = burst.max(1.0);
        TokenBucket {
            rate,
            burst,
            tokens: burst,
            last: now,
        }
    }

    /// Gives back a token taken for something that then wasn't sent.
    fn refund(&mut self) {
        self.tokens = (self.tokens + 1.0).min(self.burst);
    }

    fn try_take(&mut self, now: Instant) -> bool {
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.rate).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// A voter in the external-address vote: its /24 (IPv4) or /48 (IPv6).
/// IPv6 is cut wider than [`network`]'s /64, because one site is commonly
/// given a whole /48, so its many /64s are one voter.
fn voter(ip: IpAddr) -> Network {
    source(ip)
}

/// Majority vote over the external address other nodes report (BEP 42).
/// One vote per voter unit ([`voter`]), the last [`ExternalIp::WINDOW`] of
/// them, tallied apart for IPv4 and IPv6 addresses so one family never
/// dilutes the other's majority. A report counts only when it reaches us
/// over the family it reports: an IPv4 address is voted for by IPv4
/// reporters only, an IPv6 one by IPv6 reporters only.
///
/// A run's first majority is adopted at once, whatever address was
/// restored from saved state. After that, a new address must lead for
/// [`ExternalIp::HOLD`] and win [`ExternalIp::QUORUM`] more reports
/// meanwhile before it replaces the current one, and only a majority of
/// the current address's family, or of IPv4 (the preferred family) when
/// the current one is IPv6, can replace it.
#[derive(Default)]
struct ExternalIp {
    v4: VecDeque<(Network, SocketAddr)>,
    v6: VecDeque<(Network, SocketAddr)>,
    current: Option<IpAddr>,
    /// Whether this run has had a majority yet.
    settled: bool,
    /// The address leading against `current`, when its hold ends, and the
    /// reports for it since it took the lead.
    challenger: Option<(IpAddr, Instant, usize)>,
}

impl ExternalIp {
    const WINDOW: usize = 32;
    const QUORUM: usize = 5;
    const HOLD: Duration = Duration::from_secs(5 * 60);

    #[cfg(test)]
    fn vote(&mut self, reporter: IpAddr, reported: SocketAddr) -> Option<IpAddr> {
        self.vote_at(reporter, reported, Instant::now())
    }

    /// Tests: as if the challenger had led for `by` longer.
    #[cfg(test)]
    fn age(&mut self, by: Duration) {
        if let Some((_, until, _)) = &mut self.challenger {
            // Never before the lead began, so this can't underflow.
            *until = until.checked_sub(by).unwrap_or(*until - Self::HOLD);
        }
    }

    /// Records a report at `now`; returns the new address when the one we
    /// use changes.
    fn vote_at(&mut self, reporter: IpAddr, reported: SocketAddr, now: Instant) -> Option<IpAddr> {
        // `::ffff:a.b.c.d` is `a.b.c.d`: one address, one count, and a
        // v4-mapped reporter is an IPv4 one.
        let reported = SocketAddr::new(reported.ip().to_canonical(), reported.port());
        let reporter = reporter.to_canonical();
        // A node sees us over the family it reaches us by; a report of the
        // other family's address isn't evidence of ours.
        if reporter.is_ipv4() != reported.is_ipv4() {
            return None;
        }
        let reporter = voter(reporter);
        let votes = if reported.is_ipv4() {
            &mut self.v4
        } else {
            &mut self.v6
        };
        votes.retain(|(r, _)| *r != reporter);
        votes.push_back((reporter, reported));
        if votes.len() > Self::WINDOW {
            votes.pop_front();
        }
        let leader = match self.current {
            Some(IpAddr::V4(_)) if self.settled => Self::tally_of(&self.v4).ip,
            _ => self.tally().ip,
        };
        let Some(best) = leader else {
            self.challenger = None;
            return None;
        };
        let first = !std::mem::replace(&mut self.settled, true);
        if self.current == Some(best) {
            self.challenger = None;
            return None;
        }
        if !first {
            let (_, until, reports) = match &mut self.challenger {
                Some(c) if c.0 == best => c,
                c => c.insert((best, now + Self::HOLD, 0)),
            };
            if reported.ip() == best {
                *reports += 1;
            }
            if now < *until || *reports < Self::QUORUM {
                return None;
            }
        }
        self.challenger = None;
        self.current = Some(best);
        Some(best)
    }

    /// The IPv4 majority if there is one, else the IPv6 one, else the
    /// evidence of the family with more voters.
    fn tally(&self) -> ExternalVotes {
        let (v4, v6) = (Self::tally_of(&self.v4), Self::tally_of(&self.v6));
        if v4.ip.is_some() || (v6.ip.is_none() && v4.voters >= v6.voters) {
            v4
        } else {
            v6
        }
    }

    /// The leading address and its port, with the evidence. Ties go to
    /// the smaller value, so the answer doesn't depend on map order.
    fn tally_of(votes: &VecDeque<(Network, SocketAddr)>) -> ExternalVotes {
        let mut ips: HashMap<IpAddr, usize> = HashMap::new();
        for (_, addr) in votes {
            *ips.entry(addr.ip()).or_default() += 1;
        }
        let Some((best, n)) = ips
            .into_iter()
            .max_by_key(|(ip, n)| (*n, std::cmp::Reverse(*ip)))
        else {
            return ExternalVotes::default();
        };
        let majority = n >= Self::QUORUM && n * 2 > votes.len();
        let port = majority
            .then(|| {
                let mut ports: HashMap<u16, usize> = HashMap::new();
                for (_, addr) in votes.iter().filter(|(_, a)| a.ip() == best) {
                    *ports.entry(addr.port()).or_default() += 1;
                }
                ports
                    .into_iter()
                    .max_by_key(|(p, n)| (*n, std::cmp::Reverse(*p)))
                    .map(|(p, _)| p)
            })
            .flatten();
        ExternalVotes {
            ip: majority.then_some(best),
            port,
            voters: votes.len(),
            agreeing: n,
        }
    }
}

/// When each network last sent us an unsolicited query: the newest
/// [`UNSOLICITED_SOURCES`] networks.
#[derive(Default)]
struct UnsolicitedFrom(Map<Network, Instant>);

impl UnsolicitedFrom {
    fn note(&mut self, ip: IpAddr, now: Instant) {
        let net = network(ip);
        if !self.0.contains_key(&net)
            && self.0.len() >= UNSOLICITED_SOURCES
            && let Some(oldest) = self.0.iter().min_by_key(|(_, t)| **t).map(|(n, _)| *n)
        {
            self.0.remove(&oldest);
        }
        self.0.insert(net, now);
    }

    /// How long ago each network's last unsolicited query was.
    fn ages(&self, now: Instant) -> Vec<Duration> {
        self.0
            .values()
            .map(|t| now.saturating_duration_since(*t))
            .collect()
    }
}

/// The filter key for an IP we queried.
fn contact_key(ip: IpAddr) -> InfoHash {
    let mut key = [0u8; 20];
    match ip {
        IpAddr::V4(v4) => {
            key[0] = 4;
            key[1..5].copy_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            key[0] = 6;
            key[1..17].copy_from_slice(&v6.octets());
        }
    }
    InfoHash(key)
}

struct Family {
    table: RoutingTable,
    ipv6: bool,
}

/// A queued lookup: its hash, the owned request's reply (none for a
/// harvest-only lookup) and its admission permit (CR-ADM), if it has one.
type QueuedLookup = (InfoHash, Option<Reply>, Option<PeerPermit>);

/// Where an owned request's peers go: one final vector, or a streaming
/// session (CR-1a-S).
enum Reply {
    Final(oneshot::Sender<Vec<SocketAddr>>),
    Stream(Box<Stream>),
}

impl Reply {
    /// The caller has gone: dropped its receiver, or its whole session.
    fn is_closed(&self) -> bool {
        match self {
            Reply::Final(tx) => tx.is_closed(),
            Reply::Stream(s) => s.is_closed(),
        }
    }
}

impl From<oneshot::Sender<Vec<SocketAddr>>> for Reply {
    fn from(tx: oneshot::Sender<Vec<SocketAddr>>) -> Reply {
        Reply::Final(tx)
    }
}

/// An owned request's admission, as the caller asked for it.
enum Admit {
    Final(PeerAdmission),
    Stream(Box<dyn SessionAdmit>),
}

impl Admit {
    fn is_closed(&self) -> bool {
        match self {
            Admit::Final(tx) => tx.is_closed(),
            Admit::Stream(s) => s.is_closed(),
        }
    }

    /// Acknowledges the admission; the session is allocated only now.
    /// `None` when the caller went before it heard.
    fn accept(self) -> Option<Reply> {
        match self {
            Admit::Final(admit) => {
                let (tx, rx) = oneshot::channel();
                admit.send(Some(rx)).ok().map(|()| Reply::Final(tx))
            }
            Admit::Stream(admit) => Stream::admit(admit).map(|s| Reply::Stream(Box::new(s))),
        }
    }

    /// The caller a capacity refusal is counted under.
    fn capacity_source(&self, permitted: bool) -> CapacitySource {
        match (self, permitted) {
            (Admit::Final(_), false) => CapacitySource::Final,
            (Admit::Final(_), true) => CapacitySource::FinalCoordinated,
            (Admit::Stream(_), false) => CapacitySource::Stream,
            (Admit::Stream(_), true) => CapacitySource::StreamCoordinated,
        }
    }

    fn refuse(self) {
        match self {
            Admit::Final(admit) => {
                let _ = admit.send(None);
            }
            Admit::Stream(admit) => admit.refuse(),
        }
    }
}

struct PeerRequest {
    hash: InfoHash,
    reply: Option<Reply>,
    /// Held until the request gives its slot back (CR-ADM).
    permit: Option<PeerPermit>,
    remaining: usize,
    inflight: usize,
    sent: usize,
    /// Its values across legs, shared out by source ([`Values`]).
    peers: Values,
    started: Instant,
    /// Its deadline ran out (a streaming terminal says so).
    expired: bool,
    /// CR-LEDGER: what the ledger records when it ends.
    ledger: ledger::Entry,
    /// CR-LOOKUP-END: per source, the values it vouches for (X-sec-S1-18).
    sent_by: SentBy,
    /// CR-LOOKUP-END ended it on enough values.
    enough: bool,
}

struct Actor {
    cfg: Config,
    families: Vec<Family>,
    ids: Vec<NodeId>,
    external: ExternalIp,
    tokens: Tokens,
    pending: Map<u64, Pending>,
    /// Queries in flight per address, for cheap "already asked?" checks.
    pending_addrs: Map<SocketAddr, u32>,
    /// Wire transaction ids for our queries ([`TxIds`]).
    tids: TxIds,
    lookups: Map<u32, Lookup>,
    next_lookup: u32,
    query_rate: TokenBucket,
    reply_rate: TokenBucket,
    /// Each block's share of the reply rate.
    reply_sources: SourceBuckets<Network>,
    /// Passive harvest's own rate, apart from replies.
    passive_rate: TokenBucket,
    /// Each block's share of the samples that reach the pipeline...
    sample_sources: SourceBuckets<Network>,
    /// ...and of passive harvest and announce storage.
    passive_sources: SourceBuckets<Network>,
    /// New sample infohashes from all blocks ([`sample_bucket`]).
    sample_rate: TokenBucket,
    /// Pings to queriers draw on this before the query rate, so inbound
    /// traffic never spends more than its share of it.
    verify_rate: TokenBucket,
    /// Those pings still awaiting an answer.
    verify_tids: Set<u64>,
    /// CR-SOFT-TIMEOUT: pending lookup queries past the soft timeout. They
    /// keep their lanes; a lookup that ends with them out detaches them
    /// rather than dropping them. Empty, and never allocated, with
    /// `dht.soft_timeout` off.
    soft_tids: Set<u64>,
    /// Tests only: each finished leg's answers among its K closest live
    /// candidates, and its slow queries still out, at its end.
    #[cfg(test)]
    legs_ended: Vec<(usize, usize)>,
    stats: Arc<Stats>,
    rng: StdRng,
    epoch: Instant,
    bootstrap: Vec<SocketAddr>,
    /// DHT-07: each family's bootstrap schedule.
    rebootstrap: Vec<Rebootstrap>,
    /// DHT-06: the nodes saved by the last run. A re-bootstrap seeds a
    /// family's self-lookup with them while its table is empty (a start
    /// before the network works times out on them once); a family's are
    /// dropped once its table is healthy. Apart from `saved_nodes`, which
    /// is what the state file gets back and must not shrink.
    seed_nodes: Vec<NodeInfo>,
    /// DHT-06: the routers' names are looked up again when a round finds
    /// no router to ask, or none answered, on a backoff like DHT-07's.
    resolve: Resolve,
    /// The bootstrap has settled since the start: a self-lookup ended with
    /// nodes in its family's table, or every one of them ended without.
    /// Until then owned lookups wait ([`Actor::parks_lookups`]). Per
    /// family, not per lookup: a dual-stack node's v6 self-lookup may end
    /// at once (no v6 router, or v6 unroutable) while v4's is still out.
    bootstrapped: bool,
    /// Kademlia's join step: the far targets still to look up once, from
    /// each family's first self-lookup that left nodes in its table.
    /// `None` when there are none left; drained a few at a time on the
    /// tick.
    join_refresh: Option<Vec<(usize, NodeId)>>,
    /// Per family: its join refresh has been planned (once per start,
    /// and again for a new BEP 42 id).
    join_planned: Vec<bool>,
    /// Per family: a BEP 42 id change rebuilt its table, and a self-lookup
    /// for the new `ids[0]` is still to start ([`Actor::rejoin_tick`]).
    rejoin: Vec<bool>,
    /// While `start_bootstrap` is still creating a round's self-lookups:
    /// one that ends at once then isn't the round's last, because a later
    /// family's may not exist yet ([`Actor::bootstrapped`]'s rule, settled
    /// after the loop instead).
    bootstrap_starting: bool,
    /// When parking's [`PARK_DEADLINE`] runs from: the actor's construction,
    /// after the routers' names resolved, so slow DNS doesn't use it up.
    park_since: Instant,
    /// Bootstrap-router queries in flight, for `dht.bootstrap_unreachable`.
    seed_tids: Set<u64>,
    /// The last bootstrap's routers refused (policy or socket) and throttled
    /// at send, and whether any router answered this round.
    seed_refused: usize,
    seed_throttled: usize,
    seed_answered: bool,
    /// The warning was written; re-armed when a router answers.
    seed_warned: bool,
    last_save: Instant,
    out: Vec<u8>,
    local_addrs: Vec<SocketAddr>,
    harvest: Option<mpsc::Sender<Harvest>>,
    seen: SeenFilter,
    peer_store: PeerStore,
    sampler: Sampler,
    recent: VecDeque<InfoHash>,
    get_peers_queue: VecDeque<QueuedLookup>,
    peer_requests: Map<u32, PeerRequest>,
    next_request: u32,
    active_get_peers: usize,
    scrape_queue: VecDeque<(InfoHash, oneshot::Sender<Option<DhtEstimate>>)>,
    active_scrapes: usize,
    /// Who's waiting for each running scrape lookup.
    scrape_waiters: Map<u32, oneshot::Sender<Option<DhtEstimate>>>,
    scrape_rate: TokenBucket,
    /// Scrape lookups that ran out of query budget, to drive next tick.
    stalled: Vec<u32>,
    /// When `dht.harvest_summary` was last written, and the counters then
    /// (sample, get_peers, announce, lookups, dropped).
    last_summary: (Instant, [u64; 5]),
    /// IPs we've sent to lately, to tell unsolicited queries apart.
    contacted: SeenFilter,
    unsolicited_from: UnsolicitedFrom,
    /// The crawler's pause: no sampling, lookups, scrapes or harvests.
    paused: bool,
    /// CR-0d: when sampling may start, and the restart proof.
    proof: Proof,
    /// CR-1a-H: `None` unless `dht.responder_hints` or CR-HINT-FIRST's
    /// `dht.hint_first` is on.
    hints: Option<Hints>,
    /// CR-1b: `None` unless `dht.target_prefixes` is on or a sub-range
    /// shard narrows it (WK-4).
    prefixes: Option<Prefixes>,
    /// WK-4: the keyspace shard, `None` for no shard or the full one.
    shard: Option<Shard>,
    /// Owned peer requests running or queued at once: 32
    /// ([`super::PEER_REQUEST_CAPACITY`]), or the start preset's count with `dht.preset_slots` on (CR-1c).
    /// Fixed for the run.
    peer_slots: usize,
    /// The nodes the state file held at the start, saved again for an
    /// address family this run heard no answer on (X-stop-source-timeout):
    /// an offline run mustn't replace them with an empty table.
    saved_nodes: Vec<NodeInfo>,
    /// Per family (as `families`): whether any query of this run was
    /// answered on it. Set once, never cleared, so a table rebuilt or
    /// emptied later (a BEP 42 re-id) is still this run's to save.
    heard: Vec<bool>,
}

pub(crate) async fn run(
    cfg: Config,
    sockets: Vec<(RecvSocket, SendSocket)>,
    rng: StdRng,
    stats: Arc<Stats>,
    commands: mpsc::Receiver<Command>,
    shutdown: watch::Receiver<bool>,
    harvest: Option<mpsc::Sender<Harvest>>,
) -> Result<(), StateError> {
    let lookup: Arc<LookupFn> = Arc::new(system_lookup);
    run_with(
        cfg,
        sockets,
        rng,
        stats,
        commands,
        shutdown,
        harvest,
        lookup,
        LOOKUP_TIMEOUT,
    )
    .await
}

/// [`run`] with the name lookup and its timeout given, so a test can
/// stand in for a resolver that never answers.
#[allow(clippy::too_many_arguments)]
async fn run_with(
    cfg: Config,
    sockets: Vec<(RecvSocket, SendSocket)>,
    rng: StdRng,
    stats: Arc<Stats>,
    mut commands: mpsc::Receiver<Command>,
    mut shutdown: watch::Receiver<bool>,
    harvest: Option<mpsc::Sender<Harvest>>,
    lookup: Arc<LookupFn>,
    lookup_timeout: Duration,
) -> Result<(), StateError> {
    let now = Instant::now();
    let saved = match &cfg.state_path {
        Some(path) => State::load(path).unwrap_or_default(),
        None => None,
    };
    // X-vpn-node-id-reset: a state saved on another binding (no interface,
    // or another one) isn't used at all: its ids were made for the other
    // route's address, so this run starts cold, with fresh ids.
    // X-vpn-logs: said once, in a fixed line that never names the
    // interface or its digest.
    let saved = match saved {
        Some(s) if !s.fits(cfg.guard.as_deref().map(|g| g.interface())) => {
            lodestar_log::log_event!(crate::log_events::STATE_OTHER_INTERFACE);
            None
        }
        saved => saved,
    };
    let (recv, sockets): (Vec<RecvSocket>, Vec<SendSocket>) = sockets.into_iter().unzip();
    let local_addrs = recv.iter().filter_map(|s| s.local_addr().ok()).collect();
    // A stop while the names are looked up ends the run at once: with no
    // network a lookup can wait its whole timeout, and the loop below,
    // which watches for the stop, hasn't started (X-stop-source-timeout).
    // The run then ends as any other does, saving its state as `finish`
    // decides (a restart-proof run that never got the lock saves nothing).
    let bootstrap = match &cfg.guard {
        None => tokio::select! {
            biased;
            () = stopped(&mut shutdown) => None,
            found = resolve(&cfg.bootstrap, &lookup, lookup_timeout) => Some(found),
        },
        Some(_) => Some(literal_bootstrap(&cfg.bootstrap)),
    };
    let stopping = bootstrap.is_none();
    let mut actor = Actor::new(
        cfg,
        stats,
        local_addrs,
        saved.as_ref(),
        bootstrap.unwrap_or_default(),
        harvest,
        now,
        rng,
    );
    if !stopping {
        actor.start_bootstrap(&sockets, saved.map(|s| s.nodes).unwrap_or_default());

        // DHT-06: a later lookup of the routers' names, at most one at a
        // time; the stop still wins, as at the start.
        let names = actor.cfg.bootstrap.clone();
        let mut resolving: Option<std::pin::Pin<Box<dyn Future<Output = Vec<SocketAddr>> + Send>>> =
            None;
        let mut tick = tokio::time::interval(actor.cfg.tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut buf0 = vec![0u8; 65_536];
        let mut buf1 = vec![0u8; 65_536];
        loop {
            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    actor.maintain(&sockets);
                    if resolving.is_none() && actor.take_resolve() {
                        let (names, lookup) = (names.clone(), Arc::clone(&lookup));
                        resolving = Some(Box::pin(async move {
                            resolve(&names, &lookup, lookup_timeout).await
                        }));
                    }
                }
                found = async { resolving.as_mut().expect("guarded").await }, if resolving.is_some() => {
                    resolving = None;
                    actor.on_resolved(found);
                }
                Some(cmd) = commands.recv() => {
                    actor.on_command(cmd);
                    actor.start_admitted(&sockets);
                }
                (family, r) = async {
                    // Maintenance has priority, but neither socket does.
                    tokio::select! {
                        r = recv[0].recv_from(&mut buf0) => (0, r),
                        r = recv_second(&recv, &mut buf1), if recv.len() > 1 => (1, r),
                    }
                } => {
                    if let Ok((n, from)) = r {
                        let buf = if family == 0 { &buf0 } else { &buf1 };
                        actor.on_datagram(&sockets, family, &buf[..n], from);
                    }
                }
            }
        }
    }
    // Requests still in the command channel hold permits too.
    commands.close();
    while let Ok(cmd) = commands.try_recv() {
        PermitReturn::Shutdown.release(&actor.stats, cmd.into_permit());
    }
    actor.release_permits();
    actor.end_ledger_at_shutdown();
    actor.finish()
}

/// A duration in whole ms, saturating.
fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

async fn recv_second(
    sockets: &[RecvSocket],
    buf: &mut [u8],
) -> std::io::Result<(usize, SocketAddr)> {
    sockets[1].recv_from(buf).await
}

/// Saved ids if they still suit the saved external address, else random
/// ones until the network tells us our address. A sub-range shard has its
/// own rules ([`sharded_ids`]).
fn initial_ids(
    cfg: &Config,
    shard: Option<&Shard>,
    saved: Option<&State>,
    rng: &mut StdRng,
) -> Vec<NodeId> {
    if let Some(shard) = shard {
        return sharded_ids(cfg, shard, saved, rng);
    }
    let want = cfg.virtual_ids.clamp(1, 64);
    if let Some(s) = saved {
        let valid = s
            .external_ip
            .is_none_or(|ip| s.ids.iter().all(|id| secure_id::is_valid(id, &ip)));
        if !s.ids.is_empty() && valid {
            let mut ids = s.ids.clone();
            ids.truncate(want);
            while ids.len() < want {
                ids.push(NodeId(rng.random()));
            }
            return ids;
        }
        if let Some(ip) = s.external_ip {
            return secure_id::virtual_ids(&ip, want, rng);
        }
    }
    (0..want).map(|_| NodeId(rng.random())).collect()
}

/// WK-4: a sub-range shard's starting ids, at most one per slot. With a
/// saved public address, the saved ids are kept only if the first `want`
/// are all valid for it and in the shard's slots; otherwise all are
/// regenerated in the shard's slots. Without one (none saved, or an
/// exempt one), ids aren't BEP 42 yet: the saved ones are kept, as
/// [`initial_ids`] does, and the vote for our address re-ids in the shard
/// ([`Actor::on_external_ip`]).
fn sharded_ids(
    cfg: &Config,
    shard: &Shard,
    saved: Option<&State>,
    rng: &mut StdRng,
) -> Vec<NodeId> {
    let want = shard.id_cap(cfg.virtual_ids.clamp(1, 64));
    let Some(s) = saved.filter(|s| !s.ids.is_empty()) else {
        return (0..want).map(|_| NodeId(rng.random())).collect();
    };
    match s.external_ip.filter(|ip| !secure_id::is_exempt(ip)) {
        Some(ip) => {
            let first = s.ids.get(..want).unwrap_or_default();
            // Valid, in the shard, and one per slot (a hand-edited or
            // corrupt state file could repeat one).
            let mut used = 0u8;
            let keep = first.len() == want
                && first.iter().all(|id| {
                    let bit = 1 << secure_id::slot(id);
                    let fresh = used & bit == 0;
                    used |= bit;
                    fresh && secure_id::is_valid(id, &ip) && shard.has_slot(secure_id::slot(id))
                });
            if keep {
                first.to_vec()
            } else {
                secure_id::virtual_ids_in(&ip, shard.id_slots(), want, rng)
            }
        }
        None => {
            let mut ids = s.ids.clone();
            ids.truncate(want);
            while ids.len() < want {
                ids.push(NodeId(rng.random()));
            }
            ids
        }
    }
}

/// Names looked up through the system resolver by this process's nodes,
/// for tests that show a node limited to an interface looks up none.
static LOOKUPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// See [`LOOKUPS`].
pub fn lookups() -> u64 {
    LOOKUPS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Bootstrap names skipped by this process ([`literal_bootstrap`]) are
/// logged at the first node's start only, not at every rebind.
static SKIPPED_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// X-vpn-bind: the bootstrap entries that are already addresses; names are
/// skipped, never looked up. With the default list (all names), the
/// default routers' built-in addresses ([`super::BOOTSTRAP_LITERALS`])
/// stand for it; a list the user set gets only its own addresses, and an
/// empty one stays empty. The count of skipped names is logged once.
pub(crate) fn literal_bootstrap(hosts: &[String]) -> Vec<SocketAddr> {
    let default = hosts.len() == super::DEFAULT_BOOTSTRAP.len()
        && hosts
            .iter()
            .zip(super::DEFAULT_BOOTSTRAP)
            .all(|(h, d)| h == d);
    if default {
        return super::BOOTSTRAP_LITERALS
            .iter()
            .map(|a| a.parse().expect("a literal address"))
            .collect();
    }
    let out: Vec<SocketAddr> = hosts.iter().filter_map(|h| h.parse().ok()).collect();
    let skipped = hosts.len() - out.len();
    if skipped > 0 && !SKIPPED_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        lodestar_log::log_event!(
            crate::log_events::BOOTSTRAP_NAMES_SKIPPED,
            skipped = skipped
        );
    }
    out
}

#[cfg(test)]
mod literal_bootstrap_tests {
    use super::*;

    #[test]
    fn the_default_list_is_the_routers_addresses() {
        let default: Vec<String> = super::super::DEFAULT_BOOTSTRAP
            .iter()
            .map(|s| s.to_string())
            .collect();
        let before = lookups();
        let want: Vec<SocketAddr> = super::super::BOOTSTRAP_LITERALS
            .iter()
            .map(|a| a.parse().unwrap())
            .collect();
        assert_eq!(literal_bootstrap(&default), want);
        assert_eq!(lookups(), before, "nothing looked up");
    }

    #[test]
    fn a_users_list_keeps_only_its_addresses() {
        let hosts = [
            "192.0.2.7:6881",
            "router.bittorrent.com:6881",
            "tracker.example:6881",
            "[2001:db8::1]:6881",
        ]
        .map(String::from);
        let before = lookups();
        let want: Vec<SocketAddr> = ["192.0.2.7:6881", "[2001:db8::1]:6881"]
            .iter()
            .map(|a| a.parse().unwrap())
            .collect();
        assert_eq!(literal_bootstrap(&hosts), want, "no built-in routers added");
        assert!(
            literal_bootstrap(&[]).is_empty(),
            "an empty list stays empty"
        );
        assert_eq!(lookups(), before, "nothing looked up");
    }
}

/// A blocking lookup of one `host:port`.
type LookupFn = dyn Fn(&str) -> std::io::Result<Vec<SocketAddr>> + Send + Sync;

/// The system resolver, as `tokio::net::lookup_host` asks it.
fn system_lookup(host: &str) -> std::io::Result<Vec<SocketAddr>> {
    use std::net::ToSocketAddrs;
    host.to_socket_addrs().map(Iterator::collect)
}

/// How long a start waits for its bootstrap names.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Returns once the stop is asked for, or its sender is gone.
async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stop| *stop).await;
}

/// Looks up `hosts` all at once, each on a plain thread of its own, and
/// gives their addresses in `hosts`' order (X-stop-source-timeout). At
/// once, so an offline start waits one `timeout` ([`LOOKUP_TIMEOUT`]), not one per
/// name. A plain thread, not tokio's blocking pool: the system resolver
/// can't be cancelled, and the runtime's shutdown waits for a blocking
/// task still in it. A lookup past the timeout ends on its own, its
/// answer unread, or with the process. One thread per configured
/// bootstrap name, per start: four with the default list, but the count
/// is the list's, not a cap.
async fn resolve(hosts: &[String], lookup: &Arc<LookupFn>, timeout: Duration) -> Vec<SocketAddr> {
    // An address given as an IP and port needs no lookup: it's taken in
    // place, on no thread and with no wait, so a run under paused time
    // (the crawler simulator's) sees the same bootstrap every time.
    let answers: Vec<_> = hosts
        .iter()
        .map(|host| {
            LOOKUPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Ok(addr) = host.parse::<SocketAddr>() {
                return Some(Answer::Literal(addr));
            }
            let (tx, rx) = oneshot::channel();
            let (host, lookup) = (host.clone(), Arc::clone(lookup));
            std::thread::Builder::new()
                .name("dht-resolve".into())
                .spawn(move || {
                    let _ = tx.send(lookup(&host));
                })
                .ok()
                .map(|_| Answer::Lookup(rx))
        })
        .collect();
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    for answer in answers.into_iter().flatten() {
        match answer {
            Answer::Literal(addr) => out.push(addr),
            Answer::Lookup(rx) => {
                if let Ok(Ok(Ok(addrs))) = tokio::time::timeout_at(deadline, rx).await {
                    out.extend(addrs);
                }
            }
        }
    }
    out
}

/// One bootstrap entry in [`resolve`]: an address as given, or a name
/// being looked up.
enum Answer {
    Literal(SocketAddr),
    Lookup(oneshot::Receiver<std::io::Result<Vec<SocketAddr>>>),
}

/// The wait after a round, or a name lookup, that has backed off `step`
/// times: [`REBOOTSTRAP_TICKS`] doubled per step, at most
/// [`MAX_REBOOTSTRAP_TICKS`].
fn backoff(tick: Duration, step: u32) -> Duration {
    let ticks = REBOOTSTRAP_TICKS
        .saturating_mul(1 << step.min(16))
        .min(MAX_REBOOTSTRAP_TICKS);
    tick * ticks
}

/// DHT-07: one family's bootstrap schedule. While its table is thin it
/// re-bootstraps on its own, [`backoff`] after its last round; the wait
/// doubles each round that doesn't take the table past its largest size
/// since it turned thin, so churn (a node gained, one lost) can't hold
/// it at the shortest wait.
#[derive(Debug, Clone, Default)]
struct Rebootstrap {
    /// When its last round started.
    last: Option<Instant>,
    /// Rounds since it last grew past `high_water`.
    step: u32,
    /// Its largest size since it last turned thin.
    high_water: usize,
    /// Its table was thin at the last tick.
    thin: bool,
    /// It turned thin since its last round: the next round starts its
    /// schedule over instead of counting as one more without growth.
    restart: bool,
    /// When its table last turned healthy. A healthy spell shorter than
    /// [`MAX_REBOOTSTRAP_TICKS`] doesn't start the schedule over, so a
    /// table flapping around [`HEALTHY_NODES`] still backs off.
    healthy_since: Option<Instant>,
}

/// DHT-06: router-name lookups after the start's.
#[derive(Debug, Default)]
struct Resolve {
    /// The run loop is to start a lookup ([`Actor::take_resolve`]).
    wanted: bool,
    /// One is running; its answer comes to [`Actor::on_resolved`].
    running: bool,
    /// Lookups since a router last answered.
    step: u32,
    /// When the next may start.
    next: Option<Instant>,
}

/// Whether a datagram's source could be a node at all: a port, and a
/// unicast address outside IPv4's 0/8 and 240/4.
fn source_usable(from: SocketAddr) -> bool {
    let from = lodestar_network_policy::normalize(from);
    let ip = from.ip();
    let reserved_v4 = matches!(ip, IpAddr::V4(v4) if matches!(v4.octets()[0], 0 | 240..=255));
    from.port() != 0 && !ip.is_unspecified() && !ip.is_multicast() && !reserved_v4
}

fn endpoint_allowed(cfg: &Config, addr: SocketAddr) -> bool {
    let addr = lodestar_network_policy::normalize(addr);
    lodestar_network_policy::allows(addr, cfg.allow_private)
        && !cfg.deny.as_ref().is_some_and(|d| d.denies(addr.ip()))
}

impl Actor {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cfg: Config,
        stats: Arc<Stats>,
        local_addrs: Vec<SocketAddr>,
        saved: Option<&State>,
        bootstrap: Vec<SocketAddr>,
        harvest: Option<mpsc::Sender<Harvest>>,
        now: Instant,
        mut rng: StdRng,
    ) -> Self {
        stats
            .ledger
            .slots_capacity
            .store(cfg.peer_slots() as u64, Ordering::Relaxed);
        // WK-4: the full shard is no shard, byte for byte.
        let shard = cfg.shard.filter(|s| !s.is_full());
        let ids = initial_ids(&cfg, shard.as_ref(), saved, &mut rng);
        let family_count = local_addrs.len();
        let families = local_addrs
            .iter()
            .map(|addr| Family {
                table: RoutingTable::new(ids[0], addr.is_ipv6()),
                ipv6: addr.is_ipv6(),
            })
            .collect();
        Self {
            tokens: Tokens::new(now, &mut rng),
            query_rate: query_bucket(cfg.intensity, now),
            reply_rate: reply_bucket(cfg.intensity, now),
            reply_sources: reply_sources(cfg.intensity),
            passive_rate: passive_bucket(cfg.intensity, now),
            sample_sources: sample_sources(),
            sample_rate: sample_bucket(cfg.intensity, now),
            passive_sources: passive_sources(),
            verify_rate: verify_bucket(cfg.intensity, now),
            verify_tids: Set::default(),
            soft_tids: Set::default(),
            #[cfg(test)]
            legs_ended: Vec::new(),
            families,
            ids,
            external: ExternalIp {
                current: saved.and_then(|s| s.external_ip),
                ..ExternalIp::default()
            },
            pending: Map::default(),
            pending_addrs: Map::default(),
            tids: TxIds::new(&mut rng),
            lookups: Map::default(),
            next_lookup: 0,
            stats,
            rng,
            epoch: now,
            bootstrap: bootstrap
                .into_iter()
                .map(lodestar_network_policy::normalize)
                .collect(),
            rebootstrap: vec![Rebootstrap::default(); family_count],
            seed_nodes: Vec::new(),
            resolve: Resolve::default(),
            bootstrapped: false,
            join_refresh: None,
            join_planned: vec![false; family_count],
            rejoin: vec![false; family_count],
            bootstrap_starting: false,
            park_since: Instant::now(),
            seed_tids: Set::default(),
            seed_refused: 0,
            seed_throttled: 0,
            seed_answered: false,
            seed_warned: false,
            last_save: now,
            out: Vec::with_capacity(1500),
            local_addrs,
            harvest,
            seen: SeenFilter::new(SEEN_CAPACITY, 0.01),
            peer_store: PeerStore::default(),
            sampler: Sampler::new(cfg.sampler_cooldown_split)
                .with_escalation(cfg.sample_backoff_escalate),
            recent: VecDeque::with_capacity(RECENT_SAMPLES),
            get_peers_queue: VecDeque::new(),
            peer_requests: Map::default(),
            next_request: 0,
            active_get_peers: 0,
            scrape_queue: VecDeque::new(),
            active_scrapes: 0,
            scrape_waiters: Map::default(),
            scrape_rate: scrape_bucket(cfg.intensity, now),
            stalled: Vec::new(),
            last_summary: (now, [0; 5]),
            contacted: SeenFilter::new(CONTACTED_CAPACITY, 0.01),
            unsolicited_from: UnsolicitedFrom::default(),
            paused: cfg.paused,
            hints: (cfg.responder_hints || cfg.hint_first).then(Hints::default),
            // A shard narrower than the 256 prefixes walks its range
            // whatever the switch says; otherwise the switch decides.
            prefixes: match shard.as_ref().map(Shard::prefixes) {
                Some(r) if r != (0..256) => Some(Prefixes::in_range(family_count, r)),
                _ => cfg.target_prefixes.then(|| Prefixes::new(family_count)),
            },
            shard,
            peer_slots: cfg.peer_slots(),
            saved_nodes: saved.map(|s| s.nodes.clone()).unwrap_or_default(),
            heard: vec![false; family_count],
            proof: Proof::new(
                cfg.state_path.as_deref(),
                cfg.restart.as_ref(),
                cfg.sample_start_delay,
                sampler::MAX_INTERVAL + cfg.query_timeout,
                cfg.tick,
                now,
            ),
            cfg,
        }
    }

    fn now_secs(&self) -> u64 {
        self.epoch.elapsed().as_secs()
    }

    /// Whether a node entry is actually us: other nodes list us in their
    /// replies, and a lookup that queried itself would waste one of its K
    /// slots (it did, before this check).
    fn is_self(ids: &[NodeId], local: &[SocketAddr], n: &NodeInfo) -> bool {
        ids.contains(&n.id) || local.contains(&n.addr)
    }

    /// The virtual id we present to a given node: the closest one, so each
    /// peer always sees us under the same id.
    fn id_for(&self, peer: &NodeId) -> NodeId {
        *self
            .ids
            .iter()
            .min_by_key(|id| id.distance(peer))
            .expect("at least one id")
    }

    fn on_command(&mut self, cmd: Command) {
        match cmd {
            Command::Snapshot(reply) => {
                let _ = reply.send(Snapshot {
                    ids: self.ids.clone(),
                    external_ip: self.external.current,
                    table_sizes: self.families.iter().map(|f| f.table.len()).collect(),
                    nodes: self
                        .families
                        .iter()
                        .flat_map(|f| f.table.entries().map(|e| e.info))
                        .collect(),
                    sample_interval_scale: self.cfg.sample_interval_scale,
                    lookups: self.lookups.len(),
                    sample_frontier: self.sampler.frontier_len(),
                    sample_known: self.sampler.known(),
                    stored_peer_hashes: self.peer_store.len(),
                    seen_filter_bytes: self.seen.memory(),
                    intensity: self.cfg.intensity,
                    paused: self.paused,
                    external: self.external.tally(),
                    unsolicited_sources: self.unsolicited_from.ages(Instant::now()),
                });
            }
            Command::SetPaused(paused) => {
                self.paused = paused;
                if paused {
                    // Queued, accepted requests are dropped unanswered: the
                    // closed receiver tells the pool the work was cancelled,
                    // not attempted, so the pause costs no attempt. Running
                    // ones finish and still answer.
                    let stats = &self.stats;
                    self.get_peers_queue.retain_mut(|(_, reply, permit)| {
                        let keep = reply.is_none();
                        if !keep {
                            drop(reply.take());
                            QueuedDrop::Paused.count(stats);
                            PermitReturn::Paused.release(stats, permit.take());
                        }
                        keep
                    });
                    for (_, reply) in self.scrape_queue.drain(..) {
                        let _ = reply.send(None);
                    }
                }
            }
            Command::SetSampleScale(scale) => self.cfg.sample_interval_scale = scale,
            Command::SetIntensity(intensity) => {
                // The rates and the outstanding cap follow at once; the
                // buckets start full, as at start.
                let now = Instant::now();
                self.cfg.intensity = intensity;
                self.query_rate = query_bucket(intensity, now);
                self.reply_rate = reply_bucket(intensity, now);
                self.reply_sources = reply_sources(intensity);
                self.passive_rate = passive_bucket(intensity, now);
                self.verify_rate = verify_bucket(intensity, now);
                self.scrape_rate = scrape_bucket(intensity, now);
                self.sample_rate = sample_bucket(intensity, now);
            }
            Command::GetPeers(hash) => {
                if self.get_peers_queue.len() + self.active_get_peers < self.peer_slots {
                    self.get_peers_queue.push_back((hash, None, None));
                }
            }
            Command::RequestPeers(hash, admit, permit) => {
                self.admit_request(hash, Admit::Final(admit), permit);
            }
            Command::RequestSession(hash, admit, permit) => {
                self.admit_request(hash, Admit::Stream(admit), permit);
            }
            Command::RequestPeersAsked(hash, admit, permit, ask) => {
                self.admit_request_asked(hash, Admit::Final(admit), permit, ask);
            }
            Command::RequestSessionAsked(hash, admit, permit, ask) => {
                self.admit_request_asked(hash, Admit::Stream(admit), permit, ask);
            }
            Command::Scrape(hash, reply) => {
                Stats::inc(&self.stats.scrapes_requested);
                if self.paused {
                    let _ = reply.send(None);
                } else if self.scrape_queue.len() < MAX_SCRAPE_QUEUE {
                    self.scrape_queue.push_back((hash, reply));
                } else {
                    Stats::inc(&self.stats.scrapes_dropped);
                    let _ = reply.send(None);
                }
            }
        }
    }

    /// Writes `dht.harvest_summary`: what was harvested since the last
    /// one, if anything was.
    fn summarize(&mut self, now_i: Instant) {
        let s = &self.stats;
        let g = |c: &std::sync::atomic::AtomicU64| c.load(Ordering::Relaxed);
        let now = [
            g(&s.harvested_sample),
            g(&s.harvested_get_peers),
            g(&s.harvested_announce),
            g(&s.lookups_completed),
            g(&s.harvest_dropped),
        ];
        let (then, before) = self.last_summary;
        let d = |i: usize| now[i].saturating_sub(before[i]);
        if (0..5).any(|i| d(i) > 0) {
            lodestar_log::log_event!(
                crate::log_events::HARVEST_SUMMARY,
                seconds = now_i.duration_since(then).as_secs(),
                sample = d(0),
                get_peers = d(1),
                announce = d(2),
                lookups = d(3),
                dropped = d(4)
            );
        }
        self.last_summary = (now_i, now);
    }

    /// Whether the content filter holds `hash` ([`Config::held`]).
    fn held(&self, hash: &InfoHash) -> bool {
        self.cfg.held.as_ref().is_some_and(|f| f.holds(hash))
    }

    /// Hands a hash to the pipeline. Sightings without peers are
    /// deduplicated; announces and lookup results always pass. Returns
    /// whether a new sighting reached the pipeline.
    fn harvest_hash(&mut self, hash: InfoHash, source: Source, peers: Vec<SocketAddr>) -> bool {
        self.harvest_hash_as(hash, source, peers, false)
    }

    /// [`Actor::harvest_hash`], with CR-HINT-FIRST's T1 mark for the pool.
    fn harvest_hash_as(
        &mut self,
        hash: InfoHash,
        source: Source,
        peers: Vec<SocketAddr>,
        hint: bool,
    ) -> bool {
        // Paused, nothing is harvested; the answers of lookups already
        // running still reach the pool that asked.
        if self.paused && source != Source::Lookup {
            return false;
        }
        let new = self.seen.insert(&hash);
        if new && matches!(source, Source::Sample | Source::Lookup) && !self.held(&hash) {
            if self.recent.len() == RECENT_SAMPLES {
                self.recent.pop_front();
            }
            self.recent.push_back(hash);
        }
        let counter = match source {
            Source::Sample if new => &self.stats.harvested_sample,
            Source::GetPeers if new => &self.stats.harvested_get_peers,
            Source::Announce => &self.stats.harvested_announce,
            Source::Lookup => &self.stats.lookups_completed,
            Source::Sample | Source::GetPeers => return false,
        };
        Stats::inc(counter);
        lodestar_log::log_event!(
            crate::log_events::KEY_HARVESTED,
            torrent = lodestar_log::Torrent(&hash.0),
            source = source_label(source),
            peers = peers.len()
        );
        if let Some(tx) = &self.harvest {
            let h = Harvest {
                info_hash: hash,
                source,
                peers,
                hint,
            };
            if tx.try_send(h).is_err() {
                Stats::inc(&self.stats.harvest_dropped);
                return false;
            }
            return new;
        }
        false
    }

    /// CR-1a-H: remembers a sample responder for a hash it just gave the
    /// pipeline, after the public-endpoint checks. Returns the endpoint
    /// kept, if any.
    fn capture_hint(&mut self, hash: InfoHash, from: SocketAddr) -> Option<SocketAddr> {
        let h = self.hints.as_mut()?;
        let checked = Actor::hint_endpoint(&self.families, &self.cfg, from);
        match checked.and_then(|addr| h.capture(hash, addr, Instant::now()).map(|new| (addr, new)))
        {
            Ok((addr, new)) => {
                if new {
                    Stats::inc(&self.stats.hints_captured);
                }
                Some(addr)
            }
            Err(why) => {
                why.count(&self.stats);
                None
            }
        }
    }

    /// The public-endpoint and family checks a hint's responder passes.
    fn hint_endpoint(
        families: &[Family],
        cfg: &Config,
        from: SocketAddr,
    ) -> Result<SocketAddr, HintReject> {
        hints::check(from, cfg).and_then(|addr| {
            if families.iter().any(|f| f.ipv6 == addr.is_ipv6()) {
                Ok(addr)
            } else {
                Err(HintReject::Family)
            }
        })
    }

    /// CR-HINT-FIRST: whether sample hash `hash`, from `from`, goes to the
    /// pool marked for T1, with [`Hints::t1_check`]'s per-IP rule. `None`
    /// when there's nothing to decide: the switch is off, or the pipeline
    /// won't take the hash as new. A reply decides only its first new
    /// hash, so one responder marks at most one hash per reply.
    fn hint_first_candidate(&self, hash: &InfoHash, from: SocketAddr) -> Option<bool> {
        let h = self.hints.as_ref().filter(|_| self.cfg.hint_first)?;
        if self.paused || self.harvest.is_none() || self.seen.contains(hash) {
            return None;
        }
        let why = Actor::hint_endpoint(&self.families, &self.cfg, from)
            .map_err(|_| HintFirstSkip::Rejected)
            .and_then(|addr| h.t1_check(hash, addr, Instant::now()));
        if let Err(why) = why {
            why.count(&self.stats);
        }
        Some(why.is_ok())
    }

    /// CR-HINT-FIRST: keeps the T1 hash's hint and its per-IP mark.
    fn capture_t1(&mut self, hash: InfoHash, from: SocketAddr) {
        let Some(addr) = self.capture_hint(hash, from) else {
            HintFirstSkip::Rejected.count(&self.stats);
            return;
        };
        if let Some(h) = &mut self.hints {
            h.mark_t1(hash, addr, Instant::now());
        }
        Stats::inc(&self.stats.hint_first_marked);
    }

    /// Sends one message. A failed send trips the interface guard only
    /// when `may_trip` is set.
    fn send(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        to: SocketAddr,
        msg: &Message<'_>,
        may_trip: bool,
    ) -> Sent {
        if self.cfg.deny.as_ref().is_some_and(|d| d.denies(to.ip())) {
            Stats::inc(&self.stats.denied);
            return Sent::Failed;
        }
        self.out.clear();
        msg.encode_into(&mut self.out);
        match sockets[family].send_to(&self.out, to) {
            Ok(_) => {
                Stats::inc(&self.stats.packets_out);
                // Every packet we send (query, reply or error) opens or
                // keeps open a NAT mapping to `to`, so its queries stop
                // proving anything about our port. Renewed each time: a
                // node we talk to all the time never ages out.
                self.contacted.remember(&contact_key(to.ip()));
                Sent::Yes
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Sent::Throttled,
            Err(e) => {
                Stats::inc(&self.stats.send_errors);
                // X-vpn-bind: a pinned socket whose interface went away.
                if may_trip && let Some(guard) = &self.cfg.guard {
                    guard.trip(&e);
                }
                Sent::Failed
            }
        }
    }

    /// Sends a query if the rate limit and outstanding cap allow it.
    fn query(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        to: SocketAddr,
        node: Option<NodeId>,
        method: Method<'_>,
        purpose: Purpose,
    ) -> bool {
        self.try_query(sockets, family, to, node, method, purpose) == Sent::Yes
    }

    /// [`Actor::query`], telling a throttled query from a failed send.
    fn try_query(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        to: SocketAddr,
        node: Option<NodeId>,
        method: Method<'_>,
        purpose: Purpose,
    ) -> Sent {
        let to = lodestar_network_policy::normalize(to);
        if !endpoint_allowed(&self.cfg, to) {
            Stats::inc(&self.stats.denied);
            return Sent::Failed;
        }
        match self.dispatch_query(sockets, family, to, node, method, purpose) {
            Ok(_) => Sent::Yes,
            Err(sent) => sent,
        }
    }

    /// A query to a resolved bootstrap router. Fake-ip DNS and DNS64 answer
    /// public router names inside 198.18.0.0/15 and NAT64 prefixes, which
    /// only these addresses may use; the blocklist and every other policy
    /// check still apply. Anything else gets the full policy.
    fn query_seed(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        to: SocketAddr,
        method: Method<'_>,
        lid: u32,
    ) -> Sent {
        let to = lodestar_network_policy::normalize(to);
        if !self.bootstrap.contains(&to) {
            return self.try_query(sockets, family, to, None, method, Purpose::Lookup(lid));
        }
        if !lodestar_network_policy::allows_seed(to, self.cfg.allow_private)
            || self.cfg.deny.as_ref().is_some_and(|d| d.denies(to.ip()))
        {
            Stats::inc(&self.stats.denied);
            return Sent::Failed;
        }
        match self.dispatch_query(sockets, family, to, None, method, Purpose::Lookup(lid)) {
            Ok(tid) => {
                self.seed_tids.insert(tid);
                Sent::Yes
            }
            Err(sent) => sent,
        }
    }

    /// Sends a query whose destination already passed a policy check, and
    /// returns its transaction id.
    fn dispatch_query(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        to: SocketAddr,
        node: Option<NodeId>,
        method: Method<'_>,
        purpose: Purpose,
    ) -> Result<u64, Sent> {
        let now = Instant::now();
        self.admit_query(family, to, now)?;
        self.send_admitted(sockets, family, to, node, method, purpose, false, true, now)
    }

    /// Whether a query to `to` may go out now: the right family, room under
    /// the outstanding cap, and a token from the query rate, which this
    /// takes. An `Err` has taken nothing.
    fn admit_query(&mut self, family: usize, to: SocketAddr, now: Instant) -> Result<(), Sent> {
        if self.families[family].ipv6 != to.is_ipv6() {
            Stats::inc(&self.stats.denied);
            return Err(Sent::Failed);
        }
        if self.pending.len() >= self.cfg.intensity.max_outstanding()
            || !self.query_rate.try_take(now)
        {
            Stats::inc(&self.stats.throttled);
            return Err(Sent::Throttled);
        }
        Ok(())
    }

    /// Sends a query [`admit_query`](Self::admit_query) let through, and
    /// returns its transaction id. The query rate's token is spent whether
    /// or not the packet leaves. A failed send trips the interface guard
    /// only when `may_trip` is set.
    #[allow(clippy::too_many_arguments)]
    fn send_admitted(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        to: SocketAddr,
        node: Option<NodeId>,
        method: Method<'_>,
        purpose: Purpose,
        hinted: bool,
        may_trip: bool,
        now: Instant,
    ) -> Result<u64, Sent> {
        // Never reuse a wire token in this process, even after success,
        // and keep it below the sampler's proof-token bit (CR-0d); both
        // hold by construction ([`TxIds`]).
        let Some(tid) = self.tids.next_id() else {
            return Err(Sent::Throttled);
        };
        if matches!(purpose, Purpose::Sample) {
            if !self.sampler.reserve(to, tid, now) {
                Stats::inc(&self.stats.sample_deferred);
                return Err(Sent::Throttled);
            }
            // A resume landing after this restores nothing (CR-0w).
            self.proof.note_sampled();
        }
        let tid_bytes = tid.to_be_bytes();
        let id = match node {
            Some(n) => self.id_for(&n),
            None => self.ids[0],
        };
        let msg = Message {
            transaction_id: &tid_bytes,
            version: Some(VERSION),
            ip: None,
            read_only: self.cfg.read_only,
            body: Body::Query(Query { id, method }),
        };
        let sent = self.send(sockets, family, to, &msg, may_trip);
        if sent != Sent::Yes {
            if matches!(purpose, Purpose::Sample) {
                self.sampler.abort(to, tid);
            }
            return Err(sent);
        }
        Stats::inc(&self.stats.queries_out);
        self.stats.ledger.query(self.query_purpose(purpose, hinted));
        *self.pending_addrs.entry(to).or_default() += 1;
        self.pending.insert(
            tid,
            Pending {
                to,
                id: node,
                sent: now,
                family,
                purpose,
                hinted,
            },
        );
        Ok(tid)
    }

    /// The ledger's purpose for a query being sent: for a lookup's, from
    /// the kind of lookup it serves.
    fn query_purpose(&self, purpose: Purpose, hinted: bool) -> QueryPurpose {
        match purpose {
            Purpose::Ping => QueryPurpose::Ping,
            Purpose::Sample => QueryPurpose::Sample,
            // Never sent as such: only a sent query is detached.
            Purpose::Detached => QueryPurpose::PeerLookup,
            Purpose::Lookup(_) if hinted => QueryPurpose::Hint,
            Purpose::Lookup(lid) => match self.lookups.get(&lid) {
                Some(l) if l.scrape => QueryPurpose::Scrape,
                Some(l) if l.info_hash.is_some() => QueryPurpose::PeerLookup,
                Some(l) if l.bootstrap => QueryPurpose::Bootstrap,
                Some(l) if l.explore => QueryPurpose::Explore,
                _ => QueryPurpose::Refresh,
            },
        }
    }

    fn take_pending(&mut self, tid: u64) -> Pending {
        let p = self.pending.remove(&tid).expect("caller checked the tid");
        if self.seed_tids.remove(&tid) {
            self.end_seed_round_if_done();
        }
        self.verify_tids.remove(&tid);
        self.soft_tids.remove(&tid);
        if let Purpose::Lookup(lid) = p.purpose
            && let Some(r) = self
                .lookups
                .get(&lid)
                .and_then(|l| l.owner)
                .and_then(|o| self.peer_requests.get_mut(&o))
        {
            r.inflight = r.inflight.saturating_sub(1);
        }
        if p.hinted
            && let Some(h) = &mut self.hints
        {
            h.settled(p.to.ip());
        }
        if let MapEntry::Occupied(mut e) = self.pending_addrs.entry(p.to) {
            *e.get_mut() -= 1;
            if *e.get() == 0 {
                e.remove();
            }
        }
        p
    }

    /// CR-4's shared-port demux: with `utp` set, a datagram that looks
    /// like uTP goes to the uTP socket (after the same deny check), and
    /// everything else to KRPC. Without it, everything is KRPC, as before.
    fn on_datagram(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        data: &[u8],
        from: SocketAddr,
    ) {
        if let Some(utp) = &self.cfg.utp
            && lodestar_utp::classify(data) == lodestar_utp::Protocol::Utp
        {
            if self.cfg.deny.as_ref().is_some_and(|d| d.denies(from.ip())) || !source_usable(from) {
                Stats::inc(&self.stats.denied);
            } else {
                Stats::inc(&self.stats.utp_in);
                utp.feed(data, from);
            }
            return;
        }
        self.on_packet(sockets, family, data, from);
    }

    fn on_packet(&mut self, sockets: &[SendSocket], family: usize, data: &[u8], from: SocketAddr) {
        Stats::inc(&self.stats.packets_in);
        if self.cfg.deny.as_ref().is_some_and(|d| d.denies(from.ip())) || !source_usable(from) {
            Stats::inc(&self.stats.denied);
            return;
        }
        let Ok(msg) = krpc::parse(data) else {
            Stats::inc(&self.stats.malformed_in);
            return;
        };
        match &msg.body {
            Body::Query(q) => {
                Stats::inc(&self.stats.queries_in);
                if !endpoint_allowed(&self.cfg, from) {
                    Stats::inc(&self.stats.denied);
                    return;
                }
                if !self.contacted.contains(&contact_key(from.ip())) {
                    Stats::inc(&self.stats.queries_in_unsolicited);
                    self.unsolicited_from.note(from.ip(), Instant::now());
                }
                self.on_query(sockets, family, &msg, q, from);
            }
            Body::Response(r) => {
                Stats::inc(&self.stats.responses_in);
                self.on_response(sockets, family, &msg, Some(r), from);
            }
            Body::Error(_) => {
                Stats::inc(&self.stats.errors_in);
                self.on_response(sockets, family, &msg, None, from);
            }
        }
    }

    /// Closest nodes for a reply: the socket's own family only, whatever
    /// BEP 32 `want` asks.
    fn nodes_for(&self, family: usize, target: &NodeId) -> (Vec<u8>, Vec<u8>) {
        let f = &self.families[family];
        let closest = f.table.closest(target, crate::routing::K, self.now_secs());
        let nodes = compact::encode_nodes(&closest, f.ipv6);
        if f.ipv6 {
            (Vec::new(), nodes)
        } else {
            (nodes, Vec::new())
        }
    }

    /// Pings a querier, within the share of the query rate and of the
    /// outstanding cap that such pings may use. These pings answer inbound
    /// traffic, so they have a budget of their own, taken before the shared
    /// one: past it the querier just isn't verified this time, and lookups
    /// and sampling keep the rest.
    fn verify_querier(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        from: SocketAddr,
        id: NodeId,
    ) {
        let to = lodestar_network_policy::normalize(from);
        if !endpoint_allowed(&self.cfg, to) {
            Stats::inc(&self.stats.denied);
            return;
        }
        let cap = (self.cfg.intensity.max_outstanding() / VERIFY_OUTSTANDING_DIV).max(1);
        if self.verify_tids.len() >= cap || !self.verify_rate.try_take(Instant::now()) {
            Stats::inc(&self.stats.throttled);
            return;
        }
        let now = Instant::now();
        if self.admit_query(family, to, now).is_err() {
            // Refused before the shared rate gave anything: the share's
            // token goes back, or it would drain while the query rate is
            // in use elsewhere.
            self.verify_rate.refund();
            return;
        }
        // From here the shared rate's token is spent, so the share's is
        // too, whether or not the packet leaves.
        if let Ok(tid) = self.send_admitted(
            sockets,
            family,
            to,
            Some(id),
            Method::Ping,
            Purpose::Ping,
            false,
            false,
            now,
        ) {
            self.verify_tids.insert(tid);
        }
    }

    /// Handles a query from a source [`on_packet`](Self::on_packet) has
    /// already let through.
    fn on_query(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        msg: &Message<'_>,
        q: &Query<'_>,
        from: SocketAddr,
    ) {
        let now = self.now_secs();
        if !msg.read_only {
            let node = NodeInfo {
                id: q.id,
                addr: from,
            };
            let table = &mut self.families[family].table;
            let worth_verifying = table.would_accept(&q.id, now);
            table.insert(node, Contact::Query, now);
            // A querier's address may be spoofed, so it only enters the
            // table once it answers a ping of ours.
            if worth_verifying && !self.cfg.read_only && !self.pending_addrs.contains_key(&from) {
                self.verify_querier(sockets, family, from, q.id);
            }
        }
        // BEP 43: a read-only node doesn't answer.
        if self.cfg.read_only {
            return;
        }
        let now_i = Instant::now();
        // A block's own share first, so one block can't empty the global
        // bucket for everyone else.
        let global = self.reply_rate.try_take(now_i);
        let may_reply = global && self.reply_sources.try_take_from(from.ip(), now_i);
        if global && !may_reply {
            // Not this block's turn: the global token stays for others.
            self.reply_rate.refund();
        }
        let announced = match &q.method {
            Method::AnnouncePeer { token, .. } => self.tokens.is_valid(&from.ip(), token),
            _ => false,
        };
        if may_reply {
            self.reply(sockets, family, msg, q, from, announced, now_i);
        } else {
            Stats::inc(&self.stats.replies_dropped);
        }
        self.passive_harvest(q, from, announced, now_i);
    }

    /// Answers a query, with nodes of the socket's own family only and no
    /// BEP 33 filters.
    #[allow(clippy::too_many_arguments)]
    fn reply(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        msg: &Message<'_>,
        q: &Query<'_>,
        from: SocketAddr,
        announced: bool,
        now_i: Instant,
    ) {
        let id = self.id_for(&q.id);
        let target = match &q.method {
            Method::FindNode { target, .. } | Method::SampleInfohashes { target, .. } => *target,
            Method::GetPeers { info_hash, .. } => NodeId(info_hash.0),
            _ => q.id,
        };
        let (v4, v6) = self.nodes_for(family, &target);
        let token;
        let values = match &q.method {
            Method::GetPeers {
                info_hash, noseed, ..
            } if !self.held(info_hash) => {
                let mut v =
                    self.peer_store
                        .peers(info_hash, self.families[family].ipv6, *noseed, now_i);
                // A random few, so every stored peer gets listed in turn.
                v.shuffle(&mut self.rng);
                v.truncate(VALUES_PER_REPLY);
                v
            }
            _ => Vec::new(),
        };
        let samples: Vec<u8> = match &q.method {
            Method::SampleInfohashes { .. } => self
                .recent
                .iter()
                .filter(|h| !self.held(h))
                .flat_map(|h| h.0)
                .collect(),
            _ => Vec::new(),
        };
        let body = match &q.method {
            Method::Ping => Body::Response(Response {
                id,
                ..Response::default()
            }),
            Method::FindNode { .. } => Body::Response(Response {
                id,
                nodes: CompactNodes::v4(&v4).unwrap_or_default(),
                nodes6: CompactNodes::v6(&v6).unwrap_or_default(),
                ..Response::default()
            }),
            Method::GetPeers { .. } => {
                token = self.tokens.issue(&from.ip());
                Body::Response(Response {
                    id,
                    nodes: CompactNodes::v4(&v4).unwrap_or_default(),
                    nodes6: CompactNodes::v6(&v6).unwrap_or_default(),
                    token: Some(&token),
                    values: values.clone(),
                    ..Response::default()
                })
            }
            Method::AnnouncePeer { .. } => {
                if announced {
                    Body::Response(Response {
                        id,
                        ..Response::default()
                    })
                } else {
                    Body::Error(ErrorBody {
                        code: error_code::PROTOCOL,
                        message: b"bad token",
                    })
                }
            }
            Method::SampleInfohashes { .. } => Body::Response(Response {
                id,
                nodes: CompactNodes::v4(&v4).unwrap_or_default(),
                nodes6: CompactNodes::v6(&v6).unwrap_or_default(),
                interval: Some(SAMPLE_INTERVAL),
                num: Some((samples.len() / 20) as u32),
                samples: Some(krpc::Samples::new(&samples).unwrap_or_default()),
                ..Response::default()
            }),
            Method::Unknown(_) => Body::Error(ErrorBody {
                code: error_code::METHOD_UNKNOWN,
                message: b"Method Unknown",
            }),
        };
        let reply = Message {
            transaction_id: msg.transaction_id,
            version: Some(VERSION),
            ip: Some(from),
            read_only: false,
            body,
        };
        self.send(sockets, family, from, &reply, false);
    }

    /// Passive harvest and announce storage, under their own limits rather
    /// than the reply rate's: the querier's block's passive share, and the
    /// passive rate overall for what reaches the pipeline.
    fn passive_harvest(
        &mut self,
        q: &Query<'_>,
        from: SocketAddr,
        announced: bool,
        now_i: Instant,
    ) {
        match &q.method {
            Method::GetPeers { info_hash, .. } if self.cfg.harvest.passive => {
                // The global rate first, so a block's token isn't spent
                // when nothing could be harvested anyway.
                if self.passive_rate.try_take(now_i) {
                    if self.passive_sources.try_take_from(from.ip(), now_i) {
                        self.harvest_hash(*info_hash, Source::GetPeers, Vec::new());
                    } else {
                        self.passive_rate.refund();
                    }
                }
            }
            Method::AnnouncePeer {
                info_hash,
                port,
                implied_port,
                seed,
                ..
            } if announced => {
                let port = if *implied_port { from.port() } else { *port };
                if port != 0 && self.passive_sources.try_take_from(from.ip(), now_i) {
                    let peer = SocketAddr::new(from.ip(), port);
                    if !self.held(info_hash) {
                        self.peer_store.announce(*info_hash, peer, *seed, now_i);
                    }
                    if self.cfg.harvest.passive && self.passive_rate.try_take(now_i) {
                        self.harvest_hash(*info_hash, Source::Announce, vec![peer]);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_response(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        msg: &Message<'_>,
        r: Option<&Response<'_>>,
        from: SocketAddr,
    ) {
        let Ok(tid) = <[u8; 8]>::try_from(msg.transaction_id).map(u64::from_be_bytes) else {
            return;
        };
        let Some(pending) = self.pending.get(&tid) else {
            return;
        };
        // Only the address we asked may answer; anything else is spoofed.
        if pending.to != from || pending.family != family {
            Stats::inc(&self.stats.spoofed);
            return;
        }
        if self.seed_tids.contains(&tid) {
            // A response or an error: the router is reachable.
            self.seed_answered = true;
            self.seed_warned = false;
            self.resolve.step = 0;
            self.resolve.next = None;
        }
        if self.soft_tids.contains(&tid) {
            Stats::inc(&self.stats.soft_timeout_late);
        }
        let pending = self.take_pending(tid);
        // Matched to a query still awaiting it, from the address asked: the
        // query resolves here, once; `maintain` counts the rest as timeouts.
        Stats::inc(&self.stats.answered);
        // This family is online: its table, not the saved nodes, is saved.
        if let Some(heard) = self.heard.get_mut(family) {
            *heard = true;
        }
        self.stats
            .outstanding
            .store(self.pending.len() as u64, Ordering::Relaxed);
        let now = self.now_secs();
        if let Some(ip) = msg.ip {
            self.on_external_ip(from.ip(), ip);
        }
        // A node that answers under a different id than the one we queried
        // is suspicious: don't route to it or take its nodes. The entry we
        // expected there didn't answer as itself. (A sample answer still
        // counts by its transaction, below.)
        let consistent = match (pending.id, r) {
            (Some(expected), Some(r)) => expected == r.id,
            _ => true,
        };
        if !consistent && let Some(expected) = pending.id {
            self.families[family].table.failed(&expected, from, now);
        }
        // A bootstrap router reached through the seed exemption answers,
        // but isn't routed to or handed to other nodes.
        let routable = endpoint_allowed(&self.cfg, from);
        // An error carries no id: it only confirms a node already in the
        // table under the id we asked for, at this address.
        if r.is_none()
            && !msg.read_only
            && routable
            && let Some(expected) = pending.id
        {
            self.families[family].table.confirm(&expected, from, now);
        }
        let responder = r.map(|r| r.id);
        if let (Some(id), true, false, true) = (responder, consistent, msg.read_only, routable) {
            let inserted = self.families[family].table.insert(
                NodeInfo { id, addr: from },
                Contact::Response,
                now,
            );
            if let Inserted::Pending(to_ping) = inserted {
                for n in to_ping.into_iter().take(2) {
                    self.query(
                        sockets,
                        family,
                        n.addr,
                        Some(n.id),
                        Method::Ping,
                        Purpose::Ping,
                    );
                }
            }
        }

        // Nodes we hear about are candidates for BEP 51 sampling: a few
        // from each reply, and none from a ping's.
        let offers = !matches!(pending.purpose, Purpose::Ping);
        if let (Some(r), true, true) = (r, consistent, offers) {
            let now_i = Instant::now();
            let nodes = if self.families[family].ipv6 {
                r.nodes6
            } else {
                r.nodes
            };
            // CR-1b: which random target, if any, brought these contacts.
            let kind = match pending.purpose {
                Purpose::Sample => Some(TargetKind::Sample),
                Purpose::Lookup(lid) => self
                    .lookups
                    .get(&lid)
                    .is_some_and(|l| l.explore)
                    .then_some(TargetKind::Explore),
                Purpose::Ping | Purpose::Detached => None,
            };
            for n in nodes.iter().take(NODES_PER_REPLY) {
                if endpoint_allowed(&self.cfg, n.addr)
                    && !Actor::is_self(&self.ids, &self.local_addrs, &n)
                    && self.sampler.offer(n, now_i)
                    && let Some(kind) = kind
                {
                    Stats::inc(&self.stats.target_novel_nodes[kind as usize]);
                }
            }
        }

        if let Purpose::Sample = pending.purpose {
            let now_i = Instant::now();
            // The transaction id and address settle whose answer this is,
            // so its samples count under any id; an id other than the one
            // asked for kept it out of the table above.
            match r {
                Some(r) => {
                    // A reply without any BEP 51 field means "not supported".
                    let supported =
                        r.samples.is_some() && r.interval.is_some_and(|i| i <= SAMPLE_INTERVAL);
                    // A bounded number per reply, within the responder's
                    // block's share of the pipeline.
                    // CR-HINT-FIRST: this reply has decided its one T1 hash.
                    let mut decided = false;
                    for h in r
                        .samples
                        .iter()
                        .flat_map(|s| s.iter())
                        .take(SAMPLES_PER_REPLY)
                    {
                        if !self.sample_sources.try_take_from(from.ip(), now_i) {
                            break;
                        }
                        // A hash already seen costs nothing downstream.
                        if !self.paused
                            && !self.seen.contains(&h)
                            && !self.sample_rate.try_take(now_i)
                        {
                            break;
                        }
                        let t1 = !decided
                            && self
                                .hint_first_candidate(&h, from)
                                .inspect(|_| decided = true)
                                == Some(true);
                        if self.harvest_hash_as(h, Source::Sample, Vec::new(), t1) {
                            if t1 {
                                self.capture_t1(h, from);
                            } else if self.cfg.responder_hints {
                                self.capture_hint(h, from);
                            }
                        }
                    }
                    // WK-10e: a node's interval is waited this install's
                    // share times over; a failure or no support isn't.
                    let completed = if supported {
                        let secs = r.interval.unwrap_or(SAMPLE_INTERVAL);
                        let wait = Duration::from_secs(u64::from(secs))
                            .max(sampler::MIN_REPORTED_INTERVAL);
                        self.sampler.complete_scaled(
                            from,
                            tid,
                            wait,
                            self.cfg.sample_interval_scale,
                            now_i,
                        )
                    } else {
                        // UNSUPPORTED_BACKOFF, unscaled.
                        self.sampler.complete_unsupported(from, tid, now_i)
                    };
                    if !completed {
                        Stats::inc(&self.stats.sample_stale);
                    }
                }
                None => {
                    Stats::inc(&self.stats.sample_failures);
                    // KRPC 204: the node doesn't know the method. Asking
                    // again soon only gets the same answer, so it cools in
                    // full at once; any other error may pass, so it
                    // escalates (CR-SAMPLE-BACKOFF-ESCALATE).
                    let unknown = matches!(&msg.body,
                        Body::Error(e) if e.code == error_code::METHOD_UNKNOWN);
                    if unknown {
                        self.sampler.complete_unsupported(from, tid, now_i);
                    } else {
                        self.sampler
                            .fail_reply(from, tid, sampler::UNSUPPORTED_BACKOFF, now_i);
                    }
                }
            }
            return;
        }

        let Purpose::Lookup(lid) = pending.purpose else {
            return;
        };
        let Some(lookup) = self.lookups.get_mut(&lid) else {
            return;
        };
        let owner = lookup.owner;
        let mut streamed = Vec::new();
        match (r, consistent) {
            (Some(r), true) => {
                let nodes = if self.families[lookup.family].ipv6 {
                    r.nodes6
                } else {
                    r.nodes
                };
                let (ids, local) = (&self.ids, &self.local_addrs);
                let cfg = &self.cfg;
                let ipv6 = self.families[lookup.family].ipv6;
                let others = nodes
                    .iter()
                    .map(|mut n| {
                        n.addr = lodestar_network_policy::normalize(n.addr);
                        n
                    })
                    .filter(|n| {
                        n.addr.is_ipv6() == ipv6
                            && endpoint_allowed(cfg, n.addr)
                            && !Actor::is_self(ids, local, n)
                    });
                let mut unique = Set::default();
                let peers: Vec<_> = r
                    .values
                    .iter()
                    .copied()
                    .map(lodestar_network_policy::normalize)
                    .filter(|p| endpoint_allowed(cfg, *p) && unique.insert(*p))
                    .take(MAX_VALUES)
                    .collect();
                // Only a streaming request's peers are copied.
                if owner
                    .and_then(|o| self.peer_requests.get(&o))
                    .is_some_and(|r| matches!(r.reply, Some(Reply::Stream(_))))
                {
                    streamed.clone_from(&peers);
                }
                // CR-LOOKUP-END: the request's values so far, across legs,
                // and the networks that sent them.
                if self.cfg.lookup_end
                    && !peers.is_empty()
                    && let Some(r) = owner.and_then(|o| self.peer_requests.get_mut(&o))
                {
                    // Filed under the responder's source, which gets its
                    // share of the request's budget ([`Values`]).
                    let net = source(from.ip());
                    for p in &peers {
                        r.peers.insert(net, *p);
                    }
                    r.sent_by.offer(net, &peers);
                }
                // CR-LEDGER: the request's first reply with values.
                if !peers.is_empty()
                    && let Some(r) = owner.and_then(|o| self.peer_requests.get_mut(&o))
                    && r.ledger.first_values_ms.is_none()
                {
                    r.ledger.first_values_ms = Some(millis(r.started.elapsed()));
                }
                match pending.id {
                    Some(id) => {
                        if lookup.scrape {
                            lookup.record_blooms(&id, r.seeds_bloom, r.peers_bloom);
                        }
                        lookup.on_response(&id, from, others, &peers);
                    }
                    None if pending.hinted => {
                        // Its nodes join by their own distance; the
                        // responder is no candidate and proves nothing.
                        lookup.extra_in_flight = lookup.extra_in_flight.saturating_sub(1);
                        if !peers.is_empty() {
                            Stats::inc(&self.stats.hint_useful);
                            self.stats.ledger.hint(HintOutcome::Values);
                        } else {
                            self.stats.ledger.hint(HintOutcome::NoValues);
                        }
                        lookup.absorb(from, others, &peers);
                    }
                    None => {
                        lookup.extra_in_flight = lookup.extra_in_flight.saturating_sub(1);
                        lookup.on_response(&r.id, from, others, &peers);
                    }
                }
            }
            _ => match pending.id {
                Some(id) => lookup.on_failure(&id),
                None => {
                    if pending.hinted {
                        self.stats.ledger.hint(HintOutcome::NoValues);
                    }
                    lookup.extra_in_flight = lookup.extra_in_flight.saturating_sub(1);
                }
            },
        }
        // CR-1a-S: a streaming request's peers go out as they arrive,
        // checked against the endpoint policy above.
        if !streamed.is_empty()
            && let Some(r) = owner.and_then(|o| self.peer_requests.get_mut(&o))
            && let Some(Reply::Stream(stream)) = r.reply.as_mut()
        {
            stream.offer(stream_source(from.ip()), &streamed, &self.stats);
            if stream.first_sent() {
                first_batch(&self.stats, r.started);
            }
        }
        if let Some(owner) = owner
            && self.has_enough_values(owner)
        {
            self.end_on_enough_values(owner);
            return;
        }
        self.drive_lookup(sockets, lid);
    }

    /// CR-LOOKUP-END, as X-sec-S1-18 refines it: whether request `owner`
    /// holds [`ENOUGH_VALUES`] distinct values, and the sources that sent
    /// them vouch for [`ENOUGH_VALUES`] between them, each for at most
    /// `ENOUGH_VALUES / VALUE_RESPONDERS` distinct values it sent
    /// ([`SentBy`]), repeats of each other's included. So it takes at
    /// least [`VALUE_RESPONDERS`] sources, since each counts for at most
    /// 4 today: 4 + 4 ends a request, and so does 3 + 3 + 2. Always false
    /// with the switch off.
    fn has_enough_values(&self, owner: u32) -> bool {
        self.cfg.lookup_end
            && self.peer_requests.get(&owner).is_some_and(|r| {
                r.peers.len() >= ENOUGH_VALUES && r.sent_by.spread() >= ENOUGH_VALUES
            })
    }

    /// CR-LOOKUP-END: ends every leg of request `owner` now; the last one
    /// answers the caller and frees the slot, as a converged lookup would.
    fn end_on_enough_values(&mut self, owner: u32) {
        if let Some(r) = self.peer_requests.get_mut(&owner) {
            r.enough = true;
        }
        let legs: Vec<u32> = self
            .lookups
            .iter()
            .filter(|(_, l)| l.owner == Some(owner))
            .map(|(lid, _)| *lid)
            .collect();
        for lid in legs {
            self.finish_lookup(lid);
        }
    }

    /// Not paused, and nothing else holds the node back
    /// ([`super::Config::may_start`]).
    fn may_start(&self) -> bool {
        !self.paused && (self.cfg.may_start.as_ref()).is_none_or(|may| (may.0)())
    }

    /// Starts queued requests while there's a free slot, unless paused or
    /// parked for the bootstrap.
    fn start_queued(&mut self, sockets: &[SendSocket], now: Instant) {
        let running = self.running_slots();
        while self.may_start() && self.active_get_peers < running && !self.parks_lookups(now) {
            let Some((hash, reply, permit)) = self.get_peers_queue.pop_front() else {
                break;
            };
            self.start_peer_request(sockets, hash, reply, permit);
        }
    }

    /// Owned requests that may run at once. With `dht.preset_slots` on
    /// (CR-1c) that's the live preset's count, never more than the slots
    /// sized at start, so after a live change down the running lookups
    /// settle at the new preset's count and leave its rate and outstanding
    /// cap to sampling and maintenance too; admission and the permits stay
    /// sized at start. Off, the 32 slots.
    fn running_slots(&self) -> usize {
        if self.cfg.preset_slots {
            self.peer_slots.min(self.cfg.intensity.peer_slots())
        } else {
            self.peer_slots
        }
    }

    /// Whether the peer lookups need the query rate more than sampling
    /// does: at least nine in ten of their slots run, so keys wait already
    /// and more finds wouldn't be asked for sooner. Only with
    /// `dht.preset_slots`, whose slots are sized to the rate; the 32 are
    /// full at any intensity.
    fn lookups_busy(&self) -> bool {
        self.cfg.preset_slots && self.active_get_peers * 10 >= self.running_slots() * 9
    }

    /// CR-LOOKUP-END: after a command, an admitted request starts at once
    /// instead of on the next tick. Its queries still go through the query
    /// rate and the outstanding cap. Nothing with the switch off.
    fn start_admitted(&mut self, sockets: &[SendSocket]) {
        if self.cfg.lookup_end {
            self.start_queued(sockets, Instant::now());
        }
    }

    fn on_external_ip(&mut self, reporter: IpAddr, reported: SocketAddr) {
        let Some(ip) = self.external.vote_at(reporter, reported, Instant::now()) else {
            return;
        };
        // A shard's ids also take one slot each, as at start
        // ([`sharded_ids`]): ids kept from before the vote could repeat
        // one. Without a shard, ids share slots by design.
        let mut used = 0u8;
        let fits = |id: &NodeId| {
            let slot = secure_id::slot(id);
            let fresh = used & (1 << slot) == 0;
            used |= 1 << slot;
            secure_id::is_valid(id, &ip) && self.shard.is_none_or(|s| fresh && s.has_slot(slot))
        };
        if secure_id::is_exempt(&ip) || self.ids.iter().all(fits) {
            return;
        }
        // Our address changed: take BEP 42 ids for it (in the shard's
        // slots, WK-4) and rebuild the tables around the new primary id.
        self.ids = match self.shard {
            None => secure_id::virtual_ids(&ip, self.ids.len(), &mut self.rng),
            Some(s) => secure_id::virtual_ids_in(&ip, s.id_slots(), self.ids.len(), &mut self.rng),
        };
        let now = self.now_secs();
        for f in &mut self.families {
            let old = std::mem::replace(&mut f.table, RoutingTable::new(self.ids[0], f.ipv6));
            for e in old.entries() {
                if e.status(now) != Status::Bad {
                    f.table.reinsert(e, now);
                }
            }
        }
        // The self-lookups so far looked up the old id's neighbourhood, and
        // a join planned from them counted levels against the old id: look
        // up the new id once per family, and plan its join afresh from that
        // lookup (rv-756 N-3). Flags, not a queue: votes can't pile up.
        self.rejoin = vec![true; self.families.len()];
        self.join_planned = vec![false; self.families.len()];
        self.join_refresh = None;
    }

    /// Starts the self-lookup a BEP 42 id change asked for, once per
    /// family, through the ordinary lookup limits. It waits while a
    /// self-lookup for an old id is still out: that one carries the
    /// bootstrap's routers and its answers land in the rebuilt table,
    /// which then seeds this one.
    fn rejoin_tick(&mut self, sockets: &[SendSocket]) {
        let target = self.ids[0];
        for f in 0..self.families.len() {
            if !self.rejoin.get(f).copied().unwrap_or(false) {
                continue;
            }
            let stale = self
                .lookups
                .values()
                .any(|l| l.bootstrap && l.family == f && l.target != target);
            if stale || self.maintenance_lookups() >= MAX_LOOKUPS {
                continue;
            }
            self.rejoin[f] = false;
            self.start_lookup_as(sockets, f, target, &[], &[], None, false, None, true);
        }
    }

    /// Admits or refuses an owned request from a caller that doesn't say
    /// why it asked.
    fn admit_request(&mut self, hash: InfoHash, admit: Admit, permit: Option<PeerPermit>) {
        self.admit_request_asked(hash, admit, permit, Ask::Other);
    }

    /// Admits or refuses an owned request, final or streaming alike.
    /// `ask` is only counted, on a capacity refusal.
    fn admit_request_asked(
        &mut self,
        hash: InfoHash,
        admit: Admit,
        permit: Option<PeerPermit>,
        ask: Ask,
    ) {
        self.drop_cancelled_queued();
        if !admit.is_closed()
            && !self.paused
            && self.get_peers_queue.len() + self.active_get_peers < self.peer_slots
        {
            if let Some(reply) = admit.accept() {
                Stats::inc(&self.stats.peer_admitted);
                self.get_peers_queue.push_back((hash, Some(reply), permit));
            } else {
                Stats::inc(&self.stats.peer_ack_failed);
                PermitReturn::AckFailed.release(&self.stats, permit);
            }
        } else {
            Stats::inc(&self.stats.peer_rejected);
            // Exclusive precedence; keep the existing total's boundary.
            if admit.is_closed() {
                Stats::inc(&self.stats.peer_rejected_caller_closed);
            } else if self.paused {
                Stats::inc(&self.stats.peer_rejected_paused);
            } else {
                Stats::inc(&self.stats.peer_rejected_capacity);
                admit.capacity_source(permit.is_some()).count(&self.stats);
                ask.count(&self.stats);
            }
            // The refusal goes first: a caller woken by the returned
            // permit then already has it to read.
            admit.refuse();
            PermitReturn::Refused.release(&self.stats, permit);
        }
    }

    fn start_peer_request(
        &mut self,
        sockets: &[SendSocket],
        hash: InfoHash,
        reply: Option<Reply>,
        permit: Option<PeerPermit>,
    ) {
        if reply.as_ref().is_some_and(|r| r.is_closed()) {
            // Its caller went while it was queued: it never starts.
            QueuedDrop::CallerClosed.count(&self.stats);
            PermitReturn::CancelledQueued.release(&self.stats, permit);
            return;
        }
        let owner = self.next_request;
        self.next_request = self.next_request.wrapping_add(1);
        while self.peer_requests.contains_key(&self.next_request) || self.next_request == owner {
            self.next_request = self.next_request.wrapping_add(1);
        }
        self.active_get_peers += 1;
        self.peer_requests.insert(
            owner,
            PeerRequest {
                hash,
                reply,
                permit,
                remaining: self.families.len(),
                inflight: 0,
                sent: 0,
                peers: Values::default(),
                started: Instant::now(),
                expired: false,
                ledger: ledger::Entry::default(),
                sent_by: SentBy::new(ENOUGH_VALUES / VALUE_RESPONDERS),
                enough: false,
            },
        );
        // Hints serve pool requests only, not the legacy harvest-only
        // lookup. A request without hints takes the hinted path too, which
        // then starts its legs exactly as the loop below does.
        let has_caller = self.peer_requests[&owner].reply.is_some();
        if let Some(found) = self
            .hints
            .as_mut()
            .filter(|_| has_caller)
            .map(|h| h.take(&hash))
        {
            self.start_hinted_request(sockets, hash, owner, found);
            return;
        }
        for family in 0..self.families.len() {
            self.start_lookup_as(
                sockets,
                family,
                NodeId(hash.0),
                &[],
                &[],
                Some(hash),
                false,
                Some(owner),
                false,
            );
        }
    }

    /// CR-1a-H: every family leg is created first, each fresh hint sends
    /// its one direct `get_peers`, then ordinary routing drives every leg.
    /// The hint shares the request's RPC budget and deadline, so a second
    /// family's hint isn't crowded out by the first leg's routing.
    fn start_hinted_request(
        &mut self,
        sockets: &[SendSocket],
        hash: InfoHash,
        owner: u32,
        found: [Option<Hint>; 2],
    ) {
        const _: () = assert!(
            hints::HINTED_ATTEMPTS_PER_FAMILY == 1,
            "one slot per family"
        );
        let lids: Vec<u32> = (0..self.families.len())
            .map(|family| {
                self.insert_lookup(family, NodeId(hash.0), &[], Some(hash), false, Some(owner))
            })
            .collect();
        for (family, &lid) in lids.iter().enumerate() {
            if let Some(hint) = found[usize::from(self.families[family].ipv6)]
                && let Err(why) = self.send_hint(sockets, family, lid, owner, hash, hint)
            {
                why.count(&self.stats);
            }
        }
        for lid in lids {
            self.drive_lookup(sockets, lid);
        }
    }

    /// One hinted `get_peers`, with every check repeated at send.
    fn send_hint(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        lid: u32,
        owner: u32,
        hash: InfoHash,
        hint: Hint,
    ) -> Result<(), HintFallback> {
        let now = Instant::now();
        if !hint.fresh(now) {
            return Err(HintFallback::Expired);
        }
        let to = hints::check(hint.addr, &self.cfg).map_err(HintReject::at_send)?;
        if self.families[family].ipv6 != to.is_ipv6() {
            return Err(HintFallback::Family);
        }
        if self
            .peer_requests
            .get(&owner)
            .is_none_or(|r| r.inflight >= 3 || r.sent >= MAX_PEER_QUERIES)
        {
            return Err(HintFallback::Throttled);
        }
        let guard = self.hints.as_mut().expect("hints are on");
        if let Err(why) = guard.admit(to.ip(), now) {
            self.stats.ledger.hint(HintOutcome::GuardSkipped);
            return Err(why);
        }
        let method = Method::GetPeers {
            info_hash: hash,
            want: Want::default(),
            scrape: false,
            noseed: false,
        };
        // `dispatch_query`, with the query marked hinted as it's sent.
        let sent_at = Instant::now();
        let sent = self.admit_query(family, to, sent_at).and_then(|()| {
            let purpose = Purpose::Lookup(lid);
            self.send_admitted(
                sockets, family, to, None, method, purpose, true, true, sent_at,
            )
        });
        match sent {
            Ok(_) => {}
            Err(Sent::Failed) => return Err(HintFallback::SendFailed),
            Err(_) => return Err(HintFallback::Throttled),
        }
        Stats::inc(&self.stats.hint_queries);
        if let Some(h) = &mut self.hints {
            h.sent(to.ip(), now);
        }
        if let Some(l) = self.lookups.get_mut(&lid) {
            l.extra_in_flight += 1;
            l.sent += 1;
        }
        if let Some(r) = self.peer_requests.get_mut(&owner) {
            r.inflight += 1;
            r.sent += 1;
        }
        Ok(())
    }

    /// Starts a BEP 33 scrape lookup; `reply` gets the estimate when it
    /// finishes.
    fn start_scrape(
        &mut self,
        sockets: &[SendSocket],
        hash: InfoHash,
        reply: oneshot::Sender<Option<DhtEstimate>>,
    ) {
        self.active_scrapes += 1;
        // A hash-bearing lookup always starts, under the next id; the
        // waiter is in place before the first drive, which may finish it.
        self.scrape_waiters.insert(self.next_lookup, reply);
        self.start_lookup_as(
            sockets,
            0,
            NodeId(hash.0),
            &[],
            &[],
            Some(hash),
            true,
            None,
            false,
        );
    }

    /// Answers a finished (or timed-out) scrape lookup with its counts.
    fn finish_scrape(&mut self, lid: u32, lookup: &Lookup) {
        self.active_scrapes -= 1;
        let (seeds, peers, responders) = lookup.scrape_blooms();
        Stats::inc(&self.stats.scrapes_completed);
        if responders > 0 {
            Stats::inc(&self.stats.scrapes_with_responders);
        }
        if let Some(reply) = self.scrape_waiters.remove(&lid) {
            let _ = reply.send(Some(DhtEstimate {
                seeds: seeds.count(),
                peers: peers.count(),
                responders,
            }));
        }
    }

    /// Whether owned get_peers requests wait in their queue rather than
    /// start: right after a start with bootstrap routers to ask, before
    /// the first self-lookup has finished and while no table holds [`K`]
    /// nodes. A lookup started then has nobody to ask, or only a router's
    /// neighbourhood, and ends empty; the routers are never asked on its
    /// behalf (politeness, §2.33). After [`PARK_DEADLINE`] they start
    /// anyway and end empty, as they did before parking.
    fn parks_lookups(&self, now: Instant) -> bool {
        !self.bootstrapped
            && !self.bootstrap.is_empty()
            && self.families.iter().all(|f| f.table.len() < K)
            && now.duration_since(self.park_since) < PARK_DEADLINE
    }

    /// Starts the next join-refresh lookups, keeping the maintenance
    /// lookups at half of [`MAX_LOOKUPS`] or fewer, so the stale-bucket
    /// refresh and the re-bootstrap always have room. Owned get_peers
    /// lookups don't count against it.
    fn join_refresh_tick(&mut self, sockets: &[SendSocket]) {
        while self.maintenance_lookups() < MAX_LOOKUPS / 2 {
            let Some((f, target)) = self.join_refresh.as_mut().and_then(Vec::pop) else {
                break;
            };
            // Below half of MAX_LOOKUPS, so start_lookup can't refuse it
            // and no target is lost.
            debug_assert!(self.maintenance_lookups() < MAX_LOOKUPS);
            self.start_lookup(sockets, f, target, &[], &[], None);
        }
        if self.join_refresh.as_ref().is_some_and(Vec::is_empty) {
            self.join_refresh = None;
        }
    }

    /// Lookups that aren't for a hash: bootstrap, refresh, exploration.
    fn maintenance_lookups(&self) -> usize {
        self.lookups
            .values()
            .filter(|l| l.info_hash.is_none())
            .count()
    }

    /// Starts a lookup (find_node, or get_peers when `info_hash` is set)
    /// seeded from the routing table, `known` nodes, and `seeds`
    /// (addresses whose ids we don't know yet).
    fn start_lookup(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        target: NodeId,
        known: &[NodeInfo],
        seeds: &[SocketAddr],
        info_hash: Option<InfoHash>,
    ) {
        self.start_lookup_as(
            sockets, family, target, known, seeds, info_hash, false, None, false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn start_lookup_as(
        &mut self,
        sockets: &[SendSocket],
        family: usize,
        target: NodeId,
        known: &[NodeInfo],
        seeds: &[SocketAddr],
        info_hash: Option<InfoHash>,
        scrape: bool,
        owner: Option<u32>,
        bootstrap: bool,
    ) {
        if info_hash.is_none() && self.maintenance_lookups() >= MAX_LOOKUPS {
            return;
        }
        let lid = self.insert_lookup(family, target, known, info_hash, scrape, owner);
        if let Some(l) = self.lookups.get_mut(&lid) {
            l.bootstrap = bootstrap;
        }
        // A router answers in the family it sees the query arrive in. Through
        // NAT64 that's IPv4, so an IPv6 family asks for its own (BEP 32).
        let ipv6 = self.families[family].ipv6;
        let want = Want {
            v4: !ipv6,
            v6: ipv6,
        };
        let budget = self.lookups.get(&lid).map_or(0, Lookup::queries_left);
        for addr in seeds.iter().take(budget) {
            let method = Method::FindNode { target, want };
            match self.query_seed(sockets, family, *addr, method, lid) {
                Sent::Yes => {
                    if let Some(l) = self.lookups.get_mut(&lid) {
                        l.extra_in_flight += 1;
                        l.sent += 1;
                    }
                }
                Sent::Throttled => self.seed_throttled += 1,
                Sent::Failed => self.seed_refused += 1,
            }
        }
        self.drive_lookup(sockets, lid);
    }

    /// A new lookup seeded from the routing table and `known`, not yet
    /// driven.
    fn insert_lookup(
        &mut self,
        family: usize,
        target: NodeId,
        known: &[NodeInfo],
        info_hash: Option<InfoHash>,
        scrape: bool,
        owner: Option<u32>,
    ) -> u32 {
        let lid = self.next_lookup;
        self.next_lookup = self.next_lookup.wrapping_add(1);
        while self.lookups.contains_key(&self.next_lookup) || self.next_lookup == lid {
            self.next_lookup = self.next_lookup.wrapping_add(1);
        }
        let mut lookup = Lookup::new(target, family);
        lookup.info_hash = info_hash;
        lookup.scrape = scrape;
        lookup.owner = owner;
        for n in self.families[family]
            .table
            .closest(&target, 16, self.now_secs())
        {
            if endpoint_allowed(&self.cfg, n.addr) {
                lookup.add(n);
            }
        }
        for n in known {
            if endpoint_allowed(&self.cfg, n.addr)
                && !Actor::is_self(&self.ids, &self.local_addrs, n)
            {
                lookup.add(*n);
            }
        }
        self.lookups.insert(lid, lookup);
        lid
    }

    /// Check every continuation, including response-driven ones, before dispatch.
    fn finish_if_due(&mut self, lid: u32, now: Instant) -> bool {
        let Some(l) = self.lookups.get(&lid) else {
            return true;
        };
        let request = l.owner.and_then(|o| self.peer_requests.get(&o));
        let expired = now.duration_since(l.started)
            >= if l.scrape {
                SCRAPE_DEADLINE
            } else {
                LOOKUP_DEADLINE
            }
            || request.is_some_and(|r| now.duration_since(r.started) >= LOOKUP_DEADLINE);
        let cancelled = request.is_some_and(|r| r.reply.as_ref().is_some_and(Reply::is_closed))
            || self.scrape_waiters.get(&lid).is_some_and(|s| s.is_closed());
        if expired || cancelled {
            if expired {
                Stats::inc(&self.stats.lookup_deadlines);
                if let Some(r) = l.owner.and_then(|o| self.peer_requests.get_mut(&o)) {
                    r.expired = true;
                }
            }
            self.finish_lookup(lid);
            true
        } else {
            false
        }
    }

    fn drive_lookup(&mut self, sockets: &[SendSocket], lid: u32) {
        if self.finish_if_due(lid, Instant::now()) {
            return;
        }
        let Some(lookup) = self.lookups.get_mut(&lid) else {
            return;
        };
        let (family, target, info_hash, scrape) = (
            lookup.family,
            lookup.target,
            lookup.info_hash,
            lookup.scrape,
        );
        let owner = lookup.owner;
        // Every lookup sends at most MAX_LOOKUP_QUERIES; a request's legs
        // also share its MAX_PEER_QUERIES.
        let left = lookup.queries_left();
        let slots = owner
            .and_then(|o| self.peer_requests.get(&o))
            .map_or(3, |r| {
                if r.reply.as_ref().is_some_and(Reply::is_closed) {
                    0
                } else {
                    3usize
                        .saturating_sub(r.inflight)
                        .min(MAX_PEER_QUERIES.saturating_sub(r.sent))
                }
            })
            .min(left);
        let next = lookup.next_limit(slots);
        let mut throttled = false;
        for n in next {
            if throttled {
                // The rest of this batch waits too.
                if let Some(l) = self.lookups.get_mut(&lid) {
                    l.retry_later(&n.id);
                }
                continue;
            }
            // CR-1a-H: a retained hint restriction covers ordinary routing
            // to the same IP, so the fallback can't bypass it.
            if self
                .hints
                .as_ref()
                .is_some_and(|h| h.restricts(n.addr.ip(), Instant::now()))
            {
                Stats::inc(&self.stats.hint_guard_skips);
                if let Some(l) = self.lookups.get_mut(&lid) {
                    l.on_failure(&n.id);
                }
                continue;
            }
            let method = match info_hash {
                Some(info_hash) => Method::GetPeers {
                    info_hash,
                    want: Want::default(),
                    scrape,
                    noseed: false,
                },
                None => Method::FindNode {
                    target,
                    want: Want::default(),
                },
            };
            let sent = self.try_query(
                sockets,
                family,
                n.addr,
                Some(n.id),
                method,
                Purpose::Lookup(lid),
            );
            let Some(l) = self.lookups.get_mut(&lid) else {
                continue;
            };
            match sent {
                Sent::Yes => {
                    l.sent += 1;
                    // CR-1b: an exploration lookup's first send uses its prefix.
                    let prefix_used = std::mem::take(&mut l.prefix_pending);
                    if let Some(r) = owner.and_then(|o| self.peer_requests.get_mut(&o)) {
                        r.inflight += 1;
                        r.sent += 1;
                    }
                    if prefix_used {
                        self.advance_prefix(family, TargetKind::Explore);
                    }
                }
                // A scrape's budget was paid when it started, so running
                // short of queries delays it rather than spoiling it.
                Sent::Throttled => {
                    l.retry_later(&n.id);
                    throttled = true;
                    if !self.stalled.contains(&lid) {
                        self.stalled.push(lid);
                    }
                }
                Sent::Failed => l.on_failure(&n.id),
            }
        }
        let exhausted = owner
            .and_then(|o| self.peer_requests.get(&o))
            .is_some_and(|r| r.sent >= MAX_PEER_QUERIES && r.inflight == 0)
            || self
                .lookups
                .get(&lid)
                .is_some_and(|l| l.queries_left() == 0 && l.idle());
        let lookup_end = self.cfg.lookup_end && owner.is_some();
        let done = self.lookups.get(&lid).is_some_and(|l| {
            l.is_done() || (lookup_end && !l.scrape && l.closest_answered(VALUE_RESPONDERS))
        });
        if exhausted || done {
            if exhausted
                && !done
                && let Some(r) = owner.and_then(|o| self.peer_requests.get_mut(&o))
            {
                r.ledger.capped = true;
            }
            self.finish_lookup(lid);
        } else if !self.stalled.contains(&lid) {
            // Also covers immediate send failure with fresh candidates but
            // no pending RPC to trigger another drive.
            self.stalled.push(lid);
        }
    }

    fn finish_lookup(&mut self, lid: u32) {
        // Settle RPC ownership before removing the lookup that identifies it.
        let tids: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(t, p)| {
                matches!(p.purpose, Purpose::Lookup(id) if id == lid).then_some(*t)
            })
            .collect();
        for t in tids {
            // CR-SOFT-TIMEOUT: a soft-expired query stays out, against the
            // outstanding cap, until it's answered or times out. It leaves
            // its request's in-flight count now, as a dropped query does,
            // so a request's other family leg keeps its lanes; detached, it
            // never touches the request again.
            if self.soft_tids.contains(&t)
                && let Some(p) = self.pending.get_mut(&t)
            {
                p.purpose = Purpose::Detached;
                if let Some(r) = self
                    .lookups
                    .get(&lid)
                    .and_then(|l| l.owner)
                    .and_then(|o| self.peer_requests.get_mut(&o))
                {
                    r.inflight = r.inflight.saturating_sub(1);
                }
                continue;
            }
            if self.take_pending(t).hinted {
                self.stats.ledger.hint(HintOutcome::Unanswered);
            }
        }
        self.stalled.retain(|id| *id != lid);
        let Some(done) = self.lookups.remove(&lid) else {
            return;
        };
        #[cfg(test)]
        self.legs_ended.push((done.answered_live(), done.slow()));
        if done.bootstrap {
            let f = done.family;
            let found = !self.families[f].table.is_empty();
            let others_out = self.bootstrap_starting || self.lookups.values().any(|l| l.bootstrap);
            if found || !others_out {
                self.bootstrapped = true;
            }
            // A family's first self-lookup to leave nodes in its table
            // plans its join refresh: every prefix length farther than its
            // closest neighbour, once.
            if self.join_planned.len() <= f {
                self.join_planned.resize(f + 1, false);
            }
            // Only a lookup for the current id plans it: one for an id a
            // BEP 42 change replaced found the old neighbourhood.
            if found && !self.join_planned[f] && done.target == self.ids[0] {
                self.join_planned[f] = true;
                let rng = &mut self.rng;
                let mut targets: Vec<(usize, NodeId)> = self.families[f]
                    .table
                    .join_targets(JOIN_LEVELS, || rng.random())
                    .into_iter()
                    .map(|t| (f, t))
                    .collect();
                // Popped from the end: the farthest level goes first.
                targets.reverse();
                let queue = self.join_refresh.get_or_insert_with(Vec::new);
                targets.append(queue);
                *queue = targets;
            }
        }
        if done.scrape {
            self.finish_scrape(lid, &done);
        } else if let Some(owner) = done.owner {
            let Some(r) = self.peer_requests.get_mut(&owner) else {
                return;
            };
            // A stream sent its peers as they came; they're kept here too
            // only so the ledger counts each distinct one once.
            r.peers.merge(&done.peers);
            r.remaining -= 1;
            if r.remaining == 0 {
                let r = self.peer_requests.remove(&owner).expect("present");
                self.active_get_peers -= 1;
                let why = if r.reply.as_ref().is_some_and(Reply::is_closed) {
                    LedgerEnd::Cancelled
                } else if r.expired {
                    LedgerEnd::Deadline
                } else if r.enough {
                    LedgerEnd::EnoughValues
                } else if r.ledger.capped {
                    LedgerEnd::QueryCap
                } else if !r.peers.is_empty() {
                    LedgerEnd::Values
                } else {
                    LedgerEnd::NoValues
                };
                let entry = ledger::Entry {
                    values: r.peers.len() as u64,
                    ..r.ledger
                };
                self.stats
                    .ledger
                    .end(why, &entry, millis(r.started.elapsed()));
                #[cfg(feature = "testing")]
                self.stats
                    .residences
                    .lock()
                    .expect("residences lock")
                    .push((Instant::now(), millis(r.started.elapsed())));
                let mut peers: Vec<_> = r.peers.iter().copied().collect();
                peers.sort_unstable();
                if let Some(Reply::Stream(stream)) = r.reply {
                    // A cancelled request isn't a completed lookup.
                    if stream.is_closed() {
                        Stats::inc(&self.stats.peer_cancelled);
                        PermitReturn::CancelledActive.release(&self.stats, r.permit);
                    } else {
                        Stats::inc(&self.stats.lookups_completed);
                        let ms = r.started.elapsed().as_millis();
                        self.stats
                            .peer_lookup_millis
                            .fetch_add(u64::try_from(ms).unwrap_or(u64::MAX), Ordering::Relaxed);
                        Stats::inc(&self.stats.peer_lookups_answered);
                        PermitReturn::Completed.release(&self.stats, r.permit);
                    }
                    let end = if r.expired {
                        LookupEnd::Deadline
                    } else {
                        LookupEnd::Complete
                    };
                    stream.finish(end, &self.stats);
                } else if let Some(Reply::Final(reply)) = r.reply {
                    // A cancelled request isn't a completed lookup.
                    if reply.is_closed() {
                        Stats::inc(&self.stats.peer_cancelled);
                        PermitReturn::CancelledActive.release(&self.stats, r.permit);
                    } else {
                        Stats::inc(&self.stats.lookups_completed);
                        let ms = r.started.elapsed().as_millis();
                        self.stats
                            .peer_lookup_millis
                            .fetch_add(u64::try_from(ms).unwrap_or(u64::MAX), Ordering::Relaxed);
                        Stats::inc(&self.stats.peer_lookups_answered);
                        // The slot is free before the caller hears, so a
                        // permit it gets back always finds room.
                        PermitReturn::Completed.release(&self.stats, r.permit);
                        let _ = reply.send(peers);
                    }
                } else {
                    self.harvest_hash(r.hash, Source::Lookup, peers);
                }
            }
        }
    }

    /// Drops queued owned requests whose caller has gone.
    fn drop_cancelled_queued(&mut self) {
        let stats = &self.stats;
        self.get_peers_queue.retain_mut(|(_, reply, permit)| {
            let keep = reply.as_ref().is_none_or(|r| !r.is_closed());
            if !keep {
                QueuedDrop::CallerClosed.count(stats);
                PermitReturn::CancelledQueued.release(stats, permit.take());
            }
            keep
        });
    }

    /// At shutdown: hands back the admission permits queued and running
    /// requests still hold, counted, before the requests themselves go.
    fn release_permits(&mut self) {
        for (_, _, permit) in &mut self.get_peers_queue {
            PermitReturn::Shutdown.release(&self.stats, permit.take());
        }
        for r in self.peer_requests.values_mut() {
            PermitReturn::Shutdown.release(&self.stats, r.permit.take());
        }
    }

    /// At shutdown, once: the ledger ends the requests still running, with
    /// the values their unfinished legs hold so far.
    fn end_ledger_at_shutdown(&mut self) {
        for (owner, r) in &self.peer_requests {
            let mut found = r.peers.clone();
            for l in self.lookups.values().filter(|l| l.owner == Some(*owner)) {
                found.merge(&l.peers);
            }
            let entry = ledger::Entry {
                values: found.len() as u64,
                ..r.ledger
            };
            let residence = millis(r.started.elapsed());
            self.stats
                .ledger
                .end(LedgerEnd::Shutdown, &entry, residence);
        }
        // Nothing holds a slot or waits for one any more.
        let ledger = &self.stats.ledger;
        ledger.slots_occupied.store(0, Ordering::Relaxed);
        ledger.queued.store(0, Ordering::Relaxed);
    }

    /// The start's bootstrap: every family's self-lookup, seeded with
    /// `saved` (kept for re-bootstraps, DHT-06) and the routers.
    fn start_bootstrap(&mut self, sockets: &[SendSocket], saved: Vec<NodeInfo>) {
        let all: Vec<usize> = (0..self.families.len()).collect();
        self.bootstrap_round(sockets, &all, &saved);
        if !saved.is_empty() {
            self.seed_nodes = saved;
        }
    }

    /// A thin family's re-bootstrap (DHT-07): its self-lookup only,
    /// seeded with the saved nodes while its table is empty (DHT-06).
    fn rebootstrap_family(&mut self, sockets: &[SendSocket], f: usize) {
        let saved = if self.families[f].table.is_empty() {
            std::mem::take(&mut self.seed_nodes)
        } else {
            Vec::new()
        };
        self.bootstrap_round(sockets, &[f], &saved);
        if !saved.is_empty() {
            self.seed_nodes = saved;
        }
    }

    /// Self-lookups for `families`, seeded with `saved` and the routers.
    fn bootstrap_round(&mut self, sockets: &[SendSocket], families: &[usize], saved: &[NodeInfo]) {
        let now = Instant::now();
        self.fit_rebootstrap();
        for &f in families {
            let len = self.families[f].table.len();
            let rb = &mut self.rebootstrap[f];
            if std::mem::take(&mut rb.restart) {
                rb.step = 0;
            } else if rb.last.is_some() {
                if len > rb.high_water {
                    rb.step = 0;
                } else {
                    rb.step = rb.step.saturating_add(1);
                }
            }
            rb.high_water = rb.high_water.max(len);
            rb.last = Some(now);
            rb.thin = len < HEALTHY_NODES;
        }
        if self.seed_tids.is_empty() {
            // A new round; one still in flight carries on.
            self.seed_answered = false;
        }
        (self.seed_refused, self.seed_throttled) = (0, 0);
        // Each family gets a self-lookup for the current `ids[0]` below:
        // the one a pending rejoin waits to start, so it isn't started twice
        // (a re-bootstrap in the tick a stale self-lookup expired, rv-768
        // O-1). Both callers start it with no maintenance lookup out, so
        // `MAX_LOOKUPS` can't refuse it.
        debug_assert!(self.maintenance_lookups() + families.len() <= MAX_LOOKUPS);
        for &f in families {
            if let Some(r) = self.rejoin.get_mut(f) {
                *r = false;
            }
        }
        self.bootstrap_starting = true;
        for &f in families {
            let ipv6 = self.families[f].ipv6;
            let known: Vec<NodeInfo> = saved
                .iter()
                .filter(|n| n.addr.is_ipv6() == ipv6)
                .copied()
                .collect();
            let routers: Vec<SocketAddr> = self
                .bootstrap
                .iter()
                .filter(|a| a.is_ipv6() == ipv6)
                .copied()
                .collect();
            let target = self.ids[0];
            self.start_lookup_as(
                sockets, f, target, &known, &routers, None, false, None, true,
            );
        }
        self.bootstrap_starting = false;
        // Every family's self-lookup ended inside the loop, none with
        // nodes: the round is over, so parked requests may start.
        if !self.lookups.values().any(|l| l.bootstrap) {
            self.bootstrapped = true;
        }
        // Every router refused at send, or none resolved.
        self.end_seed_round_if_done();
    }

    /// DHT-07: re-bootstraps each thin family on its own schedule
    /// ([`Rebootstrap`]), and asks for the routers' names again when a
    /// due round has no router to ask or none answered (DHT-06).
    fn rebootstrap_tick(&mut self, sockets: &[SendSocket], now: Instant) {
        self.fit_rebootstrap();
        for f in 0..self.families.len() {
            let len = self.families[f].table.len();
            let ipv6 = self.families[f].ipv6;
            let rb = &mut self.rebootstrap[f];
            if len >= HEALTHY_NODES {
                if rb.thin {
                    // Healthy again: its saved nodes have done their part.
                    self.seed_nodes.retain(|n| n.addr.is_ipv6() != ipv6);
                    rb.healthy_since = Some(now);
                }
                rb.thin = false;
                continue;
            }
            if !rb.thin {
                rb.thin = true;
                let settled = rb
                    .healthy_since
                    .is_none_or(|t| now.duration_since(t) >= self.cfg.tick * MAX_REBOOTSTRAP_TICKS);
                if settled {
                    // Turned thin after a lasting healthy spell: its
                    // schedule starts over.
                    rb.restart = true;
                    rb.step = 0;
                    rb.high_water = len;
                }
                // Else it flapped: it goes on from where it was, and only
                // growth past its high-water mark shortens the wait.
            }
            let due = rb
                .last
                .is_none_or(|t| now.duration_since(t) >= backoff(self.cfg.tick, rb.step));
            // Scrapes run all the time; only the other lookups hold this back.
            if !due || self.lookups.len() != self.active_scrapes {
                continue;
            }
            let no_router = !self.bootstrap.iter().any(|a| a.is_ipv6() == ipv6);
            let unanswered = self.seed_tids.is_empty() && !self.seed_answered;
            if no_router || unanswered {
                self.want_resolve(now);
            }
            self.rebootstrap_family(sockets, f);
        }
    }

    /// One schedule per family, also for a family a test adds after
    /// construction.
    fn fit_rebootstrap(&mut self) {
        let n = self.families.len();
        if self.rebootstrap.len() < n {
            self.rebootstrap.resize(n, Rebootstrap::default());
        }
    }

    /// Whether the routers' names can be looked up again: some entry is a
    /// name, and no guard forbids lookups (X-vpn-bind).
    fn resolvable(&self) -> bool {
        self.cfg.guard.is_none()
            && self
                .cfg
                .bootstrap
                .iter()
                .any(|h| h.parse::<SocketAddr>().is_err())
    }

    /// Asks for a lookup of the routers' names, if one may start now.
    fn want_resolve(&mut self, now: Instant) {
        if !self.resolvable() || self.resolve.running || self.resolve.next.is_some_and(|t| now < t)
        {
            return;
        }
        self.resolve.wanted = true;
        self.resolve.running = true;
        self.resolve.next = Some(now + backoff(self.cfg.tick, self.resolve.step));
        self.resolve.step = self.resolve.step.saturating_add(1);
    }

    /// The run loop takes the request for a name lookup.
    fn take_resolve(&mut self) -> bool {
        std::mem::take(&mut self.resolve.wanted)
    }

    /// A name lookup's answer. A new router list replaces the old, re-arms
    /// `dht.bootstrap_unreachable` and makes every thin family's round due;
    /// an empty answer keeps the old list.
    fn on_resolved(&mut self, found: Vec<SocketAddr>) {
        self.resolve.running = false;
        let found: Vec<SocketAddr> = found
            .into_iter()
            .map(lodestar_network_policy::normalize)
            .collect();
        if found.is_empty() {
            return;
        }
        // As sets, per family: DNS answers come in any order, and a name
        // past its timeout leaves its addresses out.
        let set = |list: &[SocketAddr], ipv6: bool| {
            let mut v: Vec<SocketAddr> = list
                .iter()
                .filter(|a| a.is_ipv6() == ipv6)
                .copied()
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let mut changed = false;
        let mut routers = Vec::new();
        for f in 0..self.families.len() {
            let ipv6 = self.families[f].ipv6;
            let (old, new) = (set(&self.bootstrap, ipv6), set(&found, ipv6));
            // New routers for the family: more, or other, than it had.
            if !new.is_empty() && new.iter().any(|a| !old.contains(a)) {
                changed = true;
                // A family that had no router asks its new ones at once;
                // one that had some keeps its schedule (DNS rotating its
                // answers mustn't add rounds).
                if let Some(rb) = self.rebootstrap.get_mut(f)
                    && rb.thin
                    && old.is_empty()
                {
                    rb.last = None;
                }
                routers.extend(new);
            } else {
                // Nothing new, or nothing at all (timed out): keep its own.
                routers.extend(old);
            }
        }
        if changed {
            self.bootstrap = routers;
            self.seed_warned = false;
        }
    }

    /// Warns once when a round ends with no bootstrap router answering.
    fn end_seed_round_if_done(&mut self) {
        // A healthy family has joined: a silent round of another family
        // (IPv6 that doesn't reach the DHT) isn't an unreachable bootstrap.
        let joined = self.families.iter().any(|f| f.table.len() >= HEALTHY_NODES);
        if self.cfg.bootstrap.is_empty()
            || !self.seed_tids.is_empty()
            || self.seed_answered
            || self.seed_warned
            || joined
        {
            return;
        }
        self.seed_warned = true;
        lodestar_log::log_event!(
            crate::log_events::BOOTSTRAP_UNREACHABLE,
            configured = self.cfg.bootstrap.len(),
            resolved = self.bootstrap.len(),
            refused = self.seed_refused,
            throttled = self.seed_throttled
        );
    }

    /// CR-SOFT-TIMEOUT: marks owned peer lookups' queries unanswered for
    /// `soft_timeout_after` ([`super::SOFT_TIMEOUT`] unless a screen sets
    /// it; never more than `query_timeout`) as soft. A soft query keeps its
    /// lane and stays pending, so a leg never has more than `ALPHA` out, but
    /// it gives its place among the K closest up: the next candidate is
    /// asked once a lane frees, and the leg can end once K others have
    /// answered ([`Lookup::is_done`]). A late answer still settles it once.
    /// Returns the lookups to drive, whose end may now have come. Nothing
    /// with the switch off.
    fn soft_expire(&mut self, now: Instant) -> Vec<u32> {
        let mut touched = Vec::new();
        if !self.cfg.soft_timeout {
            return touched;
        }
        let soft = self.cfg.soft_timeout_after.min(self.cfg.query_timeout);
        let timeout = self.cfg.query_timeout;
        let mut due: Vec<(u64, u32, NodeId)> = self
            .pending
            .iter()
            .filter(|(tid, p)| !p.hinted && !self.soft_tids.contains(tid))
            .filter(|(_, p)| {
                let waited = now.duration_since(p.sent);
                waited >= soft && waited < timeout
            })
            .filter_map(|(tid, p)| match (p.purpose, p.id) {
                (Purpose::Lookup(lid), Some(id)) => Some((*tid, lid, id)),
                _ => None,
            })
            .collect();
        // In tid order, so a run repeats whatever the map's order.
        due.sort_unstable_by_key(|(tid, _, _)| *tid);
        for (tid, lid, id) in due {
            let Some(l) = self.lookups.get_mut(&lid) else {
                continue;
            };
            if l.owner.is_none() || l.scrape || !l.soft_expire(&id) {
                continue;
            }
            self.soft_tids.insert(tid);
            Stats::inc(&self.stats.soft_timeouts);
            if !touched.contains(&lid) {
                touched.push(lid);
            }
        }
        touched
    }

    fn maintain(&mut self, sockets: &[SendSocket]) {
        let now_i = Instant::now();
        let now = self.now_secs();
        self.proof
            .tick(now_i, &self.ids, &self.stats, &mut self.sampler);

        // Timeouts.
        let timeout = self.cfg.query_timeout;
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| now_i.duration_since(p.sent) >= timeout)
            .map(|(tid, _)| *tid)
            .collect();
        let mut touched = Vec::new();
        for tid in expired {
            let p = self.take_pending(tid);
            Stats::inc(&self.stats.timeouts);
            if p.hinted {
                self.stats.ledger.hint(HintOutcome::Unanswered);
            }
            if let Some(id) = p.id {
                self.families[p.family].table.failed(&id, p.to, now);
            }
            if let Purpose::Sample = p.purpose {
                Stats::inc(&self.stats.sample_failures);
                self.sampler.fail(p.to, tid, SAMPLE_TIMEOUT_BACKOFF, now_i);
            }
            if let Purpose::Lookup(lid) = p.purpose
                && let Some(l) = self.lookups.get_mut(&lid)
            {
                match p.id {
                    Some(id) => l.on_failure(&id),
                    None => l.extra_in_flight = l.extra_in_flight.saturating_sub(1),
                }
                touched.push(lid);
            }
        }
        for lid in touched {
            self.drive_lookup(sockets, lid);
        }
        // CR-SOFT-TIMEOUT: after the timeouts and their drives.
        for lid in self.soft_expire(now_i) {
            self.drive_lookup(sockets, lid);
        }

        self.tokens.maybe_rotate(now_i, &mut self.rng);
        if let Some(h) = &mut self.hints {
            let expired = h.prune(now_i);
            self.stats
                .hints_expired
                .fetch_add(expired, Ordering::Relaxed);
            self.stats
                .hints_held
                .store(h.held() as u64, Ordering::Relaxed);
            self.stats
                .hint_guard_entries
                .store(h.guard_len() as u64, Ordering::Relaxed);
        }

        for f in 0..self.families.len() {
            // Refresh stale buckets.
            let targets = {
                let rng = &mut self.rng;
                self.families[f].table.refresh_targets(now, || rng.random())
            };
            for target in targets.into_iter().take(2) {
                if self.maintenance_lookups() >= MAX_LOOKUPS {
                    // Refused: the bucket stays due for the next tick.
                    break;
                }
                // DHT-08: stamped whatever the lookup finds, so a bucket
                // with no live node is refreshed once per interval, not
                // on every tick.
                self.families[f].table.refreshed(&target, now);
                self.start_lookup(sockets, f, target, &[], &[], None);
            }
            // Ping questionable nodes.
            let to_ping: Vec<NodeInfo> = self.families[f]
                .table
                .questionable(now)
                .into_iter()
                .take(PINGS_PER_TICK)
                .collect();
            for n in to_ping {
                let already = self.pending_addrs.contains_key(&n.addr);
                if !already {
                    self.query(sockets, f, n.addr, Some(n.id), Method::Ping, Purpose::Ping);
                }
            }
        }

        self.peer_store.expire(now_i);
        self.sampler.prune(now_i);
        self.stats
            .sample_inflight
            .store(self.sampler.inflight() as u64, Ordering::Relaxed);
        self.stats
            .sample_cooling
            .store(self.sampler.cooling() as u64, Ordering::Relaxed);
        for (gauge, n) in self
            .stats
            .sample_cooling_reason
            .iter()
            .zip(self.sampler.cooling_by_reason())
        {
            gauge.store(n as u64, Ordering::Relaxed);
        }
        let sampling = self.cfg.harvest.sample && !self.paused && self.proof.may_sample(now_i);
        self.stats.sample_full_seconds.store(
            self.sampler.full_time(now_i, sampling).as_secs(),
            Ordering::Relaxed,
        );
        self.stats
            .sample_spill_slots
            .store(self.sampler.spill_used() as u64, Ordering::Relaxed);
        self.stats
            .sample_known
            .store(self.sampler.known() as u64, Ordering::Relaxed);
        self.stats
            .sample_struck
            .store(self.sampler.struck() as u64, Ordering::Relaxed);
        for (counter, n) in self
            .stats
            .sample_streak_events
            .iter()
            .zip(self.sampler.streak_events())
        {
            counter.store(n, Ordering::Relaxed);
        }
        if now_i.duration_since(self.last_summary.0) >= crate::log_events::SUMMARY_EVERY {
            self.summarize(now_i);
        }
        // A batch held back on a full channel goes once there's room.
        for r in self.peer_requests.values_mut() {
            if let Some(Reply::Stream(stream)) = &mut r.reply {
                stream.flush(&self.stats);
                if stream.first_sent() {
                    first_batch(&self.stats, r.started);
                }
            }
        }
        self.start_queued(sockets, now_i);
        // After the requests: in the turn that releases parked ones, they
        // have first claim on the query budget.
        self.rejoin_tick(sockets);
        self.join_refresh_tick(sockets);
        self.drop_cancelled_queued();
        self.scrape_tick(sockets, now_i);
        if self.cfg.harvest.sample && self.may_start() {
            self.sample_tick(sockets, now_i);
        }

        self.rebootstrap_tick(sockets, now_i);

        if self.cfg.state_path.is_some()
            && self.proof.may_save_state()
            && now_i.duration_since(self.last_save) >= self.cfg.save_every
        {
            self.last_save = now_i;
            let _ = self.save();
        }

        self.stats
            .peer_active
            .store(self.active_get_peers as u64, Ordering::Relaxed);
        self.stats
            .peer_queued
            .store(self.get_peers_queue.len() as u64, Ordering::Relaxed);
        self.publish_slots();
        self.stats
            .lookup_scheduled
            .store(self.stalled.len() as u64, Ordering::Relaxed);
        self.stats
            .sample_frontier
            .store(self.sampler.frontier_len() as u64, Ordering::Relaxed);
        self.stats
            .sample_suppression_seconds
            .store(self.proof.suppression_seconds(now_i), Ordering::Relaxed);
        self.publish_routing(now);
        self.stats
            .outstanding
            .store(self.pending.len() as u64, Ordering::Relaxed);
    }

    /// The ledger's slot gauges: running requests (occupied slots) and,
    /// apart, queued ones.
    fn publish_slots(&self) {
        let ledger = &self.stats.ledger;
        ledger
            .slots_occupied
            .store(self.active_get_peers as u64, Ordering::Relaxed);
        ledger
            .queued
            .store(self.get_peers_queue.len() as u64, Ordering::Relaxed);
    }

    /// The routing-table gauges at `now` (secs since the actor's epoch):
    /// the size, and the good nodes among it. One pass over the main
    /// buckets per family, allocating nothing.
    fn publish_routing(&self, now: u64) {
        let (mut nodes, mut good) = (0, 0);
        for f in &self.families {
            nodes += f.table.len();
            good += f.table.good(now);
        }
        self.stats
            .routing_nodes
            .store(nodes as u64, Ordering::Relaxed);
        self.stats
            .routing_good_nodes
            .store(good as u64, Ordering::Relaxed);
    }

    /// One tick of BEP 33 scraping: resume lookups that ran short of
    /// queries, answer the ones past their deadline with what they have,
    /// and start queued scrapes as the budget allows.
    fn scrape_tick(&mut self, sockets: &[SendSocket], now_i: Instant) {
        let ids: Vec<_> = self.lookups.keys().copied().collect();
        for lid in ids {
            self.finish_if_due(lid, now_i);
        }
        for lid in std::mem::take(&mut self.stalled) {
            self.drive_lookup(sockets, lid);
        }
        while self.may_start() && self.active_scrapes < MAX_SCRAPES {
            // A caller that stopped waiting doesn't cost a lookup.
            while self
                .scrape_queue
                .front()
                .is_some_and(|(_, reply)| reply.is_closed())
            {
                self.scrape_queue.pop_front();
            }
            if self.scrape_queue.is_empty() || !self.scrape_rate.try_take(now_i) {
                break;
            }
            let (hash, reply) = self.scrape_queue.pop_front().expect("checked above");
            self.start_scrape(sockets, hash, reply);
        }
    }

    /// One tick of BEP 51 traversal: send this tick's share of
    /// sample_infohashes queries to nodes that are due, refilling the
    /// frontier from the routing tables and exploring a random region of
    /// the keyspace when it runs low.
    fn sample_tick(&mut self, sockets: &[SendSocket], now_i: Instant) {
        // A fixture's delay, or an on-run's short start hold (CR-0w).
        if !self.proof.may_sample(now_i) {
            return;
        }
        if self.sampler.saturated() {
            Stats::inc(&self.stats.sample_deferred);
            return;
        }
        if self.sampler.frontier_len() < LOW_FRONTIER {
            for f in 0..self.families.len() {
                let entries: Vec<NodeInfo> =
                    self.families[f].table.entries().map(|e| e.info).collect();
                for n in entries {
                    if endpoint_allowed(&self.cfg, n.addr) {
                        self.sampler.offer(n, now_i);
                    }
                }
                let target = self.routing_target(f, TargetKind::Explore);
                // `start_lookup` with no seeds, flagged before its first
                // drive: CR-1b moves the explore cursor on its first send.
                if self.maintenance_lookups() < MAX_LOOKUPS {
                    let lid = self.insert_lookup(f, target, &[], None, false, None);
                    if let Some(l) = self.lookups.get_mut(&lid) {
                        l.explore = true;
                        l.prefix_pending = self.prefixes.is_some();
                    }
                    self.drive_lookup(sockets, lid);
                }
            }
        }
        let qps = f64::from(self.cfg.intensity.queries_per_sec());
        let share = if self.lookups_busy() {
            SAMPLE_SHARE_BUSY
        } else {
            SAMPLE_SHARE
        };
        let budget = ((qps * self.cfg.tick.as_secs_f64() * share).ceil() as usize).max(1);
        let cap = self.cfg.intensity.max_outstanding();
        for _ in 0..budget {
            // Leave a fifth of the outstanding cap for maintenance.
            if self.pending.len() * 5 >= cap * 4 {
                break;
            }
            let Some(n) = self.sampler.next(now_i) else {
                break;
            };
            let Some(f) = self
                .families
                .iter()
                .position(|f| f.ipv6 == n.addr.is_ipv6())
            else {
                continue;
            };
            let method = Method::SampleInfohashes {
                target: self.routing_target(f, TargetKind::Sample),
                want: Want::default(),
            };
            match self.try_query(sockets, f, n.addr, Some(n.id), method, Purpose::Sample) {
                Sent::Yes => {
                    Stats::inc(&self.stats.samples_sent);
                    self.advance_prefix(f, TargetKind::Sample);
                }
                Sent::Throttled => {
                    self.sampler.offer(n, now_i);
                    break;
                }
                Sent::Failed => {}
            }
        }
    }

    /// A random routing target for `family`: uniform with
    /// `dht.target_prefixes` off (the same single draw as before CR-1b), or
    /// the family's next prefix for `kind` with a random suffix.
    fn routing_target(&mut self, family: usize, kind: TargetKind) -> NodeId {
        match &self.prefixes {
            None => NodeId(self.rng.random()),
            Some(p) => p.target(family, kind, self.rng.random()),
        }
    }

    /// CR-1b: the query carrying `kind`'s target went out, so `family`'s
    /// cursor moves on. Nothing with the switch off.
    fn advance_prefix(&mut self, family: usize, kind: TargetKind) {
        let Some(p) = &mut self.prefixes else {
            return;
        };
        Stats::inc(&self.stats.target_prefix_queries[kind as usize]);
        if p.advance(family, kind) {
            Stats::inc(&self.stats.target_prefix_cycles);
        }
    }

    fn state(&self) -> State {
        let now = self.now_secs();
        // A family that heard no answer this run (offline, or stopped before
        // its bootstrap) keeps the saved nodes of its family
        // (X-stop-source-timeout). One that did saves its own table, even if
        // that table has since emptied.
        let nodes = self
            .families
            .iter()
            .zip(&self.heard)
            .flat_map(|(f, &heard)| -> Vec<NodeInfo> {
                if heard {
                    f.table
                        .entries()
                        .filter(|e| e.status(now) != Status::Bad && e.last_response.is_some())
                        .map(|e| e.info)
                        .collect()
                } else {
                    self.saved_nodes
                        .iter()
                        .filter(|n| lodestar_network_policy::normalize(n.addr).is_ipv6() == f.ipv6)
                        .copied()
                        .collect()
                }
            })
            .collect();
        State {
            ids: self.ids.clone(),
            external_ip: self.external.current,
            nodes,
            iface: self
                .cfg
                .guard
                .as_deref()
                .map(|g| crate::state::Binding::of(g.interface())),
        }
    }

    fn save(&self) -> Result<(), StateError> {
        let Some(path) = &self.cfg.state_path else {
            return Ok(());
        };
        self.state().save(path)
    }

    /// At shutdown, after the event loop: the restart proof's commit
    /// (S8–S11, which saves `dht-state.bin` itself), or today's save.
    fn finish(&mut self) -> Result<(), StateError> {
        if let Some(path) = self.cfg.state_path.clone() {
            let state = self.state();
            if let Some(result) = self
                .proof
                .commit(&mut self.sampler, &state, &path, &self.stats)
            {
                // A failure is counted and logged, and leaves the marker
                // dirty: the next start restores nothing. It isn't a node error.
                let _ = result;
                return Ok(());
            }
            // An on-run that never got the lock leaves `dht-state.bin`
            // to the run that holds it (§6.7).
            if !self.proof.may_save_state() {
                return Ok(());
            }
        }
        self.save()
    }
}

/// CR-1a-S: a session's first batch went out, `started` after its request began.
fn first_batch(stats: &Stats, started: Instant) {
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    stats
        .peer_stream_first_batch_millis
        .fetch_add(ms, Ordering::Relaxed);
    Stats::inc(&stats.peer_stream_first_batches);
}

/// A harvest source as a label.
fn source_label(s: Source) -> &'static str {
    match s {
        Source::Sample => "sample",
        Source::GetPeers => "get_peers",
        Source::Announce => "announce",
        Source::Lookup => "lookup",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use rand::SeedableRng;

    /// The port for test nodes nothing listens on. Below 1024, so it is
    /// outside every OS's ephemeral range (Linux 32768–60999, Windows and
    /// macOS 49152–65535, FreeBSD 10000–65535; none start below 1024 by
    /// default), and no test binds a fixed port. A routing-table entry
    /// at a port like 65530 could be handed to another test's `:0` socket,
    /// which then hears this actor's queries (the #476 flakes).
    pub(super) const UNBOUND: u16 = 9;

    /// Held by each test whose rounds can write `dht.bootstrap_unreachable`
    /// alongside [`every_refused_or_silent_router_warns_once_per_outage`],
    /// which counts that process-wide event exactly.
    pub(super) static ROUTER_WARNING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A loopback address on a port no test socket can be bound to: see
    /// [`UNBOUND`]. Use it, not a high fixed port, for any node an actor
    /// under test may send to.
    pub(super) fn unbound(ipv6: bool, port: u16) -> SocketAddr {
        assert!((1..1024).contains(&port), "port {port} could be ephemeral");
        if ipv6 {
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))
        } else {
            SocketAddr::from(([127, 0, 0, 1], port))
        }
    }

    /// The target of `datagram` if it is a `sample_infohashes` query that
    /// `src`, the actor under test at `actor`, sent. The one filter for
    /// every test that counts or reads samples on its own listening
    /// sockets: those are ephemeral, and another test's actor may still
    /// send to one (a node it learnt from a reply, say), so only the
    /// actor's own queries count.
    pub(super) fn sample_from(
        datagram: &[u8],
        src: SocketAddr,
        actor: SocketAddr,
    ) -> Option<[u8; 20]> {
        if src != actor {
            return None;
        }
        match crate::krpc::parse(datagram).ok()?.body {
            Body::Query(q) => match q.method {
                Method::SampleInfohashes { target, .. } => Some(target.0),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn fixture() -> (Actor, Vec<SendSocket>) {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let addr = socket.local_addr().unwrap();
        let cfg = Config {
            bind: vec![addr],
            bootstrap: vec![],
            allow_private: true,
            sample_start_delay: Some(Duration::ZERO),
            ..Default::default()
        };
        let actor = Actor::new(
            cfg,
            Arc::new(Stats::default()),
            vec![addr],
            None,
            vec![],
            None,
            Instant::now(),
            StdRng::seed_from_u64(3),
        );
        (actor, vec![SendSocket::Udp(socket)])
    }

    fn candidate(addr: SocketAddr) -> NodeInfo {
        NodeInfo {
            id: NodeId([42; 20]),
            addr,
        }
    }

    fn reply(a: &mut Actor, sockets: &[SendSocket], tid: u64, peers: Vec<SocketAddr>) {
        let pending = &a.pending[&tid];
        let (family, addr, id) = (pending.family, pending.to, pending.id.unwrap());
        deliver_reply(a, sockets, tid, family, addr, id, peers);
    }

    pub(super) fn deliver_reply(
        a: &mut Actor,
        sockets: &[SendSocket],
        tid: u64,
        family: usize,
        addr: SocketAddr,
        id: NodeId,
        peers: Vec<SocketAddr>,
    ) {
        let bytes = tid.to_be_bytes();
        let response = Response {
            id,
            values: peers,
            ..Default::default()
        };
        let msg = Message {
            transaction_id: &bytes,
            version: None,
            ip: None,
            read_only: false,
            body: Body::Response(response.clone()),
        };
        a.on_response(sockets, family, &msg, Some(&response), addr);
    }

    fn assert_peer_ownership_drained(a: &Actor) {
        assert!(a.pending.is_empty());
        assert!(a.pending_addrs.is_empty());
        assert!(a.lookups.is_empty());
        assert!(a.stalled.is_empty());
        assert!(a.peer_requests.is_empty());
        assert_eq!(a.active_get_peers, 0);
    }

    /// The routing-table gauges follow the table on each maintenance tick:
    /// inserts raise both, a node gone bad or silent for 15 minutes stays
    /// in `routing_nodes` but leaves `routing_good_nodes` until it answers
    /// again, and removing every node takes both back to 0
    /// (X-routing-table-metric).
    #[test]
    fn routing_gauges_follow_the_table_on_each_tick() {
        let (mut a, sockets) = fixture();
        let gauges = |a: &Actor| {
            let s = a.stats.snapshot();
            (s.routing_nodes, s.routing_good_nodes)
        };
        a.maintain(&sockets);
        assert_eq!(gauges(&a), (0, 0), "an empty table");

        let now = a.now_secs();
        let nodes: Vec<NodeInfo> = (1..=3u8)
            .map(|i| NodeInfo {
                id: NodeId([0x80 >> i; 20]),
                addr: SocketAddr::from(([127, 0, 0, 1 + i], UNBOUND)),
            })
            .collect();
        for n in &nodes {
            assert_eq!(
                a.families[0].table.insert(*n, Contact::Response, now),
                Inserted::Added
            );
        }
        assert_eq!(gauges(&a), (0, 0), "published on the tick, not on insert");
        a.maintain(&sockets);
        assert_eq!(gauges(&a), (3, 3));

        for _ in 0..crate::routing::MAX_FAILURES {
            a.families[0].table.failed(&nodes[0].id, nodes[0].addr, now);
        }
        a.maintain(&sockets);
        assert_eq!(gauges(&a), (3, 2), "bad keeps its slot, but isn't good");

        // A controlled clock: 15 minutes with no reply, then one answers.
        a.publish_routing(now + crate::routing::GOOD_FOR_SECS);
        assert_eq!(gauges(&a), (3, 0), "silent for the good window");
        assert_eq!(
            a.families[0].table.insert(
                nodes[2],
                Contact::Response,
                now + crate::routing::GOOD_FOR_SECS
            ),
            Inserted::Updated
        );
        a.publish_routing(now + crate::routing::GOOD_FOR_SECS);
        assert_eq!(gauges(&a), (3, 1), "a reply brings it back");

        a.families[0].table.remove(&nodes[1].id);
        a.maintain(&sockets);
        assert_eq!(gauges(&a), (2, 1));

        for n in &nodes {
            a.families[0].table.remove(&n.id);
        }
        a.maintain(&sockets);
        assert_eq!(gauges(&a), (0, 0), "the table emptied");
    }

    #[test]
    fn cancelled_same_hash_retry_ignores_the_old_wire_response() {
        let (mut a, sockets) = fixture();
        let remote: SocketAddr = unbound(false, UNBOUND);
        a.families[0]
            .table
            .insert(candidate(remote), Contact::Response, 0);
        let hash = InfoHash([9; 20]);
        let (tx, rx) = oneshot::channel();
        a.start_peer_request(&sockets, hash, Some(tx.into()), None);
        let old_tid = *a.pending.keys().next().unwrap();
        drop(rx);
        a.scrape_tick(&sockets, Instant::now());
        assert_peer_ownership_drained(&a);
        let (tx, mut rx) = oneshot::channel();
        a.start_peer_request(&sockets, hash, Some(tx.into()), None);
        let new_tid = *a.pending.keys().next().unwrap();
        assert_ne!(old_tid, new_tid);
        deliver_reply(
            &mut a,
            &sockets,
            old_tid,
            0,
            remote,
            candidate(remote).id,
            vec![remote],
        );
        assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        assert!(a.pending.contains_key(&new_tid));
        reply(&mut a, &sockets, new_tid, vec![]);
        assert_eq!(rx.try_recv().unwrap(), Vec::<SocketAddr>::new());
        assert_peer_ownership_drained(&a);
        assert_eq!(a.stats.snapshot().peer_cancelled, 1);
        assert_eq!(
            a.stats.snapshot().lookups_completed,
            1,
            "the cancelled request isn't a completed lookup"
        );
    }

    #[test]
    fn dual_stack_completion_and_deadline_drain_both_family_orders() {
        for v6_first in [false, true] {
            let (mut a, mut sockets) = fixture();
            // Skipped where the host has no IPv6.
            let Ok(v6) = std::net::UdpSocket::bind("[::1]:0") else {
                return;
            };
            v6.set_nonblocking(true).unwrap();
            sockets.push(SendSocket::Udp(v6));
            a.families.push(Family {
                table: RoutingTable::new(a.ids[0], true),
                ipv6: true,
            });
            if v6_first {
                a.families.swap(0, 1);
                sockets.swap(0, 1);
            }
            for family in &mut a.families {
                let addr = unbound(family.ipv6, UNBOUND);
                family.table.insert(candidate(addr), Contact::Response, 0);
            }
            let peer: SocketAddr = unbound(false, 60);
            let (tx, mut rx) = oneshot::channel();
            a.start_peer_request(&sockets, InfoHash([10; 20]), Some(tx.into()), None);
            let tids: Vec<_> = a.pending.keys().copied().collect();
            assert_eq!(tids.len(), 2);
            reply(&mut a, &sockets, tids[0], vec![peer]);
            assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty));
            assert_eq!(a.active_get_peers, 1);
            reply(&mut a, &sockets, tids[1], vec![peer]);
            assert_eq!(
                rx.try_recv().unwrap(),
                vec![peer],
                "deduplicated across legs"
            );
            assert_peer_ownership_drained(&a);
            assert_eq!(a.stats.snapshot().lookups_completed, 1);

            let (tx, mut rx) = oneshot::channel();
            a.start_peer_request(&sockets, InfoHash([11; 20]), Some(tx.into()), None);
            assert_eq!(a.pending.len(), 2);
            for request in a.peer_requests.values_mut() {
                request.started -= LOOKUP_DEADLINE;
            }
            a.scrape_tick(&sockets, Instant::now());
            assert!(rx.try_recv().unwrap().is_empty());
            assert_peer_ownership_drained(&a);
            a.scrape_tick(&sockets, Instant::now());
            assert_eq!(
                a.stats.snapshot().lookups_completed,
                2,
                "one terminal result per request"
            );
        }
    }

    fn returns(a: &Actor, why: PermitReturn) -> u64 {
        a.stats.snapshot().peer_permit_returns[why as usize]
    }

    #[test]
    fn admission_permits_return_once_at_every_boundary() {
        use tokio::sync::Semaphore;
        let (mut a, sockets) = fixture();
        let remote: SocketAddr = unbound(false, UNBOUND);
        a.families[0]
            .table
            .insert(candidate(remote), Contact::Response, 0);
        let sem = Arc::new(Semaphore::new(super::super::PEER_REQUEST_CAPACITY));
        let mut granted = 0u64;
        let mut permit = || {
            granted += 1;
            Some(sem.clone().try_acquire_owned().unwrap())
        };
        let admit = |a: &mut Actor, p| {
            let (tx, mut rx) = oneshot::channel();
            a.on_command(Command::RequestPeers(InfoHash([5; 20]), tx, p));
            rx.try_recv().unwrap()
        };

        // Refused at admission, each precedence: caller closed, paused,
        // capacity. The permit comes back just after the refusal is sent.
        let (tx, rx) = oneshot::channel();
        drop(rx);
        a.on_command(Command::RequestPeers(InfoHash([5; 20]), tx, permit()));
        a.on_command(Command::SetPaused(true));
        assert!(admit(&mut a, permit()).is_none());
        a.on_command(Command::SetPaused(false));
        let unpermitted: Vec<_> = (0..MAX_GET_PEERS)
            .map(|_| admit(&mut a, None).unwrap())
            .collect();
        assert!(admit(&mut a, permit()).is_none());
        drop(unpermitted);
        a.drop_cancelled_queued();
        assert_eq!(returns(&a, PermitReturn::Refused), 3);
        assert!(a.get_peers_queue.is_empty());

        // Queued: the caller goes, then the pause drops the rest.
        drop(admit(&mut a, permit()).unwrap());
        let kept = admit(&mut a, permit()).unwrap();
        assert_eq!(returns(&a, PermitReturn::CancelledQueued), 1);
        a.on_command(Command::SetPaused(true));
        assert_eq!(returns(&a, PermitReturn::Paused), 1);
        drop(kept);
        a.on_command(Command::SetPaused(false));

        // Running: cancelled, completed, and cancelled before it started.
        let (tx, rx) = oneshot::channel();
        a.start_peer_request(&sockets, InfoHash([6; 20]), Some(tx.into()), permit());
        drop(rx);
        a.scrape_tick(&sockets, Instant::now());
        assert_eq!(returns(&a, PermitReturn::CancelledActive), 1);
        assert_peer_ownership_drained(&a);
        let (tx, mut rx) = oneshot::channel();
        a.start_peer_request(&sockets, InfoHash([7; 20]), Some(tx.into()), permit());
        assert_eq!(sem.available_permits(), MAX_GET_PEERS - 1);
        let tid = *a.pending.keys().next().unwrap();
        reply(&mut a, &sockets, tid, vec![]);
        assert!(rx.try_recv().unwrap().is_empty());
        assert_eq!(returns(&a, PermitReturn::Completed), 1);
        let (tx, rx) = oneshot::channel();
        drop(rx);
        a.start_peer_request(&sockets, InfoHash([8; 20]), Some(tx.into()), permit());
        assert_eq!(returns(&a, PermitReturn::CancelledQueued), 2);
        assert_peer_ownership_drained(&a);

        // Shutdown: one queued, one running.
        let _queued = admit(&mut a, permit()).unwrap();
        let (tx, _running) = oneshot::channel();
        a.start_peer_request(&sockets, InfoHash([9; 20]), Some(tx.into()), permit());
        assert_eq!(sem.available_permits(), MAX_GET_PEERS - 2);
        a.release_permits();
        assert_eq!(returns(&a, PermitReturn::Shutdown), 2);

        // A handoff that never reaches the actor returns it too.
        let (commands, closed) = mpsc::channel(1);
        drop(closed);
        let handle = super::super::NodeHandle {
            stats: a.stats.clone(),
            commands,
        };
        let (tx, _rx) = oneshot::channel();
        assert!(!handle.request_peers_with(InfoHash([1; 20]), tx, permit()));
        assert_eq!(returns(&a, PermitReturn::HandoffFailed), 1);

        // Every grant came back exactly once.
        assert_eq!(sem.available_permits(), MAX_GET_PEERS);
        let total: u64 = a.stats.snapshot().peer_permit_returns.iter().sum();
        assert_eq!(total, granted);
        // An acknowledgment fails only if the caller goes between the
        // actor's closed check and its send, which a single thread can't
        // arrange; the path is the two lines above `peer_ack_failed`.
        assert_eq!(returns(&a, PermitReturn::AckFailed), 0);
    }

    #[test]
    fn a_dual_stack_request_holds_one_permit_until_its_last_leg() {
        use std::io::Write;
        use tokio::sync::Semaphore;
        for v6_first in [false, true] {
            let (mut a, mut sockets) = fixture();
            // Skipped where the host has no IPv6; say so in the test log.
            let Ok(v6) = std::net::UdpSocket::bind("[::1]:0") else {
                // Straight to stderr: libtest captures `eprintln!` from
                // passing tests, and the CI log should show the skip.
                let _ = writeln!(
                    std::io::stderr(),
                    "a_dual_stack_request_holds_one_permit_until_its_last_leg: skipped, no IPv6 loopback"
                );
                return;
            };
            v6.set_nonblocking(true).unwrap();
            sockets.push(SendSocket::Udp(v6));
            a.families.push(Family {
                table: RoutingTable::new(a.ids[0], true),
                ipv6: true,
            });
            if v6_first {
                a.families.swap(0, 1);
                sockets.swap(0, 1);
            }
            for family in &mut a.families {
                let addr = unbound(family.ipv6, UNBOUND);
                family.table.insert(candidate(addr), Contact::Response, 0);
            }
            let sem = Arc::new(Semaphore::new(1));
            let (tx, mut rx) = oneshot::channel();
            let permit = sem.clone().try_acquire_owned().unwrap();
            a.start_peer_request(&sockets, InfoHash([10; 20]), Some(tx.into()), Some(permit));
            let tids: Vec<_> = a.pending.keys().copied().collect();
            assert_eq!(tids.len(), 2, "both families accepted");
            reply(&mut a, &sockets, tids[0], vec![]);
            assert_eq!(sem.available_permits(), 0, "one leg left: still held");
            reply(&mut a, &sockets, tids[1], vec![]);
            assert!(rx.try_recv().unwrap().is_empty());
            assert_eq!(sem.available_permits(), 1);
            assert_eq!(returns(&a, PermitReturn::Completed), 1);

            // Cancelled with both legs out: still one return.
            let (tx, rx) = oneshot::channel();
            let permit = sem.clone().try_acquire_owned().unwrap();
            a.start_peer_request(&sockets, InfoHash([11; 20]), Some(tx.into()), Some(permit));
            drop(rx);
            a.scrape_tick(&sockets, Instant::now());
            assert_peer_ownership_drained(&a);
            assert_eq!(sem.available_permits(), 1);
            assert_eq!(returns(&a, PermitReturn::CancelledActive), 1);
            let total: u64 = a.stats.snapshot().peer_permit_returns.iter().sum();
            assert_eq!(total, 2);
            let _ = writeln!(
                std::io::stderr(),
                "a_dual_stack_request_holds_one_permit_until_its_last_leg: v6_first={v6_first}, both legs ran"
            );
        }
    }

    #[test]
    fn abandoned_admission_and_pause_leave_no_queued_ownership() {
        let (mut a, sockets) = fixture();
        let (tx, rx) = oneshot::channel();
        drop(rx);
        a.on_command(Command::RequestPeers(InfoHash([12; 20]), tx, None));
        assert!(a.get_peers_queue.is_empty());
        assert_eq!(a.stats.snapshot().peer_admitted, 0);
        let (tx, mut rx) = oneshot::channel();
        a.on_command(Command::RequestPeers(InfoHash([12; 20]), tx, None));
        let mut done = rx.try_recv().unwrap().unwrap();
        assert_eq!(a.get_peers_queue.len(), 1);
        a.on_command(Command::SetPaused(true));
        // Dropped, not answered: the pool sees a cancel, not an attempt.
        assert_eq!(done.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert!(a.get_peers_queue.is_empty());
        a.maintain(&sockets);
        assert_peer_ownership_drained(&a);
        assert_eq!(a.stats.snapshot().lookups_completed, 0);
        assert_eq!(a.stats.snapshot().peer_queued_dropped, [0, 1]);
    }

    /// Every admitted request is counted where it ends, with no permit
    /// (coordinated admission off): two dropped queued by their callers
    /// (one seen by the queue's sweep, one as the turn would start it),
    /// one by the pause, one cancelled while active.
    #[test]
    fn queued_drops_are_counted_without_a_permit() {
        let (mut a, sockets) = fixture();
        // A node to ask, so the third request runs rather than ending empty.
        let remote: SocketAddr = unbound(false, UNBOUND);
        a.families[0]
            .table
            .insert(candidate(remote), Contact::Response, 0);
        a.paused = true;
        let ask = |a: &mut Actor| {
            a.paused = false;
            let (tx, mut rx) = oneshot::channel();
            a.on_command(Command::RequestPeers(InfoHash([7; 20]), tx, None));
            rx.try_recv().unwrap().unwrap()
        };
        // Queued, then its caller goes: the sweep drops it.
        drop(ask(&mut a));
        a.drop_cancelled_queued();
        // Queued, then its caller goes: the next turn pops it to start it,
        // and drops it instead.
        drop(ask(&mut a));
        a.maintain(&sockets);
        assert!(a.get_peers_queue.is_empty() && a.peer_requests.is_empty());
        // Queued, then the pause drops it.
        let _paused = ask(&mut a);
        a.on_command(Command::SetPaused(true));
        // Started, then its caller goes.
        let active = ask(&mut a);
        a.maintain(&sockets);
        assert_eq!(a.active_get_peers, 1);
        drop(active);
        a.scrape_tick(&sockets, Instant::now());
        // (Maintenance may have started its own lookups; only owned
        // requests are checked.)
        assert!(a.peer_requests.is_empty() && a.get_peers_queue.is_empty());
        assert_eq!(a.active_get_peers, 0);
        let s = a.stats.snapshot();
        assert_eq!(s.peer_admitted, 4);
        assert_eq!(s.peer_queued_dropped, [2, 1]);
        assert_eq!(s.peer_cancelled, 1);
        assert_eq!(s.lookups_completed, 0);
        assert_eq!(s.peer_permit_returns, [0; PermitReturn::ALL.len()]);
    }

    /// While [`Config::may_start`] says no, a queued request or scrape waits
    /// and isn't dropped, and no node is sampled; they start at the next
    /// turn after.
    #[test]
    fn a_node_held_back_starts_nothing_and_drops_nothing() {
        use std::sync::atomic::AtomicBool;
        let (mut a, sockets) = fixture();
        let remote: SocketAddr = unbound(false, UNBOUND);
        a.families[0]
            .table
            .insert(candidate(remote), Contact::Response, 0);
        let may = Arc::new(AtomicBool::new(false));
        let asked = may.clone();
        a.cfg.may_start = Some(crate::node::MayStart(Arc::new(move || {
            asked.load(Ordering::Relaxed)
        })));
        let (tx, mut rx) = oneshot::channel();
        a.on_command(Command::RequestPeers(InfoHash([7; 20]), tx, None));
        let _reply = rx.try_recv().unwrap().unwrap();
        let (scrape, _scraped) = oneshot::channel();
        a.on_command(Command::Scrape(InfoHash([8; 20]), scrape));
        a.cfg.harvest.sample = true;
        let scrapes = |a: &Actor| (a.active_scrapes, a.scrape_queue.len());
        let sampled = |a: &Actor| a.sampler.frontier_len() + a.sampler.known();
        for _ in 0..3 {
            a.maintain(&sockets);
        }
        assert_eq!((a.active_get_peers, a.get_peers_queue.len()), (0, 1));
        assert_eq!((scrapes(&a), sampled(&a)), ((0, 1), 0));
        assert!(!a.may_start());
        may.store(true, Ordering::Relaxed);
        a.maintain(&sockets);
        assert_eq!((a.active_get_peers, a.get_peers_queue.len()), (1, 0));
        assert_eq!(scrapes(&a), (1, 0));
        assert_ne!(sampled(&a), 0);
        a.paused = true;
        assert!(!a.may_start(), "a pause holds it back all the same");
    }

    #[test]
    fn each_actor_issues_distinct_ids_below_the_proof_bit() {
        for seed in 0..64 {
            let mut a = Actor::new(
                Config::default(),
                Arc::new(Stats::default()),
                vec![],
                None,
                vec![],
                None,
                Instant::now(),
                StdRng::seed_from_u64(seed),
            );
            let mut seen = Set::default();
            for _ in 0..64 {
                let id = a.tids.next_id().unwrap();
                assert!(id < crate::node::tids::LIMIT, "{seed}: {id}");
                assert!(seen.insert(id), "{seed}: {id} repeated");
            }
        }
    }

    /// A fixture that applies the public outbound policy, as in production.
    fn public_fixture(seeds: Vec<SocketAddr>) -> (Actor, Vec<SendSocket>) {
        let (mut a, sockets) = fixture();
        a.cfg.allow_private = false;
        a.bootstrap = seeds;
        (a, sockets)
    }

    #[test]
    fn fake_ip_seeds_pass_the_policy_other_special_ranges_and_learned_nodes_do_not() {
        let fake_ip: SocketAddr = "198.18.0.7:6881".parse().unwrap();
        let lan: SocketAddr = "10.0.0.1:6881".parse().unwrap();
        let (mut a, sockets) = public_fixture(vec![fake_ip, lan]);
        assert!(!endpoint_allowed(&a.cfg, fake_ip), "special range");
        // An empty query budget stops a send that passed the policy, so no
        // packet leaves the host.
        a.query_rate.tokens = 0.0;
        a.query_rate.rate = 0.0;
        a.start_bootstrap(&sockets, Vec::new());
        // The fake-ip seed passed the policy and met the budget; the LAN
        // seed was refused by the policy.
        let s = a.stats.snapshot();
        assert_eq!(s.denied, 1);
        assert_eq!((a.seed_throttled, a.seed_refused), (1, 1));
        assert_eq!(s.queries_out + s.send_errors, 0);
        // The same address learned from the network is refused.
        assert!(!a.query(
            &sockets,
            0,
            fake_ip,
            Some(NodeId([7; 20])),
            Method::Ping,
            Purpose::Ping,
        ));
        assert_eq!(a.stats.snapshot().denied, 2);
        // So is an unconfigured address sent as a seed.
        let other: SocketAddr = "198.18.0.8:6881".parse().unwrap();
        assert_eq!(
            a.query_seed(&sockets, 0, other, Method::Ping, u32::MAX),
            Sent::Failed
        );
        assert_eq!(a.stats.snapshot().denied, 3);
        // The blocklist still applies to seeds.
        let denied_ip = fake_ip.ip();
        a.cfg.deny = Some(super::super::Deny(Arc::new(move |ip| ip == denied_ip)));
        assert_eq!(
            a.query_seed(&sockets, 0, fake_ip, Method::Ping, u32::MAX),
            Sent::Failed
        );
        assert_eq!(a.stats.snapshot().denied, 4);
    }

    #[test]
    fn a_nat64_seed_passes_the_policy_and_asks_for_ipv6_nodes() {
        let nat64: SocketAddr = "[64:ff9b::5db8:d822]:6881".parse().unwrap();
        let (mut a, mut sockets) = public_fixture(vec![nat64]);
        assert!(!endpoint_allowed(&a.cfg, nat64), "special range");
        // An IPv6 family. Its socket is an IPv4 stand-in, so the send fails
        // on every host, after the policy and with the packet encoded.
        let stand_in = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        stand_in.set_nonblocking(true).unwrap();
        sockets.push(SendSocket::Udp(stand_in));
        a.families.push(Family {
            table: RoutingTable::new(a.ids[0], true),
            ipv6: true,
        });
        a.families.swap(0, 1);
        sockets.swap(0, 1);
        a.start_bootstrap(&sockets, Vec::new());
        let s = a.stats.snapshot();
        assert_eq!(s.denied, 0, "the NAT64 seed isn't refused by policy");
        assert_eq!(s.send_errors, 1);
        let query = krpc::parse(&a.out).unwrap();
        let Body::Query(Query {
            method: Method::FindNode { want, .. },
            ..
        }) = query.body
        else {
            panic!("a find_node: {query:?}");
        };
        assert_eq!(
            want,
            Want {
                v4: false,
                v6: true
            }
        );
        // A NAT64 address learned from the network is still refused.
        assert!(!a.query(
            &sockets,
            0,
            nat64,
            Some(NodeId([7; 20])),
            Method::Ping,
            Purpose::Ping,
        ));
        assert_eq!(a.stats.snapshot().denied, 1);
    }

    /// Stands in for a seed query the socket sent, so a test can deliver
    /// the answer from an address it can't bind.
    pub(super) fn pretend_seed_sent(a: &mut Actor, to: SocketAddr) -> u64 {
        let lid = a.next_lookup;
        a.next_lookup += 1;
        let mut lookup = Lookup::new(a.ids[0], 0);
        lookup.extra_in_flight = 1;
        a.lookups.insert(lid, lookup);
        let tid = a.tids.next_id().unwrap();
        a.pending.insert(
            tid,
            Pending {
                to,
                id: None,
                sent: Instant::now(),
                family: 0,
                purpose: Purpose::Lookup(lid),
                hinted: false,
            },
        );
        *a.pending_addrs.entry(to).or_default() += 1;
        a.seed_tids.insert(tid);
        tid
    }

    #[test]
    fn a_fake_ip_router_bootstraps_and_its_learned_nodes_get_the_full_policy() {
        let router: SocketAddr = "198.18.0.7:6881".parse().unwrap();
        let (mut a, sockets) = public_fixture(vec![router]);
        let tid = pretend_seed_sent(&mut a, router);
        let learned_fake_ip = NodeInfo {
            id: NodeId([0x31; 20]),
            addr: "198.18.1.1:6881".parse().unwrap(),
        };
        let learned_lan = NodeInfo {
            id: NodeId([0x33; 20]),
            addr: "192.168.1.9:6881".parse().unwrap(),
        };
        let learned_public = NodeInfo {
            id: NodeId([0x32; 20]),
            addr: "8.8.8.8:6881".parse().unwrap(),
        };
        let raw = compact::encode_nodes(&[learned_fake_ip, learned_lan, learned_public], false);
        let response = Response {
            id: NodeId([0x30; 20]),
            nodes: CompactNodes::v4(&raw).unwrap(),
            ..Default::default()
        };
        let bytes = tid.to_be_bytes();
        let msg = Message {
            transaction_id: &bytes,
            version: None,
            ip: None,
            read_only: false,
            body: Body::Response(response.clone()),
        };
        let before = a.stats.snapshot();
        let frontier = a.sampler.frontier_len();
        a.on_response(&sockets, 0, &msg, Some(&response), router);
        assert!(a.seed_answered && a.seed_tids.is_empty());
        // Only the public node is a sampling candidate or gets queried.
        assert_eq!(a.sampler.frontier_len(), frontier + 1);
        let after = a.stats.snapshot();
        let tried = |s: &super::super::StatsSnapshot| s.queries_out + s.send_errors + s.denied;
        assert_eq!(tried(&after), tried(&before) + 1);
        assert!(!a.pending_addrs.contains_key(&learned_fake_ip.addr));
        assert!(!a.pending_addrs.contains_key(&learned_lan.addr));
        // The router isn't routed to or handed to other nodes.
        assert_eq!(a.families[0].table.len(), 0);
    }

    /// A lookup runs on one address family and takes up to K nodes of that
    /// family from a reply; the other family's list never counts against
    /// it.
    #[test]
    fn a_reply_gives_each_family_its_own_k_nodes() {
        let router: SocketAddr = "198.18.0.7:6881".parse().unwrap();
        let (mut a, sockets) = public_fixture(vec![router]);
        let tid = pretend_seed_sent(&mut a, router);
        let lid = match a.pending[&tid].purpose {
            Purpose::Lookup(lid) => lid,
            _ => unreachable!(),
        };
        let v4: Vec<NodeInfo> = (1..=K as u8)
            .map(|b| NodeInfo {
                id: NodeId([b; 20]),
                addr: SocketAddr::from(([8, 8, b, 8], 6881)),
            })
            .collect();
        let v6: Vec<NodeInfo> = (1..=K as u8)
            .map(|b| NodeInfo {
                id: NodeId([0x80 | b; 20]),
                addr: SocketAddr::from((
                    std::net::Ipv6Addr::new(0x2001, 0x4860, u16::from(b), 0, 0, 0, 0, 1),
                    6881,
                )),
            })
            .collect();
        // The IPv6 list first, so a shared count would leave no room.
        let raw4 = compact::encode_nodes(&v4, false);
        let raw6 = compact::encode_nodes(&v6, true);
        let response = Response {
            id: NodeId([0x30; 20]),
            nodes6: CompactNodes::v6(&raw6).unwrap(),
            nodes: CompactNodes::v4(&raw4).unwrap(),
            ..Default::default()
        };
        let bytes = tid.to_be_bytes();
        let msg = Message {
            transaction_id: &bytes,
            version: None,
            ip: None,
            read_only: false,
            body: Body::Response(response.clone()),
        };
        a.on_response(&sockets, 0, &msg, Some(&response), router);
        assert_eq!(a.lookups[&lid].candidate_count(), K);
    }

    #[test]
    fn every_refused_or_silent_router_warns_once_per_outage() {
        use crate::log_events::BOOTSTRAP_UNREACHABLE;
        // The event's count is process-wide, shared by every test in this
        // binary. It's exact only because every test that configures
        // routers (`cfg.bootstrap`, which the warning requires) and can end
        // a round unanswered holds [`ROUTER_WARNING`], as this one does: the
        // rebootstrap and join tests. A new such test must take it too.
        let _lock = ROUTER_WARNING.lock().unwrap_or_else(|e| e.into_inner());
        let count = || BOOTSTRAP_UNREACHABLE::EVENT.count();
        let (mut a, sockets) = public_fixture(vec![
            "224.0.0.1:6881".parse().unwrap(),
            "198.18.0.7:0".parse().unwrap(),
            "10.0.0.1:6881".parse().unwrap(),
        ]);
        a.cfg.bootstrap = vec!["router.example:6881".into()];
        let start = count();
        a.start_bootstrap(&sockets, Vec::new());
        assert_eq!((a.seed_refused, a.seed_throttled), (3, 0));
        assert!(a.seed_warned);
        assert_eq!(count(), start + 1, "every router refused");
        a.start_bootstrap(&sockets, Vec::new());
        assert_eq!(count(), start + 1, "once, not every round");

        // A router answers: re-armed. Then it goes silent and times out.
        let router: SocketAddr = "198.18.0.7:6881".parse().unwrap();
        a.bootstrap = vec![router];
        let tid = pretend_seed_sent(&mut a, router);
        let bytes = tid.to_be_bytes();
        let msg = Message {
            transaction_id: &bytes,
            version: None,
            ip: None,
            read_only: false,
            body: Body::Error(ErrorBody {
                code: error_code::GENERIC,
                message: b"busy",
            }),
        };
        a.on_response(&sockets, 0, &msg, None, router);
        assert!(!a.seed_warned, "an error reply proves the router is there");
        a.seed_answered = false;
        pretend_seed_sent(&mut a, router);
        a.cfg.query_timeout = Duration::ZERO;
        a.maintain(&sockets);
        assert!(a.seed_tids.is_empty() && a.seed_warned);
        assert_eq!(count(), start + 2, "every router timed out");

        // Throttled routers are told apart from refused ones.
        a.seed_warned = false;
        a.query_rate.tokens = 0.0;
        a.query_rate.rate = 0.0;
        a.start_bootstrap(&sockets, Vec::new());
        assert_eq!((a.seed_refused, a.seed_throttled), (0, 1));
        assert_eq!(count(), start + 3);

        // No configured routers: nothing to warn about.
        let (mut quiet, sockets) = public_fixture(vec![]);
        quiet.start_bootstrap(&sockets, Vec::new());
        assert!(!quiet.seed_warned);
        assert_eq!(count(), start + 3);
    }

    /// Only a reply matched to a query still awaiting it, from the address
    /// asked, counts as answered: each query resolves once, as answered or
    /// timed out. A duplicate, an unknown transaction id, a spoofed sender
    /// and a reply after its query timed out are all reply packets, but
    /// none raises `answered`.
    #[test]
    fn only_matched_replies_count_as_answered() {
        let (mut a, sockets) = fixture();
        let peer: SocketAddr = "127.0.0.9:6881".parse().unwrap();
        let other: SocketAddr = "127.0.0.10:6881".parse().unwrap();
        let reply = |tid: u64| {
            let bytes = tid.to_be_bytes();
            Message {
                transaction_id: &bytes,
                version: None,
                ip: None,
                read_only: false,
                body: Body::Response(Response {
                    id: NodeId([7; 20]),
                    ..Response::default()
                }),
            }
            .encode()
        };
        let snap = |a: &Actor| {
            let s = a.stats.snapshot();
            (s.responses_in, s.answered, s.timeouts)
        };

        // Matched: answered.
        let tid = pretend_seed_sent(&mut a, peer);
        a.on_packet(&sockets, 0, &reply(tid), peer);
        assert_eq!(snap(&a), (1, 1, 0));
        // The same reply again: the query already resolved.
        a.on_packet(&sockets, 0, &reply(tid), peer);
        assert_eq!(snap(&a), (2, 1, 0), "a duplicate isn't another answer");
        // A transaction id we never sent.
        a.on_packet(&sockets, 0, &reply(tid ^ 0xdead_beef), peer);
        assert_eq!(snap(&a), (3, 1, 0), "an unknown tid isn't an answer");

        // From an address other than the one asked: spoofed.
        let tid = pretend_seed_sent(&mut a, peer);
        a.on_packet(&sockets, 0, &reply(tid), other);
        assert_eq!(snap(&a), (4, 1, 0), "a spoofed reply isn't an answer");
        // The query times out, then its reply arrives late.
        a.cfg.query_timeout = Duration::ZERO;
        a.maintain(&sockets);
        assert_eq!(snap(&a), (4, 1, 1));
        a.on_packet(&sockets, 0, &reply(tid), peer);
        assert_eq!(snap(&a), (5, 1, 1), "a late reply isn't an answer");

        assert_eq!(a.stats.snapshot().reply_ratio(), Some(0.5));
    }

    #[test]
    fn sample_saturation_preserves_lookup_service_and_stale_wire_replies_are_ignored() {
        let (mut a, sockets) = fixture();
        let remote: SocketAddr = unbound(false, UNBOUND);
        a.sampler = Sampler::with_capacity(1);
        assert!(a.sampler.reserve(remote, 0, Instant::now()));
        assert!(
            a.sampler
                .complete(remote, 0, sampler::MAX_INTERVAL, Instant::now())
        );
        assert!(a.sampler.saturated());
        a.families[0]
            .table
            .insert(candidate(remote), Contact::Response, 0);
        let (tx, mut rx) = oneshot::channel();
        a.start_peer_request(&sockets, InfoHash([8; 20]), Some(tx.into()), None);
        assert_eq!(a.pending.len(), 1);
        let tid = *a.pending.keys().next().unwrap();
        let tid_bytes = tid.to_be_bytes();
        let response = Response {
            id: candidate(remote).id,
            values: vec![remote],
            ..Default::default()
        };
        let msg = Message {
            transaction_id: &tid_bytes,
            version: None,
            ip: None,
            read_only: false,
            body: Body::Response(response.clone()),
        };
        a.on_response(
            &sockets,
            0,
            &msg,
            Some(&response),
            SocketAddr::from(([127, 0, 0, 2], UNBOUND)),
        );
        assert_eq!(a.pending.len(), 1, "wrong endpoint cannot settle work");
        a.on_response(&sockets, 0, &msg, Some(&response), remote);
        assert_eq!(rx.try_recv().unwrap(), vec![remote]);
        a.on_response(&sockets, 0, &msg, Some(&response), remote);
        assert_eq!(a.stats.snapshot().lookups_completed, 1);
        assert_eq!(a.active_get_peers, 0);
        assert!(a.pending_addrs.is_empty());
        assert_eq!(a.sampler.cooling(), 1);
    }

    /// X-capacity-rejection-source: each caller's capacity refusal counts
    /// under its own source and nowhere else, the sources sum to the
    /// capacity reason, and paused or closed refusals count under none.
    #[test]
    fn capacity_rejections_count_under_their_callers_source() {
        use super::super::stream::{LookupSession, SessionAdmission};
        use tokio::sync::Semaphore;
        let (mut a, _sockets) = fixture();
        let sem = Arc::new(Semaphore::new(MAX_GET_PEERS + CapacitySource::ALL.len()));
        let permit = || Some(sem.clone().try_acquire_owned().unwrap());
        let by_source = |a: &Actor| a.stats.snapshot().peer_capacity_rejections;
        let mut held = Vec::new();
        for _ in 0..MAX_GET_PEERS {
            let (tx, mut rx) = oneshot::channel();
            a.on_command(Command::RequestPeers(InfoHash([1; 20]), tx, None));
            held.push(rx.try_recv().unwrap().unwrap());
        }
        assert_eq!(by_source(&a), [0; CapacitySource::ALL.len()]);
        for source in CapacitySource::ALL {
            let before = by_source(&a);
            let refused = match source {
                CapacitySource::Final | CapacitySource::FinalCoordinated => {
                    let p = if source == CapacitySource::Final {
                        None
                    } else {
                        permit()
                    };
                    let (tx, mut rx) = oneshot::channel();
                    a.on_command(Command::RequestPeers(InfoHash([2; 20]), tx, p));
                    rx.try_recv().unwrap().is_none()
                }
                CapacitySource::Stream | CapacitySource::StreamCoordinated => {
                    let p = if source == CapacitySource::Stream {
                        None
                    } else {
                        permit()
                    };
                    let (tx, mut rx) = oneshot::channel::<Option<LookupSession>>();
                    let admit: SessionAdmission = tx;
                    a.on_command(Command::RequestSession(
                        InfoHash([2; 20]),
                        Box::new(admit),
                        p,
                    ));
                    rx.try_recv().unwrap().is_none()
                }
            };
            assert!(refused, "{source:?} was admitted past capacity");
            let after = by_source(&a);
            for other in CapacitySource::ALL {
                let want = before[other as usize] + u64::from(other == source);
                assert_eq!(
                    after[other as usize], want,
                    "{source:?} refused, {other:?} counted"
                );
            }
        }
        let snap = a.stats.snapshot();
        assert_eq!(
            snap.peer_rejected_capacity,
            CapacitySource::ALL.len() as u64
        );
        assert_eq!(
            snap.peer_capacity_rejections.iter().sum::<u64>(),
            snap.peer_rejected_capacity
        );
        // Paused and caller-closed refusals keep their own reasons only,
        // with and without a permit, at capacity as well.
        let closed = || {
            let (tx, rx) = oneshot::channel();
            drop(rx);
            tx
        };
        a.on_command(Command::RequestPeers(InfoHash([3; 20]), closed(), permit()));
        a.on_command(Command::RequestPeers(InfoHash([3; 20]), closed(), None));
        a.on_command(Command::SetPaused(true));
        for p in [permit(), None] {
            let (tx, mut rx) = oneshot::channel();
            a.on_command(Command::RequestPeers(InfoHash([3; 20]), tx, p));
            assert!(rx.try_recv().unwrap().is_none());
        }
        let snap = a.stats.snapshot();
        assert_eq!(snap.peer_rejected_caller_closed, 2);
        assert_eq!(snap.peer_rejected_paused, 2);
        assert_eq!(
            snap.peer_capacity_rejections,
            [1; CapacitySource::ALL.len()]
        );
        // `ALL` is in declaration order, so `ALL[i] as usize == i`: the
        // count and the render index the same slot.
        for (i, source) in CapacitySource::ALL.into_iter().enumerate() {
            assert_eq!(source as usize, i);
        }
        assert_eq!(
            CapacitySource::ALL.map(CapacitySource::as_str),
            ["final", "final_coordinated", "stream", "stream_coordinated"]
        );
        drop(held);
    }

    /// X-capacity-source-by-pool-reason: on the shipped defaults (no
    /// permit, no session, so every refusal is `source="final"`), each
    /// reason the caller gives counts under its own label and nowhere
    /// else; a stream counts the same; the asks sum to the capacity
    /// reason; a caller that doesn't say counts as `other`; and paused or
    /// closed refusals count under none.
    #[test]
    fn capacity_rejections_count_under_why_the_caller_asked() {
        use super::super::stream::LookupSession;
        use super::super::{AskClass, AskKind};
        let (mut a, _sockets) = fixture();
        let by_ask = |a: &Actor| a.stats.snapshot().peer_capacity_rejections_by_ask;
        let mut held = Vec::new();
        for _ in 0..MAX_GET_PEERS {
            let (tx, mut rx) = oneshot::channel();
            a.on_command(Command::RequestPeers(InfoHash([1; 20]), tx, None));
            held.push(rx.try_recv().unwrap().unwrap());
        }
        assert_eq!(by_ask(&a), [0; Ask::ALL.len()]);
        let refuse = |a: &mut Actor, ask: Option<Ask>, stream: bool| {
            let hash = InfoHash([2; 20]);
            let refused = if stream {
                let (tx, mut rx) = oneshot::channel::<Option<LookupSession>>();
                a.on_command(match ask {
                    Some(ask) => Command::RequestSessionAsked(hash, Box::new(tx), None, ask),
                    None => Command::RequestSession(hash, Box::new(tx), None),
                });
                rx.try_recv().unwrap().is_none()
            } else {
                let (tx, mut rx) = oneshot::channel();
                a.on_command(match ask {
                    Some(ask) => Command::RequestPeersAsked(hash, tx, None, ask),
                    None => Command::RequestPeers(hash, tx, None),
                });
                rx.try_recv().unwrap().is_none()
            };
            assert!(refused, "{ask:?} was admitted past capacity");
        };
        let mut refusals = 0;
        for stream in [false, true] {
            for ask in Ask::ALL {
                let before = by_ask(&a);
                refuse(&mut a, Some(ask), stream);
                refusals += 1;
                let after = by_ask(&a);
                for other in Ask::ALL {
                    let want = before[other.index()] + u64::from(other == ask);
                    assert_eq!(
                        after[other.index()],
                        want,
                        "{ask:?} refused (stream {stream}), {other:?} counted"
                    );
                }
            }
            // A caller that doesn't say is `other`.
            let before = by_ask(&a)[Ask::Other.index()];
            refuse(&mut a, None, stream);
            refusals += 1;
            assert_eq!(by_ask(&a)[Ask::Other.index()], before + 1);
        }
        let snap = a.stats.snapshot();
        assert_eq!(snap.peer_rejected_capacity, refusals);
        assert_eq!(
            snap.peer_capacity_rejections_by_ask.iter().sum::<u64>(),
            snap.peer_rejected_capacity
        );
        // The defaults' case r49 names: every one of them is `final` or
        // `stream` by source, whatever the pool's reason.
        assert_eq!(
            snap.peer_capacity_rejections,
            [refusals / 2, 0, refusals / 2, 0]
        );
        // Paused and caller-closed refusals keep their own reasons only.
        let ask = Ask::Pool(AskKind::Arrival, AskClass::Background);
        let (tx, rx) = oneshot::channel();
        drop(rx);
        a.on_command(Command::RequestPeersAsked(InfoHash([3; 20]), tx, None, ask));
        a.on_command(Command::SetPaused(true));
        let (tx, mut rx) = oneshot::channel();
        a.on_command(Command::RequestPeersAsked(InfoHash([3; 20]), tx, None, ask));
        assert!(rx.try_recv().unwrap().is_none());
        let snap = a.stats.snapshot();
        assert_eq!(snap.peer_rejected_caller_closed, 1);
        assert_eq!(snap.peer_rejected_paused, 1);
        assert_eq!(
            snap.peer_capacity_rejections_by_ask.iter().sum::<u64>(),
            refusals
        );
        drop(held);
    }

    /// X-capacity-source-by-pool-reason: the labels are a fixed set from
    /// the code, `ALL` lists each once in `index` order, and nine of them
    /// are the pool's kinds by class.
    #[test]
    fn asks_are_a_fixed_set_in_index_order() {
        for (i, ask) in Ask::ALL.into_iter().enumerate() {
            assert_eq!(ask.index(), i, "{ask:?}");
        }
        assert_eq!(
            Ask::ALL.map(Ask::labels),
            [
                ("arrival", "interactive"),
                ("arrival", "background"),
                ("arrival", "hinted"),
                ("retry", "interactive"),
                ("retry", "background"),
                ("retry", "hinted"),
                ("requeue", "interactive"),
                ("requeue", "background"),
                ("requeue", "hinted"),
                ("other", "none"),
            ]
        );
    }

    /// X-capacity-source-by-pool-reason: why the caller asked changes no
    /// admission. The same requests, asked and not, are admitted, queued,
    /// refused and handed back alike; only the new count differs.
    #[test]
    fn an_ask_changes_no_admission() {
        use super::super::{AskClass, AskKind};
        use tokio::sync::Semaphore;
        let run = |asked: bool| {
            let (mut a, _sockets) = fixture();
            let sem = Arc::new(Semaphore::new(MAX_GET_PEERS + 8));
            let mut answers = Vec::new();
            let mut held = Vec::new();
            for i in 0..MAX_GET_PEERS + 4 {
                let ask = Ask::ALL[i % Ask::ALL.len()];
                let permit = (i % 3 == 0).then(|| sem.clone().try_acquire_owned().unwrap());
                let hash = InfoHash([i as u8; 20]);
                let (tx, mut rx) = oneshot::channel();
                a.on_command(if asked {
                    Command::RequestPeersAsked(hash, tx, permit, ask)
                } else {
                    Command::RequestPeers(hash, tx, permit)
                });
                let answer = rx.try_recv().unwrap();
                answers.push(answer.is_some());
                held.extend(answer);
            }
            // Caller-closed and paused refusals too.
            let ask = Ask::Pool(AskKind::Requeue, AskClass::Hinted);
            let (tx, rx) = oneshot::channel();
            drop(rx);
            a.on_command(if asked {
                Command::RequestPeersAsked(InfoHash([200; 20]), tx, None, ask)
            } else {
                Command::RequestPeers(InfoHash([200; 20]), tx, None)
            });
            a.on_command(Command::SetPaused(true));
            let (tx, mut rx) = oneshot::channel();
            let permit = sem.clone().try_acquire_owned().ok();
            a.on_command(if asked {
                Command::RequestPeersAsked(InfoHash([201; 20]), tx, permit, ask)
            } else {
                Command::RequestPeers(InfoHash([201; 20]), tx, permit)
            });
            answers.push(rx.try_recv().unwrap().is_some());
            let s = a.stats.snapshot();
            let seen = (
                answers,
                a.get_peers_queue.len(),
                a.active_get_peers,
                s.peer_admitted,
                s.peer_rejected,
                s.peer_rejected_capacity,
                s.peer_rejected_paused,
                s.peer_rejected_caller_closed,
                s.peer_capacity_rejections,
                s.peer_permit_returns,
                sem.available_permits(),
            );
            drop(held);
            (seen, s.peer_capacity_rejections_by_ask)
        };
        let (asked, by_ask) = run(true);
        let (unasked, other) = run(false);
        assert_eq!(asked, unasked);
        assert_eq!(asked.0.iter().filter(|&&a| a).count(), MAX_GET_PEERS);
        // Four refused for capacity: by their asks, or all as `other`.
        let mut want = [0; Ask::ALL.len()];
        for i in MAX_GET_PEERS..MAX_GET_PEERS + 4 {
            want[Ask::ALL[i % Ask::ALL.len()].index()] += 1;
        }
        assert_eq!(by_ask, want);
        assert_eq!(other[Ask::Other.index()], 4);
    }

    /// X-capacity-source-by-pool-reason: a handoff that never reaches the
    /// actor gives an asked request back as before: the admission closed,
    /// the permit returned and the failure counted.
    #[test]
    fn an_asked_handoff_that_fails_returns_its_permit() {
        use super::super::stream::LookupSession;
        use tokio::sync::Semaphore;
        let (a, _sockets) = fixture();
        let sem = Arc::new(Semaphore::new(4));
        let permit = || Some(sem.clone().try_acquire_owned().unwrap());
        let returns = |a: &Actor| {
            a.stats.snapshot().peer_permit_returns[PermitReturn::HandoffFailed as usize]
        };
        // Closed, then full.
        let (closed, rx) = mpsc::channel(1);
        drop(rx);
        let (full, _rx) = mpsc::channel(1);
        let filler = super::super::NodeHandle {
            stats: a.stats.clone(),
            commands: full.clone(),
        };
        assert!(filler.request_peers_with(InfoHash([1; 20]), oneshot::channel().0, None));
        for commands in [closed, full] {
            let handle = super::super::NodeHandle {
                stats: a.stats.clone(),
                commands,
            };
            let before = returns(&a);
            let (tx, mut rx) = oneshot::channel();
            assert!(!handle.request_peers_asked(InfoHash([1; 20]), tx, permit(), Ask::Other));
            assert!(
                matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
                "the admission closed"
            );
            let (tx, mut rx) = oneshot::channel::<Option<LookupSession>>();
            assert!(!handle.request_session_asked(
                InfoHash([1; 20]),
                Box::new(tx),
                permit(),
                Ask::Other
            ));
            assert!(
                matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
                "the session admission closed"
            );
            assert_eq!(returns(&a), before + 2);
        }
        let s = a.stats.snapshot();
        assert_eq!((s.peer_command_closed, s.peer_command_full), (2, 2));
        assert_eq!(sem.available_permits(), 4, "every permit came back");
        assert_eq!(s.peer_capacity_rejections_by_ask, [0; Ask::ALL.len()]);
    }

    #[test]
    fn rejected_and_cancelled_admission_releases_every_slot() {
        let (mut a, sockets) = fixture();
        let mut held = Vec::new();
        for _ in 0..MAX_GET_PEERS {
            let (tx, mut rx) = oneshot::channel();
            a.on_command(Command::RequestPeers(InfoHash([1; 20]), tx, None));
            held.push(rx.try_recv().unwrap().unwrap());
        }
        let (tx, mut rx) = oneshot::channel();
        a.on_command(Command::RequestPeers(InfoHash([1; 20]), tx, None));
        assert!(rx.try_recv().unwrap().is_none());
        assert_eq!(a.stats.snapshot().peer_rejected_capacity, 1);
        a.on_command(Command::SetPaused(true));
        let (tx, mut rx) = oneshot::channel();
        a.on_command(Command::RequestPeers(InfoHash([1; 20]), tx, None));
        assert!(rx.try_recv().unwrap().is_none());
        let (tx, rx) = oneshot::channel();
        drop(rx);
        a.on_command(Command::RequestPeers(InfoHash([1; 20]), tx, None));
        let stats = a.stats.snapshot();
        assert_eq!(stats.peer_rejected, 3);
        assert_eq!(stats.peer_rejected_paused, 1);
        assert_eq!(stats.peer_rejected_caller_closed, 1);
        assert_eq!(stats.peer_ack_failed, 0);
        drop(held);
        a.maintain(&sockets);
        assert!(a.get_peers_queue.is_empty());
        assert!(a.peer_requests.is_empty());
        assert!(a.pending.is_empty());
        assert_eq!(a.active_get_peers, 0);
    }

    #[test]
    fn throttled_and_failed_lookups_have_a_continuation_and_deadline() {
        let (mut a, sockets) = fixture();
        a.query_rate.tokens = 0.0;
        a.query_rate.rate = 0.0;
        let candidates: Vec<_> = (1..=10)
            .map(|i| NodeInfo {
                id: NodeId([i; 20]),
                addr: unbound(false, UNBOUND),
            })
            .collect();
        a.start_lookup(&sockets, 0, NodeId([4; 20]), &candidates, &[], None);
        let lid = *a.lookups.keys().next().unwrap();
        assert!(a.pending.is_empty());
        assert!(a.stalled.contains(&lid));
        // Exercise permanent failure after admission (e.g. a live deny update).
        a.query_rate.tokens = 10.0;
        a.cfg.deny = Some(super::super::Deny(Arc::new(|_| true)));
        a.drive_lookup(&sockets, lid);
        assert!(a.lookups.contains_key(&lid));
        assert!(
            a.stalled.contains(&lid),
            "fresh candidates survive a whole failed batch"
        );
        for _ in 0..4 {
            a.drive_lookup(&sockets, lid);
        }
        assert!(!a.lookups.contains_key(&lid));
        assert!(!a.stalled.contains(&lid));
        a.cfg.deny = None;
        a.query_rate.tokens = 0.0;
        a.start_lookup(
            &sockets,
            0,
            NodeId([4; 20]),
            &[candidate(unbound(false, UNBOUND))],
            &[],
            None,
        );
        for l in a.lookups.values_mut() {
            l.started -= LOOKUP_DEADLINE;
        }
        a.scrape_tick(&sockets, Instant::now());
        assert!(a.lookups.is_empty());
        assert!(a.pending_addrs.is_empty());
    }

    #[test]
    fn dual_stack_cancellation_cleans_shared_rpc_ownership() {
        let (mut a, mut sockets) = fixture();
        // Skipped where the host has no IPv6.
        let Ok(v6) = std::net::UdpSocket::bind("[::1]:0") else {
            return;
        };
        v6.set_nonblocking(true).unwrap();
        sockets.push(SendSocket::Udp(v6));
        a.families.push(Family {
            table: RoutingTable::new(a.ids[0], true),
            ipv6: true,
        });
        for (family, addr) in [unbound(false, UNBOUND), unbound(true, UNBOUND)]
            .into_iter()
            .enumerate()
        {
            a.families[family]
                .table
                .insert(candidate(addr), Contact::Response, 0);
        }
        let (tx, rx) = oneshot::channel();
        a.start_peer_request(&sockets, InfoHash([7; 20]), Some(tx.into()), None);
        assert_eq!(a.active_get_peers, 1);
        assert_eq!(a.lookups.len(), 2);
        assert_eq!(a.pending.len(), 2);
        for l in a.lookups.values_mut() {
            l.add(NodeInfo {
                id: NodeId([43; 20]),
                addr: if l.family == 0 {
                    unbound(false, UNBOUND)
                } else {
                    unbound(true, UNBOUND)
                },
            });
        }
        for lid in a.lookups.keys().copied().collect::<Vec<_>>() {
            a.drive_lookup(&sockets, lid);
        }
        assert_eq!(
            a.pending.len(),
            3,
            "family legs share one concurrency budget"
        );
        assert!(a.peer_requests.values().all(|r| r.inflight <= 3));
        drop(rx);
        a.scrape_tick(&sockets, Instant::now());
        assert!(a.pending.is_empty());
        assert!(a.pending_addrs.is_empty());
        assert!(a.lookups.is_empty());
        assert!(a.stalled.is_empty());
        assert!(a.peer_requests.is_empty());
        assert_eq!(a.active_get_peers, 0);
    }

    /// X-sample-cooling-metric: a consistent reply cools as `interval` only
    /// with both BEP 51 fields and an interval within 6 h; without either,
    /// or with a longer interval, it cools as `unsupported`, for the full
    /// backoff and unscaled.
    #[test]
    fn a_reply_without_bep51_cools_as_unsupported() {
        use super::super::CoolingReason as R;
        let samples = || Some(crate::krpc::Samples::default());
        for (samples, interval, want) in [
            (samples(), Some(600), R::Interval),
            (None, Some(600), R::Unsupported),
            (samples(), None, R::Unsupported),
            (samples(), Some(SAMPLE_INTERVAL + 1), R::Unsupported),
            (None, None, R::Unsupported),
        ] {
            let (mut a, sockets) = fixture();
            a.on_command(Command::SetSampleScale(3));
            let remote = SocketAddr::from(([127, 0, 0, 9], 7000));
            let now = Instant::now();
            assert!(a.sampler.offer(candidate(remote), now));
            a.sample_tick(&sockets, now);
            let tid = a
                .pending
                .iter()
                .find(|(_, p)| matches!(p.purpose, Purpose::Sample) && p.to == remote)
                .map(|(t, _)| *t)
                .expect("a sample sent");
            let response = Response {
                id: candidate(remote).id,
                samples,
                interval,
                ..Default::default()
            };
            let tid_bytes = tid.to_be_bytes();
            let msg = Message {
                transaction_id: &tid_bytes,
                version: None,
                ip: None,
                read_only: false,
                body: Body::Response(response.clone()),
            };
            let before = Instant::now();
            a.on_response(&sockets, 0, &msg, Some(&response), remote);
            let after = Instant::now();
            let by = a.sampler.cooling_by_reason();
            let case = format!("samples {} interval {interval:?}", samples.is_some());
            assert_eq!(by[want as usize], 1, "{case}: {by:?}");
            assert_eq!(by.iter().sum::<usize>(), 1, "{case}: {by:?}");
            // Unsupported is the full backoff, not scaled.
            let until = a
                .sampler
                .restrictions(after)
                .find(|(x, _)| *x == remote)
                .map(|(_, u)| u)
                .expect("cooling");
            let wait = if want == R::Interval {
                Duration::from_secs(600 * 3)
            } else {
                sampler::UNSUPPORTED_BACKOFF
            };
            assert!(until >= before + wait && until <= after + wait, "{case}");
            assert_eq!(a.stats.snapshot().sample_stale, 0, "{case}");
        }
    }

    /// Offers `remote` to sampling under `asked`, sends it a sample and
    /// answers it with `response`. Returns the times around the answer.
    fn sample_answered(
        a: &mut Actor,
        sockets: &[SendSocket],
        remote: SocketAddr,
        asked: NodeId,
        response: &Response<'_>,
    ) -> (Instant, Instant, usize) {
        let now = Instant::now();
        assert!(a.sampler.offer(
            NodeInfo {
                id: asked,
                addr: remote
            },
            now
        ));
        a.sample_tick(sockets, now);
        let tid = a
            .pending
            .iter()
            .find(|(_, p)| matches!(p.purpose, Purpose::Sample) && p.to == remote)
            .map(|(t, _)| *t)
            .expect("a sample sent");
        let tid_bytes = tid.to_be_bytes();
        let msg = Message {
            transaction_id: &tid_bytes,
            version: None,
            ip: None,
            read_only: false,
            body: Body::Response(response.clone()),
        };
        let frontier = a.sampler.frontier_len();
        let before = Instant::now();
        a.on_response(sockets, 0, &msg, Some(response), remote);
        (before, Instant::now(), frontier)
    }

    /// `n` distinct infohashes from `first`, as a reply's raw samples.
    fn sample_hashes(first: u32, n: u32) -> Vec<u8> {
        (first..first + n)
            .flat_map(|i| {
                let mut h = [0x5A; 20];
                h[..4].copy_from_slice(&i.to_be_bytes());
                h
            })
            .collect()
    }

    fn cooling_until(a: &Actor, remote: SocketAddr, after: Instant) -> Instant {
        a.sampler
            .restrictions(after)
            .find(|(x, _)| *x == remote)
            .map(|(_, u)| u)
            .expect("cooling")
    }

    /// A sample answer from the address asked, under the transaction sent,
    /// is taken whatever id it gives: its hashes count and the node cools
    /// for its interval. The id that doesn't match keeps it out of the
    /// routing table.
    #[test]
    fn a_sample_reply_is_taken_by_its_transaction() {
        use super::super::CoolingReason as R;
        let (mut a, sockets) = fixture();
        a.on_command(Command::SetSampleScale(1));
        let remote = SocketAddr::from(([127, 0, 0, 9], 7000));
        let raw = sample_hashes(0, 3);
        let listed = compact::encode_nodes(
            &[NodeInfo {
                id: NodeId([0x77; 20]),
                addr: SocketAddr::from(([127, 0, 0, 77], 7000)),
            }],
            false,
        );
        let response = Response {
            id: NodeId([0xEE; 20]),
            samples: crate::krpc::Samples::new(&raw),
            interval: Some(7200),
            nodes: CompactNodes::v4(&listed).unwrap(),
            ..Default::default()
        };
        let (before, after, frontier) =
            sample_answered(&mut a, &sockets, remote, NodeId([42; 20]), &response);
        assert_eq!(a.stats.snapshot().harvested_sample, 3);
        assert_eq!(a.sampler.frontier_len(), frontier, "no node offered");
        let by = a.sampler.cooling_by_reason();
        assert_eq!(by[R::Interval as usize], 1, "{by:?}");
        assert_eq!(by.iter().sum::<usize>(), 1, "{by:?}");
        let until = cooling_until(&a, remote, after);
        let wait = Duration::from_secs(7200);
        assert!(until >= before + wait && until <= after + wait);
        assert!(a.families[0].table.get(&NodeId([0xEE; 20])).is_none());
        assert!(a.families[0].table.get(&NodeId([42; 20])).is_none());
    }

    /// A node's own interval is waited no less than
    /// [`sampler::MIN_REPORTED_INTERVAL`].
    #[test]
    fn a_short_reported_interval_waits_the_floor() {
        for interval in [0, 1, 59, 179] {
            let (mut a, sockets) = fixture();
            a.on_command(Command::SetSampleScale(1));
            let remote = SocketAddr::from(([127, 0, 0, 9], 7000));
            let response = Response {
                id: NodeId([42; 20]),
                samples: Some(crate::krpc::Samples::default()),
                interval: Some(interval),
                ..Default::default()
            };
            let (before, after, _) =
                sample_answered(&mut a, &sockets, remote, NodeId([42; 20]), &response);
            let until = cooling_until(&a, remote, after);
            let wait = sampler::MIN_REPORTED_INTERVAL;
            assert!(
                until >= before + wait && until <= after + wait,
                "interval {interval}"
            );
        }
    }

    /// One public block's share of sample hashes: its burst, then one a
    /// second.
    #[test]
    fn a_blocks_sample_share_is_one_per_second() {
        let mut b = sample_sources();
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let t0 = Instant::now();
        let burst = (0..1000).take_while(|_| b.try_take_from(ip, t0)).count();
        assert_eq!(burst, 400);
        let t1 = t0 + Duration::from_secs(10);
        assert_eq!((0..100).filter(|_| b.try_take_from(ip, t1)).count(), 10);
    }

    /// New sample hashes from all blocks share one budget; a hash already
    /// seen doesn't spend it.
    #[test]
    fn sample_hashes_share_an_overall_budget() {
        let (mut a, sockets) = fixture();
        let now = Instant::now();
        let preset = sample_bucket(Intensity::Balanced, now);
        assert_eq!((preset.rate, preset.burst), (62.5, 3750.0));
        a.sample_rate = TokenBucket::with_burst(0.0, 150.0, now);
        // Each reply from its own block, 100 hashes each: new, the same
        // again, new, new.
        for (block, first) in [(1u8, 0), (2, 0), (3, 100), (4, 200)] {
            let raw = sample_hashes(first, 100);
            let response = Response {
                id: NodeId([block; 20]),
                samples: crate::krpc::Samples::new(&raw),
                interval: Some(7200),
                ..Default::default()
            };
            let remote = SocketAddr::from(([127, block, 0, 9], 7000));
            sample_answered(&mut a, &sockets, remote, NodeId([block; 20]), &response);
        }
        assert_eq!(a.stats.snapshot().harvested_sample, 150);
    }

    /// WK-10e: with a scale of N, a node that answers with interval I isn't
    /// sampled again for N × I, and a changed scale applies from the next
    /// answer; a failure isn't scaled.
    #[test]
    fn a_sample_scale_spaces_repeat_samples_of_a_node() {
        for scale in [1u8, 3, 8] {
            let (mut a, sockets) = fixture();
            a.on_command(Command::SetSampleScale(scale));
            let remote = SocketAddr::from(([127, 0, 0, 9], 7000));
            let now = Instant::now();
            assert!(a.sampler.offer(candidate(remote), now));
            a.sample_tick(&sockets, now);
            let tid = a
                .pending
                .iter()
                .find(|(_, p)| matches!(p.purpose, Purpose::Sample) && p.to == remote)
                .map(|(t, _)| *t)
                .expect("a sample sent");
            let response = Response {
                id: candidate(remote).id,
                samples: Some(crate::krpc::Samples::default()),
                interval: Some(600),
                ..Default::default()
            };
            let tid_bytes = tid.to_be_bytes();
            let msg = Message {
                transaction_id: &tid_bytes,
                version: None,
                ip: None,
                read_only: false,
                body: Body::Response(response.clone()),
            };
            let before = Instant::now();
            a.on_response(&sockets, 0, &msg, Some(&response), remote);
            let after = Instant::now();
            let until = a
                .sampler
                .restrictions(after)
                .find(|(x, _)| *x == remote)
                .map(|(_, u)| u)
                .expect("cooling");
            let want = Duration::from_secs(600 * u64::from(scale));
            assert!(
                until >= before + want && until <= after + want,
                "scale {scale}"
            );
        }
    }

    /// CR-SAMPLE-BACKOFF-ESCALATE through the actor: with the switch on, a
    /// timeout or an error reply other than 204 cools a node for the first
    /// failure's backoff and the next failure in a row for six hours; a
    /// KRPC 204 cools for six hours at once. With it off, each cools for
    /// six hours at once.
    #[tokio::test(start_paused = true)]
    async fn a_failed_sample_escalates_only_with_the_switch_on() {
        #[derive(Clone, Copy, Debug)]
        enum Failure {
            Timeout,
            Error(i64),
        }
        // A 204 completes in full; every other failure starts a streak.
        let failure_streaks = |f: Failure| !matches!(f, Failure::Error(error_code::METHOD_UNKNOWN));
        // X-sample-cooling-metric: the reason a cooldown of `wait` counts
        // under.
        let reason = |f: Failure, wait: Duration| {
            use super::super::CoolingReason as R;
            match f {
                Failure::Error(error_code::METHOD_UNKNOWN) => R::Unsupported,
                _ if wait == sampler::FIRST_FAILURE_BACKOFF => R::FirstFailure,
                Failure::Timeout => R::Timeout,
                Failure::Error(_) => R::Error,
            }
        };
        let counted = |a: &Actor, want: super::super::CoolingReason| {
            let by = a.sampler.cooling_by_reason();
            assert_eq!(by[want as usize], 1, "{want:?} in {by:?}");
            assert_eq!(by.iter().sum::<usize>(), 1, "{by:?}");
        };
        let short = sampler::FIRST_FAILURE_BACKOFF;
        let full = sampler::MAX_INTERVAL;
        for (escalate, failure, first, second) in [
            (true, Failure::Timeout, short, full),
            (true, Failure::Error(error_code::SERVER), short, full),
            (true, Failure::Error(error_code::GENERIC), short, full),
            (true, Failure::Error(error_code::METHOD_UNKNOWN), full, full),
            (false, Failure::Timeout, full, full),
            (false, Failure::Error(error_code::SERVER), full, full),
            (
                false,
                Failure::Error(error_code::METHOD_UNKNOWN),
                full,
                full,
            ),
        ] {
            let (mut a, sockets) = fixture();
            a.sampler = Sampler::new(false).with_escalation(escalate);
            let remote = SocketAddr::from(([127, 0, 0, 9], 7000));
            // Each round: sample the node, fail, and read its cooldown.
            let round = |a: &mut Actor, want: Duration| {
                let now = Instant::now();
                assert!(a.sampler.offer(candidate(remote), now));
                a.sample_tick(&sockets, now);
                let tid = a
                    .pending
                    .iter()
                    .find(|(_, p)| matches!(p.purpose, Purpose::Sample) && p.to == remote)
                    .map(|(t, _)| *t)
                    .expect("a sample sent");
                let before = Instant::now();
                match failure {
                    Failure::Timeout => {
                        a.cfg.query_timeout = Duration::ZERO;
                        a.maintain(&sockets);
                    }
                    Failure::Error(code) => {
                        let tid_bytes = tid.to_be_bytes();
                        let msg = Message {
                            transaction_id: &tid_bytes,
                            version: None,
                            ip: None,
                            read_only: false,
                            body: Body::Error(ErrorBody {
                                code,
                                message: b"no",
                            }),
                        };
                        a.on_response(&sockets, 0, &msg, None, remote);
                    }
                }
                let after = Instant::now();
                assert!(!a.pending.contains_key(&tid), "{failure:?}: settled");
                let until = a
                    .sampler
                    .restrictions(after)
                    .find(|(x, _)| *x == remote)
                    .map(|(_, u)| u)
                    .expect("cooling");
                assert!(
                    until >= before + want && until <= after + want,
                    "escalate {escalate}, {failure:?}: want {want:?}"
                );
                until
            };
            let until = round(&mut a, first);
            counted(&a, reason(failure, first));
            // The cooldown ends (on the paused clock); the next sample
            // fails the same way.
            tokio::time::advance(until - Instant::now()).await;
            a.sampler.prune(Instant::now());
            assert_eq!(a.sampler.restrictions(Instant::now()).count(), 0);
            assert_eq!(
                a.sampler.struck(),
                usize::from(escalate && failure_streaks(failure)),
                "{failure:?}: a streak kept"
            );
            round(&mut a, second);
            counted(&a, reason(failure, second));
            assert_eq!(a.stats.snapshot().sample_failures, 2);
        }
    }

    #[test]
    fn a_start_delay_and_wire_exhaustion_do_not_block_replies() {
        let (mut a, sockets) = fixture();
        let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = peer.local_addr().unwrap();
        a.sampler.offer(candidate(to), Instant::now());
        // A start held from sampling (a fixture's delay; production no
        // longer waits, CR-0w), with no restart proof.
        a.proof = Proof::new(
            None,
            None,
            Some(sampler::MAX_INTERVAL),
            sampler::MAX_INTERVAL + a.cfg.query_timeout,
            a.cfg.tick,
            Instant::now(),
        );
        a.sample_tick(&sockets, Instant::now());
        assert_eq!(a.sampler.frontier_len(), 1);
        assert!(a.pending.is_empty());
        a.tids.exhaust();
        assert_eq!(
            a.try_query(&sockets, 0, to, None, Method::Ping, Purpose::Ping),
            Sent::Throttled
        );
        assert!(a.pending.is_empty());
        let msg = Message {
            transaction_id: b"reply",
            version: None,
            ip: None,
            read_only: false,
            body: Body::Response(Response {
                id: a.ids[0],
                ..Default::default()
            }),
        };
        assert_eq!(a.send(&sockets, 0, to, &msg, true), Sent::Yes);
        assert_eq!(a.stats.snapshot().packets_out, 1);
    }

    /// X-dht-bep42-rejoin: a public address no BEP 42 id of the fixture
    /// fits, and the saved node a bootstrap asks.
    const REJOIN_PUBLIC: [u8; 4] = [93, 184, 216, 34];

    fn rejoin_neighbour() -> NodeInfo {
        NodeInfo {
            id: NodeId([0x55; 20]),
            addr: unbound(false, 21),
        }
    }

    /// Five distinct reporters agree on `ip`, the quorum; for a change of
    /// address, five more once the hold has passed.
    fn vote_rejoin(a: &mut Actor, ip: IpAddr) {
        for n in 1..=5u8 {
            a.on_external_ip(IpAddr::from([n, n, n, n]), SocketAddr::new(ip, 6881));
        }
        if a.external.current != Some(ip) {
            a.external.age(ExternalIp::HOLD);
            for n in 6..=10u8 {
                a.on_external_ip(IpAddr::from([n, n, n, n]), SocketAddr::new(ip, 6881));
            }
        }
        assert_eq!(a.external.current, Some(ip), "the vote reached a quorum");
    }

    /// Self-lookups (bootstrap-marked) for `target` that are running.
    fn self_lookups_for(a: &Actor, target: NodeId) -> usize {
        a.lookups
            .values()
            .filter(|l| l.bootstrap && l.target == target)
            .count()
    }

    /// The tids of `find_node` queries for `target` in flight.
    fn find_nodes_for(a: &Actor, target: NodeId) -> Vec<u64> {
        a.pending
            .iter()
            .filter(|(_, p)| {
                matches!(p.purpose, Purpose::Lookup(lid)
                    if a.lookups.get(&lid).is_some_and(|l| l.target == target && l.info_hash.is_none()))
            })
            .map(|(t, _)| *t)
            .collect()
    }

    /// A bootstrap from the saved neighbour; returns its query's tid.
    fn rejoin_bootstrap(a: &mut Actor, sockets: &[SendSocket]) -> u64 {
        a.start_bootstrap(sockets, vec![rejoin_neighbour()]);
        let tids = find_nodes_for(a, a.ids[0]);
        assert_eq!(tids.len(), 1, "the self-lookup asked the saved node");
        tids[0]
    }

    /// A node's health survives the table rebuild an id change makes.
    #[test]
    fn an_id_change_keeps_each_nodes_health() {
        let (mut a, _sockets) = fixture();
        let n = rejoin_neighbour();
        assert_eq!(
            a.families[0].table.insert(n, Contact::Response, 0),
            Inserted::Added
        );
        a.families[0].table.failed(&n.id, n.addr, 0);
        let old = a.ids[0];
        vote_rejoin(&mut a, IpAddr::from(REJOIN_PUBLIC));
        assert_ne!(a.ids[0], old, "the vote gave a new id");
        let moved = a.families[0].table.get(&n.id).expect("still in the table");
        assert_eq!((moved.failures, moved.last_response), (1, Some(0)));
    }

    #[test]
    fn an_id_change_mid_bootstrap_looks_up_the_new_id_once() {
        let (mut a, sockets) = fixture();
        let old = a.ids[0];
        let first = rejoin_bootstrap(&mut a, &sockets);
        vote_rejoin(&mut a, IpAddr::from(REJOIN_PUBLIC));
        let new = a.ids[0];
        assert_ne!(new, old, "the vote gave a new BEP 42 id");
        assert!(!a.bootstrapped, "mid-bootstrap");
        // The old self-lookup is still out: the rejoin waits for it.
        a.maintain(&sockets);
        assert_eq!(self_lookups_for(&a, new), 0);
        assert_eq!(self_lookups_for(&a, old), 1);
        // It ends with the neighbour in the rebuilt table: the bootstrap
        // settles, but no join is planned from the old neighbourhood.
        reply(&mut a, &sockets, first, vec![]);
        assert_eq!(self_lookups_for(&a, old), 0);
        assert!(a.bootstrapped && !a.families[0].table.is_empty());
        assert!(!a.join_planned[0] && a.join_refresh.is_none());
        // The next tick looks up the new id, from the rebuilt table.
        a.maintain(&sockets);
        assert_eq!(self_lookups_for(&a, new), 1);
        let rejoin = find_nodes_for(&a, new);
        assert_eq!(rejoin.len(), 1);
        assert_eq!(a.pending[&rejoin[0]].to, rejoin_neighbour().addr);
        // A repeated vote for the same address queues nothing more.
        vote_rejoin(&mut a, IpAddr::from(REJOIN_PUBLIC));
        a.on_external_ip(
            IpAddr::from([6, 6, 6, 6]),
            SocketAddr::new(REJOIN_PUBLIC.into(), 6881),
        );
        assert_eq!(a.ids[0], new);
        assert!(a.rejoin.iter().all(|r| !r));
        a.maintain(&sockets);
        assert_eq!(self_lookups_for(&a, new), 1, "one extra self-lookup only");
        // It ends with nodes: the join is planned once, around the new id.
        reply(&mut a, &sockets, rejoin[0], vec![]);
        assert_eq!(self_lookups_for(&a, new), 0);
        assert!(a.join_planned[0]);
        a.maintain(&sockets);
        assert_eq!(self_lookups_for(&a, new), 0, "no second self-lookup");
    }

    #[test]
    fn an_id_change_after_the_bootstrap_looks_up_the_new_id_and_rejoins() {
        let (mut a, sockets) = fixture();
        let old = a.ids[0];
        let first = rejoin_bootstrap(&mut a, &sockets);
        reply(&mut a, &sockets, first, vec![]);
        assert!(a.bootstrapped && a.join_planned[0]);
        vote_rejoin(&mut a, IpAddr::from(REJOIN_PUBLIC));
        let new = a.ids[0];
        assert_ne!(new, old);
        // The old id's join plan is dropped, to be planned for the new id.
        assert!(!a.join_planned[0] && a.join_refresh.is_none());
        a.maintain(&sockets);
        assert_eq!(self_lookups_for(&a, new), 1);
        let rejoin = find_nodes_for(&a, new);
        assert_eq!(rejoin.len(), 1);
        assert!(a.bootstrapped, "a rejoin doesn't reopen parking");
        a.maintain(&sockets);
        assert_eq!(self_lookups_for(&a, new), 1, "still one");
        reply(&mut a, &sockets, rejoin[0], vec![]);
        assert!(a.join_planned[0], "the join is planned for the new id");
    }

    #[test]
    fn an_exempt_or_fitting_address_looks_up_nothing() {
        let (mut a, sockets) = fixture();
        let first = rejoin_bootstrap(&mut a, &sockets);
        reply(&mut a, &sockets, first, vec![]);
        let ids = a.ids.clone();
        vote_rejoin(&mut a, IpAddr::from([192, 168, 1, 20]));
        assert_eq!(a.ids, ids, "an exempt address keeps the ids");
        assert!(a.rejoin.iter().all(|r| !r) && a.join_planned[0]);
        a.maintain(&sockets);
        assert!(a.lookups.values().all(|l| !l.bootstrap));
        assert!(find_nodes_for(&a, a.ids[0]).is_empty());
        // Ids that already fit a new public address are kept too.
        let public = IpAddr::from(REJOIN_PUBLIC);
        a.ids = secure_id::virtual_ids(&public, a.ids.len(), &mut StdRng::seed_from_u64(9));
        let ids = a.ids.clone();
        vote_rejoin(&mut a, public);
        assert_eq!(a.ids, ids, "fitting ids are kept");
        assert!(a.rejoin.iter().all(|r| !r) && a.join_planned[0]);
        a.maintain(&sockets);
        assert!(a.lookups.values().all(|l| !l.bootstrap));
    }

    #[test]
    fn a_re_bootstrap_stands_in_for_a_pending_rejoin() {
        let (mut a, sockets) = fixture();
        let old = a.ids[0];
        rejoin_bootstrap(&mut a, &sockets);
        vote_rejoin(&mut a, IpAddr::from(REJOIN_PUBLIC));
        let new = a.ids[0];
        assert!(a.rejoin[0], "waiting on the old self-lookup");
        // The neighbour is in the rebuilt table, so a duplicate self-lookup
        // would ask it and stay out rather than end at once.
        let now = a.now_secs();
        a.families[0]
            .table
            .insert(rejoin_neighbour(), Contact::Response, now);
        // rv-768 O-1: the old self-lookup ends at its deadline (scrape_tick),
        // and later in the same tick the thin-table re-bootstrap, which
        // passes no saved nodes, looks up the new id.
        let stale: Vec<u32> = a
            .lookups
            .iter()
            .filter(|(_, l)| l.bootstrap && l.target == old)
            .map(|(lid, _)| *lid)
            .collect();
        assert_eq!(stale.len(), 1);
        a.finish_lookup(stale[0]);
        a.start_bootstrap(&sockets, Vec::new());
        assert_eq!(self_lookups_for(&a, new), 1);
        assert_eq!(find_nodes_for(&a, new).len(), 1, "it asks the neighbour");
        assert!(
            a.rejoin.iter().all(|r| !r),
            "the re-bootstrap is the rejoin"
        );
        a.maintain(&sockets);
        assert_eq!(self_lookups_for(&a, new), 1, "no duplicate self-lookup");
        assert_eq!(find_nodes_for(&a, new).len(), 1);
    }

    #[test]
    fn a_rejoin_waits_for_room_under_max_lookups() {
        let (mut a, sockets) = fixture();
        let first = rejoin_bootstrap(&mut a, &sockets);
        reply(&mut a, &sockets, first, vec![]);
        // Maintenance lookups fill MAX_LOOKUPS (inserted, not driven).
        let mut fillers = Vec::new();
        while a.maintenance_lookups() < MAX_LOOKUPS {
            let target = NodeId([fillers.len() as u8 + 1; 20]);
            fillers.push(a.insert_lookup(0, target, &[], None, false, None));
        }
        vote_rejoin(&mut a, IpAddr::from(REJOIN_PUBLIC));
        let new = a.ids[0];
        a.maintain(&sockets);
        assert_eq!(self_lookups_for(&a, new), 0, "no room yet");
        assert!(a.rejoin[0], "kept, not lost");
        a.lookups.remove(&fillers[0]);
        a.maintain(&sockets);
        assert_eq!(self_lookups_for(&a, new), 1, "started once there's room");
        assert!(!a.rejoin[0]);
    }

    #[test]
    fn each_family_waits_only_for_its_own_old_self_lookup() {
        for v6_first in [false, true] {
            let (mut a, mut sockets) = fixture();
            // A v6 family with no node: its self-lookup ends at once. It
            // never sends, so its socket slot needs no IPv6 on the host.
            let placeholder = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            placeholder.set_nonblocking(true).unwrap();
            let (v6, v4) = if v6_first { (0, 1) } else { (1, 0) };
            sockets.insert(v6, SendSocket::Udp(placeholder));
            a.families.insert(
                v6,
                Family {
                    table: RoutingTable::new(a.ids[0], true),
                    ipv6: true,
                },
            );
            a.join_planned.insert(v6, false);
            a.rejoin.insert(v6, false);
            let first = rejoin_bootstrap(&mut a, &sockets);
            assert!(!a.lookups.values().any(|l| l.family == v6));
            vote_rejoin(&mut a, IpAddr::from(REJOIN_PUBLIC));
            let new = a.ids[0];
            // v6's rejoin starts (and ends at once, empty); v4's waits for
            // its old self-lookup, which keeps the bootstrap open.
            a.maintain(&sockets);
            assert!(!a.rejoin[v6] && a.rejoin[v4], "v6 first {v6_first}");
            assert!(!a.bootstrapped, "v6 first {v6_first}: not settled early");
            assert_eq!(self_lookups_for(&a, new), 0);
            reply(&mut a, &sockets, first, vec![]);
            assert!(a.bootstrapped);
            a.maintain(&sockets);
            assert!(!a.rejoin[v4]);
            let rejoin: Vec<_> = a
                .lookups
                .values()
                .filter(|l| l.bootstrap && l.target == new)
                .map(|l| l.family)
                .collect();
            assert_eq!(rejoin, vec![v4], "v6 first {v6_first}");
        }
    }

    #[test]
    fn external_ip_needs_a_quorum_of_distinct_reporters() {
        let mut e = ExternalIp::default();
        let me: IpAddr = "203.0.113.9".parse().unwrap();
        let at = |port| SocketAddr::new(me, port);
        // One reporter repeating itself never reaches quorum.
        for _ in 0..10 {
            assert_eq!(e.vote("1.1.1.1".parse().unwrap(), at(6881)), None);
        }
        // Nor do many hosts of one /24: one network, one vote.
        for i in 2..=200u8 {
            assert_eq!(e.vote(IpAddr::from([1, 1, 1, i]), at(6881)), None);
        }
        assert_eq!(e.tally().voters, 1);
        for i in 2..=4u8 {
            assert_eq!(e.vote(IpAddr::from([1, 1, i, 1]), at(6881)), None);
        }
        assert_eq!(e.tally().ip, None, "4 reporters are short of quorum");
        assert_eq!(e.tally().voters, 4);
        assert_eq!(e.vote("1.1.5.1".parse().unwrap(), at(40000)), Some(me));
        // No change reported twice.
        assert_eq!(e.vote("1.1.6.1".parse().unwrap(), at(6881)), None);
        // A minority liar doesn't flip it.
        let liar: SocketAddr = "198.51.100.1:1".parse().unwrap();
        for i in 10..13u8 {
            assert_eq!(e.vote(IpAddr::from([2, 2, i, 1]), liar), None);
        }
        assert_eq!(e.current, Some(me));
        assert_eq!(
            e.tally(),
            ExternalVotes {
                ip: Some(me),
                port: Some(6881),
                voters: 9,
                agreeing: 6,
            }
        );
    }

    #[test]
    fn the_tally_is_bounded_and_needs_a_majority() {
        let mut e = ExternalIp::default();
        // Thousands of reporters keep only the last WINDOW votes.
        for i in 0..5000u32 {
            let reporter = IpAddr::from((i << 8).to_be_bytes());
            let reported = SocketAddr::from(([10, 0, (i % 7) as u8, 1], 1));
            e.vote(reporter, reported);
        }
        let t = e.tally();
        assert_eq!(t.voters, ExternalIp::WINDOW);
        // Seven addresses split the votes: no majority, no address.
        assert_eq!((t.ip, t.port), (None, None));
        assert!(t.agreeing <= ExternalIp::WINDOW / 7 + 1);
        assert_eq!(ExternalIp::default().tally(), ExternalVotes::default());
    }

    #[test]
    fn families_are_tallied_apart_and_v6_votes_per_48() {
        let mut e = ExternalIp::default();
        let me4: SocketAddr = "203.0.113.9:6881".parse().unwrap();
        let me6: SocketAddr = "[2001:db8::9]:6881".parse().unwrap();
        // Many IPv6 hosts of one /48, across its /64s, are one voter.
        for i in 1..100u16 {
            let r = IpAddr::from([0x2001, 0xdb8, 1, i, 0, 0, 0, i]);
            e.vote(r, me6);
        }
        assert_eq!(ExternalIp::tally_of(&e.v6).voters, 1);
        // IPv6 reports don't dilute an IPv4 majority.
        for i in 1..=5u16 {
            e.vote(IpAddr::from([0x2001, 0xdb8, i + 1, 0, 0, 0, 0, 1]), me6);
        }
        for i in 1..=5u8 {
            e.vote(IpAddr::from([9, 9, i, 1]), me4);
        }
        let t = e.tally();
        assert_eq!((t.ip, t.voters, t.agreeing), (Some(me4.ip()), 5, 5));
        // Without an IPv4 majority, the IPv6 one is reported.
        let mut only6 = ExternalIp::default();
        for i in 1..=5u16 {
            only6.vote(IpAddr::from([0x2001, 0xdb8, i, 0, 0, 0, 0, 1]), me6);
        }
        assert_eq!(only6.tally().ip, Some(me6.ip()));
        // A v4-mapped report is the IPv4 address it maps.
        let mut mapped = ExternalIp::default();
        for i in 1..=5u8 {
            let at = if i % 2 == 0 {
                "[::ffff:203.0.113.9]:6881"
            } else {
                "203.0.113.9:6881"
            };
            mapped.vote(IpAddr::from([8, 8, i, 1]), at.parse().unwrap());
        }
        assert_eq!(
            (mapped.tally().ip, mapped.tally().agreeing),
            (Some(me4.ip()), 5)
        );
        // A v4-mapped reporter counts as its IPv4 network.
        assert_eq!(
            network("::ffff:1.2.3.4".parse().unwrap()),
            network("1.2.3.200".parse().unwrap())
        );
        assert_eq!(
            voter("::ffff:1.2.3.4".parse().unwrap()),
            voter("1.2.3.200".parse().unwrap())
        );
    }

    #[test]
    fn a_report_counts_only_from_its_own_family() {
        let me4: SocketAddr = "203.0.113.9:6881".parse().unwrap();
        let me6: SocketAddr = "[2001:db8::9]:6881".parse().unwrap();
        let mut e = ExternalIp::default();
        assert_eq!(e.vote("2001:db8:1::1".parse().unwrap(), me4), None);
        assert_eq!(e.vote("9.9.1.1".parse().unwrap(), me6), None);
        // A v4-mapped reporter is an IPv4 one.
        let mapped = IpAddr::from(std::net::Ipv4Addr::new(8, 8, 1, 1).to_ipv6_mapped());
        assert_eq!(e.vote(mapped, me6), None);
        assert_eq!(e.tally(), ExternalVotes::default());
        for i in 1..=5u8 {
            let mapped = IpAddr::from(std::net::Ipv4Addr::new(8, 8, i, 1).to_ipv6_mapped());
            e.vote(mapped, me4);
        }
        assert_eq!(e.current, Some(me4.ip()));
    }

    #[test]
    fn the_vote_converges_on_honest_reports_of_either_family() {
        let me4: SocketAddr = "203.0.113.9:6881".parse().unwrap();
        let me6: SocketAddr = "[2001:db8::9]:6881".parse().unwrap();
        let mut e = ExternalIp::default();
        let mut changed = vec![];
        for i in 1..=ExternalIp::QUORUM as u16 {
            changed.extend(e.vote(IpAddr::from([0x2400, i, 0, 0, 0, 0, 0, 1]), me6));
        }
        assert_eq!(changed, vec![me6.ip()]);
        for i in 1..=ExternalIp::QUORUM as u8 {
            changed.extend(e.vote(IpAddr::from([100, i, 0, 1]), me4));
        }
        assert_eq!(changed, vec![me6.ip()], "a change waits out the hold");
        e.age(ExternalIp::HOLD);
        for i in 1..=ExternalIp::QUORUM as u8 {
            changed.extend(e.vote(IpAddr::from([101, i, 0, 1]), me4));
        }
        // The IPv4 consensus is preferred once it exists.
        assert_eq!(changed, vec![me6.ip(), me4.ip()]);
    }

    #[test]
    fn a_new_address_is_adopted_once_the_hold_has_passed() {
        let old: SocketAddr = "203.0.113.9:6881".parse().unwrap();
        let new: SocketAddr = "198.51.100.7:6881".parse().unwrap();
        let t0 = Instant::now();
        let mut e = ExternalIp::default();
        for i in 1..=ExternalIp::QUORUM as u8 {
            e.vote_at(IpAddr::from([1, i, 0, 1]), old, t0);
        }
        assert_eq!(
            e.current,
            Some(old.ip()),
            "the first majority is adopted at once"
        );
        // The address really changes: every reporter now sees `new`.
        let mut at = t0;
        let mut adopted = None;
        for n in 0..200u32 {
            at += Duration::from_secs(10);
            let reporter = IpAddr::from([2, (n % 250) as u8, (n / 250) as u8, 1]);
            if e.vote_at(reporter, new, at).is_some() {
                adopted = Some(at);
                break;
            }
        }
        let adopted = adopted.expect("the new address is adopted");
        let waited = adopted - t0;
        assert!(
            waited >= ExternalIp::HOLD,
            "not before the hold: {waited:?}"
        );
        assert!(
            waited <= ExternalIp::HOLD + Duration::from_secs(4 * 60),
            "soon after it: {waited:?}"
        );
        assert_eq!(e.current, Some(new.ip()));
    }

    /// A reporter drawn from up to 48 /24s and 48 /48s (with many hosts
    /// and /64s each, and v4-mapped forms): more voter units than the
    /// window holds, with collisions and cross-family reports common.
    fn arb_reporter() -> impl Strategy<Value = IpAddr> {
        prop_oneof![
            (0..24u8, any::<u8>()).prop_map(|(net, host)| IpAddr::from([10, 1, net, host])),
            (0..24u8, any::<u8>()).prop_map(|(net, host)| IpAddr::from(
                std::net::Ipv4Addr::new(20, 1, net, host).to_ipv6_mapped()
            )),
            (0..48u16, any::<u16>(), any::<u16>()).prop_map(|(net, sub, host)| {
                IpAddr::from([0x2001, 0xdb8, net, sub, 0, 0, 0, host])
            }),
        ]
    }

    /// Mostly one address per family, so majorities form and shift.
    fn arb_reported() -> impl Strategy<Value = SocketAddr> {
        let v4 = |i| SocketAddr::from(([198, 51, 100, i], 6881));
        let v6 = |i| SocketAddr::from(([0x2001, 0xdb8, 0xffff, 0, 0, 0, 0, i], 6881));
        prop_oneof![
            4 => Just(v4(0)),
            1 => (1..3u8).prop_map(v4),
            4 => Just(v6(0)),
            1 => (1..3u16).prop_map(v6),
        ]
    }

    proptest! {
        /// `current` changes only to an address that, at that moment, is
        /// the latest report of at least QUORUM distinct voter units of its
        /// own family, and of more than half of the voters still in the
        /// window. Checked against a model built from the inputs alone.
        #[test]
        fn current_changes_only_with_a_same_family_majority(
            events in proptest::collection::vec((arb_reporter(), arb_reported()), 1..600)
        ) {
            let mut e = ExternalIp::default();
            // Per family: each voter unit's latest same-family report, in
            // arrival order.
            let mut latest: [Vec<(IpAddr, IpAddr)>; 2] = [vec![], vec![]];
            for (reporter, reported) in events {
                let r = reporter.to_canonical();
                let ip = reported.ip().to_canonical();
                if r.is_ipv4() == ip.is_ipv4() {
                    // The voter unit, computed apart from `voter`.
                    let unit = match r {
                        IpAddr::V4(v) => {
                            let [a, b, c, _] = v.octets();
                            IpAddr::from([a, b, c, 0])
                        }
                        IpAddr::V6(v) => {
                            let s = v.segments();
                            IpAddr::from([s[0], s[1], s[2], 0, 0, 0, 0, 0])
                        }
                    };
                    let fam = &mut latest[usize::from(ip.is_ipv6())];
                    fam.retain(|(u, _)| *u != unit);
                    fam.push((unit, ip));
                }
                if let Some(new) = e.vote(reporter, reported) {
                    let fam = &latest[usize::from(new.is_ipv6())];
                    let window = &fam[fam.len().saturating_sub(ExternalIp::WINDOW)..];
                    let agree = window.iter().filter(|(_, ip)| *ip == new).count();
                    prop_assert!(agree >= ExternalIp::QUORUM, "{new}: {agree}");
                    prop_assert!(agree * 2 > window.len(), "{new}: {agree}/{}", window.len());
                }
            }
        }
    }

    #[test]
    fn a_change_needs_quorum_reports_as_well_as_the_hold() {
        let old: SocketAddr = "203.0.113.9:6881".parse().unwrap();
        let new: SocketAddr = "198.51.100.7:6881".parse().unwrap();
        let t0 = Instant::now();
        let mut e = ExternalIp::default();
        for i in 1..=ExternalIp::QUORUM as u8 {
            e.vote_at(IpAddr::from([1, i, 0, 1]), old, t0);
        }
        // Enough reporters for a majority of the window: `new` leads from
        // the last of these, its first report as challenger.
        let mut n = 0u8;
        let mut vote = |e: &mut ExternalIp, at| {
            n += 1;
            e.vote_at(IpAddr::from([2, n, 0, 1]), new, at)
        };
        for _ in 0..=ExternalIp::QUORUM {
            assert_eq!(vote(&mut e, t0), None);
        }
        assert_eq!(e.challenger.map(|c| (c.0, c.2)), Some((new.ip(), 1)));
        // Long past the hold, it still needs QUORUM reports in all.
        let late = t0 + ExternalIp::HOLD * 3;
        for _ in 2..ExternalIp::QUORUM {
            assert_eq!(vote(&mut e, late), None, "short of the quorum");
        }
        assert_eq!(vote(&mut e, late), Some(new.ip()), "the QUORUM-th report");
    }

    #[test]
    fn a_runs_first_majority_replaces_a_restored_address_at_once() {
        let saved: IpAddr = "203.0.113.9".parse().unwrap();
        let now4: SocketAddr = "198.51.100.7:6881".parse().unwrap();
        let mut e = ExternalIp {
            current: Some(saved),
            ..ExternalIp::default()
        };
        let mut changed = vec![];
        for i in 1..=ExternalIp::QUORUM as u8 {
            changed.extend(e.vote(IpAddr::from([1, i, 0, 1]), now4));
        }
        assert_eq!(changed, vec![now4.ip()]);
        // Restored IPv4, now reached over IPv6 only: adopted at once too.
        let now6: SocketAddr = "[2001:db8::9]:6881".parse().unwrap();
        let mut e = ExternalIp {
            current: Some(saved),
            ..ExternalIp::default()
        };
        let mut changed = vec![];
        for i in 1..=ExternalIp::QUORUM as u16 {
            changed.extend(e.vote(IpAddr::from([0x2400, i, 0, 0, 0, 0, 0, 1]), now6));
        }
        assert_eq!(changed, vec![now6.ip()]);
        // A first majority that confirms the restored address changes nothing
        // and settles the run: a later change waits out the hold.
        let mut e = ExternalIp {
            current: Some(saved),
            ..ExternalIp::default()
        };
        let me = SocketAddr::new(saved, 6881);
        for i in 1..=ExternalIp::QUORUM as u8 {
            assert_eq!(e.vote(IpAddr::from([1, i, 0, 1]), me), None);
        }
        for i in 1..=2 * ExternalIp::QUORUM as u8 {
            assert_eq!(e.vote(IpAddr::from([2, i, 0, 1]), now4), None);
        }
        assert_eq!(e.current, Some(saved));
    }

    proptest! {
        /// Whatever arrives, and however fast: after the first address is
        /// adopted, changes are at least HOLD apart, and an IPv4 address
        /// is never replaced by an IPv6 one.
        #[test]
        fn changes_are_held_apart_and_never_leave_ipv4(
            events in proptest::collection::vec((arb_reporter(), arb_reported(), 0u64..120), 1..800)
        ) {
            let mut e = ExternalIp::default();
            let mut at = Instant::now();
            let mut last: Option<(IpAddr, Instant)> = None;
            for (reporter, reported, secs) in events {
                at += Duration::from_secs(secs);
                if let Some(new) = e.vote_at(reporter, reported, at) {
                    if let Some((old, when)) = last {
                        prop_assert!(at - when >= ExternalIp::HOLD, "{old} -> {new} too soon");
                        prop_assert!(!(old.is_ipv4() && new.is_ipv6()), "{old} -> {new}");
                    }
                    last = Some((new, at));
                }
            }
        }
    }

    #[test]
    fn unsolicited_sources_are_distinct_networks_and_bounded() {
        let mut u = UnsolicitedFrom::default();
        let t0 = Instant::now();
        // Many hosts of one /24 are one source, at its latest query.
        for i in 1..50u8 {
            u.note(IpAddr::from([5, 5, 5, i]), t0);
        }
        u.note("5.5.5.1".parse().unwrap(), t0 + Duration::from_secs(5));
        assert_eq!(u.ages(t0 + Duration::from_secs(5)), vec![Duration::ZERO]);
        // Bounded: the oldest networks make room for new ones.
        for i in 0..200u32 {
            let t = t0 + Duration::from_secs(10 + u64::from(i));
            u.note(IpAddr::from((i << 8 | 0x0a00_0000).to_be_bytes()), t);
        }
        let ages = u.ages(t0 + Duration::from_secs(300));
        assert_eq!(ages.len(), UNSOLICITED_SOURCES);
        assert!(ages.iter().all(|a| *a <= Duration::from_secs(300 - 146)));
    }

    #[test]
    fn contact_keys_keep_families_and_addresses_apart() {
        let v4 = contact_key("1.2.3.4".parse().unwrap());
        let v6 = contact_key("::1.2.3.4".parse().unwrap());
        assert_ne!(v4, v6);
        assert_ne!(v4, contact_key("1.2.3.5".parse().unwrap()));
        let mut f = SeenFilter::new(100, 0.01);
        f.insert(&v4);
        assert!(f.contains(&v4));
        assert!(!f.contains(&v6));
    }

    #[test]
    fn token_bucket_refills_at_rate() {
        let t0 = Instant::now();
        let mut b = TokenBucket::new(10, t0);
        let taken = (0..20).filter(|_| b.try_take(t0)).count();
        assert_eq!(taken, 10, "starts full at one second's worth");
        assert!(!b.try_take(t0));
        assert!(b.try_take(t0 + Duration::from_millis(150)));
    }

    /// At Low, scrapes get 50 × 10% / 20 = 0.25 lookups a second: the
    /// bucket must still hold a whole token, or no scrape would ever start.
    #[test]
    fn slow_scrape_budget_still_starts_lookups() {
        let t0 = Instant::now();
        let per_sec = 50.0 * SCRAPE_SHARE / QUERIES_PER_SCRAPE;
        let mut b = TokenBucket::with_burst(per_sec, per_sec, t0);
        assert!(b.try_take(t0));
        assert!(!b.try_take(t0 + Duration::from_secs(3)));
        assert!(b.try_take(t0 + Duration::from_secs(4)));
    }
}

/// CR-0d at the wire: a run samples real peers with mixed intervals and
/// stops cleanly; the next run resumes and, on a paused clock, no peer
/// receives a `sample_infohashes` before its restored deadline (§6 item 6).
#[cfg(test)]
mod restart_wire {
    use super::*;
    use crate::restart::{Clock, Found};
    use rand::SeedableRng;
    use tokio::time::advance;

    #[derive(Debug)]
    struct SimClock {
        base: Duration,
        start: Instant,
    }

    impl Clock for SimClock {
        fn wall(&self) -> Duration {
            self.base + Instant::now().duration_since(self.start)
        }
        fn mono(&self) -> Instant {
            Instant::now()
        }
    }

    fn node(dir: &std::path::Path, clock: &Arc<SimClock>) -> (Actor, Vec<SendSocket>) {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let addr = socket.local_addr().unwrap();
        let cfg = Config {
            bind: vec![addr],
            bootstrap: vec![],
            allow_private: true,
            state_path: Some(dir.join("data").join("dht-state.bin")),
            restart: Some(super::super::RestartConfig {
                witness_dir: Some(dir.join("witness")),
                clock: clock.clone(),
                inline_io: true,
            }),
            ..Default::default()
        };
        let actor = Actor::new(
            cfg,
            Arc::new(Stats::default()),
            vec![addr],
            None,
            vec![],
            None,
            Instant::now(),
            StdRng::seed_from_u64(3),
        );
        (actor, vec![SendSocket::Udp(socket)])
    }

    /// `sample_infohashes` datagrams each peer has received from `from`
    /// since last asked, filtered by [`super::tests::sample_from`].
    fn samples_received(peers: &[std::net::UdpSocket], from: SocketAddr) -> Vec<usize> {
        let mut buf = [0u8; 2048];
        peers
            .iter()
            .map(|p| {
                let mut n = 0;
                while let Ok((len, src)) = p.recv_from(&mut buf) {
                    if super::tests::sample_from(&buf[..len], src, from).is_some() {
                        n += 1;
                    }
                }
                n
            })
            .collect()
    }

    /// [`samples_received`], read until each peer has received at least
    /// `want[i]`: loopback delivery isn't instant, so a single read can
    /// miss a datagram that was sent. Panics after 10 s with what it saw.
    ///
    /// The deadline is `std::time::Instant`: the test's tokio clock is
    /// paused, so its time doesn't pass while we wait. Between reads it
    /// calls `yield_now`, not a tokio sleep, which would auto-advance the
    /// paused clock while the datagrams arrive.
    fn wait_for_samples(
        peers: &[std::net::UdpSocket],
        from: SocketAddr,
        want: &[usize],
    ) -> Vec<usize> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut got = vec![0; peers.len()];
        loop {
            for (g, n) in got.iter_mut().zip(samples_received(peers, from)) {
                *g += n;
            }
            if got.iter().zip(want).all(|(g, w)| g >= w) {
                return got;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "samples still missing after 10 s: got {got:?}, want {want:?}"
            );
            std::thread::yield_now();
        }
    }

    /// The `sample_infohashes` queries to each of `peers` that `a` has
    /// pending and `before` doesn't hold: what this turn sent them.
    fn sent_since(a: &Actor, before: &Set<u64>, peers: &[SocketAddr]) -> Vec<usize> {
        let mut sent = vec![0; peers.len()];
        for (tid, p) in &a.pending {
            if matches!(p.purpose, Purpose::Sample)
                && !before.contains(tid)
                && let Some(i) = peers.iter().position(|q| *q == p.to)
            {
                sent[i] += 1;
            }
        }
        sent
    }

    fn sample_tids(a: &Actor) -> Set<u64> {
        a.pending
            .iter()
            .filter(|(_, p)| matches!(p.purpose, Purpose::Sample))
            .map(|(t, _)| *t)
            .collect()
    }

    /// One maintenance turn with every peer offered as a candidate.
    fn turn(a: &mut Actor, sockets: &[SendSocket], peers: &[SocketAddr]) {
        for p in peers {
            a.sampler.offer(
                NodeInfo {
                    id: NodeId([42; 20]),
                    addr: *p,
                },
                Instant::now(),
            );
        }
        a.maintain(sockets);
    }

    #[tokio::test(start_paused = true)]
    async fn no_restored_peer_is_sampled_before_its_deadline() {
        let root = std::env::temp_dir().join(format!("lodestar-wire-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        let clock = Arc::new(SimClock {
            base: Duration::from_secs(1_700_000_000),
            start: Instant::now(),
        });
        let peer_sockets: Vec<std::net::UdpSocket> = (0..40)
            .map(|_| {
                let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
                s.set_nonblocking(true).unwrap();
                s
            })
            .collect();
        let peers: Vec<SocketAddr> = peer_sockets
            .iter()
            .map(|s| s.local_addr().unwrap())
            .collect();

        // Run 1: a first start samples at once (CR-0w): sample every peer
        // once and give each a different interval, 1 min to 6 h.
        let (mut a, sockets) = node(&root, &clock);
        let from = a.cfg.bind[0];
        // What the actor sent, from its own pending queries, then read off
        // the wire once all of it has arrived.
        let mut sent = vec![0; peers.len()];
        for _ in 0..20 {
            let before = sample_tids(&a);
            turn(&mut a, &sockets, &peers);
            for (s, n) in sent.iter_mut().zip(sent_since(&a, &before, &peers)) {
                *s += n;
            }
            advance(a.cfg.tick).await;
        }
        assert!(
            sent.iter().all(|&n| n == 1),
            "each sampled once: sent {sent:?}"
        );
        let got = wait_for_samples(&peer_sockets, from, &sent);
        assert_eq!(got, sent, "each sample sent arrived once");
        let tids: Vec<(u64, SocketAddr)> = a
            .pending
            .iter()
            .filter(|(_, p)| matches!(p.purpose, Purpose::Sample))
            .map(|(t, p)| (*t, p.to))
            .collect();
        for (i, (tid, to)) in tids.into_iter().enumerate() {
            // The last few stay in flight: they're sealed for the horizon.
            if i >= peers.len() - 4 {
                continue;
            }
            let wait = Duration::from_secs(60 + (i as u64) * 547);
            a.take_pending(tid);
            assert!(a.sampler.complete(to, tid, wait, Instant::now()));
        }
        // 960 more restrictions on addresses with no socket behind them,
        // made as a run's own samples would be, for 1,000 in all (§6.6).
        // Their sends are read from the actor's own pending queries.
        let synthetic: Vec<SocketAddr> = (0..960u32)
            .map(|i| SocketAddr::from(([127, 0, 3 + (i / 250) as u8, (i % 250) as u8 + 1], 7000)))
            .collect();
        for (i, s) in synthetic.iter().enumerate() {
            let token = 1 << 40 | i as u64;
            assert!(a.sampler.reserve(*s, token, Instant::now()));
            let wait = Duration::from_secs(60 + (i as u64 * 22) % 21_500);
            assert!(a.sampler.complete(*s, token, wait, Instant::now()));
        }
        let stop = Instant::now();
        a.finish().unwrap();
        // The truth: run 1's table at the stop, after S8 sealed what was
        // still in flight. Some samples timed out during run 1 and cool
        // for 6 h from their timeout; the rest have their interval.
        let truth: Map<SocketAddr, Instant> = a.sampler.restrictions(stop).collect();
        assert_eq!(
            truth.len(),
            peers.len() + synthetic.len(),
            "1,000 restrictions"
        );

        // Run 2, a minute later: resumes, and the wire shows every
        // restriction held to the instant.
        advance(Duration::from_secs(60)).await;
        let (mut b, sockets) = node(&root, &clock);
        let from = b.cfg.bind[0];
        b.maintain(&sockets);
        assert_eq!(b.proof.reason(), crate::restart::Reason::Resumed);
        let sealed = stop + sampler::MAX_INTERVAL + b.cfg.query_timeout;
        let deadline = |p: &SocketAddr| truth[p];
        let mut first_seen: Map<SocketAddr, Instant> = Map::default();
        // What the resume's own turn sent, read before the clock moves.
        let resumed = sent_since(&b, &Set::default(), &peers);
        for (i, n) in wait_for_samples(&peer_sockets, from, &resumed)
            .into_iter()
            .enumerate()
        {
            if n > 0 {
                first_seen.entry(peers[i]).or_insert(Instant::now());
            }
        }
        let step = Duration::from_secs(30);
        let end = sealed + Duration::from_secs(120);
        let everyone: Vec<SocketAddr> = peers.iter().chain(&synthetic).copied().collect();
        while Instant::now() < end {
            let before = sample_tids(&b);
            turn(&mut b, &sockets, &everyone);
            for p in b.pending.values() {
                if matches!(p.purpose, Purpose::Sample) && synthetic.contains(&p.to) {
                    first_seen.entry(p.to).or_insert(Instant::now());
                }
            }
            // Answer nothing: timed-out samples back off, which only delays
            // later ones. Every datagram this turn sent is read before the
            // clock moves, so each is seen at the step that sent it.
            let sent = sent_since(&b, &before, &peers);
            for (i, n) in wait_for_samples(&peer_sockets, from, &sent)
                .into_iter()
                .enumerate()
            {
                if n > 0 {
                    first_seen.entry(peers[i]).or_insert(Instant::now());
                }
            }
            advance(step).await;
        }
        for p in &everyone {
            let seen = first_seen.get(p).copied();
            let due = deadline(p);
            assert!(
                seen.is_none_or(|t| t >= due),
                "{p} sampled at {:?}, before its deadline {:?}",
                seen.map(|t| t.duration_since(stop)),
                due.duration_since(stop)
            );
            assert!(
                seen.is_some(),
                "{p} was never sampled again after its deadline"
            );
        }
        let counts = b.sampler.restored_counts();
        assert_eq!(counts.0, 0, "every restored restriction has expired");
        assert!(counts.1 > 0, "restored restrictions turned candidates away");
        // Those already over at the restart weren't seeded (one here).
        let restored = b.stats.restart_obligations_restored.load(Ordering::Relaxed);
        assert!(restored >= 990, "{restored}");
        assert_eq!(counts.2, restored, "each restored one expired unsampled");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn marker_bytes(root: &std::path::Path) -> Vec<u8> {
        std::fs::read(root.join("data").join(crate::restart::MARKER_FILE)).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_paused_run_invalidates_writes_nothing_more_and_commits() {
        // §6.14: a start in the paused state still invalidates before any
        // sample; ticks while paused write nothing; a shutdown while paused
        // commits.
        let root = std::env::temp_dir().join(format!("lodestar-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        let clock = Arc::new(SimClock {
            base: Duration::from_secs(1_700_000_000),
            start: Instant::now(),
        });
        let (mut a, sockets) = node(&root, &clock);
        a.paused = true;
        a.maintain(&sockets);
        let Found::Ok(m) = crate::restart::read_marker(&root.join("data")) else {
            panic!("the marker is written before any sample")
        };
        assert_eq!(m.state, crate::restart::MarkerState::Dirty);
        let dirty = marker_bytes(&root);
        for _ in 0..30 {
            advance(Duration::from_secs(60)).await;
            a.maintain(&sockets);
        }
        assert_eq!(marker_bytes(&root), dirty, "a pause writes nothing");
        a.finish().unwrap();
        let Found::Ok(m) = crate::restart::read_marker(&root.join("data")) else {
            panic!()
        };
        assert!(matches!(m.state, crate::restart::MarkerState::Clean { .. }));
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
#[path = "hint_tests.rs"]
mod hint_tests;

#[cfg(test)]
#[path = "stream_tests.rs"]
mod stream_tests;

#[cfg(test)]
#[path = "prefix_tests.rs"]
mod prefix_tests;

#[cfg(test)]
#[path = "shard_tests.rs"]
mod shard_tests;

#[cfg(test)]
#[path = "join_tests.rs"]
mod join_tests;

#[cfg(test)]
#[path = "rebootstrap_tests.rs"]
mod rebootstrap_tests;

#[cfg(test)]
#[path = "verify_tests.rs"]
mod verify_tests;

#[cfg(test)]
#[path = "limit_tests.rs"]
mod limit_tests;

#[cfg(test)]
#[path = "reply_tests.rs"]
mod reply_tests;

#[cfg(test)]
#[path = "ledger_tests.rs"]
mod ledger_tests;

#[cfg(test)]
#[path = "lookup_end_tests.rs"]
mod lookup_end_tests;

#[cfg(test)]
#[path = "soft_timeout_tests.rs"]
mod soft_timeout_tests;

#[cfg(test)]
#[path = "preset_slots_tests.rs"]
mod preset_slots_tests;

#[cfg(test)]
#[path = "budget_tests.rs"]
mod budget_tests;

#[cfg(test)]
#[path = "held_tests.rs"]
mod held_tests;

/// X-stop-source-timeout: a stop while the bootstrap names are looked up,
/// the lookups themselves, and the nodes an offline run keeps.
#[cfg(test)]
mod stop_tests {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use super::tests::{UNBOUND, unbound};
    use super::*;

    /// A started run's task.
    type Run = tokio::task::JoinHandle<Result<(), StateError>>;

    /// A fresh directory for one test's state file.
    fn dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lodestar-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The state a previous run saved: one id and one node.
    fn saved() -> State {
        State {
            ids: vec![NodeId([7; 20])],
            external_ip: None,
            nodes: vec![NodeInfo {
                id: NodeId([9; 20]),
                addr: unbound(false, UNBOUND),
            }],
            iface: None,
        }
    }

    /// Starts the actor on a loopback socket with `lookup` for its names
    /// (answered within `lookup_timeout`), `bootstrap` for its routers and
    /// the state at `path`; returns its task, its stop and its stats.
    fn start_with(
        path: Option<&std::path::Path>,
        bootstrap: Vec<String>,
        lookup: Arc<LookupFn>,
        lookup_timeout: Duration,
    ) -> (Run, watch::Sender<bool>, Arc<Stats>, SocketAddr) {
        let cfg = Config {
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            bootstrap,
            state_path: path.map(std::path::Path::to_path_buf),
            // The routers and the saved node are on loopback.
            allow_private: true,
            ..Config::default()
        };
        let (recv, send) = super::super::bind(cfg.bind[0], None).unwrap();
        let addr = recv.local_addr().unwrap();
        let sockets = vec![(RecvSocket::Udp(recv), SendSocket::Udp(send))];
        let stats = Arc::new(Stats::default());
        let (_commands, command_rx) = mpsc::channel(8);
        let (stop, stop_rx) = watch::channel(false);
        let rng = <StdRng as rand::SeedableRng>::seed_from_u64(1);
        let task = tokio::spawn(run_with(
            cfg,
            sockets,
            rng,
            Arc::clone(&stats),
            command_rx,
            stop_rx,
            None,
            lookup,
            lookup_timeout,
        ));
        (task, stop, stats, addr)
    }

    /// [`start_with`] with four names to look up and the state at `path`.
    fn start(
        path: &std::path::Path,
        lookup: Arc<LookupFn>,
        lookup_timeout: Duration,
    ) -> (Run, watch::Sender<bool>, Arc<Stats>) {
        let names = ["a.invalid:1", "b.invalid:2", "c.invalid:3", "d.invalid:4"];
        let (task, stop, stats, _) = start_with(
            Some(path),
            names.map(String::from).to_vec(),
            lookup,
            lookup_timeout,
        );
        (task, stop, stats)
    }

    /// Polls `done` every 10 ms for at most 10 s.
    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// X-capacity-source-by-pool-reason: an asked request still in the
    /// command channel when the run stops closes its admission and returns
    /// its permit as a shutdown, as an unasked one does, and counts no ask.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn asked_requests_queued_at_shutdown_return_their_permits() {
        use super::super::stream::LookupSession;
        use super::super::{AskClass, AskKind};
        use tokio::sync::Semaphore;
        let sem = Arc::new(Semaphore::new(2));
        let permit = || Some(sem.clone().try_acquire_owned().unwrap());
        let (commands, command_rx) = mpsc::channel(8);
        let (peers, mut peers_rx) = oneshot::channel();
        let ask = Ask::Pool(AskKind::Retry, AskClass::Interactive);
        commands
            .try_send(Command::RequestPeersAsked(
                InfoHash([1; 20]),
                peers,
                permit(),
                ask,
            ))
            .unwrap();
        let (session, mut session_rx) = oneshot::channel::<Option<LookupSession>>();
        commands
            .try_send(Command::RequestSessionAsked(
                InfoHash([2; 20]),
                Box::new(session),
                permit(),
                ask,
            ))
            .unwrap();
        assert_eq!(sem.available_permits(), 0);
        let cfg = Config {
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            bootstrap: Vec::new(),
            state_path: None,
            allow_private: true,
            ..Config::default()
        };
        let (recv, send) = super::super::bind(cfg.bind[0], None).unwrap();
        let sockets = vec![(RecvSocket::Udp(recv), SendSocket::Udp(send))];
        let stats = Arc::new(Stats::default());
        // Stopped before it runs: the run goes straight to its drain.
        let (_stop, stop_rx) = watch::channel(true);
        let lookup: Arc<LookupFn> = Arc::new(|_: &str| Err(std::io::Error::other("no network")));
        let task = tokio::spawn(run_with(
            cfg,
            sockets,
            <StdRng as rand::SeedableRng>::seed_from_u64(1),
            Arc::clone(&stats),
            command_rx,
            stop_rx,
            None,
            lookup,
            Duration::from_secs(60),
        ));
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the run ends at the stop")
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                peers_rx.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ),
            "the admission closed"
        );
        assert!(
            matches!(
                session_rx.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ),
            "the session admission closed"
        );
        assert_eq!(sem.available_permits(), 2, "every permit came back");
        let s = stats.snapshot();
        assert_eq!(s.peer_permit_returns[PermitReturn::Shutdown as usize], 2);
        assert_eq!(s.peer_capacity_rejections_by_ask, [0; Ask::ALL.len()]);
        drop(commands);
    }

    /// X-vpn-node-id-reset: a run on another crawl interface than the one
    /// its state was saved under (none counts as one) doesn't reuse the
    /// saved ids, address or nodes: they were learned on the other route,
    /// and a BEP 42 id made for that route's address would tie the two
    /// together. The same interface keeps them. The run saves under its own
    /// binding either way.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_state_from_another_crawl_interface_is_not_reused() {
        use crate::state::Binding;
        use lodestar_network_policy::iface::{Guard, Interface, Link};

        let up = |name: &str| {
            Guard::with_probe(Interface::parse(name).unwrap(), |_| {
                Ok(Link {
                    index: None,
                    addrs: vec![IpAddr::from([127, 0, 0, 1])],
                })
            })
        };
        let pin = |name: &str| Some(Binding::of(&Interface::parse(name).unwrap()));
        // An address the saved ids are valid for, so a kept state would be
        // used as saved.
        let ip = IpAddr::from([203, 0, 113, 7]);
        let mut rng = <StdRng as rand::SeedableRng>::seed_from_u64(7);
        let ids = secure_id::virtual_ids(&ip, 1, &mut rng);
        // (case, saved under, this run's interface, kept)
        let cases: [(&str, Option<Binding>, Option<&str>, bool); 6] = [
            ("unpinned, then pinned", None, Some("wg0"), false),
            ("unpinned, then unpinned", None, None, true),
            ("pinned, then the same pin", pin("wg0"), Some("wg0"), true),
            ("pin A, then pin B", pin("wg0"), Some("wg1"), false),
            ("pinned, then unpinned", pin("wg0"), None, false),
            ("an older file, then pinned", None, Some("wg0"), false),
        ];
        // X-vpn-logs: each start that drops the state says so once. The
        // count is process-wide; no other test in this binary loads a
        // state saved on another binding.
        let dropped = || crate::log_events::STATE_OTHER_INTERFACE::EVENT.count();
        for (case, was, now, kept) in cases {
            let logged = dropped();
            let root = dir("iface-reset");
            let path = root.join("dht-state.bin");
            let before = State {
                ids: ids.clone(),
                external_ip: Some(ip),
                iface: was,
                ..saved()
            };
            if case.starts_with("an older file") {
                // Byte for byte what a version without bindings wrote.
                let mut old = b"d3:ids20:".to_vec();
                old.extend(ids[0].0);
                old.extend(b"2:ip4:");
                old.extend([203, 0, 113, 7]);
                old.extend(b"5:nodes0:6:nodes60:1:vi1ee");
                std::fs::write(&path, &old).unwrap();
                assert_eq!(State::load(&path).unwrap().unwrap().ids, ids, "{case}");
            } else {
                before.save(&path).unwrap();
            }
            let cfg = Config {
                bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
                bootstrap: Vec::new(),
                state_path: Some(path.clone()),
                virtual_ids: 1,
                allow_private: true,
                guard: now.map(up),
                ..Config::default()
            };
            let (recv, send) = super::super::bind(cfg.bind[0], None).unwrap();
            let sockets = vec![(RecvSocket::Udp(recv), SendSocket::Udp(send))];
            let (snap_tx, snap_rx) = oneshot::channel();
            let (commands, command_rx) = mpsc::channel(8);
            commands.try_send(Command::Snapshot(snap_tx)).unwrap();
            let (stop, stop_rx) = watch::channel(false);
            let lookup: Arc<LookupFn> = Arc::new(|_: &str| Err(std::io::Error::other("none")));
            let task = tokio::spawn(run_with(
                cfg,
                sockets,
                <StdRng as rand::SeedableRng>::seed_from_u64(1),
                Arc::new(Stats::default()),
                command_rx,
                stop_rx,
                None,
                lookup,
                Duration::from_secs(1),
            ));
            let snap = tokio::time::timeout(Duration::from_secs(10), snap_rx)
                .await
                .expect("the run answers a snapshot")
                .unwrap();
            stop.send(true).unwrap();
            tokio::time::timeout(Duration::from_secs(10), task)
                .await
                .expect("the run ends at the stop")
                .unwrap()
                .unwrap();
            let after = State::load(&path).unwrap().expect("the state is saved");
            if kept {
                assert_eq!(snap.ids, ids, "{case}: the saved id is used");
                assert_eq!(snap.external_ip, Some(ip), "{case}");
                assert_eq!(after.ids, ids, "{case}");
                assert_eq!(
                    after.nodes,
                    saved().nodes,
                    "{case}: the saved nodes are kept"
                );
            } else {
                assert_ne!(snap.ids, ids, "{case}: a fresh id");
                assert_eq!(snap.external_ip, None, "{case}: no saved address");
                assert_ne!(after.ids, ids, "{case}");
                assert_eq!(after.external_ip, None, "{case}");
                assert!(after.nodes.is_empty(), "{case}: no saved nodes");
            }
            assert_eq!(
                after.iface,
                now.and_then(pin),
                "{case}: saved as this run's"
            );
            assert_eq!(
                dropped() - logged,
                u64::from(!kept),
                "{case}: the dropped state is logged once, a kept one never"
            );
            drop(commands);
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_while_a_name_is_looked_up_ends_the_run_and_keeps_the_saved_nodes() {
        let root = dir("stop-lookup");
        let path = root.join("dht-state.bin");
        saved().save(&path).unwrap();
        // A resolver with no network: no lookup answers until the test
        // ends (the gate's sender is dropped).
        let (gate_tx, gate) = std::sync::mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let asked = Arc::new(AtomicUsize::new(0));
        let lookup: Arc<LookupFn> = Arc::new({
            let asked = Arc::clone(&asked);
            move |_: &str| {
                asked.fetch_add(1, Ordering::SeqCst);
                let _ = gate.lock().map(|g| g.recv());
                Err(std::io::Error::other("no network"))
            }
        });
        // A lookup timeout far past the 10 s the stop gets: a stop that
        // waited for the lookups wouldn't end in time.
        let (task, stop, _) = start(&path, lookup, Duration::from_secs(60));
        until("the names are looked up", || {
            asked.load(Ordering::SeqCst) > 0
        })
        .await;
        stop.send(true).unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the run ends at the stop, not after its lookups");
        ended.unwrap().unwrap();
        let kept = State::load(&path).unwrap().expect("the state is saved");
        assert_eq!(kept.nodes, saved().nodes, "the saved nodes are kept");
        assert_eq!(kept.ids[0], saved().ids[0], "the saved id is kept");
        drop(gate_tx);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_offline_run_that_heard_from_no_node_keeps_the_saved_nodes() {
        let root = dir("stop-offline");
        let path = root.join("dht-state.bin");
        saved().save(&path).unwrap();
        // Every name resolves to a port nothing listens on.
        let lookup: Arc<LookupFn> = Arc::new(|_: &str| Ok(vec![unbound(false, UNBOUND)]));
        let (task, stop, stats) = start(&path, lookup, LOOKUP_TIMEOUT);
        // In its loop, asking the routers and the saved node.
        until("a query goes out", || {
            stats.queries_out.load(Ordering::Relaxed) > 0
        })
        .await;
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the run ends at the stop")
            .unwrap()
            .unwrap();
        let kept = State::load(&path).unwrap().expect("the state is saved");
        assert_eq!(
            kept.nodes,
            saved().nodes,
            "not replaced with an empty table"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_run_that_heard_a_node_saves_its_own_table() {
        let root = dir("stop-heard");
        let path = root.join("dht-state.bin");
        saved().save(&path).unwrap();
        let no_lookup: Arc<LookupFn> = Arc::new(|host: &str| panic!("looked up {host}"));
        // A second node on loopback, the first one's only router.
        let (router_task, router_stop, _, router) =
            start_with(None, Vec::new(), Arc::clone(&no_lookup), LOOKUP_TIMEOUT);
        let (task, stop, stats, _) = start_with(
            Some(&path),
            vec![router.to_string()],
            no_lookup,
            LOOKUP_TIMEOUT,
        );
        until("the router answers", || {
            stats.answered.load(Ordering::Relaxed) > 0
        })
        .await;
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the run ends at the stop")
            .unwrap()
            .unwrap();
        router_stop.send(true).unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(10), router_task).await;
        let kept = State::load(&path).unwrap().expect("the state is saved");
        assert!(
            kept.nodes.iter().any(|n| n.addr == router),
            "the node it heard is saved: {:?}",
            kept.nodes
        );
        assert!(
            !kept.nodes.contains(&saved().nodes[0]),
            "the saved node that never answered isn't: {:?}",
            kept.nodes
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_names_are_looked_up_at_once_and_keep_their_order() {
        let hosts = ["a.invalid:1", "b.invalid:2", "c.invalid:3", "d.invalid:4"].map(String::from);
        // Each lookup answers only once all four are in flight, so one
        // after another would time out with nothing.
        let barrier = Arc::new(std::sync::Barrier::new(hosts.len()));
        let lookup: Arc<LookupFn> = Arc::new(move |host: &str| {
            barrier.wait();
            match host {
                "c.invalid:3" => Err(std::io::Error::other("no such name")),
                _ => {
                    let port: u16 = host.rsplit(':').next().unwrap().parse().unwrap();
                    Ok(vec![SocketAddr::from(([192, 0, 2, port as u8], port))])
                }
            }
        });
        let before = lookups();
        // A test's own deadline, not the start's 5 s.
        let found = resolve(&hosts, &lookup, Duration::from_secs(10)).await;
        let want: Vec<SocketAddr> = ["192.0.2.1:1", "192.0.2.2:2", "192.0.2.4:4"]
            .iter()
            .map(|a| a.parse().unwrap())
            .collect();
        assert_eq!(found, want, "in the names' order; the failed one adds none");
        assert!(lookups() - before >= 4, "each name counted");
    }

    /// Under paused time (the crawler simulator's), an address given as an
    /// IP and port is taken in place: the lookup isn't asked, and nothing
    /// waits on a thread while the clock jumps ahead.
    #[tokio::test(start_paused = true)]
    async fn addresses_given_as_ip_and_port_need_no_lookup() {
        let hosts = ["192.0.2.1:1", "[2001:db8::1]:2", "192.0.2.3:3"].map(String::from);
        let lookup: Arc<LookupFn> = Arc::new(|host: &str| panic!("looked up {host}"));
        let found = resolve(&hosts, &lookup, LOOKUP_TIMEOUT).await;
        let want: Vec<SocketAddr> = hosts.iter().map(|a| a.parse().unwrap()).collect();
        assert_eq!(found, want);
    }
}
