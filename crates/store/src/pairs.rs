//! Hybrid swarms: which v1 hash and truncated v2 hash an info dict
//! verified on this node proved to be one torrent's (schema V19,
//! `docs/decisions/2026-11-29-X-filter03-fix-c.md`), kept in a
//! keyed format (`swarm_pair_keys`, [`crate::pair_key`]): a hash's
//! partners come back from the hash itself and the install's key.
//!
//! A hold under either hash of a pair covers the other: every hold check
//! on a write path asks [`held_hashes`], every delete under a held hash
//! reaches what's stored under its partner, and a release lifts the copy
//! of the hold its partner was given. Only proof is recorded: a dict
//! hashed here, never an import's or a remote worker's word.

use std::collections::{BTreeSet, HashSet};

use rusqlite::{Connection, OptionalExtension, params};

use crate::Result;

/// Records, in `c`'s transaction, that `hashes` (one torrent's swarm
/// hashes, v1 first, from an info dict verified on this node) are one
/// swarm's. A single hash records nothing.
pub(crate) fn record(c: &Connection, hashes: &[[u8; 20]]) -> Result<()> {
    if let [v1, v2] = hashes
        && v1 != v2
    {
        c.prepare_cached(
            "INSERT OR IGNORE INTO swarm_pair_keys (k, sealed)
             VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))",
        )?
        .execute(params![&v1[..], &v2[..]])?;
        // The key that writes the first record is the store's.
        c.prepare_cached(
            "INSERT INTO settings (key, value) VALUES ('pairs.key_check', pair_check())
             ON CONFLICT (key) DO NOTHING",
        )?
        .execute([])?;
    }
    Ok(())
}

/// The hashes `h` is paired with: its v2 hash when it's a v1 hash, and
/// the other way round.
pub(crate) fn partners(c: &Connection, h: &[u8; 20]) -> Result<Vec<[u8; 20]>> {
    partners_all(c, h)
}

/// [`partners`]: one probe of the keyed table, each partner once (a row's
/// key is its lookup value and sealed partner together), with no
/// temporary table: X-rejudge-parallel measured a `UNION` that built one
/// on every call at about five times the cost once several readers ran
/// it at once.
fn partners_all(c: &Connection, h: &[u8; 20]) -> Result<Vec<[u8; 20]>> {
    let mut stmt =
        c.prepare_cached("SELECT pair_open(?1, sealed) FROM swarm_pair_keys WHERE k = pair_k(?1)")?;
    let rows = stmt.query_map([&h[..]], |r| r.get::<_, Vec<u8>>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.extend(<[u8; 20]>::try_from(row?).ok());
    }
    Ok(out)
}

/// `hashes` and then every hash paired with one of them that isn't among
/// them, each once, in that order.
pub(crate) fn with_partners(c: &Connection, hashes: &[[u8; 20]]) -> Result<Vec<[u8; 20]>> {
    let mut seen: HashSet<[u8; 20]> = HashSet::with_capacity(hashes.len());
    let mut out: Vec<[u8; 20]> = Vec::with_capacity(hashes.len());
    for h in hashes {
        if seen.insert(*h) {
            out.push(*h);
        }
    }
    let own = out.len();
    for i in 0..own {
        for p in partners(c, &out[i])? {
            if seen.insert(p) {
                out.push(p);
            }
        }
    }
    Ok(out)
}

/// The hashes paired with one of `hashes` that aren't among them.
pub(crate) fn outside(c: &Connection, hashes: &[[u8; 20]]) -> Result<Vec<[u8; 20]>> {
    let own: HashSet<[u8; 20]> = hashes.iter().copied().collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for h in hashes {
        for p in partners_all(c, h)? {
            if !own.contains(&p) && seen.insert(p) {
                out.push(p);
            }
        }
    }
    Ok(out)
}

/// How a hash is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    /// The floor's hash entries (`cs_hashes`) or what floor-marked lists
    /// hold (`temp.floor_lists`).
    Floor,
    Tombstone,
    Quarantine,
}

