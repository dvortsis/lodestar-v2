//! When a worker that lost its coordinator stops dialling, and when its
//! share of the per-remote limits goes to others (§19.5): the numbers of
//! both sides, kept together so that the second always comes after the
//! first.
//!
//! - **The worker** opens no connection and samples no DHT node once
//!   [`PAUSE_BEATS`] heartbeat intervals have passed since it sent the last
//!   heartbeat that was answered ([`Contact`]). The next answer resumes it.
//! - **Its session** ends after [`SILENT_BEATS`], on both sides.
//! - **The coordinator** keeps its share for it until [`hand_over`] after
//!   it last heard from it: by then the worker's last dial has ended.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

/// Heartbeat intervals after the last answered heartbeat was sent at which
/// a worker stops dialling.
pub const PAUSE_BEATS: u32 = 2;

/// Heartbeat intervals without a frame after which either side ends the
/// session.
pub const SILENT_BEATS: u32 = 3;

/// The longest a dial begun before the pause goes on: one fetch's whole
/// deadline (`lodestar_peer_wire::FetchOptions::timeout`), its second
/// connection to the same peer included. A DHT query's timeout is shorter.
pub const LONGEST_DIAL: Duration = Duration::from_secs(8);

/// How late a timer or a tick on either side may be.
pub const TICK: Duration = Duration::from_secs(1);

/// How long after the coordinator last heard from a worker its share may go
/// to others: 19 s with the default 5 s heartbeat.
pub const fn hand_over(heartbeat: Duration) -> Duration {
    let paused = heartbeat.saturating_mul(PAUSE_BEATS);
    paused.saturating_add(LONGEST_DIAL).saturating_add(TICK)
}

/// A moment, on a clock that stops while the machine sleeps (tokio's, on
/// Linux) and on one that doesn't.
#[derive(Debug, Clone, Copy)]
struct Moment {
    timer: Instant,
    awake_or_not: Duration,
}

impl Moment {
    fn now() -> Moment {
        Moment {
            timer: Instant::now(),
            awake_or_not: since_boot(),
        }
    }

    /// The longer of the two.
    fn elapsed(&self) -> Duration {
        let slept = since_boot().saturating_sub(self.awake_or_not);
        self.timer.elapsed().max(slept)
    }
}

/// Time since some fixed moment, a sleep of the machine's included: Linux's
/// `CLOCK_BOOTTIME`, and Windows' own monotonic clock. macOS has none that
/// `std` or this workspace's crates offer, so a sleep isn't counted there.
fn since_boot() -> Duration {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
        Duration::new(
            u64::try_from(t.tv_sec).unwrap_or(0),
            u32::try_from(t.tv_nsec).unwrap_or(0),
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        // From a day before the first call, so a moment shortly before it
        // has a place too.
        let first = START.get_or_init(std::time::Instant::now);
        Duration::from_secs(24 * 3600) + first.elapsed()
    }
}

/// A worker's contact with its coordinator on one session: when it sent the
/// last heartbeat that was answered. Clones share it.
#[derive(Debug, Clone)]
pub struct Contact(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    answered: Mutex<Moment>,
    /// [`PAUSE_BEATS`] intervals; `None` never cuts off (a session that
    /// doesn't heartbeat by itself, in tests).
    within: Option<Duration>,
    changed: Notify,
    /// How many heartbeats were answered.
    answers: AtomicU64,
    /// [`Contact::cut`].
    cut: AtomicBool,
}

/// What [`Contact::news`] told last.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Seen(Option<(bool, u64)>);

/// `work`, given up as `None` once `limit` has passed with a sleep of the
/// machine's counted. A timeout inside `work` stands still in that sleep, so
/// after it `work` could go on, and connect again, long past its deadline;
/// this looks first each time it runs.
pub async fn within_real_time<T>(limit: Duration, work: impl Future<Output = T>) -> Option<T> {
    let began = Moment::now();
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(move |cx| {
        if began.elapsed() > limit {
            return Poll::Ready(None);
        }
        work.as_mut().poll(cx).map(Some)
    })
    .await
}

