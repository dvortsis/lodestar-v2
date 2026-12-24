//! The coordinator's cluster port and its sessions (§19.2, §19.3, §19.6).
//!
//! **Before authentication** a connection can cost the coordinator only a
//! bounded amount:
//! - at most [`ServerConfig::max_pending`] connections are in their
//!   handshake at once. Pending connections are also capped by address
//!   ([`ServerConfig::max_pending_per_ip`], IPv6 by /64) and by network
//!   prefix ([`ServerConfig::max_pending_per_subnet`]: IPv4 /24, IPv6 /56;
//!   [`ServerConfig::max_pending_per_site`]: IPv6 /48). A connection over
//!   a prefix cap is closed as soon as it's accepted. When the whole table
//!   is full, a new connection takes the slot of the oldest connection not
//!   yet authenticated in the busiest group (IPv4 /24, IPv6 /48);
//! - the ClientHello must arrive within
//!   [`ServerConfig::client_hello_timeout`], and the whole handshake (TLS,
//!   then the WebSocket upgrade, or the join exchange) must finish within
//!   [`ServerConfig::handshake_timeout`];
//! - a connection keeps its slot until its session is registered: an
//!   authenticated one has [`ServerConfig::hello_timeout`] to say `Hello`,
//!   can't lose its slot to a newcomer, and one worker has at most
//!   [`ServerConfig::max_unregistered_per_worker`] such connections;
//! - the buffers involved are rustls' (a ClientHello is at most 64 KiB) and,
//!   on a join connection, one request of at most
//!   [`MAX_JOIN_REQUEST`](crate::frame::MAX_JOIN_REQUEST) bytes.
//!
//! A cluster connection is identified ([`CoordinatorTls::identify`]: an
//! issued, unrevoked, unexpired certificate) right after the TLS handshake,
//! before the WebSocket upgrade request or any message is read. A join
//! connection may only redeem one token. A token whose id isn't in memory
//! reloads the PKI from the store only if the store holds a live record for
//! it (one row read): its secret matches, it isn't redeemed and it hasn't
//! expired. The reload puts it in memory.
//!
//! **After authentication** each connection is one task with bounded
//! queues. No lock is held across an `.await`: the fleet state (leases,
//! sessions, clock offsets) is behind a mutex taken only for synchronous
//! work, and the PKI (the store and the SQLite work it does) only inside
//! `spawn_blocking`.
//!
//! **Every heartbeat tick** ([`ClusterServer::tick`]) the server
//! - reloads the PKI from the store, so a revocation made by any process
//!   reaches it, and runs `maintain` once an hour;
//! - stops every session whose certificate no longer stands (revocation
//!   closes the connection within one heartbeat, §19.8) and returns its
//!   leases, and every session silent for three heartbeats. A session's
//!   sends race its stop signal, and a revoked, replaced or silent peer
//!   gets its `Stop` and close only if they go within [`QUICK_CLOSE`];
//! - expires leases of workers silent past the TTL and grants the keys to
//!   live workers under new fencing tokens.
//!
//! **Leases** live in a [`LeaseAuthority`] the server shares with the
//! pipeline ([`ServerHooks::authority`], WK-0): the pipeline builds it for
//! its built-in worker and hands an `Arc` to the server only when remote
//! workers are allowed, so a key is never leased twice and a single-machine
//! install opens no cluster CA. Lock order: the fleet, then the authority.
//!
//! **Reconciles** (WK-11b, CLUSTER-01): a worker lists the leases it holds
//! on each new session, and again when its lease count differs from ours
//! after a spool replay ([`Holding`], in parts).
//! On the last part the leases on record for it that the list left out go
//! back for re-grant, as after an expiry, except those marked fetched, a
//! late result's, and those handed to it on the listing session itself
//! (one may still be on its way, so only leases from earlier sessions can
//! be ones it lost). A listed lease we don't have on record for it is
//! counted, never created: the list can only give leases back, and only
//! its own. A paused (quarantined) or no longer current worker's list is
//! refused, and so is a second round on one session within one heartbeat
//! interval. A worker lists once on every new session (CLUSTER-01), so a
//! session's first round is never refused as too soon.
//!
//! **Hooks** for the slices that build on the protocol: an
//! [`InboundSink`] for what workers send (results, counters, outcomes,
//! snapshot acknowledgements, re-verification replies, hints for the
//! built-in worker), a [`GrantAdmission`] check for backpressure, and
//! [`ClusterServer::send`] / [`ClusterServer::broadcast`]. Each session's
//! outgoing queue is capped by count and by bytes
//! ([`ServerConfig::session_queue_bytes`]).

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lodestar_integrations::SecretStore;
use lodestar_metainfo::InfoHash;
use lodestar_store::{SourceId, Store};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::time::timeout;
use tokio_rustls::LazyConfigAcceptor;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use zeroize::Zeroizing;

use crate::clock::{Clock, ClockTime};
use crate::frame::{self, MAX_JOIN_REQUEST};
use crate::leases::{HandBack, LOSS_BLOCKED, LOSS_OVERSIZE, REST_AFTER_DRAIN_SECS};
use crate::link::{BoxIo, CoordinatorLink, Link, WorkerLink, local_pair, ws_config};
use crate::proto::*;
use crate::{
    ALPN_JOIN, BatchAnswer, Claim, Claimed, ClusterError, Coordinator, CoordinatorTls,
    FetchedReport, JoinToken, Lease, LeaseAuthority, NoEvents, PeerIdentity, QUEUE_BYTES,
    Regranted, Token, WorkerId,
};

/// The WebSocket path on the cluster port.
pub const CLUSTER_PATH: &str = "/cluster";

/// A remote worker's lease cap (CLUSTER-02) is this many times the pool
/// cap of the last assignment sent to it: keys held, which its pool keeps
/// within the pool cap, plus as many again for results not yet committed
/// and re-grants. At [`MAX_POOL_CAP`](crate::assign::MAX_POOL_CAP) that's
/// 2,000,000, within [`MAX_HOLDING`], so a worker under its cap can always
/// send its whole reconcile list.
const LEASE_CAP_PER_POOL_KEY: usize = 2;

/// How long a revoked, replaced or silent session's `Stop` and close may
/// take.
pub const QUICK_CLOSE: Duration = Duration::from_secs(1);

/// The lease cap for a pool of `pool_cap` keys
/// ([`ClusterServer::lease_cap_for`]).
fn lease_cap(pool_cap: u32) -> usize {
    usize::try_from(pool_cap)
        .unwrap_or(usize::MAX)
        .saturating_mul(LEASE_CAP_PER_POOL_KEY)
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// §19.2: every 5 s.
    pub heartbeat: Duration,
    /// A session silent for this many heartbeats is closed.
    pub heartbeat_timeout_beats: u32,
    /// §19.3: 10 minutes.
    pub lease_ttl_secs: i64,
    /// The whole handshake: TLS, then the WebSocket upgrade or the join
    /// exchange.
    pub handshake_timeout: Duration,
    /// The ClientHello, from the moment the connection is accepted.
    pub client_hello_timeout: Duration,
    /// `Hello`, once the connection is authenticated.
    pub hello_timeout: Duration,
    /// Connections still in their handshake (or authenticated and not yet
    /// registered): in total, from one address (IPv6 by /64), from one
    /// IPv4 /24 or IPv6 /56, and from one IPv6 /48.
    pub max_pending: usize,
    pub max_pending_per_ip: usize,
    pub max_pending_per_subnet: usize,
    pub max_pending_per_site: usize,
    /// Connections one worker has authenticated and not yet registered.
    pub max_unregistered_per_worker: usize,
    /// Messages queued to one session.
    pub session_queue: usize,
    /// Bytes queued to one session (plan Q5: 8 MiB). A message that
    /// doesn't fit is refused ([`SendError::Full`]); one larger than the
    /// cap goes only into an empty queue.
    pub session_queue_bytes: usize,
    /// §19.3: a worker more than 60 s off is flagged.
    pub max_skew_ms: i64,
    pub maintain_every_secs: i64,
    /// Tick every heartbeat by itself. Tests turn it off and call
    /// [`ClusterServer::tick`].
    pub auto_tick: bool,
    /// Relayed peer hints pass `lodestar_network_policy::allows` with this
    /// `allow_private` (WK-9): off, a worker can't steer another to a
    /// loopback, private or link-local address.
    pub hints_allow_private: bool,
}

impl Default for ServerConfig {
    fn default() -> ServerConfig {
        ServerConfig {
            heartbeat: Duration::from_secs(5),
            heartbeat_timeout_beats: crate::cutoff::SILENT_BEATS,
            lease_ttl_secs: 600,
            handshake_timeout: Duration::from_secs(10),
            client_hello_timeout: Duration::from_secs(3),
            hello_timeout: Duration::from_secs(5),
            max_pending: 256,
            max_pending_per_ip: 8,
            max_pending_per_subnet: 32,
            max_pending_per_site: 64,
            max_unregistered_per_worker: 2,
            session_queue: 256,
            session_queue_bytes: QUEUE_BYTES,
            max_skew_ms: 60_000,
            maintain_every_secs: 3600,
            auto_tick: true,
            hints_allow_private: false,
        }
    }
}

/// Whether keys are already in the store (the authoritative check before a
/// grant, §19.3). It runs on a blocking thread.
pub trait StoredKeys: Send + Sync + 'static {
    fn stored(&self, keys: &[InfoHash]) -> Vec<bool>;
    /// The check before a grant or a re-grant, one answer per key (#607's
    /// and #615's reviews). By default [`stored`](Self::stored)'s: `true`
    /// reads as stored.
    fn key_checks(&self, keys: &[InfoHash]) -> Vec<KeyCheck> {
        self.stored(keys)
            .into_iter()
            .map(|s| if s { KeyCheck::Stored } else { KeyCheck::Free })
            .collect()
    }
    /// Whether `worker` must not be given `key`: its claim of it is denied
    /// as stored, and a re-grant of it goes to another target. By default
    /// never. Called under the lease authority's lock, so it must be a
    /// quick in-memory answer that takes none of the server's locks.
    fn excludes(&self, _worker: WorkerId, _key: &InfoHash) -> bool {
        false
    }
}

/// One key's answer before a grant or a re-grant
/// ([`StoredKeys::key_checks`]). A claim grants only a `Free` key: it
/// denies a stored or held one as stored, and an `Unknown` one as busy
/// ("claim again later"), not as stored: it isn't known to be. The
/// worker claims a busy key again, with back-off (#637).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCheck {
    /// Neither stored nor held: it may go out.
    Free,
    /// Already stored: the lease ends with no loss (nothing was lost, and
    /// the target never had it).
    Stored,
    /// Held (a tombstone, a quarantine, a worker's floor report or the
    /// floor's hash lists): the lease ends as lost, blocked, as the
    /// target's floor would have ended it.
    Held,
    /// The read failed: the key waits for the next re-grant, behind the
    /// rest. An error never grants a key, and never ends one.
    Unknown,
}

/// Where the server hands what workers send. Every method runs on the
/// session's task with no lock held, so it must not block: queue the work
/// (a bounded channel's `try_send`) and return. By default results and
/// counters are refused (never acknowledged and lost) and the rest dropped.
pub trait InboundSink: Send + Sync + 'static {
    /// A `Results` batch. `false` refuses it for now (backpressure): the
    /// worker is told to send it again later.
    fn results(&self, _worker: WorkerId, _batch: Payload) -> bool {
        false
    }
    /// A `Counters` batch, as [`results`](Self::results).
    fn counters(&self, _worker: WorkerId, _batch: Payload) -> bool {
        false
    }
    /// Outcomes under the holder's current token (stale ones never get
    /// here). `PeerFound` and `Lost` ended the lease; `Fetched` didn't: the
    /// commit of its result ends it.
    fn outcomes(&self, _worker: WorkerId, _accepted: Vec<(InfoHash, Lease, Outcome)>) {}
    fn snapshot_ack(&self, _worker: WorkerId, _ack: SnapshotAck) {}
    fn reverified(&self, _worker: WorkerId, _reply: ReverifyReply) {}
    /// Hints a remote worker found for keys the built-in worker holds.
    /// In memory only (§18.7).
    fn local_hints(&self, _hints: Vec<HintItem>) {}
    /// A key a remote worker found too large, now leased to the built-in
    /// worker under `token`: start its fetch there. [`LocalIntake::Full`]
    /// if it can't be taken now; the server then ends it as an oversize
    /// loss. Mustn't block.
    fn handed_back(&self, _key: InfoHash, _token: Token, _lease: Lease) -> LocalIntake {
        LocalIntake::Full
    }
    /// The built-in worker refuses `key` before fetching (held, or blocked
    /// by the content filter). Asked before a key a remote worker found too
    /// large is granted to it: a refused key ends as blocked instead and is
    /// never granted. Only reads; mustn't block.
    fn refuses_local(&self, _key: &InfoHash) -> bool {
        false
    }
    /// Everything `worker` sends is refused (quarantined, or being purged):
    /// a lease restored for it across a restart goes back for a re-grant
    /// ([`LeaseAuthority::vet_restored`]). Required, so a wrapping sink
    /// can't drop it silently. Only reads; mustn't block.
    fn refuses_worker(&self, worker: WorkerId) -> bool;
}

/// What [`InboundSink::handed_back`] did with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalIntake {
    /// In the built-in worker's fetch pool.
    Fetching,
    /// The built-in worker refuses it now (its hold or filter verdict
    /// changed since the server asked): the sink ended its lease as
    /// blocked.
    Refused,
    /// No room: the lease is still the built-in worker's, for the server
    /// to end.
    Full,
}

/// Whether grants may go out now (§19.5 backpressure): of `wanted` keys
/// that would get a new lease (keys already held don't count), how many to
/// grant. The rest are denied as [`DenyReason::Busy`]. It runs under the
/// fleet and lease locks, so it must only read a number.
pub trait GrantAdmission: Send + Sync + 'static {
    fn admit(&self, worker: WorkerId, wanted: usize) -> usize;
}

/// What the server shares with the rest of the coordinator.
#[derive(Clone)]
pub struct ServerHooks {
    /// The pipeline's lease authority.
    pub authority: Arc<LeaseAuthority>,
    pub stored: Option<Arc<dyn StoredKeys>>,
    pub sink: Option<Arc<dyn InboundSink>>,
    pub admission: Option<Arc<dyn GrantAdmission>>,
}

