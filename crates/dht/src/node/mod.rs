//! The DHT node runtime (architecture §5).
//!
//! One task owns everything: the sockets (one per address family), the
//! routing tables, the transaction table, lookups and rate limiters. It's
//! an actor fed by socket reads, a maintenance tick and a command channel,
//! so there are no locks; the outside world talks to it through [`Node`]
//! and reads counters from shared atomics ([`Stats`]).
//!
//! Defaults are conservative on purpose: DHT fan-out can exhaust a home
//! router's NAT table, so outbound queries are rate-limited and the number
//! outstanding is capped by the [`Intensity`] preset.

mod actor;
pub use actor::lookups;
mod hints;
mod ledger;
mod limits;
mod lookup;
mod peers;
mod prefixes;
mod proof;
mod sampler;
pub use sampler::StreakEvent;
mod seen;
pub mod shard;
mod stream;
#[cfg(feature = "testing")]
pub mod testing;
mod tids;
mod tokens;
mod transport;

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use lodestar_metainfo::InfoHash;

use crate::compact::NodeId;
use crate::state::StateError;

pub use ledger::{
    FIRST_VALUES_MS, HintOutcome, HistogramSnapshot, LedgerEnd, LedgerSnapshot, QueryPurpose,
    VALUES_BUCKETS,
};
pub use stream::{
    LookupEnd, LookupSession, STREAM_BATCH, STREAM_QUEUE, STREAM_SEEN, SessionAdmission,
    SessionAdmit, SessionEnd,
};

/// Crawl intensity presets (architecture §5: Low / Balanced / Aggressive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Intensity {
    Low,
    #[default]
    Balanced,
    Aggressive,
}

impl Intensity {
    /// Outbound queries per second.
    pub fn queries_per_sec(self) -> u32 {
        match self {
            Intensity::Low => 50,
            Intensity::Balanced => 250,
            Intensity::Aggressive => 1000,
        }
    }

    /// Cap on queries awaiting an answer: each is a NAT/conntrack entry on
    /// a home router.
    pub fn max_outstanding(self) -> usize {
        match self {
            Intensity::Low => 256,
            Intensity::Balanced => 1024,
            Intensity::Aggressive => 4096,
        }
    }

    /// CR-1c (`dht.preset_slots`): owned peer requests the actor runs or
    /// queues at once with the switch on. Low and Aggressive are sized so
    /// the query rate binds before the slots do: `ceil(rate · W / q_all)`,
    /// with `W` = 16.2 s and `q_all` = 43 queries per lookup
    /// (CR-LOOKUP-END's screen, on), at least [`PEER_REQUEST_CAPACITY`], at
    /// most [`MAX_PEER_SLOTS`] (the pool's `max_lookups`), rounded up to a
    /// multiple of 16 (`docs/decisions/2026-11-21-CR-1c.md`). Balanced has
    /// what its rate feeds once sampling steps back for the lookups
    /// (`Actor::lookups_busy`), from a 24 h run and a screen
    /// (`docs/decisions/2026-12-27-X-cr-balanced-rate.md`).
    pub fn peer_slots(self) -> usize {
        match self {
            Intensity::Low => 32,
            Intensity::Balanced => 128,
            Intensity::Aggressive => MAX_PEER_SLOTS,
        }
    }
}

/// CR-1c: the most slots any preset has ([`Intensity::peer_slots`]), equal
/// to the pool's default `max_lookups`.
pub const MAX_PEER_SLOTS: usize = 256;

/// The public routers used when there's no saved state.
pub const DEFAULT_BOOTSTRAP: &[&str] = &[
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "router.utorrent.com:6881",
    "dht.libtorrent.org:25401",
];

/// X-vpn-bind: [`DEFAULT_BOOTSTRAP`]'s routers by address, in the same
/// order (dht.transmissionbt.com has two). With an interface set
/// ([`Config::guard`]) no name is looked up, since the system resolver
/// would ask outside the interface; a node with no saved table joins
/// through these instead. A stale address only fails to answer.
/// A records checked 2026-11-28; the ports are the routers' published
/// ones, not from DNS.
pub const BOOTSTRAP_LITERALS: &[&str] = &[
    "67.215.246.10:6881",
    "212.129.33.59:6881",
    "87.98.162.88:6881",
    "82.221.103.244:6881",
    "185.157.221.247:25401",
];

/// Harvest strategies (architecture §5), each toggleable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarvestConfig {
    /// BEP 51 traversal: walk the keyspace sampling info hashes.
    pub sample: bool,
    /// Report hashes from `get_peers`/`announce_peer` queries we receive.
    pub passive: bool,
}

impl Default for HarvestConfig {
    fn default() -> Self {
        HarvestConfig {
            sample: true,
            passive: true,
        }
    }
}

/// Where a harvested info hash came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// A BEP 51 `sample_infohashes` reply.
    Sample,
    /// Someone asked us for peers (passive).
    GetPeers,
    /// Someone announced a peer to us (passive); the fastest path to
    /// metadata, since it comes with a live peer.
    Announce,
    /// The result of a get_peers lookup requested with [`Node::get_peers`].
    Lookup,
}

/// An info hash for the pipeline. `Sample` and `GetPeers` harvests are
/// deduplicated by the seen filter; `Announce` and `Lookup` always pass,
/// because they carry peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Harvest {
    pub info_hash: InfoHash,
    pub source: Source,
    pub peers: Vec<SocketAddr>,
    /// CR-HINT-FIRST (`dht.hint_first`): a BEP 51 sample hash whose
    /// responder the actor holds a fresh hint for, so the pool may ask for
    /// it in its T1 tier. Always false with the switch off.
    pub hint: bool,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// One UDP socket per address; at most one IPv4 and one IPv6.
    pub bind: Vec<SocketAddr>,
    /// How many BEP 42 ids to present (architecture §5: 1–16, default 4).
    pub virtual_ids: usize,
    pub intensity: Intensity,
    /// `host:port` entries, resolved at start.
    pub bootstrap: Vec<String>,
    /// Where to keep `state.bin`; `None` disables persistence.
    pub state_path: Option<PathBuf>,
    pub query_timeout: Duration,
    /// Holds samples for this long after the actor starts; `None` (the
    /// default) is no delay. A fixture's knob only: it no longer turns the
    /// restart proof off, and no start waits in production (owner §2.77,
    /// CR-0w).
    pub sample_start_delay: Option<Duration>,
    /// Maintenance cadence (timeouts, refresh, pings).
    pub tick: Duration,
    pub save_every: Duration,
    /// BEP 43: don't answer queries and ask others not to route to us.
    pub read_only: bool,
    pub harvest: HarvestConfig,
    /// Addresses never contacted or answered: subscribed IP blocklists
    /// (§20.13). Checked on every packet, so it must be cheap.
    pub deny: Option<Deny>,
    /// Infohashes the content filter holds (§20.3). The node doesn't serve
    /// them: they're left out of `sample_infohashes` answers, `get_peers`
    /// for one gets nodes and a token but no peers or BEP 33 filters, and
    /// an announce for one isn't stored. Checked per query, so it must be
    /// cheap. `None` holds nothing.
    pub held: Option<HeldFilter>,
    /// Explicit local/fixture opt-in; production public discovery leaves false.
    pub allow_private: bool,
    /// Start paused (the crawler's pause, which persists): see
    /// [`NodeHandle::set_paused`].
    pub paused: bool,
    /// CR-0d's crash-safe restart proof (`dht.safe_restart`, on by
    /// default): after a proven clean restart the last run's per-node
    /// restrictions are honoured. `None`, or no `state_path`, restores
    /// nothing. Either way sampling starts at once (CR-0w).
    pub restart: Option<RestartConfig>,
    /// CR-1a-H's responder hints (`dht.responder_hints`): a lookup first
    /// asks the BEP 51 responder that listed its hash. Off allocates no
    /// hint state and sends nothing differently.
    pub responder_hints: bool,
    /// CR-HINT-FIRST (`dht.hint_first`): a hash captured from a BEP 51
    /// reply is marked for the pool's T1 tier, one hash per responder, and
    /// its request first asks that responder, through CR-1a-H's checks and
    /// guard. Off allocates no hint state unless `responder_hints` is on,
    /// and marks nothing.
    pub hint_first: bool,
    /// CR-LOOKUP-END (`dht.lookup_end`): a peer request ends, and frees its
    /// slot, once it holds enough values from enough distinct responders
    /// or each leg's closest set has answered, and an admitted request
    /// starts at once instead of on the next tick. Off, lookups end and
    /// start exactly as before.
    pub lookup_end: bool,
    /// CR-SOFT-TIMEOUT (`dht.soft_timeout`): an owned peer lookup's query
    /// unanswered for 1 s (on the maintenance tick, so 1–2 s) stops holding
    /// its leg's end once 8 others have answered, and gives its place among
    /// the 8 closest up, so the next candidate is asked once a lane frees.
    /// It keeps its lane, so a leg never has more than 3 queries out, and
    /// stays out until it's answered (a late answer still settles it) or
    /// reaches `query_timeout`. Off, lookups wait exactly as before
    /// and nothing is allocated.
    pub soft_timeout: bool,
    /// CR-SOFT-TIMEOUT: how long a query waits before it goes soft,
    /// [`SOFT_TIMEOUT`] by default and never more than `query_timeout`.
    /// Only the simulator's screen changes it (its 2 s variant); the app
    /// always runs the default.
    pub soft_timeout_after: Duration,
    /// CR-1c (`dht.preset_slots`): the actor runs or queues up to
    /// [`Intensity::peer_slots`] owned peer requests for the intensity it
    /// starts with, instead of [`PEER_REQUEST_CAPACITY`]. The count is
    /// fixed for the node's run, as the pool's semaphore is; the rate and
    /// outstanding cap still follow [`NodeHandle::set_intensity`]. Off,
    /// the slots are 32 as before.
    pub preset_slots: bool,
    /// CR-1b's target prefixes (`dht.target_prefixes`): BEP 51 sample and
    /// exploration targets take the next of 256 eight-bit prefixes, per
    /// family, with a random suffix. Off draws every target at random, as
    /// before, and allocates no cursor.
    pub target_prefixes: bool,
    /// CR-4 (`dht.utp`): the uTP socket sharing this node's port (§5).
    /// [`Node::start`] attaches its sending sockets, and the receive loop
    /// hands it every datagram that [`lodestar_utp::classify`] calls uTP.
    /// `None` (the default) handles every datagram as KRPC, as before.
    pub utp: Option<lodestar_utp::SharedPort>,
    /// WK-4's keyspace shard (§19.5): the target prefixes and BEP 42 id
    /// slots this node walks. `None`, or [`shard::Shard::FULL`], is the
    /// whole keyspace, as before.
    pub shard: Option<shard::Shard>,
    /// WK-10e's BEP 51 share (plan Q9): a remote node's sample interval is
    /// waited this many times over, so the same-IP members of a fleet
    /// together sample it no faster than one install. 1 (the default) is
    /// a single install; 0 reads as 1.
    pub sample_interval_scale: u8,
    /// Whether the node may sample and start lookups now, asked before each
    /// tick's: while it says no, neither starts and nothing is dropped. It
    /// acts at once where [`NodeHandle::set_paused`] has to arrive first.
    /// `None` (the default) is always.
    pub may_start: Option<MayStart>,
    /// X-vpn-bind: crawl only through this guard's network interface.
    /// Every socket is pinned to it before it binds
    /// ([`lodestar_network_policy::iface::pin`]), so a missing interface
    /// fails [`Node::start`]; a send that says the interface went away
    /// trips the guard at once. `None` (the default) binds as before.
    pub guard: Option<std::sync::Arc<lodestar_network_policy::iface::Guard>>,
    /// X-sampler-cooldown-split (`dht.sampler_cooldown_split`): a full
    /// sampler table moves the cooldowns that end soonest into a bounded
    /// filter instead of stopping admission. Off keeps today's table and
    /// allocates no filter.
    pub sampler_cooldown_split: bool,
    /// CR-SAMPLE-BACKOFF-ESCALATE (`dht.sample_backoff_escalate`): a
    /// node's first failed sample in a row cools for
    /// `sampler::FIRST_FAILURE_BACKOFF`, and a second in a row for the
    /// full six hours. Off keeps one failure's six hours.
    pub sample_backoff_escalate: bool,
}

