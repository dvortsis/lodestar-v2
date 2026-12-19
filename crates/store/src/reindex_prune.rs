//! X-reindex-log-prune: `reindex_log` is pruned below every reader's
//! committed watermark, so it no longer grows with every change ever made
//! to a stored torrent.
//!
//! Each index that follows the log records how far it has committed, in
//! `settings` under `reindex_reader:<name>`: the live index as `live`, a
//! blue/green build as `rebuild`. The floor is the lowest of them, and
//! nothing is pruned until `live` exists: an index that has never
//! committed holds the floor at zero. A reader writes its value only after
//! its own commit, so the floor never passes an entry an index still has
//! to apply, and a crash leaves an older, lower value behind (the safe
//! direction).
//!
//! The indexes hold read-only connections, so this has its own: opened
//! read-write, checked against this build's schema, and used for nothing
//! else. Its writes are short (one row per commit; a bounded batch per
//! prune) and wait behind the store's writer like any other.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Result, open, schema};

/// The `settings` key prefix of each reader's committed `reindex_log` seq.
pub const READER_PREFIX: &str = "reindex_reader:";
/// The live index's reader name; the floor needs it.
pub const LIVE: &str = "live";
/// A blue/green build's reader name.
pub const REBUILD: &str = "rebuild";

/// How long a record or a prune waits for the store's writer.
pub const BUSY: Duration = Duration::from_millis(100);

/// Named parameters of [`FLOOR`], plus any `extra`.
macro_rules! floor_params {
    ($($extra:tt)*) => {
        rusqlite::named_params! {
            ":live": format!("{READER_PREFIX}{LIVE}"),
            ":prefix": READER_PREFIX,
            ":plen": READER_PREFIX.len() as i64,
            ":promoted": crate::saved::PROMOTED,
            ":qlen": crate::saved::PROMOTED.len() as i64,
            $($extra)*
        }
    };
}

/// The readers' records and the prune, on a connection of their own.
#[derive(Debug)]
pub struct ReindexReaders {
    conn: Connection,
}

impl ReindexReaders {
    /// Opens the store at `path` read-write for this alone. The schema must
    /// already be this build's: nothing is migrated.
    /// Its writes wait at most [`BUSY`] for the store's writer: skipping a
    /// record or a prune is always safe, and the live index commits on, so
    /// a long import transaction never holds searchability back.
    pub fn open(path: impl AsRef<Path>) -> Result<ReindexReaders> {
        let conn = open::open_file(path.as_ref(), open::Access::ReadWrite, BUSY)?;
        schema::check_current(&conn)?;
        Ok(ReindexReaders { conn })
    }

    /// [`ReindexReaders::set`], waiting up to `wait` for the store's
    /// writer: for a record that must be written (a build's first).
    pub fn set_waiting(&self, reader: &str, seq: i64, wait: Duration) -> Result<()> {
        self.conn.busy_timeout(wait)?;
        let r = set(&self.conn, reader, seq);
        self.conn.busy_timeout(BUSY)?;
        r
    }

    /// Records `seq` as `reader`'s committed watermark.
    pub fn set(&self, reader: &str, seq: i64) -> Result<()> {
        set(&self.conn, reader, seq)
    }

