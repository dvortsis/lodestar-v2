//! Removed imports in snapshots and a rollback's copy ([`super::purges`]).
//!
//! `Store::remove_import_job_records` records its end in `settings`
//! ([`record_removal`]): the job's number and when it was made, since a
//! rollback can give a number out again. A snapshot taken before it (less
//! the margin) loses the job's records by the live removal's rules: its
//! waiting candidates but for a private one, and its memberships, where the
//! oldest other job of a torrent takes the insert over. Its torrents go by
//! the deletion journal. A job that could still read its source there is
//! cancelled ([`stop_reading`]). A copy from before imports takes the record
//! alone, so a store rolled back to it goes on with the others.
//!
//! A removal is known by that record, or by comparing the two stores
//! ([`gone_live`]), and then only when all of this holds:
//!
//! - the live store has the same job (number, time and source), which reads
//!   no more, at the snapshot's batch or past it;
//! - the live store's history goes through the snapshot's state after the
//!   job's last batch there ([`descends`]), so it has had everything of the
//!   job's that the snapshot holds;
//! - it has nothing of the job's left that a removal takes;
//! - its source isn't being purged, nor has been.
//!
//! Then each of the job's records in the snapshot is looked for on its own.
//! A waiting candidate goes only if the live store has no trace of it under
//! any of its hashes ([`traced`]). A hash that a fold took out of the live
//! store, with no pair recorded for it, has none. A membership goes only if
//! the live store has the torrent. A job that can't be told is looked at
//! again next time; one that can is looked through once, and what has a
//! trace stays.

use rusqlite::{Connection, OptionalExtension, params};

use super::has_table;
use super::purges::{Due, Records, page_end, record};
use crate::Result;
use crate::import::{Control, Phase, Privacy, candidate_hashes, event};
use crate::pair_use::forget_in_copy;

/// When a removal of an import ended: this, then its [`JobKey`].
pub(crate) const REMOVED_KEY: &str = "imports.removed.";
/// In a snapshot: when the removal it has done ended.
const DONE_KEY: &str = "snapshot.import_removed.";
/// In a snapshot: a job looked for in the live store to the end.
const LOOKED_KEY: &str = "snapshot.import_looked.";
/// In a snapshot: where that look stopped, `<stage> <last id>`.
const LOOKING_KEY: &str = "snapshot.import_looking.";

/// Rows per transaction of a look: each takes many reads of the live store,
/// and the pass's time is checked between them.
const LOOK_CHUNK: usize = 500;
/// How many of a snapshot's newest torrents [`descends`] tries.
const NEWEST: i64 = 1_000;

/// An import job: its number and when it was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JobKey {
    pub(crate) job: i64,
    pub(crate) created: i64,
}

impl std::fmt::Display for JobKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.job, self.created)
    }
}

impl JobKey {
    pub(crate) fn parse(text: &str) -> Option<JobKey> {
        let (job, created) = text.split_once('.')?;
        Some(JobKey {
            job: job.parse().ok()?,
            created: created.parse().ok()?,
        })
    }
}

/// Records, in the removal's last transaction, that `job` is removed.
pub(crate) fn record_removal(tx: &Connection, job: JobKey) -> rusqlite::Result<()> {
    super::record_purge(tx, &format!("{REMOVED_KEY}{job}"))
}

/// The removals the snapshot on `conn` is due: those recorded that `before`
/// says are for it, and the jobs without such a record to look for in
/// `live`.
pub(super) fn due<'a>(
    conn: &Connection,
    live: Option<&Connection>,
    records: &Records,
    before: impl Fn(i64) -> bool,
) -> Result<Vec<Due<'a>>> {
    let mut out = Vec::new();
    for &(job, at) in &records.imports {
        if before(at) && number(conn, &format!("{DONE_KEY}{job}"))?.is_none_or(|h| h < at) {
            out.push(Due::Import { job, at });
        }
    }
    if let Some(live) = live
        && has_table(conn, "import_candidates")?
    {
        for job in gone_live(conn, live)? {
            if !(records.imports.iter()).any(|&(j, at)| j == job && before(at)) {
                out.push(Due::ImportGone { job });
            }
        }
    }
    Ok(out)
}

fn number(c: &Connection, key: &str) -> rusqlite::Result<Option<i64>> {
    super::purges::integer_setting(c, key)
}

