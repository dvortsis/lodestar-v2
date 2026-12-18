//! A pass at open that holds the torrent rows' side tables to what
//! [`crate::prepare`] and a commit write: `torrent_extra` is emptied,
//! archive copies are checked as a commit checks them
//! ([`crate::raw_fits_row`]), raw names are held to the rule a commit
//! stores them under ([`crate::name_raw_ok`]), and file trees are written
//! as `prepare` writes them.
//!
//! Each open checks the torrents above a high-water mark, then moves the
//! mark to the highest id it checked. A new store's first open checks
//! every row. The pass runs in batches, each its own transaction that also
//! records how far it got, so a pass that stops part-way resumes where it
//! stopped at a later open.

use rusqlite::{Connection, OptionalExtension, params};

use crate::compress::{BlobCodec, Codec};
use crate::{Error, Result, begin_write, filetree, flags};

/// The `settings` row holding the pass's progress.
pub const BLOB_CHECK_KEY: &str = "store.blob_check";
/// Rows read per transaction.
const BATCH: i64 = 1024;

/// Where the pass is. A round checks the ids in `from + 1 ..= to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Every id up to the mark has been checked.
    Done {
        mark: i64,
    },
    Raw {
        from: i64,
        to: i64,
        after: i64,
    },
    Names {
        from: i64,
        to: i64,
        after: i64,
    },
    Files {
        to: i64,
        after: i64,
    },
    /// The archive copies alone checked, ids `after + 1 ..= to`,
    /// then back to `Done { mark }` (schema V22).
    Recheck {
        to: i64,
        after: i64,
        mark: i64,
    },
}

impl Stage {
    fn read(conn: &Connection) -> Result<Stage> {
        let v: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [BLOB_CHECK_KEY],
                |r| r.get(0),
            )
            .optional()?;
        let Some(v) = v else {
            return Ok(Stage::Done { mark: 0 });
        };
        let mut parts = v.split(':');
        let kind = parts.next();
        let nums: Option<Vec<i64>> = parts.map(|n| n.parse().ok()).collect();
        match (kind, nums.as_deref()) {
            (Some("done"), Some(&[mark])) => Some(Stage::Done { mark }),
            (Some("raw"), Some(&[from, to, after])) => Some(Stage::Raw { from, to, after }),
            (Some("names"), Some(&[from, to, after])) => Some(Stage::Names { from, to, after }),
            (Some("files"), Some(&[to, after])) => Some(Stage::Files { to, after }),
            (Some("recheck"), Some(&[to, after, mark])) => Some(Stage::Recheck { to, after, mark }),
            _ => None,
        }
        .ok_or(Error::Corrupt("unreadable blob check progress"))
    }

    fn write(self, conn: &Connection) -> Result<()> {
        let v = match self {
            Stage::Done { mark } => format!("done:{mark}"),
            Stage::Raw { from, to, after } => format!("raw:{from}:{to}:{after}"),
            Stage::Names { from, to, after } => format!("names:{from}:{to}:{after}"),
            Stage::Files { to, after } => format!("files:{to}:{after}"),
            Stage::Recheck { to, after, mark } => format!("recheck:{to}:{after}:{mark}"),
        };
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![BLOB_CHECK_KEY, v],
        )?;
        Ok(())
    }
}

/// The highest torrent id, or 0.
pub(crate) fn max_id(tx: &Connection) -> Result<i64> {
    Ok(
        tx.query_row("SELECT coalesce(max(id), 0) FROM torrents", [], |r| {
            r.get(0)
        })?,
    )
}

/// Moves the mark over rows a commit just inserted, in that commit's
/// transaction: those rows are checked as they're written. `before` is
/// [`max_id`] read in the same transaction before the inserts. The mark
/// moves only when the pass is done and nothing above the mark predates
/// the commit; otherwise the next open checks what lies above it.
pub(crate) fn advance(tx: &Connection, before: i64) -> Result<()> {
    if let Stage::Done { mark } = Stage::read(tx)?
        && mark >= before
    {
        let after = max_id(tx)?;
        if after > mark {
            Stage::Done { mark: after }.write(tx)?;
        }
    }
    Ok(())
}

