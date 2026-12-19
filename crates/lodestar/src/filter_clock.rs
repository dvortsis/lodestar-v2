//! The tick that applies filter changes that come with time
//! ([`lodestar_api::filters::FiltersApi::clock_tick`]): once at start,
//! as soon as the search index can be searched, then every [`EVERY`].
//! The time it has applied up to is kept in the store, so a restart
//! applies what fell due while the server was down.

use std::sync::Arc;
use std::time::Duration;

use lodestar_api::filters::FiltersApi;
use lodestar_log::{Error, log_event};

use crate::logging::events;

/// How often the tick runs.
pub const EVERY: Duration = Duration::from_secs(60);
/// How often the first tick looks for an index it can search.
const READY_EVERY: Duration = Duration::from_secs(1);

/// Runs the tick until `filters` shuts down.
pub async fn run(filters: Arc<FiltersApi>) {
    let mut first = true;
    loop {
        if filters.shutdown.is_stopped() {
            return;
        }
        if filters.clock_ready() {
            let f = filters.clone();
            let r = tokio::task::spawn_blocking(move || f.clock_tick(crate::unix_now())).await;
            match r {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => log_event!(events::FILTERS_CLOCK_FAILED, error = Error::new(&e)),
                // A panic in the tick: the next one tries again.
                Err(e) => log_event!(events::FILTERS_CLOCK_FAILED, error = Error::new(&e)),
            }
            first = false;
        }
        tokio::time::sleep(if first { READY_EVERY } else { EVERY }).await;
    }
}
