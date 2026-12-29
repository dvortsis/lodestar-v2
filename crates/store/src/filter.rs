//! Content-filtering state (architecture §20.7): CS-1 hashes and CS-8
//! signatures, core switches, tombstones, quarantine and filter hits.
//!
//! The store keeps plain values: rule ids as text, actions and origins as
//! small integers. Their meaning belongs to the filter engine.

use std::collections::{HashMap, HashSet};

use lodestar_metainfo::InfoHash;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::hold_sig::Payload;
use crate::{Error, Result, Store};

/// How a filtered torrent is held back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Held {
    /// Dropped; the tombstone stops it being fetched again.
    Tombstone,
    /// Quarantined until it's released, confirmed or expires.
    Quarantine,
}

/// Everything filtering loads at start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterState {
    /// `(hash, origin)`.
    pub cs_hashes: Vec<([u8; 20], u8)>,
    pub cs_sigs: Vec<u64>,
    /// `(rule, enabled)` for rules whose switch was ever set.
    pub switches: Vec<(String, bool)>,
    /// Tombstoned and quarantined hashes.
    pub held: Vec<([u8; 20], Held)>,
    /// [`CORE_EPOCH_KEY`] as read with the rest: an engine loaded from
    /// this state has caught up with every core change up to it.
    pub core_epoch: i64,
}

/// A torrent a filter rule acted on, written with the batch it came in.
#[derive(Debug, Clone, Copy)]
pub struct Filtered<'a> {
    /// Every swarm hash of the torrent.
    pub hashes: &'a [[u8; 20]],
    pub rule: &'a str,
    /// The engine's action code, for `filter_hits`, plus [`SHADOW`] for
    /// what a rule in shadow mode would have done, and [`LISTED`].
    pub action: u8,
    pub held: Option<Held>,
    /// The sealed name, for quarantine.
    pub sealed: Option<&'a [u8]>,
    /// Evidence codes (no names).
    pub evidence: &'a [u8],
    pub at: i64,
    /// Quarantine expiry.
    pub expires_at: i64,
    /// Held only because your correction or classification rule made it
    /// adult: when its quarantine expires, it becomes a tombstone (hash
    /// and rule, no name) instead of being released (§20.9).
    pub adult_hold: bool,
}

/// A stored torrent filtering judged again (§20.9), for
/// [`Store::set_enrichments_at`]: the decision as ingest records it, and
/// the `torrents.flags` marks of one it keeps.
#[derive(Debug, Clone, Copy)]
pub struct Refiled<'a> {
    pub id: i64,
    pub filtered: Filtered<'a>,
    pub flags: i64,
}

/// One filter decision (`filter_hits`): no names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterHit {
    pub hash: [u8; 20],
    pub rule: String,
    pub action: u8,
    pub at: i64,
    pub evidence: Vec<u8>,
}

/// Marks a filter hit as shadow mode: logged, not applied (§20.3).
pub const SHADOW: u8 = 0x80;

/// On [`Filtered::action`]: the decision read a source's listing (a claim
/// or an import's record), not the torrent's own metadata. Kept beside the
/// hold as its `listed` column, never in `filter_hits`. A decision by the
/// hash alone reads neither, so its hold is marked only for the name
/// sealed with it.
pub const LISTED: u8 = 0x40;

/// Hashes per query of [`Store::latest_hits`]: under SQLite's variable
/// limit.
pub const LATEST_HITS_CHUNK: usize = 500;

/// How long a WAL scrub's TRUNCATE checkpoint may wait for readers and
/// writers on other connections (see [`Store::scrub_wal`]).
const SCRUB_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// The locked floor's rule ids (the filter's `CoreRule::floor`; a filter
/// test keeps them equal). An adult hold's purge never replaces their
/// tombstones.
pub const FLOOR_RULES: [&str; 3] = ["CS-1a", "CS-1b", "CS-8a"];

/// Rules whose quarantine never expires (the filter's CS-0a; a filter
/// test keeps it equal): the core couldn't judge the torrent, so only a
/// release lifts the hold, never the passing of time. Its sealed name
/// goes at its expiry ([`Store::purge_filter`]): the hold keeps its hash,
/// rule and payload signature.
pub const KEPT_RULES: [&str; 1] = ["CS-0a"];

/// A quarantine row under one of [`KEPT_RULES`], with or without a
/// suffix (`+adult`), over `col`: left out of every expiry.
pub(crate) fn kept_hold_sql(col: &str) -> String {
    let [a] = KEPT_RULES;
    format!(
        "({col} = '{a}' OR substr({col}, 1, {n}) = '{a}+')",
        n = a.len() + 1
    )
}

/// The quarantine rows whose expiry has passed, `?1` the time, that an
/// expiry deletes: each hash and rule.
pub(crate) fn expiring_sql() -> String {
    format!(
        "SELECT hash, rule FROM quarantine WHERE expires_at <= ?1 AND NOT {}",
        kept_hold_sql("rule")
    )
}

/// Clears the sealed name of every kept hold ([`KEPT_RULES`]) whose
/// expiry has passed, `?1` the time: the hold and its payload signature
/// stay. Shared by the live purge and the snapshots'.
pub(crate) fn expire_kept_names_sql() -> String {
    format!(
        "UPDATE quarantine SET sealed = NULL
         WHERE expires_at <= ?1 AND sealed IS NOT NULL AND {}",
        kept_hold_sql("rule")
    )
}

/// The core version the stored torrents were judged by (the filter's
/// `CORE_VERSION`), with [`CORE_SEEN_KEY`]: every torrent up to that id
/// was judged by this version or a newer one. A store without it was
/// judged by version 1.
pub const CORE_JUDGED_KEY: &str = "filter.core.judged";
/// The highest torrent id a build that keeps the marker has seen judged.
/// A torrent above it was stored by a build that doesn't (an older one),
/// so its judgment isn't known: it's judged again.
pub const CORE_SEEN_KEY: &str = "filter.core.seen";
/// A core re-judge under way: the version it judges by...
pub const CORE_PASS_KEY: &str = "filter.core.pass";
/// ...the last torrent id it finished, so a restart resumes there...
pub const CORE_AFTER_KEY: &str = "filter.core.after";
/// ...its phase and where it started (the second phase starts there)...
pub const CORE_PHASE_KEY: &str = "filter.core.phase";
pub const CORE_START_KEY: &str = "filter.core.start";
/// ...and its totals so far ([`CorePass`]).
pub const CORE_FOUND_KEY: &str = "filter.core.found";
pub const CORE_HELD_KEY: &str = "filter.core.held";
pub const CORE_UNREADABLE_KEY: &str = "filter.core.unreadable";
/// Moves each time a change to the core puts the pass due again
/// ([`Store::core_rejudge_from_start`]): a batch judged before the move
/// never records its place over the restart.
pub const CORE_EPOCH_KEY: &str = "filter.core.epoch";
/// Set by a change that makes the core hold more (a core rule switched
/// on, an override list entry taken out) until the core re-judge it puts
/// due has gone over every stored torrent in its second phase and the
/// claims on every one are judged again: meanwhile the store serves only
/// the torrents up to the lower of [`CORE_GATE_AFTER_KEY`] and
/// [`CORE_GATE_CLAIMS_KEY`] ([`CoreGate`]). Its value is when it was set.
pub const CORE_GATE_KEY: &str = "filter.core.gate";
/// While [`CORE_GATE_KEY`] is set: the highest torrent id the core
/// re-judge has judged in a second phase that started at the first stored
/// torrent, or [`GATE_DONE`] once it has judged every one. The change that
/// sets the gate sets it to 0; another filter change that starts the
/// re-judge again keeps it.
pub const CORE_GATE_AFTER_KEY: &str = "filter.core.gate.after";
/// While [`CORE_GATE_KEY`] is set: the torrent id up to which the claims
/// other sources made on stored torrents have been judged under the gate,
/// or [`GATE_DONE`] once all have ([`Store::set_core_gate_claims`]). Set
/// to 0 and kept as [`CORE_GATE_AFTER_KEY`] is; missing or unreadable, it
/// counts as 0, so nothing is served.
pub const CORE_GATE_CLAIMS_KEY: &str = "filter.core.gate.claims";
/// A gate's place past every torrent: that side is done.
pub const GATE_DONE: i64 = i64::MAX;
/// While [`CORE_GATE_KEY`] is set: how many times in a row judging the
/// claims failed, and when the first of them did.
pub const CORE_GATE_CLAIMS_FAILED_KEY: &str = "filter.core.gate.claims.failed";
pub const CORE_GATE_CLAIMS_FAILED_SINCE_KEY: &str = "filter.core.gate.claims.failed_since";
/// While [`CORE_GATE_KEY`] is set: how many times in a row putting aside
/// what wouldn't read in a batch the breaker stopped failed
/// ([`Store::put_aside_under_gate`]), and when the first of them did.
pub const CORE_GATE_FAILED_KEY: &str = "filter.core.gate.failed";
pub const CORE_GATE_FAILED_SINCE_KEY: &str = "filter.core.gate.failed_since";
/// Failures in a row ([`CORE_GATE_FAILED_KEY`],
/// [`CORE_GATE_CLAIMS_FAILED_KEY`]) from which status says the core
/// re-judge is stuck ([`CoreGate::stalled`]).
pub const CORE_GATE_STALL_AFTER: i64 = 3;

/// The highest torrent id the store serves while [`CORE_GATE_KEY`] is set,
/// in SQL: the lower of the gate's two places ([`CORE_GATE_AFTER_KEY`],
/// [`CORE_GATE_CLAIMS_KEY`]). The one place they're read together.
macro_rules! core_gate_through_sql {
    () => {
        "min(coalesce((SELECT CAST(value AS INTEGER) FROM settings \
                       WHERE key = 'filter.core.gate.after'), 0), \
             coalesce((SELECT CAST(value AS INTEGER) FROM settings \
                       WHERE key = 'filter.core.gate.claims'), 0))"
    };
}

pub(crate) use core_gate_through_sql;

/// The condition, in SQL, under which the store serves a row of
/// `torrents` aliased `t` as far as [`CORE_GATE_KEY`] goes: the gate
/// isn't set, or the row's id is at most the lower of its two places.
/// [`Store::serves`] and every reader that serves stored torrents in SQL
/// read the gate with it ([`CORE_GATE_SQL`]).
macro_rules! core_gate_sql {
    () => {
        concat!(
            "(NOT EXISTS (SELECT 1 FROM settings WHERE key = 'filter.core.gate') \
              OR t.id <= ",
            $crate::filter::core_gate_through_sql!(),
            ")"
        )
    };
}
pub(crate) use core_gate_sql;

/// [`core_gate_sql`]'s condition, for a row of `torrents` aliased `t`.
pub const CORE_GATE_SQL: &str = core_gate_sql!();

/// Where a core re-judge stands while [`CORE_GATE_KEY`] is set, for
/// status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreGate {
    /// 1: the torrents it judges first; 2: every other.
    pub phase: i64,
    /// The store serves the torrents up to this id: the lower of the
    /// gate's two places ([`CORE_GATE_AFTER_KEY`],
    /// [`CORE_GATE_CLAIMS_KEY`]).
    pub after: i64,
    /// The highest stored torrent id.
    pub max_id: i64,
    /// When the gate was set, in Unix seconds.
    pub since: i64,
    /// Once putting aside what wouldn't read, or judging the claims, has
    /// failed [`CORE_GATE_STALL_AFTER`] times in a row: when the first of
    /// them failed, and how many have.
    pub stalled: Option<(i64, i64)>,
}

/// How big a stored file list [`Store::files_bounded`] reads.
#[derive(Debug, Clone, Copy)]
pub struct FilesBound {
    /// Files, and directories.
    pub files: usize,
    /// Bytes of every path, summed, as decoding would copy them.
    pub path_bytes: u64,
    /// Path segments, summed.
    pub segments: u64,
    /// Bytes the list may decompress to.
    pub raw_bytes: usize,
}

/// A core re-judge's place and totals: counts only, no names or hashes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CorePass {
    /// 1: the torrents it judges first; 2: every other.
    pub phase: i64,
    /// The id it started after, where its second phase starts too.
    pub start: i64,
    /// The last torrent id it finished in this phase.
    pub after: i64,
    /// Torrents judged again, in either phase.
    pub found: i64,
    /// Of those, held back (dropped or quarantined)...
    pub held: i64,
    /// ...and of those, held because they couldn't be judged at all.
    pub unreadable: i64,
    /// The [`CORE_EPOCH_KEY`] it was read under: its place is recorded,
    /// and it finishes, only while that's unchanged.
    pub epoch: i64,
}

impl CorePass {
    /// A new pass after torrent id `start`, in its first phase.
    pub fn starting(start: i64) -> CorePass {
        CorePass {
            phase: 1,
            start,
            after: start,
            ..CorePass::default()
        }
    }
}

const CORE_PASS_KEYS: [&str; 7] = [
    CORE_PASS_KEY,
    CORE_PHASE_KEY,
    CORE_START_KEY,
    CORE_AFTER_KEY,
    CORE_FOUND_KEY,
    CORE_HELD_KEY,
    CORE_UNREADABLE_KEY,
];

fn put_setting(tx: &Transaction<'_>, key: &str, value: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// Puts the core re-judge due again from the first stored torrent, in
/// `c`'s transaction: the filter changed in a way that can change what it
/// makes of a stored torrent (a core rule switched on, a payload
/// signature added, an override, exception or Always allow added or
/// removed, your rules or the packs changed), so each is judged again and
/// gets what today's filter gives it (§20.3). A burst of changes only
/// moves where the pass starts: one walk follows the last. A pass under way starts its
/// first phase again and keeps its totals; otherwise a pass starts at the
/// core version the store records as judged, so a newer build's pass
/// replaces it. [`CORE_EPOCH_KEY`] moves, so a batch judged before this
/// never records its place over it. Torrents stay shown under their
/// earlier judgment until the pass reaches them.
pub(crate) fn core_due_from_start(c: &Connection) -> rusqlite::Result<()> {
    let get = |key: &str| -> rusqlite::Result<Option<i64>> {
        c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()
    };
    let put = |key: &str, value: i64| -> rusqlite::Result<()> {
        c.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    };
    put(CORE_EPOCH_KEY, get(CORE_EPOCH_KEY)?.unwrap_or(0) + 1)?;
    if get(CORE_PASS_KEY)?.is_none() {
        put(CORE_PASS_KEY, get(CORE_JUDGED_KEY)?.unwrap_or(1))?;
        for key in [CORE_FOUND_KEY, CORE_HELD_KEY, CORE_UNREADABLE_KEY] {
            put(key, 0)?;
        }
    }
    put(CORE_PHASE_KEY, 1)?;
    put(CORE_START_KEY, 0)?;
    put(CORE_AFTER_KEY, 0)?;
    // The re-judge judges every torrent: no library scan stands for it.
    crate::pack_scan::uncover(c)
}

/// Sets [`CORE_GATE_KEY`] in `c`'s transaction, with the core re-judge
/// put due ([`core_due_from_start`]) and nothing served past id 0 until
/// it and the claims on it are judged.
pub(crate) fn gate_core(c: &Connection) -> rusqlite::Result<()> {
    core_due_from_start(c)?;
    // Its value is when it was set, kept through later changes.
    c.execute(
        "INSERT INTO settings (key, value)
         VALUES (?1, CAST(strftime('%s', 'now') AS INTEGER))
         ON CONFLICT (key) DO NOTHING",
        [CORE_GATE_KEY],
    )?;
    for key in [CORE_GATE_AFTER_KEY, CORE_GATE_CLAIMS_KEY] {
        c.execute(
            "INSERT INTO settings (key, value) VALUES (?1, 0)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [key],
        )?;
    }
    Ok(())
}

/// A gate place as stored, or 0.
fn gate_place(c: &Connection, key: &str) -> rusqlite::Result<i64> {
    Ok(c.query_row(
        "SELECT CAST(value AS INTEGER) FROM settings WHERE key = ?1",
        [key],
        |r| r.get::<_, Option<i64>>(0),
    )
    .optional()?
    .flatten()
    .unwrap_or(0))
}

fn gated(c: &Connection) -> rusqlite::Result<bool> {
    Ok(c.query_row(
        "SELECT 1 FROM settings WHERE key = ?1",
        [CORE_GATE_KEY],
        |_| Ok(()),
    )
    .optional()?
    .is_some())
}

/// Moves the gate's place `key` ([`CORE_GATE_AFTER_KEY`] or
/// [`CORE_GATE_CLAIMS_KEY`]) up to `through`, in `c`'s transaction, while
/// the gate is set. It lifts once both places are [`GATE_DONE`], and never
/// before: the only place that lifts it.
fn move_gate(c: &Connection, key: &str, through: i64) -> rusqlite::Result<()> {
    if !gated(c)? {
        return Ok(());
    }
    let place = gate_place(c, key)?.max(through);
    c.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, place],
    )?;
    if gate_place(c, CORE_GATE_AFTER_KEY)? == GATE_DONE
        && gate_place(c, CORE_GATE_CLAIMS_KEY)? == GATE_DONE
    {
        lift_gate(c)?;
    }
    Ok(())
}

/// Whether a snapshot `copy` taking `live`'s core switches, override
/// list and payload signatures is gated ([`gate_core`]): `live` is, its
/// core switches, override list entries or payload signatures differ
/// from `copy`'s, either has no such table, or `copy` was taken with a
/// core re-judge under way.
pub(crate) fn gate_differs(copy: &Connection, live: &Connection) -> rusqlite::Result<bool> {
    let gated = live
        .query_row(
            "SELECT 1 FROM settings WHERE key = ?1",
            [CORE_GATE_KEY],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    let rows = |c: &Connection, sql: &str| -> rusqlite::Result<Vec<Vec<crate::snapshots::Raw>>> {
        let mut stmt = c.prepare(sql)?;
        let n = stmt.column_count();
        let rows = stmt.query_map([], |r| (0..n).map(|i| Ok(r.get_ref(i)?.into())).collect())?;
        rows.collect()
    };
    let has = |c: &Connection, table: &str| -> rusqlite::Result<bool> {
        c.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
    };
    for (table, sql) in [
        (
            "core_membership",
            "SELECT rule, enabled FROM core_membership ORDER BY rule",
        ),
        (
            "override_list",
            "SELECT id, kind, value, strength, scope, expires_at, shadow_until
             FROM override_list ORDER BY id",
        ),
        ("cs_sigs", "SELECT sig FROM cs_sigs ORDER BY sig"),
    ] {
        // A copy from a build that had no such table has none of them.
        if !has(copy, table)? || !has(live, table)? || rows(copy, sql)? != rows(live, sql)? {
            return Ok(true);
        }
    }
    // A copy whose core re-judge was under way when it was taken, in a
    // build that kept no gate: its torrents weren't all judged.
    let passing = copy
        .query_row(
            "SELECT 1 FROM settings WHERE key = ?1",
            [CORE_PASS_KEY],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    Ok(gated || passing)
}

/// Counts a failure in a row under `failed`, and when the first was under
/// `since`, while the gate is set.
fn count_gate_failure(c: &Connection, failed: &str, since: &str) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO settings (key, value)
         SELECT ?1, CAST(strftime('%s', 'now') AS INTEGER)
         WHERE EXISTS (SELECT 1 FROM settings WHERE key = ?2)
         ON CONFLICT (key) DO NOTHING",
        params![since, CORE_GATE_KEY],
    )?;
    c.execute(
        "INSERT INTO settings (key, value)
         SELECT ?1, 1 WHERE EXISTS (SELECT 1 FROM settings WHERE key = ?2)
         ON CONFLICT (key) DO UPDATE SET value = value + 1",
        params![failed, CORE_GATE_KEY],
    )?;
    Ok(())
}

/// Lifts [`CORE_GATE_KEY`] in `c`'s transaction ([`move_gate`]).
fn lift_gate(c: &Connection) -> rusqlite::Result<()> {
    for key in [
        CORE_GATE_KEY,
        CORE_GATE_AFTER_KEY,
        CORE_GATE_CLAIMS_KEY,
        CORE_GATE_FAILED_KEY,
        CORE_GATE_FAILED_SINCE_KEY,
        CORE_GATE_CLAIMS_FAILED_KEY,
        CORE_GATE_CLAIMS_FAILED_SINCE_KEY,
    ] {
        c.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    }
    Ok(())
}

fn max_id(tx: &Transaction<'_>) -> Result<i64> {
    Ok(
        tx.query_row("SELECT coalesce(max(id), 0) FROM torrents", [], |r| {
            r.get(0)
        })?,
    )
}

fn add_cs(c: &Connection, hashes: &[[u8; 20]], origin: u8, at: i64) -> Result<()> {
    let mut stmt = c.prepare_cached(
        "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (hash) DO UPDATE SET
             imported = imported OR cs_hashes.origin = 2 OR excluded.origin = 2,
             origin = CASE cs_hashes.origin WHEN 2 THEN excluded.origin
                      ELSE cs_hashes.origin END",
    )?;
    for h in hashes {
        stmt.execute(params![&h[..], origin, at])?;
    }
    Ok(())
}

