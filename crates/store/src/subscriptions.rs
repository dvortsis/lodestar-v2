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
    })
}

const COLUMNS: &str = "id, url, name, kind, format, action, floor, enabled, interval_secs, etag,
    last_modified, checked_at, updated_at, entries, status, error, gate";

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
        let tx = self.conn.transaction()?;
        if is_floor(&tx, id)? {
            crate::floor::bump_lists(&tx)?;
        }
        tx.execute("DELETE FROM subscription_data WHERE sub_id = ?1", [id])?;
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
        let tx = crate::begin_write(&mut self.conn)?;
        if let (Refresh::Updated { .. }, Some(gate)) = (refresh, gate) {
            tx.execute(
                "UPDATE subscriptions SET gate = ?2 WHERE id = ?1",
                params![id, gate],
            )?;
        }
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
                    "UPDATE subscriptions SET etag = ?2, last_modified = ?3, checked_at = ?4,
                         status = 'held', error = ?5
                     WHERE id = ?1",
                    params![id, etag, last_modified, now, why],
                )?;
            }
            Refresh::Unchanged => {
                tx.execute(
                    "UPDATE subscriptions SET checked_at = ?2,
                         status = CASE status WHEN 'held' THEN 'held' ELSE 'unchanged' END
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

    /// Applies (`accept`) or discards a held-back version. Returns whether
    /// there was one. Accepting clears the list's gate window, so the next
    /// refresh opens one at the accepted version.
    pub fn resolve_held(&mut self, id: i64, accept: bool, now: i64) -> Result<bool> {
        self.resolve_held_gated(id, accept, now, None)
    }

    /// [`Store::resolve_held`], keeping `gate` as the list's gate window
    /// when a version is accepted (`None` clears it).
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

fn applied(c: &rusqlite::Connection, id: i64) -> Result<Option<Vec<u8>>> {
    Ok(c.query_row(
        "SELECT data FROM subscription_data WHERE sub_id = ?1 AND pending = 0",
        [id],
        |r| r.get(0),
    )
    .optional()?)
}
