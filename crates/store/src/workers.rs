//! Worker provenance and purge-by-worker (WK-12, architecture §19.4 and
//! §19.7, plan Q10; `docs/decisions/2026-11-28-WK-12.md`).
//!
//! `torrent_worker` (V17) names the remote worker whose record wrote a
//! torrent's info-derived columns: a new row, or the partial import its
//! record upgraded. It's written in the commit's own transaction
//! ([`WriteBatch::prepared_by`](crate::WriteBatch::prepared_by),
//! [`Store::promote_from`]), so a crash can't leave a remote row the purge
//! can't find. The built-in worker (0) writes nothing.
//!
//! **Purge-by-worker** ([`Store::purge_worker_step`]) deletes those
//! torrents a bounded step at a time, each step one write transaction, so
//! WK-13's job can run it over millions of rows without holding the
//! writer up, and stop between steps. A deletion goes the way every other
//! one does:
//!
//! - `reindex_log` gets the id in the same transaction, so the search
//!   indexer drops the document;
//! - V11's `torrents_removed` trigger counts it in the rollups as removed;
//! - V12's `snapshot_torrent_deleted` trigger journals its hashes, so the
//!   snapshot purge removes it from every snapshot too (owner §2.21);
//! - its child rows go by `ON DELETE CASCADE` (files, extra, parsed
//!   record, claims, collection entries, its `torrent_worker` row), and
//!   `secure_delete` zeroes the pages (owner §2.17).
//!
//! Nothing else is touched: holds (tombstones, quarantine, `cs_hashes`
//! and the worker's floor reports, which [`Store::purge_worker_floor`]
//! removes), the fetch queue (which records no holder), the worker's
//! Insights rows ([`Store::purge_worker_rollups`], WK-13) and every
//! torrent without that worker's row.
//! A purged key stays in the have-filter, so it comes back only through
//! rediscovery, fetched and judged again by a worker in good standing.

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, Result, Store, begin_write};

/// The condition on a `torrents` row (`$id` its id, `?1` the remote flag)
/// that it's a remote worker's with no `torrent_worker` row.
macro_rules! unattributed {
    ($id:literal) => {
        concat!(
            "flags & ?1 != 0 AND NOT EXISTS (SELECT 1 FROM torrent_worker w WHERE w.torrent_id = ",
            $id,
            ")"
        )
    };
}

/// The most torrents one [`Store::purge_worker_step`] deletes: a step holds
/// the write lock for at most about 250 ms on a typical machine (measured
/// in the decisions file), since the writer's latency comes first.
pub const MAX_WORKER_PURGE_STEP: usize = 1024;

/// One worker's stored torrents, for the purge preview and Settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerTorrents {
    /// Torrents whose metadata the worker's records wrote.
    pub torrents: u64,
    /// Of those, the ones that hold a source's claims, which a purge
    /// deletes with them (a source that reports the key again stores its
    /// claims as an unverified item).
    pub with_claims: u64,
    /// Of those, owner imports the worker's record upgraded (it fetched
    /// the metadata a partial import lacked, WK-12 ruling Q3): a purge
    /// deletes the import too. Always 0 from
    /// [`Store::unattributed_remote_torrents`], where no record says.
    pub upgraded: u64,
}

/// What one [`Store::purge_worker_step`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerPurgeStep {
    /// The torrents deleted, in id order. Ids are never reused, so
    /// hot-column slots left behind are never read again.
    pub deleted: Vec<i64>,
    /// Nothing of the worker's is left: the purge is complete (until a
    /// commit records another, which WK-13's standing refuses).
    pub done: bool,
}

/// Records that `worker` prepared torrent `id`, in the commit's
/// transaction. Does nothing for the built-in worker (0) or a torrent
/// that wasn't stored. A later record of another worker replaces it: the
/// row follows whoever last wrote the info-derived columns.
pub(crate) fn record(tx: &Connection, id: Option<i64>, worker: u32) -> Result<()> {
    let Some(id) = id.filter(|_| worker != 0) else {
        return Ok(());
    };
    tx.prepare_cached(
        "INSERT INTO torrent_worker (torrent_id, worker) VALUES (?1, ?2)
         ON CONFLICT (torrent_id) DO UPDATE SET worker = excluded.worker",
    )?
    .execute(params![id, i64::from(worker)])?;
    Ok(())
}