impl Store {
    /// Where a core re-judge to `version` stands: its place and totals (a
    /// new pass's are zero), or `None` when every stored torrent was judged
    /// by `version` or a newer core. A store judged by an older one is
    /// judged again from the start; one judged by `version` only above
    /// [`CORE_SEEN_KEY`] (stored since by an older build). A store judged
    /// by a newer core has its marker lowered to `version` first (a
    /// downgrade), so a later upgrade judges again what this one stores.
    pub fn core_rejudge_due(&mut self, version: i64) -> Result<Option<CorePass>> {
        let tx = crate::begin_write(&mut self.conn)?;
        let get = |key: &str| -> Result<Option<i64>> {
            Ok(tx
                .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                    r.get(0)
                })
                .optional()?)
        };
        let judged = get(CORE_JUDGED_KEY)?.unwrap_or(1);
        if judged > version {
            put_setting(&tx, CORE_JUDGED_KEY, version)?;
        }
        let epoch = get(CORE_EPOCH_KEY)?.unwrap_or(0);
        // Under the gate, every torrent, unless a pass has been over every
        // one and the gate waits only for the claims.
        let gated = gated(&tx)? && gate_place(&tx, CORE_GATE_AFTER_KEY)? != GATE_DONE;
        let pass = get(CORE_PASS_KEY)?;
        let due = if pass == Some(version) {
            // A pass under way: on from its place.
            Some(CorePass {
                phase: get(CORE_PHASE_KEY)?.unwrap_or(1),
                start: get(CORE_START_KEY)?.unwrap_or(0),
                after: get(CORE_AFTER_KEY)?.unwrap_or(0),
                found: get(CORE_FOUND_KEY)?.unwrap_or(0),
                held: get(CORE_HELD_KEY)?.unwrap_or(0),
                unreadable: get(CORE_UNREADABLE_KEY)?.unwrap_or(0),
                epoch,
            })
        } else if judged < version || gated {
            // Under the core gate, from the first stored torrent: it needs
            // a pass over every one.
            Some(CorePass::starting(0))
        } else {
            let seen = get(CORE_SEEN_KEY)?.unwrap_or(0);
            let due = (max_id(&tx)? > seen).then_some(CorePass::starting(seen));
            if due.is_none() && pass.is_some_and(|p| p < version) {
                // A pass recorded for an older core, with the store judged
                // by this one, no gate and nothing stored past the mark: a
                // filter change records the core the store was judged by
                // (`core_due_from_start`), so this one was recorded before
                // the marker reached this core and nothing finished it. It
                // judges nothing this core needs, and kept, it would stop
                // the mark from moving (`advance_core_seen`), so it goes. A
                // newer core's pass (a downgrade) is kept, as before.
                for key in CORE_PASS_KEYS {
                    tx.execute("DELETE FROM settings WHERE key = ?1", [key])?;
                }
            }
            due
        };
        tx.commit()?;
        Ok(due.map(|p| CorePass { epoch, ..p }))
    }

    /// While [`CORE_GATE_KEY`] is set, puts stored torrents `ids` aside
    /// to be judged at once ([`crate::flags::LIST_PENDING`]): the core
    /// re-judge's breaker stopped the batch they're in, and they wouldn't
    /// read, so the gate moving past them never serves them unjudged.
    /// Returns how many it put aside: none when the gate isn't set.
    ///
    /// A failure is counted ([`CORE_GATE_FAILED_KEY`]), and the count
    /// goes once one succeeds: the batch is tried again from the same
    /// place, and the gate stays set meanwhile.
    pub fn put_aside_under_gate(&mut self, ids: &[i64]) -> Result<usize> {
        match self.put_aside_gated(ids) {
            Ok(n) => {
                for key in [CORE_GATE_FAILED_KEY, CORE_GATE_FAILED_SINCE_KEY] {
                    self.conn
                        .execute("DELETE FROM settings WHERE key = ?1", [key])?;
                }
                Ok(n)
            }
            Err(e) => {
                // Counted where it can be: the error is what's returned.
                let _ = count_gate_failure(
                    &self.conn,
                    CORE_GATE_FAILED_KEY,
                    CORE_GATE_FAILED_SINCE_KEY,
                );
                Err(e)
            }
        }
    }

    fn put_aside_gated(&mut self, ids: &[i64]) -> Result<usize> {
        let tx = crate::begin_write(&mut self.conn)?;
        let gated = tx
            .query_row(
                "SELECT 1 FROM settings WHERE key = ?1",
                [CORE_GATE_KEY],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let n = if gated {
            crate::list_pending::hide_ids(&tx, ids)?
        } else {
            0
        };
        tx.commit()?;
        Ok(n)
    }

    /// Where the core re-judge stands while [`CORE_GATE_KEY`] is set, or
    /// `None` when it isn't.
    pub fn core_gate_progress(&self) -> Result<Option<CoreGate>> {
        let get = |key: &str| -> Result<Option<i64>> {
            Ok(self
                .conn
                .prepare_cached("SELECT CAST(value AS INTEGER) FROM settings WHERE key = ?1")?
                .query_row([key], |r| r.get(0))
                .optional()?)
        };
        let Some(since) = get(CORE_GATE_KEY)? else {
            return Ok(None);
        };
        let max_id = self
            .conn
            .prepare_cached("SELECT coalesce(max(id), 0) FROM torrents")?
            .query_row([], |r| r.get(0))?;
        let after = self
            .conn
            .prepare_cached(concat!("SELECT ", core_gate_through_sql!()))?
            .query_row([], |r| r.get(0))?;
        let stalled = |since: &str, failed: &str| -> Result<Option<(i64, i64)>> {
            Ok(match (get(since)?, get(failed)?) {
                (Some(at), Some(n)) if n >= CORE_GATE_STALL_AFTER => Some((at, n)),
                _ => None,
            })
        };
        // A pass that's been over every torrent has no phase left, and only
        // the claims move the gate.
        let phase = if gate_place(&self.conn, CORE_GATE_AFTER_KEY)? == GATE_DONE {
            2
        } else {
            get(CORE_PHASE_KEY)?.unwrap_or(1)
        };
        Ok(Some(CoreGate {
            phase,
            after,
            max_id,
            since,
            stalled: stalled(CORE_GATE_FAILED_SINCE_KEY, CORE_GATE_FAILED_KEY)?.or(stalled(
                CORE_GATE_CLAIMS_FAILED_SINCE_KEY,
                CORE_GATE_CLAIMS_FAILED_KEY,
            )?),
        }))
    }

    /// Where judging the claims on stored torrents stands under the gate:
    /// the id up to which they're judged ([`CORE_GATE_CLAIMS_KEY`]).
    /// `None` when the gate isn't set or they all are.
    pub fn core_gate_claims(&self) -> Result<Option<i64>> {
        if !gated(&self.conn)? {
            return Ok(None);
        }
        let place = gate_place(&self.conn, CORE_GATE_CLAIMS_KEY)?;
        Ok((place != GATE_DONE).then_some(place))
    }

    /// Records that the claims on every stored torrent up to id `through`
    /// ([`GATE_DONE`]: on every one) were judged by an engine loaded at
    /// core epoch `epoch` ([`CORE_EPOCH_KEY`]). `false`, with nothing
    /// recorded, when the core changed since: they're judged again by the
    /// engine that has read the change.
    pub fn set_core_gate_claims(&mut self, through: i64, epoch: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        if gate_place(&tx, CORE_EPOCH_KEY)? > epoch {
            return Ok(false);
        }
        move_gate(&tx, CORE_GATE_CLAIMS_KEY, through)?;
        for key in [
            CORE_GATE_CLAIMS_FAILED_KEY,
            CORE_GATE_CLAIMS_FAILED_SINCE_KEY,
        ] {
            tx.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Counts a failed try at judging the claims under the gate, for
    /// status ([`CoreGate::stalled`]). The gate stays where it is.
    pub fn note_gate_claims_failed(&self) -> Result<()> {
        count_gate_failure(
            &self.conn,
            CORE_GATE_CLAIMS_FAILED_KEY,
            CORE_GATE_CLAIMS_FAILED_SINCE_KEY,
        )?;
        Ok(())
    }

    /// Whether `pass` was read under the current [`CORE_EPOCH_KEY`].
    fn core_epoch_is(tx: &Transaction<'_>, epoch: i64) -> Result<bool> {
        let now: Option<i64> = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [CORE_EPOCH_KEY],
                |r| r.get(0),
            )
            .optional()?;
        Ok(now.unwrap_or(0) == epoch)
    }

    /// Records a core re-judge to `version` as `pass` says: every torrent
    /// up to id `pass.after` finished, with these totals.
    /// Nothing is recorded when the core changed since `pass` was read
    /// ([`CorePass::epoch`]): the pass starts again from where that change
    /// put it.
    ///
    /// Under the core gate, a second phase from the first stored torrent
    /// raises [`CORE_GATE_AFTER_KEY`] to `pass.after`, and the phase after
    /// it, which judges again only the ranges the breaker stopped, to
    /// [`GATE_DONE`].
    pub fn set_core_rejudge(&mut self, version: i64, pass: &CorePass) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        if !Store::core_epoch_is(&tx, pass.epoch)? {
            return Ok(());
        }
        let values = [
            version,
            pass.phase,
            pass.start,
            pass.after,
            pass.found,
            pass.held,
            pass.unreadable,
        ];
        for (key, value) in CORE_PASS_KEYS.into_iter().zip(values) {
            put_setting(&tx, key, value)?;
        }
        if pass.phase == 2 && pass.start == 0 {
            move_gate(&tx, CORE_GATE_AFTER_KEY, pass.after)?;
        } else if pass.phase > 2 {
            move_gate(&tx, CORE_GATE_AFTER_KEY, GATE_DONE)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Records that every stored torrent was judged by `version`, up to
    /// the highest id stored now, and the pass's place and totals go. The
    /// core gate, when set, then waits only for the claims.
    pub fn finish_core_rejudge(&mut self, version: i64) -> Result<()> {
        let epoch = self.setting_i64(CORE_EPOCH_KEY)?.unwrap_or(0);
        self.finish_core_rejudge_from(version, epoch).map(|_| ())
    }

    /// [`Store::finish_core_rejudge`] for a pass read under `epoch`
    /// ([`CorePass::epoch`]): when the core changed since, nothing is
    /// recorded and this returns `false`, since the pass starts again.
    pub fn finish_core_rejudge_from(&mut self, version: i64, epoch: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        if !Store::core_epoch_is(&tx, epoch)? {
            return Ok(false);
        }
        put_setting(&tx, CORE_JUDGED_KEY, version)?;
        let seen = max_id(&tx)?;
        put_setting(&tx, CORE_SEEN_KEY, seen)?;
        for key in CORE_PASS_KEYS {
            tx.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        }
        move_gate(&tx, CORE_GATE_AFTER_KEY, GATE_DONE)?;
        tx.commit()?;
        Ok(true)
    }

    /// Records that this build judged every torrent stored now by
    /// `version`: moves [`CORE_SEEN_KEY`] up to the highest id. Only when
    /// the store is judged by `version` and no pass is under way, so it
    /// never covers a torrent an older build stored.
    pub fn advance_core_seen(&mut self, version: i64) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        tx.execute(
            "UPDATE settings SET value = max(value, (SELECT coalesce(max(id), 0) FROM torrents))
             WHERE key = ?1
               AND EXISTS (SELECT 1 FROM settings WHERE key = ?2 AND value = ?3)
               AND NOT EXISTS (SELECT 1 FROM settings WHERE key = ?4)",
            params![CORE_SEEN_KEY, CORE_JUDGED_KEY, version, CORE_PASS_KEY],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Marks an empty store as judged by `version` when it records no
    /// core version yet: whatever this build stores next, it judges.
    ///
    /// On a store with no torrents, marked or not, a pass recorded on it
    /// goes too (a filter change before anything was stored, the packs'
    /// first seeding at a fresh start among them, `core_due_from_start`,
    /// or a pass a start began over the empty store and didn't finish):
    /// the re-judge reads only stored torrents, so it has nothing to
    /// judge, and kept, it would stop [`Store::advance_core_seen`] until a
    /// full re-judge, so every torrent stored meanwhile would be judged
    /// again at the next start. [`CORE_EPOCH_KEY`] is left as the change
    /// moved it: a batch judged before the change is put aside when it's
    /// stored (`WriteBatch::core_epoch`). The core gate, when set, stays,
    /// and puts the re-judge due again from the first stored torrent. A
    /// store with torrents is left as it is.
    pub fn seed_core_marker(&mut self, version: i64) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let (marked, stored): (bool, bool) = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM settings WHERE key = ?1),
                    EXISTS (SELECT 1 FROM torrents)",
            [CORE_JUDGED_KEY],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if !stored {
            if !marked {
                put_setting(&tx, CORE_JUDGED_KEY, version)?;
                put_setting(&tx, CORE_SEEN_KEY, 0)?;
            }
            for key in CORE_PASS_KEYS {
                tx.execute("DELETE FROM settings WHERE key = ?1", [key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Stored torrent `id`'s file list, or a [`Error::Corrupt`] refusal
    /// when it's bigger than `bound` allows: its shape is read before
    /// anything is decoded, and its decompressed size is capped, so no
    /// stored list can make the read allocate more than `bound` says.
    /// [`Store::files`] stays as it is.
    pub fn files_bounded(
        &mut self,
        id: i64,
        bound: &FilesBound,
    ) -> Result<Option<crate::FileTree>> {
        files_bounded_in(&self.conn, &self.codec, id, bound)
    }

    /// A stored torrent's swarm hashes as stored, read raw: for one whose
    /// row won't decode, so it can still be held. A hash of the wrong
    /// length is left out.
    pub fn raw_hashes(&self, id: i64) -> Result<Vec<[u8; 20]>> {
        // The two hash columns, either one unreadable.
        type Hashes = (Option<Vec<u8>>, Option<Vec<u8>>);
        let row: Option<Hashes> = self
            .conn
            .query_row(
                "SELECT CAST(info_hash AS BLOB), CAST(info_hash_v2 AS BLOB) FROM torrents
                 WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((v1, v2)) = row else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        if let Some(h) = v1.and_then(|h| <[u8; 20]>::try_from(h.as_slice()).ok()) {
            out.push(h);
        }
        // A v2 hash's swarm hash is its first 20 bytes.
        let truncated = v2
            .filter(|h| h.len() == 32)
            .and_then(|h| <[u8; 20]>::try_from(&h[..20]).ok());
        if let Some(h) = truncated.filter(|h| !out.contains(h)) {
            out.push(h);
        }
        Ok(out)
    }
}

/// Whether a stored rule is one of [`KEPT_RULES`], with or without a
/// suffix: [`kept_hold_sql`] in Rust. Only [`Store::release`] lifts such a
/// hold, never a release by rule or a batch.
pub fn is_kept_hold(rule: &str) -> bool {
    KEPT_RULES
        .iter()
        .any(|k| rule == *k || rule.strip_prefix(k).is_some_and(|r| r.starts_with('+')))
}

/// The stored rule of a floor drop a remote worker reported (WK-10d),
/// followed by the worker's id: `worker-floor:7`. Such a row is a floor
/// hold ([`is_floor_hold`]) that no release removes, but it gives way to
/// any other hold written over it (a filter rule, an expired adult hold),
/// so the key stays held past its expiry. Otherwise it goes only when it
/// expires ([`Store::expire_worker_floor`]) or its worker is revoked
/// ([`Store::purge_worker_floor`]).
pub const WORKER_FLOOR_PREFIX: &str = "worker-floor:";

/// Whether a stored tombstone rule is a floor hold: the locked floor's
/// rules, or a worker's floor report.
pub fn is_floor_hold(rule: &str) -> bool {
    FLOOR_RULES.contains(&rule) || rule.starts_with(WORKER_FLOOR_PREFIX)
}

/// The SQL guards, built here only so every one agrees. The values are
/// constants, written in place.
///
/// A worker's floor report over the column `col`: the exact,
/// case-sensitive prefix, as `str::starts_with` (not `LIKE`, which ignores
/// ASCII case).
pub(crate) fn worker_floor_sql(col: &str) -> String {
    let n = WORKER_FLOOR_PREFIX.len();
    format!("(substr({col}, 1, {n}) = '{WORKER_FLOOR_PREFIX}')")
}

/// The locked floor's own rules over `col`.
pub(crate) fn local_floor_sql(col: &str) -> String {
    let [a, b, c] = FLOOR_RULES;
    format!("({col} IN ('{a}', '{b}', '{c}'))")
}

/// [`is_floor_hold`] over `col`.
pub(crate) fn floor_hold_sql(col: &str) -> String {
    format!("({} OR {})", local_floor_sql(col), worker_floor_sql(col))
}

/// Whether a release that lifted the hold rows `rows` of a hash lets its
/// pair go: not when one of them was the child-safety core's or a
/// floor-marked list's ([`crate::pair_use::lets_go`]).
fn pair_released(tx: &Connection, rows: &[&[crate::pairs::RowKey]]) -> Result<bool> {
    let mut any = false;
    for (rule, _) in rows.iter().copied().flatten() {
        any = true;
        if !crate::pair_use::lets_go(tx, rule)? {
            return Ok(false);
        }
    }
    Ok(any)
}

/// A release's tombstone delete: never a worker's floor report. (The
/// locked floor's own rows are released as before; their rules refuse the
/// key again when it's next seen, which nothing here can do for a
/// worker's report.)
fn release_tombstone_sql() -> String {
    format!(
        "DELETE FROM tombstones WHERE hash = ?1 AND NOT {}",
        worker_floor_sql("rule")
    )
}

/// After a release by hash took `h`'s tombstone `rows`, and their copies
/// under `partners`: what those covered comes back
/// ([`crate::size_drops::uncover`]). A drop by sizes doesn't if it's itself
/// what was released, but a worker's report under it does.
fn uncover_released(
    tx: &Transaction<'_>,
    h: &[u8; 20],
    partners: &[[u8; 20]],
    rows: &[crate::pairs::RowKey],
) -> Result<()> {
    for (rule, at) in rows {
        for g in std::iter::once(h).chain(partners) {
            crate::size_drops::uncover(tx, g, *at, rule != crate::size_drops::RULE)?;
        }
    }
    Ok(())
}

/// Appended to the stored rule id of an adult hold
/// ([`Filtered::adult_hold`]) in `quarantine` and `tombstones`. Reads
/// strip it, so callers see plain rule ids.
const ADULT_HOLD: &str = "+adult";

/// A core rule's drop that read a source's listing: the condition of
/// V30's `tombstones_listed`.
const LISTED_DROP: &str = "listed = 1 AND substr(rule, 1, 3) = 'CS-'";

/// [`Store::listed_drops`]' query, which its index answers alone, from
/// where the page starts: `listed` is 1 by the condition.
fn listed_drops_sql() -> String {
    format!(
        "SELECT hash, rule, at, 1 FROM tombstones
         WHERE {LISTED_DROP} AND at <= ?2 AND (at < ?2 OR hash > ?1)
         ORDER BY at DESC, hash LIMIT ?3"
    )
}

/// The start of the child-safety core's rule ids.
const CORE_PREFIX: &str = "CS-";

/// How firmly a quarantine row's stored rule holds, against another's: a
/// floor hold, a kept hold ([`KEPT_RULES`]), an adult hold (it becomes a
/// tombstone), any other of the core's, then your rules', the packs' and
/// the lists'. The filter's own order for its decisions, which a test
/// there compares.
pub fn hold_rank(rule: &str) -> u8 {
    if is_floor_hold(rule) {
        4
    } else if is_kept_hold(rule) {
        3
    } else if rule.ends_with(ADULT_HOLD) {
        2
    } else {
        u8::from(rule.starts_with(CORE_PREFIX))
    }
}

/// [`hold_rank`] over `col`.
pub(crate) fn hold_rank_sql(col: &str) -> String {
    format!(
        "(CASE WHEN {} THEN 4 WHEN {} THEN 3
               WHEN substr({col}, -{}) = '{ADULT_HOLD}' THEN 2
               ELSE substr({col}, 1, {}) = '{CORE_PREFIX}' END)",
        floor_hold_sql(col),
        kept_hold_sql(col),
        ADULT_HOLD.len(),
        CORE_PREFIX.len()
    )
}

/// Whether of the tombstone rules `adult` and `drop` for `hash`, in SQL,
/// the first is an adult hold's and the second a drop by a payload
/// signature that records its cause. The adult hold's row is the one kept
/// then: both refuse the hash, taking the confirmation behind the
/// signature back lifts only the drop, and the drop comes back when the
/// adult hold's row ends ([`crate::size_drops::uncover`]). A drop without a
/// recorded cause couldn't, so it's never replaced: `causes` says whether
/// the store has a place for them.
pub(crate) fn adult_over_drop_sql(adult: &str, drop: &str, hash: &str, causes: bool) -> String {
    if !causes {
        return "0".to_owned();
    }
    format!(
        "({drop} = '{}' AND substr({adult}, -{}) = '{ADULT_HOLD}'
          AND EXISTS (SELECT 1 FROM cs_sig_drops d WHERE d.hash = {hash}))",
        crate::size_drops::RULE,
        ADULT_HOLD.len(),
    )
}

/// The hashes one rule holds: quarantined, then tombstoned.
pub type RuleHolds = (Vec<[u8; 20]>, Vec<[u8; 20]>);

/// The stored rule id of a held hash.
pub fn held_rule(rule: &str, adult_hold: bool) -> String {
    if adult_hold {
        format!("{rule}{ADULT_HOLD}")
    } else {
        rule.to_owned()
    }
}

/// A stored rule id as the rule and whether it's an adult hold.
fn split_rule(mut stored: String) -> (String, bool) {
    match stored.strip_suffix(ADULT_HOLD).map(str::len) {
        Some(n) => {
            stored.truncate(n);
            (stored, true)
        }
        None => (stored, false),
    }
}

/// One quarantined torrent, as the review queue lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quarantined {
    pub hash: [u8; 20],
    pub rule: String,
    pub sealed: Option<Vec<u8>>,
    pub at: i64,
    pub expires_at: i64,
    /// It becomes a tombstone at `expires_at` ([`Filtered::adult_hold`]).
    pub adult_hold: bool,
    /// Whether what was judged, and the sealed name with it, came from a
    /// source's listing ([`LISTED`]); `None` when it isn't known.
    pub listed: Option<bool>,
}

/// One quarantine row ([`Store::quarantine_between`]), for releasing it
/// only if it's unchanged ([`Store::release_rows`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldRow {
    pub hash: [u8; 20],
    pub rule: String,
    pub at: i64,
    pub sealed: Option<Vec<u8>>,
}

/// One tombstone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tombstone {
    pub hash: [u8; 20],
    pub rule: String,
    pub at: i64,
    /// Left by an adult hold's quarantine ([`Filtered::adult_hold`]).
    pub adult_hold: bool,
    /// As [`Quarantined::listed`].
    pub listed: Option<bool>,
}

fn hash20(v: Vec<u8>) -> Result<[u8; 20]> {
    v.try_into()
        .map_err(|_| Error::Corrupt("hash is not 20 bytes"))
}

pub(crate) fn write(tx: &Transaction<'_>, filtered: &[Filtered<'_>]) -> Result<()> {
    write_with_sigs(tx, filtered, &[])
}

/// A count or a size as a column holds it.
fn column(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// [`write`], with the payload signature of torrents it quarantines, by
/// any of their swarm hashes ([`crate::hold_sig`]). A new hold without one
/// leaves the row's as it is.
pub(crate) fn write_with_sigs(
    tx: &Transaction<'_>,
    filtered: &[Filtered<'_>],
    sigs: &[([u8; 20], Payload)],
) -> Result<()> {
    if filtered.is_empty() {
        return Ok(());
    }
    let mut hit = tx.prepare_cached(
        "INSERT INTO filter_hits (hash, rule, action, at, evidence) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    // A later hold replaces an earlier one (and the insert triggers
    // fire), and the firmer rule of the two is kept ([`hold_rank`]). The
    // time is the later one's: when the key was last held. A
    // worker's floor report gives way to any rule here: it lasts only its
    // hold time, so the key stays held under a rule that doesn't expire
    // (X-sec-S6-02-03 part 2b).
    let mut tomb = tx.prepare_cached(&format!(
        "WITH firmer AS (
             SELECT rule, listed FROM tombstones
             WHERE hash = ?1 AND (({} > {} AND NOT {}) OR {}) AND NOT {}
         )
         INSERT OR REPLACE INTO tombstones (hash, rule, at, listed)
         SELECT ?1, coalesce((SELECT rule FROM firmer), ?2), ?3,
                CASE WHEN EXISTS (SELECT 1 FROM firmer)
                    THEN (SELECT listed FROM firmer) ELSE ?4 END",
        hold_rank_sql("rule"),
        hold_rank_sql("?2"),
        adult_over_drop_sql("?2", "rule", "?1", true),
        adult_over_drop_sql("rule", "?2", "?1", true),
        worker_floor_sql("rule"),
    ))?;
    // A later quarantine replaces an earlier one that holds no more firmly
    // ([`hold_rank`]).
    let mut quarantine = tx.prepare_cached(&format!(
        "INSERT OR REPLACE INTO quarantine
             (hash, rule, sealed, at, expires_at, sig, files, bytes, listed)
         SELECT ?1, ?2, ?3, ?4, ?5,
                coalesce(?6, (SELECT sig FROM quarantine WHERE hash = ?1)),
                CASE WHEN ?6 IS NULL
                    THEN (SELECT files FROM quarantine WHERE hash = ?1) ELSE ?7 END,
                CASE WHEN ?6 IS NULL
                    THEN (SELECT bytes FROM quarantine WHERE hash = ?1) ELSE ?8 END,
                ?9
         WHERE NOT EXISTS (
             SELECT 1 FROM quarantine WHERE hash = ?1 AND {} > {}
         )",
        hold_rank_sql("rule"),
        hold_rank_sql("?2"),
    ))?;
    for f in filtered {
        let Some(first) = f.hashes.first() else {
            continue;
        };
        hit.execute(params![
            &first[..],
            f.rule,
            f.action & !LISTED,
            f.at,
            f.evidence
        ])?;
        let listed =
            f.action & LISTED != 0 && (f.sealed.is_some() || !crate::import::by_hash_rule(f.rule));
        let rule = held_rule(f.rule, f.adult_hold);
        let sig = sigs
            .iter()
            .find(|(h, _)| f.hashes.contains(h))
            .map(|&(_, p)| p);
        // A drop by file sizes records which it was, so that taking the
        // confirmation behind it back can release it.
        if f.held == Some(Held::Tombstone) && f.rule == crate::size_drops::RULE {
            crate::size_drops::note(tx, f.hashes, f.evidence)?;
        }
        if f.held == Some(Held::Tombstone) {
            crate::size_drops::note_reports(tx, f.hashes, &rule)?;
        }
        for h in f.hashes {
            match f.held {
                Some(Held::Tombstone) => {
                    tomb.execute(params![&h[..], rule, f.at, listed])?;
                }
                Some(Held::Quarantine) => {
                    quarantine.execute(params![
                        &h[..],
                        rule,
                        f.sealed,
                        f.at,
                        f.expires_at,
                        sig.map(|p| p.sig as i64),
                        sig.and_then(|p| p.files).map(column),
                        sig.and_then(|p| p.bytes).map(column),
                        listed,
                    ])?;
                }
                None => {}
            }
        }
    }
    Ok(())
}

/// [`Store::files_bounded`] on `conn`, a transaction's included.
pub(crate) fn files_bounded_in(
    conn: &Connection,
    codec: &crate::compress::BlobCodec,
    id: i64,
    bound: &FilesBound,
) -> Result<Option<crate::FileTree>> {
    // Its type and size first, so a blob past the bound is never read.
    let size: Option<(bool, i64)> = conn
        .prepare_cached(
            "SELECT typeof(data) = 'blob', length(data) FROM torrent_files
             WHERE torrent_id = ?1",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((blob, size)) = size else {
        return Ok(None);
    };
    if !blob || usize::try_from(size).map_or(true, |n| n > bound.raw_bytes) {
        return Err(Error::Corrupt("file list over the bound"));
    }
    let (codec_id, dict_id, data): (i64, Option<i64>, Vec<u8>) = conn
        .prepare_cached("SELECT codec, dict_id, data FROM torrent_files WHERE torrent_id = ?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let blob_codec = crate::Codec::from_id(codec_id).ok_or(Error::Corrupt("unknown blob codec"))?;
    let raw = codec.decompress_capped(blob_codec, dict_id, &data, bound.raw_bytes)?;
    let shape = crate::filetree::shape(&raw, bound.files, bound.files)?;
    crate::within_path_limits(&shape)?;
    if shape.path_bytes > bound.path_bytes || shape.components > bound.segments {
        return Err(Error::Corrupt("file list over the bound"));
    }
    Ok(Some(crate::filetree::decode(&raw)?))
}

/// What a report or a confirmation added to the floor: the stored
/// torrents it deleted, and the CS-8 signatures its entries give (each
/// specific, [`crate::hold_sig`]), for the engine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Floored {
    pub deleted: Vec<i64>,
    pub sigs: Vec<u64>,
}

/// The payload signatures of what's under each of `hashes` and its
/// partners, by the hash given: a stored torrent's, read from its file
/// list, and a quarantine hold's. Read before anything under them is
/// deleted.
pub(crate) fn floor_sigs(
    tx: &Transaction<'_>,
    codec: &crate::compress::BlobCodec,
    hashes: &[[u8; 20]],
) -> Result<Vec<([u8; 20], Payload)>> {
    let mut seen: HashSet<([u8; 20], u64)> = HashSet::new();
    let mut out: Vec<([u8; 20], Payload)> = Vec::new();
    let mut read: HashMap<i64, Option<Payload>> = HashMap::new();
    let mut held = tx.prepare_cached("SELECT sig, files, bytes FROM quarantine WHERE hash = ?1")?;
    for &given in hashes {
        let mut sigs: Vec<Payload> = Vec::new();
        let mut ids: Vec<i64> = Vec::new();
        for h in &crate::pairs::with_partners(tx, &[given])? {
            ids.extend(crate::all_by_hash(tx, h)?);
            if let Some(Some(p)) = held
                .query_row([&h[..]], |r| {
                    let n = |i| r.get::<_, Option<i64>>(i).map(|n| n.map(|n| n as u64));
                    let (sig, files, bytes) = (n(0)?, n(1)?, n(2)?);
                    Ok::<_, rusqlite::Error>(sig.map(|sig| Payload { sig, files, bytes }))
                })
                .optional()?
            {
                sigs.push(p);
            }
        }
        for id in ids {
            // A torrent under two given hashes is read once, and its
            // signature goes to each of them.
            let sig = match read.get(&id) {
                Some(&sig) => sig,
                None => {
                    let sig = crate::hold_sig::of_stored(tx, codec, id)?;
                    read.insert(id, sig);
                    sig
                }
            };
            sigs.extend(sig);
        }
        for s in sigs {
            if seen.insert((given, s.sig)) {
                out.push((given, s));
            }
        }
    }
    Ok(out)
}

/// What a change that adds payload signatures (CS-8a keys) found before
/// the store lock: the stored torrents the search index holds under
/// `sigs`, the id it had indexed up to, and the re-index it had read up
/// to. In the change's transaction, they, every torrent stored after
/// `after`, and every torrent whose re-index is logged after `reindexed`
/// (its index entry may not match the row as stored) are put aside
/// to be judged at once ([`crate::flags::LIST_PENDING`]), when the keys
/// it adds are all among `sigs` and that's at most [`crate::MAX_ASIDE`]
/// torrents. Otherwise the core gate is set ([`gate_core`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SigAside {
    /// The signatures searched for.
    pub sigs: Vec<u64>,
    /// The stored torrents found under them, and any whose index entry
    /// may be out of date.
    pub ids: Vec<i64>,
    /// The highest torrent id the search could see.
    pub after: i64,
    /// The last `reindex_log` entry the search's index had applied.
    pub reindexed: i64,
    /// The change's [`Store::pin_aside`] record, which its transaction
    /// lets go.
    pub pin: Option<String>,
}

/// Adds each signature as a CS-8 key given by the CS-1 entry beside it,
/// and returns the signatures these entries give, each once, and the keys
/// it added ([`keys_added`] takes them). A key already held that no
/// entry gives (one a rollback carried back without its entries) stays
/// unowned: an entry linked to it could remove it while what it came from
/// needs it. That the entry has these sizes is recorded all the same
/// ([`crate::size_drops`]): they refuse it once the entry is taken back.
fn link_sigs(
    tx: &Transaction<'_>,
    linked: &[([u8; 20], Payload)],
    at: i64,
) -> Result<(Vec<u64>, Vec<u64>)> {
    let mut added: Vec<u64> = Vec::new();
    let mut sigs: Vec<u64> = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    {
        let mut unowned = tx.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM cs_sigs WHERE sig = ?1)
                AND NOT EXISTS (SELECT 1 FROM cs_sig_hashes WHERE sig = ?1)",
        )?;
        let mut add = tx.prepare_cached(
            "INSERT OR IGNORE INTO cs_sigs (sig, added_at, files, bytes) VALUES (?1, ?2, ?3, ?4)",
        )?;
        let mut same =
            tx.prepare_cached("INSERT OR IGNORE INTO cs_sig_drops (hash, sig) VALUES (?1, ?2)")?;
        let mut link =
            tx.prepare_cached("INSERT OR IGNORE INTO cs_sig_hashes (hash, sig) VALUES (?1, ?2)")?;
        for &(h, Payload { sig, files, bytes }) in linked {
            if seen.insert(sig) {
                sigs.push(sig);
            }
            if unowned.query_row([sig as i64], |r| r.get::<_, bool>(0))? {
                same.execute(params![&h[..], sig as i64])?;
                continue;
            }
            if add.execute(params![
                sig as i64,
                at,
                files.map(column),
                bytes.map(column)
            ])? > 0
            {
                added.push(sig);
            }
            link.execute(params![&h[..], sig as i64])?;
        }
    }
    Ok((sigs, added))
}

