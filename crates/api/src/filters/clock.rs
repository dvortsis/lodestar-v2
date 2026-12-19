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
    /// Your rules that left shadow mode and were applied.
    pub shadow_ended: usize,
    /// The time the store recorded, when the system clock was behind it:
    /// the tick moved it back to the tick's time.
    pub behind_from: Option<i64>,
}

impl FiltersApi {
    /// Applies the filter changes that came with time up to `now`. A tick
    /// with nothing due reads two small tables and writes nothing.
    ///
    /// Each rule leaving shadow mode is searched for before the store
    /// lock, as a change in Settings is ([`FiltersApi::run_plan`]); one
    /// the search can't vouch for (an index catching up with the store
    /// among them) is judged by the re-judge of every stored torrent.
    ///
    /// First, an engine behind the store's core epoch (a reload that
    /// failed after an earlier tick's write) is reloaded: the core
    /// re-judge waits for it.
    pub fn clock_tick(&self, now: i64) -> ApiResult<ClockTick> {
        self.catch_up_engine()?;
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
        #[cfg(test)]
        if let Some(hook) = tests::READ.with(std::cell::Cell::take) {
            hook(self);
        }
        let mut store = self.store();
        let applied = store
            .settle_clock(now, due.override_ended, &ended)
            .map_err(internal)?;
        if due.override_ended || applied > 0 {
            // The core re-judge waits for an engine that has caught up
            // with the store's core epoch.
            self.reload(&store)?;
        }
        Ok(ClockTick {
            override_ended: due.override_ended,
            shadow_ended: applied,
            behind_from: due.through.filter(|_| due.behind),
        })
    }

    /// Reloads the engine when it's behind the store's core epoch.
    fn catch_up_engine(&self) -> ApiResult<()> {
        let store = self.store();
        let epoch = store
            .setting_i64(lodestar_store::CORE_EPOCH_KEY)
            .map_err(internal)?
            .unwrap_or(0);
        if epoch > self.engine.current().core_epoch {
            self.reload(&store)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    use lodestar_store::{RuleRow, Store, StoreConfig};

    use super::*;

    thread_local! {
        /// Runs in [`FiltersApi::clock_tick`] once what's due is read and
        /// searched for, before the store lock.
        pub(super) static READ: std::cell::Cell<Option<fn(&FiltersApi)>> =
            const { std::cell::Cell::new(None) };
    }

    fn api() -> (FiltersApi, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let api = FiltersApi {
            store: Arc::new(Mutex::new(store)),
            engine: Arc::new(lodestar_pipeline::default_filter()),
            held: Default::default(),
            sealer: None,
            ips: Default::default(),
            index: Some(lodestar_search::SearchIndex::in_memory().unwrap().into()),
            reenrich: Arc::new(AtomicBool::new(false)),
            jobs: Default::default(),
            quarantine_secs: 0,
            shutdown: Default::default(),
            adult_sources: 0,
        };
        (api, dir)
    }

    fn epoch(api: &FiltersApi) -> i64 {
        api.store()
            .setting_i64(lodestar_store::CORE_EPOCH_KEY)
            .unwrap()
            .unwrap_or(0)
    }

    /// A rule changed between the tick's read and its write is left to
    /// that change: the tick applies none.
    #[test]
    fn a_rule_changed_during_a_tick_is_left_to_its_change() {
        let (api, _dir) = api();
        api.store().add_rule("garden", 2, Some(100), None).unwrap();
        api.store().settle_clock(50, false, &[]).unwrap();
        fn change(api: &FiltersApi) {
            let mut store = api.store();
            let mut r: RuleRow = store.rule_set().unwrap().rules.remove(0);
            r.query = "lake".into();
            assert!(store.update_rule(&r).unwrap());
        }
        READ.with(|h| h.set(Some(change)));
        let before = epoch(&api);
        assert_eq!(api.clock_tick(100).unwrap().shadow_ended, 0);
        assert_eq!(epoch(&api), before + 1, "the change's own, not the tick's");
    }

    /// An engine left behind the store's core epoch (a reload that failed
    /// after a write) is reloaded by the next tick, idle or not.
    #[test]
    fn a_tick_reloads_an_engine_behind_the_store() {
        let (api, _dir) = api();
        api.clock_tick(10).unwrap();
        api.store().settle_clock(10, true, &[]).unwrap();
        assert!(epoch(&api) > api.engine.current().core_epoch);
        assert_eq!(api.clock_tick(10).unwrap(), ClockTick::default());
        assert_eq!(api.engine.current().core_epoch, epoch(&api));
    }
}
