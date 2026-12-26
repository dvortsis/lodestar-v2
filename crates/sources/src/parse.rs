//! Parsing an untrusted info dict within the node's memory (architecture
//! §3): each parse reserves what it may hold from one pool per node before
//! it decodes, and gives it back when it ends, however it ends.
//!
//! - **The reserve** for `len` bytes is [`RESERVE_FACTOR`] times the slot
//!   memory the decode may take ([`Limits::decode_budget`]): the decoded
//!   tree, the file list built from it once the tree is dropped, and the
//!   store's preparing of it, the raw archive's own decode included
//!   (`tests/parse_reserve.rs` measures it).
//! - **The main node's pool** holds the largest reserve its limits allow,
//!   so any torrent it fetches fits alone. A reserve that has to wait for
//!   room waits at most [`WAIT`]; past it the torrent counts as oversize
//!   and is never parsed unreserved.
//! - **A worker's pool** is [`WORKER_ROOM`], and its decodes are capped to
//!   fit it ([`Limits::max_decoded_bytes`]). A dict that needs more than
//!   that is refused as oversize, which hands it back to the main node.
//!   The room holds what follows the parse too: one torrent judged in each
//!   of its readings ([`Parses::judged_cap`]), and the results not sent yet
//!   ([`WORKER_RESULTS`]).
//!
//! A refusal for size (bytes, decode memory, files or items) is oversize;
//! any other parse failure is invalid.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lodestar_metainfo::{Error, Info, Limits, ParseOptions};

/// A parse's reserve, in eighths of its decode budget: 2.75 times. Measured
/// 2026-12-04 (peak resident set over one prepare, one process per shape):
/// the largest legal file lists peaked at 2.51 times their budget at most,
/// above the parse alone ([`Limits::parse_reserve`]'s 1.6) by what the
/// store's preparing holds beside the parsed list.
const RESERVE_EIGHTHS: usize = 22;
/// [`RESERVE_EIGHTHS`] as a factor, for the docs.
pub const RESERVE_FACTOR: f64 = RESERVE_EIGHTHS as f64 / 8.0;

/// The most a parse waits for room in the main node's pool.
pub const WAIT: Duration = Duration::from_secs(30);

/// How often [`Pool::take_while`] reads whether to go on waiting. Each
/// such reserve wakes this often while it waits: a few at a time, so it
/// costs nothing that matters.
pub const POLL: Duration = Duration::from_millis(50);

/// A worker's parse pool: what its budget leaves beside the rest of the
/// process and its fetch pool (`lodestar` worker budget).
pub const WORKER_ROOM: usize = 32 << 20;
/// The most of its results a worker holds until they're sent. A larger one
/// goes alone, before the next torrent is read.
pub const WORKER_RESULTS: usize = 4 << 20;
/// What compressing keeps from one file list to the next
/// (`lodestar_store::KEPT_CONTEXT`, which the pipeline holds equal).
pub const WORKER_KEPT: usize = 2 << 20;
/// What's left of a worker's room for one torrent, from its parse to its
/// result, whatever other results wait.
pub const WORKER_TORRENT: usize = 26 << 20;
/// The part of it that what's counted of a torrent may take: its file list,
/// its name and the keys kept as they are. The rest is for the stage's own:
/// leases, small texts, and the buffers a result is sealed in.
pub const WORKER_COUNTED: usize = 25 << 20;
/// The most a torrent with another reading may weigh to be judged on a
/// worker, that reading included; a heavier one is the main node's.
pub const WORKER_JUDGED: usize = 14 << 20;
/// What a judgment under the filter's own budget uses beside the torrent.
pub const WORKER_JUDGING: usize = 12 << 20;
/// The most such a torrent may weigh for its other reading to be judged
/// under twice the filter's budget.
pub const WORKER_JUDGED_TWICE: usize = 2 << 20;
/// What a judgment under twice the budget uses beside the torrent.
const WORKER_JUDGING_TWICE: usize = 24 << 20;
/// The part of either that doesn't grow with how many texts are read: the
/// filter's tables of words and characters, and what one text needs.
pub const WORKER_JUDGING_OWN: usize = 2 << 20;
// Under either budget the parts are the room: none changes alone.
const _: () = {
    assert!(WORKER_RESULTS + WORKER_KEPT + WORKER_TORRENT == WORKER_ROOM);
    assert!(WORKER_COUNTED < WORKER_TORRENT);
    assert!(WORKER_JUDGED + WORKER_JUDGING == WORKER_TORRENT);
    assert!(WORKER_JUDGED_TWICE + WORKER_JUDGING_TWICE == WORKER_TORRENT);
};