/// The restart proof's settings (docs/decisions/2026-10-30-CR-0d.md).
#[derive(Debug, Clone)]
pub struct RestartConfig {
    /// Where the generation witness lives: outside the data directory.
    /// `None`, or a directory that resolves inside it, means no witness,
    /// so no start resumes (`no_witness`).
    pub witness_dir: Option<PathBuf>,
    /// Test seam: the wall clock. Its `mono` must be tokio's
    /// `Instant::now()`, the clock the sampler keeps; production uses
    /// [`crate::restart::SystemClock`] ([`RestartConfig::new`]).
    #[doc(hidden)]
    pub clock: Arc<dyn crate::restart::Clock>,
    /// Test seam: do the file work on the actor's thread instead of
    /// tokio's blocking pool, for tests on a paused clock, where a pool
    /// thread's progress isn't ordered with simulated time.
    #[doc(hidden)]
    pub inline_io: bool,
}

impl RestartConfig {
    pub fn new(witness_dir: Option<PathBuf>) -> RestartConfig {
        RestartConfig {
            witness_dir,
            clock: Arc::new(crate::restart::SystemClock),
            inline_io: false,
        }
    }
}

/// A live check of whether anything may be started ([`Config::may_start`]).
#[derive(Clone)]
pub struct MayStart(pub Arc<dyn Fn() -> bool + Send + Sync>);

impl std::fmt::Debug for MayStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MayStart")
    }
}

/// A live address check, shared with whoever keeps the lists current.
#[derive(Clone)]
pub struct Deny(pub Arc<dyn Fn(IpAddr) -> bool + Send + Sync>);

impl Deny {
    pub fn denies(&self, ip: IpAddr) -> bool {
        (self.0)(ip)
    }
}

impl std::fmt::Debug for Deny {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Deny")
    }
}

/// A live check of the content filter's held set ([`Config::held`]),
/// shared with whoever keeps it current.
#[derive(Clone)]
pub struct HeldFilter(Arc<dyn Fn(&InfoHash) -> bool + Send + Sync>);

impl HeldFilter {
    pub fn new(holds: impl Fn(&InfoHash) -> bool + Send + Sync + 'static) -> HeldFilter {
        HeldFilter(Arc::new(holds))
    }

    pub fn holds(&self, hash: &InfoHash) -> bool {
        (self.0)(hash)
    }
}

impl std::fmt::Debug for HeldFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HeldFilter")
    }
}

impl Config {
    /// The owned peer requests the actor runs or queues at once: the start
    /// preset's [`Intensity::peer_slots`] with `preset_slots` on, else
    /// [`PEER_REQUEST_CAPACITY`]. Size a coordinated-admission semaphore
    /// (the pool's `finder_capacity`) and the channel that feeds the node
    /// to this.
    pub fn peer_slots(&self) -> usize {
        if self.preset_slots {
            self.intensity.peer_slots()
        } else {
            PEER_REQUEST_CAPACITY
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            bind: vec![SocketAddr::from(([0, 0, 0, 0], 6881))],
            virtual_ids: 4,
            intensity: Intensity::default(),
            bootstrap: DEFAULT_BOOTSTRAP.iter().map(|s| s.to_string()).collect(),
            state_path: None,
            query_timeout: Duration::from_secs(4),
            sample_start_delay: None,
            tick: Duration::from_secs(1),
            save_every: Duration::from_secs(600),
            read_only: false,
            harvest: HarvestConfig::default(),
            deny: None,
            allow_private: false,
            paused: false,
            restart: None,
            responder_hints: false,
            hint_first: false,
            lookup_end: false,
            soft_timeout: false,
            soft_timeout_after: SOFT_TIMEOUT,
            preset_slots: false,
            target_prefixes: false,
            utp: None,
            shard: None,
            sample_interval_scale: 1,
            may_start: None,
            guard: None,
            sampler_cooldown_split: false,
            sample_backoff_escalate: false,
            held: None,
        }
    }
}

impl Config {
    /// What a remote worker's node runs with unless the worker's own
    /// settings say otherwise (X-worker-switches): every crawler switch
    /// off, each named here so that no other default reaches a worker. The
    /// app builds a worker's node from it, and `tests/dht_memory.rs` holds
    /// it to a worker's share of its 256 MB (architecture §19.8).
    pub fn worker() -> Config {
        Config {
            responder_hints: false,
            hint_first: false,
            lookup_end: false,
            soft_timeout: false,
            preset_slots: false,
            target_prefixes: false,
            sampler_cooldown_split: false,
            sample_backoff_escalate: false,
            ..Config::default()
        }
    }
}

