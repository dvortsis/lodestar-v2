//! Crawl scheduler v1: the shared metadata-fetch pool (architecture §18.4).
//!
//! Keys from every source queue here. Keys with peers wait in one queue
//! per source; a deficit round robin over the sources, weighted by
//! priority, decides whose key gets the next socket, so a flood from one
//! source can't starve the others. User-interest keys jump the queue. The
//! global hard caps (sockets, connections per IP, queued keys, outstanding
//! peer lookups) always win.
//!
//! A key without peers asks the peer-finder plugins (the DHT's `get_peers`)
//! and waits; when every known peer has failed it asks again, with
//! exponential back-off, up to a retry limit. Each key leaves the pool
//! exactly once: fetched, or lost with a reason recorded in the funnel.
//!
//! One task owns all the state. Fetches run as child tasks and report back.
//!
//! Info dicts are held to a byte budget (`max_held_bytes`). A fetch
//! reserves its result's bytes once the peer has announced the size, before
//! it downloads them (X-fetch-meta-reserve), and waits while the budget is
//! full. The pool counts a finished result from then until the consumer
//! takes it from the output channel. It starts no fetch while the budget
//! is full, while a whole reservation or a growth waits, or while a result
//! waits for a channel slot.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::Duration;

use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, FetchOptions, Fetched, Reserve};
use lodestar_store::{QueuedKey, SourceId};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::{Id, JoinHandle, JoinSet};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::funnel::{Funnel, Loss, Stage};
use crate::plugin::{BoxFuture, Discovery, LookupSession, PeerRequest, Shutdown, Terminal};

mod admission;
pub mod backlog;
pub use admission::FreshBand;
use admission::{Admission, Class, Grant, T1_BURST, T1_MAX_WAIT, T1_WAITING, WaitKind, Waiter};

/// Why the pool asked a finder for a key's peers (`PeerRequest::ask`,
/// X-capacity-source-by-pool-reason): the key's wait kind and the queue it
/// went out from, as the pool's own `fetch_admission_*{kind,class}` name
/// them. A finder only counts it; nothing the pool or a finder decides
/// reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolAsk {
    pub kind: AskKind,
    pub class: AskClass,
}

/// [`PoolAsk::kind`]: why the key is due a lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskKind {
    /// Discovered, or restored from the saved queue.
    Arrival,
    /// Its back-off ended, or interest cut it short. Without coordinated
    /// admission, also a key that waited in the backlog for a free lookup.
    Retry,
    /// Sent once and refused, unacknowledged or dropped by a pause
    /// (coordinated admission only).
    Requeue,
}

/// [`PoolAsk::class`]: the queue the key's lookup went out from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskClass {
    Interactive,
    Background,
    /// CR-HINT-FIRST's T1.
    Hinted,
}

impl PoolAsk {
    fn new(kind: WaitKind, class: Class) -> PoolAsk {
        PoolAsk {
            kind: match kind {
                WaitKind::Arrival => AskKind::Arrival,
                WaitKind::Retry => AskKind::Retry,
                WaitKind::Requeue => AskKind::Requeue,
            },
            class: match class {
                Class::Interactive => AskClass::Interactive,
                Class::Background => AskClass::Background,
                Class::Hinted => AskClass::Hinted,
            },
        }
    }
}

/// The owned-request map, the one map whose iteration order reaches
/// scheduling (`poll_replies`). Production keeps the randomly keyed std hash
/// table; the `testing` feature swaps in a B-tree so the crawler simulator
/// (`crates/crawler-sim`) repeats across runs, platforms and toolchains.
#[cfg(not(feature = "testing"))]
type RequestMap = HashMap<InfoHash, Request>;
#[cfg(feature = "testing")]
type RequestMap = std::collections::BTreeMap<InfoHash, Request>;

/// Fetches one key from one peer.
pub trait Fetcher: Send + Sync + 'static {
    fn allows(&self, _peer: SocketAddr) -> bool {
        true
    }

    fn fetch(
        &self,
        peer: SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>>;

    /// [`fetch`](Self::fetch), reserving the result's bytes from the pool's
    /// budget before downloading them ([`Reservation::reserve`]). The pool
    /// always calls this one. By default it reserves nothing, and the pool
    /// counts the result's bytes once it's finished, so the budget then
    /// holds only after the fact.
    fn fetch_reserving(
        &self,
        peer: SocketAddr,
        key: InfoHash,
        reservation: Reservation,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        drop(reservation);
        self.fetch(peer, key)
    }
}

/// The real fetcher: TCP with MSE (§6).
#[derive(Debug, Clone, Default)]
pub struct PeerWireFetcher(pub FetchOptions);

impl Fetcher for PeerWireFetcher {
    fn allows(&self, peer: SocketAddr) -> bool {
        self.0.allows(peer)
    }

    fn fetch(
        &self,
        peer: SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let opts = self.0.clone();
        Box::pin(async move {
            lodestar_peer_wire::fetch(peer, key, &opts)
                .await
                .map_err(|e| e.kind())
        })
    }

    /// Peer-wire reserves at the extended handshake, with the bound of
    /// what its result can hold (`lodestar_peer_wire::Reserve`).
    fn fetch_reserving(
        &self,
        peer: SocketAddr,
        key: InfoHash,
        reservation: Reservation,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let mut opts = self.0.clone();
        reservation.late_after(opts.timeout / 2);
        let behind = reservation.clone();
        opts.reserve = Some(Reserve(Arc::new(move |now, total| {
            let r = reservation.clone();
            Box::pin(async move { r.reserve(now, total).await })
        })));
        Box::pin(async move {
            lodestar_peer_wire::fetch(peer, key, &opts)
                .await
                .map_err(|e| {
                    if matches!(e, lodestar_peer_wire::Error::Behind) {
                        behind.behind();
                    }
                    e.kind()
                })
        })
    }
}

#[derive(Debug, Clone)]
pub struct PoolConfig {
    /// Concurrent fetches (§6 default 400; set by the intensity preset).
    pub max_sockets: usize,
    /// Concurrent connections to one IP.
    pub per_ip: usize,
    /// A fleet member's per-peer-IP share from the start (WK-10e), so it
    /// never dials before it has it; `None` (the default) is `per_ip`
    /// alone. [`PoolHandle::set_ip_cap`] changes it.
    pub ip_cap: IpCap,
    /// Whether it may dial now; `None` (the default) is always.
    pub gate: DialGate,
    /// Keys queued or in flight; beyond this the oldest idle key is evicted.
    pub max_pending: usize,
    pub max_peers_per_key: usize,
    /// Peer lookups in flight across all peer finders.
    pub max_lookups: usize,
    /// How long a lookup may take to produce peers.
    pub lookup_wait: Duration,
    /// Wait before the second lookup; quadrupled for each later one.
    /// A minimum 1 ms delay prevents zero-duration rejection retry loops.
    pub retry_backoff: Duration,
    /// Lookups per key before it's given up as lost.
    pub max_attempts: u16,
    /// Recently fetched keys remembered, so a rediscovery racing the writer
    /// isn't fetched twice.
    pub recent: usize,
    /// Start paused (the crawler's pause): see [`PoolHandle::set_paused`].
    pub paused: bool,
    /// Coordinated admission (CR-ADM, `dht.coordinated_admission`): ask a
    /// finder only with one of its permits, and queue for one otherwise.
    /// Off, a full finder refuses and the key backs off, but for a
    /// [`WANTED`] one, which waits for a slot to free.
    pub coordinated_admission: bool,
    /// The finder's own cap on owned requests (the DHT's
    /// `PEER_REQUEST_CAPACITY`): its permits under coordinated admission,
    /// and what the [`WANTED`] keys' share is a share of either way.
    pub finder_capacity: usize,
    /// Streaming peers (CR-1a-S, `dht.streaming_peers`): ask finders for a
    /// [`LookupSession`], so a fetch can start on the first batch while the
    /// lookup keeps its slot until it ends. Off, the pool behaves exactly
    /// as before the switch existed.
    pub streaming_peers: bool,
    /// The byte budget for info dicts (X-fetch-pool-bytes,
    /// X-fetch-meta-reserve): what fetches in flight have reserved for
    /// their results, plus finished results not yet joined, waiting for a
    /// slot in the output channel, or in the channel and not yet taken.
    /// Each is weighed by [`weigh`]. A fetch reserves once its peer has
    /// announced the size and before it downloads, and waits while the
    /// budget is full, so with [`PeerWireFetcher`] the total never passes
    /// the budget, except by one dict larger than the whole budget, which
    /// is fetched alone. A [`Fetcher`] that doesn't reserve is counted once
    /// its result is in, so then the total can pass the budget by what its
    /// fetches in flight bring. See
    /// `docs/decisions/2026-11-06-X-fetch-meta-reserve.md`.
    pub max_held_bytes: usize,
    /// CR-HINT-FIRST (`dht.hint_first`): a new key a trusted source marks
    /// [`Found::hint`](crate::plugin::Found::hint) waits for its first
    /// lookup in CR-2's T1 tier, between interactive and background
    /// (`admission::T1_WAITING`, `T1_BURST`, `T1_MAX_WAIT`). Off, the
    /// pool behaves exactly as before the switch existed.
    pub hint_first: bool,
    /// The sources whose hint marks are honoured: the DHT plugin's alone,
    /// which the pipeline fills in with the switch on. Empty trusts none.
    pub hint_sources: Vec<SourceId>,
    /// X-latency-searchable, under coordinated admission: a key's first
    /// lookup waits in a fresh band served newest first, ahead of the
    /// background FIFO (`admission::FreshBand`, owner-decisions §2.115).
    /// `None` keeps the one FIFO.
    pub fresh_band: Option<FreshBand>,
}

/// The largest info dict a pool with a budget of `max_held_bytes` fetches:
/// its reservation (the dict, the key, the client name and the PEX list,
/// within a 32 KiB margin) must fit beside the floor, which small dicts
/// keep. A [`FetchOptions::max_metadata`](lodestar_peer_wire::FetchOptions)
/// above it is never granted room.
pub const fn largest_dict(max_held_bytes: usize) -> usize {
    (max_held_bytes - max_held_bytes / FLOOR_SHARE as usize).saturating_sub(32 << 10)
}

/// A large claim whose room took this long in all, its first window's and
/// its growth's, leaves its peer too little time: a timeout after it, if
/// the peer was still sending, isn't the peer's ([`LATE_WAITS_FREE`]).
/// Half the default fetch timeout; a fetcher with another timeout sets
/// half of its own ([`Reservation::late_after`]).
const LATE_ROOM: Duration = Duration::from_secs(4);

/// Late wait-outs a key may have uncharged, apart from
/// [`RESERVE_WAITS_FREE`]; the next is charged.
pub const LATE_WAITS_FREE: u8 = 4;

/// [`PoolConfig::max_held_bytes`]'s default: 64 MiB.
pub const MAX_HELD_BYTES: usize = 64 << 20;

/// The bytes a fetched key holds: an upper estimate, with its heap.
pub fn weigh(fetched: &Fetched) -> u64 {
    let heap = fetched.info.capacity()
        + fetched.pex.capacity() * std::mem::size_of::<SocketAddr>()
        + fetched.client.as_ref().map_or(0, String::capacity);
    (std::mem::size_of::<FetchedKey>() + heap) as u64
}

/// How long a stopping pool waits for its consumer to take the results it
/// still holds. After that the rest go back into the saved queue, as they
/// do when the consumer is gone.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(5);

/// Networks (an IPv4 /24, an IPv6 /48) whose peers must say a key's dict
/// is over the size limit before the key is lost for it. A peer's
/// `metadata_size` is its own claim, checked by nothing, so one peer or
/// one network can't end a key; an oversize torrent gets the same answer
/// from every peer, and each answer costs a handshake and no download.
pub const OVERSIZE_AGREE: usize = 3;

/// Reserve timeouts a key may have without one being charged as
/// a failed fetch (runner, 2026-11-07): enough to ride out a burst, but a
/// key that keeps waiting out (a large dict behind steady small ones) uses
/// up its peers and attempts in the end, like any timeout.
pub const RESERVE_WAITS_FREE: u8 = 3;

/// The pool's byte budget (X-fetch-meta-reserve): what fetches in flight
/// have reserved for their results, plus the bytes of finished results the
/// pool holds, against [`PoolConfig::max_held_bytes`]. Both are in
/// [`weigh`]'s units.
///
/// A fetch of a dict over 64 KiB reserves in two steps: its first request
/// at the handshake (a *partial* claim), the rest once its peer has sent
/// the whole first window (*growth*). Peer-wire's first request is the
/// 64 KiB window and one more piece, 80 KiB of dict, for a dict over five
/// pieces, and the window alone for one of exactly five
/// (CR-UTP-FIRST-WINDOW); the rules below work in each claim's own bytes
/// and assume neither size. A claim that's granted never waits
/// again, except a partial one for its growth. Two rules keep that from
/// deadlocking:
/// - **Growth goes first.** While a growth waits, nothing is granted that
///   would take the room it needs (small claims inside the floor, and a
///   first request only if the waiting growth still fits beside it), so
///   the bytes it needs can only come free: fetches that hold their whole
///   reservation finish, and the consumer takes held results.
/// - **Partial claims leave room for any one of them to grow.** A partial
///   claim is admitted only if the partial claims' bytes plus the largest
///   growth any of them still needs fit the budget. So once the rest has
///   drained, the oldest growth always fits beside the other partial
///   claims, which wait behind it holding only their first requests.
///
/// Partial claims wait in their own queue. One held back by its own rule
/// holds up nothing else; the oldest, when it passes its rule and only
/// lacks room, goes before new whole claims, so steady small traffic
/// can't keep a large dict out. One held back by its network's share waits
/// apart, holding up no other network, but keeps its place: once the share
/// has room, a network's oldest takes it back, so younger claims, of its
/// network or another, never overtake it (X-pool-past-cap-room).
///
/// Small dicts, which are most of them, keep room of their own
/// (X-fetch-room-fix):
/// - **A floor for small claims.** Partial and grown claims together stay
///   within the budget less its floor ([`Budget::floor`]), so that much is
///   always left for whole claims of [`SMALL_CLAIM`] or less and for
///   finished results. While a growth or a room-starved partial claim
///   waits, small claims are still granted, inside the floor only: what
///   lies outside it then only comes free, which is what the waiting claim
///   needs. So a waiting growth never stops a small fetch, or dispatch.
/// - **Grown claims are capped.** Together they stay within
///   [`Budget::grown_cap`], and one network (an IPv4 /24, an IPv6 /48) has
///   one at a time. A growth held back by either cap waits apart, holding
///   up nothing, as a partial claim held back by its own rule does. A
///   growth with no other grown claim beside it is let past both the cap
///   and the floor, so a pool can still fetch one dict larger than those
///   leave; small claims then keep what is left of the floor.
#[derive(Debug)]
struct Budget {
    limit: u64,
    state: std::sync::Mutex<BudgetState>,
    /// Woken whenever bytes are released, for reservations waiting.
    freed: Notify,
    /// Woken when a reservation stops waiting, so the pool can dispatch.
    settled: Notify,
}

#[derive(Debug, Default)]
struct BudgetState {
    reserved: u64,
    held: u64,
    /// Waiting first reservations of whole results, oldest first, by claim
    /// id. Only the oldest may take room, so a large one isn't starved by
    /// small ones.
    queue: VecDeque<u64>,
    /// Waiting first reservations of partial claims, oldest place first.
    /// Apart from `queue`, so a partial claim held back by its own rule (a
    /// liar's claim, perhaps) never holds up a whole one that fits. Only
    /// the front may take room, and [`BudgetState::order`] keeps the front
    /// the oldest claim whose network's share has room for it.
    ///
    /// With `apart`, bounded by the fetches in flight, one claim each: the
    /// pool's `max_sockets` (400 by default, 1,000 in the most intense
    /// preset, 200 in a worker, and at most 4,096 by setting). Each
    /// [`BudgetState::order`] looks at the front and at each network's
    /// oldest held-back claim, and allocates nothing but the queues' own
    /// room. Each broadcast on `freed` has every waiter run it, so a
    /// broadcast costs waiters × networks waiting apart: the same order as
    /// the `contains`/`retain` each waiter ran before. Networks waiting
    /// apart are at most the held-back claims, so at most `max_sockets`,
    /// and in practice the few networks over their share at once.
    partials: VecDeque<PartialWait>,
    /// Partial claims held back by their network's share, by network,
    /// oldest first, each keeping its place. A network's oldest takes its
    /// place back in `partials` once the share has room for it and it's
    /// older than the front, so younger claims, of its network or another,
    /// never overtake it; while it waits here it holds up no other
    /// network's claim. Never an empty queue.
    apart: HashMap<Net, VecDeque<PartialWait>>,
    /// The claims in `apart`.
    apart_ids: HashSet<u64>,
    /// The next place handed out (from 1).
    next_place: u64,
    /// The partial claim at the head of `partials` if it passes its own
    /// rule and only lacks room: it goes before whole first claims, and the
    /// pool starts no fetch, until it's granted or leaves, or a claim that
    /// takes its place back goes ahead of it. Never any claim but the head.
    starved: Option<u64>,
    /// Waiting growths, oldest first, each with the bytes it wants in all
    /// and its first window's bytes; they go before any first reservation
    /// outside the floor.
    growth: VecDeque<(u64, u64, u64, bool)>,
    /// Bytes held by partial claims, and the growth each proven one still
    /// needs. A partial claim is proven once its first window is in (it
    /// asks to grow); until then its announced size doesn't count toward
    /// admission.
    partial: u64,
    needs: BTreeMap<u64, usize>,
    /// Bytes reserved by whole claims of [`SMALL_CLAIM`] or less.
    small: u64,
    /// Bytes reserved by grown claims, and the networks that have one.
    grown: u64,
    grown_nets: HashSet<Net>,
    /// Bytes held by partial claims, by network.
    partial_nets: HashMap<Net, u64>,
    /// Partial claims held now.
    partial_claims: usize,
    /// The growth at the front of the queue, while it waits.
    wait: Option<FrontWait>,
    next_id: u64,
}

/// A partial claim waiting for its first reservation.
#[derive(Debug, Clone, Copy)]
struct PartialWait {
    /// Its place: the order it first asked in.
    place: u64,
    id: u64,
    net: Option<Net>,
    want: u64,
}

/// The front of the growth queue while it waits: who may pass it, and how
/// often it has been passed.
#[derive(Debug, Default)]
struct FrontWait {
    front: u64,
    /// Partial claims held when it began to wait: the most that can pass
    /// it.
    before: usize,
    passes: usize,
    /// First windows admitted while it waits; none of them may pass it.
    admitted: HashSet<u64>,
    /// The networks of the claims that passed it.
    passer_nets: HashSet<Net>,
}

impl BudgetState {
    /// Starts the front's wait record when the front changes.
    fn refresh_wait(&mut self) {
        match self.growth.front() {
            None => self.wait = None,
            Some(&(front, ..)) => {
                if self.wait.as_ref().is_none_or(|w| w.front != front) {
                    self.wait = Some(FrontWait {
                        front,
                        before: self.partial_claims,
                        ..FrontWait::default()
                    });
                }
            }
        }
    }

    /// A partial claim's first window, its need not yet counted.
    fn add_partial(&mut self, bytes: u64) {
        self.partial += bytes;
        self.partial_claims += 1;
    }

    /// A partial claim's first window is in: its need counts from now.
    fn prove(&mut self, need: u64) {
        *self.needs.entry(need).or_insert(0) += 1;
    }

    fn remove_need(&mut self, bytes: u64, need: u64, proven: bool) {
        if need == 0 {
            return;
        }
        self.partial = self.partial.saturating_sub(bytes);
        self.partial_claims = self.partial_claims.saturating_sub(1);
        if !proven {
            return;
        }
        if let Some(n) = self.needs.get_mut(&need) {
            *n -= 1;
            if *n == 0 {
                self.needs.remove(&need);
            }
        }
    }

    fn largest_need(&self) -> u64 {
        self.needs.last_key_value().map_or(0, |(need, _)| *need)
    }

    /// Whether a claim that goes before small ones waits: a growth no cap
    /// holds back, or a partial claim that only lacks room.
    fn large_waits(&self) -> bool {
        !self.growth.is_empty() || self.starved.is_some()
    }

    /// What small claims and finished results together may hold while a
    /// large one waits: the floor, less whatever the oldest waiting growth
    /// needs of it to fit the budget at all.
    fn small_room(&self, limit: u64) -> u64 {
        let floor = limit / FLOOR_SHARE;
        match self.growth.front() {
            Some(&(_, want, ..)) => floor.min(limit.saturating_sub(want)),
            None => floor,
        }
    }

    /// The claim at the head of `partials`.
    fn head(&self) -> Option<u64> {
        self.partials.front().map(|w| w.id)
    }

    /// Puts `w` in its network's `apart` queue, in order of place.
    fn hold_apart(&mut self, w: PartialWait, net: Net) {
        let waiting = self.apart.entry(net).or_default();
        let at = waiting.partition_point(|o| o.place < w.place);
        waiting.insert(at, w);
        self.apart_ids.insert(w.id);
    }

    /// Takes `claim` out of `partials` or its network's `apart` queue.
    fn leave_partials(&mut self, claim: &Claim) {
        if claim.place.swap(0, Ordering::Relaxed) == 0 {
            return;
        }
        if !self.apart_ids.remove(&claim.id) {
            // A granted claim is the head; one that leaves while it waits
            // (cancelled, or its fetch's deadline) may be anywhere.
            if self.head() == Some(claim.id) {
                self.partials.pop_front();
            } else {
                self.partials.retain(|w| w.id != claim.id);
            }
        } else if let Some(net) = claim.net
            && let std::collections::hash_map::Entry::Occupied(mut waiting) = self.apart.entry(net)
        {
            waiting.get_mut().retain(|w| w.id != claim.id);
            if waiting.get().is_empty() {
                waiting.remove();
            }
        }
    }

    /// Keeps the front of `partials` the oldest claim whose network's
    /// share has room for it, whichever waiter looks first: a front its
    /// network's share holds back moves to `apart`, and the oldest of the
    /// networks' oldest held-back claims that now fits and is older than
    /// the front takes its place back. A `starved` claim that's no longer
    /// the front loses its precedence. Returns whether the front changed,
    /// so the waiters (and dispatch) look again; called again, it changes
    /// nothing.
    fn order(&mut self, room: u64) -> bool {
        let before = self.head();
        while let Some(&w) = self.partials.front()
            && let Some(net) = w.net
            && (self.net_partials_full(w.net, w.want, room)
                || self
                    .apart
                    .get(&net)
                    .and_then(VecDeque::front)
                    .is_some_and(|older| older.place < w.place))
        {
            self.partials.pop_front();
            self.hold_apart(w, net);
        }
        let front = self.partials.front().map(|w| w.place);
        let back = self
            .apart
            .values()
            .filter_map(VecDeque::front)
            .filter(|w| front.is_none_or(|f| w.place < f))
            .filter(|w| !self.net_partials_full(w.net, w.want, room))
            .min_by_key(|w| w.place)
            .copied();
        if let Some(w) = back
            && let Some(net) = w.net
            && let std::collections::hash_map::Entry::Occupied(mut waiting) = self.apart.entry(net)
        {
            waiting.get_mut().pop_front();
            if waiting.get().is_empty() {
                waiting.remove();
            }
            self.apart_ids.remove(&w.id);
            self.partials.push_front(w);
        }
        let changed = self.head() != before;
        if changed && self.starved.is_some_and(|id| self.head() != Some(id)) {
            self.starved = None;
        }
        changed
    }

    /// Whether `net` already holds its share of the room for partial
    /// claims, so another of its claims of `want` must wait. A network's
    /// first partial claim is always let in.
    fn net_partials_full(&self, net: Option<Net>, want: u64, room: u64) -> bool {
        let Some(net) = net else {
            return false;
        };
        let held = self.partial_nets.get(&net).copied().unwrap_or(0);
        held > 0 && held.saturating_add(want) > room / PARTIAL_NET_SHARE
    }

    /// Takes a claim's bytes out of the counts of its kind.
    fn uncount(&mut self, claim: &Claim, bytes: u64, need: u64) {
        if need > 0
            && let Some(net) = claim.net
            && let std::collections::hash_map::Entry::Occupied(mut held) =
                self.partial_nets.entry(net)
        {
            *held.get_mut() = held.get().saturating_sub(bytes);
            if *held.get() == 0 {
                held.remove();
            }
        }
        let proven = need > 0 && claim.proven.swap(false, Ordering::Relaxed);
        self.remove_need(bytes, need, proven);
        match claim.kind.swap(KIND_NONE, Ordering::Relaxed) {
            KIND_SMALL => self.small = self.small.saturating_sub(bytes),
            KIND_GROWN => {
                self.grown = self.grown.saturating_sub(bytes);
                if let Some(net) = claim.net {
                    self.grown_nets.remove(&net);
                }
            }
            KIND_LARGE => self.grown = self.grown.saturating_sub(bytes),
            _ => {}
        }
    }
}

/// A whole claim of at most this is a small one, with the floor's room: a
/// dict of one first window (64 KiB) with its client name and PEX peers,
/// as peer-wire bounds it, and the key. Peer-wire reserves no dict over one
/// window whole (CR-UTP-FIRST-WINDOW), so every whole claim it makes for a
/// dict of four pieces or fewer fits.
pub const SMALL_CLAIM: u64 = 80 << 10;

/// The floor is this share of the budget (a quarter), and grown claims
/// may hold [`GROWN_SHARE`] of it (a half).
const FLOOR_SHARE: u64 = 4;
const GROWN_SHARE: u64 = 2;
/// A network's partial claims may hold this share of the room beside the
/// floor (an eighth), so several networks share it.
const PARTIAL_NET_SHARE: u64 = 8;

const KIND_NONE: u8 = 0;
const KIND_SMALL: u8 = 1;
const KIND_GROWN: u8 = 2;
/// Counted with the grown bytes, without a network's place.
const KIND_LARGE: u8 = 3;

impl Budget {
    fn new(limit: usize) -> Budget {
        Budget {
            limit: limit as u64,
            state: std::sync::Mutex::new(BudgetState::default()),
            freed: Notify::new(),
            settled: Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BudgetState> {
        // Nothing under it panics (the counts saturate), so a poisoned
        // lock would still hold the best counts known.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Held and reserved bytes, read together.
    fn usage(&self) -> (u64, u64) {
        let s = self.lock();
        (s.held, s.reserved)
    }

    /// The room kept for small claims and finished results.
    fn floor(&self) -> u64 {
        self.limit / FLOOR_SHARE
    }

    /// The most grown claims hold together. One alone may pass it, up to
    /// the floor.
    fn grown_cap(&self) -> u64 {
        self.limit / GROWN_SHARE
    }

    /// Room for another fetch: under the budget, no whole reservation
    /// waiting and, while a growth or a room-starved partial claim waits,
    /// room left in the floor (a fetch of a small dict would be granted;
    /// what a fetch will ask for isn't known before its handshake). A claim
    /// held back by a rule of its own doesn't stop dispatch: it may be a
    /// liar's. It first puts the partial claims' queue in order
    /// ([`BudgetState::order`]), which may clear a stale `starved` and
    /// wake the waiters.
    fn has_room(&self) -> bool {
        let mut s = self.lock();
        if s.order(self.limit - self.floor()) {
            self.freed.notify_waiters();
        }
        s.queue.is_empty()
            && s.reserved.saturating_add(s.held) < self.limit
            && (!s.large_waits() || s.small.saturating_add(s.held) < s.small_room(self.limit))
    }

    /// Bytes the pool no longer holds.
    fn release_held(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut s = self.lock();
        s.held = s.held.saturating_sub(bytes);
        drop(s);
        self.freed.notify_waiters();
    }
}

/// One fetch's claim on the pool's byte budget, handed to
/// [`Fetcher::fetch_reserving`]. Clones share one claim, released when the
/// last of them is dropped: whether the fetch succeeded, failed, timed
/// out, was cancelled or panicked. A success turns the claim into the
/// held bytes of its result instead.
#[derive(Debug, Clone)]
pub struct Reservation(Arc<Claim>);

#[derive(Debug)]
struct Claim {
    budget: Arc<Budget>,
    id: u64,
    /// Bytes reserved; changed only under the budget's lock.
    bytes: AtomicU64,
    /// For a partial claim, the growth it still needs (0 otherwise);
    /// changed only under the budget's lock.
    need: AtomicU64,
    /// Set while waiting for room and left set if the wait never ended:
    /// the fetch ran out of time waiting, not because of its peer.
    waited_out: AtomicBool,
    /// Its network's share, or that network's one grown claim, held it back
    /// at some time: whatever it waited for after that, a wait is then its
    /// network's.
    by_net: AtomicBool,
    /// The peer's network, for the one grown claim a network may have;
    /// `None`: not counted by network.
    net: Option<Net>,
    /// Which of the budget's counts the bytes are in (`KIND_*`); changed
    /// only under the budget's lock.
    kind: AtomicU8,
    /// A partial claim whose first window is in, so its need counts toward
    /// admission; changed only under the budget's lock.
    proven: AtomicBool,
    /// A retry whose last attempt waited out late: its growth goes ahead of
    /// growths without credit.
    credit: bool,
    /// How long its reservations have waited for room, in ms.
    room_wait_ms: AtomicU64,
    /// From how long a wait, in ms, its room came late ([`LATE_ROOM`]).
    late_room_ms: AtomicU64,
    /// It grew after waiting [`LATE_ROOM`] or longer for room in all.
    long_wait: AtomicBool,
    /// Its fetch ended for falling behind the pace a large dict must keep.
    behind: AtomicBool,
    /// Its place among waiting partial claims (0 while it has none);
    /// changed only under the budget's lock.
    place: AtomicU64,
}

impl Reservation {
    #[cfg(test)]
    fn new(budget: Arc<Budget>) -> Reservation {
        Reservation::for_peer(budget, None)
    }

    /// A claim for a fetch from a peer in `net`.
    #[cfg(test)]
    fn for_peer(budget: Arc<Budget>, net: Option<Net>) -> Reservation {
        Reservation::for_retry(budget, net, false)
    }

    /// A claim for a fetch from a peer in `net`; `credit` for a retry whose
    /// last attempt waited out late.
    fn for_retry(budget: Arc<Budget>, net: Option<Net>, credit: bool) -> Reservation {
        let id = {
            let mut s = budget.lock();
            s.next_id += 1;
            s.next_id
        };
        Reservation(Arc::new(Claim {
            budget,
            id,
            bytes: AtomicU64::new(0),
            need: AtomicU64::new(0),
            waited_out: AtomicBool::new(false),
            by_net: AtomicBool::new(false),
            net,
            kind: AtomicU8::new(KIND_NONE),
            proven: AtomicBool::new(false),
            credit,
            room_wait_ms: AtomicU64::new(0),
            late_room_ms: AtomicU64::new(LATE_ROOM.as_millis() as u64),
            long_wait: AtomicBool::new(false),
            behind: AtomicBool::new(false),
            place: AtomicU64::new(0),
        }))
    }

    /// Reserves room for `now` heap bytes of a result whose heap holds at
    /// most `total` (each with the [`FetchedKey`] itself, [`weigh`]'s
    /// units), waiting while the budget has no room. `now < total` makes a
    /// partial claim, which a later call grows once, to `total`
    /// (peer-wire's two steps, `lodestar_peer_wire::Reserve`). Called again
    /// with less, it keeps what it has.
    ///
    /// A first reservation that finds nothing else reserved or held always
    /// gets its room, so even a dict larger than the whole budget is
    /// fetched, alone. Waiting reservations are served oldest first,
    /// growths before first reservations. Cancel-safe: dropped while
    /// waiting, it leaves its queue and keeps only what it had.
    pub async fn reserve(&self, now: usize, total: usize) {
        let key = std::mem::size_of::<FetchedKey>() as u64;
        let want_total = key.saturating_add(total as u64);
        let want = key.saturating_add(now as u64).min(want_total);
        let claim = &*self.0;
        let budget = &*claim.budget;
        let mut queued: Option<Queued<'_>> = None;
        let growing = claim.bytes.load(Ordering::Relaxed) > 0;
        let asked = tokio::time::Instant::now();
        loop {
            let freed = budget.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            // The first failure joins its queue under the same lock as the
            // check, so no other claim can slip in between.
            if self.try_grow(want, want_total, queued.is_none()) {
                if let Some(q) = queued.take() {
                    claim.waited_out.store(false, Ordering::Relaxed);
                    drop(q);
                }
                // Both steps' waits count: together they leave the peer
                // its time.
                let waited = u64::try_from(asked.elapsed().as_millis()).unwrap_or(u64::MAX);
                let total = claim.room_wait_ms.fetch_add(waited, Ordering::Relaxed) + waited;
                if growing && total >= claim.late_room_ms.load(Ordering::Relaxed) {
                    claim.long_wait.store(true, Ordering::Relaxed);
                }
                return;
            }
            if queued.is_none() {
                claim.waited_out.store(true, Ordering::Relaxed);
                queued = Some(Queued(claim));
            }
            freed.await;
        }
    }

    /// Takes the room for `want` bytes (of `want_total`) if the rules in
    /// [`Budget`] allow it now.
    fn try_grow(&self, want: u64, want_total: u64, enqueue: bool) -> bool {
        let claim = &*self.0;
        let budget = &*claim.budget;
        let mut s = budget.lock();
        let growing = claim.bytes.load(Ordering::Relaxed) > 0;
        if self.grant(&mut s, want, want_total) {
            drop(s);
            // A growth leaves the partial claims: its network's next may
            // now be let in.
            if growing {
                budget.freed.notify_waiters();
            }
            return true;
        }
        // A growth joins and leaves its queue in `grant`, as the caps let
        // it; so does a partial claim, in `partials` or its network's
        // `apart` queue.
        if enqueue && claim.bytes.load(Ordering::Relaxed) == 0 && want >= want_total {
            s.queue.push_back(claim.id);
        }
        let by_net = claim.net.is_some_and(|net| match growing {
            true => s.grown_nets.contains(&net),
            false => (s.apart.get(&net)).is_some_and(|q| q.iter().any(|w| w.id == claim.id)),
        });
        claim.by_net.fetch_or(by_net, Ordering::Relaxed);
        false
    }

    /// [`try_grow`](Self::try_grow)'s rules, under the budget's lock.
    fn grant(&self, s: &mut BudgetState, want: u64, want_total: u64) -> bool {
        let claim = &*self.0;
        let budget = &*claim.budget;
        let limit = budget.limit;
        let mine = claim.bytes.load(Ordering::Relaxed);
        if mine >= want {
            return true;
        }
        let growing = mine > 0;
        let partial = want < want_total;
        let small = !growing && !partial && want <= SMALL_CLAIM;
        let used = s.reserved.saturating_add(s.held);
        let others = used.saturating_sub(mine);
        let extra = want - mine;
        let fits = others == 0 || used.saturating_add(extra) <= limit;
        // Partial and grown claims stay out of the floor.
        let large = s.partial.saturating_add(s.grown);
        let beside_floor = large.saturating_add(extra) <= limit - budget.floor();
        // A first window let in while a growth waits.
        let mut during_wait_admit = false;
        // A growth that goes ahead of the waiting front.
        let mut passing = false;
        if growing {
            // A claim grows once, to its whole size (as peer-wire asks).
            debug_assert!(
                claim.kind.load(Ordering::Relaxed) != KIND_GROWN,
                "a grown claim grows again"
            );
            // Asking to grow, it has its first window: its need counts
            // toward admission from now.
            let need = claim.need.load(Ordering::Relaxed);
            if need > 0 && !claim.proven.swap(true, Ordering::Relaxed) {
                s.prove(need);
            }
            let queued = s.growth.iter().any(|&(id, ..)| id == claim.id);
            if claim.net.is_some_and(|net| s.grown_nets.contains(&net)) {
                // Its network has a grown claim: only that one holds it
                // back, so it waits apart and holds up nothing. Unless a
                // claim of its own network passed it while it waited at the
                // front: then it keeps its turn, so no later growth goes
                // ahead of it, and first windows stay gated on it.
                let at_front = s.wait.as_ref().is_some_and(|w| {
                    w.front == claim.id && claim.net.is_some_and(|n| w.passer_nets.contains(&n))
                });
                if queued && !at_front {
                    s.growth.retain(|&(id, ..)| id != claim.id);
                    budget.settled.notify_one();
                    budget.freed.notify_waiters();
                }
                return false;
            }
            // Alone among grown claims, it may pass their cap, so a dict
            // larger than the cap is still fetched; nothing passes the
            // floor. Held back by the cap, it keeps its turn: the growths
            // behind it wait, and the grown claims drain until it fits.
            let under_cap = s.grown == 0 || s.grown.saturating_add(want) <= budget.grown_cap();
            s.refresh_wait();
            let admitted_during_wait = s
                .wait
                .as_ref()
                .is_some_and(|w| w.admitted.contains(&claim.id));
            let in_turn = match s.growth.front() {
                None => true,
                Some(&(front, ..)) if front == claim.id => true,
                // A first window let in during this wait never passes it.
                Some(_) if admitted_during_wait => false,
                Some(&(_, front_want, front_window, _)) => {
                    // The front may be passed by a growth queued behind it
                    // when only the first windows of the growths behind it
                    // keep it from growing: it can't grow until one of them
                    // does, and they wait for it, so the first of them that
                    // fits goes. A first window let in while a growth waits
                    // never passes it, so the claims that can pass are the
                    // ones whose window was in when the front began to
                    // wait, each once; and each that grows takes more room
                    // than its window held, so the front then waits for it
                    // to end, which the pace rule bounds. One from the
                    // front's own network leaves it at the front.
                    let extra = front_want.saturating_sub(front_window);
                    let short = large
                        .saturating_add(extra)
                        .saturating_sub(limit - budget.floor())
                        .max(used.saturating_add(extra).saturating_sub(limit));
                    let front_capped =
                        s.grown != 0 && s.grown.saturating_add(front_want) > budget.grown_cap();
                    let behind: u64 = s.growth.iter().skip(1).map(|&(_, _, w, _)| w).sum::<u64>()
                        + if queued { 0 } else { mine };
                    passing = short > 0 && short <= behind && !front_capped;
                    passing
                }
            };
            // With nothing else reserved or held, it is fetched alone,
            // whatever its size (a fetcher whose limit is over
            // `largest_dict`).
            let alone = others == 0;
            if !(in_turn && (alone || (under_cap && fits && beside_floor))) {
                if !queued {
                    // A retry with credit goes ahead of growths without
                    // it, behind any credited one already waiting, and
                    // never ahead of the front, which keeps its turn.
                    let at = if claim.credit {
                        s.growth
                            .iter()
                            .skip(1)
                            .position(|&(.., c)| !c)
                            .map_or(s.growth.len(), |i| i + 1)
                    } else {
                        s.growth.len()
                    };
                    s.growth.insert(at, (claim.id, want, mine, claim.credit));
                }
                return false;
            }
            if passing && let Some(w) = s.wait.as_mut() {
                w.passes += 1;
                if let Some(net) = claim.net {
                    w.passer_nets.insert(net);
                }
                // Only claims whose window was in when the front began to
                // wait can pass it, each once.
                debug_assert!(w.passes <= w.before, "a front passed {} times", w.passes);
            }
            s.growth.retain(|&(id, ..)| id != claim.id);
        } else if partial {
            let room = limit - budget.floor();
            self.join_partials(s, want, room);
            if s.order(room) {
                budget.settled.notify_one();
                budget.freed.notify_waiters();
            }
            if s.head() != Some(claim.id) {
                return false;
            }
            // While a growth waits, a first window is let in only if the
            // front's growth would still fit beside the floor and in the
            // budget with it (and every window let in during the wait,
            // which are already counted). Such a window never passes that
            // front.
            s.refresh_wait();
            let front = s.growth.front().copied();
            if let Some((_, front_want, front_window, _)) = front {
                let extra_f = front_want.saturating_sub(front_window);
                let fits_front = large.saturating_add(want).saturating_add(extra_f)
                    <= limit - budget.floor()
                    && used.saturating_add(want).saturating_add(extra_f) <= limit;
                if !fits_front {
                    return false;
                }
            }
            during_wait_admit = front.is_some();
            if others > 0 {
                let need = s.largest_need().max(want_total - want);
                // Room for the largest proven growth beside the floor, as
                // growths need: once grown claims and results drain (the
                // pace and deadlines bound that), the proven claim with the
                // largest need can grow. An unproven claim's announced size
                // doesn't count toward admission until its first window is
                // in. Claims that prove at once with needs that can't fit
                // together wait at the front of the growth queue, where a
                // new first window is let in only beside the front's
                // growth, and their pace and deadlines bound that.
                if s.partial.saturating_add(want).saturating_add(need) > room || !beside_floor {
                    // Held back by its own rule (perhaps a liar's claim): it
                    // holds up nothing else.
                    if s.starved == Some(claim.id) {
                        s.starved = None;
                        budget.settled.notify_one();
                        budget.freed.notify_waiters();
                    }
                    return false;
                }
            }
            if !fits {
                // An honest-looking large dict that only lacks room: it
                // goes before new whole claims outside the floor, or steady
                // small traffic could keep it out for ever.
                s.starved = Some(claim.id);
                return false;
            }
        } else {
            // A whole claim. While a large one waits, a small one is
            // granted inside the floor, which finished results share, and
            // any other waits: room outside the floor then only comes free.
            let in_floor = small
                && s.small.saturating_add(s.held).saturating_add(extra) <= s.small_room(limit);
            if s.order(limit - budget.floor()) {
                budget.settled.notify_one();
                budget.freed.notify_waiters();
            }
            let first_in = s.queue.front().is_none_or(|&id| id == claim.id);
            if !(first_in && fits && (!s.large_waits() || in_floor)) {
                return false;
            }
        }
        if s.starved == Some(claim.id) {
            s.starved = None;
        }
        if partial {
            s.leave_partials(claim);
        }
        s.reserved += extra;
        let old_need = claim.need.load(Ordering::Relaxed);
        s.uncount(claim, mine, old_need);
        let need = if partial { want_total - want } else { 0 };
        if partial {
            if during_wait_admit && let Some(w) = s.wait.as_mut() {
                w.admitted.insert(claim.id);
            }
            s.add_partial(want);
            if let Some(net) = claim.net {
                *s.partial_nets.entry(net).or_insert(0) += want;
            }
        } else if small {
            s.small += want;
            claim.kind.store(KIND_SMALL, Ordering::Relaxed);
        } else {
            // Grown, or a whole claim over the small size (peer-wire makes
            // none): counted with the grown bytes. Only a grown claim takes
            // its network's place.
            s.grown += want;
            let kind = match claim.net {
                Some(net) if growing => {
                    s.grown_nets.insert(net);
                    KIND_GROWN
                }
                _ => KIND_LARGE,
            };
            claim.kind.store(kind, Ordering::Relaxed);
        }
        claim.need.store(need, Ordering::Relaxed);
        claim.bytes.store(want, Ordering::Relaxed);
        true
    }

    /// Gives a partial claim its place, the first time it asks, in
    /// `partials`, or in its network's `apart` queue if the share has no
    /// room for it or an older claim of its network waits there: so a
    /// stream of small claims from one network can't keep its larger one
    /// out. ([`BudgetState::order`] holds such a claim back at the front
    /// too; starting it apart only spares `partials` a claim already known
    /// to wait.)
    fn join_partials(&self, s: &mut BudgetState, want: u64, room: u64) {
        let claim = &*self.0;
        if claim.place.load(Ordering::Relaxed) != 0 {
            return;
        }
        s.next_place += 1;
        let w = PartialWait {
            place: s.next_place,
            id: claim.id,
            net: claim.net,
            want,
        };
        claim.place.store(w.place, Ordering::Relaxed);
        match claim.net {
            Some(net) if s.net_partials_full(w.net, want, room) || s.apart.contains_key(&net) => {
                s.hold_apart(w, net);
            }
            _ => s.partials.push_back(w),
        }
    }

    /// The bytes reserved.
    pub fn bytes(&self) -> u64 {
        self.0.bytes.load(Ordering::Relaxed)
    }

    /// The fetch's result weighs `weight`: its reservation becomes held
    /// bytes. A fetcher that reserved less (or nothing) adds the rest here,
    /// after the fact.
    fn settle(&self, weight: u64) {
        let claim = &*self.0;
        let mut s = claim.budget.lock();
        let mine = claim.bytes.swap(0, Ordering::Relaxed);
        let need = claim.need.swap(0, Ordering::Relaxed);
        // A grown or small claim's end changes what the caps and the floor
        // let in, and a partial claim's what its network's share does.
        let counted = claim.kind.load(Ordering::Relaxed) != KIND_NONE || need > 0;
        s.uncount(claim, mine, need);
        s.reserved = s.reserved.saturating_sub(mine);
        s.held = s.held.saturating_add(weight);
        drop(s);
        // A grown claim's end also lets the next of its network, or one
        // the cap held back, grow; a small claim's frees room in the floor;
        // a partial claim's lets one its network's share held back in.
        if weight < mine || counted {
            claim.budget.freed.notify_waiters();
        }
    }

    fn waited_out(&self) -> bool {
        self.0.waited_out.load(Ordering::Relaxed)
    }

    /// The fetch ended with `kind` for want of this server's room, and not
    /// for anything of its peer's or its peer's network.
    fn short_of_room(&self, kind: FailureKind) -> bool {
        !self.0.by_net.load(Ordering::Relaxed)
            && (self.waited_out() || (kind == FailureKind::TimedOut && self.late()))
    }

    /// Its room comes late after waits of `wait` in all: half the fetch's
    /// timeout ([`LATE_ROOM`] by default).
    pub fn late_after(&self, wait: Duration) {
        let ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        self.0.late_room_ms.store(ms, Ordering::Relaxed);
    }

    /// The fetch ended for falling behind its pace: always the peer's.
    pub fn behind(&self) {
        self.0.behind.store(true, Ordering::Relaxed);
    }

    /// Its growth's room came late (after its late threshold
    /// ([`Reservation::late_after`], [`LATE_ROOM`] by default)) and the peer never
    /// fell behind: a timeout from here is the wait's, not the peer's.
    fn late(&self) -> bool {
        self.0.long_wait.load(Ordering::Relaxed) && !self.0.behind.load(Ordering::Relaxed)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mine = *self.bytes.get_mut();
        if mine > 0 {
            let need = *self.need.get_mut();
            let mut s = self.budget.lock();
            s.uncount(self, mine, need);
            s.reserved = s.reserved.saturating_sub(mine);
            drop(s);
            self.budget.freed.notify_waiters();
        }
    }
}

/// A claim's place in a queue of the budget's; leaving it (or being
/// dropped with a cancelled wait) wakes the next waiter and the pool.
struct Queued<'a>(&'a Claim);

impl Drop for Queued<'_> {
    fn drop(&mut self) {
        let budget = &*self.0.budget;
        let mut s = budget.lock();
        let id = self.0.id;
        s.queue.retain(|&q| q != id);
        s.leave_partials(self.0);
        s.growth.retain(|&(q, ..)| q != id);
        if s.starved == Some(id) {
            s.starved = None;
        }
        drop(s);
        budget.freed.notify_waiters();
        budget.settled.notify_one();
    }
}

impl Default for PoolConfig {
    fn default() -> Self {
        PoolConfig {
            max_sockets: 400,
            per_ip: 2,
            ip_cap: IpCap::default(),
            gate: DialGate::default(),
            max_pending: 200_000,
            max_peers_per_key: 32,
            max_lookups: 256,
            lookup_wait: Duration::from_secs(30),
            retry_backoff: Duration::from_secs(120),
            max_attempts: 4,
            recent: 50_000,
            paused: false,
            coordinated_admission: false,
            finder_capacity: 32,
            streaming_peers: false,
            max_held_bytes: MAX_HELD_BYTES,
            hint_first: false,
            hint_sources: Vec::new(),
            fresh_band: Some(FreshBand::DEFAULT),
        }
    }
}

/// A verified info dictionary on its way to the writer.
#[derive(Debug, Clone)]
pub struct FetchedKey {
    pub key: InfoHash,
    pub fetched: Fetched,
    /// The source that found it first.
    pub source: SourceId,
    /// Every source that reported it while it was queued (a bitset).
    pub sources: u64,
    pub cohort: i64,
    pub strategy: u8,
    /// Unix seconds of the first discovery.
    pub discovered_at: i64,
    /// Only private sources reported it (§18.7); the torrent is stored
    /// flagged so it's never scraped publicly.
    pub private_source: bool,
}

/// Counters for metrics and the status page.
#[derive(Debug, Default)]
pub struct PoolStats {
    /// Goes up by one at each pause and each resume: odd while paused
    /// ([`PoolHandle::pauses`]).
    pauses: AtomicU64,
    /// Connections lent to [`PoolHandle::fetch_outside`] now.
    pub outside: AtomicU64,
    /// Keys forgotten unfetched because their lease ended elsewhere
    /// ([`PoolHandle::withdraw`]).
    pub withdrawn: AtomicU64,
    pub pending: AtomicU64,
    /// Peer addresses held by the keys counted in `pending`, tried ones
    /// included: what a key's list takes in memory goes with it.
    pub pending_peers: AtomicU64,
    pub active: AtomicU64,
    pub waiting: AtomicU64,
    pub lookups: AtomicU64,
    /// Lookups out for [`WANTED`] keys.
    pub wanted_lookups: AtomicU64,
    /// [`WANTED`] keys lost (no peers in their one lookup, or any other
    /// loss).
    pub wanted_lost: AtomicU64,
    pub lookup_backlog: AtomicU64,
    pub fetched: AtomicU64,
    /// Failed fetch attempts by [`FailureKind`], in declaration order.
    pub failures: [AtomicU64; 7],
    /// Keys lost, by [`Loss`] code (index = code).
    pub lost: [AtomicU64; 11],
    pub duplicates: AtomicU64,
    pub finder_full: AtomicU64,
    pub finder_closed: AtomicU64,
    /// Requests completed or timed out without observed accepted ownership.
    pub lookup_unaccepted: AtomicU64,
    pub retry_unaccepted: AtomicU64,
    /// Eviction service reached this process: unaccepted, lookup, peers, fetch.
    pub evicted_service: [AtomicU64; 4],
    /// Coordinated admission (CR-ADM); all zero with the switch off.
    /// Keys that queued for a permit, by kind: arrival, retry, requeue.
    pub admission_waits: [AtomicU64; 3],
    /// Waiters that left without a request: evicted, peers arrived.
    pub admission_wait_cancelled: [AtomicU64; 2],
    pub admission_wakeups: AtomicU64,
    /// Requests granted permits, by kind, then class (interactive,
    /// background, and CR-HINT-FIRST's hinted).
    pub admission_grants: [[AtomicU64; 3]; 3],
    /// Permitted requests not accepted: refused, unacknowledged.
    pub admission_refusals: [AtomicU64; 2],
    pub admission_holds: AtomicU64,
    /// Permits returned in the pool: finder full, finder closed, unused.
    pub admission_permit_returns: [AtomicU64; 3],
    /// Gauges: keys waiting for a lookup, and permits requests hold.
    pub admission_waiters: AtomicU64,
    pub admission_permits_in_use: AtomicU64,
    /// X-latency-searchable: 1 while the admission backlog regime holds
    /// ([`backlog`]), else 0.
    pub admission_backlog: AtomicU64,
    /// Times the backlog regime began.
    pub admission_backlog_entered: AtomicU64,
    /// Whole seconds spent in the backlog regime.
    pub admission_backlog_secs: AtomicU64,
    /// The regime's transitions, for the gate's backlog histogram.
    pub backlog_timeline: Arc<backlog::BacklogTimeline>,
    /// X-admission-wait-gauge: seconds the longest-waiting head of an
    /// admission queue has waited for a permit (`Admission::oldest_wait`).
    pub admission_oldest_wait_secs: AtomicU64,
    /// Streaming peers (CR-1a-S); all zero with the switch off. Batches
    /// read from sessions, and their peers an entry turned away because it
    /// already held `max_peers_per_key` (not producer backpressure).
    pub stream_batches: AtomicU64,
    pub stream_peers_capped: AtomicU64,
    /// Session terminals seen, by [`Terminal::ALL`]; a dropped terminal
    /// sender counts as `source_failed`.
    pub stream_terminals: [AtomicU64; 4],
    /// Time from a key's first batch to its first fetch start: the sum in
    /// milliseconds, and its count.
    pub stream_first_fetch_millis: AtomicU64,
    pub stream_first_fetches: AtomicU64,
    /// Gauge: the bytes of finished fetches the pool holds (see
    /// [`PoolConfig::max_held_bytes`]).
    pub held_bytes: AtomicU64,
    /// Times the budget (held plus reserved bytes) or a waiting
    /// reservation stopped the pool starting fetches. A result waiting for
    /// an output slot stops it too, but isn't counted here.
    pub held_full: AtomicU64,
    /// Gauge: the bytes fetches in flight have reserved for their results.
    pub reserved_bytes: AtomicU64,
    /// Fetches whose deadline ran out while they waited for a reservation.
    /// The peer isn't charged: it's tried again later.
    pub reserve_timeouts: AtomicU64,
    /// Timeouts after a growth's room came late, not charged to the peer
    /// ([`LATE_WAITS_FREE`]).
    pub late_waits: AtomicU64,
    /// CR-HINT-FIRST; all zero with the switch off. New keys taken as
    /// hinted, hint marks ignored (an untrusted source, the switch off, or
    /// a private key), hinted keys that waited in T1, and those that left
    /// it for their ordinary queue: T1 full, or [`admission::T1_MAX_WAIT`]
    /// reached.
    pub hint_keys: AtomicU64,
    pub hint_ignored: AtomicU64,
    pub hint_t1_waits: AtomicU64,
    pub hint_t1_left: [AtomicU64; 2],
    /// Hinted keys' first lookups sent (from T1, or at once).
    pub hint_lookups: AtomicU64,
    /// Gauge: T1 copies queued, live or stale.
    pub hint_t1_waiting: AtomicU64,
}

impl PoolStats {
    pub fn failure_count(&self, kind: FailureKind) -> u64 {
        self.failures[failure_index(kind)].load(Ordering::Relaxed)
    }

    pub fn lost_count(&self, loss: Loss) -> u64 {
        self.lost[loss as usize].load(Ordering::Relaxed)
    }
}

fn failure_index(kind: FailureKind) -> usize {
    match kind {
        FailureKind::Unreachable => 0,
        FailureKind::TimedOut => 1,
        FailureKind::Refused => 2,
        FailureKind::EncryptionFailed => 3,
        FailureKind::Invalid => 4,
        FailureKind::Oversize => 5,
        FailureKind::HashMismatch => 6,
    }
}

/// How many connections this install may open to one peer IP (WK-10e,
/// plan Q9): a fleet member's share of one install's limit, so the members
/// behind one public address together never open more than one install
/// would. 0 means never dial that IP (another member's bucket). The pool
/// never goes above its own `per_ip` whatever this says.
pub trait PeerIpCap: Send + Sync + 'static {
    fn connections_to(&self, ip: IpAddr) -> usize;
}

/// A [`PeerIpCap`] in a [`PoolConfig`]: `None` is `per_ip` alone.
#[derive(Clone, Default)]
pub struct IpCap(pub Option<Arc<dyn PeerIpCap>>);

impl std::fmt::Debug for IpCap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "IpCap(policy)"
        } else {
            "IpCap(None)"
        })
    }
}

/// Whether the pool may dial now, asked before each round of dials, so it
/// must be cheap: `None` is always. While it says no, nothing is dialled or
/// looked up and nothing dropped, as in a pause ([`PoolHandle::set_paused`]).
/// It stops the pool at once, where a pause has to arrive first. The pool
/// looks again every second while it's shut.
#[derive(Clone, Default)]
pub struct DialGate(pub Option<Arc<dyn Fn() -> bool + Send + Sync>>);

/// How often a pool whose gate is shut looks whether it opened.
const GATE_LOOK: Duration = Duration::from_secs(1);

impl DialGate {
    fn open(&self) -> bool {
        self.0.as_ref().is_none_or(|open| open())
    }
}

impl std::fmt::Debug for DialGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("DialGate").field(&self.0.is_some()).finish()
    }
}

/// `per_ip`, or the policy's cap for `ip` if one is set, whichever is lower.
fn cap_for(policy: Option<&Arc<dyn PeerIpCap>>, per_ip: usize, ip: IpAddr) -> usize {
    policy.map_or(per_ip, |p| p.connections_to(ip).min(per_ip))
}

/// The command channel's capacity, and the most commands the run loop
/// applies before each dispatch.
const CMD_DRAIN: usize = 64;

enum Cmd {
    SetWeight(SourceId, u32),
    SetIpCap(Option<Arc<dyn PeerIpCap>>),
    Interest(InfoHash, oneshot::Sender<bool>),
    Snapshot(oneshot::Sender<Vec<QueuedKey>>),
    Queued(oneshot::Sender<Vec<(SourceId, usize)>>),
    SetPaused(bool),
    DropSource(SourceId, oneshot::Sender<usize>),
    Withdraw(
        Vec<InfoHash>,
        Box<dyn Fn(&InfoHash) -> bool + Send>,
        oneshot::Sender<Vec<InfoHash>>,
    ),
    /// A connection to that address for [`PoolHandle::fetch_outside`].
    Dial(Borrower),
}

/// Who waits for a connection ([`PoolHandle::fetch_outside`]).
struct Borrower {
    ip: IpAddr,
    /// Kept waiting by its address, which has all the connections it may,
    /// rather than by the pool.
    at_cap: Arc<AtomicBool>,
    reply: oneshot::Sender<Dial>,
}

/// The pool's answer to a dial asked for from outside it. One it drops
/// means not now: it's paused, or it stopped.
enum Dial {
    Slot(DialSlot),
    /// This install may not connect to that address ([`PeerIpCap`]).
    Never,
}

/// One of the pool's own connections, lent out. Dropped, however its fetch
/// ended, it goes back.
struct DialSlot {
    ip: IpAddr,
    fetcher: Arc<dyn Fetcher>,
    reservation: Reservation,
    back: mpsc::UnboundedSender<IpAddr>,
}

impl Drop for DialSlot {
    fn drop(&mut self) {
        // A pool that has stopped counts none.
        let _ = self.back.send(self.ip);
    }
}

/// How [`PoolHandle::fetch_outside`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outside {
    /// The info dict.
    Fetched(Vec<u8>),
    /// The peer didn't give it.
    Failed(FailureKind),
    /// Never dialled: its address had all the connections it may, all the
    /// time.
    AtCap,
    /// Never dialled: this install may not connect to that address.
    NotAllowed,
    /// Not the peer's doing: the pool is paused or stopped, or it had no
    /// connection or room for the dict in time.
    NotNow,
}

/// Talks to a running pool.
#[derive(Clone)]
pub struct PoolHandle {
    cmds: mpsc::Sender<Cmd>,
    stats: Arc<PoolStats>,
}

impl PoolHandle {
    pub fn stats(&self) -> &PoolStats {
        &self.stats
    }

    pub async fn set_weight(&self, source: SourceId, weight: u32) {
        let _ = self.cmds.send(Cmd::SetWeight(source, weight)).await;
    }

    /// Moves a queued key to the front. Returns false if it isn't queued.
    pub async fn interest(&self, key: InfoHash) -> bool {
        let (tx, rx) = oneshot::channel();
        let _ = self.cmds.send(Cmd::Interest(key, tx)).await;
        rx.await.unwrap_or(false)
    }

    /// Everything queued or in flight, for periodic persistence. `None`
    /// once the pool has ended: that isn't an empty queue.
    pub async fn snapshot(&self) -> Option<Vec<QueuedKey>> {
        let (tx, rx) = oneshot::channel();
        self.cmds.send(Cmd::Snapshot(tx)).await.ok()?;
        rx.await.ok()
    }

    /// Pauses or resumes the pool (the crawler's pause). Paused, it starts
    /// no fetches and asks for no peers: keys keep queueing, and a key due
    /// a lookup waits for one without using up an attempt. Fetches and
    /// lookups already out finish or time out as usual.
    pub async fn set_paused(&self, paused: bool) {
        let _ = self.cmds.send(Cmd::SetPaused(paused)).await;
    }

    /// Sets the per-peer-IP policy (WK-10e); `None` is `per_ip` alone, as
    /// a single install. It applies to the next dial: a connection already
    /// open finishes, and a peer the policy no longer allows is skipped
    /// from then on.
    pub async fn set_ip_cap(&self, cap: Option<Arc<dyn PeerIpCap>>) {
        let _ = self.cmds.send(Cmd::SetIpCap(cap)).await;
    }

    /// Drops every key only `source` found, in whatever state (a fetch in
    /// flight is abandoned when it ends), for a purge (SRC-14b). A key
    /// other sources found too stays without `source`'s bit, and passes to
    /// the lowest of them when `source` found it first. A dropped key ends
    /// as evicted, which releases its lease. Returns the keys dropped; 0
    /// when the pool has stopped.
    pub async fn drop_source(&self, source: SourceId) -> usize {
        let (tx, rx) = oneshot::channel();
        let _ = self.cmds.send(Cmd::DropSource(source, tx)).await;
        rx.await.unwrap_or(0)
    }

    /// Forgets `keys` the pool holds but isn't fetching (queued, looking
    /// for peers, or waiting to retry), with no loss reported: the caller
    /// no longer holds their leases (X-cluster-reconcile-keys-b). A key
    /// for which `kept` says yes when the pool gets to it stays: the caller
    /// was granted it again meanwhile, and the entry is that grant's now.
    /// `kept` runs on the pool's task, so it must be quick and not block.
    /// A key being fetched finishes; its result is the caller's to drop.
    /// Returns the keys forgotten (none when the pool has stopped).
    pub async fn withdraw(
        &self,
        keys: Vec<InfoHash>,
        kept: Box<dyn Fn(&InfoHash) -> bool + Send>,
    ) -> Vec<InfoHash> {
        if keys.is_empty() {
            return Vec::new();
        }
        let (tx, rx) = oneshot::channel();
        let _ = self.cmds.send(Cmd::Withdraw(keys, kept, tx)).await;
        rx.await.unwrap_or_default()
    }

    /// Fetches `key`'s info dict from `peer` for someone else than the
    /// crawl, on one of the pool's own connections: it counts in
    /// `max_sockets` and at that address ([`PoolConfig::per_ip`],
    /// [`PeerIpCap`]) while it lasts, and its bytes in the pool's budget
    /// until the fetch ends, not after. A paused pool dials nothing.
    ///
    /// It waits for a connection for at most `wait`, ahead of the pool's
    /// own next dial, so a crawl at its limit can't keep it out. At most
    /// half of the pool's connections (one at least) are lent at once. How
    /// many ask is the caller's to bound. Cancel-safe: dropped at any
    /// point, the connection goes back.
    pub async fn fetch_outside(&self, peer: SocketAddr, key: InfoHash, wait: Duration) -> Outside {
        let at_cap = Arc::new(AtomicBool::new(false));
        let slot = tokio::time::timeout(wait, async {
            let (reply, rx) = oneshot::channel();
            let waiting = Borrower {
                ip: peer.ip(),
                at_cap: at_cap.clone(),
                reply,
            };
            self.cmds.send(Cmd::Dial(waiting)).await.ok()?;
            rx.await.ok()
        });
        let slot = match slot.await {
            Ok(Some(Dial::Slot(slot))) => slot,
            Ok(Some(Dial::Never)) => return Outside::NotAllowed,
            Err(_) if at_cap.load(Ordering::Relaxed) => return Outside::AtCap,
            Ok(None) | Err(_) => return Outside::NotNow,
        };
        let fetch = (slot.fetcher).fetch_reserving(peer, key, slot.reservation.clone());
        match fetch.await {
            Ok(fetched) => Outside::Fetched(fetched.info),
            Err(kind) if slot.reservation.short_of_room(kind) => Outside::NotNow,
            Err(kind) => Outside::Failed(kind),
        }
    }

    /// Whether the pool is paused, by [`set_paused`](Self::set_paused) or a
    /// shut [`PoolConfig::gate`], and how often it was: the same twice, and
    /// not paused, it ran all the time between.
    pub fn pauses(&self) -> (bool, u64) {
        let n = self.stats.pauses.load(Ordering::Acquire);
        (n % 2 == 1, n)
    }

    /// Keys ready to fetch, per source.
    pub async fn queued(&self) -> Vec<(SourceId, usize)> {
        let (tx, rx) = oneshot::channel();
        let _ = self.cmds.send(Cmd::Queued(tx)).await;
        rx.await.unwrap_or_default()
    }
}

impl std::fmt::Debug for PoolHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolHandle")
            .field("stats", &self.stats)
            .finish()
    }
}

/// What the pool is wired to.
pub struct PoolIo {
    pub discoveries: mpsc::Receiver<Discovery>,
    /// Peer-finder plugins' request channels.
    pub peer_finders: Vec<mpsc::Sender<PeerRequest>>,
    /// Where fetched keys go. The pool must be this channel's only sender:
    /// it reads the channel's length to tell which of its results the
    /// consumer still hasn't taken, and another sender's items would be
    /// counted as the pool's (an overcount, which only slows fetching).
    pub out: mpsc::Sender<FetchedKey>,
    pub funnel: Arc<dyn Funnel>,
    pub shutdown: Shutdown,
}

impl std::fmt::Debug for PoolIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolIo")
            .field("peer_finders", &self.peer_finders.len())
            .finish_non_exhaustive()
    }
}

/// Starts the pool. `weights` are the sources' DRR weights (default 3);
/// `restore` is the queue saved by the previous run. The task returns the
/// queue at shutdown, for persisting.
pub fn spawn(
    config: PoolConfig,
    fetcher: Arc<dyn Fetcher>,
    io: PoolIo,
    weights: HashMap<SourceId, u32>,
    restore: Vec<QueuedKey>,
) -> (PoolHandle, JoinHandle<Vec<QueuedKey>>) {
    let (cmd_tx, cmd_rx) = mpsc::channel(CMD_DRAIN);
    let stats = Arc::new(PoolStats::default());
    let admission = config.coordinated_admission.then(|| {
        Admission::new(
            io.peer_finders.len(),
            config.finder_capacity.max(1),
            config.fresh_band,
        )
    });
    let limit_addresses = !io.peer_finders.is_empty();
    let places = Places::new(config.max_pending);
    let budget = Arc::new(Budget::new(config.max_held_bytes));
    let (back_tx, back) = mpsc::unbounded_channel();
    stats
        .pauses
        .store(u64::from(config.paused), Ordering::Release);
    let mut pool = Pool {
        backlog: backlog::Detector::default(),
        cfg: config,
        fetcher,
        funnel: io.funnel,
        finders: io.peer_finders,
        out: io.out,
        stats: stats.clone(),
        entries: HashMap::new(),
        sources: HashMap::new(),
        rotation: VecDeque::new(),
        interest: VecDeque::new(),
        timers: BinaryHeap::new(),
        timer_seq: 0,
        generations: 0,
        admitted: VecDeque::new(),
        lookup_backlog: VecDeque::new(),
        wanted_backlog: VecDeque::new(),
        wanted_out: HashSet::new(),
        wanted_starved: false,
        wanted_refused: None,
        crawl_refused: None,
        t1_backlog: VecDeque::new(),
        t1_burst: 0,
        admission,
        held_peers: 0,
        waiting: 0,
        lookups: 0,
        requests: RequestMap::default(),
        per_ip: HashMap::new(),
        shut: false,
        lent: 0,
        back: back_tx,
        crawls_turn: false,
        dials: VecDeque::new(),
        vouched: places,
        limit_addresses,
        tasks: JoinSet::new(),
        task_keys: HashMap::new(),
        recent: HashSet::new(),
        recent_order: VecDeque::new(),
        first_batch: HashMap::new(),
        outbox: VecDeque::new(),
        sent: VecDeque::new(),
        permits: Vec::new(),
        out_closed: false,
        full: false,
        budget,
    };
    for (source, weight) in weights {
        pool.source(source).weight = weight.max(1);
    }
    for q in restore {
        pool.restore(q);
    }
    let task = tokio::spawn(pool.run(io.discoveries, cmd_rx, back, io.shutdown));
    (
        PoolHandle {
            cmds: cmd_tx,
            stats,
        },
        task,
    )
}

/// The most keys in the pool at once with a peer in use at one address:
/// an IPv4 address, or an IPv6 /64. A peer is in use while it is still to
/// be tried or is being fetched from. A smaller queue has a smaller limit
/// ([`address_caps`]). Past it, a peer at that address isn't added to
/// another key until a place frees: it waits its turn ([`wait_caps`]),
/// and the key is still taken, with its other peers, or with none and
/// looked up like any key found with none, so it gives way to newer keys
/// when the queue is full.
pub const MAX_VOUCHED_PER_IP: usize = 256;

/// The most keys in the pool at once with a peer in use in one network:
/// an IPv4 /24, or an IPv6 /48. Both limits hold at once.
pub const MAX_VOUCHED_PER_NET: usize = 1024;

/// The limits for a queue of `max_pending` keys: per address and per
/// network. A share of the queue, so a few addresses can't hold a small
/// one, and no more than the two constants.
pub fn address_caps(max_pending: usize) -> (usize, usize) {
    let address = (max_pending / 512).clamp(1, MAX_VOUCHED_PER_IP);
    let network = (max_pending / 128).clamp(address, MAX_VOUCHED_PER_NET);
    (address, network)
}

/// The most addresses one key waits at ([`Waits`]).
pub const MAX_WAITS_PER_KEY: usize = 4;

/// The most waiters passed over for their network when one place is
/// given away ([`Pool::promote`]).
const MAX_PASSED_OVER: usize = 16;

/// The wait lists' bounds for a queue of `max_pending` keys: the most
/// peers waiting at one address, and in all. Eight times the address's
/// places, so the last in line waits eight rounds of them; and a quarter
/// of the queue in all.
pub fn wait_caps(max_pending: usize) -> (usize, usize) {
    let (address, _) = address_caps(max_pending);
    let per_address = address * 8;
    (per_address, (max_pending / 4).max(per_address))
}

/// How many keys in the pool have a peer at each address, or in each
/// network: one count, with its limit.
struct Vouched {
    cap: usize,
    by_net: HashMap<Net, u32>,
}

impl Vouched {
    fn new(cap: usize) -> Vouched {
        Vouched {
            cap,
            by_net: HashMap::new(),
        }
    }

    /// A place for one more key at `net`, unless it has `cap` already.
    fn take(&mut self, net: Net) -> bool {
        let keys = self.by_net.entry(net).or_default();
        if *keys as usize >= self.cap {
            // An address with no keys holds nothing (a limit of 0 never
            // happens: the smallest is 1).
            if *keys == 0 {
                self.by_net.remove(&net);
            }
            return false;
        }
        *keys += 1;
        true
    }

    /// Counts a key that already has its peer at `net`, whatever the
    /// limit: a key that turns public keeps the peers it has.
    fn count(&mut self, net: Net) {
        let keys = self.by_net.entry(net).or_default();
        *keys = keys.saturating_add(1);
    }

    fn give_back(&mut self, net: Net) {
        let std::collections::hash_map::Entry::Occupied(mut keys) = self.by_net.entry(net) else {
            debug_assert!(false, "a place given back that wasn't taken");
            return;
        };
        *keys.get_mut() -= 1;
        if *keys.get() == 0 {
            keys.remove();
            // Give the memory back after a burst of addresses has gone.
            if self.by_net.capacity() > 4096 && self.by_net.len() * 8 < self.by_net.capacity() {
                self.by_net.shrink_to(self.by_net.len() * 2);
            }
        }
    }

    fn has_room(&self, net: Net) -> bool {
        self.by_net
            .get(&net)
            .is_none_or(|keys| (*keys as usize) < self.cap)
    }

    #[cfg(test)]
    fn keys(&self, net: Net) -> u32 {
        self.by_net.get(&net).copied().unwrap_or(0)
    }
}

/// Which limit turned a peer away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Full {
    Address,
    Network,
}

/// How many public keys in the pool have a peer in use at each address and
/// in each network. A peer is in use while it is still to be tried or is
/// being fetched from ([`Entry::counted`]); one that has been tried holds
/// nothing. A key counts once for each address, and once for each network,
/// such peers are at; the counts are taken as a peer is added and given
/// back as it is tried or goes. With them, the peers that wait for a place
/// ([`Waits`]).
struct Places {
    addresses: Vouched,
    networks: Vouched,
    waits: Waits,
    /// Addresses with a wait list where a place has come free, or whose
    /// network has one free, since the last promotion
    /// ([`Pool::promote_freed`]).
    freed: Vec<Net>,
    /// Networks where a place has come free since then, if a waiter was
    /// passed over for a network.
    freed_networks: Vec<Net>,
    /// Addresses whose line had a waiter passed over for its network at
    /// the last promotion there: the ones a network's free place wakes.
    blocked: BTreeSet<Net>,
    /// The address last promoted at for a network's place, so its lines
    /// take turns.
    last_woken: Option<Net>,
}

impl Places {
    fn new(max_pending: usize) -> Places {
        let (address, network) = address_caps(max_pending);
        Places {
            addresses: Vouched::new(address),
            networks: Vouched::new(network),
            waits: Waits::new(max_pending),
            freed: Vec::new(),
            freed_networks: Vec::new(),
            blocked: BTreeSet::new(),
            last_woken: None,
        }
    }

    /// Places for `p` in a key whose peers in use are `have`: one at its
    /// address and one in its network, each only if the key has no such
    /// peer there yet. Both or neither.
    fn take(&mut self, have: &[SocketAddr], p: SocketAddr) -> Result<(), Full> {
        let address = net_of(p.ip());
        let network = address.network();
        let (mut new_address, mut new_network) = (true, true);
        for q in have {
            let at = net_of(q.ip());
            new_address &= at != address;
            new_network &= at.network() != network;
        }
        if new_address && !self.addresses.take(address) {
            return Err(Full::Address);
        }
        if new_network && !self.networks.take(network) {
            if new_address {
                self.addresses.give_back(address);
            }
            return Err(Full::Network);
        }
        Ok(())
    }

    /// Counts a key that already has `peers` in use, whatever the limits:
    /// a key that turns public keeps the peers it has.
    fn count(&mut self, peers: &[SocketAddr]) {
        let (addresses, networks) = nets_of(peers);
        addresses.into_iter().for_each(|n| self.addresses.count(n));
        networks.into_iter().for_each(|n| self.networks.count(n));
    }

    /// Gives back the places of a key whose peers in use were `peers`.
    fn give_back(&mut self, peers: &[SocketAddr]) {
        self.give_back_dropped(peers, &[]);
    }

    /// Gives back the places a key held for `before` and has no peer in
    /// use for in `after`, and notes the wait lists they free a place for.
    fn give_back_dropped(&mut self, before: &[SocketAddr], after: &[SocketAddr]) {
        if before.is_empty() {
            return;
        }
        let (had_addresses, had_networks) = nets_of(before);
        let (addresses, networks) = nets_of(after);
        let waited = !self.waits.lines.is_empty();
        for n in had_addresses {
            if addresses.binary_search(&n).is_err() {
                self.addresses.give_back(n);
                if waited && self.waits.lines.contains_key(&n) {
                    self.freed.push(n);
                }
            }
        }
        for n in had_networks {
            if networks.binary_search(&n).is_err() {
                self.networks.give_back(n);
                if !self.blocked.is_empty() {
                    self.freed_networks.push(n);
                }
            }
        }
    }
}

/// A peer's turn in an address's line. It stands for the wait only while
/// its key still has it parked under the same `seq`.
#[derive(Debug, Clone, Copy)]
struct Ticket {
    seq: u64,
    key: InfoHash,
    peer: SocketAddr,
    /// In the line of keys a user asked for.
    asked: bool,
}

/// One address's line: the keys a user asked for first, then the rest,
/// each oldest first. Tickets whose wait has ended stay until they reach
/// the front or the line is tidied; `live` counts the others.
#[derive(Default)]
struct Line {
    asked: VecDeque<Ticket>,
    rest: VecDeque<Ticket>,
    live: usize,
    /// Waiters given a place from this line, ever.
    promoted: u64,
}

/// A peer one key waits with.
struct Parked {
    peer: SocketAddr,
    seq: u64,
    /// The line's `promoted` when the key was last asked whether its
    /// lines still move ([`Waits::still_moving`]).
    seen: u64,
}

/// Peers waiting for a place at a full address: per address, first come
/// first served, bounded per address, per key and in all
/// ([`wait_caps`], [`MAX_WAITS_PER_KEY`]). A key waits with a peer its
/// address had no place for; when a place frees, the first waiter that can
/// take it gets the peer ([`Pool::promote`]). A full line turns the newest
/// arrival away, so a waiter's turn comes within the turnovers ahead of
/// it, whatever arrives later.
struct Waits {
    per_address: usize,
    total: usize,
    live: usize,
    seq: u64,
    /// Ordered, so the lines of one network are a range.
    lines: BTreeMap<Net, Line>,
    keys: HashMap<InfoHash, Vec<Parked>>,
}

impl Waits {
    fn new(max_pending: usize) -> Waits {
        let (per_address, total) = wait_caps(max_pending);
        Waits {
            per_address,
            total,
            live: 0,
            seq: 0,
            lines: BTreeMap::new(),
            keys: HashMap::new(),
        }
    }

    fn is_live(keys: &HashMap<InfoHash, Vec<Parked>>, t: &Ticket) -> bool {
        keys.get(&t.key)
            .is_some_and(|parked| parked.iter().any(|p| p.seq == t.seq))
    }

    fn is_parked(&self, key: &InfoHash) -> bool {
        self.keys.contains_key(key)
    }

    /// Parks `peer` for `key` at the back of its address's line, or of
    /// the asked keys' line. False if the key waits at enough addresses
    /// already or the line, or all of them together, is full. A full line
    /// makes room for an asked key by turning its newest waiter away.
    fn park(&mut self, key: InfoHash, peer: SocketAddr, asked: bool) -> bool {
        let address = net_of(peer.ip());
        let parked = self.keys.get(&key).map_or(&[][..], Vec::as_slice);
        // One turn a key at an address, whichever of its ports came first.
        if parked.iter().any(|p| net_of(p.peer.ip()) == address) {
            return true;
        }
        if parked.len() >= MAX_WAITS_PER_KEY {
            return false;
        }
        let full = self.live >= self.total
            || self
                .lines
                .get(&address)
                .is_some_and(|l| l.live >= self.per_address);
        if full && !(asked && self.turn_newest_away(address, key)) {
            return false;
        }
        self.seq += 1;
        let ticket = Ticket {
            seq: self.seq,
            key,
            peer,
            asked,
        };
        let line = self.lines.entry(address).or_default();
        if asked {
            line.asked.push_back(ticket);
        } else {
            line.rest.push_back(ticket);
        }
        line.live += 1;
        self.live += 1;
        let parked = self.keys.entry(key);
        parked
            .or_insert_with(|| Vec::with_capacity(1))
            .push(Parked {
                peer,
                seq: self.seq,
                seen: u64::MAX,
            });
        true
    }

    /// Ends the newest wait at `address` that isn't an asked key's or
    /// `but`'s own. False if there is none.
    fn turn_newest_away(&mut self, address: Net, but: InfoHash) -> bool {
        let Some(line) = self.lines.get_mut(&address) else {
            return false;
        };
        let keys = &self.keys;
        let Some(at) = line
            .rest
            .iter()
            .rposition(|t| t.key != but && Waits::is_live(keys, t))
        else {
            return false;
        };
        let ticket = line.rest.remove(at).expect("found");
        self.unpark(&ticket);
        true
    }

    /// Ends the wait `ticket` stands for.
    fn unpark(&mut self, ticket: &Ticket) {
        let Some(parked) = self.keys.get_mut(&ticket.key) else {
            return;
        };
        let Some(at) = parked.iter().position(|p| p.seq == ticket.seq) else {
            return;
        };
        parked.swap_remove(at);
        if parked.is_empty() {
            self.keys.remove(&ticket.key);
            self.tidy_keys();
        }
        self.left(net_of(ticket.peer.ip()));
    }

    /// One wait fewer at `address`. A line that has drained gives its
    /// memory back: once it has room for more than four times its waiters
    /// (and 8 turns), the turns left behind are cleared out and it keeps
    /// room for about twice the turns left. The gap between the two keeps
    /// a line that shrinks and grows by one from reallocating each time.
    fn left(&mut self, address: Net) {
        self.live -= 1;
        let line = self.lines.get_mut(&address).expect("a wait has a line");
        line.live -= 1;
        if line.live == 0 {
            self.lines.remove(&address);
        } else if line.asked.capacity() + line.rest.capacity() > 4 * line.live + 8 {
            let keys = &self.keys;
            for turns in [&mut line.asked, &mut line.rest] {
                turns.retain(|t| Waits::is_live(keys, t));
                let room = 2 * turns.len();
                turns.shrink_to(room);
            }
        }
    }

    /// Gives the keys' map its memory back after a burst of waiters has
    /// gone.
    fn tidy_keys(&mut self) {
        if self.keys.capacity() > 4096 && self.keys.len() * 8 < self.keys.capacity() {
            self.keys.shrink_to(self.keys.len() * 2);
        }
    }

    /// Ends every wait of `key`, which has left the pool or turned
    /// private. Returns the peers it waited with.
    fn forget(&mut self, key: &InfoHash) -> Vec<SocketAddr> {
        let Some(parked) = self.keys.remove(key) else {
            return Vec::new();
        };
        self.tidy_keys();
        let peers: Vec<SocketAddr> = parked.iter().map(|p| p.peer).collect();
        for p in &peers {
            self.left(net_of(p.ip()));
        }
        peers
    }

    /// Takes the first waiter out of `address`'s line, to be given its
    /// place ([`promoted`](Self::promoted)), put back
    /// ([`put_back`](Self::put_back)) or ended ([`unpark`](Self::unpark)).
    fn pop(&mut self, address: Net) -> Option<Ticket> {
        let line = self.lines.get_mut(&address)?;
        let keys = &self.keys;
        loop {
            let ticket = line.asked.pop_front().or_else(|| line.rest.pop_front())?;
            if Waits::is_live(keys, &ticket) {
                return Some(ticket);
            }
        }
    }

    /// Puts waiters taken with [`pop`](Self::pop) back at the front, in
    /// the order they were taken.
    fn put_back(&mut self, address: Net, tickets: Vec<Ticket>) {
        let Some(line) = self.lines.get_mut(&address) else {
            debug_assert!(tickets.is_empty(), "a live ticket has a line");
            return;
        };
        for ticket in tickets.into_iter().rev() {
            if ticket.asked {
                line.asked.push_front(ticket);
            } else {
                line.rest.push_front(ticket);
            }
        }
    }

    /// The waiter `ticket` stands for has its place.
    fn promoted(&mut self, ticket: &Ticket) {
        if let Some(line) = self.lines.get_mut(&net_of(ticket.peer.ip())) {
            line.promoted += 1;
        }
        self.unpark(ticket);
    }

    /// Moves `key`'s waits to the asked keys' line, at its back: a user
    /// asked for it.
    fn ask(&mut self, key: &InfoHash) {
        let Some(parked) = self.keys.get_mut(key) else {
            return;
        };
        for p in parked {
            // The ticket it had is left behind, and skipped when reached.
            self.seq += 1;
            p.seq = self.seq;
            let line = self
                .lines
                .get_mut(&net_of(p.peer.ip()))
                .expect("a wait has a line");
            line.asked.push_back(Ticket {
                seq: self.seq,
                key: *key,
                peer: p.peer,
                asked: true,
            });
        }
    }

    /// Whether any line `key` waits in has given a place since this was
    /// last asked for the key. True the first time it is asked.
    fn still_moving(&mut self, key: &InfoHash) -> bool {
        let Some(parked) = self.keys.get_mut(key) else {
            return false;
        };
        let mut moving = false;
        for p in parked {
            let promoted = self.lines[&net_of(p.peer.ip())].promoted;
            moving |= p.seen != promoted;
            p.seen = promoted;
        }
        moving
    }

    /// The bounds and the counts hold, and only `public` keys wait.
    #[cfg(debug_assertions)]
    fn check(&self, public: impl Fn(&InfoHash) -> bool) {
        let mut live = 0;
        for line in self.lines.values() {
            let tickets = line.asked.iter().chain(&line.rest);
            let found = tickets.filter(|t| Waits::is_live(&self.keys, t)).count();
            assert_eq!(found, line.live, "a line's count follows its tickets");
            assert!(line.live > 0 && line.live <= self.per_address);
            live += line.live;
        }
        assert_eq!(live, self.live);
        assert!(self.live <= self.total);
        assert_eq!(live, self.keys.values().map(Vec::len).sum::<usize>());
        for (key, parked) in &self.keys {
            assert!(public(key), "only a public key in the pool waits");
            assert!(!parked.is_empty() && parked.len() <= MAX_WAITS_PER_KEY);
        }
    }
}

/// What a peer counts under: an IPv4 address or the /64 of an IPv6 one,
/// and ([`Net::network`]) the IPv4 /24 or IPv6 /48 around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Net {
    V4(u32),
    V6(u64),
}

impl Net {
    /// The network an address is in: its IPv4 /24, or its IPv6 /48.
    fn network(self) -> Net {
        match self {
            Net::V4(a) => Net::V4(a & 0xffff_ff00),
            Net::V6(a) => Net::V6(a & 0xffff_ffff_ffff_0000),
        }
    }

    /// The last address in a network.
    fn last(self) -> Net {
        match self {
            Net::V4(a) => Net::V4(a | 0xff),
            Net::V6(a) => Net::V6(a | 0xffff),
        }
    }
}

/// The address `ip` counts under. An IPv4-mapped or NAT64 /96 address
/// counts as the IPv4 address inside it.
fn net_of(ip: IpAddr) -> Net {
    match ip {
        IpAddr::V4(v4) => Net::V4(u32::from(v4)),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            if let Some(v4) = v6.to_ipv4_mapped() {
                return Net::V4(u32::from(v4));
            }
            let nat64 = s[0] == 0x64
                && s[1] == 0xff9b
                && (s[2..6] == [0; 4] || (s[2] == 1 && s[3..6] == [0; 3]));
            if nat64 {
                return Net::V4((u32::from(s[6]) << 16) | u32::from(s[7]));
            }
            Net::V6(
                (u64::from(s[0]) << 48)
                    | (u64::from(s[1]) << 32)
                    | (u64::from(s[2]) << 16)
                    | u64::from(s[3]),
            )
        }
    }
}

/// Each address `peers` are at, and each network, once and sorted.
fn nets_of(peers: &[SocketAddr]) -> (Vec<Net>, Vec<Net>) {
    let mut addresses: Vec<Net> = peers.iter().map(|p| net_of(p.ip())).collect();
    addresses.sort_unstable();
    addresses.dedup();
    let mut networks: Vec<Net> = addresses.iter().map(|n| n.network()).collect();
    networks.dedup();
    (addresses, networks)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// In a ready queue (it has untried peers).
    Ready,
    Fetching,
    /// Waiting for a lookup slot.
    LookupQueued,
    /// A lookup is out; peers may arrive until the timer fires.
    Lookup,
    /// Every peer failed or none turned up; the next lookup is scheduled.
    Backoff,
}

struct Entry {
    source: SourceId,
    sources: u64,
    cohort: i64,
    strategy: u8,
    discovered_at: i64,
    private: bool,
    interest: bool,
    peers: Vec<SocketAddr>,
    /// `peers[..tried]` have been tried.
    tried: usize,
    attempts: u16,
    had_peers: bool,
    /// Transient diagnostics only; never affects scheduling or persistence.
    lookup_requested: bool,
    fetch_started: bool,
    last_failure: Option<FailureKind>,
    /// The networks whose peers have said the dict is over the size limit,
    /// while they are fewer than [`OVERSIZE_AGREE`]: `None` for nearly
    /// every key, so it costs a pointer.
    oversize_from: Option<Box<(Net, Option<Net>)>>,
    /// Fetches of this key that ran out of time waiting for a reservation
    /// (X-fetch-meta-reserve); the `RESERVE_WAITS_FREE`th is charged.
    reserve_waits: u8,
    /// Timeouts after a late room that weren't charged ([`LATE_WAITS_FREE`]).
    late_waits: u8,
    /// Its next fetch's growth goes ahead of growths without credit.
    credit: bool,
    /// CR-HINT-FIRST: a new key with a trusted hint, until its first
    /// lookup is sent or it leaves T1 for its ordinary queue.
    hint: bool,
    state: State,
    /// Set from the pool's counter on every state change, to invalidate
    /// old timers and requests. Pool-wide, so a key evicted and found again
    /// never meets a timer left by its earlier lifetime.
    generation: u64,
}

impl Entry {
    /// Takes one more peer, counted in `held` ([`Pool::held_peers`]).
    fn gain(&mut self, p: SocketAddr, held: &mut u64) {
        self.peers.push(p);
        *held += 1;
    }

    /// A wanted key ([`WANTED`] in the [`WANTED_COHORT`]): only the verify
    /// feeder's. A plugin's own strategy codes are its own, so code 200
    /// from any other cohort (a real discovery hour) is a crawl key.
    fn is_wanted(&self) -> bool {
        self.strategy == WANTED && self.cohort == WANTED_COHORT
    }

    fn has_untried(&self) -> bool {
        self.tried < self.peers.len()
    }

    /// Notes that a peer in `network` said the dict is over the size
    /// limit. `true` once peers in [`OVERSIZE_AGREE`] networks have.
    fn oversize_said_by(&mut self, network: Net) -> bool {
        match self.oversize_from.as_deref_mut() {
            None => {
                self.oversize_from = Some(Box::new((network, None)));
                false
            }
            Some((first, second)) => {
                if *first == network || *second == Some(network) {
                    false
                } else if second.is_none() {
                    *second = Some(network);
                    false
                } else {
                    true
                }
            }
        }
    }

    /// The peers in use, which are the ones that hold places
    /// ([`Places`]): those still to try and, while a fetch runs, the one
    /// it is from (the last one tried).
    fn counted(&self) -> &[SocketAddr] {
        let fetching = usize::from(self.state == State::Fetching);
        &self.peers[self.tried.saturating_sub(fetching)..]
    }
}

struct SourceQueue {
    weight: u32,
    deficit: u32,
    ready: VecDeque<InfoHash>,
    in_rotation: bool,
}

enum FinderReply {
    /// The finder's index and its admission answer.
    Admission(
        usize,
        oneshot::Receiver<Option<oneshot::Receiver<Vec<SocketAddr>>>>,
    ),
    Completion(oneshot::Receiver<Vec<SocketAddr>>),
    /// A streaming request's admission (CR-1a-S): the finder answers the
    /// session, or, if it doesn't stream, the ordinary admission.
    StreamAdmission(
        usize,
        oneshot::Receiver<Option<oneshot::Receiver<Vec<SocketAddr>>>>,
        oneshot::Receiver<Option<LookupSession>>,
    ),
    Session(LookupSession),
}

struct Request {
    generation: u64,
    /// Sent with admission permits (CR-ADM).
    coordinated: bool,
    /// A finder refused it, in this poll or an earlier one; it classifies
    /// the request's refusal if no finder accepts.
    refused: bool,
    accepted: bool,
    /// An accepted finder answered. Accepted with none answering means the
    /// finders dropped the work (a pause, a shutdown): cancelled, and the
    /// attempt isn't used.
    answered: bool,
    replies: Vec<FinderReply>,
    /// Sent as a streaming request (CR-1a-S). Accepted, it owns its lookup
    /// apart from the entry's state, until every finder's terminal or the
    /// deadline; its `generation` then fences its own deadline timer.
    streaming: bool,
    /// A batch has brought peers.
    batched: bool,
}

struct Pool {
    cfg: PoolConfig,
    /// X-latency-searchable: the admission backlog regime (coordinated
    /// admission only).
    backlog: backlog::Detector,
    fetcher: Arc<dyn Fetcher>,
    funnel: Arc<dyn Funnel>,
    finders: Vec<mpsc::Sender<PeerRequest>>,
    out: mpsc::Sender<FetchedKey>,
    stats: Arc<PoolStats>,
    entries: HashMap<InfoHash, Entry>,
    /// The peers in every entry's list ([`PoolStats::pending_peers`]),
    /// counted as they're added and dropped.
    held_peers: u64,
    sources: HashMap<SourceId, SourceQueue>,
    /// Sources with ready keys, in DRR order.
    rotation: VecDeque<SourceId>,
    interest: VecDeque<InfoHash>,
    timers: BinaryHeap<Reverse<(Instant, u64, InfoHash, u64)>>,
    timer_seq: u64,
    /// The last entry generation handed out ([`next_generation`]).
    generations: u64,
    /// Admission order, for eviction (lazily cleaned).
    admitted: VecDeque<InfoHash>,
    lookup_backlog: VecDeque<InfoHash>,
    /// Wanted keys ([`WANTED`]) waiting for a lookup, apart from the
    /// crawl's backlog so a crawl key takes a free slot first
    /// ([`Pool::wanted_may_look_up`]). Lazily cleaned, as the backlog is.
    wanted_backlog: VecDeque<InfoHash>,
    /// Wanted keys with a lookup out: never more than the ceiling.
    wanted_out: HashSet<InfoHash>,
    /// Coordinated admission: the last wanted key that may look up found
    /// no permits and waits for them. The wakeup then waits on a finder's
    /// next permit for it, and the permits kept back stay kept.
    wanted_starved: bool,
    /// Without coordinated admission: a finder had no slot for a wanted
    /// key. None is asked for until a lookup ends and frees one, or this
    /// time, for slots that others hold.
    wanted_refused: Option<Instant>,
    /// Without it, a crawl key refused for capacity waits in its back-off,
    /// not in a queue. Until this time one counts as waiting.
    crawl_refused: Option<Instant>,
    /// CR-HINT-FIRST's T1 beside `lookup_backlog`, with when each was
    /// queued: at most [`T1_WAITING`], live or stale.
    t1_backlog: VecDeque<(InfoHash, Instant)>,
    /// T1 lookups started in a row from `t1_backlog` while the backlog
    /// waited ([`T1_BURST`]).
    t1_burst: u32,
    /// Coordinated admission's permits and waiters, with the switch on;
    /// they replace `lookup_backlog` then.
    admission: Option<Admission>,
    /// Entries in `LookupQueued`.
    waiting: usize,
    lookups: usize,
    requests: RequestMap,
    per_ip: HashMap<IpAddr, usize>,
    /// [`PoolConfig::gate`] was shut at the last dispatch.
    shut: bool,
    /// Connections lent out ([`DialSlot`]), counted in `per_ip` too, and
    /// where they come back.
    lent: usize,
    back: mpsc::UnboundedSender<IpAddr>,
    /// One came back since the crawl last had its turn at the only socket.
    crawls_turn: bool,
    /// Who waits for one, oldest first.
    dials: VecDeque<Borrower>,
    /// Public keys in `entries` per address and per network their peers
    /// are at.
    vouched: Places,
    /// Whether the limits in [`Places`] apply: only with a peer finder to
    /// look up a key that goes without a peer. A pool with none (a worker
    /// that runs no DHT) has only the peers its keys came with.
    limit_addresses: bool,
    /// Each fetch's result, and whether it ran out of time waiting for a
    /// reservation.
    tasks: JoinSet<(Result<Fetched, FailureKind>, bool, bool)>,
    /// What each fetch task is fetching, so even a panicked task is
    /// accounted for.
    /// With the entry's generation when the fetch started, so a result
    /// can't touch an entry made after its own was lost.
    task_keys: HashMap<Id, (InfoHash, SocketAddr, u64)>,
    recent: HashSet<InfoHash>,
    recent_order: VecDeque<InfoHash>,
    /// Streaming peers: when keys not yet fetched got their first batch,
    /// for the first-batch-to-fetch time. At most one per entry.
    first_batch: HashMap<InfoHash, Instant>,
    /// Joined results waiting for a slot in the output channel, oldest
    /// first, with their weights.
    outbox: VecDeque<Waiting>,
    /// The weights of results sent into the output channel, oldest first,
    /// back to the oldest the consumer may not have taken yet. The pool is
    /// the channel's only sender, so the channel's length says how many of
    /// these it still holds ([`settle`](Self::settle)).
    sent: VecDeque<u64>,
    /// Output slots reserved and not yet used. Each reservation completes
    /// when the consumer has taken an item, which is what wakes the pool to
    /// release that item's bytes.
    permits: Vec<mpsc::OwnedPermit<FetchedKey>>,
    /// The output channel's receiver is gone; results wait in the outbox
    /// and go back to the queue at shutdown.
    out_closed: bool,
    /// The budget stopped fetching at the last dispatch.
    full: bool,
    /// Bytes reserved by fetches in flight and held in finished results,
    /// from the moment a fetch finishes (its reservation becomes the
    /// result's weight) until the consumer takes it or the pool drops it.
    budget: Arc<Budget>,
}

/// The class a key's lookup goes out as when sent now: interest first,
/// then a held hint (CR-HINT-FIRST's T1), then background.
fn send_class(e: &Entry) -> Class {
    if e.interest {
        Class::Interactive
    } else if e.hint {
        Class::Hinted
    } else {
        Class::Background
    }
}

/// The strategy of a key whose stored metadata is wanted: an import the
/// verify feeder queued for its verified info dict (the pipeline's
/// `strategy::REFETCH`). Such a key gets one lookup ([`attempts_for`])
/// and a bounded share of the lookup slots ([`wanted_floor`],
/// [`wanted_ceiling`]), so a large import's backlog can't starve new
/// discoveries (X-import-verify-refetch). With fewer than 8 lookup slots
/// the floor of one is an eighth or more; at one slot, wanted keys take
/// it whenever one waits (the runner's ruling: a low preset still makes
/// progress). A key is wanted only in [`WANTED_COHORT`]: a plugin's own
/// strategy codes are its own, and its 200 is a crawl key.
pub const WANTED: u8 = 200;

/// The cohort of a wanted key: the pipeline's `REFETCH_COHORT`, an hour
/// no discovery has (`i64::MAX / 3600`), so no plugin's find is in it.
pub const WANTED_COHORT: i64 = i64::MAX / 3600;

/// Lookups a key may use: one for a [`WANTED`] key, so a dead swarm frees
/// its slot after one `lookup_wait`; `max_attempts` for any other.
fn attempts_for(cfg: &PoolConfig, e: &Entry) -> u16 {
    if e.is_wanted() { 1 } else { cfg.max_attempts }
}

/// [`WANTED`] keys always get one lookup in this many. While the crawl has
/// keys waiting it never lends more, so this is their real rate
/// (X-verify-feed-share).
const WANTED_FLOOR: usize = 8;
/// And at most one in this many, while no crawl key waits.
const WANTED_CEILING: usize = 4;

/// Lookups that can run at once: a lookup takes a slot at every open
/// finder, so what one finder runs bounds them, not only the pool's own
/// limit, which is many times that at the default settings.
fn lookup_slots(cfg: &PoolConfig) -> usize {
    cfg.max_lookups.min(cfg.finder_capacity)
}

/// Lookup slots [`WANTED`] keys always get, of those that can run at once:
/// an eighth, at least one, so a low intensity preset still makes progress.
pub fn wanted_floor(cfg: &PoolConfig) -> usize {
    (lookup_slots(cfg) / WANTED_FLOOR).max(1)
}

/// The most lookup slots [`WANTED`] keys take, borrowing while no crawl
/// key waits: a quarter, never below the floor.
pub fn wanted_ceiling(cfg: &PoolConfig) -> usize {
    (lookup_slots(cfg) / WANTED_CEILING).max(wanted_floor(cfg))
}

/// A queued copy still stands for its entry: the entry waits for a
/// lookup at the generation it was queued with.
fn is_waiting(entries: &HashMap<InfoHash, Entry>, w: &Waiter) -> bool {
    entries
        .get(&w.key)
        .is_some_and(|e| e.state == State::LookupQueued && e.generation == w.generation)
}

/// The next entry generation. Never 0, which a new entry starts at, and
/// never repeated in a pool's life.
fn next_generation(last: &mut u64) -> u64 {
    *last += 1;
    *last
}

impl Pool {
    async fn run(
        mut self,
        mut discoveries: mpsc::Receiver<Discovery>,
        mut cmds: mpsc::Receiver<Cmd>,
        mut back: mpsc::UnboundedReceiver<IpAddr>,
        mut shutdown: Shutdown,
    ) -> Vec<QueuedKey> {
        let mut replies = tokio::time::interval(Duration::from_millis(25));
        replies.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // A second handle on the output, for reserving slots while the
        // pool's own state is borrowed by the other branches.
        let reserver = self.out.clone();
        let budget = self.budget.clone();
        loop {
            self.flush();
            // Commands already queued apply before anything is dispatched.
            // A reply arm ahead of `cmds` in the biased select can requeue
            // work while a pause waits unread: the crawler pauses the pool
            // before the DHT, and the DHT drops its queued requests on its
            // own pause, so without this the requeued keys would go to a
            // paused DHT and be refused. The bound is the channel's
            // capacity; a closed channel ends the drain, as it only
            // disables the `cmds` arm below.
            for _ in 0..CMD_DRAIN {
                match cmds.try_recv() {
                    Ok(cmd) => self.on_cmd(cmd),
                    Err(_) => break,
                }
            }
            while let Ok(ip) = back.try_recv() {
                self.returned(ip);
            }
            self.dispatch();
            self.publish_stats();
            let wake = self.timers.peek().map(|Reverse((at, ..))| *at);
            let credit = self.credit_target();
            // Wait for an output slot while a result waits for one, or
            // while results of the pool's are still in the channel: a slot
            // freeing up means the consumer took one, which releases its
            // bytes (and may let a stopped budget start fetching again).
            // The slots taken are kept for the next results, at most the
            // channel's capacity.
            let reserve = !self.out_closed && (!self.outbox.is_empty() || !self.sent.is_empty());
            tokio::select! {
                biased;
                _ = shutdown.requested() => break,
                Some(joined) = self.tasks.join_next_with_id(), if !self.tasks.is_empty() => {
                    match joined {
                        Ok((id, (result, waited_out, late))) => self.joined(id, result, waited_out, late),
                        // Only a panic ends a fetch task early: a bug, but
                        // one peer's bytes mustn't take the pool down.
                        Err(e) => self.joined(e.id(), Err(FailureKind::Invalid), false, false),
                    }
                }
                // The pool holds a sender itself, so it never closes.
                Some(ip) = back.recv() => self.returned(ip),
                // A reservation stopped waiting: dispatch may start again.
                () = budget.settled.notified(), if self.full => {}
                permit = async { reserver.clone().reserve_owned().await }, if reserve => {
                    match permit {
                        Ok(permit) => self.permits.push(permit),
                        Err(_) => self.out_closed = true,
                    }
                }
                _ = replies.tick(), if !self.requests.is_empty() => self.poll_replies(),
                // Nothing tells the pool that its gate opened.
                () = tokio::time::sleep(GATE_LOOK), if self.shut && !self.cfg.paused => {}
                Some(cmd) = cmds.recv() => self.on_cmd(cmd),
                (finder, permit) = admission::acquire(credit.clone()), if credit.is_some() => {
                    self.stats.admission_wakeups.fetch_add(1, Ordering::Relaxed);
                    if let Some(a) = &mut self.admission {
                        a.on_woken(finder, permit);
                    }
                    // A finder answers a refusal before it returns the
                    // permit, so reading replies now sets the refusal's
                    // hold before the permit can go to another waiter.
                    self.poll_replies();
                }
                _ = sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {
                    self.poll_replies();
                    self.on_timers();
                }
                Some(d) = discoveries.recv() => {
                    self.on_discovery(d);
                    // Take what's already waiting before dispatching again.
                    for _ in 0..255 {
                        match discoveries.try_recv() {
                            Ok(d) => self.on_discovery(d),
                            Err(_) => break,
                        }
                    }
                }

            }
        }
        self.tasks.abort_all();
        // A fetch that finished before the abort is delivered like any
        // other; one the abort cancelled keeps its entry, so it's saved
        // with the queue.
        while let Some(joined) = self.tasks.join_next_with_id().await {
            match joined {
                Ok((id, (result, waited_out, late))) => self.joined(id, result, waited_out, late),
                // Its reservation went with the task.
                Err(e) if e.is_cancelled() => {
                    self.task_keys.remove(&e.id());
                }
                Err(e) => self.joined(e.id(), Err(FailureKind::Invalid), false, false),
            }
        }
        if let Some(a) = &mut self.admission {
            let unused = a.drop_held();
            self.stats.admission_permit_returns[2].fetch_add(unused, Ordering::Relaxed);
        }
        // Drain what's waiting for the consumer, which runs until the pool
        // ends (the pipeline stops the pool first). Without a consumer, or
        // with one that hasn't taken them by the deadline, a result goes
        // back to the queue, to be fetched again next run.
        self.flush();
        let drain_by = Instant::now() + SHUTDOWN_DRAIN;
        let mut requeued = Vec::new();
        while let Some(w) = self.outbox.pop_front() {
            self.budget.release_held(w.weight);
            if self.out_closed {
                requeued.push(w.queued());
                continue;
            }
            match timeout_at(drain_by, self.out.reserve()).await {
                Ok(Ok(permit)) => permit.send(w.out),
                Ok(Err(_)) => {
                    self.out_closed = true;
                    requeued.push(w.queued());
                }
                Err(_) => {
                    // The consumer is stalled: the rest go back too.
                    self.out_closed = true;
                    requeued.push(w.queued());
                }
            }
        }
        self.permits.clear();
        let mut queue = self.snapshot();
        if !requeued.is_empty() {
            queue.extend(requeued);
            queue.sort_by_key(queue_order);
        }
        queue
    }

    /// Handles a joined fetch's result. Its bytes are already held in the
    /// budget (the task settled its reservation as it finished).
    fn joined(
        &mut self,
        id: Id,
        result: Result<Fetched, FailureKind>,
        waited_out: bool,
        late: bool,
    ) {
        match self.task_keys.remove(&id) {
            Some((key, peer, generation)) => {
                self.on_result(key, peer, generation, result, waited_out, late);
            }
            None => {
                if let Ok(fetched) = &result {
                    self.budget.release_held(weigh(fetched));
                }
            }
        }
    }

    /// Moves the oldest results waiting into the output channel, as far
    /// as it has room.
    fn flush(&mut self) {
        while !self.outbox.is_empty() && !self.out_closed {
            let permit = match self.permits.pop() {
                Some(permit) => permit,
                None => match self.out.clone().try_reserve_owned() {
                    Ok(permit) => permit,
                    Err(TrySendError::Full(_)) => break,
                    Err(TrySendError::Closed(_)) => {
                        self.out_closed = true;
                        break;
                    }
                },
            };
            let w = self.outbox.pop_front().expect("not empty");
            permit.send(w.out);
            self.sent.push_back(w.weight);
        }
        self.settle();
    }

    /// Forgets the weights of results the consumer has taken from the
    /// channel. Items in it are the last ones sent: its length is its
    /// capacity less the free slots and the slots the pool has reserved.
    fn settle(&mut self) {
        let free = self.out.capacity() + self.permits.len();
        let queued = if self.out_closed {
            0
        } else {
            self.out.max_capacity().saturating_sub(free)
        };
        let mut taken = 0;
        while self.sent.len() > queued {
            taken += self.sent.pop_front().expect("longer than queued");
        }
        self.budget.release_held(taken);
    }

    fn source(&mut self, id: SourceId) -> &mut SourceQueue {
        self.sources.entry(id).or_insert(SourceQueue {
            weight: crate::Priority::Normal.weight(),
            deficit: 0,
            ready: VecDeque::new(),
            in_rotation: false,
        })
    }

    fn on_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::SetWeight(source, weight) => self.source(source).weight = weight.max(1),
            Cmd::Interest(key, reply) => {
                let found = self.entries.contains_key(&key);
                if found {
                    self.raise_interest(key);
                }
                let _ = reply.send(found);
            }
            Cmd::Snapshot(reply) => {
                // Results not yet handed over are saved too: a crash
                // before they're sent would otherwise lose them silently.
                // Nothing filters one stored after this save: restore skips
                // only keys already queued, so it's fetched again next run,
                // as a key fetching when the queue was saved is.
                let mut queue = self.snapshot();
                if !self.outbox.is_empty() {
                    queue.extend(self.outbox.iter().map(Waiting::queued));
                    queue.sort_by_key(queue_order);
                }
                let _ = reply.send(queue);
            }
            Cmd::SetIpCap(cap) => self.cfg.ip_cap = IpCap(cap),
            Cmd::SetPaused(paused) => {
                let was = self.held_back();
                self.cfg.paused = paused;
                self.count_pause(was);
                // A paused pool grants nothing, so it keeps no permit back.
                if paused && let Some(a) = &mut self.admission {
                    let unused = a.drop_held();
                    self.stats.admission_permit_returns[2].fetch_add(unused, Ordering::Relaxed);
                }
            }
            Cmd::DropSource(source, reply) => {
                let _ = reply.send(self.drop_source(source));
            }
            Cmd::Dial(waiting) => {
                if !self.cfg.paused {
                    self.dials.push_back(waiting);
                }
            }
            Cmd::Withdraw(keys, kept, reply) => {
                let _ = reply.send(self.withdraw(&keys, &*kept));
            }
            Cmd::Queued(reply) => {
                let mut q: Vec<(SourceId, usize)> = self
                    .sources
                    .iter()
                    .map(|(id, s)| (*id, s.ready.len()))
                    .collect();
                q.sort();
                let _ = reply.send(q);
            }
        }
    }

    fn on_discovery(&mut self, d: Discovery) {
        self.poll_request(d.found.key);
        let key = d.found.key;
        // Peers for a key the pool has finished with (fetched, lost) are
        // late; they don't make it new again.
        if d.reply && !self.entries.contains_key(&key) {
            self.stats.duplicates.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.recent.contains(&key) {
            self.stats.duplicates.fetch_add(1, Ordering::Relaxed);
            // Not a reply: a sighting of its own, which a worker may hold a
            // new lease for; the funnel ends it (R-mem-triage).
            if !d.reply {
                self.funnel.duplicate(&key, d.at.div_euclid(3600), d.source);
            }
            return;
        }
        if self.entries.contains_key(&key) {
            self.stats.duplicates.fetch_add(1, Ordering::Relaxed);
            let e = self.entries.get_mut(&key).expect("present");
            e.sources |= 1u64 << d.source.get();
            // A private source can't make a public key private, but a
            // public sighting does make a private key public.
            let was_private = e.private;
            e.private &= d.found.private_source;
            if was_private && !e.private && self.limit_addresses {
                // Public from here: the peers it has in use count now.
                self.vouched.count(e.counted());
            }
            if d.found.interest {
                self.raise_interest(key);
            }
            self.add_peers(key, &d.found.peers);
            return;
        }
        if self.entries.len() >= self.cfg.max_pending && !self.evict_one() {
            let cohort = d.at.div_euclid(3600);
            self.funnel.admitted(&key, cohort, d.source);
            self.stats.evicted_service[0].fetch_add(1, Ordering::Relaxed);
            self.lose_untracked(&key, cohort, d.source, Loss::Evicted, None);
            return;
        }
        // A place the eviction freed goes to a waiter before the new key.
        // Here, and when fetches are started, and nowhere inside the
        // handling of a lookup's answer: a promotion can end a key's
        // lookup, which must not happen under the code reading it.
        self.promote_freed();
        let cohort = d.at.div_euclid(3600);
        self.funnel.admitted(&key, cohort, d.source);
        self.entries.insert(
            key,
            Entry {
                source: d.source,
                sources: 1u64 << d.source.get(),
                cohort,
                strategy: d.found.strategy,
                discovered_at: d.at,
                private: d.found.private_source,
                interest: d.found.interest,
                peers: Vec::new(),
                tried: 0,
                attempts: 0,
                had_peers: false,
                lookup_requested: false,
                fetch_started: false,
                last_failure: None,
                oversize_from: None,
                reserve_waits: 0,
                late_waits: 0,
                credit: false,
                hint: false,
                state: State::Backoff,
                generation: 0,
            },
        );
        self.admitted.push_back(key);
        self.take_hint(&d);
        if self.admitted.len() > 2 * self.entries.len() + 1024 {
            let entries = &self.entries;
            self.admitted.retain(|k| entries.contains_key(k));
        }
        if d.found.peers.is_empty() {
            self.request_peers(key, WaitKind::Arrival);
        } else {
            self.add_peers(key, &d.found.peers);
            if self
                .entries
                .get(&key)
                .is_some_and(|e| e.state == State::Backoff)
            {
                self.request_peers(key, WaitKind::Arrival);
            }
        }
    }

    /// CR-HINT-FIRST: a new key's hint mark counts only from a trusted
    /// source with the switch on, and never for a private or interactive
    /// key (those don't wait in T1); anything else is ignored.
    fn take_hint(&mut self, d: &Discovery) {
        if !d.found.hint {
            return;
        }
        let e = self.entries.get_mut(&d.found.key).expect("just inserted");
        if self.cfg.hint_first
            && self.cfg.hint_sources.contains(&d.source)
            && !e.private
            && !e.interest
        {
            e.hint = true;
            self.stats.hint_keys.fetch_add(1, Ordering::Relaxed);
        } else {
            self.stats.hint_ignored.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn restore(&mut self, q: QueuedKey) {
        if self.entries.contains_key(&q.info_hash) {
            return;
        }
        // A saved queue larger than the cap: the key's restored lease ends
        // as an eviction, or nothing ever ends it (R-mem-triage).
        if self.entries.len() >= self.cfg.max_pending {
            self.lose_untracked(&q.info_hash, q.cohort, q.source, Loss::Evicted, None);
            return;
        }
        self.entries.insert(
            q.info_hash,
            Entry {
                source: q.source,
                sources: 1u64 << q.source.get(),
                cohort: q.cohort,
                strategy: q.strategy,
                discovered_at: q.cohort * 3600,
                private: q.private_source,
                interest: q.priority > 0,
                peers: Vec::new(),
                tried: 0,
                attempts: q.attempts,
                had_peers: false,
                lookup_requested: false,
                fetch_started: false,
                last_failure: None,
                oversize_from: None,
                reserve_waits: 0,
                late_waits: 0,
                credit: false,
                hint: false,
                state: State::Backoff,
                generation: 0,
            },
        );
        self.admitted.push_back(q.info_hash);
        self.request_peers(q.info_hash, WaitKind::Arrival);
    }

    /// Merges peers into a key; a key that was waiting becomes ready.
    /// Returns how many new peers the entry's cap turned away.
    fn add_peers(&mut self, key: InfoHash, peers: &[SocketAddr]) -> usize {
        let cap = self.cfg.max_peers_per_key;
        let Some(e) = self.entries.get_mut(&key) else {
            return 0;
        };
        let before = e.peers.len();
        let mut capped = 0;
        let limited = self.limit_addresses && !e.private;
        for p in peers
            .iter()
            .copied()
            .map(lodestar_network_policy::normalize)
        {
            if !self.fetcher.allows(p) {
                continue;
            }
            // Another member's bucket: never dialled from here.
            if cap_for(self.cfg.ip_cap.0.as_ref(), self.cfg.per_ip, p.ip()) == 0 {
                continue;
            }
            if e.peers.contains(&p) {
                continue;
            }
            if e.peers.len() >= cap {
                capped += 1;
                continue;
            }
            // Each address, and each network, has peers in use in a
            // bounded number of public keys at once, by whatever way the
            // peer came. Past that the peer waits for a place at its
            // address, if the wait list has room; or else this key does
            // without it. A private key's peers are the user's own (their
            // client, a private tracker): never limited.
            if limited {
                match self.vouched.take(e.counted(), p) {
                    Ok(()) => {}
                    Err(Full::Address) => {
                        self.vouched.waits.park(key, p, e.interest);
                        continue;
                    }
                    Err(Full::Network) => continue,
                }
            }
            e.gain(p, &mut self.held_peers);
        }
        if e.peers.len() > before {
            self.gained(key);
        }
        capped
    }

    /// A key has a new peer to try: it becomes ready if it was waiting.
    fn gained(&mut self, key: InfoHash) {
        let e = self.entries.get_mut(&key).expect("present");
        if !e.had_peers {
            e.had_peers = true;
            self.funnel
                .record(e.cohort, e.source, Stage::PeerFound, None);
        }
        let state = e.state;
        match state {
            State::Ready | State::Fetching => {}
            // CR-1a-S: peers make the key socket-eligible, but an accepted
            // stream keeps its lookup slot until its terminal.
            State::Lookup if self.owns_stream(&key) => self.make_ready(key),
            State::Lookup => {
                if self.requests.remove(&key).is_some() {
                    self.lookup_ended(&key);
                }
                debug_assert_eq!(self.lookups, self.requests.len());
                self.make_ready(key);
            }
            State::LookupQueued | State::Backoff => self.make_ready(key),
        }
    }

    /// Gives the places freed since the last call to the peers waiting
    /// for them.
    fn promote_freed(&mut self) {
        if self.vouched.freed.is_empty() && self.vouched.freed_networks.is_empty() {
            return;
        }
        let mut freed = std::mem::take(&mut self.vouched.freed);
        freed.sort_unstable();
        freed.dedup();
        for address in freed {
            self.promote(address);
        }
        // A network's free places go to the lines with a waiter passed
        // over for it, in turn from the one after the last served, for as
        // long as the network has room.
        let mut networks = std::mem::take(&mut self.vouched.freed_networks);
        networks.sort_unstable();
        networks.dedup();
        for network in networks {
            let v = &self.vouched;
            let from = v.last_woken.filter(|a| a.network() == network);
            let lines = v.blocked.range(network..=network.last()).copied();
            let (mut after, mut before): (Vec<Net>, Vec<Net>) =
                lines.partition(|a| from.is_none_or(|from| *a > from));
            after.append(&mut before);
            for address in after {
                if !self.vouched.networks.has_room(network) {
                    break;
                }
                self.promote(address);
                self.vouched.last_woken = Some(address);
            }
        }
    }

    /// Gives `address`'s free places to its waiters, first come first
    /// served. A waiter that also needs a place in a full network is
    /// passed over, and keeps its turn; one whose key can't use the peer
    /// any more stops waiting. At most [`MAX_PASSED_OVER`] are passed
    /// over at a time, so a place nobody can take costs a bounded look.
    fn promote(&mut self, address: Net) {
        let (cap, per_ip) = (self.cfg.max_peers_per_key, self.cfg.per_ip);
        let mut passed = Vec::new();
        let mut blocked = false;
        while self.vouched.addresses.has_room(address) && passed.len() < MAX_PASSED_OVER {
            let Some(ticket) = self.vouched.waits.pop(address) else {
                break;
            };
            let p = ticket.peer;
            let Some(e) = self.entries.get_mut(&ticket.key) else {
                debug_assert!(false, "a wait outlived its key");
                self.vouched.waits.unpark(&ticket);
                continue;
            };
            let usable = !e.private
                && e.peers.len() < cap
                && !e.peers.contains(&p)
                && self.fetcher.allows(p)
                && cap_for(self.cfg.ip_cap.0.as_ref(), per_ip, p.ip()) > 0;
            if !usable {
                self.vouched.waits.unpark(&ticket);
                continue;
            }
            match self.vouched.take(e.counted(), p) {
                Ok(()) => {
                    e.gain(p, &mut self.held_peers);
                    self.vouched.waits.promoted(&ticket);
                    self.gained(ticket.key);
                }
                Err(Full::Network) => {
                    blocked = true;
                    passed.push(ticket);
                }
                Err(Full::Address) => {
                    passed.push(ticket);
                    break;
                }
            }
        }
        self.vouched.waits.put_back(address, passed);
        // Woken again when its network has a place.
        if blocked {
            self.vouched.blocked.insert(address);
        } else {
            self.vouched.blocked.remove(&address);
        }
    }

    /// An accepted streaming request holds this key's lookup (CR-1a-S).
    fn owns_stream(&self, key: &InfoHash) -> bool {
        self.requests
            .get(key)
            .is_some_and(|r| r.streaming && r.accepted)
    }

    fn make_ready(&mut self, key: InfoHash) {
        let e = self.entries.get_mut(&key).expect("present");
        if e.state == State::LookupQueued {
            self.waiting -= 1;
            if self.admission.is_some() {
                self.stats.admission_wait_cancelled[1].fetch_add(1, Ordering::Relaxed);
            }
        }
        e.state = State::Ready;
        e.generation = next_generation(&mut self.generations);
        // Peers came without a lookup: the hint is spent, so a retry after
        // back-off mustn't take T1 again.
        e.hint = false;
        let (source, interest) = (e.source, e.interest);
        if interest {
            self.interest.push_back(key);
        } else {
            let q = self.source(source);
            q.ready.push_back(key);
            if !q.in_rotation {
                q.in_rotation = true;
                self.rotation.push_back(source);
            }
        }
    }

    fn raise_interest(&mut self, key: InfoHash) {
        let Some(e) = self.entries.get_mut(&key) else {
            return;
        };
        if e.interest {
            return;
        }
        e.interest = true;
        // CR-HINT-FIRST: interest outranks T1. Its T1 copy goes stale (the
        // backlog's at once, admission's when either copy is granted, as
        // CR-ADM's copies do), and the key takes its interest place below.
        let was_hinted = std::mem::take(&mut e.hint);
        self.vouched.waits.ask(&key);
        let spent = e.attempts >= attempts_for(&self.cfg, e);
        match e.state {
            // The stale copy in its source queue is skipped when popped.
            State::Ready => self.interest.push_back(key),
            // Out of attempts and waiting for a place: it keeps waiting,
            // further forward now.
            State::Backoff if spent && !e.has_untried() && self.vouched.waits.is_parked(&key) => {}
            // Backing off after waiting out a reservation, it still has its
            // peer: ready now rather than a second lookup.
            State::Backoff if e.has_untried() => self.make_ready(key),
            State::Backoff => self.request_peers(key, WaitKind::Retry),
            // A copy joins the interactive queue; whichever is granted
            // first makes the other stale.
            // Private keys never take permits; wanted ones never queue
            // for them (they take theirs directly, `request_peers_as`).
            State::LookupQueued if self.admission.is_some() && !e.private && !e.is_wanted() => {
                let kind = if e.lookup_requested {
                    WaitKind::Retry
                } else {
                    WaitKind::Arrival
                };
                let waiter = Waiter {
                    key,
                    generation: e.generation,
                    kind,
                    since: Instant::now(),
                };
                if let Some(a) = &mut self.admission {
                    a.push(Class::Interactive, waiter, false);
                }
            }
            // A hinted key waiting in the backlog's T1, whose copy there just
            // went stale: the front of the backlog, its one place now, as an
            // interest key queued there would be.
            State::LookupQueued if was_hinted => self.lookup_backlog.push_front(key),
            State::Fetching | State::LookupQueued | State::Lookup => {}
        }
    }

    /// Asks the peer finders for peers, or queues the ask if too many
    /// lookups are out. Gives the key up once it has used its attempts.
    /// Under coordinated admission it also queues without a permit from
    /// every open finder, or behind keys already waiting.
    fn request_peers(&mut self, key: InfoHash, kind: WaitKind) {
        self.request_peers_as(key, kind, None);
    }

    /// [`request_peers`](Self::request_peers), or with `grant` the send a
    /// waiter's permits were taken for (from [`drain_admission`]).
    ///
    /// [`drain_admission`]: Self::drain_admission
    fn request_peers_as(&mut self, key: InfoHash, kind: WaitKind, grant: Option<Grant>) {
        let e = self.entries.get_mut(&key).expect("present");
        if e.attempts >= attempts_for(&self.cfg, e) {
            if self.vouched.waits.still_moving(&key) {
                // Waiting for a place at an address that keeps giving
                // them: no more lookups, but not given up.
                if e.state == State::LookupQueued {
                    self.waiting -= 1;
                }
                self.rest(key);
            } else {
                let loss = e.last_failure.map_or(Loss::NoPeers, Loss::from);
                self.lose(key, loss);
            }
            if grant.is_some() {
                self.stats.admission_permit_returns[2].fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        let wanted = e.is_wanted();
        if wanted && !self.wanted_may_look_up() {
            // Over its share: it waits apart, so a crawl key takes the
            // next free slot first.
            debug_assert!(grant.is_none(), "a wanted key is never granted");
            self.wanted_starved = false;
            let e = self.entries.get_mut(&key).expect("present");
            if e.state != State::LookupQueued {
                e.state = State::LookupQueued;
                self.waiting += 1;
            }
            e.generation = next_generation(&mut self.generations);
            self.wanted_backlog.push_back(key);
            return;
        }
        let held_back = self.held_back();
        let e = self.entries.get_mut(&key).expect("present");
        if e.state == State::LookupQueued {
            self.waiting -= 1;
        }
        e.generation = next_generation(&mut self.generations);
        // A wanted key takes its permits below (it never queues in
        // admission): its share is bounded by [`Pool::wanted_may_look_up`].
        let permitted = !e.private && self.admission.as_ref().is_some_and(Admission::active);
        let coordinated = !wanted && permitted;
        if held_back || self.lookups >= self.cfg.max_lookups {
            // `drain_admission` only grants while neither holds.
            debug_assert!(grant.is_none(), "a grant while paused or at the cap");
            if coordinated {
                self.wait(key, kind, false);
                return;
            }
            e.state = State::LookupQueued;
            self.waiting += 1;
            if e.interest {
                self.lookup_backlog.push_front(key);
            } else if e.hint {
                self.push_t1_backlog(key);
            } else {
                self.lookup_backlog.push_back(key);
            }
            return;
        }
        let grant = match grant {
            Some(grant) => Some(grant),
            // A wanted key's lookup takes a permit from every finder, as a
            // crawl key's does, so the finders' own limits hold. Below its
            // floor it doesn't wait behind the crawl's waiters; above it,
            // it borrows only while none wait. With no permits now, it
            // waits apart for them, ahead of the other wanted keys.
            None if wanted && permitted => {
                self.poll_unaccepted();
                let a = self.admission.as_mut().expect("permitted");
                let Some(permits) = a.take_permits(Instant::now()) else {
                    let e = self.entries.get_mut(&key).expect("present");
                    e.state = State::LookupQueued;
                    self.waiting += 1;
                    self.wanted_backlog.push_front(key);
                    self.wanted_starved = true;
                    return;
                };
                self.wanted_starved = false;
                let class = send_class(&self.entries[&key]);
                Some(Grant { permits, class })
            }
            None if coordinated => {
                self.poll_unaccepted();
                let entries = &self.entries;
                let a = self.admission.as_mut().expect("coordinated");
                // A key already waiting goes first: no arrival or retry
                // overtakes the queue (within it, the fresh band serves
                // the newest arrival first).
                let permits = if a.has_live_waiter(|w| is_waiting(entries, w)) {
                    None
                } else {
                    a.take_permits(Instant::now())
                };
                let Some(permits) = permits else {
                    self.wait(key, kind, false);
                    return;
                };
                let class = send_class(&entries[&key]);
                Some(Grant { permits, class })
            }
            None => None,
        };
        let e = self.entries.get_mut(&key).expect("present");
        // X-capacity-source-by-pool-reason: why it's asked, for the finder
        // to count. A grant's class is the queue it was granted from;
        // without one, the class the backlog served it as. Read before the
        // hint is cleared below.
        let ask = PoolAsk::new(
            kind,
            grant.as_ref().map_or_else(|| send_class(e), |g| g.class),
        );
        if e.lookup_requested && e.attempts == 0 {
            self.stats.retry_unaccepted.fetch_add(1, Ordering::Relaxed);
        }
        // CR-HINT-FIRST: a hinted key's first lookup, unless it was granted
        // from another class (it aged out of T1).
        if e.hint {
            e.hint = false;
            if grant.as_ref().is_none_or(|g| g.class == Class::Hinted) {
                self.stats.hint_lookups.fetch_add(1, Ordering::Relaxed);
            }
        }
        e.lookup_requested = true;
        e.state = State::Lookup;
        let generation = e.generation;
        let coordinated = grant.is_some();
        // Private keys wait for their own source; no public request is made.
        let mut replies = Vec::new();
        if !e.private {
            let mut permits = grant.map(|g| {
                self.stats.admission_grants[kind as usize][g.class as usize]
                    .fetch_add(1, Ordering::Relaxed);
                g.permits.into_iter()
            });
            for (i, finder) in self.finders.iter().enumerate() {
                let permit = match &mut permits {
                    // A closed finder has no permit and isn't asked again.
                    Some(p) => match p.next().flatten() {
                        Some(permit) => Some(permit),
                        None => continue,
                    },
                    None => None,
                };
                let (admit, rx) = oneshot::channel();
                let (session, session_rx) = if self.cfg.streaming_peers {
                    let (tx, rx) = oneshot::channel();
                    (Some(tx), Some(rx))
                } else {
                    (None, None)
                };
                let request = PeerRequest {
                    key,
                    admit,
                    session,
                    permit,
                    ask: Some(ask),
                };
                match finder.try_send(request) {
                    Ok(()) => replies.push(match session_rx {
                        Some(session) => FinderReply::StreamAdmission(i, rx, session),
                        None => FinderReply::Admission(i, rx),
                    }),
                    Err(mpsc::error::TrySendError::Full(r)) => {
                        self.stats.finder_full.fetch_add(1, Ordering::Relaxed);
                        if r.permit.is_some() {
                            self.stats.admission_permit_returns[0].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(mpsc::error::TrySendError::Closed(r)) => {
                        self.stats.finder_closed.fetch_add(1, Ordering::Relaxed);
                        if r.permit.is_some() {
                            self.stats.admission_permit_returns[1].fetch_add(1, Ordering::Relaxed);
                            if let Some(a) = &mut self.admission {
                                a.close(i);
                            }
                        }
                    }
                }
            }
        }
        if replies.is_empty() {
            self.stats.lookup_unaccepted.fetch_add(1, Ordering::Relaxed);
            e.state = State::Backoff;
            self.schedule(
                Instant::now() + self.cfg.retry_backoff.max(Duration::from_secs(1)),
                key,
                generation,
            );
            return;
        }
        self.requests.insert(
            key,
            Request {
                generation,
                coordinated,
                refused: false,
                accepted: false,
                answered: false,
                replies,
                streaming: self.cfg.streaming_peers,
                batched: false,
            },
        );
        self.lookups += 1;
        if self.entries[&key].is_wanted() {
            self.wanted_out.insert(key);
            self.stats
                .wanted_lookups
                .store(self.wanted_out.len() as u64, Ordering::Relaxed);
        }
        let at = Instant::now() + self.cfg.lookup_wait;
        self.schedule(at, key, generation);
    }

    /// Queues a key for a permit (coordinated admission). Requeued work
    /// has waited its turn already and goes to the front.
    fn wait(&mut self, key: InfoHash, kind: WaitKind, front: bool) {
        let e = self.entries.get_mut(&key).expect("present");
        e.state = State::LookupQueued;
        self.waiting += 1;
        let class = if e.interest {
            Class::Interactive
        } else {
            Class::Background
        };
        let hinted = e.hint;
        let waiter = Waiter {
            key,
            generation: e.generation,
            kind,
            since: Instant::now(),
        };
        self.stats.admission_waits[kind as usize].fetch_add(1, Ordering::Relaxed);
        let entries = &self.entries;
        let a = self.admission.as_mut().expect("coordinated");
        // CR-HINT-FIRST: T1, or the ordinary queue; never both, so a key
        // holds one place. A full T1 sends its oldest to background.
        let left = if hinted {
            a.push_t1(waiter, Instant::now(), |w| is_waiting(entries, w))
        } else if front {
            // Stamped no later than the head it goes before, so the
            // gauge keeps the backlog's age through a pause.
            a.requeue(class, waiter, |w| is_waiting(entries, w));
            None
        } else {
            a.push(class, waiter, false);
            None
        };
        a.compact(self.waiting, |w| is_waiting(entries, w));
        if hinted {
            self.stats.hint_t1_waits.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(w) = left {
            if let Some(e) = self.entries.get_mut(&w.key) {
                e.hint = false;
            }
            self.stats.hint_t1_left[0].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Grants waiting keys the permits available now, oldest first, and
    /// gives back a woken permit nobody is left to use.
    fn drain_admission(&mut self) {
        if let Some(a) = &mut self.admission {
            // Their hints have expired: a requeue mustn't take T1 again.
            let entries = &self.entries;
            let now = Instant::now();
            a.age_fresh(now, |w| is_waiting(entries, w));
            let aged = a.age_t1(now, |w| is_waiting(entries, w));
            for w in aged {
                if let Some(e) = self.entries.get_mut(&w.key) {
                    e.hint = false;
                }
                self.stats.hint_t1_left[1].fetch_add(1, Ordering::Relaxed);
            }
        }
        loop {
            if self.lookups >= self.cfg.max_lookups {
                return;
            }
            self.poll_unaccepted();
            let entries = &self.entries;
            let Some(a) = self.admission.as_mut() else {
                return;
            };
            let live = |w: &Waiter| is_waiting(entries, w);
            if !a.has_live_waiter(live) {
                break;
            }
            if !a.active() {
                // Every finder closed: waiters take the ordinary no-finder
                // path (unaccepted, back-off), with no permit to grant.
                let (waiter, _) = a.pop(live).expect("a live waiter");
                self.request_peers(waiter.key, waiter.kind);
                continue;
            }
            let Some(permits) = a.take_permits(Instant::now()) else {
                return;
            };
            let (waiter, class) = a.pop(live).expect("a live waiter");
            self.request_peers_as(waiter.key, waiter.kind, Some(Grant { permits, class }));
        }
        // Kept back for a wanted key waiting for permits, as for a waiter.
        if !self.wanted_starved
            && let Some(a) = &mut self.admission
        {
            let unused = a.drop_held();
            self.stats.admission_permit_returns[2].fetch_add(unused, Ordering::Relaxed);
        }
    }

    /// Reads the answers of permitted requests not yet accepted. A finder
    /// answers a refusal before it returns the permit, so reading first
    /// sets the refusal's hold before that permit can be taken again,
    /// whichever path takes it.
    fn poll_unaccepted(&mut self) {
        let keys: Vec<_> = self
            .requests
            .iter()
            .filter(|(_, r)| r.coordinated && !r.accepted)
            .map(|(key, _)| *key)
            .collect();
        for key in keys {
            self.poll_request(key);
        }
    }

    /// What the pool's wakeup waits on: a finder's next permit, while keys
    /// wait for one and the pool could use it.
    fn credit_target(&self) -> Option<admission::WaitTarget> {
        let a = self.admission.as_ref()?;
        if self.held_back()
            || self.lookups >= self.cfg.max_lookups
            || !(a.has_waiters() || self.wanted_starved)
        {
            return None;
        }
        a.wait_target()
    }

    /// Poll only the bounded set of owned requests; no task per discovery.
    fn poll_replies(&mut self) {
        let keys: Vec<_> = self.requests.keys().copied().collect();
        for key in keys {
            self.poll_request(key);
        }
    }

    fn poll_request(&mut self, key: InfoHash) {
        use tokio::sync::oneshot::error::TryRecvError;
        let Some(mut request) = self.requests.remove(&key) else {
            return;
        };
        if request.streaming {
            self.poll_stream(key, request);
            return;
        }
        if !self
            .entries
            .get(&key)
            .is_some_and(|e| e.state == State::Lookup && e.generation == request.generation)
        {
            return;
        }
        let mut waiting = Vec::new();
        let mut peers = Vec::new();
        let mut unique = HashSet::new();
        // Finders that refused, or never acknowledged, this request: each
        // rests from the poll that sees it, whatever the other finders do.
        let mut said_no = Vec::new();
        for mut reply in request.replies {
            if let FinderReply::Admission(finder, rx) = &mut reply {
                let finder = *finder;
                match rx.try_recv() {
                    Ok(Some(done)) => {
                        if !request.accepted {
                            self.entries.get_mut(&key).expect("present").attempts += 1;
                            request.accepted = true;
                        }
                        if request.coordinated
                            && let Some(a) = &mut self.admission
                        {
                            a.clear_hold(finder);
                        }
                        reply = FinderReply::Completion(done);
                    }
                    Err(TryRecvError::Empty) => {
                        waiting.push(reply);
                        continue;
                    }
                    Ok(None) => {
                        request.refused = true;
                        said_no.push(finder);
                        continue;
                    }
                    Err(TryRecvError::Closed) => {
                        said_no.push(finder);
                        continue;
                    }
                }
            }
            if let FinderReply::Completion(rx) = &mut reply {
                match rx.try_recv() {
                    Ok(found) => {
                        request.answered = true;
                        for p in found.into_iter().map(lodestar_network_policy::normalize) {
                            if peers.len() >= self.cfg.max_peers_per_key {
                                break;
                            }
                            if self.fetcher.allows(p) && unique.insert(p) {
                                peers.push(p);
                            }
                        }
                    }
                    Err(TryRecvError::Empty) => waiting.push(reply),
                    Err(TryRecvError::Closed) => {}
                }
            }
        }
        request.replies = waiting;
        let finished = request.replies.is_empty();
        if finished && !request.accepted {
            self.stats.lookup_unaccepted.fetch_add(1, Ordering::Relaxed);
        }
        if request.coordinated {
            self.hold_finders(said_no.iter());
        }
        if finished && !request.accepted && request.coordinated {
            self.requeue_refused(key, request.refused, &[]);
            return;
        }
        if finished && request.refused && !request.accepted && self.refused_for_room(key) {
            return;
        }
        if finished && request.accepted && !request.answered {
            self.requeue_cancelled(key, request.coordinated);
            return;
        }
        let accepted = request.accepted;
        self.requests.insert(key, request);
        self.add_peers(key, &peers);
        if finished
            && self
                .entries
                .get(&key)
                .is_some_and(|e| e.state == State::Lookup)
        {
            self.requests.remove(&key);
            self.lookup_over(&key, accepted);
            self.entries.get_mut(&key).expect("present").state = State::Backoff;
            self.back_off(key);
        }
    }

    /// [`poll_request`](Self::poll_request) for a streaming request
    /// (CR-1a-S). Batches make the key socket-eligible without releasing
    /// the lookup; a finder's terminal releases only that finder, after its
    /// queued batches are drained; the last one releases the logical lookup
    /// once. The request is the receivers' fence: it leaves the map with
    /// its entry, so nothing stale can reach a recreated one.
    fn poll_stream(&mut self, key: InfoHash, mut request: Request) {
        use tokio::sync::oneshot::error::TryRecvError;
        let Some(e) = self.entries.get(&key) else {
            debug_assert!(false, "a request outlived its entry");
            return;
        };
        let untouched = e.state == State::Lookup && e.generation == request.generation;
        let mut waiting = Vec::new();
        let mut peers = Vec::new();
        let mut said_no = Vec::new();
        for reply in std::mem::take(&mut request.replies) {
            let reply = match reply {
                FinderReply::StreamAdmission(finder, mut admit, mut session) => {
                    // A finder that streams answers the session; one that
                    // doesn't answers the ordinary admission.
                    let answer = match session.try_recv() {
                        Ok(Some(s)) => Ok(FinderReply::Session(s)),
                        Ok(None) => Err(true),
                        Err(closed) => match admit.try_recv() {
                            Ok(Some(done)) => Ok(FinderReply::Completion(done)),
                            Ok(None) => Err(true),
                            Err(TryRecvError::Closed) if closed == TryRecvError::Closed => {
                                Err(false)
                            }
                            Err(_) => {
                                waiting.push(FinderReply::StreamAdmission(finder, admit, session));
                                continue;
                            }
                        },
                    };
                    match answer {
                        Ok(reply) => {
                            if !request.accepted {
                                self.entries.get_mut(&key).expect("present").attempts += 1;
                                request.accepted = true;
                            }
                            if request.coordinated
                                && let Some(a) = &mut self.admission
                            {
                                a.clear_hold(finder);
                            }
                            reply
                        }
                        Err(refused) => {
                            request.refused |= refused;
                            said_no.push(finder);
                            continue;
                        }
                    }
                }
                other => other,
            };
            match reply {
                FinderReply::Session(mut session) => {
                    self.drain_batches(&mut session, &mut peers);
                    let end = match session.terminal.try_recv() {
                        Ok(end) => end,
                        Err(TryRecvError::Empty) => {
                            waiting.push(FinderReply::Session(session));
                            continue;
                        }
                        // Never success: the finder went without saying.
                        Err(TryRecvError::Closed) => Terminal::SourceFailed,
                    };
                    // The finder closed its batches before the terminal, so
                    // whatever it queued is there now.
                    self.drain_batches(&mut session, &mut peers);
                    self.stats.stream_terminals[end as usize].fetch_add(1, Ordering::Relaxed);
                    if end != Terminal::SourceFailed {
                        request.answered = true;
                    }
                }
                FinderReply::Completion(mut rx) => match rx.try_recv() {
                    Ok(found) => {
                        request.answered = true;
                        peers.extend(found);
                    }
                    Err(TryRecvError::Empty) => waiting.push(FinderReply::Completion(rx)),
                    Err(TryRecvError::Closed) => {}
                },
                FinderReply::Admission(..) | FinderReply::StreamAdmission(..) => {
                    unreachable!("answered above")
                }
            }
        }
        request.replies = waiting;
        let finished = request.replies.is_empty();
        // Several finders may report the same endpoint in one poll.
        let mut unique = HashSet::new();
        peers.retain(|p| unique.insert(lodestar_network_policy::normalize(*p)));
        if !peers.is_empty() {
            request.batched = true;
        }
        if finished && !request.accepted {
            self.stats.lookup_unaccepted.fetch_add(1, Ordering::Relaxed);
        }
        if request.coordinated {
            self.hold_finders(said_no.iter());
        }
        if finished && !request.accepted && request.coordinated {
            self.requeue_refused(key, request.refused, &[]);
            return;
        }
        if finished
            && request.refused
            && !request.accepted
            && untouched
            && self.refused_for_room(key)
        {
            return;
        }
        // Accepted and dropped before anything came (a pause, a shutdown):
        // cancelled, so the attempt isn't used.
        if finished && request.accepted && !request.answered && !request.batched && untouched {
            self.requeue_cancelled(key, request.coordinated);
            return;
        }
        let accepted = request.accepted;
        self.requests.insert(key, request);
        let before = self.entries[&key].peers.len();
        let capped = self.add_peers(key, &peers);
        // The first-batch clock starts only on peers the entry kept.
        let e = &self.entries[&key];
        if e.peers.len() > before && !e.fetch_started && !self.first_batch.contains_key(&key) {
            self.first_batch.insert(key, Instant::now());
        }
        self.stats
            .stream_peers_capped
            .fetch_add(capped as u64, Ordering::Relaxed);
        // Every finder is done: the logical lookup ends, once. (If the
        // request is gone already, its lookup ended with it.)
        if finished && self.requests.remove(&key).is_some() {
            self.lookup_over(&key, accepted);
            self.stream_ended(key);
        }
    }

    /// Reads a session's queued batches: at most two, so bounded.
    fn drain_batches(&self, session: &mut LookupSession, peers: &mut Vec<SocketAddr>) {
        while let Ok(batch) = session.batches.try_recv() {
            self.stats.stream_batches.fetch_add(1, Ordering::Relaxed);
            peers.extend(batch);
        }
    }

    /// Ends a key's streaming lookup at its deadline (CR-1a-S): every
    /// finder is cancelled, and a key with no peer left to try backs off.
    fn stream_deadline(&mut self, key: InfoHash) {
        self.requests.remove(&key);
        self.lookup_ended(&key);
        self.stream_ended(key);
    }

    /// A stream's lookup has ended (its slot already given back). A key
    /// still waiting on it is ready if it has a peer left to try (one that
    /// waited out a reservation, X-fetch-meta-reserve), and backs off
    /// otherwise.
    fn stream_ended(&mut self, key: InfoHash) {
        let e = &self.entries[&key];
        if e.state != State::Lookup {
            return;
        }
        if e.has_untried() {
            self.make_ready(key);
        } else {
            self.back_off(key);
        }
    }

    /// Every accepting finder dropped the request unanswered: give the
    /// attempt back and queue the key for the next lookup slot, with no
    /// back-off. A paused pool holds it until it resumes.
    fn requeue_cancelled(&mut self, key: InfoHash, coordinated: bool) {
        self.lookup_ended(&key);
        let e = self.entries.get_mut(&key).expect("present");
        e.attempts = e.attempts.saturating_sub(1);
        // It was accepted, so its retry isn't a retry of unaccepted work.
        e.lookup_requested = false;
        if coordinated && !e.is_wanted() {
            self.wait(key, WaitKind::Requeue, true);
            return;
        }
        e.state = State::LookupQueued;
        self.waiting += 1;
        if e.is_wanted() {
            self.wanted_backlog.push_front(key);
        } else if e.interest {
            self.lookup_backlog.push_front(key);
        } else {
            self.lookup_backlog.push_back(key);
        }
    }

    /// Coordinated admission: no finder accepted the permitted request.
    /// No attempt was used and none is charged as back-off; the key goes
    /// back to the front of its queue. Finders that said no rested when
    /// that was seen ([`admission::REFUSAL_HOLD`]), so the permits they gave
    /// back don't come straight back to them; `silent` ones, which never
    /// answered, rest now. `refused` says whether any finder refused, so
    /// the refusal counts as refused rather than unacknowledged.
    fn requeue_refused(&mut self, key: InfoHash, refused: bool, silent: &[usize]) {
        self.lookup_ended(&key);
        let reason = usize::from(!refused);
        self.stats.admission_refusals[reason].fetch_add(1, Ordering::Relaxed);
        self.hold_finders(silent.iter());
        let e = self.entries.get_mut(&key).expect("present");
        if e.is_wanted() {
            // A wanted key never queues in admission: it waits apart.
            e.state = State::LookupQueued;
            self.waiting += 1;
            self.wanted_backlog.push_front(key);
            return;
        }
        self.wait(key, WaitKind::Requeue, true);
    }

    /// Without coordinated admission: every finder was full. A crawl key
    /// backs off, as any without peers (`false`). A wanted key would ask
    /// again among thousands of them and hardly ever meet a free slot, so
    /// it goes back to the front of its queue, and the next slot to free is
    /// asked for on its behalf (`true`; [`Pool::serve_wanted_floor`]).
    fn refused_for_room(&mut self, key: InfoHash) -> bool {
        let until = Instant::now() + self.cfg.lookup_wait;
        let e = self.entries.get_mut(&key).expect("present");
        if !e.is_wanted() {
            self.crawl_refused = Some(until);
            return false;
        }
        e.state = State::LookupQueued;
        e.generation = next_generation(&mut self.generations);
        let generation = e.generation;
        self.waiting += 1;
        self.wanted_backlog.push_front(key);
        self.lookup_over(&key, false);
        self.wanted_refused = Some(until);
        // Only wakes the pool: a waiting key has no timer of its own.
        self.schedule(until, key, generation);
        true
    }

    /// Whether wanted keys wait for a slot to free
    /// ([`Pool::wanted_refused`]).
    fn wanted_waits_for_room(&self) -> bool {
        self.wanted_refused.is_some_and(|t| Instant::now() < t)
    }

    /// Rests each finder for [`admission::REFUSAL_HOLD`]; a permit kept
    /// back from one goes back now.
    fn hold_finders<'a>(&mut self, finders: impl Iterator<Item = &'a usize>) {
        let Some(a) = &mut self.admission else {
            return;
        };
        let until = Instant::now() + admission::REFUSAL_HOLD;
        for &finder in finders {
            let unused = a.hold(finder, until);
            self.stats.admission_permit_returns[2].fetch_add(unused, Ordering::Relaxed);
            self.stats.admission_holds.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn schedule(&mut self, at: Instant, key: InfoHash, generation: u64) {
        self.timer_seq += 1;
        self.timers
            .push(Reverse((at, self.timer_seq, key, generation)));
    }

    fn on_timers(&mut self) {
        let now = Instant::now();
        while let Some(Reverse((at, _, key, generation))) = self.timers.peek().copied() {
            if at > now {
                break;
            }
            self.timers.pop();
            let Some(e) = self.entries.get_mut(&key) else {
                continue;
            };
            if e.generation != generation {
                // A stream's deadline outlives its entry's state changes.
                if self
                    .requests
                    .get(&key)
                    .is_some_and(|r| r.streaming && r.generation == generation)
                {
                    self.stream_deadline(key);
                }
                continue;
            }
            match e.state {
                State::Lookup => {
                    // No peers turned up in time.
                    let request = self.requests.remove(&key);
                    if request.as_ref().is_some_and(|r| !r.accepted) {
                        self.stats.lookup_unaccepted.fetch_add(1, Ordering::Relaxed);
                    }
                    // A permitted request no finder ever acknowledged is an
                    // unacknowledged one, as if its admission had closed: no
                    // back-off, and the silent finders rest. The key waits
                    // for a permit, which only returns once the finder has
                    // dealt with the request.
                    if let Some(r) = request.filter(|r| r.coordinated && !r.accepted) {
                        let silent: Vec<usize> = r
                            .replies
                            .iter()
                            .filter_map(|reply| match reply {
                                FinderReply::Admission(finder, _)
                                | FinderReply::StreamAdmission(finder, ..) => Some(*finder),
                                FinderReply::Completion(_) | FinderReply::Session(_) => None,
                            })
                            .collect();
                        self.requeue_refused(key, r.refused, &silent);
                        continue;
                    }
                    self.lookup_ended(&key);
                    let e = self.entries.get_mut(&key).expect("present");
                    e.state = State::Backoff;
                    self.back_off(key);
                }
                // A key that backed off after waiting out a reservation
                // still has its peer to try; otherwise it's due a lookup.
                State::Backoff if e.has_untried() => self.make_ready(key),
                State::Backoff => self.request_peers(key, WaitKind::Retry),
                State::Ready | State::Fetching | State::LookupQueued => {}
            }
        }
    }

    /// A key with no peer left that this install may dial: a stream keeps
    /// its lookup (its next batch or its end brings the key back), and any
    /// other key backs off for its next lookup, as after a failure.
    fn out_of_peers(&mut self, key: InfoHash) {
        if self.requests.get(&key).is_some_and(|r| r.streaming) {
            let e = self.entries.get_mut(&key).expect("present");
            e.state = State::Lookup;
            e.generation = next_generation(&mut self.generations);
        } else {
            self.back_off(key);
        }
    }

    /// Schedules the next lookup, or gives up if there won't be one. A
    /// key out of attempts that waits for a place at an address is kept
    /// while a line it waits in still moves, and asked again after the
    /// same wait.
    fn back_off(&mut self, key: InfoHash) {
        let e = self.entries.get_mut(&key).expect("present");
        if e.attempts >= attempts_for(&self.cfg, e) && !self.vouched.waits.still_moving(&key) {
            let loss = e.last_failure.map_or(Loss::NoPeers, Loss::from);
            self.lose(key, loss);
            return;
        }
        self.rest(key);
    }

    /// Puts a key in back-off until its next lookup is due.
    fn rest(&mut self, key: InfoHash) {
        let base = self.cfg.retry_backoff;
        let e = self.entries.get_mut(&key).expect("present");
        e.state = State::Backoff;
        e.generation = next_generation(&mut self.generations);
        let generation = e.generation;
        let delay = base
            .max(Duration::from_millis(1))
            .saturating_mul(4u32.saturating_pow(u32::from(e.attempts.saturating_sub(1))));
        self.schedule(Instant::now() + delay, key, generation);
    }

    /// Starts fetches while sockets are free, again for as long as a
    /// round frees a place that a waiting peer takes.
    fn dispatch(&mut self) {
        loop {
            self.promote_freed();
            self.dispatch_round();
            if self.vouched.freed.is_empty() && self.vouched.freed_networks.is_empty() {
                break;
            }
        }
    }

    /// Nothing may be started: paused, or the gate was shut at this turn's
    /// dispatch.
    fn held_back(&self) -> bool {
        self.cfg.paused || self.shut
    }

    /// Lends a connection to each one waiting that may have it, before the
    /// pool's own next dial: the first freed is theirs, up to half of them
    /// all. One whose address is at its cap stays in line and holds up
    /// nobody else.
    fn lend(&mut self) {
        let most = (self.cfg.max_sockets / 2).max(1);
        let mut at = 0;
        while let Some(w) = self.dials.get(at) {
            let ip = w.ip;
            let cap = cap_for(self.cfg.ip_cap.0.as_ref(), self.cfg.per_ip, ip);
            let gone = w.reply.is_closed();
            if !gone && cap > 0 {
                let at_cap = self.per_ip.get(&ip).copied().unwrap_or(0) >= cap;
                w.at_cap.store(at_cap, Ordering::Relaxed);
                let free = self.lent < most && self.tasks.len() + self.lent < self.cfg.max_sockets;
                if at_cap || !free {
                    at += 1;
                    continue;
                }
            }
            let Some(Borrower { reply, .. }) = self.dials.remove(at) else {
                break;
            };
            if gone {
                continue;
            }
            if cap == 0 {
                let _ = reply.send(Dial::Never);
                continue;
            }
            *self.per_ip.entry(ip).or_insert(0) += 1;
            self.lent += 1;
            let network = net_of(ip).network();
            // Unsent, the slot drops here and comes back like any other.
            let _ = reply.send(Dial::Slot(DialSlot {
                ip,
                fetcher: self.fetcher.clone(),
                reservation: Reservation::for_retry(self.budget.clone(), Some(network), false),
                back: self.back.clone(),
            }));
        }
    }

    /// A lent connection to `ip` ended.
    fn returned(&mut self, ip: IpAddr) {
        self.lent = self.lent.saturating_sub(1);
        self.crawls_turn = self.cfg.max_sockets == 1;
        self.hung_up(ip);
    }

    /// One connection fewer to `ip`.
    fn hung_up(&mut self, ip: IpAddr) {
        if let Some(n) = self.per_ip.get_mut(&ip) {
            *n -= 1;
            if *n == 0 {
                self.per_ip.remove(&ip);
            }
        }
    }

    /// Counts a pause or a resume in [`PoolHandle::pauses`], if there was
    /// one since it was `held_back`: a gate that shuts is one too.
    fn count_pause(&self, held_back: bool) {
        if held_back != self.held_back() {
            self.stats.pauses.fetch_add(1, Ordering::Release);
        }
    }

    fn dispatch_round(&mut self) {
        let was = self.held_back();
        self.shut = !self.cfg.gate.open();
        self.count_pause(was);
        if self.held_back() {
            // Nobody waits through a pause.
            self.dials.clear();
            return;
        }
        // With one socket for both, they take turns while both want it.
        let crawl_first = std::mem::take(&mut self.crawls_turn);
        if !crawl_first {
            self.lend();
        }
        // Wanted keys below their floor first: under coordinated admission
        // the crawl's waiters would otherwise take every free slot before
        // the backlog's drain reaches them.
        self.serve_wanted_floor();
        if self.admission.is_some() {
            self.drain_admission();
        }
        // Under coordinated admission this still serves keys that don't
        // take permits: private ones, and all of them once no finder is
        // open.
        self.drain_lookup_backlog();
        // A result still waiting for a channel slot means the consumer is
        // behind: start nothing more (the backpressure from a slow writer).
        if !self.outbox.is_empty() {
            if crawl_first {
                self.lend();
            }
            return;
        }
        self.settle();
        let mut full = false;
        let mut deferred = Vec::new();
        while self.tasks.len() + self.lent < self.cfg.max_sockets {
            // The budget is checked before each start: a fetch reserves
            // only at its handshake, so this can't foresee its bytes, but a
            // full budget or a reservation waiting stops more starting.
            if !self.budget.has_room() {
                // Counted only when a key may be waiting for a socket.
                full = !self.interest.is_empty() || !self.rotation.is_empty();
                break;
            }
            let Some(key) = self.next_ready() else {
                break;
            };
            let (per_ip, policy) = (self.cfg.per_ip, self.cfg.ip_cap.0.as_ref());
            let e = self.entries.get_mut(&key).expect("validated");
            let pick = (e.tried..e.peers.len()).find(|&i| {
                let ip = e.peers[i].ip();
                self.per_ip.get(&ip).copied().unwrap_or(0) < cap_for(policy, per_ip, ip)
            });
            let Some(i) = pick else {
                // Peers the policy no longer lets this install dial (it
                // changed since they were added) are dropped, so the key
                // isn't put off for ever (WK-10e).
                let tried = e.tried;
                let mut at = 0;
                // Only when a peer is about to go: the addresses before.
                let counted = self.limit_addresses
                    && !e.private
                    && e.peers[tried..]
                        .iter()
                        .any(|p| cap_for(policy, per_ip, p.ip()) == 0);
                let before = if counted {
                    e.counted().to_vec()
                } else {
                    Vec::new()
                };
                let had = e.peers.len();
                e.peers.retain(|p| {
                    let keep = at < tried || cap_for(policy, per_ip, p.ip()) > 0;
                    at += 1;
                    keep
                });
                self.held_peers -= (had - e.peers.len()) as u64;
                if counted {
                    // The addresses it has no peer at any more.
                    self.vouched.give_back_dropped(&before, e.counted());
                }
                if e.has_untried() {
                    // Every untried peer's IP is busy; try again next round.
                    deferred.push(key);
                } else {
                    self.out_of_peers(key);
                }
                continue;
            };
            e.peers.swap(e.tried, i);
            let peer = e.peers[e.tried];
            e.tried += 1;
            e.state = State::Fetching;
            e.fetch_started = true;
            e.generation = next_generation(&mut self.generations);
            let generation = e.generation;
            if let Some(at) = self.first_batch.remove(&key) {
                let ms = Instant::now().duration_since(at).as_millis();
                self.stats
                    .stream_first_fetch_millis
                    .fetch_add(u64::try_from(ms).unwrap_or(u64::MAX), Ordering::Relaxed);
                self.stats
                    .stream_first_fetches
                    .fetch_add(1, Ordering::Relaxed);
            }
            *self.per_ip.entry(peer.ip()).or_insert(0) += 1;
            let network = net_of(peer.ip()).network();
            let credit = self
                .entries
                .get_mut(&key)
                .is_some_and(|e| std::mem::take(&mut e.credit));
            let reservation = Reservation::for_retry(self.budget.clone(), Some(network), credit);
            let fetch = self.fetcher.fetch_reserving(peer, key, reservation.clone());
            let handle = self.tasks.spawn(async move {
                let result = fetch.await;
                // Held from the moment it finishes, joined or not; on any
                // other ending the reservation is released as it drops.
                if let Ok(fetched) = &result {
                    reservation.settle(weigh(fetched));
                }
                let waited_out = result.is_err() && reservation.waited_out();
                let late = !waited_out
                    && matches!(result, Err(FailureKind::TimedOut))
                    && reservation.late();
                (result, waited_out, late)
            });
            self.task_keys.insert(handle.id(), (key, peer, generation));
        }
        if crawl_first {
            self.lend();
        }
        if full && !self.full {
            self.stats.held_full.fetch_add(1, Ordering::Relaxed);
        }
        self.full = full;
        for key in deferred {
            // Still `Ready`; back into the queue it came from.
            let e = &self.entries[&key];
            if e.interest {
                self.interest.push_back(key);
            } else {
                let source = e.source;
                let q = self.source(source);
                q.ready.push_back(key);
                if !q.in_rotation {
                    q.in_rotation = true;
                    self.rotation.push_back(source);
                }
            }
        }
    }

    fn drain_lookup_backlog(&mut self) {
        self.age_t1_backlog(Instant::now());
        // Once a wanted key finds no permits, no other tries this drain.
        let mut starved = false;
        while self.lookups < self.cfg.max_lookups {
            // A wanted key below its floor goes first; otherwise the
            // crawl's backlog, then a wanted key borrowing up to its
            // ceiling while no crawl key waits.
            let floor =
                self.wanted_out.len() < wanted_floor(&self.cfg) && !self.wanted_waits_for_room();
            let key = if !starved
                && floor
                && let Some(k) = self.next_wanted()
            {
                starved = self.try_wanted(k);
                continue;
            } else if let Some(k) = self.next_backlogged() {
                k
            } else if !starved
                && self.wanted_may_look_up()
                && let Some(k) = self.next_wanted()
            {
                starved = self.try_wanted(k);
                continue;
            } else {
                break;
            };
            if self
                .entries
                .get(&key)
                .is_some_and(|e| e.state == State::LookupQueued)
            {
                self.request_peers(key, WaitKind::Retry);
            }
        }
    }

    /// Starts wanted keys' lookups while they're below their floor and a
    /// slot is free ([`wanted_floor`]), ahead of every other queue.
    fn serve_wanted_floor(&mut self) {
        while !self.cfg.paused
            && self.lookups < self.cfg.max_lookups
            && self.wanted_out.len() < wanted_floor(&self.cfg)
            && !self.wanted_waits_for_room()
        {
            let Some(key) = self.next_wanted() else {
                break;
            };
            if self.try_wanted(key) {
                break;
            }
        }
    }

    /// Starts wanted `key`'s lookup, or parks it; whether it found no
    /// permits (coordinated admission), so the caller tries no other.
    fn try_wanted(&mut self, key: InfoHash) -> bool {
        self.wanted_starved = false;
        self.request_peers(key, WaitKind::Retry);
        self.wanted_starved
    }

    /// The next live wanted key waiting for a lookup.
    fn next_wanted(&mut self) -> Option<InfoHash> {
        while let Some(key) = self.wanted_backlog.pop_front() {
            if self
                .entries
                .get(&key)
                .is_some_and(|e| e.state == State::LookupQueued)
            {
                return Some(key);
            }
        }
        // None left to wait for permits.
        self.wanted_starved = false;
        None
    }

    /// Whether a wanted key ([`WANTED`]) may take a free lookup slot now:
    /// below its floor ([`wanted_floor`]) always; below its ceiling
    /// ([`wanted_ceiling`]) only while no crawl key waits for one. A
    /// crawl key always takes a free slot first otherwise, and a wanted
    /// lookup lasts at most `lookup_wait`, so none is ever taken back.
    fn wanted_may_look_up(&mut self) -> bool {
        if self.held_back() || self.lookups >= self.cfg.max_lookups || self.wanted_waits_for_room()
        {
            return false;
        }
        let out = self.wanted_out.len();
        if out < wanted_floor(&self.cfg) {
            return true;
        }
        out < wanted_ceiling(&self.cfg) && !self.crawl_waits()
    }

    /// Whether a crawl key (not [`WANTED`]) waits for a lookup: in the
    /// backlog, its T1, or coordinated admission's queues, or lately
    /// refused by a full finder ([`Pool::crawl_refused`]). Stale heads
    /// are dropped on the way, as [`next_backlogged`](Self::next_backlogged)
    /// would.
    fn crawl_waits(&mut self) -> bool {
        if self.crawl_refused.is_some_and(|t| Instant::now() < t) {
            return true;
        }
        let entries = &self.entries;
        let live = |k: &InfoHash| {
            entries
                .get(k)
                .is_some_and(|e| e.state == State::LookupQueued)
        };
        while self.lookup_backlog.front().is_some_and(|k| !live(k)) {
            self.lookup_backlog.pop_front();
        }
        while self.t1_backlog.back().is_some_and(|(k, _)| !live(k)) {
            self.t1_backlog.pop_back();
        }
        if !self.lookup_backlog.is_empty() || !self.t1_backlog.is_empty() {
            return true;
        }
        let entries = &self.entries;
        self.admission
            .as_mut()
            .is_some_and(|a| a.has_live_waiter(|w| is_waiting(entries, w)))
    }

    /// A lookup for `key` ended, however: the slot is free again.
    fn lookup_ended(&mut self, key: &InfoHash) {
        self.lookup_over(key, true);
    }

    /// The same, saying whether a finder had `accepted` it: one that none
    /// took frees only the pool's own slot.
    fn lookup_over(&mut self, key: &InfoHash, accepted: bool) {
        self.lookups -= 1;
        if accepted {
            self.wanted_refused = None;
        }
        if self.wanted_out.remove(key) {
            self.stats
                .wanted_lookups
                .store(self.wanted_out.len() as u64, Ordering::Relaxed);
        }
    }

    /// CR-HINT-FIRST: queues `key` in the backlog's T1. When T1 holds
    /// [`T1_WAITING`] live keys, the oldest leaves it for the back of the
    /// backlog, keeping its one place.
    fn push_t1_backlog(&mut self, key: InfoHash) {
        let entries = &self.entries;
        let live = |k: &InfoHash| {
            entries
                .get(k)
                .is_some_and(|e| e.state == State::LookupQueued && e.hint)
        };
        while self.t1_backlog.front().is_some_and(|(k, _)| !live(k)) {
            self.t1_backlog.pop_front();
        }
        if self.t1_backlog.len() >= T1_WAITING {
            self.t1_backlog.retain(|(k, _)| live(k));
        }
        if self.t1_backlog.len() >= T1_WAITING {
            let (oldest, _) = self.t1_backlog.pop_front().expect("full");
            self.entries.get_mut(&oldest).expect("live").hint = false;
            self.lookup_backlog.push_back(oldest);
            self.stats.hint_t1_left[0].fetch_add(1, Ordering::Relaxed);
        }
        self.t1_backlog.push_back((key, Instant::now()));
        self.stats.hint_t1_waits.fetch_add(1, Ordering::Relaxed);
    }

    /// The next key the backlog serves: an interest key at its head first,
    /// then CR-HINT-FIRST's T1, newest first, never more than [`T1_BURST`]
    /// in a row while the backlog waits, then the backlog.
    fn next_backlogged(&mut self) -> Option<InfoHash> {
        let entries = &self.entries;
        let t1_live = |k: &InfoHash| {
            entries
                .get(k)
                .is_some_and(|e| e.state == State::LookupQueued && e.hint)
        };
        while self.t1_backlog.back().is_some_and(|(k, _)| !t1_live(k)) {
            self.t1_backlog.pop_back();
        }
        let interest_first = self.lookup_backlog.front().is_some_and(|k| {
            entries
                .get(k)
                .is_some_and(|e| e.interest && e.state == State::LookupQueued)
        });
        let backlog = !self.lookup_backlog.is_empty();
        if !interest_first && !self.t1_backlog.is_empty() && (!backlog || self.t1_burst < T1_BURST)
        {
            self.t1_burst = if backlog { self.t1_burst + 1 } else { 0 };
            return self.t1_backlog.pop_back().map(|(k, _)| k);
        }
        self.t1_burst = 0;
        self.lookup_backlog.pop_front()
    }

    /// CR-HINT-FIRST: T1 keys queued [`T1_MAX_WAIT`] ago or more go to the
    /// back of the backlog, oldest first.
    fn age_t1_backlog(&mut self, now: Instant) {
        while let Some(&(key, since)) = self.t1_backlog.front() {
            if now.duration_since(since) < T1_MAX_WAIT {
                break;
            }
            self.t1_backlog.pop_front();
            if let Some(e) = self
                .entries
                .get_mut(&key)
                .filter(|e| e.state == State::LookupQueued && e.hint)
            {
                e.hint = false;
                self.lookup_backlog.push_back(key);
                self.stats.hint_t1_left[1].fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn is_ready(&self, key: &InfoHash) -> bool {
        self.entries
            .get(key)
            .is_some_and(|e| e.state == State::Ready)
    }

    /// Interest first, then deficit round robin over the sources.
    fn next_ready(&mut self) -> Option<InfoHash> {
        while let Some(key) = self.interest.pop_front() {
            if self.is_ready(&key) {
                return Some(key);
            }
        }
        while let Some(&source) = self.rotation.front() {
            let q = self.sources.get_mut(&source).expect("rotating");
            if q.deficit == 0 {
                q.deficit = q.weight;
            }
            let key = loop {
                match q.ready.pop_front() {
                    Some(k)
                        if self
                            .entries
                            .get(&k)
                            .is_some_and(|e| e.state == State::Ready) =>
                    {
                        break Some(k);
                    }
                    Some(_) => continue,
                    None => break None,
                }
            };
            match key {
                Some(k) => {
                    q.deficit -= 1;
                    if q.deficit == 0 {
                        self.rotation.rotate_left(1);
                    }
                    return Some(k);
                }
                None => {
                    q.deficit = 0;
                    q.in_rotation = false;
                    self.rotation.pop_front();
                }
            }
        }
        None
    }

    fn on_result(
        &mut self,
        key: InfoHash,
        peer: SocketAddr,
        generation: u64,
        result: Result<Fetched, FailureKind>,
        waited_out: bool,
        late: bool,
    ) {
        self.hung_up(peer.ip());
        let weight = result.as_ref().map_or(0, weigh);
        // Abandoned: its key was purged, or lost and found again since (the
        // entry there now is another's, with its own peers and places).
        // Its bytes go with it.
        let Some(e) = self
            .entries
            .get_mut(&key)
            .filter(|e| e.state == State::Fetching && e.generation == generation)
        else {
            self.budget.release_held(weight);
            return;
        };
        // The deadline ran out while it waited for room in the budget: not
        // the peer's failure, up to `RESERVE_WAITS_FREE` times for
        // a key. The next one is charged as the timeout it is, so a key
        // can't cycle for ever on waits alone.
        let waited_out = waited_out && {
            self.stats.reserve_timeouts.fetch_add(1, Ordering::Relaxed);
            e.reserve_waits += 1;
            if e.reserve_waits >= RESERVE_WAITS_FREE {
                e.reserve_waits = 0;
                false
            } else {
                true
            }
        };
        // Its room came so late the peer had too little time, and the peer
        // never fell behind: not its failure either, up to
        // `LATE_WAITS_FREE` times for a key, apart from the waits above.
        // The retry's growth goes ahead of growths without credit.
        let late = late && {
            if e.late_waits < LATE_WAITS_FREE {
                e.late_waits += 1;
                e.credit = true;
                self.stats.late_waits.fetch_add(1, Ordering::Relaxed);
                true
            } else {
                false
            }
        };
        if waited_out || late {
            // The peer goes last among its untried peers, so the others go
            // first, and no attempt is used.
            let others = e.has_untried();
            if let Some(i) = e.peers[..e.tried].iter().position(|p| *p == peer) {
                e.peers.remove(i);
                e.peers.push(peer);
                e.tried -= 1;
            }
            if others {
                self.make_ready(key);
            } else if self.requests.get(&key).is_some_and(|r| r.streaming) {
                // CR-1a-S, as after a failure: the stream keeps its lookup
                // slot; its next batch or its end brings the key back, the
                // peer still untried.
                e.state = State::Lookup;
                e.generation = next_generation(&mut self.generations);
            } else {
                // A timer only, no lookup and no loss: the key waits
                // `retry_backoff`, then redials the same peer.
                e.state = State::Backoff;
                e.generation = next_generation(&mut self.generations);
                let generation = e.generation;
                let at = Instant::now() + self.cfg.retry_backoff.max(Duration::from_millis(1));
                self.schedule(at, key, generation);
            }
            return;
        }
        match result {
            Ok(fetched) => {
                let e = self.entries.remove(&key).expect("present");
                self.unvouch(&key, &e);
                // A verified result cancels every finder still streaming.
                if self.requests.remove(&key).is_some() {
                    self.lookup_ended(&key);
                }
                self.first_batch.remove(&key);
                self.stats.fetched.fetch_add(1, Ordering::Relaxed);
                self.funnel.record(e.cohort, e.source, Stage::Fetched, None);
                self.remember(key);
                let interest = e.interest;
                let out = FetchedKey {
                    key,
                    fetched,
                    source: e.source,
                    sources: e.sources,
                    cohort: e.cohort,
                    strategy: e.strategy,
                    discovered_at: e.discovered_at,
                    private_source: e.private,
                };
                // Sent at the loop's next flush; until it's sent, no
                // fetch starts (the backpressure from a slow writer).
                self.outbox.push_back(Waiting {
                    out,
                    weight,
                    interest,
                });
            }
            Err(kind) => {
                self.stats.failures[failure_index(kind)].fetch_add(1, Ordering::Relaxed);
                e.last_failure = Some(kind);
                // The fetch is over, and the peer it tried holds no place
                // from here.
                if self.limit_addresses && !e.private {
                    let from = e.tried.saturating_sub(1);
                    self.vouched
                        .give_back_dropped(&e.peers[from..], &e.peers[e.tried..]);
                }
                e.state = State::Backoff;
                // One peer's word on the size is that peer's failure: the
                // key goes on to its other peers. It is the torrent's once
                // peers in enough networks agree, or when the key runs out
                // of peers and attempts with this as its last failure.
                let oversize = kind == FailureKind::Oversize
                    && e.oversize_said_by(net_of(peer.ip()).network());
                if oversize {
                    self.lose(key, Loss::Oversize);
                } else if e.has_untried() {
                    self.make_ready(key);
                } else if self.requests.get(&key).is_some_and(|r| r.streaming) {
                    // CR-1a-S: the lookup still runs; wait for its next
                    // batch or its end, with no second lookup.
                    e.state = State::Lookup;
                    e.generation = next_generation(&mut self.generations);
                } else {
                    self.back_off(key);
                }
            }
        }
    }

    fn remember(&mut self, key: InfoHash) {
        if self.cfg.recent == 0 {
            return;
        }
        if self.recent_order.len() >= self.cfg.recent
            && let Some(old) = self.recent_order.pop_front()
        {
            self.recent.remove(&old);
        }
        self.recent.insert(key);
        self.recent_order.push_back(key);
    }

    /// Drops the oldest key that's still looking for peers and isn't wanted
    /// by a user. Keys with peers are the likeliest to succeed, so they stay.
    /// Under coordinated admission a key whose lookup holds a permit stays
    /// too: evicting granted work would cancel lookups just after
    /// admission. With the fresh band the oldest waiter is the last one
    /// granted, not the next (X-latency-searchable), which is why it goes.
    fn evict_one(&mut self) -> bool {
        for _ in 0..64.min(self.admitted.len()) {
            let Some(key) = self.admitted.pop_front() else {
                break;
            };
            let permitted = self.requests.get(&key).is_some_and(|r| r.coordinated);
            match self.entries.get(&key) {
                None => continue,
                Some(e)
                    if matches!(e.state, State::Ready | State::Fetching)
                        || e.interest
                        || permitted =>
                {
                    self.admitted.push_back(key);
                }
                Some(_) => {
                    self.lose(key, Loss::Evicted);
                    return true;
                }
            }
        }
        false
    }

    /// See [`PoolHandle::drop_source`].
    fn drop_source(&mut self, source: SourceId) -> usize {
        let bit = 1u64 << source.get();
        let mut only = Vec::new();
        let mut unparked = Vec::new();
        for (key, e) in &mut self.entries {
            if e.sources & bit == 0 && e.source != source {
                continue;
            }
            let rest = e.sources & !bit;
            if rest == 0 {
                only.push(*key);
                continue;
            }
            e.sources = rest;
            // Whether it's public was the AND of every finder's sightings,
            // the dropped one's included: which of the rest were private
            // isn't known, so it's private from here (SRC-14b). A live
            // public sighting makes it public again.
            if !e.private && self.limit_addresses {
                self.vouched.give_back(e.counted());
                // The peers it waited with are its own now.
                let waited = self.vouched.waits.forget(key);
                if !waited.is_empty() {
                    unparked.push((*key, waited));
                }
            }
            e.private = true;
            if e.source == source {
                // The lowest remaining finder; its bit is under 64.
                e.source = SourceId::new(rest.trailing_zeros() as u8).expect("bit under 64");
            }
        }
        for (key, peers) in unparked {
            self.add_peers(key, &peers);
        }
        for key in &only {
            self.lose(*key, Loss::Evicted);
        }
        // Results waiting for an output slot are still the pool's: the
        // same rule applies to them, as to the fetch they came from.
        let mut dropped = HashSet::new();
        let mut kept = VecDeque::with_capacity(self.outbox.len());
        for mut w in std::mem::take(&mut self.outbox) {
            let out = &mut w.out;
            if out.sources & bit == 0 && out.source != source {
                kept.push_back(w);
                continue;
            }
            let rest = out.sources & !bit;
            if rest == 0 {
                self.budget.release_held(w.weight);
                dropped.insert(out.key);
                // Found again by another source, it's new, not a duplicate.
                self.recent.remove(&out.key);
                self.stats.evicted_service[3].fetch_add(1, Ordering::Relaxed);
                let (key, cohort, source) = (out.key, out.cohort, out.source);
                self.lose_untracked(&key, cohort, source, Loss::Evicted, None);
                continue;
            }
            out.sources = rest;
            out.private_source = true;
            if out.source == source {
                out.source = SourceId::new(rest.trailing_zeros() as u8).expect("bit under 64");
            }
            kept.push_back(w);
        }
        self.outbox = kept;
        if !dropped.is_empty() {
            // Its place in the recent order goes too, or ageing it out
            // later would forget the key if it's fetched again.
            self.recent_order.retain(|k| !dropped.contains(k));
        }
        only.len() + dropped.len()
    }

    /// [`PoolHandle::withdraw`]: each key held and not being fetched
    /// leaves, as [`lose`](Self::lose) takes it out but with no loss
    /// counted or reported (its lease ended elsewhere, so there's nothing
    /// to report it under).
    fn withdraw(&mut self, keys: &[InfoHash], kept: &dyn Fn(&InfoHash) -> bool) -> Vec<InfoHash> {
        let mut gone = Vec::new();
        for key in keys {
            if !self
                .entries
                .get(key)
                .is_some_and(|e| e.state != State::Fetching)
                || kept(key)
            {
                continue;
            }
            let e = self.entries.remove(key).expect("present");
            self.unvouch(key, &e);
            if self.requests.remove(key).is_some() {
                self.lookup_ended(key);
            }
            self.first_batch.remove(key);
            if e.state == State::LookupQueued {
                self.waiting -= 1;
            }
            gone.push(*key);
        }
        self.stats
            .withdrawn
            .fetch_add(gone.len() as u64, Ordering::Relaxed);
        gone
    }

    /// Gives a removed entry's places back to the addresses its peers in
    /// use are at, ends its waits, and takes its peers off the count.
    /// Called wherever an entry leaves `entries`.
    fn unvouch(&mut self, key: &InfoHash, e: &Entry) {
        self.held_peers -= e.peers.len() as u64;
        if self.limit_addresses && !e.private {
            self.vouched.give_back(e.counted());
            self.vouched.waits.forget(key);
        }
    }

    /// The counts per address and per network, taken afresh from the
    /// entries.
    #[cfg(debug_assertions)]
    fn vouched_afresh(&self) -> (HashMap<Net, u32>, HashMap<Net, u32>) {
        let mut afresh = (HashMap::new(), HashMap::new());
        if self.limit_addresses {
            for e in self.entries.values().filter(|e| !e.private) {
                let (addresses, networks) = nets_of(e.counted());
                for n in addresses {
                    *afresh.0.entry(n).or_default() += 1;
                }
                for n in networks {
                    *afresh.1.entry(n).or_default() += 1;
                }
            }
        }
        afresh
    }

    fn lose(&mut self, key: InfoHash, loss: Loss) {
        let e = self.entries.remove(&key).expect("present");
        self.unvouch(&key, &e);
        if e.is_wanted() {
            self.stats.wanted_lost.fetch_add(1, Ordering::Relaxed);
        }
        if loss == Loss::Evicted {
            let stage = if e.fetch_started {
                3
            } else if e.had_peers {
                2
            } else if e.attempts > 0 {
                1
            } else {
                0
            };
            self.stats.evicted_service[stage].fetch_add(1, Ordering::Relaxed);
        }
        // Every lookup counted holds a request, so the request decides: a
        // stream that has already ended took its count with it, though the
        // key may still read `Lookup`.
        if self.requests.remove(&key).is_some() {
            self.lookup_ended(&key);
        }
        self.first_batch.remove(&key);
        if e.state == State::LookupQueued {
            self.waiting -= 1;
            if self.admission.is_some() && loss == Loss::Evicted {
                self.stats.admission_wait_cancelled[0].fetch_add(1, Ordering::Relaxed);
            }
        }
        // The last failure goes with the loss only when it's the cause: a
        // key evicted after a hash mismatch didn't fail verification.
        let cause = e.last_failure.filter(|&k| Loss::from(k) == loss);
        self.lose_untracked(&key, e.cohort, e.source, loss, cause);
    }

    fn lose_untracked(
        &mut self,
        key: &InfoHash,
        cohort: i64,
        source: SourceId,
        loss: Loss,
        cause: Option<FailureKind>,
    ) {
        self.stats.lost[loss as usize].fetch_add(1, Ordering::Relaxed);
        self.funnel.lost(key, cohort, source, loss, cause);
    }

    fn snapshot(&self) -> Vec<QueuedKey> {
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            (
                self.vouched.addresses.by_net.clone(),
                self.vouched.networks.by_net.clone()
            ),
            self.vouched_afresh(),
            "the counts per address and network follow the entries"
        );
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            self.held_peers,
            self.entries
                .values()
                .map(|e| e.peers.len() as u64)
                .sum::<u64>(),
            "the count of peers follows the entries"
        );
        #[cfg(debug_assertions)]
        self.vouched
            .waits
            .check(|key| self.entries.get(key).is_some_and(|e| !e.private));
        let mut out: Vec<QueuedKey> = self
            .entries
            .iter()
            .map(|(key, e)| QueuedKey {
                info_hash: *key,
                source: e.source,
                cohort: e.cohort,
                strategy: e.strategy,
                priority: u8::from(e.interest),
                // The attempt in progress doesn't count as used.
                attempts: if self.requests.get(key).is_some_and(|r| r.accepted) {
                    e.attempts.saturating_sub(1)
                } else {
                    e.attempts
                },
                private_source: e.private,
                held: None,
            })
            .collect();
        out.sort_by_key(queue_order);
        out
    }

    fn publish_stats(&mut self) {
        self.settle();
        let s = &self.stats;
        let (held, reserved) = self.budget.usage();
        s.held_bytes.store(held, Ordering::Relaxed);
        s.reserved_bytes.store(reserved, Ordering::Relaxed);
        let waiting = self.entries.len().saturating_sub(self.tasks.len());
        s.pending
            .store(self.entries.len() as u64, Ordering::Relaxed);
        s.pending_peers.store(self.held_peers, Ordering::Relaxed);
        s.active.store(self.tasks.len() as u64, Ordering::Relaxed);
        s.outside.store(self.lent as u64, Ordering::Relaxed);
        s.waiting.store(waiting as u64, Ordering::Relaxed);
        s.lookups.store(self.lookups as u64, Ordering::Relaxed);
        s.lookup_backlog
            .store(self.lookup_backlog.len() as u64, Ordering::Relaxed);
        let t1 = self.t1_backlog.len() + self.admission.as_ref().map_or(0, Admission::t1_len);
        s.hint_t1_waiting.store(t1 as u64, Ordering::Relaxed);
        let entries = &self.entries;
        if let Some(a) = &mut self.admission {
            s.admission_waiters
                .store(self.waiting as u64, Ordering::Relaxed);
            s.admission_permits_in_use
                .store(a.in_use() as u64, Ordering::Relaxed);
            let now = Instant::now();
            let oldest = a.oldest_wait(now, |w| is_waiting(entries, w));
            s.admission_oldest_wait_secs
                .store(oldest.as_secs(), Ordering::Relaxed);
            let evicted = s.admission_wait_cancelled[0].load(Ordering::Relaxed);
            if let Some((in_backlog, ago)) = self.backlog.observe(now, oldest, evicted) {
                // The timeline first, so the gauge never leads it.
                let ago = i64::try_from(ago.as_secs()).unwrap_or(i64::MAX);
                s.backlog_timeline
                    .record(unix_secs().saturating_sub(ago), in_backlog);
                s.admission_backlog
                    .store(u64::from(in_backlog), Ordering::Relaxed);
                if in_backlog {
                    s.admission_backlog_entered.fetch_add(1, Ordering::Relaxed);
                }
            }
            s.admission_backlog_secs
                .store(self.backlog.in_backlog_for().as_secs(), Ordering::Relaxed);
        }
    }
}

/// The wall clock in unix seconds, as discoveries are stamped: the backlog
/// timeline is read against them.
fn unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// The saved queue's order: interest first, then the oldest cohort.
fn queue_order(q: &QueuedKey) -> (Reverse<u8>, i64, [u8; 20]) {
    (Reverse(q.priority), q.cohort, q.info_hash.0)
}

/// A fetched result waiting for a slot in the output channel.
struct Waiting {
    out: FetchedKey,
    /// Its [`weigh`]t, held in the budget.
    weight: u64,
    /// A user asked for it; kept if it goes back to the queue.
    interest: bool,
}

impl Waiting {
    fn queued(&self) -> QueuedKey {
        queued(&self.out, self.interest)
    }
}

/// A fetched key not handed over, saved to be fetched again.
fn queued(k: &FetchedKey, interest: bool) -> QueuedKey {
    QueuedKey {
        info_hash: k.key,
        source: k.source,
        cohort: k.cohort,
        strategy: k.strategy,
        priority: u8::from(interest),
        attempts: 0,
        private_source: k.private_source,
        held: None,
    }
}

#[cfg(test)]
mod diagnostic_cost {
    use super::*;
    use std::mem::{align_of, size_of};

    // Exact entry field types at the prepared-fix base 5e1a53c0, before the two
    // diagnostic flags. Measure compiler padding on the target, not just payload.
    #[allow(dead_code)]
    struct PreviousEntry {
        source: SourceId,
        sources: u64,
        cohort: i64,
        strategy: u8,
        discovered_at: i64,
        private: bool,
        interest: bool,
        peers: Vec<SocketAddr>,
        tried: usize,
        attempts: u16,
        had_peers: bool,
        last_failure: Option<FailureKind>,
        // Not a diagnostic: the size rule's networks (X-fetch-room-fix),
        // one pointer a key. Here so the bound below still measures only
        // the diagnostics.
        oversize_from: Option<Box<(Net, Option<Net>)>>,
        state: State,
        generation: u32,
    }

    #[test]
    fn diagnostic_entry_storage_is_bounded() {
        let delta = size_of::<Entry>().saturating_sub(size_of::<PreviousEntry>());
        // Two inline bools may consume one alignment unit; no heap owner is new.
        assert!(delta <= align_of::<Entry>());
        println!(
            "entry_before={} entry_after={} added_at_200000={} pool_stats={} pool_counter_payload_added={}",
            size_of::<PreviousEntry>(),
            size_of::<Entry>(),
            delta * 200_000,
            size_of::<PoolStats>(),
            8 * size_of::<AtomicU64>()
        );
    }

    #[test]
    #[cfg(not(debug_assertions))]
    #[ignore = "isolated release microcheck; run after other validation stops"]
    fn diagnostic_atomic_cost_report() {
        use std::hint::black_box;
        const N: u64 = 1_000_000;
        let old = AtomicU64::new(0);
        let category = AtomicU64::new(0);
        let mut baseline = Vec::new();
        let mut diagnostic = Vec::new();
        for round in 0..9 {
            // Alternate order to reduce consistent warm-cache/order bias.
            for added in [round % 2 == 0, round % 2 != 0] {
                let start = std::time::Instant::now();
                for _ in 0..N {
                    black_box(&old).fetch_add(1, Ordering::Relaxed);
                    if added {
                        black_box(&category).fetch_add(1, Ordering::Relaxed);
                    }
                }
                let ns = start.elapsed().as_secs_f64() * 1e9 / N as f64;
                if added {
                    diagnostic.push(ns);
                } else {
                    baseline.push(ns);
                }
            }
        }
        assert_eq!(old.load(Ordering::Relaxed), 18 * N);
        assert_eq!(category.load(Ordering::Relaxed), 9 * N);
        baseline.sort_by(f64::total_cmp);
        diagnostic.sort_by(f64::total_cmp);
        println!(
            "atomic_ns_per_event baseline_median={:.2} classified_median={:.2} added_median={:.2} classified_range={:.2}..{:.2}",
            baseline[4],
            diagnostic[4],
            diagnostic[4] - baseline[4],
            diagnostic[0],
            diagnostic[8]
        );
        // Preselected conservative microcheck ceiling, not an application SLA.
        // Measures uncontended atomic overhead only; no network/throughput claim.
        assert!(diagnostic[4] - baseline[4] < 100.0);
    }
}

#[cfg(test)]
mod pause_cancel {
    use super::*;
    use crate::funnel::FunnelCounts;
    use crate::plugin::Found;

    struct NoFetch;

    impl Fetcher for NoFetch {
        fn fetch(
            &self,
            _: SocketAddr,
            _: InfoHash,
        ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
            Box::pin(async { Err(FailureKind::Refused) })
        }
    }

    /// Waits for `done`, polling, for at most 10 s.
    async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done().await {
            assert!(Instant::now() < deadline, "timed out waiting: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_finder_dropping_accepted_work_on_pause_costs_no_attempt_or_back_off() {
        let (disc, discoveries) = mpsc::channel(4);
        let (finder, mut requests) = mpsc::channel::<PeerRequest>(4);
        let (out, _results) = mpsc::channel(4);
        let (stop, shutdown) = Shutdown::new();
        let config = PoolConfig {
            lookup_wait: Duration::from_secs(600),
            // Far beyond the 10 s deadline: a back-off would fail the test.
            retry_backoff: Duration::from_secs(3600),
            max_attempts: 3,
            ..PoolConfig::default()
        };
        let (handle, task) = spawn(
            config,
            Arc::new(NoFetch),
            PoolIo {
                discoveries,
                peer_finders: vec![finder],
                out,
                funnel: Arc::new(FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            vec![],
        );
        let source = SourceId::new(0).unwrap();
        for n in [1u8, 2] {
            disc.send(Discovery {
                source,
                found: Found::key(InfoHash([n; 20]), 0),
                at: 1_700_000_000,
                reply: false,
            })
            .await
            .unwrap();
        }
        let mut held = Vec::new();
        for _ in 0..2 {
            let request = tokio::time::timeout(Duration::from_secs(10), requests.recv())
                .await
                .unwrap()
                .unwrap();
            let (done, rx) = oneshot::channel::<Vec<SocketAddr>>();
            request.admit.send(Some(rx)).unwrap();
            held.push(done);
        }
        until("both accepted", async || {
            handle.snapshot().await.unwrap().len() == 2
                && handle.stats().lookups.load(Ordering::Relaxed) == 2
        })
        .await;
        // The crawler's pause: the pool pauses, the actor drops its queue.
        handle.set_paused(true).await;
        // The snapshot is answered after `SetPaused` on the same channel,
        // so the pause has landed before the answers are dropped.
        handle.snapshot().await.unwrap();
        drop(held);
        until("both cancelled", async || {
            handle.stats().lookups.load(Ordering::Relaxed) == 0
        })
        .await;
        assert!(
            handle
                .snapshot()
                .await
                .unwrap()
                .iter()
                .all(|q| q.attempts == 0)
        );
        assert_eq!(handle.stats().lookup_unaccepted.load(Ordering::Relaxed), 0);
        assert!(requests.try_recv().is_err(), "a paused pool asks nothing");

        handle.set_paused(false).await;
        for _ in 0..2 {
            let request = tokio::time::timeout(Duration::from_secs(10), requests.recv())
                .await
                .expect("asked again at once, not after a back-off")
                .unwrap();
            let (done, rx) = oneshot::channel();
            request.admit.send(Some(rx)).unwrap();
            done.send(Vec::new()).unwrap();
        }
        until("the retries finished", async || {
            handle.stats().lookups.load(Ordering::Relaxed) == 0
        })
        .await;
        // Answered work still counts its attempt.
        assert!(
            handle
                .snapshot()
                .await
                .unwrap()
                .iter()
                .all(|q| q.attempts == 1)
        );
        assert_eq!(handle.stats().retry_unaccepted.load(Ordering::Relaxed), 0);
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// A pool with one finder and two keys out to it, both accepted; the
    /// answers are `held`.
    struct TwoAccepted {
        disc: mpsc::Sender<Discovery>,
        requests: mpsc::Receiver<PeerRequest>,
        held: Vec<oneshot::Sender<Vec<SocketAddr>>>,
        handle: PoolHandle,
        stop: tokio::sync::watch::Sender<bool>,
        task: JoinHandle<Vec<QueuedKey>>,
    }

    async fn two_accepted() -> TwoAccepted {
        let (disc, discoveries) = mpsc::channel(4);
        let (finder, mut requests) = mpsc::channel::<PeerRequest>(4);
        let (out, _results) = mpsc::channel(4);
        let (stop, shutdown) = Shutdown::new();
        let config = PoolConfig {
            lookup_wait: Duration::from_secs(600),
            retry_backoff: Duration::from_secs(3600),
            max_attempts: 3,
            ..PoolConfig::default()
        };
        let (handle, task) = spawn(
            config,
            Arc::new(NoFetch),
            PoolIo {
                discoveries,
                peer_finders: vec![finder],
                out,
                funnel: Arc::new(FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            vec![],
        );
        let source = SourceId::new(0).unwrap();
        for n in [1u8, 2] {
            disc.send(Discovery {
                source,
                found: Found::key(InfoHash([n; 20]), 0),
                at: 1_700_000_000,
                reply: false,
            })
            .await
            .unwrap();
        }
        let mut held = Vec::new();
        for _ in 0..2 {
            let request = tokio::time::timeout(Duration::from_secs(10), requests.recv())
                .await
                .unwrap()
                .unwrap();
            let (done, rx) = oneshot::channel::<Vec<SocketAddr>>();
            request.admit.send(Some(rx)).unwrap();
            held.push(done);
        }
        until("both accepted", async || {
            handle.snapshot().await.unwrap().len() == 2
                && handle.stats().lookups.load(Ordering::Relaxed) == 2
        })
        .await;
        TwoAccepted {
            disc,
            requests,
            held,
            handle,
            stop,
            task,
        }
    }

    /// The production order (the crawler pauses the pool, then the DHT
    /// drops its queued work) with the actor's reply tick due as it wakes:
    /// the biased select reads the dropped answers before the queued
    /// pause, and the drain before dispatch keeps the requeued keys home.
    #[tokio::test(start_paused = true)]
    async fn a_pause_queued_behind_a_due_reply_tick_still_stops_the_next_dispatch() {
        // The actor's reply interval starts here: the clock doesn't move
        // before the actor first runs.
        let t0 = Instant::now();
        let TwoAccepted {
            disc: _disc,
            mut requests,
            held,
            handle,
            stop,
            task,
        } = two_accepted().await;
        // Wake on a reply tick of the actor's, so the tick is due when the
        // actor next runs, with the pause and the drop both behind it.
        // This relies on tokio (1.54.1) waking this task before the actor
        // when both timers expire at once: run first, the actor would see
        // the answers still held and read the pause before the next tick,
        // and the test would pass without the drain. It fails 200 of 200
        // with the drain reverted; recheck that after a tokio upgrade.
        let tick = Duration::from_millis(25);
        let next = (Instant::now() - t0).as_millis() / tick.as_millis() + 2;
        tokio::time::sleep_until(t0 + tick * u32::try_from(next).unwrap()).await;
        handle.set_paused(true).await;
        drop(held);
        until("both cancelled", async || {
            handle.stats().lookups.load(Ordering::Relaxed) == 0
        })
        .await;
        assert!(requests.try_recv().is_err(), "a paused pool asks nothing");
        assert!(
            handle
                .snapshot()
                .await
                .unwrap()
                .iter()
                .all(|q| q.attempts == 0)
        );
        assert_eq!(handle.stats().lookup_unaccepted.load(Ordering::Relaxed), 0);
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// With every handle gone the command channel is closed: the drain
    /// stops at it, and the pool still runs until it's told to stop.
    #[tokio::test]
    async fn a_closed_command_channel_neither_stops_the_pool_nor_holds_it() {
        let TwoAccepted {
            disc,
            mut requests,
            held,
            handle,
            stop,
            task,
        } = two_accepted().await;
        drop(handle);
        drop(held);
        // The cancelled keys are asked for again: the loop still runs.
        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(10), requests.recv())
                .await
                .expect("the pool kept running")
                .unwrap();
        }
        assert!(!task.is_finished());
        drop(disc);
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the pool stops on shutdown")
            .unwrap();
    }
}

/// X-capacity-source-by-pool-reason: every request the pool sends names
/// its own reason for asking, the wait kind and class its
/// `fetch_admission_*` counts use, and changes nothing else it sends.
#[cfg(test)]
mod pool_ask {
    use super::*;
    use crate::funnel::FunnelCounts;
    use crate::plugin::Found;

    struct NoFetch;

    impl Fetcher for NoFetch {
        fn fetch(
            &self,
            _: SocketAddr,
            _: InfoHash,
        ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
            Box::pin(async { Err(FailureKind::Refused) })
        }
    }

    struct Pool {
        disc: mpsc::Sender<Discovery>,
        requests: mpsc::Receiver<PeerRequest>,
        handle: PoolHandle,
        stop: tokio::sync::watch::Sender<bool>,
        task: JoinHandle<Vec<QueuedKey>>,
    }

    const SOURCE: u8 = 0;

    fn pool(config: PoolConfig) -> Pool {
        start(PoolConfig {
            lookup_wait: Duration::from_secs(600),
            retry_backoff: Duration::from_secs(1),
            max_attempts: 5,
            hint_sources: vec![SourceId::new(SOURCE).unwrap()],
            ..config
        })
    }

    fn start(config: PoolConfig) -> Pool {
        let (disc, discoveries) = mpsc::channel(8);
        let (finder, requests) = mpsc::channel::<PeerRequest>(8);
        let (out, _results) = mpsc::channel(4);
        let (stop, shutdown) = Shutdown::new();
        let (handle, task) = spawn(
            config,
            Arc::new(NoFetch),
            PoolIo {
                discoveries,
                peer_finders: vec![finder],
                out,
                funnel: Arc::new(FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            vec![],
        );
        Pool {
            disc,
            requests,
            handle,
            stop,
            task,
        }
    }

    impl Pool {
        async fn discover(&self, n: u8, edit: impl FnOnce(&mut Found)) {
            let mut found = Found::key(InfoHash([n; 20]), 0);
            edit(&mut found);
            self.disc
                .send(Discovery {
                    source: SourceId::new(SOURCE).unwrap(),
                    found,
                    at: 1_700_000_000,
                    reply: false,
                })
                .await
                .unwrap();
        }

        /// The next request within `wait` of the test's clock.
        async fn within(&mut self, wait: Duration) -> Option<PeerRequest> {
            let r = tokio::time::timeout(wait, self.requests.recv()).await;
            r.ok().map(|r| r.expect("the pool is running"))
        }

        /// The next request, waited for up to 10 s of the test's clock.
        async fn next(&mut self) -> PeerRequest {
            tokio::time::timeout(Duration::from_secs(10), self.requests.recv())
                .await
                .expect("a request within 10 s")
                .expect("the pool is running")
        }

        async fn stop(self) {
            self.stop.send(true).unwrap();
            self.task.await.unwrap();
        }
    }

    fn ask(kind: AskKind, class: AskClass) -> Option<PoolAsk> {
        Some(PoolAsk { kind, class })
    }

    /// The shipped defaults (r49's case): coordinated admission and
    /// streaming off, so the DHT sees no permit and no session, and only
    /// the ask tells the pool's paths apart. Each reason comes out as its
    /// own kind and class.
    #[tokio::test(start_paused = true)]
    async fn on_the_defaults_each_reason_names_itself() {
        let defaults = PoolConfig::default();
        assert!(!defaults.coordinated_admission && !defaults.streaming_peers);
        let mut p = pool(PoolConfig {
            max_lookups: 1,
            hint_first: true,
            ..defaults
        });
        use AskClass::{Background, Hinted, Interactive};
        use AskKind::{Arrival, Retry};

        // A new key: an arrival, background.
        p.discover(1, |_| {}).await;
        let r = p.next().await;
        assert_eq!(
            (r.key, r.ask),
            (InfoHash([1; 20]), ask(Arrival, Background))
        );
        assert!(r.permit.is_none() && r.session.is_none(), "the defaults");
        // Refused: its back-off ends in a retry, still background.
        r.admit.send(None).unwrap();
        let r = p.next().await;
        assert_eq!((r.key, r.ask), (InfoHash([1; 20]), ask(Retry, Background)));
        // Refused again, and wanted: interest cuts its back-off short (or,
        // read before the refusal, ends it as interactive).
        r.admit.send(None).unwrap();
        assert!(p.handle.interest(InfoHash([1; 20])).await);
        let r = p.next().await;
        assert_eq!((r.key, r.ask), (InfoHash([1; 20]), ask(Retry, Interactive)));
        // Held: the one lookup is out, so new keys wait in the backlog.
        let (held, rx) = oneshot::channel::<Vec<SocketAddr>>();
        r.admit.send(Some(rx)).unwrap();
        p.discover(2, |f| f.hint = true).await;
        p.discover(3, |f| f.interest = true).await;
        p.discover(4, |_| {}).await;
        // A key with interest arriving is an interactive arrival, and a
        // hinted one a hinted arrival, when sent at once; from the backlog
        // the pool sends each as a retry, in its own class, interest first.
        // Key 1's lookup ends with no peers, so it backs off meanwhile.
        held.send(Vec::new()).unwrap();
        let mut seen = Vec::new();
        for _ in 0..3 {
            let r = p.next().await;
            seen.push((r.key, r.ask));
            r.admit.send(None).unwrap();
        }
        assert_eq!(
            seen,
            [
                (InfoHash([3; 20]), ask(Retry, Interactive)),
                (InfoHash([2; 20]), ask(Retry, Hinted)),
                (InfoHash([4; 20]), ask(Retry, Background)),
            ]
        );
        p.stop().await;

        // Sent at once, with a lookup free: arrivals in their own class.
        let mut p = pool(PoolConfig {
            hint_first: true,
            ..PoolConfig::default()
        });
        p.discover(5, |f| f.interest = true).await;
        let r = p.next().await;
        assert_eq!(
            (r.key, r.ask),
            (InfoHash([5; 20]), ask(Arrival, Interactive))
        );
        p.discover(6, |f| f.hint = true).await;
        let r = p.next().await;
        assert_eq!((r.key, r.ask), (InfoHash([6; 20]), ask(Arrival, Hinted)));
        p.stop().await;
    }

    fn wanted(n: u8) -> Discovery {
        Discovery {
            source: SourceId::new(SOURCE).unwrap(),
            found: Found::key(InfoHash([n; 20]), WANTED),
            at: WANTED_COHORT * 3600,
            reply: false,
        }
    }

    /// X-verify-feed-share: without coordinated admission, a wanted key a
    /// full finder refused asks for the next slot that frees, and not
    /// before: neither at once nor when a crawl key is refused too. It
    /// asks again by itself in the end, since others may hold the slots.
    #[tokio::test(start_paused = true)]
    async fn a_refused_wanted_key_asks_for_the_next_slot_to_free() {
        for streaming_peers in [false, true] {
            asks_for_the_next_slot_to_free(streaming_peers).await;
        }
    }

    async fn asks_for_the_next_slot_to_free(streaming_peers: bool) {
        // Under the lookup's own 30 s in all.
        let quiet = Duration::from_secs(9);
        let mut p = start(PoolConfig {
            streaming_peers,
            ..PoolConfig::default()
        });
        // A crawl lookup that holds the finder's slot.
        p.discover(1, |_| {}).await;
        let (slot, rx) = oneshot::channel::<Vec<SocketAddr>>();
        p.next().await.admit.send(Some(rx)).unwrap();
        p.disc.send(wanted(100)).await.unwrap();
        let r = p.next().await;
        assert_eq!(r.key, InfoHash([100; 20]));
        r.admit.send(None).unwrap();
        assert!(p.within(quiet).await.is_none(), "no slot has freed");
        p.discover(2, |_| {}).await;
        let r = p.next().await;
        assert_eq!(r.key, InfoHash([2; 20]));
        r.admit.send(None).unwrap();
        assert!(p.within(quiet).await.is_none(), "a refusal frees no slot");
        slot.send(Vec::new()).unwrap();
        let r = p.next().await;
        assert_eq!(r.key, InfoHash([100; 20]), "the slot is asked for at once");
        // Refused again, with none of the pool's lookups left to end.
        let refused = Instant::now();
        r.admit.send(None).unwrap();
        let wait = PoolConfig::default().lookup_wait;
        let r = p.within(2 * wait).await.expect("asked again");
        assert_eq!(r.key, InfoHash([100; 20]));
        assert!(refused.elapsed() >= wait);
        p.stop().await;
    }

    /// X-verify-feed-share: a crawl key that a full finder refused waits
    /// for a slot, though in its back-off, so wanted keys keep to their
    /// floor. Once none has been refused for a while, they borrow.
    #[tokio::test(start_paused = true)]
    async fn wanted_keys_borrow_nothing_while_the_crawl_is_refused() {
        let cfg = PoolConfig {
            finder_capacity: 8,
            ..PoolConfig::default()
        };
        assert_eq!((wanted_floor(&cfg), wanted_ceiling(&cfg)), (1, 2));
        // The refusal counts for as long as a lookup may take.
        let secs = Duration::from_secs;
        assert_eq!(cfg.lookup_wait, secs(30));
        let mut p = start(cfg);
        p.discover(1, |_| {}).await;
        p.next().await.admit.send(None).unwrap();
        assert!(p.within(secs(5)).await.is_none(), "it backs off");
        // A wanted lookup that outlasts the refusal by 5 s, and a second key.
        p.disc.send(wanted(100)).await.unwrap();
        p.disc.send(wanted(101)).await.unwrap();
        let first = p.next().await;
        assert_eq!(first.key, InfoHash([100; 20]));
        let (_held, rx) = oneshot::channel::<Vec<SocketAddr>>();
        first.admit.send(Some(rx)).unwrap();
        assert!(p.within(secs(24)).await.is_none(), "over the floor");
        // The crawl hasn't been refused since: there's room to borrow.
        let second = p.within(secs(3)).await.expect("borrowed");
        assert_eq!(second.key, InfoHash([101; 20]));
        p.stop().await;
    }

    /// X-import-verify-refetch (the review's I2): under coordinated
    /// admission a freed slot goes to a wanted key below its floor, ahead
    /// of the crawl keys waiting for permits.
    #[tokio::test(start_paused = true)]
    async fn the_wanted_floor_holds_under_coordinated_admission() {
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 64,
            max_lookups: 8,
            ..PoolConfig::default()
        });
        assert_eq!(
            wanted_floor(&PoolConfig {
                max_lookups: 8,
                ..PoolConfig::default()
            }),
            1
        );
        // Every slot taken by a crawl lookup, held open.
        let mut held = Vec::new();
        for n in 1..=8 {
            p.discover(n, |_| {}).await;
            let r = p.next().await;
            let (tx, rx) = oneshot::channel::<Vec<SocketAddr>>();
            r.admit.send(Some(rx)).unwrap();
            held.push(tx);
        }
        // Crawl keys wait for a slot, then a wanted key does.
        for n in 9..=12 {
            p.discover(n, |_| {}).await;
        }
        p.disc
            .send(Discovery {
                source: SourceId::new(SOURCE).unwrap(),
                found: Found::key(InfoHash([100; 20]), WANTED),
                at: WANTED_COHORT * 3600,
                reply: false,
            })
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while p.handle.stats().pending.load(Ordering::Relaxed) < 13 {
            assert!(Instant::now() < deadline, "the keys never arrived");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // One slot frees: it's the wanted key's.
        held.pop().unwrap().send(Vec::new()).unwrap();
        let r = p.next().await;
        assert_eq!(r.key, InfoHash([100; 20]));
        assert!(r.permit.is_some(), "a wanted lookup takes a permit");
        drop(held);
        p.stop().await;
    }

    /// The runner's review of X-import-verify-refetch: a wanted key's
    /// lookup takes a finder permit as a crawl key's does, so the finder's
    /// own limit holds for both and a crawl request is never sent past it.
    /// Short of permits, a wanted key below its floor waits for the next,
    /// ahead of the crawl keys waiting for one.
    #[tokio::test(start_paused = true)]
    async fn a_wanted_lookup_takes_a_finder_permit_and_waits_for_one() {
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 2,
            max_lookups: 8,
            ..PoolConfig::default()
        });
        let wanted = |n: u8| Discovery {
            source: SourceId::new(SOURCE).unwrap(),
            found: Found::key(InfoHash([n; 20]), WANTED),
            at: WANTED_COHORT * 3600,
            reply: false,
        };
        // Accepts a request and holds it open: its answer, and its permit.
        let hold = |mut r: PeerRequest| {
            let permit = r.permit.take();
            assert!(permit.is_some(), "{:?} sent without a permit", r.key);
            let (tx, rx) = oneshot::channel::<Vec<SocketAddr>>();
            r.admit.send(Some(rx)).unwrap();
            (tx, permit)
        };
        p.disc.send(wanted(100)).await.unwrap();
        let r = p.next().await;
        assert_eq!(r.key, InfoHash([100; 20]));
        let w = hold(r);
        p.discover(1, |_| {}).await;
        let c1 = hold(p.next().await);
        // Both of the finder's permits are out: crawl key 2 waits.
        p.discover(2, |_| {}).await;
        let early = tokio::time::timeout(Duration::from_secs(5), p.requests.recv()).await;
        assert!(early.is_err(), "sent past the finder's limit");
        // The wanted lookup ends: its permit is crawl key 2's.
        w.0.send(Vec::new()).unwrap();
        drop(w.1);
        let r = p.next().await;
        assert_eq!(r.key, InfoHash([2; 20]));
        let c2 = hold(r);
        // Crawl key 3 waits for a permit, then a wanted key does, below
        // its floor: the next permit is the wanted key's.
        p.discover(3, |_| {}).await;
        p.disc.send(wanted(101)).await.unwrap();
        let early = tokio::time::timeout(Duration::from_secs(5), p.requests.recv()).await;
        assert!(early.is_err(), "sent past the finder's limit");
        c1.0.send(Vec::new()).unwrap();
        drop(c1.1);
        let r = p.next().await;
        assert_eq!(r.key, InfoHash([101; 20]));
        let w = hold(r);
        drop((w, c2));
        p.stop().await;
    }

    /// X-admission-wait-gauge: with nobody waiting the gauge reads zero;
    /// with the finder's one permit held, the keys behind it wait, and the
    /// gauge reads how long the head has.
    #[tokio::test(start_paused = true)]
    async fn the_oldest_wait_gauge_reads_the_head_of_the_queue() {
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 1,
            ..PoolConfig::default()
        });
        let gauge = |p: &Pool| {
            p.handle
                .stats()
                .admission_oldest_wait_secs
                .load(Ordering::Relaxed)
        };
        let waiters = |p: &Pool| p.handle.stats().admission_waiters.load(Ordering::Relaxed);
        p.discover(1, |_| {}).await;
        let held = p.next().await;
        assert!(held.permit.is_some());
        // Granted at once, so nobody waits: zero.
        assert_eq!((waiters(&p), gauge(&p)), (0, 0));
        p.discover(2, |_| {}).await;
        p.discover(3, |_| {}).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while waiters(&p) != 2 {
            assert!(Instant::now() < deadline, "keys 2 and 3 never queued");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The clock moves on while they wait (paced, not awaited); the
        // gauge follows it within a refresh.
        tokio::time::sleep(Duration::from_secs(90)).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while gauge(&p) < 90 {
            assert!(Instant::now() < deadline, "the gauge read {}", gauge(&p));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(gauge(&p) < 100, "{}", gauge(&p));
        drop(held);
        p.stop().await;
    }

    /// X-admission-wait-gauge: a pause drops accepted work back to the
    /// front of the queue; stamped no later than the head it goes before,
    /// it keeps the gauge on the backlog's age, not the time since the
    /// pause.
    #[tokio::test(start_paused = true)]
    async fn a_requeue_at_the_front_keeps_the_backlogs_age() {
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 1,
            ..PoolConfig::default()
        });
        let gauge = |p: &Pool| {
            p.handle
                .stats()
                .admission_oldest_wait_secs
                .load(Ordering::Relaxed)
        };
        let waiters = |p: &Pool| p.handle.stats().admission_waiters.load(Ordering::Relaxed);
        p.discover(1, |_| {}).await;
        let PeerRequest { admit, permit, .. } = p.next().await;
        let (done, rx) = oneshot::channel::<Vec<SocketAddr>>();
        admit.send(Some(rx)).unwrap();
        p.discover(2, |_| {}).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while waiters(&p) != 1 {
            assert!(Instant::now() < deadline, "key 2 never queued");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Key 2 waits behind key 1's lookup for 500 s (paced, not awaited),
        // inside the harness's 600 s lookup deadline, so key 1 is still
        // out when the pause comes.
        tokio::time::sleep(Duration::from_secs(500)).await;
        assert_eq!(waiters(&p), 1, "key 1's lookup is still out");
        // The crawler's pause; then key 1's finder drops its accepted work,
        // which requeues key 1 at the front.
        p.handle.set_paused(true).await;
        p.handle.snapshot().await.unwrap();
        drop(done);
        drop(permit);
        let deadline = Instant::now() + Duration::from_secs(10);
        while waiters(&p) != 2 || gauge(&p) < 500 {
            assert!(
                Instant::now() < deadline,
                "{} waiting, the gauge read {}",
                waiters(&p),
                gauge(&p)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        p.stop().await;
    }

    /// X-latency-searchable (runner's condition on the default-on band):
    /// the band draws on the finder's permits like any background key.
    /// With two permits, two lookups go out and the rest wait; each permit
    /// that comes back goes to the newest waiting arrival, never to an
    /// extra request.
    #[tokio::test(start_paused = true)]
    async fn the_band_uses_the_same_permits() {
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 2,
            ..PoolConfig::default()
        });
        assert_eq!(
            PoolConfig::default().fresh_band,
            Some(FreshBand::DEFAULT),
            "on by default"
        );
        for n in 1..=5 {
            p.discover(n, |_| {}).await;
        }
        let mut out = vec![p.next().await, p.next().await];
        assert!(out.iter().all(|r| r.permit.is_some()));
        assert_eq!(out.iter().map(|r| r.key.0[0]).collect::<Vec<_>>(), [1, 2]);
        // Both permits are out: nothing more is asked while they're held.
        let quiet = tokio::time::timeout(Duration::from_secs(60), p.requests.recv()).await;
        assert!(quiet.is_err(), "a third request without a permit");
        let in_use = |p: &Pool| {
            p.handle
                .stats()
                .admission_permits_in_use
                .load(Ordering::Relaxed)
        };
        assert_eq!(in_use(&p), 2);
        // Each permit that comes back, a lookup finished with no peers,
        // goes to the newest waiting arrival.
        for want in [5, 4, 3] {
            let PeerRequest { admit, permit, .. } = out.remove(0);
            let (done, rx) = oneshot::channel::<Vec<SocketAddr>>();
            admit.send(Some(rx)).unwrap();
            done.send(Vec::new()).unwrap();
            drop(permit);
            let r = p.next().await;
            assert!(r.permit.is_some());
            assert_eq!(r.key.0[0], want);
            out.push(r);
            assert!(in_use(&p) <= 2, "{} permits in use", in_use(&p));
        }
        drop(out);
        p.stop().await;
    }

    /// Finishes a granted lookup with no peers, giving its permit back:
    /// the key backs off, and nothing is requeued.
    fn finish_empty(r: PeerRequest) {
        let PeerRequest { admit, permit, .. } = r;
        let (done, rx) = oneshot::channel::<Vec<SocketAddr>>();
        admit.send(Some(rx)).unwrap();
        done.send(Vec::new()).unwrap();
        drop(permit);
    }

    /// X-latency-searchable: with the FIFO empty and only band keys
    /// waiting, a returned permit still grants one. The pool runs on its
    /// own thread and runtime, on real time, so a pool that loses sight of
    /// the band (and spins instead of waiting) fails this thread's 10 s
    /// deadline instead of hanging a shared, paused clock.
    #[test]
    fn band_only_waiters_are_granted() {
        let (pool_tx, pool_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = oneshot::channel::<()>();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("pool runtime");
            rt.block_on(async move {
                pool_tx
                    .send(pool(PoolConfig {
                        coordinated_admission: true,
                        finder_capacity: 1,
                        ..PoolConfig::default()
                    }))
                    .expect("test thread");
                let _ = done_rx.await;
            });
        });
        let mut p = pool_rx.recv().expect("the pool");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        rt.block_on(async {
            p.discover(1, |_| {}).await;
            let held = p.next().await;
            p.discover(2, |_| {}).await;
            p.discover(3, |_| {}).await;
            let deadline = Instant::now() + Duration::from_secs(10);
            while p.handle.stats().admission_waiters.load(Ordering::Relaxed) != 2 {
                assert!(Instant::now() < deadline, "keys 2 and 3 never queued");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            finish_empty(held);
            assert_eq!(p.next().await.key.0[0], 3, "the band's newest");
            p.stop().await;
        });
        let _ = done_tx.send(());
    }

    /// X-latency-searchable: band keys that wait past the band's age join
    /// the FIFO in arrival order, so once the band is empty they're granted
    /// oldest first (`age_fresh` runs on the pool's turns).
    #[tokio::test(start_paused = true)]
    async fn band_keys_past_its_age_are_granted_oldest_first() {
        // The default doesn't age; the aging path is kept for a later
        // screen and pinned here with a finite age.
        let band = FreshBand {
            age: Duration::from_secs(300),
            burst: u32::MAX,
        };
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 1,
            fresh_band: Some(band),
            ..PoolConfig::default()
        });
        p.discover(9, |_| {}).await;
        let held = p.next().await;
        p.discover(1, |_| {}).await;
        p.discover(2, |_| {}).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while p.handle.stats().admission_waiters.load(Ordering::Relaxed) != 2 {
            assert!(Instant::now() < deadline, "keys 1 and 2 never queued");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Past the band's age (paced, not awaited), inside the harness's
        // 600 s lookup deadline.
        tokio::time::sleep(band.age + Duration::from_secs(1)).await;
        finish_empty(held);
        let first = p.next().await;
        assert_eq!(first.key.0[0], 1, "aged into the FIFO, oldest first");
        finish_empty(first);
        assert_eq!(p.next().await.key.0[0], 2);
        p.stop().await;
    }

    /// X-latency-searchable: an evicted waiting key puts the pool in the
    /// backlog regime, however short the waits.
    #[tokio::test(start_paused = true)]
    async fn an_evicted_waiter_enters_the_backlog_regime() {
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 1,
            max_pending: 2,
            ..PoolConfig::default()
        });
        p.discover(1, |_| {}).await;
        let held = p.next().await;
        p.discover(2, |_| {}).await;
        p.discover(3, |_| {}).await;
        let s = p.handle.stats();
        let deadline = Instant::now() + Duration::from_secs(10);
        while s.admission_wait_cancelled[0].load(Ordering::Relaxed) == 0
            || s.admission_backlog.load(Ordering::Relaxed) != 1
        {
            assert!(
                Instant::now() < deadline,
                "evicted {}, backlog {}",
                s.admission_wait_cancelled[0].load(Ordering::Relaxed),
                s.admission_backlog.load(Ordering::Relaxed)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            s.admission_oldest_wait_secs.load(Ordering::Relaxed) < backlog::ENTER_WAIT.as_secs(),
            "entered by the eviction, not the wait"
        );
        drop(held);
        p.stop().await;
    }

    /// X-latency-searchable (runner's ruling): lookups a pause drops go to
    /// the band's serving end, so after the resume they're granted before
    /// the arrivals that waited behind them, not stranded in the FIFO.
    #[tokio::test(start_paused = true)]
    async fn after_a_pause_the_dropped_lookups_go_next() {
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 2,
            ..PoolConfig::default()
        });
        p.discover(1, |_| {}).await;
        p.discover(2, |_| {}).await;
        let mut accepted = Vec::new();
        for _ in 0..2 {
            let PeerRequest { admit, permit, .. } = p.next().await;
            let (done, rx) = oneshot::channel::<Vec<SocketAddr>>();
            admit.send(Some(rx)).unwrap();
            accepted.push((done, permit));
        }
        for n in 3..=5 {
            p.discover(n, |_| {}).await;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while p.handle.stats().admission_waiters.load(Ordering::Relaxed) != 3
            || p.handle.stats().lookups.load(Ordering::Relaxed) != 2
        {
            assert!(Instant::now() < deadline, "keys 3 to 5 never queued");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The crawler's pause drops the accepted work unanswered.
        p.handle.set_paused(true).await;
        p.handle.snapshot().await.unwrap();
        drop(accepted);
        let deadline = Instant::now() + Duration::from_secs(10);
        while p.handle.stats().admission_waiters.load(Ordering::Relaxed) != 5 {
            assert!(Instant::now() < deadline, "the dropped keys never requeued");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        p.handle.set_paused(false).await;
        let mut next: Vec<u8> = Vec::new();
        for _ in 0..2 {
            let r = p.next().await;
            next.push(r.key.0[0]);
            finish_empty(r);
        }
        next.sort_unstable();
        assert_eq!(next, [1, 2], "the dropped lookups first");
        p.stop().await;
    }

    /// X-latency-searchable: a key that waits 120 s for a permit puts the
    /// pool in the backlog regime: the gauge, the counter and the timeline
    /// the gate reads all say so.
    #[tokio::test(start_paused = true)]
    async fn a_long_wait_enters_the_backlog_regime() {
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 1,
            ..PoolConfig::default()
        });
        let stats = |p: &Pool| {
            let s = p.handle.stats();
            (
                s.admission_backlog.load(Ordering::Relaxed),
                s.admission_backlog_entered.load(Ordering::Relaxed),
            )
        };
        p.discover(1, |_| {}).await;
        let held = p.next().await;
        p.discover(2, |_| {}).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while p.handle.stats().admission_waiters.load(Ordering::Relaxed) != 1 {
            assert!(Instant::now() < deadline, "key 2 never queued");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(stats(&p), (0, 0));
        // Key 2 waits past the entry threshold (paced, not awaited).
        tokio::time::sleep(backlog::ENTER_WAIT + Duration::from_secs(10)).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while stats(&p) != (1, 1) {
            assert!(Instant::now() < deadline, "still {:?}", stats(&p));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let timeline = p.handle.stats().backlog_timeline.snapshot();
        assert_eq!(timeline.len(), 1);
        assert!(timeline[0].1, "a transition into backlog");
        // The time in backlog accrues while it holds (paced, not awaited).
        tokio::time::sleep(Duration::from_secs(60)).await;
        let secs = |p: &Pool| {
            p.handle
                .stats()
                .admission_backlog_secs
                .load(Ordering::Relaxed)
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while secs(&p) < 60 {
            assert!(Instant::now() < deadline, "{} s in backlog", secs(&p));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(held);
        p.stop().await;
    }

    /// Coordinated admission: a refused permitted request comes back as a
    /// requeue, with a permit, in the class it was granted from.
    #[tokio::test(start_paused = true)]
    async fn a_coordinated_refusal_comes_back_as_a_requeue() {
        let mut p = pool(PoolConfig {
            coordinated_admission: true,
            finder_capacity: 4,
            ..PoolConfig::default()
        });
        p.discover(1, |_| {}).await;
        let r = p.next().await;
        assert_eq!(r.ask, ask(AskKind::Arrival, AskClass::Background));
        assert!(r.permit.is_some());
        let PeerRequest { admit, permit, .. } = r;
        admit.send(None).unwrap();
        drop(permit);
        let r = p.next().await;
        assert_eq!(r.ask, ask(AskKind::Requeue, AskClass::Background));
        assert!(r.permit.is_some());
        p.stop().await;
    }
}

#[cfg(test)]
mod budget {
    //! The byte budget's claims (X-fetch-meta-reserve): each is released
    //! exactly once, whichever way its fetch ends.
    use super::*;

    const KEY: u64 = std::mem::size_of::<FetchedKey>() as u64;

    /// Polls `done` until it holds, for at most 10 s (paused or real time).
    async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done().await {
            assert!(Instant::now() < deadline, "timed out waiting: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until the budget's queues satisfy `done` (a waiter spawned
    /// has queued), for at most 10 s.
    async fn queued(b: &Budget, done: impl Fn(&BudgetState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(&b.lock()) {
            assert!(Instant::now() < deadline, "the waiter never queued");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn used(b: &Budget) -> u64 {
        let (held, reserved) = b.usage();
        held + reserved
    }

    #[tokio::test]
    async fn a_claim_is_released_once_when_its_last_clone_drops() {
        let b = Arc::new(Budget::new(1000));
        let r = Reservation::new(b.clone());
        let copy = r.clone();
        r.reserve(100, 100).await;
        // Again, smaller: it keeps the larger reservation.
        copy.reserve(50, 50).await;
        assert_eq!(r.bytes(), KEY + 100);
        assert_eq!(b.usage(), (0, KEY + 100));
        drop(r);
        assert_eq!(b.usage(), (0, KEY + 100), "a clone still holds it");
        drop(copy);
        assert_eq!(b.usage(), (0, 0));
    }

    #[tokio::test]
    async fn a_settled_claim_becomes_held_bytes_and_releases_the_rest() {
        let b = Arc::new(Budget::new(1000));
        let r = Reservation::new(b.clone());
        r.reserve(200, 200).await;
        r.settle(KEY + 150);
        assert_eq!(b.usage(), (KEY + 150, 0));
        drop(r);
        assert_eq!(b.usage(), (KEY + 150, 0), "nothing released twice");
        b.release_held(KEY + 150);
        assert_eq!(used(&b), 0);
        // A fetcher that reserved nothing is counted after the fact.
        let r = Reservation::new(b.clone());
        r.settle(500);
        drop(r);
        assert_eq!(b.usage(), (500, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_budget_makes_reservations_wait_oldest_first() {
        let b = Arc::new(Budget::new(4 * KEY as usize + 300));
        let first = Reservation::new(b.clone());
        first
            .reserve(2 * KEY as usize + 250, 2 * KEY as usize + 250)
            .await;
        assert!(b.has_room());
        // Too large to fit beside the first: it waits, and so does a small
        // one after it that would fit beside the first.
        let big = Reservation::new(b.clone());
        let small = Reservation::new(b.clone());
        let mut big_wait = tokio::spawn({
            let big = big.clone();
            async move { big.reserve(KEY as usize + 40, KEY as usize + 40).await }
        });
        queued(&b, |s| s.queue.len() == 1).await;
        let mut small_wait = tokio::spawn({
            let small = small.clone();
            async move { small.reserve(10, 10).await }
        });
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(!big_wait.is_finished() && !small_wait.is_finished());
        assert!(!b.has_room(), "no fetch starts while one waits");
        assert!(big.0.waited_out.load(Ordering::Relaxed));
        // The first ends: the big one goes first, then the small one fits.
        drop(first);
        (&mut big_wait).await.unwrap();
        assert!(!big.0.waited_out.load(Ordering::Relaxed));
        (&mut small_wait).await.unwrap();
        assert_eq!(used(&b), big.bytes() + small.bytes());
        assert!(used(&b) <= 4 * KEY + 300);
        drop((big, small));
        assert_eq!(used(&b), 0);
        assert!(b.has_room());
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_wait_leaves_the_queue_and_takes_nothing() {
        let b = Arc::new(Budget::new(KEY as usize + 100));
        let first = Reservation::new(b.clone());
        first.reserve(100, 100).await;
        let waiting = Reservation::new(b.clone());
        let timed_out =
            tokio::time::timeout(Duration::from_secs(8), waiting.reserve(100, 100)).await;
        assert!(timed_out.is_err());
        assert!(waiting.waited_out(), "ran out of time waiting");
        assert_eq!(waiting.bytes(), 0);
        assert!(b.lock().queue.is_empty(), "left the queue");
        drop(waiting);
        assert_eq!(used(&b), KEY + 100);
        // Another can still go once the first ends.
        drop(first);
        let next = Reservation::new(b.clone());
        next.reserve(100, 100).await;
        assert_eq!(used(&b), KEY + 100);
    }

    /// A dict larger than the whole budget is reserved once nothing else
    /// is reserved or held, so it's fetched alone rather than never.
    #[tokio::test(start_paused = true)]
    async fn a_claim_over_the_budget_passes_alone() {
        let b = Arc::new(Budget::new(100));
        let r = Reservation::new(b.clone());
        r.reserve(10_000, 10_000).await;
        assert_eq!(used(&b), KEY + 10_000);
        r.settle(KEY + 10_000);
        drop(r);
        let next = Reservation::new(b.clone());
        let wait = tokio::time::timeout(Duration::from_secs(8), next.reserve(1, 1)).await;
        assert!(wait.is_err(), "waits while the big one is held");
        b.release_held(KEY + 10_000);
        next.reserve(1, 1).await;
        assert_eq!(used(&b), KEY + 1);
    }

    /// Peers that announce a large dict and never send hold only their
    /// first window: small dicts still get room, and partial claims stop
    /// once one more couldn't be sure to grow.
    #[tokio::test(start_paused = true)]
    async fn partial_claims_that_never_grow_leave_room_for_small_dicts() {
        let limit = 10_000u64;
        let b = Arc::new(Budget::new(limit as usize));
        let mut liars = Vec::new();
        // Each holds KEY + 100 and could need 4,900 more.
        loop {
            let r = Reservation::new(b.clone());
            let got = tokio::time::timeout(Duration::from_secs(1), r.reserve(100, 5_000)).await;
            if got.is_err() {
                break;
            }
            liars.push(r);
        }
        let n = liars.len() as u64;
        assert!(n >= 2, "{n} admitted");
        let (_, reserved) = b.usage();
        assert_eq!(reserved, n * (KEY + 100));
        let beside = limit - b.floor();
        assert!(
            reserved + 4_900 <= beside,
            "room left beside the floor for any one to grow"
        );
        assert!(reserved + (KEY + 100) + 4_900 > beside, "and no more");
        // One more keeps waiting, held back by its own rule...
        let blocked = Reservation::new(b.clone());
        let blocked_wait = tokio::spawn({
            let blocked = blocked.clone();
            async move { blocked.reserve(100, 5_000).await }
        });
        queued(&b, |s| s.partials.len() == 1).await;
        // ...but holds up neither a small dict, which reserves whole beside
        // them, nor dispatch.
        assert!(
            b.has_room(),
            "a waiting partial claim doesn't stop dispatch"
        );
        let small = Reservation::new(b.clone());
        tokio::time::timeout(Duration::from_secs(1), small.reserve(50, 50))
            .await
            .expect("a small dict isn't held up by the liars");
        assert!(!blocked_wait.is_finished());
        // A liar's deadline ends: the blocked one gets its window.
        drop(liars.pop());
        blocked_wait.await.unwrap();
        drop((liars, small, blocked));
        assert_eq!(used(&b), 0);
    }

    /// No deadlock: partial claims all asking to grow are served one at a
    /// time as the ones ahead finish. A small claim is granted meanwhile.
    #[tokio::test(start_paused = true)]
    async fn growths_are_served_one_by_one_and_always_complete() {
        let (now, total) = (500usize, 2_000usize);
        // Beside the floor, room for three windows and one growth, not a
        // fourth window.
        let beside = 3 * (KEY + now as u64) + (total - now) as u64;
        let limit = 4 * beside.div_ceil(3);
        assert!(limit - limit / 4 < beside + KEY + now as u64);
        let b = Arc::new(Budget::new(limit as usize));
        let mut claims: Vec<Reservation> = (0..3).map(|_| Reservation::new(b.clone())).collect();
        for c in &claims {
            tokio::time::timeout(Duration::from_secs(1), c.reserve(now, total))
                .await
                .expect("three partial claims fit");
        }
        let fourth = Reservation::new(b.clone());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), fourth.reserve(now, total))
                .await
                .is_err(),
            "a fourth couldn't be sure to grow"
        );
        // All three grow: the first fits at once, the others wait for it.
        tokio::time::timeout(Duration::from_secs(1), claims[0].reserve(total, total))
            .await
            .expect("one of the admitted claims can always grow");
        let mut waits: Vec<_> = claims[1..].iter().map(|c| growing(c, total)).collect();
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(waits.iter().all(|w| !w.is_finished()));
        let small = Reservation::new(b.clone());
        tokio::time::timeout(Duration::from_secs(1), small.reserve(1, 1))
            .await
            .expect("a waiting growth doesn't hold a small claim that fits");
        // Each grows once the one before it has ended.
        drop(claims.remove(0));
        for left in [2usize, 1] {
            until("the next growth", async || {
                waits.iter().any(|w| w.is_finished())
            })
            .await;
            assert_eq!(waits.iter().filter(|w| w.is_finished()).count(), 1);
            let i = waits.iter().position(|w| w.is_finished()).expect("one");
            waits.remove(i).await.unwrap();
            assert!(used(&b) <= limit);
            drop(claims.remove(i));
            assert_eq!(claims.len(), left - 1);
        }
        drop((small, fourth));
        assert_eq!(used(&b), 0);
        let s = b.lock();
        assert_eq!((s.partial, s.small, s.grown), (0, 0, 0));
        assert!(s.needs.is_empty() && s.grown_nets.is_empty());
    }

    /// A large dict's first window is admitted only while the largest
    /// growth still needed fits beside the floor: two claims whose growths
    /// would each need the room the other holds aren't both let in, so the
    /// one admitted grows at once and the other follows.
    #[tokio::test(start_paused = true)]
    async fn large_claims_are_admitted_only_while_one_can_grow() {
        let limit = 1_000_000usize;
        let b = Arc::new(Budget::new(limit));
        let (now, total) = (64 << 10, 700_000usize);
        let first = window(&b, 1, now, total).await;
        let second = Reservation::for_peer(b.clone(), Some(net(2)));
        let mut admitted = tokio::spawn({
            let second = second.clone();
            async move { second.reserve(now, total).await }
        });
        queued(&b, |s| s.partials.len() == 1).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            !admitted.is_finished(),
            "beside the first, it couldn't be sure to grow"
        );
        tokio::time::timeout(Duration::from_secs(1), first.reserve(total, total))
            .await
            .expect("the admitted claim grows at once");
        drop(first);
        (&mut admitted).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), second.reserve(total, total))
            .await
            .expect("then the other grows");
        drop(second);
        assert_eq!(used(&b), 0);
    }

    /// A network's partial claims hold at most an eighth of the room
    /// beside the floor. One held back by that waits apart: another
    /// network's claim is let in at once, and it follows when its own
    /// network's claims make room.
    #[tokio::test(start_paused = true)]
    async fn one_networks_partial_claims_keep_to_their_share() {
        let limit = 1_000_000usize;
        let b = Arc::new(Budget::new(limit));
        let share = (limit as u64 - b.floor()) / PARTIAL_NET_SHARE;
        let (now, total) = (40_000usize, 50_000usize);
        let mut mine = Vec::new();
        while b.lock().partial_nets.get(&net(1)).copied().unwrap_or(0) + KEY + (now as u64) <= share
        {
            mine.push(window(&b, 1, now, total).await);
        }
        assert!(mine.len() >= 2, "{} let in", mine.len());
        let next = Reservation::for_peer(b.clone(), Some(net(1)));
        let mut wait = tokio::spawn({
            let next = next.clone();
            async move { next.reserve(now, total).await }
        });
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!wait.is_finished(), "past its network's share");
        {
            let s = b.lock();
            assert!(s.partials.is_empty(), "it waits apart");
            assert_eq!(s.apart[&net(1)].len(), 1, "in its network's queue");
        }
        let other = window(&b, 2, now, total).await;
        drop(mine.pop());
        (&mut wait).await.unwrap();
        drop((mine, next, other));
        assert_eq!(used(&b), 0);
        assert!(b.lock().partial_nets.is_empty());
    }

    /// A partial claim held back by its network's share keeps its place in
    /// the queue: once the share frees, it goes before a younger claim of
    /// another network that heads the queue meanwhile. (It used to queue
    /// behind it, so younger claims could overtake it again and again:
    /// X-pool-past-cap-room.)
    #[tokio::test(start_paused = true)]
    async fn a_claim_held_by_its_networks_share_keeps_its_turn() {
        let b = Arc::new(Budget::new(1_000_000));
        // A fills its network's share; B, from the same network, waits
        // apart.
        let a = window(&b, 1, 60_000, 70_000).await;
        let held = Reservation::for_peer(b.clone(), Some(net(1)));
        let mut wait_b = tokio::spawn({
            let held = held.clone();
            async move { held.reserve(60_000, 70_000).await }
        });
        queued(&b, |s| s.apart.contains_key(&net(1))).await;
        assert!(b.lock().partials.is_empty(), "B waits apart");
        // A grown claim, and C, younger than B, heading the queue, held by
        // the admission rule.
        let d = window(&b, 3, 1_000, 200_000).await;
        d.reserve(200_000, 200_000).await;
        let c = Reservation::for_peer(b.clone(), Some(net(2)));
        let mut wait_c = tokio::spawn({
            let c = c.clone();
            async move { c.reserve(60_000, 760_000).await }
        });
        queued(&b, |s| s.partials.len() == 1).await;
        // A ends: B takes its place back, ahead of C, and is let in.
        drop(a);
        tokio::time::timeout(Duration::from_secs(10), &mut wait_b)
            .await
            .expect("B goes before the younger C")
            .unwrap();
        assert!(!wait_c.is_finished(), "C still waits on its own rule");
        wait_c.abort();
        let _ = (&mut wait_c).await;
        drop((c, held, d));
        assert_eq!(used(&b), 0);
        let s = b.lock();
        assert!(s.partials.is_empty() && s.apart.is_empty() && s.apart_ids.is_empty());
    }

    /// A fetch that ran out of time waiting for room is short of this
    /// server's room only when it was the budget's: not when its own
    /// network's share, or its network's one grown claim, held it back.
    #[tokio::test(start_paused = true)]
    async fn a_wait_for_its_own_networks_share_isnt_the_servers() {
        let wait = Duration::from_secs(1);
        let b = Arc::new(Budget::new(1_000_000));
        let (a, held, waiting) = share_and_one_apart(&b).await;
        assert!(held.waited_out());
        assert!(!held.short_of_room(FailureKind::TimedOut), "its share");
        waiting.abort();
        let _ = waiting.await;
        drop((a, held));

        let grown = window(&b, 1, 1_000, 100_000).await;
        grown.reserve(100_000, 100_000).await;
        let second = window(&b, 1, 1_000, 100_000).await;
        let late = tokio::time::timeout(wait, second.reserve(100_000, 100_000)).await;
        assert!(late.is_err() && second.waited_out());
        assert!(!second.short_of_room(FailureKind::TimedOut), "its network");
        drop(second);
        // Let in late, after such a wait: still its network's.
        let second = window(&b, 1, 1_000, 100_000).await;
        second.late_after(wait);
        let growing = tokio::spawn({
            let second = second.clone();
            async move { second.reserve(100_000, 100_000).await }
        });
        tokio::time::sleep(2 * wait).await;
        drop(grown);
        growing.await.unwrap();
        assert!(second.late() && !second.waited_out());
        assert!(!second.short_of_room(FailureKind::TimedOut), "late");
        drop(second);
        assert_eq!(used(&b), 0);

        // Held back by its network first, then by the budget: still its
        // network's.
        let results = Reservation::new(b.clone());
        results.reserve(300_000, 300_000).await;
        let grown = window(&b, 1, 1_000, 50_000).await;
        grown.reserve(50_000, 50_000).await;
        let second = window(&b, 1, 1_000, 50_000).await;
        let front = window(&b, 2, 1_000, 720_000).await;
        let first = tokio::spawn({
            let front = front.clone();
            async move { front.reserve(720_000, 720_000).await }
        });
        queued(&b, |s| s.growth.len() == 1).await;
        let waiting = tokio::spawn({
            let second = second.clone();
            async move { second.reserve(50_000, 50_000).await }
        });
        tokio::time::sleep(wait).await;
        drop(grown);
        queued(&b, |s| s.growth.len() == 2).await;
        waiting.abort();
        let _ = waiting.await;
        assert!(second.waited_out());
        assert!(
            !second.short_of_room(FailureKind::TimedOut),
            "then the budget"
        );
        first.abort();
        let _ = first.await;
        drop((results, second, front));
        assert_eq!(used(&b), 0);

        let all = Reservation::new(b.clone());
        all.reserve(1_000_000, 1_000_000).await;
        let third = Reservation::for_peer(b.clone(), Some(net(3)));
        let late = tokio::time::timeout(wait, third.reserve(1_000, 100_000)).await;
        assert!(late.is_err());
        assert!(third.short_of_room(FailureKind::TimedOut), "the budget");
        assert!(third.short_of_room(FailureKind::Refused));
    }

    /// Fills network 1's share with one partial claim, A, and has B, from
    /// the same network, wait apart behind it.
    async fn share_and_one_apart(
        b: &Arc<Budget>,
    ) -> (Reservation, Reservation, tokio::task::JoinHandle<()>) {
        let a = window(b, 1, 60_000, 70_000).await;
        let held = Reservation::for_peer(b.clone(), Some(net(1)));
        let wait = tokio::spawn({
            let held = held.clone();
            async move { held.reserve(60_000, 70_000).await }
        });
        queued(b, |s| s.apart.get(&net(1)).is_some_and(|q| q.len() == 1)).await;
        (a, held, wait)
    }

    /// A claim held back by its network's share is woken however the claim
    /// holding the share leaves it: it grows, settles, is dropped, is
    /// dropped while it waits to grow, or runs out its deadline waiting.
    #[tokio::test(start_paused = true)]
    async fn a_held_back_claim_is_woken_however_its_network_frees_its_share() {
        for how in ["grows", "settles", "dropped", "cancelled", "deadline"] {
            let b = Arc::new(Budget::new(1_000_000));
            // A grown claim from another network keeps A's growth waiting
            // for the cancelled and deadline paths: 700,000 doesn't fit
            // beside it and the floor.
            let other = window(&b, 2, 1_000, 100_000).await;
            other.reserve(100_000, 100_000).await;
            let (a, held, mut wait) = share_and_one_apart(&b).await;
            // A grown claim is kept until B is in, so the growth alone wakes
            // B.
            let kept = match how {
                "grows" => {
                    a.reserve(70_000, 70_000).await;
                    Some(a)
                }
                "settles" => {
                    a.settle(a.bytes());
                    drop(a);
                    None
                }
                "dropped" => {
                    drop(a);
                    None
                }
                // A's fetch owns its claim and waits to grow (700,000
                // doesn't fit beside the other grown claim and the floor):
                // it's cancelled, or its own deadline runs out, and the
                // claim is dropped with it, mid-await.
                "cancelled" | "deadline" => {
                    let total = 700_000;
                    let deadline = if how == "cancelled" {
                        Duration::from_secs(3_600)
                    } else {
                        Duration::from_secs(5)
                    };
                    let mut fetch = tokio::spawn(async move {
                        tokio::time::timeout(deadline, a.reserve(total, total))
                            .await
                            .is_err()
                    });
                    queued(&b, |s| s.growth.len() == 1).await;
                    if how == "cancelled" {
                        fetch.abort();
                        assert!((&mut fetch).await.unwrap_err().is_cancelled());
                    } else {
                        let ran_out = tokio::time::timeout(Duration::from_secs(10), &mut fetch)
                            .await
                            .expect("A's deadline runs out")
                            .unwrap();
                        assert!(ran_out, "{how}: A's growth was never granted");
                    }
                    None
                }
                _ => unreachable!(),
            };
            tokio::time::timeout(Duration::from_secs(10), &mut wait)
                .await
                .unwrap_or_else(|_| panic!("{how}: B is woken and let in"))
                .unwrap();
            drop((held, other, kept));
            b.release_held(b.usage().0);
            assert_eq!(used(&b), 0, "{how}");
            let s = b.lock();
            assert!(s.partials.is_empty() && s.apart.is_empty(), "{how}");
        }
    }

    /// A held-back claim dropped while it waits leaves its network's queue
    /// at once: the next claim of that network isn't stuck behind it.
    #[tokio::test(start_paused = true)]
    async fn a_dropped_held_back_claim_leaves_no_dead_head() {
        let b = Arc::new(Budget::new(1_000_000));
        let (a, oldest, wait_oldest) = share_and_one_apart(&b).await;
        let next = Reservation::for_peer(b.clone(), Some(net(1)));
        let mut wait_next = tokio::spawn({
            let next = next.clone();
            async move { next.reserve(60_000, 70_000).await }
        });
        queued(&b, |s| s.apart.get(&net(1)).is_some_and(|q| q.len() == 2)).await;
        // The oldest held-back claim is cancelled and dropped.
        wait_oldest.abort();
        let _ = wait_oldest.await;
        drop(oldest);
        assert_eq!(b.lock().apart[&net(1)].len(), 1, "it left at once");
        // The share frees: the next claim of the network goes.
        drop(a);
        tokio::time::timeout(Duration::from_secs(10), &mut wait_next)
            .await
            .expect("the next claim of the network goes")
            .unwrap();
        drop(next);
        assert_eq!(used(&b), 0);
        let s = b.lock();
        assert!(s.partials.is_empty() && s.apart.is_empty() && s.apart_ids.is_empty());
    }

    /// A network's oldest held-back claim goes first once its share frees,
    /// however its younger claims wake.
    #[tokio::test(start_paused = true)]
    async fn a_networks_oldest_held_back_claim_goes_first() {
        let b = Arc::new(Budget::new(1_000_000));
        let (a, oldest, mut wait_oldest) = share_and_one_apart(&b).await;
        let mut younger = Vec::new();
        for n in 2..=5 {
            let r = Reservation::for_peer(b.clone(), Some(net(1)));
            let wait = tokio::spawn({
                let r = r.clone();
                async move { r.reserve(60_000, 70_000).await }
            });
            queued(&b, |s| s.apart.get(&net(1)).is_some_and(|q| q.len() == n)).await;
            younger.push((r, wait));
        }
        drop(a);
        tokio::time::timeout(Duration::from_secs(10), &mut wait_oldest)
            .await
            .expect("the oldest goes")
            .unwrap();
        // It fills the share again: every younger claim still waits apart.
        queued(&b, |s| s.apart.get(&net(1)).is_some_and(|q| q.len() == 4)).await;
        assert!(younger.iter().all(|(_, w)| !w.is_finished()));
        drop(oldest);
        for (r, mut wait) in younger {
            tokio::time::timeout(Duration::from_secs(10), &mut wait)
                .await
                .expect("each younger claim goes in turn")
                .unwrap();
            drop(r);
        }
        assert_eq!(used(&b), 0);
        let s = b.lock();
        assert!(s.partials.is_empty() && s.apart.is_empty() && s.apart_ids.is_empty());
    }

    /// A younger claim of a network waits behind the network's older
    /// held-back claim, even one small enough for what's left of the share:
    /// a stream of small claims from its own network can't keep it out.
    #[tokio::test(start_paused = true)]
    async fn a_younger_claim_waits_behind_its_networks_held_back_one() {
        let b = Arc::new(Budget::new(1_000_000));
        // 40,000 of the 93,750 share is held: 60,000 more is past it,
        // 20,000 more isn't.
        let a = window(&b, 1, 40_000, 50_000).await;
        let older = Reservation::for_peer(b.clone(), Some(net(1)));
        let mut wait_older = tokio::spawn({
            let older = older.clone();
            async move { older.reserve(60_000, 70_000).await }
        });
        queued(&b, |s| s.apart.contains_key(&net(1))).await;
        let younger = Reservation::for_peer(b.clone(), Some(net(1)));
        let mut wait_younger = tokio::spawn({
            let younger = younger.clone();
            async move { younger.reserve(20_000, 30_000).await }
        });
        queued(&b, |s| s.apart.get(&net(1)).is_some_and(|q| q.len() == 2)).await;
        assert!(!wait_younger.is_finished(), "it waits its turn");
        drop(a);
        tokio::time::timeout(Duration::from_secs(10), &mut wait_older)
            .await
            .expect("the older goes first")
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), &mut wait_younger)
            .await
            .expect("then the younger, beside it in the share")
            .unwrap();
        drop((older, younger));
        assert_eq!(used(&b), 0);
        let s = b.lock();
        assert!(s.partials.is_empty() && s.apart.is_empty() && s.apart_ids.is_empty());
    }

    /// Polls `f` once, in this task: whether it's done.
    async fn polled_ready<F: std::future::Future + Unpin>(f: &mut F) -> bool {
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::pin::Pin::new(&mut *f).poll(cx).is_ready())
        })
        .await
    }

    /// Once its network's share frees, an older held-back claim heads the
    /// queue whichever waiter looks first: a younger head from another
    /// network, polled before the held-back claim's task runs, still waits.
    #[tokio::test(start_paused = true)]
    async fn an_older_held_back_claim_goes_first_whoever_looks_first() {
        let b = Arc::new(Budget::new(1_000_000));
        let results = Reservation::new(b.clone());
        results.reserve(900_000, 900_000).await;
        results.settle(results.bytes());
        drop(results);
        let (a, older, mut wait_older) = share_and_one_apart(&b).await;
        // C, from network 2 and younger, heads the queue and lacks room.
        let c = Reservation::for_peer(b.clone(), Some(net(2)));
        let mut c_wait = Box::pin(c.reserve(60_000, 70_000));
        assert!(!polled_ready(&mut c_wait).await, "C lacks room");
        assert_eq!(b.lock().head(), Some(c.0.id));
        // The share frees and C looks first, before B's task has run.
        drop(a);
        assert!(
            !polled_ready(&mut c_wait).await,
            "C waits behind the older B"
        );
        assert_eq!(b.lock().head(), Some(older.0.id));
        tokio::time::timeout(Duration::from_secs(10), &mut wait_older)
            .await
            .expect("B goes first")
            .unwrap();
        drop(c_wait);
        drop((c, older));
        b.release_held(b.usage().0);
        assert_eq!(used(&b), 0);
        let s = b.lock();
        assert!(s.partials.is_empty() && s.apart.is_empty() && s.apart_ids.is_empty());
    }

    /// A younger claim of a network that was already queued doesn't pass
    /// its network's older claim when the share holds that one back at the
    /// head: it waits apart behind it, though it would fit.
    #[tokio::test(start_paused = true)]
    async fn a_queued_younger_claim_does_not_pass_its_networks_older_one() {
        let b = Arc::new(Budget::new(1_000_000));
        let results = Reservation::new(b.clone());
        results.reserve(960_000, 960_000).await;
        results.settle(results.bytes());
        drop(results);
        // P, O and Y, all from network 1, queue in that order behind the
        // held results.
        let mut waits = Vec::new();
        for want in [40_000, 60_000, 20_000] {
            let r = Reservation::for_peer(b.clone(), Some(net(1)));
            let wait = tokio::spawn({
                let r = r.clone();
                async move { r.reserve(want, want + 10_000).await }
            });
            let n = waits.len() + 1;
            queued(&b, |s| s.partials.len() == n).await;
            waits.push((r, wait));
        }
        // Room for P and then Y, not O: P goes, and O, past the share
        // beside P, is held back; Y, younger, waits behind it.
        b.release_held(50_000);
        let (p, mut wait_p) = waits.remove(0);
        tokio::time::timeout(Duration::from_secs(10), &mut wait_p)
            .await
            .expect("P goes")
            .unwrap();
        queued(&b, |s| s.apart.get(&net(1)).is_some_and(|q| q.len() == 2)).await;
        let (y, wait_y) = waits.pop().unwrap();
        let (o, wait_o) = waits.pop().unwrap();
        assert!(!wait_y.is_finished(), "Y doesn't pass O");
        // P ends: O goes, then Y.
        drop(p);
        b.release_held(b.usage().0);
        for (what, wait) in [("O", wait_o), ("Y", wait_y)] {
            tokio::time::timeout(Duration::from_secs(10), wait)
                .await
                .unwrap_or_else(|_| panic!("{what} goes"))
                .unwrap();
        }
        drop((o, y));
        assert_eq!(used(&b), 0);
        let s = b.lock();
        assert!(s.partials.is_empty() && s.apart.is_empty() && s.apart_ids.is_empty());
    }

    /// A held-back claim that takes its place back at the head, ahead of a
    /// claim that only lacked room, ends that one's precedence: whole
    /// claims go again while the new head waits on its own rule.
    #[tokio::test(start_paused = true)]
    async fn a_claim_back_at_the_head_ends_anothers_precedence() {
        let limit = 1_000_000;
        let b = Arc::new(Budget::new(limit));
        // Finished results fill most of the budget.
        let results = Reservation::new(b.clone());
        results.reserve(900_000, 900_000).await;
        results.settle(results.bytes());
        drop(results);
        // A holds network 1's share; B, from network 1, waits apart, and
        // needs more beside the floor than there is.
        let a = window(&b, 1, 60_000, 70_000).await;
        let b_claim = Reservation::for_peer(b.clone(), Some(net(1)));
        let wait_b = tokio::spawn({
            let r = b_claim.clone();
            async move { r.reserve(60_000, 760_000).await }
        });
        queued(&b, |s| s.apart.contains_key(&net(1))).await;
        // C, from network 2 and younger, heads the queue and only lacks
        // room.
        let c = Reservation::for_peer(b.clone(), Some(net(2)));
        let wait_c = tokio::spawn({
            let r = c.clone();
            async move { r.reserve(60_000, 70_000).await }
        });
        queued(&b, |s| s.starved.is_some()).await;
        // A grows, freeing network 1's share: B takes its place back ahead
        // of C, and waits on its own rule.
        a.reserve(70_000, 70_000).await;
        queued(&b, |s| {
            s.head() == Some(b_claim.0.id) && s.starved.is_none()
        })
        .await;
        // A small whole claim goes, which C's precedence would have kept
        // out.
        let small = Reservation::new(b.clone());
        tokio::time::timeout(Duration::from_secs(10), small.reserve(20_000, 20_000))
            .await
            .expect("whole claims go again");
        for wait in [wait_b, wait_c] {
            wait.abort();
            let _ = wait.await;
        }
        drop((a, b_claim, c, small));
        b.release_held(b.usage().0);
        assert_eq!(used(&b), 0);
        let s = b.lock();
        assert!(s.partials.is_empty() && s.apart.is_empty() && s.starved.is_none());
    }

    /// One network flooding partial claims past its share holds up no other
    /// network's claim: those are let in at once.
    #[tokio::test(start_paused = true)]
    async fn a_flooding_network_holds_up_no_other() {
        let b = Arc::new(Budget::new(1_000_000));
        let a = window(&b, 1, 60_000, 70_000).await;
        let mut flood = Vec::new();
        for _ in 0..200 {
            let r = Reservation::for_peer(b.clone(), Some(net(1)));
            let wait = tokio::spawn({
                let r = r.clone();
                async move { r.reserve(60_000, 70_000).await }
            });
            flood.push((r, wait));
        }
        queued(&b, |s| s.apart.get(&net(1)).is_some_and(|q| q.len() == 200)).await;
        let mut others = Vec::new();
        for n in 2..=6 {
            others.push(window(&b, n, 60_000, 70_000).await);
        }
        assert!(
            b.lock().partials.is_empty(),
            "nothing queues behind the flood"
        );
        for (_, wait) in &flood {
            wait.abort();
        }
        for (r, wait) in flood {
            let _ = wait.await;
            drop(r);
        }
        drop((a, others));
        assert_eq!(used(&b), 0);
        let s = b.lock();
        assert!(s.partials.is_empty() && s.apart.is_empty() && s.apart_ids.is_empty());
    }

    /// An unproven claim's announced size doesn't count toward admission:
    /// a first window that hasn't completed doesn't keep another network's
    /// first window out. Once a claim has its window in and asks to grow,
    /// its need counts until it has grown.
    #[tokio::test(start_paused = true)]
    async fn an_unproven_claims_size_does_not_hold_up_admission() {
        let b = Arc::new(Budget::new(1_000_000));
        let beside = (1_000_000 - b.floor()) as usize;
        // A claim announcing nearly all the room beside the floor, whose
        // window hasn't come.
        let unproven = window(&b, 1, 1_000, beside - 1_500).await;
        // Another network's first window is let in beside it.
        let other = window(&b, 2, 10_000, 100_000).await;
        // It proves itself: asks to grow, and waits for the other's window
        // to leave the room it needs.
        let mut grow = growing(&unproven, beside - 1_500);
        queued(&b, |s| !s.growth.is_empty()).await;
        assert_eq!(b.lock().largest_need(), (beside - 2_500) as u64);
        drop(other);
        (&mut grow).await.unwrap();
        // Grown, it needs nothing more.
        assert_eq!(b.lock().largest_need(), 0);
        drop(unproven);
        assert_eq!(used(&b), 0);
        assert!(b.lock().needs.is_empty());
    }

    /// Two large claims whose windows are both in, the first unable to
    /// grow while the second's window is held: the second, queued behind
    /// it, grows first, and the first grows once the second has ended.
    #[tokio::test(start_paused = true)]
    async fn a_growth_passes_a_front_its_own_window_blocks() {
        let b = Arc::new(Budget::new(1_000_000));
        let front = window(&b, 1, 64 << 10, 698_698).await;
        let behind = window(&b, 2, 64 << 10, 666_029).await;
        let mut wait = growing(&front, 698_698);
        queued(&b, |s| s.growth.len() == 1).await;
        tokio::time::timeout(Duration::from_secs(1), behind.reserve(666_029, 666_029))
            .await
            .expect("the claim behind passes the front its window blocks");
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!wait.is_finished(), "the front waits for it to end");
        drop(behind);
        tokio::time::timeout(Duration::from_secs(1), &mut wait)
            .await
            .expect("the front grows once it has ended")
            .unwrap();
        drop(front);
        assert_eq!(used(&b), 0);
    }

    /// A front that has been passed grows as soon as the growths that
    /// passed it end, ahead of a growth that asked later.
    #[tokio::test(start_paused = true)]
    async fn a_passed_front_grows_before_later_growths() {
        let b = Arc::new(Budget::new(1_000_000));
        let front = window(&b, 1, 64 << 10, 698_698).await;
        let passer = window(&b, 2, 64 << 10, 666_029).await;
        let later = window(&b, 3, 1_000, 20_000).await;
        let mut wait = growing(&front, 698_698);
        queued(&b, |s| s.growth.len() == 1).await;
        tokio::time::timeout(Duration::from_secs(1), passer.reserve(666_029, 666_029))
            .await
            .expect("the claim behind passes the front its window blocks");
        let mut after = growing(&later, 20_000);
        queued(&b, |s| s.growth.len() == 2).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!after.is_finished(), "it doesn't pass the front");
        drop(passer);
        tokio::time::timeout(Duration::from_secs(1), &mut wait)
            .await
            .expect("the front grows first")
            .unwrap();
        assert!(!after.is_finished(), "the later growth still waits");
        drop(front);
        tokio::time::timeout(Duration::from_secs(1), &mut after)
            .await
            .expect("then the later one grows")
            .unwrap();
        drop(later);
        assert_eq!(used(&b), 0);
    }

    /// A front passed by a claim of its own network keeps its place: that
    /// grown claim holds it back, but a growth that asked later doesn't go
    /// ahead of it. A worker's budget, so one network has room for two
    /// first windows.
    #[tokio::test(start_paused = true)]
    async fn a_front_passed_by_its_own_network_keeps_its_place() {
        let b = Arc::new(Budget::new(4 << 20));
        let within = Duration::from_secs(1);
        let front = window(&b, 1, 64 << 10, 3_100_000).await;
        let passer = window(&b, 1, 64 << 10, 2_000_000).await;
        let later = window(&b, 3, 1_000, 20_000).await;
        let mut wait = growing(&front, 3_100_000);
        queued(&b, |s| s.growth.len() == 1).await;
        tokio::time::timeout(within, passer.reserve(2_000_000, 2_000_000))
            .await
            .expect("the claim behind passes the front its window blocks");
        let mut after = growing(&later, 20_000);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!after.is_finished(), "it doesn't pass the front");
        assert_eq!(
            b.lock().growth.front().map(|g| g.0),
            Some(front.0.id),
            "the front keeps its place"
        );
        drop(passer);
        tokio::time::timeout(within, &mut wait)
            .await
            .expect("the front grows first")
            .unwrap();
        assert!(!after.is_finished(), "the later growth still waits");
        drop(front);
        tokio::time::timeout(within, &mut after)
            .await
            .expect("then the later one grows")
            .unwrap();
        drop(later);
        assert_eq!(used(&b), 0);
    }

    /// A front whose network's claim was ahead of it in the queue, and grew
    /// in its own turn, wasn't passed: held back by that grown claim, it
    /// waits apart and holds up no other network's growth.
    #[tokio::test(start_paused = true)]
    async fn a_front_held_by_its_networks_earlier_claim_waits_apart() {
        let b = Arc::new(Budget::new(4 << 20));
        let within = Duration::from_secs(1);
        // Results the consumer hasn't taken stall every growth.
        let results = Reservation::for_peer(b.clone(), Some(net(100)));
        tokio::time::timeout(within, results.reserve(3_300_000, 3_300_000))
            .await
            .expect("alone, it fits");
        results.settle(results.bytes());
        drop(results);
        let earlier = window(&b, 1, 64 << 10, 1_000_000).await;
        let front = window(&b, 1, 64 << 10, 300_000).await;
        let other = window(&b, 3, 1_000, 20_000).await;
        let mut first = growing(&earlier, 1_000_000);
        queued(&b, |s| s.growth.len() == 1).await;
        let mut wait = growing(&front, 300_000);
        queued(&b, |s| s.growth.len() == 2).await;
        let mut after = growing(&other, 20_000);
        queued(&b, |s| s.growth.len() == 3).await;
        // The consumer takes the results: the earlier claim grows in turn.
        let (held, _) = b.usage();
        b.release_held(held);
        tokio::time::timeout(within, &mut first)
            .await
            .expect("the earlier claim grows in its turn")
            .unwrap();
        tokio::time::timeout(within, &mut after)
            .await
            .expect("another network's growth isn't held up")
            .unwrap();
        assert!(
            !wait.is_finished(),
            "held back by its network's grown claim"
        );
        drop(earlier);
        tokio::time::timeout(within, &mut wait)
            .await
            .expect("it grows once that claim ends")
            .unwrap();
        drop((front, other));
        assert_eq!(used(&b), 0);
    }

    /// A front held back by the grown claims' cap isn't passed, even by a
    /// smaller growth that would fit: it keeps its turn until grown claims
    /// end, and then grows first.
    #[tokio::test(start_paused = true)]
    async fn a_front_held_by_the_cap_is_not_passed() {
        let b = Arc::new(Budget::new(1_000_000));
        let within = Duration::from_secs(1);
        let grown = window(&b, 9, 1_000, 400_000).await;
        grown.reserve(400_000, 400_000).await;
        let front = window(&b, 1, 64 << 10, 300_000).await;
        let behind = window(&b, 2, 64 << 10, 90_000).await;
        // Past the cap beside the grown claim, and short of room beside
        // the floor by less than the window behind it; the claim behind
        // would fit under the cap.
        let mut wait = growing(&front, 300_000);
        queued(&b, |s| s.growth.len() == 1).await;
        let mut after = growing(&behind, 90_000);
        queued(&b, |s| s.growth.len() == 2).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!after.is_finished(), "a capped front isn't passed");
        drop(grown);
        tokio::time::timeout(within, &mut wait)
            .await
            .expect("the front grows once the grown claim ends")
            .unwrap();
        tokio::time::timeout(within, &mut after)
            .await
            .expect("then the one behind")
            .unwrap();
        drop((front, behind));
        assert_eq!(used(&b), 0);
    }

    /// A front that can grow isn't passed in the moment before it asks
    /// again: a growth behind it goes ahead only while the front is short
    /// of room.
    #[tokio::test(start_paused = true)]
    async fn a_front_with_room_is_not_passed() {
        use std::task::{Context, Waker};
        let b = Arc::new(Budget::new(1_000_000));
        let front = window(&b, 1, 64 << 10, 698_698).await;
        let blocker = window(&b, 2, 64 << 10, 666_029).await;
        let later = window(&b, 3, 1_000, 20_000).await;
        let mut wait = growing(&front, 698_698);
        queued(&b, |s| s.growth.len() == 1).await;
        // The blocking window ends: the front now has room, but hasn't
        // asked again yet. The later growth, asking first, waits.
        drop(blocker);
        {
            let mut asked = std::pin::pin!(later.reserve(20_000, 20_000));
            let first = asked.as_mut().poll(&mut Context::from_waker(Waker::noop()));
            assert!(first.is_pending(), "it doesn't pass a front with room");
            tokio::time::timeout(Duration::from_secs(1), &mut wait)
                .await
                .expect("the front grows")
                .unwrap();
            // Grown past the cap, the front is fetched before the later
            // one may grow.
            drop(front);
            tokio::time::timeout(Duration::from_secs(1), asked)
                .await
                .expect("then the later one");
        }
        drop(later);
        assert_eq!(used(&b), 0);
    }

    /// While a growth waits, a first window that leaves the front room to
    /// grow is let in. It doesn't delay the front, and never passes it.
    #[tokio::test(start_paused = true)]
    async fn a_window_let_in_during_a_wait_does_not_delay_the_front() {
        let b = Arc::new(Budget::new(1_000_000));
        // A grown claim keeps the front past the cap: it waits for it.
        let grown = window(&b, 9, 1_000, 300_000).await;
        grown.reserve(300_000, 300_000).await;
        let front = window(&b, 1, 64 << 10, 300_000).await;
        let mut wait = growing(&front, 300_000);
        queued(&b, |s| s.growth.len() == 1).await;
        // A small large-dict window still fits beside the front's growth.
        let during = window(&b, 2, 1_000, 50_000).await;
        let mut after = growing(&during, 50_000);
        queued(&b, |s| s.growth.len() == 2).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!after.is_finished(), "it doesn't pass the front");
        drop(grown);
        tokio::time::timeout(Duration::from_secs(1), &mut wait)
            .await
            .expect("the front grows at once")
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), &mut after)
            .await
            .expect("then the window let in during the wait")
            .unwrap();
        drop((front, during));
        assert_eq!(used(&b), 0);
    }

    /// While a growth waits, a first window that would take room the
    /// front's growth needs stays out until the front has grown.
    #[tokio::test(start_paused = true)]
    async fn a_window_that_takes_the_fronts_room_stays_out() {
        let b = Arc::new(Budget::new(1_000_000));
        let grown = window(&b, 9, 1_000, 300_000).await;
        grown.reserve(300_000, 300_000).await;
        let front = window(&b, 1, 64 << 10, 450_000).await;
        let mut wait = growing(&front, 450_000);
        queued(&b, |s| s.growth.len() == 1).await;
        let late = Reservation::for_peer(b.clone(), Some(net(2)));
        let mut admitted = tokio::spawn({
            let late = late.clone();
            async move { late.reserve(1_000, 50_000).await }
        });
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!admitted.is_finished(), "it would take the front's room");
        drop(grown);
        (&mut wait).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), &mut admitted)
            .await
            .expect("let in once the front has grown")
            .unwrap();
        drop((front, late));
        assert_eq!(used(&b), 0);
    }

    /// A front that can be passed isn't starved by claims that keep
    /// coming: no new first window that would take its room is let in
    /// while it waits, at most the claims whose windows were in pass it,
    /// and it grows as soon as they end.
    #[tokio::test(start_paused = true)]
    async fn a_passable_front_is_not_starved() {
        let b = Arc::new(Budget::new(1_000_000));
        let front = window(&b, 1, 64 << 10, 698_698).await;
        let passer = window(&b, 2, 64 << 10, 666_029).await;
        let mut wait = growing(&front, 698_698);
        queued(&b, |s| s.growth.len() == 1).await;
        tokio::time::timeout(Duration::from_secs(1), passer.reserve(666_029, 666_029))
            .await
            .expect("the claim behind passes the front its window blocks");
        // New claims keep asking for first windows while it waits.
        let mut arrivals = Vec::new();
        for n in 0..20u8 {
            let r = Reservation::for_peer(b.clone(), Some(net(10 + n)));
            arrivals.push((
                r.clone(),
                tokio::spawn(async move { r.reserve(1_000, 100_000).await }),
            ));
            tokio::time::sleep(Duration::from_millis(200)).await;
            let s = b.lock();
            let w = s.wait.as_ref().expect("the front waits");
            assert!(
                w.admitted.is_empty(),
                "no window let in that takes its room"
            );
            assert!(w.passes <= w.before);
        }
        assert!(arrivals.iter().all(|(_, h)| !h.is_finished()));
        drop(passer);
        tokio::time::timeout(Duration::from_secs(1), &mut wait)
            .await
            .expect("the front grows as soon as its passer ends")
            .unwrap();
        drop(front);
        for (r, h) in arrivals {
            tokio::time::timeout(Duration::from_secs(1), h)
                .await
                .expect("the arrivals follow")
                .unwrap();
            drop(r);
        }
        assert_eq!(used(&b), 0);
    }

    fn net(n: u8) -> Net {
        net_of(IpAddr::from([198, 51, n, 1])).network()
    }

    /// A partial claim of `window` bytes, of `total`, from network `n`.
    async fn window(b: &Arc<Budget>, n: u8, window: usize, total: usize) -> Reservation {
        let r = Reservation::for_peer(b.clone(), Some(net(n)));
        tokio::time::timeout(Duration::from_secs(1), r.reserve(window, total))
            .await
            .expect("the window fits");
        r
    }

    fn growing(r: &Reservation, total: usize) -> tokio::task::JoinHandle<()> {
        let r = r.clone();
        tokio::spawn(async move { r.reserve(total, total).await })
    }

    /// Room for a large claim in net `n`: its window waits `first` behind
    /// a whole claim, then its growth waits `then` behind another.
    async fn room_after(b: &Arc<Budget>, n: u8, first: Duration, then: Duration) -> Reservation {
        let (now, total) = (64 << 10, 400_000usize);
        let within = Duration::from_secs(10);
        let blocker = Reservation::for_peer(b.clone(), Some(net(100)));
        tokio::time::timeout(within, blocker.reserve(700_000, 700_000))
            .await
            .expect("alone, it fits");
        let r = Reservation::for_peer(b.clone(), Some(net(n)));
        let mut admitted = tokio::spawn({
            let r = r.clone();
            async move { r.reserve(now, total).await }
        });
        tokio::time::sleep(first).await;
        assert!(!admitted.is_finished(), "no room beside the blocker");
        drop(blocker);
        tokio::time::timeout(within, &mut admitted)
            .await
            .expect("let in once the blocker ends")
            .unwrap();
        let blocker = Reservation::for_peer(b.clone(), Some(net(101)));
        let mut grows = growing(&r, total);
        tokio::time::timeout(within, blocker.reserve(500_000, 500_000))
            .await
            .expect("the second blocker fits");
        tokio::time::sleep(then).await;
        assert!(!grows.is_finished(), "no room to grow beside the blocker");
        drop(blocker);
        tokio::time::timeout(within, &mut grows)
            .await
            .expect("grows once the blocker ends")
            .unwrap();
        r
    }

    /// Fetches for a late-room test: the hog's takes most of the budget
    /// for 6 s; the others' windows wait behind it, then grow and time
    /// out, those from `behind_ip` after falling behind their pace.
    struct LateRoom {
        hog: InfoHash,
        behind_ip: std::net::IpAddr,
    }

    impl Fetcher for LateRoom {
        fn fetch(
            &self,
            _: SocketAddr,
            _: InfoHash,
        ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
            Box::pin(async { Err(FailureKind::Unreachable) })
        }

        fn fetch_reserving(
            &self,
            peer: SocketAddr,
            key: InfoHash,
            reservation: Reservation,
        ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
            let (hog, behind) = (key == self.hog, peer.ip() == self.behind_ip);
            Box::pin(async move {
                if hog {
                    reservation.reserve(700_000, 700_000).await;
                    tokio::time::sleep(Duration::from_secs(6)).await;
                    return Err(FailureKind::Invalid);
                }
                let total = 400_000;
                reservation.reserve(64 << 10, total).await;
                reservation.reserve(total, total).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                if behind {
                    reservation.behind();
                }
                Err(FailureKind::TimedOut)
            })
        }
    }

    /// A fetch whose room came late and whose peer then timed out isn't
    /// charged: counted as late, the key is tried again. One whose peer
    /// fell behind its pace is charged as the timeout it is, however late
    /// its room came.
    #[tokio::test(start_paused = true)]
    async fn a_late_room_spares_the_peer_unless_it_fell_behind() {
        let hog = InfoHash([1; 20]);
        let (spared, charged) = (InfoHash([2; 20]), InfoHash([3; 20]));
        let peer = |n: u8| SocketAddr::from(([198, 51, n, 1], 6881));
        let (disc_tx, discoveries) = mpsc::channel(16);
        let (out_tx, _out) = mpsc::channel(16);
        let (stop, shutdown) = Shutdown::new();
        let (handle, task) = spawn(
            PoolConfig {
                max_held_bytes: 1_000_000,
                max_attempts: 1,
                retry_backoff: Duration::from_secs(600),
                ..PoolConfig::default()
            },
            Arc::new(LateRoom {
                hog,
                behind_ip: peer(3).ip(),
            }),
            PoolIo {
                discoveries,
                peer_finders: Vec::new(),
                out: out_tx,
                funnel: Arc::new(crate::FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            Vec::new(),
        );
        let source = SourceId::new(0).unwrap();
        for (n, k) in [(1, hog), (2, spared), (3, charged)] {
            disc_tx
                .send(Discovery {
                    source,
                    found: crate::Found::key(k, 0).with_peers(vec![peer(n)]),
                    at: 1_700_000_000,
                    reply: false,
                })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let stats = handle.stats();
        until("both late fetches ended", async || {
            handle.queued().await;
            stats.late_waits.load(Ordering::Relaxed) + stats.failure_count(FailureKind::TimedOut)
                >= 2
        })
        .await;
        assert_eq!(
            stats.late_waits.load(Ordering::Relaxed),
            1,
            "the one still sending"
        );
        assert_eq!(
            stats.failure_count(FailureKind::TimedOut),
            1,
            "the one that fell behind"
        );
        stop.send(true).unwrap();
        let left = task.await.unwrap();
        assert!(
            left.iter().any(|q| q.info_hash == spared),
            "spared, it waits to be tried again"
        );
    }

    /// A credited retry's growth goes behind the front, behind credited
    /// growths already waiting, and ahead of growths without credit.
    #[tokio::test(start_paused = true)]
    async fn a_credited_growth_goes_ahead_of_uncredited_ones_but_not_the_front() {
        let b = Arc::new(Budget::new(4 << 20));
        let within = Duration::from_secs(1);
        // Results the consumer hasn't taken: every growth waits, and none
        // is short by so little that the windows behind the front could
        // let it pass.
        let results = Reservation::for_peer(b.clone(), Some(net(100)));
        tokio::time::timeout(within, results.reserve(4_000_000, 4_000_000))
            .await
            .expect("alone, it fits");
        results.settle(results.bytes());
        drop(results);
        let claim = |n: u8, credit: bool| {
            let b = b.clone();
            async move {
                let r = Reservation::for_retry(b.clone(), Some(net(n)), credit);
                tokio::time::timeout(within, r.reserve(1_000, 300_000))
                    .await
                    .expect("the window fits");
                r
            }
        };
        let (front, plain) = (claim(1, false).await, claim(2, false).await);
        let (first, second) = (claim(3, true).await, claim(4, true).await);
        let mut waits = Vec::new();
        for r in [&front, &plain, &first, &second] {
            waits.push(growing(r, 300_000));
            let n = waits.len();
            queued(&b, |s| s.growth.len() == n).await;
        }
        let order: Vec<u64> = b.lock().growth.iter().map(|g| g.0).collect();
        assert_eq!(
            order,
            [front.0.id, first.0.id, second.0.id, plain.0.id],
            "front, then the credited in turn, then the rest"
        );
        // The consumer takes the results: they all grow, in that order.
        let (held, _) = b.usage();
        b.release_held(held);
        for w in waits {
            tokio::time::timeout(within, w)
                .await
                .expect("it grows")
                .unwrap();
        }
        drop((front, plain, first, second));
        assert_eq!(used(&b), 0);
    }

    /// A credited growth doesn't go ahead of a front passed by its own
    /// network, which keeps its place.
    #[tokio::test(start_paused = true)]
    async fn a_credited_growth_does_not_displace_a_passed_front() {
        let b = Arc::new(Budget::new(4 << 20));
        let within = Duration::from_secs(1);
        let front = window(&b, 1, 64 << 10, 3_100_000).await;
        let passer = window(&b, 1, 64 << 10, 2_000_000).await;
        let later = Reservation::for_retry(b.clone(), Some(net(3)), true);
        tokio::time::timeout(within, later.reserve(1_000, 20_000))
            .await
            .expect("the window fits");
        let mut wait = growing(&front, 3_100_000);
        queued(&b, |s| s.growth.len() == 1).await;
        tokio::time::timeout(within, passer.reserve(2_000_000, 2_000_000))
            .await
            .expect("the claim behind passes the front its window blocks");
        let mut after = growing(&later, 20_000);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!after.is_finished(), "credit doesn't pass the front");
        assert_eq!(b.lock().growth.front().map(|g| g.0), Some(front.0.id));
        drop(passer);
        tokio::time::timeout(within, &mut wait)
            .await
            .expect("the front grows first")
            .unwrap();
        drop(front);
        tokio::time::timeout(within, &mut after)
            .await
            .expect("then the credited one")
            .unwrap();
        drop(later);
        assert_eq!(used(&b), 0);
    }

    /// The late threshold follows the fetch's timeout: at a 30 s timeout,
    /// half of it, so a room 8 s late isn't late and one 16 s late is.
    #[tokio::test(start_paused = true)]
    async fn the_late_threshold_follows_the_fetch_timeout() {
        let b = Arc::new(Budget::new(1_000_000));
        let within = Duration::from_secs(20);
        for (wait, late) in [(8, false), (16, true)] {
            let blocker = Reservation::for_peer(b.clone(), Some(net(100)));
            blocker.reserve(700_000, 700_000).await;
            let r = Reservation::for_peer(b.clone(), Some(net(1)));
            r.late_after(Duration::from_secs(30) / 2);
            let mut admitted = tokio::spawn({
                let r = r.clone();
                async move { r.reserve(64 << 10, 400_000).await }
            });
            tokio::time::sleep(Duration::from_secs(wait)).await;
            assert!(!admitted.is_finished(), "no room beside the blocker");
            drop(blocker);
            tokio::time::timeout(within, &mut admitted)
                .await
                .expect("let in once the blocker ends")
                .unwrap();
            tokio::time::timeout(within, r.reserve(400_000, 400_000))
                .await
                .expect("it grows at once");
            assert_eq!(r.late(), late, "after {wait} s");
            drop(r);
        }
        assert_eq!(used(&b), 0);
    }

    /// The real fetcher sets each reservation's late threshold to half its
    /// own timeout.
    #[tokio::test]
    async fn the_peer_wire_fetcher_sets_the_late_threshold_from_its_timeout() {
        let fetcher = PeerWireFetcher(FetchOptions {
            timeout: Duration::from_secs(30),
            ..FetchOptions::default()
        });
        let r = Reservation::new(Arc::new(Budget::new(1_000_000)));
        // Building the fetch is enough: it's never run.
        let _fetch = fetcher.fetch_reserving(
            SocketAddr::from(([192, 0, 2, 1], 6881)),
            InfoHash([1; 20]),
            r.clone(),
        );
        assert_eq!(r.0.late_room_ms.load(Ordering::Relaxed), 15_000);
    }

    /// Fetches whose every growth comes late and then times out.
    struct AlwaysLate(Arc<std::sync::atomic::AtomicUsize>);

    impl Fetcher for AlwaysLate {
        fn fetch(
            &self,
            _: SocketAddr,
            _: InfoHash,
        ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
            Box::pin(async { Err(FailureKind::Unreachable) })
        }

        fn fetch_reserving(
            &self,
            _: SocketAddr,
            _: InfoHash,
            reservation: Reservation,
        ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
            let tries = self.0.clone();
            Box::pin(async move {
                tries.fetch_add(1, Ordering::SeqCst);
                reservation.late_after(Duration::ZERO);
                reservation.reserve(64 << 10, 400_000).await;
                reservation.reserve(400_000, 400_000).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                Err(FailureKind::TimedOut)
            })
        }
    }

    /// A key has `LATE_WAITS_FREE` late timeouts uncharged; the next is
    /// charged, and the key ends once its attempts are used.
    #[tokio::test(start_paused = true)]
    async fn the_late_allowance_is_spent_and_then_charged() {
        let key = InfoHash([7; 20]);
        let peer = SocketAddr::from(([198, 51, 1, 1], 6881));
        let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (disc_tx, discoveries) = mpsc::channel(4);
        let (out_tx, _out) = mpsc::channel(4);
        let (stop, shutdown) = Shutdown::new();
        let (handle, task) = spawn(
            PoolConfig {
                max_held_bytes: 1_000_000,
                max_attempts: 1,
                retry_backoff: Duration::from_millis(100),
                ..PoolConfig::default()
            },
            Arc::new(AlwaysLate(tries.clone())),
            PoolIo {
                discoveries,
                peer_finders: Vec::new(),
                out: out_tx,
                funnel: Arc::new(crate::FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            Vec::new(),
        );
        disc_tx
            .send(Discovery {
                source: SourceId::new(0).unwrap(),
                found: crate::Found::key(key, 0).with_peers(vec![peer]),
                at: 1_700_000_000,
                reply: false,
            })
            .await
            .unwrap();
        let stats = handle.stats();
        until("the charged timeout", async || {
            handle.queued().await;
            stats.failure_count(FailureKind::TimedOut) >= 1
        })
        .await;
        assert_eq!(
            stats.late_waits.load(Ordering::Relaxed),
            u64::from(LATE_WAITS_FREE),
            "the allowance, uncharged"
        );
        assert_eq!(
            stats.failure_count(FailureKind::TimedOut),
            1,
            "then charged"
        );
        assert_eq!(
            tries.load(Ordering::SeqCst),
            usize::from(LATE_WAITS_FREE) + 1,
            "no attempt after the charged one"
        );
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// A large claim whose room took [`LATE_ROOM`] or more in all, its
    /// first window's wait and its growth's together, is late: a timeout
    /// after it isn't its peer's. One that waited less isn't, and neither
    /// is one whose peer fell behind its pace.
    #[tokio::test(start_paused = true)]
    async fn a_claim_is_late_once_its_room_took_long_in_all() {
        let b = Arc::new(Budget::new(1_000_000));
        let s = Duration::from_secs(1);
        let soon = room_after(&b, 1, s, s).await;
        assert!(!soon.late(), "2 s in all");
        drop(soon);
        // Neither wait alone is `LATE_ROOM`; together they are.
        let late = room_after(&b, 2, 2 * s, 2 * s + s / 2).await;
        assert!(late.late(), "4.5 s in all");
        late.behind();
        assert!(!late.late(), "behind its pace: always the peer's");
        drop(late);
        assert_eq!(used(&b), 0);
    }

    /// While a growth waits, small claims are granted inside the floor and
    /// no further: what lies outside it only comes free, so they never keep
    /// the growth out.
    #[tokio::test(start_paused = true)]
    async fn small_claims_keep_to_the_floor_while_a_growth_waits() {
        let limit = 1_000_000usize;
        let b = Arc::new(Budget::new(limit));
        let floor = b.floor();
        // A grown claim holds 400,000; a second claim's growth to 350,000
        // would pass the cap, so it waits its turn.
        let grown = window(&b, 1, 1_000, 400_000).await;
        grown.reserve(400_000, 400_000).await;
        let large = window(&b, 2, 1_000, 350_000).await;
        let mut grow = growing(&large, 350_000);
        queued(&b, |s| !s.growth.is_empty()).await;
        // Five small claims fit the floor, and fetches go on starting.
        let one = 45_000usize;
        let mut smalls = Vec::new();
        for _ in 0..5 {
            let r = Reservation::new(b.clone());
            tokio::time::timeout(Duration::from_secs(1), r.reserve(one, one))
                .await
                .expect("a small claim inside the floor");
            smalls.push(r);
            assert!(b.has_room() || smalls.len() == 5);
        }
        // A sixth would pass the floor, though the budget has the room.
        let sixth = Reservation::new(b.clone());
        let mut wait = tokio::spawn({
            let r = sixth.clone();
            async move { r.reserve(one, one).await }
        });
        queued(&b, |s| !s.queue.is_empty()).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!wait.is_finished(), "past the floor while a growth waits");
        {
            let s = b.lock();
            assert!(s.small <= floor && s.small + KEY + one as u64 > floor);
            assert!(s.reserved + s.held + KEY + one as u64 <= limit as u64);
        }
        assert!(!b.has_room(), "a claim waits");
        // A small claim ends: the sixth takes its place in the floor. The
        // growth still waits.
        drop(smalls.pop());
        (&mut wait).await.unwrap();
        assert!(!grow.is_finished());
        // The grown claim ends: the growth has its room.
        drop(grown);
        (&mut grow).await.unwrap();
        drop((smalls, sixth, large));
        assert_eq!(used(&b), 0);
    }

    /// While a growth waits for room, finished results share the floor
    /// with small claims: results the consumer hasn't taken yet keep new
    /// small claims out, so the room they free goes to the growth.
    #[tokio::test(start_paused = true)]
    async fn finished_results_share_the_floor_while_a_growth_waits() {
        let limit = 1_000_000usize;
        let b = Arc::new(Budget::new(limit));
        let result = Reservation::new(b.clone());
        result.reserve(1, 1).await;
        result.settle(600_000);
        let large = window(&b, 1, 1_000, 500_000).await;
        let mut grow = growing(&large, 500_000);
        queued(&b, |s| !s.growth.is_empty()).await;
        // The consumer takes 40,000 at a time, and small claims keep
        // asking: none is granted, and the growth has its room once enough
        // is free.
        let one = 40_000usize;
        for _ in 0..20 {
            if grow.is_finished() {
                break;
            }
            let small = Reservation::new(b.clone());
            let got =
                tokio::time::timeout(Duration::from_millis(100), small.reserve(one, one)).await;
            assert!(got.is_err(), "a small claim beside unconsumed results");
            drop(small);
            b.release_held(one as u64);
            tokio::task::yield_now().await;
        }
        (&mut grow).await.unwrap();
        drop((large, result));
    }

    /// Grown claims together stay within their cap. One held back by it
    /// keeps its turn: a later growth that would fit waits behind it, and
    /// it grows once enough grown claims end.
    #[tokio::test(start_paused = true)]
    async fn grown_claims_stay_within_their_cap() {
        let limit = 1_000_000usize;
        let b = Arc::new(Budget::new(limit));
        let cap = b.grown_cap();
        let total = 200_000usize;
        let mut claims = Vec::new();
        for n in 1..=3 {
            claims.push(window(&b, n, 1_000, total).await);
        }
        let later = window(&b, 9, 1_000, 50_000).await;
        claims[0].reserve(total, total).await;
        claims[1].reserve(total, total).await;
        let mut third = growing(&claims[2], total);
        queued(&b, |s| s.growth.len() == 1).await;
        let mut behind = growing(&later, 50_000);
        queued(&b, |s| s.growth.len() == 2).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!third.is_finished(), "a third would pass the cap");
        assert!(!behind.is_finished(), "a later growth waits its turn");
        {
            let s = b.lock();
            assert!(s.grown <= cap && s.grown + KEY + total as u64 > cap);
        }
        // A small claim still has the floor, and fetches go on starting.
        assert!(b.has_room());
        let small = Reservation::new(b.clone());
        small.reserve(1_000, 1_000).await;
        drop(claims.remove(0));
        (&mut third).await.unwrap();
        (&mut behind).await.unwrap();
        assert!(b.lock().grown <= cap);
        drop((claims, later, small));
        assert_eq!(used(&b), 0);
    }

    /// A network has one grown claim at a time; its next waits apart until
    /// that one ends, while another network's grows.
    #[tokio::test(start_paused = true)]
    async fn a_network_has_one_grown_claim_at_a_time() {
        let b = Arc::new(Budget::new(1_000_000));
        let total = 100_000usize;
        let first = window(&b, 1, 1_000, total).await;
        let second = window(&b, 1, 1_000, total).await;
        let elsewhere = window(&b, 2, 1_000, total).await;
        first.reserve(total, total).await;
        let mut wait = growing(&second, total);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!wait.is_finished(), "its network has a grown claim");
        assert!(b.lock().growth.is_empty());
        tokio::time::timeout(Duration::from_secs(1), elsewhere.reserve(total, total))
            .await
            .expect("another network's claim grows");
        drop(first);
        (&mut wait).await.unwrap();
        assert_eq!(b.lock().grown_nets.len(), 2);
        drop((second, elsewhere));
        assert_eq!(used(&b), 0);
        assert!(b.lock().grown_nets.is_empty());
    }

    /// Partial and grown claims together stay out of the floor, whatever
    /// room the budget has.
    #[tokio::test(start_paused = true)]
    async fn large_claims_stay_out_of_the_floor() {
        let limit = 1_000_000usize;
        let b = Arc::new(Budget::new(limit));
        let beside = limit as u64 - b.floor();
        // One grown claim under the cap, then windows up to the floor's
        // edge.
        let grown = window(&b, 1, 1_000, 400_000).await;
        grown.reserve(400_000, 400_000).await;
        let mut windows = Vec::new();
        for n in 2..60 {
            let r = Reservation::for_peer(b.clone(), Some(net(n)));
            let got = tokio::time::timeout(Duration::from_secs(1), r.reserve(60_000, 70_000)).await;
            if got.is_err() {
                break;
            }
            windows.push(r);
        }
        let s = b.lock();
        assert!(s.partial + s.grown <= beside);
        assert!(
            s.partial + s.grown + KEY + 60_000 > beside,
            "they went up to the edge"
        );
        assert!(
            s.reserved + s.held < limit as u64 - KEY - 60_000,
            "with room to spare"
        );
    }

    /// A growth with no other grown claim beside it passes the cap, so one
    /// dict larger than the cap is still fetched. Beside other claims it
    /// stays out of the floor, which small claims keep whole; alone, a
    /// dict of any size is fetched.
    #[tokio::test(start_paused = true)]
    async fn a_lone_growth_passes_the_cap_and_not_the_floor() {
        let limit = 1_000_000usize;
        let b = Arc::new(Budget::new(limit));
        let beside = (limit as u64 - b.floor()) as usize;
        // Up to the floor's edge, it grows.
        let total = beside - KEY as usize;
        let lone = window(&b, 1, 1_000, total).await;
        tokio::time::timeout(Duration::from_secs(1), lone.reserve(total, total))
            .await
            .expect("alone, it grows past the cap");
        assert!(b.lock().grown > b.grown_cap());
        assert_eq!(b.lock().grown, limit as u64 - b.floor());
        drop(lone);
        // One byte more would reach into the floor: beside anything else
        // it isn't let in, and small claims keep the floor.
        let first = Reservation::new(b.clone());
        first.reserve(1_000, 1_000).await;
        let over = Reservation::for_peer(b.clone(), Some(net(1)));
        let mut wait = tokio::spawn({
            let over = over.clone();
            async move {
                over.reserve(1_000, total + 1).await;
                over.reserve(total + 1, total + 1).await;
            }
        });
        queued(&b, |s| s.partials.len() == 1).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            !wait.is_finished(),
            "nothing passes the floor beside others"
        );
        let small = Reservation::new(b.clone());
        tokio::time::timeout(Duration::from_secs(1), small.reserve(50_000, 50_000))
            .await
            .expect("a small claim has the floor");
        // With nothing else reserved or held, it is fetched alone.
        drop((first, small));
        (&mut wait).await.unwrap();
        drop(over);
        assert_eq!(used(&b), 0);
        assert!(b.lock().growth.is_empty() && b.lock().partials.is_empty());
    }

    /// While one dict above the grown cap grows, small claims still get
    /// the whole floor, and a second growth waits until it ends.
    #[tokio::test(start_paused = true)]
    async fn beside_a_lone_growth_small_claims_keep_the_floor_and_others_wait() {
        let limit = 1_000_000usize;
        let b = Arc::new(Budget::new(limit));
        let floor = b.floor();
        let total = 600_000usize;
        assert!(total as u64 > b.grown_cap());
        let lone = window(&b, 1, 1_000, total).await;
        lone.reserve(total, total).await;
        let second = window(&b, 2, 1_000, 50_000).await;
        let mut wait = growing(&second, 50_000);
        // The floor fills with small claims, all granted.
        let one = 40_000usize;
        let mut smalls = Vec::new();
        while b.lock().small + KEY + one as u64 <= floor {
            let r = Reservation::new(b.clone());
            tokio::time::timeout(Duration::from_secs(1), r.reserve(one, one))
                .await
                .expect("a small claim in the floor");
            smalls.push(r);
        }
        assert!(smalls.len() >= 5, "{} small claims", smalls.len());
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!wait.is_finished(), "a second growth waits");
        drop(lone);
        (&mut wait).await.unwrap();
        drop((second, smalls));
        assert_eq!(used(&b), 0);
    }

    /// A raw plaintext peer for one fetch: it announces `info`'s size and
    /// serves it, or (with `stall`) announces it and never sends a piece.
    async fn raw_peer(info: Vec<u8>, info_hash: [u8; 20], stall: bool) -> SocketAddr {
        use lodestar_peer_wire::message;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let frame = |ext_id: u8, body: Vec<u8>| {
                let mut f = ((body.len() + 2) as u32).to_be_bytes().to_vec();
                f.extend([20, ext_id]);
                f.extend(body);
                f
            };
            let mut theirs = [0u8; message::HANDSHAKE_LEN];
            s.read_exact(&mut theirs).await.unwrap();
            s.write_all(&message::handshake(
                &info_hash,
                b"-RW0001-rawrawrawraw",
                true,
            ))
            .await
            .unwrap();
            let hello = message::our_extended_handshake(Some(info.len()));
            s.write_all(&frame(0, hello)).await.unwrap();
            loop {
                let mut len = [0u8; 4];
                if s.read_exact(&mut len).await.is_err() {
                    return;
                }
                let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
                if s.read_exact(&mut body).await.is_err() {
                    return;
                }
                if stall || body.len() < 2 || body[0] != 20 || body[1] != message::OUR_UT_METADATA {
                    continue;
                }
                if let Ok(message::MetadataMessage::Request { piece }) =
                    message::parse_metadata_message(&body[2..])
                {
                    let start = piece as usize * message::METADATA_PIECE;
                    let end = (start + message::METADATA_PIECE).min(info.len());
                    let reply =
                        message::metadata_data(piece as usize, info.len(), &info[start..end]);
                    // The fetcher told us to use its `ut_metadata` id, 1.
                    s.write_all(&frame(1, reply)).await.unwrap();
                }
            }
        });
        addr
    }

    /// The real fetcher, through the pool: a fetch reserves from the
    /// pool's budget at the handshake, its success becomes held bytes the
    /// consumer's take releases, and a stalled peer's reservation is
    /// released at its deadline. Real time and TCP, with condition waits.
    #[tokio::test]
    async fn the_peer_wire_fetcher_reserves_from_the_pool_budget() {
        let info =
            b"d6:lengthi1e4:name4:test12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAe"
                .to_vec();
        let key = lodestar_metainfo::Info::parse(&info)
            .unwrap()
            .primary_hash();
        let honest = raw_peer(info.clone(), key.0, false).await;
        let stalled_key = InfoHash([3; 20]);
        let staller = raw_peer(vec![b'x'; 300_000], stalled_key.0, true).await;

        let (disc_tx, discoveries) = mpsc::channel(16);
        let (out_tx, mut out) = mpsc::channel(16);
        let (stop, shutdown) = Shutdown::new();
        let fetcher = PeerWireFetcher(FetchOptions {
            allow_private: true,
            encryption: lodestar_peer_wire::Encryption::Disable,
            timeout: Duration::from_secs(3),
            ..FetchOptions::default()
        });
        let (handle, task) = spawn(
            PoolConfig::default(),
            Arc::new(fetcher),
            PoolIo {
                discoveries,
                peer_finders: Vec::new(),
                out: out_tx,
                funnel: Arc::new(crate::FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            Vec::new(),
        );
        let source = SourceId::new(0).unwrap();
        for (k, peer) in [(key, honest), (stalled_key, staller)] {
            disc_tx
                .send(Discovery {
                    source,
                    found: crate::Found::key(k, 0).with_peers(vec![peer]),
                    at: 1_700_000_000,
                    reply: false,
                })
                .await
                .unwrap();
        }
        let stats = handle.stats();
        let gauge = |g: &AtomicU64| g.load(Ordering::Relaxed);
        // The staller announced 300 KB but sent nothing: only its first
        // request (80 KiB, the window and one more piece, with the bound)
        // shows.
        until("the stalled fetch's reservation", async || {
            handle.queued().await; // a round of the pool publishes its stats
            gauge(&stats.reserved_bytes) >= 80 << 10
        })
        .await;
        assert!(gauge(&stats.reserved_bytes) < 100_000, "not its claim");
        let got = tokio::time::timeout(Duration::from_secs(10), out.recv())
            .await
            .expect("the honest dict")
            .unwrap();
        assert_eq!(got.key, key);
        assert_eq!(got.fetched.info, info);
        // Taken by the consumer, and the staller ended at its deadline:
        // nothing is held or reserved.
        until("everything released", async || {
            handle.queued().await;
            gauge(&stats.held_bytes) == 0
                && gauge(&stats.reserved_bytes) == 0
                && stats.failure_count(FailureKind::TimedOut) == 1
        })
        .await;
        assert_eq!(
            gauge(&stats.reserve_timeouts),
            0,
            "a peer timeout, not a wait"
        );
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// An info dict of exactly `len` bytes, and its key.
    fn dict_of(len: usize) -> (Vec<u8>, InfoHash) {
        let head =
            b"d6:lengthi1e4:name4:test12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAA5:x-pad";
        let mut pad = len - head.len() - 2;
        // The pad's length prefix takes some of the room itself.
        while pad.to_string().len() + 1 + pad + head.len() + 1 > len {
            pad -= 1;
        }
        let mut info = head.to_vec();
        info.extend(format!("{pad}:").bytes());
        info.resize(info.len() + pad, b'0');
        info.push(b'e');
        assert_eq!(info.len(), len);
        let key = lodestar_metainfo::Info::parse(&info)
            .unwrap()
            .primary_hash();
        (info, key)
    }

    /// With a worker's budget, the real fetcher fetches a dict of the
    /// largest size the pool gives room ([`largest_dict`]) and refuses one
    /// byte more at the handshake, before reserving anything. Real time and
    /// TCP, with condition waits.
    #[tokio::test]
    async fn a_pool_fetches_its_largest_dict_and_refuses_one_byte_more() {
        let budget = 4 << 20;
        let largest = largest_dict(budget);
        let (info, key) = dict_of(largest);
        let (over_info, over_key) = dict_of(largest + 1);
        let fits = raw_peer(info.clone(), key.0, false).await;
        let over = raw_peer(over_info, over_key.0, false).await;

        let (disc_tx, discoveries) = mpsc::channel(16);
        let (out_tx, mut out) = mpsc::channel(16);
        let (stop, shutdown) = Shutdown::new();
        let fetcher = PeerWireFetcher(FetchOptions {
            allow_private: true,
            encryption: lodestar_peer_wire::Encryption::Disable,
            timeout: Duration::from_secs(30),
            max_metadata: largest,
            ..FetchOptions::default()
        });
        let (handle, task) = spawn(
            PoolConfig {
                max_held_bytes: budget,
                ..PoolConfig::default()
            },
            Arc::new(fetcher),
            PoolIo {
                discoveries,
                peer_finders: Vec::new(),
                out: out_tx,
                funnel: Arc::new(crate::FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            Vec::new(),
        );
        let source = SourceId::new(0).unwrap();
        for (k, peer) in [(over_key, over), (key, fits)] {
            disc_tx
                .send(Discovery {
                    source,
                    found: crate::Found::key(k, 0).with_peers(vec![peer]),
                    at: 1_700_000_000,
                    reply: false,
                })
                .await
                .unwrap();
        }
        let stats = handle.stats();
        let got = tokio::time::timeout(Duration::from_secs(60), out.recv())
            .await
            .expect("the largest dict")
            .unwrap();
        assert_eq!(got.key, key);
        assert_eq!(got.fetched.info.len(), largest);
        until("the larger one refused", async || {
            handle.queued().await;
            stats.failure_count(FailureKind::Oversize) == 1
        })
        .await;
        assert_eq!(stats.reserve_timeouts.load(Ordering::Relaxed), 0);
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// A partial claim that passes its own rule but lacks room goes before
    /// whole first claims and stops dispatch, so steady small traffic can't
    /// keep a large dict out; once room comes, it's granted first.
    #[tokio::test(start_paused = true)]
    async fn a_room_starved_partial_claim_goes_before_whole_ones() {
        let limit = 10_000u64;
        let b = Arc::new(Budget::new(limit as usize));
        // Whole claims fill most of the budget.
        let fills: Vec<Reservation> = (0..4).map(|_| Reservation::new(b.clone())).collect();
        for f in &fills {
            f.reserve(2_000, 2_000).await;
        }
        assert!(b.has_room());
        // A partial claim whose window doesn't fit, though its rule passes.
        let large = Reservation::new(b.clone());
        let mut large_wait = tokio::spawn({
            let large = large.clone();
            async move { large.reserve(2_000, 6_000).await }
        });
        queued(&b, |s| s.starved.is_some()).await;
        assert!(!b.has_room(), "dispatch stops");
        // A small whole claim that would fit waits behind it.
        let small = Reservation::new(b.clone());
        let mut small_wait = tokio::spawn({
            let small = small.clone();
            async move { small.reserve(10, 10).await }
        });
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(!large_wait.is_finished() && !small_wait.is_finished());
        // Room comes: the large one first, then the small one beside it.
        let mut fills = fills.into_iter();
        drop(fills.next());
        (&mut large_wait).await.unwrap();
        (&mut small_wait).await.unwrap();
        assert!(b.lock().starved.is_none());
        drop((fills, large, small));
        assert_eq!(used(&b), 0);
    }
}

#[cfg(test)]
mod vouch {
    use super::*;

    fn a(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn key(n: u8) -> InfoHash {
        InfoHash([n; 20])
    }

    /// Places with these limits: keys an address, keys a network, waits
    /// an address, waits in all.
    fn places(address: usize, network: usize, per_address: usize, total: usize) -> Places {
        let mut v = Places::new(0);
        v.addresses.cap = address;
        v.networks.cap = network;
        v.waits.per_address = per_address;
        v.waits.total = total;
        v
    }

    /// The keys waiting at `address`, in the order they'd be served.
    fn line(w: &mut Waits, address: Net) -> Vec<InfoHash> {
        let mut tickets = Vec::new();
        while let Some(t) = w.pop(address) {
            tickets.push(t);
        }
        let keys = tickets.iter().map(|t| t.key).collect();
        w.put_back(address, tickets);
        keys
    }

    /// One address, whatever the port; an IPv6 address by its /64; an
    /// IPv4-mapped or NAT64 address as the IPv4 one inside it. A network
    /// is the /24 or the /48 around it.
    #[test]
    fn a_peer_counts_under_its_address_and_its_network() {
        let net = |s: &str| net_of(s.parse::<IpAddr>().unwrap());
        let one = net("203.0.113.7");
        assert_eq!(nets_of(&[]), (Vec::new(), Vec::new()));
        let (addresses, networks) = nets_of(&[a("203.0.113.7:1"), a("203.0.113.7:65535")]);
        assert_eq!((addresses, networks), (vec![one], vec![one.network()]));
        let (addresses, networks) = nets_of(&[a("203.0.113.7:1"), a("203.0.113.8:1")]);
        assert_eq!((addresses.len(), networks.len()), (2, 1));
        assert_ne!(one, net("203.0.113.8"));
        assert_eq!(net("::ffff:203.0.113.7"), one);
        assert_eq!(net("64:ff9b::203.0.113.7"), one);
        assert_eq!(net("64:ff9b:1::203.0.113.7"), one);
        assert_ne!(net("64:ff9b::203.0.113.8"), one);
        assert_eq!(net("2001:db8:1:2::1"), net("2001:db8:1:2:ffff::9"));
        assert_ne!(net("2001:db8:1:2::1"), net("2001:db8:1:3::1"));
        // An IPv4 address and a /64 never share a count.
        assert_ne!(net("0.0.0.1"), net("0:0:0:1::"));
        assert_ne!(net("203.0.113.7"), net("ffff:ffff:cb00:7107::"));
        // Networks: a /24, a /48.
        assert_eq!(one.network(), net("203.0.113.200").network());
        assert_ne!(one.network(), net("198.51.100.7").network());
        assert_eq!(
            net("2001:db8:1:2::1").network(),
            net("2001:db8:1:ffff::1").network()
        );
        assert_ne!(
            net("2001:db8:1:2::1").network(),
            net("2001:db8:2:2::1").network()
        );
    }

    /// The limits are a share of the queue, and never more than the two
    /// constants or less than 1; the network's is never under the
    /// address's.
    #[test]
    fn the_limits_follow_the_queue() {
        assert_eq!(address_caps(200_000), (256, 1024));
        assert_eq!(address_caps(50_000), (97, 390));
        assert_eq!(address_caps(1_000), (1, 7));
        assert_eq!(address_caps(100), (1, 1));
        assert_eq!(address_caps(0), (1, 1));
        assert_eq!(address_caps(usize::MAX), (256, 1024));
    }

    /// An address has places up to the limit and no more; a place given
    /// back can be taken again; an address with no keys holds nothing.
    #[test]
    fn places_are_counted_per_address() {
        let ip = |n: u8| net_of(IpAddr::from([203, 0, 113, n]));
        let mut v = Vouched::new(MAX_VOUCHED_PER_IP);
        for _ in 0..MAX_VOUCHED_PER_IP {
            assert!(v.take(ip(1)));
        }
        assert!(!v.take(ip(1)));
        assert_eq!(v.keys(ip(1)) as usize, MAX_VOUCHED_PER_IP);
        assert!(v.take(ip(2)));
        v.give_back(ip(1));
        assert!(v.take(ip(1)) && !v.take(ip(1)));
        // A key that turns public keeps its peer, past the limit too, and
        // gives the place back like any other.
        v.count(ip(1));
        assert_eq!(v.keys(ip(1)) as usize, MAX_VOUCHED_PER_IP + 1);
        v.give_back(ip(1));
        for _ in 0..MAX_VOUCHED_PER_IP {
            v.give_back(ip(1));
        }
        v.give_back(ip(2));
        assert!(v.by_net.is_empty());
    }

    /// A peer takes a place at its address and one in its network, both
    /// or neither, and only where the key has no peer yet.
    #[test]
    fn a_peer_takes_both_places_or_neither() {
        // Two keys an address, three a network.
        let mut v = places(2, 3, 8, 8);
        let p = |n: u8| a(&format!("203.0.113.{n}:1"));
        let net = net_of(p(1).ip()).network();
        // One key with peers at two addresses of the network: two places
        // for addresses, one for the network.
        assert_eq!(v.take(&[], p(1)), Ok(()));
        assert_eq!(v.take(&[p(1)], p(2)), Ok(()));
        assert_eq!((v.addresses.by_net.len(), v.networks.keys(net)), (2, 1));
        // Another port of an address it has takes nothing.
        assert_eq!(v.take(&[p(1), p(2)], a("203.0.113.1:9")), Ok(()));
        assert_eq!(v.addresses.keys(net_of(p(1).ip())), 1);
        // Two more keys fill the network; a fourth key's peer is refused
        // and leaves nothing behind at its own address.
        assert_eq!(v.take(&[], p(3)), Ok(()));
        assert_eq!(v.take(&[], p(4)), Ok(()));
        assert_eq!(v.take(&[], p(5)), Err(Full::Network));
        assert_eq!(v.addresses.keys(net_of(p(5).ip())), 0);
        assert!(!v.addresses.by_net.contains_key(&net_of(p(5).ip())));
        // Another network has its own share.
        assert_eq!(v.take(&[], a("198.51.100.5:1")), Ok(()));
        // The first key drops one of its two peers: that address's place
        // comes back, the network's stays.
        v.give_back_dropped(&[p(1), p(2)], &[p(1)]);
        assert_eq!(v.addresses.keys(net_of(p(2).ip())), 0);
        assert_eq!(v.networks.keys(net), 3);
        // The keys leave: nothing is left counted.
        v.give_back(&[p(1)]);
        v.give_back(&[p(3)]);
        v.give_back(&[p(4)]);
        v.give_back(&[a("198.51.100.5:1")]);
        assert!(v.addresses.by_net.is_empty() && v.networks.by_net.is_empty());
        // A full address says so, and takes no place in the network.
        let mut v = places(1, 3, 8, 8);
        assert_eq!(v.take(&[], p(1)), Ok(()));
        assert_eq!(v.take(&[], p(1)), Err(Full::Address));
        assert_eq!(v.networks.keys(net), 1);
    }

    /// The wait bounds are a share of the queue too: eight times an
    /// address's places, and a quarter of the queue in all.
    #[test]
    fn the_wait_bounds_follow_the_queue() {
        assert_eq!(wait_caps(200_000), (2048, 50_000));
        assert_eq!(wait_caps(50_000), (776, 12_500));
        assert_eq!(wait_caps(1_000), (8, 250));
        assert_eq!(wait_caps(16), (8, 8));
        assert_eq!(wait_caps(usize::MAX).0, 2048);
    }

    /// A line serves its waiters oldest first, the keys a user asked for
    /// before the rest; a waiter put back keeps its turn.
    #[test]
    fn a_line_is_first_come_first_served() {
        let mut v = places(1, 1, 8, 8);
        let w = &mut v.waits;
        let at = a("203.0.113.1:1");
        let address = net_of(at.ip());
        for n in 1..=3 {
            assert!(w.park(key(n), at, false));
        }
        assert!(w.park(key(4), at, true) && w.park(key(5), at, true));
        // Parking the same peer again, or another port of its address,
        // changes nothing.
        assert!(w.park(key(2), at, false));
        assert!(w.park(key(2), a("203.0.113.1:9"), false));
        assert_eq!(w.live, 5);
        assert_eq!(line(w, address), [4, 5, 1, 2, 3].map(key));
        // A key asked for later joins the asked keys, behind them.
        w.ask(&key(3));
        assert_eq!(line(w, address), [4, 5, 3, 1, 2].map(key));
        assert_eq!(w.live, 5);
        // The first is served; the next is taken and put back.
        let first = w.pop(address).unwrap();
        w.promoted(&first);
        let next = w.pop(address).unwrap();
        w.put_back(address, vec![next]);
        assert_eq!(line(w, address), [5, 3, 1, 2].map(key));
        assert_eq!((w.live, w.lines[&address].promoted), (4, 1));
        w.check(|_| true);
    }

    /// A full line turns the newest arrival away and keeps the waiters it
    /// has; so does a full wait list; and a key waits at no more than
    /// `MAX_WAITS_PER_KEY` addresses. A key a user asked for takes the
    /// place of the newest waiter nobody asked for.
    #[test]
    fn the_wait_lists_are_bounded() {
        let mut v = places(1, 1, 3, 5);
        let w = &mut v.waits;
        let p = |n: u8| a(&format!("203.0.113.{n}:1"));
        let address = |n: u8| net_of(p(n).ip());
        for n in 1..=3 {
            assert!(w.park(key(n), p(1), false));
        }
        assert!(!w.park(key(4), p(1), false), "the line is full");
        assert_eq!(line(w, address(1)), [1, 2, 3].map(key));
        assert!(!w.is_parked(&key(4)));
        // An asked key takes the newest other waiter's place.
        assert!(w.park(key(5), p(1), true));
        assert_eq!(line(w, address(1)), [5, 1, 2].map(key));
        assert!(!w.is_parked(&key(3)));
        // Asked keys are never turned away for one another.
        assert!(w.park(key(6), p(1), true) && w.park(key(7), p(1), true));
        assert_eq!(line(w, address(1)), [5, 6, 7].map(key));
        assert!(!w.park(key(8), p(1), true), "every waiter was asked for");
        // In all: two more fit, at other addresses, and no more.
        assert!(w.park(key(9), p(2), false) && w.park(key(10), p(3), false));
        assert_eq!(w.live, 5);
        assert!(!w.park(key(11), p(4), false), "the wait list is full");
        assert!(
            !w.park(key(11), p(4), true),
            "nobody waits there to give way"
        );
        assert!(!w.lines.contains_key(&address(4)));
        // Per key.
        let mut v = places(1, 1, 8, 64);
        let w = &mut v.waits;
        for n in 1..=MAX_WAITS_PER_KEY as u8 {
            assert!(w.park(key(1), p(n), false));
        }
        assert!(!w.park(key(1), p(200), false));
        assert!(w.park(key(2), p(200), false));
        w.check(|_| true);
    }

    /// A key that leaves stops waiting everywhere: its turns are skipped,
    /// a line nobody waits in is gone, and the tickets left behind are
    /// cleared out before they outnumber the waiters.
    #[test]
    fn a_key_that_leaves_ends_its_waits() {
        let mut v = places(1, 1, 1024, 4096);
        let w = &mut v.waits;
        let p = |n: u8| a(&format!("203.0.113.{n}:1"));
        let address = |n: u8| net_of(p(n).ip());
        assert!(w.park(key(1), p(1), false) && w.park(key(1), p(2), false));
        assert!(w.park(key(2), p(1), false));
        assert_eq!(w.forget(&key(1)).len(), 2);
        assert!(w.forget(&key(1)).is_empty());
        assert_eq!(line(w, address(1)), [key(2)]);
        assert!(!w.lines.contains_key(&address(2)));
        assert_eq!(w.live, 1);
        // Found again, it waits at the back, once.
        assert!(w.park(key(1), p(1), false));
        assert_eq!(line(w, address(1)), [2, 1].map(key));
        // Many come and go: the line doesn't keep their tickets.
        for n in 0..1000u32 {
            let mut k = [3; 20];
            k[..4].copy_from_slice(&n.to_be_bytes());
            assert!(w.park(InfoHash(k), p(1), false));
            w.forget(&InfoHash(k));
        }
        let held = &w.lines[&address(1)];
        assert!(held.asked.len() + held.rest.len() <= 2 * held.live + 17);
        assert_eq!(line(w, address(1)), [2, 1].map(key));
        w.check(|_| true);
    }

    /// A line that fills and drains gives its memory back: with a few
    /// waiters left it keeps room for only a few turns, whichever end the
    /// others left from.
    #[test]
    fn a_drained_line_gives_its_memory_back() {
        let mut v = places(1, 1, 1024, 4096);
        let w = &mut v.waits;
        let at = a("203.0.113.1:1");
        let address = net_of(at.ip());
        let k = |n: u32| {
            let mut k = [7; 20];
            k[..4].copy_from_slice(&n.to_be_bytes());
            InfoHash(k)
        };
        let room = |w: &Waits| {
            let l = &w.lines[&address];
            l.asked.capacity() + l.rest.capacity()
        };
        for from_the_front in [true, false] {
            for n in 0..1024 {
                assert!(w.park(k(n), at, n % 8 == 0));
            }
            assert!(room(w) >= 1024);
            // All but two leave: served from the front, or gone.
            for n in 0..1022 {
                if from_the_front {
                    let first = w.pop(address).unwrap();
                    w.promoted(&first);
                } else {
                    w.forget(&k(n));
                }
            }
            assert_eq!(w.lines[&address].live, 2);
            assert!(room(w) <= 4 * 2 + 8, "{} turns kept", room(w));
            w.check(|_| true);
            let rest: Vec<InfoHash> = line(w, address);
            assert_eq!(rest.len(), 2);
            for key in rest {
                w.forget(&key);
            }
            assert!(w.lines.is_empty() && w.keys.is_empty());
        }
    }

    /// A key's lines "still move" the first time it is asked, and after
    /// that only if one of them has given a place since.
    #[test]
    fn a_line_moves_while_it_gives_places() {
        let mut v = places(1, 1, 8, 8);
        let w = &mut v.waits;
        let at = a("203.0.113.1:1");
        let address = net_of(at.ip());
        assert!(!w.still_moving(&key(9)), "not waiting");
        assert!(w.park(key(1), at, false) && w.park(key(2), at, false));
        assert!(w.park(key(3), at, false));
        assert!(w.still_moving(&key(3)));
        assert!(!w.still_moving(&key(3)));
        let first = w.pop(address).unwrap();
        w.promoted(&first);
        assert!(w.still_moving(&key(3)));
        assert!(!w.still_moving(&key(3)));
        // A waiter that only leaves isn't a place given.
        w.forget(&key(2));
        assert!(!w.still_moving(&key(3)));
    }

    /// A place given back is noted for the address's line, and a
    /// network's place once a waiter has been passed over for a network;
    /// nothing is noted where nobody waits.
    #[test]
    fn a_freed_place_is_noted_for_its_waiters() {
        let mut v = places(1, 2, 8, 8);
        let p = |n: u8| a(&format!("203.0.113.{n}:1"));
        let address = |n: u8| net_of(p(n).ip());
        let other = a("198.51.100.1:1");
        assert_eq!(v.take(&[], p(1)), Ok(()));
        assert_eq!(v.take(&[], p(2)), Ok(()));
        assert_eq!(v.take(&[], other), Ok(()));
        v.give_back(&[other]);
        assert!(v.freed.is_empty(), "nobody waits at all");
        assert_eq!(v.take(&[], p(1)), Err(Full::Address));
        assert!(v.waits.park(key(1), p(1), false));
        assert!(v.waits.park(key(2), p(3), false));
        assert!(v.waits.park(key(3), other, false));
        // The key at .2 leaves: its address has no line, and no waiter
        // has been passed over for a network.
        v.give_back(&[p(2)]);
        assert!(v.freed.is_empty() && v.freed_networks.is_empty());
        // With one passed over, a network's place is noted too.
        v.blocked.insert(address(3));
        v.give_back(&[p(1)]);
        assert_eq!(v.freed, [address(1)]);
        assert_eq!(v.freed_networks, [address(1).network()]);
    }
}

#[cfg(test)]
#[path = "pool_budget_model.rs"]
mod budget_model;