/// How much a torrent with another reading may weigh, that reading
/// included, for a node to judge it under a budget: what judging uses
/// beside the torrent grows with the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JudgedCap {
    /// Under the filter's own budget. A heavier one isn't judged here.
    pub most: usize,
    /// Under twice that budget.
    pub twice: usize,
    /// The memory a judgment may take for what grows with the texts it
    /// reads (`lodestar_filter::memory`), under the filter's own budget and
    /// under twice that.
    pub share: usize,
    pub share_twice: usize,
}

impl JudgedCap {
    /// A worker's first judgment.
    pub const WORKER: JudgedCap = JudgedCap {
        most: WORKER_JUDGED,
        twice: WORKER_JUDGED_TWICE,
        share: WORKER_JUDGING - WORKER_JUDGING_OWN,
        share_twice: WORKER_JUDGING_TWICE - WORKER_JUDGING_OWN,
    };
    /// A worker's second judgment, under a newer filter. Another torrent
    /// may wait for its results to be sent, so it never takes more than the
    /// filter's own budget.
    pub const WORKER_AGAIN: JudgedCap = JudgedCap {
        twice: 0,
        ..JudgedCap::WORKER
    };

    /// How many times the filter's budget a torrent that weighs `weighs` is
    /// judged under in its other reading, with what share of memory, or
    /// `None` for one too heavy.
    pub fn judged_under(self, weighs: usize) -> Option<(u64, usize)> {
        match weighs {
            w if w > self.most => None,
            w if w > self.twice => Some((1, self.share)),
            _ => Some((2, self.share_twice)),
        }
    }
}

/// The largest info dict any node admits (`fetch.max_metadata_mib`'s
/// ceiling): every later parse of a stored dict uses these limits, so it
/// reads whatever was admitted.
pub const STORED_LIMITS: Limits = Limits {
    max_info_bytes: 64 << 20,
    ..Limits::DEFAULT
};

/// Why a dict wasn't parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Too large to read: its bytes, its decode, its files or its items.
    Oversize,
    /// No room came free within [`WAIT`].
    Busy,
    /// Not a usable info dict.
    Invalid,
}

impl Refused {
    /// The reason a log line gives.
    pub fn reason(self) -> &'static str {
        match self {
            Refused::Oversize => "oversize",
            Refused::Busy => "parse_busy",
            Refused::Invalid => "invalid",
        }
    }
}

/// Whether a parse error is the dict's size ([`Error::is_oversize`]):
/// oversize rather than invalid.
pub fn refusal(e: &Error) -> Refused {
    if e.is_oversize() {
        Refused::Oversize
    } else {
        Refused::Invalid
    }
}

/// What a parse of `len` bytes under `limits` reserves, to prepare it:
/// [`RESERVE_FACTOR`] times its decode budget.
pub fn reserve(limits: &Limits, len: usize) -> usize {
    limits
        .decode_budget(len)
        .saturating_mul(RESERVE_EIGHTHS)
        .div_ceil(8)
}

/// The least the main node's pool holds, whatever its fetch bound: the
/// reserve of the largest dict a source may hand over under the default
/// limits, which doesn't follow that bound. The pipeline holds its upload
/// limits under it too.
pub fn main_floor() -> usize {
    reserve(&Limits::DEFAULT, Limits::DEFAULT.max_info_bytes)
}

/// One node's parse pool.
#[derive(Debug)]
pub struct Pool {
    capacity: usize,
    state: Mutex<State>,
    freed: Condvar,
}

#[derive(Debug, Default)]
struct State {
    used: usize,
    /// The most ever held at once.
    peak: usize,
    /// Reserves waiting for room, by ticket, in the order they asked: each
    /// waits for the ones before it, so a large one isn't overtaken.
    waiting: VecDeque<u64>,
    next: u64,
}

