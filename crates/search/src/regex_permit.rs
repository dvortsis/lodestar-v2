//! How many `/…/` verifies run at once (X-regex-permit): a regex search
//! may hold a core for its whole 2 s budget ([`crate::regex_verify::VERIFY_BUDGET`])
//! and is never cached, so without a bound a client could keep every
//! core busy. Each segment's verify takes a [`Permit`] first.
//!
//! - **Size:** half the machine's cores, at least 1 and at most 4
//!   ([`for_this_machine`]): regex work never takes more than half the
//!   machine, so the crawler, the pipeline and plain searches keep the
//!   rest. 4 is the search's own parallel cap (`SEARCH_THREADS`).
//! - **Waiting** counts against the clause's budget: a verify that gets no
//!   permit by its deadline stops, as one out of time does. It waits on a
//!   condvar, looking at its cancel token every [`POLL`], so a client
//!   that gave up stops waiting.
//! - **Waiters:** at most [`WAITERS_PER_PERMIT`] × permits wait at once;
//!   past that a verify stops at once, so a flood can't hold the blocking
//!   threads plain searches need.
//!
//! One pool serves the whole process ([`shared`]): two indexes in one
//! process (a rebuild beside the one serving) share one CPU. An index
//! can be given its own ([`crate::SearchIndex::with_regex_permits`]).

use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::CancelToken;

/// The most permits [`for_this_machine`] gives: the search's own parallel
/// cap.
pub const MAX_PERMITS: usize = 4;
/// Waiters allowed for each permit, past which a verify stops at once.
pub const WAITERS_PER_PERMIT: usize = 4;
/// How often a waiting verify looks at its cancel token.
const POLL: Duration = Duration::from_millis(50);

/// A pool of regex verify permits.
#[derive(Debug)]
pub(crate) struct Permits {
    permits: usize,
    waiters: usize,
    state: Mutex<State>,
    freed: Condvar,
}

#[derive(Debug, Default)]
struct State {
    held: usize,
    waiting: usize,
}

/// One verify's permit, given back when dropped (a panic or an early
/// return included).
#[must_use]
#[derive(Debug)]
pub(crate) struct Permit {
    pool: Arc<Permits>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut s = self.pool.lock();
        s.held -= 1;
        drop(s);
        self.pool.freed.notify_one();
    }
}

/// The permits for this machine: half its cores, at least 1 and at most
/// [`MAX_PERMITS`].
pub(crate) fn for_this_machine() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get() / 2)
        .clamp(1, MAX_PERMITS)
}

/// The process's pool, sized [`for_this_machine`].
pub(crate) fn shared() -> Arc<Permits> {
    static POOL: OnceLock<Arc<Permits>> = OnceLock::new();
    POOL.get_or_init(|| Permits::new(for_this_machine()))
        .clone()
}