/// How `h` itself is held, if it is: the floor first, then a tombstone,
/// then quarantine. Reads `temp.floor_lists` as the caller's
/// [`crate::floor::sync_lists`] left it.
pub(crate) fn hold_of(c: &Connection, h: &[u8; 20]) -> Result<Option<Hold>> {
    for (hold, sql) in [
        (
            Hold::Floor,
            "SELECT 1 FROM cs_hashes WHERE hash = ?1
             UNION ALL SELECT 1 FROM temp.floor_lists WHERE hash = ?1",
        ),
        (Hold::Tombstone, "SELECT 1 FROM tombstones WHERE hash = ?1"),
        (Hold::Quarantine, "SELECT 1 FROM quarantine WHERE hash = ?1"),
    ] {
        if c.prepare_cached(sql)?.exists([&h[..]])? {
            return Ok(Some(hold));
        }
    }
    Ok(None)
}

/// The one hold check of the write paths: the first of `hashes`, or of
/// the hashes paired with them, that's held, with how. Brings this
/// connection's copy of the floor-marked lists up to date first, in `c`'s
/// transaction.
pub(crate) fn held_hashes(c: &Connection, hashes: &[[u8; 20]]) -> Result<Option<([u8; 20], Hold)>> {
    crate::floor::sync_lists(c)?;
    for h in with_partners(c, hashes)? {
        if let Some(hold) = hold_of(c, &h)? {
            return Ok(Some((h, hold)));
        }
    }
    Ok(None)
}

/// A hold table's row under a hash: its rule and time, which a copy made
/// for its partner shares.
pub(crate) type RowKey = (String, i64);