impl Pool {
    pub fn new(capacity: usize) -> Arc<Pool> {
        Arc::new(Pool {
            capacity,
            state: Mutex::new(State::default()),
            freed: Condvar::new(),
        })
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// What's held now.
    pub fn used(&self) -> usize {
        self.lock().used
    }

    /// Reserves waiting for room now.
    pub fn waiting(&self) -> usize {
        self.lock().waiting.len()
    }

    /// The most held at once since the pool was made.
    pub fn peak(&self) -> usize {
        self.lock().peak
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Nothing is left half-done under the lock: a panic elsewhere
        // doesn't make the count wrong.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reserves `bytes`, waiting for room until `deadline`, behind every
    /// reserve that asked before it. Blocks the thread: call it where
    /// blocking is allowed. More than the whole pool is refused at once as
    /// [`Refused::Oversize`].
    pub fn take(self: &Arc<Pool>, bytes: usize, deadline: Instant) -> Result<Reserved, Refused> {
        self.wait_for(bytes, deadline, None)
    }

    /// [`Pool::take`], giving up as [`Refused::Busy`] once `go_on` reads
    /// `false`, so a caller that has gone away doesn't keep its place in
    /// line. `go_on` is polled, not woken: it's read after each wait of at
    /// most [`POLL`], with the pool unlocked and the reserve's place in
    /// line kept. It should be cheap and never block. If it panics, the
    /// reserve leaves the line as it does when it gives up.
    pub fn take_while(
        self: &Arc<Pool>,
        bytes: usize,
        deadline: Instant,
        go_on: &dyn Fn() -> bool,
    ) -> Result<Reserved, Refused> {
        self.wait_for(bytes, deadline, Some(go_on))
    }

    fn wait_for(
        self: &Arc<Pool>,
        bytes: usize,
        deadline: Instant,
        go_on: Option<&dyn Fn() -> bool>,
    ) -> Result<Reserved, Refused> {
        if bytes > self.capacity {
            return Err(Refused::Oversize);
        }
        let ticket = {
            let mut s = self.lock();
            let ticket = s.next;
            s.next += 1;
            s.waiting.push_back(ticket);
            ticket
        };
        // However this ends short of the room, the ticket leaves the line
        // and the next in line is woken. Declared before the lock below,
        // so an unwinding drops the lock first.
        let mut line = InLine {
            pool: self,
            ticket,
            queued: true,
        };
        let mut s = self.lock();
        while s.waiting.front() != Some(&ticket) || self.capacity - s.used < bytes {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                drop(s);
                return Err(Refused::Busy);
            }
            let slice = if go_on.is_some() {
                left.min(POLL)
            } else {
                left
            };
            s = self
                .freed
                .wait_timeout(s, slice)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            if let Some(go_on) = go_on {
                drop(s);
                if !go_on() {
                    return Err(Refused::Busy);
                }
                s = self.lock();
            }
        }
        s.waiting.pop_front();
        line.queued = false;
        s.used += bytes;
        s.peak = s.peak.max(s.used);
        drop(s);
        // The next in line may fit beside this one.
        self.freed.notify_all();
        Ok(Reserved {
            pool: self.clone(),
            bytes,
        })
    }
}

/// A reserve's place in line, taken out when it leaves without its room:
/// at its deadline, when told to give up, or in a panic's unwinding. The
/// pool must be unlocked when it's dropped.
struct InLine<'a> {
    pool: &'a Pool,
    ticket: u64,
    queued: bool,
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        if !self.queued {
            return;
        }
        let ticket = self.ticket;
        self.pool.lock().waiting.retain(|t| *t != ticket);
        // The next in line may fit now that this one has gone.
        self.pool.freed.notify_all();
    }
}

/// Room held in a [`Pool`], given back when dropped: on success, on an
/// error, in a panic's unwinding, and when the task that waited on the
/// parse was cancelled (the parse's own thread holds it until it ends).
#[derive(Debug)]
#[must_use]
pub struct Reserved {
    pool: Arc<Pool>,
    bytes: usize,
}

impl Reserved {
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        let mut s = self.pool.lock();
        s.used -= self.bytes;
        drop(s);
        self.pool.freed.notify_all();
    }
}

/// How one node parses fetched dicts: its pool, its limits and how long a
/// parse may wait. Cheap to clone; clones share the pool.
#[derive(Debug, Clone)]
pub struct Parses {
    pool: Arc<Pool>,
    limits: Limits,
    wait: Duration,
    /// [`Parses::judged_cap`].
    judged: Option<JudgedCap>,
}

impl Parses {
    /// The main node's: dicts up to `max_info_bytes`, a pool that holds
    /// the largest one's reserve and never less than [`main_floor`], and
    /// [`WAIT`].
    pub fn main(max_info_bytes: usize) -> Parses {
        let limits = Limits {
            max_info_bytes,
            ..Limits::DEFAULT
        };
        Parses {
            pool: Pool::new(reserve(&limits, max_info_bytes).max(main_floor())),
            limits,
            wait: WAIT,
            judged: None,
        }
    }

