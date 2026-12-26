//! The worker's stages built without a [`Store`](lodestar_store::Store)
//! (architecture §19.4, WK-7): the fetch pool, the prepare stage and the
//! [`WorkerFunnel`](crate::worker) from a [`WorkerStages`] builder. A
//! worker needs only:
//!
//! - a [`Preparer`] built from dictionary bytes and id
//!   ([`Preparer::from_dict`]: the store's on the coordinator, WK-8's
//!   snapshot on a remote worker);
//! - a filter [`Handle`];
//! - a claim and report interface: [`Reports`] for terminal losses, and
//!   [`next_claims`] to batch claims (≤ [`CLAIM_BATCH`] keys or
//!   [`CLAIM_WAIT`], §19.2) for the wire.
//!
//! The built-in worker uses the same builder with [`Queues::local`], so its
//! path is today's: the same channels, batch sizes and direct calls on the
//! lease authority (plan Q4). A remote worker uses [`Queues::worker`]:
//! fetched info dicts and the results queued for the coordinator are
//! capped in bytes ([`byte_queue`]), so a slow link pauses fetching instead
//! of growing memory (owner §1.6.5: a worker uses ≤ 256 MB).

use std::borrow::Borrow;
use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use lodestar_cluster::proto::MAX_CLAIM_BATCH;
use lodestar_cluster::{Token, WorkerId};
use lodestar_filter::Handle;
use lodestar_metainfo::InfoHash;
use lodestar_sources::pool;
use lodestar_sources::{
    Discovery, FetchedKey, Fetcher, FunnelCounts, Loss, PeerRequest, PoolConfig, PoolHandle,
    PoolIo, Shutdown,
};
use lodestar_store::{Preparer, QueuedKey, SourceId};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;

use crate::coordinator::Coordinator;
use crate::gate::GateStats;
use crate::source_adult::AdultSources;
use crate::worker::{PrepareStage, WorkerFunnel, collect};
use crate::writer::WriterStats;

pub use crate::worker::{FINISHED_GRACE, Insert, OversizeCounts, Results, WorkerLeases};

/// Keys per claim batch on the wire (§19.2: "≤ 512 or every 250 ms").
pub const CLAIM_BATCH: usize = MAX_CLAIM_BATCH;
/// The longest a claim waits for its batch to fill (§19.2).
pub const CLAIM_WAIT: Duration = Duration::from_millis(250);
/// Default cap on bytes queued for the coordinator, or sent and not
/// accepted yet, on a remote worker: at least four full batches.
pub const OUTBOUND_BYTES: usize = 4 << 20;
/// Default cap on fetched info dicts waiting to be prepared or being
/// prepared, on a remote worker. Their prepared rows (up to about 3× a
/// dict: each file becomes a `FileInfo`) count in plan Q5's "prepare ≤ 40".
pub const FETCHED_BYTES: usize = 4 << 20;
/// Cap on the coordinator's fetched info dicts once out of the pool's
/// channel, waiting to be prepared or being prepared ([`Queues::local`]).
pub const LOCAL_FETCHED_BYTES: usize = 64 << 20;
/// Cap on the coordinator's prepared results, from the moment one is
/// prepared, through the writer's queue, until the writer has written the
/// batch it's in. A remote worker's batch counts as a whole once it's
/// decoded; one larger than the budget counts as the whole budget, held by
/// its last results, until the last of them is written.
pub const RESULTS_BYTES: usize = 64 << 20;

/// How a worker reports a lease's terminal loss. The coordinator counts
/// it once, under the lease's current token (§19.3).
///
/// The built-in worker calls the lease authority directly; a remote worker
/// queues an `Outcome::Lost` for its session (WK-10). It's called on the
/// pool's and the prepare stage's tasks and must not block.
pub trait Reports: Send + Sync + 'static {
    /// The holder lost `key`. True if the loss counts (the token was
    /// current), so the caller's own counters stay in step with the
    /// funnel's. A remote worker can't know yet and says true; it must
    /// queue the report without dropping it (exactly-once, §19.3), in a
    /// queue whose length the leases it holds bound, which the worker's
    /// pool cap bounds (plan Q5).
    fn lost(&self, key: &InfoHash, token: Token, loss: Loss) -> bool;
}

impl Reports for Coordinator {
    fn lost(&self, key: &InfoHash, token: Token, loss: Loss) -> bool {
        Coordinator::lost(self, key, token, loss)
    }
}

