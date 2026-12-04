//! Workers' standing (architecture §19.4, §19.7; workers plan WK-13, Q7):
//! which remote workers are quarantined or purged, so the intake refuses
//! what they send and the cluster server gives them no work.
//!
//! - **One `settings` row per worker** with a standing,
//!   `workers.standing.<id>` (JSON, version 1): when it was quarantined
//!   and why, and when it was last purged. It's kept outside
//!   `workers.prefs.` (a purge or revoke deletes that row, and the
//!   standing must outlive it) and outside `cluster.` (any row there
//!   counts as "the cluster PKI exists").
//! - **Seeded once per process,** before the first cluster server serves
//!   ([`Standing::seed`]), and changed only row first, memory second, so
//!   what's in force is never laxer than what's saved. A later server
//!   (workers turned off and on) keeps what's in memory.
//! - **Fails closed:** a row that doesn't read back (another version,
//!   damaged, not text) counts as quarantined, and is logged
//!   (`workers.standing_skipped`). The row itself is left alone until an
//!   admin releases the worker.
//! - **What the intake asks** ([`lodestar_pipeline::remote::Standing`]):
//!   `refuses_late` is true while a worker is quarantined, and for good
//!   once it has been purged; `last_purge` is the coordinator's own clock
//!   when its last purge started. Nothing here is a time the worker sent.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{PoisonError, RwLock};

use lodestar_cluster::WorkerId;
use lodestar_store::{Store, StoreConfig};
use serde::{Deserialize, Serialize};

use crate::logging::events;

/// Each worker's standing: `workers.standing.<id>`.
pub const STANDING_PREFIX: &str = "workers.standing.";

fn standing_key(worker: WorkerId) -> String {
    format!("{STANDING_PREFIX}{}", worker.0)
}

/// Why a worker is quarantined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The admin quarantined it (`POST /workers/{id}/quarantine`).
    Admin,
    /// A re-verification found one of its results different from the info
    /// dict the coordinator fetched itself (WK-13b,
    /// `lodestar_pipeline::reverify`).
    ReverifyFailed,
}

/// One row, as saved (JSON, version 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    v: u8,
    /// Unix seconds, by the coordinator's clock.
    quarantined_at: Option<i64>,
    reason: Option<Reason>,
    /// Unix seconds, by the coordinator's clock, when the last purge
    /// started.
    purged_at: Option<i64>,
}

impl Row {
    fn of(r: Record) -> Row {
        Row {
            v: 1,
            quarantined_at: r.quarantined.map(|(at, _)| at),
            reason: r.quarantined.map(|(_, why)| why),
            purged_at: r.purged_at,
        }
    }

    /// A row this version wrote, whole: a quarantine time comes with its
    /// reason. Anything else is unreadable.
    fn parse(text: &str) -> Option<Record> {
        let row: Row = serde_json::from_str(text).ok()?;
        if row.v != 1 {
            return None;
        }
        let quarantined = match (row.quarantined_at, row.reason) {
            (Some(at), Some(why)) => Some((at, why)),
            (None, None) => None,
            _ => return None,
        };
        Some(Record {
            quarantined,
            purged_at: row.purged_at,
            unreadable: false,
        })
    }
}

/// One worker's standing, as in force.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Record {
    /// When it was quarantined (coordinator's clock) and why.
    pub quarantined: Option<(i64, Reason)>,
    /// When its last purge started (coordinator's clock).
    pub purged_at: Option<i64>,
    /// Its row didn't read back: it counts as quarantined.
    pub unreadable: bool,
}

impl Record {
    /// Quarantined, or read as quarantined (an unreadable row).
    pub fn quarantined(&self) -> bool {
        self.quarantined.is_some() || self.unreadable
    }

    /// Everything it sends is refused: quarantined, unreadable or purged.
    pub fn refused(&self) -> bool {
        self.quarantined() || self.purged_at.is_some()
    }

    /// No standing at all: nothing to save or refuse.
    pub fn is_empty(&self) -> bool {
        !self.refused()
    }
}

