//! The worker's side of the cluster port: joining over the network,
//! connecting, and the session that keeps the connection alive.
//!
//! [`WorkerSession`] runs one task per connection. It sends heartbeats
//! (every interval the coordinator's `Welcome` sets, or on request),
//! matches replies to requests, tracks the leases it was granted, and
//! hands everything unsolicited (re-grants, `Assign`, `Drain`, `Stop`) to
//! the caller as [`WorkerEvent`]s. It runs the same over a WebSocket and
//! over the in-process link.
//!
//! It ends the session, as the coordinator does, after [`SILENT_BEATS`]
//! heartbeat intervals without a frame from the coordinator (while it
//! sends heartbeats by itself), and when a send or the final close doesn't
//! go through within as long. A path that dies without a reset (a dropped
//! NAT or VPN mapping, a firewall that starts discarding) then ends in
//! seconds, not when the kernel gives up retransmitting (CLUSTER-03).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError, mpsc, oneshot};
use tokio::time::{Instant, timeout};
use tokio_rustls::TlsConnector;
use zeroize::{Zeroize, Zeroizing};

use crate::clock::{Clock, ClockTime};
use crate::cutoff::{Contact, SILENT_BEATS, Sent};
use crate::frame::{self, MAX_JOIN_REPLY};
use crate::link::{BoxIo, Link, LinkError, WorkerLink, ws_config};
use crate::proto::*;
use crate::server::CLUSTER_PATH;
use crate::{
    ClusterError, Credentials, JoinGrant, Joining, coordinator_server_name, x509::COORDINATOR_NAME,
};

