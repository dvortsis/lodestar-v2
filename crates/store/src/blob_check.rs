//! A one-time pass at open that brings rows an earlier build wrote to what
//! this build writes.
//!
//! It runs in batches, each its own transaction that also records how far
//! it got, so a pass that stops part-way resumes where it stopped and
//! finishes at a later open. Once finished it costs one settings read.

use rusqlite::{Connection, OptionalExtension, params};

use crate::compress::{BlobCodec, Codec};
use crate::{Error, Result, begin_write, filetree, flags};

/// The `settings` row holding the pass's progress: `done` once finished.
pub const BLOB_CHECK_KEY: &str = "store.blob_check";
const DONE: &str = "done";
/// Rows read per transaction.
const BATCH: i64 = 1024;

/// Where the pass is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Extra,
    Raw(i64),
    Files(i64),
    Done,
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
            return Ok(Stage::Extra);
        };
        if v == DONE {
            return Ok(Stage::Done);
        }
        let parse = |rest: &str| rest.parse::<i64>().ok();
        match v.split_once(':') {
            Some(("raw", n)) => parse(n).map(Stage::Raw),
            Some(("files", n)) => parse(n).map(Stage::Files),
            _ => None,
        }
        .ok_or(Error::Corrupt("unreadable blob check progress"))
    }

    fn write(self, conn: &Connection) -> Result<()> {
        let v = match self {
            Stage::Extra => return Ok(()),
            Stage::Raw(n) => format!("raw:{n}"),
            Stage::Files(n) => format!("files:{n}"),
            Stage::Done => DONE.to_string(),
        };
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![BLOB_CHECK_KEY, v],
        )?;
        Ok(())
    }
}

/// Runs the pass to the end, or does nothing once it has finished.
pub(crate) fn run(conn: &mut Connection, codec: &mut BlobCodec) -> Result<()> {
    loop {
        let tx = begin_write(conn)?;
        let next = match Stage::read(&tx)? {
            Stage::Done => return Ok(()),
            Stage::Extra => extra_batch(&tx)?,
            Stage::Raw(after) => raw_batch(&tx, codec, after)?,
            Stage::Files(after) => files_batch(&tx, codec, after)?,
        };
        next.write(&tx)?;
        tx.commit()?;
    }
}

/// Deletes the next batch of `torrent_extra` rows.
fn extra_batch(tx: &Connection) -> Result<Stage> {
    let n = tx.execute(
        "DELETE FROM torrent_extra WHERE torrent_id IN
             (SELECT torrent_id FROM torrent_extra ORDER BY torrent_id LIMIT ?1)",
        [BATCH],
    )?;
    Ok(if n == 0 { Stage::Raw(0) } else { Stage::Extra })
}

/// One archive copy and what its row holds.
struct RawRow {
    id: i64,
    raw: Vec<u8>,
    name: String,
    name_raw: Option<Vec<u8>>,
    files: Option<(i64, Option<i64>, Vec<u8>)>,
}

/// Drops the archive copies among the next batch that a commit wouldn't
/// write beside their row now ([`crate::raw_fits_row`]).
fn raw_batch(tx: &Connection, codec: &BlobCodec, after: i64) -> Result<Stage> {
    let rows: Vec<RawRow> = tx
        .prepare(
            "SELECT r.torrent_id, r.data, t.name, t.name_raw, f.codec, f.dict_id, f.data
             FROM torrent_raw r
             LEFT JOIN torrents t ON t.id = r.torrent_id
             LEFT JOIN torrent_files f ON f.torrent_id = r.torrent_id
             WHERE r.torrent_id > ?1
             ORDER BY r.torrent_id LIMIT ?2",
        )?
        .query_map(params![after, BATCH], |r| {
            let files = match r.get::<_, Option<i64>>(4)? {
                Some(c) => Some((c, r.get(5)?, r.get(6)?)),
                None => None,
            };
            Ok(RawRow {
                id: r.get(0)?,
                raw: r.get(1)?,
                name: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                name_raw: r.get(3)?,
                files,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let Some(last) = rows.last().map(|r| r.id) else {
        return Ok(Stage::Files(0));
    };
    let mut delete = tx.prepare_cached("DELETE FROM torrent_raw WHERE torrent_id = ?1")?;
    for row in &rows {
        let name = row.name_raw.as_deref().unwrap_or(row.name.as_bytes());
        let fits = row.files.as_ref().is_some_and(|(c, dict_id, data)| {
            Codec::from_id(*c)
                .is_some_and(|c| crate::raw_fits_row(codec, &row.raw, name, c, *dict_id, data))
        });
        if !fits {
            delete.execute([row.id])?;
        }
    }
    Ok(Stage::Raw(last))
}

/// Rewrites the next batch of file trees as [`crate::prepare`] now writes
/// them. Only torrents with the `SYMLINKS` flag can differ. A tree that
/// can't be read is left as it is: nothing can read it either.
fn files_batch(tx: &Connection, codec: &mut BlobCodec, after: i64) -> Result<Stage> {
    let rows: Vec<(i64, i64, Option<i64>, Vec<u8>)> = tx
        .prepare(
            "SELECT f.torrent_id, f.codec, f.dict_id, f.data
             FROM torrents t JOIN torrent_files f ON f.torrent_id = t.id
             WHERE t.id > ?1 AND t.flags & ?2 != 0
             ORDER BY t.id LIMIT ?3",
        )?
        .query_map(params![after, flags::SYMLINKS, BATCH], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let Some(last) = rows.last().map(|r| r.0) else {
        return Ok(Stage::Done);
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
    Ok(Stage::Files(last))
}
