//! Blocklist subscriptions (architecture §20.13): the lists, their fetch
//! state, and the parsed data. The meaning of `kind`, `format` and
//! `action` belongs to the filter engine.

use rusqlite::{OptionalExtension, params};

use crate::{Result, Store};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSubscription<'a> {
    pub url: &'a str,
    pub name: &'a str,
    pub kind: u8,
    pub format: Option<&'a str>,
    pub action: u8,
    pub floor: bool,
    pub interval_secs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub id: i64,
    pub url: String,
    pub name: String,
    pub kind: u8,
    pub format: Option<String>,
    pub action: u8,
    pub floor: bool,
    pub enabled: bool,
    pub interval_secs: i64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub checked_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub entries: i64,
    /// `new`, `ok`, `unchanged`, `held` (a version awaits a decision) or
    /// `error`.
    pub status: String,
    pub error: Option<String>,
    /// The sanity gate's window, as the filter engine wrote it (opaque
    /// here). `None` opens a new one at the applied version.
    pub gate: Option<Vec<u8>>,
    /// The last refresh downloaded the list and was never recorded
    /// ([`Store::note_list_checked`]).
    pub unfinished: bool,
}

/// What reading one version of a list came to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListCounts {
    /// Its lines, repeats included. Comments, blank lines and entries the
    /// format marks as allowed are left out.
    pub lines: i64,
    /// Those that didn't read.
    pub invalid: i64,
    /// Entries past the most a list keeps.
    pub truncated: i64,
}