/// The rows under `hash` in `table` (`tombstones` or `quarantine`) that
/// `filter` (SQL over `rule`) selects, read before a release deletes them.
pub(crate) fn rows_of(
    c: &Connection,
    table: &str,
    hash: &[u8; 20],
    filter: &str,
) -> Result<Vec<RowKey>> {
    let mut stmt = c.prepare_cached(&format!(
        "SELECT rule, at FROM {table} WHERE hash = ?1 AND {filter}"
    ))?;
    let rows = stmt.query_map([&hash[..]], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Releases, in `c`'s transaction, the copies of the rows `rows` a
/// release removed under `hash` in `table`: each row under a hash paired
/// with `hash` with the same rule and time, as
/// [`crate::floor::hold_pair`] copies a hold. Returns the partners whose
/// row went.
pub(crate) fn release_copies(
    c: &Connection,
    table: &str,
    hash: &[u8; 20],
    rows: &[RowKey],
) -> Result<Vec<[u8; 20]>> {
    let mut out = Vec::new();
    if rows.is_empty() {
        return Ok(out);
    }
    let mut del = c.prepare_cached(&format!(
        "DELETE FROM {table} WHERE hash = ?1 AND rule = ?2 AND at = ?3"
    ))?;
    for p in partners(c, hash)? {
        let mut n = 0;
        for (rule, at) in rows {
            n += del.execute(params![&p[..], rule, at])?;
        }
        if n > 0 {
            out.push(p);
        }
    }
    Ok(out)
}

/// Whether a tombstone or quarantine row holds `h`, or any hold holds a
/// hash paired with it: what a release asks before calling a hash free.
pub(crate) fn row_held(c: &Connection, h: &[u8; 20]) -> Result<bool> {
    let mut stmt = c.prepare_cached(
        "SELECT 1 FROM quarantine WHERE hash = ?1
         UNION ALL SELECT 1 FROM tombstones WHERE hash = ?1",
    )?;
    if stmt.exists([&h[..]])? {
        return Ok(true);
    }
    let partners = partners(c, h)?;
    if partners.is_empty() {
        return Ok(false);
    }
    crate::floor::sync_lists(c)?;
    for p in partners {
        if hold_of(c, &p)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A rollback's copy and the live store's pairs, in the copy's
/// transaction `tx`, once it has taken the live store's holds and lists.
///
/// - A copy with the keyed format (V26 or later, the same install's key)
///   takes the live store's records as they are, and its build's start-up
///   sweep removes what's stored under a held hash's partner.
/// - A copy from V19 to V25 reads pairs from `swarm_pairs`. It gets a
///   row there, from the live store's records, for each hash it holds or
///   one of its lists names: enough for its build to keep each hold, and
///   each list's put-aside, reaching the partner. A pair with neither
///   hash held or listed in the copy isn't written into it, so in that
///   build a later hold under one of them doesn't reach the other.
/// - A copy at a schema below V19 doesn't know the pairs, so they're applied to
///   it: for each hash it holds, a partner not held there gets a copy of
///   the hold's tombstone or quarantine row (a floor hash's partner a
///   tombstone under the floor's rule, never a floor entry), and every
///   stored torrent under either hash is deleted and logged for the
///   indexer.
///
/// Returns how many torrents it deleted. `live`'s pair functions read the
/// live store's records; the copy's connection has the same key.
pub(crate) fn carry_to_copy(
    tx: &Connection,
    live: &Connection,
    now: i64,
) -> rusqlite::Result<usize> {
    let has = |c: &Connection, name: &str| -> rusqlite::Result<bool> {
        c.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
            [name],
            |r| r.get(0),
        )
    };
    if !has(live, "swarm_pair_keys")? {
        return Ok(0);
    }
    let sqlite = as_sqlite;
    if has(tx, "swarm_pair_keys")? {
        let rows: Vec<(Vec<u8>, Vec<u8>)> = live
            .prepare("SELECT k, sealed FROM swarm_pair_keys")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut add =
            tx.prepare("INSERT OR IGNORE INTO swarm_pair_keys (k, sealed) VALUES (?1, ?2)")?;
        for (k, sealed) in &rows {
            add.execute(params![k, sealed])?;
        }
        // The records come with the check of the key that wrote them (the
        // copy's own, if it has one, stays: a different one is a mismatch
        // the copy's next writable open refuses).
        let check: Option<String> = live
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [crate::pair_key::CHECK_SETTING],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(check) = check {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO NOTHING",
                [crate::pair_key::CHECK_SETTING, &check],
            )?;
        }
        return Ok(0);
    }
    // What the floor-marked lists the copy took hold: the live store's.
    let lists = crate::floor::list_hashes(live).map_err(sqlite)?;
    // Every hash the copy holds, read before anything below adds to them.
    let mut held: BTreeSet<[u8; 20]> = lists.clone();
    for table in ["cs_hashes", "tombstones", "quarantine"] {
        let rows: Vec<Vec<u8>> = tx
            .prepare(&format!("SELECT hash FROM {table}"))?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        held.extend(
            rows.into_iter()
                .filter_map(|h| <[u8; 20]>::try_from(h).ok()),
        );
    }
    if has(tx, "swarm_pairs")? {
        // What the copy holds and lists ([`plain_reach`]), with the live
        // store's floor-marked lists: the same set [`trim_plain`] keeps.
        let mut reach = plain_reach(tx)?;
        reach.extend(held.iter().copied());
        let mut add = tx.prepare(
            "INSERT INTO swarm_pairs (v1, v2) SELECT ?1, ?2
             WHERE NOT EXISTS (SELECT 1 FROM swarm_pairs
                               WHERE (v1 = ?1 AND v2 = ?2) OR (v1 = ?2 AND v2 = ?1))",
        )?;
        for h in &reach {
            for p in partners(live, h).map_err(sqlite)? {
                add.execute(params![&h[..], &p[..]])?;
            }
        }
        // What the copy stores ([`plain_stored`]): a hybrid's record pairs
        // the two hashes of one stored row, so the copy's hybrid torrents
        // and import candidates are probed, one live lookup each, as the
        // rows are read (`swarm_pairs` is another table).
        for sql in [
            "SELECT info_hash FROM torrents WHERE info_hash_v2 IS NOT NULL",
            "SELECT hash FROM import_candidates WHERE hash_v2 IS NOT NULL",
        ] {
            let table = if sql.contains("torrents") {
                "torrents"
            } else {
                "import_candidates"
            };
            if !has(tx, table)? {
                continue;
            }
            let mut stmt = tx.prepare(sql)?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let Ok(h) = <[u8; 20]>::try_from(r.get::<_, Vec<u8>>(0)?) else {
                    continue;
                };
                if reach.contains(&h) {
                    continue;
                }
                for p in partners(live, &h).map_err(sqlite)? {
                    add.execute(params![&h[..], &p[..]])?;
                }
            }
        }
        return Ok(0);
    }
    let log = has(tx, "reindex_log")?;
    let mut deleted = 0;
    for a in &held {
        for b in partners(live, a).map_err(sqlite)? {
            let (ha, hb) = (copy_hold(tx, a, &lists)?, copy_hold(tx, &b, &lists)?);
            match (&ha, &hb) {
                (Some(src), None) => give_copy(tx, &b, src, now)?,
                (None, Some(src)) => give_copy(tx, a, src, now)?,
                _ => {}
            }
            for h in [*a, b] {
                let ids: Vec<i64> = tx
                    .prepare_cached(
                        "SELECT id FROM torrents WHERE info_hash = ?1
                         UNION SELECT id FROM torrents
                         WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1",
                    )?
                    .query_map([&h[..]], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                for id in ids {
                    if tx.execute("DELETE FROM torrents WHERE id = ?1", [id])? > 0 {
                        deleted += 1;
                        if log {
                            tx.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])?;
                        }
                    }
                }
            }
        }
    }
    Ok(deleted)
}