#[derive(Debug, Default)]
struct State {
    seeded: bool,
    records: BTreeMap<WorkerId, Record>,
}

/// Every worker's standing, shared by the intake, the cluster server's
/// pause source and the workers API.
#[derive(Debug, Default)]
pub struct Standing {
    state: RwLock<State>,
}

impl Standing {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads every saved standing from `db`, once per process: a later
    /// call does nothing, as memory holds every change since. A store
    /// that can't be read is an error, and nothing is seeded (the caller
    /// doesn't serve: fails closed). Blocking.
    pub fn seed(&self, db: &Path, config: StoreConfig) -> Result<(), lodestar_store::Error> {
        if self.read().seeded {
            return Ok(());
        }
        let store = Store::open(db, config)?;
        self.seed_from(&store)
    }

    /// [`seed`](Self::seed) from an open store.
    pub fn seed_from(&self, store: &Store) -> Result<(), lodestar_store::Error> {
        let rows = store.settings_with_prefix_raw(STANDING_PREFIX)?;
        let mut state = self.write();
        if state.seeded {
            return Ok(());
        }
        for (key, value) in rows {
            let Some(id) = key
                .strip_prefix(STANDING_PREFIX)
                .and_then(|id| id.parse::<u32>().ok())
                .filter(|&id| id != 0)
            else {
                continue;
            };
            let record = value
                .ok()
                .as_deref()
                .and_then(Row::parse)
                .unwrap_or_else(|| {
                    lodestar_log::log_event!(
                        events::WORKERS_STANDING_SKIPPED,
                        worker = lodestar_log::Count(u64::from(id))
                    );
                    Record {
                        unreadable: true,
                        ..Record::default()
                    }
                });
            if !record.is_empty() {
                state.records.insert(WorkerId(id), record);
            }
        }
        state.seeded = true;
        Ok(())
    }

    /// `worker`'s standing; the default (nothing) for one with none.
    pub fn get(&self, worker: WorkerId) -> Record {
        self.read()
            .records
            .get(&worker)
            .copied()
            .unwrap_or_default()
    }

    /// Every worker whose sessions must start paused: quarantined (or
    /// read as quarantined) or purged.
    pub fn refused_workers(&self) -> Vec<WorkerId> {
        self.read()
            .records
            .iter()
            .filter(|(_, r)| r.refused())
            .map(|(w, _)| *w)
            .collect()
    }

    /// Saves `record` as `worker`'s standing (deletes the row when it
    /// holds nothing), then puts it in force. A failed write changes
    /// nothing in memory.
    fn save(
        &self,
        store: &mut Store,
        worker: WorkerId,
        record: Record,
    ) -> Result<(), lodestar_store::Error> {
        let key = standing_key(worker);
        if record.is_empty() {
            store.update_settings_text(&[], &[&key])?;
        } else {
            let text = serde_json::to_string(&Row::of(record)).unwrap_or_default();
            store.update_settings_text(&[(&key, &text)], &[])?;
        }
        let mut state = self.write();
        if record.is_empty() {
            state.records.remove(&worker);
        } else {
            state.records.insert(worker, record);
        }
        Ok(())
    }

    /// Quarantines `worker` at `now`. One already quarantined keeps its
    /// first time and reason; a row that didn't read back is written
    /// whole, with a purge at `now` as [`Self::release`] records, since it
    /// may have held one. Returns the standing in force. The caller
    /// serializes changes (`Workers`' edit lock). Blocking.
    pub fn quarantine(
        &self,
        store: &mut Store,
        worker: WorkerId,
        reason: Reason,
        now: i64,
    ) -> Result<Record, lodestar_store::Error> {
        let mut r = self.get(worker);
        if r.quarantined.is_some() {
            return Ok(r);
        }
        if r.unreadable {
            r.purged_at = Some(r.purged_at.map_or(now, |p| p.max(now)));
        }
        r.quarantined = Some((now, reason));
        r.unreadable = false;
        self.save(store, worker, r)?;
        Ok(r)
    }

