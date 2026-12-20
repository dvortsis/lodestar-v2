//! The tick that applies filter changes that come with time
//! ([`lodestar_api::filters::FiltersApi::clock_tick`]): once at start,
//! then every [`EVERY`]. The time it has applied up to is kept in the
//! store, so a restart applies what fell due while the server was down.

use std::sync::Arc;
use std::time::Duration;

use lodestar_api::filters::{ClockTick, DatesRetry, FiltersApi};
use lodestar_log::{Count, Error, log_event};
use tokio::sync::watch;

use crate::logging::events;

/// How often the tick runs.
pub const EVERY: Duration = Duration::from_secs(60);

/// Runs the tick on `filters` until `stop` turns true (or its sender
/// goes). A tick under way finishes first: the shutdown awaits this task
/// before the store closes.
pub async fn run(filters: Arc<FiltersApi>, stop: watch::Receiver<bool>) {
    run_with(stop, EVERY, move || {
        let f = filters.clone();
        async move {
            tokio::task::spawn_blocking(move || f.clock_tick(crate::unix_now()))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
                .and_then(|r| r.map_err(|e| Box::new(e) as _))
        }
    })
    .await;
}

/// [`run`] with the tick as `tick`: the first at once, then every
/// `period`, each logged.
async fn run_with<F, Fut>(mut stop: watch::Receiver<bool>, period: Duration, mut tick: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<ClockTick, Box<dyn std::error::Error + Send + Sync>>>,
{
    let mut every = tokio::time::interval(period);
    let mut waiting = Waiting::default();
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            () = stopped(&mut stop) => return,
            _ = every.tick() => {}
        }
        match tick().await {
            Ok(t) => {
                if let Some(reason) = waiting.note(t.dates_retry) {
                    log_event!(
                        events::FILTERS_CLOCK_DATES_WAITING,
                        reason = reason.map_or("none", DatesRetry::as_str)
                    );
                }
                if let Some(from) = t.behind_from {
                    let seconds = (from - crate::unix_now()).max(0) as u64;
                    log_event!(events::FILTERS_CLOCK_BEHIND, seconds = Count(seconds));
                }
            }
            Err(e) => log_event!(events::FILTERS_CLOCK_FAILED, error = Error::new(&*e)),
        }
    }
}

/// Why relative dates couldn't be searched for, as last logged: a reason
/// is logged when it changes, and its end once two ticks in a row searched,
/// so a reason that comes and goes doesn't log every minute.
#[derive(Debug, Default)]
struct Waiting {
    logged: Option<DatesRetry>,
    /// Ticks in a row that searched since `logged` was.
    calm: u8,
}

impl Waiting {
    /// Notes a tick's reason (`None`: it searched); what to log, if
    /// anything (`Some(None)`: the search works again).
    fn note(&mut self, reason: Option<DatesRetry>) -> Option<Option<DatesRetry>> {
        match reason {
            Some(r) => {
                self.calm = 0;
                (self.logged != Some(r)).then(|| {
                    self.logged = Some(r);
                    Some(r)
                })
            }
            None if self.logged.is_none() => None,
            None => {
                self.calm += 1;
                (self.calm >= 2).then(|| {
                    self.logged = None;
                    self.calm = 0;
                    None
                })
            }
        }
    }
}

/// Resolves once `stop` is true or its sender is gone.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    while !*stop.borrow_and_update() {
        if stop.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use super::*;

    /// A short period, so the cadence shows within the deadline.
    const PERIOD: Duration = Duration::from_millis(20);
    /// How long a test waits for a condition.
    const DEADLINE: Duration = Duration::from_secs(10);

    /// Waits until `count` reaches `n`, up to [`DEADLINE`].
    async fn reaches(count: &AtomicUsize, n: usize) {
        let start = Instant::now();
        while count.load(Ordering::SeqCst) < n {
            assert!(start.elapsed() < DEADLINE, "never reached {n}");
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// The first tick runs at once, then one each period, and a stop ends
    /// the loop.
    #[tokio::test]
    async fn ticks_at_start_then_every_period_until_stopped() {
        let (tx, rx) = watch::channel(false);
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let started = Instant::now();
        let task = tokio::spawn(run_with(rx, Duration::from_secs(3600), move || {
            c.fetch_add(1, Ordering::SeqCst);
            async { Ok(ClockTick::default()) }
        }));
        reaches(&count, 1).await;
        assert!(started.elapsed() < DEADLINE, "the first at once");
        tx.send(true).unwrap();
        task.await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1, "the next waits a period");

        let (tx, rx) = watch::channel(false);
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let task = tokio::spawn(run_with(rx, PERIOD, move || {
            c.fetch_add(1, Ordering::SeqCst);
            async { Ok(ClockTick::default()) }
        }));
        reaches(&count, 3).await;
        tx.send(true).unwrap();
        task.await.unwrap();
    }

    /// A failed tick doesn't end the loop: the next one runs.
    #[tokio::test]
    async fn a_failed_tick_is_followed_by_the_next() {
        let (tx, rx) = watch::channel(false);
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let task = tokio::spawn(run_with(rx, PERIOD, move || {
            let n = c.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    Err("first".into())
                } else {
                    Ok(ClockTick::default())
                }
            }
        }));
        reaches(&count, 2).await;
        drop(tx);
        task.await.unwrap();
    }

    /// A reason is logged when it changes, and its end after two ticks in
    /// a row searched: a reason that comes and goes logs once.
    #[test]
    fn the_waiting_reason_is_logged_when_it_changes() {
        let notes = |ticks: &[Option<DatesRetry>]| {
            let mut w = Waiting::default();
            ticks.iter().filter_map(|r| w.note(*r)).collect::<Vec<_>>()
        };
        let lag = Some(DatesRetry::Lag);
        assert_eq!(notes(&[lag, lag, None, None]), [lag, None]);
        assert_eq!(notes(&[lag, None, lag, None, lag]), [lag], "flapping");
        assert_eq!(notes(&[None, None]), [], "calm from the start");
        assert_eq!(
            notes(&[lag, Some(DatesRetry::NoIndex)]),
            [lag, Some(DatesRetry::NoIndex)]
        );
    }
}