#[derive(Debug)]
pub enum ClientError {
    Io(std::io::ErrorKind),
    Cluster(ClusterError),
    Link(LinkError),
    /// The coordinator refused the join token.
    Refused,
    Timeout,
    /// The coordinator stopped the session.
    Stopped(StopReason),
    /// The coordinator broke the protocol.
    Protocol,
    /// A request over a protocol limit.
    Invalid,
    /// The session has ended.
    Closed,
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Io(kind) => write!(f, "couldn't reach the coordinator: {kind}"),
            ClientError::Cluster(e) => e.fmt(f),
            ClientError::Link(e) => e.fmt(f),
            ClientError::Refused => f.write_str(
                "the coordinator refused the join token (mistyped, expired or already used)",
            ),
            ClientError::Timeout => f.write_str("the coordinator didn't answer in time"),
            ClientError::Stopped(r) => write!(f, "the coordinator stopped this worker: {r:?}"),
            ClientError::Protocol => f.write_str("the coordinator broke the cluster protocol"),
            ClientError::Invalid => f.write_str("request over a protocol limit"),
            ClientError::Closed => f.write_str("the session has ended"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<ClusterError> for ClientError {
    fn from(e: ClusterError) -> Self {
        ClientError::Cluster(e)
    }
}

impl From<LinkError> for ClientError {
    fn from(e: LinkError) -> Self {
        ClientError::Link(e)
    }
}

fn io(e: std::io::Error) -> ClientError {
    ClientError::Io(e.kind())
}

/// Joins the coordinator at `addr` (`host:port`) with a token, over the
/// join protocol: TLS pinned to the token's CA, one request, one reply.
pub async fn join(
    addr: &str,
    joining: Joining,
    clock: Arc<dyn Clock>,
    within: Duration,
) -> Result<Credentials, ClientError> {
    let config = joining.client_config(Some(Arc::new(ClockTime(clock.clone()))))?;
    let mut request = JoinRequest {
        major: PROTOCOL_MAJOR,
        token: joining.token().expose().to_string(),
        public_key: joining.public_key(),
    };
    let encoded = frame::encode(&request).map_err(|_| ClientError::Invalid);
    request.token.zeroize();
    let request = Zeroizing::new(encoded?);
    let exchange = async {
        let tcp = TcpStream::connect(addr).await.map_err(io)?;
        let _ = tcp.set_nodelay(true);
        let mut tls = TlsConnector::from(config)
            .connect(coordinator_server_name(), tcp)
            .await
            .map_err(io)?;
        let len = u32::try_from(request.len()).map_err(|_| ClientError::Invalid)?;
        tls.write_u32(len).await.map_err(io)?;
        tls.write_all(&request).await.map_err(io)?;
        tls.flush().await.map_err(io)?;
        let len = usize::try_from(tls.read_u32().await.map_err(io)?)
            .map_err(|_| ClientError::Protocol)?;
        if len > MAX_JOIN_REPLY {
            return Err(ClientError::Protocol);
        }
        let mut buf = vec![0u8; len];
        tls.read_exact(&mut buf).await.map_err(io)?;
        frame::decode_join_reply(&buf).map_err(|_| ClientError::Protocol)
    };
    let reply = timeout(within, exchange)
        .await
        .map_err(|_| ClientError::Timeout)??;
    match reply {
        JoinReply::Granted(grant) => Ok(joining.finish(JoinGrant::from(*grant), clock.now_secs())?),
        JoinReply::Refused => Err(ClientError::Refused),
    }
}

/// Connects to the coordinator at `addr` with mutual TLS and upgrades to
/// the cluster WebSocket.
pub async fn connect(
    addr: &str,
    credentials: &Credentials,
    clock: Arc<dyn Clock>,
    within: Duration,
) -> Result<WorkerLink, ClientError> {
    let config = credentials.client_config(Some(Arc::new(ClockTime(clock))))?;
    let dial = async {
        let tcp = TcpStream::connect(addr).await.map_err(io)?;
        let _ = tcp.set_nodelay(true);
        let tls = TlsConnector::from(config)
            .connect(coordinator_server_name(), tcp)
            .await
            .map_err(io)?;
        let url = format!("wss://{COORDINATOR_NAME}{CLUSTER_PATH}");
        let (ws, _) = tokio_tungstenite::client_async_with_config(
            url,
            Box::new(tls) as BoxIo,
            Some(ws_config()),
        )
        .await
        .map_err(|_| ClientError::Protocol)?;
        Ok(Link::ws(ws))
    };
    timeout(within, dial)
        .await
        .map_err(|_| ClientError::Timeout)?
}

/// Something the coordinator sent that no request was waiting for.
///
/// Its `Debug` prints the have-filter, snapshot and `Assign` payloads only
/// by length, as `ToWorker`'s does: the have-filter header and the filter
/// snapshot carry keys (WK-3, WK-8).
#[derive(Clone, PartialEq, Eq)]
pub enum WorkerEvent {
    Assign(Assign),
    /// Keys granted with no request waiting: leases that expired elsewhere,
    /// or the answer to a claim whose caller timed out. A key is handed
    /// over once: a late answer leaves out keys already held under the
    /// same token and keys a retried claim is still waiting for. (If the
    /// late answer comes first, a retry's own answer repeats the key with
    /// the same token, as the truthful answer to that claim; treat leases
    /// by key and token.)
    Regranted(Vec<GrantItem>),
    /// Finish the leases held, report them, then call
    /// [`WorkerSession::drained`].
    Drain,
    /// Peer hints another worker found for keys this worker holds. Use
    /// them in memory only (§18.7); a hint whose token isn't the current
    /// lease is stale.
    Hints(Vec<HintItem>),
    /// The coordinator took a `Results` or `Counters` batch (`accepted`),
    /// or refused it for now: send it again later.
    Accepted {
        batch: u64,
        accepted: bool,
    },
    /// One chunk of a snapshot; acknowledge it with
    /// [`WorkerSession::send`] and [`ToCoordinator::SnapshotAck`].
    Snapshot(SnapshotChunk),
    /// A have-filter snapshot's header (WK-3): its chunks follow as
    /// [`WorkerEvent::Snapshot`]s of the have-filter kind.
    HaveSnapshot(Vec<u8>),
    /// Keys stored since the have-filter's header, in order (WK-3).
    HaveDelta(Vec<u8>),
    /// Fetch these keys again and answer with [`ToCoordinator::Reverified`].
    Reverify(ReverifyRequest),
    /// The coordinator says this worker's clock is more than 60 s off.
    ClockSkewed {
        offset_ms: i64,
    },
    /// The session ended: stopped by the coordinator (with its reason) or
    /// the connection closed.
    Ended(Option<StopReason>),
    /// Leases this worker listed that the coordinator no longer holds for
    /// it (they expired or went back while it was away; minor 4,
    /// X-cluster-reconcile-keys-b), passed on once the round's answer is
    /// in, in parts of at most [`MAX_HOLDING_BATCH`]. The session holds
    /// them no more: stop fetching each still held under that token, and
    /// send nothing under it. One held under another token, or not held,
    /// is left alone.
    LeasesEnded(Vec<HeldLease>),
}

impl WorkerEvent {
    /// An upper bound on the event's size, for the byte cap.
    fn approx_size(&self) -> usize {
        64 + match self {
            WorkerEvent::Assign(a) => a.payload.len(),
            WorkerEvent::Regranted(items) => items.len() * 40,
            WorkerEvent::Hints(h) => h.iter().map(|i| 40 + i.hints.len() * 32).sum::<usize>(),
            WorkerEvent::Snapshot(c) => c.bytes.len(),
            WorkerEvent::HaveSnapshot(b) | WorkerEvent::HaveDelta(b) => b.len(),
            WorkerEvent::Reverify(r) => r.keys.len() * 20,
            WorkerEvent::LeasesEnded(l) => l.len() * 32,
            WorkerEvent::Accepted { .. }
            | WorkerEvent::Drain
            | WorkerEvent::ClockSkewed { .. }
            | WorkerEvent::Ended(_) => 0,
        }
    }
}

impl std::fmt::Debug for WorkerEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len =
            |name: &str, n: usize, f: &mut std::fmt::Formatter<'_>| write!(f, "{name}({n} bytes)");
        match self {
            WorkerEvent::Assign(a) => f
                .debug_struct("Assign")
                .field("revision", &a.revision)
                .field("payload", &a.payload.len())
                .finish(),
            WorkerEvent::Regranted(items) => f.debug_tuple("Regranted").field(items).finish(),
            WorkerEvent::Drain => f.write_str("Drain"),
            // Peers are kept in memory only (§18.7): counts, not addresses.
            WorkerEvent::Hints(h) => f
                .debug_struct("Hints")
                .field("keys", &h.len())
                .field("peers", &h.iter().map(|i| i.hints.len()).sum::<usize>())
                .finish(),
            WorkerEvent::Accepted { batch, accepted } => f
                .debug_struct("Accepted")
                .field("batch", batch)
                .field("accepted", accepted)
                .finish(),
            WorkerEvent::Snapshot(c) => f
                .debug_struct("Snapshot")
                .field("kind", &c.kind)
                .field("version", &c.version)
                .field("seq", &c.seq)
                .field("total", &c.total)
                .field("bytes", &c.bytes.len())
                .finish(),
            WorkerEvent::HaveSnapshot(b) => len("HaveSnapshot", b.len(), f),
            WorkerEvent::HaveDelta(b) => len("HaveDelta", b.len(), f),
            WorkerEvent::Reverify(r) => f.debug_tuple("Reverify").field(r).finish(),
            WorkerEvent::LeasesEnded(l) => f.debug_tuple("LeasesEnded").field(&l.len()).finish(),
            WorkerEvent::ClockSkewed { offset_ms } => f
                .debug_struct("ClockSkewed")
                .field("offset_ms", offset_ms)
                .finish(),
            WorkerEvent::Ended(r) => f.debug_tuple("Ended").field(r).finish(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// Send heartbeats on the coordinator's interval by itself. Tests turn
    /// it off and call [`WorkerSession::heartbeat`].
    pub auto_heartbeat: bool,
    /// How long to wait for `Welcome` and for each reply.
    pub reply_timeout: Duration,
    /// Events queued for the caller.
    pub event_queue: usize,
    /// Bytes of events queued for the caller (plan Q5: 8 MiB). While the
    /// caller doesn't read, the session stops reading the connection, so a
    /// stalled caller holds at most this much (one event larger than the
    /// cap is let through alone).
    pub event_queue_bytes: usize,
    /// The app version to report in [`ToCoordinator::About`], right after
    /// `Welcome`, to a coordinator of minor [`MINOR_ABOUT`] or later. Not
    /// sent when `None` or not [`version_valid`].
    pub version: Option<String>,
    /// The most leases the session holds at once (at most [`MAX_HELD`]).
    /// A grant past it is answered `Lost` at once and never held or
    /// passed on.
    pub max_held: usize,
}

/// The most leases a worker's session holds at once: room for the lease
/// cap of a worker at the default pool cap (twice its keys), within about
/// 19 MiB of the worker's memory at worst.
pub const MAX_HELD: usize = 131_072;

/// The default byte cap on each queue between a worker and its caller, and
/// on each coordinator session (plan Q5).
pub const QUEUE_BYTES: usize = 8 << 20;

impl Default for WorkerConfig {
    fn default() -> WorkerConfig {
        WorkerConfig {
            auto_heartbeat: true,
            reply_timeout: Duration::from_secs(15),
            event_queue: 256,
            event_queue_bytes: QUEUE_BYTES,
            version: None,
            max_held: MAX_HELD,
        }
    }
}

enum Command {
    Claim(Vec<ClaimItem>, oneshot::Sender<Vec<GrantItem>>),
    Report(Vec<OutcomeItem>, oneshot::Sender<()>),
    Heartbeat(oneshot::Sender<HeartbeatAck>),
    Renew([u8; 32], oneshot::Sender<Result<JoinGrant, RenewRefusal>>),
    Drained(oneshot::Sender<()>),
    Stats(Stats),
    Send(ToCoordinator, oneshot::Sender<()>),
    Committed(Vec<([u8; 20], u64)>, oneshot::Sender<()>),
    Holding(Vec<HeldLease>, oneshot::Sender<ReconcileAnswer>),
}

type Queued = (WorkerEvent, Option<OwnedSemaphorePermit>);

/// A live session with the coordinator.
///
/// Read [`next_event`](Self::next_event) from its own task: while the event
/// queue is at its byte cap the session stops reading the connection, so a
/// caller that waits on `claim`, `report` or `send` without also reading
/// events stalls until `reply_timeout`.
#[derive(Debug)]
pub struct WorkerSession {
    welcome: Welcome,
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Queued>,
    bytes: Arc<Semaphore>,
    budget: usize,
    leases: Arc<AtomicU32>,
    contact: Contact,
    reply_timeout: Duration,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Command")
    }
}

impl WorkerSession {
    /// Says `Hello` and waits for `Welcome`. A coordinator with another
    /// major version answers with a stop, returned as the error.
    pub async fn start(
        mut link: WorkerLink,
        hello: Hello,
        clock: Arc<dyn Clock>,
        config: WorkerConfig,
    ) -> Result<WorkerSession, ClientError> {
        let sent = Sent::now();
        // Bounded, as every send is: a dead path would hold it for as long
        // as TCP retries.
        timeout(config.reply_timeout, link.send(ToCoordinator::Hello(hello)))
            .await
            .map_err(|_| ClientError::Timeout)??;
        let welcome = match timeout(config.reply_timeout, link.recv()).await {
            Err(_) => return Err(ClientError::Timeout),
            Ok(Ok(Some(ToWorker::Welcome(w)))) => w,
            Ok(Ok(Some(ToWorker::Stop(reason)))) => return Err(ClientError::Stopped(reason)),
            Ok(Ok(None)) => return Err(ClientError::Closed),
            Ok(Err(e)) => return Err(e.into()),
            Ok(Ok(Some(_))) => return Err(ClientError::Protocol),
        };
        if welcome.major != PROTOCOL_MAJOR {
            let _ = timeout(config.reply_timeout, link.close()).await;
            return Err(ClientError::Protocol);
        }
        // Once, before anything else, and only to a coordinator that knows
        // it: an older one would stop the session over it. The session has
        // started either way: a link that fails here ends it as any later
        // failure would, so the caller sees a session that dropped.
        if welcome.minor >= MINOR_ABOUT
            && let Some(version) = config.version.filter(|v| version_valid(v))
        {
            let _ = timeout(
                config.reply_timeout,
                link.send(ToCoordinator::About { version }),
            )
            .await;
        }
        let (commands, command_rx) = mpsc::channel(64);
        let (event_tx, events) = mpsc::channel(config.event_queue.max(1));
        let budget = config.event_queue_bytes.clamp(1, u32::MAX as usize);
        let bytes = Arc::new(Semaphore::new(budget));
        let leases = Arc::new(AtomicU32::new(0));
        let every = config
            .auto_heartbeat
            .then(|| Duration::from_millis(u64::from(welcome.heartbeat_ms.max(100))));
        let contact = Contact::new(sent, every);
        let driver = Driver {
            link,
            clock,
            commands: command_rx,
            events: event_tx,
            bytes: bytes.clone(),
            budget,
            leases: leases.clone(),
            held: HashMap::new(),
            max_held: config.max_held.clamp(1, MAX_HELD),
            fetched: HashMap::new(),
            ttl_ms: i64::from(welcome.lease_ttl_secs).saturating_mul(1000),
            claims: HashMap::new(),
            heartbeats: HashMap::new(),
            unanswered: VecDeque::new(),
            contact: contact.clone(),
            reconciling: None,
            minor: welcome.minor,
            ended: Vec::new(),
            listed: 0,
            renewal: None,
            next_batch: 1,
            seq: 0,
            last_ack: None,
            stats: Stats::default(),
            skew_reported: false,
            silent_for: silent_for(welcome.heartbeat_ms),
            waited: false,
            dead: false,
        };
        tokio::spawn(driver.run(every));
        Ok(WorkerSession {
            welcome,
            commands,
            events,
            bytes,
            budget,
            leases,
            contact,
            reply_timeout: config.reply_timeout,
        })
    }

    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// A cloneable handle for the requests (claims, reports, results,
    /// commits, stats), so the worker's runtime can make them from its own
    /// tasks while the caller keeps reading [`next_event`](Self::next_event).
    /// It fails with [`ClientError::Closed`] once the session ends.
    pub fn handle(&self) -> SessionHandle {
        SessionHandle {
            commands: self.commands.clone(),
            leases: self.leases.clone(),
            contact: self.contact.clone(),
            reply_timeout: self.reply_timeout,
            minor: self.welcome.minor,
        }
    }

    /// Bytes of events waiting for [`next_event`](Self::next_event) (at
    /// most [`WorkerConfig::event_queue_bytes`]).
    pub fn queued_bytes(&self) -> usize {
        self.budget.saturating_sub(self.bytes.available_permits())
    }

    /// Leases this worker holds.
    pub fn leases(&self) -> u32 {
        self.leases.load(Ordering::Relaxed)
    }

    async fn ask<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, ClientError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send(make(tx))
            .await
            .map_err(|_| ClientError::Closed)?;
        timeout(self.reply_timeout, rx)
            .await
            .map_err(|_| ClientError::Timeout)?
            .map_err(|_| ClientError::Closed)
    }

    /// Claims newly found keys (1 to [`MAX_CLAIM_BATCH`]); one answer per
    /// key, in order.
    pub async fn claim(&self, items: Vec<ClaimItem>) -> Result<Vec<GrantItem>, ClientError> {
        if items.is_empty() || items.len() > MAX_CLAIM_BATCH {
            return Err(ClientError::Invalid);
        }
        self.ask(|tx| Command::Claim(items, tx)).await
    }

    /// Reports outcomes (sent once they're on the wire; the coordinator
    /// doesn't answer). `PeerFound` and `Lost` end the lease; `Fetched`
    /// doesn't: the lease stays held until the coordinator commits the
    /// result (see [`committed`](Self::committed)).
    pub async fn report(&self, items: Vec<OutcomeItem>) -> Result<(), ClientError> {
        if items.is_empty() || items.len() > MAX_OUTCOME_BATCH {
            return Err(ClientError::Invalid);
        }
        self.ask(|tx| Command::Report(items, tx)).await
    }

    /// Sends a heartbeat now and waits for its acknowledgement. Every
    /// message sent before it has been handled by the coordinator once this
    /// returns.
    pub async fn heartbeat(&self) -> Result<HeartbeatAck, ClientError> {
        self.ask(Command::Heartbeat).await
    }

    /// Updates the stats the next heartbeats carry.
    pub async fn set_stats(&self, stats: Stats) -> Result<(), ClientError> {
        self.commands
            .send(Command::Stats(stats))
            .await
            .map_err(|_| ClientError::Closed)
    }

    /// Asks for a renewed certificate over `public_key` (from
    /// [`Credentials::begin_renewal`]).
    pub async fn renew(
        &self,
        public_key: [u8; 32],
    ) -> Result<Result<JoinGrant, RenewRefusal>, ClientError> {
        self.ask(|tx| Command::Renew(public_key, tx)).await
    }

    /// Sends one of the messages that need no reply tracking: `Results`,
    /// `Counters`, `SnapshotAck` or `Reverified`. Returns once it's on the
    /// wire. Anything else has its own method and is refused here.
    pub async fn send(&self, msg: ToCoordinator) -> Result<(), ClientError> {
        if !Self::sendable(&msg) {
            return Err(ClientError::Invalid);
        }
        self.ask(|tx| Command::Send(msg, tx)).await
    }

    fn sendable(msg: &ToCoordinator) -> bool {
        matches!(
            msg,
            ToCoordinator::Results(_)
                | ToCoordinator::Counters(_)
                | ToCoordinator::SnapshotAck(_)
                | ToCoordinator::Reverified(_)
        ) && msg.validate()
    }

    /// Forgets leases whose results the coordinator accepted (an
    /// `Accepted { accepted: true }` for the `Results` batch that carried
    /// them): their commit ends them. Keys held under another token stay.
    pub async fn committed(&self, leases: Vec<([u8; 20], u64)>) -> Result<(), ClientError> {
        self.ask(|tx| Command::Committed(leases, tx)).await
    }

    /// Tells the coordinator the drain is done; it stops the session.
    pub async fn drained(&self) -> Result<(), ClientError> {
        self.ask(Command::Drained).await
    }

    /// Lists every lease the worker still holds (keys held and results
    /// not yet committed), in [`Holding`] parts, and waits for the
    /// coordinator's answer (WK-11b): the leases it has on record for this
    /// worker that the list leaves out, delivered on an earlier session,
    /// go back for re-grant. `Ok(None)`, nothing sent, when the
    /// coordinator's minor predates [`MINOR_HOLDING`]. Over [`MAX_HOLDING`]
    /// leases is [`ClientError::Invalid`]: a partial list would give back
    /// leases the worker holds.
    pub async fn holding(
        &self,
        leases: Vec<HeldLease>,
    ) -> Result<Option<ReconcileAnswer>, ClientError> {
        if self.welcome.minor < MINOR_HOLDING {
            return Ok(None);
        }
        if leases.len() > MAX_HOLDING {
            return Err(ClientError::Invalid);
        }
        self.ask(|tx| Command::Holding(leases, tx)).await.map(Some)
    }

    /// The next unsolicited message, or `None` after
    /// [`WorkerEvent::Ended`].
    pub async fn next_event(&mut self) -> Option<WorkerEvent> {
        // The permit goes back as the event leaves the queue.
        self.events.recv().await.map(|(event, _permit)| event)
    }
}

/// A session's requests, from any task ([`WorkerSession::handle`]).
#[derive(Debug, Clone)]
pub struct SessionHandle {
    commands: mpsc::Sender<Command>,
    leases: Arc<AtomicU32>,
    contact: Contact,
    reply_timeout: Duration,
    /// The coordinator's minor (`Welcome`): which messages it knows.
    minor: u16,
}

impl SessionHandle {
    async fn ask<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, ClientError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send(make(tx))
            .await
            .map_err(|_| ClientError::Closed)?;
        timeout(self.reply_timeout, rx)
            .await
            .map_err(|_| ClientError::Timeout)?
            .map_err(|_| ClientError::Closed)
    }

