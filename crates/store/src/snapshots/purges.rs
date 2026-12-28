//! Source, tier and worker purges applied to snapshots (`super`), and to a
//! rollback's copy (`super::purge_for_restore`).
//!
//! The live store records each purge in `settings`: a source's
//! (`sources.purged.<plugin>`, by `Store::finish_source_purge`), a network
//! tier's ([`PURGED_NETWORK_KEY`], by `Store::purge_network`) and a remote
//! worker's Insights rows' ([`PURGED_WORKER_KEY`], by
//! `Store::purge_worker_rollups`), each with when. A snapshot taken before
//! one (less [`super::TAKEN_MARGIN`]) gets the same purge, matched to the
//! tables and columns its schema holds:
//!
//! - **a source**: its unverified items (deleted when only it found them,
//!   else kept without it, as the live purge keeps them), its claims, its
//!   torrents (deleted when only it found them, else kept without its bit,
//!   naming a remaining first source), its import records (candidates but
//!   for a private one, kept by hash and privacy; memberships; an import's
//!   marks, and the import's text where its info is unknown), its plugin
//!   state, its queued keys, its Insights rows by source, and the records
//!   `super::scrub_source` drops;
//! - **a tier**: its unverified items;
//! - **a worker**: its Insights rows (`BY_WORKER` and `WORKER_LEASES`);
//! - **an import job**: its waiting records ([`imports`]).
//!
//! A marker in the snapshot records each as done (`snapshot.*_purged.*`),
//! and a cursor where a source's stopped ([`SCRUBBING_KEY`]), so a pass cut
//! short goes on from there. The work goes in chunks of [`CHUNK`] rows,
//! each its own transaction, so no one transaction holds a large
//! snapshot's write lock for long, and every step can be run again with
//! the same result. The live records go into the snapshot too, so a store
//! rolled back to it goes on purging the others.
//!
//! These are `settings` keys, so a build that predates them ignores them.

use std::time::Instant;

use rusqlite::{Connection, OptionalExtension, params};

use crate::pair_use::forget_in_copy;

use super::imports::{self, JobKey, REMOVED_KEY};
use super::{Raw, TAKEN_MARGIN, has_table};
use crate::Result;
use crate::import::{Completeness, Privacy, Verification, repair};

/// When a tier's purge last ran: this, then the network's code.
pub(crate) const PURGED_NETWORK_KEY: &str = "networks.purged.";
/// When a remote worker's Insights rows were purged: this, then its id.
pub(crate) const PURGED_WORKER_KEY: &str = "workers.purged.";
/// The lowest worker id the cluster may issue next, written by a restore:
/// past every id the store it replaced had issued. An integer, outside
/// `cluster.`, whose rows the coordinator reads all as its own;
/// `lodestar_cluster` names it too, and its restore tests hold the two
/// to the same key.
pub(crate) const NEXT_WORKER_FLOOR_KEY: &str = "workers.next_floor";
/// The coordinator's next worker id (`lodestar_cluster`'s, as text).
pub(super) const NEXT_WORKER_KEY: &str = "cluster.next_worker";
/// In a snapshot: when the purge it has done ran, by kind: this, then
/// the plugin, network or worker.
const SCRUBBED_KEY: &str = "snapshot.source_purged.";
const NETWORK_DONE_KEY: &str = "snapshot.network_purged.";
const WORKER_DONE_KEY: &str = "snapshot.worker_purged.";
/// In a snapshot: where a source purge under way stopped, this, then the
/// plugin; the value is `<stage> <last id>`.
const SCRUBBING_KEY: &str = "snapshot.source_purging.";
/// Rows per transaction.
pub(crate) const CHUNK: usize = 50_000;
/// The hourly pass's time for these purges, across its snapshots.
pub(crate) const PASS_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// [`PASS_BUDGET`], or a test's own.
pub(super) fn budget() -> std::time::Duration {
    #[cfg(test)]
    if let Some(own) = BUDGET.get() {
        return own;
    }
    PASS_BUDGET
}

#[cfg(test)]
thread_local! {
    /// Tests: a pass's budget on this thread.
    pub(super) static BUDGET: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

/// Records a purge under `key` in `conn` (the live store's transaction),
/// with the time it ran: the later of it and any recorded one.
pub(crate) fn record_purge(conn: &Connection, key: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO settings (key, value) VALUES (?1, unixepoch())
         ON CONFLICT (key) DO UPDATE SET value = max(value, excluded.value)",
    )?
    .execute([key])?;
    Ok(())
}

/// The tier and worker purges a store records, the source purges it
/// has begun and not ended (`sources.purging.<plugin>`), and the lowest
/// worker id it may issue next.
#[derive(Debug, Default)]
pub(crate) struct Records {
    pub(crate) networks: Vec<(i64, i64)>,
    pub(crate) workers: Vec<(i64, i64)>,
    pub(crate) begun: Vec<(String, i64)>,
    /// Import jobs removed, with when ([`imports`]).
    pub(crate) imports: Vec<(JobKey, i64)>,
    /// Past every worker id the store issued: the highest of its next id,
    /// its own floor (a restored store whose cluster never ran) and every
    /// purged worker's id plus one. `None` when it holds none of them.
    pub(crate) next_floor: Option<i64>,
}

