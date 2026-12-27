//! What one judgment may hold in memory, on a node that sets a limit.
//!
//! A judgment's memory grows with the text it reads: the tokens of the name
//! and every path, the words and characters kept for the read, what the
//! rules look up. [`within`] gives a judgment a share. Everything on that
//! path that grows with the number of texts asks for its bytes before it
//! takes them ([`take`]), so the share is never passed. What one text alone
//! needs is bounded by the limits on a name and a path, and isn't counted.
//!
//! A judgment that asks for more is [`Judgment::Stopped`]: it has no
//! verdict, neither a clean one nor a hold. Only a worker sets a share, and
//! leaves such a torrent to the main node. Without one ([`take`] outside
//! [`within`]) nothing is counted and nothing changes.

use std::cell::Cell;

/// What came of a judgment with a share of memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judgment<T> {
    /// It read and judged all of the torrent.
    Whole(T),
    /// It would have held more than its share. What it found so far is no
    /// verdict, so there's none here.
    Stopped,
}

#[derive(Debug, Clone, Copy)]
struct Share {
    most: usize,
    held: usize,
    stopped: bool,
}

thread_local! {
    static SHARE: Cell<Option<Share>> = const { Cell::new(None) };
    static STARTED_OVER: Cell<u64> = const { Cell::new(0) };
}

/// Runs `judge`, a judgment on this thread, with `most` bytes for what
/// grows with the text it reads.
pub fn within<T>(most: usize, judge: impl FnOnce() -> T) -> Judgment<T> {
    struct Restore(Option<Share>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SHARE.set(self.0);
        }
    }
    let _restore = Restore(SHARE.replace(Some(Share {
        most,
        held: 0,
        stopped: false,
    })));
    let judged = judge();
    crate::normalize::release();
    match SHARE.get() {
        Some(Share { stopped: true, .. }) => Judgment::Stopped,
        Some(Share { stopped: false, .. }) | None => Judgment::Whole(judged),
    }
}

/// Lets go of everything this thread keeps from one judgment to the next.
/// For the caller that caught a judgment's panic: what it was writing then
/// may be half done, and the next one mustn't read it.
pub fn start_over() {
    crate::normalize::start_over();
    STARTED_OVER.set(STARTED_OVER.get() + 1);
}

/// How often this thread has started over, for the callers' tests.
#[doc(hidden)]
pub fn times_started_over() -> u64 {
    STARTED_OVER.get()
}

/// Asks for `bytes` more, before they're taken. False once the judgment
/// has no room for them: the caller takes nothing, and leaves its result
/// empty, since the judgment ends as [`Judgment::Stopped`].
#[must_use]
pub(crate) fn take(bytes: usize) -> bool {
    let Some(mut share) = SHARE.get() else {
        return true;
    };
    if share.stopped || share.most - share.held < bytes {
        share.stopped = true;
    } else {
        share.held += bytes;
    }
    SHARE.set(Some(share));
    !share.stopped
}

/// Gives back `bytes` that [`take`] granted and are free again.
pub(crate) fn give(bytes: usize) {
    if let Some(mut share) = SHARE.get() {
        share.held = share.held.saturating_sub(bytes);
        SHARE.set(Some(share));
    }
}

/// Whether this judgment has a share, so that anything is counted.
pub(crate) fn counted() -> bool {
    SHARE.get().is_some()
}

/// Whether this judgment was stopped: whatever it does from here on is
/// thrown away.
pub(crate) fn stopped() -> bool {
    SHARE.get().is_some_and(|s| s.stopped)
}

/// Makes room in `v` for one more, asking first: for the larger buffer
/// while the smaller one is still held.
#[must_use]
#[inline(always)]
pub(crate) fn room_for_one<T>(v: &mut Vec<T>) -> bool {
    v.len() < v.capacity() || grow(v)
}

#[cold]
fn grow<T>(v: &mut Vec<T>) -> bool {
    let (old, new) = (v.capacity(), (2 * v.capacity()).max(8));
    if !take(new * size_of::<T>()) {
        return false;
    }
    v.reserve_exact(new - v.len());
    give(old * size_of::<T>());
    true
}

/// The most a hash table for `n` entries of `entry` bytes takes: at most
/// seven of eight buckets are taken, their number is a power of two, and
/// each has a control byte.
pub(crate) const fn table(n: usize, entry: usize) -> usize {
    (n * 8).div_ceil(7).next_power_of_two() * (entry + 1) + 16
}