/// Waits for the next claim and gathers more for the same batch: at most
/// [`CLAIM_BATCH`], for at most [`CLAIM_WAIT`] after the first (§19.2).
/// `None` once the channel is closed and empty. A remote worker sends each
/// batch as one `Claim` (WK-10); the built-in worker claims key by key,
/// since its lease authority is a function call away (plan Q4).
///
/// **Not cancel-safe:** dropping the future while a batch is gathering
/// (a `select!` with shutdown, a timeout) loses the claims it took from
/// the channel, so their keys are never claimed or reported. Await it to
/// the end; to stop, close the channel and drain what's left.
pub async fn next_claims<T: Send + 'static>(rx: &mut mpsc::Receiver<T>) -> Option<Vec<T>> {
    next_batch(rx, CLAIM_BATCH, CLAIM_WAIT).await
}

/// [`next_claims`] with its own limits (`max` ≥ 1). Not cancel-safe
/// either.
pub async fn next_batch<T: Send + 'static>(
    rx: &mut mpsc::Receiver<T>,
    max: usize,
    wait: Duration,
) -> Option<Vec<T>> {
    let first = rx.recv().await?;
    Some(collect(first, rx, max.max(1), wait).await)
}

/// An estimate of the memory a queued item holds, heap included. It counts
/// every buffer whose size the item's source controls; small fixed-size
/// parts may be approximated.
pub trait Weigh {
    fn weigh(&self) -> usize;
}

impl Weigh for Vec<u8> {
    fn weigh(&self) -> usize {
        size_of::<Self>() + self.capacity()
    }
}

impl Weigh for FetchedKey {
    fn weigh(&self) -> usize {
        size_of::<Self>()
            + self.fetched.info.capacity()
            + self.fetched.pex.capacity() * size_of::<std::net::SocketAddr>()
            + self.fetched.client.as_ref().map_or(0, |c| c.capacity())
    }
}

impl Weigh for Results {
    fn weigh(&self) -> usize {
        size_of::<Self>() + prepared_weight(&self.torrent, &self.files, &self.class, &self.verdict)
    }
}

/// At most what one heap allocation of `cap` bytes takes from the
/// allocator: its size rounded up to 16, plus 32 for the allocator's own
/// bookkeeping and the gaps short-lived neighbours leave between small
/// allocations (`tests/parse_reserve.rs` measures it). None for an empty
/// buffer.
pub fn alloc(cap: usize) -> usize {
    if cap == 0 {
        0
    } else {
        cap.div_ceil(16) * 16 + 32
    }
}

/// How many times a segment's own text its view's text takes at most
/// (`lodestar_metainfo::other_reading`): two other readings, each with
/// its copy with U+FFFD dropped, a reading and its copy together at most
/// six bytes per byte of its own; the text with U+FFFD dropped; and the
/// text.
const VIEW_TEXT: usize = 14;
/// The spaces joining a view segment's six parts.
const VIEW_SEPARATORS: usize = 5;

// The worker's room counts what the store's preparer keeps.
const _: () = assert!(lodestar_store::KEPT_CONTEXT == crate::parse::WORKER_KEPT);

/// The most a torrent holds at once on a worker after its parse: the
/// largest of its steps, from the counts of its file list and the `other`
/// bytes its parse keeps ([`lodestar_metainfo::Info::other_bytes`]). What
/// judging another reading takes has its own cap
/// ([`crate::parse::JudgedCap`]).
pub(crate) fn torrent_bytes(list: &lodestar_metainfo::ListSize, other: usize) -> usize {
    use lodestar_store::filetree;
    let segments = list.segments * size_of::<String>();
    let parsed = list.files * size_of::<lodestar_metainfo::File>() + segments + list.bytes + other;
    // Decoded, a byte outside ASCII takes three at most.
    let copied = list.files * size_of::<lodestar_classify::FileInfo>()
        + segments
        + list.bytes
        + 2 * list.beyond_ascii;
    let blob = filetree::blob_bytes(list);
    // The parsed list while its blob is made, then beside its copy; the
    // copy while it's judged and its result is sealed.
    [
        parsed + filetree::encode_bytes(list) + lodestar_store::BOUNDED_CONTEXT,
        parsed + blob + copied,
        blob + copied + crate::parse::WORKER_JUDGING,
    ]
    .into_iter()
    .fold(0, usize::max)
}

