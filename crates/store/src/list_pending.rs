//! Stored torrents waiting to be judged by today's filter (§20.3,
//! `docs/decisions/2026-11-29-X-filter03-fix-b.md`): those under a hash a
//! dropping list adds, put aside in the list change's own transaction, and
//! those an engine older than the store's lists wrote. Each has
//! [`flags::LIST_PENDING`] and a `list_pending` row. Nothing serves one
//! ([`Store::serves`]) until the filter judges it, its claims included: a
//! hold deletes it, any other verdict clears the bit
//! ([`Store::set_rejudged_at`]). A judgment of its own details alone leaves
//! it ([`Store::set_marks_rejudged`]).

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Result, Store, flags};

/// The `settings` key counting changes that add hashes to a dropping list
/// that isn't part of the floor: each one moves it in its own transaction.
/// An engine records the value it was loaded from, and a write judged by
/// an engine behind it is put aside until judged again.
pub const LISTS_EPOCH_KEY: &str = "filter.lists.epoch";

/// The store's [`LISTS_EPOCH_KEY`], read in `c`'s transaction (0 before
/// any list added a hash).
pub(crate) fn epoch(c: &Connection) -> Result<i64> {
    Ok(c.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        [LISTS_EPOCH_KEY],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(0))
}

fn bump_epoch(c: &Connection) -> Result<()> {
    c.execute(
        "INSERT INTO settings (key, value) VALUES (?1, 1)
         ON CONFLICT (key) DO UPDATE SET value = value + 1",
        [LISTS_EPOCH_KEY],
    )?;
    Ok(())
}

/// Puts stored torrents `ids` aside, in `c`'s transaction, and logs each
/// it changes for the search indexer. Returns how many it put aside.
pub(crate) fn hide_ids(c: &Connection, ids: &[i64]) -> Result<usize> {
    let mut mark = c.prepare_cached(
        "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1 AND flags & ?2 = 0",
    )?;
    let mut row = c.prepare_cached("INSERT OR IGNORE INTO list_pending (id) VALUES (?1)")?;
    let mut log = c.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
    let mut n = 0;
    for &id in ids {
        if mark.execute(params![id, flags::LIST_PENDING])? > 0 {
            log.execute([id])?;
            n += 1;
        }
        row.execute([id])?;
    }
    #[cfg(test)]
    if n > 0 && FAIL_AFTER_HIDE.with(std::cell::Cell::get) {
        return Err(crate::Error::Invalid("fail point"));
    }
    Ok(n)
}

#[cfg(test)]
thread_local! {
    /// Fails [`hide_ids`] once it has put something aside, for the tests
    /// that a failed transaction keeps neither change.
    pub(crate) static FAIL_AFTER_HIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Puts aside, in `c`'s transaction, every stored torrent under any of
/// `hashes` or a hash paired with one of them (as its own v1 hash or its
/// truncated v2 hash).
pub(crate) fn hide_under(c: &Connection, hashes: &[[u8; 20]]) -> Result<usize> {
    let hashes = &crate::pairs::with_partners(c, hashes)?[..];
    let mut v1 = c.prepare_cached("SELECT id FROM torrents WHERE info_hash = ?1")?;
    let mut v2 = c.prepare_cached(
        "SELECT id FROM torrents
         WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1",
    )?;
    let mut ids = Vec::new();
    for h in hashes {
        for stmt in [&mut v1, &mut v2] {
            let mut rows = stmt.query([&h[..]])?;
            while let Some(r) = rows.next()? {
                ids.push(r.get::<_, i64>(0)?);
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    hide_ids(c, &ids)
}

/// List `id`'s hashes change from `old` to `new` (packed data), in `c`'s
/// transaction. When it's an enabled content list that isn't part of the
/// floor (whose additions delete instead; every other content list drops
/// or quarantines, as the filter applies it), and it adds any hash, the
/// stored torrents under what it adds are put aside and
/// [`LISTS_EPOCH_KEY`] moves. Returns how many were put aside.
pub(crate) fn list_added(c: &Connection, id: i64, old: Option<&[u8]>, new: &[u8]) -> Result<usize> {
    let applies: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM subscriptions
                 WHERE id = ?1 AND enabled AND NOT floor AND kind = 0)",
        [id],
        |r| r.get(0),
    )?;
    if !applies {
        return Ok(0);
    }
    let old = old.map(crate::floor::unpack).unwrap_or_default();
    let added: Vec<[u8; 20]> = crate::floor::unpack(new)
        .difference(&old)
        .copied()
        .collect();
    if added.is_empty() {
        return Ok(0);
    }
    bump_epoch(c)?;
    hide_under(c, &added)
}

/// The `settings` key holding the highest torrent id this build's writes
/// have stored (each moves it in its own transaction), from V18's
/// migration on. A torrent above it was stored some other way, so it
/// waits to be judged at the next start ([`Store::put_aside_unjudged`]).
pub const LISTS_THROUGH_KEY: &str = "filter.lists.through";

/// After a write judged by an engine loaded at lists epoch `judged`, in
/// the write's transaction: when the store's lists moved past it, the
/// torrents `ids` it wrote are put aside to be judged again. So is each
/// one paired with a hash it doesn't carry itself ([`crate::pairs`]): its
/// judgment reads the hashes paired with its own. Either way
/// [`LISTS_THROUGH_KEY`] covers them.
pub(crate) fn note_written(c: &Connection, judged: i64, ids: &[i64]) -> Result<usize> {
    let Some(&top) = ids.iter().max() else {
        return Ok(0);
    };
    c.prepare_cached(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = max(value, excluded.value)",
    )?
    .execute(params![LISTS_THROUGH_KEY, top])?;
    if judged >= epoch(c)? {
        return hide_ids(c, &paired_outside(c, ids)?);
    }
    hide_ids(c, ids)
}

/// Those of stored torrents `ids` paired with a hash that isn't one of
/// their own.
fn paired_outside(c: &Connection, ids: &[i64]) -> Result<Vec<i64>> {
    let mut stmt = c.prepare_cached(
        "SELECT info_hash, substr(info_hash_v2, 1, 20) FROM torrents WHERE id = ?1",
    )?;
    let mut out = Vec::new();
    for &id in ids {
        let Some((v1, v2)) = stmt
            .query_row([id], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Option<Vec<u8>>>(1)?))
            })
            .optional()?
        else {
            continue;
        };
        let own: Vec<[u8; 20]> = std::iter::once(v1)
            .chain(v2)
            .filter_map(|h| <[u8; 20]>::try_from(h).ok())
            .collect();
        if !crate::pairs::outside(c, &own)?.is_empty() {
            out.push(id);
        }
    }
    Ok(out)
}