    /// `reader`'s recorded watermark, if it has one.
    pub fn get(&self, reader: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [format!("{READER_PREFIX}{reader}")],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// How many `reindex_log` entries are left.
    pub fn entries(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM reindex_log", [], |r| r.get(0))?)
    }

    /// Forgets `reader` (a build swapped in or given up).
    pub fn clear(&self, reader: &str) -> Result<()> {
        clear(&self.conn, reader)
    }

    /// The lowest committed watermark, or `None` while the live index has
    /// recorded none.
    pub fn floor(&self) -> Result<Option<i64>> {
        floor(&self.conn)
    }

    /// Deletes up to `limit` entries at or below the floor, oldest first.
    /// Returns how many went.
    pub fn prune(&self, limit: usize) -> Result<usize> {
        prune(&self.conn, limit)
    }
}

pub(crate) fn set(conn: &Connection, reader: &str, seq: i64) -> Result<()> {
    // Every reader holds the floor ([`FLOOR`] takes the lowest of all
    // `reindex_reader:*` keys), and the gauges show a pin for each one
    // [`LogStatus`] names: a new reader needs its own pin there first.
    debug_assert!(
        reader == LIVE || reader == REBUILD,
        "reindex reader {reader:?} has no LogStatus pin"
    );
    conn.prepare_cached(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )?
    .execute(params![format!("{READER_PREFIX}{reader}"), seq])?;
    Ok(())
}

pub(crate) fn clear(conn: &Connection, reader: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM settings WHERE key = ?1")?
        .execute([format!("{READER_PREFIX}{reader}")])?;
    Ok(())
}

/// The highest `reindex_log` seq the prune may have taken: one below the
/// oldest entry left, or the head when none is left (0 for a log that
/// never had one). The prune only ever deletes a prefix of the log
/// (`seq <= floor`), so every entry above this is still there.
/// X-index-watermark-guard: an index whose committed watermark is below
/// this has missed entries it can no longer replay.
pub(crate) fn pruned_through(conn: &Connection) -> Result<i64> {
    Ok(conn
        .prepare_cached(
            "SELECT coalesce((SELECT min(seq) FROM reindex_log) - 1,
                     (SELECT seq FROM sqlite_sequence WHERE name = 'reindex_log'),
                     0)",
        )?
        .query_row([], |r| r.get(0))?)
}

/// The log's state and what holds its floor (X-index-watermark-guard's
/// gauges). Each pin is the seq its holder keeps the floor at or below;
/// `None` while it holds nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogStatus {
    /// The newest entry ever issued ([`crate::Store::reindex_head`]).
    pub head: i64,
    /// See [`pruned_through`]; `head - pruned_through` entries are left.
    pub pruned_through: i64,
    /// What the prune may take up to; `None` while `live` has no record.
    pub floor: Option<i64>,
    pub live: Option<i64>,
    pub rebuild: Option<i64>,
    /// One below the oldest entry the percolator's queue still names.
    pub percolator: Option<i64>,
    /// The lowest record a filter change holds while it searches and
    /// commits (`Store::pin_aside`).
    pub aside: Option<i64>,
}

impl ReindexReaders {
    /// The log's [`LogStatus`], read in one statement so its parts agree:
    /// primary-key lookups on the log and small scans of `settings` (a
    /// few reader keys and the percolator's queue), no count of the log,
    /// so it costs the same at any size.
    pub fn status(&self) -> Result<LogStatus> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT
                     max(coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'reindex_log'), 0),
                         coalesce((SELECT max(seq) FROM reindex_log), 0)),
                     coalesce((SELECT min(seq) FROM reindex_log) - 1,
                              (SELECT seq FROM sqlite_sequence WHERE name = 'reindex_log'),
                              0),
                     {FLOOR},
                     (SELECT CAST(value AS INTEGER) FROM settings WHERE key = :live),
                     (SELECT CAST(value AS INTEGER) FROM settings WHERE key = :rebuild),
                     (SELECT min(CAST(substr(key, :qlen + 1) AS INTEGER)) - 1 FROM settings
                          WHERE substr(key, 1, :qlen) = :promoted),
                     (SELECT min(CAST(value AS INTEGER)) FROM settings
                          WHERE substr(key, 1, :alen) = :aside)"
            ))?
            .query_row(
                floor_params!(
                    ":rebuild": format!("{READER_PREFIX}{REBUILD}"),
                    ":aside": crate::filter::ASIDE_PIN_PREFIX,
                    ":alen": crate::filter::ASIDE_PIN_PREFIX.len() as i64,
                ),
                |r| {
                    Ok(LogStatus {
                        head: r.get(0)?,
                        pruned_through: r.get(1)?,
                        floor: r.get(2)?,
                        live: r.get(3)?,
                        rebuild: r.get(4)?,
                        percolator: r.get(5)?,
                        aside: r.get(6)?,
                    })
                },
            )?)
    }
}

