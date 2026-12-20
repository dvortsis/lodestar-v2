//! Filter changes that come with time take the paths a change in
//! Settings takes (docs/decisions/2026-12-19-X-filter-clock-aside.md):
//! - **an override reaching its end** gates the core, as taking it out
//!   does;
//! - **one of your rules leaving shadow mode** puts aside what its query
//!   matches, as adding it does;
//! - **a relative date in a query** (`discovered:<7d`) puts aside the
//!   stored torrents whose discovery time crossed it, where that can hold
//!   them more ([`lodestar_filter::clock_terms`];
//!   docs/decisions/2026-12-20-X-filter-clock-aside-b.md).
//!
//! A tick ([`FiltersApi::clock_tick`]) applies what fell due since the
//! time the store records ([`lodestar_store::FILTER_CLOCK_KEY`]), and
//! moves that time in the same transaction, so a restart applies what
//! fell due while the server was down, each once.

use lodestar_filter::clock_terms::{Role, tightening_ages};
use lodestar_filter::load::{KIND_QUERY, rule_query};
use lodestar_filter::packs::overrides::Decoded;
use lodestar_search::Node;
use lodestar_search::query::{DateField, When};
use lodestar_store::{ClockDates, DatesDone, RuleSet, ShadowEnded};

use super::{FiltersApi, Searched, puts_aside, rule_plan};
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
    /// What the tick did for relative dates.
    pub dates: DatesDone,
    /// Why no search for them could be made: the next tick covers the
    /// same window, and a re-judge of every stored torrent runs meanwhile.
    pub dates_retry: Option<DatesRetry>,
}

/// Why a tick couldn't search for the torrents that crossed a relative
/// date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatesRetry {
    /// Search is off: there's no index.
    NoIndex,
    /// The index is catching up with the store.
    Resync,
    /// A read failed.
    Read,
}

/// The ages whose crossing can make an entry of the filter, as stored,
/// hold more ([`tightening_ages`]), and whether one is an override's:
/// your rules that hide or hold back and act at `now` (their queries, and
/// their `unless` releasing), query exceptions, *Always allow*, overrides
/// in force at `now` (their queries and scopes), and classification rules
/// (Is adult holding, Not adult releasing). A query that won't read is
/// left out: the filter holds every torrent with it.
pub(super) fn clock_ages(
    set: &RuleSet,
    class: &[(i64, String, bool)],
    now: i64,
) -> (Vec<i64>, bool) {
    let mut ages = Vec::new();
    let mut add = |text: &str, role: Role| {
        let n = rule_query(text)
            .map(|n| tightening_ages(&n, role))
            .unwrap_or_default();
        let any = !n.is_empty();
        ages.extend(n);
        any
    };
    for r in &set.rules {
        if puts_aside(r.action, r.enabled, r.shadow_until, now) {
            add(&r.query, Role::Holds);
            if let Some(u) = &r.unless_query {
                add(u, Role::Releases);
            }
        }
    }
    for e in set.exceptions.iter().filter(|e| e.kind == KIND_QUERY) {
        add(&String::from_utf8_lossy(&e.value), Role::Releases);
    }
    for (_, q) in &set.allow {
        add(q, Role::Releases);
    }
    // A pack rule's override reads `unless` as one of your rules does.
    for (_, value) in &set.pack_overrides {
        if let Some(Some((text, _))) = Decoded::read(value).unless {
            add(&text, Role::Releases);
        }
    }
    let mut via_override = false;
    for o in &set.overrides {
        let in_force =
            o.expires_at.is_none_or(|t| t > now) && o.shadow_until.is_none_or(|t| t <= now);
        if !in_force {
            continue;
        }
        // An Override entry releases what it matches. A Neutralize entry
        // takes a word away, which can make a rule hold more as well as
        // less: both ways count.
        let roles: &[Role] = if o.strength == 0 {
            &[Role::Releases]
        } else {
            &[Role::Releases, Role::Holds]
        };
        let mut texts: Vec<String> = Vec::new();
        if o.kind == KIND_QUERY {
            texts.push(String::from_utf8_lossy(&o.value).into_owned());
        }
        texts.extend(o.scope.clone());
        for text in &texts {
            for role in roles {
                via_override |= add(text, *role);
            }
        }
    }
    for (_, q, adult) in class {
        add(q, if *adult { Role::Holds } else { Role::Releases });
    }
    ages.sort_unstable();
    ages.dedup();
    (ages, via_override)
}