impl Records {
    pub(crate) fn read(conn: &Connection) -> rusqlite::Result<Records> {
        if !has_table(conn, "settings")? {
            return Ok(Records::default());
        }
        let workers = keyed(conn, PURGED_WORKER_KEY)?;
        let next_floor = [
            integer_setting(conn, NEXT_WORKER_KEY)?,
            integer_setting(conn, NEXT_WORKER_FLOOR_KEY)?,
            workers.iter().map(|&(w, _)| w.saturating_add(1)).max(),
        ]
        .into_iter()
        .flatten()
        .max();
        Ok(Records {
            networks: keyed(conn, PURGED_NETWORK_KEY)?,
            workers,
            begun: named(conn, crate::sources::PURGING_KEY)?,
            imports: named(conn, REMOVED_KEY)?
                .into_iter()
                .filter_map(|(job, at)| Some((JobKey::parse(&job)?, at)))
                .collect(),
            next_floor,
        })
    }
}

/// A setting holding a whole number, as an integer or as its text; `None`
/// for anything else.
pub(super) fn integer_setting(conn: &Connection, key: &str) -> rusqlite::Result<Option<i64>> {
    let value = conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            Ok(Raw::from(r.get_ref(0)?))
        })
        .optional()?;
    Ok(match value {
        Some(Raw::Integer(n)) => Some(n),
        Some(text) => text.text().and_then(|t| t.parse().ok()),
        None => None,
    })
}

/// `prefix<name>` settings with integer values, as `(name, value)`.
fn named(conn: &Connection, prefix: &str) -> rusqlite::Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT substr(key, ?2 + 1), value FROM settings
         WHERE substr(key, 1, ?2) = ?1 AND typeof(value) = 'integer'",
    )?;
    let rows = stmt.query_map(params![prefix, prefix.chars().count() as i64], |r| {
        // A name that isn't UTF-8 is none of the program's.
        let name = r.get_ref(0)?.as_str().ok().map(str::to_owned);
        Ok((name, r.get::<_, i64>(1)?))
    })?;
    let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(name, at)| Some((name?, at)))
        .collect())
}

/// `prefix<n>` settings with integer values, as `(n, value)`.
fn keyed(conn: &Connection, prefix: &str) -> rusqlite::Result<Vec<(i64, i64)>> {
    let rows = named(conn, prefix)?;
    Ok(rows
        .into_iter()
        .filter_map(|(n, at)| Some((n.parse().ok()?, at)))
        .collect())
}

/// A purge a snapshot is due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Due<'a> {
    Source {
        plugin: &'a str,
        at: i64,
    },
    Network {
        network: i64,
        at: i64,
    },
    Worker {
        worker: i64,
        at: i64,
    },
    /// An import job whose removal the live store records.
    Import {
        job: JobKey,
        at: i64,
    },
    /// One it has nothing left of, to look for there.
    ImportGone {
        job: JobKey,
    },
}

/// The purges the snapshot on `conn` is due: those recorded after it was
/// taken (less the margin; every one when its time isn't known) that it
/// doesn't hold as done; and the import jobs to look for in `live`.
pub(crate) fn due<'a>(
    conn: &Connection,
    live: Option<&Connection>,
    sources: &'a [(String, i64)],
    records: &Records,
    taken_at: Option<i64>,
) -> Result<Vec<Due<'a>>> {
    let before = |at: i64| taken_at.is_none_or(|t| at >= t.saturating_sub(TAKEN_MARGIN));
    let mut out = Vec::new();
    if !has_table(conn, "settings")? {
        return Ok(out);
    }
    let held = |key: String| -> rusqlite::Result<Option<i64>> {
        conn.prepare_cached("SELECT value FROM settings WHERE key = ?1")?
            .query_row([key], |r| r.get::<_, i64>(0))
            .optional()
    };
    for (plugin, at) in sources {
        if before(*at) && held(format!("{SCRUBBED_KEY}{plugin}"))?.is_none_or(|h| h < *at) {
            out.push(Due::Source { plugin, at: *at });
        }
    }
    for &(network, at) in &records.networks {
        if before(at) && held(format!("{NETWORK_DONE_KEY}{network}"))?.is_none_or(|h| h < at) {
            out.push(Due::Network { network, at });
        }
    }
    for &(worker, at) in &records.workers {
        if before(at) && held(format!("{WORKER_DONE_KEY}{worker}"))?.is_none_or(|h| h < at) {
            out.push(Due::Worker { worker, at });
        }
    }
    out.extend(imports::due(conn, live, records, before)?);
    Ok(out)
}

/// When to stop: after `chunks` transactions, or past `deadline`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Stop {
    pub(crate) chunks: Option<usize>,
    pub(crate) deadline: Option<Instant>,
}

