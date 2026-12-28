//! What config files and floor-marked lists added to the locked floor,
//! and the entries they later dropped (owner's decision §2.7, §20.7).
//!
//! Config files (`blocklist.files`) and lists marked as part of the floor
//! may only **add** to it. An entry a file no longer lists, or that a
//! floor-marked list's publisher removed, stays blocked and waits in a
//! *pending floor removals* list until it's removed (or kept) in the app,
//! with the effect warning and the password.
//!
//! Both are kept in `settings` as packed 20-byte hashes:
//! - `floor.file:<path>`: every entry the file added that's still in the
//!   floor, so a later start can tell what the file dropped;
//! - `floor.pending:file:<path>` and `floor.pending:list:<id>`: the
//!   entries waiting for a decision.
//!
//! A file's entries are stored in `cs_hashes` as imported (CS-1b). A
//! list's pending entries are added to its floor layer when it's applied.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Result, Store};

const MANIFEST: &str = "floor.file:";
const PENDING: &str = "floor.pending:";
/// `cs_hashes.origin` of an imported entry.
pub(crate) const IMPORTED: u8 = 2;

type Set = BTreeSet<[u8; 20]>;

/// Where a floor entry came from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FloorSource {
    /// A `blocklist.files` path, as configured.
    File(String),
    /// A subscription marked as part of the floor.
    List(i64),
}

impl FloorSource {
    /// The stable text form (`file:<path>`, `list:<id>`), also used by the
    /// filters API.
    pub fn key(&self) -> String {
        match self {
            FloorSource::File(p) => format!("file:{p}"),
            FloorSource::List(id) => format!("list:{id}"),
        }
    }

    pub fn from_key(key: &str) -> Option<FloorSource> {
        if let Some(p) = key.strip_prefix("file:") {
            return (!p.is_empty()).then(|| FloorSource::File(p.to_owned()));
        }
        let id = key.strip_prefix("list:")?.parse().ok()?;
        Some(FloorSource::List(id))
    }
}

/// What settling pending floor removals did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settled {
    /// The entries that left the source's pending list.
    pub settled: Vec<[u8; 20]>,
    /// Of those, the ones that left the floor: a removal leaves an entry
    /// another config file lists, or that the floor holds otherwise.
    pub unblocked: Vec<[u8; 20]>,
}

/// Floor entries a source dropped, still blocked until you decide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFloor {
    pub source: FloorSource,
    pub hashes: Vec<[u8; 20]>,
}

pub(crate) fn unpack(data: &[u8]) -> Set {
    data.chunks_exact(20)
        .map(|c| <[u8; 20]>::try_from(c).expect("20 bytes"))
        .collect()
}

fn read(c: &Connection, key: &str) -> Result<Set> {
    let data: Option<Vec<u8>> = c
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(data.as_deref().map(unpack).unwrap_or_default())
}

fn write(c: &Connection, key: &str, set: &Set) -> Result<()> {
    if set.is_empty() {
        c.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    } else {
        let data: Vec<u8> = set.iter().flatten().copied().collect();
        c.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, data],
        )?;
    }
    Ok(())
}

/// Whether `hash` is in `cs_hashes` as an import. Your own confirmations
/// and reports aren't any file's to drop.
fn imported(c: &Connection, hash: &[u8; 20]) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM cs_hashes WHERE hash = ?1 AND (origin = ?2 OR imported))",
        params![&hash[..], IMPORTED],
        |r| r.get(0),
    )?)
}

/// Every entry the config files other than `path` still add.
fn listed_by_other_files(c: &Connection, path: &str) -> Result<Set> {
    let mut stmt =
        c.prepare_cached("SELECT value FROM settings WHERE key LIKE 'floor.file:%' AND key != ?1")?;
    let rows = stmt.query_map([format!("{MANIFEST}{path}")], |r| r.get::<_, Vec<u8>>(0))?;
    let mut out = Set::new();
    for data in rows {
        out.extend(unpack(&data?));
    }
    Ok(out)
}

/// The hashes any config file lists.
pub(crate) fn listed_by_files(c: &Connection) -> Result<Set> {
    listed_by_other_files(c, "")
}

fn pending_key(source: &FloorSource) -> String {
    format!("{PENDING}{}", source.key())
}