/// Counters shared with the rest of the process; all monotonic except the
/// gauges noted.
#[derive(Debug, Default)]
pub struct Stats {
    pub packets_in: AtomicU64,
    pub packets_out: AtomicU64,
    pub malformed_in: AtomicU64,
    pub queries_in: AtomicU64,
    /// Queries from an IP we hadn't sent anything to recently: proof that
    /// unsolicited inbound packets reach the DHT port (the network check).
    pub queries_in_unsolicited: AtomicU64,
    pub responses_in: AtomicU64,
    pub errors_in: AtomicU64,
    /// Queries answered: a response or error matched to a query still
    /// awaiting it, from the address asked. Each query resolves once, as
    /// answered here or as a timeout, so a late, duplicate, unknown or
    /// spoofed reply never counts.
    pub answered: AtomicU64,
    pub queries_out: AtomicU64,
    pub timeouts: AtomicU64,
    /// Queries not sent because of the rate limit or outstanding cap.
    pub throttled: AtomicU64,
    /// Replies not sent because of the reply rate limit.
    pub replies_dropped: AtomicU64,
    pub send_errors: AtomicU64,
    /// Responses from an address other than the one queried.
    pub spoofed: AtomicU64,
    /// Gauge: nodes across routing tables.
    pub routing_nodes: AtomicU64,
    /// Gauge: those of them that are good (answered us within 15 minutes).
    pub routing_good_nodes: AtomicU64,
    /// Gauge: queries awaiting an answer.
    pub outstanding: AtomicU64,
    pub harvested_sample: AtomicU64,
    pub harvested_get_peers: AtomicU64,
    pub harvested_announce: AtomicU64,
    pub lookups_completed: AtomicU64,
    /// Harvests not delivered because the pipeline's channel was full.
    pub harvest_dropped: AtomicU64,
    pub samples_sent: AtomicU64,
    /// Nodes that answered sample_infohashes with an error or timed out.
    pub sample_failures: AtomicU64,
    /// Gauge: unexpired sample obligations.
    pub sample_cooling: AtomicU64,
    /// Gauge: those by why they cool, in [`CoolingReason::ALL`]'s order
    /// (X-sample-cooling-metric). Stored on the same maintenance tick as
    /// `sample_cooling`, so they sum to it as of each tick; a reader that
    /// overlaps a tick can see them differ by that tick's changes.
    pub sample_cooling_reason: [AtomicU64; CoolingReason::ALL.len()],
    /// Gauge: reserved sample requests.
    pub sample_inflight: AtomicU64,
    /// Ignored stale sampler completions.
    pub sample_stale: AtomicU64,
    /// Owned peer requests admitted.
    pub peer_admitted: AtomicU64,
    pub peer_rejected: AtomicU64,
    pub peer_rejected_capacity: AtomicU64,
    pub peer_rejected_paused: AtomicU64,
    pub peer_rejected_caller_closed: AtomicU64,
    /// `peer_rejected_capacity` by the caller's request, by
    /// [`CapacitySource`].
    pub peer_capacity_rejections: [AtomicU64; CapacitySource::ALL.len()],
    /// `peer_rejected_capacity` by why the caller asked, by [`Ask`].
    pub peer_capacity_rejections_by_ask: [AtomicU64; Ask::ALL.len()],
    pub peer_ack_failed: AtomicU64,
    pub peer_command_full: AtomicU64,
    pub peer_command_closed: AtomicU64,
    /// Admission permits (CR-ADM) returned, by [`PermitReturn`].
    pub peer_permit_returns: [AtomicU64; PermitReturn::ALL.len()],

    pub peer_cancelled: AtomicU64,
    /// Admitted requests dropped while still queued, by [`QueuedDrop`].
    pub peer_queued_dropped: [AtomicU64; QueuedDrop::ALL.len()],
    pub peer_active: AtomicU64,
    pub peer_queued: AtomicU64,
    pub lookup_scheduled: AtomicU64,
    pub lookup_deadlines: AtomicU64,
    /// CR-SOFT-TIMEOUT: lookup queries that went soft, and those of them
    /// answered afterwards, before `query_timeout`
    /// (`dht_soft_timeouts_total`, `dht_soft_timeout_late_replies_total`).
    pub soft_timeouts: AtomicU64,
    pub soft_timeout_late: AtomicU64,
    /// The simulator's seam: each ended peer request's slot residence in
    /// ms and when it ended, for a screen's lookup-duration percentiles.
    /// Only with the `testing` feature; production keeps none.
    #[cfg(feature = "testing")]
    pub residences: std::sync::Mutex<Vec<(tokio::time::Instant, u64)>>,
    pub sample_frontier: AtomicU64,
    /// Gauge: seconds until sampling may start. 0 in production once the
    /// restart proof's start work lands (at most 10 s, CR-0w), except in
    /// a crash loop (at most 60 s); `u64::MAX` for a fixture's delay that
    /// doesn't fit the clock.
    pub sample_suppression_seconds: AtomicU64,
    /// Gauge: the restart proof's outcome (why the last run's restrictions
    /// were or weren't restored), as an index into
    /// [`crate::restart::Reason::ALL`]. Only `dirty` can hold sampling past
    /// the start hold, for at most a minute in a crash loop (CR-0w).
    pub sample_suppression_reason: AtomicU64,
    /// Gauges: restrictions restored at start, and those still cooling.
    pub restart_obligations_restored: AtomicU64,
    pub restart_obligations_pending: AtomicU64,
    /// Candidates a restored restriction turned away, and restored
    /// restrictions that expired unsampled. Monitoring only.
    pub restart_obligations_refused: AtomicU64,
    pub restart_obligations_honoured: AtomicU64,
    /// Restart-proof I/O failures, by [`PersistStep`].
    pub restart_persist_errors: [AtomicU64; PersistStep::ALL.len()],
    /// Sampling ticks/admissions deferred by capacity.
    pub sample_deferred: AtomicU64,
    /// Seconds the sampler couldn't admit anyone while sampling was
    /// allowed (X-sampler-cooldown-split). Stored, but only ever rises.
    pub sample_full_seconds: AtomicU64,
    /// Gauge: spill filter slots in use (X-sampler-cooldown-split), out of
    /// 8,388,608; past 15/16 the sampler falls back to its table alone.
    pub sample_spill_slots: AtomicU64,
    /// Gauges: the sampler's records (its `known` set: cooldowns, streaks
    /// and samples in flight), and the streaks among them whose short
    /// cooldown ended (X-sampler-streak-metrics). Stored on the
    /// maintenance tick beside `sample_cooling`.
    pub sample_known: AtomicU64,
    pub sample_struck: AtomicU64,
    /// Streak events since start, in [`StreakEvent::ALL`]'s order
    /// (X-sampler-streak-metrics). Counted in the sampler and stored on
    /// the maintenance tick, so each only ever rises.
    pub sample_streak_events: [AtomicU64; StreakEvent::ALL.len()],
    /// BEP 33 scrapes asked for, answered, and refused because the queue
    /// was full.
    pub scrapes_requested: AtomicU64,
    pub scrapes_completed: AtomicU64,
    pub scrapes_dropped: AtomicU64,
    /// Scrapes that found at least one node storing the hash.
    pub scrapes_with_responders: AtomicU64,
    /// Packets to or from a blocklisted address, not sent or ignored.
    pub denied: AtomicU64,
    /// CR-4: datagrams on the shared port handed to uTP (`dht.utp` only).
    pub utp_in: AtomicU64,
    /// Sum of owned requests' run times, admission to answer, in ms.
    pub peer_lookup_millis: AtomicU64,
    /// Owned requests answered to a waiting caller: the time sum's count.
    pub peer_lookups_answered: AtomicU64,
    /// CR-1a-H: hints kept, and refused at capture by [`HintReject`].
    pub hints_captured: AtomicU64,
    pub hint_capture_rejected: [AtomicU64; HintReject::ALL.len()],
    /// Hints that reached the TTL before any lookup asked for them.
    pub hints_expired: AtomicU64,
    /// Hinted `get_peers` sent, and hints not used by [`HintFallback`].
    pub hint_queries: AtomicU64,
    pub hint_fallbacks: [AtomicU64; HintFallback::ALL.len()],
    /// Hinted replies that carried peers.
    pub hint_useful: AtomicU64,
    /// Ordinary lookup queries skipped by a retained per-IP restriction.
    pub hint_guard_skips: AtomicU64,
    /// CR-HINT-FIRST: sample hashes marked for the pool's T1 tier, and
    /// those not marked by [`HintFirstSkip`].
    pub hint_first_marked: AtomicU64,
    pub hint_first_skipped: [AtomicU64; HintFirstSkip::ALL.len()],
    /// Gauges: hashes holding hints, and IPs the guard restricts.
    pub hints_held: AtomicU64,
    pub hint_guard_entries: AtomicU64,
    /// CR-1a-S: peer batches sent to streaming sessions, peers dropped to
    /// backpressure (including the final flush's discards), peers ignored
    /// once a session's seen set was full, and terminals by [`LookupEnd`].
    pub peer_stream_batches: AtomicU64,
    pub peer_stream_backpressure: AtomicU64,
    pub peer_stream_seen_full: AtomicU64,
    pub peer_stream_terminals: [AtomicU64; LookupEnd::ALL.len()],
    /// Time from the request's start to its session's first batch, in ms, and
    /// its count: sessions that sent one.
    pub peer_stream_first_batch_millis: AtomicU64,
    pub peer_stream_first_batches: AtomicU64,
    /// CR-1b: contacts from replies that entered the sampler's frontier,
    /// by the [`TargetKind`] of the query that brought them. Counts with
    /// the switch on or off.
    pub target_novel_nodes: [AtomicU64; TargetKind::ALL.len()],
    /// Queries sent with a prefix target, by [`TargetKind`], and full
    /// passes over the 256 prefixes (over a WK-4 shard's narrower range,
    /// when one is set). Only with `target_prefixes` on or such a shard.
    pub target_prefix_queries: [AtomicU64; TargetKind::ALL.len()],
    pub target_prefix_cycles: AtomicU64,
    /// CR-LEDGER: the lookup ledger.
    pub ledger: ledger::Ledger,
}