/// How long a quarantine a rollback's copy writes lasts: the default
/// quarantine's.
const COPY_QUARANTINE_SECS: i64 = 30 * 86_400;

/// What's stored under every enabled content list that isn't part of the
/// floor, in a rollback's copy (which took the live store's lists), in
/// `c`'s transaction, at `now`:
/// - a copy with `list_pending` (V18 on) has each put aside, logged for the
///   indexer, until today's filter judges it, except one reached only
///   through a partner from the live store's pairs (a copy without
///   `swarm_pairs`, whose build doesn't read them): that one is held as
///   below;
/// - an older copy, whose build doesn't know the put-aside, has the list's
///   action applied: each is deleted with a tombstone (a dropping list) or
///   a quarantine row with no name (a quarantining one) under every swarm
///   hash, and logged for the indexer, as a list holds a torrent.
///
/// A torrent under more than one list follows the strongest action
/// (drop over quarantine), as the filter decides. Returns how many it
/// deleted.
///
/// An older copy's build doesn't judge its torrents again, so there:
/// - what a floor-marked list holds (its pending removals too) is dropped
///   as well, whatever else is said of it;
/// - two others are left as they are: a torrent an exception by hash lets
///   past every list that has it, and one the live store keeps, once it
///   has judged what it stores ([`has_judged`]).
///
/// What's stored under a listed hash's partner counts as under the hash:
/// by the copy's own pairs, or, for an older copy without them, by the
/// live store's (`live`).
pub(crate) fn hide_under_lists(
    c: &Connection,
    live: &Connection,
    now: i64,
) -> rusqlite::Result<usize> {
    let has = |name: &str| -> rusqlite::Result<bool> {
        c.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
            [name],
            |r| r.get(0),
        )
    };
    // A copy older than the lists holds none.
    if !has("subscriptions")? {
        return Ok(0);
    }
    let table = has("list_pending")?;
    let log = has("reindex_log")?;
    let lists: Vec<(i64, u8, Vec<u8>)> = c
        .prepare(
            "SELECT s.id, s.action, d.data FROM subscriptions s
             JOIN subscription_data d ON d.sub_id = s.id AND d.pending = 0
             WHERE s.enabled AND NOT s.floor AND s.kind = 0
             ORDER BY s.id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut v1 = c.prepare_cached("SELECT id FROM torrents WHERE info_hash = ?1")?;
    let mut v2 = c.prepare_cached(
        "SELECT id FROM torrents
         WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1",
    )?;
    // Each torrent under the list with the strongest action that holds it
    // (the first by id among equals): any but quarantine drops.
    let drops = |a: u8| a != QUARANTINE;
    let mut lists = lists;
    // The floor's lists, first: they decide before any other.
    let mut floor = std::collections::HashSet::new();
    if !table {
        let mut stmt =
            c.prepare("SELECT id FROM subscriptions WHERE floor AND enabled ORDER BY id")?;
        for id in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            let id = id?;
            let held = crate::floor::held_by(c, id).map_err(crate::pairs::as_sqlite)?;
            lists.insert(
                floor.len(),
                (id, DROP, held.into_iter().flatten().collect()),
            );
            floor.insert(id);
        }
    }
    let mut found: std::collections::BTreeMap<i64, Vec<(i64, u8)>> =
        std::collections::BTreeMap::new();
    // What's under a listed hash's partner is under the list too.
    // The pairs' query on a connection: keyed from V26, `swarm_pairs`
    // from V19 to V25, none below V19.
    let pairs_sql = |conn: &Connection| -> rusqlite::Result<Option<&'static str>> {
        let has = |name: &str| -> rusqlite::Result<bool> {
            conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
                [name],
                |r| r.get(0),
            )
        };
        Ok(if has("swarm_pair_keys")? {
            Some("SELECT pair_open(?1, sealed) FROM swarm_pair_keys WHERE k = pair_k(?1)")
        } else if has("swarm_pairs")? {
            Some(
                "SELECT v2 FROM swarm_pairs WHERE v1 = ?1
                 UNION SELECT v1 FROM swarm_pairs WHERE v2 = ?1",
            )
        } else {
            None
        })
    };
    let copy_sql = pairs_sql(c)?;
    let copy_pairs = copy_sql.is_some();
    let pairs_in = match copy_sql {
        Some(sql) => Some((c, sql)),
        None => pairs_sql(live)?.map(|sql| (live, sql)),
    };
    // The rows reached under a listed hash itself, or through the copy's
    // own pairs: only these may be put aside.
    let mut direct: std::collections::HashSet<i64> = std::collections::HashSet::new();
    let mut partners = pairs_in.map(|(p, sql)| p.prepare(sql)).transpose()?;
    for (list, action, data) in &lists {
        for h in data.chunks_exact(20) {
            let mut probe = vec![(h.to_vec(), true)];
            if let Some(stmt) = &mut partners {
                for p in stmt.query_map([h], |r| r.get::<_, Vec<u8>>(0))? {
                    probe.push((p?, copy_pairs));
                }
            }
            for (h, counts_direct) in &probe {
                for stmt in [&mut v1, &mut v2] {
                    let mut rows = stmt.query([h])?;
                    while let Some(r) = rows.next()? {
                        let id = r.get::<_, i64>(0)?;
                        if *counts_direct {
                            direct.insert(id);
                        }
                        let under = found.entry(id).or_default();
                        if !under.contains(&(*list, *action)) {
                            under.push((*list, *action));
                        }
                    }
                }
            }
        }
    }
    let mut deleted = 0;
    let judged = !table && has_judged(live)?;
    let excepted = if has("filter_exceptions")? {
        exceptions(c)?
    } else {
        std::collections::HashSet::new()
    };
    for (&id, under) in &found {
        // A copy whose build doesn't read the pairs: a row reached only
        // through a partner from the live store's pairs is held as the
        // list holds, since that build wouldn't judge it under the list.
        let changed = if table && direct.contains(&id) {
            let changed = c
                .prepare_cached(
                    "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1 AND flags & ?2 = 0",
                )?
                .execute(params![id, flags::LIST_PENDING])?;
            c.execute("INSERT OR IGNORE INTO list_pending (id) VALUES (?1)", [id])?;
            changed
        } else {
            let hashes = swarm_hashes(c, id)?;
            let by = |list: i64| hashes.iter().any(|h| excepted.contains(&(list, h.clone())));
            let left = || under.iter().filter(|(list, _)| !by(*list));
            let floored = under.iter().find(|(list, _)| floor.contains(list));
            let Some(&(list, action)) = floored
                .or_else(|| left().find(|(_, a)| drops(*a)))
                .or_else(|| left().next())
            else {
                continue;
            };
            if floored.is_none() && judged && kept_by(live, &hashes)? {
                continue;
            }
            let held = hold_in_copy(c, id, &hashes, list, action, now)?;
            deleted += held;
            held
        };
        // Logged for the indexer, so an index kept with the copy drops it.
        if changed > 0 && log {
            c.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])?;
        }
    }
    Ok(deleted)
}