fn exists(c: &Connection, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<bool> {
    c.prepare_cached(sql)?.exists(p)
}

/// Whether `c` has something of `job`'s that a removal takes. Memberships
/// first: an import mostly has one, and private candidates are read past.
fn has_records(c: &Connection, job: i64) -> rusqlite::Result<bool> {
    exists(
        c,
        "SELECT 1 FROM import_membership WHERE job = ?1
         UNION ALL SELECT 1 FROM import_candidates WHERE job = ?1 AND privacy != ?2",
        params![job, Privacy::Private.code()],
    )
}

/// What tells one job from another, and how far it is.
#[derive(Debug, Clone, PartialEq)]
struct Told {
    key: JobKey,
    /// Its source: adapter, dataset and schema.
    source: (String, Vec<u8>, Vec<u8>),
    phase: i64,
    control: i64,
    finished: Option<i64>,
    /// Its last batch: number and time.
    seq: i64,
    last: i64,
}

impl Told {
    /// Whether it can still read its source.
    fn reads(&self) -> bool {
        let stopped = [Control::Cancelled.code(), Control::Failed.code()].contains(&self.control);
        !stopped && self.phase <= Phase::Committing.code()
    }
}

fn told(c: &Connection, only: Option<i64>) -> rusqlite::Result<Vec<Told>> {
    c.prepare_cached(
        "SELECT j.id, j.created_at, s.adapter, s.dataset, s.schema_sig, j.phase, j.control,
                j.finished_at, c.seq, c.at
         FROM import_jobs j JOIN import_sources s ON s.id = j.source
             JOIN import_cursors c ON c.job = j.id
         WHERE ?1 IS NULL OR j.id = ?1",
    )?
    .query_map([only], |r| {
        Ok(Told {
            key: JobKey {
                job: r.get(0)?,
                created: r.get(1)?,
            },
            source: (r.get(2)?, r.get(3)?, r.get(4)?),
            phase: r.get(5)?,
            control: r.get(6)?,
            finished: r.get(7)?,
            seq: r.get(8)?,
            last: r.get(9)?,
        })
    })?
    .collect()
}

/// The jobs of the snapshot `c` that the module docs say to look for in
/// the live store `live`. Asked of every job in every pass, so what reads
/// the least comes first.
fn gone_live(c: &Connection, live: &Connection) -> Result<Vec<JobKey>> {
    let mut out = Vec::new();
    if !has_table(live, "import_candidates")? {
        return Ok(out);
    }
    for job in told(c, None)? {
        let id = job.key.job;
        if number(c, &format!("{LOOKED_KEY}{}", job.key))?.is_some() {
            continue;
        }
        let Some(now) = told(live, Some(id))?.pop() else {
            continue;
        };
        if now.key != job.key || now.source != job.source || now.seq < job.seq || now.reads() {
            continue;
        }
        let purge = |key: &str| number(live, &format!("{key}{}", job.source.0));
        if purge(crate::sources::PURGING_KEY)?.is_some()
            || purge(crate::sources::PURGED_KEY)?.is_some()
            || has_records(live, id)?
            || !(job.reads() || has_records(c, id)?)
            || !descends(c, live, &job, &now)?
        {
            continue;
        }
        out.push(job.key);
    }
    Ok(out)
}

/// Whether the live store's history goes through the snapshot `c`'s state
/// after `job`'s last batch in it. Both then have the same row of something
/// written after that batch: the job's end, the event that it stopped
/// reading, or a torrent, by number, hash and time.
fn descends(c: &Connection, live: &Connection, job: &Told, now: &Told) -> Result<bool> {
    if job.finished.is_some() && job.finished == now.finished && job.seq == now.seq {
        return Ok(true);
    }
    let stopped: Vec<(i64, String)> = c
        .prepare_cached(
            "SELECT at, detail FROM events WHERE at >= ?3 AND kind = ?1 AND instr(detail, ?2) = 1",
        )?
        .query_map(
            params![event::FINISHED, format!("job={} ", job.key.job), job.last],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    for (at, detail) in stopped {
        if exists(
            live,
            "SELECT 1 FROM events WHERE kind = ?1 AND at = ?2 AND detail = ?3",
            params![event::FINISHED, at, detail],
        )? {
            return Ok(true);
        }
    }
    let newest: Vec<(i64, Vec<u8>, Option<i64>)> = c
        .prepare_cached(
            "SELECT id, info_hash, metadata_at FROM torrents ORDER BY id DESC LIMIT ?1",
        )?
        .query_map([NEWEST], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, hash, at) in newest {
        if at.is_some_and(|at| at > job.last)
            && exists(
                live,
                "SELECT 1 FROM torrents WHERE id = ?1 AND info_hash = ?2 AND metadata_at = ?3",
                params![id, hash, at],
            )?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The stores a look finds pairs in, with the kinds each has: keyed, plain.
struct Pairs<'a>([(&'a Connection, bool, bool); 2]);

impl<'a> Pairs<'a> {
    fn of(c: &'a Connection, live: &'a Connection) -> Result<Self> {
        let kinds = |s| -> Result<_> {
            Ok((
                s,
                has_table(s, "swarm_pair_keys")?,
                has_table(s, "swarm_pairs")?,
            ))
        };
        Ok(Pairs([kinds(c)?, kinds(live)?]))
    }
}

/// Whether the live store has a trace of a candidate under one of `hashes`,
/// or a hash either store pairs with one: waiting (it can be folded into
/// another job's), stored, held, or journalled as held or deleted. Both
/// hashes of a candidate must reach the live store before an adapter may
/// give a second one.
fn traced(pairs: &Pairs<'_>, live: &Connection, hashes: &[[u8; 20]]) -> Result<bool> {
    let mut all = hashes.to_vec();
    for (store, keyed, plain) in pairs.0 {
        if keyed {
            all.extend(crate::pairs::outside(store, hashes)?);
        }
        if plain {
            for h in hashes {
                let mut stmt = store.prepare_cached(
                    "SELECT v2 FROM swarm_pairs WHERE v1 = ?1
                     UNION ALL SELECT v1 FROM swarm_pairs WHERE v2 = ?1",
                )?;
                for p in stmt.query_map([&h[..]], |r| r.get::<_, [u8; 20]>(0))? {
                    all.push(p?);
                }
            }
        }
    }
    for h in &all {
        if exists(
            live,
            "SELECT 1 FROM import_candidates WHERE hash = ?1
             UNION ALL SELECT 1 FROM import_candidates
                 WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = ?1
             UNION ALL SELECT 1 FROM torrents WHERE info_hash = ?1
             UNION ALL SELECT 1 FROM torrents
                 WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1
             UNION ALL SELECT 1 FROM cs_hashes WHERE hash = ?1
             UNION ALL SELECT 1 FROM tombstones WHERE hash = ?1
             UNION ALL SELECT 1 FROM quarantine WHERE hash = ?1
             UNION ALL SELECT 1 FROM snapshot_deletions WHERE hash = ?1",
            [&h[..]],
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the snapshot has `job` itself, not another under its number.
fn has_job(tx: &Connection, job: JobKey) -> Result<bool> {
    Ok(has_table(tx, "import_candidates")?
        && exists(
            tx,
            "SELECT 1 FROM import_jobs WHERE id = ?1 AND created_at = ?2",
            params![job.job, job.created],
        )?)
}

/// Cancels the snapshot's `job` if it could still read its source: resumed
/// after a rollback, it would go on past what was taken, and until it ends
/// its source can't be imported again. In the first transaction of a purge,
/// so a pass cut short leaves no such job.
fn stop_reading(tx: &Connection, job: JobKey) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "UPDATE import_jobs SET control = ?2, reason = NULL, revision = revision + 1,
             finished_at = updated_at
         WHERE id = ?1 AND control NOT IN (?2, ?3) AND phase <= ?4",
    )?
    .execute(params![
        job.job,
        Control::Cancelled.code(),
        Control::Failed.code(),
        Phase::Committing.code()
    ])?;
    Ok(())
}

/// Takes `job`'s membership of torrent `t`, as the live removal does.
fn leave(tx: &Connection, job: JobKey, t: i64, created: bool) -> rusqlite::Result<()> {
    if created {
        tx.prepare_cached(
            "UPDATE import_membership SET created = 1
             WHERE torrent_id = ?1 AND job = (SELECT min(job) FROM import_membership
                                              WHERE torrent_id = ?1 AND job != ?2)",
        )?
        .execute(params![t, job.job])?;
    }
    tx.prepare_cached("DELETE FROM import_membership WHERE torrent_id = ?1 AND job = ?2")?
        .execute(params![t, job.job])?;
    Ok(())
}

/// One chunk of a recorded removal; whether it's done, marker and all.
pub(super) fn removed_chunk(
    tx: &Connection,
    live: Option<&Connection>,
    job: JobKey,
    at: i64,
    chunk: usize,
) -> Result<bool> {
    if has_job(tx, job)? {
        stop_reading(tx, job)?;
        let mut gone = Vec::new();
        let mut n = 0;
        {
            let mut stmt = tx.prepare_cached(
                "DELETE FROM import_candidates WHERE id IN
                     (SELECT id FROM import_candidates WHERE job = ?1 AND privacy != ?2 LIMIT ?3)
                 RETURNING hash, substr(hash_v2, 1, 20)",
            )?;
            let mut rows = stmt.query(params![job.job, Privacy::Private.code(), chunk as i64])?;
            while let Some(r) = rows.next()? {
                gone.extend(candidate_hashes(r)?);
                n += 1;
            }
        }
        forget_in_copy(tx, live, &gone)?;
        if n == chunk {
            return Ok(false);
        }
        let members = memberships(tx, job, i64::MIN, chunk)?;
        for &(t, created) in &members {
            leave(tx, job, t, created)?;
        }
        if members.len() == chunk {
            return Ok(false);
        }
    }
    record(tx, &format!("{REMOVED_KEY}{job}"), at)?;
    record(tx, &format!("{DONE_KEY}{job}"), at)?;
    Ok(true)
}

fn memberships(
    tx: &Connection,
    job: JobKey,
    after: i64,
    chunk: usize,
) -> rusqlite::Result<Vec<(i64, bool)>> {
    tx.prepare_cached(
        "SELECT torrent_id, created FROM import_membership
         WHERE job = ?1 AND torrent_id > ?2 ORDER BY torrent_id LIMIT ?3",
    )?
    .query_map(params![job.job, after, chunk as i64], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?
    .collect()
}

/// One chunk of the look for `job`'s records in `live`; whether it's done.
pub(super) fn gone_chunk(
    tx: &Connection,
    live: Option<&Connection>,
    job: JobKey,
    chunk: usize,
) -> Result<bool> {
    let Some(live) = live else {
        return Ok(true);
    };
    // Its torrents may have gone by the journal already.
    stop_reading(tx, job)?;
    let chunk = chunk.min(LOOK_CHUNK);
    let cursor = format!("{LOOKING_KEY}{job}");
    let (members, after) = tx
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [&cursor],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|v| {
            let (stage, after) = v.split_once(' ')?;
            Some((stage == "1", after.parse::<i64>().ok()?))
        })
        .unwrap_or((false, i64::MIN));
    let last = if members {
        let rows = memberships(tx, job, after, chunk)?;
        for &(t, created) in &rows {
            let hash: Option<Vec<u8>> = tx
                .prepare_cached("SELECT info_hash FROM torrents WHERE id = ?1")?
                .query_row([t], |r| r.get(0))
                .optional()?;
            if exists(
                live,
                "SELECT 1 FROM torrents WHERE id = ?1 AND info_hash = ?2",
                params![t, hash],
            )? {
                leave(tx, job, t, created)?;
            }
        }
        page_end(&rows, chunk, |r| r.0)
    } else {
        type Waiting = (i64, Vec<[u8; 20]>);
        let rows: Vec<Waiting> = {
            let mut stmt = tx.prepare_cached(
                "SELECT hash, substr(hash_v2, 1, 20), id FROM import_candidates
                 WHERE job = ?1 AND privacy != ?2 AND id > ?3 ORDER BY id LIMIT ?4",
            )?;
            let mut rows = stmt.query(params![
                job.job,
                Privacy::Private.code(),
                after,
                chunk as i64
            ])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                out.push((r.get(2)?, candidate_hashes(r)?));
            }
            out
        };
        let pairs = Pairs::of(tx, live)?;
        let mut gone = Vec::new();
        for (id, hashes) in &rows {
            if !traced(&pairs, live, hashes)? {
                tx.prepare_cached("DELETE FROM import_candidates WHERE id = ?1")?
                    .execute([id])?;
                gone.extend_from_slice(hashes);
            }
        }
        forget_in_copy(tx, Some(live), &gone)?;
        page_end(&rows, chunk, |r| r.0)
    };
    let next = match last {
        Some(last) => format!("{} {last}", i64::from(members)),
        None if !members => format!("1 {}", i64::MIN),
        None => {
            tx.execute("DELETE FROM settings WHERE key = ?1", [&cursor])?;
            record(tx, &format!("{LOOKED_KEY}{job}"), 1)?;
            return Ok(true);
        }
    };
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![cursor, next],
    )?;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::super::purge_for_restore;
    use super::super::purges::tests::at_version;
    use super::super::purges::{Stop, apply, due as purges_due};
    use super::*;
    use crate::{Store, StoreConfig};

    const T: i64 = 1_700_000_000;
    const DAY: i64 = 86_400;
    /// When job 1 was made, and its last batch and its end.
    const MADE: i64 = T - 100;
    const LAST: i64 = T - 50;
    const ENDED: i64 = T - 40;
    /// Job 1's key.
    const ONE: JobKey = JobKey {
        job: 1,
        created: MADE,
    };

    fn h(n: u8) -> [u8; 20] {
        [n; 20]
    }

    fn v2(n: u8) -> Vec<u8> {
        let mut v = vec![n; 20];
        v.extend([0; 12]);
        v
    }

    fn live(dir: &Path) -> (Store, PathBuf) {
        let db = dir.join("lodestar.db");
        (Store::open(&db, StoreConfig::default()).unwrap(), db)
    }

    fn count(c: &Connection, sql: &str) -> i64 {
        c.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Two ended jobs of two sources.
    fn jobs(c: &Connection) {
        c.execute_batch(&format!(
            "INSERT INTO import_sources (id, adapter, dataset, schema_sig)
                 VALUES (1, 'magnetico', x'01', x'01'), (2, 'bitmagnet', x'02', x'01');
             INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase, control,
                     options, created_at, updated_at, finished_at)
                 VALUES (1, 1, 1, 1, 6, 0, x'', {MADE}, {ENDED}, {ENDED}),
                        (2, 2, 1, 1, 6, 0, x'', {MADE}, {ENDED}, {ENDED});
             INSERT INTO import_cursors (job, seq, position, at)
                 VALUES (1, 5, x'', {LAST}), (2, 5, x'', {LAST});"
        ))
        .unwrap();
    }

    fn waiting(c: &Connection, job: i64, hash: u8, second: Option<u8>, privacy: Privacy) {
        c.execute(
            "INSERT INTO import_candidates (hash, hash_v2, job, name, missing, privacy, at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, 1)",
            params![
                &h(hash)[..],
                second.map(v2),
                job,
                format!("name-{hash}").as_bytes(),
                privacy.code()
            ],
        )
        .unwrap();
    }

    fn torrent(c: &Connection, id: i64, hash: u8, second: Option<u8>, at: i64) {
        c.execute(
            "INSERT INTO torrents (id, info_hash, info_hash_v2, name, size, piece_len,
                 piece_count, file_count, info_size, flags, discovered_at, metadata_at,
                 last_seen_at)
             VALUES (?1, ?2, ?3, 'x', 1, 1, 1, 1, 1, 0, 1, ?4, 1)",
            params![id, &h(hash)[..], second.map(v2), at],
        )
        .unwrap();
    }

    fn member(c: &Connection, torrent: i64, job: i64, created: bool) {
        c.execute(
            "INSERT INTO import_membership (torrent_id, job, created) VALUES (?1, ?2, ?3)",
            params![torrent, job, created],
        )
        .unwrap();
    }

    /// What `c` holds of the jobs: `<job> <hash>` of each candidate and
    /// `<job> <torrent> <created>` of each membership.
    fn holds(c: &Connection) -> Vec<String> {
        c.prepare(
            "SELECT job || ' ' || substr(hex(hash), 1, 2) FROM import_candidates
             UNION ALL SELECT job || ' ' || torrent_id || ' ' || created FROM import_membership
             ORDER BY 1",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    fn held(path: &Path) -> Vec<String> {
        holds(&Connection::open(path).unwrap())
    }

    fn set_modified(path: &Path, at: i64) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at as u64))
            .unwrap();
    }

    /// A snapshot of `store` taken at `T`.
    fn take(store: &Store, db: &Path) -> PathBuf {
        let path = crate::schema::snapshot_path(db, crate::latest_schema_version() + 1);
        store
            .connection()
            .execute("VACUUM INTO ?1", [path.to_string_lossy()])
            .unwrap();
        set_modified(&path, T);
        path
    }

    fn pass(store: &mut Store, at: i64) {
        let r = store.purge_snapshots(at, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    }

    fn remove(store: &mut Store, job: i64, limit: usize) {
        while !store.remove_import_job_records(job, limit).unwrap().done {}
    }

    /// Takes the record away: the stores are compared then.
    fn unrecorded(store: &Store) {
        store
            .connection()
            .execute(
                "DELETE FROM settings WHERE key LIKE 'imports.removed.%'",
                [],
            )
            .unwrap();
    }

    /// Job 1 with two waiting candidates, a private one and three torrents:
    /// its own, one it shares with job 2, and one it merged into. Job 2 has a
    /// candidate too.
    fn scene(c: &Connection) {
        jobs(c);
        waiting(c, 1, 0x11, None, Privacy::Unknown);
        waiting(c, 1, 0x12, Some(0x13), Privacy::Public);
        waiting(c, 1, 0x14, None, Privacy::Private);
        waiting(c, 2, 0x15, None, Privacy::Unknown);
        for (id, hash) in [(1, 0x21), (2, 0x22), (3, 0x23)] {
            torrent(c, id, hash, None, LAST);
        }
        // Only the import vouches for the first, so its removal deletes it.
        c.execute(
            "UPDATE torrents SET flags = ?1 WHERE id = 1",
            [crate::flags::IMPORTED],
        )
        .unwrap();
        c.execute(
            "INSERT INTO import_quality (torrent_id, completeness, verification, privacy, repair)
             VALUES (1, 1, 1, 0, 0)",
            [],
        )
        .unwrap();
        member(c, 1, 1, true);
        member(c, 2, 1, true);
        member(c, 2, 2, false);
        member(c, 3, 1, false);
    }

    const BEFORE: [&str; 8] = [
        "1 1 1", "1 11", "1 12", "1 14", "1 2 1", "1 3 0", "2 15", "2 2 0",
    ];
    const AFTER: [&str; 3] = ["1 14", "2 15", "2 2 1"];

    /// A removed import's records go from the snapshots taken before it, by
    /// the live removal's rules, and from a rollback's copy.
    #[test]
    fn a_removed_import_goes_from_the_snapshots() {
        for recorded in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            scene(store.connection());
            let snap = take(&store, &db);
            assert_eq!(held(&snap), BEFORE);
            let backup = dir.path().join("backups/lodestar-backup-20231114-221320");
            std::fs::create_dir_all(&backup).unwrap();
            let backup = backup.join("lodestar.db");
            std::fs::copy(&snap, &backup).unwrap();
            set_modified(&backup, T);
            pass(&mut store, T + DAY);
            assert_eq!(held(&snap), BEFORE, "nothing removed yet");
            // The torrent job 1 merged into isn't its own.
            remove(&mut store, 1, 2);
            assert_eq!(holds(store.connection()), AFTER);
            store
                .connection()
                .execute("UPDATE snapshot_deletions SET at = ?1", [T])
                .unwrap();
            if !recorded {
                unrecorded(&store);
            }
            let copy = dir.path().join("restore.tmp");
            std::fs::copy(&snap, &copy).unwrap();
            let marks = |c: &Connection| {
                count(
                    c,
                    "SELECT count(*) FROM settings WHERE key LIKE 'imports.removed.%'",
                )
            };
            purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
            assert_eq!(held(&copy), AFTER, "recorded {recorded}");
            let carried = marks(&Connection::open(&copy).unwrap());
            assert_eq!(carried, i64::from(recorded));
            pass(&mut store, T + 2 * DAY);
            assert_eq!(held(&snap), AFTER, "recorded {recorded}");
            assert_eq!(held(&backup), AFTER, "recorded {recorded}");
            // Its name is in no page of the file, a freed one included.
            for path in [&snap, &backup, &copy] {
                let bytes = std::fs::read(path).unwrap();
                for (name, there) in [("name-17", false), ("name-18", false), ("name-20", true)] {
                    let n = bytes.windows(name.len()).any(|w| w == name.as_bytes());
                    assert_eq!(n, there, "{name}");
                }
                assert!(!path.with_extension("db-wal").exists());
            }
            // Done: the next pass has nothing to do.
            let r = store.purge_snapshots(T + 2 * DAY + 1, 0);
            assert!(r.purged.is_empty(), "{:?}", r.purged);
        }
    }

    /// A record dated too early to be for a snapshot leaves it to the
    /// comparison.
    #[test]
    fn a_record_dated_too_early_leaves_it_to_the_comparison() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        scene(store.connection());
        let snap = take(&store, &db);
        remove(&mut store, 1, 100);
        let c = store.connection();
        let dated = c
            .execute(
                "UPDATE settings SET value = ?1 WHERE key LIKE 'imports.removed.%'",
                [T - 3 * DAY],
            )
            .unwrap();
        assert_eq!(dated, 1);
        c.execute("UPDATE snapshot_deletions SET at = ?1", [T])
            .unwrap();
        pass(&mut store, T + DAY);
        assert_eq!(held(&snap), AFTER);
    }

    /// The record is kept as long as a snapshot it could be for.
    #[test]
    fn a_removals_record_goes_with_the_last_snapshot_it_could_be_for() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        scene(store.connection());
        remove(&mut store, 1, 100);
        let key = format!("{REMOVED_KEY}{ONE}");
        let at = number(store.connection(), &key).unwrap().unwrap();
        pass(&mut store, at + super::super::JOURNAL_SECS);
        assert_eq!(number(store.connection(), &key).unwrap(), Some(at));
        pass(&mut store, at + super::super::JOURNAL_SECS + 1);
        assert_eq!(number(store.connection(), &key).unwrap(), None);
    }

    /// The record is written when a removal reaches its end, by a second run
    /// too that finds nothing left.
    #[test]
    fn a_removal_is_recorded_at_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        scene(store.connection());
        let snap = take(&store, &db);
        let marked = |s: &Store| {
            number(s.connection(), &format!("{REMOVED_KEY}{ONE}"))
                .unwrap()
                .is_some()
        };
        for _ in 0..2 {
            assert!(!store.remove_import_job_records(1, 2).unwrap().done);
            assert!(!marked(&store));
            pass(&mut store, T + DAY);
            assert!(held(&snap).contains(&"1 11".to_owned()));
        }
        remove(&mut store, 1, 2);
        assert!(marked(&store));
        unrecorded(&store);
        assert!(store.remove_import_job_records(1, 2).unwrap().done);
        assert!(marked(&store));
    }

    /// A snapshot's job with the same number, made at another time, is
    /// another import.
    #[test]
    fn another_import_under_the_same_number_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        scene(store.connection());
        let snap = take(&store, &db);
        let c = Connection::open(&snap).unwrap();
        c.execute("UPDATE import_jobs SET created_at = 7 WHERE id = 1", [])
            .unwrap();
        drop(c);
        set_modified(&snap, T);
        remove(&mut store, 1, 100);
        for at in [T + DAY, T + 2 * DAY] {
            store
                .connection()
                .execute("DELETE FROM snapshot_deletions", [])
                .unwrap();
            pass(&mut store, at);
            assert_eq!(held(&snap), BEFORE);
            unrecorded(&store);
        }
    }

    /// A removal cut short goes on where it stopped, whichever way it's
    /// known, in every schema with imports.
    #[test]
    fn a_pass_cut_short_goes_on() {
        let one = Stop {
            chunks: Some(1),
            deadline: None,
        };
        let mut versions = 0;
        for version in 1..=crate::latest_schema_version() {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = at_version(&dir.path().join("s.db"), version);
            if !has_table(&conn, "import_candidates").unwrap() {
                continue;
            }
            versions += 1;
            scene(&conn);
            let (mut store, _db) = live(dir.path());
            scene(store.connection());
            remove(&mut store, 1, 100);
            for recorded in [true, false] {
                if !recorded {
                    unrecorded(&store);
                    conn.execute_batch(
                        "DELETE FROM import_candidates; DELETE FROM import_membership;
                         DELETE FROM import_cursors; DELETE FROM import_jobs;
                         DELETE FROM import_sources; DELETE FROM torrents; DELETE FROM settings;",
                    )
                    .unwrap();
                    scene(&conn);
                }
                let c = store.connection();
                let records = Records::read(c).unwrap();
                let mut passes = 0;
                loop {
                    let due = purges_due(&conn, Some(c), &[], &records, None).unwrap();
                    if due.is_empty() {
                        break;
                    }
                    apply(&mut conn, Some(c), &due, 1, one).unwrap();
                    passes += 1;
                    assert!(passes < 20);
                }
                assert!(passes > 4, "in chunks");
                // The live store has lost torrent 1, whose deletion the
                // journal applies.
                let left: Vec<String> = holds(&conn);
                let want: &[&str] = if recorded {
                    &AFTER
                } else {
                    &["1 1 1", "1 14", "2 15", "2 2 1"]
                };
                assert_eq!(left, want, "v{version}, recorded {recorded}");
            }
        }
        assert!(versions > 10);
    }

    /// Comparing the stores, nothing goes unless every part of the proof
    /// holds, and the snapshot is looked at again.
    #[test]
    fn comparing_the_stores_needs_the_whole_proof() {
        type Break = (&'static str, fn(&Connection, &Connection));
        let breaks: [Break; 14] = [
            ("another time", |live, _| {
                live.execute("UPDATE import_jobs SET created_at = 7 WHERE id = 1", [])
                    .unwrap();
            }),
            ("another source", |live, _| {
                live.execute("UPDATE import_sources SET dataset = x'09' WHERE id = 1", [])
                    .unwrap();
            }),
            ("another adapter", |live, _| {
                live.execute(
                    "UPDATE import_sources SET adapter = 'nyaa' WHERE id = 1",
                    [],
                )
                .unwrap();
            }),
            ("an earlier batch", |live, _| {
                live.execute("UPDATE import_cursors SET seq = 4 WHERE job = 1", [])
                    .unwrap();
            }),
            ("no batch", |live, _| {
                live.execute("DELETE FROM import_cursors WHERE job = 1", [])
                    .unwrap();
            }),
            ("no batch in the snapshot", |_, snap| {
                snap.execute("DELETE FROM import_cursors WHERE job = 1", [])
                    .unwrap();
            }),
            ("still reading", |live, _| {
                live.execute("UPDATE import_jobs SET phase = 2 WHERE id = 1", [])
                    .unwrap();
            }),
            ("paused halfway", |live, _| {
                live.execute(
                    "UPDATE import_jobs SET phase = 2, control = 1 WHERE id = 1",
                    [],
                )
                .unwrap();
            }),
            ("one left", |live, _| {
                waiting(live, 1, 0x31, None, Privacy::Unknown);
            }),
            ("a membership left", |live, _| member(live, 3, 1, false)),
            ("its source is being purged", |live, _| {
                live.execute(
                    "INSERT INTO settings (key, value) VALUES ('sources.purging.magnetico', 1)",
                    [],
                )
                .unwrap();
            }),
            ("its source was purged", |live, _| {
                // Before the snapshot, so not due on it.
                live.execute(
                    "INSERT INTO settings (key, value) VALUES ('sources.purged.magnetico', ?1)",
                    [T - DAY],
                )
                .unwrap();
            }),
            ("it ended at another time", |live, _| {
                live.execute("UPDATE import_jobs SET finished_at = 7 WHERE id = 1", [])
                    .unwrap();
            }),
            ("not ended in the snapshot", |_, snap| {
                snap.execute("UPDATE import_jobs SET finished_at = NULL WHERE id = 1", [])
                    .unwrap();
            }),
        ];
        for (what, breaks) in breaks {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            scene(store.connection());
            let snap = take(&store, &db);
            remove(&mut store, 1, 100);
            unrecorded(&store);
            store
                .connection()
                .execute("DELETE FROM snapshot_deletions", [])
                .unwrap();
            let c = Connection::open(&snap).unwrap();
            breaks(store.connection(), &c);
            drop(c);
            set_modified(&snap, T);
            pass(&mut store, T + DAY);
            assert_eq!(held(&snap), BEFORE, "{what}");
            let c = Connection::open(&snap).unwrap();
            let looked = "SELECT count(*) FROM settings WHERE key LIKE 'snapshot.import%'";
            assert_eq!(count(&c, looked), 0, "{what}: looked at again");
        }
    }

    /// A snapshot taken before the job's end is known by a torrent both
    /// stored after its last batch there.
    #[test]
    fn a_later_torrent_shows_a_shared_history() {
        // The torrent's time in the snapshot, whether the live store has
        // another under its number, and the job's batch there.
        for (at, another, seq, shown) in [
            (LAST + 1, false, 5, true),
            (LAST + 1, false, 6, true),
            (LAST + 1, false, 4, false),
            (LAST, false, 5, false),
            (LAST + 1, true, 5, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            let c = store.connection();
            scene(c);
            c.execute("UPDATE import_jobs SET finished_at = NULL WHERE id = 1", [])
                .unwrap();
            torrent(c, 9, 0x29, None, at);
            let snap = take(&store, &db);
            let c = store.connection();
            c.execute(
                "UPDATE import_jobs SET finished_at = ?1 WHERE id = 1",
                [T + 9],
            )
            .unwrap();
            c.execute("UPDATE import_cursors SET seq = ?1 WHERE job = 1", [seq])
                .unwrap();
            // A private candidate stays, though the live store lost it.
            c.execute("DELETE FROM import_candidates WHERE privacy = 2", [])
                .unwrap();
            if another {
                c.execute("UPDATE torrents SET metadata_at = ?1 WHERE id = 9", [T + 9])
                    .unwrap();
            }
            remove(&mut store, 1, 100);
            unrecorded(&store);
            pass(&mut store, T + DAY);
            let gone = !held(&snap).contains(&"1 11".to_owned());
            assert_eq!(gone, shown, "{at}, {another}, {seq}");
            assert!(held(&snap).contains(&"1 14".to_owned()));
        }
    }

    /// So does the event that the job stopped reading, by its time and
    /// counts, if the snapshot has it from after the job's last batch.
    #[test]
    fn the_event_of_a_stop_shows_a_shared_history() {
        let detail = "job=1 source=magnetico new=2 merged=1";
        for (snap_at, live_at, live_detail, shown) in [
            (LAST, LAST, detail, true),
            (LAST + 1, LAST + 1, detail, true),
            (LAST - 1, LAST - 1, detail, false),
            (LAST + 1, LAST + 2, detail, false),
            (
                LAST + 1,
                LAST + 1,
                "job=1 source=magnetico new=3 merged=1",
                false,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            scene(store.connection());
            let ended = |c: &Connection, end: Option<i64>, at: i64, detail: &str| {
                c.execute(
                    "UPDATE import_jobs SET finished_at = ?1 WHERE id = 1",
                    [end],
                )
                .unwrap();
                c.execute("DELETE FROM events", []).unwrap();
                c.execute(
                    "INSERT INTO events (at, kind, detail) VALUES (?1, ?2, ?3)",
                    params![at, event::FINISHED, detail],
                )
                .unwrap();
                // Another job's says nothing.
                c.execute(
                    "INSERT INTO events (at, kind, detail)
                     VALUES (?1, ?2, 'job=12 source=nyaa new=1 merged=1')",
                    params![LAST + 5, event::FINISHED],
                )
                .unwrap();
            };
            ended(store.connection(), None, snap_at, detail);
            let snap = take(&store, &db);
            ended(store.connection(), Some(T + 9), live_at, live_detail);
            remove(&mut store, 1, 100);
            unrecorded(&store);
            pass(&mut store, T + DAY);
            let gone = !held(&snap).contains(&"1 11".to_owned());
            assert_eq!(gone, shown, "{snap_at}, {live_at}, {live_detail}");
        }
    }

    /// An import that simply ended, with nothing removed, keeps everything
    /// in its snapshots, however each of its candidates ended.
    #[test]
    fn an_import_whose_candidates_all_ended_keeps_its_snapshots() {
        type End = (&'static str, fn(&mut Store));
        let ends: [End; 9] = [
            ("stored", |s| torrent(s.connection(), 5, 0x41, None, T)),
            ("stored as another's v2", |s| {
                torrent(s.connection(), 5, 0x49, Some(0x41), T);
            }),
            ("stored under its v2", |s| {
                torrent(s.connection(), 5, 0x42, None, T);
            }),
            ("stored as a hybrid with its v2", |s| {
                torrent(s.connection(), 5, 0x49, Some(0x42), T);
            }),
            ("folded into another import's", |s| {
                let c = s.connection();
                c.execute("DELETE FROM import_candidates WHERE job = 1", [])
                    .unwrap();
                waiting(c, 2, 0x49, Some(0x41), Privacy::Unknown);
            }),
            ("held", |s| {
                s.connection()
                    .execute(
                        "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'P-1', 1)",
                        [&h(0x41)[..]],
                    )
                    .unwrap();
            }),
            ("held by the core", |s| {
                s.add_cs_hashes(&[h(0x41)], 1, T).unwrap();
                s.connection()
                    .execute("DELETE FROM import_candidates WHERE job = 1", [])
                    .unwrap();
            }),
            ("held, and let go since", |s| {
                s.connection()
                    .execute(
                        "INSERT INTO quarantine (hash, rule, at, expires_at)
                         VALUES (?1, 'P-1', 1, 2)",
                        [&h(0x41)[..]],
                    )
                    .unwrap();
                s.release(&h(0x41)).unwrap();
            }),
            ("stored under the hash paired with its own", |s| {
                let c = s.connection();
                crate::pairs::record(c, &[h(0x41), h(0x48)]).unwrap();
                c.execute("DELETE FROM import_candidates WHERE job = 1", [])
                    .unwrap();
                torrent(c, 5, 0x48, None, T);
            }),
        ];
        for (what, end) in ends {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, _db) = live(dir.path());
            let c = store.connection();
            jobs(c);
            waiting(c, 1, 0x41, Some(0x42), Privacy::Unknown);
            let path = dir.path().join("s.db");
            let mut snap = at_version(&path, crate::latest_schema_version());
            jobs(&snap);
            waiting(&snap, 1, 0x41, Some(0x42), Privacy::Unknown);
            end(&mut store);
            let c = store.connection();
            assert!(!has_records(c, 1).unwrap(), "{what}");
            let due = purges_due(&snap, Some(c), &[], &Records::default(), None).unwrap();
            assert_eq!(due, [Due::ImportGone { job: ONE }], "{what}");
            assert!(!apply(&mut snap, Some(c), &due, 10, Stop::default()).unwrap());
            assert_eq!(holds(&snap), ["1 41"], "{what}");
            // Looked for to the end, so not again.
            let due = purges_due(&snap, Some(c), &[], &Records::default(), None).unwrap();
            assert_eq!(due, [], "{what}");
        }
    }

    /// A job that still read its source in the snapshot is cancelled there
    /// first, whatever it has left, so its source can be imported again after
    /// a rollback.
    #[test]
    fn a_job_still_reading_in_the_snapshot_is_cancelled() {
        let one = Stop {
            chunks: Some(1),
            deadline: None,
        };
        let state = |c: &Connection| -> (i64, Option<i64>) {
            c.query_row(
                "SELECT control, finished_at FROM import_jobs WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        let again = "INSERT INTO import_jobs (source, adapter_ver, contract_ver, phase, control,
                         options, created_at, updated_at)
                     VALUES (1, 1, 1, 0, 0, x'', 9, 9)";
        for recorded in [true, false] {
            for control in [Control::Running, Control::Paused, Control::Blocked] {
                for loses in ["all", "nothing", "all by the journal"] {
                    let dir = tempfile::tempdir().unwrap();
                    let (mut store, _db) = live(dir.path());
                    let c = store.connection();
                    scene(c);
                    torrent(c, 9, 0x29, None, LAST + 1);
                    remove(&mut store, 1, 100);
                    if !recorded {
                        unrecorded(&store);
                    }
                    let c = store.connection();
                    if loses != "all" {
                        // Every waiting record has a trace.
                        for (id, hash) in [(11, 0x11), (12, 0x12)] {
                            torrent(c, id, hash, None, T);
                        }
                        c.execute("DELETE FROM torrents WHERE id IN (2, 3)", [])
                            .unwrap();
                    }
                    let mut snap =
                        at_version(&dir.path().join("s.db"), crate::latest_schema_version());
                    scene(&snap);
                    torrent(&snap, 9, 0x29, None, LAST + 1);
                    snap.execute(
                        "UPDATE import_jobs SET phase = ?1, control = ?2, finished_at = NULL
                         WHERE id = 1",
                        params![Phase::Committing.code(), control.code()],
                    )
                    .unwrap();
                    assert!(snap.execute(again, []).is_err(), "one at a time");
                    if loses == "all by the journal" {
                        snap.execute_batch(
                            "DELETE FROM import_candidates WHERE job = 1;
                             DELETE FROM import_membership WHERE job = 1;",
                        )
                        .unwrap();
                    }
                    let records = Records::read(c).unwrap();
                    let what = format!("{recorded}, {control:?}, {loses}");
                    let ended = (Control::Cancelled.code(), Some(ENDED));
                    let mut passes = 0;
                    loop {
                        let due = purges_due(&snap, Some(c), &[], &records, None).unwrap();
                        if due.is_empty() {
                            break;
                        }
                        apply(&mut snap, Some(c), &due, 1, one).unwrap();
                        passes += 1;
                        assert_eq!(state(&snap), ended, "{what}, pass {passes}");
                    }
                    assert!(passes > 0, "{what}");
                    snap.execute(again, []).unwrap();
                }
            }
        }
    }

    /// With no import removed, and once a look is done, a pass finds nothing
    /// due in a few steps, however many records wait.
    #[test]
    fn a_pass_with_nothing_removed_reads_little() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        const RECORDS: u64 = 20_000;
        let many = |c: &Connection| {
            c.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                 INSERT INTO import_candidates (hash, job, missing, privacy, at)
                 SELECT randomblob(20), 1, 1, ?2, 1 FROM n",
                params![RECORDS as i64, Privacy::Private.code()],
            )
            .unwrap();
            // Those a removal takes come last.
            c.execute(
                "UPDATE import_candidates SET id = id + 1000000 WHERE privacy != 2",
                [],
            )
            .unwrap();
        };
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        scene(store.connection());
        many(store.connection());
        let mut snap = at_version(&dir.path().join("s.db"), crate::latest_schema_version());
        scene(&snap);
        many(&snap);
        // What finding what's due takes, in SQLite's steps over both stores.
        let steps = |snap: &mut Connection, live: &mut Connection| {
            let n = Arc::new(AtomicU64::new(0));
            for c in [&mut *snap, &mut *live] {
                let n = n.clone();
                c.progress_handler(
                    1,
                    Some(move || {
                        n.fetch_add(1, Ordering::Relaxed);
                        false
                    }),
                )
                .unwrap();
            }
            let due = purges_due(snap, Some(live), &[], &Records::default(), None).unwrap();
            for c in [&mut *snap, &mut *live] {
                c.progress_handler(0, None::<fn() -> bool>).unwrap();
            }
            (due.len(), n.load(Ordering::Relaxed))
        };
        let (due, n) = steps(&mut snap, &mut store.conn);
        assert_eq!(due, 0);
        assert!((1..2_000).contains(&n), "{n} steps, nothing removed");

        remove(&mut store, 1, 100);
        unrecorded(&store);
        let live = store.connection();
        let due = purges_due(&snap, Some(live), &[], &Records::default(), None).unwrap();
        assert_eq!(due, [Due::ImportGone { job: ONE }]);
        assert!(!apply(&mut snap, Some(live), &due, 1_000, Stop::default()).unwrap());
        // As the journal does.
        snap.execute("DELETE FROM torrents WHERE id = 1", [])
            .unwrap();
        assert!(!has_records(&snap, 1).unwrap());
        let (due, n) = steps(&mut snap, &mut store.conn);
        assert_eq!(due, 0);
        assert!((1..2_000).contains(&n), "{n} steps, once looked");
    }

    /// A copy from before imports takes the removal's record, so a store
    /// rolled back to it goes on with the other snapshots.
    #[test]
    fn a_copy_from_before_imports_takes_the_record() {
        let mut versions = 0;
        for version in 1..=crate::latest_schema_version() {
            let dir = tempfile::tempdir().unwrap();
            let copy = dir.path().join("restore.tmp");
            let conn = at_version(&copy, version);
            if has_table(&conn, "import_candidates").unwrap() {
                break;
            }
            drop(conn);
            versions += 1;
            let (mut store, _db) = live(dir.path());
            scene(store.connection());
            remove(&mut store, 1, 100);
            let key = format!("{REMOVED_KEY}{ONE}");
            let at = number(store.connection(), &key).unwrap();
            assert!(at.is_some());
            purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
            let conn = Connection::open(&copy).unwrap();
            assert_eq!(number(&conn, &key).unwrap(), at, "v{version}");
        }
        assert!(versions > 10);
    }

    /// The pair the snapshot itself records counts, once the live store has
    /// dropped its own.
    #[test]
    fn a_snapshots_own_pair_leads_to_the_trace() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        for version in [25, crate::latest_schema_version()] {
            let c = at_version(&dir.path().join(format!("s{version}.db")), version);
            let traced = |c: &Connection| {
                let live = store.connection();
                traced(&Pairs::of(c, live).unwrap(), live, &[h(0x51)]).unwrap()
            };
            assert!(!traced(&c));
            if version == 25 {
                c.execute(
                    "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                    [&h(0x51)[..], &h(0x52)[..]],
                )
                .unwrap();
                torrent(store.connection(), 5, 0x52, None, T);
            } else {
                crate::pairs::record(&c, &[h(0x51), h(0x52)]).unwrap();
            }
            assert!(traced(&c), "v{version}");
        }
    }

    /// The pairs of the hashes that go, go with them.
    #[test]
    fn a_removed_candidates_pair_goes_too() {
        for recorded in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, _db) = live(dir.path());
            scene(store.connection());
            remove(&mut store, 1, 100);
            if !recorded {
                unrecorded(&store);
            }
            let mut snap = at_version(&dir.path().join("s.db"), crate::latest_schema_version());
            scene(&snap);
            for pair in [[h(0x11), h(0x61)], [h(0x15), h(0x62)]] {
                crate::pairs::record(&snap, &pair).unwrap();
            }
            let c = store.connection();
            let records = Records::read(c).unwrap();
            let due = purges_due(&snap, Some(c), &[], &records, None).unwrap();
            apply(&mut snap, Some(c), &due, 10, Stop::default()).unwrap();
            assert!(crate::pairs::partners(&snap, &h(0x61)).unwrap().is_empty());
            assert_eq!(crate::pairs::partners(&snap, &h(0x62)).unwrap(), [h(0x15)]);
        }
    }
}
