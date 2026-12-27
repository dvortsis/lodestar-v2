//! Your rules, pack switches, the CSX-5 override list, exceptions and
//! *Always allow* (architecture §20.7), as plain rows. Their meaning
//! belongs to the filter engine; queries are kept as query text and
//! parsed by it.
//!
//! The pack versions this install applied (RP-0) are kept beside them in
//! `settings` rows ([`PackVersionRows`]): read with the rule set, so every
//! engine load sees them, but never written by [`Store::replace_rule_set`],
//! so Undo never changes them.
//!
//! Pack-rule overrides (RP-2) are `settings` rows too, one per overridden
//! rule ([`PACK_OVERRIDE_PREFIX`]), and part of the rule set: Undo
//! snapshots and restores them with everything else.

use rusqlite::types::ValueRef;
use rusqlite::{OptionalExtension, params};

use crate::{Result, Store};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRow {
    pub id: i64,
    pub query: String,
    pub action: u8,
    pub enabled: bool,
    pub shadow_until: Option<i64>,
    pub unless_query: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideRow {
    pub id: i64,
    /// 0 exact torrents, 1 keyword, 2 query.
    pub kind: u8,
    pub value: Vec<u8>,
    /// 0 override, 1 neutralize.
    pub strength: u8,
    pub scope: Option<String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub shadow_until: Option<i64>,
    pub hits: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionRow {
    pub id: i64,
    pub rule: String,
    /// 0 exact torrents, 2 query, 3 payload signature.
    pub kind: u8,
    pub value: Vec<u8>,
}

/// The two identical `settings` rows recording, per pack rule, the
/// version this install applied (`lodestar_filter`'s `packs::upgrade`).
pub const PACKS_APPLIED_KEYS: [&str; 2] = ["filter.packs.applied", "filter.packs.applied.2"];
/// The durable marker that pack versions were seeded.
pub const PACKS_SEEDED_KEY: &str = "filter.packs.seeded";

/// The `settings` key prefix of a pack-rule override: one row per rule,
/// `filter.pack_override:MW-1`. The value's meaning is the filter
/// engine's (`packs::overrides`).
pub const PACK_OVERRIDE_PREFIX: &str = "filter.pack_override:";
/// The `settings` row a rollback writes the store's pack switches to when
/// the copy it restores has no pack tables (`snapshots::carry_packs`):
/// `id=0|1` lines, read by [`Store::apply_pack_defaults`] once the copy
/// is upgraded.
pub(crate) const PACKS_CARRIED_KEY: &str = "packs.carried";

/// One pack-rule override row: `(pack rule id, value as stored)`, the
/// value's text, or its bytes when it doesn't read as text.
pub type PackOverrideRow = (String, std::result::Result<String, Vec<u8>>);

/// A `settings` row as stored: `None` when there's no row, `Ok` with its
/// text, or `Err` with the raw bytes of a value that doesn't read as text
/// (a blob, a number, bytes that aren't UTF-8). A row that exists counts
/// as state, readable or not. Plain types, so the filter engine reads it
/// without naming this module's types.
pub type StoredText = Option<std::result::Result<String, Vec<u8>>>;

/// The pack-version rows as stored. Their meaning is the filter engine's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackVersionRows {
    /// [`PACKS_APPLIED_KEYS`], in that order.
    pub applied: [StoredText; 2],
    /// [`PACKS_SEEDED_KEY`].
    pub seeded: StoredText,
}

impl PackVersionRows {
    /// Whether any of the rows exists, readable or not.
    pub fn any(&self) -> bool {
        self.applied.iter().any(Option::is_some) || self.seeded.is_some()
    }
}

/// What [`Store::seed_pack_versions`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PackSeed {
    /// The rule set had rows before seeding (an upgraded install, or one
    /// whose pack-version rows were all lost): reported, never silent.
    pub rule_set_nonempty: bool,
    /// The copied rule's switch was copied to the new one.
    pub switch_copied: bool,
    /// Exceptions copied from the copied rule to the new one.
    pub exceptions_copied: usize,
}

/// Everything the rule layers load.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleSet {
    pub rules: Vec<RuleRow>,
    /// `(pack name or pack rule id, enabled)`.
    pub pack_switches: Vec<(String, bool)>,
    pub overrides: Vec<OverrideRow>,
    pub exceptions: Vec<ExceptionRow>,
    /// `(id, query)`.
    pub allow: Vec<(i64, String)>,
    /// The pack-version rows. Not part of what Undo restores.
    pub pack_versions: PackVersionRows,
    /// Pack-rule overrides: `(pack rule id, value as stored)`, by id. A
    /// value that doesn't read as text is kept as its bytes, so it stays
    /// unreadable (and fails closed) across an Undo.
    pub pack_overrides: Vec<PackOverrideRow>,
}

/// A `settings` row's value ([`StoredText`]).
fn stored_text(conn: &rusqlite::Connection, key: &str) -> Result<StoredText> {
    Ok(conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            Ok(text_or_bytes(r.get_ref(0)?))
        })
        .optional()?)
}

/// A stored value as [`StoredText`] reads it.
pub(crate) fn text_or_bytes(v: ValueRef<'_>) -> std::result::Result<String, Vec<u8>> {
    match v {
        ValueRef::Text(b) => {
            std::str::from_utf8(b).map_or_else(|_| Err(b.to_vec()), |t| Ok(t.to_owned()))
        }
        ValueRef::Blob(b) => Err(b.to_vec()),
        ValueRef::Null => Err(Vec::new()),
        ValueRef::Integer(n) => Err(n.to_string().into_bytes()),
        ValueRef::Real(x) => Err(x.to_string().into_bytes()),
    }
}

/// Every pack-rule override row, by key.
fn pack_override_rows(conn: &rusqlite::Connection) -> Result<Vec<PackOverrideRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT key, value FROM settings WHERE substr(key, 1, ?1) = ?2 ORDER BY key",
    )?;
    let rows = stmt.query_map(
        params![PACK_OVERRIDE_PREFIX.len() as i64, PACK_OVERRIDE_PREFIX],
        |r| {
            let key: String = r.get(0)?;
            Ok((
                key[PACK_OVERRIDE_PREFIX.len()..].to_owned(),
                text_or_bytes(r.get_ref(1)?),
            ))
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The stored torrents a rule change puts aside, in its own transaction,
/// to wait until today's filter judges them (§20.3): nothing serves them
/// meanwhile ([`Store::serves`]), and the writer judges them at once,
/// serving again each the rules don't hold back
/// (`docs/decisions/2026-11-29-X-filter03-fix-b.md`).
#[derive(Debug, Clone, Copy)]
struct Aside<'a> {
    /// The torrents the search index found for the rule's query.
    ids: &'a [i64],
    /// The index's watermark when it was searched: every torrent stored
    /// after it is put aside too, since the search didn't see it.
    after: i64,
}

/// The most stored torrents one rule change puts aside (runner call); a
/// change with more is judged by the re-judge of every stored torrent.
pub const MAX_ASIDE: usize = 100_000;

/// Puts `aside`'s torrents aside, in `tx`: those of its ids stored in `tx`,
/// and every one stored after its watermark, unless that's more than
/// [`MAX_ASIDE`] in all. Returns how many it put aside.
fn put_aside(tx: &rusqlite::Connection, aside: &Aside<'_>) -> Result<usize> {
    Ok(put_aside_within(tx, aside.ids, aside.after)?.unwrap_or(0))
}

/// [`put_aside`] of `ids` and every torrent stored after `after`; `None`,
/// with nothing put aside, when that's more than [`MAX_ASIDE`] in all.
pub(crate) fn put_aside_within(
    tx: &rusqlite::Connection,
    ids: &[i64],
    after: i64,
) -> Result<Option<usize>> {
    let since: i64 = tx.query_row(
        "SELECT count(*) FROM (SELECT 1 FROM torrents WHERE id > ?1 LIMIT ?2)",
        params![after, MAX_ASIDE as i64 + 1],
        |r| r.get(0),
    )?;
    if since as usize + ids.len() > MAX_ASIDE {
        return Ok(None);
    }
    let found = ids;
    let mut ids: Vec<i64> = tx
        .prepare("SELECT id FROM torrents WHERE id > ?1")?
        .query_map([after], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    {
        let mut stored =
            tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM torrents WHERE id = ?1)")?;
        for &id in found {
            if id <= after && stored.query_row([id], |r| r.get::<_, bool>(0))? {
                ids.push(id);
            }
        }
    }
    crate::list_pending::hide_ids(tx, &ids).map(Some)
}

/// Puts aside, in `tx`, what `aside` names ([`put_aside`]) and every
/// stored torrent under `hashes` or a hash paired with one of them.
fn put_aside_all(
    tx: &rusqlite::Connection,
    aside: Option<(&[i64], i64)>,
    hashes: &[[u8; 20]],
) -> Result<()> {
    if let Some((ids, after)) = aside {
        put_aside(tx, &Aside { ids, after })?;
    }
    if !hashes.is_empty() {
        crate::list_pending::hide_under(tx, hashes)?;
    }
    Ok(())
}

/// Writes one pack-rule override row as stored: text as text, bytes as a
/// blob.
fn put_pack_override(
    conn: &rusqlite::Connection,
    rule: &str,
    value: &std::result::Result<String, Vec<u8>>,
) -> Result<()> {
    let key = format!("{PACK_OVERRIDE_PREFIX}{rule}");
    match value {
        Ok(t) => upsert_setting(conn, &key, t),
        Err(b) => {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, b],
            )?;
            Ok(())
        }
    }
}

fn pack_version_rows(conn: &rusqlite::Connection) -> Result<PackVersionRows> {
    Ok(PackVersionRows {
        applied: [
            stored_text(conn, PACKS_APPLIED_KEYS[0])?,
            stored_text(conn, PACKS_APPLIED_KEYS[1])?,
        ],
        seeded: stored_text(conn, PACKS_SEEDED_KEY)?,
    })
}