/// A floor-marked list's applied version changes from `old` to `new`:
/// entries the publisher removed wait in the list's pending removals, and
/// entries it lists again leave them. Returns how many newly wait. Lists
/// that aren't part of the floor are left alone.
pub(crate) fn note_list_version(
    c: &Connection,
    id: i64,
    old: Option<&[u8]>,
    new: &[u8],
) -> Result<usize> {
    let floor: bool = c
        .query_row("SELECT floor FROM subscriptions WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(false);
    if !floor {
        return Ok(0);
    }
    let new = unpack(new);
    let key = pending_key(&FloorSource::List(id));
    let mut pending = read(c, &key)?;
    let mut added = 0;
    for h in old.map(unpack).unwrap_or_default().difference(&new) {
        added += usize::from(pending.insert(*h));
    }
    pending.retain(|h| !new.contains(h));
    write(c, &key, &pending)?;
    Ok(added)
}

/// A subscription is gone: so are its pending removals.
pub(crate) fn forget_list(c: &Connection, id: i64) -> Result<()> {
    write(c, &pending_key(&FloorSource::List(id)), &Set::new())
}

/// The `settings` key counting changes to what floor-marked lists hold:
/// each change moves it, in its own transaction, so a write can tell
/// whether its copy of the lists ([`sync_lists`]) is current.
pub const LISTS_GEN_KEY: &str = "floor.lists.gen";

/// Records, in `c`'s transaction, that what floor-marked lists hold
/// changed: a copy one or more changes behind is rebuilt whole.
pub(crate) fn bump_lists(c: &Connection) -> Result<i64> {
    Ok(c.query_row(
        "INSERT INTO settings (key, value) VALUES (?1, 1)
         ON CONFLICT (key) DO UPDATE SET value = value + 1
         RETURNING value",
        [LISTS_GEN_KEY],
        |r| r.get(0),
    )?)
}

/// How many of the latest changes that only add to what floor-marked
/// lists hold keep their added hashes (`floor_lists_delta`), for a copy
/// that many changes behind to catch up by them alone.
pub(crate) const LIST_DELTAS: i64 = 8;

/// The most hashes one kept change records ([`bump_lists_adding`]).
pub(crate) const DELTA_MAX: usize = 1 << 16;

/// Records, in `c`'s transaction, a change that only adds `added` to what
/// floor-marked lists hold: [`bump_lists`], with the hashes it added kept
/// under the new generation, so a copy behind by up to [`LIST_DELTAS`]
/// such changes adds them without a rebuild ([`sync_lists`]).
///
/// An addition of more than [`DELTA_MAX`] hashes keeps none: adding them
/// costs about what a rebuild does.
pub(crate) fn bump_lists_adding(c: &Connection, added: &[[u8; 20]]) -> Result<()> {
    if added.len() > DELTA_MAX {
        bump_lists(c)?;
        return Ok(());
    }
    let generation = bump_lists(c)?;
    let data: Vec<u8> = added.iter().flatten().copied().collect();
    c.prepare_cached("INSERT OR REPLACE INTO floor_lists_delta (gen, data) VALUES (?1, ?2)")?
        .execute(params![generation, data])?;
    c.prepare_cached("DELETE FROM floor_lists_delta WHERE gen <= ?1")?
        .execute([generation - LIST_DELTAS])?;
    Ok(())
}

/// Whether list `id` is floor-marked and on: what it lists is in the
/// floor.
pub(crate) fn applies_to_floor(c: &Connection, id: i64) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM subscriptions WHERE id = ?1 AND floor AND enabled)",
        [id],
        |r| r.get(0),
    )?)
}

/// A source's pending floor removals, read in `c`'s transaction.
pub(crate) fn pending_of(c: &Connection, source: &FloorSource) -> Result<Vec<[u8; 20]>> {
    Ok(read(c, &pending_key(source))?.into_iter().collect())
}

/// Every hash the floor-marked lists that are on hold: each one's applied
/// version and its pending removals (which stay in the floor).
pub(crate) fn list_hashes(c: &Connection) -> Result<Set> {
    let mut out = Set::new();
    let ids: Vec<i64> = c
        .prepare_cached("SELECT id FROM subscriptions WHERE floor AND enabled ORDER BY id")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for id in ids {
        out.extend(held_by(c, id)?);
    }
    Ok(out)
}