/// Refuses a remote worker's record (`REMOTE_UNVERIFIED`, from the dict
/// or the commit) without that worker, before anything is written: every
/// row a remote worker writes after V17 is attributed, which is what makes
/// purge-by-worker reach all of them and one pass of
/// [`Store::purge_unattributed_remote_step`] complete.
pub(crate) fn check_attributed(t: &crate::PreparedTorrent<'_>, worker: u32) -> Result<()> {
    if (t.torrent.flags | t.extra_flags) & crate::flags::REMOTE_UNVERIFIED != 0 && worker == 0 {
        return Err(Error::Invalid("a remote row needs its worker"));
    }
    Ok(())
}

/// Refuses an import row (`WriteBatch::torrents`, [`Store::insert`],
/// [`Store::commit_import_batch`]) carrying `REMOTE_UNVERIFIED`, before
/// anything is written: an import names no worker, so such a row could
/// never be attributed. A remote worker's record goes through
/// `WriteBatch::prepared` with its worker.
pub(crate) fn check_import(p: &crate::Prepared, extra_flags: i64) -> Result<()> {
    if (p.flags | extra_flags) & crate::flags::REMOTE_UNVERIFIED != 0 {
        return Err(Error::Invalid(
            "an import row carried the remote-unverified bit",
        ));
    }
    Ok(())
}