impl std::fmt::Debug for ServerHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerHooks")
            .field("authority", &self.authority)
            .field("stored", &self.stored.is_some())
            .field("sink", &self.sink.is_some())
            .field("admission", &self.admission.is_some())
            .finish()
    }
}

/// Why [`ClusterServer::send`] didn't queue a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// The worker has no session.
    NotConnected,
    /// The session's queue is at its count or byte cap.
    Full,
    /// Over a protocol limit, or a message only the server sends.
    Invalid,
}

/// What the PKI needs: its state, the database and the secrets key.
#[derive(Debug)]
pub struct Pki {
    pub coordinator: Coordinator,
    pub store: Store,
    pub secrets: SecretStore,
}

#[derive(Debug)]
struct PkiState {
    pki: Pki,
    last_maintain: i64,
}

impl PkiState {
    fn refresh(&mut self, now: i64, maintain_every: i64) -> Result<(), ClusterError> {
        let Pki {
            coordinator,
            store,
            secrets,
        } = &mut self.pki;
        coordinator.reload(store, secrets)?;
        if now - self.last_maintain >= maintain_every {
            coordinator.maintain(store, secrets, now)?;
            self.last_maintain = now;
        }
        Ok(())
    }
}

/// A message queued to a session, holding its share of the byte cap.
type Queued = (ToWorker, OwnedSemaphorePermit);

struct SessionSlot {
    id: u64,
    ctl: mpsc::Sender<Queued>,
    bytes: Arc<Semaphore>,
    budget: usize,
    /// The session's stop signal: the first reason set stands.
    stop: watch::Sender<Option<StopReason>>,
    /// A drain request, ahead of everything queued: it can't be crowded out.
    drain: mpsc::Sender<()>,
    /// The session sent its `About` (at most once).
    about: bool,
    /// The worker's last word this session on its crawl interface
    /// (`CrawlInterface`, minor 3): down. A session starts as up, and the
    /// word goes with the session, so a disconnect clears it.
    crawl_down: bool,
}

impl SessionSlot {
    /// Queues a best-effort message (hints) only while the queue is under
    /// half its count and byte caps, so it never crowds out grants or
    /// snapshot chunks.
    fn try_send_spare(&self, msg: ToWorker) -> bool {
        let half_bytes = self.bytes.available_permits() >= self.budget / 2;
        let half_count = self.ctl.capacity() >= self.ctl.max_capacity() / 2;
        half_bytes && half_count && self.try_send(msg).is_ok()
    }

    fn stop(&self, reason: StopReason) {
        // The first reason stands: a stop is already on its way.
        self.stop.send_if_modified(|r| {
            if r.is_some() {
                return false;
            }
            *r = Some(reason);
            true
        });
    }

    /// Queues a message if it fits under both caps. Never waits.
    fn try_send(&self, msg: ToWorker) -> Result<(), SendError> {
        let need = u32::try_from(msg.approx_size().min(self.budget)).unwrap_or(u32::MAX);
        let permit = self
            .bytes
            .clone()
            .try_acquire_many_owned(need)
            .map_err(|_| SendError::Full)?;
        self.ctl.try_send((msg, permit)).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => SendError::Full,
            mpsc::error::TrySendError::Closed(_) => SendError::NotConnected,
        })
    }
}

struct WorkerState {
    session: Option<SessionSlot>,
    identity: Option<PeerIdentity>,
    last_seen_ms: i64,
    /// When the live session started (the coordinator's clock).
    connected_ms: i64,
    /// The app version the worker reported this session or its last one
    /// (`About`, minor 2): its own word, for the operator.
    version: Option<String>,
    offset_ms: i64,
    skewed: bool,
    draining: bool,
    /// Paused by the admin (WK-14): no new leases, nothing sent to the
    /// worker. It outlives sessions, like `draining`, and is never turned
    /// into a drain.
    paused: bool,
    /// Its last session ended with `Drained`.
    stopped: bool,
    stats: Stats,
    capabilities: Capabilities,
    /// The last acknowledgement sent: its sequence number and when.
    last_ack: Option<(u64, i64)>,
    /// A reconcile's list being gathered, part by part (WK-11b).
    holding: Option<Gathering>,
    /// When the worker's last reconcile was carried out: at most one per
    /// heartbeat interval, since each scans the lease table.
    last_round_ms: Option<i64>,
}

/// A [`Holding`] round so far, on one session. `listed` keeps only tokens
/// the worker holds, so it's no bigger than its share of the lease table.
struct Gathering {
    session: u64,
    round: u64,
    /// The part expected next; `None` once a part was refused (out of
    /// order, or the worker no longer stands): the round is answered
    /// `Refused` at its last part.
    next: Option<u32>,
    listed: HashSet<Token>,
    unknown: u64,
    /// The listed leases the coordinator doesn't hold for the worker, for
    /// [`ToWorker::Ended`] (minor 4): kept only for a worker that takes it,
    /// at most [`MAX_ENDED`]; past it the round's are only counted
    /// (`ended_over`), as for an older worker.
    ended: Vec<HeldLease>,
    ended_over: bool,
}

struct Fleet {
    workers: HashMap<WorkerId, WorkerState>,
}

impl Fleet {
    /// Whether `peer`'s session is still its worker's registered one.
    fn is_current(&self, peer: &Peer) -> bool {
        self.workers
            .get(&peer.worker)
            .and_then(|s| s.session.as_ref())
            .is_some_and(|s| s.id == peer.session)
    }
}

/// Where a connection holding a [`Permit`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Not yet authenticated: a newcomer may take its slot.
    Open,
    /// A join request read in full, being answered.
    Joining,
    /// Authenticated by its certificate, not yet registered.
    Identified(WorkerId),
}

/// A prefix level of [`prefixes`]: the address, the subnet and the site.
const LEVELS: usize = 3;

struct Pending {
    started: Instant,
    /// The connection's prefix at each level (no site for IPv4).
    keys: [Option<IpAddr>; LEVELS],
    stage: Stage,
    /// Fired when a newcomer takes the slot (only while `Open`).
    evict: Option<oneshot::Sender<()>>,
}

/// The group a newcomer evicts from: IPv4 /24, IPv6 /48.
fn group_of(keys: &[Option<IpAddr>; LEVELS]) -> Option<(usize, IpAddr)> {
    (0..LEVELS).rev().find_map(|l| keys[l].map(|k| (l, k)))
}

/// What [`Gate::admit`] did with a newcomer.
#[derive(Debug)]
enum Admitted {
    /// A slot, and the signal that a newcomer took it later.
    Slot {
        id: u64,
        evicted: oneshot::Receiver<()>,
        /// Whether it took another connection's slot.
        took: bool,
    },
    /// Over a prefix cap, or every slot is past `Open`.
    Refused,
}

/// The connections in their handshake, or authenticated and not yet
/// registered.
#[derive(Default)]
struct Gate {
    next: u64,
    pending: HashMap<u64, Pending>,
    per_prefix: [HashMap<IpAddr, usize>; LEVELS],
    unregistered: HashMap<WorkerId, usize>,
}

impl Gate {
    fn remove(&mut self, id: u64) {
        let Some(p) = self.pending.remove(&id) else {
            return;
        };
        for (level, key) in p.keys.iter().enumerate() {
            if let Some(key) = key {
                decrement(&mut self.per_prefix[level], key);
            }
        }
        if let Stage::Identified(w) = p.stage {
            decrement(&mut self.unregistered, &w);
        }
    }

    /// Admits a connection from an address with prefixes `keys`, under the
    /// per-level `caps` and `max` slots in all. A full table gives the
    /// newcomer an evicted connection's slot ([`evict_one`](Self::evict_one)).
    fn admit(
        &mut self,
        keys: [Option<IpAddr>; LEVELS],
        caps: [usize; LEVELS],
        max: usize,
        now: Instant,
    ) -> Admitted {
        for (level, key) in keys.iter().enumerate() {
            if let Some(key) = key
                && self.per_prefix[level].get(key).copied().unwrap_or(0) >= caps[level]
            {
                return Admitted::Refused;
            }
        }
        let mut took = false;
        if self.pending.len() >= max {
            if !self.evict_one(group_of(&keys)) {
                return Admitted::Refused;
            }
            took = true;
        }
        for (level, key) in keys.iter().enumerate() {
            if let Some(key) = key {
                *self.per_prefix[level].entry(*key).or_insert(0) += 1;
            }
        }
        let id = self.next;
        self.next += 1;
        let (tx, evicted) = oneshot::channel();
        self.pending.insert(
            id,
            Pending {
                started: now,
                keys,
                stage: Stage::Open,
                evict: Some(tx),
            },
        );
        Admitted::Slot { id, evicted, took }
    }

    /// Frees the slot of the oldest `Open` connection in the group with
    /// the most `Open` connections. When groups tie for the most, one
    /// other than `newcomer`'s goes first. False if every connection is
    /// past `Open`.
    fn evict_one(&mut self, newcomer: Option<(usize, IpAddr)>) -> bool {
        let mut groups: HashMap<(usize, IpAddr), (usize, Instant, u64)> = HashMap::new();
        for (&id, p) in &self.pending {
            if p.stage != Stage::Open {
                continue;
            }
            let Some(group) = group_of(&p.keys) else {
                continue;
            };
            let e = groups.entry(group).or_insert((0, p.started, id));
            e.0 += 1;
            if (p.started, id) < (e.1, e.2) {
                e.1 = p.started;
                e.2 = id;
            }
        }
        let Some((_, &(_, _, victim))) = groups.iter().max_by_key(|(group, (n, started, id))| {
            (
                *n,
                Some(**group) != newcomer,
                std::cmp::Reverse((*started, *id)),
            )
        }) else {
            return false;
        };
        let evict = self.pending.get_mut(&victim).and_then(|p| p.evict.take());
        self.remove(victim);
        if let Some(evict) = evict {
            let _ = evict.send(());
        }
        true
    }
}

fn decrement<K: std::hash::Hash + Eq>(map: &mut HashMap<K, usize>, key: &K) {
    if let Some(n) = map.get_mut(key) {
        *n -= 1;
        if *n == 0 {
            map.remove(key);
        }
    }
}

#[derive(Debug, Default)]
struct Counters {
    refused: AtomicU64,
    /// Connections whose slot a newcomer took.
    evicted: AtomicU64,
    /// PKI reloads for a join token not in memory.
    token_reloads: AtomicU64,
    handshake_timeouts: AtomicU64,
    handshake_failures: AtomicU64,
    join_requests: AtomicU64,
    sessions: AtomicU64,
    revoked: AtomicU64,
    protocol_errors: AtomicU64,
    version_refused: AtomicU64,
    harvested: AtomicU64,
    outcomes: AtomicU64,
    stale_reports: AtomicU64,
    handed_back: AtomicU64,
    regrants: AtomicU64,
    busy: AtomicU64,
    hints_relayed: AtomicU64,
    inbound_refused: AtomicU64,
    fetched: AtomicU64,
    skew_flags: AtomicU64,
    pki_errors: AtomicU64,
    ticks: AtomicU64,
    check_failures: AtomicU64,
    busy_check_failed: AtomicU64,
    busy_unknown: AtomicU64,
    busy_capped: AtomicU64,
    denied_excluded: AtomicU64,
    reconcile_returned: AtomicU64,
    reconcile_unknown: AtomicU64,
    reconcile_ended: AtomicU64,
    reconcile_refused: AtomicU64,
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

/// One worker as Settings → Workers will show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStatus {
    pub worker: WorkerId,
    pub connected: bool,
    /// The live session's id, unique for this server's life (it counts
    /// up): a new value means the worker connected again, even between
    /// two snapshots (WK-10a). `None` while it isn't connected.
    pub session: Option<u64>,
    pub draining: bool,
    /// Paused by the admin: connected or not, it gets no new leases.
    pub paused: bool,
    /// It isn't connected, and said before it went that it had stopped
    /// (`Drained`): none of its dials is still open.
    pub stopped: bool,
    pub offset_ms: i64,
    pub skewed: bool,
    pub leases: usize,
    pub last_seen_ms: i64,
    /// When the live session started; `None` while it isn't connected.
    pub connected_since_ms: Option<i64>,
    /// The app version the worker reported (`About`), kept after it
    /// disconnects; `None` for a worker that didn't report one.
    pub version: Option<String>,
    /// The worker said its crawl interface (its VPN) is down
    /// (`CrawlInterface`, minor 3), so it's connected but crawls nothing.
    /// Only while connected: false once the session ends, and for a worker
    /// that never says.
    pub vpn_down: bool,
    pub stats: Stats,
    /// The public addresses the worker reported in `Hello` (at most
    /// `MAX_EXTERNAL_IPS`): a placement hint, its own word (WK-5).
    pub external_ips: Vec<IpAddr>,
}

/// A consistent view of the fleet and the server's counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FleetSnapshot {
    pub workers: Vec<WorkerStatus>,
    /// Leases held now.
    pub leases: usize,
    /// Keys whose lease ended without an outcome, not yet granted again.
    pub pending: usize,
    /// Connections in their handshake, or authenticated and not yet
    /// registered.
    pub handshaking: usize,
    /// Keys granted for the first time ("harvested", §19.3).
    pub harvested: u64,
    /// Terminal outcomes accepted (losses; they end the lease).
    pub outcomes: u64,
    /// `Fetched` reports accepted (the lease stays until the commit).
    pub fetched: u64,
    /// Reports with a stale fencing token, ignored.
    pub stale_reports: u64,
    /// Keys a remote worker found too large, handed to the built-in worker.
    pub handed_back: u64,
    pub regrants: u64,
    /// Claimed keys denied because grants were held back (§19.5).
    pub busy: u64,
    /// Keys whose peer hints were relayed to their holder.
    pub hints_relayed: u64,
    /// `Results` and `Counters` batches the sink refused for now.
    pub inbound_refused: u64,
    pub refused: u64,
    pub handshake_timeouts: u64,
    pub handshake_failures: u64,
    pub join_requests: u64,
    pub sessions: u64,
    pub revoked: u64,
    pub protocol_errors: u64,
    pub version_refused: u64,
    pub skew_flags: u64,
    pub pki_errors: u64,
    pub ticks: u64,
    /// Store checks that failed or came back short: the claim batch was
    /// denied as busy, or the re-grant's keys waited (#607's review).
    pub check_failures: u64,
    /// Claimed keys denied as busy because their batch's store check died
    /// or came back short (#607), per key. `busy` is the held-back cause.
    pub busy_check_failed: u64,
    /// Claimed keys denied as busy because the store couldn't read them
    /// (`KeyCheck::Unknown`, #628), per key.
    pub busy_unknown: u64,
    /// Claimed keys denied as busy because the worker holds its lease cap
    /// (CLUSTER-02), per key.
    pub busy_capped: u64,
    /// Claimed keys denied as stored only because the store check
    /// excludes them for the claiming worker
    /// ([`StoredKeys::excludes`]), per key: the store found them free or
    /// couldn't read them. A key denied for another reason (a draining or
    /// paused worker) isn't counted.
    pub denied_excluded: u64,
    /// Leases a worker's reconcile list left out, given back for re-grant
    /// (WK-11b).
    pub reconcile_returned: u64,
    /// Leases a worker listed that weren't on record for it.
    pub reconcile_unknown: u64,
    /// Of those, the ones named back to the worker in [`ToWorker::Ended`]
    /// (minor 4); the rest went to older workers, counted only.
    pub reconcile_ended: u64,
    /// Reconcile rounds refused: a paused or replaced worker, the built-in
    /// worker, parts out of order, or a second round within one heartbeat
    /// interval.
    pub reconcile_refused: u64,
}