impl Stats {
    pub(crate) fn inc(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        let g = |c: &AtomicU64| c.load(Ordering::Relaxed);
        let routing_nodes = g(&self.routing_nodes);
        StatsSnapshot {
            packets_in: g(&self.packets_in),
            packets_out: g(&self.packets_out),
            malformed_in: g(&self.malformed_in),
            queries_in: g(&self.queries_in),
            queries_in_unsolicited: g(&self.queries_in_unsolicited),
            responses_in: g(&self.responses_in),
            errors_in: g(&self.errors_in),
            answered: g(&self.answered),
            queries_out: g(&self.queries_out),
            timeouts: g(&self.timeouts),
            throttled: g(&self.throttled),
            replies_dropped: g(&self.replies_dropped),
            send_errors: g(&self.send_errors),
            spoofed: g(&self.spoofed),
            routing_nodes,
            // Two atomics, stored one after the other on the tick: a
            // snapshot taken between them could pair one tick's good
            // count with another's size. Good is a subset of the size.
            routing_good_nodes: g(&self.routing_good_nodes).min(routing_nodes),
            outstanding: g(&self.outstanding),
            harvested_sample: g(&self.harvested_sample),
            harvested_get_peers: g(&self.harvested_get_peers),
            harvested_announce: g(&self.harvested_announce),
            lookups_completed: g(&self.lookups_completed),
            harvest_dropped: g(&self.harvest_dropped),
            samples_sent: g(&self.samples_sent),
            sample_failures: g(&self.sample_failures),
            sample_cooling: g(&self.sample_cooling),
            sample_cooling_reason: std::array::from_fn(|i| g(&self.sample_cooling_reason[i])),
            sample_inflight: g(&self.sample_inflight),
            sample_stale: g(&self.sample_stale),
            peer_admitted: g(&self.peer_admitted),
            peer_rejected: g(&self.peer_rejected),
            peer_rejected_capacity: g(&self.peer_rejected_capacity),
            peer_rejected_paused: g(&self.peer_rejected_paused),
            peer_rejected_caller_closed: g(&self.peer_rejected_caller_closed),
            peer_capacity_rejections: std::array::from_fn(|i| g(&self.peer_capacity_rejections[i])),
            peer_capacity_rejections_by_ask: std::array::from_fn(|i| {
                g(&self.peer_capacity_rejections_by_ask[i])
            }),
            peer_ack_failed: g(&self.peer_ack_failed),
            peer_command_full: g(&self.peer_command_full),
            peer_command_closed: g(&self.peer_command_closed),
            peer_permit_returns: std::array::from_fn(|i| g(&self.peer_permit_returns[i])),

            peer_cancelled: g(&self.peer_cancelled),
            peer_queued_dropped: std::array::from_fn(|i| g(&self.peer_queued_dropped[i])),
            peer_active: g(&self.peer_active),
            peer_queued: g(&self.peer_queued),
            lookup_scheduled: g(&self.lookup_scheduled),
            lookup_deadlines: g(&self.lookup_deadlines),
            soft_timeouts: g(&self.soft_timeouts),
            soft_timeout_late: g(&self.soft_timeout_late),
            sample_frontier: g(&self.sample_frontier),
            sample_suppression_seconds: g(&self.sample_suppression_seconds),
            sample_suppression_reason: crate::restart::Reason::ALL
                .get(g(&self.sample_suppression_reason) as usize)
                .copied()
                .unwrap_or(crate::restart::Reason::Off),
            restart_obligations_restored: g(&self.restart_obligations_restored),
            restart_obligations_pending: g(&self.restart_obligations_pending),
            restart_obligations_refused: g(&self.restart_obligations_refused),
            restart_obligations_honoured: g(&self.restart_obligations_honoured),
            restart_persist_errors: std::array::from_fn(|i| g(&self.restart_persist_errors[i])),
            sample_deferred: g(&self.sample_deferred),
            sample_full_seconds: g(&self.sample_full_seconds),
            sample_spill_slots: g(&self.sample_spill_slots),
            sample_known: g(&self.sample_known),
            sample_struck: g(&self.sample_struck),
            sample_streak_events: std::array::from_fn(|i| g(&self.sample_streak_events[i])),
            scrapes_requested: g(&self.scrapes_requested),
            scrapes_completed: g(&self.scrapes_completed),
            scrapes_dropped: g(&self.scrapes_dropped),
            scrapes_with_responders: g(&self.scrapes_with_responders),
            denied: g(&self.denied),
            utp_in: g(&self.utp_in),
            peer_lookup_millis: g(&self.peer_lookup_millis),
            peer_lookups_answered: g(&self.peer_lookups_answered),
            hints_captured: g(&self.hints_captured),
            hint_capture_rejected: std::array::from_fn(|i| g(&self.hint_capture_rejected[i])),
            hints_expired: g(&self.hints_expired),
            hint_queries: g(&self.hint_queries),
            hint_fallbacks: std::array::from_fn(|i| g(&self.hint_fallbacks[i])),
            hint_useful: g(&self.hint_useful),
            hint_guard_skips: g(&self.hint_guard_skips),
            hint_first_marked: g(&self.hint_first_marked),
            hint_first_skipped: std::array::from_fn(|i| g(&self.hint_first_skipped[i])),
            hints_held: g(&self.hints_held),
            hint_guard_entries: g(&self.hint_guard_entries),
            peer_stream_batches: g(&self.peer_stream_batches),
            peer_stream_backpressure: g(&self.peer_stream_backpressure),
            peer_stream_seen_full: g(&self.peer_stream_seen_full),
            peer_stream_terminals: std::array::from_fn(|i| g(&self.peer_stream_terminals[i])),
            peer_stream_first_batch_millis: g(&self.peer_stream_first_batch_millis),
            peer_stream_first_batches: g(&self.peer_stream_first_batches),
            target_novel_nodes: std::array::from_fn(|i| g(&self.target_novel_nodes[i])),
            target_prefix_queries: std::array::from_fn(|i| g(&self.target_prefix_queries[i])),
            target_prefix_cycles: g(&self.target_prefix_cycles),
            ledger: self.ledger.snapshot(),
        }
    }
}

/// Why a captured hint wasn't used and the lookup went straight to
/// ordinary routing (`dht_hint_fallbacks_total{reason}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintFallback {
    /// Its age reached the TTL.
    Expired,
    /// Port 0 or an unsupported address encoding, at send.
    Invalid,
    /// A private, reserved or blocklisted address, at send.
    Private,
    /// No socket of its address family.
    Family,
    /// The per-IP guard, the query rate or the outstanding cap.
    Throttled,
    /// The per-IP guard is full of unexpired restrictions.
    GuardFull,
    /// The socket refused the send.
    SendFailed,
}

impl HintFallback {
    pub const ALL: [HintFallback; 7] = [
        HintFallback::Expired,
        HintFallback::Invalid,
        HintFallback::Private,
        HintFallback::Family,
        HintFallback::Throttled,
        HintFallback::GuardFull,
        HintFallback::SendFailed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HintFallback::Expired => "expired",
            HintFallback::Invalid => "invalid",
            HintFallback::Private => "private",
            HintFallback::Family => "family",
            HintFallback::Throttled => "throttled",
            HintFallback::GuardFull => "guard_full",
            HintFallback::SendFailed => "send_failed",
        }
    }

    pub(crate) fn count(self, stats: &Stats) {
        Stats::inc(&stats.hint_fallbacks[self as usize]);
    }
}

/// Why a new sample hash wasn't marked for T1
/// (`dht_hint_first_skipped_total{reason}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintFirstSkip {
    /// A T1 hint for the responder's IP is still outstanding, or the
    /// per-IP guard restricts it now.
    Responder,
    /// [`hints::T1_RESPONDERS`] IPs already hold outstanding T1 hints.
    Full,
    /// The responder failed the public-endpoint checks, or its hint
    /// couldn't be kept.
    Rejected,
}

impl HintFirstSkip {
    pub const ALL: [HintFirstSkip; 3] = [
        HintFirstSkip::Responder,
        HintFirstSkip::Full,
        HintFirstSkip::Rejected,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HintFirstSkip::Responder => "responder",
            HintFirstSkip::Full => "full",
            HintFirstSkip::Rejected => "rejected",
        }
    }

    pub(crate) fn count(self, stats: &Stats) {
        Stats::inc(&stats.hint_first_skipped[self as usize]);
    }
}

/// Why a responder wasn't kept as a hint
/// (`dht_hint_capture_rejected_total{reason}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintReject {
    /// Port 0 or an unsupported address encoding.
    Invalid,
    /// A private, reserved or blocklisted address.
    Private,
    /// No socket of its address family.
    Family,
    /// The hint table is full of fresh hints.
    Full,
}