/// Applies `due` to the snapshot on `conn`, chunk by chunk, until done or
/// `stop`. Returns whether any is left for the next pass. `live` is the
/// live store, asked which pairs its holds and lists reach.
pub(crate) fn apply(
    conn: &mut Connection,
    live: Option<&Connection>,
    due: &[Due<'_>],
    chunk: usize,
    stop: Stop,
) -> Result<bool> {
    let mut used = 0usize;
    let mut out_of_time = || {
        used += 1;
        stop.chunks.is_some_and(|c| used > c) || stop.deadline.is_some_and(|d| Instant::now() >= d)
    };
    for d in due {
        loop {
            if out_of_time() {
                return Ok(true);
            }
            let tx = crate::begin_write(conn)?;
            let done = match d {
                Due::Source { plugin, at } => source_chunk(&tx, live, plugin, *at, chunk)?,
                Due::Network { network, at } => network_chunk(&tx, *network, *at, chunk)?,
                Due::Worker { worker, at } => worker_rows(&tx, *worker, *at)?,
                Due::Import { job, at } => imports::removed_chunk(&tx, live, *job, *at, chunk)?,
                Due::ImportGone { job } => imports::gone_chunk(&tx, live, *job, chunk)?,
            };
            tx.commit()?;
            if done {
                break;
            }
        }
    }
    Ok(false)
}

/// Those of `keys` that are swarm hashes.
fn hashes(keys: &[Vec<u8>]) -> Vec<[u8; 20]> {
    (keys.iter())
        .filter_map(|k| <[u8; 20]>::try_from(&k[..]).ok())
        .collect()
}

/// One chunk of a tier's purge; whether it's done (and marked).
fn network_chunk(tx: &Connection, network: i64, at: i64, chunk: usize) -> Result<bool> {
    if has_table(tx, "unverified_items")? {
        let n = tx
            .prepare_cached(
                "DELETE FROM unverified_items WHERE id IN
                     (SELECT id FROM unverified_items WHERE network = ?1 LIMIT ?2)",
            )?
            .execute(params![network, chunk as i64])?;
        if n == chunk {
            return Ok(false);
        }
    }
    record(tx, &format!("{PURGED_NETWORK_KEY}{network}"), at)?;
    record(tx, &format!("{NETWORK_DONE_KEY}{network}"), at)?;
    Ok(true)
}

/// A worker's Insights rows, its record and the marker; always done.
fn worker_rows(tx: &Connection, worker: i64, at: i64) -> Result<bool> {
    for table in ["rollup_hour", "rollup_day"] {
        if has_table(tx, table)? {
            for metric in [crate::workers::BY_WORKER, crate::workers::WORKER_LEASES] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE metric = ?1 AND dim = ?2"),
                    params![metric, worker],
                )?;
            }
        }
    }
    record(tx, &format!("{PURGED_WORKER_KEY}{worker}"), at)?;
    record(tx, &format!("{WORKER_DONE_KEY}{worker}"), at)?;
    Ok(true)
}

/// Sets `key` to at least `at`.
pub(super) fn record(tx: &Connection, key: &str, at: i64) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = max(value, excluded.value)",
    )?
    .execute(params![key, at])?;
    Ok(())
}

/// The stages of a source's purge in a snapshot, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Unverified = 0,
    Claims = 1,
    Torrents = 2,
    Candidates = 3,
    Memberships = 4,
    Rest = 5,
}

impl Stage {
    fn from(n: i64) -> Stage {
        match n {
            0 => Stage::Unverified,
            1 => Stage::Claims,
            2 => Stage::Torrents,
            3 => Stage::Candidates,
            4 => Stage::Memberships,
            _ => Stage::Rest,
        }
    }

    fn next(self) -> Stage {
        Stage::from(self as i64 + 1)
    }
}

/// What a snapshot's schema holds, read once per chunk.
struct Schema {
    items: bool,
    claims: bool,
    parser_ver: bool,
    sources: bool,
    first_source: bool,
    imports: bool,
    legacy_enc: bool,
    /// Of `torrent_files`, `torrent_parsed`, `torrent_extra` and
    /// `torrent_raw`, those it has.
    derived: Vec<&'static str>,
}

impl Schema {
    fn read(tx: &Connection) -> Result<Schema> {
        let mut derived = Vec::new();
        for table in [
            "torrent_files",
            "torrent_parsed",
            "torrent_extra",
            "torrent_raw",
        ] {
            if has_table(tx, table)? {
                derived.push(table);
            }
        }
        Ok(Schema {
            items: has_table(tx, "unverified_items")?
                && has_column(tx, "unverified_items", "sources")?,
            claims: has_table(tx, "torrent_claims")?,
            parser_ver: has_table(tx, "torrent_parsed")?
                && has_column(tx, "torrent_parsed", "parser_ver")?,
            sources: has_column(tx, "torrents", "sources")?,
            first_source: has_column(tx, "torrents", "first_source")?,
            imports: has_table(tx, "import_jobs")?
                && has_table(tx, "import_sources")?
                && has_table(tx, "import_candidates")?
                && has_table(tx, "import_membership")?
                && has_table(tx, "import_quality")?,
            legacy_enc: has_column(tx, "torrents", "legacy_enc")?,
            derived,
        })
    }
}