/// Who is on the other end of a session.
struct Peer {
    worker: WorkerId,
    /// `None` for the built-in local worker, which has no certificate.
    identity: Option<PeerIdentity>,
    /// Set once the session is registered. Claims, outcomes and heartbeats
    /// count only while it is still the worker's current session.
    session: u64,
    /// The minor the worker said in `Hello`: what it may send. Set with
    /// `session`.
    minor: u16,
    /// The session's stop signal, set with `session`: every send races it.
    stop: Option<watch::Receiver<Option<StopReason>>>,
}

/// The coordinator's cluster server: the listener, every session, the
/// lease table and the PKI.
pub struct ClusterServer {
    config: ServerConfig,
    clock: Arc<dyn Clock>,
    tls: CoordinatorTls,
    pki: Arc<Mutex<PkiState>>,
    fleet: Mutex<Fleet>,
    leases: Arc<LeaseAuthority>,
    gate: Mutex<Gate>,
    stored: Option<Arc<dyn StoredKeys>>,
    sink: Option<Arc<dyn InboundSink>>,
    admission: Option<Arc<dyn GrantAdmission>>,
    counters: Counters,
    next_session: AtomicU64,
    shutdown: watch::Sender<bool>,
    /// Whether a worker's pause is saved ([`ClusterServer::set_pause_source`]):
    /// asked at every session start.
    pause_source: Mutex<Option<PauseSource>>,
}

/// Says whether a worker is paused by a saved pause (WK-14). Called
/// without the server's locks held; it must not call back into the server.
pub type PauseSource = Arc<dyn Fn(WorkerId) -> bool + Send + Sync>;

impl std::fmt::Debug for ClusterServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterServer").finish_non_exhaustive()
    }
}

/// A slot among the connections in their handshake, given back on drop
/// (or taken by a newcomer while the connection is `Open`).
struct Permit {
    server: Arc<ClusterServer>,
    id: u64,
}

impl Permit {
    /// Moves an `Open` connection on to `stage`, after which no newcomer
    /// takes its slot. False if the slot was already taken, or the worker
    /// is at its cap of unregistered connections.
    fn advance(&self, stage: Stage) -> bool {
        let cap = self.server.config.max_unregistered_per_worker;
        let mut gate = lock(&self.server.gate);
        let gate = &mut *gate;
        let Some(p) = gate.pending.get_mut(&self.id) else {
            return false;
        };
        if p.stage != Stage::Open {
            return false;
        }
        if let Stage::Identified(w) = stage {
            let n = gate.unregistered.entry(w).or_insert(0);
            if *n >= cap {
                if *n == 0 {
                    gate.unregistered.remove(&w);
                }
                return false;
            }
            *n += 1;
        }
        p.stage = stage;
        p.evict = None;
        true
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        lock(&self.server.gate).remove(self.id);
    }
}

enum Accepted {
    /// A join connection whose request has been read in full.
    Join(BoxIo, Zeroizing<Vec<u8>>),
    Cluster(CoordinatorLink, PeerIdentity),
}

/// What a message handler tells the session loop.
enum Flow {
    Continue,
    Stop(StopReason),
}

/// Resolves once the shutdown flag is set, including when it was set
/// before this receiver was first polled (`subscribe` marks the value
/// then as seen, so `changed` alone would wait forever).
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

/// Resolves with a session's stop reason once one is set (`Shutdown` if
/// the session's slot is gone).
async fn stop_reason(stop: &mut watch::Receiver<Option<StopReason>>) -> StopReason {
    let reason = match stop.wait_for(Option::is_some).await {
        Ok(r) => *r,
        Err(_) => None,
    };
    reason.unwrap_or(StopReason::Shutdown)
}

/// Keys a re-grant reserved for their targets while its store check runs:
/// dropped armed (the future cancelled), each goes back to waiting
/// (`requeue` checks the token, so one that changed meanwhile is left).
struct Reserved<'a> {
    leases: &'a LeaseAuthority,
    batches: Vec<(WorkerId, Regranted)>,
}