impl Permits {
    /// `permits` verifies at once, and [`WAITERS_PER_PERMIT`] waiters for
    /// each. With 0, every verify stops at once.
    pub(crate) fn new(permits: usize) -> Arc<Permits> {
        Arc::new(Permits {
            permits,
            waiters: permits.saturating_mul(WAITERS_PER_PERMIT),
            state: Mutex::default(),
            freed: Condvar::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A permit, waiting for one until `deadline` or until `cancel`
    /// stops; `None` then, or at once when the waiters are full.
    pub(crate) fn acquire(
        self: &Arc<Self>,
        deadline: Instant,
        cancel: Option<&CancelToken>,
    ) -> Option<Permit> {
        let mut s = self.lock();
        // Only with no one waiting: a freed permit goes to a waiter, not
        // to a newcomer that would win every race.
        if s.held < self.permits && s.waiting == 0 {
            s.held += 1;
            return Some(Permit { pool: self.clone() });
        }
        if s.waiting >= self.waiters {
            return None;
        }
        s.waiting += 1;
        let got = loop {
            let now = Instant::now();
            if now >= deadline || cancel.is_some_and(CancelToken::is_stopped) {
                break false;
            }
            s = self
                .freed
                .wait_timeout(s, (deadline - now).min(POLL))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            if s.held < self.permits {
                s.held += 1;
                break true;
            }
        };
        s.waiting -= 1;
        got.then(|| Permit { pool: self.clone() })
    }

    /// Permits held now (tests).
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.lock().held
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Polls `done` for at most 10 s.
    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn waiting(pool: &Permits) -> usize {
        pool.lock().waiting
    }

    #[test]
    fn the_size_is_half_the_cores_within_one_and_four() {
        let n = for_this_machine();
        assert!((1..=MAX_PERMITS).contains(&n), "{n}");
        let cores = std::thread::available_parallelism().map_or(1, |c| c.get());
        assert_eq!(n, (cores / 2).clamp(1, MAX_PERMITS));
        assert_eq!(shared().permits, n);
        assert_eq!(shared().waiters, n * WAITERS_PER_PERMIT);
    }

    #[test]
    fn no_more_than_the_permits_run_and_a_drop_gives_one_back() {
        let pool = Permits::new(2);
        let later = Instant::now() + Duration::from_secs(30);
        let a = pool.acquire(later, None).unwrap();
        let b = pool.acquire(later, None).unwrap();
        assert_eq!(pool.held(), 2);
        // A third waits until one is given back.
        let third = std::thread::spawn({
            let pool = pool.clone();
            move || pool.acquire(later, None).map(drop).is_some()
        });
        until("the third waits", || waiting(&pool) == 1);
        assert_eq!(pool.held(), 2);
        drop(a);
        assert!(third.join().unwrap(), "the freed permit went to the waiter");
        drop(b);
        assert_eq!((pool.held(), waiting(&pool)), (0, 0));
    }

    #[test]
    fn a_wait_ends_at_the_deadline_without_a_permit() {
        let pool = Permits::new(1);
        let _held = pool.acquire(Instant::now() + Duration::from_secs(30), None);
        let start = Instant::now();
        let soon = start + Duration::from_millis(100);
        assert!(pool.acquire(soon, None).is_none());
        assert!(Instant::now() >= soon, "it waited for its deadline");
        assert_eq!((pool.held(), waiting(&pool)), (1, 0));
        // A deadline already past gets nothing either.
        assert!(pool.acquire(start, None).is_none());
    }

    #[test]
    fn a_cancel_wakes_a_waiter() {
        let pool = Permits::new(1);
        let _held = pool.acquire(Instant::now() + Duration::from_secs(30), None);
        let token = CancelToken::new();
        let waiter = std::thread::spawn({
            let (pool, token) = (pool.clone(), token.clone());
            move || {
                let got = pool.acquire(Instant::now() + Duration::from_secs(60), Some(&token));
                got.is_some()
            }
        });
        until("it waits", || waiting(&pool) == 1);
        token.cancel();
        // Well before its 60 s deadline: `join` would hang otherwise.
        assert!(!waiter.join().unwrap());
        assert_eq!(waiting(&pool), 0);
    }

    #[test]
    fn past_the_waiter_cap_a_verify_stops_at_once() {
        let pool = Permits::new(1);
        let later = Instant::now() + Duration::from_secs(60);
        let _held = pool.acquire(later, None).unwrap();
        let token = CancelToken::new();
        let waiters: Vec<_> = (0..WAITERS_PER_PERMIT)
            .map(|_| {
                let (pool, token) = (pool.clone(), token.clone());
                std::thread::spawn(move || pool.acquire(later, Some(&token)).is_some())
            })
            .collect();
        until("the waiters are full", || {
            waiting(&pool) == WAITERS_PER_PERMIT
        });
        // One more doesn't wait for its deadline, 60 s away.
        let start = Instant::now();
        assert!(pool.acquire(later, None).is_none());
        assert!(start.elapsed() < Duration::from_secs(30));
        token.cancel();
        for w in waiters {
            assert!(!w.join().unwrap());
        }
        // With no permits at all, nothing waits.
        assert!(Permits::new(0).acquire(later, None).is_none());
    }

    #[test]
    fn a_panicking_holder_gives_its_permit_back() {
        let pool = Permits::new(1);
        let later = Instant::now() + Duration::from_secs(30);
        let r = std::thread::spawn({
            let pool = pool.clone();
            move || {
                let _p = pool.acquire(later, None).unwrap();
                panic!("verify failed");
            }
        })
        .join();
        assert!(r.is_err());
        assert_eq!(pool.held(), 0);
        assert!(pool.acquire(later, None).is_some());
    }
}