/// The heap a prepared torrent holds with what the worker made of it:
/// its file list, classification and verdict, every buffer by [`alloc`],
/// plus [`TRAIL_HEAP`] for the judgment's trail. A torrent with another
/// reading (`crate::readings::Other`) is charged one view too, which
/// judging it builds: its name and file list again, each text at
/// [`VIEW_TEXT`] times its own and its separators.
pub fn prepared_weight(
    t: &lodestar_store::Prepared,
    files: &Vec<lodestar_classify::FileInfo>,
    class: &lodestar_classify::Classification,
    verdict: &lodestar_filter::Verdict,
) -> usize {
    let vec = |v: &Option<Vec<u8>>| v.as_ref().map_or(0, |v| alloc(v.capacity()));
    let string = |s: &Option<String>| s.as_ref().map_or(0, |s| alloc(s.capacity()));
    let list = |text: usize| -> usize {
        buf(files)
            + files
                .iter()
                .map(|f| {
                    buf(&f.path)
                        + f.path
                            .iter()
                            .map(|p| {
                                let joins = if text > 1 { VIEW_SEPARATORS } else { 0 };
                                alloc(p.capacity() * text + joins)
                            })
                            .sum::<usize>()
                })
                .sum::<usize>()
    };
    // Views are built one at a time: one is charged.
    let viewed = crate::readings::Other::of(&t.name, files, t.legacy_encoding()).is_some();
    let files = list(1)
        + if viewed {
            list(VIEW_TEXT) + alloc(t.name.capacity() * VIEW_TEXT + VIEW_SEPARATORS)
        } else {
            0
        };
    let title = &class.title;
    let r = &title.release;
    let class = alloc(r.title.capacity())
        + buf(&r.alt_titles)
        + r.alt_titles
            .iter()
            .map(|a| alloc(a.capacity()))
            .sum::<usize>()
        + buf(&r.hdr)
        + buf(&r.audio)
        + buf(&r.languages)
        + buf(&r.subtitles)
        + buf(&r.editions)
        + buf(&r.flags)
        + buf(&r.platforms)
        + buf(&r.arch)
        + [&r.group, &r.artist, &r.album, &r.author, &r.version]
            .into_iter()
            .map(string)
            .sum::<usize>()
        + string(&title.resolved_from);
    let decisions =
        |d: &[lodestar_filter::Decision]| -> usize { d.iter().map(|d| buf(&d.evidence)).sum() };
    let verdict = buf(&verdict.shadow)
        + decisions(&verdict.shadow)
        + verdict
            .decision
            .as_ref()
            .map_or(0, |d| decisions(std::slice::from_ref(d)));
    alloc(t.name.capacity())
        + t.name_raw.as_ref().map_or(0, |(v, _)| alloc(v.capacity()))
        + alloc(t.files.data.capacity())
        + vec(&t.extra)
        + vec(&t.raw)
        + t.enrichment
            .as_ref()
            .map_or(0, |e| alloc(e.comp.capacity()) + alloc(e.data.capacity()))
        + files
        + class
        + 2 * verdict
        + TRAIL_HEAP
}

/// The heap a `Vec`'s buffer takes ([`alloc`]).
fn buf<T>(v: &Vec<T>) -> usize {
    alloc(v.capacity() * size_of::<T>())
}

/// What a judgment's trail holds on the heap, but for the decisions it
/// repeats (counted twice above): its readings, a fixed few hundred bytes
/// per layer whatever the torrent.
pub const TRAIL_HEAP: usize = 4 << 10;

/// A queue capped by the bytes its items hold ([`Weigh`]) as well as by
/// count. A sender waits for room; an item larger than the whole cap
/// waits for the queue to empty and then passes alone. An item's bytes are
/// held until the [`Held`] the receiver hands out is dropped, so whatever
/// the consumer is still working on counts too. At most `bytes` (≥ 1,
/// clamped to what a semaphore and a `u32` hold) and `count` (≥ 1) items.
pub fn byte_queue<T: Weigh>(bytes: usize, count: usize) -> (ByteSender<T>, ByteReceiver<T>) {
    // Each send takes its bytes as one `u32` count of permits.
    let bytes = bytes.clamp(1, Semaphore::MAX_PERMITS.min(u32::MAX as usize));
    let budget = Arc::new(Semaphore::new(bytes));
    let (tx, rx) = mpsc::channel(count.max(1));
    (
        ByteSender {
            tx,
            budget: budget.clone(),
            cap: bytes,
        },
        ByteReceiver {
            rx,
            budget,
            cap: bytes,
            _t: PhantomData,
        },
    )
}

/// The sending half of a [`byte_queue`].
#[derive(Debug)]
pub struct ByteSender<T> {
    tx: mpsc::Sender<Held<T>>,
    budget: Arc<Semaphore>,
    cap: usize,
}

impl<T> Clone for ByteSender<T> {
    fn clone(&self) -> Self {
        ByteSender {
            tx: self.tx.clone(),
            budget: self.budget.clone(),
            cap: self.cap,
        }
    }
}

/// The receiver is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closed;