    /// As [`WorkerSession::claim`].
    pub async fn claim(&self, items: Vec<ClaimItem>) -> Result<Vec<GrantItem>, ClientError> {
        if items.is_empty() || items.len() > MAX_CLAIM_BATCH {
            return Err(ClientError::Invalid);
        }
        self.ask(|tx| Command::Claim(items, tx)).await
    }

    /// As [`WorkerSession::report`].
    pub async fn report(&self, items: Vec<OutcomeItem>) -> Result<(), ClientError> {
        if items.is_empty() || items.len() > MAX_OUTCOME_BATCH {
            return Err(ClientError::Invalid);
        }
        self.ask(|tx| Command::Report(items, tx)).await
    }

    /// As [`WorkerSession::send`].
    pub async fn send(&self, msg: ToCoordinator) -> Result<(), ClientError> {
        if !WorkerSession::sendable(&msg) {
            return Err(ClientError::Invalid);
        }
        self.ask(|tx| Command::Send(msg, tx)).await
    }

    /// As [`WorkerSession::committed`].
    pub async fn committed(&self, leases: Vec<([u8; 20], u64)>) -> Result<(), ClientError> {
        self.ask(|tx| Command::Committed(leases, tx)).await
    }

    /// As [`WorkerSession::drained`]: from the handle, the session's events
    /// can be read while it waits.
    pub async fn drained(&self) -> Result<(), ClientError> {
        self.ask(Command::Drained).await
    }

    /// As [`WorkerSession::set_stats`].
    pub async fn set_stats(&self, stats: Stats) -> Result<(), ClientError> {
        self.commands
            .send(Command::Stats(stats))
            .await
            .map_err(|_| ClientError::Closed)
    }

    /// Leases the session holds.
    pub fn leases(&self) -> u32 {
        self.leases.load(Ordering::Relaxed)
    }

    /// Whether the session has ended.
    pub fn is_closed(&self) -> bool {
        self.commands.is_closed()
    }

    /// Whether the worker may dial: the session stands and its coordinator
    /// answered lately ([`Contact`]).
    pub fn may_dial(&self) -> bool {
        !self.is_closed() && self.contact.live()
    }

    pub fn contact(&self) -> &Contact {
        &self.contact
    }

    /// Whether `other` is a handle to the same session.
    pub fn same_session(&self, other: &SessionHandle) -> bool {
        self.commands.same_channel(&other.commands)
    }

    /// Tells the coordinator the crawl interface (the VPN) went down
    /// (`down`) or came back ([`ToCoordinator::CrawlInterface`]). Returns
    /// once it's on the wire. `Ok(false)`, nothing sent, when the
    /// coordinator's minor predates [`MINOR_CRAWL_INTERFACE`]: an older one
    /// would stop the session over a message it doesn't know.
    pub async fn crawl_interface(&self, down: bool) -> Result<bool, ClientError> {
        if self.minor < MINOR_CRAWL_INTERFACE {
            return Ok(false);
        }
        self.ask(|tx| Command::Send(ToCoordinator::CrawlInterface { down }, tx))
            .await
            .map(|()| true)
    }
}

type ClaimReply = oneshot::Sender<Vec<GrantItem>>;

/// Heartbeats a worker remembers as sent and not answered, at most. The
/// session ends long before there are as many ([`SILENT_BEATS`]).
const UNANSWERED: usize = 64;

/// A lease this session doesn't keep, answered as lost (the reason the
/// fetch pool gives a key it had no room for).
fn lost_item(key: [u8; 20], token: u64) -> OutcomeItem {
    OutcomeItem {
        key,
        token,
        outcome: Outcome::Lost {
            reason: crate::leases::LOSS_EVICTED,
        },
    }
}

/// [`SILENT_BEATS`] intervals of `heartbeat_ms` (at least 100 ms): how long
/// the worker waits for a frame from the coordinator, and for a send or the
/// final close to go through, before it ends the session. It's the
/// coordinator's own rule (`ServerConfig::heartbeat_timeout_beats`, and its
/// send timeout). 15 s with the default 5 s heartbeat.
fn silent_for(heartbeat_ms: u32) -> Duration {
    Duration::from_millis(u64::from(heartbeat_ms.max(100))) * SILENT_BEATS
}

