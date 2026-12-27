//! Which pair records ([`crate::pairs`]) a store still uses, and dropping
//! the ones it doesn't.
//!
//! A pair is in use while either of its hashes is
//! - held (`cs_hashes`, `tombstones`, `quarantine`);
//! - named by a blocklist, floor-marked or not, on or off, in the version
//!   in force or one held back, or among a floor-marked list's pending
//!   removals;
//! - stored: a torrent, an unverified BitTorrent item or an import
//!   candidate.
//!
//! [`forget`] drops the pairs of the hashes a transaction removed, in that
//! transaction. [`Store::sweep_pairs`] goes over a whole store once. Both
//! keep a pair whenever something that
//! could name it can't be read.
//!
//! What the live store drops is journalled for its snapshots
//! ([`crate::snapshots`]) by the row's lookup value, never by the hash:
//! `snapshot_deletions` takes any 20 bytes, and no torrent's hash equals
//! one but by chance.

use std::collections::{BTreeSet, HashSet};
use std::hash::BuildHasher;

use rusqlite::{Connection, OptionalExtension, params};

use crate::pair_key::Lookups;
use crate::{Result, Store};

type Hash = [u8; 20];
/// A pair: its two hashes, the lower first.
type Pair = (Hash, Hash);

/// The `settings` row a finished [`Store::sweep_pairs`] sets to 1. Removing
/// a blocklist makes it negative, lower each time, so a sweep running then
/// knows ([`make_due`]). A rollback, whose copy takes the other store's
/// records whole, deletes it.
pub(crate) const SWEPT_KEY: &str = "pairs.swept";

/// The `settings` row that says when this store last came from a restore,
/// or first ran a version that sweeps: a snapshot from before then can
/// store torrents this store never had, which its journal doesn't name.
pub(crate) const RESTORED_KEY: &str = "pairs.restored";

/// Moves [`RESTORED_KEY`] forward to `at`, never back.
pub(crate) fn restored(c: &Connection, at: i64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = max(value, excluded.value)",
        params![RESTORED_KEY, at],
    )?;
    Ok(())
}

/// What becomes of a snapshot's row the live store's journal names only by
/// its lookup value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unnamed {
    /// It stays: the snapshot can store its hash, and finding out would
    /// read every torrent it stores.
    Stays,
    /// It goes unless the snapshot holds, lists or stores its hash. The
    /// stored torrents read are the hybrids: one the live store has deleted
    /// is journalled by its hashes, and gone from the snapshot by now.
    Hybrids,
    /// As `Hybrids`, with every stored torrent read.
    All,
}

/// Has the next start sweep, in `c`'s transaction, even if a sweep is
/// running now.
pub(crate) fn make_due(c: &Connection) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO settings (key, value) VALUES (?1, -1)
         ON CONFLICT (key) DO UPDATE SET value = min(value, 0) - 1",
        [SWEPT_KEY],
    )?;
    Ok(())
}

/// How many rows one read of [`Store::sweep_pairs`] takes.
const PAGE: usize = 20_000;

/// How many rows [`Store::sweep_pairs`] drops in one write transaction.
const DROP_CHUNK: usize = 100_000;

/// How long it lets other writers in between two.
const DROP_PAUSE: std::time::Duration = std::time::Duration::from_millis(110);

fn has(c: &Connection, table: &str) -> rusqlite::Result<bool> {
    c.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
    )?
    .query_row([table], |r| r.get(0))
}

/// How a store keeps its pairs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// `swarm_pair_keys` (V26 on).
    Keyed,
    /// `swarm_pairs` (V19 to V25).
    Plain,
    No,
}

fn kept(c: &Connection) -> rusqlite::Result<Kept> {
    Ok(if has(c, "swarm_pair_keys")? {
        Kept::Keyed
    } else if has(c, "swarm_pairs")? {
        Kept::Plain
    } else {
        Kept::No
    })
}

/// Whether `?1` is held.
const HELD: &str = "SELECT 1 FROM cs_hashes WHERE hash = ?1
    UNION ALL SELECT 1 FROM tombstones WHERE hash = ?1
    UNION ALL SELECT 1 FROM quarantine WHERE hash = ?1";

