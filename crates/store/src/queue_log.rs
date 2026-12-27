//! Changes to the saved fetch queue since its last save, as a log
//! (X-funnel-crash-reconcile).
//!
//! Each batch writes the rows its counts go with ([`QueueDelta`]). Keys are
//! random, so written to `fetch_queue` itself, each row would change a page
//! of its own: gigabytes an hour at a full crawl. So a batch appends one
//! entry, and the next save folds the entries into the table
//! ([`refresh`]). The queue is the table with the entries applied, in
//! order.
//!
//! The entries are `settings` rows, so an earlier build opens the store as
//! before. It doesn't know them, and its next save replaces the table alone:
//! the entries say which write of the queue they follow ([`BASE`]), and ones
//! that follow an older write are no longer the queue's.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use lodestar_metainfo::InfoHash;
use rusqlite::{Connection, OptionalExtension, params};

use crate::insights::FUNNEL_EVENTS;
use crate::sources::{QueueDelta, QueueHolder, QueuedKey, SourceId, SourceState, purged_mask};
use crate::{CohortCount, Counter, Error, Result};

/// `settings` keys of the entries: this, then the entry's number in
/// hexadecimal, so they sort in order.
const ENTRY: &str = "fetch_queue_log:";
/// Just past every entry's key.
const ENTRY_END: &str = "fetch_queue_log;";
/// The [`WRITES`] the entries follow.
const BASE: &str = "fetch_queue_log_base";
/// What the entries take up, [`ENTRY_COST`] each and their bytes.
const SIZE: &str = "fetch_queue_log_size";
/// Which run keeps the queue with the counts: see
/// [`QUEUE_COUNTED_SETTING`].
const COUNTED: &str = QUEUE_COUNTED_SETTING;
/// Writes of the queue itself, by any build ([`written`]).
const WRITES: &str = "fetch_queue_writes";

/// `settings` key of the lease-token epoch the last start took
/// (X-cluster-reconcile-keys): the next takes a later one, so no token is
/// ever issued twice, even in the same second or after a restore raised the
/// epoch.
pub const EPOCH_FLOOR_SETTING: &str = "lease_epoch_floor";

/// `settings` key of the run that keeps the saved queue's rows with the
/// funnel's counts, by its lease epoch. The queue is as the counts say only
/// while that's also the last epoch any build took.
pub const QUEUE_COUNTED_SETTING: &str = "fetch_queue_counted";

/// An entry counts as this many bytes besides its own.
const ENTRY_COST: i64 = 64;
/// Past this size the entries are folded right after the batch that appended:
/// the save that should have (every 300 s) is late, or the crawl very fast.
const FOLD_AT: i64 = 4 << 20;
/// Past this size, only reached while the table can't be written though the
/// rest of the store can, the entries are dropped, and the queue is no
/// longer the counts' until the next start.
const DROP_AT: i64 = 16 << 20;

/// A save that changes more than one row in this many writes the table
/// whole: a page holds several times as many, and keys are random.
const REWRITE_PART: usize = 16;

/// The entries' format, their first byte.
const FORMAT: u8 = 1;
const PRIVATE: i64 = 1;

/// What the entries make of a key's row: gone, or this one.
type Changes = HashMap<InfoHash, Option<QueuedKey>>;

fn setting(conn: &Connection, key: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
        .query_row([key], |r| r.get(0))
        .optional()?)
}

fn set(conn: &Connection, key: &str, value: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )?
    .execute(params![key, value])?;
    Ok(())
}

/// Whether the entries there are follow the queue's last write.
fn current(conn: &Connection) -> Result<bool> {
    let base = setting(conn, BASE)?;
    Ok(base.is_some() && base == Some(setting(conn, WRITES)?.unwrap_or(0)))
}

/// Counts a write of the queue, which the entries then follow too if they
/// followed the last. It changes a row, so the commit has something to
/// write: one that changes nothing writes nothing to the log, and syncs none
/// of the commits before it either.
pub(crate) fn written(conn: &Connection) -> Result<()> {
    let follows = current(conn)?;
    let next = setting(conn, WRITES)?.unwrap_or(0).wrapping_add(1);
    set(conn, WRITES, next)?;
    if follows {
        set(conn, BASE, next)?;
    }
    Ok(())
}

pub(crate) fn clear(conn: &Connection) -> Result<()> {
    let gone = conn
        .prepare_cached("DELETE FROM settings WHERE key >= ?1 AND key < ?2")?
        .execute([ENTRY, ENTRY_END])?;
    if gone > 0 {
        set(conn, SIZE, 0)?;
    }
    Ok(())
}