/// Bytes taken from an [`Outbox`]'s budget for an item not sent yet,
/// counted from the moment the item is made. Dropped unsent, they go back.
#[derive(Debug)]
pub struct Charge {
    permit: Option<OwnedSemaphorePermit>,
    /// No bytes of its own, but counted: part of a larger charge
    /// ([`Charge::take`]) already holds them.
    covered: bool,
}

impl Charge {
    /// For an outbox with no byte budget.
    pub fn none() -> Charge {
        Charge {
            permit: None,
            covered: false,
        }
    }

    fn of(permit: OwnedSemaphorePermit) -> Charge {
        Charge {
            permit: Some(permit),
            covered: true,
        }
    }

    /// One item's part of a charge taken for several at once: `bytes` of
    /// it, or all that's left when that's less. Once this charge is used
    /// up (it was clamped to the budget), an item gets no bytes of its
    /// own. Hand the parts out from the last item back: the queue is
    /// written in order, so the later items' parts still count the
    /// earlier ones until those are written.
    pub fn take(&mut self, bytes: usize) -> Charge {
        let n = bytes.clamp(1, u32::MAX as usize);
        let part = match &mut self.permit {
            Some(p) if p.num_permits() > n => p.split(n),
            _ => self.permit.take(),
        };
        Charge {
            permit: part,
            covered: self.covered,
        }
    }
}

/// A byte budget for an [`Outbox`] that queues nothing itself: what's
/// charged counts until its [`Charge`] is dropped. An item larger than the
/// whole budget takes all of it, so it waits for the rest and goes alone.
#[derive(Debug, Clone)]
pub struct ByteBudget {
    budget: Arc<Semaphore>,
    cap: u32,
}

impl ByteBudget {
    pub fn new(cap: usize) -> ByteBudget {
        let cap = cap.clamp(1, 1 << 30) as u32;
        ByteBudget {
            budget: Arc::new(Semaphore::new(cap as usize)),
            cap,
        }
    }

    fn permits(&self, bytes: usize) -> u32 {
        bytes.clamp(1, self.cap as usize) as u32
    }

    /// `bytes` of it now, or `None` while there isn't room.
    pub fn try_charge(&self, bytes: usize) -> Option<Charge> {
        let permit = self
            .budget
            .clone()
            .try_acquire_many_owned(self.permits(bytes));
        permit.ok().map(Charge::of)
    }

    /// Whether any of it is left.
    pub fn has_room(&self) -> bool {
        self.budget.available_permits() > 0
    }

    /// Waits for `bytes` of it.
    pub async fn charge(&self, bytes: usize) -> Charge {
        let permit = self.budget.clone().acquire_many_owned(self.permits(bytes));
        Charge::of(permit.await.expect("the budget is never closed"))
    }
}

impl<T> ByteSender<T> {
    fn permits(&self, bytes: usize) -> u32 {
        bytes.clamp(1, self.cap) as u32
    }

    /// `bytes` of the budget now, or `None` while there isn't room. An
    /// item larger than the whole budget takes all of it.
    pub fn try_charge(&self, bytes: usize) -> Result<Option<Charge>, Closed> {
        match self
            .budget
            .clone()
            .try_acquire_many_owned(self.permits(bytes))
        {
            Ok(p) => Ok(Some(Charge::of(p))),
            Err(tokio::sync::TryAcquireError::NoPermits) => Ok(None),
            Err(tokio::sync::TryAcquireError::Closed) => Err(Closed),
        }
    }

    /// Waits for `bytes` of the budget.
    pub async fn charge(&self, bytes: usize) -> Result<Charge, Closed> {
        let p = self
            .budget
            .clone()
            .acquire_many_owned(self.permits(bytes))
            .await
            .map_err(|_| Closed)?;
        Ok(Charge::of(p))
    }

    /// Queues `item` under bytes already charged for it ([`try_charge`],
    /// [`charge`], or a part of one, [`Charge::take`]). Given
    /// [`Charge::none`] (from an outbox with no budget), it charges
    /// `bytes` here first.
    ///
    /// [`try_charge`]: Self::try_charge
    /// [`charge`]: Self::charge
    pub async fn send_charged(&self, item: T, charge: Charge, bytes: usize) -> Result<(), Closed> {
        let permit = match charge {
            Charge {
                permit: None,
                covered: false,
            } => self.charge(bytes).await?.permit,
            c => c.permit,
        };
        self.tx
            .send(Held {
                item,
                _permit: permit,
            })
            .await
            .map_err(|_| Closed)
    }