/// Whether `?1` is held or stored: every table is there in a schema with
/// pair records.
const HELD_OR_STORED: &str = "SELECT 1 FROM cs_hashes WHERE hash = ?1
    UNION ALL SELECT 1 FROM tombstones WHERE hash = ?1
    UNION ALL SELECT 1 FROM quarantine WHERE hash = ?1
    UNION ALL SELECT 1 FROM torrents WHERE info_hash = ?1
    UNION ALL SELECT 1 FROM torrents
        WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1
    UNION ALL SELECT 1 FROM unverified_items WHERE network = 0 AND key = ?1
    UNION ALL SELECT 1 FROM import_candidates WHERE hash = ?1
    UNION ALL SELECT 1 FROM import_candidates
        WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = ?1";

/// Every hash `c`'s blocklists name, in turn, and the pending removals of
/// the floor-marked ones. Returns whether it could read them all: `false`
/// for a content list that isn't whole 20-byte hashes.
fn each_listed(c: &Connection, mut f: impl FnMut(&Hash)) -> rusqlite::Result<bool> {
    let mut stmt = c.prepare(
        "SELECT coalesce(s.kind, 0), d.data FROM subscription_data d
             LEFT JOIN subscriptions s ON s.id = d.sub_id
         UNION ALL SELECT 0, value FROM settings
             WHERE key >= 'floor.pending:' AND key < 'floor.pending;'",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let content = r.get::<_, i64>(0)? == 0;
        let rusqlite::types::ValueRef::Blob(data) = r.get_ref(1)? else {
            return Ok(false);
        };
        if content && data.len() % 20 != 0 {
            return Ok(false);
        }
        for h in data.chunks_exact(20) {
            f(h.try_into().expect("20 bytes"));
        }
    }
    Ok(true)
}

/// The pairs of `hashes` that `c` doesn't use. For a snapshot, `live` is
/// the live store: a pair with a hash it holds or lists stays too, since a
/// rollback takes those holds and lists into the copy.
fn unused(
    c: &Connection,
    kind: Kept,
    hashes: &[Hash],
    live: Option<&Connection>,
) -> rusqlite::Result<BTreeSet<Pair>> {
    let sql = match kind {
        Kept::Keyed => "SELECT pair_open(?1, sealed) FROM swarm_pair_keys WHERE k = pair_k(?1)",
        Kept::Plain => {
            "SELECT v2 FROM swarm_pairs WHERE v1 = ?1 UNION ALL SELECT v1 FROM swarm_pairs WHERE v2 = ?1"
        }
        Kept::No => return Ok(BTreeSet::new()),
    };
    let mut out = BTreeSet::new();
    {
        let mut partners = c.prepare_cached(sql)?;
        let mut used = c.prepare_cached(HELD_OR_STORED)?;
        for h in hashes {
            let found: Vec<Vec<u8>> = partners
                .query_map([&h[..]], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for p in found.iter().filter_map(|p| Hash::try_from(&p[..]).ok()) {
                let pair = (*h.min(&p), *h.max(&p));
                if !out.contains(&pair) && !used.exists([&h[..]])? && !used.exists([&p[..]])? {
                    out.insert(pair);
                }
            }
        }
    }
    if let Some(live) = live.filter(|_| !out.is_empty()) {
        // One from before pair records can't say.
        if kept(live)? != Kept::Keyed {
            return Ok(BTreeSet::new());
        }
        let mut held = live.prepare_cached(HELD)?;
        for (a, b) in std::mem::take(&mut out) {
            if !held.exists([&a[..]])? && !held.exists([&b[..]])? {
                out.insert((a, b));
            }
        }
    }
    // The lists are read whole, so only for a pair nothing else uses.
    for c in std::iter::once(c).chain(live) {
        if out.is_empty() {
            break;
        }
        let ours: HashSet<Hash> = out.iter().flat_map(|(a, b)| [*a, *b]).collect();
        let mut named = HashSet::new();
        let whole = each_listed(c, |h| {
            if ours.contains(h) {
                named.insert(*h);
            }
        })?;
        if !whole {
            return Ok(BTreeSet::new());
        }
        out.retain(|(a, b)| !named.contains(a) && !named.contains(b));
    }
    Ok(out)
}

/// Records that the row with lookup value `k` is gone, for the snapshots.
const JOURNAL: &str = "INSERT INTO snapshot_deletions (hash, at) VALUES (?1, ?2)
     ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at)";