/// The torrents whose discovery time crossed one of `ages` in the window
/// after `after` up to `now`: discovered from `after − s` to `now − s`,
/// both included, which covers a crossing on either side of a bound.
pub(super) fn crossed(ages: &[i64], after: i64, now: i64) -> Node {
    Node::Or {
        of: ages
            .iter()
            .map(|s| Node::Date {
                field: DateField::Discovered,
                from: Some(When::At(after.saturating_sub(*s))),
                to: Some(When::At(now.saturating_sub(*s))),
            })
            .collect(),
    }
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
        let (due, ages, via_override) = {
            let store = self.store();
            let due = store.clock_due(now).map_err(internal)?;
            let set = store.rule_set().map_err(internal)?;
            let class = store.class_rules().map_err(internal)?;
            let (ages, via_override) = clock_ages(&set, &class, now);
            (due, ages, via_override)
        };
        // The dates' window: after the time they're applied up to (none
        // when it's after `now`).
        let dates_after = due.dates_through.or(due.through).map(|t| t.min(now));
        let crossing = !ages.is_empty() && dates_after.is_some_and(|a| a < now);
        if due.idle() && due.dates_applied && !crossing {
            return Ok(ClockTick::default());
        }
        let found = match dates_after {
            Some(after) if due.dates_applied && crossing => {
                Some(self.search_crossed(&crossed(&ages, after, now), now))
            }
            _ => None,
        };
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
        let dates = if !due.dates_applied {
            ClockDates::First {
                rejudge: !ages.is_empty(),
            }
        } else {
            match &found {
                None => ClockDates::None,
                Some(Ok(Some((ids, after)))) => ClockDates::Aside {
                    ids,
                    after: *after,
                    gate: via_override,
                },
                Some(Ok(None)) => ClockDates::Fresh { gate: via_override },
                Some(Err(_)) => ClockDates::Retry { gate: via_override },
            }
        };
        let (applied, done) = self
            .store()
            .settle_clock_dates(now, due.override_ended, &ended, dates)
            .map_err(internal)?;
        // The core re-judge waits for an engine that has caught up with
        // the store's core epoch.
        self.catch_up_engine()?;
        Ok(ClockTick {
            override_ended: due.override_ended,
            shadow_ended: applied,
            behind_from: due.through.filter(|_| due.behind),
            dates: done,
            dates_retry: match found {
                Some(Err(why)) => Some(why),
                _ => None,
            },
        })
    }

    /// The stored torrents whose discovery time `node` (a relative date's
    /// bands) matches, and the id they're read up to: the index's matches,
    /// and those stored past its watermark, read from the store. A
    /// correction or a re-index doesn't change a discovery time, so
    /// neither is read again. `Ok(None)` past [`lodestar_store::MAX_ASIDE`];
    /// `Err` when no search can be made. One search at a time, as a
    /// change's.
    fn search_crossed(&self, node: &Node, now: i64) -> Result<Option<(Vec<i64>, i64)>, DatesRetry> {
        let cap = lodestar_store::MAX_ASIDE;
        let _searching = self
            .jobs
            .searching
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(index) = self.index.as_ref().map(|h| h.index()) else {
            return Err(DatesRetry::NoIndex);
        };
        if index.resyncing() {
            return Err(DatesRetry::Resync);
        }
        let watermark = index.watermark().map_err(|_| DatesRetry::Read)?;
        index.refresh().map_err(|_| DatesRetry::Read)?;
        if index.resyncing() {
            return Err(DatesRetry::Resync);
        }
        let compiled = index
            .query_cancelled(node, now, 0, &self.shutdown)
            .map_err(|_| DatesRetry::Read)?;
        let (hits, truncated) = index
            .matching_ids(&compiled, cap)
            .map_err(|_| DatesRetry::Read)?;
        if truncated {
            return Ok(None);
        }
        let mut ids: Vec<i64> = hits.into_iter().map(|id| id as i64).collect();
        let (through, past) = {
            let store = self.store();
            let through = store.max_id().map_err(|_| DatesRetry::Read)?;
            let past: Vec<i64> = store
                .ids_after(watermark, cap.saturating_sub(ids.len()).saturating_add(1))
                .map_err(|_| DatesRetry::Read)?
                .into_iter()
                .filter(|id| *id <= through && ids.binary_search(id).is_err())
                .collect();
            (through, past)
        };
        if ids.len() + past.len() > cap {
            return Ok(None);
        }
        let engine = self.engine.current();
        let matched = self
            .pre_scan(&engine, std::slice::from_ref(node), &past, now)
            .ok_or(DatesRetry::Read)?;
        ids.extend(matched);
        ids.sort_unstable();
        ids.dedup();
        Ok(Some((ids, through)))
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

    /// Which entries' relative dates can hold more, and which come from an
    /// override in force.
    #[test]
    fn each_entry_counts_its_relative_dates_by_role() {
        use lodestar_store::{ExceptionRow, OverrideRow, RuleSet};
        const D: i64 = 86_400;
        let rule = |id, q: &str, action, shadow_until, unless: Option<&str>| RuleRow {
            id,
            query: q.into(),
            action,
            enabled: true,
            shadow_until,
            unless_query: unless.map(Into::into),
        };
        let hide = lodestar_filter::Action::Hide.code();
        let flag = lodestar_filter::Action::Flag.code();
        let over = |value: &str, scope: Option<&str>, expires_at| OverrideRow {
            id: 1,
            kind: lodestar_filter::load::KIND_QUERY,
            value: value.as_bytes().to_vec(),
            strength: 0,
            scope: scope.map(Into::into),
            created_at: 0,
            expires_at,
            shadow_until: None,
            hits: 0,
        };
        let set = RuleSet {
            rules: vec![
                rule(1, "discovered:>1d", hide, None, Some("discovered:<2d")),
                rule(2, "discovered:>3d", flag, None, None),
                rule(3, "discovered:>4d", hide, Some(1_000), None),
                rule(4, "discovered:<5d", hide, None, None),
            ],
            exceptions: vec![ExceptionRow {
                id: 1,
                rule: "U-1".into(),
                kind: lodestar_filter::load::KIND_QUERY,
                value: b"discovered:<6d".to_vec(),
            }],
            allow: vec![(1, "discovered:<7d".into())],
            overrides: vec![
                over("movie", Some("discovered:<8d"), None),
                over("discovered:<9d", None, Some(50)),
                OverrideRow {
                    strength: 1,
                    ..over("sample", Some("discovered:>14d"), None)
                },
            ],
            pack_overrides: vec![(
                "MW-1".into(),
                Ok(lodestar_filter::packs::overrides::PackOverride {
                    base: 1,
                    action: lodestar_filter::Action::Hide,
                    unless: Some("discovered:<13d".into()),
                }
                .encode()),
            )],
            ..RuleSet::default()
        };
        let class = vec![
            (1, "discovered:>10d".to_owned(), true),
            (2, "discovered:<11d".to_owned(), false),
            (3, "discovered:<12d".to_owned(), true),
        ];
        let (ages, via_override) = clock_ages(&set, &class, 100);
        let days: Vec<i64> = ages.iter().map(|a| a / D).collect();
        // Not a rule that flags (3), one in shadow mode (4), a release
        // crossing (5, 12), nor an override past its end (9); a pack
        // override's `unless` (13), and a Neutralize scope both ways (14).
        assert_eq!(days, [1, 2, 6, 7, 8, 10, 11, 13, 14]);
        assert!(via_override);
        let (_, via_override) = clock_ages(
            &RuleSet {
                overrides: vec![over("movie", Some("discovered:<8d"), Some(50))],
                ..RuleSet::default()
            },
            &[],
            100,
        );
        assert!(!via_override, "an override past its end releases nothing");
    }

    /// The band runs from the window's start to its end, each `s` back.
    #[test]
    fn the_band_covers_the_window_each_age_back() {
        let Node::Or { of } = crossed(&[10], 100, 160) else {
            panic!("an Or")
        };
        assert_eq!(
            of,
            [Node::Date {
                field: DateField::Discovered,
                from: Some(When::At(90)),
                to: Some(When::At(150)),
            }]
        );
    }
}