impl Store {
    /// The remote worker whose record wrote torrent `id`'s metadata;
    /// `None` for the built-in worker, an import, a row from before V17,
    /// or a torrent that isn't stored.
    pub fn torrent_worker(&self, id: i64) -> Result<Option<u32>> {
        let w: Option<i64> = self
            .conn
            .prepare_cached("SELECT worker FROM torrent_worker WHERE torrent_id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?;
        w.map(|w| u32::try_from(w).map_err(|_| Error::Corrupt("worker id out of range")))
            .transpose()
    }

    /// How many torrents `worker`'s records wrote, and how many of them
    /// hold claims (see [`WorkerTorrents`]). 0 for the built-in worker.
    pub fn worker_torrents(&self, worker: u32) -> Result<WorkerTorrents> {
        let (torrents, with_claims, upgraded): (i64, i64, i64) = self
            .conn
            .prepare_cached(
                "SELECT count(*),
                        count(*) FILTER (WHERE EXISTS (
                            SELECT 1 FROM torrent_claims c WHERE c.torrent_id = w.torrent_id)),
                        count(*) FILTER (WHERE EXISTS (
                            SELECT 1 FROM torrents t
                            WHERE t.id = w.torrent_id AND t.flags & ?2 != 0))
                 FROM torrent_worker w WHERE w.worker = ?1",
            )?
            .query_row(params![i64::from(worker), crate::flags::IMPORTED], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        Ok(WorkerTorrents {
            torrents: torrents as u64,
            with_claims: with_claims as u64,
            upgraded: upgraded as u64,
        })
    }

    /// One step of purge-by-worker: deletes up to `limit` (capped at
    /// [`MAX_WORKER_PURGE_STEP`]) of the torrents `worker`'s records
    /// wrote, lowest ids first, in one write transaction (see the module
    /// docs for what goes with them). Needs no cursor: the deleted rows'
    /// `torrent_worker` rows go with them, so each step takes the next,
    /// and a purge stopped between steps carries on where it was. Running
    /// it again after it's `done` deletes nothing.
    ///
    /// `Error::Invalid` for the built-in worker (0), whose torrents have
    /// no rows: purging "worker 0" must never read as purging them.
    pub fn purge_worker_step(&mut self, worker: u32, limit: usize) -> Result<WorkerPurgeStep> {
        if worker == 0 {
            return Err(Error::Invalid("purge of the built-in worker"));
        }
        let limit = limit.clamp(1, MAX_WORKER_PURGE_STEP);
        let tx = begin_write(&mut self.conn)?;
        let ids: Vec<i64> = tx
            .prepare_cached(
                "SELECT torrent_id FROM torrent_worker WHERE worker = ?1
                 ORDER BY torrent_id LIMIT ?2",
            )?
            .query_map(params![i64::from(worker), limit as i64 + 1], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let done = ids.len() <= limit;
        let ids = &ids[..ids.len().min(limit)];
        let deleted = delete_ids(&tx, ids, None)?;
        if deleted.len() != ids.len() {
            // `ON DELETE CASCADE` keeps every row's torrent.
            return Err(Error::Corrupt("torrent_worker row without its torrent"));
        }
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(WorkerPurgeStep { deleted, done })
    }

    /// Deletes `worker`'s Insights rows (WK-13): its counters
    /// (`BY_WORKER`, metric 17) and leases (`WORKER_LEASES`, 18), dim =
    /// the worker, hourly and daily, in one write transaction. Returns the
    /// rows deleted. Other metrics' rows hold fleet totals with no worker
    /// in them and stay. The caller drops any sealed-day sums it caches.
    ///
    /// `Error::Invalid` for the built-in worker (0), whose rows are the
    /// coordinator's own.
    pub fn purge_worker_rollups(&mut self, worker: u32) -> Result<u64> {
        if worker == 0 {
            return Err(Error::Invalid("purge of the built-in worker"));
        }
        let tx = begin_write(&mut self.conn)?;
        let mut n = 0;
        for table in ["rollup_hour", "rollup_day"] {
            n += tx.execute(
                &format!("DELETE FROM {table} WHERE metric IN (?1, ?2) AND dim = ?3"),
                params![BY_WORKER, WORKER_LEASES, i64::from(worker)],
            )?;
        }
        // Recorded, so the snapshot purge drops the same rows from every
        // snapshot taken before it.
        crate::snapshots::record_purge(
            &tx,
            &format!("{}{worker}", crate::snapshots::PURGED_WORKER_KEY),
        )?;
        tx.commit()?;
        if n > 0 {
            self.scrub_wal();
        }
        Ok(n as u64)
    }

    /// Stored torrents a remote worker wrote with no record of which one:
    /// [`flags::REMOTE_UNVERIFIED`](crate::flags::REMOTE_UNVERIFIED) and no
    /// `torrent_worker` row. Only a build before V17 that ran workers
    /// (`release/v0.5.2` with "Allow workers" on) writes them; nothing
    /// after V17 does. For the purge preview. A full scan of `torrents`:
    /// read it once for the preview, not per step.
    pub fn unattributed_remote_torrents(&self) -> Result<WorkerTorrents> {
        let (torrents, with_claims): (i64, i64) = self
            .conn
            .prepare_cached(concat!(
                "SELECT count(*), count(*) FILTER (WHERE EXISTS (
                     SELECT 1 FROM torrent_claims c WHERE c.torrent_id = t.id))
                 FROM torrents t WHERE ",
                unattributed!("t.id")
            ))?
            .query_row([REMOTE], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(WorkerTorrents {
            torrents: torrents as u64,
            with_claims: with_claims as u64,
            upgraded: 0,
        })
    }

    /// One step of purging the unattributed remote torrents
    /// ([`Store::unattributed_remote_torrents`]): those with ids above
    /// `after`, lowest first, up to `limit` (capped at
    /// [`MAX_WORKER_PURGE_STEP`]), by the same deletion path as
    /// [`Store::purge_worker_step`] (index log, rollups, snapshot journal,
    /// cascades, `secure_delete`). Built-in-worker, imported and attributed
    /// rows are never touched, and a torrent WK-13's re-verification has
    /// cleared of `REMOTE_UNVERIFIED` is no longer one of them. Start at
    /// `after = 0` and pass each step's [`RemotePurgeStep::next`] on until
    /// it's `None`.
    ///
    /// **A cursor, unlike [`Store::purge_worker_step`]** (runner, a
    /// refinement of ruling 4): `torrents` has no index on `flags`, so
    /// without one every step would scan again past every kept row. It
    /// walks the primary key instead. **One pass is complete:** after V17
    /// every remote row is attributed in the transaction that writes it,
    /// so no unattributed row can appear behind the cursor; the set only
    /// shrinks.
    ///
    /// The candidates are read before the write lock is taken (that read
    /// scans `torrents`), then each is deleted only if it still
    /// qualifies, checked in the write transaction. So the lock is held for
    /// the deletes alone, and the scope is exact even if a row changed in
    /// between; one deleted or verified meanwhile is just skipped.
    pub fn purge_unattributed_remote_step(
        &mut self,
        after: i64,
        limit: usize,
    ) -> Result<RemotePurgeStep> {
        let limit = limit.clamp(1, MAX_WORKER_PURGE_STEP);
        let ids: Vec<i64> = self
            .conn
            .prepare_cached(concat!(
                "SELECT t.id FROM torrents t WHERE t.id > ?3 AND ",
                unattributed!("t.id"),
                " ORDER BY t.id LIMIT ?2"
            ))?
            .query_map(params![REMOTE, limit as i64 + 1, after], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let more = ids.len() > limit;
        let ids = &ids[..ids.len().min(limit)];
        let tx = begin_write(&mut self.conn)?;
        let deleted = delete_ids(&tx, ids, Some(REMOTE))?;
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(RemotePurgeStep {
            deleted,
            next: if more { ids.last().copied() } else { None },
        })
    }
}

/// Where a remote worker's stored row stands for re-verification (WK-13b,
/// [`Store::remote_unverified`], [`Store::settle_remote`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteRow {
    /// Stored under that hash, still `REMOTE_UNVERIFIED`, and that worker's
    /// record wrote it: the row's id.
    Pending(i64),
    /// No torrent is stored under that hash (never, or deleted since).
    NotStored,
    /// Stored, but not `REMOTE_UNVERIFIED` (verified already, or this
    /// node's own fetch wrote it).
    Verified,
    /// Stored and `REMOTE_UNVERIFIED`, but another worker's record (or none
    /// that's recorded) wrote it last, or a source's purge emptied it since.
    OtherWorker,
    /// That worker's unverified row, but `PRIVATE` or `PRIVATE_SOURCE`
    /// too: never looked up on a public network (§18.7), so never
    /// re-verified, and the bit stays.
    Private,
}

/// [`RemoteRow`] for `key` and `worker`, read in `conn`.
fn remote_row(conn: &Connection, key: &[u8; 20], worker: u32) -> Result<RemoteRow> {
    let row: Option<(i64, i64, Option<i64>)> = conn
        .prepare_cached(
            "SELECT t.id, t.flags, w.worker FROM torrents t
             LEFT JOIN torrent_worker w ON w.torrent_id = t.id
             WHERE t.info_hash = ?1",
        )?
        .query_row([&key[..]], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    Ok(match row {
        None => RemoteRow::NotStored,
        Some((_, fl, _)) if fl & REMOTE == 0 => RemoteRow::Verified,
        Some((id, fl, Some(w))) if worker != 0 && w == i64::from(worker) => {
            if fl & (crate::flags::PRIVATE | crate::flags::PRIVATE_SOURCE) != 0 {
                RemoteRow::Private
            } else if fl & crate::flags::FILES_PARTIAL != 0 {
                // A source's purge took the text out of this row since: no
                // worker's record leaves a partial one.
                RemoteRow::OtherWorker
            } else {
                RemoteRow::Pending(id)
            }
        }
        Some(_) => RemoteRow::OtherWorker,
    })
}

impl Store {
    /// Where the torrent stored under `key` stands for re-verifying
    /// `worker`'s record of it ([`RemoteRow`]). A read: nothing changes.
    pub fn remote_unverified(&self, key: &[u8; 20], worker: u32) -> Result<RemoteRow> {
        remote_row(&self.conn, key, worker)
    }

    /// Compares the row stored under `key` with `own`, what this server read
    /// of the info dict it fetched itself, and clears `REMOTE_UNVERIFIED`
    /// when they're the same ([`Settled`]). The only path that clears the
    /// bit (WK-13b). One row only: other torrents of the worker's keep the
    /// bit until each is checked.
    ///
    /// The file list is read and compared before the write lock is taken.
    /// Under it, the row must still be [`RemoteRow::Pending`] for `worker`
    /// and byte for byte what was compared; if it changed meanwhile, it's
    /// compared again. The clear logs it for reindexing in the same
    /// transaction.
    ///
    /// A hybrid's pair isn't recorded (`swarm_pairs` takes this node's own
    /// fetches only), so it stays as a remote row's does.
    pub fn settle_remote(
        &mut self,
        key: &[u8; 20],
        worker: u32,
        own: &StoredFacts,
    ) -> Result<Settled> {
        loop {
            // Whose it is and what it holds, read as one.
            let tx = self.conn.transaction()?;
            let id = match remote_row(&tx, key, worker)? {
                RemoteRow::Pending(id) => id,
                other => return Ok(Settled::Left(other)),
            };
            // Without its file list, which no commit leaves.
            let Some(row) = RemoteColumns::read(&tx, id)? else {
                return Ok(Settled::Left(RemoteRow::NotStored));
            };
            drop(tx);
            let facts = row.facts(&mut self.codec)?;
            if facts != *own {
                return Ok(Settled::Differs(Box::new(facts)));
            }
            if self.clear_remote(key, worker, id, &row)? {
                return Ok(Settled::Cleared(id));
            }
        }
    }

    /// Clears the bit on row `id` and logs it for reindexing, if it's still
    /// `worker`'s unverified one under `key` and holds `row`. Returns
    /// whether it did.
    fn clear_remote(
        &mut self,
        key: &[u8; 20],
        worker: u32,
        id: i64,
        row: &RemoteColumns,
    ) -> Result<bool> {
        let tx = begin_write(&mut self.conn)?;
        if remote_row(&tx, key, worker)? != RemoteRow::Pending(id)
            || RemoteColumns::read(&tx, id)?.as_ref() != Some(row)
        {
            return Ok(false);
        }
        tx.prepare_cached("UPDATE torrents SET flags = flags & ~?2 WHERE id = ?1")?
            .execute(params![id, REMOTE])?;
        tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
            .execute([id])?;
        tx.commit()?;
        Ok(true)
    }
}

/// What [`Store::settle_remote`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// The row is what the dict says: the bit is cleared on this row.
    Cleared(i64),
    /// It isn't: what the row says. Nothing was written.
    Differs(Box<StoredFacts>),
    /// No row of that worker's to settle (never [`RemoteRow::Pending`]).
    /// Nothing was written.
    Left(RemoteRow),
}

/// Everything a torrent's row says of its info dict, as a commit stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFacts {
    pub hashes: StoredHashes,
    pub name: String,
    /// The name's bytes and encoding id, when it isn't plain UTF-8.
    pub name_raw: Option<(Vec<u8>, u8)>,
    pub legacy_enc: Option<u8>,
    pub size: u64,
    pub piece_len: u64,
    pub piece_count: u64,
    pub file_count: u64,
    pub info_size: u64,
    /// [`flags::FROM_DICT`](crate::flags::FROM_DICT) alone.
    pub flags: i64,
    pub files: crate::FileTree,
}

impl StoredFacts {
    /// What a commit of `p`, prepared from `info`, would store.
    pub fn of(p: &crate::Prepared, info: &lodestar_metainfo::Info) -> StoredFacts {
        StoredFacts {
            hashes: StoredHashes {
                primary: p.info_hash.0,
                v2: p.info_hash_v2.map(|h| h.0),
            },
            name: p.name.clone(),
            name_raw: crate::stored_name_raw(p).map(|(raw, enc)| (raw.to_vec(), enc)),
            legacy_enc: crate::stored_legacy(p),
            size: p.size,
            piece_len: p.piece_len,
            piece_count: p.piece_count,
            file_count: p.file_count,
            info_size: p.info_size,
            flags: p.flags & crate::flags::FROM_DICT,
            files: crate::FileTree {
                encoding: info.path_encoding,
                files: crate::stored_files(info).into_owned(),
            },
        }
    }
}

/// What [`StoredFacts`] is read from, as it's stored: whether a row
/// changed is then told without reading its file list twice.
#[derive(Debug, PartialEq)]
struct RemoteColumns {
    primary: Vec<u8>,
    v2: Option<Vec<u8>>,
    name: String,
    name_raw: Option<Vec<u8>>,
    name_enc: Option<u8>,
    legacy_enc: Option<u8>,
    size: i64,
    piece_len: i64,
    piece_count: i64,
    file_count: i64,
    info_size: i64,
    flags: i64,
    /// Codec, dictionary and blob.
    files: (i64, Option<i64>, Vec<u8>),
}

impl RemoteColumns {
    /// `None` when row `id` is gone. [`Error::FileListRefused`] for a file
    /// list past the cap, before it's read.
    fn read(conn: &Connection, id: i64) -> Result<Option<RemoteColumns>> {
        let fits: Option<bool> = conn
            .prepare_cached(
                "SELECT typeof(data) = 'blob' AND length(data) <= ?2 FROM torrent_files
                 WHERE torrent_id = ?1",
            )?
            .query_row(params![id, crate::compress::MAX_STORED as i64], |r| {
                r.get(0)
            })
            .optional()?;
        match fits {
            None => return Ok(None),
            Some(false) => return Err(Error::FileListRefused),
            Some(true) => {}
        }
        Ok(conn
            .prepare_cached(
                "SELECT t.info_hash, t.info_hash_v2, t.name, t.name_raw, t.name_enc,
                        t.legacy_enc, t.size, t.piece_len, t.piece_count, t.file_count,
                        t.info_size, t.flags & ?2, f.codec, f.dict_id, f.data
                 FROM torrents t JOIN torrent_files f ON f.torrent_id = t.id
                 WHERE t.id = ?1",
            )?
            .query_row(params![id, crate::flags::FROM_DICT], |r| {
                Ok(RemoteColumns {
                    primary: r.get(0)?,
                    v2: r.get(1)?,
                    name: r.get(2)?,
                    name_raw: r.get(3)?,
                    name_enc: r.get(4)?,
                    legacy_enc: r.get(5)?,
                    size: r.get(6)?,
                    piece_len: r.get(7)?,
                    piece_count: r.get(8)?,
                    file_count: r.get(9)?,
                    info_size: r.get(10)?,
                    flags: r.get(11)?,
                    files: (r.get(12)?, r.get(13)?, r.get(14)?),
                })
            })
            .optional()?)
    }