fn clock(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT unixepoch()", [], |r| r.get(0))
}

/// Drops the pairs of `hashes` that `c` doesn't use any more, in `c`'s
/// transaction, once what they were stored or held under is gone, and
/// journals each. Returns how many.
pub(crate) fn forget(c: &Connection, hashes: &[Hash]) -> Result<usize> {
    if hashes.is_empty() {
        return Ok(0);
    }
    let gone = unused(c, Kept::Keyed, hashes, None)?;
    if gone.is_empty() {
        return Ok(0);
    }
    // One time for both rows of a pair, so the journal lets go of both at
    // once.
    let at = clock(c)?;
    let mut journal = c.prepare_cached(&JOURNAL.replace("?1", "pair_k(?1)"))?;
    for (a, b) in &gone {
        for h in [a, b] {
            journal.execute(params![&h[..], at])?;
        }
    }
    drop_pairs(c, Kept::Keyed, &gone)?;
    Ok(gone.len())
}

/// [`forget`] in a snapshot, of any schema: nothing is journalled, and a
/// pair with a hash the live store `live` holds or lists stays. With no
/// live store to ask, every pair does.
pub(crate) fn forget_in_copy(
    c: &Connection,
    live: Option<&Connection>,
    hashes: &[Hash],
) -> rusqlite::Result<usize> {
    if hashes.is_empty() || live.is_none() {
        return Ok(0);
    }
    let kind = kept(c)?;
    let gone = unused(c, kind, hashes, live)?;
    drop_pairs(c, kind, &gone)?;
    Ok(gone.len())
}

fn drop_pairs(c: &Connection, kind: Kept, pairs: &BTreeSet<Pair>) -> rusqlite::Result<()> {
    let mut delete = c.prepare_cached(match kind {
        Kept::Keyed => {
            "DELETE FROM swarm_pair_keys WHERE k = pair_k(?1) AND sealed = pair_open(?1, ?2)"
        }
        Kept::Plain => "DELETE FROM swarm_pairs WHERE v1 = ?1 AND v2 = ?2",
        Kept::No => return Ok(()),
    })?;
    for (a, b) in pairs {
        delete.execute(params![&a[..], &b[..]])?;
        delete.execute(params![&b[..], &a[..]])?;
    }
    Ok(())
}