struct Driver {
    link: WorkerLink,
    clock: Arc<dyn Clock>,
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Queued>,
    /// The byte cap on queued events, as permits.
    bytes: Arc<Semaphore>,
    budget: usize,
    leases: Arc<AtomicU32>,
    /// Leases held: key → fencing token.
    held: HashMap<[u8; 20], u64>,
    /// The most entries `held` takes.
    max_held: usize,
    /// Held keys reported `Fetched`, with when (this worker's clock, ms):
    /// they wait for the coordinator's commit (`committed`). One still
    /// waiting a lease TTL later is dropped from `held` (WK-9): its batch
    /// was lost, or never accepted, and the coordinator's lease outlives it
    /// only while this worker keeps it alive.
    fetched: HashMap<[u8; 20], (u64, i64)>,
    /// The lease TTL the coordinator stated (`Welcome`), in ms.
    ttl_ms: i64,
    /// The reconcile round awaiting its answer (one at a time).
    reconciling: Option<(u64, oneshot::Sender<ReconcileAnswer>)>,
    /// The coordinator's minor (`Welcome`): [`ToWorker::Ended`] from one
    /// below [`MINOR_ENDED`] is a protocol error.
    minor: u16,
    /// The reconciling round's ended leases, already dropped from `held`:
    /// passed on as [`WorkerEvent::LeasesEnded`] once its answer is in, so
    /// a long list can't fill the event queue while `holding` waits for
    /// the answer. At most what the round listed (`listed`): more is a
    /// protocol error.
    ended: Vec<HeldLease>,
    /// How many leases the reconciling round listed.
    listed: usize,
    /// Claims awaiting their reply, with the keys each asked for.
    claims: HashMap<u64, (ClaimReply, Vec<[u8; 20]>)>,
    heartbeats: HashMap<u64, oneshot::Sender<HeartbeatAck>>,
    /// When each heartbeat not answered yet was sent, oldest first: at most
    /// [`UNANSWERED`].
    unanswered: VecDeque<(u64, Sent)>,
    contact: Contact,
    renewal: Option<oneshot::Sender<Result<JoinGrant, RenewRefusal>>>,
    next_batch: u64,
    seq: u64,
    last_ack: Option<AckEcho>,
    stats: Stats,
    skew_reported: bool,
    /// How long a send, the final close, and (with automatic heartbeats)
    /// the coordinator's silence may last before the session ends.
    silent_for: Duration,
    /// This step waited for room in the event queue: the connection went
    /// unread by this side's choice, which isn't the coordinator's silence.
    waited: bool,
    /// The session ended on a dead path: no close is attempted.
    dead: bool,
}

enum Step {
    Continue,
    End(Option<StopReason>),
}