/// When a heartbeat was sent, for [`Contact::answered`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sent(Moment);

impl Sent {
    pub(crate) fn now() -> Sent {
        Sent(Moment::now())
    }
}

impl Contact {
    /// Contact on a session begun by `sent`, answered by now, with this
    /// `heartbeat` interval.
    pub(crate) fn new(sent: Sent, heartbeat: Option<Duration>) -> Contact {
        Contact(Arc::new(Inner {
            answered: Mutex::new(sent.0),
            within: heartbeat.map(|h| h.saturating_mul(PAUSE_BEATS)),
            changed: Notify::new(),
            answers: AtomicU64::new(0),
            cut: AtomicBool::new(false),
        }))
    }

    /// The heartbeat `sent` then was answered. Answers come in order.
    pub(crate) fn answered(&self, sent: Sent) {
        *self.last() = sent.0;
        self.0.answers.fetch_add(1, Ordering::Release);
        self.0.changed.notify_waiters();
    }

    /// Resolves at the next answer after the last call's, or once
    /// [`live`](Self::live) is no longer what the last call saw; at once the
    /// first time. So whoever works out anew what follows after each call
    /// misses nothing: a cutoff shorter than [`TICK`] may never be seen
    /// itself, but the answer that ended it is.
    pub async fn news(&self, seen: &mut Seen) -> bool {
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let left = self.left();
            let now = Seen(Some((
                left.is_some(),
                self.0.answers.load(Ordering::Acquire),
            )));
            if now != *seen {
                *seen = now;
                return left.is_some();
            }
            let look = left.unwrap_or(TICK).min(TICK);
            let _ = tokio::time::timeout(look, changed).await;
        }
    }

    fn last(&self) -> std::sync::MutexGuard<'_, Moment> {
        (self.0.answered.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// How long this worker may still dial without another answer; `None`
    /// when it may not.
    fn left(&self) -> Option<Duration> {
        if self.0.cut.load(Ordering::Acquire) {
            return None;
        }
        let Some(within) = self.0.within else {
            return Some(Duration::MAX);
        };
        let elapsed = self.last().elapsed();
        within.checked_sub(elapsed).filter(|d| !d.is_zero())
    }

    /// As if no answer came for long enough (`off`), or one just did: for a
    /// test of what follows, on a session without automatic heartbeats.
    #[doc(hidden)]
    pub fn cut(&self, off: bool) {
        self.0.cut.store(off, Ordering::Release);
        self.0.changed.notify_waiters();
    }

    /// Whether this worker may dial now. Cheap: asked before each round of
    /// dials.
    pub fn live(&self) -> bool {
        self.left().is_some()
    }

    /// Resolves once [`live`](Self::live) is no longer `was`. After a sleep
    /// of the machine's, within [`TICK`].
    pub async fn changed_from(&self, was: bool) {
        let mut seen = Seen::default();
        while self.news(&mut seen).await == was {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEAT: Duration = Duration::from_secs(5);

    /// The numbers, together: one changed alone fails here or in the
    /// binary's `the_cutoffs_numbers_are_the_ones_in_use`.
    #[test]
    fn a_share_goes_to_others_only_after_the_last_dial() {
        const { assert!(PAUSE_BEATS < SILENT_BEATS) };
        assert_eq!(hand_over(BEAT), Duration::from_secs(19));
        for beat in [Duration::from_millis(100), BEAT, Duration::from_secs(60)] {
            assert!(hand_over(beat) >= beat * PAUSE_BEATS + LONGEST_DIAL + TICK);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn contact_ends_two_beats_after_the_last_answered_one_was_sent() {
        let contact = Contact::new(Sent::now(), Some(BEAT));
        assert!(contact.live());
        let began = Instant::now();
        contact.changed_from(true).await;
        assert!(!contact.live());
        assert_eq!(began.elapsed(), 2 * BEAT);
        // Again and again: an answer counts from when its heartbeat went.
        for _ in 0..5 {
            let sent = Sent::now();
            tokio::time::sleep(BEAT).await;
            let resumed = contact.changed_from(false);
            tokio::pin!(resumed);
            let early = tokio::time::timeout(BEAT / 2, resumed.as_mut()).await;
            assert!(early.is_err(), "nothing answered yet");
            contact.answered(sent);
            resumed.await;
            assert!(contact.live());
            let began = Instant::now();
            contact.changed_from(true).await;
            assert_eq!(began.elapsed(), BEAT / 2);
        }
        let never = Contact::new(Sent::now(), None);
        tokio::time::sleep(100 * BEAT).await;
        assert!(never.live());
    }

    /// A sleep of the machine's counts, though the timers' clock stood
    /// still.
    #[tokio::test(start_paused = true)]
    async fn a_machine_that_slept_isnt_in_contact() {
        let mut sent = Sent::now();
        sent.0.awake_or_not = sent.0.awake_or_not.saturating_sub(3 * BEAT);
        let contact = Contact::new(Sent::now(), Some(BEAT));
        contact.answered(sent);
        assert!(!contact.live());
        let began = Instant::now();
        contact.changed_from(true).await;
        assert_eq!(began.elapsed(), Duration::ZERO);
    }

    /// Each answer is news, and so is a cutoff, once each.
    #[tokio::test(start_paused = true)]
    async fn an_answer_is_news_though_nothing_was_cut() {
        let contact = Contact::new(Sent::now(), Some(BEAT));
        let mut seen = Seen::default();
        assert!(contact.news(&mut seen).await, "at once the first time");
        contact.answered(Sent::now());
        let began = Instant::now();
        assert!(contact.news(&mut seen).await);
        assert_eq!(began.elapsed(), Duration::ZERO);
        assert!(!contact.news(&mut seen).await);
        assert_eq!(began.elapsed(), 2 * BEAT);
        // One that ended a cutoff before anyone looked.
        contact.cut(true);
        contact.cut(false);
        contact.answered(Sent::now());
        assert!(contact.news(&mut seen).await);
    }

    /// Work whose time ran out while the machine slept isn't gone on with,
    /// not even once.
    #[test]
    fn work_past_its_real_time_never_runs_again() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let _in = rt.enter();
        let runs = std::cell::Cell::new(0);
        let work = std::future::poll_fn(|_| {
            runs.set(runs.get() + 1);
            Poll::<()>::Pending
        });
        let limit = Duration::from_secs(1);
        let mut work = std::pin::pin!(within_real_time(limit, work));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(work.as_mut().poll(&mut cx).is_pending());
        let (start, until) = (
            since_boot(),
            std::time::Instant::now() + Duration::from_secs(20),
        );
        while since_boot().saturating_sub(start) <= limit {
            assert!(std::time::Instant::now() < until, "it stands still");
            std::thread::yield_now();
        }
        assert_eq!(work.as_mut().poll(&mut cx), Poll::Ready(None));
        assert_eq!(runs.get(), 1);
    }

    /// The clock moves on, and costs little enough for a check before every
    /// round of dials.
    #[test]
    fn the_clock_that_counts_a_sleep_moves_on() {
        let start = since_boot();
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while since_boot() <= start {
            assert!(std::time::Instant::now() < until, "it stands still");
        }
    }

    /// What one check costs; run by hand (`--ignored --nocapture`).
    #[test]
    #[ignore = "a measurement"]
    fn cost_of_a_check() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let _in = rt.enter();
        let contact = Contact::new(Sent::now(), Some(BEAT));
        let n = 1_000_000u32;
        let began = std::time::Instant::now();
        for _ in 0..n {
            std::hint::black_box(contact.live());
        }
        println!("{} ns a check", (began.elapsed() / n).as_nanos());
    }
}