/// Whether a hold under `rule` that ended lets its hash's pair go: not the
/// child-safety core's, nor a floor-marked list's, nor one of a list that
/// isn't there to say (its removal has the sweep due).
pub(crate) fn lets_go(c: &Connection, rule: &str) -> Result<bool> {
    if rule.starts_with("CS-") || crate::filter::is_floor_hold(rule) {
        return Ok(false);
    }
    let Some(list) = rule.strip_prefix("L-") else {
        return Ok(true);
    };
    let id = list.split('+').next().unwrap_or(list);
    Ok(
        c.prepare_cached("SELECT NOT floor FROM subscriptions WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?
            .unwrap_or(false),
    )
}

/// [`forget`] for holds that ended, each its hash and rule.
pub(crate) fn hold_ended<'a>(
    c: &Connection,
    ended: impl IntoIterator<Item = (Hash, &'a str)>,
) -> Result<usize> {
    let mut hashes = Vec::new();
    let mut last: Option<(&str, bool)> = None;
    for (h, rule) in ended {
        let goes = match last {
            Some((r, goes)) if r == rule => goes,
            _ => lets_go(c, rule)?,
        };
        last = Some((rule, goes));
        if goes {
            hashes.push(h);
        }
    }
    forget(c, &hashes)
}

/// Stored torrent `id`'s swarm hashes, read before it's deleted.
pub(crate) fn hashes_of(c: &Connection, id: i64) -> rusqlite::Result<Vec<Hash>> {
    let row: Option<(Vec<u8>, Option<Vec<u8>>)> = c
        .prepare_cached(
            "SELECT info_hash, substr(info_hash_v2, 1, 20) FROM torrents WHERE id = ?1",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(row.map_or_else(Vec::new, |(v1, v2)| own(&v1, v2.as_deref())))
}

/// A row's own hash and its truncated v2 hash, those that are 20 bytes.
pub(crate) fn own(v1: &[u8], v2: Option<&[u8]>) -> Vec<Hash> {
    std::iter::once(v1)
        .chain(v2)
        .filter_map(|h| Hash::try_from(h).ok())
        .collect()
}

/// Whether the live store's journal lets a pair of a snapshot's go: it
/// names the lookup value of one of its hashes, which says the live store
/// dropped the pair; or it names one of the hashes, which says only that
/// something under it was deleted, and the live store holds and lists
/// neither.
pub(crate) struct Journalled<'a> {
    entries: &'a HashSet<Hash>,
    /// Keys the lookup values as the snapshot's connection does.
    conn: &'a Connection,
    live: &'a Connection,
    /// What `live` holds and lists, read once a hash is named.
    reach: std::cell::OnceCell<HashSet<Hash>>,
}

impl<'a> Journalled<'a> {
    pub(crate) fn new(
        entries: &'a HashSet<Hash>,
        conn: &'a Connection,
        live: &'a Connection,
    ) -> Journalled<'a> {
        Journalled {
            entries,
            conn,
            live,
            reach: std::cell::OnceCell::new(),
        }
    }

    pub(crate) fn lets_go(&self, a: &Hash, b: &Hash) -> rusqlite::Result<bool> {
        if self.entries.is_empty() {
            return Ok(false);
        }
        for h in [a, b] {
            let k: Vec<u8> = self
                .conn
                .prepare_cached("SELECT pair_k(?1)")?
                .query_row([&h[..]], |r| r.get(0))?;
            if Hash::try_from(k).is_ok_and(|k| self.entries.contains(&k)) {
                return Ok(true);
            }
        }
        if !self.entries.contains(a) && !self.entries.contains(b) {
            return Ok(false);
        }
        let reach = match self.reach.get() {
            Some(reach) => reach,
            None => {
                let read = crate::pairs::plain_reach(self.live)?;
                self.reach.get_or_init(|| read)
            }
        };
        Ok(!reach.contains(a) && !reach.contains(b))
    }
}

/// One row of `swarm_pair_keys`: `(k, sealed)`.
type Row = (Hash, Hash);

/// Every keyed row of a store, in order, with the ones found in use: what
/// a walk over the hashes the store uses marks. In memory whole, so a used
/// hash's rows, and its partners' rows for it, are found without reading
/// the store.
#[derive(Debug, Default)]
struct Marks {
    rows: Vec<Row>,
    used: Vec<bool>,
}

impl Marks {
    fn read(c: &Connection) -> rusqlite::Result<Marks> {
        let rows = c
            .prepare("SELECT k, sealed FROM swarm_pair_keys ORDER BY k, sealed")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<Row>>>()?;
        Ok(Marks {
            used: vec![false; rows.len()],
            rows,
        })
    }

    /// Marks the rows of `h`'s pairs, each pair's two.
    fn mark(&mut self, lookups: &Lookups, h: &Hash) {
        let k = lookups.of(h);
        let first = self.rows.partition_point(|r| r.0 < k);
        for at in first..self.rows.len() {
            if self.rows[at].0 != k {
                break;
            }
            // Marked from its partner's side, or before: with its pair.
            if std::mem::replace(&mut self.used[at], true) {
                continue;
            }
            let p = lookups.seal(h, &self.rows[at].1);
            let other = (lookups.of(&p), lookups.seal(&p, h));
            if let Ok(at) = self.rows.binary_search(&other) {
                self.used[at] = true;
            }
        }
    }

    /// The rows from `from` on that nothing marked, each with its place.
    fn unmarked(&self, from: usize) -> impl Iterator<Item = (usize, &Row)> {
        (self.rows.iter().zip(&self.used).enumerate().skip(from))
            .filter_map(|(at, (row, used))| (!used).then_some((at, row)))
    }
}