impl Driver {
    async fn run(mut self, every: Option<Duration>) {
        let mut ticker = every.map(|d| {
            let mut t = tokio::time::interval(d);
            t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            t
        });
        if let Some(t) = &mut ticker {
            t.tick().await;
        }
        // Only a session that heartbeats by itself expects a frame every
        // interval: the coordinator answers each heartbeat. Any frame shows
        // the path is alive.
        let silence = every.map(|_| self.silent_for);
        let mut deadline = silence.map(|s| Instant::now() + s);
        let end = loop {
            // Biased, the connection first: frames that arrived while this
            // loop was busy count before the deadline does, should both be
            // ready at once.
            let step = tokio::select! {
                biased;
                msg = self.link.recv() => match msg {
                    Ok(Some(msg)) => {
                        if let Some(s) = silence {
                            deadline = Some(Instant::now() + s);
                        }
                        self.incoming(msg).await
                    }
                    Ok(None) | Err(_) => Step::End(None),
                },
                // The coordinator has been silent for `SILENT_BEATS`
                // heartbeats: the path is gone, whatever TCP still thinks.
                // Second, so commands that are always ready can't hold it
                // back.
                () = async {
                    match deadline {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    self.dead = true;
                    Step::End(None)
                }
                cmd = self.commands.recv() => match cmd {
                    Some(cmd) => self.command(cmd).await,
                    // The session handle was dropped.
                    None => Step::End(None),
                },
                _ = async {
                    match &mut ticker {
                        Some(t) => { t.tick().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => self.beat(None).await,
            };
            if let Step::End(reason) = step {
                break reason;
            }
            // Time spent not reading, waiting for the caller to take
            // events, isn't the coordinator's: its count starts again.
            if std::mem::take(&mut self.waited)
                && let Some(s) = silence
            {
                deadline = Some(Instant::now() + s);
            }
        };
        // Nothing more is asked of this session, and whoever waits on it
        // hears at once that it has ended.
        self.commands.close();
        self.claims.clear();
        self.heartbeats.clear();
        self.renewal = None;
        self.reconciling = None;
        // A path known dead (silent, or a send that never went through)
        // would hold a close as long again: the link is dropped instead.
        // Otherwise the close is bounded as a send is.
        if !self.dead {
            let _ = timeout(self.silent_for, self.link.close()).await;
        }
        let _ = self.events.send((WorkerEvent::Ended(end), None)).await;
    }

    fn sync_leases(&self) {
        self.leases.store(
            u32::try_from(self.held.len()).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
    }

    /// Whether this grant is one the worker already holds.
    fn holds(&self, item: &GrantItem) -> bool {
        match *item {
            GrantItem::Granted { key, token, .. } => self.held.get(&key) == Some(&token),
            GrantItem::Denied { .. } => false,
        }
    }

    /// Holds the grants there's room for. A key held already takes its new
    /// token; a new key past [`Driver::max_held`] isn't held: it becomes
    /// `Denied { Busy }` in `items` (claim it again later), and its lease
    /// is returned to answer as lost.
    fn take_grants(&mut self, items: &mut [GrantItem]) -> Vec<OutcomeItem> {
        let mut lost = Vec::new();
        for item in items.iter_mut() {
            if let GrantItem::Granted { key, token, .. } = *item {
                if self.held.len() < self.max_held || self.held.contains_key(&key) {
                    self.held.insert(key, token);
                } else {
                    lost.push(lost_item(key, token));
                    *item = GrantItem::Denied {
                        key,
                        reason: DenyReason::Busy,
                    };
                }
            }
        }
        self.sync_leases();
        lost
    }

    /// Answers leases this session doesn't hold as lost.
    async fn give_back(&mut self, lost: Vec<OutcomeItem>) -> Step {
        for chunk in lost.chunks(MAX_OUTCOME_BATCH) {
            let msg = ToCoordinator::Outcome(OutcomeBatch {
                items: chunk.to_vec(),
            });
            if let Step::End(r) = self.send(msg).await {
                return Step::End(r);
            }
        }
        Step::Continue
    }

    /// Sends one message; one that doesn't go through within
    /// [`SILENT_BEATS`] heartbeats (a coordinator that isn't reading, or a
    /// dead path) ends the session.
    async fn send(&mut self, msg: ToCoordinator) -> Step {
        match timeout(self.silent_for, self.link.send(msg)).await {
            Ok(Ok(())) => Step::Continue,
            Ok(Err(_)) => Step::End(None),
            Err(_) => {
                self.dead = true;
                Step::End(None)
            }
        }
    }

    /// Forgets fetched keys whose commit never came within the lease TTL.
    fn prune(&mut self) {
        let oldest = self.clock.now_ms().saturating_sub(self.ttl_ms);
        let held = &mut self.held;
        self.fetched.retain(|key, &mut (token, at)| {
            let waiting = held.get(key) == Some(&token);
            if waiting && at < oldest {
                held.remove(key);
                return false;
            }
            waiting
        });
        self.sync_leases();
    }

    async fn beat(&mut self, reply: Option<oneshot::Sender<HeartbeatAck>>) -> Step {
        self.prune();
        self.seq += 1;
        if let Some(reply) = reply {
            self.heartbeats.insert(self.seq, reply);
        }
        if self.unanswered.len() >= UNANSWERED {
            self.unanswered.pop_front();
        }
        self.unanswered.push_back((self.seq, Sent::now()));
        let hb = Heartbeat {
            seq: self.seq,
            sent_ms: self.clock.now_ms(),
            last_ack: self.last_ack,
            leases: u32::try_from(self.held.len()).unwrap_or(u32::MAX),
            stats: self.stats,
        };
        self.send(ToCoordinator::Heartbeat(hb)).await
    }

    async fn command(&mut self, cmd: Command) -> Step {
        // Requests whose caller gave up (timed out) wait for no reply.
        self.claims.retain(|_, (tx, _)| !tx.is_closed());
        self.heartbeats.retain(|_, tx| !tx.is_closed());
        match cmd {
            Command::Claim(items, reply) => {
                let batch = self.next_batch;
                self.next_batch += 1;
                let keys = items.iter().map(|i| i.key).collect();
                self.claims.insert(batch, (reply, keys));
                self.stats.claimed += items.len() as u64;
                self.send(ToCoordinator::Claim(ClaimBatch { batch, items }))
                    .await
            }
            Command::Report(items, reply) => {
                // `Fetched` keeps the lease (the commit ends it), as on the
                // coordinator; the losses end it.
                let now = self.clock.now_ms();
                for item in &items {
                    if self.held.get(&item.key) != Some(&item.token) {
                        continue;
                    }
                    if item.outcome == Outcome::Fetched {
                        // Kept from the first report under this token; a
                        // new token (a re-grant) starts its wait again.
                        let stamp = self.fetched.entry(item.key).or_insert((item.token, now));
                        if stamp.0 != item.token {
                            *stamp = (item.token, now);
                        }
                    } else {
                        self.held.remove(&item.key);
                    }
                }
                self.sync_leases();
                let step = self
                    .send(ToCoordinator::Outcome(OutcomeBatch { items }))
                    .await;
                let _ = reply.send(());
                step
            }
            Command::Heartbeat(reply) => self.beat(Some(reply)).await,
            Command::Renew(public_key, reply) => {
                self.renewal = Some(reply);
                self.send(ToCoordinator::Renew { public_key }).await
            }
            Command::Drained(reply) => {
                let step = self.send(ToCoordinator::Drained).await;
                let _ = reply.send(());
                step
            }
            Command::Committed(leases, reply) => {
                for (key, token) in leases {
                    if self.held.get(&key) == Some(&token) {
                        self.held.remove(&key);
                        self.fetched.remove(&key);
                    }
                }
                self.sync_leases();
                let _ = reply.send(());
                Step::Continue
            }
            Command::Send(msg, reply) => {
                let step = self.send(msg).await;
                let _ = reply.send(());
                step
            }
            Command::Holding(leases, reply) => {
                // Its round number comes from the claims' counter: never 0,
                // never reused on this session.
                // The parts go out back to back without reading: a list of
                // many parts against a coordinator that isn't reading can
                // stall until its send timeout ends the session. Lists are
                // rare (after a replay with drift) and usually one part.
                let round = self.next_batch;
                self.next_batch += 1;
                self.reconciling = Some((round, reply));
                self.ended.clear();
                self.listed = leases.len();
                let parts = leases.len().div_ceil(MAX_HOLDING_BATCH).max(1);
                let mut chunks = leases.chunks(MAX_HOLDING_BATCH);
                for part in 0..parts {
                    let msg = ToCoordinator::Holding(Holding {
                        round,
                        part: u32::try_from(part).unwrap_or(u32::MAX),
                        last: part + 1 == parts,
                        leases: HeldList(chunks.next().unwrap_or(&[]).to_vec()),
                    });
                    if let Step::End(r) = self.send(msg).await {
                        return Step::End(r);
                    }
                }
                Step::Continue
            }
            Command::Stats(stats) => {
                self.stats = Stats {
                    claimed: self.stats.claimed,
                    ..stats
                };
                Step::Continue
            }
        }
    }

    /// Hints for leases this worker holds under that token; the rest are
    /// stale and dropped.
    async fn hint(&mut self, mut items: Vec<HintItem>) -> Step {
        items.retain(|i| self.held.get(&i.key) == Some(&i.token));
        if items.is_empty() {
            Step::Continue
        } else {
            self.event(WorkerEvent::Hints(items)).await
        }
    }

    async fn event(&mut self, event: WorkerEvent) -> Step {
        // Waiting for room stops this loop reading the connection, which
        // pushes back on the coordinator (its sends time out).
        let need = u32::try_from(event.approx_size().min(self.budget)).unwrap_or(u32::MAX);
        let permit = match self.bytes.clone().try_acquire_many_owned(need) {
            Ok(permit) => permit,
            Err(TryAcquireError::Closed) => return Step::End(None),
            Err(TryAcquireError::NoPermits) => {
                self.waited = true;
                let Ok(permit) = self.bytes.clone().acquire_many_owned(need).await else {
                    return Step::End(None);
                };
                permit
            }
        };
        if self.events.capacity() == 0 {
            self.waited = true;
        }
        match self.events.send((event, Some(permit))).await {
            Ok(()) => Step::Continue,
            // Nobody is listening any more.
            Err(_) => Step::End(None),
        }
    }

    async fn incoming(&mut self, msg: ToWorker) -> Step {
        match msg {
            ToWorker::HeartbeatAck(ack) => {
                self.last_ack = Some(AckEcho {
                    seq: ack.seq,
                    received_ms: self.clock.now_ms(),
                });
                // An answer to one says as much of those before it, and one
                // to none that's waiting says nothing.
                let mut unanswered = self.unanswered.iter();
                if let Some(i) = unanswered.position(|(seq, _)| *seq == ack.seq)
                    && let Some((_, sent)) = self.unanswered.drain(..=i).next_back()
                {
                    self.contact.answered(sent);
                }
                if let Some(reply) = self.heartbeats.remove(&ack.seq) {
                    let _ = reply.send(ack);
                }
                if ack.skewed && !self.skew_reported {
                    self.skew_reported = true;
                    return self
                        .event(WorkerEvent::ClockSkewed {
                            offset_ms: ack.offset_ms,
                        })
                        .await;
                }
                self.skew_reported &= ack.skewed;
                Step::Continue
            }
            ToWorker::Grants(GrantBatch {
                batch: 0,
                mut items,
            }) => {
                // A lease held under the same token was handed over before,
                // and one named twice in this batch goes once.
                let mut seen = std::collections::HashSet::new();
                items.retain(|i| match *i {
                    GrantItem::Granted { key, token, .. } => {
                        !self.holds(i) && seen.insert((key, token))
                    }
                    GrantItem::Denied { .. } => false,
                });
                let lost = self.take_grants(&mut items);
                items.retain(|i| matches!(i, GrantItem::Granted { .. }));
                if let Step::End(r) = self.give_back(lost).await {
                    return Step::End(r);
                }
                if items.is_empty() {
                    Step::Continue
                } else {
                    self.event(WorkerEvent::Regranted(items)).await
                }
            }
            // Grants answer only a batch number this session gave out: any
            // other is answered lost and not held. A lease held under the
            // same token is left as it is.
            ToWorker::Grants(GrantBatch { batch, items }) if batch >= self.next_batch => {
                let lost = items
                    .iter()
                    .filter(|i| !self.holds(i))
                    .filter_map(|i| match *i {
                        GrantItem::Granted { key, token, .. } => Some(lost_item(key, token)),
                        GrantItem::Denied { .. } => None,
                    })
                    .collect();
                self.give_back(lost).await
            }
            ToWorker::Grants(GrantBatch { batch, mut items }) => {
                // Only claims someone still waits for may hold a key back.
                self.claims.retain(|_, (tx, _)| !tx.is_closed());
                let known: Vec<bool> = items.iter().map(|i| self.holds(i)).collect();
                let lost = self.take_grants(&mut items);
                if let Step::End(r) = self.give_back(lost).await {
                    return Step::End(r);
                }
                let late = match self.claims.remove(&batch) {
                    Some((reply, _)) => match reply.send(items) {
                        Ok(()) => return Step::Continue,
                        Err(items) => items,
                    },
                    None => items,
                };
                // Its caller gave up, but the leases are ours: hand them
                // over once. Keys already held under the same token were
                // delivered before, and keys a retried claim is still
                // waiting for will come with its reply.
                let fresh: Vec<GrantItem> = late
                    .into_iter()
                    .zip(known)
                    .filter(|(item, known)| {
                        matches!(item, GrantItem::Granted { .. })
                            && !known
                            && !self
                                .claims
                                .values()
                                .any(|(_, keys)| keys.contains(&item.key()))
                    })
                    .map(|(item, _)| item)
                    .collect();
                if fresh.is_empty() {
                    Step::Continue
                } else {
                    self.event(WorkerEvent::Regranted(fresh)).await
                }
            }
            ToWorker::Renewed(grant) => {
                if let Some(reply) = self.renewal.take() {
                    let _ = reply.send(Ok(JoinGrant::from(*grant)));
                }
                Step::Continue
            }
            ToWorker::RenewRefused(why) => {
                if let Some(reply) = self.renewal.take() {
                    let _ = reply.send(Err(why));
                }
                Step::Continue
            }
            ToWorker::Assign(assign) => self.event(WorkerEvent::Assign(assign)).await,
            ToWorker::Drain => self.event(WorkerEvent::Drain).await,
            ToWorker::Stop(reason) => Step::End(Some(reason)),
            ToWorker::Welcome(_) => Step::End(None),
            ToWorker::Hints(items) => self.hint(items).await,
            ToWorker::Accepted { batch, accepted } => {
                self.event(WorkerEvent::Accepted { batch, accepted }).await
            }
            ToWorker::Snapshot(chunk) => self.event(WorkerEvent::Snapshot(chunk)).await,
            ToWorker::Reverify(req) => self.event(WorkerEvent::Reverify(req)).await,
            ToWorker::HaveSnapshot(b) => self.event(WorkerEvent::HaveSnapshot(b)).await,
            ToWorker::HaveDelta(b) => self.event(WorkerEvent::HaveDelta(b)).await,
            // Update offers are out of v1 (plan Q13).
            ToWorker::Update(_) => Step::Continue,
            ToWorker::Ended(e) => {
                if self.minor < MINOR_ENDED {
                    return Step::End(Some(StopReason::Protocol));
                }
                // Only for the round this session is reconciling: another's
                // is stale.
                if self
                    .reconciling
                    .as_ref()
                    .is_none_or(|(round, _)| *round != e.round)
                {
                    return Step::Continue;
                }
                // Never more than the round listed: a coordinator that says
                // otherwise isn't one to trust with this session's leases.
                if self.ended.len() + e.leases.0.len() > self.listed {
                    return Step::End(Some(StopReason::Protocol));
                }
                for l in &e.leases.0 {
                    if self.held.get(&l.key) == Some(&l.token) {
                        self.held.remove(&l.key);
                        self.fetched.remove(&l.key);
                    }
                }
                self.sync_leases();
                self.ended.extend(e.leases.0);
                Step::Continue
            }
            ToWorker::Reconciled(r) => {
                if self
                    .reconciling
                    .as_ref()
                    .is_some_and(|(round, _)| *round == r.round)
                    && let Some((_, reply)) = self.reconciling.take()
                {
                    let _ = reply.send(r.answer);
                    // The round's ended leases, after its answer, in parts.
                    let ended = std::mem::take(&mut self.ended);
                    for part in ended.chunks(MAX_HOLDING_BATCH) {
                        let step = self.event(WorkerEvent::LeasesEnded(part.to_vec())).await;
                        if !matches!(step, Step::Continue) {
                            return step;
                        }
                    }
                }
                Step::Continue
            }
        }
    }
}

#[cfg(test)]
mod held_prune {
    use super::*;
    use crate::{ManualClock, local_pair};

    /// A key reported `Fetched` whose commit never comes (its batch was
    /// lost, or never accepted) is dropped from the held set a lease TTL
    /// later, on the injected clock; one committed in time, or still being
    /// fetched, isn't (WK-9, from WK-0's review).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unanswered_fetched_key_is_pruned_after_the_ttl() {
        let (mut coord, worker) = local_pair(16);
        let clock = Arc::new(ManualClock::new(1_000_000));
        let config = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        let (session, ()) = tokio::join!(
            WorkerSession::start(
                worker,
                Hello::new(0, Capabilities::default()),
                clock.clone(),
                config
            ),
            async {
                assert!(matches!(
                    coord.recv().await,
                    Ok(Some(ToCoordinator::Hello(_)))
                ));
                coord
                    .send(ToWorker::Welcome(Welcome {
                        major: PROTOCOL_MAJOR,
                        minor: PROTOCOL_MINOR,
                        worker: 0,
                        heartbeat_ms: 5_000,
                        lease_ttl_secs: 600,
                        renew_now: false,
                    }))
                    .await
                    .unwrap();
            }
        );
        let s = session.unwrap();
        // The coordinator grants keys 1, 2 and 3 unasked (re-grants).
        let grant = |n: u8| GrantItem::Granted {
            key: [n; 20],
            token: u64::from(n) + 10,
            ttl_secs: 600,
        };
        coord
            .send(ToWorker::Grants(GrantBatch {
                batch: 0,
                items: vec![grant(1), grant(2), grant(3)],
            }))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while s.leases() < 3 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "grants never arrived"
            );
            tokio::task::yield_now().await;
        }
        let fetched = |n: u8| OutcomeItem {
            key: [n; 20],
            token: u64::from(n) + 10,
            outcome: Outcome::Fetched,
        };
        s.report(vec![fetched(1), fetched(2)]).await.unwrap();
        // Key 2's batch is accepted; key 1's answer never comes; key 3 is
        // still being fetched.
        s.committed(vec![([2; 20], 12)]).await.unwrap();
        clock.advance(Duration::from_secs(599));
        let beat = |s: &WorkerSession| {
            let s = s.commands.clone();
            async move {
                let (tx, _rx) = oneshot::channel();
                s.send(Command::Heartbeat(tx)).await.unwrap();
            }
        };
        beat(&s).await;
        s.committed(vec![]).await.unwrap();
        assert_eq!(s.leases(), 2, "within the TTL: kept");
        clock.advance(Duration::from_secs(2));
        beat(&s).await;
        s.committed(vec![]).await.unwrap();
        assert_eq!(s.leases(), 1, "key 1 pruned; key 3 still fetching");
    }
}

#[cfg(test)]
mod handle {
    use super::*;
    use crate::{ManualClock, local_pair};

    /// The handle makes requests from another task while the session's
    /// owner reads events; the have-filter messages reach the caller (they
    /// were dropped before WK-10b); and no event prints a payload byte.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_handle_works_from_another_task_and_events_print_no_payload() {
        let (mut coord, worker) = local_pair(16);
        let config = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        let clock = Arc::new(ManualClock::new(1_000_000));
        let (session, ()) = tokio::join!(
            WorkerSession::start(
                worker,
                Hello::new(0, Capabilities::default()),
                clock,
                config
            ),
            async {
                assert!(matches!(
                    coord.recv().await,
                    Ok(Some(ToCoordinator::Hello(_)))
                ));
                coord
                    .send(ToWorker::Welcome(Welcome {
                        major: PROTOCOL_MAJOR,
                        minor: PROTOCOL_MINOR,
                        worker: 0,
                        heartbeat_ms: 5_000,
                        lease_ttl_secs: 600,
                        renew_now: false,
                    }))
                    .await
                    .unwrap();
            }
        );
        let mut s = session.unwrap();
        let h = s.handle();
        let claimed = tokio::spawn(async move {
            h.claim(vec![ClaimItem {
                key: [4; 20],
                source: 0,
                strategy: 0,
                discovered_ms: 0,
                hints: Vec::new(),
            }])
            .await
        });
        let Ok(Some(ToCoordinator::Claim(batch))) = coord.recv().await else {
            panic!("no claim");
        };
        coord
            .send(ToWorker::Grants(GrantBatch {
                batch: batch.batch,
                items: vec![GrantItem::Granted {
                    key: [4; 20],
                    token: 9,
                    ttl_secs: 600,
                }],
            }))
            .await
            .unwrap();
        let grants = claimed.await.unwrap().unwrap();
        assert_eq!(grants.len(), 1);
        assert_eq!(s.handle().leases(), 1);
        // Requests the session refuses are refused by the handle too.
        assert!(matches!(
            s.handle().send(ToCoordinator::Drained).await,
            Err(ClientError::Invalid)
        ));

        let secret = vec![0xAB; 48];
        for msg in [
            ToWorker::HaveSnapshot(secret.clone()),
            ToWorker::HaveDelta(secret.clone()),
            ToWorker::Snapshot(SnapshotChunk {
                kind: SnapshotKind::Filter,
                version: 3,
                seq: 0,
                total: 1,
                bytes: secret.clone(),
            }),
        ] {
            coord.send(msg).await.unwrap();
        }
        let mut seen = Vec::new();
        while seen.len() < 3 {
            let e = timeout(Duration::from_secs(15), s.next_event())
                .await
                .unwrap()
                .unwrap();
            let shown = format!("{e:?}");
            assert!(
                !shown.contains("171") && !shown.to_lowercase().contains("ab, ab"),
                "{shown}"
            );
            seen.push(e);
        }
        assert_eq!(seen[0], WorkerEvent::HaveSnapshot(secret.clone()));
        assert_eq!(seen[1], WorkerEvent::HaveDelta(secret));
        assert!(format!("{:?}", seen[0]).contains("48 bytes"));

        // Once the session ends, the handle says so.
        let h = s.handle();
        coord.close().await;
        drop(coord);
        timeout(Duration::from_secs(15), async {
            while s.next_event().await.is_some() {}
        })
        .await
        .expect("the session ends");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !h.is_closed() {
            assert!(tokio::time::Instant::now() < deadline, "still open");
            tokio::task::yield_now().await;
        }
        assert!(matches!(
            h.report(vec![OutcomeItem {
                key: [4; 20],
                token: 9,
                outcome: Outcome::Lost { reason: 1 },
            }])
            .await,
            Err(ClientError::Closed)
        ));
    }
}

/// The worker notices a coordinator gone silent (CLUSTER-03), on real
/// time: each wait has a deadline of 10 s or more, and nothing sleeps a
/// fixed time.
#[cfg(test)]
mod liveness {
    use super::*;
    use crate::{CoordinatorLink, SystemClock, local_pair};