/// Holds stored torrent `id` in an older copy under list `list`'s rule, as
/// its `action` holds (quarantine, or else drop, as the filter applies a
/// list), and deletes it. Returns whether it was stored.
fn hold_in_copy(
    c: &Connection,
    id: i64,
    hashes: &[Vec<u8>],
    list: i64,
    action: u8,
    now: i64,
) -> rusqlite::Result<usize> {
    let rule = format!("L-{list}");
    for h in hashes {
        if action == QUARANTINE {
            c.execute(
                "INSERT OR IGNORE INTO quarantine (hash, rule, sealed, at, expires_at)
                 VALUES (?1, ?2, NULL, ?3, ?4)",
                params![h, rule, now, now + COPY_QUARANTINE_SECS],
            )?;
        } else {
            c.execute(
                "INSERT OR IGNORE INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
                params![h, rule, now],
            )?;
        }
    }
    c.execute("DELETE FROM torrents WHERE id = ?1", [id])
}

/// Stored torrent `id`'s swarm hashes.
fn swarm_hashes(c: &Connection, id: i64) -> rusqlite::Result<Vec<Vec<u8>>> {
    let (v1, v2): (Vec<u8>, Option<Vec<u8>>) = c.query_row(
        "SELECT info_hash, info_hash_v2 FROM torrents WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut hashes = vec![v1];
    hashes.extend(v2.filter(|v| v.len() >= 20).map(|v| v[..20].to_vec()));
    hashes.retain(|h| h.len() == 20);
    Ok(hashes)
}

/// Each blocklist's exceptions by hash: the list's id and the hash. (Kind
/// 0, whose value is packed 20-byte hashes: the filter's `KIND_HASHES`.)
fn exceptions(c: &Connection) -> rusqlite::Result<std::collections::HashSet<(i64, Vec<u8>)>> {
    let mut out = std::collections::HashSet::new();
    let mut stmt = c.prepare(
        "SELECT CAST(substr(rule, 3) AS INTEGER), CAST(value AS BLOB) FROM filter_exceptions
         WHERE kind = 0 AND substr(rule, 1, 2) = 'L-'",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let (list, value): (i64, Vec<u8>) = (r.get(0)?, r.get(1)?);
        out.extend(value.chunks_exact(20).map(|h| (list, h.to_vec())));
    }
    Ok(out)
}

/// Whether the live store has judged what it stores by today's filter: it
/// puts aside what a list change leaves to judge, and its core re-judge
/// has been over it, with none due or under way.
fn has_judged(live: &Connection) -> rusqlite::Result<bool> {
    live.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table'
                 AND name = 'list_pending')
             AND EXISTS (SELECT 1 FROM settings WHERE key = ?1)
             AND NOT EXISTS (SELECT 1 FROM settings WHERE key IN (?2, ?3))",
        [
            crate::CORE_JUDGED_KEY,
            crate::CORE_PASS_KEY,
            crate::CORE_GATE_KEY,
        ],
        |r| r.get(0),
    )
}