/// What a snapshot's walk reads, a page at a time by its first column: its
/// holds, then its lists (`""`, read whole), then what it stores.
const COPY_STEPS: [&str; 7] = [
    "SELECT hash, hash, NULL FROM cs_hashes WHERE hash > ?1 ORDER BY hash LIMIT ?2",
    "SELECT hash, hash, NULL FROM tombstones WHERE hash > ?1 ORDER BY hash LIMIT ?2",
    "SELECT hash, hash, NULL FROM quarantine WHERE hash > ?1 ORDER BY hash LIMIT ?2",
    "",
    // The hybrids alone, through their index ([`Unnamed::All`] reads
    // [`STORED`]'s).
    "SELECT substr(info_hash_v2, 1, 20), info_hash, substr(info_hash_v2, 1, 20) FROM torrents
     WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) > ?1
     ORDER BY substr(info_hash_v2, 1, 20) LIMIT ?2",
    STORED[0],
    STORED[2],
];
/// Where [`COPY_STEPS`] reads the lists, and the torrents.
const LISTS: usize = 3;
const TORRENTS: usize = 4;

/// A walk over what a snapshot uses, kept when its time runs out so the
/// next pass goes on. What the snapshot loses meanwhile stays marked: then
/// a row stays with it.
#[derive(Debug)]
pub(crate) struct Walk {
    marks: Marks,
    step: usize,
    after: Option<rusqlite::types::Value>,
}

/// What goes from a snapshot with the live store's journal.
#[derive(Debug, Default)]
pub(crate) struct Going {
    pairs: BTreeSet<Pair>,
    rows: Vec<Row>,
    /// The time ran out first: the next pass goes on.
    pub left: bool,
}

impl Going {
    pub(crate) fn is_empty(&self) -> bool {
        self.pairs.is_empty() && self.rows.is_empty()
    }

    /// Drops it from the snapshot `c`, in its transaction.
    pub(crate) fn drop_from(&self, c: &Connection) -> rusqlite::Result<()> {
        drop_pairs(c, Kept::Keyed, &self.pairs)?;
        drop_rows(c, self.rows.iter()).map(|_| ())
    }
}

fn drop_rows<'a>(
    c: &Connection,
    rows: impl Iterator<Item = &'a Row>,
) -> rusqlite::Result<Vec<Hash>> {
    let mut delete =
        c.prepare_cached("DELETE FROM swarm_pair_keys WHERE k = ?1 AND sealed = ?2")?;
    let mut gone = Vec::new();
    for (k, sealed) in rows {
        if delete.execute(params![&k[..], &sealed[..]])? > 0 {
            gone.push(*k);
        }
    }
    Ok(gone)
}

/// The live store's journal, as a snapshot's keyed records follow it.
pub(crate) struct Follow<'a> {
    /// The live store, for what [`forget_in_copy`] asks it.
    pub live: Option<&'a Connection>,
    /// Its key's: with none, or one that didn't write the snapshot's
    /// records, nothing goes.
    pub lookups: Option<&'a Lookups>,
    pub entries: &'a HashSet<Hash>,
    pub unnamed: Unnamed,
}