impl HintReject {
    pub const ALL: [HintReject; 4] = [
        HintReject::Invalid,
        HintReject::Private,
        HintReject::Family,
        HintReject::Full,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HintReject::Invalid => "invalid",
            HintReject::Private => "private",
            HintReject::Family => "family",
            HintReject::Full => "full",
        }
    }

    pub(crate) fn count(self, stats: &Stats) {
        Stats::inc(&stats.hint_capture_rejected[self as usize]);
    }

    /// The same check failing at send.
    pub(crate) fn at_send(self) -> HintFallback {
        match self {
            HintReject::Invalid => HintFallback::Invalid,
            HintReject::Private => HintFallback::Private,
            HintReject::Family => HintFallback::Family,
            HintReject::Full => HintFallback::GuardFull,
        }
    }
}

/// Which random routing target a query carried (CR-1b,
/// `dht_target_*_total{kind}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    /// The `find_node` lookup that explores a region when the sampler's
    /// frontier runs low.
    Explore,
    /// A BEP 51 `sample_infohashes` target.
    Sample,
}

impl TargetKind {
    pub const ALL: [TargetKind; 2] = [TargetKind::Explore, TargetKind::Sample];

    pub fn as_str(self) -> &'static str {
        match self {
            TargetKind::Explore => "explore",
            TargetKind::Sample => "sample",
        }
    }
}

/// Why a node is cooling in the sampler's table
/// (`dht_sample_cooling_reason{reason}`, X-sample-cooling-metric). A fixed
/// set named from the code, never from network input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CoolingReason {
    /// An answer's cooldown: the node's interval, times
    /// `dht.sample_interval_scale`.
    Interval,
    /// A reply without both BEP 51 fields or with an interval over 6 h, or
    /// a KRPC 204.
    Unsupported,
    /// No reply: the full backoff.
    Timeout,
    /// An error reply other than 204: the full backoff.
    Error,
    /// A first failure's short backoff, a timeout or an error
    /// (`dht.sample_backoff_escalate` on only).
    FirstFailure,
    /// A restriction restored by the restart proof.
    Restored,
    /// A sample in flight at a clean stop, sealed by the restart proof
    /// (after the last maintenance tick, so rarely seen; after a restart
    /// these are `Restored`).
    Sealed,
}

impl CoolingReason {
    pub const ALL: [CoolingReason; 7] = [
        CoolingReason::Interval,
        CoolingReason::Unsupported,
        CoolingReason::Timeout,
        CoolingReason::Error,
        CoolingReason::FirstFailure,
        CoolingReason::Restored,
        CoolingReason::Sealed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CoolingReason::Interval => "interval",
            CoolingReason::Unsupported => "unsupported",
            CoolingReason::Timeout => "timeout",
            CoolingReason::Error => "error",
            CoolingReason::FirstFailure => "first_failure",
            CoolingReason::Restored => "restored",
            CoolingReason::Sealed => "sealed",
        }
    }
}

/// Why an admitted request left the queue without starting
/// (`dht_peer_queued_dropped_total{reason}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuedDrop {
    /// The caller dropped its receiver before the request started.
    CallerClosed,
    /// The pause dropped it.
    Paused,
}

impl QueuedDrop {
    pub const ALL: [QueuedDrop; 2] = [QueuedDrop::CallerClosed, QueuedDrop::Paused];

    pub fn as_str(self) -> &'static str {
        match self {
            QueuedDrop::CallerClosed => "caller_closed",
            QueuedDrop::Paused => "paused",
        }
    }

    pub(crate) fn count(self, stats: &Stats) {
        Stats::inc(&stats.peer_queued_dropped[self as usize]);
    }
}

/// Which caller's owned request the actor refused for capacity
/// (`dht_peer_capacity_rejections_total{source}`): the command it came in
/// on and whether it carried an admission permit (CR-ADM). The set is
/// fixed by the code, never by network input, and partitions
/// `dht_peer_rejection_reasons_total{reason="capacity"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapacitySource {
    /// A final request without a permit: the pool's lookups
    /// ([`NodeHandle::request_peers_asked`]) with coordinated admission
    /// off, or for a private key, and any other caller of
    /// [`NodeHandle::request_peers_with`] without one.
    Final,
    /// A final request holding a permit: the pool's coordinated
    /// admission.
    FinalCoordinated,
    /// A streaming request without a permit: the pool's streaming
    /// lookups (CR-1a-S, [`NodeHandle::request_session_asked`]) with
    /// coordinated admission off, or for a private key, and any other
    /// caller of [`NodeHandle::request_session`] without one.
    Stream,
    /// A streaming request holding a permit.
    StreamCoordinated,
}

impl CapacitySource {
    pub const ALL: [CapacitySource; 4] = [
        CapacitySource::Final,
        CapacitySource::FinalCoordinated,
        CapacitySource::Stream,
        CapacitySource::StreamCoordinated,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CapacitySource::Final => "final",
            CapacitySource::FinalCoordinated => "final_coordinated",
            CapacitySource::Stream => "stream",
            CapacitySource::StreamCoordinated => "stream_coordinated",
        }
    }

    pub(crate) fn count(self, stats: &Stats) {
        Stats::inc(&stats.peer_capacity_rejections[self as usize]);
    }
}

/// Why the fetch pool is asking for a key's peers: its wait kind
/// (`fetch_admission_waits_total{kind}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskKind {
    /// Discovered, or restored from the saved queue.
    Arrival = 0,
    /// Its back-off ended, interest cut it short, or it waited in the
    /// pool's backlog for a free lookup.
    Retry = 1,
    /// Sent once and refused, unacknowledged or dropped by a pause
    /// (coordinated admission only).
    Requeue = 2,
}

impl AskKind {
    pub const ALL: [AskKind; 3] = [AskKind::Arrival, AskKind::Retry, AskKind::Requeue];

    pub fn as_str(self) -> &'static str {
        match self {
            AskKind::Arrival => "arrival",
            AskKind::Retry => "retry",
            AskKind::Requeue => "requeue",
        }
    }
}

/// The fetch pool's queue a key's lookup went out from
/// (`fetch_admission_grants_total{class}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskClass {
    /// Someone is waiting on it (interest).
    Interactive = 0,
    Background = 1,
    /// CR-HINT-FIRST's T1: the DHT holds a fresh responder hint for it.
    Hinted = 2,
}

impl AskClass {
    pub const ALL: [AskClass; 3] = [
        AskClass::Interactive,
        AskClass::Background,
        AskClass::Hinted,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            AskClass::Interactive => "interactive",
            AskClass::Background => "background",
            AskClass::Hinted => "hinted",
        }
    }
}

/// Why an owned request's caller asked for peers
/// (`dht_peer_capacity_rejections_by_ask_total{kind,class}`,
/// X-capacity-source-by-pool-reason). The actor only counts it, on a
/// capacity refusal; it changes no admission, order or slot. The set is
/// fixed by the code, never by network input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// The fetch pool, with its own reason: the key's wait kind and the
    /// queue it went out from.
    Pool(AskKind, AskClass),
    /// A caller that doesn't say: the reverifier's refetch, and
    /// [`NodeHandle::request_peers_with`] and
    /// [`NodeHandle::request_session`].
    Other,
}

impl Ask {
    /// Every value, in [`index`](Self::index) order: the pool's kinds by
    /// class, then [`Ask::Other`].
    pub const ALL: [Ask; 10] = {
        let mut all = [Ask::Other; 10];
        let mut i = 0;
        while i < 9 {
            all[i] = Ask::Pool(AskKind::ALL[i / 3], AskClass::ALL[i % 3]);
            i += 1;
        }
        all
    };

    /// Its slot in [`Stats::peer_capacity_rejections_by_ask`].
    pub fn index(self) -> usize {
        match self {
            Ask::Pool(kind, class) => kind as usize * AskClass::ALL.len() + class as usize,
            Ask::Other => AskKind::ALL.len() * AskClass::ALL.len(),
        }
    }

    /// Its `kind` and `class` labels; `other` has class `none`.
    pub fn labels(self) -> (&'static str, &'static str) {
        match self {
            Ask::Pool(kind, class) => (kind.as_str(), class.as_str()),
            Ask::Other => ("other", "none"),
        }
    }

    pub(crate) fn count(self, stats: &Stats) {
        Stats::inc(&stats.peer_capacity_rejections_by_ask[self.index()]);
    }
}

/// Where an admission permit (CR-ADM) went back to its finder's pool
/// (`dht_peer_permit_returns_total{boundary}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermitReturn {
    /// The last family leg finished and the caller had its answer.
    Completed,
    /// The caller dropped its receiver while the request was queued.
    CancelledQueued,
    /// The caller dropped its receiver while the request ran.
    CancelledActive,
    /// The pause dropped the queued request.
    Paused,
    /// Refused at admission: caller closed, paused or capacity.
    Refused,
    /// The admission acknowledgment couldn't be delivered.
    AckFailed,
    /// The command channel to the actor was full or closed.
    HandoffFailed,
    /// Still held when the actor stopped.
    Shutdown,
}