/// How a hash is held in an older copy, with what its partner's copy of
/// the hold takes.
enum CopyHold {
    Floor(&'static str),
    Tombstone(String, i64),
    Quarantine(String, Option<Vec<u8>>, i64, i64),
}

fn copy_hold(
    tx: &Connection,
    h: &[u8; 20],
    lists: &BTreeSet<[u8; 20]>,
) -> rusqlite::Result<Option<CopyHold>> {
    let [confirmed, imported, _] = crate::filter::FLOOR_RULES;
    let origin: Option<i64> = tx
        .prepare_cached("SELECT origin FROM cs_hashes WHERE hash = ?1")?
        .query_row([&h[..]], |r| r.get(0))
        .optional()?;
    if let Some(origin) = origin {
        // An imported entry is CS-1b's; one you confirmed or reported, CS-1a's.
        return Ok(Some(CopyHold::Floor(
            if origin == i64::from(crate::floor::IMPORTED) {
                imported
            } else {
                confirmed
            },
        )));
    }
    if lists.contains(h) {
        return Ok(Some(CopyHold::Floor(imported)));
    }
    if let Some((rule, at)) = tx
        .prepare_cached("SELECT rule, at FROM tombstones WHERE hash = ?1")?
        .query_row([&h[..]], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
    {
        return Ok(Some(CopyHold::Tombstone(rule, at)));
    }
    tx.prepare_cached("SELECT rule, sealed, at, expires_at FROM quarantine WHERE hash = ?1")?
        .query_row([&h[..]], |r| {
            Ok(CopyHold::Quarantine(
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
            ))
        })
        .optional()
}

fn give_copy(tx: &Connection, h: &[u8; 20], src: &CopyHold, now: i64) -> rusqlite::Result<()> {
    match src {
        CopyHold::Floor(rule) => tx.execute(
            "INSERT OR IGNORE INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
            params![&h[..], rule, now],
        )?,
        CopyHold::Tombstone(rule, at) => tx.execute(
            "INSERT OR IGNORE INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
            params![&h[..], rule, at],
        )?,
        CopyHold::Quarantine(rule, sealed, at, expires_at) => tx.execute(
            "INSERT OR IGNORE INTO quarantine (hash, rule, sealed, at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![&h[..], rule, sealed, at, expires_at],
        )?,
    };
    Ok(())
}

impl crate::Store {
    /// The hashes paired with one of `hashes` that aren't among them: what
    /// a judgment of a stored torrent reads besides its own hashes.
    pub fn swarm_partners(&self, hashes: &[[u8; 20]]) -> Result<Vec<[u8; 20]>> {
        outside(&self.conn, hashes)
    }

    /// Whether any of `hashes`, or a hash paired with one of them, is held
    /// ([`held_hashes`]), read in one transaction of its own.
    pub fn held_with_partners(&self, hashes: &[[u8; 20]]) -> Result<bool> {
        let tx = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        let held = held_hashes(&self.conn, hashes)?.is_some();
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(held)
    }

    /// Brings this connection's copy of what floor-marked lists hold up to
    /// date, in a transaction of its own, so a hold check that follows
    /// (`held_among` under intake's lock) finds it current.
    pub fn sync_floor_lists(&self) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        crate::floor::sync_lists(&tx)?;
        tx.commit()?;
        Ok(())
    }
}

/// A store error as the SQLite error it carries, for code that returns
/// `rusqlite::Result` (the only kind the callers here can meet).
pub(crate) fn as_sqlite(e: crate::Error) -> rusqlite::Error {
    match e {
        crate::Error::Sqlite(e) => e,
        other => rusqlite::Error::ToSqlConversionFailure(Box::new(other)),
    }
}

/// The hashes a store with `swarm_pairs` (V19 to V25) uses its pairs for,
/// or can come to use with one action in its build:
/// - what its hold tables hold (`cs_hashes`, `tombstones`, `quarantine`);
/// - what any of its lists names, floor-marked or not, enabled or not, in
///   force or a version held back, and the floor-marked lists' held-back
///   removals (`floor::list_hashes` reads the floor-marked ones;
///   `list_pending::hide_under_lists` follows the other enabled ones
///   through its pairs; enabling a list or taking a held version puts the
///   rest in force).
///
/// A pair with neither hash here reaches no hold or list in it. What the
/// store stores is probed in SQL instead ([`plain_stored`]).
pub(crate) fn plain_reach(c: &Connection) -> rusqlite::Result<HashSet<[u8; 20]>> {
    let has = |name: &str| -> rusqlite::Result<bool> {
        c.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
            [name],
            |r| r.get(0),
        )
    };
    let mut out = HashSet::new();
    for table in [
        "cs_hashes",
        "tombstones",
        "quarantine",
        "cs_sig_drops",
        "cs_drop_reports",
    ] {
        if !has(table)? {
            continue;
        }
        let mut stmt = c.prepare(&format!("SELECT hash FROM {table}"))?;
        for h in stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))? {
            out.extend(<[u8; 20]>::try_from(h?).ok());
        }
    }
    if has("subscriptions")? {
        // Every list's data, floor-marked or not, enabled or not, in force
        // or held back, and the floor-marked lists' held-back removals
        // (`floor.pending:<source>`): each is packed 20-byte hashes.
        let mut stmt = c.prepare(
            "SELECT data FROM subscription_data
             UNION ALL SELECT value FROM settings
             WHERE key LIKE 'floor.pending:%' AND typeof(value) = 'blob'",
        )?;
        for d in stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))? {
            out.extend(
                d?.chunks_exact(20)
                    .filter_map(|h| <[u8; 20]>::try_from(h).ok()),
            );
        }
    }
    Ok(out)
}