impl Follow<'_> {
    /// What goes from the snapshot `c`: the pairs of the hashes the journal
    /// names, as [`forget_in_copy`] says, and the rows whose lookup value it
    /// names, as `unnamed` says. For those the snapshot is walked once, on
    /// from `walk`, until `stop`, asked before each page. Reads only.
    pub(crate) fn going(
        &self,
        c: &Connection,
        walk: &mut Option<Walk>,
        stop: &dyn Fn() -> bool,
    ) -> rusqlite::Result<Going> {
        let mut out = Going::default();
        let Some(lookups) = self.lookups else {
            return Ok(out);
        };
        if self.entries.is_empty() || kept(c)? != Kept::Keyed {
            return Ok(out);
        }
        if !crate::pair_key::wrote(c, lookups)? {
            return Ok(out);
        }
        let mut by_hash = Vec::new();
        let mut keyed = false;
        {
            let mut row = c.prepare_cached("SELECT 1 FROM swarm_pair_keys WHERE k = ?1")?;
            for e in self.entries {
                if row.exists([&e[..]])? {
                    keyed = true;
                } else if row.exists([&lookups.of(e)[..]])? {
                    by_hash.push(*e);
                }
            }
        }
        if self.live.is_some() {
            out.pairs = unused(c, Kept::Keyed, &by_hash, self.live)?;
        }
        if !keyed || self.unnamed == Unnamed::Stays {
            *walk = None;
            return Ok(out);
        }
        let on = match walk {
            Some(on) => on,
            None => walk.insert(Walk {
                marks: Marks::read(c)?,
                step: 0,
                after: None,
            }),
        };
        while on.step < COPY_STEPS.len() {
            if stop() {
                out.left = true;
                return Ok(out);
            }
            match self.page(c, lookups, on)? {
                Some(true) => {}
                Some(false) => {
                    on.step += 1;
                    on.after = None;
                }
                // Unreadable: nothing goes.
                None => {
                    *walk = None;
                    return Ok(out);
                }
            }
        }
        out.rows = (on.marks.unmarked(0))
            .filter(|(_, (k, _))| self.entries.contains(k))
            .map(|(_, row)| *row)
            .collect();
        *walk = None;
        Ok(out)
    }

    /// Marks what the walk's next page names; whether its step may have
    /// more, or `None` when a hold or a list can't be read.
    fn page(
        &self,
        c: &Connection,
        lookups: &Lookups,
        on: &mut Walk,
    ) -> rusqlite::Result<Option<bool>> {
        use rusqlite::types::Value;
        if on.step == LISTS {
            let whole = each_listed(c, |h| on.marks.mark(lookups, h))?;
            return Ok(whole.then_some(false));
        }
        let all = on.step == TORRENTS && self.unnamed == Unnamed::All;
        let sql = if all { STORED[1] } else { COPY_STEPS[on.step] };
        let by_id = all || on.step > TORRENTS;
        let after = on.after.take().unwrap_or(match by_id {
            true => Value::Integer(i64::MIN),
            false => Value::Blob(Vec::new()),
        });
        let mut stmt = c.prepare_cached(sql)?;
        let mut rows = stmt.query(params![after, PAGE as i64])?;
        let mut n = 0;
        while let Some(r) = rows.next()? {
            n += 1;
            on.after = Some(r.get(0)?);
            let first: Vec<u8> = r.get(1)?;
            if on.step < LISTS && first.len() != 20 {
                return Ok(None);
            }
            for h in own(&first, r.get::<_, Option<Vec<u8>>>(2)?.as_deref()) {
                on.marks.mark(lookups, &h);
            }
        }
        Ok(Some(n == PAGE))
    }
}

/// Walks hashes in runs, and leaves out a run it has walked before: the
/// second walk of a sweep, under the write lock, then reads everything
/// but works through only what changed.
///
/// A run is the hashes in a row with the same `bucket`, told by a keyed
/// hash of them all.
#[derive(Default)]
struct Runs {
    walked: HashSet<u64>,
    keys: std::hash::RandomState,
    bucket: u64,
    run: Vec<Hash>,
}

type Each<'a> = dyn FnMut(&Hash) + 'a;

impl Runs {
    fn push(&mut self, bucket: u64, h: Hash, f: &mut Each<'_>) {
        if bucket != self.bucket {
            self.end(f);
            self.bucket = bucket;
        }
        self.run.push(h);
    }

    /// By the first 12 bits: the holds and the lists are in hash order.
    fn push_hash(&mut self, h: Hash, f: &mut Each<'_>) {
        self.push(u64::from(h[0]) << 4 | u64::from(h[1] >> 4), h, f);
    }

    /// Ends the run, at a table's end too.
    fn end(&mut self, f: &mut Each<'_>) {
        if self.walked.insert(self.keys.hash_one(&self.run)) {
            for h in &self.run {
                f(h);
            }
        }
        self.run.clear();
    }
}

/// Every hash `c` holds or lists, but for the runs `runs` has walked.
/// `false` when one of them can't be read: a hold that isn't 20 bytes, or a
/// list that isn't whole hashes.
fn walk_named(c: &Connection, runs: &mut Runs, f: &mut Each<'_>) -> rusqlite::Result<bool> {
    for table in ["cs_hashes", "tombstones", "quarantine"] {
        let mut stmt = c.prepare(&format!("SELECT hash FROM {table} ORDER BY hash"))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let Ok(h) = Hash::try_from(r.get_ref(0)?.as_bytes().unwrap_or_default()) else {
                return Ok(false);
            };
            runs.push_hash(h, f);
        }
        runs.end(f);
    }
    let whole = each_listed(c, |h| runs.push_hash(*h, f))?;
    runs.end(f);
    Ok(whole)
}