/// What floor-marked list `id` holds: its applied version and its pending
/// removals.
pub(crate) fn held_by(c: &Connection, id: i64) -> Result<Set> {
    let data: Option<Vec<u8>> = c
        .query_row(
            "SELECT data FROM subscription_data WHERE sub_id = ?1 AND pending = 0",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let mut out = data.as_deref().map(unpack).unwrap_or_default();
    out.extend(read(c, &pending_key(&FloorSource::List(id)))?);
    Ok(out)
}

/// Brings this connection's copy of what the floor-marked lists hold
/// (`temp.floor_lists`) up to date, in `c`'s transaction: a write reads it
/// to refuse a torrent under a hash the floor gained since it was judged.
/// Touched only when [`LISTS_GEN_KEY`] moved: a copy behind by changes
/// that each only added, all still kept in `floor_lists_delta`, adds what
/// they added; any other is rebuilt whole. The copy and its generation
/// live in the connection's temporary schema, so a transaction that rolls
/// back rolls the copy back with it, and nothing is written to the
/// database file.
pub(crate) fn sync_lists(c: &Connection) -> Result<()> {
    // Cached: every write path's hold check calls this, and a current
    // copy costs only these reads.
    for sql in [
        "CREATE TEMP TABLE IF NOT EXISTS floor_lists (hash BLOB PRIMARY KEY) WITHOUT ROWID",
        "CREATE TEMP TABLE IF NOT EXISTS floor_lists_gen (gen INTEGER NOT NULL)",
    ] {
        c.prepare_cached(sql)?.execute([])?;
    }
    let want: i64 = c
        .prepare_cached("SELECT value FROM main.settings WHERE key = ?1")?
        .query_row([LISTS_GEN_KEY], |r| r.get(0))
        .optional()?
        .unwrap_or(0);
    let have: Option<i64> = c
        .prepare_cached("SELECT gen FROM temp.floor_lists_gen")?
        .query_row([], |r| r.get(0))
        .optional()?;
    if have == Some(want) {
        return Ok(());
    }
    if let Some(have) = have.filter(|h| (1..=LIST_DELTAS).contains(&(want - h))) {
        let deltas: Vec<Vec<u8>> = c
            .prepare_cached(
                "SELECT data FROM main.floor_lists_delta WHERE gen > ?1 AND gen <= ?2 ORDER BY gen",
            )?
            .query_map([have, want], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        if deltas.len() as i64 == want - have {
            let mut add =
                c.prepare_cached("INSERT OR IGNORE INTO temp.floor_lists (hash) VALUES (?1)")?;
            for d in &deltas {
                for h in d.chunks_exact(20) {
                    add.execute([h])?;
                }
            }
            c.execute("UPDATE temp.floor_lists_gen SET gen = ?1", [want])?;
            return Ok(());
        }
    }
    #[cfg(test)]
    REBUILDS.with(|n| n.set(n.get() + 1));
    c.execute("DELETE FROM temp.floor_lists", [])?;
    {
        let mut add =
            c.prepare_cached("INSERT OR IGNORE INTO temp.floor_lists (hash) VALUES (?1)")?;
        for h in list_hashes(c)? {
            add.execute([&h[..]])?;
        }
    }
    c.execute("DELETE FROM temp.floor_lists_gen", [])?;
    c.execute("INSERT INTO temp.floor_lists_gen (gen) VALUES (?1)", [want])?;
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// How many times [`sync_lists`] rebuilt a copy whole, on this thread.
    pub(crate) static REBUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Deletes, in `c`'s transaction, every stored torrent under a hash list
/// `id` adds to the floor, when it's floor-marked and on: `new` (its
/// packed data) less `old` (what it held before, already deleted under).
/// Moves [`LISTS_GEN_KEY`] when a floor-marked list adds any. Returns the
/// deleted ids.
pub(crate) fn list_added(
    c: &Connection,
    id: i64,
    old: Option<&[u8]>,
    new: &[u8],
) -> Result<Vec<i64>> {
    let floor: bool = c
        .query_row("SELECT floor FROM subscriptions WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(false);
    if !floor {
        return Ok(Vec::new());
    }
    let old = old.map(unpack).unwrap_or_default();
    let added: Vec<[u8; 20]> = unpack(new).difference(&old).copied().collect();
    // What it drops waits in its pending removals, still in the floor: the
    // floor only changes by what it adds.
    if added.is_empty() {
        return Ok(Vec::new());
    }
    if !applies_to_floor(c, id)? {
        // Off: the floor holds none of it.
        bump_lists_adding(c, &[])?;
        return Ok(Vec::new());
    }
    bump_lists_adding(c, &added)?;
    // The added hashes and those paired with them, read once.
    let covered = crate::pairs::with_partners(c, &added)?;
    clear_unstored_exact(c, &covered)?;
    crate::delete_stored_exact(c, &covered)
}

/// Extends a hold to every swarm hash of one torrent, in `c`'s
/// transaction, once an info dict verified on this node has proved
/// `hashes` are one torrent's: a hash without a hold row of its own gets
/// the first held hash's tombstone or quarantine row, copied (so a release
/// by rule frees both), and the rows' own triggers clear the unverified
/// items and import candidates under it. When the held hash is a floor
/// hash, no row is written (the floor's own entries decide what it holds,
/// and a removal from it stays whole): the other hashes' unverified items
/// and import candidates are cleared directly. Nothing changes when none
/// is held. Returns the hashes it extended the hold to, for the caller to
/// delete what's stored under them.
pub(crate) fn hold_pair(c: &Connection, hashes: &[[u8; 20]]) -> Result<Vec<[u8; 20]>> {
    sync_lists(c)?;
    let held = |h: &[u8; 20]| crate::pairs::hold_of(c, h);
    let mut from = None;
    for h in hashes {
        if let Some(t) = held(h)? {
            from = Some((*h, t));
            break;
        }
    }
    let Some((src, table)) = from else {
        return Ok(Vec::new());
    };
    let mut extended = Vec::new();
    for h in hashes.iter().filter(|h| **h != src) {
        if held(h)?.is_some() {
            continue;
        }
        extended.push(*h);
        match table {
            crate::pairs::Hold::Tombstone => {
                c.execute(
                    "INSERT OR IGNORE INTO tombstones (hash, rule, at, listed)
                     SELECT ?1, rule, at, listed FROM tombstones WHERE hash = ?2",
                    params![&h[..], &src[..]],
                )?;
            }
            crate::pairs::Hold::Quarantine => {
                c.execute(
                    "INSERT OR IGNORE INTO quarantine (hash, rule, sealed, at, expires_at, listed)
                     SELECT ?1, rule, sealed, at, expires_at, listed FROM quarantine WHERE hash = ?2",
                    params![&h[..], &src[..]],
                )?;
            }
            crate::pairs::Hold::Floor => {
                clear_unstored_under(c, std::slice::from_ref(h))?;
            }
        }
    }
    Ok(extended)
}

/// Deletes, in `c`'s transaction, the unverified items (BitTorrent's) and
/// import candidates under any of `hashes` or a hash paired with one of
/// them, journalled for the snapshot purge: what a `cs_hashes` row's own
/// triggers do, for a floor entry that isn't one (a floor-marked list's).
/// Returns how many went.
pub(crate) fn clear_unstored_under(c: &Connection, hashes: &[[u8; 20]]) -> Result<usize> {
    clear_unstored_exact(c, &crate::pairs::with_partners(c, hashes)?)
}

/// [`clear_unstored_under`] for `hashes` as given, their partners already
/// among them.
fn clear_unstored_exact(c: &Connection, hashes: &[[u8; 20]]) -> Result<usize> {
    let mut journal_item = c.prepare_cached(
        "INSERT INTO snapshot_deletions (hash, at)
         SELECT key, unixepoch() FROM unverified_items WHERE network = 0 AND key = ?1
         ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at)",
    )?;
    let mut item =
        c.prepare_cached("DELETE FROM unverified_items WHERE network = 0 AND key = ?1")?;
    let mut journal_candidate = c.prepare_cached(
        "INSERT INTO snapshot_deletions (hash, at)
         SELECT hash, unixepoch() FROM import_candidates WHERE hash = ?1
         UNION ALL
         SELECT hash, unixepoch() FROM import_candidates
         WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = ?1
         ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at)",
    )?;
    let mut candidate = c.prepare_cached("DELETE FROM import_candidates WHERE hash = ?1")?;
    let mut candidate_v2 = c.prepare_cached(
        "DELETE FROM import_candidates
         WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = ?1",
    )?;
    let mut n = 0;
    for h in hashes {
        let h = &h[..];
        journal_item.execute([h])?;
        n += item.execute([h])?;
        journal_candidate.execute([h])?;
        n += candidate.execute([h])? + candidate_v2.execute([h])?;
    }
    Ok(n)
}

impl Store {
    /// Adds a config file's entries to the floor as imported CS-1b
    /// entries. Entries it added before and no longer lists stay in the
    /// floor and wait in its pending removals. Returns how many wait.
    /// A file that's no longer configured is synced with no entries.
    ///
    /// An entry another file still lists doesn't wait: that file keeps it
    /// in the floor, and it waits in that file's list if that file drops
    /// it too.
    ///
    /// Every stored torrent under an entry the file adds (one it didn't
    /// list before) is deleted in the same transaction, and logged for the
    /// search indexer. Entries it listed before were deleted under then,
    /// and the start-up sweep ([`Store::sweep_held_stored`]) covers the
    /// rest.
    pub fn sync_floor_file(&mut self, path: &str, hashes: &[[u8; 20]], at: i64) -> Result<usize> {
        let tx = crate::begin_write(&mut self.conn)?;
        let listed: Set = hashes.iter().copied().collect();
        let manifest_key = format!("{MANIFEST}{path}");
        let key = pending_key(&FloorSource::File(path.to_owned()));
        let before = read(&tx, &manifest_key)?;
        let mut pending = read(&tx, &key)?;
        {
            let mut add = tx.prepare_cached(
                "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (hash) DO UPDATE SET imported = 1
                 WHERE origin != ?2 AND NOT imported",
            )?;
            for h in &listed {
                add.execute(params![&h[..], IMPORTED, at])?;
            }
        }
        let added: Vec<[u8; 20]> = listed.difference(&before).copied().collect();
        let deleted = crate::delete_stored_under(&tx, &added)?;
        pending.extend(before.difference(&listed));
        let others = listed_by_other_files(&tx, path)?;
        let mut kept = Set::new();
        for h in pending {
            if !listed.contains(&h) && !others.contains(&h) && imported(&tx, &h)? {
                kept.insert(h);
            }
        }
        let manifest: Set = listed.union(&kept).copied().collect();
        write(&tx, &manifest_key, &manifest)?;
        write(&tx, &key, &kept)?;
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(kept.len())
    }

    /// The config files that have added floor entries, as configured.
    pub fn floor_files(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT key FROM settings WHERE key LIKE 'floor.file:%' ORDER BY key")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for k in rows {
            out.push(k?[MANIFEST.len()..].to_owned());
        }
        Ok(out)
    }

    /// Every source's pending floor removals.
    pub fn pending_floor(&self) -> Result<Vec<PendingFloor>> {
        let mut stmt = self.conn.prepare(
            "SELECT key, value FROM settings WHERE key LIKE 'floor.pending:%' ORDER BY key",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (key, data) = row?;
            if let Some(source) = FloorSource::from_key(&key[PENDING.len()..]) {
                out.push(PendingFloor {
                    source,
                    hashes: unpack(&data).into_iter().collect(),
                });
            }
        }
        Ok(out)
    }

    /// One source's pending floor removals.
    pub fn pending_floor_of(&self, source: &FloorSource) -> Result<Vec<[u8; 20]>> {
        Ok(read(&self.conn, &pending_key(source))?
            .into_iter()
            .collect())
    }

    /// Settles pending floor removals: `hashes` (all of them when `None`)
    /// leave the source's pending list. With `remove` they leave the
    /// floor; otherwise they stay in it as ordinary imported entries, no
    /// longer tied to the source. Returns the entries settled, and which
    /// of them left the floor: what else holds one of those has its row
    /// again ([`crate::size_drops::uncover`]), and
    /// [`Store::release_many`] lifts what the entry held.
    pub fn resolve_pending_floor(
        &mut self,
        source: &FloorSource,
        hashes: Option<&[[u8; 20]]>,
        remove: bool,
        at: i64,
    ) -> Result<Settled> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut unblocked = Vec::new();
        let key = pending_key(source);
        let mut pending = read(&tx, &key)?;
        let chosen: Set = match hashes {
            Some(hs) => hs
                .iter()
                .filter(|h| pending.contains(*h))
                .copied()
                .collect(),
            None => pending.clone(),
        };
        pending.retain(|h| !chosen.contains(h));
        write(&tx, &key, &pending)?;
        let mut deleted = Vec::new();
        if let FloorSource::List(_) = source {
            bump_lists(&tx)?;
        }
        match source {
            FloorSource::File(path) => {
                let manifest_key = format!("{MANIFEST}{path}");
                let mut manifest = read(&tx, &manifest_key)?;
                manifest.retain(|h| !chosen.contains(h));
                write(&tx, &manifest_key, &manifest)?;
                if remove {
                    // An entry another file lists stays: that file adds it,
                    // and the next start would add it back.
                    let others = listed_by_other_files(&tx, path)?;
                    let mut del =
                        tx.prepare_cached("DELETE FROM cs_hashes WHERE hash = ?1 AND origin = ?2")?;
                    // Your own entry stays, no longer the import's too.
                    let mut yours = tx.prepare_cached(
                        "UPDATE cs_hashes SET imported = 0 WHERE hash = ?1 AND imported",
                    )?;
                    for h in chosen.difference(&others) {
                        if del.execute(params![&h[..], IMPORTED])? > 0 {
                            unblocked.push(*h);
                        } else {
                            yours.execute([&h[..]])?;
                        }
                    }
                }
            }
            // Removed: the list's layer is rebuilt without them. Kept:
            // they become entries of their own.
            FloorSource::List(_) if !remove => {
                let mut add = tx.prepare_cached(
                    "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT (hash) DO UPDATE SET imported = 1
                     WHERE origin != ?2 AND NOT imported",
                )?;
                for h in &chosen {
                    add.execute(params![&h[..], IMPORTED, at])?;
                }
                drop(add);
                // Already in the floor through the list; the delete makes
                // sure, in the same transaction as the entries.
                let chosen: Vec<[u8; 20]> = chosen.iter().copied().collect();
                deleted = crate::delete_stored_under(&tx, &chosen)?;
            }
            // Removed: what the floor still holds by hash stays blocked.
            FloorSource::List(_) => {
                for h in &chosen {
                    let held: bool = tx.query_row(
                        "SELECT EXISTS (SELECT 1 FROM cs_hashes WHERE hash = ?1)",
                        [&h[..]],
                        |r| r.get(0),
                    )?;
                    if !held {
                        unblocked.push(*h);
                    }
                }
            }
        }
        for h in &unblocked {
            crate::size_drops::uncover(&tx, h, at, true)?;
        }
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(Settled {
            settled: chosen.into_iter().collect(),
            unblocked,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewSubscription, Refresh, StoreConfig};

    fn store() -> Store {
        Store::open_in_memory(StoreConfig::default()).unwrap()
    }

    fn cs(s: &Store) -> Vec<([u8; 20], u8)> {
        let mut v = s.filter_state().unwrap().cs_hashes;
        v.sort();
        v
    }

    #[test]
    fn sources_round_trip() {
        for s in [FloorSource::File("/a/b:c.txt".into()), FloorSource::List(7)] {
            assert_eq!(FloorSource::from_key(&s.key()), Some(s));
        }
        assert_eq!(FloorSource::from_key("file:"), None);
        assert_eq!(FloorSource::from_key("list:x"), None);
        assert_eq!(FloorSource::from_key("other"), None);
    }

    #[test]
    fn files_only_add() {
        let mut s = store();
        let (a, b, c) = ([1; 20], [2; 20], [3; 20]);
        assert_eq!(s.sync_floor_file("f.txt", &[a, b], 10).unwrap(), 0);
        assert_eq!(cs(&s), [(a, IMPORTED), (b, IMPORTED)]);
        // `b` was deleted from the file: still in the floor, waiting.
        assert_eq!(s.sync_floor_file("f.txt", &[a, c], 20).unwrap(), 1);
        assert_eq!(cs(&s).len(), 3);
        let p = s.pending_floor().unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].source, FloorSource::File("f.txt".into()));
        assert_eq!(p[0].hashes, [b]);
        // Reported again on the next start, until it's decided.
        assert_eq!(s.sync_floor_file("f.txt", &[a, c], 30).unwrap(), 1);
        // Listed again: no longer waiting.
        assert_eq!(s.sync_floor_file("f.txt", &[a, b, c], 40).unwrap(), 0);
        assert!(s.pending_floor().unwrap().is_empty());
        // The file left the config: everything it added waits.
        assert_eq!(s.floor_files().unwrap(), ["f.txt"]);
        assert_eq!(s.sync_floor_file("f.txt", &[], 50).unwrap(), 3);
        assert_eq!(cs(&s).len(), 3);
    }

    #[test]
    fn removals_take_effect_only_when_settled() {
        let mut s = store();
        let (a, b, mine) = ([1; 20], [2; 20], [9; 20]);
        s.add_cs_hashes(&[mine], 0, 1).unwrap();
        s.sync_floor_file("f.txt", &[a, b, mine], 10).unwrap();
        // Your confirmation is the import's too, so that waits with them.
        assert_eq!(s.sync_floor_file("f.txt", &[], 20).unwrap(), 3);
        let src = FloorSource::File("f.txt".into());
        // Keeping `a` makes it an ordinary entry; removing `b` unblocks it.
        assert_eq!(
            s.resolve_pending_floor(&src, Some(&[a, [7; 20]]), false, 30)
                .unwrap(),
            Settled {
                settled: vec![a],
                unblocked: vec![]
            }
        );
        assert_eq!(
            s.resolve_pending_floor(&src, None, true, 30).unwrap(),
            Settled {
                settled: vec![b, mine],
                unblocked: vec![b]
            }
        );
        // Yours stays, and is only yours now.
        assert_eq!(cs(&s), [(a, IMPORTED), (mine, 0)]);
        assert!(!imported(&s.conn, &mine).unwrap());
        assert!(s.take_back_cs(&[mine]).unwrap().kept.is_empty());
        assert_eq!(cs(&s), [(a, IMPORTED)]);
        s.add_cs_hashes(&[mine], 0, 1).unwrap();
        assert!(s.pending_floor().unwrap().is_empty());
        // Settled entries aren't the file's any more.
        assert_eq!(s.sync_floor_file("f.txt", &[], 40).unwrap(), 0);
        assert_eq!(cs(&s).len(), 2);
    }

    /// What a file added and you confirmed waits when the file drops it, and
    /// can still be removed there once yours is taken back.
    #[test]
    fn an_entry_yours_and_a_files_waits_when_the_file_drops_it() {
        let mut s = store();
        let h = [1; 20];
        s.sync_floor_file("f.txt", &[h], 10).unwrap();
        s.add_cs_hashes(&[h], 0, 11).unwrap();
        assert_eq!(s.sync_floor_file("f.txt", &[], 20).unwrap(), 1);
        assert_eq!(s.take_back_cs(&[h]).unwrap().kept, [h]);
        assert_eq!(s.sync_floor_file("f.txt", &[], 30).unwrap(), 1);
        let src = FloorSource::File("f.txt".into());
        let done = s.resolve_pending_floor(&src, None, true, 40).unwrap();
        assert_eq!(done.unblocked, [h]);
        assert!(cs(&s).is_empty());
    }

    /// An entry two files list stays blocked while either lists it, and
    /// never waits in one file's list while the other still adds it.
    #[test]
    fn an_entry_two_files_list_stays_while_either_does() {
        let mut s = store();
        let (a, h) = ([1; 20], [2; 20]);
        s.sync_floor_file("a.txt", &[a, h], 10).unwrap();
        s.sync_floor_file("b.txt", &[h], 10).unwrap();
        // `a.txt` drops `h`; `b.txt` still lists it, so nothing waits.
        assert_eq!(s.sync_floor_file("a.txt", &[a], 20).unwrap(), 0);
        assert_eq!(s.sync_floor_file("b.txt", &[h], 20).unwrap(), 0);
        assert!(s.pending_floor().unwrap().is_empty());
        assert!(cs(&s).contains(&(h, IMPORTED)));
        // Then `b.txt` drops it too: it waits there.
        assert_eq!(s.sync_floor_file("a.txt", &[a], 30).unwrap(), 0);
        assert_eq!(s.sync_floor_file("b.txt", &[], 30).unwrap(), 1);
        let src = FloorSource::File("b.txt".into());
        assert_eq!(s.pending_floor_of(&src).unwrap(), [h]);
        assert_eq!(
            s.resolve_pending_floor(&src, None, true, 40)
                .unwrap()
                .unblocked,
            [h]
        );
        assert!(!cs(&s).contains(&(h, IMPORTED)), "removed");

        // A file that starts listing an entry after another dropped it:
        // removing it through the first file's list leaves it blocked.
        let mut s = store();
        s.sync_floor_file("a.txt", &[h], 10).unwrap();
        assert_eq!(s.sync_floor_file("a.txt", &[], 20).unwrap(), 1);
        s.sync_floor_file("b.txt", &[h], 20).unwrap();
        let src = FloorSource::File("a.txt".into());
        assert_eq!(
            s.resolve_pending_floor(&src, None, true, 30).unwrap(),
            Settled {
                settled: vec![h],
                unblocked: vec![]
            },
            "settled, but b.txt still adds it"
        );
        assert!(cs(&s).contains(&(h, IMPORTED)));
        assert!(s.pending_floor().unwrap().is_empty());
    }

    #[test]
    fn floor_lists_keep_what_upstream_removed() {
        let mut s = store();
        let mut sub = |url: &str, floor: bool| {
            s.add_subscription(&NewSubscription {
                url,
                name: url,
                kind: 0,
                format: Some("hashes"),
                action: 4,
                floor,
                interval_secs: 3600,
            })
            .unwrap()
        };
        let (floor, plain) = (sub("https://a/", true), sub("https://b/", false));
        let v = |hs: &[[u8; 20]]| hs.concat();
        let updated = |s: &mut Store, id, data: &[u8]| {
            s.record_refresh(
                id,
                1,
                &Refresh::Updated {
                    data,
                    entries: (data.len() / 20) as i64,
                    etag: None,
                    last_modified: None,
                },
            )
            .unwrap()
        };
        let (a, b, c) = ([1; 20], [2; 20], [3; 20]);
        for id in [floor, plain] {
            assert_eq!(updated(&mut s, id, &v(&[a, b, c])), 0);
            assert_eq!(updated(&mut s, id, &v(&[a, c])), usize::from(id == floor));
        }
        let src = FloorSource::List(floor);
        assert_eq!(s.pending_floor_of(&src).unwrap(), [b]);
        assert!(
            s.pending_floor_of(&FloorSource::List(plain))
                .unwrap()
                .is_empty()
        );
        // A held version that drops `c`, accepted.
        s.record_refresh(
            floor,
            2,
            &Refresh::Held {
                data: &v(&[a]),
                entries: 1,
                etag: None,
                last_modified: None,
                why: "shrank",
            },
        )
        .unwrap();
        assert!(s.resolve_held(floor, true, 3).unwrap());
        assert_eq!(s.pending_floor_of(&src).unwrap(), [b, c]);
        // Listed again upstream: no longer waiting.
        updated(&mut s, floor, &v(&[a, b]));
        assert_eq!(s.pending_floor_of(&src).unwrap(), [c]);
        // Kept: an ordinary imported entry.
        s.resolve_pending_floor(&src, None, false, 4).unwrap();
        assert_eq!(cs(&s), [(c, IMPORTED)]);
        updated(&mut s, floor, &v(&[a]));
        assert!(s.remove_subscription(floor).unwrap());
        assert!(s.pending_floor().unwrap().is_empty());
    }
}