/// Appends `delta`, inside the transaction that writes its counts. A purged
/// source's keys are left out: none has a row, and no hash of one may be
/// written again.
pub(crate) fn append(conn: &Connection, delta: &QueueDelta<'_>) -> Result<()> {
    append_within(conn, delta, DROP_AT)
}

fn append_within(conn: &Connection, delta: &QueueDelta<'_>, drop_at: i64) -> Result<()> {
    if delta.is_empty() {
        return Ok(());
    }
    let purged = purged_mask(conn)?;
    let kept = |s: SourceId| purged & (1u64 << s.get()) == 0;
    let ended: Vec<_> = (delta.ended.iter().copied())
        .filter(|&(_, s)| kept(s))
        .collect();
    let added: Vec<_> = (delta.added.iter().copied())
        .filter(|k| kept(k.source))
        .collect();
    if ended.is_empty() && added.is_empty() {
        return Ok(());
    }
    if !current(conn)? {
        clear(conn)?;
        set(conn, BASE, setting(conn, WRITES)?.unwrap_or(0))?;
    }
    let last: Option<String> = conn
        .prepare_cached("SELECT max(key) FROM settings WHERE key >= ?1 AND key < ?2")?
        .query_row([ENTRY, ENTRY_END], |r| r.get(0))?;
    let next = match last {
        Some(k) => {
            let number = u64::from_str_radix(&k[ENTRY.len()..], 16).ok();
            match number.and_then(|n| n.checked_add(1)) {
                Some(n) => n,
                None => return give_up(conn),
            }
        }
        None => 0,
    };
    let entry = encode(&ended, &added);
    let size = setting(conn, SIZE)?.unwrap_or(0) + ENTRY_COST + entry.len() as i64;
    conn.prepare_cached("INSERT INTO settings (key, value) VALUES (?1, ?2)")?
        .execute(params![format!("{ENTRY}{next:016x}"), entry])?;
    set(conn, SIZE, size)?;
    if size >= drop_at {
        give_up(conn)?;
    }
    Ok(())
}

/// Drops the entries: the queue is the table alone, and no longer the
/// counts' until the next start, which reads the mark's 0 and says so.
fn give_up(conn: &Connection) -> Result<()> {
    clear(conn)?;
    set(conn, COUNTED, 0)
}

/// After a batch's commit: folds the entries once they're large, in a
/// transaction of its own. Not in the batch's: a table that can't be written
/// mustn't stop torrents from being stored. A fold that fails is tried again
/// after the next batch.
///
/// So is one that panics (a bug): the batch is stored all the same, and the
/// fold's own transaction is rolled back.
pub(crate) fn fold_large(conn: &mut Connection) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        #[cfg(test)]
        crate::tests::panic_after_commit("fold");
        fold_from(conn, FOLD_AT);
    }));
}

fn fold_from(conn: &mut Connection, fold_at: i64) {
    let mut folded = || -> Result<()> {
        if setting(conn, SIZE)?.unwrap_or(0) < fold_at {
            return Ok(());
        }
        let tx = crate::begin_write(conn)?;
        fold(&tx)?;
        tx.commit()?;
        Ok(())
    };
    // The periodic save says when the table can't be written.
    let _ = folded();
}

fn encode(ended: &[(InfoHash, SourceId)], added: &[QueuedKey]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + 20 * ended.len() + 34 * added.len());
    out.push(FORMAT);
    out.extend((ended.len() as u32).to_le_bytes());
    for (key, _) in ended {
        out.extend(key.0);
    }
    for k in added {
        out.extend(k.info_hash.0);
        out.push(k.source.get());
        out.extend(k.cohort.to_le_bytes());
        out.extend([k.strategy, k.priority, u8::from(k.private_source)]);
        out.extend(k.attempts.to_le_bytes());
    }
    out
}

/// Applies one entry's changes to `to`. `None` for anything but a whole
/// entry of this format.
fn decode(mut b: &[u8], to: &mut Changes) -> Option<()> {
    fn take<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
        let (head, rest) = b.split_first_chunk::<N>()?;
        *b = rest;
        Some(*head)
    }
    if take::<1>(&mut b)? != [FORMAT] {
        return None;
    }
    for _ in 0..u32::from_le_bytes(take(&mut b)?) {
        to.insert(InfoHash(take(&mut b)?), None);
    }
    while !b.is_empty() {
        let info_hash = InfoHash(take(&mut b)?);
        let [source] = take(&mut b)?;
        let cohort = i64::from_le_bytes(take(&mut b)?);
        let [strategy, priority, private] = take(&mut b)?;
        let row = QueuedKey {
            info_hash,
            source: SourceId::new(source)?,
            cohort,
            strategy,
            priority,
            attempts: u16::from_le_bytes(take(&mut b)?),
            private_source: private != 0,
            held: None,
        };
        to.insert(info_hash, Some(row));
    }
    Some(())
}