    /// A session on `worker`, welcomed with `heartbeat_ms` by `coord`.
    async fn started(
        coord: &mut CoordinatorLink,
        worker: WorkerLink,
        heartbeat_ms: u32,
        auto_heartbeat: bool,
    ) -> WorkerSession {
        let config = WorkerConfig {
            auto_heartbeat,
            ..WorkerConfig::default()
        };
        let (session, ()) = tokio::join!(
            WorkerSession::start(
                worker,
                Hello::new(0, Capabilities::default()),
                Arc::new(SystemClock),
                config
            ),
            async {
                assert!(matches!(
                    coord.recv().await,
                    Ok(Some(ToCoordinator::Hello(_)))
                ));
                coord
                    .send(ToWorker::Welcome(Welcome {
                        major: PROTOCOL_MAJOR,
                        minor: PROTOCOL_MINOR,
                        worker: 0,
                        heartbeat_ms,
                        lease_ttl_secs: 600,
                        renew_now: false,
                    }))
                    .await
                    .unwrap();
            }
        );
        session.unwrap()
    }

    /// The worker may dial until two intervals after the last heartbeat
    /// that was answered went out, whatever else arrives; again with the
    /// next answer, on the same session; and its end is an interval later.
    #[tokio::test(start_paused = true)]
    async fn dialling_ends_before_the_session_and_resumes_with_an_answer() {
        const BEAT: Duration = Duration::from_secs(5);
        let (mut coord, worker) = local_pair(64);
        let mut s = started(&mut coord, worker, 5_000, true).await;
        let contact = s.handle().contact().clone();
        let next = async |coord: &mut CoordinatorLink| loop {
            match coord.recv().await {
                Ok(Some(ToCoordinator::Heartbeat(hb))) => return hb.seq,
                Ok(Some(_)) => {}
                other => panic!("no heartbeat: {other:?}"),
            }
        };
        let ack = async |coord: &mut CoordinatorLink, seq| {
            let ack = HeartbeatAck {
                seq,
                coordinator_ms: 0,
                offset_ms: 0,
                skewed: false,
                leases: 0,
            };
            coord.send(ToWorker::HeartbeatAck(ack)).await.unwrap();
        };
        // Bounded: on this clock a wait for what never comes has no end.
        let turns = async |contact: &Contact, was| {
            let turned = timeout(Duration::from_secs(60), contact.changed_from(was));
            turned.await.expect("no change");
        };
        for _ in 0..3 {
            let answered = next(&mut coord).await;
            let sent = Instant::now();
            ack(&mut coord, answered).await;
            // The next one is kept waiting. An unknown answer is none.
            let late = next(&mut coord).await;
            ack(&mut coord, 9_999).await;
            turns(&contact, true).await;
            assert_eq!(sent.elapsed(), 2 * BEAT);
            assert!(!s.handle().is_closed() && !s.handle().may_dial());
            ack(&mut coord, late).await;
            turns(&contact, false).await;
            assert!(s.handle().may_dial());
            // Counted from when that one went out: it's old already.
            turns(&contact, true).await;
            assert_eq!(sent.elapsed(), 3 * BEAT);
            let now = next(&mut coord).await;
            ack(&mut coord, now).await;
            turns(&contact, false).await;
        }
        let cut = Instant::now();
        turns(&contact, true).await;
        assert!(!s.handle().is_closed());
        ended(&mut s, 3 * BEAT).await;
        assert_eq!(cut.elapsed(), 3 * BEAT);
        assert!(!s.handle().may_dial());
    }