/// The start-up sweep's and a floor-list apply's cost on a large store,
/// on disk: `cargo test -p lodestar-store --release -- --ignored
/// sweep_cost --nocapture`, with `SWEEP_COST_TORRENTS` stored torrents
/// (default 1,000,000) and `SWEEP_COST_HELD` held hashes (default
/// 1,000,000). Prints seconds; asserts only what it deleted.
#[cfg(test)]
mod cost {
    use std::time::Instant;

    use rusqlite::params;

    use crate::{NewSubscription, Refresh, Store, StoreConfig};

    fn env(key: &str, default: u64) -> u64 {
        std::env::var(key)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    /// A made-up 20-byte hash for counter `i` in namespace `ns`.
    fn h(ns: u8, i: u64) -> [u8; 20] {
        let mut out = [0u8; 20];
        let mut x = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(ns) << 56;
        for chunk in out.chunks_mut(8) {
            x ^= x >> 33;
            x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
            x ^= x >> 29;
            for (b, v) in chunk.iter_mut().zip(x.to_le_bytes()) {
                *b = v;
            }
        }
        out[0] = ns;
        out
    }

    #[test]
    #[ignore = "a measurement, run by hand in release"]
    fn sweep_cost() {
        let torrents = env("SWEEP_COST_TORRENTS", 1_000_000);
        let held = env("SWEEP_COST_HELD", 1_000_000);
        let matches = 1_000u64;
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("cost.db"), StoreConfig::default()).unwrap();
        let t = Instant::now();
        {
            let tx = store.conn.transaction().unwrap();
            {
                let mut ins = tx
                    .prepare(
                        "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len,
                             piece_count, file_count, info_size, flags, discovered_at,
                             metadata_at, last_seen_at)
                         VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                    )
                    .unwrap();
                for i in 0..torrents {
                    // One in ten a hybrid, announced under its v2 hash too.
                    let v2 = (i % 10 == 0).then(|| {
                        let mut v = [0u8; 32];
                        v[..20].copy_from_slice(&h(2, i));
                        v
                    });
                    ins.execute(params![&h(1, i)[..], v2.as_ref().map(|v| &v[..])])
                        .unwrap();
                }
                let mut cs = tx
                    .prepare("INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 2, 1)")
                    .unwrap();
                for i in 0..held {
                    // `matches` of them stored, half under a hybrid's v2.
                    let hash = if i < matches / 2 {
                        h(1, i * 7)
                    } else if i < matches {
                        h(2, i * 10)
                    } else {
                        h(3, i)
                    };
                    cs.execute([&hash[..]]).unwrap();
                }
            }
            tx.commit().unwrap();
        }
        println!(
            "built {torrents} torrents, {held} held in {:.1} s",
            t.elapsed().as_secs_f64()
        );
        let lists = super::list_hashes(&store.conn).unwrap();
        let t = Instant::now();
        let by_torrent = store.sweep_by_torrent(&lists, &Default::default()).unwrap();
        println!(
            "by torrent: {:.2} s, deleted {}",
            t.elapsed().as_secs_f64(),
            by_torrent.len()
        );
        assert_eq!(by_torrent.len() as u64, matches);
        let t = Instant::now();
        let (by_hash, _) = store.sweep_by_hash(&lists, true).unwrap();
        println!(
            "by hash: {:.2} s, deleted {}",
            t.elapsed().as_secs_f64(),
            by_hash.len()
        );
        assert!(by_hash.is_empty());
        let t = Instant::now();
        let swept = store.sweep_held_stored().unwrap();
        println!(
            "chosen ({}): {:.2} s",
            if swept.by_torrent {
                "by torrent"
            } else {
                "by hash"
            },
            t.elapsed().as_secs_f64()
        );
        // One floor-marked list version with 100,000 new hashes, 100 of
        // them stored, applied in its single transaction.
        let id = store
            .add_subscription(&NewSubscription {
                url: "https://lists.invalid/floor",
                name: "floor",
                kind: 0,
                format: None,
                action: 0,
                floor: true,
                interval_secs: 86_400,
            })
            .unwrap();
        let data: Vec<u8> = (0..100_000u64)
            .flat_map(|i| {
                if i < 100 {
                    h(1, 20_001 + i * 3)
                } else {
                    h(4, i)
                }
            })
            .collect();
        let t = Instant::now();
        store
            .record_refresh(
                id,
                2,
                &Refresh::Updated {
                    data: &data,
                    entries: 100_000,
                    etag: None,
                    last_modified: None,
                },
            )
            .unwrap();
        println!(
            "floor list apply, 100000 new: {:.2} s",
            t.elapsed().as_secs_f64()
        );
        let left: i64 = store
            .conn
            .query_row("SELECT count(*) FROM torrents", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left as u64, torrents - matches - 100);
    }
}