/// Whether the live store, which [`has_judged`], keeps the torrent under
/// one of `hashes`: past any exception of yours, whatever it goes by.
fn kept_by(live: &Connection, hashes: &[Vec<u8>]) -> rusqlite::Result<bool> {
    let mut stmt = live.prepare_cached(
        "SELECT 1 FROM torrents WHERE info_hash = ?1 AND flags & ?2 = 0
         UNION ALL
         SELECT 1 FROM torrents WHERE info_hash_v2 IS NOT NULL
             AND substr(info_hash_v2, 1, 20) = ?1 AND flags & ?2 = 0",
    )?;
    for h in hashes {
        if stmt.exists(params![h, flags::LIST_PENDING])? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A list's quarantine action code (the filter's `Action::Quarantine`).
const QUARANTINE: u8 = 3;
/// A dropping list's (the filter's `Action::Drop`).
const DROP: u8 = 4;

impl Store {
    /// The store's [`LISTS_EPOCH_KEY`]: an engine records it, read before
    /// the lists it loads.
    pub fn lists_epoch(&self) -> Result<i64> {
        epoch(&self.conn)
    }

    /// Up to `limit` stored torrents waiting to be judged, after id
    /// `after`, in id order.
    pub fn list_pending_after(&self, after: i64, limit: usize) -> Result<Vec<i64>> {
        Ok(self
            .conn
            .prepare_cached("SELECT id FROM list_pending WHERE id > ?1 ORDER BY id LIMIT ?2")?
            .query_map(params![after, limit as i64], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    /// Puts aside, at a start, every stored torrent above
    /// [`LISTS_THROUGH_KEY`]: one this build's writes didn't store (a row
    /// written some other way since) wasn't judged by today's lists.
    /// Returns how many it put aside.
    pub fn put_aside_unjudged(&mut self) -> Result<usize> {
        let tx = crate::begin_write(&mut self.conn)?;
        let seen: i64 = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [LISTS_THROUGH_KEY],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let ids: Vec<i64> = tx
            .prepare("SELECT id FROM torrents WHERE id > ?1 AND flags & ?2 = 0")?
            .query_map(params![seen, flags::LIST_PENDING], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let n = hide_ids(&tx, &ids)?;
        tx.commit()?;
        Ok(n)
    }

    /// How many stored torrents wait to be judged.
    pub fn list_pending_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM list_pending", [], |r| r.get(0))?)
    }
}