    /// Ends `worker`'s quarantine (and the reading of an unreadable row as
    /// one); a purge stands. An unreadable row may have held a purge, so
    /// its release records one at `now`: the worker stays refused for
    /// good, whatever the row said. Returns whether it was quarantined.
    /// Blocking.
    pub fn release(
        &self,
        store: &mut Store,
        worker: WorkerId,
        now: i64,
    ) -> Result<bool, lodestar_store::Error> {
        let mut r = self.get(worker);
        if !r.quarantined() {
            return Ok(false);
        }
        if r.unreadable {
            r.purged_at = Some(r.purged_at.map_or(now, |p| p.max(now)));
        }
        r.quarantined = None;
        r.unreadable = false;
        self.save(store, worker, r)?;
        Ok(true)
    }

    /// Records that a purge of `worker` starts at `now`: from here on
    /// everything it sends is refused, for good. A quarantine stands.
    /// Blocking.
    pub fn purge(
        &self,
        store: &mut Store,
        worker: WorkerId,
        now: i64,
    ) -> Result<Record, lodestar_store::Error> {
        let mut r = self.get(worker);
        r.purged_at = Some(r.purged_at.map_or(now, |p| p.max(now)));
        self.save(store, worker, r)?;
        Ok(r)
    }
}

impl lodestar_pipeline::remote::Standing for Standing {
    fn refuses_late(&self, worker: WorkerId) -> bool {
        self.read()
            .records
            .get(&worker)
            .is_some_and(Record::refused)
    }

    fn last_purge(&self, worker: WorkerId) -> Option<i64> {
        self.read().records.get(&worker).and_then(|r| r.purged_at)
    }
}

#[cfg(test)]
mod tests {
    use lodestar_pipeline::remote::Standing as _;

    use super::*;

    fn store() -> Store {
        Store::open_in_memory(StoreConfig::default()).unwrap()
    }

    fn rows(s: &Store) -> Vec<(String, String)> {
        s.settings_with_prefix(STANDING_PREFIX).unwrap()
    }

    #[test]
    fn nothing_saved_refuses_nothing() {
        let s = store();
        let st = Standing::default();
        st.seed_from(&s).unwrap();
        assert!(!st.refuses_late(WorkerId(7)));
        assert_eq!(st.last_purge(WorkerId(7)), None);
        assert!(st.refused_workers().is_empty());
    }

    #[test]
    fn quarantine_release_and_purge_are_saved_and_in_force() {
        let mut s = store();
        let st = Standing::default();
        st.seed_from(&s).unwrap();
        let w = WorkerId(7);
        let r = st.quarantine(&mut s, w, Reason::Admin, 100).unwrap();
        assert_eq!(r.quarantined, Some((100, Reason::Admin)));
        assert!(st.refuses_late(w));
        // A second quarantine keeps the first time.
        let again = st.quarantine(&mut s, w, Reason::Admin, 200).unwrap();
        assert_eq!(again.quarantined, Some((100, Reason::Admin)));
        assert_eq!(rows(&s).len(), 1);

        assert!(st.release(&mut s, w, 1).unwrap());
        assert!(!st.refuses_late(w));
        assert!(rows(&s).is_empty(), "an empty standing deletes its row");
        assert!(!st.release(&mut s, w, 1).unwrap());

        st.purge(&mut s, w, 300).unwrap();
        assert!(st.refuses_late(w));
        assert_eq!(st.last_purge(w), Some(300));
        // A release never ends a purge's refusal.
        st.quarantine(&mut s, w, Reason::Admin, 400).unwrap();
        st.release(&mut s, w, 1).unwrap();
        assert!(st.refuses_late(w));
        assert_eq!(st.refused_workers(), vec![w]);
        // A later purge moves the cutoff on, never back.
        st.purge(&mut s, w, 250).unwrap();
        assert_eq!(st.last_purge(w), Some(300));
        st.purge(&mut s, w, 500).unwrap();
        assert_eq!(st.last_purge(w), Some(500));
    }