impl Reserved<'_> {
    fn disarm(mut self) -> Vec<(WorkerId, Regranted)> {
        std::mem::take(&mut self.batches)
    }
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        for (_, keys) in self.batches.drain(..) {
            for (key, token) in keys {
                self.leases.requeue(&key, token);
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads a join connection's one request: a big-endian `u32` length (at
/// most [`MAX_JOIN_REQUEST`]) and the frame.
async fn read_join(tls: &mut BoxIo) -> Option<Zeroizing<Vec<u8>>> {
    let len = usize::try_from(tls.read_u32().await.ok()?).ok()?;
    if len > MAX_JOIN_REQUEST {
        return None;
    }
    let mut buf = Zeroizing::new(vec![0u8; len]);
    tls.read_exact(&mut buf).await.ok()?;
    Some(buf)
}

async fn write_join(mut tls: BoxIo, reply: &JoinReply) {
    let Ok(bytes) = frame::encode(reply) else {
        return;
    };
    let Ok(len) = u32::try_from(bytes.len()) else {
        return;
    };
    let _ = tls.write_u32(len).await;
    let _ = tls.write_all(&bytes).await;
    let _ = tls.shutdown().await;
}

/// An address's prefix at each cap level: the address (IPv4 as is, IPv6
/// by its /64: one host usually has a whole /64), the subnet (IPv4 /24,
/// IPv6 /56) and the site (IPv6 /48; none for IPv4). An IPv4-mapped IPv6
/// address counts as IPv4.
fn prefixes(ip: IpAddr) -> [Option<IpAddr>; LEVELS] {
    let v4 = match ip {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped(),
    };
    if let Some(v4) = v4 {
        let o = v4.octets();
        return [
            Some(IpAddr::V4(v4)),
            Some(IpAddr::V4(Ipv4Addr::new(o[0], o[1], o[2], 0))),
            None,
        ];
    }
    let IpAddr::V6(v6) = ip else {
        return [Some(ip), None, None];
    };
    let s = v6.segments();
    let net = |a: u16, b: u16, c: u16, d: u16| IpAddr::V6(Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0));
    [
        Some(net(s[0], s[1], s[2], s[3])),
        Some(net(s[0], s[1], s[2], s[3] & 0xff00)),
        Some(net(s[0], s[1], s[2], 0)),
    ]
}

/// A peer hint worth relaying: a real unicast address with a port.
fn usable_hint(a: &std::net::SocketAddr, allow_private: bool) -> bool {
    let ip = a.ip();
    a.port() != 0
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && ip != IpAddr::V4(std::net::Ipv4Addr::BROADCAST)
        && lodestar_network_policy::allows(*a, allow_private)
}

fn clamp(v: i128) -> i64 {
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

impl ClusterServer {
    /// A server with a lease authority of its own and no accounting (for a
    /// server on its own; the coordinator uses [`with_hooks`](Self::with_hooks)).
    pub fn new(
        pki: Pki,
        clock: Arc<dyn Clock>,
        config: ServerConfig,
        stored: Option<Arc<dyn StoredKeys>>,
    ) -> Result<Arc<ClusterServer>, ClusterError> {
        // The lease epoch is the start time, so tokens never repeat across
        // restarts (leases.rs).
        let epoch = u32::try_from(clock.now_secs().rem_euclid(1 << 32)).unwrap_or(0);
        let authority = Arc::new(LeaseAuthority::new(
            epoch,
            config.lease_ttl_secs,
            Arc::new(NoEvents),
        ));
        let hooks = ServerHooks {
            authority,
            stored,
            sink: None,
            admission: None,
        };
        ClusterServer::with_hooks(pki, clock, config, hooks)
    }

    /// A server on the coordinator's lease authority, with its hooks.
    /// Building one needs the PKI, so call it only once workers are
    /// allowed (§19.6: a single-machine install never opens a cluster CA).
    /// The lease TTL is the authority's, whatever `config` says, so workers
    /// are told the TTL that's enforced.
    pub fn with_hooks(
        pki: Pki,
        clock: Arc<dyn Clock>,
        mut config: ServerConfig,
        hooks: ServerHooks,
    ) -> Result<Arc<ClusterServer>, ClusterError> {
        config.lease_ttl_secs = hooks.authority.ttl_secs();
        hooks.authority.serve_remote();
        // Until its first assignment, a worker's cap is the default pool's.
        hooks
            .authority
            .set_lease_cap(Some(lease_cap(crate::assign::DEFAULT_POOL_CAP)));
        let tls = pki
            .coordinator
            .tls()
            .with_time_provider(Arc::new(ClockTime(clock.clone())))?;
        // Leases restored to their holders across a restart
        // (X-cluster-reconcile-keys) stay only with a worker whose
        // certificate stands and whose results are taken, up to its cap: a
        // restart never undoes a revocation, a quarantine or a purge.
        let sink = hooks.sink.clone();
        hooks.authority.vet_restored(&|w| {
            tls.worker_stands(w) && sink.as_ref().is_none_or(|s| !s.refuses_worker(w))
        });
        let now = clock.now_secs();
        Ok(Arc::new(ClusterServer {
            fleet: Mutex::new(Fleet {
                workers: HashMap::new(),
            }),
            leases: hooks.authority,
            sink: hooks.sink,
            admission: hooks.admission,
            config,
            clock,
            tls,
            pki: Arc::new(Mutex::new(PkiState {
                pki,
                // `Coordinator::open` just ran `maintain`.
                last_maintain: now,
            })),
            gate: Mutex::new(Gate::default()),
            stored: hooks.stored,
            counters: Counters::default(),
            next_session: AtomicU64::new(1),
            shutdown: watch::channel(false).0,
            pause_source: Mutex::new(None),
        }))
    }

    /// Sets where saved pauses are read: every session starts paused if
    /// `source` says its worker is, whatever this server remembers, so a
    /// saved pause stands across reconnects and certificate renewals.
    pub fn set_pause_source(&self, source: PauseSource) {
        *lock(&self.pause_source) = Some(source);
    }

    /// Runs `f` on the PKI on a blocking thread.
    async fn with_pki<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut PkiState) -> R + Send + 'static,
    ) -> Option<R> {
        let pki = self.pki.clone();
        tokio::task::spawn_blocking(move || f(&mut lock(&pki)))
            .await
            .ok()
    }

    /// A one-time join token (§19.6), for Settings → Workers → Add worker.
    pub async fn create_join_token(&self, name: &str) -> Result<JoinToken, ClusterError> {
        let name = name.to_owned();
        let now = self.clock.now_secs();
        self.with_pki(move |p| {
            p.pki.coordinator.reload(&p.pki.store, &p.pki.secrets)?;
            let Pki {
                coordinator, store, ..
            } = &mut p.pki;
            coordinator.create_join_token(store, &name, now)
        })
        .await
        .unwrap_or(Err(ClusterError::Corrupt("the PKI task failed")))
    }

    /// Revokes a worker: its certificates are refused from now on, its
    /// connection is closed with [`StopReason::Revoked`], and its leases are
    /// granted to other workers. Returns how many certificates it had.
    pub async fn revoke(&self, worker: WorkerId) -> Result<usize, ClusterError> {
        let n = self
            .with_pki(move |p| {
                let Pki {
                    coordinator, store, ..
                } = &mut p.pki;
                coordinator.revoke(store, worker)
            })
            .await
            .unwrap_or(Err(ClusterError::Corrupt("the PKI task failed")))?;
        {
            let mut fleet = lock(&self.fleet);
            // Connected or not, its leases go back now (§19.6).
            self.leases.evict(worker);
            self.sweep(&mut fleet, self.clock.now_ms());
        }
        self.regrant().await;
        Ok(n)
    }

    /// [`revoke`](Self::revoke), saying what it did: `(certificates,
    /// leases)`, the certificates refused from now on and the leases taken
    /// back: waiting for other workers, or dropped past the worker's
    /// allowance or queue share (`LeaseAuthority::expire`). WK-14's Danger
    /// zone shows the result. The connection is stopped here, before this
    /// returns, so a snapshot taken afterwards no longer lists the worker.
    pub async fn revoke_worker(&self, worker: WorkerId) -> Result<(usize, usize), ClusterError> {
        let certificates = self
            .with_pki(move |p| {
                let Pki {
                    coordinator, store, ..
                } = &mut p.pki;
                coordinator.revoke(store, worker)
            })
            .await
            .unwrap_or(Err(ClusterError::Corrupt("the PKI task failed")))?;
        let leases = {
            let mut fleet = lock(&self.fleet);
            let leases = self.leases.evict(worker);
            self.sweep(&mut fleet, self.clock.now_ms());
            // `sweep` forgets a revoked worker it saw connect; an entry
            // `pause` made before it ever connected has no identity to
            // check, so it goes here (it can't come back under this id).
            fleet.workers.remove(&worker);
            leases
        };
        self.regrant().await;
        Ok((certificates, leases))
    }

    /// Every certificate on record (names, expiry, revoked or not; no key
    /// material), for Settings → Workers.
    pub async fn certificates(&self) -> Vec<crate::IssuedCert> {
        self.with_pki(|p| p.pki.coordinator.certificates())
            .await
            .unwrap_or_default()
    }

    /// [`certificates`](Self::certificates), or `None` if the lookup
    /// itself failed (an empty list means there are none).
    pub async fn try_certificates(&self) -> Option<Vec<crate::IssuedCert>> {
        self.with_pki(|p| p.pki.coordinator.certificates()).await
    }

    /// The heartbeat interval: a revoked worker's connection is closed
    /// within one of these at most.
    pub fn heartbeat_interval(&self) -> Duration {
        self.config.heartbeat
    }

    /// Asks a worker to drain: it gets no new leases, finishes the ones it
    /// holds, says `Drained` and is stopped. The drain stands across
    /// reconnects (it's asked for again after `Welcome`) until
    /// [`resume`](Self::resume). `false` if the worker isn't connected: a
    /// drain is a request the worker has to act on, so it needs a session
    /// to go to (to stop a disconnected worker for good, revoke it).
    pub fn drain(&self, worker: WorkerId) -> bool {
        let mut fleet = lock(&self.fleet);
        let Some(state) = fleet.workers.get_mut(&worker) else {
            return false;
        };
        let Some(slot) = &state.session else {
            return false;
        };
        state.draining = true;
        // Full means a drain request is already on its way.
        let _ = slot.drain.try_send(());
        true
    }

    /// Ends a drain: the worker may claim again, and keys waiting for a
    /// worker may be granted to it at once (with a store check, at the next
    /// tick, which checks them first). Unlike [`drain`](Self::drain)
    /// it works on a disconnected worker too, so a drain can be lifted
    /// before the worker comes back. Nothing is sent to the worker: it
    /// simply stops getting `Draining` denials. It ends a
    /// [`pause`](Self::pause) too. `false` if it was neither.
    pub fn resume(&self, worker: WorkerId) -> bool {
        let mut fleet = lock(&self.fleet);
        let Some(state) = fleet.workers.get_mut(&worker) else {
            return false;
        };
        let paused = std::mem::replace(&mut state.paused, false);
        if !std::mem::replace(&mut state.draining, false) && !paused {
            return false;
        }
        self.regrant_unchecked(&mut fleet, self.clock.now_secs());
        true
    }

    /// Pauses a worker (WK-14): it gets no new leases (its claims are
    /// denied as if draining, and no re-grant goes to it) but keeps its
    /// session and the leases it holds. Nothing is sent to it, and unlike
    /// a drain it never stops. It stands across reconnects until
    /// [`resume`](Self::resume) or [`unpause`](Self::unpause). A worker
    /// that hasn't connected to this server yet is paused before it does
    /// (a restarted coordinator re-applies saved pauses). `false` only
    /// for the built-in worker.
    pub fn pause(&self, worker: WorkerId) -> bool {
        if worker == WorkerId::LOCAL {
            return false;
        }
        let mut fleet = lock(&self.fleet);
        let state = fleet.workers.entry(worker).or_insert_with(|| WorkerState {
            session: None,
            identity: None,
            // Never seen: `snapshot` reports 0.
            last_seen_ms: 0,
            connected_ms: 0,
            version: None,
            offset_ms: 0,
            skewed: false,
            draining: false,
            paused: false,
            stopped: false,
            stats: Stats::default(),
            capabilities: Capabilities::default(),
            last_ack: None,
            holding: None,
            last_round_ms: None,
        });
        state.paused = true;
        true
    }

    /// Ends a pause and nothing else: a drain stands (WK-13's `release`
    /// uses it so a quarantine lifts without ending the admin's drain).
    /// Waiting keys go out as after [`resume`](Self::resume). `false` if
    /// it wasn't paused.
    pub fn unpause(&self, worker: WorkerId) -> bool {
        let mut fleet = lock(&self.fleet);
        let Some(state) = fleet.workers.get_mut(&worker) else {
            return false;
        };
        if !std::mem::replace(&mut state.paused, false) {
            return false;
        }
        self.regrant_unchecked(&mut fleet, self.clock.now_secs());
        true
    }

    pub fn snapshot(&self) -> FleetSnapshot {
        let c = &self.counters;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let fleet = lock(&self.fleet);
        let ids: Vec<WorkerId> = fleet.workers.keys().copied().collect();
        let held = self.leases.held_by_each(&ids);
        let mut workers: Vec<WorkerStatus> = ids
            .iter()
            .zip(held)
            .map(|(worker, leases)| {
                let s = &fleet.workers[worker];
                WorkerStatus {
                    worker: *worker,
                    connected: s.session.is_some(),
                    session: s.session.as_ref().map(|slot| slot.id),
                    draining: s.draining,
                    paused: s.paused,
                    stopped: s.session.is_none() && s.stopped,
                    offset_ms: s.offset_ms,
                    skewed: s.skewed,
                    leases,
                    last_seen_ms: s.last_seen_ms,
                    connected_since_ms: s.session.as_ref().map(|_| s.connected_ms),
                    version: s.version.clone(),
                    vpn_down: s.session.as_ref().is_some_and(|slot| slot.crawl_down),
                    stats: s.stats,
                    external_ips: s.capabilities.external_ips.clone(),
                }
            })
            .collect();
        workers.sort_by_key(|w| w.worker);
        FleetSnapshot {
            workers,
            leases: self.leases.len(),
            pending: self.leases.pending(),
            handshaking: lock(&self.gate).pending.len(),
            harvested: get(&c.harvested),
            outcomes: get(&c.outcomes),
            stale_reports: get(&c.stale_reports),
            handed_back: get(&c.handed_back),
            regrants: get(&c.regrants),
            busy: get(&c.busy),
            fetched: get(&c.fetched),
            hints_relayed: get(&c.hints_relayed),
            inbound_refused: get(&c.inbound_refused),
            refused: get(&c.refused),
            handshake_timeouts: get(&c.handshake_timeouts),
            handshake_failures: get(&c.handshake_failures),
            join_requests: get(&c.join_requests),
            sessions: get(&c.sessions),
            revoked: get(&c.revoked),
            protocol_errors: get(&c.protocol_errors),
            version_refused: get(&c.version_refused),
            skew_flags: get(&c.skew_flags),
            pki_errors: get(&c.pki_errors),
            ticks: get(&c.ticks),
            check_failures: get(&c.check_failures),
            busy_check_failed: get(&c.busy_check_failed),
            busy_unknown: get(&c.busy_unknown),
            busy_capped: get(&c.busy_capped),
            denied_excluded: get(&c.denied_excluded),
            reconcile_returned: get(&c.reconcile_returned),
            reconcile_unknown: get(&c.reconcile_unknown),
            reconcile_ended: get(&c.reconcile_ended),
            reconcile_refused: get(&c.reconcile_refused),
        }
    }

    /// The lease on a key, if one is held.
    pub fn lease(&self, key: &InfoHash) -> Option<Lease> {
        self.leases.get(key)
    }

    /// The lease authority this server grants from.
    pub fn authority(&self) -> &Arc<LeaseAuthority> {
        &self.leases
    }

    /// A remote worker's lease cap for an assignment's pool cap
    /// (CLUSTER-02): twice the pool cap.
    pub fn lease_cap_for(pool_cap: u32) -> usize {
        lease_cap(pool_cap)
    }

    /// Queues a message to one worker's session without waiting. Messages
    /// the server alone may send (`Welcome`, `Grants`, `HeartbeatAck`,
    /// `Renewed`, `RenewRefused`, `Stop`, `Accepted`) are refused, as is
    /// anything over a protocol limit. Pace large transfers (snapshots) by
    /// their acknowledgements: a full queue is [`SendError::Full`].
    pub fn send(&self, worker: WorkerId, msg: ToWorker) -> Result<(), SendError> {
        if !Self::sendable(&msg) {
            return Err(SendError::Invalid);
        }
        let fleet = lock(&self.fleet);
        let slot = fleet
            .workers
            .get(&worker)
            .and_then(|s| s.session.as_ref())
            .ok_or(SendError::NotConnected)?;
        // The worker's lease cap follows its pool cap (CLUSTER-02), set
        // as the assignment is queued, under the fleet lock, so no claim
        // lands between the two. A lowered cap takes no lease back.
        let cap = match &msg {
            ToWorker::Assign(a) => crate::assign::Assignment::from_message(a)
                .ok()
                .flatten()
                .map(|a| lease_cap(a.pool_cap)),
            _ => None,
        };
        slot.try_send(msg)?;
        if let Some(cap) = cap {
            self.leases.set_worker_cap(worker, Some(cap));
        }
        Ok(())
    }

    /// Queues a message to every connected worker; returns the workers it
    /// couldn't be queued to (full queues), for the caller to retry.
    pub fn broadcast(&self, msg: &ToWorker) -> Result<Vec<WorkerId>, SendError> {
        if !Self::sendable(msg) {
            return Err(SendError::Invalid);
        }
        let fleet = lock(&self.fleet);
        let mut missed = Vec::new();
        for (&w, state) in &fleet.workers {
            if let Some(slot) = &state.session
                && slot.try_send(msg.clone()).is_err()
            {
                missed.push(w);
            }
        }
        missed.sort();
        Ok(missed)
    }

    /// Bytes queued to a worker's session and not yet on the wire (at most
    /// [`ServerConfig::session_queue_bytes`]); `None` if it isn't connected.
    pub fn queued_bytes(&self, worker: WorkerId) -> Option<usize> {
        let fleet = lock(&self.fleet);
        let slot = fleet.workers.get(&worker)?.session.as_ref()?;
        Some(slot.budget.saturating_sub(slot.bytes.available_permits()))
    }

    fn sendable(msg: &ToWorker) -> bool {
        msg.validate()
            && matches!(
                msg,
                ToWorker::Assign(_)
                    | ToWorker::Drain
                    | ToWorker::HaveSnapshot(_)
                    | ToWorker::HaveDelta(_)
                    | ToWorker::Update(_)
                    | ToWorker::Hints(_)
                    | ToWorker::Snapshot(_)
                    | ToWorker::Reverify(_)
            )
    }

    /// Relays peer hints to the worker holding `key` under `token` (in
    /// memory only, §18.7): the built-in worker's go to the sink, a remote
    /// worker's to its session. Best effort: a hint that doesn't fit, or
    /// whose lease has moved or waits for the key's saved row, is dropped.
    /// `true` if it was passed on.
    pub fn relay_hints(
        &self,
        key: InfoHash,
        token: Token,
        hints: Vec<std::net::SocketAddr>,
    ) -> bool {
        if hints.is_empty() {
            return false;
        }
        let Some(holder) = self.leases.hint_holder(&key, token) else {
            return false;
        };
        let mut hints = hints;
        let allow_private = self.config.hints_allow_private;
        hints.retain(|a| usable_hint(a, allow_private));
        hints.truncate(MAX_HINTS);
        if hints.is_empty() {
            return false;
        }
        let item = HintItem {
            key: key.0,
            token: token.0,
            hints,
        };
        let sent = if holder == WorkerId::LOCAL {
            match &self.sink {
                Some(sink) => {
                    sink.local_hints(vec![item]);
                    true
                }
                None => false,
            }
        } else {
            let fleet = lock(&self.fleet);
            fleet
                .workers
                .get(&holder)
                .and_then(|s| s.session.as_ref())
                .is_some_and(|slot| slot.try_send_spare(ToWorker::Hints(vec![item])))
        };
        if sent {
            bump(&self.counters.hints_relayed);
        }
        sent
    }

    /// Stops the listener, the ticks and every session.
    /// A connection still in its handshake when this runs gets no session
    /// and redeems no token afterwards: the flag is set under the fleet
    /// lock, which registration checks it under.
    pub fn shutdown(&self) {
        let fleet = lock(&self.fleet);
        self.shutdown.send_replace(true);
        for state in fleet.workers.values() {
            if let Some(slot) = &state.session {
                slot.stop(StopReason::Shutdown);
            }
        }
    }

    /// Serves the cluster port until [`shutdown`](Self::shutdown), ticking
    /// every heartbeat unless `auto_tick` is off. It returns once the
    /// listener is closed and no tick is running.
    pub async fn serve(self: Arc<Self>, listener: TcpListener) {
        let mut stop = self.shutdown.subscribe();
        let mut ticks = None;
        if self.config.auto_tick {
            let me = self.clone();
            let mut stop = self.shutdown.subscribe();
            ticks = Some(tokio::spawn(async move {
                let mut every = tokio::time::interval(me.config.heartbeat);
                every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                every.tick().await;
                loop {
                    tokio::select! {
                        _ = stopped(&mut stop) => return,
                        _ = every.tick() => me.tick().await,
                        // Keys that waited for their saved row don't wait
                        // for the next tick too.
                        _ = me.leases.keys_freed() => me.regrant().await,
                    }
                }
            }));
        }
        loop {
            let accepted = tokio::select! {
                _ = stopped(&mut stop) => break,
                a = listener.accept() => a,
            };
            let (tcp, addr) = match accepted {
                Ok(a) => a,
                // Out of file descriptors and the like: back off a little.
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let Some((permit, evicted)) = self.admit(addr.ip()) else {
                bump(&self.counters.refused);
                drop(tcp);
                continue;
            };
            let me = self.clone();
            tokio::spawn(async move { me.connection(tcp, permit, evicted).await });
        }
        // A tick under way (an hourly `maintain` writing the PKI) finishes
        // before this returns, so a caller that waits for `serve` (a
        // secrets-key reseal) knows nothing writes the PKI after.
        if let Some(ticks) = ticks {
            let _ = ticks.await;
        }
    }

    /// A slot for a connection from `ip`, and the signal that a newcomer
    /// took it; `None` over a prefix cap, or with every slot past `Open`.
    fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<(Permit, oneshot::Receiver<()>)> {
        let caps = [
            self.config.max_pending_per_ip,
            self.config.max_pending_per_subnet,
            self.config.max_pending_per_site,
        ];
        let admitted =
            lock(&self.gate).admit(prefixes(ip), caps, self.config.max_pending, Instant::now());
        let Admitted::Slot { id, evicted, took } = admitted else {
            return None;
        };
        if took {
            bump(&self.counters.evicted);
        }
        Some((
            Permit {
                server: self.clone(),
                id,
            },
            evicted,
        ))
    }

    async fn connection(
        self: Arc<Self>,
        tcp: TcpStream,
        permit: Permit,
        evicted: oneshot::Receiver<()>,
    ) {
        let _ = tcp.set_nodelay(true);
        let handshake = timeout(self.config.handshake_timeout, self.handshake(tcp, &permit));
        // The sender is dropped once the connection is past `Open`, which
        // closes this branch without ending the handshake.
        let accepted = tokio::select! {
            Ok(()) = evicted => return,
            a = handshake => a,
        };
        match accepted {
            Err(_) => bump(&self.counters.handshake_timeouts),
            Ok(None) => bump(&self.counters.handshake_failures),
            Ok(Some(Accepted::Join(tls, request))) => {
                // The redeem runs to completion once the request is in: a
                // timeout here would spend the token and drop the grant.
                // (A worker whose reply is lost anyway can ask again with
                // the same key, cluster1.) Writing the reply is bounded.
                let reply = self.answer_join(&request).await;
                drop(request);
                let _ = timeout(self.config.handshake_timeout, write_join(tls, &reply)).await;
                drop(permit);
            }
            Ok(Some(Accepted::Cluster(link, identity))) => {
                let peer = Peer {
                    worker: identity.worker,
                    identity: Some(identity),
                    session: 0,
                    minor: 0,
                    stop: None,
                };
                // The slot is held until the session is registered.
                self.session(link, peer, Some(permit)).await;
            }
        }
    }

    async fn handshake(&self, tcp: TcpStream, permit: &Permit) -> Option<Accepted> {
        let acceptor = LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tcp);
        let start = timeout(self.config.client_hello_timeout, acceptor)
            .await
            .ok()?
            .ok()?;
        let config = self.tls.config_for(&start.client_hello())?;
        let tls = start.into_stream(config).await.ok()?;
        if tls.get_ref().1.alpn_protocol() == Some(ALPN_JOIN) {
            let mut tls = Box::new(tls) as BoxIo;
            let request = read_join(&mut tls).await?;
            if !permit.advance(Stage::Joining) {
                return None;
            }
            return Some(Accepted::Join(tls, request));
        }
        // Authenticated before anything else is read.
        let identity = self.tls.identify(tls.get_ref().1)?;
        if !permit.advance(Stage::Identified(identity.worker)) {
            return None;
        }
        // The signature is tungstenite's handshake callback's.
        #[allow(clippy::result_large_err)]
        let check_path = |req: &Request, resp: Response| {
            if req.uri().path() == CLUSTER_PATH {
                Ok(resp)
            } else {
                let mut refusal = ErrorResponse::new(None);
                *refusal.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::NOT_FOUND;
                Err(refusal)
            }
        };
        let ws = tokio_tungstenite::accept_hdr_async_with_config(
            Box::new(tls) as BoxIo,
            check_path,
            Some(ws_config()),
        )
        .await
        .ok()?;
        Some(Accepted::Cluster(Link::ws(ws), identity))
    }

    /// The answer to a join request. Every refusal is the same `Refused`.
    async fn answer_join(&self, request: &[u8]) -> JoinReply {
        bump(&self.counters.join_requests);
        match frame::decode_join_request(request) {
            Ok(req) if req.major == PROTOCOL_MAJOR => {
                let text = Zeroizing::new(req.token);
                match JoinToken::parse(&text) {
                    Ok(token) => self.redeem(token, req.public_key).await,
                    Err(_) => JoinReply::Refused,
                }
            }
            _ => JoinReply::Refused,
        }
    }

    async fn redeem(&self, token: JoinToken, public_key: [u8; 32]) -> JoinReply {
        if *self.shutdown.borrow() {
            return JoinReply::Refused;
        }
        let now = self.clock.now_secs();
        let (reloaded, grant) = self
            .with_pki(move |p| {
                // A token made by another process (the CLI) is in the
                // store, not yet in memory: a live record for it reloads
                // the PKI first, which puts it in memory.
                let mut reloaded = false;
                if !p.pki.coordinator.knows_token(&token) {
                    let Pki {
                        coordinator,
                        store,
                        secrets,
                    } = &mut p.pki;
                    if !matches!(
                        Coordinator::token_live_in_store(store, &token, now),
                        Ok(true)
                    ) {
                        return (false, None);
                    }
                    reloaded = true;
                    if coordinator.reload(store, secrets).is_err() {
                        return (true, None);
                    }
                }
                let Pki {
                    coordinator, store, ..
                } = &mut p.pki;
                (
                    reloaded,
                    coordinator.redeem(store, &token, &public_key, now).ok(),
                )
            })
            .await
            .unwrap_or((false, None));
        if reloaded {
            bump(&self.counters.token_reloads);
        }
        match grant {
            Some(g) => JoinReply::Granted(Box::new(g.into())),
            None => JoinReply::Refused,
        }
    }

    /// Serves the coordinator's built-in worker (§19.2) over in-process
    /// channels, through the same session code as a remote worker.
    pub fn connect_local(self: &Arc<Self>) -> WorkerLink {
        let (coordinator, worker) = local_pair(self.config.session_queue);
        let me = self.clone();
        tokio::spawn(async move {
            me.session(
                coordinator,
                Peer {
                    worker: WorkerId::LOCAL,
                    identity: None,
                    session: 0,
                    minor: 0,
                    stop: None,
                },
                None,
            )
            .await;
        });
        worker
    }

    fn send_timeout(&self) -> Duration {
        self.config.heartbeat * self.config.heartbeat_timeout_beats.max(1)
    }

    /// Serves one session. `permit`, a remote connection's slot, is given
    /// back once the session is registered.
    async fn session(
        self: Arc<Self>,
        mut link: CoordinatorLink,
        mut peer: Peer,
        permit: Option<Permit>,
    ) {
        let hello = match timeout(self.config.hello_timeout, link.recv()).await {
            Ok(Ok(Some(ToCoordinator::Hello(hello)))) => hello,
            _ => {
                bump(&self.counters.protocol_errors);
                drop(permit);
                self.finish(&mut link, Some(StopReason::Protocol)).await;
                return;
            }
        };
        if hello.major != PROTOCOL_MAJOR {
            bump(&self.counters.version_refused);
            let reason = StopReason::VersionMismatch {
                coordinator_major: PROTOCOL_MAJOR,
            };
            drop(permit);
            self.finish(&mut link, Some(reason)).await;
            return;
        }
        if WorkerId(hello.worker) != peer.worker {
            bump(&self.counters.protocol_errors);
            drop(permit);
            self.finish(&mut link, Some(StopReason::IdentityMismatch))
                .await;
            return;
        }

        let id = self.next_session.fetch_add(1, Ordering::Relaxed);
        peer.session = id;
        peer.minor = hello.minor;
        let (ctl_tx, mut ctl) = mpsc::channel(self.config.session_queue.max(1));
        let budget = self.config.session_queue_bytes.clamp(1, u32::MAX as usize);
        let (stop_tx, mut stop) = watch::channel(None);
        peer.stop = Some(stop.clone());
        let (drain_tx, mut drain) = mpsc::channel(1);
        let now_ms = self.clock.now_ms();
        // Read before the fleet lock: the source takes locks of its own.
        let source = lock(&self.pause_source).clone();
        let saved_pause = source.is_some_and(|f| f(peer.worker));
        let state_draining;
        {
            let mut fleet = lock(&self.fleet);
            if *self.shutdown.borrow() {
                drop(fleet);
                drop(permit);
                self.finish(&mut link, Some(StopReason::Shutdown)).await;
                return;
            }
            let state = fleet
                .workers
                .entry(peer.worker)
                .or_insert_with(|| WorkerState {
                    session: None,
                    identity: None,
                    last_seen_ms: now_ms,
                    connected_ms: now_ms,
                    version: None,
                    offset_ms: 0,
                    skewed: false,
                    draining: false,
                    paused: false,
                    stopped: false,
                    stats: Stats::default(),
                    capabilities: Capabilities::default(),
                    last_ack: None,
                    holding: None,
                    last_round_ms: None,
                });
            if let Some(old) = state.session.take() {
                old.stop(StopReason::Replaced);
            }
            state.session = Some(SessionSlot {
                id,
                ctl: ctl_tx,
                bytes: Arc::new(Semaphore::new(budget)),
                budget,
                stop: stop_tx,
                drain: drain_tx,
                about: false,
                crawl_down: false,
            });
            state.identity = peer.identity.clone();
            state.stopped = false;
            state.last_seen_ms = now_ms;
            state.connected_ms = now_ms;
            // A worker that reports no version this session (an older
            // build) shows none, not the one before it.
            state.version = None;
            // A drain survives a reconnect: it's asked for again below.
            state.last_ack = None;
            state.holding = None;
            // Each session's first list is carried out (CLUSTER-01): a
            // worker back within one heartbeat interval of its last list
            // would otherwise be refused and keep the leases it lost.
            state.last_round_ms = None;
            state.capabilities = hello.capabilities;
            if saved_pause && peer.worker != WorkerId::LOCAL {
                state.paused = true;
            }
            self.leases.heartbeat(peer.worker, now_ms.div_euclid(1000));
            state_draining = fleet.workers.get(&peer.worker).is_some_and(|s| s.draining);
        }
        drop(permit);
        bump(&self.counters.sessions);

        let welcome = ToWorker::Welcome(Welcome {
            major: PROTOCOL_MAJOR,
            minor: PROTOCOL_MINOR,
            worker: peer.worker.0,
            heartbeat_ms: u32::try_from(self.config.heartbeat.as_millis()).unwrap_or(u32::MAX),
            lease_ttl_secs: u32::try_from(self.config.lease_ttl_secs).unwrap_or(u32::MAX),
            renew_now: peer.identity.as_ref().is_some_and(|p| p.renew_now),
        });
        let mut greeted = true;
        let mut greeting = vec![welcome, ToWorker::Assign(Assign::default())];
        if state_draining {
            greeting.push(ToWorker::Drain);
        }
        for msg in greeting {
            greeted = greeted && self.send_on(&peer, &mut link, msg).await;
        }
        // A re-grant may have waited for this worker.
        self.regrant().await;
        let reason = if greeted {
            self.serve_session(&peer, &mut link, &mut ctl, &mut stop, &mut drain)
                .await
        } else {
            *stop.borrow()
        };
        self.finish(&mut link, reason).await;
        let mut fleet = lock(&self.fleet);
        if let Some(state) = fleet.workers.get_mut(&peer.worker)
            && state.session.as_ref().is_some_and(|s| s.id == id)
        {
            state.session = None;
            state.holding = None;
        }
    }

    /// The session's loop, until it stops (with the reason to send) or the
    /// connection ends.
    async fn serve_session(
        &self,
        peer: &Peer,
        link: &mut CoordinatorLink,
        ctl: &mut mpsc::Receiver<Queued>,
        stop: &mut watch::Receiver<Option<StopReason>>,
        drain: &mut mpsc::Receiver<()>,
    ) -> Option<StopReason> {
        loop {
            tokio::select! {
                biased;
                r = stop_reason(stop) => return Some(r),
                Some(()) = drain.recv() => {
                    if !self.send_on(peer, link, ToWorker::Drain).await {
                        break;
                    }
                }
                m = ctl.recv() => match m {
                    // The permit is held until the message is on the wire.
                    Some((msg, _permit)) => {
                        if !self.send_on(peer, link, msg).await {
                            break;
                        }
                    }
                    None => return None,
                },
                r = link.recv() => match r {
                    Ok(Some(msg)) => {
                        if let Flow::Stop(reason) = self.handle(peer, msg, link).await {
                            return Some(reason);
                        }
                    }
                    Ok(None) => return None,
                    Err(_) => {
                        bump(&self.counters.protocol_errors);
                        return Some(StopReason::Protocol);
                    }
                },
            }
        }
        // A send failed: the stop it raced, if that's why.
        *stop.borrow()
    }

    /// Sends one message, giving up on a peer that doesn't read for three
    /// heartbeats, or as soon as the session is told to stop.
    async fn send_on(&self, peer: &Peer, link: &mut CoordinatorLink, msg: ToWorker) -> bool {
        let send = timeout(self.send_timeout(), link.send(msg));
        let Some(stop) = &peer.stop else {
            return matches!(send.await, Ok(Ok(())));
        };
        let mut stop = stop.clone();
        tokio::select! {
            biased;
            _ = stop_reason(&mut stop) => false,
            r = send => matches!(r, Ok(Ok(()))),
        }
    }

    /// Ends a connection: `Stop` with `reason` if there is one, then the
    /// close. A revoked, replaced or silent peer gets them only if they go
    /// within [`QUICK_CLOSE`].
    async fn finish(&self, link: &mut CoordinatorLink, reason: Option<StopReason>) {
        let bound = match reason {
            Some(StopReason::Revoked | StopReason::Replaced | StopReason::HeartbeatTimeout) => {
                QUICK_CLOSE
            }
            _ => self.send_timeout(),
        };
        if let Some(reason) = reason {
            let _ = timeout(bound, link.send(ToWorker::Stop(reason))).await;
        }
        let _ = timeout(bound, link.close()).await;
    }

    async fn handle(&self, peer: &Peer, msg: ToCoordinator, link: &mut CoordinatorLink) -> Flow {
        let w = peer.worker;
        match msg {
            ToCoordinator::Hello(_) => {
                bump(&self.counters.protocol_errors);
                Flow::Stop(StopReason::Protocol)
            }
            ToCoordinator::Heartbeat(hb) => {
                let Some(ack) = self.heartbeat(peer, &hb) else {
                    // Replaced or revoked in the meantime: stopping.
                    return Flow::Continue;
                };
                self.reply(peer, link, ToWorker::HeartbeatAck(ack)).await
            }
            ToCoordinator::Claim(mut batch) => {
                if batch
                    .items
                    .iter()
                    .any(|i| SourceId::new(i.source).is_none())
                {
                    bump(&self.counters.protocol_errors);
                    return Flow::Stop(StopReason::Protocol);
                }
                // Commits from here on are remembered, so one racing the
                // store check is still caught (`claim_batch`).
                let checked_at = self.leases.commit_seq();
                let checks = match &self.stored {
                    Some(check) => {
                        let check = check.clone();
                        let keys: Vec<InfoHash> =
                            batch.items.iter().map(|i| InfoHash(i.key)).collect();
                        let w = peer.worker;
                        let checked = tokio::task::spawn_blocking(move || {
                            let checks = check.key_checks(&keys);
                            // A key not for this worker is denied as stored.
                            // `only` marks those the store alone would have
                            // let through (free, or a failed read), which
                            // `claim` counts where it answers stored.
                            let mut only = Vec::with_capacity(keys.len());
                            let checks = checks
                                .into_iter()
                                .zip(&keys)
                                .map(|(c, k)| {
                                    let x = check.excludes(w, k);
                                    only.push(x && matches!(c, KeyCheck::Free | KeyCheck::Unknown));
                                    if x { KeyCheck::Stored } else { c }
                                })
                                .collect::<Vec<_>>();
                            (checks, only)
                        });
                        match checked.await {
                            Ok((s, only)) if s.len() == batch.items.len() => Some((s, only)),
                            // Fails closed: a check that died or came back
                            // short grants nothing (#607's review).
                            _ => None,
                        }
                    }
                    None => Some((
                        vec![KeyCheck::Free; batch.items.len()],
                        vec![false; batch.items.len()],
                    )),
                };
                let items = match checks {
                    Some((checks, only)) => {
                        self.claim(peer, &mut batch.items, &checks, &only, checked_at)
                    }
                    None => {
                        bump(&self.counters.check_failures);
                        self.counters
                            .busy_check_failed
                            .fetch_add(batch.items.len() as u64, Ordering::Relaxed);
                        batch
                            .items
                            .iter()
                            .map(|i| GrantItem::Denied {
                                key: i.key,
                                reason: DenyReason::Busy,
                            })
                            .collect()
                    }
                };
                self.reply(
                    peer,
                    link,
                    ToWorker::Grants(GrantBatch {
                        batch: batch.batch,
                        items,
                    }),
                )
                .await
            }
            ToCoordinator::Outcome(report) => {
                self.outcome(peer, &report.items);
                Flow::Continue
            }
            ToCoordinator::Renew { public_key } => {
                let reply = match &peer.identity {
                    Some(identity) => self.renew(identity.clone(), public_key).await,
                    None => ToWorker::RenewRefused(RenewRefusal::Failed),
                };
                self.reply(peer, link, reply).await
            }
            ToCoordinator::Drained => {
                {
                    let mut fleet = lock(&self.fleet);
                    if !fleet.is_current(peer) {
                        return Flow::Stop(StopReason::Drained);
                    }
                    // Not a re-grant target from here: a worker stopping on
                    // its own (CLUSTER-05) isn't marked draining, and the
                    // re-grant below would hand its keys straight back.
                    if let Some(state) = fleet.workers.get_mut(&w) {
                        state.session = None;
                        state.holding = None;
                        state.stopped = true;
                    }
                    // And it rests before it gets keys again.
                    let now = self.clock.now_secs();
                    self.leases.evict(w);
                    self.leases
                        .rest(w, now.saturating_add(REST_AFTER_DRAIN_SECS));
                }
                self.regrant().await;
                Flow::Stop(StopReason::Drained)
            }
            ToCoordinator::Results(batch) | ToCoordinator::Counters(batch)
                if !lock(&self.fleet).is_current(peer) =>
            {
                // A replaced or revoked session's payload isn't taken; the
                // worker sends it again on its current session.
                let _ = batch;
                Flow::Continue
            }
            ToCoordinator::Results(batch) => {
                let id = batch.batch;
                let accepted = self.sink.as_ref().is_some_and(|s| s.results(w, batch));
                self.accepted(peer, link, id, accepted).await
            }
            ToCoordinator::Counters(batch) => {
                let id = batch.batch;
                let accepted = self.sink.as_ref().is_some_and(|s| s.counters(w, batch));
                self.accepted(peer, link, id, accepted).await
            }
            // As for payloads: a replaced or revoked session's answers
            // aren't taken.
            ToCoordinator::SnapshotAck(ack) => {
                if let Some(sink) = &self.sink
                    && lock(&self.fleet).is_current(peer)
                {
                    sink.snapshot_ack(w, ack);
                }
                Flow::Continue
            }
            ToCoordinator::Reverified(reply) => {
                if let Some(sink) = &self.sink
                    && lock(&self.fleet).is_current(peer)
                {
                    sink.reverified(w, reply);
                }
                Flow::Continue
            }
            ToCoordinator::Holding(part) => {
                let Some((answer, ended)) = self.holding(peer, part) else {
                    return Flow::Continue;
                };
                if let ReconcileAnswer::Done { returned, .. } = answer.answer
                    && returned > 0
                {
                    self.regrant().await;
                }
                // The leases it listed that ended while it was away
                // (X-cluster-reconcile-keys-b), before the answer, so the
                // worker stops fetching them before it acts on the answer.
                for chunk in ended.chunks(MAX_HOLDING_BATCH) {
                    let msg = ToWorker::Ended(Ended {
                        round: answer.round,
                        leases: HeldList(chunk.to_vec()),
                    });
                    if let Flow::Stop(why) = self.reply(peer, link, msg).await {
                        return Flow::Stop(why);
                    }
                }
                self.reply(peer, link, ToWorker::Reconciled(answer)).await
            }
            ToCoordinator::About { version } => self.about(peer, version),
            ToCoordinator::CrawlInterface { down } => self.crawl_interface(peer, down),
        }
    }

    /// A worker's `CrawlInterface` (minor 3): kept on its session, as
    /// often as it changes. Refused like any invalid frame from a worker
    /// that said an older minor in `Hello`; a replaced session's is
    /// ignored.
    fn crawl_interface(&self, peer: &Peer, down: bool) -> Flow {
        if peer.minor < MINOR_CRAWL_INTERFACE {
            bump(&self.counters.protocol_errors);
            return Flow::Stop(StopReason::Protocol);
        }
        let mut fleet = lock(&self.fleet);
        if let Some(slot) = fleet
            .workers
            .get_mut(&peer.worker)
            .and_then(|state| state.session.as_mut())
            .filter(|s| s.id == peer.session)
        {
            slot.crawl_down = down;
        }
        Flow::Continue
    }

    /// A worker's `About` (minor 2). Refused like any invalid frame from a
    /// worker that said an older minor in `Hello`, or the second time in a
    /// session; a replaced session's is ignored.
    fn about(&self, peer: &Peer, version: String) -> Flow {
        if peer.minor < MINOR_ABOUT {
            bump(&self.counters.protocol_errors);
            return Flow::Stop(StopReason::Protocol);
        }
        let mut fleet = lock(&self.fleet);
        let Some(state) = fleet.workers.get_mut(&peer.worker) else {
            return Flow::Continue;
        };
        let Some(slot) = state.session.as_mut().filter(|s| s.id == peer.session) else {
            return Flow::Continue;
        };
        if slot.about {
            bump(&self.counters.protocol_errors);
            return Flow::Stop(StopReason::Protocol);
        }
        slot.about = true;
        state.version = Some(version);
        Flow::Continue
    }

    /// One part of a worker's reconcile list (module docs). The answer
    /// once the last part is in, with the listed leases the coordinator no
    /// longer holds for the worker (for [`ToWorker::Ended`]; empty for a
    /// worker below minor 4 or a refused round); `None` before.
    fn holding(&self, peer: &Peer, part: Holding) -> Option<(Reconciled, Vec<HeldLease>)> {
        let w = peer.worker;
        let refused = || {
            bump(&self.counters.reconcile_refused);
            Some((
                Reconciled {
                    round: part.round,
                    answer: ReconcileAnswer::Refused,
                },
                Vec::new(),
            ))
        };
        let mut fleet = lock(&self.fleet);
        // A replaced or revoked session's list touches nothing, not even
        // the current session's round.
        let state = match fleet.workers.get_mut(&w) {
            Some(state) if state.session.as_ref().is_some_and(|s| s.id == peer.session) => state,
            _ => return if part.last { refused() } else { None },
        };
        let stands = w != WorkerId::LOCAL && !state.paused;
        let prior = state.holding.take();
        let mut g = match prior {
            _ if part.part == 0 => Gathering {
                session: peer.session,
                round: part.round,
                next: Some(0),
                listed: HashSet::new(),
                unknown: 0,
                ended: Vec::new(),
                ended_over: false,
            },
            Some(g) if g.session == peer.session && g.round == part.round => g,
            // A part of a round this session didn't start: refused.
            _ => Gathering {
                session: peer.session,
                round: part.round,
                next: None,
                listed: HashSet::new(),
                unknown: 0,
                ended: Vec::new(),
                ended_over: false,
            },
        };
        if !stands || g.next != Some(part.part) {
            g.next = None;
        }
        if g.next.is_some() {
            let leases: Vec<(InfoHash, Token)> = part
                .leases
                .0
                .iter()
                .map(|l| (InfoHash(l.key), Token(l.token)))
                .collect();
            // By pair, under one lock: a token held for one key says
            // nothing of another key listed under it.
            let mask = self.leases.held_mask(w, &leases);
            let held: Vec<Token> = leases
                .iter()
                .zip(&mask)
                .filter(|&(_, &h)| h)
                .map(|(&(_, t), _)| t)
                .collect();
            g.unknown += (leases.len() - held.len()) as u64;
            let not_held = mask.iter().filter(|&&h| !h).count();
            if g.ended.len() + not_held > MAX_ENDED {
                g.ended_over = true;
                g.ended = Vec::new();
            }
            if peer.minor >= MINOR_ENDED && !g.ended_over {
                g.ended.extend(
                    part.leases
                        .0
                        .iter()
                        .zip(&mask)
                        .filter(|&(_, &h)| !h)
                        .map(|(l, _)| *l),
                );
            }
            g.listed.extend(held);
            g.next = Some(part.part + 1);
        }
        if !part.last {
            state.holding = Some(g);
            return None;
        }
        let now_ms = self.clock.now_ms();
        let every = i64::try_from(self.config.heartbeat.as_millis()).unwrap_or(i64::MAX);
        let too_soon = state
            .last_round_ms
            .is_some_and(|at| now_ms.saturating_sub(at) < every);
        if g.next.is_none() || too_soon {
            return refused();
        }
        state.last_round_ms = Some(now_ms);
        // Under the fleet lock, so no grant on this session lands between
        // the list and the return.
        let returned = self.leases.reconcile(w, peer.session, &g.listed);
        let leases = self.leases.held_by(w);
        drop(fleet);
        self.counters
            .reconcile_returned
            .fetch_add(returned as u64, Ordering::Relaxed);
        self.counters
            .reconcile_unknown
            .fetch_add(g.unknown, Ordering::Relaxed);
        self.counters
            .reconcile_ended
            .fetch_add(g.ended.len() as u64, Ordering::Relaxed);
        let n = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
        Some((
            Reconciled {
                round: part.round,
                answer: ReconcileAnswer::Done {
                    returned: n(returned),
                    unknown: u32::try_from(g.unknown).unwrap_or(u32::MAX),
                    leases: n(leases),
                },
            },
            g.ended,
        ))
    }

    async fn accepted(
        &self,
        peer: &Peer,
        link: &mut CoordinatorLink,
        batch: u64,
        accepted: bool,
    ) -> Flow {
        if !accepted {
            bump(&self.counters.inbound_refused);
        }
        self.reply(peer, link, ToWorker::Accepted { batch, accepted })
            .await
    }

    async fn reply(&self, peer: &Peer, link: &mut CoordinatorLink, msg: ToWorker) -> Flow {
        if self.send_on(peer, link, msg).await {
            return Flow::Continue;
        }
        // Told to stop while sending: that reason, not a protocol error.
        let stopped = peer.stop.as_ref().and_then(|s| *s.borrow());
        Flow::Stop(stopped.unwrap_or(StopReason::Protocol))
    }

    /// Records a heartbeat: renews the worker's leases and estimates its
    /// clock offset θ (worker minus coordinator). With `t0` the worker's
    /// send time and `t1` our receive time, and `t2`/`t3` our last
    /// acknowledgement's send time and the worker's receive time,
    /// θ = ((t0 − t1) + (t3 − t2)) / 2, which cancels symmetric latency.
    /// Before the first acknowledgement comes back, θ ≈ t0 − t1.
    fn heartbeat(&self, peer: &Peer, hb: &Heartbeat) -> Option<HeartbeatAck> {
        let w = peer.worker;
        let t1 = self.clock.now_ms();
        let mut fleet = lock(&self.fleet);
        if !fleet.is_current(peer) {
            return None;
        }
        self.leases.heartbeat(w, t1.div_euclid(1000));
        let leases = u32::try_from(self.leases.held_by(w)).unwrap_or(u32::MAX);
        let state = fleet.workers.get_mut(&w)?;
        let forward = i128::from(hb.sent_ms) - i128::from(t1);
        let offset = match (hb.last_ack, state.last_ack) {
            (Some(echo), Some((seq, t2))) if echo.seq == seq => {
                (forward + (i128::from(echo.received_ms) - i128::from(t2))) / 2
            }
            _ => forward,
        };
        let offset = clamp(offset);
        let skewed = offset.unsigned_abs() > self.config.max_skew_ms.unsigned_abs();
        if skewed && !state.skewed {
            bump(&self.counters.skew_flags);
        }
        state.offset_ms = offset;
        state.skewed = skewed;
        state.last_seen_ms = t1;
        state.stats = hb.stats;
        state.last_ack = Some((hb.seq, t1));
        Some(HeartbeatAck {
            seq: hb.seq,
            coordinator_ms: t1,
            offset_ms: offset,
            skewed,
            leases,
        })
    }

    /// Grants or denies each claimed key. A session that is no longer the
    /// worker's current one (revoked, replaced or stopped while the claim
    /// waited on the store check) gets no lease: every key is denied as if
    /// draining, and the session is about to stop. Keys over what the
    /// [`GrantAdmission`] hook allows are denied as busy. A key held by
    /// another worker has its source merged into that lease and its peer
    /// hints relayed to the holder (§19.3).
    fn claim(
        &self,
        peer: &Peer,
        items: &mut [ClaimItem],
        checks: &[KeyCheck],
        excluded_only: &[bool],
        checked_at: u64,
    ) -> Vec<GrantItem> {
        let w = peer.worker;
        let now_ms = self.clock.now_ms();
        let now = now_ms.div_euclid(1000);
        let skew = self.config.max_skew_ms.abs();
        let (earliest, latest) = (now_ms.saturating_sub(skew), now_ms.saturating_add(skew));
        let ttl_secs = u32::try_from(self.config.lease_ttl_secs).unwrap_or(u32::MAX);
        let fleet = lock(&self.fleet);
        let current = fleet.is_current(peer);
        let (draining, offset) = fleet
            .workers
            .get(&w)
            .map_or((true, 0), |s| (s.draining || !current, s.offset_ms));
        // A paused worker is denied as if draining (WK-14).
        let draining = draining || fleet.workers.get(&w).is_some_and(|s| s.paused);
        let mut out: Vec<Option<GrantItem>> = vec![None; items.len()];
        let mut asks: Vec<(usize, Claim)> = Vec::with_capacity(items.len());
        for (i, (item, &check)) in items.iter().zip(checks).enumerate() {
            let key = item.key;
            let deny = |reason| Some(GrantItem::Denied { key, reason });
            if draining {
                out[i] = deny(DenyReason::Draining);
            } else if matches!(check, KeyCheck::Stored | KeyCheck::Held) {
                // Denied as stored only because it's excluded for `w`.
                if excluded_only.get(i).copied().unwrap_or(false) {
                    bump(&self.counters.denied_excluded);
                }
                out[i] = deny(DenyReason::Stored);
            } else if check == KeyCheck::Unknown {
                // Not known to be stored: "claim again later" (#615's review).
                bump(&self.counters.busy_unknown);
                out[i] = deny(DenyReason::Busy);
            } else if let Some(source) = SourceId::new(item.source) {
                // Discovery times are the worker's clock; correct them (§19.3).
                // Then clamped to now ± the skew limit: a worker's clock
                // never puts a key in another hour's cohort (§10.9.3).
                let at = clamp(i128::from(item.discovered_ms) - i128::from(offset))
                    .clamp(earliest, latest)
                    .div_euclid(1000);
                let claim = Claim {
                    key: InfoHash(key),
                    source,
                    strategy: item.strategy,
                    at,
                };
                asks.push((i, claim));
            }
        }
        let claims: Vec<Claim> = asks.iter().map(|(_, c)| *c).collect();
        // Admission applies to new leases only, under the authority's lock;
        // keys held elsewhere still merge their source and relay hints (one
        // waiting for its saved row does on a later claim).
        let admit = self
            .admission
            .as_ref()
            .map(|gate| move |wanted: usize| gate.admit(w, wanted));
        let admit_ref = admit.as_ref().map(|f| f as &dyn Fn(usize) -> usize);
        let answers = self
            .leases
            .claim_batch(w, &claims, now, admit_ref, Some(checked_at));
        // Hints per holder, one message each.
        let mut relays: HashMap<WorkerId, Vec<HintItem>> = HashMap::new();
        // Leases handed to the claimer on this session (WK-11b).
        let mut delivered: Vec<(InfoHash, Token)> = Vec::new();
        for (&(i, claim), answer) in asks.iter().zip(answers) {
            let key = claim.key.0;
            let deny = |reason| GrantItem::Denied { key, reason };
            out[i] = Some(match answer {
                BatchAnswer::Busy => {
                    bump(&self.counters.busy);
                    deny(DenyReason::Busy)
                }
                // "Claim again later", as for busy: once it holds fewer.
                BatchAnswer::Capped => {
                    bump(&self.counters.busy_capped);
                    deny(DenyReason::Busy)
                }
                BatchAnswer::Committed => deny(DenyReason::Stored),
                BatchAnswer::Claimed {
                    claimed: Claimed::Granted(token),
                    harvested,
                } => {
                    if harvested {
                        bump(&self.counters.harvested);
                    }
                    delivered.push((claim.key, token));
                    GrantItem::Granted {
                        key,
                        token: token.0,
                        ttl_secs,
                    }
                }
                // A repeated claim by the holder (after a reconnect, say)
                // gets its lease back.
                BatchAnswer::Claimed {
                    claimed: Claimed::Held { holder, token },
                    ..
                } if holder == w => {
                    delivered.push((claim.key, token));
                    GrantItem::Granted {
                        key,
                        token: token.0,
                        ttl_secs,
                    }
                }
                BatchAnswer::Claimed {
                    claimed: Claimed::Held { holder, token },
                    ..
                } => {
                    let mut hints = std::mem::take(&mut items[i].hints);
                    hints.retain(|a| usable_hint(a, self.config.hints_allow_private));
                    if !hints.is_empty() {
                        let list = relays.entry(holder).or_default();
                        if list.len() < MAX_HINT_BATCH {
                            list.push(HintItem {
                                key,
                                token: token.0,
                                hints,
                            });
                        }
                    }
                    deny(DenyReason::HeldElsewhere)
                }
            });
        }
        self.leases.delivered(w, peer.session, &delivered);
        let local_hints = relays.remove(&WorkerId::LOCAL);
        for (holder, hints) in relays {
            let n = hints.len() as u64;
            let sent = fleet
                .workers
                .get(&holder)
                .and_then(|s| s.session.as_ref())
                .is_some_and(|slot| slot.try_send_spare(ToWorker::Hints(hints)));
            if sent {
                self.counters.hints_relayed.fetch_add(n, Ordering::Relaxed);
            }
        }
        drop(fleet);
        if let Some(hints) = local_hints
            && let Some(sink) = &self.sink
        {
            self.counters
                .hints_relayed
                .fetch_add(hints.len() as u64, Ordering::Relaxed);
            sink.local_hints(hints);
        }
        out.into_iter().flatten().collect()
    }

    /// Accepts outcomes. One counts only with the current token from the
    /// current holder; anything else is stale and ignored, so a key is
    /// never counted twice (§19.3). `PeerFound` and `Lost` are terminal
    /// losses (their reason is the funnel's loss code) and end the lease.
    /// `Fetched` is progress: the lease stays until its result is committed
    /// under the same token (the commit ends it, as for the built-in
    /// worker), so the funnel gets its stored or lost row. Accepted ones go
    /// to the sink.
    ///
    /// This doesn't ask whether the session is still current: a report from
    /// an older connection of the same worker, with a token that is still
    /// current, is a real outcome (dropping it would strand a lease the new
    /// session's heartbeats keep renewing). A revoked worker's leases were
    /// evicted when it was revoked, so its tokens are already stale.
    fn outcome(&self, peer: &Peer, items: &[OutcomeItem]) {
        let w = peer.worker;
        let now = self.clock.now_secs();
        let mut accepted = Vec::new();
        for item in items {
            let key = InfoHash(item.key);
            let token = Token(item.token);
            let lease = match item.outcome {
                Outcome::Fetched => match self.leases.fetched(w, &key, token, now) {
                    FetchedReport::Marked(lease) => {
                        bump(&self.counters.fetched);
                        Some(lease)
                    }
                    // The commit beat the report (`Fetched` goes out on
                    // `Accepted`): expected, not a stale report.
                    FetchedReport::Committed => continue,
                    FetchedReport::Stale => None,
                },
                // Too large for that worker: the built-in worker, which
                // fetches larger dicts, takes it instead (once per key, and
                // within the worker's hand-back allowance).
                // A key it refuses is never granted to it: it ends here as
                // blocked, as the built-in worker's own intake would end it.
                // The authority records the loss as blocked, while the sink
                // is told the worker's own `Lost { oversize }`: the refusal
                // is the server's, so it deliberately stays off the worker's
                // floor budget, which counts the blocked losses a worker
                // reports itself.
                // The worker's claim carries no size: the built-in worker
                // fetches under its own bound, as for any other key.
                Outcome::Lost { reason }
                    if reason == LOSS_OVERSIZE
                        && self.sink.as_ref().is_some_and(|s| s.refuses_local(&key)) =>
                {
                    self.leases
                        .report(w, &key, token, Some(LOSS_BLOCKED))
                        .inspect(|_| bump(&self.counters.outcomes))
                }
                Outcome::Lost { reason } if reason == LOSS_OVERSIZE && self.sink.is_some() => {
                    match self.leases.hand_to_local(w, &key, token, now) {
                        HandBack::Handed(local, lease) => {
                            let intake = self.sink.as_ref().map_or(LocalIntake::Full, |sink| {
                                sink.handed_back(key, local, lease)
                            });
                            match intake {
                                LocalIntake::Fetching => {
                                    bump(&self.counters.handed_back);
                                    continue;
                                }
                                // Ended by the sink, as blocked.
                                LocalIntake::Refused => {
                                    bump(&self.counters.outcomes);
                                    Some(lease)
                                }
                                // No room: an oversize loss, as before
                                // hand-backs. Never parked: a parked key
                                // would count against no remote worker's
                                // limits, and goes to a remote worker
                                // again when it's re-granted.
                                LocalIntake::Full => self
                                    .leases
                                    .report(WorkerId::LOCAL, &key, local, Some(LOSS_OVERSIZE))
                                    .inspect(|_| bump(&self.counters.outcomes)),
                            }
                        }
                        HandBack::Lost(lease) => {
                            bump(&self.counters.outcomes);
                            Some(lease)
                        }
                        HandBack::Stale => None,
                    }
                }
                Outcome::PeerFound { reason } | Outcome::Lost { reason } => self
                    .leases
                    .report(w, &key, token, Some(reason))
                    .inspect(|_| bump(&self.counters.outcomes)),
            };
            match lease {
                Some(lease) => accepted.push((key, lease, item.outcome)),
                None => bump(&self.counters.stale_reports),
            }
        }
        if !accepted.is_empty()
            && let Some(sink) = &self.sink
        {
            sink.outcomes(w, accepted);
        }
    }

    /// PKI reloads made for join tokens not in memory.
    #[cfg(test)]
    pub(crate) fn token_reloads(&self) -> u64 {
        self.counters.token_reloads.load(Ordering::Relaxed)
    }

    /// [`outcome`](Self::outcome) as if from `worker`'s session.
    #[cfg(test)]
    pub(crate) fn outcome_as(&self, worker: WorkerId, items: &[OutcomeItem]) {
        let peer = Peer {
            worker,
            identity: None,
            session: 0,
            minor: 0,
            stop: None,
        };
        self.outcome(&peer, items);
    }

    async fn renew(&self, identity: PeerIdentity, public_key: [u8; 32]) -> ToWorker {
        let now = self.clock.now_secs();
        let result = self
            .with_pki(move |p| {
                p.pki.coordinator.reload(&p.pki.store, &p.pki.secrets)?;
                let Pki {
                    coordinator, store, ..
                } = &mut p.pki;
                coordinator.renew(store, &identity, &public_key, now)
            })
            .await;
        match result {
            Some(Ok(grant)) => ToWorker::Renewed(Box::new(grant.into())),
            Some(Err(ClusterError::TooSoon)) => ToWorker::RenewRefused(RenewRefusal::TooSoon),
            Some(Err(ClusterError::Revoked)) => ToWorker::RenewRefused(RenewRefusal::Revoked),
            Some(Err(ClusterError::Expired)) => ToWorker::RenewRefused(RenewRefusal::Expired),
            _ => ToWorker::RenewRefused(RenewRefusal::Failed),
        }
    }

    /// One heartbeat tick (see the module docs). The server runs it every
    /// heartbeat; tests call it by hand.
    pub async fn tick(&self) {
        bump(&self.counters.ticks);
        let now_ms = self.clock.now_ms();
        let now = now_ms.div_euclid(1000);
        let every = self.config.maintain_every_secs;
        if !matches!(
            self.with_pki(move |p| p.refresh(now, every)).await,
            Some(Ok(()))
        ) {
            // The previous state stays in force; the next tick tries again.
            bump(&self.counters.pki_errors);
        }
        {
            let mut fleet = lock(&self.fleet);
            self.sweep(&mut fleet, now_ms);
            self.leases.expire(now);
        }
        self.regrant().await;
    }

    /// Stops sessions whose certificate no longer stands (returning their
    /// leases) and sessions silent for too long.
    fn sweep(&self, fleet: &mut Fleet, now_ms: i64) {
        let silent_ms = i64::try_from(self.send_timeout().as_millis()).unwrap_or(i64::MAX);
        let mut revoked = Vec::new();
        for (&w, state) in &mut fleet.workers {
            let standing = state
                .identity
                .as_ref()
                .is_none_or(|id| self.tls.still_valid(id));
            if !standing && self.tls.worker_stands(w) {
                // Only this session's certificate lapsed; a renewed one
                // stands. The session ends and the worker reconnects with
                // that, keeping its state (a pause or drain included) and
                // its leases, which its reconnect lists.
                if let Some(slot) = state.session.take() {
                    slot.stop(StopReason::Shutdown);
                }
                state.holding = None;
                continue;
            }
            if !standing {
                // Connected or not, a worker without a standing
                // certificate loses its leases (§19.6).
                revoked.push(w);
                if let Some(slot) = state.session.take() {
                    slot.stop(StopReason::Revoked);
                    bump(&self.counters.revoked);
                }
                continue;
            }
            let Some(slot) = &state.session else {
                continue;
            };
            if now_ms.saturating_sub(state.last_seen_ms) > silent_ms {
                slot.stop(StopReason::HeartbeatTimeout);
                state.session = None;
                state.holding = None;
            }
        }
        for w in revoked {
            self.leases.evict(w);
            self.leases.set_worker_cap(w, None);
            // Its certificates are gone, so it can't come back under this
            // id: forget it rather than check it every tick.
            fleet.workers.remove(&w);
        }
        self.regrant_unchecked(fleet, now_ms.div_euclid(1000));
    }

    /// The workers a re-grant may go to: connected, neither draining nor
    /// paused.
    fn regrant_targets(fleet: &Fleet) -> Vec<WorkerId> {
        fleet
            .workers
            .iter()
            .filter(|(_, s)| s.session.is_some() && !s.draining && !s.paused)
            .map(|(&w, _)| w)
            .collect()
    }

    /// [`regrant`](Self::regrant) from code that holds the fleet lock and
    /// can't wait: only for a server without a store check. With one, the
    /// keys wait for the next `regrant` (every tick, at the latest).
    fn regrant_unchecked(&self, fleet: &mut Fleet, now: i64) {
        if self.stored.is_some() {
            return;
        }
        let targets = Self::regrant_targets(fleet);
        if targets.is_empty() || self.leases.pending() == 0 {
            return;
        }
        for (w, keys) in self.leases.regrant_pending(&targets, MAX_GRANT_BATCH, now) {
            self.send_regrants(fleet, w, keys);
        }
    }

    /// Grants keys whose lease ended without an outcome to the connected,
    /// non-draining workers holding the fewest leases, as unsolicited
    /// `Grants` (batch 0). Keys wait while no worker is available, or go
    /// back to waiting if a worker's queue is full.
    ///
    /// With a store check, every key is checked first, as a claim is
    /// (#607's review): the keys are leased to their targets under the
    /// fleet lock, the lock is released for the check, and once it's taken
    /// again each key is acted on only if its target still holds it under
    /// the same token ([`KeyCheck`] says what becomes of it). Cancelled
    /// during the check, every reserved key waits again.
    async fn regrant(&self) {
        let Some(check) = self.stored.clone() else {
            let mut fleet = lock(&self.fleet);
            self.regrant_unchecked(&mut fleet, self.clock.now_secs());
            return;
        };
        let batches = {
            let fleet = lock(&self.fleet);
            let targets = Self::regrant_targets(&fleet);
            if targets.is_empty() || self.leases.pending() == 0 {
                return;
            }
            // Leased to their targets now, so no other claim or re-grant
            // can take them while the check runs; nothing is sent yet. A
            // key goes to no target the check excludes it for.
            let skip = |w: WorkerId, k: &InfoHash| check.excludes(w, k);
            let batches = self.leases.regrant_pending_except(
                &targets,
                MAX_GRANT_BATCH,
                self.clock.now_secs(),
                &skip,
            );
            // Marked for the target's session already, so its reconcile
            // meanwhile leaves them (WK-11b).
            for (w, keys) in &batches {
                if let Some(slot) = fleet.workers.get(w).and_then(|s| s.session.as_ref()) {
                    self.leases.delivered(*w, slot.id, keys);
                }
            }
            batches
        };
        if batches.is_empty() {
            return;
        }
        // Requeued if this future is dropped while the check runs (an
        // admin's revoke whose request went away): nothing stays reserved.
        let reserved = Reserved {
            leases: &self.leases,
            batches,
        };
        let keys: Vec<InfoHash> = reserved
            .batches
            .iter()
            .flat_map(|(_, ks)| ks.iter().map(|&(k, _)| k))
            .collect();
        let n = keys.len();
        let answer = {
            let check = check.clone();
            tokio::task::spawn_blocking(move || check.key_checks(&keys))
        }
        .await
        .ok()
        .filter(|a| a.len() == n);
        let batches = reserved.disarm();
        let mut fleet = lock(&self.fleet);
        // A check that died or came back short counts here; a key's own
        // failed read is the store check's to count (#607's review).
        let answer = answer.unwrap_or_else(|| {
            bump(&self.counters.check_failures);
            vec![KeyCheck::Unknown; n]
        });
        let mut answer = answer.into_iter();
        let stored = &check;
        for (w, ks) in batches {
            let mut send = Vec::with_capacity(ks.len());
            for (key, token) in ks {
                let check = answer.next().unwrap_or(KeyCheck::Unknown);
                // Re-validated under the lock: a key whose lease changed
                // while the check ran (expired, evicted, granted again)
                // is left alone.
                let current = self
                    .leases
                    .get(&key)
                    .is_some_and(|l| l.holder == w && l.token == token);
                if !current {
                    continue;
                }
                // Excluded for `w` since it was reserved (the store check
                // changed meanwhile): it waits again.
                let check = if check == KeyCheck::Free && stored.excludes(w, &key) {
                    KeyCheck::Unknown
                } else {
                    check
                };
                // Each ends only under `w`'s current token.
                match check {
                    KeyCheck::Free => send.push((key, token)),
                    KeyCheck::Stored => {
                        self.leases.report(w, &key, token, None);
                    }
                    KeyCheck::Held => {
                        self.leases.report(w, &key, token, Some(LOSS_BLOCKED));
                    }
                    KeyCheck::Unknown => {
                        self.leases.requeue_back(&key, token);
                    }
                }
            }
            if send.is_empty() {
                continue;
            }
            // The target may have gone, drained or paused meanwhile.
            let usable = fleet
                .workers
                .get(&w)
                .is_some_and(|s| s.session.is_some() && !s.draining && !s.paused);
            if usable {
                self.send_regrants(&mut fleet, w, send);
            } else {
                for (key, token) in send {
                    self.leases.requeue(&key, token);
                }
            }
        }
    }

    /// Sends one worker its re-granted keys, or takes the leases back if
    /// its queue is full.
    fn send_regrants(&self, fleet: &mut Fleet, w: WorkerId, keys: Regranted) {
        let ttl_secs = u32::try_from(self.config.lease_ttl_secs).unwrap_or(u32::MAX);
        let items: Vec<GrantItem> = keys
            .iter()
            .map(|&(key, token)| GrantItem::Granted {
                key: key.0,
                token: token.0,
                ttl_secs,
            })
            .collect();
        let n = items.len() as u64;
        let slot = fleet.workers.get(&w).and_then(|s| s.session.as_ref());
        if let Some(slot) = slot {
            self.leases.delivered(w, slot.id, &keys);
        }
        let sent = slot.is_some_and(|slot| {
            slot.try_send(ToWorker::Grants(GrantBatch { batch: 0, items }))
                .is_ok()
        });
        if sent {
            self.counters.regrants.fetch_add(n, Ordering::Relaxed);
            return;
        }
        // The worker's queue is full: take the leases back.
        for (key, token) in keys {
            self.leases.requeue(&key, token);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn ipv6_addresses_share_a_slot_per_64() {
        let key = |s: &str| prefixes(ip(s))[0];
        assert_eq!(key("2001:db8:1:2:aaaa::1"), key("2001:db8:1:2:bbbb::2"));
        assert_ne!(key("2001:db8:1:2:aaaa::1"), key("2001:db8:1:3::1"));
        assert_eq!(key("::ffff:192.0.2.7"), Some(ip("192.0.2.7")));
    }

    #[test]
    fn prefixes_group_by_subnet_and_site() {
        assert_eq!(
            prefixes(ip("192.0.2.7")),
            [Some(ip("192.0.2.7")), Some(ip("192.0.2.0")), None]
        );
        assert_eq!(prefixes(ip("::ffff:192.0.2.7")), prefixes(ip("192.0.2.7")));
        assert_eq!(
            prefixes(ip("2001:db8:1:2345:6::7")),
            [
                Some(ip("2001:db8:1:2345::")),
                Some(ip("2001:db8:1:2300::")),
                Some(ip("2001:db8:1::")),
            ]
        );
        // Two /64s in one /56 share the subnet; two /56s in one /48 share
        // only the site.
        let (a, b, c) = (
            prefixes(ip("2001:db8:1:2301::1")),
            prefixes(ip("2001:db8:1:23ff::1")),
            prefixes(ip("2001:db8:1:2400::1")),
        );
        assert_ne!(a[0], b[0]);
        assert_eq!(a[1], b[1]);
        assert_ne!(a[1], c[1]);
        assert_eq!(a[2], c[2]);
    }

    fn pending(at: Instant, ip_text: &str, stage: Stage) -> Pending {
        Pending {
            started: at,
            keys: prefixes(ip(ip_text)),
            stage,
            evict: None,
        }
    }

    fn gate_of(entries: Vec<Pending>) -> Gate {
        let mut gate = Gate::default();
        for p in entries {
            for (level, key) in p.keys.iter().enumerate() {
                if let Some(key) = key {
                    *gate.per_prefix[level].entry(*key).or_insert(0) += 1;
                }
            }
            if let Stage::Identified(w) = p.stage {
                *gate.unregistered.entry(w).or_insert(0) += 1;
            }
            gate.pending.insert(gate.next, p);
            gate.next += 1;
        }
        gate
    }

    #[test]
    fn eviction_takes_the_oldest_open_slot_of_the_busiest_group() {
        let t = Instant::now();
        let s = |n: u64| t + Duration::from_secs(n);
        let mut gate = gate_of(vec![
            // The oldest of all, but its group has one connection.
            pending(s(0), "192.0.2.1", Stage::Open),
            // The busiest group: 198.51.100.0/24.
            pending(s(2), "198.51.100.1", Stage::Open),
            pending(s(1), "198.51.100.2", Stage::Open),
            pending(s(3), "198.51.100.3", Stage::Open),
            // Past `Open`: never evicted, and not counted.
            pending(s(0), "203.0.113.1", Stage::Identified(WorkerId(7))),
            pending(s(0), "203.0.113.2", Stage::Identified(WorkerId(8))),
            pending(s(0), "203.0.113.3", Stage::Joining),
            pending(s(0), "203.0.113.4", Stage::Joining),
        ]);
        assert!(gate.evict_one(None));
        // 198.51.100.2 (id 2) was the oldest in the busiest group.
        assert!(!gate.pending.contains_key(&2));
        assert_eq!(gate.pending.len(), 7);
        assert_eq!(gate.per_prefix[1][&ip("198.51.100.0")], 2);
        assert!(!gate.per_prefix[0].contains_key(&ip("198.51.100.2")));

        // Evicting all the open ones, then nothing more.
        for _ in 0..3 {
            assert!(gate.evict_one(None));
        }
        assert!(!gate.evict_one(None));
        assert_eq!(gate.pending.len(), 4);
        assert_eq!(gate.unregistered.len(), 2);
    }

    #[test]
    fn ipv6_eviction_groups_by_48() {
        let t = Instant::now();
        let s = |n: u64| t + Duration::from_secs(n);
        let mut gate = gate_of(vec![
            pending(s(0), "2001:db8:1:100::1", Stage::Open),
            // Two /56s, one /48: the busiest group.
            pending(s(1), "2001:db8:2:100::1", Stage::Open),
            pending(s(2), "2001:db8:2:200::1", Stage::Open),
        ]);
        assert!(gate.evict_one(None));
        assert!(!gate.pending.contains_key(&1));
        assert!(gate.pending.contains_key(&0));
    }

    fn slot(admitted: Admitted) -> (u64, bool) {
        match admitted {
            Admitted::Slot { id, took, .. } => (id, took),
            Admitted::Refused => panic!("refused"),
        }
    }

    #[test]
    fn ipv6_admission_follows_the_subnet_and_site_caps() {
        let caps = [8, 32, 64];
        let now = Instant::now();
        let mut gate = Gate::default();
        let admit = |gate: &mut Gate, text: &str| gate.admit(prefixes(ip(text)), caps, 1000, now);
        // 32 from one /56, each from its own /64: the 33rd is refused.
        for n in 0..32 {
            slot(admit(&mut gate, &format!("2001:db8:1:{:x}::1", 0x100 + n)));
        }
        assert!(matches!(
            admit(&mut gate, "2001:db8:1:1ff::1"),
            Admitted::Refused
        ));
        // Another /56 in the same /48 takes the site to 64.
        for n in 0..32 {
            slot(admit(&mut gate, &format!("2001:db8:1:{:x}::1", 0x200 + n)));
        }
        assert!(matches!(
            admit(&mut gate, "2001:db8:1:300::1"),
            Admitted::Refused
        ));
        // Another /48 is admitted.
        slot(admit(&mut gate, "2001:db8:2:100::1"));
        assert_eq!(gate.pending.len(), 65);
        // 8 from one /64.
        let mut gate = Gate::default();
        for _ in 0..8 {
            slot(admit(&mut gate, "2001:db8:3:100::1"));
        }
        assert!(matches!(
            admit(&mut gate, "2001:db8:3:100::2"),
            Admitted::Refused
        ));
    }

    #[test]
    fn a_tie_for_the_busiest_group_evicts_from_another_group_than_the_newcomers() {
        let caps = [8, 32, 64];
        let t = Instant::now();
        let s = |n: u64| t + Duration::from_secs(n);
        let mut gate = Gate::default();
        // Two groups of two; the newcomer's group holds the oldest slot.
        let (mine, _) = slot(gate.admit(prefixes(ip("192.0.2.1")), caps, 4, s(0)));
        slot(gate.admit(prefixes(ip("192.0.2.2")), caps, 4, s(1)));
        let (theirs, _) = slot(gate.admit(prefixes(ip("198.51.100.1")), caps, 4, s(2)));
        slot(gate.admit(prefixes(ip("198.51.100.2")), caps, 4, s(3)));
        let (_, took) = slot(gate.admit(prefixes(ip("192.0.2.3")), caps, 4, s(4)));
        assert!(took);
        assert!(gate.pending.contains_key(&mine));
        assert!(!gate.pending.contains_key(&theirs));
        // Strictly the busiest now: the newcomer's own group gives up its
        // oldest.
        let (_, took) = slot(gate.admit(prefixes(ip("192.0.2.4")), caps, 4, s(5)));
        assert!(took);
        assert!(!gate.pending.contains_key(&mine));
        assert_eq!(gate.pending.len(), 4);
    }

    #[test]
    fn the_default_limits() {
        let c = ServerConfig::default();
        assert_eq!(c.client_hello_timeout, Duration::from_secs(3));
        assert_eq!(c.hello_timeout, Duration::from_secs(5));
        assert_eq!(c.handshake_timeout, Duration::from_secs(10));
        assert_eq!(c.max_pending_per_ip, 8);
        assert_eq!(c.max_pending_per_subnet, 32);
        assert_eq!(c.max_pending_per_site, 64);
        assert_eq!(c.max_pending, 256);
        assert_eq!(c.max_unregistered_per_worker, 2);
        assert_eq!(QUICK_CLOSE, Duration::from_secs(1));
    }

    #[test]
    fn removing_a_slot_twice_is_harmless() {
        let mut gate = gate_of(vec![pending(
            Instant::now(),
            "192.0.2.1",
            Stage::Identified(WorkerId(3)),
        )]);
        gate.remove(0);
        gate.remove(0);
        assert!(gate.pending.is_empty());
        assert!(gate.per_prefix.iter().all(HashMap::is_empty));
        assert!(gate.unregistered.is_empty());
    }

    #[test]
    fn clamping_never_overflows() {
        assert_eq!(clamp(i128::from(i64::MAX) * 4), i64::MAX);
        assert_eq!(clamp(i128::from(i64::MIN) * 4), i64::MIN);
        assert_eq!(clamp(-5), -5);
    }

    /// Relayed hints pass the network policy (WK-9): with private
    /// addresses off, a worker can't steer another worker to loopback,
    /// RFC 1918, link-local or a mapped form of them, whatever it claims.
    #[test]
    fn relayed_hints_follow_the_network_policy() {
        let hint = |s: &str| s.parse::<std::net::SocketAddr>().unwrap();
        for bad in [
            "127.0.0.1:6881",
            "10.0.0.5:6881",
            "192.168.1.2:6881",
            "169.254.0.1:6881",
            "[::1]:6881",
            "[::ffff:10.0.0.5]:6881",
            "[fe80::1]:6881",
            "8.8.8.8:0",
            "224.0.0.1:6881",
        ] {
            assert!(!usable_hint(&hint(bad), false), "{bad}");
        }
        assert!(usable_hint(&hint("8.8.8.8:6881"), false));
        assert!(usable_hint(&hint("[2001:4860::8888]:6881"), false));
        // Allowed only when private addresses are (a LAN test network).
        assert!(usable_hint(&hint("10.0.0.5:6881"), true));
        assert!(!usable_hint(&hint("10.0.0.5:0"), true));
        assert!(!ServerConfig::default().hints_allow_private);
    }
}