/// What the entries make of the table, or `None` when one can't be read
/// (damage, or a later build's format): they build on each other, so then
/// none counts.
fn readable(conn: &Connection) -> Result<Option<Changes>> {
    let mut out = Changes::new();
    if !current(conn)? {
        return Ok(Some(out));
    }
    let mut stmt = conn
        .prepare_cached("SELECT value FROM settings WHERE key >= ?1 AND key < ?2 ORDER BY key")?;
    let mut rows = stmt.query([ENTRY, ENTRY_END])?;
    while let Some(r) = rows.next()? {
        let entry = r.get_ref(0)?.as_blob().unwrap_or_default();
        if decode(entry, &mut out).is_none() {
            return Ok(None);
        }
    }
    Ok(Some(out))
}

/// The same for a write of the queue: entries that can't be read are
/// dropped ([`give_up`]), so none stops a start or a purge, and a purge
/// leaves no hash in one.
fn changes(conn: &Connection) -> Result<Changes> {
    match readable(conn)? {
        Some(changes) => Ok(changes),
        None => give_up(conn).map(|()| Changes::new()),
    }
}

/// The rows of the table itself.
fn table(conn: &Connection) -> Result<Vec<QueuedKey>> {
    let mut stmt = conn.prepare_cached(
        "SELECT info_hash, source, cohort, strategy, priority, attempts, flags,
                holder, token
         FROM fetch_queue",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Vec<u8>>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, u8>(3)?,
            r.get::<_, u8>(4)?,
            r.get::<_, u16>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, Option<u32>>(7)?,
            r.get::<_, Option<i64>>(8)?,
        ))
    })?;
    rows.map(|row| {
        let (hash, source, cohort, strategy, priority, attempts, flags, holder, token) = row?;
        Ok(QueuedKey {
            info_hash: InfoHash(
                hash.try_into()
                    .map_err(|_| Error::Corrupt("fetch_queue hash length"))?,
            ),
            source: SourceId::from_sql(source)?,
            cohort,
            strategy,
            priority,
            attempts,
            private_source: flags & PRIVATE != 0,
            // Only both: a row with one alone goes to the built-in
            // worker, as a row saved before V25 does.
            held: holder.zip(token).map(|(worker, token)| QueueHolder {
                worker,
                token: token as u64,
            }),
        })
    })
    .collect()
}

/// The queue: highest priority first, then the oldest find. The table alone
/// if an entry can't be read.
pub(crate) fn load(conn: &Connection) -> Result<Vec<QueuedKey>> {
    let mut changes = readable(conn)?.unwrap_or_default();
    let mut out = table(conn)?;
    out.retain_mut(|row| match changes.remove(&row.info_hash) {
        Some(Some(new)) => {
            *row = new;
            true
        }
        Some(None) => false,
        None => true,
    });
    out.extend(changes.into_values().flatten());
    out.sort_by_key(|r| (std::cmp::Reverse(r.priority), r.cohort, r.info_hash.0));
    Ok(out)
}

/// Writes `row` over whatever its key has. A purged source's isn't, since
/// its counts are gone, but what the key had goes all the same: that lease
/// ended, and was counted, before this one's find.
fn put(conn: &Connection, row: &QueuedKey) -> Result<()> {
    let put = conn
        .prepare_cached(
            "INSERT INTO fetch_queue
             (info_hash, source, cohort, strategy, priority, attempts, flags, holder, token)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9
         WHERE NOT EXISTS (SELECT 1 FROM sources WHERE id = ?2 AND state = ?10)
         ON CONFLICT (info_hash) DO UPDATE SET
             source = excluded.source, cohort = excluded.cohort,
             strategy = excluded.strategy, priority = excluded.priority,
             attempts = excluded.attempts, flags = excluded.flags,
             holder = excluded.holder, token = excluded.token",
        )?
        .execute(params![
            &row.info_hash.0[..],
            row.source.get(),
            row.cohort,
            row.strategy,
            row.priority,
            row.attempts,
            if row.private_source { PRIVATE } else { 0 },
            row.held.map(|h| h.worker),
            // The token's 64-bit pattern: SQLite integers are signed.
            row.held.map(|h| h.token as i64),
            SourceState::Purged as i64,
        ])?;
    if put == 0 {
        end_rows(conn, [&row.info_hash])?;
    }
    Ok(())
}