/// What [`Store::sweep_pairs`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairSweep {
    /// Every record in use stays, and this many rows went (two a pair).
    Done(usize),
    /// None due.
    NotDue,
    /// Stopped by the caller, after this many rows went: the next one
    /// starts over.
    Stopped(usize),
    /// A hold, a list or the records' key couldn't be read, so nothing more
    /// was dropped.
    Unreadable,
}

/// The stored rows a sweep reads, each table by id, in this order.
const STORED: [&str; 3] = [
    "SELECT id, key, NULL FROM unverified_items WHERE id > ?1 AND network = 0
     ORDER BY id LIMIT ?2",
    "SELECT id, info_hash, substr(info_hash_v2, 1, 20) FROM torrents
     WHERE id > ?1 ORDER BY id LIMIT ?2",
    "SELECT id, hash, substr(hash_v2, 1, 20) FROM import_candidates
     WHERE id > ?1 ORDER BY id LIMIT ?2",
];

impl Store {
    /// Whether [`Store::sweep_pairs`] is due: no sweep has finished here,
    /// or a blocklist was removed since.
    pub fn pair_sweep_due(&self) -> Result<bool> {
        Ok(self.setting_i64(SWEPT_KEY)?.is_none_or(|v| v <= 0))
    }

    /// Drops the pair records nothing in the store uses, when that's due.
    /// It can run beside the store's writer, on a connection of its own.
    ///
    /// The rows there are when it starts are marked by going through every
    /// hash the store stores, holds or lists, since a row can't be read
    /// back without its hash; what stays unmarked goes. So its memory
    /// follows the number of pair rows. The stored rows are read in pages,
    /// with no lock and no lasting read. The rest then goes in chunks, each
    /// a write transaction that first reads, if anything was written since,
    /// what was stored meanwhile and every hold, list and candidate again
    /// (only what changed is worked out anew, [`Runs`]). The last marks the
    /// sweep done, unless a list was removed since the start. Rows added
    /// since the start aren't looked at.
    ///
    /// What was stored meanwhile has an id the shared sequence gave out
    /// since: a torrent and an unverified item take theirs from it, and a
    /// promoted item keeps its own, so the items are read before the
    /// torrents. A candidate's id isn't from it, so those are all read again.
    ///
    /// `stop` is asked before each page and each chunk.
    pub fn sweep_pairs(&mut self, stop: &dyn Fn() -> bool) -> Result<PairSweep> {
        if !self.pair_sweep_due()? {
            return Ok(PairSweep::NotDue);
        }
        let due = self.setting_i64(SWEPT_KEY)?;
        // With no record the first here: the store may have been restored
        // before.
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, unixepoch())
             ON CONFLICT (key) DO NOTHING",
            [RESTORED_KEY],
        )?;
        // Under another key every row would read as unused.
        let check: String = self
            .conn
            .query_row("SELECT pair_check()", [], |r| r.get(0))?;
        let wrote = self.setting_text(crate::pair_key::CHECK_SETTING)?;
        let key = crate::pair_key::resolve(self.config.pair_key.as_ref(), self.path.as_deref());
        let Some(key) = key.filter(|k| k.check() == check && wrote.is_none_or(|w| w == check))
        else {
            return Ok(PairSweep::Unreadable);
        };
        let lookups = key.lookups();
        let mut marks = Marks::read(&self.conn)?;
        let mut runs = Runs::default();
        // The first id given out from here on, less one.
        let before: i64 = self
            .conn
            .query_row("SELECT next - 1 FROM id_seq", [], |r| r.get(0))?;
        if !marks.rows.is_empty() {
            for sql in STORED {
                let mut after = i64::MIN;
                loop {
                    if stop() {
                        return Ok(PairSweep::Stopped(0));
                    }
                    if !stored_page(&self.conn, sql, &mut after, &mut marks, &lookups, &mut runs)? {
                        break;
                    }
                }
                #[cfg(test)]
                if let Some(mut hook) = AFTER_TABLE.take() {
                    hook();
                    AFTER_TABLE.set(Some(hook));
                }
            }
            // Read first without the lock: with every row in use there's
            // nothing left to read again under it.
            if !walk_named(&self.conn, &mut runs, &mut |h| marks.mark(&lookups, h))? {
                return Ok(PairSweep::Unreadable);
            }
        }
        let mut gone = 0;
        let drop_chunk = DROP_CHUNK;
        #[cfg(test)]
        let drop_chunk = CHUNK.get().unwrap_or(drop_chunk);
        let mut from = 0;
        let mut read_at = None;
        let mut at = None;
        loop {
            if stop() {
                if gone > 0 {
                    self.scrub_wal();
                }
                return Ok(PairSweep::Stopped(gone));
            }
            let tx = crate::begin_write(&mut self.conn)?;
            if marks.unmarked(from).next().is_some() {
                // What others wrote since the last read under the lock: this
                // number changes with every commit of theirs.
                let version: i64 = tx.query_row("PRAGMA data_version", [], |r| r.get(0))?;
                if read_at != Some(version) {
                    for (sql, mut after) in STORED.iter().zip([before, before, i64::MIN]) {
                        while stored_page(&tx, sql, &mut after, &mut marks, &lookups, &mut runs)? {}
                    }
                    if !walk_named(&tx, &mut runs, &mut |h| marks.mark(&lookups, h))? {
                        return Ok(PairSweep::Unreadable);
                    }
                    read_at = Some(version);
                }
            }
            let chunk: Vec<(usize, &Row)> = marks.unmarked(from).take(drop_chunk).collect();
            let more = chunk.len() == drop_chunk;
            if let Some((last, _)) = chunk.last() {
                from = last + 1;
                // One time for them all, as in [`forget`].
                let at = *at.get_or_insert(clock(&tx)?);
                let ks = drop_rows(&tx, chunk.iter().map(|(_, row)| *row))?;
                let mut journal = tx.prepare_cached(JOURNAL)?;
                for k in &ks {
                    journal.execute(params![&k[..], at])?;
                }
                gone += ks.len();
            }
            if !more {
                // A list removed since the start may have been what a pair
                // was kept for: then it stays due.
                let now: Option<i64> = tx
                    .query_row(
                        "SELECT value FROM settings WHERE key = ?1",
                        [SWEPT_KEY],
                        |r| r.get(0),
                    )
                    .optional()?;
                if now == due {
                    tx.execute(
                        "INSERT INTO settings (key, value) VALUES (?1, 1)
                         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                        [SWEPT_KEY],
                    )?;
                }
            }
            tx.commit()?;
            if !more {
                break;
            }
            // Longer than a waiting writer's longest wait between two tries,
            // so it gets its turn.
            std::thread::sleep(DROP_PAUSE);
        }
        if gone > 0 {
            self.scrub_wal();
        }
        Ok(PairSweep::Done(gone))
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: run after each table a sweep on this thread reads without the
    /// lock.
    pub(crate) static AFTER_TABLE: std::cell::Cell<Option<Box<dyn FnMut()>>> =
        const { std::cell::Cell::new(None) };
    /// Tests: how many rows a sweep on this thread drops at once.
    pub(crate) static CHUNK: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Marks what one page of `sql` stores, from `after`; whether there may be
/// more.
fn stored_page(
    c: &Connection,
    sql: &str,
    after: &mut i64,
    marks: &mut Marks,
    lookups: &Lookups,
    runs: &mut Runs,
) -> rusqlite::Result<bool> {
    let mut stmt = c.prepare_cached(sql)?;
    let mut rows = stmt.query(params![*after, PAGE as i64])?;
    let mut n = 0;
    while let Some(r) = rows.next()? {
        *after = r.get(0)?;
        n += 1;
        for h in own(
            &r.get::<_, Vec<u8>>(1)?,
            r.get::<_, Option<Vec<u8>>>(2)?.as_deref(),
        ) {
            runs.push(*after as u64 >> 10, h, &mut |h| marks.mark(lookups, h));
        }
    }
    runs.end(&mut |h| marks.mark(lookups, h));
    Ok(n == PAGE)
}