    fn facts(&self, codec: &mut crate::compress::BlobCodec) -> Result<StoredFacts> {
        let count = |n: i64| u64::try_from(n).map_err(|_| Error::Corrupt("negative count"));
        let (c, dict, data) = &self.files;
        Ok(StoredFacts {
            hashes: StoredHashes {
                primary: <[u8; 20]>::try_from(&self.primary[..])
                    .map_err(|_| Error::Corrupt("hash length"))?,
                v2: (self.v2.as_deref())
                    .map(|v| <[u8; 32]>::try_from(v).map_err(|_| Error::Corrupt("v2 hash length")))
                    .transpose()?,
            },
            name: self.name.clone(),
            name_raw: match (&self.name_raw, self.name_enc) {
                (Some(raw), Some(enc)) => Some((raw.clone(), enc)),
                (None, None) => None,
                _ => return Err(Error::Corrupt("name_raw without name_enc")),
            },
            legacy_enc: self.legacy_enc,
            size: count(self.size)?,
            piece_len: count(self.piece_len)?,
            piece_count: count(self.piece_count)?,
            file_count: count(self.file_count)?,
            info_size: count(self.info_size)?,
            flags: self.flags,
            files: crate::local_files(codec, *c, *dict, data)?,
        })
    }
}

/// The hashes a stored torrent is kept under, as its row holds them
/// ([`Store::stored_hashes`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredHashes {
    /// Its primary hash: the v1 hash, or a pure v2 torrent's truncated
    /// v2 hash.
    pub primary: [u8; 20],
    /// Its full v2 hash, for a v2 or hybrid torrent.
    pub v2: Option<[u8; 32]>,
}