/// One chunk of `plugin`'s purge (recorded live at `at`); whether it's
/// done, marker and all.
fn source_chunk(
    tx: &Connection,
    live: Option<&Connection>,
    plugin: &str,
    at: i64,
    chunk: usize,
) -> Result<bool> {
    let id: Option<i64> = if has_table(tx, "sources")? {
        tx.query_row("SELECT id FROM sources WHERE plugin = ?1", [plugin], |r| {
            r.get(0)
        })
        .optional()?
    } else {
        None
    };
    // A snapshot that never registered it holds nothing of it but the
    // records `scrub_source` drops.
    let Some(id) = id else {
        finish(tx, plugin, at)?;
        return Ok(true);
    };
    let bit = 1i64 << id;
    let schema = Schema::read(tx)?;
    let cursor_key = format!("{SCRUBBING_KEY}{plugin}");
    let (stage, after) = tx
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [&cursor_key],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|v| {
            let (s, a) = v.split_once(' ')?;
            Some((Stage::from(s.parse().ok()?), a.parse::<i64>().ok()?))
        })
        .unwrap_or((Stage::Unverified, i64::MIN));
    let last = match stage {
        Stage::Unverified => unverified(tx, live, &schema, (id, bit), after, chunk)?,
        Stage::Claims => claims(tx, &schema, id, chunk)?,
        Stage::Torrents => torrents(tx, live, &schema, (id, bit), after, chunk)?,
        Stage::Candidates => candidates(tx, live, &schema, plugin, after, chunk)?,
        Stage::Memberships => memberships(tx, &schema, plugin, chunk)?,
        Stage::Rest => {
            rest(tx, id)?;
            finish(tx, plugin, at)?;
            tx.execute("DELETE FROM settings WHERE key = ?1", [&cursor_key])?;
            return Ok(true);
        }
    };
    let (stage, after) = match last {
        Some(last) => (stage, last),
        None => (stage.next(), i64::MIN),
    };
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![cursor_key, format!("{} {after}", stage as i64)],
    )?;
    Ok(false)
}