/// Whether `c` stores something under a hash: a torrent under its v1 or
/// truncated v2 hash, an unverified BitTorrent item, or an import
/// candidate under either hash. One indexed probe a table, in SQL, so the
/// stored hashes are never all read into memory. A store keeps the pair
/// records of what it stores ([`trim_plain`]).
fn plain_stored(
    c: &Connection,
) -> rusqlite::Result<impl FnMut(&[u8; 20]) -> rusqlite::Result<bool> + '_> {
    let has = |name: &str| -> rusqlite::Result<bool> {
        c.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
            [name],
            |r| r.get(0),
        )
    };
    let mut probes = Vec::new();
    if has("torrents")? {
        probes.push("EXISTS (SELECT 1 FROM torrents WHERE info_hash = ?1)");
        probes.push(
            "EXISTS (SELECT 1 FROM torrents
                     WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1)",
        );
    }
    if has("unverified_items")? {
        probes.push("EXISTS (SELECT 1 FROM unverified_items WHERE network = 0 AND key = ?1)");
    }
    if has("import_candidates")? {
        probes.push("EXISTS (SELECT 1 FROM import_candidates WHERE hash = ?1)");
        probes.push(
            "EXISTS (SELECT 1 FROM import_candidates
                     WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = ?1)",
        );
    }
    let sql = if probes.is_empty() {
        "SELECT 0 WHERE ?1 IS NOT NULL".to_owned()
    } else {
        format!("SELECT {}", probes.join(" OR "))
    };
    let mut stmt = c.prepare(&sql)?;
    Ok(move |h: &[u8; 20]| {
        Ok(stmt
            .query_row([&h[..]], |r| r.get::<_, bool>(0))
            .optional()?
            .unwrap_or(false))
    })
}

/// How many `swarm_pairs` rows one page of [`trim_plain`] reads.
const PLAIN_PAGE: usize = 10_000;