pub(crate) fn end_rows<'a>(
    conn: &Connection,
    keys: impl IntoIterator<Item = &'a InfoHash>,
) -> Result<()> {
    let mut stmt = conn.prepare_cached("DELETE FROM fetch_queue WHERE info_hash = ?1")?;
    for key in keys {
        stmt.execute([&key.0[..]])?;
    }
    Ok(())
}

/// Counts the end of every saved key that's stored, and removes its row,
/// inside the caller's transaction; how many, or `None` for a queue that
/// isn't kept with the counts. Its lease ended uncounted: a
/// crash came between the commit and the flush after it, or something else
/// stored the key meanwhile. For a store nothing runs on.
///
/// Each is counted under the torrent's own hour and source, where
/// [`Store::repair_rollups`](crate::Store::repair_rollups) counts it, so the
/// two never count it twice. A repair does this first.
///
/// Only a queue kept with the counts ([`QUEUE_COUNTED_SETTING`]): in one an
/// earlier build saved, most such rows were counted already.
pub(crate) fn settle(conn: &Connection, stored_stage: u8) -> Result<Option<u64>> {
    if readable(conn)?.is_none() {
        give_up(conn)?;
    }
    let kept_by = setting(conn, COUNTED)?;
    if kept_by.is_none() || kept_by != setting(conn, EPOCH_FLOOR_SETTING)? {
        return Ok(None);
    }
    let mut cells: HashMap<(i64, SourceId), i64> = HashMap::new();
    let mut ended = Vec::new();
    for row in load(conn)? {
        let Some(id) = crate::find_any(conn, std::iter::once(row.info_hash))? else {
            continue;
        };
        let (discovered_at, source, flags): (i64, Option<i64>, i64) = conn
            .prepare_cached(
                "SELECT discovered_at, first_source, flags FROM torrents WHERE id = ?1",
            )?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let source = source.map(SourceId::from_sql).transpose()?;
        let cell = match source {
            Some(s) if flags & crate::flags::IMPORTED == 0 => (discovered_at.div_euclid(3600), s),
            _ => (row.cohort, row.source),
        };
        *cells.entry(cell).or_default() += 1;
        ended.push(row.info_hash);
    }
    if ended.is_empty() {
        return Ok(Some(0));
    }
    fold(conn)?;
    end_rows(conn, &ended)?;
    let cohorts: Vec<CohortCount> = cells
        .into_iter()
        .map(|((cohort, source), count)| CohortCount {
            cohort,
            source,
            stage: stored_stage,
            reason: 0,
            count,
        })
        .collect();
    let now: i64 = conn.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
    let event = Counter {
        hour: now.div_euclid(3600),
        metric: FUNNEL_EVENTS,
        dim: u32::from(stored_stage),
        key: 0,
        value: ended.len() as i64,
    };
    crate::insights::write(conn, &[event], &cohorts, &[])?;
    Ok(Some(ended.len() as u64))
}

/// Folds the entries into the table, inside the caller's transaction. In key
/// order, so each page is written once.
pub(crate) fn fold(conn: &Connection) -> Result<()> {
    let mut changes: Vec<_> = changes(conn)?.into_iter().collect();
    changes.sort_unstable_by_key(|(key, _)| key.0);
    for (key, row) in changes {
        match row {
            Some(row) => put(conn, &row)?,
            None => end_rows(conn, [&key])?,
        }
    }
    clear(conn)
}

/// Folds the entries into the table, with each row's holder, priority,
/// attempts and private mark as `keys` has them (its first entry for a
/// key); a row it doesn't name keeps them and names no holder. Few changes
/// are written row by row, many with the whole table ([`REWRITE_PART`]).
///
/// Once entries were dropped ([`give_up`]), the table lacks what they held,
/// so `keys` are its rows, with the entries since applied. The counts have
/// moved on, so the mark stays 0 until the next start.
pub(crate) fn refresh(conn: &Connection, keys: &[QueuedKey]) -> Result<()> {
    refresh_with(conn, keys, REWRITE_PART)
}