/// The source's records (`super::scrub_source`) and the marker.
fn finish(tx: &Connection, plugin: &str, at: i64) -> Result<()> {
    super::scrub_source(tx, plugin, at)?;
    record(tx, &format!("{SCRUBBED_KEY}{plugin}"), at)
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2",
            [table, column],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The lowest source in `sources`, if any.
fn remaining(sources: i64) -> Option<i64> {
    (sources != 0).then(|| i64::from(sources.trailing_zeros()))
}

/// Where a page ended: its last id when full, else `None` (the stage is
/// done).
pub(super) fn page_end<T>(rows: &[T], chunk: usize, id: impl Fn(&T) -> i64) -> Option<i64> {
    (rows.len() == chunk)
        .then(|| rows.last().map(&id))
        .flatten()
}

/// A page of unverified items, as the live purge's first stage: the last
/// id read, or `None` when the stage is done.
fn unverified(
    tx: &Connection,
    live: Option<&Connection>,
    schema: &Schema,
    (id, bit): (i64, i64),
    after: i64,
    chunk: usize,
) -> Result<Option<i64>> {
    if !schema.items {
        return Ok(None);
    }
    let rows: Vec<(i64, i64, i64)> = tx
        .prepare_cached(
            "SELECT id, sources, source_id FROM unverified_items
             WHERE id > ?1 ORDER BY id LIMIT ?2",
        )?
        .query_map(params![after, chunk as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut gone: Vec<Vec<u8>> = Vec::new();
    let mut key = tx.prepare_cached("SELECT key FROM unverified_items WHERE id = ?1")?;
    let mut delete = tx.prepare_cached("DELETE FROM unverified_items WHERE id = ?1")?;
    let mut disown = tx.prepare_cached(
        "UPDATE unverified_items
         SET sources = ?2, source_id = ?3, claims = NULL, flags = flags & ~2
         WHERE id = ?1",
    )?;
    let mut clear = tx.prepare_cached("UPDATE unverified_items SET sources = ?2 WHERE id = ?1")?;
    for &(item, sources, owner) in &rows {
        if sources & bit == 0 {
            continue;
        }
        let rest = sources & !bit;
        match remaining(rest) {
            None => {
                gone.push(key.query_row([item], |r| r.get(0))?);
                delete.execute([item])?
            }
            Some(first) if owner == id => disown.execute(params![item, rest, first])?,
            Some(_) => clear.execute(params![item, rest])?,
        };
    }
    forget_in_copy(tx, live, &hashes(&gone))?;
    Ok(page_end(&rows, chunk, |r| r.0))
}

/// A chunk of its claims; `Some` while any may be left. A torrent that
/// loses one is derived again, and the classifier's generation moves.
fn claims(tx: &Connection, schema: &Schema, id: i64, chunk: usize) -> Result<Option<i64>> {
    if !schema.claims {
        return Ok(None);
    }
    let lost: Vec<i64> = tx
        .prepare_cached(
            "DELETE FROM torrent_claims WHERE rowid IN
                 (SELECT rowid FROM torrent_claims WHERE source_id = ?1 LIMIT ?2)
             RETURNING torrent_id",
        )?
        .query_map(params![id, chunk as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !lost.is_empty() {
        rederive(tx, schema, &lost)?;
    }
    Ok((lost.len() == chunk).then_some(i64::MIN))
}

/// Marks `ids` to be derived again, and moves the classifier's generation.
fn rederive(tx: &Connection, schema: &Schema, ids: &[i64]) -> Result<()> {
    if schema.parser_ver {
        let mut mark =
            tx.prepare_cached("UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id = ?1")?;
        for id in ids {
            mark.execute([id])?;
        }
    }
    crate::rules::bump_class_gen(tx)?;
    Ok(())
}

/// A page of torrents: deleted when only it found them, else kept without
/// its bit, naming a remaining first source.
fn torrents(
    tx: &Connection,
    live: Option<&Connection>,
    schema: &Schema,
    (id, bit): (i64, i64),
    after: i64,
    chunk: usize,
) -> Result<Option<i64>> {
    if !schema.sources {
        return Ok(None);
    }
    let rows: Vec<(i64, i64, Option<i64>)> = tx
        .prepare_cached(if schema.first_source {
            "SELECT id, sources, first_source FROM torrents WHERE id > ?1 ORDER BY id LIMIT ?2"
        } else {
            "SELECT id, sources, NULL FROM torrents WHERE id > ?1 ORDER BY id LIMIT ?2"
        })?
        .query_map(params![after, chunk as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut delete = tx.prepare_cached("DELETE FROM torrents WHERE id = ?1")?;
    let mut clear = tx.prepare_cached("UPDATE torrents SET sources = ?2 WHERE id = ?1")?;
    let mut gone = Vec::new();
    for &(t, sources, first) in &rows {
        let rest = sources & !bit;
        if sources & bit != 0 && rest == 0 {
            gone.extend(crate::pair_use::hashes_of(tx, t)?);
            delete.execute([t])?;
            continue;
        }
        if sources & bit != 0 {
            clear.execute(params![t, rest])?;
        }
        if first == Some(id) {
            tx.prepare_cached("UPDATE torrents SET first_source = ?2 WHERE id = ?1")?
                .execute(params![t, remaining(rest)])?;
        }
    }
    forget_in_copy(tx, live, &gone)?;
    Ok(page_end(&rows, chunk, |r| r.0))
}

/// The ids of `plugin`'s import jobs, as SQL over `?1`.
const JOBS_OF: &str = "(SELECT j.id FROM import_jobs j JOIN import_sources s ON s.id = j.source
     WHERE s.adapter = ?1)";

/// A page of its jobs' candidates: deleted, but for a private one, kept by
/// hash and privacy without its job's text.
fn candidates(
    tx: &Connection,
    live: Option<&Connection>,
    schema: &Schema,
    plugin: &str,
    after: i64,
    chunk: usize,
) -> Result<Option<i64>> {
    if !schema.imports {
        return Ok(None);
    }
    let rows: Vec<(i64, i64)> = tx
        .prepare_cached(&format!(
            "SELECT id, privacy FROM import_candidates
             WHERE job IN {JOBS_OF} AND id > ?2 ORDER BY id LIMIT ?3"
        ))?
        .query_map(params![plugin, after, chunk as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut strip =
        tx.prepare_cached("UPDATE import_candidates SET name = NULL, size = NULL WHERE id = ?1")?;
    let mut delete = tx.prepare_cached(
        "DELETE FROM import_candidates WHERE id = ?1 RETURNING hash, substr(hash_v2, 1, 20)",
    )?;
    let mut gone = Vec::new();
    for &(c, privacy) in &rows {
        if privacy == Privacy::Private.code() {
            strip.execute([c])?;
        } else {
            gone.extend(delete.query_row([c], crate::import::candidate_hashes)?);
        }
    }
    forget_in_copy(tx, live, &gone)?;
    Ok(page_end(&rows, chunk, |r| r.0))
}

/// A chunk of its jobs' memberships, by job then torrent, as the live
/// purge reads them: each goes as it's read, and a torrent no other job
/// holds loses the import's marks. `Some` while any may be left.
fn memberships(
    tx: &Connection,
    schema: &Schema,
    plugin: &str,
    chunk: usize,
) -> Result<Option<i64>> {
    if !schema.imports {
        return Ok(None);
    }
    let rows: Vec<(i64, i64)> = tx
        .prepare_cached(&format!(
            "SELECT job, torrent_id FROM import_membership
             WHERE job IN {JOBS_OF} ORDER BY job, torrent_id LIMIT ?2"
        ))?
        .query_map(params![plugin, chunk as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut forget =
        tx.prepare_cached("DELETE FROM import_membership WHERE job = ?1 AND torrent_id = ?2")?;
    let mut held = tx.prepare_cached("SELECT 1 FROM import_membership WHERE torrent_id = ?1")?;
    let mut reset = Vec::new();
    for &(job, t) in &rows {
        forget.execute(params![job, t])?;
        if !held.exists([t])? && release(tx, schema, t)? {
            reset.push(t);
        }
    }
    if !reset.is_empty() {
        rederive(tx, schema, &reset)?;
    }
    Ok((rows.len() == chunk).then_some(i64::MIN))
}

/// Clears torrent `t`'s import marks; for one whose info the import alone
/// vouched for, the import's text too, as an import whose info is unknown.
/// Whether it was reset so.
fn release(tx: &Connection, schema: &Schema, t: i64) -> Result<bool> {
    let row: Option<(i64, Vec<u8>)> = tx
        .prepare_cached("SELECT flags, info_hash FROM torrents WHERE id = ?1")?
        .query_row([t], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((fl, hash)) = row else {
        return Ok(false);
    };
    if fl & crate::flags::IMPORTED == 0 {
        return Ok(false);
    }
    let Some(q) = crate::import::quality(tx, t)? else {
        return Ok(false);
    };
    if q.verification == Verification::Verified {
        tx.prepare_cached("DELETE FROM import_quality WHERE torrent_id = ?1")?
            .execute([t])?;
        tx.prepare_cached("UPDATE torrents SET flags = flags & ~?2 WHERE id = ?1")?
            .execute(params![t, crate::flags::IMPORTED])?;
        return Ok(false);
    }
    let name: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    let legacy = if schema.legacy_enc {
        ", legacy_enc = NULL"
    } else {
        ""
    };
    tx.prepare_cached(&format!(
        "UPDATE torrents SET name = ?2, name_raw = NULL, name_enc = NULL{legacy},
             flags = flags | ?3, file_count = 0, content_type = NULL, junk_score = NULL,
             group_key = NULL, comp = NULL
         WHERE id = ?1"
    ))?
    .execute(params![t, name, crate::flags::FILES_PARTIAL])?;
    for table in &schema.derived {
        tx.prepare_cached(&format!("DELETE FROM {table} WHERE torrent_id = ?1"))?
            .execute([t])?;
    }
    tx.prepare_cached(
        "INSERT INTO import_quality (torrent_id, completeness, verification, privacy, repair,
             source_at, imported_at)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL)
         ON CONFLICT (torrent_id) DO UPDATE SET completeness = ?2, verification = ?3,
             privacy = ?4, repair = ?5, source_at = NULL",
    )?
    .execute(params![
        t,
        Completeness::Partial.code(),
        Verification::Unknown.code(),
        q.privacy.code(),
        repair::MISSING_FILES | repair::LEFT_BEHIND
    ])?;
    Ok(true)
}

/// What's left of it once the pages are done: its plugin state, its
/// queued keys and its Insights rows by source.
fn rest(tx: &Connection, id: i64) -> Result<()> {
    if has_table(tx, "source_state")? {
        tx.execute("DELETE FROM source_state WHERE source_id = ?1", [id])?;
    }
    if has_table(tx, "fetch_queue")? {
        crate::queue_log::fold(tx)?;
        tx.execute("DELETE FROM fetch_queue WHERE source = ?1", [id])?;
    }
    for table in ["cohort_hour", "cohort_day"] {
        if has_table(tx, table)? {
            tx.execute(&format!("DELETE FROM {table} WHERE source = ?1"), [id])?;
        }
    }
    for table in ["rollup_hour", "rollup_day"] {
        if has_table(tx, table)? {
            for metric in crate::unverified::BY_SOURCE {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE metric = ?1 AND dim = ?2"),
                    params![metric, id],
                )?;
            }
        }
    }
    Ok(())
}

/// For a rollback's copy, in its transaction: a source purge the store has
/// begun and not ended goes on in the restored store, as one begun can
/// only end in the source purged: the source off, its consent, credentials
/// and own settings dropped, and the purge recorded as under way, so it
/// runs again from the start. And the copy's worker id floor
/// ([`NEXT_WORKER_FLOOR_KEY`]) and next worker id, where it holds one, are
/// raised to the store's floor, so no worker id the store issued is issued
/// again, whether or not the copy's cluster is set up. (The purges' own
/// records reach the copy as each purge does.)
pub(crate) fn carry(tx: &Connection, records: &Records) -> rusqlite::Result<()> {
    if !records.begun.is_empty() && has_table(tx, "settings")? {
        let sources = has_table(tx, "sources")?;
        for (plugin, at) in &records.begun {
            if sources {
                tx.execute(
                    "UPDATE sources SET state = ?2 WHERE plugin = ?1 AND state != ?3",
                    params![
                        plugin,
                        crate::SourceState::Disabled as i64,
                        crate::SourceState::Purged as i64
                    ],
                )?;
            }
            crate::sources::drop_records(tx, plugin)?;
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO NOTHING",
                params![format!("{}{plugin}", crate::sources::PURGING_KEY), at],
            )?;
        }
    }
    // The copy's own floor as an integer, so the coordinator reads it even
    // when the store gives none.
    if has_table(tx, "settings")? {
        tx.execute(
            "UPDATE settings SET value = CAST(value AS INTEGER)
             WHERE key = ?1 AND typeof(value) != 'integer'",
            [NEXT_WORKER_FLOOR_KEY],
        )?;
    }
    // No worker id the store issued is issued again: the floor, and the
    // copy's next id where its cluster is set up. Neither goes down.
    if let Some(floor) = records.next_floor
        && has_table(tx, "settings")?
    {
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET
                 value = max(CAST(value AS INTEGER), excluded.value)",
            params![NEXT_WORKER_FLOOR_KEY, floor],
        )?;
        tx.execute(
            "UPDATE settings SET value = CAST(max(CAST(value AS INTEGER), ?2) AS TEXT)
             WHERE key = ?1",
            params![NEXT_WORKER_KEY, floor],
        )?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::schema::MIGRATIONS;

    /// A database at schema `version`, from this build's migrations.
    pub(in crate::snapshots) fn at_version(path: &std::path::Path, version: i64) -> Connection {
        let conn = Connection::open(path).unwrap();
        // The keyed pair records' migration calls the pair functions.
        crate::pair_key::ensure_registered(&conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version    INTEGER PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             ) STRICT;",
        )
        .unwrap();
        // In one transaction, as the store migrates: on their own, the
        // statements are hundreds of commits, each flushed to disk.
        conn.execute_batch("BEGIN").unwrap();
        for (v, sql) in MIGRATIONS.iter().filter(|(v, _)| *v <= version) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
                [v],
            )
            .unwrap();
        }
        conn.execute_batch("COMMIT").unwrap();
        conn
    }

    /// Sources 0 and 1 (`nyaa`), and `n` torrents both found, raw.
    fn torrents_of_two(conn: &Connection, n: u8) {
        conn.execute_batch(
            "INSERT INTO sources (id, plugin, version, state, added_at) VALUES
                 (0, 'dht', '1', 0, 0), (1, 'nyaa', '1', 1, 0);",
        )
        .unwrap();
        for i in 1..=n {
            conn.execute(
                "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at,
                     sources, first_source)
                 VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 0, 0, 0, 3, 1)",
                [&[i; 20][..]],
            )
            .unwrap();
        }
    }

    fn held(conn: &Connection) -> (i64, Option<i64>) {
        (
            conn.query_row(
                "SELECT count(*) FROM torrents WHERE sources & 2 != 0 OR first_source = 1",
                [],
                |r| r.get(0),
            )
            .unwrap(),
            conn.query_row(
                "SELECT value FROM settings WHERE key = 'snapshot.source_purged.nyaa'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap(),
        )
    }

    #[test]
    fn a_pass_cut_short_goes_on_and_marks_it_done_at_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snap.db");
        let latest = MIGRATIONS.last().unwrap().0;
        let mut conn = at_version(&path, latest);
        torrents_of_two(&conn, 5);
        let due = [Due::Source {
            plugin: "nyaa",
            at: 100,
        }];
        let one = Stop {
            chunks: Some(1),
            deadline: None,
        };
        // The unverified stage is a chunk of its own; then the torrents'.
        let mut passes = 0;
        loop {
            passes += 1;
            let left = apply(&mut conn, None, &due, 2, one).unwrap();
            if !left {
                break;
            }
            assert_eq!(held(&conn).1, None, "not marked while any is left");
            assert!(passes < 20);
        }
        assert!(passes > 3, "{passes}");
        assert_eq!(held(&conn), (0, Some(100)));
        // Done: nothing is due.
        let sources = [("nyaa".to_string(), 100)];
        assert!(
            due_of(&conn, &sources).is_empty(),
            "the marker answers for it"
        );
    }

    fn due_of<'a>(conn: &Connection, sources: &'a [(String, i64)]) -> Vec<Due<'a>> {
        due(conn, None, sources, &Records::default(), None).unwrap()
    }

    #[test]
    fn an_older_schema_snapshot_takes_what_it_can_hold() {
        // V2 has the sources and first source, but no claims, items,
        // plugin state or import tables; V13 adds the import tables.
        for version in [2, 13] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("snap.db");
            let mut conn = at_version(&path, version);
            assert!(has_table(&conn, "settings").unwrap());
            torrents_of_two(&conn, 3);
            let sources = [("nyaa".to_string(), 100)];
            let due = due_of(&conn, &sources);
            assert!(
                !apply(&mut conn, None, &due, 50, Stop::default()).unwrap(),
                "v{version}"
            );
            assert_eq!(held(&conn), (0, Some(100)), "v{version}");
        }
    }

    /// A copy from before the filter tables, with nothing else to change,
    /// still takes the store's worker id floor: a store that ran a cluster
    /// rolled back to a schema that predates one.
    #[test]
    fn an_old_copy_with_nothing_else_to_change_takes_the_worker_id_floor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restore.tmp");
        drop(at_version(&path, 2));
        let store = crate::Store::open(
            dir.path().join("lodestar.db"),
            crate::StoreConfig::default(),
        )
        .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, '3')",
                [NEXT_WORKER_KEY],
            )
            .unwrap();
        super::super::purge_for_restore(store.connection(), &path, 0).unwrap();
        let floor = Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [NEXT_WORKER_FLOOR_KEY],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .unwrap();
        assert_eq!(floor, Some(3));
    }

    fn prepared(store: &crate::Store, name: &str) -> crate::Prepared {
        let raw = format!(
            "d6:lengthi5e4:name{}:{name}12:piece lengthi16384e6:pieces20:",
            name.len()
        );
        let mut raw = raw.into_bytes();
        raw.extend([0; 20]);
        raw.push(b'e');
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        store.preparer().prepare(&info, None).unwrap()
    }

    fn write(store: &mut crate::Store, p: &crate::Prepared, source: crate::SourceId) -> i64 {
        store
            .write(&crate::WriteBatch {
                prepared: &[crate::PreparedTorrent {
                    torrent: p,
                    discovered_at: 10,
                    metadata_at: 10,
                    extra_flags: 0,
                    source,
                    verified: true,
                }],
                ..crate::WriteBatch::default()
            })
            .unwrap()
            .prepared[0]
            .id()
    }

    /// A store at the current schema where Nyaa (source 1) has records of
    /// every kind across several pages, Prowlarr (2) some of its own, and
    /// a torrent another adapter's job holds too. The torrent ids.
    fn many_pages(path: &std::path::Path) -> Vec<i64> {
        let mut store = crate::Store::open(path, crate::StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let nyaa = store.register_source("nyaa", "1", 0).unwrap();
        let prowlarr = store.register_source("prowlarr", "1", 0).unwrap();
        let claims = crate::claims::Claims {
            name: Some("claim".into()),
            ..crate::claims::Claims::default()
        };
        let mut ids = Vec::new();
        for i in 0..5 {
            let p = prepared(&store, &format!("t{i}"));
            let id = write(&mut store, &p, nyaa);
            write(&mut store, &p, dht);
            store.put_claims(id, nyaa, &claims, false).unwrap();
            store.put_claims(id, prowlarr, &claims, false).unwrap();
            ids.push(id);
        }
        let conn = store.connection();
        conn.execute_batch(
            "INSERT INTO import_sources (id, adapter, dataset, schema_sig) VALUES
                 (1, 'nyaa', x'01', x'01'), (2, 'nyaa', x'02', x'01'),
                 (3, 'prowlarr', x'03', x'01');
             INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase, control,
                 options, created_at, updated_at) VALUES
                 (1, 1, 1, 1, 5, 0, x'', 0, 0), (2, 2, 1, 1, 5, 0, x'', 0, 0),
                 (3, 3, 1, 1, 5, 0, x'', 0, 0);",
        )
        .unwrap();
        for (n, job) in [
            (1u8, 1),
            (2, 1),
            (3, 1),
            (4, 1),
            (5, 2),
            (6, 2),
            (7, 3),
            (8, 3),
        ] {
            conn.execute(
                "INSERT INTO import_candidates (hash, job, name, size, missing, privacy, at)
                 VALUES (?1, ?2, x'6e', 5, 1, ?3, 0)",
                params![&[0x90 | n; 20][..], job, i64::from(n % 2 == 0) * 2],
            )
            .unwrap();
        }
        let member = |t: i64, job: i64| {
            conn.execute(
                "INSERT INTO import_membership (torrent_id, job, created) VALUES (?1, ?2, 0)",
                params![t, job],
            )
            .unwrap();
        };
        for &t in &ids {
            member(t, 1);
            conn.execute(
                "INSERT INTO import_quality (torrent_id, completeness, verification, privacy,
                     repair, source_at, imported_at) VALUES (?1, 2, 1, 1, 0, NULL, 0)",
                [t],
            )
            .unwrap();
            conn.execute("UPDATE torrents SET flags = flags | 32 WHERE id = ?1", [t])
                .unwrap();
        }
        member(ids[0], 2);
        member(ids[1], 2);
        member(ids[2], 3);
        ids
    }

    #[test]
    fn every_stage_pages_through_to_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snap.db");
        let ids = many_pages(&path);
        let mut conn = Connection::open(&path).unwrap();
        crate::claim_sigs::register(&conn).unwrap();
        crate::pair_key::ensure_registered(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        let due = [Due::Source {
            plugin: "nyaa",
            at: 100,
        }];
        let one = Stop {
            chunks: Some(1),
            deadline: None,
        };
        let mut passes = 0;
        while apply(&mut conn, None, &due, 2, one).unwrap() {
            passes += 1;
            assert!(passes < 100);
        }
        let n = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            n("SELECT count(*) FROM torrent_claims WHERE source_id = 1"),
            0
        );
        assert_eq!(
            n("SELECT count(*) FROM torrent_claims WHERE source_id = 2"),
            5
        );
        assert_eq!(n("SELECT count(*) FROM torrents WHERE sources & 2 != 0"), 0);
        assert_eq!(n("SELECT count(*) FROM torrents WHERE first_source = 1"), 0);
        assert_eq!(
            n("SELECT count(*) FROM import_membership WHERE job IN (1, 2)"),
            0
        );
        assert_eq!(n("SELECT count(*) FROM import_membership WHERE job = 3"), 1);
        // Its jobs' private candidates stay, without their text; the other
        // adapter's stay whole.
        assert_eq!(
            n("SELECT count(*) FROM import_candidates WHERE job IN (1, 2)"),
            3
        );
        assert_eq!(
            n("SELECT count(*) FROM import_candidates WHERE job IN (1, 2)
               AND privacy = 2 AND name IS NULL AND size IS NULL"),
            3
        );
        assert_eq!(n("SELECT count(*) FROM import_candidates WHERE job = 3"), 2);
        // The torrent another adapter's job holds keeps its import marks.
        let marked: i64 = conn
            .query_row(
                "SELECT flags & 32 FROM torrents WHERE id = ?1",
                [ids[2]],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(marked, 0);
        assert_eq!(
            n("SELECT count(*) FROM torrents WHERE name LIKE 't%'"),
            1,
            "the others hold none of the import's text"
        );
        assert_eq!(
            n("SELECT value FROM settings WHERE key = 'snapshot.source_purged.nyaa'"),
            100
        );
    }

    #[test]
    fn a_pass_past_its_time_does_nothing_and_leaves_it_due() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snap.db");
        many_pages(&path);
        let mut conn = Connection::open(&path).unwrap();
        let due = [Due::Source {
            plugin: "nyaa",
            at: 100,
        }];
        let late = Stop {
            chunks: None,
            deadline: Some(Instant::now()),
        };
        assert!(apply(&mut conn, None, &due, 2, late).unwrap());
        let claims: i64 = conn
            .query_row(
                "SELECT count(*) FROM torrent_claims WHERE source_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(claims, 5);
        let sources = [("nyaa".to_string(), 100)];
        assert_eq!(due_of(&conn, &sources).len(), 1);
    }
}