    /// Items queued now.
    pub fn len(&self) -> usize {
        self.tx.max_capacity() - self.tx.capacity()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The most items the queue holds.
    pub fn max_len(&self) -> usize {
        self.tx.max_capacity()
    }
}

impl<T: Weigh + Send> ByteSender<T> {
    /// Waits for room, then queues `item`.
    pub async fn send(&self, item: T) -> Result<(), Closed> {
        let n = item.weigh();
        let charge = self.charge(n).await?;
        self.send_charged(item, charge, n).await
    }

    /// Bytes queued or held by the consumer now.
    pub fn queued_bytes(&self) -> usize {
        self.cap - self.budget.available_permits()
    }

    pub fn cap(&self) -> usize {
        self.cap
    }
}

/// The receiving half of a [`byte_queue`].
#[derive(Debug)]
pub struct ByteReceiver<T> {
    rx: mpsc::Receiver<Held<T>>,
    budget: Arc<Semaphore>,
    cap: usize,
    _t: PhantomData<T>,
}

impl<T> ByteReceiver<T> {
    pub async fn recv(&mut self) -> Option<Held<T>> {
        self.rx.recv().await
    }

    /// Bytes queued or held by the consumer now.
    pub fn queued_bytes(&self) -> usize {
        self.cap - self.budget.available_permits()
    }
}

impl<T> Drop for ByteReceiver<T> {
    /// Senders waiting for room see the queue closed.
    fn drop(&mut self) {
        self.budget.close();
    }
}

/// An item taken from a [`byte_queue`], still holding its bytes until it's
/// dropped (or [`Held::into_inner`] lets them go).
#[derive(Debug)]
pub struct Held<T> {
    item: T,
    _permit: Option<OwnedSemaphorePermit>,
}

impl<T> Held<T> {
    pub fn get(&self) -> &T {
        &self.item
    }

    /// The item; its bytes leave the queue's count.
    pub fn into_inner(self) -> T {
        self.item
    }

    /// The item, and its bytes, which stay counted until the [`Charge`] is
    /// dropped.
    pub fn into_parts(self) -> (T, Charge) {
        (
            self.item,
            Charge {
                permit: self._permit,
                covered: true,
            },
        )
    }
}

impl<T> Borrow<T> for Held<T> {
    fn borrow(&self) -> &T {
        &self.item
    }
}

/// Where a stage reads its items from: a plain channel or a [`byte_queue`].
pub trait Inbox: Send {
    type Item: Send + 'static;
    fn recv(&mut self) -> impl Future<Output = Option<Self::Item>> + Send;
    /// `Err(true)` once closed and empty, `Err(false)` while just empty.
    fn try_recv(&mut self) -> Result<Self::Item, bool>;
}

impl<T: Send + 'static> Inbox for mpsc::Receiver<T> {
    type Item = T;
    fn recv(&mut self) -> impl Future<Output = Option<T>> + Send {
        mpsc::Receiver::recv(self)
    }
    fn try_recv(&mut self) -> Result<T, bool> {
        mpsc::Receiver::try_recv(self).map_err(|e| e == mpsc::error::TryRecvError::Disconnected)
    }
}

impl<T: Send + 'static> Inbox for ByteReceiver<T> {
    type Item = Held<T>;
    fn recv(&mut self) -> impl Future<Output = Option<Held<T>>> + Send {
        self.rx.recv()
    }
    fn try_recv(&mut self) -> Result<Held<T>, bool> {
        self.rx
            .try_recv()
            .map_err(|e| e == mpsc::error::TryRecvError::Disconnected)
    }
}

/// Where the prepare stage sends its [`Results`]: the writer's channel on
/// the coordinator, a [`byte_queue`] to the session on a remote worker.
/// Waiting here passes the receiver's backpressure on to the pool.
pub trait Outbox<T>: Send + Sync + 'static {
    fn send(&self, item: T) -> impl Future<Output = Result<(), Closed>> + Send;
    /// Takes `bytes` of the budget for an item not sent yet, if there's
    /// room now (`Ok(None)`: wait with [`charge`](Self::charge)). An
    /// outbox with no byte budget always has room.
    fn try_charge(&self, _bytes: usize) -> Result<Option<Charge>, Closed> {
        Ok(Some(Charge::none()))
    }
    /// Whether another item may be made while those charged wait to be sent.
    /// No, once they take the whole of a budget that bounds what's held
    /// beside the next one's making ([`ByteBudget::has_room`]).
    fn has_room(&self) -> bool {
        true
    }
    /// Waits for `bytes` of the budget.
    fn charge(&self, _bytes: usize) -> impl Future<Output = Result<Charge, Closed>> + Send {
        std::future::ready(Ok(Charge::none()))
    }
    /// Sends an item whose bytes are charged already.
    fn send_charged(
        &self,
        item: T,
        _charge: Charge,
        _bytes: usize,
    ) -> impl Future<Output = Result<(), Closed>> + Send {
        self.send(item)
    }
}