    #[test]
    fn a_restart_reads_back_every_standing() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        {
            let mut s = Store::open(&db, StoreConfig::default()).unwrap();
            let st = Standing::default();
            st.seed_from(&s).unwrap();
            st.quarantine(&mut s, WorkerId(3), Reason::Admin, 10)
                .unwrap();
            st.purge(&mut s, WorkerId(4), 20).unwrap();
        }
        let st = Standing::default();
        st.seed(&db, StoreConfig::default()).unwrap();
        assert_eq!(st.get(WorkerId(3)).quarantined, Some((10, Reason::Admin)));
        assert_eq!(st.last_purge(WorkerId(4)), Some(20));
        assert!(st.refuses_late(WorkerId(3)) && st.refuses_late(WorkerId(4)));
        assert!(!st.refuses_late(WorkerId(5)));
    }

    #[test]
    fn a_row_that_does_not_read_back_counts_as_quarantined() {
        let mut s = store();
        for (key, text) in [
            ("workers.standing.1", "{\"v\":2}"),
            ("workers.standing.2", "not json"),
            (
                "workers.standing.3",
                "{\"v\":1,\"quarantined_at\":5,\"reason\":null,\"purged_at\":null}",
            ),
            (
                "workers.standing.4",
                "{\"v\":1,\"quarantined_at\":null,\"reason\":null,\"purged_at\":null,\"x\":1}",
            ),
            // Not a worker: skipped.
            ("workers.standing.0", "not json"),
            ("workers.standing.x", "not json"),
        ] {
            s.update_settings_text(&[(key, text)], &[]).unwrap();
        }
        s.update_settings_raw(&[("workers.standing.5", &[0xff, 0xfe])], &[])
            .unwrap();
        let st = Standing::default();
        st.seed_from(&s).unwrap();
        for id in 1..=5 {
            assert!(st.refuses_late(WorkerId(id)), "{id}");
            assert!(st.get(WorkerId(id)).unreadable, "{id}");
        }
        assert!(!st.refuses_late(WorkerId(0)));
        // Released, its row is written whole, as purged at the release: it
        // may have held a purge, so the worker stays refused for good.
        assert!(st.release(&mut s, WorkerId(2), 7).unwrap());
        assert!(st.refuses_late(WorkerId(2)));
        let released = st.get(WorkerId(2));
        assert_eq!(released.purged_at, Some(7));
        assert!(!released.quarantined());
        let text = s.setting_text("workers.standing.2").unwrap().unwrap();
        assert_eq!(Row::parse(&text).unwrap().purged_at, Some(7));
        // And so after a restart.
        let again = Standing::default();
        again.seed_from(&s).unwrap();
        assert_eq!(again.get(WorkerId(2)), released);
        // Quarantined, it's written whole too, with the same purge, so a
        // release after it still leaves the worker refused for good.
        st.quarantine(&mut s, WorkerId(1), Reason::Admin, 9)
            .unwrap();
        let text = s.setting_text("workers.standing.1").unwrap().unwrap();
        let row = Row::parse(&text).unwrap();
        assert_eq!(row.quarantined, Some((9, Reason::Admin)));
        assert_eq!(row.purged_at, Some(9));
        assert!(st.release(&mut s, WorkerId(1), 11).unwrap());
        assert!(st.refuses_late(WorkerId(1)));
        assert_eq!(st.get(WorkerId(1)).purged_at, Some(9));
    }

    #[test]
    fn seeding_happens_once() {
        let mut s = store();
        let st = Standing::default();
        st.seed_from(&s).unwrap();
        st.quarantine(&mut s, WorkerId(9), Reason::Admin, 1)
            .unwrap();
        // A row changed behind its back isn't read again: memory holds
        // every change since the first seed.
        s.update_settings_text(&[], &["workers.standing.9"])
            .unwrap();
        st.seed_from(&s).unwrap();
        assert!(st.refuses_late(WorkerId(9)));
    }
}