impl crate::Store {
    /// See [`pruned_through`]: the highest `reindex_log` seq that may be
    /// gone. Read-only; two primary-key lookups.
    pub fn reindex_pruned_through(&self) -> Result<i64> {
        pruned_through(&self.conn)
    }
}

/// The floor as one SQL expression, so a prune reads it in the same
/// statement that deletes below it: no reader's record, and no
/// percolator queue key, can change in between. `NULL` while the live
/// index has recorded nothing.
///
/// The lowest reader's watermark, clamped below the percolator's queue
/// of kept promotions: that queue names `reindex_log` entries by seq and
/// reads their torrent from the log (`saved`, `promoted_due_after`) after
/// the index has applied them, so every entry it still names stays.
/// `substr` rather than LIKE: `_` in the prefixes is a LIKE wildcard.
const FLOOR: &str = "(SELECT CASE WHEN EXISTS (SELECT 1 FROM settings WHERE key = :live)
        THEN min(r, coalesce(q, r)) END
    FROM (SELECT min(CAST(value AS INTEGER)) AS r FROM settings
              WHERE substr(key, 1, :plen) = :prefix),
         (SELECT min(CAST(substr(key, :qlen + 1) AS INTEGER)) - 1 AS q FROM settings
              WHERE substr(key, 1, :qlen) = :promoted))";

pub(crate) fn floor(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached(&format!("SELECT {FLOOR}"))?
        .query_row(floor_params!(), |r| r.get(0))?)
}