fn refresh_with(conn: &Connection, keys: &[QueuedKey], rewrite_part: usize) -> Result<()> {
    let mut wanted: HashMap<InfoHash, &QueuedKey> = HashMap::with_capacity(keys.len());
    for k in keys {
        wanted.entry(k.info_hash).or_insert(k);
    }
    let as_wanted = |row: QueuedKey| match wanted.get(&row.info_hash) {
        Some(w) => QueuedKey {
            priority: w.priority,
            attempts: w.attempts,
            private_source: w.private_source,
            held: w.held,
            ..row
        },
        None => QueuedKey { held: None, ..row },
    };
    let mut changes = changes(conn)?;
    let dropped = setting(conn, COUNTED)? == Some(0);
    let before = if dropped {
        wanted.values().map(|&&k| k).collect()
    } else {
        table(conn)?
    };
    let mut rows = Vec::new();
    // Indices of `rows` to write, and keys whose row goes.
    let (mut written, mut gone) = (Vec::new(), Vec::new());
    for row in before {
        let new = match changes.remove(&row.info_hash) {
            Some(new) => new,
            None => Some(row),
        };
        match new.map(as_wanted) {
            Some(new) => {
                if new != row {
                    written.push(rows.len());
                }
                rows.push(new);
            }
            None => gone.push(row.info_hash),
        }
    }
    for row in changes.into_values().flatten() {
        written.push(rows.len());
        rows.push(as_wanted(row));
    }
    if dropped || (written.len() + gone.len()) * rewrite_part > rows.len() {
        // Nearly every page changes, or none is known: written whole and in key order, the
        // table takes the fewest.
        conn.execute("DELETE FROM fetch_queue", [])?;
        rows.sort_unstable_by_key(|r| r.info_hash.0);
        let purged = purged_mask(conn)?;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO fetch_queue
                 (info_hash, source, cohort, strategy, priority, attempts, flags, holder, token)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        for row in &rows {
            if purged & (1u64 << row.source.get()) == 0 {
                stmt.execute(params![
                    &row.info_hash.0[..],
                    row.source.get(),
                    row.cohort,
                    row.strategy,
                    row.priority,
                    row.attempts,
                    if row.private_source { PRIVATE } else { 0 },
                    row.held.map(|h| h.worker),
                    row.held.map(|h| h.token as i64),
                ])?;
            }
        }
    } else {
        end_rows(conn, &gone)?;
        written.iter().try_for_each(|&i| put(conn, &rows[i]))?;
    }
    clear(conn)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::{Store, StoreConfig, WriteBatch};

    fn key(n: u8, cohort: i64) -> QueuedKey {
        QueuedKey {
            info_hash: InfoHash([n; 20]),
            source: SourceId::new(0).unwrap(),
            cohort,
            strategy: n,
            priority: 0,
            attempts: 0,
            private_source: n % 2 == 1,
            held: None,
        }
    }

    fn store() -> Store {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.register_source("feed", "1", 0).unwrap();
        s
    }

    fn write(s: &mut Store, ended: &[u8], added: &[QueuedKey]) {
        let of = SourceId::new(0).unwrap();
        let ended: Vec<_> = ended.iter().map(|&n| (InfoHash([n; 20]), of)).collect();
        s.write(&WriteBatch {
            queue: QueueDelta {
                ended: &ended,
                added,
            },
            ..WriteBatch::default()
        })
        .unwrap();
    }

    fn entries(s: &Store) -> i64 {
        (s.connection())
            .query_row(
                "SELECT count(*) FROM settings WHERE key >= ?1 AND key < ?2",
                [ENTRY, ENTRY_END],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// An earlier build's save replaces the table and counts its write: the
    /// entries from before it are no longer the queue's. Any other write by
    /// this build keeps them.
    #[test]
    fn entries_an_older_save_replaced_are_dropped() {
        let mut s = store();
        write(&mut s, &[], &[key(1, 5), key(2, 5)]);
        s.clear_queue_holders(&[InfoHash([9; 20])]).unwrap();
        assert_eq!(s.load_fetch_queue().unwrap(), [key(1, 5), key(2, 5)]);
        // As that build's `save_fetch_queue` does it.
        s.connection()
            .execute_batch(
                "DELETE FROM fetch_queue;
                 INSERT INTO fetch_queue
                     (info_hash, source, cohort, strategy, priority, attempts, flags)
                 VALUES (zeroblob(20), 0, 7, 0, 0, 0, 0);
                 INSERT INTO settings (key, value) VALUES ('fetch_queue_writes', 1)
                 ON CONFLICT (key) DO UPDATE SET value = value + 1;",
            )
            .unwrap();
        assert_eq!(s.load_fetch_queue().unwrap(), [key(0, 7)]);
        // The next batch starts a new log.
        write(&mut s, &[], &[key(3, 8)]);
        assert_eq!(s.load_fetch_queue().unwrap(), [key(0, 7), key(3, 8)]);
        assert_eq!(entries(&s), 1);
        s.refresh_fetch_queue(&[]).unwrap();
        assert_eq!(s.load_fetch_queue().unwrap(), [key(0, 7), key(3, 8)]);
        assert_eq!(entries(&s), 0);
    }

    /// Every byte the queue keeps of its keys, table and entries.
    fn hashes(s: &Store) -> Vec<u8> {
        let mut stmt = (s.connection())
            .prepare("SELECT value FROM settings WHERE key >= ?1 AND key < ?2")
            .unwrap();
        let rows = stmt.query_map([ENTRY, ENTRY_END], |r| r.get::<_, Vec<u8>>(0));
        let mut all = rows
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .concat();
        all.extend(
            table(s.connection())
                .unwrap()
                .iter()
                .flat_map(|q| q.info_hash.0),
        );
        all
    }

    fn has(s: &Store, n: u8) -> bool {
        hashes(s).windows(20).any(|w| w == [n; 20])
    }

    /// No hash of a purged source's key is left in the queue, table or
    /// entries: not one there before, nor one a batch brings while the purge
    /// runs, is interrupted, or after it has ended.
    #[test]
    fn a_purge_leaves_no_hash_in_the_queue() {
        let mut s = store();
        let id = SourceId::new(0).unwrap();
        let other = s.register_source("other", "1", 0).unwrap();
        let theirs = QueuedKey {
            source: other,
            ..key(0x77, 5)
        };
        write(&mut s, &[], &[key(0x61, 5), key(0x62, 5), theirs]);
        s.refresh_fetch_queue(&[]).unwrap();
        write(&mut s, &[0x62], &[key(0x63, 5)]);
        s.set_source_state(id, SourceState::Disabled).unwrap();
        let mut cursor = Some(crate::unverified::PurgeCursor::START);
        while let Some(c) = cursor {
            cursor = s.purge_source(id, c, 100).unwrap().next;
            // Still ending, or found just before it was switched off.
            write(&mut s, &[0x64], &[key(0x65, 5)]);
        }
        s.finish_source_purge(id, 9).unwrap();
        write(&mut s, &[0x66], &[key(0x67, 5)]);
        for n in 0x61..=0x67 {
            assert!(!has(&s, n), "{n:#x}");
        }
        assert_eq!(s.load_fetch_queue().unwrap(), [theirs]);
    }

    /// A key that had ended under another source, then was found by the one
    /// purged, has neither's row: the first's end is counted.
    #[test]
    fn a_purged_sources_find_takes_the_rows_place() {
        type Write = fn(&Connection);
        let writes: [Write; 3] = [
            |c| fold(c).unwrap(),
            |c| refresh_with(c, &[], 0).unwrap(),
            |c| refresh_with(c, &[], 1_000).unwrap(),
        ];
        for write_queue in writes {
            let mut s = store();
            let other = s.register_source("other", "1", 0).unwrap();
            write(&mut s, &[], &[key(1, 5), key(2, 5)]);
            s.refresh_fetch_queue(&[]).unwrap();
            let theirs = QueuedKey {
                source: other,
                ..key(1, 6)
            };
            write(&mut s, &[1], &[theirs]);
            s.set_source_state(other, SourceState::Purged).unwrap();
            write_queue(s.connection());
            assert_eq!(s.load_fetch_queue().unwrap(), [key(2, 5)]);
        }
    }

    /// The same when the server is killed part-way, after any of the purge's
    /// steps or inside its last: it starts the purge over.
    #[test]
    fn a_purge_killed_part_way_and_resumed_leaves_no_hash() {
        use crate::unverified::PurgeCursor;
        let id = SourceId::new(0).unwrap();
        let open = |p: &std::path::Path| Store::open(p, StoreConfig::default()).unwrap();
        for steps in 0..6 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("s.db");
            let mut s = open(&path);
            s.register_source("feed", "1", 0).unwrap();
            write(&mut s, &[], &[key(0x61, 5), key(0x62, 5)]);
            s.refresh_fetch_queue(&[]).unwrap();
            write(&mut s, &[0x62], &[key(0x63, 5)]);
            s.set_source_state(id, SourceState::Disabled).unwrap();
            let mut cursor = Some(PurgeCursor::START);
            for _ in 0..steps {
                let Some(c) = cursor else { break };
                cursor = s.purge_source(id, c, 100).unwrap().next;
                write(&mut s, &[0x64], &[key(0x65, 5)]);
            }
            // Killed in the next step: what it had done is undone.
            let tx = s.connection().unchecked_transaction().unwrap();
            fold(&tx).unwrap();
            drop(tx);
            drop(s);
            let mut s = open(&path);
            write(&mut s, &[0x66], &[key(0x67, 5)]);
            let mut cursor = Some(PurgeCursor::START);
            while let Some(c) = cursor {
                cursor = s.purge_source(id, c, 100).unwrap().next;
            }
            s.finish_source_purge(id, 9).unwrap();
            assert!(hashes(&s).is_empty(), "killed after {steps} steps");
        }
    }

    /// The entries stay small whatever becomes of the save: a batch folds
    /// them once they're large, and where the table can't be written drops
    /// them once they're larger, with the mark, and is written itself.
    #[test]
    fn the_entries_are_bounded() {
        let mut s = store();
        let conn = &mut s.conn;
        set(conn, COUNTED, 5).unwrap();
        let size = |c: &Connection| -> i64 {
            c.query_row(
                "SELECT coalesce(sum(length(value) + 64), 0) FROM settings
                 WHERE key >= ?1 AND key < ?2",
                [ENTRY, ENTRY_END],
                |r| r.get(0),
            )
            .unwrap()
        };
        let batch = |conn: &mut Connection, n: u8| {
            let added = [key(n, 5)];
            let delta = QueueDelta {
                ended: &[],
                added: &added,
            };
            append_within(conn, &delta, 2_000).unwrap();
            fold_from(conn, 1_000);
            assert_eq!(setting(conn, SIZE).unwrap(), Some(size(conn)));
            size(conn)
        };
        assert!((0..100).all(|n| batch(conn, n) < 1_000));
        assert_eq!(load(conn).unwrap().len(), 100);
        assert_eq!(setting(conn, COUNTED).unwrap(), Some(5));
        conn.execute_batch(
            "CREATE TEMP TRIGGER t BEFORE INSERT ON main.fetch_queue
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
        let largest = (100..200).map(|n| batch(conn, n)).max().unwrap();
        assert!((1_000..2_000).contains(&largest), "{largest}");
        assert_eq!(setting(conn, COUNTED).unwrap(), Some(0));
    }

    /// Once entries were dropped, a save writes the queue it's given, with
    /// what came since. The mark stays 0 until the next start.
    #[test]
    fn a_save_after_a_drop_writes_the_whole_queue() {
        let mut s = store();
        write(&mut s, &[], &[key(1, 5), key(2, 5)]);
        s.refresh_fetch_queue(&[]).unwrap();
        set(s.connection(), COUNTED, 5).unwrap();
        // Lost with the entries: 1 ended, 3 and 4 found.
        write(&mut s, &[1], &[key(3, 6), key(4, 6)]);
        give_up(s.connection()).unwrap();
        assert_eq!(s.load_fetch_queue().unwrap(), [key(1, 5), key(2, 5)]);
        // Written since the queue was taken: 4 ended, 5 found.
        write(&mut s, &[4], &[key(5, 7)]);
        let held = QueuedKey {
            held: Some(QueueHolder {
                worker: 7,
                token: 9,
            }),
            ..key(3, 6)
        };
        s.refresh_fetch_queue(&[key(2, 5), held, key(4, 6)])
            .unwrap();
        assert_eq!(s.load_fetch_queue().unwrap(), [key(2, 5), held, key(5, 7)]);
        assert_eq!(entries(&s), 0);
        assert_eq!(setting(s.connection(), COUNTED).unwrap(), Some(0));
        // Again at the next.
        s.refresh_fetch_queue(&[key(2, 5)]).unwrap();
        assert_eq!(s.load_fetch_queue().unwrap(), [key(2, 5)]);
        // A start's queue is the counts' again, so a save adds and removes
        // no row.
        set(s.connection(), COUNTED, 6).unwrap();
        s.refresh_fetch_queue(&[key(8, 8)]).unwrap();
        assert_eq!(s.load_fetch_queue().unwrap(), [key(2, 5)]);
    }

    /// An entry that can't be read stops nothing: a read has the table
    /// alone, and any write of the queue drops the entries, with the mark.
    #[test]
    fn entries_that_cant_be_read_are_dropped() {
        type Write = fn(&mut Store);
        let writes: [Write; 5] = [
            |s| fold(s.connection()).unwrap(),
            |s| s.refresh_fetch_queue(&[]).unwrap(),
            |s| assert_eq!(s.settle_fetch_queue(4).unwrap(), None),
            |s| s.start_fetch_queue(&[], &[], &[], &[]).unwrap(),
            |s| {
                let id = SourceId::new(0).unwrap();
                s.set_source_state(id, SourceState::Disabled).unwrap();
                s.finish_source_purge(id, 9).unwrap();
                assert!(hashes(s).is_empty());
            },
        ];
        let damage = [
            "value = substr(value, 1, 40)",
            "value = CAST(x'02' || substr(value, 2) AS BLOB)",
            "value = x''",
            "value = 7",
        ];
        for damage in damage {
            for write_queue in writes {
                let mut s = store();
                write(&mut s, &[], &[key(1, 5)]);
                s.refresh_fetch_queue(&[]).unwrap();
                write(&mut s, &[1], &[key(2, 5)]);
                write(&mut s, &[], &[key(3, 5)]);
                set(s.connection(), COUNTED, 5).unwrap();
                set(s.connection(), EPOCH_FLOOR_SETTING, 5).unwrap();
                let first = format!("{ENTRY}{:016x}", 0);
                let sql = format!("UPDATE settings SET {damage} WHERE key = ?1");
                assert_eq!(s.connection().execute(&sql, [first]).unwrap(), 1);
                assert_eq!(s.load_fetch_queue().unwrap(), [key(1, 5)], "{damage}");
                assert_eq!(entries(&s), 2, "a read writes nothing");
                write_queue(&mut s);
                assert_eq!(entries(&s), 0, "{damage}");
                assert_eq!(setting(s.connection(), COUNTED).unwrap(), Some(0));
            }
        }
    }

    /// Nor does an entry whose number can't be read: torrents are stored on.
    #[test]
    fn an_entry_without_a_number_stops_no_batch() {
        for number in ["x", "ffffffffffffffff"] {
            let mut s = store();
            write(&mut s, &[], &[key(1, 5)]);
            let sql = "UPDATE settings SET key = ?1 WHERE key LIKE ?2";
            let to = [format!("{ENTRY}{number}"), format!("{ENTRY}%")];
            assert_eq!(s.connection().execute(sql, to).unwrap(), 1);
            write(&mut s, &[], &[key(2, 5)]);
            assert_eq!(setting(s.connection(), COUNTED).unwrap(), Some(0));
            write(&mut s, &[], &[key(3, 5)]);
            assert_eq!(s.load_fetch_queue().unwrap(), [key(3, 5)]);
        }
    }

    #[derive(Debug, Clone)]
    enum Op {
        Batch(Vec<u8>, Vec<u8>),
        Save(Vec<u8>, bool),
        Clear(Vec<u8>),
        Start(Vec<u8>),
    }

    fn op() -> impl Strategy<Value = Op> {
        let keys = || proptest::collection::vec(0u8..12, 0..5);
        prop_oneof![
            4 => (keys(), keys()).prop_map(|(e, a)| Op::Batch(e, a)),
            2 => (keys(), any::<bool>()).prop_map(|(k, whole)| Op::Save(k, whole)),
            1 => keys().prop_map(Op::Clear),
            1 => keys().prop_map(Op::Start),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Whatever batches, saves and starts come in whatever order, the
        /// queue is what a plain map makes of them, folded or not.
        #[test]
        fn the_queue_is_what_a_map_makes_of_it(ops in proptest::collection::vec(op(), 1..24)) {
            let mut s = store();
            let mut model = std::collections::BTreeMap::<[u8; 20], QueuedKey>::new();
            for (at, op) in ops.into_iter().enumerate() {
                let hash = |n: &u8| InfoHash([*n; 20]);
                match op {
                    Op::Batch(ended, added) => {
                        let added: Vec<_> = added.iter().map(|&n| key(n, at as i64)).collect();
                        write(&mut s, &ended, &added);
                        ended.iter().for_each(|n| { model.remove(&[*n; 20]); });
                        model.extend(added.iter().map(|k| (k.info_hash.0, *k)));
                    }
                    Op::Save(held, whole) => {
                        let token = at as u64;
                        let rows: Vec<_> = held.iter().map(|&n| QueuedKey {
                            attempts: at as u16,
                            held: Some(QueueHolder { worker: 7, token }),
                            ..key(n, 0)
                        }).collect();
                        if whole {
                            s.refresh_fetch_queue(&rows).unwrap();
                        } else {
                            refresh_with(s.connection(), &rows, 0).unwrap();
                        }
                        for (k, row) in &mut model {
                            let named = held.contains(&k[0]);
                            row.held = named.then_some(QueueHolder { worker: 7, token });
                            row.attempts = if named { at as u16 } else { row.attempts };
                        }
                        prop_assert_eq!(entries(&s), 0);
                    }
                    Op::Clear(keys) => {
                        let hashes: Vec<_> = keys.iter().map(hash).collect();
                        s.clear_queue_holders(&hashes).unwrap();
                        for n in keys {
                            if let Some(row) = model.get_mut(&[n; 20]) {
                                row.held = None;
                            }
                        }
                    }
                    Op::Start(out) => {
                        let hashes: Vec<_> = out.iter().map(hash).collect();
                        let none: [CohortCount; 0] = [];
                        s.start_fetch_queue(&hashes, &none, &[], &[]).unwrap();
                        out.iter().for_each(|n| { model.remove(&[*n; 20]); });
                        prop_assert_eq!(entries(&s), 0);
                    }
                }
                let mut is = s.load_fetch_queue().unwrap();
                is.sort_by_key(|k| k.info_hash.0);
                prop_assert_eq!(is, model.values().copied().collect::<Vec<_>>());
            }
        }
    }
}