impl StoredHashes {
    /// Every hash its swarms go by: the primary, then a hybrid's
    /// truncated v2 hash when that differs.
    pub fn swarm(&self) -> Vec<[u8; 20]> {
        let mut out = vec![self.primary];
        if let Some(v2) = self.v2 {
            let mut t = [0; 20];
            t.copy_from_slice(&v2[..20]);
            if t != self.primary {
                out.push(t);
            }
        }
        out
    }
}

impl Store {
    /// The hashes row `id` is stored under, read from the row itself;
    /// `None` when no torrent has that id. A read: nothing changes.
    pub fn stored_hashes(&self, id: i64) -> Result<Option<StoredHashes>> {
        let row: Option<(Vec<u8>, Option<Vec<u8>>)> = self
            .conn
            .prepare_cached("SELECT info_hash, info_hash_v2 FROM torrents WHERE id = ?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((h, v2)) = row else { return Ok(None) };
        let primary = <[u8; 20]>::try_from(h).map_err(|_| Error::Corrupt("hash length"))?;
        let v2 = v2
            .map(|v| <[u8; 32]>::try_from(v).map_err(|_| Error::Corrupt("v2 hash length")))
            .transpose()?;
        Ok(Some(StoredHashes { primary, v2 }))
    }
}

/// What one [`Store::purge_unattributed_remote_step`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemotePurgeStep {
    /// The torrents deleted, in id order.
    pub deleted: Vec<i64>,
    /// Where the next step starts (its `after`); `None` when the pass is
    /// complete.
    pub next: Option<i64>,
}