    /// The session's next event within `within`, which must be its end.
    async fn ended(s: &mut WorkerSession, within: Duration) {
        match timeout(within, s.next_event()).await {
            Err(_) => panic!("the session didn't end within {within:?}"),
            Ok(None | Some(WorkerEvent::Ended(None))) => {}
            Ok(Some(other)) => panic!("unexpected event: {other:?}"),
        }
        // The driver is gone once its event queue closes; only then is the
        // handle certain to read closed.
        assert!(
            timeout(Duration::from_secs(10), s.next_event())
                .await
                .expect("the driver outlived its end")
                .is_none()
        );
        assert!(s.handle().is_closed());
    }

    /// The coordinator reads the heartbeats and never answers (a path that
    /// died one way, or a stalled coordinator): the session ends, so the
    /// worker spools and reconnects instead of waiting on TCP.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_coordinator_that_stops_acking_ends_the_session() {
        let (mut coord, worker) = local_pair(64);
        let mut s = started(&mut coord, worker, 100, true).await;
        // Read (and drop) what the worker sends, so no send can stall.
        let reader = tokio::spawn(async move {
            let mut beats = 0u32;
            while let Ok(Some(msg)) = coord.recv().await {
                beats += u32::from(matches!(msg, ToCoordinator::Heartbeat(_)));
            }
            beats
        });
        ended(&mut s, Duration::from_secs(10)).await;
        let beats = timeout(Duration::from_secs(10), reader)
            .await
            .expect("the link stayed open after the end")
            .unwrap();
        assert!(beats >= 1, "it heartbeat before giving up");
    }

    /// A coordinator that answers every heartbeat keeps the session up
    /// well past three intervals. 1 s heartbeats (a 3 s silence limit), so
    /// a slow runner's stall doesn't end it falsely.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn acks_keep_the_session_alive() {
        let (mut coord, worker) = local_pair(64);
        let mut s = started(&mut coord, worker, 1_000, true).await;
        let wanted = 3 * SILENT_BEATS + 3;
        let acker = tokio::spawn(async move {
            let mut acked = 0u32;
            while acked < wanted {
                match coord.recv().await {
                    Ok(Some(ToCoordinator::Heartbeat(hb))) => {
                        coord
                            .send(ToWorker::HeartbeatAck(HeartbeatAck {
                                seq: hb.seq,
                                coordinator_ms: 0,
                                offset_ms: 0,
                                skewed: false,
                                leases: 0,
                            }))
                            .await
                            .unwrap();
                        acked += 1;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
            (acked, coord)
        });
        let deadline = Duration::from_secs(60);
        let (acked, _coord) = timeout(deadline, acker)
            .await
            .expect("heartbeats never came")
            .unwrap();
        assert_eq!(acked, wanted, "the session ended while acked");
        assert!(!s.handle().is_closed());
        assert!(
            matches!(
                timeout(Duration::ZERO, s.next_event()).await,
                Err(_) | Ok(Some(WorkerEvent::ClockSkewed { .. }))
            ),
            "no end queued"
        );
    }

    /// A send the coordinator never reads ends the session after three
    /// heartbeats, as the coordinator's own sends do. Automatic heartbeats
    /// are off, so the silence limit can't be what ends it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_send_the_coordinator_never_reads_ends_the_session() {
        let (mut coord, worker) = local_pair(1);
        let mut s = started(&mut coord, worker, 100, false).await;
        // The coordinator holds the link and never reads: the first
        // heartbeat fills its one slot, the next one's send waits.
        let commands = s.commands.clone();
        let beats = tokio::spawn(async move {
            for _ in 0..3 {
                let (tx, _rx) = oneshot::channel();
                if commands.send(Command::Heartbeat(tx)).await.is_err() {
                    break;
                }
            }
        });
        ended(&mut s, Duration::from_secs(10)).await;
        beats.abort();
        drop(coord);
    }
}

#[cfg(test)]
mod held_cap {
    use super::*;
    use crate::{CoordinatorLink, ManualClock, local_pair};

    async fn start(max_held: usize) -> (CoordinatorLink, WorkerSession) {
        let (mut coord, worker) = local_pair(64);
        let config = WorkerConfig {
            auto_heartbeat: false,
            max_held,
            ..WorkerConfig::default()
        };
        let (session, ()) = tokio::join!(
            WorkerSession::start(
                worker,
                Hello::new(0, Capabilities::default()),
                Arc::new(ManualClock::new(1_000_000)),
                config
            ),
            async {
                assert!(matches!(
                    coord.recv().await,
                    Ok(Some(ToCoordinator::Hello(_)))
                ));
                coord
                    .send(ToWorker::Welcome(Welcome {
                        major: PROTOCOL_MAJOR,
                        minor: PROTOCOL_MINOR,
                        worker: 0,
                        heartbeat_ms: 5_000,
                        lease_ttl_secs: 600,
                        renew_now: false,
                    }))
                    .await
                    .unwrap();
            }
        );
        (coord, session.unwrap())
    }

    fn key(n: u32) -> [u8; 20] {
        let mut k = [7; 20];
        k[..4].copy_from_slice(&n.to_be_bytes());
        k
    }

    fn grant(n: u32) -> GrantItem {
        GrantItem::Granted {
            key: key(n),
            token: u64::from(n) + 1,
            ttl_secs: 600,
        }
    }