/// Runs the pass to the end. Returns how many archive copies it dropped.
pub(crate) fn run(conn: &mut Connection, codec: &mut BlobCodec) -> Result<u64> {
    while extra_batch(conn)? {}
    let mut dropped = 0;
    loop {
        let tx = begin_write(conn)?;
        let next = match Stage::read(&tx)? {
            Stage::Done { mark } => {
                let top = max_id(&tx)?;
                if top <= mark {
                    // A new store records its mark once; after that an
                    // open with nothing new writes nothing.
                    if tx
                        .query_row(
                            "SELECT 1 FROM settings WHERE key = ?1",
                            [BLOB_CHECK_KEY],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_none()
                    {
                        Stage::Done { mark }.write(&tx)?;
                        tx.commit()?;
                    }
                    return Ok(dropped);
                }
                Stage::Raw {
                    from: mark,
                    to: top,
                    after: mark,
                }
            }
            Stage::Raw { from, to, after } => {
                let (last, n) = raw_batch(&tx, codec, after, to)?;
                dropped += n;
                match last {
                    Some(last) => Stage::Raw {
                        from,
                        to,
                        after: last,
                    },
                    None => Stage::Names {
                        from,
                        to,
                        after: from,
                    },
                }
            }
            Stage::Recheck { to, after, mark } => {
                let (last, n) = raw_batch(&tx, codec, after, to)?;
                dropped += n;
                match last {
                    Some(last) => Stage::Recheck {
                        to,
                        after: last,
                        mark,
                    },
                    None => Stage::Done { mark },
                }
            }
            Stage::Names { from, to, after } => names_batch(&tx, from, to, after)?,
            Stage::Files { to, after } => files_batch(&tx, codec, to, after)?,
        };
        next.write(&tx)?;
        tx.commit()?;
    }
}

/// Deletes a batch of `torrent_extra` rows, in its own transaction. False
/// once there were none.
fn extra_batch(conn: &mut Connection) -> Result<bool> {
    let tx = begin_write(conn)?;
    let n = tx.execute(
        "DELETE FROM torrent_extra WHERE torrent_id IN
             (SELECT torrent_id FROM torrent_extra ORDER BY torrent_id LIMIT ?1)",
        [BATCH],
    )?;
    tx.commit()?;
    Ok(n > 0)
}

/// One archive copy and what its row holds.
struct RawRow {
    id: i64,
    raw: Vec<u8>,
    name: Option<String>,
    name_raw: Option<(Vec<u8>, i64)>,
    legacy_enc: Option<i64>,
    flags: i64,
    files: Option<(i64, Option<i64>, Vec<u8>)>,
}

/// Drops the archive copies among the next batch, ids above `after` up
/// to `to`, that a commit wouldn't write beside their row
/// ([`crate::raw_fits_row`]), and counts them. A row with no legacy
/// encoding recorded, and not marked `REMOTE_UNVERIFIED`, is judged with
/// the one metainfo reads in its copy, where the copy derives the row
/// ([`crate::copy_legacy`]), and records it when the copy is kept.
/// Returns the last id read, `None` once there were none.
fn raw_batch(
    tx: &Connection,
    codec: &BlobCodec,
    after: i64,
    to: i64,
) -> Result<(Option<i64>, u64)> {
    let rows: Vec<RawRow> = tx
        .prepare(
            "SELECT r.torrent_id, r.data, t.name, t.name_raw, t.name_enc,
                    f.codec, f.dict_id, f.data, t.legacy_enc, t.flags
             FROM torrent_raw r
             LEFT JOIN torrents t ON t.id = r.torrent_id
             LEFT JOIN torrent_files f ON f.torrent_id = r.torrent_id
             WHERE r.torrent_id > ?1 AND r.torrent_id <= ?2
             ORDER BY r.torrent_id LIMIT ?3",
        )?
        .query_map(params![after, to, BATCH], |r| {
            let name_raw = match (r.get::<_, Option<Vec<u8>>>(3)?, r.get(4)?) {
                (Some(raw), Some(enc)) => Some((raw, enc)),
                (Some(raw), None) => Some((raw, -1)),
                _ => None,
            };
            let files = match r.get::<_, Option<i64>>(5)? {
                Some(c) => Some((c, r.get(6)?, r.get(7)?)),
                None => None,
            };
            Ok(RawRow {
                id: r.get(0)?,
                raw: r.get(1)?,
                name: r.get(2)?,
                name_raw,
                legacy_enc: r.get(8)?,
                flags: r.get::<_, Option<i64>>(9)?.unwrap_or(0),
                files,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let Some(last) = rows.last().map(|r| r.id) else {
        return Ok((None, 0));
    };
    let mut dropped = 0;
    let mut delete = tx.prepare_cached("DELETE FROM torrent_raw WHERE torrent_id = ?1")?;
    let mut record = tx.prepare_cached(
        "UPDATE torrents SET legacy_enc = ?2 WHERE id = ?1 AND legacy_enc IS NULL",
    )?;
    for row in &rows {
        let read = match (row.legacy_enc, &row.name, &row.files) {
            (None, Some(name), Some((c, dict_id, data)))
                if row.flags & crate::flags::REMOTE_UNVERIFIED == 0 =>
            {
                Codec::from_id(*c)
                    .and_then(|c| crate::copy_legacy(codec, &row.raw, name, c, *dict_id, data))
            }
            _ => None,
        };
        let legacy_enc = row.legacy_enc.or(read.map(i64::from));
        let fits = match (&row.name, &row.files) {
            (Some(name), Some((c, dict_id, data))) => {
                let name_raw = match &row.name_raw {
                    Some((raw, enc)) => match u8::try_from(*enc) {
                        Ok(enc) => Some((raw.as_slice(), enc)),
                        Err(_) => None,
                    }
                    .map(Some),
                    None => Some(None),
                };
                match (name_raw, Codec::from_id(*c)) {
                    (Some(name_raw), Some(c)) => crate::raw_fits_row(
                        codec, &row.raw, name, name_raw, legacy_enc, c, *dict_id, data,
                    ),
                    _ => false,
                }
            }
            _ => false,
        };
        if !fits {
            delete.execute([row.id])?;
            dropped += 1;
        } else if let Some(l) = read {
            record.execute(params![row.id, l])?;
        }
    }
    Ok((Some(last), dropped))
}

/// Clears the raw names among the next batch that a commit wouldn't store
/// ([`crate::name_raw_ok`]); the name stays.
fn names_batch(tx: &Connection, from: i64, to: i64, after: i64) -> Result<Stage> {
    let rows: Vec<(i64, String, Vec<u8>, Option<i64>)> = tx
        .prepare(
            "SELECT id, name, name_raw, name_enc FROM torrents
             WHERE id > ?1 AND id <= ?2 AND name_raw IS NOT NULL
             ORDER BY id LIMIT ?3",
        )?
        .query_map(params![after, to, BATCH], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let Some(last) = rows.last().map(|r| r.0) else {
        return Ok(Stage::Files { to, after: from });
    };
    let mut clear =
        tx.prepare_cached("UPDATE torrents SET name_raw = NULL, name_enc = NULL WHERE id = ?1")?;
    for (id, name, raw, enc) in &rows {
        let ok = enc
            .and_then(|e| u8::try_from(e).ok())
            .is_some_and(|e| crate::name_raw_ok(name, raw, e));
        if !ok {
            clear.execute([id])?;
        }
    }
    Ok(Stage::Names {
        from,
        to,
        after: last,
    })
}

/// Rewrites the next batch of file trees as [`crate::prepare`] writes
/// them. Only torrents with the `SYMLINKS` flag can differ. A tree that
/// can't be read is left as it is: nothing can read it either.
fn files_batch(tx: &Connection, codec: &mut BlobCodec, to: i64, after: i64) -> Result<Stage> {
    let rows: Vec<(i64, i64, Option<i64>, Vec<u8>)> = tx
        .prepare(
            "SELECT f.torrent_id, f.codec, f.dict_id, f.data
             FROM torrents t JOIN torrent_files f ON f.torrent_id = t.id
             WHERE t.id > ?1 AND t.id <= ?2 AND t.flags & ?3 != 0
             ORDER BY t.id LIMIT ?4",
        )?
        .query_map(params![after, to, flags::SYMLINKS, BATCH], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let Some(last) = rows.last().map(|r| r.0) else {
        return Ok(Stage::Done { mark: to });
    };
    let mut update = tx.prepare_cached(
        "UPDATE torrent_files SET codec = ?2, dict_id = ?3, data = ?4 WHERE torrent_id = ?1",
    )?;
    for (id, codec_id, dict_id, data) in rows {
        let Some(c) = Codec::from_id(codec_id) else {
            continue;
        };
        let Ok(raw) = codec.decompress(c, dict_id, &data) else {
            continue;
        };
        let Ok(mut tree) = filetree::decode(&raw) else {
            continue;
        };
        if tree.files.iter().all(|f| f.symlink_target.is_none()) {
            continue;
        }
        for f in &mut tree.files {
            f.symlink_target = None;
        }
        let blob = codec.compress(&filetree::encode(&tree.files, tree.encoding)?)?;
        update.execute(params![id, blob.codec as u8, blob.dict_id, blob.data])?;
    }
    Ok(Stage::Files { to, after: last })
}