/// `REMOTE_UNVERIFIED`, as SQL takes it.
const REMOTE: i64 = crate::flags::REMOTE_UNVERIFIED;
/// The Insights metrics keyed by worker (`lodestar_pipeline::rollups::
/// metric`): a remote worker's own counters and each worker's leases.
pub(crate) const BY_WORKER: i64 = 17;
pub(crate) const WORKER_LEASES: i64 = 18;

/// Deletes `ids` from `torrents`, each with its `reindex_log` row, in
/// `tx`; with `unattributed` set (the remote flag), only rows that still
/// qualify ([`Store::unattributed_remote_torrents`]). The ids deleted.
fn delete_ids(tx: &Connection, ids: &[i64], unattributed: Option<i64>) -> Result<Vec<i64>> {
    // Cached: the delete carries Insights' trigger (V11) and the snapshot
    // journal's (V12), which SQLite would otherwise compile again for
    // every row.
    let mut delete = match unattributed {
        None => tx.prepare_cached("DELETE FROM torrents WHERE id = ?2 AND ?1 IS NULL")?,
        Some(_) => tx.prepare_cached(concat!(
            "DELETE FROM torrents WHERE id = ?2 AND ",
            unattributed!("?2")
        ))?,
    };
    let mut log = tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
    let mut deleted = Vec::with_capacity(ids.len());
    let mut gone = Vec::new();
    for &id in ids {
        let hashes = crate::pair_use::hashes_of(tx, id)?;
        if delete.execute(params![unattributed, id])? == 1 {
            log.execute([id])?;
            deleted.push(id);
            gone.extend(hashes);
        }
    }
    crate::pair_use::forget(tx, &gone)?;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open_in_memory(crate::StoreConfig::default()).unwrap()
    }

    fn torrent(s: &Store, id: i64) {
        s.conn
            .execute(
                "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at, sources)
                 VALUES (?1, randomblob(20), 'n', 1, 16384, 1, 1, 100, 0, 0, 0, 0, 1)",
                [id],
            )
            .unwrap();
    }

    #[test]
    fn the_built_in_worker_records_nothing() {
        let s = store();
        torrent(&s, 1);
        record(&s.conn, Some(1), 0).unwrap();
        record(&s.conn, None, 7).unwrap();
        let n: i64 = s
            .conn
            .query_row("SELECT count(*) FROM torrent_worker", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(s.torrent_worker(1).unwrap(), None);
    }

    #[test]
    fn a_later_record_replaces_the_worker() {
        let s = store();
        torrent(&s, 1);
        record(&s.conn, Some(1), 7).unwrap();
        record(&s.conn, Some(1), u32::MAX).unwrap();
        assert_eq!(s.torrent_worker(1).unwrap(), Some(u32::MAX));
    }

    #[test]
    fn the_schema_refuses_worker_zero_and_orphans() {
        let s = store();
        torrent(&s, 1);
        let zero = s.conn.execute(
            "INSERT INTO torrent_worker (torrent_id, worker) VALUES (1, 0)",
            [],
        );
        assert!(zero.is_err(), "CHECK refuses 0");
        let big = s.conn.execute(
            "INSERT INTO torrent_worker (torrent_id, worker) VALUES (1, 4294967296)",
            [],
        );
        assert!(big.is_err(), "CHECK refuses ids past u32");
        let orphan = s.conn.execute(
            "INSERT INTO torrent_worker (torrent_id, worker) VALUES (2, 7)",
            [],
        );
        assert!(orphan.is_err(), "the foreign key refuses a missing torrent");
    }

    /// The bit is cleared only on the row as it was read: one that changed
    /// since, in anything a check reads, keeps it.
    #[test]
    fn a_row_changed_since_it_was_read_keeps_the_bit() {
        for (sql, clears) in [
            ("UPDATE torrents SET last_seen_at = 9 WHERE id = 1", true),
            ("UPDATE torrents SET name = 'm' WHERE id = 1", false),
            ("UPDATE torrents SET size = 2 WHERE id = 1", false),
            ("UPDATE torrent_files SET data = x'01'", false),
            ("UPDATE torrent_worker SET worker = 8", false),
            ("DELETE FROM torrents WHERE id = 1", false),
        ] {
            let mut s = store();
            torrent(&s, 1);
            record(&s.conn, Some(1), 7).unwrap();
            s.conn
                .execute("UPDATE torrents SET flags = ?1", [REMOTE])
                .unwrap();
            s.conn
                .execute("INSERT INTO torrent_files VALUES (1, 0, NULL, x'00')", [])
                .unwrap();
            let row = RemoteColumns::read(&s.conn, 1).unwrap().unwrap();
            let key = <[u8; 20]>::try_from(&row.primary[..]).unwrap();
            s.conn.execute(sql, []).unwrap();
            assert_eq!(s.clear_remote(&key, 7, 1, &row).unwrap(), clears, "{sql}");
            let marked: i64 = s
                .conn
                .query_row(
                    "SELECT count(*) FROM torrents WHERE flags & ?1 != 0",
                    [REMOTE],
                    |r| r.get(0),
                )
                .unwrap();
            let there = !sql.starts_with("DELETE");
            assert_eq!(marked, i64::from(there && !clears), "{sql}");
        }
    }

    #[test]
    fn purging_worker_zero_is_refused() {
        let mut s = store();
        assert!(matches!(s.purge_worker_step(0, 10), Err(Error::Invalid(_))));
    }

    #[test]
    fn steps_are_bounded_and_say_when_done() {
        let mut s = store();
        for id in 1..=5 {
            torrent(&s, id);
            record(&s.conn, Some(id), 7).unwrap();
        }
        let a = s.purge_worker_step(7, 2).unwrap();
        assert_eq!((a.deleted, a.done), (vec![1, 2], false));
        let b = s.purge_worker_step(7, 2).unwrap();
        assert_eq!((b.deleted, b.done), (vec![3, 4], false));
        let c = s.purge_worker_step(7, 2).unwrap();
        assert_eq!((c.deleted, c.done), (vec![5], true));
        let d = s.purge_worker_step(7, 2).unwrap();
        assert_eq!((d.deleted, d.done), (vec![], true));
        // An exact fit says done on its own step.
        for id in 6..=7 {
            torrent(&s, id);
            record(&s.conn, Some(id), 7).unwrap();
        }
        let e = s.purge_worker_step(7, 2).unwrap();
        assert_eq!((e.deleted, e.done), (vec![6, 7], true));
        // A limit of 0 still makes progress.
        torrent(&s, 8);
        record(&s.conn, Some(8), 7).unwrap();
        assert_eq!(s.purge_worker_step(7, 0).unwrap().deleted, vec![8]);
    }

    #[test]
    fn upgraded_imports_are_counted() {
        let s = store();
        for id in 1..=3 {
            torrent(&s, id);
            record(&s.conn, Some(id), 7).unwrap();
        }
        s.conn
            .execute(
                "UPDATE torrents SET flags = ?1 WHERE id = 2",
                [crate::flags::IMPORTED],
            )
            .unwrap();
        let t = s.worker_torrents(7).unwrap();
        assert_eq!((t.torrents, t.upgraded), (3, 1));
        assert_eq!(s.worker_torrents(8).unwrap(), WorkerTorrents::default());
    }

    #[test]
    fn rollup_purge_takes_only_that_workers_rows() {
        let mut s = store();
        let row = |table: &str, metric: i64, dim: i64| {
            s.conn
                .execute(
                    &format!("INSERT INTO {table} VALUES (1, ?1, ?2, 0, 5)"),
                    params![metric, dim],
                )
                .unwrap();
        };
        for table in ["rollup_hour", "rollup_day"] {
            row(table, BY_WORKER, 7);
            row(table, WORKER_LEASES, 7);
            // Another worker's, the built-in worker's, and a fleet metric
            // whose dim happens to be 7.
            row(table, WORKER_LEASES, 8);
            row(table, WORKER_LEASES, 0);
            row(table, 4, 7);
        }
        assert!(matches!(s.purge_worker_rollups(0), Err(Error::Invalid(_))));
        assert_eq!(s.purge_worker_rollups(7).unwrap(), 4);
        assert_eq!(s.purge_worker_rollups(7).unwrap(), 0);
        for table in ["rollup_hour", "rollup_day"] {
            let left: i64 = s
                .conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(left, 3, "{table}");
        }
    }
}