    /// Reads the coordinator's side until `want` leases came back lost,
    /// with a deadline; returns them.
    async fn lost(coord: &mut CoordinatorLink, want: usize) -> Vec<OutcomeItem> {
        let mut seen = Vec::new();
        timeout(Duration::from_secs(15), async {
            while seen.len() < want {
                match coord.recv().await {
                    Ok(Some(ToCoordinator::Outcome(b))) => seen.extend(b.items),
                    Ok(Some(_)) => {}
                    other => panic!("link ended: {other:?}, {} lost seen", seen.len()),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{} of {want} losses seen", seen.len()));
        for item in &seen {
            assert_eq!(
                item.outcome,
                Outcome::Lost {
                    reason: crate::leases::LOSS_EVICTED
                }
            );
        }
        seen
    }

    async fn next(s: &mut WorkerSession) -> WorkerEvent {
        timeout(Duration::from_secs(15), s.next_event())
            .await
            .expect("an event")
            .expect("the session is open")
    }

    /// The session holds at most its cap of leases, passes on only those,
    /// and answers each of the others lost.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn held_leases_never_pass_the_cap() {
        const CAP: usize = 8;
        const BATCHES: u32 = 10;
        let (mut coord, mut s) = start(CAP).await;
        // The link holds every answer the worker sends meanwhile.
        for b in 0..BATCHES {
            let items = (0..MAX_GRANT_BATCH as u32)
                .map(|i| grant(b * MAX_GRANT_BATCH as u32 + i))
                .collect();
            coord
                .send(ToWorker::Grants(GrantBatch { batch: 0, items }))
                .await
                .unwrap();
            assert!(s.leases() as usize <= CAP);
        }
        let total = BATCHES as usize * MAX_GRANT_BATCH;
        let losses = lost(&mut coord, total - CAP).await;
        assert_eq!(losses.len(), total - CAP);
        assert_eq!(s.leases() as usize, CAP);
        let WorkerEvent::Regranted(passed) = next(&mut s).await else {
            panic!("no re-grant passed on");
        };
        assert_eq!(passed.len(), CAP);
        let kept: Vec<_> = passed.iter().map(GrantItem::key).collect();
        assert!(losses.iter().all(|l| !kept.contains(&l.key)));
    }

    /// Grants for a batch number the session never gave out are answered
    /// lost, not held, and not passed on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn grants_answer_only_batches_given_out() {
        let (mut coord, mut s) = start(MAX_HELD).await;
        coord
            .send(ToWorker::Grants(GrantBatch {
                batch: 99,
                items: vec![grant(1), grant(2), grant(3)],
            }))
            .await
            .unwrap();
        let back = lost(&mut coord, 3).await;
        assert_eq!(back.len(), 3);
        assert_eq!(s.leases(), 0);
        // Events keep their order: the next one is this re-grant's.
        coord
            .send(ToWorker::Grants(GrantBatch {
                batch: 0,
                items: vec![grant(4)],
            }))
            .await
            .unwrap();
        assert_eq!(next(&mut s).await, WorkerEvent::Regranted(vec![grant(4)]));
        assert_eq!(s.leases(), 1);
    }

    /// A lease granted again under the token it's held by, in the same
    /// batch or a later one, is passed on once; a new token for the same
    /// key is a new lease.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_lease_regranted_again_is_delivered_once() {
        let (mut coord, mut s) = start(MAX_HELD).await;
        for items in [vec![grant(1), grant(1)], vec![grant(1)], vec![grant(2)]] {
            coord
                .send(ToWorker::Grants(GrantBatch { batch: 0, items }))
                .await
                .unwrap();
        }
        assert_eq!(next(&mut s).await, WorkerEvent::Regranted(vec![grant(1)]));
        assert_eq!(next(&mut s).await, WorkerEvent::Regranted(vec![grant(2)]));
        let renewed = GrantItem::Granted {
            key: key(1),
            token: 50,
            ttl_secs: 600,
        };
        coord
            .send(ToWorker::Grants(GrantBatch {
                batch: 0,
                items: vec![renewed],
            }))
            .await
            .unwrap();
        assert_eq!(next(&mut s).await, WorkerEvent::Regranted(vec![renewed]));
        assert_eq!(s.leases(), 2);
    }

    /// Even at the cap, a key already held takes its new token: the number
    /// of leases doesn't grow.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn at_the_cap_a_held_key_takes_its_new_token() {
        let (mut coord, mut s) = start(1).await;
        coord
            .send(ToWorker::Grants(GrantBatch {
                batch: 0,
                items: vec![grant(1)],
            }))
            .await
            .unwrap();
        assert_eq!(next(&mut s).await, WorkerEvent::Regranted(vec![grant(1)]));
        let renewed = GrantItem::Granted {
            key: key(1),
            token: 50,
            ttl_secs: 600,
        };
        coord
            .send(ToWorker::Grants(GrantBatch {
                batch: 0,
                items: vec![renewed, grant(2)],
            }))
            .await
            .unwrap();
        let back = lost(&mut coord, 1).await;
        assert_eq!(back[0].key, key(2));
        assert_eq!(next(&mut s).await, WorkerEvent::Regranted(vec![renewed]));
        assert_eq!(s.leases(), 1);
    }

    /// A claim's answer past the cap reaches its caller as `Busy` for the
    /// keys not held, and those leases are answered lost.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_claim_reply_past_the_cap_is_busy() {
        let (mut coord, s) = start(2).await;
        let h = s.handle();
        let claim = |n: u32| ClaimItem {
            key: key(n),
            source: 0,
            strategy: 0,
            discovered_ms: 0,
            hints: Vec::new(),
        };
        let claimed =
            tokio::spawn(async move { h.claim(vec![claim(1), claim(2), claim(3)]).await });
        let Ok(Some(ToCoordinator::Claim(batch))) = coord.recv().await else {
            panic!("no claim");
        };
        coord
            .send(ToWorker::Grants(GrantBatch {
                batch: batch.batch,
                items: vec![grant(1), grant(2), grant(3)],
            }))
            .await
            .unwrap();
        let back = lost(&mut coord, 1).await;
        assert_eq!(back[0].key, key(3));
        let grants = claimed.await.unwrap().unwrap();
        assert_eq!(
            grants,
            vec![
                grant(1),
                grant(2),
                GrantItem::Denied {
                    key: key(3),
                    reason: DenyReason::Busy
                }
            ]
        );
        assert_eq!(s.leases(), 2);
    }
}

#[cfg(test)]
mod ended {
    use super::*;
    use crate::{CoordinatorLink, ManualClock, local_pair};

    /// A session on a local pair whose coordinator says `minor`.
    async fn session(minor: u16) -> (CoordinatorLink, WorkerSession) {
        let (mut coord, worker) = local_pair(16);
        let clock = Arc::new(ManualClock::new(1_000_000));
        let config = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        let (session, ()) = tokio::join!(
            WorkerSession::start(
                worker,
                Hello::new(0, Capabilities::default()),
                clock,
                config
            ),
            async {
                assert!(matches!(
                    coord.recv().await,
                    Ok(Some(ToCoordinator::Hello(_)))
                ));
                coord
                    .send(ToWorker::Welcome(Welcome {
                        major: PROTOCOL_MAJOR,
                        minor,
                        worker: 0,
                        heartbeat_ms: 5_000,
                        lease_ttl_secs: 600,
                        renew_now: false,
                    }))
                    .await
                    .unwrap();
            }
        );
        (coord, session.unwrap())
    }

    fn lease(n: u8) -> HeldLease {
        HeldLease {
            key: [n; 20],
            token: u64::from(n) + 10,
        }
    }

    fn ended(round: u64, leases: Vec<HeldLease>) -> ToWorker {
        ToWorker::Ended(Ended {
            round,
            leases: HeldList(leases),
        })
    }

    /// Waits for `cond`, polling, with a deadline of 15 s.
    async fn until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !cond() {
            assert!(tokio::time::Instant::now() < deadline, "{what}");
            tokio::task::yield_now().await;
        }
    }

    /// `Ended` for the round being reconciled drops the leases held under
    /// the named tokens, and passes the list on; one held under another
    /// token stays. One for another round is ignored.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ended_drops_only_the_named_leases_of_the_current_round() {
        let (mut coord, mut s) = session(MINOR_ENDED).await;
        let grant = |n: u8, token: u64| GrantItem::Granted {
            key: [n; 20],
            token,
            ttl_secs: 600,
        };
        coord
            .send(ToWorker::Grants(GrantBatch {
                batch: 0,
                items: vec![grant(1, 11), grant(2, 99), grant(3, 13)],
            }))
            .await
            .unwrap();
        let first = s.next_event().await;
        assert!(
            matches!(first, Some(WorkerEvent::Regranted(_))),
            "{first:?}"
        );
        until("grants held", || s.leases() == 3).await;
        // A round this session isn't reconciling (none yet, or one it
        // starts later under another number): ignored.
        coord.send(ended(7, vec![lease(1)])).await.unwrap();
        let (listing, ()) = tokio::join!(s.holding(vec![lease(1), lease(2), lease(3)]), async {
            let Ok(Some(ToCoordinator::Holding(part))) = coord.recv().await else {
                panic!("no list")
            };
            // Key 2 is held under token 99, not 12: it stays.
            coord
                .send(ended(part.round, vec![lease(1), lease(2)]))
                .await
                .unwrap();
            coord
                .send(ToWorker::Reconciled(Reconciled {
                    round: part.round,
                    answer: ReconcileAnswer::Done {
                        returned: 0,
                        unknown: 2,
                        leases: 1,
                    },
                }))
                .await
                .unwrap();
        });
        assert!(matches!(
            listing,
            Ok(Some(ReconcileAnswer::Done { unknown: 2, .. }))
        ));
        let Some(WorkerEvent::LeasesEnded(named)) = s.next_event().await else {
            panic!("no LeasesEnded")
        };
        assert_eq!(named, vec![lease(1), lease(2)]);
        assert_eq!(s.leases(), 2, "keys 2 (another token) and 3 stay");
    }

    /// More ended leases in a round than it listed is a protocol error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn more_ended_than_listed_ends_the_session() {
        let (mut coord, mut s) = session(MINOR_ENDED).await;
        let (listing, ()) = tokio::join!(s.holding(vec![lease(1)]), async {
            let Ok(Some(ToCoordinator::Holding(part))) = coord.recv().await else {
                panic!("no list")
            };
            coord.send(ended(part.round, vec![lease(1)])).await.unwrap();
            coord.send(ended(part.round, vec![lease(2)])).await.unwrap();
        });
        assert!(listing.is_err(), "{listing:?}");
        loop {
            match s.next_event().await {
                Some(WorkerEvent::Ended(reason)) => {
                    assert_eq!(reason, Some(StopReason::Protocol));
                    return;
                }
                Some(WorkerEvent::LeasesEnded(_)) => {}
                other => panic!("{other:?}"),
            }
        }
    }

    /// An `Ended` from a coordinator below minor 4 is a protocol error:
    /// such a coordinator can't have sent it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ended_from_an_older_coordinator_ends_the_session() {
        let (mut coord, mut s) = session(MINOR_ENDED - 1).await;
        coord.send(ended(1, vec![lease(1)])).await.unwrap();
        match s.next_event().await {
            Some(WorkerEvent::Ended(reason)) => assert_eq!(reason, Some(StopReason::Protocol)),
            other => panic!("{other:?}"),
        }
    }
}