/// Pages through `c`'s `swarm_pairs` rows in key order, `PLAIN_PAGE` at a
/// time, and gives `page` each page's rows that [`trim_plain`] drops:
/// those with neither hash in `reach` or stored ([`plain_stored`]) whose
/// pair `live` records too (one probe of its keyed records a row), or
/// that `live`'s journal `gone` (its entries, and those known to be lookup
/// values) lets go ([`crate::pair_use::Journalled`]). Any other row `live` doesn't
/// record stays: a rollback to `c` reaches the partner through it. Stops when `page`
/// returns `false`. Nothing for a store without the table.
fn plain_outside(
    c: &Connection,
    reach: &HashSet<[u8; 20]>,
    live: &Connection,
    gone: [&HashSet<[u8; 20]>; 2],
    mut page: impl FnMut(&[([u8; 20], [u8; 20])]) -> rusqlite::Result<bool>,
) -> rusqlite::Result<()> {
    let table: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'swarm_pairs')",
        [],
        |r| r.get(0),
    )?;
    if !table {
        return Ok(());
    }
    let mut stored = plain_stored(c)?;
    let gone = crate::pair_use::Journalled::new(gone, c, live);
    let mut stmt = c.prepare(
        "SELECT v1, v2 FROM swarm_pairs
         WHERE v1 > ?1 OR (v1 = ?1 AND v2 > ?2)
         ORDER BY v1, v2 LIMIT ?3",
    )?;
    let mut after: (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    loop {
        let mut read = 0;
        let mut outside = Vec::new();
        let mut rows = stmt.query(params![after.0, after.1, PLAIN_PAGE as i64])?;
        while let Some(r) = rows.next()? {
            read += 1;
            let (a, b): (Vec<u8>, Vec<u8>) = (r.get(0)?, r.get(1)?);
            if let (Ok(x), Ok(y)) = (<[u8; 20]>::try_from(&a[..]), <[u8; 20]>::try_from(&b[..]))
                && !reach.contains(&x)
                && !reach.contains(&y)
                && !stored(&x)?
                && !stored(&y)?
                && (partners(live, &x).map_err(as_sqlite)?.contains(&y) || gone.lets_go(&x, &y)?)
            {
                outside.push((x, y));
            }
            after = (a, b);
        }
        drop(rows);
        if !outside.is_empty() && !page(&outside)? {
            return Ok(());
        }
        if read < PLAIN_PAGE {
            return Ok(());
        }
    }
}

/// Whether `c` holds any `swarm_pairs` row [`trim_plain`] drops: it stops
/// at the first.
pub(crate) fn any_plain_outside(
    c: &Connection,
    reach: &HashSet<[u8; 20]>,
    live: &Connection,
    gone: [&HashSet<[u8; 20]>; 2],
) -> rusqlite::Result<bool> {
    let mut found = false;
    plain_outside(c, reach, live, gone, |_| {
        found = true;
        Ok(false)
    })?;
    Ok(found)
}

/// Drops, in `c`'s transaction, `c`'s `swarm_pairs` rows with neither
/// hash in `reach` or stored ([`plain_stored`]) whose pair the live store
/// `live` records, or that its journal `journalled` lets go, a page at a
/// time; how many went.
pub(crate) fn trim_plain(
    c: &Connection,
    reach: &HashSet<[u8; 20]>,
    live: &Connection,
    journalled: [&HashSet<[u8; 20]>; 2],
) -> rusqlite::Result<usize> {
    let mut delete = c.prepare_cached("DELETE FROM swarm_pairs WHERE v1 = ?1 AND v2 = ?2")?;
    let mut gone = 0;
    plain_outside(c, reach, live, journalled, |rows| {
        for (a, b) in rows {
            gone += delete.execute(params![&a[..], &b[..]])?;
        }
        Ok(true)
    })?;
    Ok(gone)
}

#[cfg(test)]
thread_local! {
    /// Test-only: the snapshot pass leaves plain pair records as they are,
    /// for comparing a rollback with and without [`trim_plain`].
    pub(crate) static KEEP_PLAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the snapshot pass trims plain pair records (always, but in a
/// test that turns it off).
pub(crate) fn trims_plain() -> bool {
    #[cfg(test)]
    {
        !KEEP_PLAIN.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        true
    }
}