impl PermitReturn {
    pub const ALL: [PermitReturn; 8] = [
        PermitReturn::Completed,
        PermitReturn::CancelledQueued,
        PermitReturn::CancelledActive,
        PermitReturn::Paused,
        PermitReturn::Refused,
        PermitReturn::AckFailed,
        PermitReturn::HandoffFailed,
        PermitReturn::Shutdown,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            PermitReturn::Completed => "completed",
            PermitReturn::CancelledQueued => "cancelled_queued",
            PermitReturn::CancelledActive => "cancelled_active",
            PermitReturn::Paused => "paused",
            PermitReturn::Refused => "refused",
            PermitReturn::AckFailed => "ack_failed",
            PermitReturn::HandoffFailed => "handoff_failed",
            PermitReturn::Shutdown => "shutdown",
        }
    }

    /// Counts the return and drops the permit, if there is one.
    pub(crate) fn release(self, stats: &Stats, permit: Option<PeerPermit>) {
        if let Some(permit) = permit {
            Stats::inc(&stats.peer_permit_returns[self as usize]);
            drop(permit);
        }
    }
}

/// Where a restart-proof write failed (`dht_restart_persist_errors_total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistStep {
    Lock,
    Witness,
    Invalidate,
    StateBin,
    Snapshot,
    Marker,
}

impl PersistStep {
    pub const ALL: [PersistStep; 6] = [
        PersistStep::Lock,
        PersistStep::Witness,
        PersistStep::Invalidate,
        PersistStep::StateBin,
        PersistStep::Snapshot,
        PersistStep::Marker,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            PersistStep::Lock => "lock",
            PersistStep::Witness => "witness",
            PersistStep::Invalidate => "invalidate",
            PersistStep::StateBin => "state_bin",
            PersistStep::Snapshot => "snapshot",
            PersistStep::Marker => "marker",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatsSnapshot {
    pub packets_in: u64,
    pub packets_out: u64,
    pub malformed_in: u64,
    pub queries_in: u64,
    pub queries_in_unsolicited: u64,
    pub responses_in: u64,
    pub errors_in: u64,
    pub answered: u64,
    pub queries_out: u64,
    pub timeouts: u64,
    pub throttled: u64,
    pub replies_dropped: u64,
    pub send_errors: u64,
    pub spoofed: u64,
    pub routing_nodes: u64,
    pub routing_good_nodes: u64,
    pub outstanding: u64,
    pub harvested_sample: u64,
    pub harvested_get_peers: u64,
    pub harvested_announce: u64,
    pub lookups_completed: u64,
    pub harvest_dropped: u64,
    pub samples_sent: u64,
    pub sample_failures: u64,
    pub sample_cooling: u64,
    /// By [`CoolingReason::ALL`]'s order.
    pub sample_cooling_reason: [u64; CoolingReason::ALL.len()],
    pub sample_inflight: u64,
    pub sample_stale: u64,
    pub peer_admitted: u64,
    pub peer_rejected: u64,
    pub peer_rejected_capacity: u64,
    pub peer_rejected_paused: u64,
    pub peer_rejected_caller_closed: u64,
    /// Indexed by `CapacitySource as usize` ([`CapacitySource::ALL`]
    /// lists them in that order).
    pub peer_capacity_rejections: [u64; CapacitySource::ALL.len()],
    /// Indexed by [`Ask::index`] ([`Ask::ALL`] lists them in that order).
    pub peer_capacity_rejections_by_ask: [u64; Ask::ALL.len()],
    pub peer_ack_failed: u64,
    pub peer_command_full: u64,
    pub peer_command_closed: u64,
    /// By [`PermitReturn::ALL`].
    pub peer_permit_returns: [u64; PermitReturn::ALL.len()],

    pub peer_cancelled: u64,
    /// By [`QueuedDrop::ALL`].
    pub peer_queued_dropped: [u64; QueuedDrop::ALL.len()],
    pub peer_active: u64,
    pub peer_queued: u64,
    pub lookup_scheduled: u64,
    pub lookup_deadlines: u64,
    pub soft_timeouts: u64,
    pub soft_timeout_late: u64,
    pub sample_frontier: u64,
    pub sample_suppression_seconds: u64,
    pub sample_suppression_reason: crate::restart::Reason,
    pub restart_obligations_restored: u64,
    pub restart_obligations_pending: u64,
    pub restart_obligations_refused: u64,
    pub restart_obligations_honoured: u64,
    /// By [`PersistStep::ALL`].
    pub restart_persist_errors: [u64; 6],
    pub sample_deferred: u64,
    pub sample_full_seconds: u64,
    pub sample_spill_slots: u64,
    pub sample_known: u64,
    pub sample_struck: u64,
    /// By [`StreakEvent::ALL`].
    pub sample_streak_events: [u64; StreakEvent::ALL.len()],
    pub scrapes_requested: u64,
    pub scrapes_completed: u64,
    pub scrapes_dropped: u64,
    pub scrapes_with_responders: u64,
    pub denied: u64,
    pub utp_in: u64,
    pub peer_lookup_millis: u64,
    pub peer_lookups_answered: u64,
    pub hints_captured: u64,
    /// By [`HintReject::ALL`].
    pub hint_capture_rejected: [u64; HintReject::ALL.len()],
    pub hints_expired: u64,
    pub hint_queries: u64,
    /// By [`HintFallback::ALL`].
    pub hint_fallbacks: [u64; HintFallback::ALL.len()],
    pub hint_useful: u64,
    pub hint_guard_skips: u64,
    pub hint_first_marked: u64,
    /// By [`HintFirstSkip::ALL`].
    pub hint_first_skipped: [u64; HintFirstSkip::ALL.len()],
    pub hints_held: u64,
    pub hint_guard_entries: u64,
    pub peer_stream_batches: u64,
    pub peer_stream_backpressure: u64,
    pub peer_stream_seen_full: u64,
    /// By [`LookupEnd::ALL`].
    pub peer_stream_terminals: [u64; LookupEnd::ALL.len()],
    pub peer_stream_first_batch_millis: u64,
    pub peer_stream_first_batches: u64,
    /// By [`TargetKind::ALL`].
    pub target_novel_nodes: [u64; TargetKind::ALL.len()],
    pub target_prefix_queries: [u64; TargetKind::ALL.len()],
    pub target_prefix_cycles: u64,
    /// CR-LEDGER.
    pub ledger: LedgerSnapshot,
}

impl StatsSnapshot {
    /// The share of resolved queries that were answered: queries answered
    /// (by a matched response or error) over those plus timeouts. Reply
    /// packets that match no query awaiting them, such as one arriving
    /// after its query timed out, don't count. A collapsing ratio is the symptom
    /// of NAT saturation the dashboard warns about (§5). Queries still
    /// awaiting their reply have no outcome yet and don't count, so the
    /// ratio doesn't dip while lookups are under way. `None` until a
    /// query has resolved: unknown, not 0%.
    pub fn reply_ratio(&self) -> Option<f64> {
        let resolved = self.answered + self.timeouts;
        (resolved > 0).then(|| self.answered as f64 / resolved as f64)
    }
}

/// Point-in-time view of the node's identity and tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub ids: Vec<NodeId>,
    pub external_ip: Option<IpAddr>,
    /// Routing-table size per bound address, in `Config::bind` order.
    pub table_sizes: Vec<usize>,
    /// Every node in the routing tables.
    pub nodes: Vec<crate::compact::NodeInfo>,
    pub lookups: usize,
    /// Nodes queued for BEP 51 sampling.
    pub sample_frontier: usize,
    /// Nodes with a known "sample again at" time.
    pub sample_known: usize,
    /// Info hashes with announced peers in our store.
    pub stored_peer_hashes: usize,
    /// Memory held by the seen filter (fixed at start).
    pub seen_filter_bytes: usize,
    /// The intensity the node runs at now.
    pub intensity: Intensity,
    pub paused: bool,
    /// [`Config::sample_interval_scale`] as it is now.
    pub sample_interval_scale: u8,
    /// What other nodes report as our address.
    pub external: ExternalVotes,
    /// How long ago each of the most recent distinct networks (/24 or
    /// /64, at most 64) last sent a query we didn't solicit.
    pub unsolicited_sources: Vec<std::time::Duration>,
}

/// The external address other nodes say they see us at (the BEP 42 `ip`
/// key of their replies), tallied over the last 32 distinct reporting
/// networks (one vote per /24 or /64), IPv4 and IPv6 apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExternalVotes {
    /// The majority address: set once at least 5 reporters agree and
    /// they're more than half of them.
    pub ip: Option<IpAddr>,
    /// The port most of those reporters saw (a NAT may rewrite it);
    /// `None` without a majority address.
    pub port: Option<u16>,
    /// Distinct reporting networks in the window.
    pub voters: usize,
    /// Reporting networks naming the leading address.
    pub agreeing: usize,
}

pub(crate) enum Command {
    Snapshot(oneshot::Sender<Snapshot>),
    GetPeers(InfoHash),
    /// An owned request from a caller that doesn't say why it asked
    /// ([`Ask::Other`]).
    RequestPeers(InfoHash, PeerAdmission, Option<PeerPermit>),
    /// A streaming request (CR-1a-S), likewise.
    RequestSession(InfoHash, Box<dyn SessionAdmit>, Option<PeerPermit>),
    /// [`Command::RequestPeers`] naming why its caller asked.
    RequestPeersAsked(InfoHash, PeerAdmission, Option<PeerPermit>, Ask),
    /// [`Command::RequestSession`] naming why its caller asked.
    RequestSessionAsked(InfoHash, Box<dyn SessionAdmit>, Option<PeerPermit>, Ask),
    Scrape(InfoHash, oneshot::Sender<Option<DhtEstimate>>),
    SetIntensity(Intensity),
    SetPaused(bool),
    SetSampleScale(u8),
}