/// [`Store::remove_cs`], in `tx`.
pub(crate) fn remove_entries(
    tx: &Transaction<'_>,
    hashes: &[[u8; 20]],
) -> Result<(usize, Vec<u64>)> {
    let mut n = 0;
    let mut given: Vec<u64> = Vec::new();
    {
        let mut linked = tx.prepare_cached("SELECT sig FROM cs_sig_hashes WHERE hash = ?1")?;
        let mut entry = tx.prepare_cached("DELETE FROM cs_hashes WHERE hash = ?1")?;
        let mut unlink = tx.prepare_cached("DELETE FROM cs_sig_hashes WHERE hash = ?1")?;
        for h in hashes {
            for sig in linked.query_map([&h[..]], |r| r.get::<_, i64>(0))? {
                let sig = sig? as u64;
                if !given.contains(&sig) {
                    given.push(sig);
                }
            }
            n += entry.execute([&h[..]])?;
            unlink.execute([&h[..]])?;
        }
    }
    let mut removed = Vec::new();
    {
        let mut still = tx.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM cs_sig_hashes l JOIN cs_hashes c ON c.hash = l.hash
                            WHERE l.sig = ?1)",
        )?;
        let mut unlink = tx.prepare_cached("DELETE FROM cs_sig_hashes WHERE sig = ?1")?;
        let mut del_sig = tx.prepare_cached("DELETE FROM cs_sigs WHERE sig = ?1")?;
        for sig in given {
            if still.query_row([sig as i64], |r| r.get::<_, bool>(0))? {
                continue;
            }
            unlink.execute([sig as i64])?;
            if del_sig.execute([sig as i64])? > 0 {
                removed.push(sig);
            }
        }
    }
    Ok((n, removed))
}

/// Whether a `reindex_log` entry after `seq` may be gone (the log is
/// pruned as a prefix): a torrent changed since a search that read the log
/// up to `seq` can't be found then.
fn log_gone_past(c: &Connection, seq: i64) -> Result<bool> {
    Ok(crate::reindex_prune::pruned_through(c)? > seq)
}

/// The prefix of the `reindex_reader:*` records [`Store::pin_aside`]
/// writes, one per change: `reindex_reader:aside:<n>`.
pub const ASIDE_PIN_PREFIX: &str = "reindex_reader:aside:";

/// Each change's record has its own key, so one never lets another's go.
static NEXT_PIN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn unpin_aside(c: &Connection, key: &str) -> rusqlite::Result<()> {
    debug_assert!(key.starts_with(ASIDE_PIN_PREFIX));
    c.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    Ok(())
}

/// New CS-8a keys `added` take effect on what's stored, in `tx`: the
/// torrents `aside` found, and those with a claim that lists the same
/// files, are put aside to be judged at once, with the core re-judge put
/// due for any the search can't find. When `aside`
/// didn't search for every key added, or would put aside more than
/// [`crate::MAX_ASIDE`], the core gate is set ([`gate_core`]).
fn keys_added(tx: &Transaction<'_>, added: &[u64], aside: Option<&SigAside>) -> Result<()> {
    if added.is_empty() {
        return Ok(());
    }
    let searched = aside.filter(|a| added.iter().all(|s| a.sigs.contains(s)));
    let put = match searched {
        // An entry the search should read in the change's transaction is
        // gone: a torrent changed since the search can't be found.
        Some(a) if log_gone_past(tx, a.reindexed)? => None,
        Some(a) => {
            // Read here, in the change's transaction: a row changed since
            // the search is among them.
            let mut ids = a.ids.clone();
            let cap = crate::MAX_ASIDE;
            let pending: Vec<i64> = tx
                .prepare_cached(
                    "SELECT torrent_id FROM reindex_log WHERE seq > ?1 ORDER BY seq LIMIT ?2",
                )?
                .query_map(params![a.reindexed, cap as i64 + 1], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            ids.extend(pending);
            // And those with a claim that lists the same files. Until the
            // table of claims is filled, the writer's scan finds them.
            if let Some(claimed) = crate::claim_sigs::torrents_with(tx, added, cap + 1)? {
                ids.extend(claimed);
            }
            ids.sort_unstable();
            ids.dedup();
            if ids.len() > cap {
                None
            } else {
                crate::rules::put_aside_within(tx, &ids, a.after)?
            }
        }
        None => None,
    };
    if put.is_some() {
        core_due_from_start(tx)?;
    } else {
        gate_core(tx)?;
    }
    Ok(())
}

/// Whether `c`'s holds have a place for [`LISTED`] (V30).
pub(crate) fn has_listed(c: &Connection) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('tombstones') WHERE name = 'listed')
            AND EXISTS (SELECT 1 FROM pragma_table_info('quarantine') WHERE name = 'listed')",
        [],
        |r| r.get(0),
    )
}

/// A rollback's copy takes the live store's marks for the holds it took
/// from it, where both have a place for them (V30). `named` gives a live
/// hold's rule as the copy names it.
pub(crate) fn carry_listed(
    tx: &Connection,
    live: &Connection,
    named: impl Fn(String) -> String,
) -> rusqlite::Result<()> {
    if !has_listed(tx)? || !has_listed(live)? {
        return Ok(());
    }
    for table in ["tombstones", "quarantine"] {
        let mut put = tx.prepare(&format!(
            "UPDATE {table} SET listed = ?2 WHERE hash = ?1 AND rule = ?3 AND at = ?4"
        ))?;
        let mut stmt = live.prepare(&format!("SELECT hash, listed, rule, at FROM {table}"))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            put.execute(params![
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, Option<i64>>(1)?,
                named(r.get(2)?),
                r.get::<_, i64>(3)?
            ])?;
        }
    }
    Ok(())
}

/// The hold a refile writes on a stored torrent, read before the torrent
/// is deleted: [`LISTED`] when an import stored its metadata and nothing
/// has verified it since.
pub(crate) fn refiled_hold<'a>(tx: &Transaction<'_>, r: &Refiled<'a>) -> Result<Filtered<'a>> {
    let mut f = r.filtered;
    // An import a remote worker's record completed reads as verified, but
    // this node checked nothing.
    const UNCHECKED: i64 = crate::flags::IMPORTED | crate::flags::REMOTE_UNVERIFIED;
    let flags: Option<i64> = tx
        .prepare_cached("SELECT flags FROM torrents WHERE id = ?1")?
        .query_row([r.id], |r| r.get(0))
        .optional()?;
    if flags.is_some_and(|f| f & UNCHECKED == UNCHECKED)
        || crate::import::quality(tx, r.id)?
            .is_some_and(|q| q.verification != crate::import::Verification::Verified)
    {
        f.action |= LISTED;
    }
    Ok(f)
}

/// Adds the payload signature of stored torrent `r` to `sigs` when its
/// refile quarantines it: read before the torrent is deleted.
pub(crate) fn refiled_sig(
    tx: &Transaction<'_>,
    codec: &crate::compress::BlobCodec,
    r: &Refiled<'_>,
    sigs: &mut Vec<([u8; 20], Payload)>,
) -> Result<()> {
    if r.filtered.held != Some(Held::Quarantine) {
        return Ok(());
    }
    if let (Some(&first), Some(s)) = (
        r.filtered.hashes.first(),
        crate::hold_sig::of_stored(tx, codec, r.id)?,
    ) {
        sigs.push((first, s));
    }
    Ok(())
}