    /// A worker's: dicts up to `max_info_bytes`, decoded within what
    /// [`WORKER_ROOM`] holds, so a parse never waits for more than the
    /// one before it.
    pub fn worker(max_info_bytes: usize) -> Parses {
        Parses::within(max_info_bytes, WORKER_ROOM)
            .counting(WORKER_COUNTED)
            .judging_within(JudgedCap::WORKER)
    }

    /// Dicts up to `max_info_bytes`, decoded within what `room` holds.
    pub fn within(max_info_bytes: usize, room: usize) -> Parses {
        let limits = Limits {
            max_info_bytes,
            max_decoded_bytes: room.saturating_mul(8) / RESERVE_EIGHTHS,
            ..Limits::DEFAULT
        };
        Parses {
            pool: Pool::new(room),
            limits,
            wait: WAIT,
            judged: None,
        }
    }

    /// The same pool and limits, waiting at most `wait` for room.
    pub fn with_wait(mut self, wait: Duration) -> Parses {
        self.wait = wait;
        self
    }

    /// The same pool and limits, judging a torrent with another reading
    /// within `cap` ([`Parses::judged_cap`]).
    pub fn judging_within(mut self, cap: JudgedCap) -> Parses {
        self.judged = Some(cap);
        self
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// The most a torrent with another reading may weigh to be judged here,
    /// that reading included: [`JudgedCap::WORKER`] on a worker, no cap
    /// (`None`) on the main node.
    pub fn judged_cap(&self) -> Option<JudgedCap> {
        self.judged
    }

    /// The same pool and limits, with `room` for what's counted of one
    /// torrent ([`Parses::counted_room`]).
    pub fn counting(mut self, room: usize) -> Parses {
        self.limits.max_parse_bytes = room;
        self
    }

    /// The most that what's counted of one torrent may take here, from its
    /// parse to its result, or `None` on the main node, which has no such bound.
    pub fn counted_room(&self) -> Option<usize> {
        Some(self.limits.max_parse_bytes).filter(|&b| b != usize::MAX)
    }

    pub fn pool(&self) -> &Arc<Pool> {
        &self.pool
    }

    /// Reserves room for parsing `len` bytes under `limits` (these or a
    /// caller's own, never more lenient than the pool was sized for).
    pub fn reserve_for(&self, limits: &Limits, len: usize) -> Result<Reserved, Refused> {
        self.pool
            .take(Parses::bytes_for(limits, len)?, Instant::now() + self.wait)
    }

    /// [`Parses::reserve_for`], giving up as [`Refused::Busy`] once
    /// `go_on` reads `false` ([`Pool::take_while`]: polled, not woken).
    pub fn reserve_for_while(
        &self,
        limits: &Limits,
        len: usize,
        go_on: &dyn Fn() -> bool,
    ) -> Result<Reserved, Refused> {
        let bytes = Parses::bytes_for(limits, len)?;
        self.pool
            .take_while(bytes, Instant::now() + self.wait, go_on)
    }

    /// What a parse of `len` bytes under `limits` reserves, or
    /// [`Refused::Oversize`] past both of its byte caps.
    fn bytes_for(limits: &Limits, len: usize) -> Result<usize, Refused> {
        if len > limits.max_info_bytes.max(limits.max_torrent_bytes) {
            return Err(Refused::Oversize);
        }
        Ok(reserve(limits, len))
    }

    /// Parses a fetched info dict under these limits with no encoding hint,
    /// as BEP 9 delivers it. The reserve is returned with it: hold it until
    /// the parse's results are dropped or stored.
    pub fn info(&self, raw: &[u8]) -> Result<(Info, Reserved), Refused> {
        self.info_with(raw, &self.limits)
    }

    /// [`Parses::info`] under `limits`.
    pub fn info_with(&self, raw: &[u8], limits: &Limits) -> Result<(Info, Reserved), Refused> {
        if raw.len() > limits.max_info_bytes {
            return Err(Refused::Oversize);
        }
        let held = self.reserve_for(limits, raw.len())?;
        let opts = ParseOptions {
            limits: *limits,
            encoding_hint: None,
        };
        match Info::parse_with(raw, &opts) {
            Ok(info) => Ok((info, held)),
            Err(e) => Err(refusal(&e)),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
