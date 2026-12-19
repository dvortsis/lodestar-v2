//! Filter changes that come with time take the paths a change in
//! Settings takes (docs/decisions/2026-12-19-X-filter-clock-aside.md):
//! - **an override reaching its end** gates the core, as taking it out
//!   does;
//! - **one of your rules leaving shadow mode** puts aside what its query
//!   matches, as adding it does.
//!
//! A tick ([`FiltersApi::clock_tick`]) applies what fell due since the
//! time the store records ([`lodestar_store::FILTER_CLOCK_KEY`]), and
//! moves that time in the same transaction, so a restart applies what
//! fell due while the server was down, each once.

use lodestar_store::ShadowEnded;

use super::{FiltersApi, Searched, rule_plan};
use crate::error::{ApiResult, internal};

/// What one tick applied.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ClockTick {
    /// An override reached its end: the core is gated.
    pub override_ended: bool,
    /// Your rules that left shadow mode.
    pub shadow_ended: usize,
}

impl FiltersApi {
    /// Whether a tick can search for what it puts aside: there's no index,
    /// or it isn't catching up with the store.
    pub fn clock_ready(&self) -> bool {
        self.index.as_ref().is_none_or(|h| !h.index().resyncing())
    }

    /// Applies the filter changes that came with time up to `now`. A tick
    /// with nothing due reads two small tables and writes nothing.
    ///
    /// Each rule leaving shadow mode is searched for before the store
    /// lock, as a change in Settings is ([`FiltersApi::run_plan`]); one
    /// the search can't vouch for is judged by the re-judge of every
    /// stored torrent.
    pub fn clock_tick(&self, now: i64) -> ApiResult<ClockTick> {
        let due = self.store().clock_due(now).map_err(internal)?;
        if due.idle() {
            return Ok(ClockTick::default());
        }
        let searched: Vec<Option<Searched>> = due
            .shadow_ended
            .iter()
            .map(|r| rule_plan(r, now).map(|p| self.run_plan(&p, now)))
            .collect();
        let ended: Vec<ShadowEnded<'_>> = due
            .shadow_ended
            .iter()
            .zip(&searched)
            .map(|(rule, s)| ShadowEnded {
                rule,
                aside: s.as_ref().and_then(Searched::aside),
            })
            .collect();
        let mut store = self.store();
        store
            .settle_clock(now, due.override_ended, &ended)
            .map_err(internal)?;
        if due.override_ended || !ended.is_empty() {
            // The core re-judge waits for an engine that has caught up
            // with the store's core epoch.
            self.reload(&store)?;
        }
        Ok(ClockTick {
            override_ended: due.override_ended,
            shadow_ended: ended.len(),
        })
    }
}
