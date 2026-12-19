//! The tick that applies filter changes that come with time
//! ([`lodestar_api::filters::FiltersApi::clock_tick`]): once at start,
//! then every [`EVERY`]. The time it has applied up to is kept in the
//! store, so a restart applies what fell due while the server was down.

use std::sync::Arc;
use std::time::Duration;

use lodestar_api::filters::{ClockTick, FiltersApi};
use lodestar_log::{Count, Error, log_event};
use tokio::sync::watch;

use crate::logging::events;

/// How often the tick runs.
pub const EVERY: Duration = Duration::from_secs(60);

/// Runs the tick on `filters` until `stop` turns true (or its sender
/// goes). A tick under way finishes first: the shutdown awaits this task
/// before the store closes.
pub async fn run(filters: Arc<FiltersApi>, stop: watch::Receiver<bool>) {
    run_with(stop, move || {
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
/// [`EVERY`], each logged.
async fn run_with<F, Fut>(mut stop: watch::Receiver<bool>, mut tick: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<ClockTick, Box<dyn std::error::Error + Send + Sync>>>,
{
    let mut every = tokio::time::interval(EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            () = stopped(&mut stop) => return,
            _ = every.tick() => {}
        }
        match tick().await {
            Ok(t) => {
                if let Some(from) = t.behind_from {
                    let seconds = (from - crate::unix_now()).max(0) as u64;
                    log_event!(events::FILTERS_CLOCK_BEHIND, seconds = Count(seconds));
                }
            }
            Err(e) => log_event!(events::FILTERS_CLOCK_FAILED, error = Error::new(&*e)),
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

    use super::*;

    /// The first tick runs at once, the next after [`EVERY`], and a stop
    /// ends the loop.
    #[tokio::test(start_paused = true)]
    async fn ticks_at_start_then_every_minute_until_stopped() {
        let (tx, rx) = watch::channel(false);
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let task = tokio::spawn(run_with(rx, move || {
            c.fetch_add(1, Ordering::SeqCst);
            async { Ok(ClockTick::default()) }
        }));
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(count.load(Ordering::SeqCst), 1, "at start");
        tokio::time::sleep(EVERY - Duration::from_millis(2)).await;
        assert_eq!(count.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(2)).await;
        assert_eq!(count.load(Ordering::SeqCst), 2, "a minute later");
        tx.send(true).unwrap();
        task.await.unwrap();
        tokio::time::sleep(EVERY * 3).await;
        assert_eq!(count.load(Ordering::SeqCst), 2, "none after the stop");
    }

    /// A failed tick doesn't end the loop: the next one runs.
    #[tokio::test(start_paused = true)]
    async fn a_failed_tick_is_followed_by_the_next() {
        let (tx, rx) = watch::channel(false);
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let task = tokio::spawn(run_with(rx, move || {
            let n = c.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    Err("first".into())
                } else {
                    Ok(ClockTick::default())
                }
            }
        }));
        tokio::time::sleep(EVERY + Duration::from_millis(1)).await;
        assert_eq!(count.load(Ordering::SeqCst), 2);
        drop(tx);
        task.await.unwrap();
    }
}