impl Command {
    /// An owned request that won't reach admission (a failed handoff, or
    /// still queued at shutdown): its admission closes first, so the
    /// caller sees the closed admission before the permit is back, as
    /// with a refusal; then its permit, if any. `None` for any other
    /// command.
    fn into_permit(self) -> Option<PeerPermit> {
        match self {
            Command::RequestPeers(_, admit, permit)
            | Command::RequestPeersAsked(_, admit, permit, _) => {
                drop(admit);
                permit
            }
            Command::RequestSession(_, admit, permit)
            | Command::RequestSessionAsked(_, admit, permit, _) => {
                drop(admit);
                permit
            }
            _ => None,
        }
    }
}

/// An owned terminal result. Dropping the receiver cancels the request;
/// the actor reclaims all RPCs no later than its next maintenance tick.
pub type PeerResult = oneshot::Receiver<Vec<SocketAddr>>;
/// `None` means backpressure/paused; it must not consume a network attempt.
pub type PeerAdmission = oneshot::Sender<Option<PeerResult>>;
/// One owned request's slot, under coordinated admission (CR-ADM). The
/// caller's semaphore holds [`Config::peer_slots`] of them; the actor
/// keeps the permit for as long as the request holds a slot, and dropping
/// it gives the slot back.
pub type PeerPermit = tokio::sync::OwnedSemaphorePermit;
/// Owned peer requests the actor runs or queues at once, across families:
/// one slot per logical request, however many family legs it runs.
pub const PEER_REQUEST_CAPACITY: usize = 32;

/// CR-SOFT-TIMEOUT (`dht.soft_timeout`): an owned peer lookup's query
/// unanswered this long gives its place among the 8 closest up: the next
/// candidate is asked once a lane frees, and the leg can end once 8 others
/// have answered. It keeps its lane and stays out until it's answered or
/// reaches `query_timeout`, so a leg never has more than 3 out. Checked on the maintenance tick, so with the default
/// 1 s tick the wait is 1–2 s. See
/// docs/decisions/2026-11-23-CR-SOFT-TIMEOUT.md.
pub const SOFT_TIMEOUT: Duration = Duration::from_secs(1);

/// A DHT swarm estimate (BEP 33) from the nodes closest to a hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DhtEstimate {
    pub seeds: u32,
    /// Peers that aren't seeds.
    pub peers: u32,
    /// Nodes whose filters went into the estimate: 0 means no node near
    /// the hash stores it, which is "unknown" rather than "dead".
    pub responders: u8,
}

/// A cloneable handle for peer finding, scraping and node controls.
#[derive(Debug, Clone)]
pub struct NodeHandle {
    stats: Arc<Stats>,
    commands: mpsc::Sender<Command>,
}

impl NodeHandle {
    /// Nonblocking, acknowledged peer lookup admission. There is no blind
    /// internal backlog; a full command channel rejects by closing `admit`.
    /// `true` means enqueued only; `Some` on the admission channel owns work.
    /// Dropping the returned terminal receiver cancels all family legs.
    pub fn request_peers(&self, hash: InfoHash, admit: PeerAdmission) -> bool {
        self.request_peers_with(hash, admit, None)
    }

    /// [`request_peers`](Self::request_peers) carrying the request's
    /// admission permit. The actor holds it while the request holds a slot;
    /// a failed handoff returns it here.
    pub fn request_peers_with(
        &self,
        hash: InfoHash,
        admit: PeerAdmission,
        permit: Option<PeerPermit>,
    ) -> bool {
        self.hand_off(Command::RequestPeers(hash, admit, permit))
    }

    /// [`request_peers_with`](Self::request_peers_with) naming why the
    /// caller asked. The actor only counts `ask`, on a capacity refusal
    /// (`dht_peer_capacity_rejections_by_ask_total`); admission is the
    /// same either way.
    pub fn request_peers_asked(
        &self,
        hash: InfoHash,
        admit: PeerAdmission,
        permit: Option<PeerPermit>,
        ask: Ask,
    ) -> bool {
        self.hand_off(Command::RequestPeersAsked(hash, admit, permit, ask))
    }

    /// A streaming peer request (CR-1a-S): an admitted request hands the
    /// caller a session of bounded peer batches and a separate terminal,
    /// allocated only once the actor admits it. Otherwise as
    /// [`request_peers_with`](Self::request_peers_with).
    pub fn request_session(
        &self,
        hash: InfoHash,
        admit: Box<dyn SessionAdmit>,
        permit: Option<PeerPermit>,
    ) -> bool {
        self.hand_off(Command::RequestSession(hash, admit, permit))
    }

    /// [`request_session`](Self::request_session) naming why the caller
    /// asked, as [`request_peers_asked`](Self::request_peers_asked).
    pub fn request_session_asked(
        &self,
        hash: InfoHash,
        admit: Box<dyn SessionAdmit>,
        permit: Option<PeerPermit>,
        ask: Ask,
    ) -> bool {
        self.hand_off(Command::RequestSessionAsked(hash, admit, permit, ask))
    }

    /// Hands an owned request to the actor. A full or closed command
    /// channel counts its failure and gives the request back as a
    /// refusal would: the admission closed, then the permit returned.
    fn hand_off(&self, cmd: Command) -> bool {
        let (counter, cmd) = match self.commands.try_send(cmd) {
            Ok(()) => return true,
            Err(mpsc::error::TrySendError::Full(cmd)) => (&self.stats.peer_command_full, cmd),
            Err(mpsc::error::TrySendError::Closed(cmd)) => (&self.stats.peer_command_closed, cmd),
        };
        Stats::inc(counter);
        PermitReturn::HandoffFailed.release(&self.stats, cmd.into_permit());
        false
    }

    /// Estimates a swarm's seeds and peers from the BEP 33 filters of the
    /// nodes closest to `hash`. `None` when the scrape queue is full or
    /// the node has stopped. Only counts come back: no filters and no
    /// addresses leave the node (§18.7).
    pub async fn scrape(&self, hash: InfoHash) -> Option<DhtEstimate> {
        let (tx, rx) = oneshot::channel();
        self.commands.send(Command::Scrape(hash, tx)).await.ok()?;
        rx.await.ok().flatten()
    }

    /// Runs the node at `intensity` from now on: its query and reply
    /// rates and its cap on outstanding queries (the settings registry's
    /// live change, §11). `false` if the node has stopped.
    pub async fn set_intensity(&self, intensity: Intensity) -> bool {
        self.commands
            .send(Command::SetIntensity(intensity))
            .await
            .is_ok()
    }

    /// Waits `scale` times a remote node's BEP 51 interval from its next
    /// answer on ([`Config::sample_interval_scale`], WK-10e). `false` if
    /// the node has stopped.
    pub async fn set_sample_scale(&self, scale: u8) -> bool {
        self.commands
            .send(Command::SetSampleScale(scale))
            .await
            .is_ok()
    }

    /// Pauses or resumes harvesting (the crawler's pause). Paused, the
    /// node sends no BEP 51 samples and starts no `get_peers` lookups or
    /// scrapes (legacy queued lookups wait, owned queued requests finish
    /// empty, and queued/new scrapes answer
    /// `None`), and reports no harvests. It keeps its routing table up
    /// and answers other nodes' queries. Lookups already running finish.
    /// `false` if the node has stopped.
    pub async fn set_paused(&self, paused: bool) -> bool {
        self.commands.send(Command::SetPaused(paused)).await.is_ok()
    }

    /// `None` if the node has stopped.
    pub async fn snapshot(&self) -> Option<Snapshot> {
        let (tx, rx) = oneshot::channel();
        self.commands.send(Command::Snapshot(tx)).await.ok()?;
        rx.await.ok()
    }
}

/// Binds a non-blocking UDP socket and returns it twice: as a tokio socket
/// for receiving, and as a std clone for sending. Sends never wait: a
/// `send_to` on a non-blocking UDP socket only fails when the kernel buffer
/// is full, whereas tokio's `try_send_to` also fails until the reactor has
/// seen the socket become writable, which drops a fresh node's first
/// (bootstrap) packets. IPv6 sockets are IPv6-only, so an IPv4 and an IPv6
/// socket can share a port.
///
/// With an interface (X-vpn-bind), the socket is pinned to it first, and
/// binds the address the pin gives (Windows: the interface's own).
fn bind(
    addr: SocketAddr,
    guard: Option<&lodestar_network_policy::iface::Guard>,
) -> io::Result<(UdpSocket, std::net::UdpSocket)> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    let addr = match guard {
        Some(guard) => guard.pin(&socket, addr)?,
        None => addr,
    };
    if addr.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    // Room for bursts of replies; best effort, the OS may cap it.
    let requested = 4 << 20;
    let set_errors = usize::from(socket.set_recv_buffer_size(requested).is_err());
    let receive = socket.recv_buffer_size();
    let send = socket.send_buffer_size();
    let read_errors = usize::from(receive.is_err()) + usize::from(send.is_err());
    lodestar_log::log_event!(
        crate::log_events::SOCKET_BUFFERS,
        receive_requested = requested,
        send_requested = 0usize,
        receive = receive.unwrap_or(0),
        send = send.unwrap_or(0),
        set_errors = set_errors,
        read_errors = read_errors
    );
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    let std_socket: std::net::UdpSocket = socket.into();
    let send = std_socket.try_clone()?;
    Ok((UdpSocket::from_std(std_socket)?, send))
}