impl<T: Send + 'static> Outbox<T> for mpsc::Sender<T> {
    fn send(&self, item: T) -> impl Future<Output = Result<(), Closed>> + Send {
        let send = mpsc::Sender::send(self, item);
        async move { send.await.map_err(|_| Closed) }
    }
}

impl<T: Weigh + Send + 'static> Outbox<T> for ByteSender<T> {
    fn send(&self, item: T) -> impl Future<Output = Result<(), Closed>> + Send {
        ByteSender::send(self, item)
    }
    fn try_charge(&self, bytes: usize) -> Result<Option<Charge>, Closed> {
        ByteSender::try_charge(self, bytes)
    }
    fn charge(&self, bytes: usize) -> impl Future<Output = Result<Charge, Closed>> + Send {
        ByteSender::charge(self, bytes)
    }
    fn send_charged(
        &self,
        item: T,
        charge: Charge,
        bytes: usize,
    ) -> impl Future<Output = Result<(), Closed>> + Send {
        ByteSender::send_charged(self, item, charge, bytes)
    }
}

/// The queues between the pool and the prepare stage, and its batches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Queues {
    /// Fetched info dicts waiting to be prepared: a channel of this many,
    /// or with `fetched_bytes`, at most `pool_out` in the pool's channel and
    /// the rest in a [`byte_queue`] of this many items.
    pub fetched: usize,
    /// With `fetched_bytes`, the pool's output channel: what's in it
    /// counts to the pool's own byte budget until it's taken.
    pub pool_out: usize,
    /// Caps fetched info dicts, waiting or being prepared, by bytes.
    pub fetched_bytes: Option<usize>,
    /// Info dicts prepared together, off the async threads.
    pub batch_max: usize,
    pub batch_wait: Duration,
}

impl Queues {
    /// The built-in worker's: fetched info dicts capped at
    /// [`LOCAL_FETCHED_BYTES`] once out of the pool's channel, whether
    /// waiting or being prepared; in it, the pool's own budget counts them.
    pub const fn local() -> Queues {
        Queues {
            fetched: 64,
            pool_out: 64,
            fetched_bytes: Some(LOCAL_FETCHED_BYTES),
            batch_max: 64,
            batch_wait: Duration::from_millis(20),
        }
    }

    /// A remote worker's: fetched info dicts capped at
    /// [`FETCHED_BYTES`] whether waiting or being prepared.
    pub const fn worker() -> Queues {
        Queues {
            fetched: 64,
            pool_out: 1,
            fetched_bytes: Some(FETCHED_BYTES),
            batch_max: 64,
            batch_wait: Duration::from_millis(20),
        }
    }
}

impl Default for Queues {
    fn default() -> Self {
        Queues::local()
    }
}

/// Everything the fetch pool, the prepare stage and the worker's funnel are
/// built from. No [`Store`](lodestar_store::Store): the coordinator's
/// local path and a remote worker build them the same way.
pub struct WorkerStages {
    /// Who the results come from ([`WorkerId::LOCAL`] for the built-in
    /// worker).
    pub worker: WorkerId,
    pub pool: PoolConfig,
    pub fetcher: Arc<dyn Fetcher>,
    /// Peer finders' request channels.
    pub peer_finders: Vec<mpsc::Sender<PeerRequest>>,
    pub weights: HashMap<SourceId, u32>,
    /// Keys to put back in the pool (the saved fetch queue); each must
    /// have its lease in `leases`.
    pub restore: Vec<QueuedKey>,
    pub preparer: Preparer,
    pub filter: Arc<Handle>,
    pub reports: Arc<dyn Reports>,
    /// The tokens of the leases this worker holds; whoever claims inserts.
    pub leases: Arc<WorkerLeases>,
    /// Progress stages the pool counts (the harvest was counted at grant).
    pub funnel: Arc<FunnelCounts>,
    pub gate: Arc<GateStats>,
    /// The prepare stage's `blocked` and `invalid` counters.
    pub stats: Arc<WriterStats>,
    pub adult: AdultSources,
    /// How fetched dicts are parsed: this node's limits and parse pool.
    pub parses: crate::parse::Parses,
    pub oversize: Arc<crate::worker::OversizeCounts>,
    pub queues: Queues,
}

impl std::fmt::Debug for WorkerStages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerStages")
            .field("worker", &self.worker)
            .field("queues", &self.queues)
            .finish_non_exhaustive()
    }
}