/// Pack `id`'s switch, when one is set.
fn pack_switch(conn: &rusqlite::Connection, id: &str) -> Result<Option<bool>> {
    Ok(conn
        .query_row(
            "SELECT enabled FROM pack_switches WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

/// The override list entries, in id order.
fn overrides_of(c: &rusqlite::Connection) -> Result<Vec<OverrideRow>> {
    let mut stmt = c.prepare(
        "SELECT id, kind, value, strength, scope, created_at, expires_at, shadow_until, hits
         FROM override_list ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(OverrideRow {
            id: r.get(0)?,
            kind: r.get(1)?,
            value: r.get(2)?,
            strength: r.get(3)?,
            scope: r.get(4)?,
            created_at: r.get(5)?,
            expires_at: r.get(6)?,
            shadow_until: r.get(7)?,
            hits: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn upsert_setting(conn: &rusqlite::Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

impl Store {
    pub fn rule_set(&self) -> Result<RuleSet> {
        let c = &self.conn;
        let mut set = RuleSet::default();
        let mut stmt = c.prepare(
            "SELECT id, query, action, enabled, shadow_until, unless_query FROM filter_rules
             ORDER BY position, id",
        )?;
        for r in stmt.query_map([], |r| {
            Ok(RuleRow {
                id: r.get(0)?,
                query: r.get(1)?,
                action: r.get(2)?,
                enabled: r.get(3)?,
                shadow_until: r.get(4)?,
                unless_query: r.get(5)?,
            })
        })? {
            set.rules.push(r?);
        }
        let mut stmt = c.prepare("SELECT id, enabled FROM pack_switches ORDER BY id")?;
        for r in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            set.pack_switches.push(r?);
        }
        set.overrides = overrides_of(c)?;
        let mut stmt =
            c.prepare("SELECT id, rule, kind, value FROM filter_exceptions ORDER BY id")?;
        for r in stmt.query_map([], |r| {
            Ok(ExceptionRow {
                id: r.get(0)?,
                rule: r.get(1)?,
                kind: r.get(2)?,
                value: r.get(3)?,
            })
        })? {
            set.exceptions.push(r?);
        }
        let mut stmt = c.prepare("SELECT id, query FROM filter_allow ORDER BY id")?;
        for r in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            set.allow.push(r?);
        }
        set.pack_versions = pack_version_rows(c)?;
        set.pack_overrides = pack_override_rows(c)?;
        Ok(set)
    }

    /// Writes (`Some`) or removes (`None`) one pack rule's override row.
    /// The value is the filter engine's encoding; it holds no author, time
    /// or reason.
    /// The stored torrents are judged again (§20.3), put due in the same
    /// transaction.
    pub fn set_pack_override(&mut self, rule: &str, value: Option<&str>) -> Result<()> {
        self.write_pack_override(rule, value, false)
    }

    /// [`Store::set_pack_override`] for a change that makes the packs hold
    /// more, and nothing less: recorded as such in the same transaction
    /// (§20.6).
    pub fn set_pack_override_strengthening(
        &mut self,
        rule: &str,
        value: Option<&str>,
    ) -> Result<()> {
        self.write_pack_override(rule, value, true)
    }

    fn write_pack_override(
        &mut self,
        rule: &str,
        value: Option<&str>,
        strengthens: bool,
    ) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        match value {
            Some(v) => put_pack_override(&tx, rule, &Ok(v.to_owned()))?,
            None => {
                tx.execute(
                    "DELETE FROM settings WHERE key = ?1",
                    [format!("{PACK_OVERRIDE_PREFIX}{rule}")],
                )?;
            }
        }
        // Holding more and nothing less, a library scan finds what it
        // holds (§20.6); otherwise every stored torrent is judged again.
        if strengthens {
            crate::pack_scan::note_strengthened(&tx)?;
        } else {
            crate::filter::core_due_from_start(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The pack-version rows alone.
    pub fn pack_version_rows(&self) -> Result<PackVersionRows> {
        pack_version_rows(&self.conn)
    }

    /// Seeds the pack versions once, in one transaction, only when none
    /// of the pack-version rows exists (readable or not): both applied
    /// rows as `applied`, the marker, a copy of `copy_from`'s stored
    /// switch as `copy_to`'s (when `copy_from` has one and `copy_to`
    /// doesn't), and a copy of every exception to `copy_from` for
    /// `copy_to` (one with the same match already there isn't copied
    /// again). The marker's value is `1`, or `marker_with_rules` when the
    /// rule set already had rows, so such a seeding is never silent.
    /// Returns `None` when any row exists: nothing is written.
    pub fn seed_pack_versions(
        &mut self,
        applied: &str,
        copy_from: &str,
        copy_to: &str,
        marker_with_rules: &str,
    ) -> Result<Option<PackSeed>> {
        let tx = crate::begin_write(&mut self.conn)?;
        if pack_version_rows(&tx)?.any() {
            return Ok(None);
        }
        let mut seed = PackSeed::default();
        for table in [
            "filter_rules",
            "pack_switches",
            "override_list",
            "filter_exceptions",
            "filter_allow",
        ] {
            let any: bool =
                tx.query_row(&format!("SELECT EXISTS (SELECT 1 FROM {table})"), [], |r| {
                    r.get(0)
                })?;
            seed.rule_set_nonempty |= any;
        }
        for key in PACKS_APPLIED_KEYS {
            upsert_setting(&tx, key, applied)?;
        }
        let from: Option<bool> = tx
            .query_row(
                "SELECT enabled FROM pack_switches WHERE id = ?1",
                [copy_from],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(on) = from {
            seed.switch_copied = tx.execute(
                "INSERT OR IGNORE INTO pack_switches (id, enabled) VALUES (?1, ?2)",
                params![copy_to, on],
            )? > 0;
        }
        seed.exceptions_copied = tx.execute(
            "INSERT INTO filter_exceptions (rule, kind, value)
             SELECT ?2, e.kind, e.value FROM filter_exceptions e
             WHERE e.rule = ?1 AND NOT EXISTS (
                 SELECT 1 FROM filter_exceptions f
                 WHERE f.rule = ?2 AND f.kind = e.kind AND f.value = e.value)
             ORDER BY e.id",
            params![copy_from, copy_to],
        )?;
        let marker = if seed.rule_set_nonempty {
            marker_with_rules
        } else {
            "1"
        };
        upsert_setting(&tx, PACKS_SEEDED_KEY, marker)?;
        // The versions that apply, and a switch, may differ from those the
        // stored torrents were judged by: every one is judged again, and no
        // library scan stands for it (§20.6).
        crate::filter::core_due_from_start(&tx)?;
        tx.commit()?;
        Ok(Some(seed))
    }

    /// Writes the pack-version rows in one transaction: each applied row
    /// that's `Some`, the marker when it's missing (one there is kept), and with `switch` a pack switch too, so
    /// a pack turned on and the versions it records land together.
    pub fn write_pack_versions(
        &mut self,
        applied: [Option<&str>; 2],
        switch: Option<(&str, bool)>,
    ) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut versions = false;
        for (key, text) in PACKS_APPLIED_KEYS.iter().zip(applied) {
            if let Some(text) = text {
                versions |= stored_text(&tx, key)? != Some(Ok(text.to_owned()));
                upsert_setting(&tx, key, text)?;
            }
        }
        let mut changed = versions;
        tx.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, '1')",
            [PACKS_SEEDED_KEY],
        )?;
        if let Some((id, on)) = switch {
            let switched = pack_switch(&tx, id)? != Some(on);
            changed |= switched;
            tx.execute(
                "INSERT OR REPLACE INTO pack_switches (id, enabled) VALUES (?1, ?2)",
                params![id, on],
            )?;
            // Turned on, and no version changed with it: the packs hold
            // more, and nothing less, and a library scan finds what they
            // hold (§20.6).
            if switched && on && !versions {
                crate::pack_scan::note_strengthened(&tx)?;
                tx.commit()?;
                return Ok(());
            }
        }
        // Other pack rules, or a pack switched off or with its versions:
        // the stored torrents are judged again (§20.3).
        if changed {
            crate::filter::core_due_from_start(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Applies this build's pack defaults once, in one transaction (RP-DEF,
    /// `docs/decisions/2026-11-05-RP-DEF.md`); the meaning is the filter
    /// engine's (`packs::upgrade::ensure_seeded`).
    /// - **`on`, a fresh store:** only while [`crate::PACKS_FRESH_KEY`] is
    ///   there. Each of `packs` without a switch row gets an on row, `applied`
    ///   (when given) is written to both applied rows with the seeded marker,
    ///   and the fresh marker is consumed.
    /// - **Not `on`, an existing store:** only while neither marker is
    ///   there. Each of `packs` without a switch row gets an explicit off
    ///   row, so nothing flips.
    ///
    /// Either way [`crate::PACKS_DEFAULTS_KEY`] is set. A row already there
    /// is never changed: it's a choice. Returns whether it wrote anything.
    pub fn apply_pack_defaults(
        &mut self,
        on: bool,
        packs: &[&str],
        applied: Option<[&str; 2]>,
    ) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let has = |key: &str| -> Result<bool> {
            Ok(tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM settings WHERE key = ?1)",
                [key],
                |r| r.get(0),
            )?)
        };
        let fresh = has(crate::PACKS_FRESH_KEY)?;
        let ready = if on {
            fresh
        } else {
            !fresh && !has(crate::PACKS_DEFAULTS_KEY)?
        };
        if !ready {
            return Ok(false);
        }
        // The switches a rollback carried to a store without pack tables
        // come first: they're your choices.
        let carried: Option<String> = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [PACKS_CARRIED_KEY],
                |r| r.get(0),
            )
            .optional()?;
        for (id, on) in carried
            .iter()
            .flat_map(|t| t.lines())
            .filter_map(|l| l.split_once('='))
        {
            tx.execute(
                "INSERT OR IGNORE INTO pack_switches (id, enabled) VALUES (?1, ?2)",
                params![id, on == "1"],
            )?;
        }
        tx.execute("DELETE FROM settings WHERE key = ?1", [PACKS_CARRIED_KEY])?;
        for id in packs {
            tx.execute(
                "INSERT OR IGNORE INTO pack_switches (id, enabled) VALUES (?1, ?2)",
                params![id, on],
            )?;
        }
        if let Some(applied) = applied {
            for (key, text) in PACKS_APPLIED_KEYS.iter().zip(applied) {
                upsert_setting(&tx, key, text)?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, '1')",
                [PACKS_SEEDED_KEY],
            )?;
        }
        upsert_setting(&tx, crate::PACKS_DEFAULTS_KEY, "1")?;
        tx.execute(
            "DELETE FROM settings WHERE key = ?1",
            [crate::PACKS_FRESH_KEY],
        )?;
        // Switches and versions the stored torrents weren't judged by: every
        // one is judged again, and no library scan stands for it (§20.6).
        crate::filter::core_due_from_start(&tx)?;
        tx.commit()?;
        Ok(true)
    }

    /// Adds a rule at the end of the list. Each change to your rules or
    /// the packs has the stored torrents judged again (§20.3), put due in
    /// the change's own transaction.
    pub fn add_rule(
        &mut self,
        query: &str,
        action: u8,
        shadow_until: Option<i64>,
        unless_query: Option<&str>,
    ) -> Result<i64> {
        self.add_rule_aside(query, action, shadow_until, unless_query, None)
    }

    /// [`Store::add_rule`], putting stored torrents aside to be judged at
    /// once, in the same transaction: `aside` is the ids a search of the
    /// index found for the rule's query, and the index's watermark when it
    /// was searched ([`Aside`]).
    pub fn add_rule_aside(
        &mut self,
        query: &str,
        action: u8,
        shadow_until: Option<i64>,
        unless_query: Option<&str>,
        aside: Option<(&[i64], i64)>,
    ) -> Result<i64> {
        let tx = crate::begin_write(&mut self.conn)?;
        tx.execute(
            "INSERT INTO filter_rules (position, query, action, shadow_until, unless_query)
             VALUES ((SELECT coalesce(max(position), 0) + 1 FROM filter_rules), ?1, ?2, ?3, ?4)",
            params![query, action, shadow_until, unless_query],
        )?;
        let id = tx.last_insert_rowid();
        crate::filter::core_due_from_start(&tx)?;
        if let Some((ids, after)) = aside {
            put_aside(&tx, &Aside { ids, after })?;
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn update_rule(&mut self, r: &RuleRow) -> Result<bool> {
        self.update_rule_aside(r, None)
    }

    /// [`Store::update_rule`], putting stored torrents aside to be judged
    /// at once, in the same transaction, when the rule is there: `aside`
    /// as for [`Store::add_rule_aside`].
    pub fn update_rule_aside(&mut self, r: &RuleRow, aside: Option<(&[i64], i64)>) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let n = tx.execute(
            "UPDATE filter_rules SET query = ?2, action = ?3, enabled = ?4, shadow_until = ?5,
                 unless_query = ?6 WHERE id = ?1",
            params![
                r.id,
                r.query,
                r.action,
                r.enabled,
                r.shadow_until,
                r.unless_query
            ],
        )?;
        if n > 0 {
            crate::filter::core_due_from_start(&tx)?;
            if let Some((ids, after)) = aside {
                put_aside(&tx, &Aside { ids, after })?;
            }
        }
        tx.commit()?;
        Ok(n > 0)
    }

    pub fn remove_rule(&mut self, id: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let n = tx.execute("DELETE FROM filter_rules WHERE id = ?1", [id])?;
        if n > 0 {
            crate::filter::core_due_from_start(&tx)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    pub fn set_pack_switch(&mut self, id: &str, enabled: bool) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        let changed = pack_switch(&tx, id)? != Some(enabled);
        tx.execute(
            "INSERT OR REPLACE INTO pack_switches (id, enabled) VALUES (?1, ?2)",
            params![id, enabled],
        )?;
        if changed {
            // Turned on, the packs hold more and nothing less, and a
            // library scan finds what they hold (§20.6); turned off, every
            // stored torrent is judged again.
            if enabled {
                crate::pack_scan::note_strengthened(&tx)?;
            } else {
                crate::filter::core_due_from_start(&tx)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_override(
        &mut self,
        kind: u8,
        value: &[u8],
        strength: u8,
        scope: Option<&str>,
        created_at: i64,
        expires_at: Option<i64>,
        shadow_until: Option<i64>,
    ) -> Result<i64> {
        let tx = crate::begin_write(&mut self.conn)?;
        tx.execute(
            "INSERT INTO override_list
                 (kind, value, strength, scope, created_at, expires_at, shadow_until)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                kind,
                value,
                strength,
                scope,
                created_at,
                expires_at,
                shadow_until
            ],
        )?;
        let id = tx.last_insert_rowid();
        // A mark it lifts goes from the stored torrents too (§20.3).
        crate::filter::core_due_from_start(&tx)?;
        tx.commit()?;
        Ok(id)
    }

    /// Removing it can make the core hold a stored torrent it let
    /// through: the core re-judge is put due in the same transaction.
    pub fn remove_override(&mut self, id: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let n = tx.execute("DELETE FROM override_list WHERE id = ?1", [id])?;
        if n > 0 {
            crate::filter::gate_core(&tx)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    /// A mark it lifts goes from the stored torrents too (§20.3).
    pub fn add_exception(&mut self, rule: &str, kind: u8, value: &[u8]) -> Result<i64> {
        let tx = crate::begin_write(&mut self.conn)?;
        tx.execute(
            "INSERT INTO filter_exceptions (rule, kind, value) VALUES (?1, ?2, ?3)",
            params![rule, kind, value],
        )?;
        let id = tx.last_insert_rowid();
        crate::filter::core_due_from_start(&tx)?;
        tx.commit()?;
        Ok(id)
    }

    /// Removing it can make the core hold a stored torrent it let
    /// through: the core re-judge is put due in the same transaction.
    pub fn remove_exception(&mut self, id: i64) -> Result<bool> {
        self.remove_exception_aside(id, None, &[])
    }

    /// [`Store::remove_exception`], putting stored torrents aside to be
    /// judged at once, in the same transaction, when the exception is
    /// there: `aside` and `hashes` as for [`Store::replace_rule_set_aside`].
    pub fn remove_exception_aside(
        &mut self,
        id: i64,
        aside: Option<(&[i64], i64)>,
        hashes: &[[u8; 20]],
    ) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let n = tx.execute("DELETE FROM filter_exceptions WHERE id = ?1", [id])?;
        if n > 0 {
            crate::filter::core_due_from_start(&tx)?;
            put_aside_all(&tx, aside, hashes)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    /// A mark it lifts goes from the stored torrents too (§20.3).
    pub fn add_allow(&mut self, query: &str) -> Result<i64> {
        let tx = crate::begin_write(&mut self.conn)?;
        tx.execute("INSERT INTO filter_allow (query) VALUES (?1)", [query])?;
        let id = tx.last_insert_rowid();
        crate::filter::core_due_from_start(&tx)?;
        tx.commit()?;
        Ok(id)
    }

    /// Removing it can make the core hold a stored torrent it let
    /// through: the core re-judge is put due in the same transaction.
    pub fn remove_allow(&mut self, id: i64) -> Result<bool> {
        self.remove_allow_aside(id, None)
    }

    /// [`Store::remove_allow`], putting stored torrents aside to be judged
    /// at once, in the same transaction, when the entry is there: `aside`
    /// as for [`Store::add_rule_aside`].
    pub fn remove_allow_aside(&mut self, id: i64, aside: Option<(&[i64], i64)>) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let n = tx.execute("DELETE FROM filter_allow WHERE id = ?1", [id])?;
        if n > 0 {
            crate::filter::core_due_from_start(&tx)?;
            put_aside_all(&tx, aside, &[])?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    pub fn add_fixture(&mut self, rule: &str, must_match: bool, tokens: &[u8]) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO filter_fixtures (rule, must_match, tokens) VALUES (?1, ?2, ?3)",
            params![rule, must_match, tokens],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// `(id, must_match, tokens)` for one rule.
    pub fn fixtures(&self, rule: &str) -> Result<Vec<(i64, bool, Vec<u8>)>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id, must_match, tokens FROM filter_fixtures WHERE rule = ?1")?;
        let rows = stmt.query_map([rule], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Replaces every rule-layer table, and the pack-rule override rows,
    /// with `set` (one-step Undo). The
    /// pack-version rows are left as they are: Undo restores rule-set
    /// edits, never versions, so it can't undo an acceptance or accept a
    /// pending version.
    /// The core re-judge is put due in the same transaction: the set
    /// replaced (Undo) can make the core hold more.
    pub fn replace_rule_set(&mut self, set: &RuleSet) -> Result<()> {
        self.replace_rule_set_aside(set, None, &[])
    }

    /// [`Store::replace_rule_set`], putting stored torrents aside to be
    /// judged at once, in the same transaction: `aside` as for
    /// [`Store::add_rule_aside`], and every one stored under `hashes` or a
    /// hash paired with one of them.
    pub fn replace_rule_set_aside(
        &mut self,
        set: &RuleSet,
        aside: Option<(&[i64], i64)>,
        hashes: &[[u8; 20]],
    ) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        crate::filter::core_due_from_start(&tx)?;
        // An override list entry it doesn't keep as it is makes the core
        // hold more: the store serves only what the re-judge has judged.
        let kept = |o: &OverrideRow| {
            set.overrides.iter().any(|k| {
                (k.id, k.kind, &k.value, k.strength, &k.scope)
                    == (o.id, o.kind, &o.value, o.strength, &o.scope)
                    && (k.expires_at, k.shadow_until) == (o.expires_at, o.shadow_until)
            })
        };
        if !overrides_of(&tx)?.iter().all(kept) {
            crate::filter::gate_core(&tx)?;
        }
        for table in [
            "filter_rules",
            "pack_switches",
            "override_list",
            "filter_exceptions",
            "filter_allow",
        ] {
            tx.execute(&format!("DELETE FROM {table}"), [])?;
        }
        tx.execute(
            "DELETE FROM settings WHERE substr(key, 1, ?1) = ?2",
            params![PACK_OVERRIDE_PREFIX.len() as i64, PACK_OVERRIDE_PREFIX],
        )?;
        for (rule, value) in &set.pack_overrides {
            put_pack_override(&tx, rule, value)?;
        }
        for (i, r) in set.rules.iter().enumerate() {
            tx.execute(
                "INSERT INTO filter_rules
                     (id, position, query, action, enabled, shadow_until, unless_query)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    r.id,
                    i as i64 + 1,
                    r.query,
                    r.action,
                    r.enabled,
                    r.shadow_until,
                    r.unless_query
                ],
            )?;
        }
        for (id, on) in &set.pack_switches {
            tx.execute(
                "INSERT INTO pack_switches (id, enabled) VALUES (?1, ?2)",
                params![id, on],
            )?;
        }
        for o in &set.overrides {
            tx.execute(
                "INSERT INTO override_list (id, kind, value, strength, scope, created_at,
                     expires_at, shadow_until, hits)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    o.id,
                    o.kind,
                    o.value,
                    o.strength,
                    o.scope,
                    o.created_at,
                    o.expires_at,
                    o.shadow_until,
                    o.hits
                ],
            )?;
        }
        for e in &set.exceptions {
            tx.execute(
                "INSERT INTO filter_exceptions (id, rule, kind, value) VALUES (?1, ?2, ?3, ?4)",
                params![e.id, e.rule, e.kind, e.value],
            )?;
        }
        for (id, q) in &set.allow {
            tx.execute(
                "INSERT INTO filter_allow (id, query) VALUES (?1, ?2)",
                params![id, q],
            )?;
        }
        put_aside_all(&tx, aside, hashes)?;
        tx.commit()?;
        Ok(())
    }

    /// Keeps a snapshot of the rule set for one-step Undo, replacing the
    /// last one.
    pub fn save_previous(&mut self, data: &[u8]) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO rule_set_prev (id, data) VALUES (1, ?1)",
            [data],
        )?;
        Ok(())
    }

    pub fn previous(&self) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row("SELECT data FROM rule_set_prev WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()?)
    }
}

/// Your correction to one torrent's classification (§20.9).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClassCorrection {
    /// `Some(true)`: Is adult. `Some(false)`: Not adult.
    pub adult: Option<bool>,
    pub not_junk: bool,
}

impl Store {
    /// Sets or clears (`ClassCorrection::default()`) a torrent's
    /// correction. Returns false when the torrent isn't stored. The caller
    /// re-enriches the torrent, which logs it for re-indexing.
    pub fn set_correction(&mut self, id: i64, c: ClassCorrection) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let exists = tx
            .query_row("SELECT 1 FROM torrents WHERE id = ?1", [id], |_| Ok(()))
            .optional()?
            .is_some();
        if exists {
            if c == ClassCorrection::default() {
                tx.execute("DELETE FROM class_corrections WHERE torrent_id = ?1", [id])?;
            } else {
                tx.execute(
                    "INSERT INTO class_corrections (torrent_id, adult, not_junk)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT (torrent_id) DO UPDATE
                     SET adult = excluded.adult, not_junk = excluded.not_junk",
                    params![id, c.adult, c.not_junk],
                )?;
            }
            // Enrichment classified under the old correction is no longer
            // written over it (§20.9).
            bump_class_gen(&tx)?;
        }
        tx.commit()?;
        Ok(exists)
    }

    pub fn correction(&self, id: i64) -> Result<Option<ClassCorrection>> {
        Ok(self
            .conn
            .prepare_cached("SELECT adult, not_junk FROM class_corrections WHERE torrent_id = ?1")?
            .query_row([id], |r| {
                Ok(ClassCorrection {
                    adult: r.get(0)?,
                    not_junk: r.get(1)?,
                })
            })
            .optional()?)
    }

    /// Your correction of the torrent stored under a record's swarm
    /// `hashes`: the first row under them whose own key is one of them, as
    /// only that row is rewritten (`upgrade_unverified`). The default when
    /// none is stored or you haven't corrected it.
    pub fn correction_over(&self, hashes: &[[u8; 20]]) -> Result<ClassCorrection> {
        for h in hashes {
            let Some(id) = self.find(&lodestar_metainfo::InfoHash(*h))? else {
                continue;
            };
            let own = self.correction(id)?;
            let key: Option<[u8; 20]> = self
                .conn
                .prepare_cached("SELECT info_hash FROM torrents WHERE id = ?1")?
                .query_row([id], |r| r.get(0))
                .optional()?;
            if key.is_some_and(|k| hashes.contains(&k)) {
                return Ok(own.unwrap_or_default());
            }
        }
        Ok(ClassCorrection::default())
    }

    /// Your corrections, by torrent id, at most `limit`.
    pub fn corrections(&self, limit: usize) -> Result<Vec<(i64, ClassCorrection)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT torrent_id, adult, not_junk FROM class_corrections
             ORDER BY torrent_id LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok((
                r.get(0)?,
                ClassCorrection {
                    adult: r.get(1)?,
                    not_junk: r.get(2)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Adds a classification rule: `(query, adult)`.
    pub fn add_class_rule(&mut self, query: &str, adult: bool) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO class_rules (query, adult) VALUES (?1, ?2)",
            params![query, adult],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Removes a classification rule, returning its query.
    pub fn remove_class_rule(&mut self, id: i64) -> Result<Option<String>> {
        let tx = crate::begin_write(&mut self.conn)?;
        let query: Option<String> = tx
            .query_row("SELECT query FROM class_rules WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        tx.execute("DELETE FROM class_rules WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(query)
    }

    /// Classification rules, oldest first: `(id, query, adult)`.
    pub fn class_rules(&self) -> Result<Vec<(i64, String, bool)>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id, query, adult FROM class_rules ORDER BY id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Marks stored torrents' enrichment as outdated, so background
    /// enrichment classifies them again. Returns how many are marked now;
    /// one that already was isn't written again.
    ///
    /// Written in transactions of [`MARK_CHUNK`] rows, so the ingest
    /// writer never waits long for the database.
    pub fn mark_unenriched(&mut self, ids: &[i64]) -> Result<usize> {
        let mut n = 0;
        for chunk in ids.chunks(MARK_CHUNK) {
            let tx = crate::begin_write(&mut self.conn)?;
            {
                let mut ver = tx.prepare_cached(
                    "SELECT parser_ver FROM torrent_parsed WHERE torrent_id = ?1",
                )?;
                let mut mark = tx.prepare_cached(
                    "UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id = ?1",
                )?;
                for id in chunk {
                    let ver: Option<i64> = ver.query_row([id], |r| r.get(0)).optional()?;
                    if ver.is_some_and(|v| v != 0) {
                        mark.execute([id])?;
                    }
                    n += usize::from(ver.is_some());
                }
            }
            tx.commit()?;
        }
        Ok(n)
    }

    /// Marks the stored torrents with ids above `after` up to `to` for
    /// background enrichment, in one statement: the caller keeps the
    /// range to [`MARK_CHUNK`] ids. Returns how many are marked now; one
    /// that already was isn't written again.
    pub fn mark_unenriched_range(&mut self, after: i64, to: i64) -> Result<usize> {
        self.conn
            .prepare_cached(
                "UPDATE torrent_parsed SET parser_ver = 0
                 WHERE torrent_id > ?1 AND torrent_id <= ?2 AND parser_ver != 0",
            )?
            .execute([after, to])?;
        let n: i64 = self
            .conn
            .prepare_cached(
                "SELECT count(*) FROM torrent_parsed WHERE torrent_id > ?1 AND torrent_id <= ?2",
            )?
            .query_row([after, to], |r| r.get(0))?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// Stored torrents with ids above `after` that hold claims, ascending,
    /// at most `limit`: a claim can make the stored record differ from
    /// what detection makes of the torrent (an identification's title).
    pub fn claimed_after(&self, after: i64, limit: usize) -> Result<Vec<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT DISTINCT torrent_id FROM torrent_claims WHERE torrent_id > ?1
                 ORDER BY torrent_id LIMIT ?2",
            )?
            .query_map(params![after, limit as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Marks, among stored torrents with ids above `after` up to `to`, those
    /// that may have another reading, for background enrichment: a legacy
    /// encoding recorded that isn't UTF-8; or none recorded and a name
    /// that isn't plain ASCII or is kept as raw bytes; or none recorded and
    /// a file tree in another encoding than UTF-8 or with a path segment
    /// that isn't plain ASCII. A tree that can't be read is marked. The
    /// caller walks the ids in chunks. Returns how many were marked.
    pub fn mark_unenriched_readings(&mut self, after: i64, to: i64) -> Result<usize> {
        let mut n = self.conn.execute(
            "UPDATE torrent_parsed SET parser_ver = 0
             WHERE torrent_id IN (
                 SELECT id FROM torrents
                 WHERE id > ?1 AND id <= ?2
                   AND ((legacy_enc IS NOT NULL AND legacy_enc != 0)
                        OR (legacy_enc IS NULL
                            AND (name GLOB '*[^ -~]*' OR name_raw IS NOT NULL))))",
            params![after, to],
        )?;
        let rest: Vec<i64> = self
            .conn
            .prepare_cached(
                "SELECT id FROM torrents
                 WHERE id > ?1 AND id <= ?2 AND legacy_enc IS NULL
                   AND name_raw IS NULL AND name NOT GLOB '*[^ -~]*'",
            )?
            .query_map(params![after, to], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut marked = Vec::new();
        for id in rest {
            let other = match self.files(id) {
                Ok(Some(tree)) => {
                    tree.encoding != lodestar_metainfo::TextEncoding::UTF8
                        || tree
                            .files
                            .iter()
                            .flat_map(|f| f.path.iter())
                            .any(|s| !s.is_ascii())
                }
                Ok(None) | Err(_) => true,
            };
            if other {
                marked.push(id);
            }
        }
        n += self.mark_unenriched(&marked)?;
        Ok(n)
    }

    /// The classification rules' generation (§20.9): bumped by every rule
    /// change, checked by every enrichment write.
    pub fn class_gen(&self) -> Result<i64> {
        class_gen(&self.conn)
    }

    /// Moves the classification rules to a new generation, so enrichment
    /// made under the old rules is no longer written. Returns it.
    pub fn bump_class_gen(&mut self) -> Result<i64> {
        let tx = crate::begin_write(&mut self.conn)?;
        let next = bump_class_gen(&tx)?;
        tx.commit()?;
        Ok(next)
    }

    /// Your corrections after torrent id `after`, at most `limit`.
    pub fn corrections_after(
        &self,
        after: i64,
        limit: usize,
    ) -> Result<Vec<(i64, ClassCorrection)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT torrent_id, adult, not_junk FROM class_corrections
             WHERE torrent_id > ?1 ORDER BY torrent_id LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![after, limit as i64], |r| {
            Ok((
                r.get(0)?,
                ClassCorrection {
                    adult: r.get(1)?,
                    not_junk: r.get(2)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// Rows marked per transaction by [`Store::mark_unenriched`].
pub const MARK_CHUNK: usize = 10_000;

pub(crate) const CLASS_GEN: &str = "class_rules_gen";

pub(crate) fn bump_class_gen(conn: &rusqlite::Connection) -> Result<i64> {
    let next = class_gen(conn)? + 1;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![CLASS_GEN, next],
    )?;
    Ok(next)
}

pub(crate) fn class_gen(conn: &rusqlite::Connection) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [CLASS_GEN],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// The `settings` row recording the time up to which the filter changes
/// that come with time (an override reaching its end, a rule leaving
/// shadow mode) have been applied ([`Store::clock_due`]).
pub const FILTER_CLOCK_KEY: &str = "filter.clock.through";

/// The `settings` row set once the tick first applies relative dates in
/// the filter's queries ([`ClockDates::First`]).
pub const FILTER_CLOCK_DATES_KEY: &str = "filter.clock.dates";

/// The `settings` row recording the time up to which the relative dates
/// in the filter's queries have been applied: kept apart from
/// [`FILTER_CLOCK_KEY`], since a tick that can't search for what crossed
/// leaves it where it is and the next tick covers the same window.
pub const FILTER_CLOCK_DATES_THROUGH_KEY: &str = "filter.clock.dates.through";

/// What the tick applies for the relative dates in the filter's queries
/// (`discovered:<7d`): the stored torrents whose discovery time crossed a
/// date that can hold them more ([`Store::settle_clock_dates`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockDates<'a> {
    /// Nothing crossed, or no query has a relative date: the dates' time
    /// moves on.
    None,
    /// The torrents a search of the index found in the window, and the
    /// index's watermark when it was searched: put aside as a rule change
    /// puts its torrents aside, and the dates' time moves on. More than
    /// [`MAX_ASIDE`] in all, with those stored since, is
    /// [`ClockDates::Fresh`].
    Aside {
        ids: &'a [i64],
        after: i64,
        gate: bool,
    },
    /// The search found more than [`MAX_ASIDE`]: a re-judge of every
    /// stored torrent starts afresh, which judges each by a clock past
    /// every crossing in the window, and the dates' time moves on. With
    /// `gate` (a date in an override), the core is gated too.
    Fresh { gate: bool },
    /// No search could be made (no index, one catching up with the
    /// store, a read that failed): the dates' time stays, so the next tick
    /// covers the same window. Meanwhile a re-judge of every stored
    /// torrent runs: one is started when none is, gating the core too
    /// with `gate`, and one under way is left to run.
    Retry { gate: bool },
    /// The first tick that applies relative dates
    /// ([`FILTER_CLOCK_DATES_KEY`] isn't set): what crossed earlier is
    /// unknown, so, when `rejudge`, the re-judge of every stored torrent is
    /// put due. The row is set, and the dates' time starts at the tick's.
    First { rejudge: bool },
}

/// What [`Store::settle_clock_dates`] did for the relative dates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DatesDone {
    #[default]
    Nothing,
    /// These torrents were put aside.
    Aside(usize),
    /// The re-judge of every stored torrent was put due.
    Rejudged,
    /// That, with the core gated.
    Gated,
    /// A re-judge of every stored torrent is under way: it's left to run.
    Running,
}

/// The filter changes that come with time, due between the time
/// [`FILTER_CLOCK_KEY`] records and `now` ([`Store::clock_due`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClockDue {
    /// [`FILTER_CLOCK_KEY`]'s value: `None` before the first settle, when
    /// everything due up to `now` counts.
    pub through: Option<i64>,
    /// [`FILTER_CLOCK_DATES_KEY`] is set.
    pub dates_applied: bool,
    /// [`FILTER_CLOCK_DATES_THROUGH_KEY`]'s value.
    pub dates_through: Option<i64>,
    /// [`FILTER_CLOCK_KEY`] is after `now`: the system clock went back.
    /// The window is empty, and the settle moves the key back to `now`, so
    /// what falls due after it is applied as it falls due.
    pub behind: bool,
    /// An override reached its end in the window.
    pub override_ended: bool,
    /// Your rules whose shadow mode ended in the window, as stored.
    pub shadow_ended: Vec<RuleRow>,
}

impl ClockDue {
    /// Nothing to apply, and the time is recorded: a tick writes nothing.
    pub fn idle(&self) -> bool {
        self.through.is_some()
            && !self.behind
            && !self.override_ended
            && self.shadow_ended.is_empty()
    }
}

/// One of your rules whose shadow mode ended, with what a search of the
/// index found for it ([`Store::settle_clock`]): `aside` as for
/// [`Store::add_rule_aside`], `None` when the search found nothing it
/// could vouch for.
#[derive(Debug, Clone, Copy)]
pub struct ShadowEnded<'a> {
    pub rule: &'a RuleRow,
    pub aside: Option<(&'a [i64], i64)>,
}

impl Store {
    /// The filter changes that come with time, due in the window after
    /// [`FILTER_CLOCK_KEY`] up to `now` (both ends as the engine compares
    /// them: an instant at or before `now` is reached). Reads two small
    /// tables, and the rules only when one is due.
    pub fn clock_due(&self, now: i64) -> Result<ClockDue> {
        let c = &self.conn;
        let through = self.setting_i64(FILTER_CLOCK_KEY)?;
        let behind = through.is_some_and(|t| t > now);
        let after = through.unwrap_or(i64::MIN).min(now);
        let due = |sql: &str| -> Result<bool> {
            Ok(c.query_row(sql, params![after, now], |r| r.get(0))?)
        };
        let override_ended = due("SELECT EXISTS (SELECT 1 FROM override_list
                 WHERE expires_at > ?1 AND expires_at <= ?2)")?;
        let shadow_due = due("SELECT EXISTS (SELECT 1 FROM filter_rules
                 WHERE shadow_until > ?1 AND shadow_until <= ?2)")?;
        let shadow_ended = if shadow_due {
            self.rule_set()?
                .rules
                .into_iter()
                .filter(|r| r.shadow_until.is_some_and(|t| t > after && t <= now))
                .collect()
        } else {
            Vec::new()
        };
        let dates_applied = self.setting_i64(FILTER_CLOCK_DATES_KEY)?.is_some();
        let dates_through = self.setting_i64(FILTER_CLOCK_DATES_THROUGH_KEY)?;
        Ok(ClockDue {
            through,
            dates_applied,
            dates_through,
            behind,
            override_ended,
            shadow_ended,
        })
    }

    /// Applies what [`Store::clock_due`] found due up to `through`, in one
    /// transaction with [`FILTER_CLOCK_KEY`] set to `through`, so a
    /// restart applies each change once. Returns how many rules in
    /// `shadow_ended` it applied:
    /// - **an override that reached its end** gates the core, as taking it
    ///   out does ([`Store::remove_override`]);
    /// - **each rule in `shadow_ended` that's stored as it was read** is
    ///   applied as adding it does ([`Store::add_rule_aside`]): the core
    ///   re-judge is put due, and its `aside` torrents put aside. A rule
    ///   changed or taken out since was applied by that change, and one
    ///   that's off acts on nothing.
    ///
    /// A `through` before the key moves it back (the system clock went
    /// back): applying a window again changes nothing a re-judge doesn't.
    pub fn settle_clock(
        &mut self,
        through: i64,
        override_ended: bool,
        shadow_ended: &[ShadowEnded<'_>],
    ) -> Result<usize> {
        self.settle_clock_dates(through, override_ended, shadow_ended, ClockDates::None)
            .map(|(applied, _)| applied)
    }

    /// [`Store::settle_clock`], applying `dates` in the same transaction:
    /// what it did for them is returned with the count.
    pub fn settle_clock_dates(
        &mut self,
        through: i64,
        override_ended: bool,
        shadow_ended: &[ShadowEnded<'_>],
        dates: ClockDates<'_>,
    ) -> Result<(usize, DatesDone)> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut applied = 0;
        for ended in shadow_ended {
            let r = ended.rule;
            let stored = tx
                .query_row(
                    "SELECT 1 FROM filter_rules
                     WHERE id = ?1 AND query = ?2 AND action = ?3 AND enabled = ?4
                       AND shadow_until IS ?5 AND unless_query IS ?6",
                    params![
                        r.id,
                        r.query,
                        r.action,
                        r.enabled,
                        r.shadow_until,
                        r.unless_query
                    ],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !stored || !r.enabled {
                continue;
            }
            applied += 1;
            crate::filter::core_due_from_start(&tx)?;
            if let Some((ids, after)) = ended.aside {
                put_aside(&tx, &Aside { ids, after })?;
            }
        }
        if override_ended {
            crate::filter::gate_core(&tx)?;
        }
        // A re-judge of every stored torrent that starts afresh, gating
        // the core with `gate`.
        let fresh = |gate: bool| -> Result<DatesDone> {
            if gate {
                crate::filter::gate_core(&tx)?;
                Ok(DatesDone::Gated)
            } else {
                crate::filter::core_due_from_start(&tx)?;
                Ok(DatesDone::Rejudged)
            }
        };
        let (done, moves) = match dates {
            ClockDates::None => (DatesDone::Nothing, true),
            ClockDates::Aside { ids, after, gate } => match put_aside_within(&tx, ids, after)? {
                Some(n) => (DatesDone::Aside(n), true),
                None => (fresh(gate)?, true),
            },
            ClockDates::Fresh { gate } => (fresh(gate)?, true),
            ClockDates::Retry { gate } => {
                let running = tx
                    .query_row(
                        "SELECT 1 FROM settings WHERE key IN (?1, ?2)",
                        params![crate::filter::CORE_PASS_KEY, crate::filter::CORE_GATE_KEY],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if running {
                    (DatesDone::Running, false)
                } else {
                    (fresh(gate)?, false)
                }
            }
            ClockDates::First { rejudge } => {
                let done = if rejudge {
                    crate::filter::core_due_from_start(&tx)?;
                    DatesDone::Rejudged
                } else {
                    DatesDone::Nothing
                };
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, 1)
                     ON CONFLICT (key) DO NOTHING",
                    [FILTER_CLOCK_DATES_KEY],
                )?;
                (done, true)
            }
        };
        if moves {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![FILTER_CLOCK_DATES_THROUGH_KEY, through],
            )?;
        }
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![FILTER_CLOCK_KEY, through],
        )?;
        tx.commit()?;
        Ok((applied, done))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StoreConfig;

    fn store() -> Store {
        Store::open_in_memory(StoreConfig::default()).unwrap()
    }

    /// Stores a torrent under hash `[n; 20]`; its id.
    fn stored(s: &Store, n: u8) -> i64 {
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

    fn waits(s: &Store, id: i64) -> bool {
        s.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM list_pending WHERE id = ?1)",
                [id],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// A rule change puts aside the torrents its search found and every
    /// one stored after the search's watermark, in its own transaction:
    /// nothing serves them until they're judged. One gone since isn't
    /// written, and the rest stay served.
    #[test]
    fn a_rule_change_puts_its_torrents_aside() {
        let mut s = store();
        let ids: Vec<i64> = (1..=5).map(|n| stored(&s, n)).collect();
        let gone = 99;
        let rule = s
            .add_rule_aside("word", 4, None, None, Some((&[ids[1], gone], ids[3])))
            .unwrap();
        for (i, id) in ids.iter().enumerate() {
            let aside = matches!(i, 1 | 4);
            assert_eq!(waits(&s, *id), aside, "{i}");
            assert_eq!(s.torrent(*id).unwrap().is_none(), aside, "{i}");
        }
        assert!(!waits(&s, gone));
        // An update does the same.
        let mut row = s.rule_set().unwrap().rules[0].clone();
        assert_eq!(row.id, rule);
        row.action = 3;
        assert!(
            s.update_rule_aside(&row, Some((&[ids[0]], ids[4])))
                .unwrap()
        );
        assert!(waits(&s, ids[0]));
        assert!(!waits(&s, ids[2]));
        // A rule that's gone puts nothing aside.
        row.id = 1234;
        assert!(
            !s.update_rule_aside(&row, Some((&[ids[2]], ids[4])))
                .unwrap()
        );
        assert!(!waits(&s, ids[2]));
    }

    /// A batch judged by an engine loaded at an older core epoch leaves
    /// what a rule change put aside waiting, in the batch's own
    /// transaction; one loaded with the change serves it.
    #[test]
    fn a_batch_from_before_a_rule_change_leaves_its_torrents_waiting() {
        let mut s = store();
        let id = stored(&s, 1);
        let before = s.setting_i64(crate::CORE_EPOCH_KEY).unwrap().unwrap_or(0);
        s.add_rule_aside("word", 4, None, None, Some((&[id], id)))
            .unwrap();
        let after = s.setting_i64(crate::CORE_EPOCH_KEY).unwrap().unwrap();
        assert!(after > before);
        let generation = s.class_gen().unwrap();
        let lists = s.lists_epoch().unwrap();
        s.set_rejudged_by(generation, lists, before, &[], &[id])
            .unwrap()
            .unwrap();
        assert!(waits(&s, id), "judged before the change");
        assert!(s.torrent(id).unwrap().is_none());
        s.set_rejudged_by(generation, lists, after, &[], &[id])
            .unwrap()
            .unwrap();
        assert!(!waits(&s, id));
        assert!(s.torrent(id).unwrap().is_some());
    }

    /// A write, or a promotion, judged by an engine loaded before a rule
    /// change committed puts what it stores aside, in its own transaction;
    /// one judged at the store's core epoch, or naming none, doesn't.
    #[test]
    fn a_write_judged_before_a_rule_change_is_put_aside() {
        use lodestar_bencode::{OwnedValue, to_vec};
        let mut s = store();
        let write = |s: &mut Store, name: &str, core_epoch: Option<i64>| {
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(1 << 20)),
                    (
                        b"name".to_vec(),
                        OwnedValue::Bytes(name.as_bytes().to_vec()),
                    ),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 18)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 80])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            let p = s.preparer().prepare(&info, Some(&raw)).unwrap();
            s.write(&crate::WriteBatch {
                prepared: &[crate::PreparedTorrent {
                    torrent: &p,
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: crate::SourceId::new(0).unwrap(),
                    verified: true,
                }],
                core_epoch,
                ..crate::WriteBatch::default()
            })
            .unwrap()
            .prepared[0]
                .id()
        };
        let before = s.setting_i64(crate::CORE_EPOCH_KEY).unwrap().unwrap_or(0);
        s.add_rule("word", 4, None, None).unwrap();
        let after = s.setting_i64(crate::CORE_EPOCH_KEY).unwrap().unwrap();
        let older = write(&mut s, "older", Some(before));
        let current = write(&mut s, "current", Some(after));
        let unnamed = write(&mut s, "unnamed", None);
        assert!(waits(&s, older));
        assert!(s.torrent(older).unwrap().is_none());
        assert!(!waits(&s, current) && !waits(&s, unnamed));

        // A promotion of an unverified item under the torrent's hash.
        let raw = to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"name".to_vec(), OwnedValue::Bytes(b"promoted".to_vec())),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 18)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 80])),
            ]
            .into_iter()
            .collect(),
        ));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let key = info.primary_hash().0;
        s.conn
            .execute(
                "INSERT OR IGNORE INTO sources (id, plugin, version, state, added_at)
                 VALUES (0, 'dht', '1', 0, 0)",
                [],
            )
            .unwrap();
        let item: i64 = s
            .conn
            .query_row("SELECT next FROM id_seq", [], |r| r.get(0))
            .unwrap();
        s.conn
            .execute("UPDATE id_seq SET next = next + 1", [])
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO unverified_items (id, network, key, source_id, sources, flags,
                     claims, first_at, last_at) VALUES (?1, 0, ?2, 0, 1, 0, NULL, 0, 0)",
                params![item, &key[..]],
            )
            .unwrap();
        let p = s.preparer().prepare(&info, Some(&raw)).unwrap();
        let pt = crate::PreparedTorrent {
            torrent: &p,
            discovered_at: 1,
            metadata_at: 1,
            extra_flags: 0,
            source: crate::SourceId::new(0).unwrap(),
            verified: true,
        };
        let codes = crate::SearchableCodes {
            stage: 5,
            newly: 10,
            delay: 11,
        };
        let got = s
            .promote_from(item, &pt, codes, 1, 0, None, Some(before))
            .unwrap();
        let crate::unverified::Promoted::Kept(promoted) = got else {
            panic!("{got:?}");
        };
        assert!(waits(&s, promoted));
    }

    /// A rule change puts aside at most [`MAX_ASIDE`] torrents, counting
    /// those stored after the watermark.
    #[test]
    fn the_put_aside_is_bounded() {
        let mut s = store();
        s.conn
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                 INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                 SELECT randomblob(20), 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1 FROM n",
                [MAX_ASIDE as i64 + 1],
            )
            .unwrap();
        s.add_rule_aside("word", 4, None, None, Some((&[1], 0)))
            .unwrap();
        assert!(!waits(&s, 1));
        assert!(!waits(&s, MAX_ASIDE as i64 + 1));
        // At the cap, all of them.
        s.add_rule_aside("word", 4, None, None, Some((&[1], 2)))
            .unwrap();
        assert!(waits(&s, 1));
        assert!(!waits(&s, 2));
        assert!(waits(&s, 3));
    }

    /// A change that makes the core hold more sets the core gate: a
    /// core rule switched on, an override list entry taken out, and a
    /// rule set that doesn't keep an entry as it is. Switching a rule off,
    /// adding an entry and a set that keeps every one leave it unset, and
    /// the re-judge finishing with the claims judged clears it, in either
    /// order.
    #[test]
    fn changes_that_make_the_core_hold_more_set_the_core_gate() {
        // The core version the re-judge finishes at.
        let version = 1;
        let gated = |s: &Store| s.core_gate_progress().unwrap().is_some();
        let mut s = store();
        s.set_core_switch("CS-3a", false).unwrap();
        s.add_override(1, b"held", 0, None, 1, None, None).unwrap();
        assert!(!gated(&s));
        let kept = s.rule_set().unwrap();
        s.replace_rule_set(&kept).unwrap();
        assert!(!gated(&s), "a set that keeps every entry");
        s.set_core_switch("CS-3a", true).unwrap();
        assert!(gated(&s), "a core rule switched on");
        s.finish_core_rejudge(version).unwrap();
        assert!(gated(&s), "the claims aren't judged");
        assert!(
            s.core_rejudge_due(version).unwrap().is_none(),
            "no pass more"
        );
        s.set_core_gate_claims(crate::GATE_DONE, i64::MAX).unwrap();
        assert!(!gated(&s));
        let mut dropped = kept.clone();
        dropped.overrides.clear();
        s.replace_rule_set(&dropped).unwrap();
        assert!(gated(&s), "a set without an entry");
        s.set_core_gate_claims(crate::GATE_DONE, i64::MAX).unwrap();
        assert!(gated(&s), "the re-judge isn't over");
        s.finish_core_rejudge(version).unwrap();
        assert!(!gated(&s));
        s.replace_rule_set(&kept).unwrap();
        let mut shortened = s.rule_set().unwrap();
        shortened.overrides[0].expires_at = Some(5);
        s.replace_rule_set(&shortened).unwrap();
        assert!(gated(&s), "an entry that expires sooner");
        s.finish_core_rejudge(version).unwrap();
        s.set_core_gate_claims(crate::GATE_DONE, i64::MAX).unwrap();
        assert!(!gated(&s));
        let id = s.rule_set().unwrap().overrides[0].id;
        assert!(s.remove_override(id).unwrap());
        assert!(gated(&s), "an entry taken out");
    }

    /// Under the core gate, the store serves what a second phase from the
    /// first stored torrent has judged: another filter change that starts
    /// the re-judge again keeps that, the phase that judges again only the
    /// ranges the breaker stopped lifts the gate, and a gate with no pass
    /// under way for this core starts one from the first stored torrent.
    #[test]
    fn the_core_gate_follows_the_second_phase() {
        let version = 1;
        let mut s = store();
        let ids: Vec<i64> = (1..=3).map(|n| stored(&s, n)).collect();
        let served = |s: &Store| {
            ids.iter()
                .filter(|id| {
                    let row = s.torrent_any(**id).unwrap().unwrap();
                    s.serves(&row).unwrap()
                })
                .count()
        };
        s.set_core_switch("CS-3a", false).unwrap();
        s.set_core_switch("CS-3a", true).unwrap();
        assert_eq!(served(&s), 0);
        // The claims are judged: the re-judge alone moves it.
        s.set_core_gate_claims(crate::GATE_DONE, i64::MAX).unwrap();
        let reach = |s: &mut Store, phase: i64, after: i64| {
            let pass = s.core_rejudge_due(version).unwrap().unwrap();
            let next = crate::CorePass {
                phase,
                after,
                ..pass
            };
            s.set_core_rejudge(version, &next).unwrap();
        };
        reach(&mut s, 1, ids[2]);
        assert_eq!(served(&s), 0, "the first phase");
        reach(&mut s, 2, ids[1]);
        assert_eq!(served(&s), 2);
        // An exception added starts the re-judge again; what's served stays.
        s.add_exception("U-1", 0, &[9; 20]).unwrap();
        assert_eq!(served(&s), 2);
        reach(&mut s, 2, ids[0]);
        assert_eq!(served(&s), 2, "never fewer");
        reach(&mut s, 3, ids[2]);
        assert_eq!(served(&s), 3, "the breaker's ranges alone left");
        assert!(s.core_gate_progress().unwrap().is_none());
        // A gate with no pass under way for this core: from the start.
        s.set_core_switch("CS-3a", false).unwrap();
        s.set_core_switch("CS-3a", true).unwrap();
        s.conn
            .execute(
                "DELETE FROM settings WHERE key = ?1",
                [crate::CORE_PASS_KEY],
            )
            .unwrap();
        // As though every torrent stored were judged by this core.
        s.conn
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                rusqlite::params![crate::CORE_SEEN_KEY, ids[2]],
            )
            .unwrap();
        let pass = s.core_rejudge_due(version).unwrap().unwrap();
        assert_eq!((pass.phase, pass.start, pass.after), (1, 0, 0));
    }

    /// Putting aside what wouldn't read under the core gate fails closed:
    /// nothing is put aside, the gate stays, and once it has failed
    /// [`crate::CORE_GATE_STALL_AFTER`] times in a row status says since
    /// when; one that succeeds clears the count.
    #[test]
    fn failing_to_put_aside_under_the_gate_is_counted() {
        let mut s = store();
        let ids: Vec<i64> = (1..=2).map(|n| stored(&s, n)).collect();
        s.set_core_switch("CS-3a", false).unwrap();
        s.set_core_switch("CS-3a", true).unwrap();
        let stalled = |s: &Store| s.core_gate_progress().unwrap().unwrap().stalled;
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(true));
        for n in 1..=crate::CORE_GATE_STALL_AFTER {
            assert!(s.put_aside_under_gate(&ids).is_err());
            assert!(!waits(&s, ids[0]));
            assert_eq!(stalled(&s).map(|(_, n)| n), {
                (n >= crate::CORE_GATE_STALL_AFTER).then_some(n)
            });
        }
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(false));
        assert_eq!(s.put_aside_under_gate(&ids).unwrap(), 2);
        assert!(waits(&s, ids[0]) && waits(&s, ids[1]));
        assert_eq!(stalled(&s), None);
    }

    /// The SQL the store serves with reads the gate's own keys.
    #[test]
    fn the_core_gate_sql_reads_the_gate_keys() {
        for key in [
            crate::CORE_GATE_KEY,
            crate::CORE_GATE_AFTER_KEY,
            crate::CORE_GATE_CLAIMS_KEY,
        ] {
            assert!(crate::CORE_GATE_SQL.contains(&format!("'{key}'")), "{key}");
        }
    }

    /// Removing an exception or an allow entry, and replacing the rule
    /// set, put aside what they name in their own transaction: ids, those
    /// stored after the id they're read up to, and those under hashes. A
    /// failed put-aside keeps neither change.
    #[test]
    fn other_filter_changes_put_their_torrents_aside() {
        let mut s = store();
        let ids: Vec<i64> = (1..=4).map(|n| stored(&s, n)).collect();
        let allow = s.add_allow("word").unwrap();
        let exception = s.add_exception("U-1", 0, &[1; 20]).unwrap();
        // A failure keeps the entry and puts nothing aside.
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(true));
        assert!(
            s.remove_allow_aside(allow, Some((&[ids[0]], ids[3])))
                .is_err()
        );
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(false));
        assert_eq!(s.rule_set().unwrap().allow.len(), 1);
        assert!(!waits(&s, ids[0]));
        assert!(
            s.remove_allow_aside(allow, Some((&[ids[0]], ids[3])))
                .unwrap()
        );
        assert!(waits(&s, ids[0]) && !waits(&s, ids[1]));
        assert!(
            s.remove_exception_aside(exception, None, &[[2; 20]])
                .unwrap()
        );
        assert!(waits(&s, ids[1]), "under the exception's hash");
        let set = s.rule_set().unwrap();
        s.replace_rule_set_aside(&set, Some((&[], ids[2])), &[])
            .unwrap();
        assert!(waits(&s, ids[3]), "stored after the id read up to");
        assert!(!waits(&s, ids[2]));

        // A failure keeps neither change, for the other two as well.
        let mut s = store();
        let ids: Vec<i64> = (1..=2).map(|n| stored(&s, n)).collect();
        let exception = s.add_exception("U-1", 0, &[1; 20]).unwrap();
        let mut empty = s.rule_set().unwrap();
        empty.exceptions.clear();
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(true));
        assert!(
            s.remove_exception_aside(exception, None, &[[1; 20]])
                .is_err()
        );
        assert!(
            s.replace_rule_set_aside(&empty, Some((&[ids[0]], ids[1])), &[])
                .is_err()
        );
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(false));
        assert_eq!(s.rule_set().unwrap().exceptions.len(), 1);
        assert!(!waits(&s, ids[0]) && !waits(&s, ids[1]));
    }

    /// A rule change and its put-aside are one transaction: when putting
    /// aside fails, neither the rule nor the put-aside is kept.
    #[test]
    fn a_failed_put_aside_keeps_neither_change() {
        let mut s = store();
        let id = stored(&s, 1);
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(true));
        let r = s.add_rule_aside("word", 4, None, None, Some((&[id], id)));
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(false));
        assert!(r.is_err());
        assert!(s.rule_set().unwrap().rules.is_empty());
        assert!(!waits(&s, id));
        assert!(s.torrent(id).unwrap().is_some());
        let rule = s.add_rule("word", 4, None, None).unwrap();
        let row = s.rule_set().unwrap().rules[0].clone();
        assert_eq!(row.id, rule);
        let changed = RuleRow {
            action: 3,
            ..row.clone()
        };
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(true));
        let r = s.update_rule_aside(&changed, Some((&[id], id)));
        crate::list_pending::FAIL_AFTER_HIDE.with(|f| f.set(false));
        assert!(r.is_err());
        assert_eq!(s.rule_set().unwrap().rules[0].action, row.action);
        assert!(!waits(&s, id));
    }

    #[test]
    fn pack_version_rows_read_text_unreadable_and_absent() {
        let s = store();
        assert_eq!(s.pack_version_rows().unwrap(), PackVersionRows::default());
        assert!(!s.pack_version_rows().unwrap().any());
        s.conn
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, 'MW-1@1'), (?2, x'ff'), (?3, 7)",
                params![
                    PACKS_APPLIED_KEYS[0],
                    PACKS_APPLIED_KEYS[1],
                    PACKS_SEEDED_KEY
                ],
            )
            .unwrap();
        let rows = s.rule_set().unwrap().pack_versions;
        assert_eq!(rows.applied[0], Some(Ok("MW-1@1".to_owned())));
        assert_eq!(rows.applied[1], Some(Err(vec![0xff])));
        assert_eq!(rows.seeded, Some(Err(b"7".to_vec())));
        assert!(rows.any());
    }

    fn has(s: &Store, key: &str) -> bool {
        s.setting_text(key).unwrap().is_some()
    }

    #[test]
    fn pack_defaults_on_a_fresh_store_switch_on_and_consume_the_marker() {
        let mut s = store();
        assert!(has(&s, crate::PACKS_FRESH_KEY), "a new store is fresh");
        s.set_pack_switch("lures", false).unwrap();
        // The existing-store step refuses while the store is fresh.
        assert!(!s.apply_pack_defaults(false, &["malware"], None).unwrap());
        assert!(
            s.apply_pack_defaults(true, &["malware", "lures"], Some(["MW-1@2", "MW-1@2"]))
                .unwrap()
        );
        let set = s.rule_set().unwrap();
        assert_eq!(
            set.pack_switches,
            [("lures".to_owned(), false), ("malware".to_owned(), true)],
            "a row already there is a choice, and kept"
        );
        assert_eq!(set.pack_versions.applied[0], Some(Ok("MW-1@2".into())));
        assert_eq!(set.pack_versions.applied[1], Some(Ok("MW-1@2".into())));
        assert_eq!(set.pack_versions.seeded, Some(Ok("1".into())));
        assert!(!has(&s, crate::PACKS_FRESH_KEY));
        assert_eq!(
            s.setting_text(crate::PACKS_DEFAULTS_KEY)
                .unwrap()
                .as_deref(),
            Some("1")
        );
        // Once only, either way.
        assert!(!s.apply_pack_defaults(true, &["spam"], None).unwrap());
        assert!(!s.apply_pack_defaults(false, &["spam"], None).unwrap());
        assert_eq!(s.rule_set().unwrap().pack_switches.len(), 2);
    }

    #[test]
    fn pack_defaults_on_an_existing_store_write_off_rows() {
        let mut s = store();
        s.update_settings_text(&[], &[crate::PACKS_FRESH_KEY])
            .unwrap();
        s.set_pack_switch("malware", true).unwrap();
        assert!(
            !s.apply_pack_defaults(true, &["spam"], None).unwrap(),
            "not fresh"
        );
        assert!(
            s.apply_pack_defaults(false, &["malware", "spam"], None)
                .unwrap()
        );
        let set = s.rule_set().unwrap();
        assert_eq!(
            set.pack_switches,
            [("malware".to_owned(), true), ("spam".to_owned(), false)]
        );
        assert!(!set.pack_versions.any(), "no version rows written");
        assert!(has(&s, crate::PACKS_DEFAULTS_KEY));
        assert!(!s.apply_pack_defaults(false, &["fakes"], None).unwrap());
    }

    #[test]
    fn seeding_is_one_transaction_and_only_on_a_store_without_rows() {
        let mut s = store();
        s.set_pack_switch("SC-1", false).unwrap();
        s.add_exception("SC-1", 2, b"q").unwrap();
        s.add_exception("MW-1", 2, b"r").unwrap();
        let seed = s
            .seed_pack_versions("MW-1@1", "SC-1", "SC-2", "rules@9")
            .unwrap()
            .unwrap();
        assert_eq!(
            s.setting_text(PACKS_SEEDED_KEY).unwrap().as_deref(),
            Some("rules@9")
        );
        assert_eq!(
            seed,
            PackSeed {
                rule_set_nonempty: true,
                switch_copied: true,
                exceptions_copied: 1,
            }
        );
        let set = s.rule_set().unwrap();
        assert_eq!(set.pack_versions.applied[0], Some(Ok("MW-1@1".into())));
        assert_eq!(set.pack_versions.applied[0], set.pack_versions.applied[1]);
        assert_eq!(set.pack_versions.seeded, Some(Ok("rules@9".into())));
        assert!(set.pack_switches.contains(&("SC-2".into(), false)));
        assert_eq!(
            set.exceptions.iter().filter(|e| e.rule == "SC-2").count(),
            1
        );
        // Never again.
        assert_eq!(
            s.seed_pack_versions("MW-1@2", "SC-1", "SC-2", "rules@1")
                .unwrap(),
            None
        );
        assert_eq!(s.rule_set().unwrap().exceptions.len(), 3);
        // An empty store seeds quietly.
        let mut s = store();
        let seed = s
            .seed_pack_versions("", "SC-1", "SC-2", "rules@9")
            .unwrap()
            .unwrap();
        assert_eq!(seed, PackSeed::default());
        assert_eq!(
            s.setting_text(PACKS_SEEDED_KEY).unwrap().as_deref(),
            Some("1"),
            "quiet"
        );
    }

    #[test]
    fn pack_overrides_read_write_and_undo_with_the_rule_set() {
        let mut s = store();
        assert!(s.rule_set().unwrap().pack_overrides.is_empty());
        s.set_pack_override("MW-1", Some("1\n1\ndemote")).unwrap();
        s.set_pack_override("SP-1", Some("1\n1\nhide")).unwrap();
        // A key that only looks like the prefix through LIKE wildcards.
        s.conn
            .execute(
                "INSERT INTO settings (key, value) VALUES ('filter.pack-override:X', 'no'),
                 (?1, x'ff')",
                [format!("{PACK_OVERRIDE_PREFIX}LU-1")],
            )
            .unwrap();
        let set = s.rule_set().unwrap();
        assert_eq!(
            set.pack_overrides,
            [
                ("LU-1".to_owned(), Err(vec![0xff])),
                ("MW-1".to_owned(), Ok("1\n1\ndemote".to_owned())),
                ("SP-1".to_owned(), Ok("1\n1\nhide".to_owned())),
            ]
        );
        s.set_pack_override("SP-1", None).unwrap();
        s.set_pack_override("SP-1", None).unwrap();
        assert_eq!(s.rule_set().unwrap().pack_overrides.len(), 2);
        // Undo: replaced with the snapshot's, an unreadable one kept as bytes.
        s.replace_rule_set(&set).unwrap();
        assert_eq!(s.rule_set().unwrap().pack_overrides, set.pack_overrides);
        s.replace_rule_set(&RuleSet::default()).unwrap();
        assert!(s.rule_set().unwrap().pack_overrides.is_empty());
        assert_eq!(
            s.setting_text("filter.pack-override:X").unwrap().as_deref(),
            Some("no"),
            "other settings are left"
        );
    }

    #[test]
    fn version_writes_carry_the_marker_and_the_switch_and_undo_leaves_them() {
        let mut s = store();
        s.write_pack_versions([Some("A@1"), None], Some(("malware", true)))
            .unwrap();
        let set = s.rule_set().unwrap();
        assert_eq!(set.pack_versions.applied, [Some(Ok("A@1".into())), None]);
        assert!(set.pack_versions.seeded.is_some());
        assert_eq!(set.pack_switches, [("malware".to_owned(), true)]);
        s.replace_rule_set(&RuleSet::default()).unwrap();
        let after = s.rule_set().unwrap();
        assert!(after.pack_switches.is_empty());
        assert_eq!(
            after.pack_versions, set.pack_versions,
            "Undo never restores versions"
        );
    }

    /// The window [`Store::clock_due`] reads runs from the recorded time
    /// (not included) to `now` (included), and the recorded time never
    /// moves back.
    #[test]
    fn the_clock_window_runs_from_the_recorded_time() {
        let mut s = store();
        let id = s.add_rule("garden", 2, Some(100), None).unwrap();
        assert_eq!(s.clock_due(99).unwrap().shadow_ended, []);
        assert_eq!(s.clock_due(100).unwrap().shadow_ended.len(), 1);
        s.settle_clock(100, false, &[]).unwrap();
        assert!(s.clock_due(100).unwrap().idle());
        assert!(s.clock_due(200).unwrap().idle());
        let rule = s.rule_set().unwrap().rules.remove(0);
        assert_eq!(rule.id, id);
    }

    /// A clock behind the recorded time has an empty window, isn't idle,
    /// and its settle moves the key back, so what falls due after it is
    /// applied as it falls due.
    #[test]
    fn a_clock_behind_the_recorded_time_moves_it_back() {
        let mut s = store();
        s.add_rule("garden", 2, Some(150), None).unwrap();
        s.settle_clock(1000, false, &[]).unwrap();
        let due = s.clock_due(100).unwrap();
        assert!(due.behind && !due.idle());
        assert_eq!(due.shadow_ended, []);
        s.settle_clock(100, false, &[]).unwrap();
        assert_eq!(s.setting_i64(FILTER_CLOCK_KEY).unwrap(), Some(100));
        assert_eq!(s.clock_due(200).unwrap().shadow_ended.len(), 1);
    }

    /// A rule that's off leaving shadow mode acts on nothing: nothing is
    /// put aside, and the re-judge isn't put due.
    #[test]
    fn a_rule_that_is_off_is_not_applied() {
        let mut s = store();
        let t = stored(&s, 1);
        s.add_rule("garden", 2, Some(100), None).unwrap();
        let mut rule = s.rule_set().unwrap().rules.remove(0);
        rule.enabled = false;
        assert!(s.update_rule(&rule).unwrap());
        let epoch = s.setting_i64(crate::CORE_EPOCH_KEY).unwrap();
        let read = s.clock_due(100).unwrap().shadow_ended;
        let ids = [t];
        let ended = [ShadowEnded {
            rule: &read[0],
            aside: Some((&ids, t)),
        }];
        assert_eq!(s.settle_clock(100, false, &ended).unwrap(), 0);
        assert!(!waits(&s, t));
        assert_eq!(s.setting_i64(crate::CORE_EPOCH_KEY).unwrap(), epoch);
    }

    /// A rule changed since it was read isn't applied by the tick: the
    /// change applied it.
    #[test]
    fn a_rule_changed_since_it_was_read_is_left_to_its_change() {
        let mut s = store();
        let t = stored(&s, 1);
        s.add_rule("garden", 2, Some(100), None).unwrap();
        let mut read = s.clock_due(100).unwrap().shadow_ended;
        let mut changed = read[0].clone();
        changed.query = "lake".into();
        assert!(s.update_rule(&changed).unwrap());
        let ids = [t];
        let ended = [ShadowEnded {
            rule: &read[0],
            aside: Some((&ids, t)),
        }];
        s.settle_clock(100, false, &ended).unwrap();
        assert!(!waits(&s, t));
        // As read, it's applied.
        read[0] = changed;
        let ended = [ShadowEnded {
            rule: &read[0],
            aside: Some((&ids, t)),
        }];
        s.settle_clock(101, false, &ended).unwrap();
        assert!(waits(&s, t));
    }

    fn epoch_of(s: &Store) -> i64 {
        s.setting_i64(crate::CORE_EPOCH_KEY).unwrap().unwrap_or(0)
    }

    fn gated(s: &Store) -> bool {
        s.setting_i64(crate::filter::CORE_GATE_KEY)
            .unwrap()
            .is_some()
    }

    /// Relative dates' torrents are put aside and their time moves on; a
    /// search past the cap starts a fresh re-judge (with the gate for an
    /// override); one that couldn't be made leaves the time, and starts a
    /// re-judge only when none runs; the first tick records that it ran.
    #[test]
    fn each_dates_outcome_takes_its_path() {
        let through = |s: &Store| s.setting_i64(FILTER_CLOCK_DATES_THROUGH_KEY).unwrap();
        let mut s = store();
        let t = stored(&s, 1);
        let ids = [t];
        let aside = ClockDates::Aside {
            ids: &ids,
            after: t,
            gate: false,
        };
        assert_eq!(
            s.settle_clock_dates(10, false, &[], aside).unwrap().1,
            DatesDone::Aside(1)
        );
        assert!(waits(&s, t));
        assert_eq!(through(&s), Some(10));
        let e = epoch_of(&s);
        let fresh = ClockDates::Fresh { gate: false };
        assert_eq!(
            s.settle_clock_dates(20, false, &[], fresh).unwrap().1,
            DatesDone::Rejudged
        );
        assert!(epoch_of(&s) > e && !gated(&s));
        assert_eq!(through(&s), Some(20));
        // A pass is under way: a tick that can't search leaves it, and the
        // time.
        s.set_setting_i64(crate::CORE_AFTER_KEY, 7).unwrap();
        let retry = ClockDates::Retry { gate: true };
        assert_eq!(
            s.settle_clock_dates(30, false, &[], retry).unwrap().1,
            DatesDone::Running
        );
        assert_eq!(s.setting_i64(crate::CORE_AFTER_KEY).unwrap(), Some(7));
        assert!(!gated(&s));
        assert_eq!(through(&s), Some(20));

        let mut s = store();
        let retry = ClockDates::Retry { gate: true };
        assert_eq!(
            s.settle_clock_dates(30, false, &[], retry).unwrap().1,
            DatesDone::Gated
        );
        assert!(gated(&s));
        assert_eq!(through(&s), None);
        let fresh = ClockDates::Fresh { gate: true };
        assert_eq!(
            s.settle_clock_dates(40, false, &[], fresh).unwrap().1,
            DatesDone::Gated
        );

        let mut s = store();
        let first = ClockDates::First { rejudge: false };
        assert_eq!(
            s.settle_clock_dates(10, false, &[], first).unwrap().1,
            DatesDone::Nothing
        );
        assert_eq!(s.setting_i64(FILTER_CLOCK_DATES_KEY).unwrap(), Some(1));
        assert_eq!(through(&s), Some(10));
        assert_eq!(epoch_of(&s), 0);
        assert!(s.clock_due(20).unwrap().dates_applied);
        let mut s = store();
        let first = ClockDates::First { rejudge: true };
        s.settle_clock_dates(10, false, &[], first).unwrap();
        assert!(epoch_of(&s) > 0);
    }

    /// More than [`MAX_ASIDE`] to put aside falls back: the re-judge, or
    /// the core gated for an override.
    #[test]
    fn dates_over_the_cap_fall_back() {
        for gate in [false, true] {
            let mut s = store();
            s.conn
                .execute(
                    "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x <= ?1)
                     INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                         file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                     SELECT randomblob(20), 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1 FROM n",
                    [MAX_ASIDE as i64],
                )
                .unwrap();
            let e = epoch_of(&s);
            s.settle_clock_dates(
                10,
                false,
                &[],
                ClockDates::Aside {
                    ids: &[],
                    after: 0,
                    gate,
                },
            )
            .unwrap();
            assert!(epoch_of(&s) > e);
            assert_eq!(gated(&s), gate);
            assert!(!waits(&s, 1));
        }
    }
}