impl Store {
    pub fn filter_state(&self) -> Result<FilterState> {
        let c = &self.conn;
        // Read first: the state read after it is at least as new, so an
        // engine never claims a core change it hasn't loaded.
        let mut s = FilterState {
            core_epoch: c
                .query_row(
                    "SELECT value FROM settings WHERE key = ?1",
                    [CORE_EPOCH_KEY],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0),
            ..FilterState::default()
        };
        let mut stmt = c.prepare("SELECT hash, origin FROM cs_hashes")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, u8>(1)?)))? {
            let (h, o) = row?;
            s.cs_hashes.push((hash20(h)?, o));
        }
        let mut stmt = c.prepare("SELECT sig FROM cs_sigs")?;
        for row in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            s.cs_sigs.push(row? as u64);
        }
        let mut stmt = c.prepare("SELECT rule, enabled FROM core_membership")?;
        for row in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            s.switches.push(row?);
        }
        for (sql, held) in [
            ("SELECT hash FROM tombstones", Held::Tombstone),
            ("SELECT hash FROM quarantine", Held::Quarantine),
        ] {
            let mut stmt = c.prepare(sql)?;
            for row in stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))? {
                s.held.push((hash20(row?)?, held));
            }
        }
        Ok(s)
    }

    /// Adds CS-1 hashes. Your own confirmation outranks an import of the
    /// same hash (origin 2).
    ///
    /// Every stored torrent under one of them (as its v1 or its truncated
    /// v2 hash) is deleted in the same transaction, and logged for the
    /// search indexer: nothing stays stored under a floor hash
    /// ([`Store::floor_hashes`] returns what it deleted).
    pub fn add_cs_hashes(&mut self, hashes: &[[u8; 20]], origin: u8, at: i64) -> Result<()> {
        self.floor_hashes(hashes, origin, at).map(|_| ())
    }

    /// [`Store::add_cs_hashes`], returning the stored torrents it deleted.
    pub fn floor_hashes(&mut self, hashes: &[[u8; 20]], origin: u8, at: i64) -> Result<Vec<i64>> {
        let tx = crate::begin_write(&mut self.conn)?;
        add_cs(&tx, hashes, origin, at)?;
        let deleted = crate::delete_stored_under(&tx, hashes)?;
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(deleted)
    }

    /// Confirms a quarantined hash as abuse material (§20.5.2): it joins
    /// the floor as your confirmation, its quarantine row (and the sealed
    /// name) goes, and every stored torrent under it is deleted, all in
    /// one transaction. Returns the deleted ids. The copy of its hold a
    /// hash paired with it was given goes too, sealed name and all: the
    /// floor entry holds the pair ([`crate::pairs`]).
    pub fn confirm_cs_hash(&mut self, hash: &[u8; 20], origin: u8, at: i64) -> Result<Vec<i64>> {
        self.confirm_cs(hash, origin, at).map(|f| f.deleted)
    }

    /// [`Store::confirm_cs_hash`], adding the payload signature its hold
    /// kept, or that a stored torrent under it has, as a CS-8 key from
    /// this entry ([`Floored`]).
    pub fn confirm_cs(&mut self, hash: &[u8; 20], origin: u8, at: i64) -> Result<Floored> {
        self.confirm_cs_aside(hash, origin, at, None)
    }

    /// [`Store::confirm_cs`], with a key it adds taking effect on what's
    /// stored as [`SigAside`] says.
    pub fn confirm_cs_aside(
        &mut self,
        hash: &[u8; 20],
        origin: u8,
        at: i64,
        aside: Option<&SigAside>,
    ) -> Result<Floored> {
        let tx = crate::begin_write(&mut self.conn)?;
        let one = std::slice::from_ref(hash);
        let linked = floor_sigs(&tx, &self.codec, one)?;
        add_cs(&tx, one, origin, at)?;
        let (sigs, added) = link_sigs(&tx, &linked, at)?;
        keys_added(&tx, &added, aside)?;
        if let Some(key) = aside.and_then(|a| a.pin.as_deref()) {
            unpin_aside(&tx, key)?;
        }
        let tomb = crate::pairs::rows_of(
            &tx,
            "tombstones",
            hash,
            &format!("NOT {}", worker_floor_sql("rule")),
        )?;
        let quar = crate::pairs::rows_of(&tx, "quarantine", hash, "true")?;
        tx.execute(&release_tombstone_sql(), [&hash[..]])?;
        tx.execute("DELETE FROM quarantine WHERE hash = ?1", [&hash[..]])?;
        crate::pairs::release_copies(&tx, "tombstones", hash, &tomb)?;
        crate::pairs::release_copies(&tx, "quarantine", hash, &quar)?;
        let deleted = crate::delete_stored_under(&tx, one)?;
        tx.commit()?;
        self.scrub_wal();
        Ok(Floored { deleted, sigs })
    }

    /// Reports torrents as abuse material (§20.5.2): their hashes join the
    /// floor as [`Store::floor_hashes`] adds them, and the payload
    /// signature of each stored torrent under them (or that a hold of one
    /// kept) becomes a CS-8 key from these entries, read before the
    /// torrents are deleted, all in one transaction.
    pub fn report_cs_hashes(
        &mut self,
        hashes: &[[u8; 20]],
        origin: u8,
        at: i64,
    ) -> Result<Floored> {
        self.report_cs_hashes_aside(hashes, origin, at, None)
    }

    /// [`Store::report_cs_hashes`], with a key it adds taking effect on
    /// what's stored as [`SigAside`] says.
    pub fn report_cs_hashes_aside(
        &mut self,
        hashes: &[[u8; 20]],
        origin: u8,
        at: i64,
        aside: Option<&SigAside>,
    ) -> Result<Floored> {
        let tx = crate::begin_write(&mut self.conn)?;
        let linked = floor_sigs(&tx, &self.codec, hashes)?;
        add_cs(&tx, hashes, origin, at)?;
        let (sigs, added) = link_sigs(&tx, &linked, at)?;
        keys_added(&tx, &added, aside)?;
        if let Some(key) = aside.and_then(|a| a.pin.as_deref()) {
            unpin_aside(&tx, key)?;
        }
        let deleted = crate::delete_stored_under(&tx, hashes)?;
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(Floored { deleted, sigs })
    }

    pub fn remove_cs_hashes(&mut self, hashes: &[[u8; 20]]) -> Result<usize> {
        self.remove_cs(hashes).map(|r| r.0)
    }

    /// Removes CS-1 entries: how many were removed, and the CS-8
    /// signatures no remaining entry gives, which go too. A signature
    /// stored with no entry is left as it is.
    pub fn remove_cs(&mut self, hashes: &[[u8; 20]]) -> Result<(usize, Vec<u64>)> {
        let tx = crate::begin_write(&mut self.conn)?;
        let removed = remove_entries(&tx, hashes)?;
        tx.commit()?;
        Ok(removed)
    }

    /// Holds every `reindex_log` entry left against the prune until the
    /// change a [`SigAside`] is searched for commits, or
    /// [`Store::unpin_aside`]: its transaction reads them. Recorded, in
    /// one statement, at the highest entry the prune may have taken so
    /// far ([`crate::reindex_prune::pruned_through`]), before the search
    /// reads its index: the prune's floor is the lowest `reindex_reader:*`
    /// record. Returns the record's key, its own for each change.
    pub fn pin_aside(&mut self) -> Result<String> {
        let n = NEXT_PIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let key = format!("{ASIDE_PIN_PREFIX}{n}");
        self.conn.execute(
            "INSERT INTO settings (key, value)
             SELECT ?1, coalesce((SELECT min(seq) FROM reindex_log) - 1,
                                 (SELECT seq FROM sqlite_sequence WHERE name = 'reindex_log'),
                                 0)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [&key],
        )?;
        Ok(key)
    }

    /// Lets the prune past the record `key` of [`Store::pin_aside`]: after
    /// a change that didn't reach the store.
    pub fn unpin_aside(&mut self, key: &str) -> Result<()> {
        unpin_aside(&self.conn, key)?;
        Ok(())
    }

    /// Lets the prune past every [`Store::pin_aside`] record: at start,
    /// before any change, when none is held.
    pub fn clear_aside_pins(&mut self) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM settings WHERE substr(key, 1, ?1) = ?2",
            params![ASIDE_PIN_PREFIX.len() as i64, ASIDE_PIN_PREFIX],
        )?)
    }

    /// The CS-8a keys reporting or confirming `hashes` would add: the
    /// payload signatures of what's stored or held under them that no key
    /// gives yet, each once. Read so the search index can be searched for
    /// them before the change takes the store lock ([`SigAside`]).
    pub fn cs_sigs_for(&mut self, hashes: &[[u8; 20]]) -> Result<Vec<u64>> {
        let tx = self.conn.transaction()?;
        let linked = floor_sigs(&tx, &self.codec, hashes)?;
        let mut held = tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM cs_sigs WHERE sig = ?1)")?;
        let mut out: Vec<u64> = Vec::new();
        for (_, Payload { sig, .. }) in linked {
            if !out.contains(&sig) && !held.query_row([sig as i64], |r| r.get::<_, bool>(0))? {
                out.push(sig);
            }
        }
        Ok(out)
    }

    /// The CS-8a payload signatures.
    pub fn cs_sigs(&self) -> Result<Vec<u64>> {
        let mut stmt = self.conn.prepare_cached("SELECT sig FROM cs_sigs")?;
        let sigs = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        Ok(sigs
            .map(|s| s.map(|s| s as u64))
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Adds a CS-8a payload signature. A new one sets the core gate in the
    /// same transaction ([`gate_core`]): only judging each stored
    /// torrent's file list finds those it matches (a specific payload
    /// only, as at ingest).
    pub fn add_cs_sig(&mut self, sig: u64, at: i64) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let added = tx.execute(
            "INSERT OR IGNORE INTO cs_sigs (sig, added_at) VALUES (?1, ?2)",
            params![sig as i64, at],
        )?;
        if added > 0 {
            keys_added(&tx, &[sig], None)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn remove_cs_sig(&mut self, sig: u64) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM cs_sigs WHERE sig = ?1", [sig as i64])?
            > 0)
    }

    /// Whether core rule `rule` is switched on, as stored: on unless it
    /// was switched off.
    pub fn core_switch(&self, rule: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT enabled FROM core_membership WHERE rule = ?1",
                [rule],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(true))
    }

    /// Switches core rule `rule` on or off. Switching on a rule that was
    /// off puts the core re-judge due from the start in the same
    /// transaction, so the stored torrents it holds are held.
    pub fn set_core_switch(&mut self, rule: &str, enabled: bool) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let was: bool = tx
            .query_row(
                "SELECT enabled FROM core_membership WHERE rule = ?1",
                [rule],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(true);
        tx.execute(
            "INSERT OR REPLACE INTO core_membership (rule, enabled) VALUES (?1, ?2)",
            params![rule, enabled],
        )?;
        if enabled && !was {
            gate_core(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Records a remote worker's floor drops (CS-1a, CS-1b, CS-8a or a
    /// hash list, reported as `Lost(Blocked)`) as tombstones under
    /// `worker-floor:<worker>` (WK-10d), so the keys aren't claimed,
    /// fetched or stored again while the row holds them. A hash already
    /// tombstoned keeps its row (a local floor row is never renamed).
    /// Returns how many rows were added.
    pub fn tombstone_from_worker(
        &mut self,
        hashes: &[[u8; 20]],
        worker: u32,
        at: i64,
    ) -> Result<usize> {
        if hashes.is_empty() {
            return Ok(0);
        }
        let rule = format!("{WORKER_FLOOR_PREFIX}{worker}");
        let tx = crate::begin_write(&mut self.conn)?;
        let mut added = 0;
        {
            let mut ins = tx.prepare_cached(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (hash) DO NOTHING",
            )?;
            for h in hashes {
                let n = ins.execute(params![&h[..], rule, at])?;
                if n == 0 {
                    crate::size_drops::note_late_report(&tx, h, &rule, at)?;
                }
                added += n;
            }
        }
        tx.commit()?;
        Ok(added)
    }

    /// [`tombstone_from_worker`](Self::tombstone_from_worker), only for
    /// hashes the store has nothing under, nor under a hash paired with
    /// them: no stored torrent, no item awaiting verification and no
    /// import candidate. A row under a hold
    /// is something the main node judges itself; a worker's report never
    /// removes one. The checks and the writes are one write transaction,
    /// so no commit lands between them, and a failure part way writes
    /// nothing. Returns the rows added and the hashes skipped because the
    /// store has something under them (so a caller's in-memory hold on
    /// them can go).
    pub fn tombstone_from_worker_unless_stored(
        &mut self,
        hashes: &[[u8; 20]],
        worker: u32,
        at: i64,
    ) -> Result<(usize, Vec<[u8; 20]>)> {
        if hashes.is_empty() {
            return Ok((0, Vec::new()));
        }
        let rule = format!("{WORKER_FLOOR_PREFIX}{worker}");
        let tx = crate::begin_write(&mut self.conn)?;
        let (mut added, mut stored) = (0, Vec::new());
        {
            // What a hold's insert would otherwise take away (the
            // tombstone triggers): an unverified item or an import
            // candidate under the hash.
            let mut pending = tx.prepare_cached(
                "SELECT EXISTS (
                     SELECT 1 FROM unverified_items WHERE network = 0 AND key = ?1
                 ) OR EXISTS (
                     SELECT 1 FROM import_candidates WHERE hash = ?1
                         OR (hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = ?1)
                 )",
            )?;
            let mut ins = tx.prepare_cached(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (hash) DO NOTHING",
            )?;
            for h in hashes {
                // The hash and those paired with it: a hold on the hash
                // covers what's under them too ([`crate::pairs`]).
                let mut under = false;
                for p in crate::pairs::with_partners(&tx, std::slice::from_ref(h))? {
                    let awaiting: bool = pending.query_row([&p[..]], |r| r.get(0))?;
                    if awaiting || crate::find_any(&tx, std::iter::once(InfoHash(p)))?.is_some() {
                        under = true;
                        break;
                    }
                }
                if under {
                    stored.push(*h);
                    continue;
                }
                let n = ins.execute(params![&h[..], rule, at])?;
                if n == 0 {
                    crate::size_drops::note_late_report(&tx, h, &rule, at)?;
                }
                added += n;
            }
        }
        tx.commit()?;
        Ok((added, stored))
    }

    /// Deletes workers' floor reports written before `before` (Unix
    /// seconds); the caller sets how long a report holds its key. Only
    /// `worker-floor:` rows go; a local floor row, a list's or a user's is
    /// never touched. Returns each hash let go with the worker whose row
    /// it was (`None` for a rule whose id doesn't parse), for the caller
    /// to reconcile its in-memory state.
    pub fn expire_worker_floor(&mut self, before: i64) -> Result<Vec<([u8; 20], Option<u32>)>> {
        self.expire_worker_floor_with(before, |_| {})
    }

    /// [`expire_worker_floor`](Self::expire_worker_floor), with
    /// `before_commit` given the rows deleted inside the write transaction,
    /// before it commits: until then every other connection still reads
    /// those keys as held. If the commit fails nothing is deleted, though
    /// `before_commit` has run.
    pub fn expire_worker_floor_with(
        &mut self,
        before: i64,
        before_commit: impl FnOnce(&[([u8; 20], Option<u32>)]),
    ) -> Result<Vec<([u8; 20], Option<u32>)>> {
        let sql = format!(
            "DELETE FROM tombstones WHERE at < ?1 AND {} RETURNING hash, rule",
            worker_floor_sql("rule")
        );
        let tx = crate::begin_write(&mut self.conn)?;
        let gone: Vec<([u8; 20], Option<u32>)> = {
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(params![before], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (hash, rule) = row?;
                let worker = rule
                    .strip_prefix(WORKER_FLOOR_PREFIX)
                    .and_then(|id| id.parse::<u32>().ok());
                out.push((hash20(hash)?, worker));
            }
            out
        };
        // And those kept beside a drop or an entry's row, which holds on.
        tx.execute("DELETE FROM cs_drop_reports WHERE at < ?1", [before])?;
        before_commit(&gone);
        tx.commit()?;
        if !gone.is_empty() {
            self.scrub_wal();
        }
        Ok(gone)
    }

    /// Deletes one worker's floor reports (`worker-floor:<worker>`), for a
    /// revoke. Another worker's rows, and every local, list or user hold,
    /// are left alone. Returns the hashes let go, as
    /// [`expire_worker_floor`](Self::expire_worker_floor) does.
    pub fn purge_worker_floor(&mut self, worker: u32) -> Result<Vec<[u8; 20]>> {
        let rule = format!("{WORKER_FLOOR_PREFIX}{worker}");
        // In one transaction with those kept beside a drop or an entry's
        // row: a drop in between would keep one of them again.
        let tx = crate::begin_write(&mut self.conn)?;
        tx.execute("DELETE FROM cs_drop_reports WHERE rule = ?1", [&rule])?;
        let gone: Vec<[u8; 20]> = {
            let mut stmt = tx.prepare("DELETE FROM tombstones WHERE rule = ?1 RETURNING hash")?;
            let rows = stmt.query_map([&rule], |r| r.get::<_, Vec<u8>>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(hash20(row?)?);
            }
            out
        };
        tx.commit()?;
        if !gone.is_empty() {
            self.scrub_wal();
        }
        Ok(gone)
    }

    /// Releases a held hash (removes its tombstone or quarantine row), so
    /// it can be fetched again. Returns whether a row was removed. A
    /// worker's floor report is never removed, so a hash with one stays
    /// held even when its quarantine row goes and this returns `true`
    /// ([`Store::held_among`] tells).
    ///
    /// The copy of the hold a hash paired with it was given
    /// ([`crate::pairs`]) goes with it, in the same transaction.
    pub fn release(&mut self, hash: &[u8; 20]) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let tomb = crate::pairs::rows_of(
            &tx,
            "tombstones",
            hash,
            &format!("NOT {}", worker_floor_sql("rule")),
        )?;
        let quar = crate::pairs::rows_of(&tx, "quarantine", hash, "true")?;
        let n = tx.execute(&release_tombstone_sql(), [&hash[..]])?
            + tx.execute("DELETE FROM quarantine WHERE hash = ?1", [&hash[..]])?;
        let gone = crate::pairs::release_copies(&tx, "tombstones", hash, &tomb)?;
        crate::pairs::release_copies(&tx, "quarantine", hash, &quar)?;
        uncover_released(&tx, hash, &gone, &tomb)?;
        if pair_released(&tx, &[&tomb, &quar])? {
            crate::pair_use::forget(&tx, std::slice::from_ref(hash))?;
        }
        tx.commit()?;
        if n > 0 {
            self.scrub_wal();
        }
        Ok(n > 0)
    }

    /// Deletes stored torrents with any of these swarm hashes, and logs
    /// them so the search indexer drops their documents (§20.5.2: abuse
    /// material reported or confirmed after it was stored). Returns the
    /// deleted ids. Ids are never reused, so hot-column slots left behind
    /// are never read again.
    pub fn delete_torrents(&mut self, hashes: &[[u8; 20]]) -> Result<Vec<i64>> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut ids = Vec::new();
        // Every stored torrent under each hash or a hash paired with it,
        // as either of its own.
        for h in &crate::pairs::with_partners(&tx, hashes)? {
            for id in crate::all_by_hash(&tx, h)? {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        {
            // Cached: the delete carries Insights' trigger, which SQLite
            // would otherwise compile again for every row.
            let mut delete = tx.prepare_cached("DELETE FROM torrents WHERE id = ?1")?;
            let mut log = tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
            let mut gone = Vec::new();
            for id in &ids {
                gone.extend(crate::pair_use::hashes_of(&tx, *id)?);
                delete.execute([id])?;
                log.execute([id])?;
            }
            crate::pair_use::forget(&tx, &gone)?;
        }
        tx.commit()?;
        if !ids.is_empty() {
            self.scrub_wal();
        }
        Ok(ids)
    }

    /// The quarantine, newest first.
    pub fn quarantined(&self, limit: usize) -> Result<Vec<Quarantined>> {
        self.quarantined_before(None, limit)
    }

    /// The quarantine, newest first, after the row at `before`
    /// (`(at, hash)`, exclusive): one page of the review queue.
    pub fn quarantined_before(
        &self,
        before: Option<(i64, [u8; 20])>,
        limit: usize,
    ) -> Result<Vec<Quarantined>> {
        let (at, hash) = before.map_or((i64::MAX, None), |(at, h)| (at, Some(h.to_vec())));
        let mut stmt = self.conn.prepare_cached(
            "SELECT hash, rule, sealed, at, expires_at, listed FROM quarantine
             WHERE ?1 IS NULL OR at < ?2 OR (at = ?2 AND hash > ?1)
             ORDER BY at DESC, hash LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![hash, at, limit as i64], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (hash, rule, sealed, at, expires_at, listed) = row?;
            let (rule, adult_hold) = split_rule(rule);
            out.push(Quarantined {
                hash: hash20(hash)?,
                rule,
                sealed,
                at,
                expires_at,
                adult_hold,
                listed,
            });
        }
        Ok(out)
    }

    /// Ends expired quarantine and removes filter hits older than
    /// `hits_before`. An expired quarantine is released (its hash becomes
    /// fetchable again), except an adult hold, which becomes a tombstone:
    /// its sealed name goes, its hash stays refused (§20.9). A hash that's
    /// also tombstoned isn't released: the tombstone refuses it. A
    /// kept hold ([`KEPT_RULES`]) stays held, and only its sealed name goes
    /// (§2.16): it keeps its hash, rule, times and payload signature.
    /// Returns the released hashes, with those paired with one, and how
    /// many hits were removed.
    pub fn purge_filter(&mut self, now: i64, hits_before: i64) -> Result<(Vec<[u8; 20]>, usize)> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut expired = Vec::new();
        let mut ended: Vec<([u8; 20], String)> = Vec::new();
        {
            let mut stmt = tx.prepare(&expiring_sql())?;
            for row in stmt.query_map(params![now], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get(1)?)))? {
                let (h, rule) = row?;
                ended.push((hash20(h)?, rule));
            }
        }
        {
            let mut stmt = tx.prepare(&format!(
                "SELECT hash FROM quarantine
                 WHERE expires_at <= ?1 AND substr(rule, -length(?2)) != ?2
                   AND NOT {}
                   AND hash NOT IN (SELECT hash FROM tombstones)",
                kept_hold_sql("rule")
            ))?;
            let adult = ADULT_HOLD;
            for row in stmt.query_map(params![now, adult], |r| r.get::<_, Vec<u8>>(0))? {
                expired.push(hash20(row?)?);
            }
            // The adult mark is the one hold filtering can't rebuild (the
            // correction went with the torrent), so it replaces another
            // rule's tombstone, a worker's floor report included (that
            // lasts only its hold time); a local floor row stays, except a
            // drop by sizes that records its cause ([`adult_over_drop_sql`]).
            tx.execute(
                &format!(
                    "INSERT INTO tombstones (hash, rule, at, listed)
                     SELECT hash, rule, at, listed FROM quarantine
                     WHERE expires_at <= ?1 AND substr(rule, -length(?2)) = ?2 AND NOT {}
                     ON CONFLICT (hash) DO UPDATE SET rule = excluded.rule, at = excluded.at,
                         listed = excluded.listed
                     WHERE NOT {} OR {}",
                    kept_hold_sql("rule"),
                    local_floor_sql("tombstones.rule"),
                    adult_over_drop_sql(
                        "excluded.rule",
                        "tombstones.rule",
                        "tombstones.hash",
                        true
                    )
                ),
                params![now, adult],
            )?;
        }
        tx.execute(
            &format!(
                "DELETE FROM quarantine WHERE expires_at <= ?1 AND NOT {}",
                kept_hold_sql("rule")
            ),
            [now],
        )?;
        tx.execute(&expire_kept_names_sql(), [now])?;
        // With those paired with one, which the hold covered: read before a
        // pair goes.
        expired.extend(crate::pairs::outside(&tx, &expired)?);
        crate::pair_use::hold_ended(&tx, ended.iter().map(|(h, r)| (*h, r.as_str())))?;
        let hits = tx.execute("DELETE FROM filter_hits WHERE at < ?1", [hits_before])?;
        tx.commit()?;
        // Every purge scrubs (hourly on the writer), not only one that
        // deleted something: it retries a scrub that was busy on any
        // connection, since they share the WAL.
        self.scrub_wal();
        Ok((expired, hits))
    }

    /// Releases everything `rules` hold (quarantine and tombstones), so it
    /// can be fetched again: the rules stopped applying. Deletes in
    /// transactions of up to [`MARK_CHUNK`](crate::MARK_CHUNK) rows, so
    /// ingest isn't kept waiting, and calls `released` after each with the
    /// hashes no longer held by anything (another rule may still hold
    /// one, as may what the row covered, [`crate::size_drops::uncover`])
    /// and those paired with one, whose pair may be gone by then.
    /// Returns how many were released.
    pub fn release_rules(
        &mut self,
        rules: &[String],
        mut released: impl FnMut(&[[u8; 20]]),
    ) -> Result<usize> {
        let mut total = 0;
        let mut deleted_any = false;
        // A worker's floor report isn't released by rule here: only its
        // expiry or its worker's revoke removes it. Nor is a kept hold:
        // only `release`.
        for rule in rules
            .iter()
            .filter(|r| !r.starts_with(WORKER_FLOOR_PREFIX) && !is_kept_hold(r))
        {
            for table in ["quarantine", "tombstones"] {
                loop {
                    let tx = crate::begin_write(&mut self.conn)?;
                    let mut deleted = Vec::new();
                    {
                        let mut stmt = tx.prepare_cached(&format!(
                            "DELETE FROM {table} WHERE hash IN (
                                 SELECT hash FROM {table} WHERE rule IN (?1, ?2) LIMIT ?3
                             ) RETURNING hash, coalesce(at, 0)"
                        ))?;
                        let rows = stmt.query_map(
                            params![rule, held_rule(rule, true), crate::MARK_CHUNK as i64],
                            |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?)),
                        )?;
                        for row in rows {
                            let (h, at) = row?;
                            deleted.push((hash20(h)?, at));
                        }
                    }
                    if table == "tombstones" {
                        let sizes = rule != crate::size_drops::RULE;
                        for (h, at) in &deleted {
                            crate::size_drops::uncover(&tx, h, *at, sizes)?;
                        }
                    }
                    let mut free = Vec::with_capacity(deleted.len());
                    for (h, _) in &deleted {
                        // Free only once no hold covers it or its partner.
                        if !crate::pairs::row_held(&tx, h)? {
                            free.push(*h);
                        }
                    }
                    total += free.len();
                    // With the hashes paired with them, read before a pair
                    // goes: the hold covered those too.
                    free.extend(crate::pairs::outside(&tx, &free)?);
                    crate::pair_use::hold_ended(
                        &tx,
                        deleted.iter().map(|(h, _)| (*h, rule.as_str())),
                    )?;
                    tx.commit()?;
                    deleted_any |= !deleted.is_empty();
                    released(&free);
                    if deleted.len() < crate::MARK_CHUNK {
                        break;
                    }
                }
            }
        }
        if deleted_any || self.scrub_pending {
            self.scrub_wal();
        }
        Ok(total)
    }

    /// Every hash `rule` holds, adult holds included: the quarantined and
    /// the tombstoned ones. A scan, as `rule` has no index (§20.7).
    pub fn held_by_rule(&self, rule: &str) -> Result<RuleHolds> {
        let mut out = (Vec::new(), Vec::new());
        for (table, into) in [("quarantine", &mut out.0), ("tombstones", &mut out.1)] {
            let mut stmt = self
                .conn
                .prepare_cached(&format!("SELECT hash FROM {table} WHERE rule IN (?1, ?2)"))?;
            let rows = stmt.query_map(params![rule, held_rule(rule, true)], |r| {
                r.get::<_, Vec<u8>>(0)
            })?;
            for h in rows {
                into.push(hash20(h?)?);
            }
        }
        Ok(out)
    }

    /// Releases what `rule` holds of `hashes` only, quarantine and
    /// tombstones: a list version that no longer lists them. A hold by
    /// another rule stays. Deletes in transactions of up to
    /// [`MARK_CHUNK`](crate::MARK_CHUNK) hashes and calls `released`
    /// after each with the hashes no longer held by anything. Returns how
    /// many were released.
    pub fn release_rule_hashes(
        &mut self,
        rule: &str,
        hashes: &[[u8; 20]],
        mut released: impl FnMut(&[[u8; 20]]),
    ) -> Result<usize> {
        // As `release_rules`: a worker's floor report isn't released by
        // rule here, nor a kept hold.
        if rule.starts_with(WORKER_FLOOR_PREFIX) || is_kept_hold(rule) {
            return Ok(0);
        }
        let adult = held_rule(rule, true);
        let mut total = 0;
        let mut deleted_any = false;
        for chunk in hashes.chunks(crate::MARK_CHUNK) {
            let tx = crate::begin_write(&mut self.conn)?;
            let mut free = Vec::new();
            let mut seen = std::collections::HashSet::new();
            {
                let mut del = [
                    tx.prepare_cached(
                        "DELETE FROM quarantine WHERE hash = ?1 AND rule IN (?2, ?3)",
                    )?,
                    tx.prepare_cached(
                        "DELETE FROM tombstones WHERE hash = ?1 AND rule IN (?2, ?3)",
                    )?,
                ];
                for h in chunk {
                    // The rule's rows under `h`, whose copies under its
                    // partners go with them.
                    let mine = |table| -> Result<Vec<crate::pairs::RowKey>> {
                        Ok(crate::pairs::rows_of(&tx, table, h, "true")?
                            .into_iter()
                            .filter(|(r, _)| r == rule || *r == adult)
                            .collect())
                    };
                    let (quar, tomb) = (mine("quarantine")?, mine("tombstones")?);
                    let mut n = 0;
                    for d in &mut del {
                        n += d.execute(params![&h[..], rule, adult])?;
                    }
                    if n > 0 {
                        deleted_any = true;
                        let mut gone = vec![*h];
                        gone.extend(crate::pairs::release_copies(&tx, "quarantine", h, &quar)?);
                        let copies = crate::pairs::release_copies(&tx, "tombstones", h, &tomb)?;
                        uncover_released(&tx, h, &copies, &tomb)?;
                        gone.extend(copies);
                        for g in gone {
                            if !seen.contains(&g) && !crate::pairs::row_held(&tx, &g)? {
                                seen.insert(g);
                                free.push(g);
                            }
                        }
                    }
                }
            }
            tx.commit()?;
            released(&free);
            total += free.len();
        }
        if deleted_any || self.scrub_pending {
            self.scrub_wal();
        }
        Ok(total)
    }

    /// After deleting sealed names or torrents: secure_delete zeroes the
    /// freed pages in the main file, but the WAL still holds the frames
    /// written when the rows went in, until it's checkpointed and
    /// truncated (owner decision: deleted data is overwritten).
    ///
    /// A PASSIVE checkpoint first copies the frames back without taking
    /// the write lock. The TRUNCATE that follows needs that lock and every
    /// reader to be done with the WAL, so it waits at most
    /// [`SCRUB_WAIT`] instead of the store's 5 s busy timeout: a write on
    /// another connection (an ingest batch) waits for the lock meanwhile,
    /// and its writes begin IMMEDIATE ([`begin_write`](crate::begin_write))
    /// so that wait is the busy timeout, not an instant SQLITE_BUSY.
    ///
    /// Best effort, and it never fails the delete that already committed.
    /// A busy reader, a writer on another connection or an I/O error sets
    /// `scrub_pending`, and the next delete on this connection tries again.
    /// So does the writer's hourly [`purge_filter`](Store::purge_filter),
    /// which scrubs every time: the WAL is shared, so that covers deletes
    /// made on any connection. The shutdown checkpoint truncates it too.
    /// A no-op for an in-memory store.
    pub(crate) fn scrub_wal(&mut self) {
        // Nor does a panic in it (a bug) fail what already committed.
        let scrub = std::panic::AssertUnwindSafe(|| self.try_scrub_wal());
        let done = std::panic::catch_unwind(scrub).unwrap_or(false);
        let _ = self.conn.busy_timeout(crate::schema::BUSY_TIMEOUT);
        self.scrub_pending = !done;
    }

    /// Whether nothing is left in the WAL.
    fn try_scrub_wal(&self) -> bool {
        #[cfg(test)]
        crate::tests::panic_where("scrub");
        let _ = self
            .conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
        let _ = self.conn.busy_timeout(SCRUB_WAIT);
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                r.get::<_, i64>(0)
            })
            .is_ok_and(|busy| busy == 0)
    }

    /// [`release`](Store::release) for many hashes in one transaction,
    /// with one WAL scrub at the end rather than one per hash. Returns,
    /// per hash, whether a row was removed (a hash a worker's floor report
    /// holds stays held, as with `release`, and so does one a kept rule
    /// holds, [`KEPT_RULES`], or one a payload signature on the floor
    /// dropped ([`crate::size_drops`]), which only `release` lifts).
    pub fn release_many(&mut self, hashes: &[[u8; 20]]) -> Result<Vec<bool>> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut had = Vec::with_capacity(hashes.len());
        let mut ended = Vec::new();
        {
            let mut tomb = tx.prepare_cached(&release_tombstone_sql())?;
            // A kept hold is lifted only by its own release (`release`),
            // which shows its warning: never as part of a batch by hash.
            let mut quar = tx.prepare_cached(&format!(
                "DELETE FROM quarantine WHERE hash = ?1 AND NOT {}",
                kept_hold_sql("rule")
            ))?;
            let keep = format!("NOT {}", kept_hold_sql("rule"));
            let not_worker = format!("NOT {}", worker_floor_sql("rule"));
            for h in hashes {
                let rows = (
                    crate::pairs::rows_of(&tx, "tombstones", h, &not_worker)?,
                    crate::pairs::rows_of(&tx, "quarantine", h, &keep)?,
                );
                had.push(tomb.execute([&h[..]])? + quar.execute([&h[..]])? > 0);
                // The copies its partners were given go with it.
                let gone = crate::pairs::release_copies(&tx, "tombstones", h, &rows.0)?;
                crate::pairs::release_copies(&tx, "quarantine", h, &rows.1)?;
                for (_, at) in &rows.0 {
                    for g in std::iter::once(h).chain(&gone) {
                        crate::size_drops::uncover(&tx, g, *at, true)?;
                    }
                }
                if pair_released(&tx, &[&rows.0, &rows.1])? {
                    ended.push(*h);
                }
            }
        }
        crate::pair_use::forget(&tx, &ended)?;
        tx.commit()?;
        if had.iter().any(|&h| h) {
            self.scrub_wal();
        }
        Ok(had)
    }

    /// Per hash, whether a tombstone or quarantine row holds it, or
    /// any hold holds a hash paired with it ([`crate::pairs`]): what the
    /// writer and the releases ask under `HeldSet`'s lock, so intake's set
    /// follows the store exactly (`2026-10-31-B-held-exact.md`). Read in
    /// one transaction (the caller's, when one is open).
    pub fn held_among(&self, hashes: &[[u8; 20]]) -> Result<Vec<bool>> {
        let tx = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        let mut synced = false;
        let mut out = Vec::with_capacity(hashes.len());
        {
            let mut own = self.conn.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM tombstones WHERE hash = ?1)
                     OR EXISTS (SELECT 1 FROM quarantine WHERE hash = ?1)",
            )?;
            for h in hashes {
                let mut held = own.query_row([&h[..]], |r| r.get::<_, bool>(0))?;
                if !held {
                    for p in crate::pairs::partners(&self.conn, h)? {
                        // The floor-marked lists' copy, only once a partner
                        // needs it.
                        if !synced {
                            crate::floor::sync_lists(&self.conn)?;
                            synced = true;
                        }
                        if crate::pairs::hold_of(&self.conn, &p)?.is_some() {
                            held = true;
                            break;
                        }
                    }
                }
                out.push(held);
            }
        }
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(out)
    }

    /// Every hash paired with a held one (a floor entry, what floor-marked
    /// lists hold, a tombstone or quarantine) that isn't held itself: what
    /// intake refuses besides the holds, from a start.
    pub fn held_partners(&self) -> Result<Vec<[u8; 20]>> {
        let tx = self.conn.unchecked_transaction()?;
        crate::floor::sync_lists(&tx)?;
        // From the held hashes, through the pairs' indexes on either side.
        let out = tx
            .prepare(
                "WITH held (h) AS MATERIALIZED (
                     SELECT hash FROM tombstones UNION SELECT hash FROM quarantine
                     UNION SELECT hash FROM cs_hashes UNION SELECT hash FROM temp.floor_lists
                 )
                 SELECT DISTINCT p FROM (
                     SELECT pair_open(held.h, s.sealed) AS p
                     FROM held CROSS JOIN swarm_pair_keys s ON s.k = pair_k(held.h)
                 )
                 WHERE p NOT IN held",
            )?
            .query_map([], |r| r.get::<_, Vec<u8>>(0))?
            .filter_map(|h| h.map(|h| <[u8; 20]>::try_from(h).ok()).transpose())
            .collect::<rusqlite::Result<Vec<_>>>()?;
        tx.commit()?;
        Ok(out)
    }

    /// How many hashes each rule holds: `(rule, quarantined, tombstoned)`.
    pub fn held_counts(&self) -> Result<Vec<(String, usize, usize)>> {
        let mut by_rule: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
        for (i, table) in ["quarantine", "tombstones"].into_iter().enumerate() {
            let mut stmt = self
                .conn
                .prepare_cached(&format!("SELECT rule, count(*) FROM {table} GROUP BY rule"))?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (rule, n) = row?;
                let e = by_rule.entry(split_rule(rule).0).or_default();
                if i == 0 {
                    e.0 += n as usize;
                } else {
                    e.1 += n as usize;
                }
            }
        }
        Ok(by_rule.into_iter().map(|(r, (q, t))| (r, q, t)).collect())
    }

    /// Filter decisions since `since`, per rule and action code.
    pub fn hit_counts(&self, since: i64) -> Result<Vec<(String, u8, i64)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT rule, action, count(*) FROM filter_hits WHERE at >= ?1
             GROUP BY rule, action ORDER BY rule, action",
        )?;
        let rows = stmt.query_map([since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Tombstones, newest first.
    pub fn tombstones(&self, limit: usize) -> Result<Vec<Tombstone>> {
        self.tombstones_before(None, false, limit)
    }

    /// Tombstones, newest first, after the one at `before` (`(at, hash)`,
    /// exclusive): one page. With `adult`, only adult holds.
    pub fn tombstones_before(
        &self,
        before: Option<(i64, [u8; 20])>,
        adult: bool,
        limit: usize,
    ) -> Result<Vec<Tombstone>> {
        let sql = "SELECT hash, rule, at, listed FROM tombstones
             WHERE (?1 IS NULL OR at < ?2 OR (at = ?2 AND hash > ?1))
               AND (NOT ?4 OR substr(rule, -length(?5)) = ?5)
             ORDER BY at DESC, hash LIMIT ?3";
        let hash = before.map(|(_, h)| h.to_vec());
        let at = before.map_or(i64::MAX, |(at, _)| at);
        self.tombstone_page(sql, params![hash, at, limit as i64, adult, ADULT_HOLD])
    }

    /// The child-safety core's drops that read a source's listing
    /// ([`LISTED`]), newest first, after `before`: one page.
    pub fn listed_drops(
        &self,
        before: Option<(i64, [u8; 20])>,
        limit: usize,
    ) -> Result<Vec<Tombstone>> {
        let (at, hash) = before.map_or((i64::MAX, Vec::new()), |(at, h)| (at, h.to_vec()));
        self.tombstone_page(&listed_drops_sql(), params![hash, at, limit as i64])
    }

    /// How many drops [`Store::listed_drops`] lists, and how many of them
    /// are adult holds.
    pub fn listed_drop_count(&self) -> Result<(u64, u64)> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT count(*), coalesce(sum(substr(rule, -length(?1)) = ?1), 0)
                 FROM tombstones WHERE {LISTED_DROP}"
            ))?
            .query_row([ADULT_HOLD], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))
            })?)
    }

    fn tombstone_page(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Tombstone>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let rows = stmt.query_map(args, |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (h, rule, at, listed) = row?;
            let (rule, adult_hold) = split_rule(rule);
            out.push(Tombstone {
                hash: hash20(h)?,
                rule,
                at,
                adult_hold,
                listed,
            });
        }
        Ok(out)
    }

    /// The rule `hash` is quarantined under, as stored (an adult hold's
    /// with its suffix), if it's quarantined.
    pub fn quarantine_rule(&self, hash: &[u8; 20]) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT rule FROM quarantine WHERE hash = ?1",
                [&hash[..]],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// `hash`'s quarantine row, by its key, if it's quarantined.
    pub fn quarantine_row(&self, hash: &[u8; 20]) -> Result<Option<Quarantined>> {
        let row = self
            .conn
            .prepare_cached(
                "SELECT rule, sealed, at, expires_at, listed FROM quarantine WHERE hash = ?1",
            )?
            .query_row([&hash[..]], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<Vec<u8>>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get(4)?,
                ))
            })
            .optional()?;
        Ok(row.map(|(rule, sealed, at, expires_at, listed)| {
            let (rule, adult_hold) = split_rule(rule);
            Quarantined {
                hash: *hash,
                rule,
                sealed,
                at,
                expires_at,
                adult_hold,
                listed,
            }
        }))
    }

    /// `hash`'s tombstone, by its key, if it's tombstoned.
    pub fn tombstone_row(&self, hash: &[u8; 20]) -> Result<Option<Tombstone>> {
        let row = self
            .conn
            .prepare_cached("SELECT rule, at, listed FROM tombstones WHERE hash = ?1")?
            .query_row([&hash[..]], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get(2)?))
            })
            .optional()?;
        Ok(row.map(|(rule, at, listed)| {
            let (rule, adult_hold) = split_rule(rule);
            Tombstone {
                hash: *hash,
                rule,
                at,
                adult_hold,
                listed,
            }
        }))
    }

    /// How many of the distinct hashes in `hashes` are tombstoned, each
    /// looked up by its key.
    pub fn tombstones_among(&self, hashes: &[[u8; 20]]) -> Result<usize> {
        let distinct: std::collections::BTreeSet<&[u8; 20]> = hashes.iter().collect();
        let mut stmt = self
            .conn
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM tombstones WHERE hash = ?1)")?;
        let mut n = 0;
        for h in distinct {
            if stmt.query_row([&h[..]], |r| r.get::<_, bool>(0))? {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Every row in quarantine, counted.
    pub fn quarantine_count(&self) -> Result<usize> {
        let n: i64 = self
            .conn
            .query_row("SELECT count(*) FROM quarantine", [], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// Whether `hash` is held (quarantined or tombstoned) as an adult hold.
    pub fn adult_hold(&self, hash: &[u8; 20]) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM quarantine WHERE hash = ?1 AND substr(rule, -length(?2)) = ?2
                 UNION ALL
                 SELECT 1 FROM tombstones WHERE hash = ?1 AND substr(rule, -length(?2)) = ?2",
                params![&hash[..], ADULT_HOLD],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// `rule`'s quarantine made in `since..=until`, oldest first, after the
    /// `(at, hash)` cursor `after`: what a rule's stand-in made while its
    /// row couldn't be read (docs/decisions/2026-11-02-F-filter-standin-undo.md).
    /// A stand-in never holds as an adult hold.
    pub fn quarantine_between(
        &self,
        rule: &str,
        (since, until): (i64, i64),
        after: Option<(i64, [u8; 20])>,
        limit: usize,
    ) -> Result<Vec<HoldRow>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT hash, at, sealed FROM quarantine
             WHERE rule = ?1 AND at >= ?2 AND at <= ?3 AND (at, hash) > (?4, ?5)
             ORDER BY at, hash LIMIT ?6",
        )?;
        let (at, hash) = after.unwrap_or((i64::MIN, [0; 20]));
        let rows = stmt.query_map(
            params![rule, since, until, at, &hash[..], limit as i64],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                ))
            },
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (hash, at, sealed) = row?;
            out.push(HoldRow {
                hash: hash20(hash)?,
                rule: rule.to_owned(),
                at,
                sealed,
            });
        }
        Ok(out)
    }

    /// The hashes adult holds made in `since..=until` hold, in quarantine
    /// or as tombstones.
    pub fn adult_holds_between(&self, (since, until): (i64, i64)) -> Result<Vec<[u8; 20]>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT hash FROM (
                 SELECT hash, rule, at FROM quarantine
                 UNION ALL SELECT hash, rule, at FROM tombstones
             ) WHERE at >= ?1 AND at <= ?2 AND substr(rule, -length(?3)) = ?3",
        )?;
        let rows = stmt.query_map(params![since, until, ADULT_HOLD], |r| {
            r.get::<_, Vec<u8>>(0)
        })?;
        rows.map(|h| hash20(h?)).collect()
    }

    /// How many of `rule`'s tombstones were made in `since..=until`.
    pub fn tombstones_between(&self, rule: &str, (since, until): (i64, i64)) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT count(*) FROM tombstones WHERE rule = ?1 AND at >= ?2 AND at <= ?3",
            params![rule, since, until],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// How many torrents `rule` applied `action` to (not in shadow mode)
    /// in `since..=until`, as `filter_hits` still records them.
    pub fn hits_between(
        &self,
        rule: &str,
        action: u8,
        (since, until): (i64, i64),
    ) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT count(DISTINCT hash) FROM filter_hits
             WHERE rule = ?1 AND action = ?2 AND at >= ?3 AND at <= ?4",
            params![rule, action, since, until],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Releases these quarantine rows if each is still as read: a row a
    /// writer has replaced since (another rule, a newer time) stays, and
    /// so does a kept hold ([`KEPT_RULES`]), which only `release` lifts.
    /// One transaction. Returns the hashes nothing holds any more, for
    /// intake.
    pub fn release_rows(&mut self, rows: &[HoldRow]) -> Result<Vec<[u8; 20]>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let tx = crate::begin_write(&mut self.conn)?;
        let mut free = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut ended = Vec::new();
        {
            let mut del = tx.prepare_cached(&format!(
                "DELETE FROM quarantine WHERE hash = ?1 AND rule = ?2 AND at = ?3 AND NOT {}",
                kept_hold_sql("rule")
            ))?;
            for r in rows {
                if del.execute(params![&r.hash[..], r.rule, r.at])? > 0 {
                    // Its copies under the hashes paired with it go too.
                    let mut gone = vec![r.hash];
                    gone.extend(crate::pairs::release_copies(
                        &tx,
                        "quarantine",
                        &r.hash,
                        &[(r.rule.clone(), r.at)],
                    )?);
                    for g in gone {
                        if !seen.contains(&g) && !crate::pairs::row_held(&tx, &g)? {
                            seen.insert(g);
                            free.push(g);
                        }
                    }
                    ended.push((r.hash, r.rule.as_str()));
                }
            }
        }
        crate::pair_use::hold_ended(&tx, ended)?;
        tx.commit()?;
        self.scrub_wal();
        Ok(free)
    }

    /// The newest applied filter hit on `hash` (not a shadow one), if
    /// `filter_hits` still holds one ([`Store::latest_hits`]).
    pub fn latest_hit(&self, hash: &[u8; 20]) -> Result<Option<FilterHit>> {
        Ok(self.latest_hits(std::slice::from_ref(hash))?.remove(hash))
    }

    /// The newest applied filter hit (not a shadow one) on each of
    /// `hashes` that `filter_hits` still holds one for: the decision
    /// ingest last recorded, under the torrent's first swarm hash. There's
    /// no index on `hash`, so each chunk of [`LATEST_HITS_CHUNK`] hashes
    /// is one scan of the table: for rare paths (SP-4's release hook and
    /// Undo, RP-5), never ingest.
    pub fn latest_hits(
        &self,
        hashes: &[[u8; 20]],
    ) -> Result<std::collections::HashMap<[u8; 20], FilterHit>> {
        let mut out: std::collections::HashMap<[u8; 20], (i64, FilterHit)> =
            std::collections::HashMap::new();
        let mut wanted: Vec<&[u8; 20]> = hashes.iter().collect();
        wanted.sort_unstable();
        wanted.dedup();
        for chunk in wanted.chunks(LATEST_HITS_CHUNK) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT hash, rule, action, at, evidence, id FROM filter_hits
                 WHERE action & {SHADOW} = 0 AND hash IN ({marks})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(
                rusqlite::params_from_iter(chunk.iter().map(|h| &h[..])),
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u8>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Vec<u8>>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )?;
            for row in rows {
                let (h, rule, action, at, evidence, id) = row?;
                let hash = hash20(h)?;
                let newer = out
                    .get(&hash)
                    .is_none_or(|(old_id, old)| (at, id) > (old.at, *old_id));
                if newer {
                    out.insert(
                        hash,
                        (
                            id,
                            FilterHit {
                                hash,
                                rule,
                                action,
                                at,
                                evidence,
                            },
                        ),
                    );
                }
            }
        }
        Ok(out.into_iter().map(|(h, (_, hit))| (h, hit)).collect())
    }

    /// Filter hits since `since`, oldest first.
    pub fn filter_hits(&self, since: i64) -> Result<Vec<FilterHit>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT hash, rule, action, at, evidence FROM filter_hits WHERE at >= ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([since], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (h, rule, action, at, evidence) = row?;
            out.push(FilterHit {
                hash: hash20(h)?,
                rule,
                action,
                at,
                evidence,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StoreConfig;

    /// A worker's report on a key the store has anything under (an item
    /// awaiting verification, an import candidate by either hash) leaves
    /// that row in place, journals no deletion, and holds nothing; a key
    /// with nothing under it is held.
    #[test]
    fn a_worker_report_leaves_unverified_and_import_rows_alone() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let v2 = format!("{}{}", "54".repeat(20), "00".repeat(12));
        s.conn
            .execute_batch(&format!(
                "INSERT OR IGNORE INTO sources (id, plugin, version, state, added_at)
                     VALUES (0, 'dht', '1', 0, 0);
                 INSERT INTO unverified_items (network, key, source_id, sources, flags, claims,
                     first_at, last_at) VALUES (0, x'{u}', 0, 1, 0, x'01000000000000', 0, 0);
                 INSERT INTO import_sources (id, adapter, dataset, schema_sig)
                     VALUES (1, 'magnetico', x'01', x'02');
                 INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase, control,
                     options, created_at, updated_at) VALUES (1, 1, 1, 1, 2, 0, x'', 0, 0);
                 INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
                     VALUES (x'{c}', 1, CAST('a' AS BLOB), 6, 0, 0);
                 INSERT INTO import_candidates (hash, hash_v2, job, name, missing, privacy, at)
                     VALUES (x'{d}', x'{v2}', 1, CAST('b' AS BLOB), 6, 0, 0);",
                u = "51".repeat(20),
                c = "52".repeat(20),
                d = "53".repeat(20),
            ))
            .unwrap();
        let count =
            |s: &Store, sql: &str| -> i64 { s.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        let keys = [[0x51; 20], [0x52; 20], [0x54; 20], [0x55; 20]];
        let (added, kept) = s.tombstone_from_worker_unless_stored(&keys, 7, 10).unwrap();
        assert_eq!((added, kept), (1, keys[..3].to_vec()));
        assert_eq!(count(&s, "SELECT count(*) FROM unverified_items"), 1);
        assert_eq!(count(&s, "SELECT count(*) FROM import_candidates"), 2);
        assert_eq!(count(&s, "SELECT count(*) FROM snapshot_deletions"), 0);
        assert_eq!(
            s.held_among(&keys).unwrap(),
            vec![false, false, false, true]
        );
    }

    /// The checks and the writes are one transaction: a write that fails
    /// part way leaves nothing written.
    #[test]
    fn a_worker_report_that_fails_part_way_writes_nothing() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.conn
            .execute_batch(&format!(
                "CREATE TEMP TRIGGER fail_second BEFORE INSERT ON main.tombstones
                     WHEN new.hash = x'{}' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                "62".repeat(20)
            ))
            .unwrap();
        assert!(
            s.tombstone_from_worker_unless_stored(&[[0x61; 20], [0x62; 20]], 7, 10)
                .is_err()
        );
        assert_eq!(
            s.held_among(&[[0x61; 20]]).unwrap(),
            vec![false],
            "rolled back"
        );
        s.conn
            .execute_batch("DROP TRIGGER temp.fail_second")
            .unwrap();
        assert_eq!(
            s.tombstone_from_worker_unless_stored(&[[0x61; 20], [0x62; 20]], 7, 10)
                .unwrap(),
            (2, vec![])
        );
    }

    /// Rows of other kinds, written as their own paths write them.
    fn put_row(s: &Store, hash: u8, rule: &str, at: i64) {
        s.conn
            .execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
                params![&[hash; 20][..], rule, at],
            )
            .unwrap();
    }

    fn rules(s: &Store) -> std::collections::BTreeMap<u8, String> {
        s.tombstones(100)
            .unwrap()
            .into_iter()
            .map(|t| (t.hash[0], t.rule))
            .collect()
    }

    /// The list of drops on a listing reads its own index, as it's asked.
    #[test]
    fn listed_drops_reads_its_index() {
        let s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let plan: String = s
            .conn
            .query_row(
                &format!("EXPLAIN QUERY PLAN {}", listed_drops_sql()),
                params![Vec::<u8>::new(), i64::MAX, 10],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan.contains("SEARCH") && plan.contains("COVERING INDEX tombstones_listed"),
            "{plan}"
        );
    }

    /// Expiry lets go of workers' reports older than the cutoff and
    /// nothing else: a newer report, a local floor row and a user's or a
    /// list's row stay.
    #[test]
    fn expiry_lets_go_of_old_worker_reports_only() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.tombstone_from_worker(&[[1; 20]], 7, 10).unwrap();
        s.tombstone_from_worker(&[[2; 20]], 7, 50).unwrap();
        put_row(&s, 3, "CS-1a", 1);
        put_row(&s, 4, "user", 1);
        put_row(&s, 5, "WORKER-FLOOR:7", 1);
        put_row(&s, 6, "worker-floor:x", 1);
        let mut gone = s.expire_worker_floor(20).unwrap();
        gone.sort();
        assert_eq!(gone, vec![([1; 20], Some(7)), ([6; 20], None)]);
        let left = rules(&s);
        assert!(!left.contains_key(&1));
        assert!(!left.contains_key(&6));
        assert_eq!(left[&2], "worker-floor:7");
        assert_eq!(left[&3], "CS-1a");
        assert_eq!(left[&4], "user");
        assert_eq!(left[&5], "WORKER-FLOOR:7", "the prefix is exact");
        assert_eq!(
            s.held_among(&[[1; 20], [2; 20]]).unwrap(),
            vec![false, true]
        );
        // Held again by the next report.
        s.tombstone_from_worker(&[[1; 20]], 8, 60).unwrap();
        assert_eq!(s.held_among(&[[1; 20]]).unwrap(), vec![true]);
    }

    /// Expiry's hook runs before its delete commits: another connection
    /// still reads the key as held then, and free after.
    #[test]
    fn expirys_hook_runs_before_the_delete_commits() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let mut s = Store::open(&db, StoreConfig::default()).unwrap();
        s.tombstone_from_worker(&[[1; 20]], 7, 10).unwrap();
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let mut seen = Vec::new();
        let gone = s
            .expire_worker_floor_with(20, |rows| {
                seen = rows.to_vec();
                assert_eq!(reader.held_among(&[[1; 20]]).unwrap(), vec![true]);
            })
            .unwrap();
        assert_eq!(seen, vec![([1; 20], Some(7))]);
        assert_eq!(gone, seen);
        assert_eq!(reader.held_among(&[[1; 20]]).unwrap(), vec![false]);
    }

    /// The main node's own judgement, as its writer records a floor hit:
    /// a tombstone under the rule, over anything a worker reported.
    fn judged(s: &mut Store, hash: [u8; 20], rule: &'static str, held: Held, at: i64) {
        let tx = s.conn.transaction().unwrap();
        let hashes = [hash];
        write(
            &tx,
            &[Filtered {
                hashes: &hashes,
                rule,
                action: 4,
                held: Some(held),
                sealed: None,
                evidence: &[],
                at,
                expires_at: at + 1_000_000,
                adult_hold: false,
            }],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    /// After a worker's report lapses, the key is held again when the main
    /// node's own judgement of its next fetch holds it, and stays so after
    /// any later lapse of worker reports.
    #[test]
    fn a_lapsed_report_is_held_again_by_the_main_nodes_judgement() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.tombstone_from_worker(&[[1; 20]], 7, 10).unwrap();
        assert_eq!(s.expire_worker_floor(11).unwrap(), vec![([1; 20], Some(7))]);
        assert_eq!(s.held_among(&[[1; 20]]).unwrap(), vec![false]);
        judged(&mut s, [1; 20], "CS-1a", Held::Tombstone, 20);
        assert_eq!(rules(&s)[&1], "CS-1a");
        assert!(s.expire_worker_floor(i64::MAX).unwrap().is_empty());
        assert_eq!(s.held_among(&[[1; 20]]).unwrap(), vec![true]);
    }

    /// A key a revoked worker reported that another source also holds
    /// stays held: a hold written over the report, or a quarantine row.
    #[test]
    fn a_key_also_held_by_another_source_stays_held_through_a_revoke() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.tombstone_from_worker(&[[1; 20], [2; 20], [3; 20]], 7, 10)
            .unwrap();
        judged(&mut s, [1; 20], "user", Held::Tombstone, 20);
        judged(&mut s, [2; 20], "CS-3", Held::Quarantine, 20);
        assert_eq!(s.purge_worker_floor(7).unwrap().len(), 2, "[2] and [3]");
        assert_eq!(
            s.held_among(&[[1; 20], [2; 20], [3; 20]]).unwrap(),
            vec![true, true, false]
        );
        assert_eq!(rules(&s)[&1], "user");
    }

    /// A purge removes one worker's reports: another worker's, the local
    /// floor's and a user's rows stay.
    #[test]
    fn a_purge_removes_only_that_workers_reports() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.tombstone_from_worker(&[[1; 20], [2; 20]], 7, 10).unwrap();
        s.tombstone_from_worker(&[[3; 20]], 8, 10).unwrap();
        s.tombstone_from_worker(&[[6; 20]], 70, 10).unwrap();
        put_row(&s, 4, "CS-8a", 1);
        put_row(&s, 5, "user", 1);
        assert_eq!(s.purge_worker_floor(7).unwrap().len(), 2);
        let left = rules(&s);
        assert!(!left.contains_key(&1) && !left.contains_key(&2));
        assert_eq!(left[&3], "worker-floor:8");
        assert_eq!(left[&6], "worker-floor:70", "not a prefix match");
        assert_eq!(left[&4], "CS-8a");
        assert_eq!(left[&5], "user");
        assert!(s.purge_worker_floor(7).unwrap().is_empty());
    }

    /// A worker's report holds only hashes not stored, checked and written
    /// in one transaction; a stored torrent is neither held nor touched.
    #[test]
    fn a_worker_report_holds_only_hashes_not_stored() {
        use lodestar_metainfo::Info;
        let raw = b"d6:lengthi1048576e4:name9:floor.bin12:piece lengthi262144e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
        let info = Info::parse(raw).unwrap();
        let key = info.v1.unwrap().0;
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.insert(&[crate::NewTorrent {
            info: &info,
            raw_info: Some(raw),
            discovered_at: 1,
            metadata_at: 1,
            extra_flags: 0,
            source: crate::SourceId::new(0).unwrap(),
        }])
        .unwrap();
        let (added, stored) = s
            .tombstone_from_worker_unless_stored(&[key, [6; 20]], 7, 10)
            .unwrap();
        assert_eq!((added, stored), (1, vec![key]));
        assert_eq!(s.held_among(&[key, [6; 20]]).unwrap(), vec![false, true]);
        assert!(s.find(&InfoHash(key)).unwrap().is_some(), "still stored");
        assert_eq!(
            s.tombstone_from_worker_unless_stored(&[], 7, 10).unwrap(),
            (0, vec![])
        );
    }

    /// The bounded read gives the list `files` gives within the bound,
    /// and refuses one past it in files, path bytes or segments.
    #[test]
    fn the_bounded_file_list_read_refuses_a_list_past_the_bound() {
        use lodestar_metainfo::Info;
        let raw = b"d5:filesld6:lengthi1e4:pathl1:a2:bbeed6:lengthi1e4:pathl3:ccceee4:name1:n12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
        let info = Info::parse(raw).unwrap();
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let id = s
            .insert(&[crate::NewTorrent {
                info: &info,
                raw_info: Some(raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: crate::SourceId::new(0).unwrap(),
            }])
            .unwrap()[0]
            .id();
        let wide = FilesBound {
            files: 100,
            path_bytes: 100,
            segments: 100,
            raw_bytes: 1 << 20,
        };
        assert_eq!(s.files_bounded(id, &wide).unwrap(), s.files(id).unwrap());
        for bound in [
            FilesBound { files: 1, ..wide },
            FilesBound {
                path_bytes: 2,
                ..wide
            },
            FilesBound {
                segments: 2,
                ..wide
            },
            FilesBound {
                raw_bytes: 4,
                ..wide
            },
        ] {
            assert!(s.files_bounded(id, &bound).is_err(), "{bound:?}");
        }
        assert_eq!(s.files_bounded(id + 1, &wide).unwrap(), None);
    }

    /// A path deeper than metainfo allows is refused before decoding,
    /// however few bytes it takes.
    #[test]
    fn the_bounded_file_list_read_refuses_a_deep_path() {
        use lodestar_metainfo::Info;
        let raw = b"d6:lengthi1e4:name1:n12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
        let info = Info::parse(raw).unwrap();
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let id = s
            .insert(&[crate::NewTorrent {
                info: &info,
                raw_info: Some(raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: crate::SourceId::new(0).unwrap(),
            }])
            .unwrap()[0]
            .id();
        // 300 nested directories with empty names, and one file.
        let dirs = 300u64;
        let mut blob = vec![1, 0, 0];
        let varint = |out: &mut Vec<u8>, mut v: u64| {
            while v >= 0x80 {
                out.push(v as u8 | 0x80);
                v >>= 7;
            }
            out.push(v as u8);
        };
        varint(&mut blob, dirs);
        varint(&mut blob, 1);
        for i in 0..dirs {
            varint(&mut blob, i);
        }
        blob.extend((0..dirs).map(|_| 0));
        varint(&mut blob, dirs);
        blob.extend([1, b'f', 1]);
        assert!(crate::filetree::decode(&blob).is_ok(), "a valid blob");
        s.conn
            .execute(
                "UPDATE torrent_files SET codec = 0, dict_id = NULL, data = ?2 WHERE torrent_id = ?1",
                params![id, blob],
            )
            .unwrap();
        let bound = FilesBound {
            files: 1_000,
            path_bytes: 1 << 20,
            segments: 1 << 20,
            raw_bytes: 1 << 20,
        };
        assert!(s.files_bounded(id, &bound).is_err());
        // And one past the bound in stored bytes isn't read.
        assert!(
            s.files_bounded(
                id,
                &FilesBound {
                    raw_bytes: 16,
                    ..bound
                }
            )
            .is_err()
        );
        // The store's own read refuses a list stored past what the largest
        // allowed list needs.
        s.conn
            .execute(
                "UPDATE torrent_files SET codec = 1, dict_id = NULL, data = zeroblob(?2)
                 WHERE torrent_id = ?1",
                params![id, crate::compress::MAX_STORED as i64 + 1],
            )
            .unwrap();
        assert!(matches!(s.files(id), Err(Error::FileListRefused)));
    }

    #[test]
    fn the_latest_hit_is_the_newest_applied_one() {
        let s = Store::open_in_memory(StoreConfig::default()).unwrap();
        assert_eq!(s.latest_hit(&[8; 20]).unwrap(), None);
        s.conn
            .execute(
                "INSERT INTO filter_hits (hash, rule, action, at, evidence)
                 VALUES (?1, 'SP-2', 2, 21, x''), (?1, 'SP-3', 1, 22, x''),
                        (?1, 'SP-4', 130, 23, x''), (?2, 'U-1', 2, 30, x'')",
                params![&[8u8; 20][..], &[9u8; 20][..]],
            )
            .unwrap();
        let h = s.latest_hit(&[8; 20]).unwrap().unwrap();
        assert_eq!(
            (h.rule.as_str(), h.action, h.at),
            ("SP-3", 1, 22),
            "not the shadow one"
        );
        assert_eq!(s.latest_hit(&[9; 20]).unwrap().unwrap().rule, "U-1");
    }

    /// Many hashes in one call, past a chunk: each hash's newest applied
    /// hit, by time and then by insertion, as written.
    #[test]
    fn latest_hits_in_chunks_find_each_hashs_newest_applied_hit() {
        let s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let hash = |i: u32| {
            let mut h = [0u8; 20];
            h[..4].copy_from_slice(&i.to_le_bytes());
            h
        };
        let n = LATEST_HITS_CHUNK as u32 * 2 + 7;
        let mut want: std::collections::HashMap<[u8; 20], (String, i64)> = Default::default();
        for i in 0..n {
            for (k, rule) in ["SP-2", "SP-3", "U-1"].iter().enumerate() {
                if (i + k as u32).is_multiple_of(3) {
                    continue;
                }
                let shadow = (i + k as u32).is_multiple_of(5);
                let at = i64::from((i * 7 + k as u32 * 3) % 4);
                s.conn
                    .execute(
                        "INSERT INTO filter_hits (hash, rule, action, at, evidence)
                         VALUES (?1, ?2, ?3, ?4, x'')",
                        params![&hash(i)[..], rule, if shadow { 0x82 } else { 2 }, at],
                    )
                    .unwrap();
                // Later inserts win a tie.
                if !shadow && want.get(&hash(i)).is_none_or(|(_, old)| at >= *old) {
                    want.insert(hash(i), ((*rule).to_owned(), at));
                }
            }
        }
        let all: Vec<[u8; 20]> = (0..n + 3).map(hash).collect();
        let got = s.latest_hits(&all).unwrap();
        assert!(got.len() > LATEST_HITS_CHUNK);
        assert_eq!(got.len(), want.len());
        for (h, (rule, at)) in &want {
            let hit = &got[h];
            assert_eq!((&hit.rule, hit.at), (rule, *at));
            assert_eq!(s.latest_hit(h).unwrap().as_ref(), Some(hit));
        }
    }

    /// A later quarantine never replaces a kept hold unless it's kept too;
    /// it replaces any other, as before.
    #[test]
    fn a_later_quarantine_leaves_a_kept_hold() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let [kept] = KEPT_RULES;
        let f = |rule, at, adult_hold| Filtered {
            hashes: &[[1; 20]],
            rule,
            action: 4,
            held: Some(Held::Quarantine),
            sealed: None,
            evidence: &[],
            at,
            expires_at: at + 10,
            adult_hold,
        };
        let rule = |s: &Store| -> (String, i64) {
            s.conn
                .query_row(
                    "SELECT rule, at FROM quarantine WHERE hash = ?1",
                    [&[1u8; 20][..]],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
        };
        let put = |s: &mut Store, row: Filtered<'_>| {
            let tx = s.conn.transaction().unwrap();
            write(&tx, &[row]).unwrap();
            tx.commit().unwrap();
        };
        put(&mut s, f("U-1", 10, false));
        put(&mut s, f(kept, 20, false));
        assert_eq!(rule(&s), (kept.to_owned(), 20), "a kept hold takes over");
        put(&mut s, f("U-1", 30, true));
        put(&mut s, f("CS-3", 40, false));
        assert_eq!(rule(&s), (kept.to_owned(), 20), "and nothing else does");
        put(&mut s, f(kept, 50, true));
        assert_eq!(rule(&s), (format!("{kept}+adult"), 50), "but a kept one");
        // The floor outranks a kept hold.
        let [floor, ..] = FLOOR_RULES;
        put(&mut s, f(floor, 60, false));
        assert_eq!(rule(&s), (floor.to_owned(), 60), "and the floor");
        // Which nothing but the floor replaces, a kept hold included.
        put(&mut s, f(kept, 70, false));
        put(&mut s, f("CS-3", 80, false));
        assert_eq!(rule(&s), (floor.to_owned(), 60), "the floor stays");
    }

    /// Of a core rule's hold and one of your rules' or lists', the core's
    /// stands whichever came first, until it's released itself.
    #[test]
    fn a_core_hold_stands_beside_your_rules() {
        for yours in ["U-1", "L-1"] {
            for order in [["CS-4a", yours], [yours, "CS-4a"]] {
                let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
                for (rule, at) in order.into_iter().zip([10, 20]) {
                    let tx = s.conn.transaction().unwrap();
                    let row = Filtered {
                        hashes: &[[1; 20]],
                        rule,
                        action: 4,
                        held: Some(Held::Quarantine),
                        sealed: None,
                        evidence: &[],
                        at,
                        expires_at: 100,
                        adult_hold: false,
                    };
                    write(&tx, &[row]).unwrap();
                    tx.commit().unwrap();
                }
                let mut freed = Vec::new();
                s.release_rules(&[yours.to_owned()], |h| freed.extend_from_slice(h))
                    .unwrap();
                assert_eq!(freed, Vec::<[u8; 20]>::new(), "{order:?}");
                assert_eq!(s.held_among(&[[1; 20]]).unwrap(), [true], "{order:?}");
                s.release_rules(&["CS-4a".to_owned()], |h| freed.extend_from_slice(h))
                    .unwrap();
                assert_eq!(freed, [[1; 20]], "{order:?}");
            }
        }
    }

    /// The firmer of two quarantines is kept, and the later of two alike,
    /// for every pair of kinds. The rank in SQL is [`hold_rank`]'s.
    #[test]
    fn the_firmer_quarantine_is_kept() {
        let kinds = [
            ("U-1", false),
            ("L-1", false),
            ("CS-4a", false),
            ("CS-5a", true),
            ("CS-5b", true),
            (KEPT_RULES[0], false),
            (KEPT_RULES[0], true),
            (FLOOR_RULES[0], false),
            ("worker-floor:7", false),
        ];
        for (before, was_adult) in kinds {
            for (after, adult) in kinds {
                let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
                let row = |rule: &'static str, at, adult_hold| Filtered {
                    hashes: &[[1; 20]],
                    rule,
                    action: 4,
                    held: Some(Held::Quarantine),
                    sealed: None,
                    evidence: &[],
                    at,
                    expires_at: at + 10,
                    adult_hold,
                };
                for r in [row(before, 10, was_adult), row(after, 20, adult)] {
                    let tx = s.conn.transaction().unwrap();
                    write(&tx, &[r]).unwrap();
                    tx.commit().unwrap();
                }
                let (first, second) = (held_rule(before, was_adult), held_rule(after, adult));
                let looser = hold_rank(&second) < hold_rank(&first);
                // Alike only within the core, or outside it.
                let core = |r: &str| r.starts_with(CORE_PREFIX);
                assert!(
                    hold_rank(&first) != hold_rank(&second)
                        || is_floor_hold(&first)
                        || core(&first) == core(&second),
                    "{first} {second}"
                );
                let sql = format!("SELECT rule, {} FROM quarantine", hold_rank_sql("rule"));
                let (rule, rank): (String, u8) = s
                    .conn
                    .query_row(&sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap();
                assert_eq!(
                    &rule,
                    if looser { &first } else { &second },
                    "{first} {second}"
                );
                assert_eq!(rank, hold_rank(&rule), "{rule}");
            }
        }
    }

    /// Of two tombstones the firmer rule is kept. A worker's floor report
    /// gives way to any.
    #[test]
    fn a_later_tombstone_keeps_the_firmer_rule() {
        let adult = held_rule("CS-5a", true);
        let floor = FLOOR_RULES[0];
        for (before, after, stands) in [
            (adult.as_str(), "U-1", adult.as_str()),
            (adult.as_str(), floor, floor),
            (floor, "U-1", floor),
            (floor, adult.as_str(), floor),
            ("U-1", "U-2", "U-2"),
            ("U-1", adult.as_str(), adult.as_str()),
            ("worker-floor:7", "U-1", "U-1"),
        ] {
            let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
            for (rule, at) in [(before, 10), (after, 20)] {
                let (rule, adult_hold) = split_rule(rule.to_owned());
                let row = Filtered {
                    hashes: &[[1; 20]],
                    rule: &rule,
                    action: 5,
                    held: Some(Held::Tombstone),
                    sealed: None,
                    evidence: &[],
                    at,
                    expires_at: 0,
                    adult_hold,
                };
                let tx = s.conn.transaction().unwrap();
                write(&tx, &[row]).unwrap();
                tx.commit().unwrap();
            }
            let row: (String, i64) = s
                .conn
                .query_row("SELECT rule, at FROM tombstones", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(row, (stands.to_owned(), 20), "{before} {after}");
        }
    }

    /// The adult-hold mark is a suffix on the stored rule id; reads strip
    /// it. Pinned because no migration records it (§20.7).
    #[test]
    fn the_adult_hold_mark_is_a_rule_suffix() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        fn f(hash: &[[u8; 20]], held: Held, adult_hold: bool) -> Filtered<'_> {
            Filtered {
                hashes: hash,
                rule: "CS-5a",
                action: 4,
                held: Some(held),
                sealed: None,
                evidence: &[],
                at: 10,
                expires_at: 20,
                adult_hold,
            }
        }
        let tx = s.conn.transaction().unwrap();
        write(
            &tx,
            &[
                f(&[[1; 20]], Held::Quarantine, true),
                f(&[[2; 20]], Held::Tombstone, true),
                f(&[[3; 20]], Held::Quarantine, false),
            ],
        )
        .unwrap();
        tx.commit().unwrap();
        let stored = |table: &str, h: u8| -> String {
            s.conn
                .query_row(
                    &format!("SELECT rule FROM {table} WHERE hash = ?1"),
                    [&[h; 20][..]],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(stored("quarantine", 1), "CS-5a+adult");
        assert_eq!(stored("tombstones", 2), "CS-5a+adult");
        assert_eq!(stored("quarantine", 3), "CS-5a");
        assert_eq!(split_rule("CS-5a+adult".into()), ("CS-5a".into(), true));
        assert_eq!(split_rule("U-12".into()), ("U-12".into(), false));
        let q = s.quarantined(10).unwrap();
        assert!(q.iter().all(|q| q.rule == "CS-5a"));
        assert!(s.adult_hold(&[1; 20]).unwrap() && s.adult_hold(&[2; 20]).unwrap());
        assert!(!s.adult_hold(&[3; 20]).unwrap());
        assert_eq!(s.held_counts().unwrap(), vec![("CS-5a".into(), 2, 1)]);
        let adult = s.tombstones_before(None, true, 10).unwrap();
        assert_eq!(adult.len(), 1);
        assert!(adult[0].adult_hold);
    }

    #[test]
    fn held_among_reads_both_tables() {
        let mut s = Store::open_in_memory(crate::StoreConfig::default()).unwrap();
        let tx = s.conn.transaction().unwrap();
        let f = |h: &'static [[u8; 20]], held| Filtered {
            hashes: h,
            rule: "U-1",
            action: 4,
            held: Some(held),
            sealed: None,
            evidence: &[],
            at: 10,
            expires_at: 20,
            adult_hold: false,
        };
        write(
            &tx,
            &[
                f(&[[1; 20]], Held::Tombstone),
                f(&[[2; 20]], Held::Quarantine),
            ],
        )
        .unwrap();
        tx.commit().unwrap();
        assert_eq!(
            s.held_among(&[[1; 20], [2; 20], [3; 20]]).unwrap(),
            vec![true, true, false]
        );
        s.release(&[1; 20]).unwrap();
        assert_eq!(s.held_among(&[[1; 20]]).unwrap(), vec![false]);
    }

    /// An expired quarantine on a hash that's also tombstoned isn't
    /// reported as released: the writer drops what's released from its
    /// held set, and the tombstone still refuses the hash.
    #[test]
    fn an_expired_quarantine_under_a_tombstone_is_not_released() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        for (table, h) in [("quarantine", 1u8), ("quarantine", 2), ("tombstones", 2)] {
            let sql = if table == "quarantine" {
                "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                 VALUES (?1, 'CS-3', NULL, 10, 20)"
            } else {
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-4', 10)"
            };
            s.conn.execute(sql, [&[h; 20][..]]).unwrap();
        }
        let (released, _) = s.purge_filter(100, 0).unwrap();
        assert_eq!(released, vec![[1; 20]]);
        assert!(s.quarantined(10).unwrap().is_empty());
        assert_eq!(
            s.filter_state().unwrap().held,
            vec![([2; 20], Held::Tombstone)]
        );
    }

    /// A release of many hashes at once leaves a kept hold: only that
    /// hold's own release lifts it.
    #[test]
    fn a_batch_release_leaves_a_kept_hold() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let [kept] = KEPT_RULES;
        for (h, rule) in [(1u8, kept), (2, "CS-3")] {
            s.conn
                .execute(
                    "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                     VALUES (?1, ?2, NULL, 10, 20)",
                    params![&[h; 20][..], rule],
                )
                .unwrap();
        }
        assert_eq!(
            s.release_many(&[[1; 20], [2; 20]]).unwrap(),
            vec![false, true]
        );
        assert_eq!(
            s.held_among(&[[1; 20], [2; 20]]).unwrap(),
            vec![true, false]
        );
        assert!(s.release(&[1; 20]).unwrap());
        assert_eq!(s.held_among(&[[1; 20]]).unwrap(), vec![false]);
    }

    /// A store with kept holds (plain and adult) on hashes 1 and 2 and a
    /// hold by `other` on hash 3, all quarantined at 10.
    fn with_kept_holds(other: &str) -> Store {
        let s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let [kept] = KEPT_RULES;
        let adult = format!("{kept}+adult");
        for (h, rule) in [(1u8, kept), (2, adult.as_str()), (3, other)] {
            s.conn
                .execute(
                    "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                     VALUES (?1, ?2, NULL, 10, 20)",
                    params![&[h; 20][..], rule],
                )
                .unwrap();
        }
        s
    }

    const KEPT_AND_OTHER: [[u8; 20]; 3] = [[1; 20], [2; 20], [3; 20]];

    /// A release by rule leaves a kept hold, its adult one too; the other
    /// rule's is released.
    #[test]
    fn a_release_by_rule_leaves_a_kept_hold() {
        let mut s = with_kept_holds("U-1");
        let [kept] = KEPT_RULES;
        let mut freed = Vec::new();
        let rules = [kept.to_owned(), format!("{kept}+adult"), "U-1".to_owned()];
        let n = s
            .release_rules(&rules, |h| freed.extend_from_slice(h))
            .unwrap();
        assert_eq!((n, freed), (1, vec![[3; 20]]));
        assert_eq!(
            s.held_among(&KEPT_AND_OTHER).unwrap(),
            vec![true, true, false]
        );
    }

    /// A release of some of a rule's hashes leaves a kept hold; the other
    /// rule's is released.
    #[test]
    fn a_release_of_a_rules_hashes_leaves_a_kept_hold() {
        let mut s = with_kept_holds("L-1");
        let [kept] = KEPT_RULES;
        for rule in [kept.to_owned(), format!("{kept}+adult")] {
            assert_eq!(
                s.release_rule_hashes(&rule, &KEPT_AND_OTHER, |_| {})
                    .unwrap(),
                0
            );
        }
        assert_eq!(
            s.release_rule_hashes("L-1", &KEPT_AND_OTHER, |_| {})
                .unwrap(),
            1
        );
        assert_eq!(
            s.held_among(&KEPT_AND_OTHER).unwrap(),
            vec![true, true, false]
        );
    }

    /// A release of rows as read leaves a kept hold's rows; the other
    /// rule's is released.
    #[test]
    fn a_release_of_rows_leaves_a_kept_hold() {
        let mut s = with_kept_holds("U-2");
        let [kept] = KEPT_RULES;
        let row = |h: u8, rule: &str| HoldRow {
            hash: [h; 20],
            rule: rule.to_owned(),
            at: 10,
            sealed: None,
        };
        let rows = [
            row(1, kept),
            row(2, &format!("{kept}+adult")),
            row(3, "U-2"),
        ];
        assert_eq!(s.release_rows(&rows).unwrap(), vec![[3; 20]]);
        assert_eq!(
            s.held_among(&KEPT_AND_OTHER).unwrap(),
            vec![true, true, false]
        );
    }

    /// The Rust and SQL tests for a kept hold agree.
    #[test]
    fn kept_hold_tests_agree() {
        let s = Store::open_in_memory(StoreConfig::default()).unwrap();
        for rule in [
            "CS-0a",
            "CS-0a+adult",
            "CS-0a+",
            "xCS-0a",
            "CS-0a ",
            "CS-0a\u{00e9}",
            "CS-0a+\u{00e9}",
            "CS-0ab",
            "CS-0",
            "cs-0a",
            "CS-3",
            "",
            "+adult",
        ] {
            let sql: bool = s
                .conn
                .query_row(&format!("SELECT {}", kept_hold_sql("?1")), [rule], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(is_kept_hold(rule), sql, "{rule:?}");
        }
    }

    /// A hold under a kept rule survives the purge, however long past its
    /// expiry, and isn't reported released; another rule's lapses.
    #[test]
    fn kept_holds_survive_the_purge() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let [kept] = KEPT_RULES;
        for (h, rule) in [(1u8, kept), (2, "CS-3"), (3, "CS-0a+adult")] {
            s.conn
                .execute(
                    "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                     VALUES (?1, ?2, NULL, 10, 20)",
                    params![&[h; 20][..], rule],
                )
                .unwrap();
        }
        let (released, _) = s.purge_filter(i64::MAX, 0).unwrap();
        assert_eq!(released, vec![[2; 20]]);
        let left: Vec<[u8; 20]> = s
            .quarantined(10)
            .unwrap()
            .into_iter()
            .map(|q| q.hash)
            .collect();
        assert_eq!(left.len(), 2);
        assert!(left.contains(&[1; 20]) && left.contains(&[3; 20]));
        assert!(
            s.tombstones(10).unwrap().is_empty(),
            "kept, not turned into a tombstone"
        );
        // A release still lifts it.
        assert!(s.release(&[1; 20]).unwrap());
        assert!(s.quarantine_rule(&[1; 20]).unwrap().is_none());
    }

    /// A kept hold keeps its sealed name for its hold time and stays held
    /// after it: its hash, rule, times and payload
    /// signature stay, it's refused and listed, no purge or release by
    /// rule or batch lifts it, and its signature gives a CS-8a key.
    #[test]
    fn a_kept_hold_keeps_its_name_for_its_hold_time() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let [kept] = KEPT_RULES;
        let adult = format!("{kept}+adult");
        for (h, rule, expires) in [(1u8, kept, 20), (2, adult.as_str(), 20), (3, kept, 200)] {
            s.conn
                .execute(
                    "INSERT INTO quarantine (hash, rule, sealed, at, expires_at, sig)
                     VALUES (?1, ?2, x'6e616d65', 10, ?3, ?4)",
                    params![&[h; 20][..], rule, expires, 40 + i64::from(h)],
                )
                .unwrap();
        }
        type Row = (String, Option<Vec<u8>>, i64, i64, Option<i64>);
        let row = |s: &Store, h: u8| -> Row {
            s.conn
                .query_row(
                    "SELECT rule, sealed, at, expires_at, sig FROM quarantine WHERE hash = ?1",
                    [&[h; 20][..]],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .unwrap()
        };
        let (released, _) = s.purge_filter(100, 0).unwrap();
        assert!(released.is_empty());
        assert_eq!(row(&s, 1), (kept.to_owned(), None, 10, 20, Some(41)));
        assert_eq!(row(&s, 2), (adult.clone(), None, 10, 20, Some(42)));
        let name = Some(b"name".to_vec());
        assert_eq!(row(&s, 3), (kept.to_owned(), name, 10, 200, Some(43)));
        assert_eq!(s.held_among(&[[1; 20], [2; 20]]).unwrap(), [true, true]);
        assert_eq!(s.quarantine_row(&[1; 20]).unwrap().unwrap().sealed, None);
        assert_eq!(s.quarantined(10).unwrap().len(), 3);
        assert!(s.tombstones(10).unwrap().is_empty());
        assert_eq!(s.release_many(&[[1; 20], [2; 20]]).unwrap(), [false, false]);
        let rules = [kept.to_owned(), adult.clone()];
        assert_eq!(s.release_rules(&rules, |_| {}).unwrap(), 0);
        assert_eq!(s.cs_sigs_for(&[[1; 20]]).unwrap(), [41]);
        s.purge_filter(1_000, 0).unwrap();
        assert_eq!(row(&s, 1), (kept.to_owned(), None, 10, 20, Some(41)));
        assert_eq!(row(&s, 3).1, None, "at its own expiry");
        // Its own release lifts it.
        assert!(s.release(&[1; 20]).unwrap());
        assert_eq!(s.held_among(&[[1; 20]]).unwrap(), [false]);
    }

    /// A kept hold's sealed name, once its hold time is over, is in
    /// neither the database file nor the WAL; the hold stays.
    #[test]
    fn a_kept_hold_past_its_hold_time_has_no_name() {
        let marker = b"kept-name-marker-3f9a61";
        let mut sealed: Vec<u8> = (0..20_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        sealed.extend_from_slice(marker);
        let contains = |hay: &[u8]| hay.windows(marker.len()).any(|w| w == marker);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut s = Store::open(&path, StoreConfig::default()).unwrap();
        let h = [9u8; 20];
        let [kept] = KEPT_RULES;
        let tx = s.conn.transaction().unwrap();
        write(
            &tx,
            &[Filtered {
                hashes: &[h],
                rule: kept,
                action: 4,
                held: Some(Held::Quarantine),
                sealed: Some(&sealed),
                evidence: &[],
                at: 10,
                expires_at: 20,
                adult_hold: false,
            }],
        )
        .unwrap();
        tx.commit().unwrap();
        let wal = dir.path().join("t.db-wal");
        let on_disk = || {
            let mut all = std::fs::read(&path).unwrap();
            all.extend(std::fs::read(&wal).unwrap_or_default());
            all
        };
        assert!(contains(&on_disk()), "the name was written");
        s.purge_filter(100, 0).unwrap();
        assert!(
            !contains(&on_disk()),
            "the name is gone after its hold time"
        );
        assert_eq!(s.held_among(&[h]).unwrap(), [true]);
    }

    /// Deleting a held hash through any of the store's paths leaves its
    /// sealed name neither in the database file nor in the WAL. The name
    /// is large enough to sit on overflow pages, which secure_delete's
    /// FAST mode would leave behind in the freelist.
    #[test]
    fn deleted_holds_leave_no_trace_on_disk() {
        let marker = b"sealed-name-marker-5c1e7b";
        let mut sealed: Vec<u8> = (0..20_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        sealed.extend_from_slice(marker);
        let contains = |hay: &[u8]| hay.windows(marker.len()).any(|w| w == marker);
        type Delete = fn(&mut Store, [u8; 20]);
        let paths: [(&str, Delete); 4] = [
            ("purge", |s, _| {
                s.purge_filter(100, 0).unwrap();
            }),
            ("release", |s, h| {
                assert!(s.release(&h).unwrap());
            }),
            ("release_rules", |s, _| {
                assert_eq!(s.release_rules(&["U-1".into()], |_| {}).unwrap(), 1);
            }),
            ("release_many", |s, h| {
                assert_eq!(s.release_many(&[h, [0; 20]]).unwrap(), vec![true, false]);
            }),
        ];
        for (name, delete) in paths {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db");
            let mut s = Store::open(&path, StoreConfig::default()).unwrap();
            let h = [9u8; 20];
            let tx = s.conn.transaction().unwrap();
            write(
                &tx,
                &[Filtered {
                    hashes: &[h],
                    rule: "U-1",
                    action: 4,
                    held: Some(Held::Quarantine),
                    sealed: Some(&sealed),
                    evidence: &[],
                    at: 10,
                    expires_at: 20,
                    adult_hold: false,
                }],
            )
            .unwrap();
            tx.commit().unwrap();
            let wal = dir.path().join("t.db-wal");
            let on_disk = || {
                let mut all = std::fs::read(&path).unwrap();
                all.extend(std::fs::read(&wal).unwrap_or_default());
                all
            };
            assert!(contains(&on_disk()), "{name}: the name was written");
            delete(&mut s, h);
            assert!(!contains(&on_disk()), "{name}: the deleted name survived");
        }
    }

    /// A reader's snapshot that keeps one connection's scrub busy: the
    /// hourly purge on another connection finishes it, since they share
    /// the WAL, and the busy scrub leaves the normal busy timeout behind.
    #[test]
    fn a_purge_on_any_connection_finishes_a_busy_scrub() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let wal = dir.path().join("t.db-wal");
        let mut api = Store::open(&path, StoreConfig::default()).unwrap();
        let mut writer = Store::open(&path, StoreConfig::default()).unwrap();
        let marker = b"busy-scrub-marker-2b7d";
        let h = [7u8; 20];
        let row = Filtered {
            hashes: &[h],
            rule: "U-1",
            action: 4,
            held: Some(Held::Quarantine),
            sealed: Some(marker),
            evidence: &[],
            at: 10,
            expires_at: 20,
            adult_hold: false,
        };
        let tx = api.conn.transaction().unwrap();
        write(&tx, &[row]).unwrap();
        tx.commit().unwrap();
        let on_disk = || {
            let mut all = std::fs::read(&path).unwrap();
            all.extend(std::fs::read(&wal).unwrap_or_default());
            all.windows(marker.len()).any(|w| w == marker)
        };
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM quarantine;")
            .unwrap();
        assert!(api.release(&h).unwrap());
        assert!(api.scrub_pending, "the reader kept the scrub busy");
        assert!(on_disk(), "the WAL still holds the name");
        let timeout: i64 = api
            .conn
            .pragma_query_value(None, "busy_timeout", |r| r.get(0))
            .unwrap();
        assert_eq!(timeout, crate::schema::BUSY_TIMEOUT.as_millis() as i64);
        reader.execute_batch("COMMIT").unwrap();
        // Deletes nothing, and still scrubs.
        assert_eq!(writer.purge_filter(0, 0).unwrap(), (vec![], 0));
        assert!(
            !on_disk(),
            "the purge finished the other connection's scrub"
        );
    }

    /// Ingest on one connection waits out a scrub that holds the write
    /// lock on another (its TRUNCATE checkpoint, kept busy by a reader)
    /// instead of failing with "database is locked".
    #[test]
    fn ingest_waits_out_a_busy_scrub_on_another_connection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut api = Store::open(&path, StoreConfig::default()).unwrap();
        let mut writer = Store::open(&path, StoreConfig::default()).unwrap();
        let torrent = |n: u32| {
            let name = format!("Torrent.{n:06}");
            let mut raw = format!("d6:lengthi5e4:name{}:{name}", name.len()).into_bytes();
            raw.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
            raw.extend_from_slice(&[0; 20]);
            raw.push(b'e');
            raw
        };
        let insert = |s: &mut Store, n: u32| {
            let raw = torrent(n);
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            s.insert(&[crate::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: crate::SourceId::new(0).unwrap(),
            }])
            .map(|_| ())
        };
        // WAL frames the reader's snapshot pins, so every scrub is busy.
        insert(&mut writer, 0).unwrap();
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM torrents;")
            .unwrap();
        let scrubs = std::thread::spawn(move || {
            // 10 busy scrubs wait about 10 × SCRUB_WAIT (≈ 1 s) in all, well
            // under BUSY_TIMEOUT (5 s), so an insert that waits never times out.
            for _ in 0..10 {
                api.scrub_wal();
                assert!(api.scrub_pending, "the reader kept the scrub busy");
            }
        });
        let started = std::time::Instant::now();
        let (mut n, mut failed, mut first) = (0, 0, None);
        while !scrubs.is_finished() {
            assert!(started.elapsed().as_secs() < 120, "hang guard");
            n += 1;
            if let Err(e) = insert(&mut writer, n) {
                failed += 1;
                first.get_or_insert(e.to_string());
            }
        }
        scrubs.join().unwrap();
        reader.execute_batch("COMMIT").unwrap();
        assert!(n > 0);
        assert_eq!(failed, 0, "of {n} inserts; first error: {first:?}");
    }

    /// WK-10d: a worker's floor report is a tombstone under
    /// `worker-floor:<id>`. It never renames an existing row (a local
    /// floor row above all), an expiring adult hold never replaces it, and
    /// no release removes it, by hash or by rule.
    #[test]
    fn a_workers_floor_report_is_a_floor_hold() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        assert!(is_floor_hold("CS-8a") && is_floor_hold("worker-floor:7"));
        assert!(!is_floor_hold("CS-5a") && !is_floor_hold("worker-floor"));
        // A local floor row exists for [1]; [2] and [3] are new.
        let tx = s.conn.transaction().unwrap();
        let local = [[1u8; 20]];
        write(
            &tx,
            &[Filtered {
                hashes: &local,
                rule: "CS-8a",
                action: 4,
                held: Some(Held::Tombstone),
                sealed: None,
                evidence: &[],
                at: 5,
                expires_at: 0,
                adult_hold: false,
            }],
        )
        .unwrap();
        tx.commit().unwrap();
        let added = s
            .tombstone_from_worker(&[[1; 20], [2; 20], [3; 20]], 7, 10)
            .unwrap();
        assert_eq!(added, 2, "the local row is kept, not counted");
        let rules: std::collections::BTreeMap<[u8; 20], String> = s
            .tombstones(10)
            .unwrap()
            .into_iter()
            .map(|t| (t.hash, t.rule))
            .collect();
        assert_eq!(rules[&[1; 20]], "CS-8a", "never renamed");
        assert_eq!(rules[&[2; 20]], "worker-floor:7");
        // Again: nothing changes.
        assert_eq!(s.tombstone_from_worker(&[[2; 20]], 9, 11).unwrap(), 0);
        assert_eq!(
            s.held_among(&[[2; 20], [4; 20]]).unwrap(),
            vec![true, false]
        );

        // An adult hold expiring over [3] replaces the report: the key
        // stays held under the mark filtering can't rebuild.
        let tx = s.conn.transaction().unwrap();
        let adult = [[3u8; 20]];
        write(
            &tx,
            &[Filtered {
                hashes: &adult,
                rule: "CS-5a",
                action: 4,
                held: Some(Held::Quarantine),
                sealed: None,
                evidence: &[],
                at: 10,
                expires_at: 20,
                adult_hold: true,
            }],
        )
        .unwrap();
        tx.commit().unwrap();
        s.purge_filter(100, 0).unwrap();
        let t3 = s
            .tombstones(10)
            .unwrap()
            .into_iter()
            .find(|t| t.hash == [3; 20])
            .unwrap();
        assert_eq!(t3.rule, "CS-5a");

        // A later hold under another rule (ingest, refile, hold_claims)
        // takes the row over too, so the key stays held past the report's
        // expiry.
        let weaker = [[2u8; 20]];
        let hold = |s: &mut Store, rule: &'static str, at: i64| {
            let tx = s.conn.transaction().unwrap();
            write(
                &tx,
                &[Filtered {
                    hashes: &weaker,
                    rule,
                    action: 4,
                    held: Some(Held::Tombstone),
                    sealed: None,
                    evidence: &[],
                    at,
                    expires_at: 0,
                    adult_hold: false,
                }],
            )
            .unwrap();
            tx.commit().unwrap();
        };
        hold(&mut s, "SRC-2", 30);
        let rule_of = |s: &Store, h: [u8; 20]| {
            s.tombstones(10)
                .unwrap()
                .into_iter()
                .find(|t| t.hash == h)
                .map(|t| t.rule)
        };
        assert_eq!(rule_of(&s, [2; 20]).as_deref(), Some("SRC-2"));
        // A report for the checks below.
        assert_eq!(s.tombstone_from_worker(&[[9; 20]], 7, 30).unwrap(), 1);
        // The prefix is exact: another case is a different rule.
        assert_eq!(s.tombstone_from_worker(&[[8; 20]], 1, 1).unwrap(), 1);
        s.conn
            .execute(
                "UPDATE tombstones SET rule = 'Worker-Floor:1' WHERE hash = ?1",
                [&[8u8; 20][..]],
            )
            .unwrap();
        assert!(s.release(&[8; 20]).unwrap(), "not a worker's report");

        // No release removes a report: by hash, many, or by its rule.
        assert!(!s.release(&[9; 20]).unwrap());
        assert_eq!(s.release_many(&[[9; 20]]).unwrap(), vec![false]);
        assert_eq!(
            s.release_rules(&["worker-floor:7".into()], |_| {}).unwrap(),
            0
        );
        assert_eq!(
            s.release_rule_hashes("worker-floor:7", &[[9; 20]], |_| {})
                .unwrap(),
            0
        );
        assert_eq!(s.held_among(&[[9; 20], [3; 20]]).unwrap(), vec![true, true]);
        // A local floor rule takes over as well.
        hold(&mut s, "CS-8a", 40);
        assert_eq!(rule_of(&s, [2; 20]).as_deref(), Some("CS-8a"));
        // The locked floor's own rows are released as before.
        assert!(s.release(&[1; 20]).unwrap());
    }

    /// An adult hold's purge never replaces the floor's tombstone:
    /// switching that adult rule off later mustn't release a floor hold.
    #[test]
    fn the_purge_keeps_the_floors_tombstone() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let h = [[7u8; 20]];
        let row = |rule, held, adult_hold| Filtered {
            hashes: &h,
            rule,
            action: 4,
            held: Some(held),
            sealed: None,
            evidence: &[],
            at: 10,
            expires_at: 20,
            adult_hold,
        };
        let tx = s.conn.transaction().unwrap();
        write(
            &tx,
            &[
                row("CS-1a", Held::Tombstone, false),
                row("CS-5a", Held::Quarantine, true),
            ],
        )
        .unwrap();
        tx.commit().unwrap();
        let (released, _) = s.purge_filter(100, 0).unwrap();
        assert!(released.is_empty());
        let t = s.tombstones(10).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].rule.as_str(), t[0].adult_hold), ("CS-1a", false));
        assert_eq!(s.release_rules(&["CS-5a".into()], |_| {}).unwrap(), 0);
        assert_eq!(s.tombstones(10).unwrap().len(), 1, "the floor's stays");
    }

    /// Any other rule's tombstone gives way to the adult mark, which
    /// filtering couldn't rebuild: removing that rule later doesn't free
    /// the hash, switching the Adult-only rule off does.
    #[test]
    fn the_purge_marks_another_rules_tombstone_adult() {
        for other in ["U-3", "L-2", "FK-4"] {
            let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
            let h = [[8u8; 20]];
            let row = |rule, held, adult_hold| Filtered {
                hashes: &h,
                rule,
                action: 4,
                held: Some(held),
                sealed: None,
                evidence: &[],
                at: 10,
                expires_at: 20,
                adult_hold,
            };
            let tx = s.conn.transaction().unwrap();
            write(
                &tx,
                &[
                    row(other, Held::Tombstone, false),
                    row("CS-5a", Held::Quarantine, true),
                ],
            )
            .unwrap();
            tx.commit().unwrap();
            assert!(s.purge_filter(100, 0).unwrap().0.is_empty());
            let t = s.tombstones(10).unwrap();
            assert_eq!(t.len(), 1, "{other}");
            assert_eq!(
                (t[0].rule.as_str(), t[0].adult_hold),
                ("CS-5a", true),
                "{other}"
            );
            assert_eq!(
                s.release_rules(&[other.into()], |_| {}).unwrap(),
                0,
                "{other}"
            );
            assert_eq!(
                s.release_rules(&["CS-5a".into()], |_| {}).unwrap(),
                1,
                "{other}"
            );
        }
    }

    /// Releasing a rule's holds runs in chunks and reports each, and a
    /// hash another rule still holds isn't reported as released.
    #[test]
    fn releasing_a_rule_runs_in_chunks() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let n = crate::MARK_CHUNK + 5;
        let hashes: Vec<[u8; 20]> = (0..n as u32)
            .map(|i| {
                let mut h = [0u8; 20];
                h[..4].copy_from_slice(&i.to_be_bytes());
                h
            })
            .collect();
        let row = |hashes, rule, held| Filtered {
            hashes,
            rule,
            action: 4,
            held: Some(held),
            sealed: None,
            evidence: &[],
            at: 10,
            expires_at: 20,
            adult_hold: false,
        };
        let tx = s.conn.transaction().unwrap();
        let mut rows: Vec<Filtered<'_>> = hashes
            .iter()
            .map(|h| row(std::slice::from_ref(h), "U-1", Held::Quarantine))
            .collect();
        rows.push(row(&hashes[..1], "FK-4", Held::Tombstone));
        write(&tx, &rows).unwrap();
        tx.commit().unwrap();
        let mut calls = 0;
        let mut freed = Vec::new();
        let total = s
            .release_rules(&["U-1".into()], |hs| {
                calls += 1;
                freed.extend_from_slice(hs);
            })
            .unwrap();
        assert_eq!(total, n - 1, "the pack still holds one");
        assert_eq!(freed.len(), n - 1);
        assert!(!freed.contains(&hashes[0]));
        assert!(calls >= 2, "{calls}");
        assert!(s.quarantined(10).unwrap().is_empty());
    }

    /// A stand-in's quarantine is read by rule and time window, and
    /// released only while unchanged: a writer's newer hold stays.
    #[test]
    fn quarantine_between_reads_and_release_rows_keeps_replaced_rows() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let rows: &[(&str, u8, &str, i64)] = &[
            ("quarantine", 1, "U-3", 5),
            ("quarantine", 2, "U-3", 20),
            ("quarantine", 3, "U-3", 21),
            ("quarantine", 4, "U-3", 40),
            ("quarantine", 5, "CS-5a+adult", 22),
            ("tombstones", 6, "CS-5a+adult", 23),
            ("tombstones", 5, "CS-5a+adult", 24),
            ("tombstones", 7, "U-4", 24),
        ];
        for (table, h, rule, at) in rows {
            let cols = if *table == "quarantine" {
                "(hash, rule, at, expires_at) VALUES (?1, ?2, ?3, 99)"
            } else {
                "(hash, rule, at) VALUES (?1, ?2, ?3)"
            };
            s.conn
                .execute(
                    &format!("INSERT INTO {table} {cols}"),
                    params![&[*h; 20][..], rule, at],
                )
                .unwrap();
        }
        let hashes = |v: &[HoldRow]| v.iter().map(|r| r.hash[0]).collect::<Vec<_>>();
        let q = s.quarantine_between("U-3", (10, 30), None, 10).unwrap();
        assert_eq!(hashes(&q), [2, 3], "only the window");
        assert_eq!(
            hashes(&s.quarantine_between("U-3", (5, 20), None, 10).unwrap()),
            [1, 2]
        );
        let page = s
            .quarantine_between("U-3", (10, 30), Some((20, [2; 20])), 10)
            .unwrap();
        assert_eq!(hashes(&page), [3]);
        assert_eq!(s.adult_holds_between((10, 30)).unwrap().len(), 2);
        assert_eq!(s.tombstones_between("U-4", (10, 30)).unwrap(), 1);
        assert_eq!(s.tombstones_between("U-4", (25, 30)).unwrap(), 0);
        s.conn
            .execute(
                "INSERT INTO filter_hits (hash, rule, action, at, evidence)
                 VALUES (?1, 'U-3', 2, 21, x''), (?1, 'U-3', 2, 22, x''), (?2, 'U-3', 130, 21, x'')",
                params![&[8u8; 20][..], &[9u8; 20][..]],
            )
            .unwrap();
        assert_eq!(
            s.hits_between("U-3", 2, (10, 30)).unwrap(),
            1,
            "once, not in shadow"
        );
        // A writer holds 2 again meanwhile: its row isn't the one read.
        s.conn
            .execute(
                "UPDATE quarantine SET rule = 'U-9', at = 30 WHERE hash = ?1",
                [&[2u8; 20][..]],
            )
            .unwrap();
        let freed = s.release_rows(&q).unwrap();
        assert_eq!(freed, vec![[3; 20]]);
        assert!(s.held_among(&[[2; 20]]).unwrap()[0]);
    }

    /// Holds three quarantine rows and three tombstones, row `i` made at
    /// time `i` (`[i; 20]`); the second quarantine row is an adult hold.
    fn three_holds() -> Store {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let f = |hash: &'static [[u8; 20]], held, at, adult_hold| Filtered {
            hashes: hash,
            rule: "MW-4",
            action: 4,
            held: Some(held),
            sealed: Some(b"sealed"),
            evidence: &[],
            at,
            expires_at: 100,
            adult_hold,
        };
        let tx = s.conn.transaction().unwrap();
        write(
            &tx,
            &[
                f(&[[1; 20]], Held::Quarantine, 1, false),
                f(&[[2; 20]], Held::Quarantine, 2, true),
                f(&[[3; 20]], Held::Quarantine, 3, false),
                f(&[[4; 20]], Held::Tombstone, 4, false),
                f(&[[5; 20]], Held::Tombstone, 5, false),
                f(&[[6; 20]], Held::Tombstone, 6, false),
            ],
        )
        .unwrap();
        tx.commit().unwrap();
        s
    }

    /// Each row is found by its hash and reads as a page lists it.
    #[test]
    fn quarantine_row_finds_any_row_by_hash() {
        let s = three_holds();
        assert_eq!(s.quarantined(1).unwrap()[0].hash, [3; 20]);
        let all = s.quarantined(10).unwrap();
        for q in &all {
            assert_eq!(s.quarantine_row(&q.hash).unwrap().as_ref(), Some(q));
        }
        let adult = s.quarantine_row(&[2; 20]).unwrap().unwrap();
        assert_eq!((adult.rule.as_str(), adult.adult_hold), ("MW-4", true));
        assert_eq!(s.quarantine_row(&[4; 20]).unwrap(), None, "a tombstone");
        assert_eq!(s.quarantine_row(&[9; 20]).unwrap(), None);
    }

    #[test]
    fn tombstone_row_finds_any_row_by_hash() {
        let s = three_holds();
        assert_eq!(s.tombstones(1).unwrap()[0].hash, [6; 20]);
        for t in &s.tombstones(10).unwrap() {
            assert_eq!(s.tombstone_row(&t.hash).unwrap().as_ref(), Some(t));
        }
        assert_eq!(s.tombstone_row(&[1; 20]).unwrap(), None, "quarantined");
        assert_eq!(s.tombstone_row(&[9; 20]).unwrap(), None);
    }

    /// Each distinct tombstoned hash counts once; others count nothing.
    #[test]
    fn tombstones_among_counts_a_hash_set() {
        let s = three_holds();
        assert_eq!(s.tombstones_among(&[]).unwrap(), 0);
        assert_eq!(
            s.tombstones_among(&[[4; 20], [4; 20], [6; 20], [1; 20], [9; 20]])
                .unwrap(),
            2
        );
        let many: Vec<[u8; 20]> = (0..=255u8)
            .flat_map(|a| [[a; 20], [a; 20]])
            .chain((0..2_000u32).map(|i| {
                let mut h = [0xf0; 20];
                h[..4].copy_from_slice(&i.to_be_bytes());
                h
            }))
            .collect();
        assert_eq!(s.tombstones_among(&many).unwrap(), 3);
    }

    #[test]
    fn quarantine_count_counts_every_row() {
        let s = Store::open_in_memory(StoreConfig::default()).unwrap();
        assert_eq!(s.quarantine_count().unwrap(), 0);
        let s = three_holds();
        assert_eq!(s.quarantine_count().unwrap(), 3);
        assert_eq!(
            s.quarantine_count().unwrap(),
            s.quarantined(10).unwrap().len()
        );
    }

    /// The core version the build in these tests judges by (the filter's
    /// `CORE_VERSION` in a real one).
    const CORE: i64 = 9;

    /// Stores a torrent under hash `[n; 20]` as a write would; its id.
    fn store_row(s: &Store, n: u8) -> i64 {
        s.conn
            .execute(
                "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                 VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                params![&[n; 20][..]],
            )
            .unwrap();
        s.conn.last_insert_rowid()
    }

    fn setting(s: &Store, key: &str) -> Option<i64> {
        s.conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .unwrap()
    }

    fn pass_keys(s: &Store) -> Vec<&'static str> {
        CORE_PASS_KEYS
            .into_iter()
            .filter(|k| setting(s, k).is_some())
            .collect()
    }

    /// The packs' first seeding, as a fresh start or import does it, by
    /// either path: the fresh store's defaults, or the versions' seed.
    fn seed_packs(s: &mut Store, fresh: bool) {
        if fresh {
            s.conn
                .execute(
                    "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, '1')",
                    [crate::PACKS_FRESH_KEY],
                )
                .unwrap();
            assert!(
                s.apply_pack_defaults(true, &["spam"], Some(["a", "a"]))
                    .unwrap()
            );
        } else {
            assert!(
                s.seed_pack_versions("MW-1@1", "SC-1", "SC-2", "rules")
                    .unwrap()
                    .is_some()
            );
        }
    }

    /// A fresh store whose packs are seeded before its first core marker,
    /// then filled as an import fills it: what it stores, this build
    /// judged, so the mark moves past it and nothing is judged again at
    /// the next start. The seeding's pass had nothing to judge.
    #[test]
    fn a_fresh_store_seeded_before_its_marker_owes_no_re_judge() {
        for fresh in [true, false] {
            let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
            let epoch = setting(&s, CORE_EPOCH_KEY).unwrap_or(0);
            seed_packs(&mut s, fresh);
            assert!(!pass_keys(&s).is_empty(), "{fresh}: the seeding's pass");
            s.seed_core_marker(CORE).unwrap();
            assert_eq!(pass_keys(&s), Vec::<&str>::new(), "{fresh}");
            // The change still moved the epoch: a batch judged before it is
            // put aside when it's stored.
            assert_eq!(setting(&s, CORE_EPOCH_KEY), Some(epoch + 1), "{fresh}");
            let ids: Vec<i64> = (1..=3).map(|n| store_row(&s, n)).collect();
            s.advance_core_seen(CORE).unwrap();
            assert_eq!(setting(&s, CORE_SEEN_KEY), Some(ids[2]), "{fresh}");
            assert_eq!(s.core_rejudge_due(CORE).unwrap(), None, "{fresh}");
        }
    }

    /// A store with no torrents keeps no pass, whatever core it records:
    /// one put due over it and not finished (a start stopped before its
    /// re-judge ended, then a filter change) goes when the marker is
    /// seeded, as an import does first, so what the import stores moves
    /// the mark. Once a torrent is stored, the pass stays and runs.
    #[test]
    fn seeding_drops_a_pass_only_while_nothing_is_stored() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.seed_core_marker(CORE).unwrap();
        s.set_pack_switch("malware", false).unwrap();
        assert_eq!(setting(&s, CORE_PASS_KEY), Some(CORE));
        s.seed_core_marker(CORE).unwrap();
        assert_eq!(pass_keys(&s), Vec::<&str>::new());
        assert_eq!(setting(&s, CORE_JUDGED_KEY), Some(CORE));
        assert_eq!(s.core_rejudge_due(CORE).unwrap(), None);
        let id = store_row(&s, 1);
        s.advance_core_seen(CORE).unwrap();
        assert_eq!(setting(&s, CORE_SEEN_KEY), Some(id));

        // With a torrent stored, seeding changes nothing: the change's
        // pass runs from the first stored torrent.
        s.set_pack_switch("malware", true).unwrap();
        let before = pass_keys(&s);
        assert!(!before.is_empty());
        s.seed_core_marker(CORE).unwrap();
        assert_eq!(pass_keys(&s), before);
        assert_eq!(setting(&s, CORE_SEEN_KEY), Some(id));
        let pass = s.core_rejudge_due(CORE).unwrap().unwrap();
        assert_eq!((pass.phase, pass.start, pass.after), (1, 0, 0));
    }

    /// Seeding the marker leaves the core gate as it is: the re-judge it
    /// puts due still runs from the first stored torrent.
    #[test]
    fn seeding_the_marker_keeps_the_core_gate() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.set_core_switch("CS-3a", false).unwrap();
        s.set_core_switch("CS-3a", true).unwrap();
        s.seed_core_marker(CORE).unwrap();
        assert!(s.core_gate_progress().unwrap().is_some());
        let pass = s.core_rejudge_due(CORE).unwrap().unwrap();
        assert_eq!((pass.phase, pass.start, pass.after), (1, 0, 0));
    }

    /// The state a store seeded since the packs' first seeding moved
    /// ahead of its core marker is left in: a pass under no version this
    /// build judges by, the marker at today's core, the mark at 0.
    fn stale(s: &Store) {
        for (key, value) in [
            (CORE_PASS_KEY, 1),
            (CORE_PHASE_KEY, 1),
            (CORE_START_KEY, 0),
            (CORE_AFTER_KEY, 0),
            (CORE_FOUND_KEY, 0),
            (CORE_HELD_KEY, 0),
            (CORE_UNREADABLE_KEY, 0),
            (CORE_JUDGED_KEY, CORE),
            (CORE_SEEN_KEY, 0),
        ] {
            s.conn
                .execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    params![key, value],
                )
                .unwrap();
        }
    }

    /// Such a store heals at its next start while nothing is stored past
    /// the mark: the pass goes, and what's stored next moves the mark.
    /// One that stored torrents meanwhile can't be told from one an older
    /// build filled, so those are judged again once, which clears it.
    #[test]
    fn a_pass_for_another_core_goes_when_nothing_is_due() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        stale(&s);
        assert_eq!(s.core_rejudge_due(CORE).unwrap(), None);
        assert_eq!(pass_keys(&s), Vec::<&str>::new());
        let id = store_row(&s, 1);
        s.advance_core_seen(CORE).unwrap();
        assert_eq!(setting(&s, CORE_SEEN_KEY), Some(id));
        assert_eq!(s.core_rejudge_due(CORE).unwrap(), None);

        // Filled meanwhile: judged again from the mark, and the pass is
        // kept until that one replaces it.
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        stale(&s);
        store_row(&s, 1);
        let pass = s.core_rejudge_due(CORE).unwrap().unwrap();
        assert_eq!((pass.phase, pass.start, pass.after), (1, 0, 0));
        assert_eq!(setting(&s, CORE_PASS_KEY), Some(1));
        s.set_core_rejudge(CORE, &pass).unwrap();
        assert!(s.finish_core_rejudge_from(CORE, pass.epoch).unwrap());
        assert_eq!(pass_keys(&s), Vec::<&str>::new());
        assert_eq!(s.core_rejudge_due(CORE).unwrap(), None);

        // Under the core gate it stays, and the re-judge runs.
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        stale(&s);
        s.set_core_switch("CS-3a", false).unwrap();
        s.set_core_switch("CS-3a", true).unwrap();
        assert!(s.core_rejudge_due(CORE).unwrap().is_some());
        assert!(!pass_keys(&s).is_empty());
    }

    /// A rules change's pass is never dropped by the healing. On a store
    /// judged by this build's core, a change records this core, so the
    /// pass runs. A change on a store last judged by a newer core, made
    /// before this older build first lowers its marker, records the newer
    /// core: this build returns no pass there, as before, and keeps it, so
    /// the next upgrade resumes it.
    #[test]
    fn a_rules_change_pass_is_never_dropped() {
        for judged in [CORE, CORE + 1] {
            let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
            s.seed_core_marker(judged).unwrap();
            let ids: Vec<i64> = (1..=3).map(|n| store_row(&s, n)).collect();
            s.advance_core_seen(judged).unwrap();
            assert_eq!(setting(&s, CORE_SEEN_KEY), Some(ids[2]));
            s.set_pack_switch("malware", false).unwrap();
            assert_eq!(setting(&s, CORE_PASS_KEY), Some(judged), "{judged}");
            let due = s.core_rejudge_due(CORE).unwrap();
            assert_eq!(setting(&s, CORE_PASS_KEY), Some(judged), "{judged}");
            if judged == CORE {
                let pass = due.unwrap();
                assert_eq!((pass.phase, pass.start, pass.after), (1, 0, 0));
            } else {
                // The downgrade: marker lowered, pass kept, none run.
                assert_eq!(due, None);
                assert_eq!(setting(&s, CORE_JUDGED_KEY), Some(CORE));
                let pass = s.core_rejudge_due(judged).unwrap().unwrap();
                assert_eq!((pass.phase, pass.start, pass.after), (1, 0, 0));
                assert_eq!(setting(&s, CORE_PASS_KEY), Some(judged));
            }
        }
    }

    /// A real re-judge (a newer core than the store was judged by, then a
    /// filter change part way) runs, and resumes where it was after a
    /// restart: neither the marker's seed nor the healing touches it.
    #[test]
    fn a_core_change_re_judges_and_resumes_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let ids: Vec<i64> = {
            let mut s = Store::open(&path, StoreConfig::default()).unwrap();
            s.seed_core_marker(CORE - 1).unwrap();
            let ids: Vec<i64> = (1..=4).map(|n| store_row(&s, n)).collect();
            s.advance_core_seen(CORE - 1).unwrap();
            assert_eq!(s.core_rejudge_due(CORE - 1).unwrap(), None);
            ids
        };
        // A build with a newer core starts: every torrent is due.
        {
            let mut s = Store::open(&path, StoreConfig::default()).unwrap();
            s.seed_core_marker(CORE).unwrap();
            let pass = s.core_rejudge_due(CORE).unwrap().unwrap();
            assert_eq!((pass.phase, pass.start, pass.after), (1, 0, 0));
            s.set_core_rejudge(
                CORE,
                &CorePass {
                    after: ids[1],
                    found: 2,
                    ..pass
                },
            )
            .unwrap();
            // Nothing this build stores moves the mark while it runs.
            s.advance_core_seen(CORE).unwrap();
            assert_eq!(setting(&s, CORE_SEEN_KEY), Some(ids[3]));
            assert_eq!(setting(&s, CORE_JUDGED_KEY), Some(CORE - 1));
        }
        // Restarted: on from its place.
        let epoch = {
            let mut s = Store::open(&path, StoreConfig::default()).unwrap();
            s.seed_core_marker(CORE).unwrap();
            let pass = s.core_rejudge_due(CORE).unwrap().unwrap();
            assert_eq!((pass.phase, pass.after, pass.found), (1, ids[1], 2));
            assert_eq!(setting(&s, CORE_PASS_KEY), Some(CORE));
            // A filter change part way starts it again, totals kept.
            s.set_pack_switch("malware", false).unwrap();
            let again = s.core_rejudge_due(CORE).unwrap().unwrap();
            assert_eq!((again.phase, again.after, again.found), (1, 0, 2));
            assert!(again.epoch > pass.epoch);
            s.set_core_rejudge(
                CORE,
                &CorePass {
                    after: ids[2],
                    ..again
                },
            )
            .unwrap();
            again.epoch
        };
        // Restarted again: on from the new place, then finished.
        let mut s = Store::open(&path, StoreConfig::default()).unwrap();
        s.seed_core_marker(CORE).unwrap();
        let pass = s.core_rejudge_due(CORE).unwrap().unwrap();
        assert_eq!((pass.phase, pass.after, pass.epoch), (1, ids[2], epoch));
        assert!(s.finish_core_rejudge_from(CORE, pass.epoch).unwrap());
        assert_eq!(setting(&s, CORE_JUDGED_KEY), Some(CORE));
        assert_eq!(s.core_rejudge_due(CORE).unwrap(), None);
    }
}