/// The stages, running.
#[derive(Debug)]
pub struct Running {
    pub pool: PoolHandle,
    /// Ends with the pool's queue, to save.
    pub pool_task: JoinHandle<Vec<QueuedKey>>,
    /// Ends when the pool's output closes (and, with a byte cap, its
    /// forwarder) or `out` is closed.
    pub prepare: JoinHandle<()>,
}

impl WorkerStages {
    /// Starts the pool on `discoveries` and the prepare stage into `out`.
    /// Must be called in a Tokio runtime.
    ///
    /// `out` must live as long as the stages: once it's closed the prepare
    /// stage ends, and keys fetched after that keep their leases until the
    /// coordinator expires them. A remote worker keeps one outbound queue
    /// across session reconnects (or spools), never one per session.
    pub fn spawn<O: Outbox<Results>>(
        self,
        discoveries: mpsc::Receiver<Discovery>,
        shutdown: Shutdown,
        out: O,
    ) -> Running {
        let q = self.queues;
        let fetched = if q.fetched_bytes.is_some() {
            q.pool_out
        } else {
            q.fetched
        };
        let (fetched_tx, fetched_rx) = mpsc::channel(fetched.max(1));
        let (pool, pool_task) = pool::spawn(
            self.pool,
            self.fetcher,
            PoolIo {
                discoveries,
                peer_finders: self.peer_finders,
                out: fetched_tx,
                funnel: Arc::new(WorkerFunnel {
                    counts: self.funnel,
                    reports: self.reports.clone(),
                    leases: self.leases.clone(),
                    gate: self.gate.clone(),
                    oversize: self.oversize.clone(),
                }),
                shutdown,
            },
            self.weights,
            self.restore,
        );
        let stage = PrepareStage {
            worker: self.worker,
            preparer: self.preparer,
            filter: self.filter,
            reports: self.reports,
            leases: self.leases,
            stats: self.stats,
            gate: self.gate,
            adult: self.adult,
            parses: self.parses,
            oversize: self.oversize,
            batch_max: q.batch_max.max(1),
            batch_wait: q.batch_wait,
        };
        let prepare = match q.fetched_bytes {
            None => tokio::spawn(stage.run(fetched_rx, out)),
            Some(bytes) => {
                let (tx, rx) = byte_queue(bytes, q.fetched);
                let forward = tokio::spawn(forward(fetched_rx, tx));
                tokio::spawn(async move {
                    stage.run(rx, out).await;
                    // `out` closed: nothing more is taken from the pool.
                    forward.abort();
                })
            }
        };
        Running {
            pool,
            pool_task,
            prepare,
        }
    }
}

impl Results {
    /// The record WK-6's `Results` codec sends for this torrent
    /// ([`crate::wire::ResultsBatch`]). The coordinator re-judges at
    /// commit, so only the verdict's action and rule version travel.
    pub fn into_record(self) -> crate::wire::ResultRecord {
        crate::wire::ResultRecord {
            key: self.key,
            token: self.token,
            torrent: self.torrent,
            sources: self.sources,
            metadata_at: self.metadata_at,
            action: self.verdict.decision.map(|d| d.action),
            rule_version: self.version,
            fix: self.fix,
            private_source: self.private_source,
            source_adult: self.source_adult,
        }
    }
}