/// What one refresh found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refresh<'a> {
    /// A new version, applied.
    Updated {
        data: &'a [u8],
        entries: i64,
        etag: Option<&'a str>,
        last_modified: Option<&'a str>,
    },
    /// A new version the sanity gates held back.
    Held {
        data: &'a [u8],
        entries: i64,
        etag: Option<&'a str>,
        last_modified: Option<&'a str>,
        why: &'a str,
    },
    /// The server said nothing changed.
    Unchanged,
    Failed(&'a str),
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Subscription> {
    Ok(Subscription {
        id: r.get(0)?,
        url: r.get(1)?,
        name: r.get(2)?,
        kind: r.get(3)?,
        format: r.get(4)?,
        action: r.get(5)?,
        floor: r.get(6)?,
        enabled: r.get(7)?,
        interval_secs: r.get(8)?,
        etag: r.get(9)?,
        last_modified: r.get(10)?,
        checked_at: r.get(11)?,
        updated_at: r.get(12)?,
        entries: r.get(13)?,
        status: r.get(14)?,
        error: r.get(15)?,
        gate: r.get(16)?,
        unfinished: r.get(17)?,
    })
}

const COLUMNS: &str = "id, url, name, kind, format, action, floor, enabled, interval_secs, etag,
    last_modified, checked_at, updated_at, entries, status, error, gate,
    unfinished";

impl Store {
    /// Adds a subscription, or returns the id of the one with this URL.
    pub fn add_subscription(&mut self, s: &NewSubscription<'_>) -> Result<i64> {
        let existing: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM subscriptions WHERE url = ?1",
                [s.url],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok(id);
        }
        self.conn.execute(
            "INSERT INTO subscriptions (url, name, kind, format, action, floor, interval_secs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                s.url,
                s.name,
                s.kind,
                s.format,
                s.action,
                s.floor,
                s.interval_secs
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn subscriptions(&self) -> Result<Vec<Subscription>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {COLUMNS} FROM subscriptions ORDER BY id"))?;
        let rows = stmt.query_map([], row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn subscription(&self, id: i64) -> Result<Option<Subscription>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM subscriptions WHERE id = ?1"),
                [id],
                row,
            )
            .optional()?)
    }

    /// Removes a subscription and its data. Returns whether it existed.
    pub fn remove_subscription(&mut self, id: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        if is_floor(&tx, id)? {
            crate::floor::bump_lists(&tx)?;
        } else {
            // Pairs only it named may be left: the next start looks.
            crate::pair_use::make_due(&tx)?;
        }
        tx.execute("DELETE FROM subscription_data WHERE sub_id = ?1", [id])?;
        tx.execute("DELETE FROM subscription_reads WHERE sub_id = ?1", [id])?;
        crate::floor::forget_list(&tx, id)?;
        let n = tx.execute("DELETE FROM subscriptions WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(n > 0)
    }

    /// Switches a list on or off. Switching a floor-marked list on deletes
    /// every stored torrent under what it holds (its applied version and
    /// its pending removals) in the same transaction: they're in the
    /// floor again. Switching any other content list on puts what's
    /// stored under it aside until today's filter judges it.
    pub fn set_subscription_enabled(&mut self, id: i64, enabled: bool) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let was: Option<bool> = tx
            .query_row(
                "SELECT enabled FROM subscriptions WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let n = tx.execute(
            "UPDATE subscriptions SET enabled = ?2 WHERE id = ?1",
            params![id, enabled],
        )?;
        let mut deleted = Vec::new();
        if is_floor(&tx, id)? && was != Some(enabled) {
            // Switched off, the floor loses what it held; switched on, it
            // gains it, recorded with what it adds.
            if !enabled {
                crate::floor::bump_lists(&tx)?;
            } else {
                let mut held = applied(&tx, id)?.unwrap_or_default();
                for h in pending_floor_tx(&tx, id)? {
                    held.extend_from_slice(&h);
                }
                deleted = crate::floor::list_added(&tx, id, None, &held)?;
            }
        } else if enabled && was == Some(false) {
            // Any other dropping list switched on again: what it holds is
            // put aside until today's filter judges it.
            if let Some(held) = applied(&tx, id)? {
                crate::list_pending::list_added(&tx, id, None, &held)?;
            }
        }
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(n > 0)
    }

    /// The applied (`pending = false`) or held-back version's data.
    pub fn subscription_data(&self, id: i64, pending: bool) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT data FROM subscription_data WHERE sub_id = ?1 AND pending = ?2",
                params![id, pending],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The applied (`pending = false`) or held-back version's counts;
    /// `None` when there's no such version, or they aren't known.
    pub fn list_counts(&self, id: i64, pending: bool) -> Result<Option<ListCounts>> {
        Ok(self
            .conn
            .query_row(
                "SELECT lines, invalid, truncated FROM subscription_reads
                 WHERE sub_id = ?1 AND pending = ?2 AND lines IS NOT NULL",
                params![id, pending],
                |r| {
                    Ok(ListCounts {
                        lines: r.get(0)?,
                        invalid: r.get(1)?,
                        truncated: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Whether the newest version list `id` holds, held back or applied,
    /// was read by a build that keeps counts. Until then a refresh asks
    /// for the whole list, not just whether it changed.
    pub fn list_counted(&self, id: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM subscription_reads WHERE sub_id = ?1
                 AND pending = (SELECT max(pending) FROM subscription_data WHERE sub_id = ?1))",
            [id],
            |r| r.get(0),
        )?)
    }

    /// Notes that list `id` was fetched at `now`, ahead of reading it:
    /// it's unfinished until the refresh is recorded. Its status is an
    /// error, `why`, until then, except for a list with a version held
    /// back, which keeps its own.
    pub fn note_list_checked(&mut self, id: i64, now: i64, why: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE subscriptions SET checked_at = ?2, unfinished = 1,
                 error = CASE status WHEN 'held' THEN error ELSE ?3 END,
                 status = CASE status WHEN 'held' THEN 'held' ELSE 'error' END
             WHERE id = ?1",
            params![id, now, why],
        )?;
        Ok(())
    }

    /// Records at `now` a whole fetch that brought again what the server
    /// last sent, `data`: no version changes. The version that is `data`
    /// gets its counts; any other without a row is noted as one whose
    /// counts can't be had, so the list isn't fetched whole again. A held
    /// version keeps waiting, for the reason `why`.
    pub fn record_reread(
        &mut self,
        id: i64,
        now: i64,
        data: &[u8],
        counts: ListCounts,
        why: Option<&str>,
    ) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut held = false;
        for pending in [false, true] {
            let same: Option<bool> = tx
                .query_row(
                    "SELECT data = ?3 FROM subscription_data WHERE sub_id = ?1 AND pending = ?2",
                    params![id, pending, data],
                    |r| r.get(0),
                )
                .optional()?;
            match same {
                Some(true) => set_counts(&tx, id, pending, counts)?,
                Some(false) => {
                    tx.execute(
                        "INSERT OR IGNORE INTO subscription_reads (sub_id, pending)
                         VALUES (?1, ?2)",
                        params![id, pending],
                    )?;
                }
                None => {}
            }
            held |= pending && same.is_some();
        }
        tx.execute(
            "UPDATE subscriptions SET checked_at = ?2, status = ?3, error = ?4, unfinished = 0
             WHERE id = ?1",
            params![
                id,
                now,
                if held { "held" } else { "unchanged" },
                why.filter(|_| held)
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Records a refresh at `now`. For a list that's part of the floor,
    /// returns how many entries the new version dropped that now wait in
    /// its pending floor removals (still blocked, §2.7).
    pub fn record_refresh(&mut self, id: i64, now: i64, refresh: &Refresh<'_>) -> Result<usize> {
        self.record_refresh_gated(id, now, refresh, None)
    }

    /// [`Store::record_refresh`], keeping `gate` as the list's gate window
    /// in the same transaction when the refresh applied a version
    /// ([`Refresh::Updated`]).
    pub fn record_refresh_gated(
        &mut self,
        id: i64,
        now: i64,
        refresh: &Refresh<'_>,
        gate: Option<&[u8]>,
    ) -> Result<usize> {
        self.record_refresh_counted(id, now, refresh, gate, None)
    }

    /// [`Store::record_refresh_gated`], keeping `counts` with the version
    /// the refresh brought.
    pub fn record_refresh_counted(
        &mut self,
        id: i64,
        now: i64,
        refresh: &Refresh<'_>,
        gate: Option<&[u8]>,
        counts: Option<ListCounts>,
    ) -> Result<usize> {
        let tx = crate::begin_write(&mut self.conn)?;
        if let (Refresh::Updated { .. }, Some(gate)) = (refresh, gate) {
            tx.execute(
                "UPDATE subscriptions SET gate = ?2 WHERE id = ?1",
                params![id, gate],
            )?;
        }
        tx.execute(
            "UPDATE subscriptions SET unfinished = 0 WHERE id = ?1",
            [id],
        )?;
        let mut kept = 0;
        let mut deleted = Vec::new();
        match *refresh {
            Refresh::Updated {
                data,
                entries,
                etag,
                last_modified,
            } => {
                let old = applied(&tx, id)?;
                kept = crate::floor::note_list_version(&tx, id, old.as_deref(), data)?;
                // The gate let this version through: what it adds to the
                // floor leaves the store with it.
                deleted = crate::floor::list_added(&tx, id, old.as_deref(), data)?;
                // What it adds to any other dropping list is put aside
                // until today's filter judges it.
                crate::list_pending::list_added(&tx, id, old.as_deref(), data)?;
                tx.execute("DELETE FROM subscription_data WHERE sub_id = ?1", [id])?;
                tx.execute("DELETE FROM subscription_reads WHERE sub_id = ?1", [id])?;
                if let Some(c) = counts {
                    set_counts(&tx, id, false, c)?;
                }
                tx.execute(
                    "INSERT INTO subscription_data (sub_id, pending, entries, data)
                     VALUES (?1, 0, ?2, ?3)",
                    params![id, entries, data],
                )?;
                tx.execute(
                    "UPDATE subscriptions SET etag = ?2, last_modified = ?3, checked_at = ?4,
                         updated_at = ?4, entries = ?5, status = 'ok', error = NULL
                     WHERE id = ?1",
                    params![id, etag, last_modified, now, entries],
                )?;
            }
            Refresh::Held {
                data,
                entries,
                etag,
                last_modified,
                why,
            } => {
                tx.execute(
                    "INSERT OR REPLACE INTO subscription_data (sub_id, pending, entries, data)
                     VALUES (?1, 1, ?2, ?3)",
                    params![id, entries, data],
                )?;
                tx.execute(
                    "DELETE FROM subscription_reads WHERE sub_id = ?1 AND pending = 1",
                    [id],
                )?;
                if let Some(c) = counts {
                    set_counts(&tx, id, true, c)?;
                }
                tx.execute(
                    "UPDATE subscriptions SET etag = ?2, last_modified = ?3, checked_at = ?4,
                         status = 'held', error = ?5
                     WHERE id = ?1",
                    params![id, etag, last_modified, now, why],
                )?;
            }
            Refresh::Unchanged => {
                tx.execute(
                    "UPDATE subscriptions SET checked_at = ?2,
                         status = CASE WHEN EXISTS (SELECT 1 FROM subscription_data
                                 WHERE sub_id = ?1 AND pending = 1)
                             THEN 'held' ELSE 'unchanged' END,
                         error = CASE status WHEN 'held' THEN error END
                     WHERE id = ?1",
                    params![id, now],
                )?;
            }
            Refresh::Failed(why) => {
                tx.execute(
                    "UPDATE subscriptions SET checked_at = ?2, status = 'error', error = ?3
                     WHERE id = ?1",
                    params![id, now, why],
                )?;
            }
        }
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(kept)
    }

    /// [`Store::resolve_held_gated`] with no gate window (unit tests).
    #[cfg(test)]
    pub fn resolve_held(&mut self, id: i64, accept: bool, now: i64) -> Result<bool> {
        self.resolve_held_gated(id, accept, now, None)
    }

    /// Applies (`accept`) or discards a held-back version. Returns whether
    /// there was one. Accepting keeps `gate` as the list's gate window
    /// (`None` clears it).
    pub fn resolve_held_gated(
        &mut self,
        id: i64,
        accept: bool,
        now: i64,
        gate: Option<&[u8]>,
    ) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let held: Option<i64> = tx
            .query_row(
                "SELECT entries FROM subscription_data WHERE sub_id = ?1 AND pending = 1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(entries) = held else {
            return Ok(false);
        };
        let mut deleted = Vec::new();
        if accept {
            let old = applied(&tx, id)?;
            let held: Vec<u8> = tx.query_row(
                "SELECT data FROM subscription_data WHERE sub_id = ?1 AND pending = 1",
                [id],
                |r| r.get(0),
            )?;
            crate::floor::note_list_version(&tx, id, old.as_deref(), &held)?;
            // Accepted: what it adds to the floor leaves the store with it.
            deleted = crate::floor::list_added(&tx, id, old.as_deref(), &held)?;
            crate::list_pending::list_added(&tx, id, old.as_deref(), &held)?;
            tx.execute(
                "DELETE FROM subscription_data WHERE sub_id = ?1 AND pending = 0",
                [id],
            )?;
            tx.execute(
                "UPDATE subscription_data SET pending = 0 WHERE sub_id = ?1",
                [id],
            )?;
            tx.execute(
                "DELETE FROM subscription_reads WHERE sub_id = ?1 AND pending = 0",
                [id],
            )?;
            tx.execute(
                "UPDATE subscription_reads SET pending = 0 WHERE sub_id = ?1",
                [id],
            )?;
            // An accepted version opens a new gate window at itself.
            tx.execute(
                "UPDATE subscriptions SET entries = ?2, updated_at = ?3, status = 'ok',
                     error = NULL, gate = ?4 WHERE id = ?1",
                params![id, entries, now, gate],
            )?;
        } else {
            tx.execute(
                "DELETE FROM subscription_data WHERE sub_id = ?1 AND pending = 1",
                [id],
            )?;
            tx.execute(
                "DELETE FROM subscription_reads WHERE sub_id = ?1 AND pending = 1",
                [id],
            )?;
            tx.execute(
                "UPDATE subscriptions SET status = 'ok', error = NULL WHERE id = ?1",
                [id],
            )?;
        }
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(true)
    }
}

fn is_floor(c: &rusqlite::Connection, id: i64) -> Result<bool> {
    Ok(
        c.query_row("SELECT floor FROM subscriptions WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(false),
    )
}

/// List `id`'s pending floor removals, which stay in the floor.
fn pending_floor_tx(c: &rusqlite::Connection, id: i64) -> Result<Vec<[u8; 20]>> {
    crate::floor::pending_of(c, &crate::FloorSource::List(id))
}

fn set_counts(c: &rusqlite::Connection, id: i64, pending: bool, n: ListCounts) -> Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO subscription_reads (sub_id, pending, lines, invalid, truncated)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, pending, n.lines, n.invalid, n.truncated],
    )?;
    Ok(())
}

fn applied(c: &rusqlite::Connection, id: i64) -> Result<Option<Vec<u8>>> {
    Ok(c.query_row(
        "SELECT data FROM subscription_data WHERE sub_id = ?1 AND pending = 0",
        [id],
        |r| r.get(0),
    )
    .optional()?)
}