/// Handle to a running node.
#[derive(Debug)]
pub struct Node {
    commands: mpsc::Sender<Command>,
    shutdown: watch::Sender<bool>,
    stats: Arc<Stats>,
    local_addrs: Vec<SocketAddr>,
    task: JoinHandle<Result<(), StateError>>,
    /// The uTP port this node attached, detached again at shutdown so
    /// the next node (a rebind after the interface came back,
    /// X-vpn-bind) can attach its own sockets.
    utp: Option<lodestar_utp::SharedPort>,
}

impl Node {
    /// Binds the sockets (so address errors surface here) and starts the
    /// node in the background. Harvested info hashes go to `harvest`
    /// (dropped and counted if it's full, so the DHT never blocks).
    pub async fn start(config: Config, harvest: Option<mpsc::Sender<Harvest>>) -> io::Result<Node> {
        if config.bind.is_empty() || config.bind.len() > 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "bind one IPv4 and/or one IPv6 address",
            ));
        }
        if config.bind.len() == 2 && config.bind[0].is_ipv6() == config.bind[1].is_ipv6() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "two sockets of the same address family",
            ));
        }
        if config.utp.as_ref().is_some_and(|u| u.attached()) {
            // Its sends would still leave from the first node's sockets.
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the uTP port is already attached to another node",
            ));
        }
        let mut sockets = Vec::new();
        let mut utp_sink = lodestar_utp::DualSink::default();
        let guard = config.guard.as_deref();
        let mut skipped = None;
        for addr in &config.bind {
            let (recv, send) = match bind(*addr, guard) {
                Ok(halves) => halves,
                // X-vpn-bind: the interface has no address of this
                // family, so that family has no socket; the other still
                // binds.
                Err(e) if lodestar_network_policy::iface::is_no_family(&e) => {
                    skipped = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            };
            if config.utp.is_some() {
                let half: Arc<dyn lodestar_utp::PacketSink> = Arc::new(send.try_clone()?);
                if addr.is_ipv4() {
                    utp_sink.v4 = Some(half);
                } else {
                    utp_sink.v6 = Some(half);
                }
            }
            sockets.push((
                transport::RecvSocket::Udp(recv),
                transport::SendSocket::Udp(send),
            ));
        }
        if let (true, Some(e)) = (sockets.is_empty(), skipped) {
            return Err(e);
        }
        let local_addrs = sockets
            .iter()
            .map(|(recv, _)| recv.local_addr())
            .collect::<io::Result<Vec<_>>>()?;
        if let Some(utp) = &config.utp {
            utp.attach(utp_sink);
        }
        let rng = {
            use rand::SeedableRng;
            rand::rngs::StdRng::from_rng(&mut rand::rng())
        };
        Ok(Node::spawn(config, sockets, local_addrs, rng, harvest))
    }

    /// Starts the actor on bound sockets. Shared by [`Node::start`] and the
    /// simulator's `testing::start`, so both get the same wiring.
    fn spawn(
        config: Config,
        sockets: Vec<(transport::RecvSocket, transport::SendSocket)>,
        local_addrs: Vec<SocketAddr>,
        rng: rand::rngs::StdRng,
        harvest: Option<mpsc::Sender<Harvest>>,
    ) -> Node {
        let stats = Arc::new(Stats::default());
        // 64 with 32 slots, as before; each slot over 32 adds one, so a
        // burst of admitted requests fits as it did (CR-1c).
        let (commands, command_rx) = mpsc::channel(32 + config.peer_slots());
        let (shutdown, shutdown_rx) = watch::channel(false);
        let utp = config.utp.clone();
        let task = tokio::spawn(actor::run(
            config,
            sockets,
            rng,
            stats.clone(),
            command_rx,
            shutdown_rx,
            harvest,
        ));
        Node {
            commands,
            shutdown,
            stats,
            local_addrs,
            task,
            utp,
        }
    }

    pub fn local_addrs(&self) -> &[SocketAddr] {
        &self.local_addrs
    }

    pub fn stats(&self) -> StatsSnapshot {
        self.stats.snapshot()
    }

    /// The simulator's seam: every ended peer request's (end time, slot
    /// residence in ms) so far ([`Stats::residences`]).
    #[cfg(feature = "testing")]
    pub fn residences(&self) -> Vec<(tokio::time::Instant, u64)> {
        self.stats
            .residences
            .lock()
            .expect("residences lock")
            .clone()
    }

    /// A handle that can outlive borrows of the node, for scrapes.
    pub fn handle(&self) -> NodeHandle {
        NodeHandle {
            stats: self.stats.clone(),
            commands: self.commands.clone(),
        }
    }

    /// Asks the node to look up peers for a hash (strategy 3: hashes with
    /// no peer yet). The result arrives as a [`Source::Lookup`] harvest.
    /// Returns `false` if the request queue is full.
    pub fn get_peers(&self, info_hash: InfoHash) -> bool {
        self.commands.try_send(Command::GetPeers(info_hash)).is_ok()
    }

    /// `None` if the node has stopped.
    pub async fn snapshot(&self) -> Option<Snapshot> {
        let (tx, rx) = oneshot::channel();
        self.commands.send(Command::Snapshot(tx)).await.ok()?;
        rx.await.ok()
    }

    /// Stops the node, saving its state when persistence is on.
    pub async fn shutdown(self) -> Result<(), StateError> {
        let _ = self.shutdown.send(true);
        let result = match self.task.await {
            Ok(result) => result,
            Err(e) => Err(StateError::Io(io::Error::other(e))),
        };
        // The actor and its sockets are gone: the port is free again.
        if let Some(utp) = &self.utp {
            utp.detach();
        }
        result
    }
}

#[cfg(test)]
mod reply_ratio_tests {
    use super::StatsSnapshot;

    fn stats(sent: u64, answered: u64, timeouts: u64) -> StatsSnapshot {
        StatsSnapshot {
            queries_out: sent,
            responses_in: answered,
            answered,
            timeouts,
            outstanding: sent - answered - timeouts,
            ..StatsSnapshot::default()
        }
    }

    /// Unknown until a query has resolved, however many are out.
    #[test]
    fn nothing_resolved_is_unknown() {
        assert_eq!(StatsSnapshot::default().reply_ratio(), None);
        assert_eq!(stats(40, 0, 0).reply_ratio(), None);
    }

    /// Queries still awaiting their reply don't lower the ratio: the same
    /// answers and timeouts give the same ratio whatever is in flight.
    #[test]
    fn queries_in_flight_dont_lower_it() {
        let settled = stats(10, 9, 1).reply_ratio();
        assert_eq!(settled, Some(0.9));
        for in_flight in [1, 10, 1_000] {
            assert_eq!(stats(10 + in_flight, 9, 1).reply_ratio(), settled);
        }
    }

    /// Timeouts lower it.
    #[test]
    fn timeouts_lower_it() {
        assert_eq!(stats(4, 4, 0).reply_ratio(), Some(1.0));
        assert_eq!(stats(4, 1, 3).reply_ratio(), Some(0.25));
        assert_eq!(stats(4, 0, 4).reply_ratio(), Some(0.0));
    }

    /// Reply packets that answered no query (late, duplicate, unknown or
    /// spoofed) don't raise it: only matched answers count.
    #[test]
    fn stray_reply_packets_dont_raise_it() {
        let mut s = stats(4, 1, 3);
        s.responses_in += 50;
        s.errors_in += 50;
        assert_eq!(s.reply_ratio(), Some(0.25));
    }
}

#[cfg(test)]
mod routing_gauge_tests {
    use super::Stats;
    use std::sync::atomic::Ordering;

    /// A snapshot between the tick's two stores can't show more good
    /// nodes than nodes, whichever way the table moved.
    #[test]
    fn good_never_reads_above_the_size() {
        let s = Stats::default();
        s.routing_good_nodes.store(5, Ordering::Relaxed);
        s.routing_nodes.store(3, Ordering::Relaxed);
        let snap = s.snapshot();
        assert_eq!((snap.routing_nodes, snap.routing_good_nodes), (3, 3));
        s.routing_nodes.store(9, Ordering::Relaxed);
        let snap = s.snapshot();
        assert_eq!((snap.routing_nodes, snap.routing_good_nodes), (9, 5));
    }
}