/// Moves the pool's fetched dicts into the byte-capped queue, one at a
/// time, so the pool waits while the queue is full.
async fn forward(mut from: mpsc::Receiver<FetchedKey>, to: ByteSender<FetchedKey>) {
    while let Some(fk) = from.recv().await {
        if to.send(fk).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct W(usize);
    impl Weigh for W {
        fn weigh(&self) -> usize {
            self.0
        }
    }

    /// The decoded copy is counted at its largest: a byte outside ASCII that
    /// takes three.
    #[test]
    fn a_decoded_list_is_counted_at_its_largest() {
        let sjis = lodestar_metainfo::TextEncoding::for_label(b"shift_jis").unwrap();
        // Half-width katakana: one byte each.
        let mut dict = b"d5:filesld6:lengthi1e4:pathl".to_vec();
        for _ in 0..10 {
            dict.extend(b"400:");
            dict.extend([0xb1; 400]);
        }
        dict.extend(b"eee4:name1:n12:piece lengthi16384e6:pieces20:");
        dict.extend([0; 20]);
        dict.push(b'e');
        let opts = lodestar_metainfo::ParseOptions {
            encoding_hint: Some(sjis),
            ..Default::default()
        };
        let info = lodestar_metainfo::Info::parse_with(&dict, &opts).unwrap();
        let layout = lodestar_classify::payload::Layout::of(&info);
        let files = crate::enrich::file_infos(&info.files, info.path_encoding, layout);
        let segments = files.iter().flat_map(|f| &f.path);
        let text: usize = segments.map(String::capacity).sum();
        assert_eq!(text, 3 * 4_000);
        let list = info.list_size();
        let blob = lodestar_store::filetree::blob_bytes(&list);
        // What the parse keeps beside the list is held with it.
        let parsed = |other| torrent_bytes(&list, other);
        assert_eq!(parsed(20 << 20) - parsed(19 << 20), 1 << 20);
        assert!(torrent_bytes(&list, 0) >= blob + text + crate::parse::WORKER_JUDGING);
    }

    /// The list as parsed is held beside its blob's buffers and what
    /// compressing the blob takes: for a long list, the most of any step.
    #[test]
    fn a_list_is_counted_beside_its_blobs_compression() {
        let list = lodestar_metainfo::ListSize {
            files: 100_000,
            segments: 200_000,
            bytes: 4_000_000,
            folders: 5_000,
            ..Default::default()
        };
        let parsed = list.files * size_of::<lodestar_metainfo::File>()
            + list.segments * size_of::<String>()
            + list.bytes;
        let making = lodestar_store::filetree::encode_bytes(&list);
        assert!(torrent_bytes(&list, 0) >= parsed + making + lodestar_store::BOUNDED_CONTEXT);
    }

    /// A batch is sent full at once, or after the window from its first
    /// key, and never holds more than the limit (paused time).
    #[tokio::test(start_paused = true)]
    async fn claims_batch_at_512_or_250_ms() {
        let (tx, mut rx) = mpsc::channel(2048);
        for i in 0..600u32 {
            tx.send(i).await.unwrap();
        }
        let start = tokio::time::Instant::now();
        let full = next_claims(&mut rx).await.unwrap();
        assert_eq!(full.len(), CLAIM_BATCH);
        assert_eq!(start.elapsed(), Duration::ZERO, "a full batch doesn't wait");
        let rest = next_claims(&mut rx).await.unwrap();
        assert_eq!(rest.len(), 88);
        assert_eq!(rest[0], 512);
        assert_eq!(
            start.elapsed(),
            CLAIM_WAIT,
            "a short batch waits its window"
        );

        // Keys arriving inside the window join it; one after it starts the
        // next batch.
        let late = tx.clone();
        tokio::spawn(async move {
            late.send(1).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            late.send(2).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            late.send(3).await.unwrap();
        });
        let start = tokio::time::Instant::now();
        assert_eq!(next_claims(&mut rx).await.unwrap(), vec![1, 2]);
        assert_eq!(start.elapsed(), CLAIM_WAIT);
        assert_eq!(next_claims(&mut rx).await.unwrap(), vec![3]);
        drop(tx);
        assert_eq!(next_claims(&mut rx).await, None);
    }

    /// The queue never holds more than its cap; what the consumer holds
    /// still counts; an item over the cap passes alone once it's empty.
    #[tokio::test(start_paused = true)]
    async fn a_byte_queue_holds_its_cap() {
        let (tx, mut rx) = byte_queue::<W>(1000, 64);
        for _ in 0..4 {
            tx.send(W(250)).await.unwrap();
        }
        assert_eq!(tx.queued_bytes(), 1000);
        let blocked = tokio::spawn({
            let tx = tx.clone();
            async move { tx.send(W(1)).await }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!blocked.is_finished(), "a full queue makes the sender wait");
        let held = rx.recv().await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!blocked.is_finished(), "a held item still counts");
        drop(held);
        blocked.await.unwrap().unwrap();
        assert_eq!(rx.queued_bytes(), 751);

        let big = tokio::spawn({
            let tx = tx.clone();
            async move { tx.send(W(5000)).await }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!big.is_finished());
        for _ in 0..4 {
            drop(rx.recv().await.unwrap());
        }
        big.await.unwrap().unwrap();
        assert_eq!(rx.queued_bytes(), 1000, "alone, at the cap");
        let big = rx.recv().await.unwrap().into_inner();
        assert_eq!(big.0, 5000);
        assert_eq!(rx.queued_bytes(), 0);

        // A sender waiting when the receiver goes sees it closed.
        for _ in 0..4 {
            tx.send(W(250)).await.unwrap();
        }
        let waiting = tokio::spawn({
            let tx = tx.clone();
            async move { tx.send(W(1)).await }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        drop(rx);
        assert_eq!(waiting.await.unwrap(), Err(Closed));
        assert_eq!(tx.send(W(1)).await, Err(Closed));
    }
}
