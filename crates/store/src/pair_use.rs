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
//! transaction. [`Store::sweep_pairs`] goes over a whole store, for the
//! records earlier versions left. Both keep a pair whenever something that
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
const JOURNAL: &str = "INSERT INTO snapshot_deletions (hash, at) VALUES (?1, unixepoch())
     ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at)";

/// Drops the pairs of `hashes` that `c` doesn't use any more, in `c`'s
/// transaction, once what they were stored or held under is gone, and
/// journals each. Returns how many.
pub(crate) fn forget(c: &Connection, hashes: &[Hash]) -> Result<usize> {
    if hashes.is_empty() {
        return Ok(0);
    }
    let gone = unused(c, Kept::Keyed, hashes, None)?;
    let mut journal = c.prepare_cached(&JOURNAL.replace("?1", "pair_k(?1)"))?;
    for (a, b) in &gone {
        for h in [a, b] {
            journal.execute([&h[..]])?;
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

/// The keyed rows of a snapshot, by lookup value, that the live store's
/// journal `entries` names and the snapshot doesn't use. Reads only.
///
/// An entry that's a hash names its row through the snapshot's key. One
/// that's a lookup value can't be read back, so what the snapshot holds,
/// lists and stores is looked up instead. The stored torrents read for
/// that are the hybrids, not the whole table: a torrent the live store has
/// deleted is journalled by its hashes, and gone from the snapshot by now.
/// So a pair whose torrent this snapshot stores without its v2 hash, and
/// that the live store never had, isn't seen as in use.
fn journalled_unused(
    c: &Connection,
    entries: &HashSet<Hash>,
) -> rusqlite::Result<(Vec<Hash>, Marks)> {
    let mut by_hash = Vec::new();
    let mut rows = Vec::new();
    {
        let mut row = c.prepare_cached("SELECT 1 FROM swarm_pair_keys WHERE k = ?1")?;
        let mut keyed = c.prepare_cached("SELECT 1 FROM swarm_pair_keys WHERE k = pair_k(?1)")?;
        for e in entries {
            if row.exists([&e[..]])? {
                rows.push(*e);
            } else if keyed.exists([&e[..]])? {
                by_hash.push(*e);
            }
        }
    }
    let mut marks = Marks::new(rows, false);
    if !marks.rows.is_empty() {
        let mut opener = Opener::new(c, None)?;
        if !walk_named(c, &mut Runs::default(), &mut |h| marks.mark(&mut opener, h))? {
            return Ok((by_hash, Marks::default()));
        }
        for sql in [
            "SELECT info_hash, substr(info_hash_v2, 1, 20) FROM torrents
             WHERE info_hash_v2 IS NOT NULL",
            "SELECT key, NULL FROM unverified_items WHERE network = 0",
            "SELECT hash, substr(hash_v2, 1, 20) FROM import_candidates",
        ] {
            let mut stmt = c.prepare(sql)?;
            let mut found = stmt.query([])?;
            while let Some(r) = found.next()? {
                for h in own(
                    &r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, Option<Vec<u8>>>(1)?.as_deref(),
                ) {
                    marks.mark(&mut opener, &h)?;
                }
            }
        }
    }
    Ok((by_hash, marks))
}

/// Whether [`forget_journalled`] would drop anything from `c`.
pub(crate) fn any_journalled(
    c: &Connection,
    live: Option<&Connection>,
    entries: &HashSet<Hash>,
) -> rusqlite::Result<bool> {
    if kept(c)? != Kept::Keyed {
        return Ok(false);
    }
    let (by_hash, marks) = journalled_unused(c, entries)?;
    Ok(marks.unmarked().next().is_some()
        || live.is_some() && !unused(c, Kept::Keyed, &by_hash, live)?.is_empty())
}

/// Drops from the snapshot `c`, in its transaction, the keyed rows the
/// live store's journal `entries` names and the snapshot doesn't use;
/// those named by hash as [`forget_in_copy`] does.
pub(crate) fn forget_journalled(
    c: &Connection,
    live: Option<&Connection>,
    entries: &HashSet<Hash>,
) -> rusqlite::Result<()> {
    if kept(c)? != Kept::Keyed {
        return Ok(());
    }
    let (by_hash, marks) = journalled_unused(c, entries)?;
    forget_in_copy(c, live, &by_hash)?;
    let mut delete = c.prepare_cached("DELETE FROM swarm_pair_keys WHERE k = ?1")?;
    for k in marks.unmarked() {
        delete.execute([&k[..]])?;
    }
    Ok(())
}

/// Keyed rows by lookup value, in order, and which of them were found in
/// use: what a walk over the hashes a store uses marks.
#[derive(Default)]
struct Marks {
    rows: Vec<Hash>,
    used: Vec<bool>,
    /// Whose partners' rows are marked: a row can be in use through one
    /// partner and have another.
    walked: Vec<bool>,
    /// Whether `rows` are all the store's.
    whole: bool,
}

/// Reads lookup values and partners on one connection.
struct Opener<'a> {
    /// The key itself where it's at hand, else the connection's functions.
    lookups: Option<&'a Lookups>,
    key: rusqlite::CachedStatement<'a>,
    partners: rusqlite::CachedStatement<'a>,
}

impl<'a> Opener<'a> {
    fn new(c: &'a Connection, lookups: Option<&'a Lookups>) -> rusqlite::Result<Opener<'a>> {
        Ok(Opener {
            lookups,
            key: c.prepare_cached("SELECT pair_k(?1)")?,
            partners: c.prepare_cached(
                "SELECT pair_k(pair_open(?1, sealed)) FROM swarm_pair_keys WHERE k = ?2",
            )?,
        })
    }
}

impl Marks {
    fn new(mut rows: Vec<Hash>, whole: bool) -> Marks {
        rows.sort_unstable();
        rows.dedup();
        let used = vec![false; rows.len()];
        Marks {
            walked: used.clone(),
            rows,
            used,
            whole,
        }
    }

    /// Marks the row of `h` and, with it, its partners' rows, which can be
    /// among `rows` without its own unless those are all there are.
    fn mark(&mut self, c: &mut Opener<'_>, h: &Hash) -> rusqlite::Result<()> {
        let k = match c.lookups {
            Some(l) => l.of(h),
            None => c.key.query_row([&h[..]], |r| r.get(0))?,
        };
        if let Some(at) = self.at(&k) {
            self.used[at] = true;
            if std::mem::replace(&mut self.walked[at], true) {
                return Ok(());
            }
        } else if self.whole {
            return Ok(());
        }
        let partners: Vec<Vec<u8>> = c
            .partners
            .query_map(params![&h[..], &k[..]], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for p in partners {
            if let Some(at) = self.at(&p) {
                self.used[at] = true;
            }
        }
        Ok(())
    }

    fn at(&self, k: &[u8]) -> Option<usize> {
        self.rows.binary_search_by(|r| r[..].cmp(k)).ok()
    }

    fn unmarked(&self) -> impl Iterator<Item = &Hash> {
        (self.rows.iter().zip(&self.used)).filter_map(|(k, used)| (!used).then_some(k))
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

type Each<'a> = dyn FnMut(&Hash) -> rusqlite::Result<()> + 'a;

impl Runs {
    fn push(&mut self, bucket: u64, h: Hash, f: &mut Each<'_>) -> rusqlite::Result<()> {
        if bucket != self.bucket {
            self.end(f)?;
            self.bucket = bucket;
        }
        self.run.push(h);
        Ok(())
    }

    /// By the first 12 bits: the holds and the lists are in hash order.
    fn push_hash(&mut self, h: Hash, f: &mut Each<'_>) -> rusqlite::Result<()> {
        self.push(u64::from(h[0]) << 4 | u64::from(h[1] >> 4), h, f)
    }

    /// Ends the run, at a table's end too.
    fn end(&mut self, f: &mut Each<'_>) -> rusqlite::Result<()> {
        if self.walked.insert(self.keys.hash_one(&self.run)) {
            for h in &self.run {
                f(h)?;
            }
        }
        self.run.clear();
        Ok(())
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
            runs.push_hash(h, f)?;
        }
        runs.end(f)?;
    }
    let mut failed = None;
    let whole = each_listed(c, |h| {
        if failed.is_none() {
            failed = runs.push_hash(*h, f).err();
        }
    })?;
    if let Some(e) = failed {
        return Err(e);
    }
    runs.end(f)?;
    Ok(whole)
}

/// What [`Store::sweep_pairs`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairSweep {
    /// Every record in use stays, and this many rows went (two a pair).
    Done(usize),
    /// None due.
    NotDue,
    /// Stopped by the caller, with nothing dropped: the next one starts
    /// over.
    Stopped,
    /// A hold, a list or the records' key couldn't be read, so nothing was
    /// dropped.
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
    /// with no lock and no lasting read. Then one write transaction reads
    /// what was stored meanwhile and goes through every hold, list and
    /// candidate again (only what changed is worked out anew, [`Runs`]),
    /// drops the rest and marks the sweep done, unless a list was removed
    /// since the start. Rows added since the start aren't looked at.
    ///
    /// What was stored meanwhile has an id the shared sequence gave out
    /// since: a torrent and an unverified item take theirs from it, and a
    /// promoted item keeps its own, so the items are read before the
    /// torrents. A candidate's id isn't from it, so those are all read again.
    ///
    /// `stop` is asked before each page.
    pub fn sweep_pairs(&mut self, stop: &dyn Fn() -> bool) -> Result<PairSweep> {
        if !self.pair_sweep_due()? {
            return Ok(PairSweep::NotDue);
        }
        let due = self.setting_i64(SWEPT_KEY)?;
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
        let rows: Vec<Hash> = self
            .conn
            .prepare("SELECT DISTINCT k FROM swarm_pair_keys")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut marks = Marks::new(rows, true);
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
                        return Ok(PairSweep::Stopped);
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
            let mut opener = Opener::new(&self.conn, Some(&lookups))?;
            if !walk_named(&self.conn, &mut runs, &mut |h| marks.mark(&mut opener, h))? {
                return Ok(PairSweep::Unreadable);
            }
        }
        if stop() {
            return Ok(PairSweep::Stopped);
        }
        let tx = crate::begin_write(&mut self.conn)?;
        let mut gone = 0;
        if marks.unmarked().next().is_some() {
            for (sql, mut after) in STORED.iter().zip([before, before, i64::MIN]) {
                while stored_page(&tx, sql, &mut after, &mut marks, &lookups, &mut runs)? {}
            }
            let mut opener = Opener::new(&tx, Some(&lookups))?;
            if !walk_named(&tx, &mut runs, &mut |h| marks.mark(&mut opener, h))? {
                return Ok(PairSweep::Unreadable);
            }
            let mut delete = tx.prepare_cached("DELETE FROM swarm_pair_keys WHERE k = ?1")?;
            let mut journal = tx.prepare_cached(JOURNAL)?;
            for k in marks.unmarked() {
                let n = delete.execute([&k[..]])?;
                if n > 0 {
                    journal.execute([&k[..]])?;
                    gone += n;
                }
            }
        }
        // A list removed since the start may have been what a pair was kept
        // for: then it stays due.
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
        tx.commit()?;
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
    let mut opener = Opener::new(c, Some(lookups))?;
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
            runs.push(*after as u64 >> 10, h, &mut |h| marks.mark(&mut opener, h))?;
        }
    }
    runs.end(&mut |h| marks.mark(&mut opener, h))?;
    Ok(n == PAGE)
}