pub(crate) fn prune(conn: &Connection, limit: usize) -> Result<usize> {
    Ok(conn
        .prepare_cached(&format!(
            "DELETE FROM reindex_log WHERE seq IN
                 (SELECT seq FROM reindex_log WHERE seq <= {FLOOR} ORDER BY seq LIMIT :limit)"
        ))?
        .execute(floor_params!(":limit": limit as i64))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Store, StoreConfig};

    fn store_with_log(n: i64) -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("s.db"), StoreConfig::default()).unwrap();
        for i in 1..=n {
            store
                .conn
                .execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [i])
                .unwrap();
        }
        (dir, store)
    }

    fn left(store: &Store) -> Vec<i64> {
        let mut s = store
            .conn
            .prepare("SELECT seq FROM reindex_log ORDER BY seq")
            .unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn pruned_through_is_one_below_the_oldest_entry_left_or_the_head() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("s.db"), StoreConfig::default()).unwrap();
        assert_eq!(store.reindex_pruned_through().unwrap(), 0, "never logged");
        let (dir, store) = store_with_log(5);
        assert_eq!(store.reindex_pruned_through().unwrap(), 0, "nothing pruned");
        let r = ReindexReaders::open(dir.path().join("s.db")).unwrap();
        r.set(LIVE, 3).unwrap();
        assert_eq!(r.prune(100).unwrap(), 3);
        assert_eq!(store.reindex_pruned_through().unwrap(), 3);
        r.set(LIVE, 5).unwrap();
        assert_eq!(r.prune(100).unwrap(), 2);
        assert_eq!(
            store.reindex_pruned_through().unwrap(),
            5,
            "all gone: the head"
        );
    }

    #[test]
    fn the_status_names_what_holds_the_floor() {
        let (dir, store) = store_with_log(6);
        let r = ReindexReaders::open(dir.path().join("s.db")).unwrap();
        let empty = r.status().unwrap();
        assert_eq!(
            empty,
            LogStatus {
                head: 6,
                ..LogStatus::default()
            }
        );
        r.set(LIVE, 5).unwrap();
        r.set(REBUILD, 4).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, '1')",
                [format!("{}{:020}", crate::saved::PROMOTED, 3)],
            )
            .unwrap();
        assert_eq!(r.prune(100).unwrap(), 2);
        assert_eq!(
            r.status().unwrap(),
            LogStatus {
                head: 6,
                pruned_through: 2,
                floor: Some(2),
                live: Some(5),
                rebuild: Some(4),
                percolator: Some(2),
                aside: None,
            }
        );
        // A filter change's record, from where the prune has taken the
        // log to, holds the floor there until the change lets it go.
        let mut store = store;
        let key = store.pin_aside().unwrap();
        assert_eq!(r.status().unwrap().aside, Some(2));
        r.set(LIVE, 6).unwrap();
        r.set(REBUILD, 6).unwrap();
        store
            .conn
            .execute(
                "DELETE FROM settings WHERE substr(key, 1, ?1) = ?2",
                rusqlite::params![crate::saved::PROMOTED.len() as i64, crate::saved::PROMOTED],
            )
            .unwrap();
        assert_eq!(r.floor().unwrap(), Some(2));
        store.unpin_aside(&key).unwrap();
        assert_eq!(r.status().unwrap().aside, None);
    }

    #[test]
    fn nothing_is_pruned_before_the_live_index_records_a_watermark() {
        let (dir, store) = store_with_log(5);
        let r = ReindexReaders::open(dir.path().join("s.db")).unwrap();
        assert_eq!(r.floor().unwrap(), None);
        r.set(REBUILD, 4).unwrap();
        assert_eq!(
            r.floor().unwrap(),
            None,
            "a build alone doesn't open the floor"
        );
        assert_eq!(r.prune(100).unwrap(), 0);
        assert_eq!(left(&store), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn the_prune_stops_at_the_lowest_reader_and_in_batches() {
        let (dir, store) = store_with_log(10);
        let r = ReindexReaders::open(dir.path().join("s.db")).unwrap();
        r.set(LIVE, 8).unwrap();
        r.set(REBUILD, 5).unwrap();
        assert_eq!(r.floor().unwrap(), Some(5));
        assert_eq!(r.prune(2).unwrap(), 2, "one bounded batch");
        assert_eq!(left(&store), [3, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(r.prune(100).unwrap(), 3);
        assert_eq!(left(&store), [6, 7, 8, 9, 10], "the build's entries stay");
        r.clear(REBUILD).unwrap();
        assert_eq!(r.prune(100).unwrap(), 3);
        assert_eq!(left(&store), [9, 10], "at or below the live index's");
        assert_eq!(r.prune(100).unwrap(), 0);
    }

    #[test]
    fn an_entry_the_percolators_queue_names_stays() {
        let (dir, store) = store_with_log(6);
        crate::saved::queue_promoted(&store.conn, 4).unwrap();
        let r = ReindexReaders::open(dir.path().join("s.db")).unwrap();
        r.set(LIVE, 6).unwrap();
        assert_eq!(r.floor().unwrap(), Some(3));
        assert_eq!(r.prune(100).unwrap(), 3);
        assert_eq!(
            left(&store),
            [4, 5, 6],
            "the queued promotion's entry and after"
        );
        store
            .conn
            .execute(
                "DELETE FROM settings WHERE substr(key, 1, 20) = 'percolator.promoted.'",
                [],
            )
            .unwrap();
        assert_eq!(r.prune(100).unwrap(), 3, "once the queue let it go");
    }

    #[test]
    fn a_reader_held_at_zero_prunes_nothing() {
        let (dir, store) = store_with_log(3);
        let r = ReindexReaders::open(dir.path().join("s.db")).unwrap();
        r.set(LIVE, 0).unwrap();
        assert_eq!(r.prune(100).unwrap(), 0);
        assert_eq!(left(&store), [1, 2, 3]);
    }

    #[test]
    fn the_head_never_goes_back_after_a_prune() {
        let (dir, store) = store_with_log(4);
        assert_eq!(store.reindex_head().unwrap(), 4);
        let r = ReindexReaders::open(dir.path().join("s.db")).unwrap();
        r.set(LIVE, 4).unwrap();
        assert_eq!(r.prune(100).unwrap(), 4);
        assert!(left(&store).is_empty());
        assert_eq!(store.reindex_head().unwrap(), 4, "issued, though pruned");
        store
            .conn
            .execute("INSERT INTO reindex_log (torrent_id) VALUES (9)", [])
            .unwrap();
        assert_eq!(left(&store), [5], "seq keeps rising: AUTOINCREMENT");
        assert_eq!(store.reindex_head().unwrap(), 5);
    }
}
