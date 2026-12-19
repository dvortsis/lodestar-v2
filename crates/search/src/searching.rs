//! How many searches are running their segment work now, so a rebuild
//! can leave the cores to them (X-rebuild-scale-cpu).
//!
//! Every search spends its CPU in a handful of segment-parallel passes on
//! tantivy's search executor ([`crate::count`], [`crate::sorted`], the
//! lease's field tops and the file index's piece and health passes). Each
//! holds a [`Running`] guard on [`SEARCHES`] while it runs. The rebuild's
//! feeder calls [`Gauge::yield_to_searches`] before each step: while a
//! search runs it waits, up to [`YIELD_AT_MOST`], for them to finish.
//!
//! One gauge per process: a process serves one search index at a time,
//! and the rebuild yields to searches on the index serving, whichever
//! version that is.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The longest a rebuild step waits for searches to finish (the runner's
/// call, X-rebuild-scale-cpu): a search holding the cores that long is a
/// slow one, and the rebuild still moves under continuous search load.
pub const YIELD_AT_MOST: Duration = Duration::from_millis(50);

/// The process's searches.
pub static SEARCHES: Gauge = Gauge::new();

/// Searches running, and a wake for when none are.
#[derive(Debug)]
pub struct Gauge {
    running: AtomicUsize,
    idle: (Mutex<()>, Condvar),
    /// Tests: waiters about to park, set under `idle.0`.
    #[cfg(test)]
    waiting: AtomicUsize,
}

/// Held while a search runs a segment pass.
#[must_use = "a search counts as running only while its guard is held"]
#[derive(Debug)]
pub struct Running<'a>(&'a Gauge);

impl Gauge {
    pub const fn new() -> Gauge {
        Gauge {
            running: AtomicUsize::new(0),
            idle: (Mutex::new(()), Condvar::new()),
            #[cfg(test)]
            waiting: AtomicUsize::new(0),
        }
    }

    /// Counts a search as running until the guard drops.
    pub fn start(&self) -> Running<'_> {
        self.running.fetch_add(1, Ordering::SeqCst);
        Running(self)
    }

    /// Searches running now.
    pub fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    /// Waits while any search runs, for at most `at_most`. It returns how
    /// long it waited: zero when nothing was searching.
    pub fn yield_to_searches(&self, at_most: Duration) -> Duration {
        if self.running() == 0 {
            return Duration::ZERO;
        }
        let start = Instant::now();
        let g = self.idle.0.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        self.waiting.fetch_add(1, Ordering::SeqCst);
        drop(
            self.idle
                .1
                .wait_timeout_while(g, at_most, |()| self.running() > 0)
                .unwrap_or_else(PoisonError::into_inner),
        );
        start.elapsed()
    }
}

impl Default for Gauge {
    fn default() -> Gauge {
        Gauge::new()
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let g = self.0;
        if g.running.fetch_sub(1, Ordering::SeqCst) == 1 {
            // Taken so a waiter can't miss the wake between its check and
            // its wait.
            let _l = g.idle.0.lock().unwrap_or_else(PoisonError::into_inner);
            g.idle.1.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_searching_means_no_wait() {
        let g = Gauge::new();
        assert_eq!(g.yield_to_searches(Duration::from_secs(30)), Duration::ZERO);
    }

    #[test]
    fn a_running_search_holds_the_waiter_until_the_limit() {
        let g = Gauge::new();
        let r = g.start();
        assert_eq!(g.running(), 1);
        let waited = g.yield_to_searches(Duration::from_millis(40));
        assert!(waited >= Duration::from_millis(40), "{waited:?}");
        drop(r);
        assert_eq!(g.running(), 0);
    }

    #[test]
    fn the_waiter_wakes_when_the_last_search_ends() {
        let g = Gauge::new();
        let (a, b) = (g.start(), g.start());
        std::thread::scope(|s| {
            let waiter = s.spawn(|| g.yield_to_searches(Duration::from_secs(60)));
            // The waiter marks itself under the lock just before it parks,
            // and parking releases the lock: once the mark is seen, taking
            // the lock means it's parked.
            let start = Instant::now();
            while g.waiting.load(Ordering::SeqCst) == 0 {
                assert!(start.elapsed() < Duration::from_secs(10), "it never waited");
                std::thread::yield_now();
            }
            drop(g.idle.0.lock().unwrap());
            drop(a);
            drop(b);
            // Without the wake it waits the full 60 s.
            let waited = waiter.join().unwrap();
            assert!(waited < Duration::from_secs(30), "{waited:?}");
        });
    }
}
