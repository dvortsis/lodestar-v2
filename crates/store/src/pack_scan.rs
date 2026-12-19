//! A library scan's state (§20.6): when a change makes the packs hold
//! more, the stored torrents a pack rule may match are put aside
//! ([`flags::LIST_PENDING`]) for today's filter to judge.
//!
//! - **Covered** ([`PACK_SCAN_COVERED_KEY`]): each pack rule's state, as the
//!   engine describes it, that the library was last scanned or judged
//!   under. A scan compares it with the loaded engine's to find the rules
//!   that hold more.
//! - **A scan under way** ([`PackScan`]): its rules, its generation, the
//!   highest torrent id when it started (`top`), how far it has gone
//!   (`through`), and the state it covers once done (`target`).
//! - **A change that makes the packs hold more** ([`note_strengthened`])
//!   counts itself ([`PACK_SCAN_DUE_KEY`]) in its own transaction.
//! - **The re-judge of every stored torrent put due** ([`uncover`], from
//!   `filter::core_due_from_start`) takes away what's covered and any scan
//!   under way, in the same transaction: the re-judge judges every torrent
//!   under the state it reads, and what's covered is recorded again once
//!   it completes ([`Store::seed_pack_scan_covered`]).
//!
//! The store doesn't know the pack rules: rules are a bit set and states
//! are text, both the caller's.

use rusqlite::{Connection, OptionalExtension, params};

use crate::{CORE_EPOCH_KEY, CORE_PASS_KEY, Result, Store};

/// Each pack rule's state the library was last scanned or judged under.
pub const PACK_SCAN_COVERED_KEY: &str = "filter.pack_scan.covered";

/// The count of changes that made the packs hold more.
pub const PACK_SCAN_DUE_KEY: &str = "filter.pack_scan.due";

/// The last scan's generation: it goes up with each scan started or
/// widened, and is kept once the scan ends.
pub const PACK_SCAN_GEN_KEY: &str = "filter.pack_scan.gen";
/// The highest generation the store has handed out, raised with every
/// write of [`PACK_SCAN_GEN_KEY`]: a fresh generation goes past it, so a
/// generation that doesn't read as an integer is never handed out again.
pub const PACK_SCAN_GEN_HIGH_KEY: &str = "filter.pack_scan.gen_high";

/// The generation a scan whose own doesn't read as an integer reports:
/// no scan holds it, and progress and finish never match it.
pub const UNREADABLE_GENERATION: i64 = i64::MIN;

/// A scan under way: its rules, as the caller's bit set. Absent when none.
pub const PACK_SCAN_RULES_KEY: &str = "filter.pack_scan.rules";
/// The highest torrent id when the scan under way started.
pub const PACK_SCAN_TOP_KEY: &str = "filter.pack_scan.top";
/// How far the scan under way has gone: every torrent at or under it is
/// read, and what may match is put aside.
pub const PACK_SCAN_THROUGH_KEY: &str = "filter.pack_scan.through";
/// The state the scan under way covers once done.
pub const PACK_SCAN_TARGET_KEY: &str = "filter.pack_scan.target";

/// A scan under way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackScan {
    pub generation: i64,
    pub rules: u64,
    pub top: i64,
    pub through: i64,
    pub target: String,
}

impl PackScan {
    /// It has read every torrent up to `top`.
    pub fn read_all(&self) -> bool {
        self.through >= self.top
    }
}

fn get(c: &Connection, key: &str) -> Result<Option<rusqlite::types::Value>> {
    Ok(
        c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?,
    )
}

/// An integer setting; one of another type reads as missing.
fn get_i64(c: &Connection, key: &str) -> Result<Option<i64>> {
    Ok(match get(c, key)? {
        Some(rusqlite::types::Value::Integer(v)) => Some(v),
        _ => None,
    })
}

/// A text setting; one of another type reads as missing.
fn get_text(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(match get(c, key)? {
        Some(rusqlite::types::Value::Text(v)) => Some(v),
        _ => None,
    })
}

fn put(c: &Connection, key: &str, value: &dyn rusqlite::ToSql) -> Result<()> {
    c.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn add_one(c: &Connection, key: &str) -> Result<()> {
    c.execute(
        "INSERT INTO settings (key, value) VALUES (?1, 1)
         ON CONFLICT (key) DO UPDATE SET value = value + 1",
        [key],
    )?;
    Ok(())
}

/// In `c`'s transaction, a change that makes the packs hold more, and
/// nothing less: counted, and [`CORE_EPOCH_KEY`] moved. With nothing
/// covered, the re-judge of every stored torrent is put due too; otherwise
/// a library scan finds what the change holds. A write judged by an
/// engine loaded ahead of the change is put aside until today's filter
/// judges it (`WriteBatch::core_epoch`), and an engine loaded ahead of it
/// is never recorded as covering the library
/// ([`Store::seed_pack_scan_covered`]).
pub(crate) fn note_strengthened(c: &Connection) -> Result<()> {
    add_one(c, PACK_SCAN_DUE_KEY)?;
    add_one(c, CORE_EPOCH_KEY)?;
    // With nothing covered, no scan can tell what the change holds: every
    // stored torrent is judged again.
    if get_text(c, PACK_SCAN_COVERED_KEY)?.is_none() {
        crate::filter::core_due_from_start(c)?;
    }
    Ok(())
}

/// In `c`'s transaction, with the re-judge of every stored torrent put
/// due: nothing is covered and no scan is under way (module docs).
pub(crate) fn uncover(c: &Connection) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM settings WHERE key = ?1",
        [PACK_SCAN_COVERED_KEY],
    )?;
    clear(c)
}

/// The scan under way. A scan whose generation, top or progress doesn't
/// read starts again from the first torrent, up to the highest id stored;
/// one whose generation doesn't read reports [`UNREADABLE_GENERATION`].
fn read(c: &Connection) -> Result<Option<PackScan>> {
    let Some(rules) = get_i64(c, PACK_SCAN_RULES_KEY)? else {
        return Ok(None);
    };
    let generation = get_i64(c, PACK_SCAN_GEN_KEY)?;
    let top = get_i64(c, PACK_SCAN_TOP_KEY)?;
    let through = get_i64(c, PACK_SCAN_THROUGH_KEY)?;
    let (top, through) = match (generation, top, through) {
        (Some(_), Some(top), Some(through)) => (top, through),
        _ => (highest_id(c)?, 0),
    };
    Ok(Some(PackScan {
        generation: generation.unwrap_or(UNREADABLE_GENERATION),
        rules: rules as u64,
        top,
        through,
        target: get_text(c, PACK_SCAN_TARGET_KEY)?.unwrap_or_default(),
    }))
}

/// A generation past every one the store has handed out:
/// - one past the higher of [`PACK_SCAN_GEN_HIGH_KEY`] and
///   [`PACK_SCAN_GEN_KEY`], where either reads (the generation only goes
///   up, so it's the highest where no high is recorded);
/// - 1 where neither is set: no scan has started;
/// - otherwise (neither an integer, and one at least set: a store from
///   before the high whose generation doesn't read, or both unreadable),
///   one past this second times 2^31, saturated: past every generation
///   counted up from 1, and past every earlier fallback while the clock has
///   moved on since and fewer than 2^31 scans have started after it.
fn fresh_generation(c: &Connection) -> Result<i64> {
    let high = get(c, PACK_SCAN_GEN_HIGH_KEY)?;
    let generation = get(c, PACK_SCAN_GEN_KEY)?;
    let int = |v: &Option<rusqlite::types::Value>| match v {
        Some(rusqlite::types::Value::Integer(n)) => Some(*n),
        _ => None,
    };
    let base = match (int(&high), int(&generation)) {
        (Some(h), g) => h.max(g.unwrap_or(h)),
        (None, Some(g)) => g,
        (None, None) if high.is_none() && generation.is_none() => 0,
        (None, None) => {
            let now: i64 = c.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
            now.saturating_mul(1 << 31)
        }
    };
    Ok(base.saturating_add(1))
}

/// Records `generation` as the scan's, and raises the highest handed out
/// to it.
fn put_generation(c: &Connection, generation: i64) -> Result<()> {
    put(c, PACK_SCAN_GEN_KEY, &generation)?;
    raise_high(c, generation)
}

/// Raises the highest generation handed out to `generation`; one that
/// doesn't read as an integer takes it.
fn raise_high(c: &Connection, generation: i64) -> Result<()> {
    c.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = CASE
             WHEN typeof(value) = 'integer' THEN max(value, excluded.value)
             ELSE excluded.value END",
        params![PACK_SCAN_GEN_HIGH_KEY, generation],
    )?;
    Ok(())
}

/// Writes `scan` as the scan under way.
fn put_scan(c: &Connection, scan: &PackScan) -> Result<()> {
    put_generation(c, scan.generation)?;
    put(c, PACK_SCAN_RULES_KEY, &(scan.rules as i64))?;
    put(c, PACK_SCAN_TOP_KEY, &scan.top)?;
    put(c, PACK_SCAN_THROUGH_KEY, &scan.through)?;
    put(c, PACK_SCAN_TARGET_KEY, &scan.target)
}

/// The scan under way, in `c`'s transaction. One whose generation doesn't
/// read starts again under a fresh generation ([`fresh_generation`]),
/// from the first torrent: no walker holds it, so none records progress
/// in it or ends it. One whose generation reads raises the highest handed
/// out to it, so a scan an older build started, which kept no high, is
/// counted too.
fn read_repaired(c: &Connection) -> Result<Option<PackScan>> {
    let Some(mut scan) = read(c)? else {
        return Ok(None);
    };
    if scan.generation == UNREADABLE_GENERATION {
        scan.generation = fresh_generation(c)?;
        put_scan(c, &scan)?;
    } else {
        raise_high(c, scan.generation)?;
    }
    Ok(Some(scan))
}

fn highest_id(c: &Connection) -> Result<i64> {
    Ok(
        c.query_row("SELECT coalesce(max(id), 0) FROM torrents", [], |r| {
            r.get(0)
        })?,
    )
}

fn clear(c: &Connection) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM settings WHERE key IN (?1, ?2, ?3, ?4)",
        [
            PACK_SCAN_RULES_KEY,
            PACK_SCAN_TOP_KEY,
            PACK_SCAN_THROUGH_KEY,
            PACK_SCAN_TARGET_KEY,
        ],
    )?;
    Ok(())
}

/// Puts aside, in `c`'s transaction, the stored torrents `ids` and every
/// stored torrent with an id in one of `ranges` (inclusive).
fn put_aside(c: &Connection, ids: &[i64], ranges: &[(i64, i64)]) -> Result<usize> {
    let mut n = crate::list_pending::hide_ids(c, ids)?;
    let mut stmt = c.prepare_cached("SELECT id FROM torrents WHERE id BETWEEN ?1 AND ?2")?;
    for &(lo, hi) in ranges {
        let in_range: Vec<i64> = stmt
            .query_map([lo, hi], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        n += crate::list_pending::hide_ids(c, &in_range)?;
    }
    Ok(n)
}

impl Store {
    /// The scan under way, if any.
    pub fn pack_scan(&self) -> Result<Option<PackScan>> {
        read(&self.conn)
    }

    /// The pack rules' state the library was last scanned or judged
    /// under, if recorded.
    pub fn pack_scan_covered(&self) -> Result<Option<String>> {
        get_text(&self.conn, PACK_SCAN_COVERED_KEY)
    }

    #[cfg(test)]
    pub(crate) fn pack_scan_generation_for_tests(&self) -> i64 {
        get_i64(&self.conn, PACK_SCAN_GEN_KEY).unwrap().unwrap_or(0)
    }

    /// The count of changes that made the packs hold more.
    pub fn pack_scan_due(&self) -> Result<i64> {
        Ok(get_i64(&self.conn, PACK_SCAN_DUE_KEY)?.unwrap_or(0))
    }

    /// Records `covered`, the state of the engine loaded at core epoch
    /// `epoch` ([`CORE_EPOCH_KEY`], read before its rule set), as the state
    /// the library was judged under. It does so only where all of these
    /// hold, and returns whether it did:
    /// - nothing is recorded as covered;
    /// - no scan is under way;
    /// - no re-judge of every stored torrent is recorded
    ///   ([`CORE_PASS_KEY`] holds no value of any type);
    /// - the store's core epoch is `epoch` (an integer, or none for 0): no
    ///   change recorded through [`note_strengthened`], or that puts the
    ///   re-judge due, came after the engine's load.
    ///
    /// The caller passes the core epoch the engine it records was loaded
    /// at; after a re-judge, the one the pass began with. A core whose
    /// version moves records its re-judge at its first batch, so the caller
    /// seeds only once it has put due any re-judge its build needs.
    pub fn seed_pack_scan_covered(&mut self, covered: &str, epoch: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let seeded = get_text(&tx, PACK_SCAN_COVERED_KEY)?.is_none()
            && read(&tx)?.is_none()
            && get(&tx, CORE_PASS_KEY)?.is_none()
            && match get(&tx, CORE_EPOCH_KEY)? {
                None => epoch == 0,
                Some(rusqlite::types::Value::Integer(e)) => e == epoch,
                Some(_) => false,
            };
        if seeded {
            put(&tx, PACK_SCAN_COVERED_KEY, &covered)?;
        }
        tx.commit()?;
        Ok(seeded)
    }

    /// Starts a scan of `rules`, to cover `target` once done.
    /// - With none under way: from the first torrent, up to the highest id
    ///   stored.
    /// - With one under way that reads every rule of `rules` for the same
    ///   `target`: it goes on from where it is (a start after a restart).
    /// - Otherwise it starts again from the first torrent, with its rules
    ///   and `rules` together, up to the highest id stored: what it read
    ///   was read for another state.
    ///
    /// Each start from the first torrent takes a fresh generation, past
    /// every one handed out; so does a scan whose generation doesn't read,
    /// which starts again.
    pub fn start_pack_scan(&mut self, rules: u64, target: &str) -> Result<PackScan> {
        let tx = crate::begin_write(&mut self.conn)?;
        let under_way = read(&tx)?;
        let scan = match under_way {
            Some(s)
                if s.generation != UNREADABLE_GENERATION
                    && s.rules & rules == rules
                    && s.target == target =>
            {
                s
            }
            s => {
                let generation = fresh_generation(&tx)?;
                let top = highest_id(&tx)?;
                PackScan {
                    generation,
                    rules: rules | s.map_or(0, |s| s.rules),
                    top,
                    through: 0,
                    target: target.to_owned(),
                }
            }
        };
        put_scan(&tx, &scan)?;
        tx.commit()?;
        Ok(scan)
    }

    /// In one transaction, puts aside the stored torrents `ids` and every
    /// one in `ranges` (inclusive), and records that the scan of
    /// `generation` has read every torrent up to `through`. A generation
    /// that isn't the one under way records nothing of its progress; what
    /// it found is put aside all the same. Returns whether it was the one
    /// under way. A scan whose generation doesn't read starts again here
    /// under a fresh one, as in [`Store::finish_pack_scan`].
    pub fn pack_scan_progress(
        &mut self,
        generation: i64,
        ids: &[i64],
        ranges: &[(i64, i64)],
        through: i64,
    ) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        put_aside(&tx, ids, ranges)?;
        let current = read_repaired(&tx)?.filter(|s| s.generation == generation);
        if let Some(s) = &current
            && through > s.through
        {
            put(&tx, PACK_SCAN_THROUGH_KEY, &through)?;
        }
        tx.commit()?;
        Ok(current.is_some())
    }

    /// Ends the scan of `generation` once it has read every torrent up to
    /// its top: its target becomes what the library is covered under.
    /// Returns whether it ended it. A scan whose generation doesn't read
    /// isn't ended: it starts again from the first torrent under a fresh
    /// generation, which the caller finds by looking again.
    pub fn finish_pack_scan(&mut self, generation: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let done = read_repaired(&tx)?.filter(|s| s.generation == generation && s.read_all());
        if let Some(s) = &done {
            put(&tx, PACK_SCAN_COVERED_KEY, &s.target)?;
            clear(&tx)?;
        }
        tx.commit()?;
        Ok(done.is_some())
    }

    /// Ends a scan that can't go on: puts the re-judge of every stored
    /// torrent due, whatever the scan's state reads as, which ends any
    /// scan under way and leaves nothing covered until the re-judge
    /// completes. That judges what the scan would have put aside. Returns
    /// whether the scan under way was `generation`'s.
    pub fn stop_pack_scan(&mut self, generation: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let current = get_i64(&tx, PACK_SCAN_RULES_KEY)?.is_some()
            && get_i64(&tx, PACK_SCAN_GEN_KEY)? == Some(generation);
        crate::filter::core_due_from_start(&tx)?;
        tx.commit()?;
        Ok(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StoreConfig, flags};

    fn store() -> Store {
        Store::open_in_memory(StoreConfig::default()).unwrap()
    }

    fn stored(s: &Store, n: u8) -> i64 {
        s.conn
            .execute(
                "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                 VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                [&[n; 20][..]],
            )
            .unwrap();
        s.conn.last_insert_rowid()
    }

    fn aside(s: &Store, id: i64) -> bool {
        let f: i64 = s
            .conn
            .query_row("SELECT flags FROM torrents WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        f & flags::LIST_PENDING != 0
    }

    #[test]
    fn a_scan_starts_widens_and_goes_on() {
        let mut s = store();
        let a = stored(&s, 1);
        let first = s.start_pack_scan(0b01, "t1").unwrap();
        assert_eq!(
            (first.generation, first.rules, first.top, first.through),
            (1, 0b01, a, 0)
        );
        assert!(s.pack_scan_progress(1, &[], &[], a).unwrap());
        // The same rules for the same state: it goes on.
        let same = s.start_pack_scan(0b01, "t1").unwrap();
        assert_eq!((same.generation, same.through), (1, a));
        // The same rules for another state: what it read was read for the
        // other, so it starts again.
        let b = stored(&s, 2);
        let other = s.start_pack_scan(0b01, "t2").unwrap();
        assert_eq!(
            (other.generation, other.rules, other.top, other.through),
            (2, 0b01, b, 0)
        );
        s.pack_scan_progress(2, &[], &[], a).unwrap();
        // A rule it doesn't read: it starts again with both.
        let wider = s.start_pack_scan(0b10, "t2").unwrap();
        assert_eq!(
            (wider.generation, wider.rules, wider.top, wider.through),
            (3, 0b11, b, 0)
        );
        assert_eq!(s.pack_scan().unwrap(), Some(wider));
    }

    #[test]
    fn progress_puts_aside_and_records_only_its_generation() {
        let mut s = store();
        let ids: Vec<i64> = (1..=5).map(|n| stored(&s, n)).collect();
        s.start_pack_scan(1, "t").unwrap();
        assert!(
            s.pack_scan_progress(1, &[ids[0]], &[(ids[2], ids[3])], ids[3])
                .unwrap()
        );
        assert_eq!(
            ids.iter().map(|&i| aside(&s, i)).collect::<Vec<_>>(),
            [true, false, true, true, false]
        );
        assert_eq!(s.pack_scan().unwrap().unwrap().through, ids[3]);
        // An older generation's finds are put aside; its progress isn't kept.
        assert!(!s.pack_scan_progress(0, &[ids[1]], &[], ids[4]).unwrap());
        assert!(aside(&s, ids[1]));
        assert_eq!(s.pack_scan().unwrap().unwrap().through, ids[3]);
        // Progress never goes back.
        assert!(s.pack_scan_progress(1, &[], &[], ids[0]).unwrap());
        assert_eq!(s.pack_scan().unwrap().unwrap().through, ids[3]);
    }

    #[test]
    fn a_scan_finishes_once_it_has_read_everything() {
        let mut s = store();
        let a = stored(&s, 1);
        let b = stored(&s, 2);
        s.start_pack_scan(1, "target").unwrap();
        s.pack_scan_progress(1, &[], &[], a).unwrap();
        assert!(!s.finish_pack_scan(1).unwrap(), "short of its top");
        s.pack_scan_progress(1, &[], &[], b).unwrap();
        assert!(!s.finish_pack_scan(2).unwrap(), "another generation");
        assert!(s.finish_pack_scan(1).unwrap());
        assert_eq!(s.pack_scan().unwrap(), None);
        assert_eq!(s.pack_scan_covered().unwrap().as_deref(), Some("target"));
        // The next scan is a new generation.
        assert_eq!(s.start_pack_scan(1, "t").unwrap().generation, 2);
    }

    /// Values of each other type a generation can hold.
    const UNREADABLE: [&str; 3] = ["'7'", "7.5", "x'07'"];

    fn set_generation(s: &Store, key: &str, value: &str) {
        s.conn
            .execute(
                &format!(
                    "INSERT INTO settings (key, value) VALUES (?1, {value})
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value"
                ),
                [key],
            )
            .unwrap();
    }

    /// A scan of generations 1 to 3 under way, read through its second
    /// torrent with the first put aside, then its generation unreadable.
    fn unreadable_mid_scan(value: &str) -> (Store, [i64; 3]) {
        let mut s = store();
        let ids = [stored(&s, 1), stored(&s, 2), stored(&s, 3)];
        for _ in 0..3 {
            s.start_pack_scan(1, &format!("t{}", s.pack_scan_generation_for_tests()))
                .unwrap();
        }
        assert!(s.pack_scan_progress(3, &[ids[0]], &[], ids[1]).unwrap());
        set_generation(&s, PACK_SCAN_GEN_KEY, value);
        (s, ids)
    }

    #[test]
    fn an_unreadable_generation_is_matched_by_no_walker() {
        for value in UNREADABLE {
            let (mut s, ids) = unreadable_mid_scan(value);
            let reported = s.pack_scan().unwrap().unwrap();
            assert_eq!(reported.generation, UNREADABLE_GENERATION, "{value}");
            // Every generation a walker could hold, and the report value.
            for old in [0, 1, 2, 3, UNREADABLE_GENERATION] {
                let (mut s, _) = unreadable_mid_scan(value);
                assert!(!s.pack_scan_progress(old, &[ids[2]], &[], ids[2]).unwrap());
                assert!(aside(&s, ids[2]), "{value} {old}: its finds put aside");
                let scan = s.pack_scan().unwrap().unwrap();
                assert!(scan.generation > 3, "{value} {old}: {}", scan.generation);
                assert_eq!((scan.rules, scan.top, scan.through), (1, ids[2], 0));
                let (mut s, _) = unreadable_mid_scan(value);
                assert!(!s.finish_pack_scan(old).unwrap(), "{value} {old}");
                assert_eq!(s.pack_scan_covered().unwrap(), None);
            }
            // The scan starts again from the first torrent and ends under
            // its fresh generation.
            assert!(!s.finish_pack_scan(3).unwrap());
            let fresh = s.pack_scan().unwrap().unwrap();
            assert_eq!((fresh.generation, fresh.through), (4, 0), "{value}");
            assert!(s.pack_scan_progress(4, &[], &[], ids[2]).unwrap());
            assert!(s.finish_pack_scan(4).unwrap());
            assert_eq!(s.pack_scan_covered().unwrap().as_deref(), Some("t2"));
        }
    }

    #[test]
    fn a_start_restarts_a_scan_whose_generation_is_unreadable() {
        for value in UNREADABLE {
            let (mut s, ids) = unreadable_mid_scan(value);
            // The same rules and state: it would go on, but it can't.
            let scan = s.start_pack_scan(1, "t2").unwrap();
            assert_eq!((scan.generation, scan.through, scan.top), (4, 0, ids[2]));
            assert!(!s.pack_scan_progress(3, &[], &[], ids[2]).unwrap());
            assert_eq!(s.pack_scan().unwrap(), Some(scan));
        }
    }

    #[test]
    fn a_generation_goes_past_the_highest_handed_out() {
        let (mut s, _) = unreadable_mid_scan("'x'");
        // Ended and gone: a later start still goes past the high.
        s.conn
            .execute("DELETE FROM settings WHERE key = ?1", [PACK_SCAN_GEN_KEY])
            .unwrap();
        assert_eq!(s.start_pack_scan(2, "u").unwrap().generation, 4);
        assert_eq!(get_i64(&s.conn, PACK_SCAN_GEN_HIGH_KEY).unwrap(), Some(4));
        // A store from before the high: its generation counts on.
        let mut old = store();
        set_generation(&old, PACK_SCAN_GEN_KEY, "9");
        assert_eq!(old.start_pack_scan(1, "t").unwrap().generation, 10);
        assert_eq!(
            get_i64(&old.conn, PACK_SCAN_GEN_HIGH_KEY).unwrap(),
            Some(10)
        );
        // An older build that counted on without raising the high, and a
        // generation lowered under it: past the higher of the two.
        for (generation, high, next) in [("12", "10", 13), ("2", "10", 11)] {
            let mut s = store();
            set_generation(&s, PACK_SCAN_GEN_KEY, generation);
            set_generation(&s, PACK_SCAN_GEN_HIGH_KEY, high);
            assert_eq!(s.start_pack_scan(1, "t").unwrap().generation, next);
        }
        // A scan under way below the high, gone on with: the high stays,
        // and a fresh generation goes past it.
        let mut s = store();
        let id = stored(&s, 1);
        s.start_pack_scan(1, "t").unwrap();
        set_generation(&s, PACK_SCAN_GEN_KEY, "2");
        set_generation(&s, PACK_SCAN_GEN_HIGH_KEY, "10");
        assert_eq!(s.start_pack_scan(1, "t").unwrap().generation, 2);
        assert!(s.pack_scan_progress(2, &[], &[], 0).unwrap());
        assert_eq!(get_i64(&s.conn, PACK_SCAN_GEN_HIGH_KEY).unwrap(), Some(10));
        set_generation(&s, PACK_SCAN_GEN_KEY, "'x'");
        assert!(!s.pack_scan_progress(2, &[], &[], id).unwrap());
        assert_eq!(s.pack_scan().unwrap().unwrap().generation, 11);
    }

    #[test]
    fn a_scan_an_older_build_started_raises_the_high() {
        let mut s = store();
        let id = stored(&s, 1);
        s.start_pack_scan(1, "t").unwrap();
        // As an older build left it: its generation, no high.
        set_generation(&s, PACK_SCAN_GEN_KEY, "7");
        s.conn
            .execute(
                "DELETE FROM settings WHERE key = ?1",
                [PACK_SCAN_GEN_HIGH_KEY],
            )
            .unwrap();
        assert!(s.pack_scan_progress(7, &[], &[], id).unwrap());
        assert_eq!(get_i64(&s.conn, PACK_SCAN_GEN_HIGH_KEY).unwrap(), Some(7));
        let mut s = store();
        s.start_pack_scan(1, "t").unwrap();
        set_generation(&s, PACK_SCAN_GEN_KEY, "7");
        s.conn
            .execute(
                "DELETE FROM settings WHERE key = ?1",
                [PACK_SCAN_GEN_HIGH_KEY],
            )
            .unwrap();
        assert!(s.finish_pack_scan(7).unwrap());
        assert_eq!(get_i64(&s.conn, PACK_SCAN_GEN_HIGH_KEY).unwrap(), Some(7));
    }

    #[test]
    fn with_neither_readable_a_generation_goes_past_every_counted_one() {
        // The high unreadable too, or absent: a store from before it.
        let cases = UNREADABLE.iter().map(|v| Some(*v)).chain([None]);
        for (high, value) in cases.zip(UNREADABLE.iter().cycle()) {
            let (mut s, _) = unreadable_mid_scan(value);
            match high {
                Some(h) => set_generation(&s, PACK_SCAN_GEN_HIGH_KEY, h),
                None => {
                    s.conn
                        .execute(
                            "DELETE FROM settings WHERE key = ?1",
                            [PACK_SCAN_GEN_HIGH_KEY],
                        )
                        .unwrap();
                }
            }
            let now: i64 = s
                .conn
                .query_row("SELECT unixepoch()", [], |r| r.get(0))
                .unwrap();
            let fresh = s.start_pack_scan(1, "t2").unwrap().generation;
            assert!(fresh > now * (1 << 31), "{high:?} {value}: {fresh}");
            assert_eq!(
                get_i64(&s.conn, PACK_SCAN_GEN_HIGH_KEY).unwrap(),
                Some(fresh)
            );
            // Counted on from there.
            assert_eq!(s.start_pack_scan(2, "t2").unwrap().generation, fresh + 1);
        }
    }

    #[test]
    fn a_stopped_scan_puts_the_re_judge_due() {
        let mut s = store();
        stored(&s, 1);
        s.start_pack_scan(1, "target").unwrap();
        assert_eq!(get_i64(&s.conn, CORE_PASS_KEY).unwrap(), None);
        assert!(s.stop_pack_scan(1).unwrap());
        assert!(get_i64(&s.conn, CORE_PASS_KEY).unwrap().is_some());
        assert_eq!(s.pack_scan().unwrap(), None);
        assert_eq!(s.pack_scan_covered().unwrap(), None);
        // Another generation's stop puts it due all the same.
        s.conn
            .execute("DELETE FROM settings WHERE key = ?1", [CORE_PASS_KEY])
            .unwrap();
        assert!(!s.stop_pack_scan(7).unwrap());
        assert!(get_i64(&s.conn, CORE_PASS_KEY).unwrap().is_some());
    }

    /// The re-judge completing: what it recorded goes.
    fn complete(s: &Store) {
        s.conn
            .execute("DELETE FROM settings WHERE key = ?1", [CORE_PASS_KEY])
            .unwrap();
    }

    /// The core epoch an engine loaded at this point records.
    fn loaded(s: &Store) -> i64 {
        get_i64(&s.conn, CORE_EPOCH_KEY).unwrap().unwrap_or(0)
    }

    /// Covered, with nothing due: as a completed re-judge leaves it.
    fn covered(s: &mut Store, state: &str) {
        complete(s);
        s.conn
            .execute(
                "DELETE FROM settings WHERE key = ?1",
                [PACK_SCAN_COVERED_KEY],
            )
            .unwrap();
        let epoch = loaded(s);
        assert!(s.seed_pack_scan_covered(state, epoch).unwrap());
    }

    #[test]
    fn a_state_no_one_judged_is_never_covered() {
        // (a) Covered under E1; a pack switched on; the engine loaded after
        // it isn't recorded as covered from the epoch read ahead of it.
        // What's covered stays E1 until a scan covers E2.
        let mut s = store();
        covered(&mut s, "E1");
        let loaded_e1 = loaded(&s);
        s.set_pack_switch("malware", true).unwrap();
        complete(&s);
        assert!(!s.seed_pack_scan_covered("E2", loaded_e1).unwrap());
        assert_eq!(s.pack_scan_covered().unwrap().as_deref(), Some("E1"));
        // Taken away by a change that puts the re-judge due, it's
        // recorded from the engine loaded after the last change only.
        s.set_pack_switch("malware", false).unwrap();
        complete(&s);
        assert!(!s.seed_pack_scan_covered("E2", loaded_e1).unwrap());
        let loaded_e3 = loaded(&s);
        assert!(s.seed_pack_scan_covered("E3", loaded_e3).unwrap());
        // (b) Nothing covered; a pack switched on while a re-judge is under
        // way past its matches: the re-judge's engine isn't recorded.
        let mut s = store();
        s.set_pack_switch("lures", true).unwrap();
        let pass_began = loaded(&s);
        s.set_pack_switch("malware", true).unwrap();
        complete(&s);
        assert!(!s.seed_pack_scan_covered("pass", pass_began).unwrap());
        assert_eq!(s.pack_scan_covered().unwrap(), None);
    }

    #[test]
    fn a_value_of_the_wrong_type_reads_as_missing() {
        let mut s = store();
        let a = stored(&s, 1);
        s.start_pack_scan(1, "t").unwrap();
        s.pack_scan_progress(1, &[], &[], a).unwrap();
        for key in [PACK_SCAN_GEN_KEY, PACK_SCAN_TOP_KEY, PACK_SCAN_THROUGH_KEY] {
            s.conn
                .execute("UPDATE settings SET value = 'x' WHERE key = ?1", [key])
                .unwrap();
            let scan = s.pack_scan().unwrap().unwrap();
            assert_eq!((scan.top, scan.through), (a, 0), "{key}");
            s.pack_scan_progress(scan.generation, &[], &[], 0).unwrap();
            s.finish_pack_scan(scan.generation).unwrap();
            s.start_pack_scan(1, "t").unwrap();
        }
        s.conn
            .execute(
                "UPDATE settings SET value = X'00' WHERE key = ?1",
                [PACK_SCAN_TARGET_KEY],
            )
            .unwrap();
        assert!(s.pack_scan().unwrap().is_some());
        assert!(s.stop_pack_scan(0).is_ok());
        assert!(get_i64(&s.conn, CORE_PASS_KEY).unwrap().is_some());
    }

    #[test]
    fn a_change_that_puts_the_re_judge_due_takes_away_whats_covered() {
        let mut s = store();
        let a = stored(&s, 1);
        type Change = fn(&mut Store);
        let changes: [(&str, Change); 3] = [
            ("a switch off", |s| {
                s.set_pack_switch("malware", false).unwrap()
            }),
            ("an override", |s| {
                s.set_pack_override("MW-1", Some("1\n1\nflag")).unwrap()
            }),
            ("versions", |s| {
                s.write_pack_versions([Some("x"), Some("x")], None).unwrap()
            }),
        ];
        for (what, change) in changes {
            s.set_pack_switch("malware", true).unwrap();
            covered(&mut s, "c1");
            s.start_pack_scan(1, "t").unwrap();
            s.pack_scan_progress(1, &[], &[], a).unwrap();
            let generation = s.pack_scan().unwrap().unwrap().generation;
            change(&mut s);
            assert_eq!(s.pack_scan_covered().unwrap(), None, "{what}");
            assert_eq!(s.pack_scan().unwrap(), None, "{what}");
            // The scan it took away ends with nothing written.
            assert!(!s.finish_pack_scan(generation).unwrap(), "{what}");
            assert!(!s.stop_pack_scan(generation).unwrap(), "{what}");
            assert_eq!(s.pack_scan_covered().unwrap(), None, "{what}");
        }
    }

    #[test]
    fn off_then_on_finds_nothing_covered() {
        let mut s = store();
        s.set_pack_switch("malware", true).unwrap();
        covered(&mut s, "malware on");
        s.set_pack_switch("malware", false).unwrap();
        s.set_pack_switch("malware", true).unwrap();
        // The pack is on as it was, and nothing says the library was
        // judged under it since it was off.
        assert_eq!(s.pack_scan_covered().unwrap(), None);
    }

    #[test]
    fn a_scan_whose_state_doesnt_read_starts_again() {
        let mut s = store();
        let a = stored(&s, 1);
        let b = stored(&s, 2);
        for key in [PACK_SCAN_GEN_KEY, PACK_SCAN_TOP_KEY, PACK_SCAN_THROUGH_KEY] {
            s.start_pack_scan(1, "t").unwrap();
            let generation = s.pack_scan().unwrap().unwrap().generation;
            s.pack_scan_progress(generation, &[], &[], b).unwrap();
            assert!(s.pack_scan().unwrap().unwrap().read_all());
            s.conn
                .execute("DELETE FROM settings WHERE key = ?1", [key])
                .unwrap();
            let scan = s.pack_scan().unwrap().unwrap();
            assert_eq!((scan.top, scan.through), (b, 0), "{key}");
            assert!(!scan.read_all(), "{key}");
            s.pack_scan_progress(scan.generation, &[], &[], a).unwrap();
            s.finish_pack_scan(scan.generation).unwrap();
            s.conn
                .execute("DELETE FROM settings WHERE key = ?1", [PACK_SCAN_RULES_KEY])
                .unwrap();
        }
    }

    #[test]
    fn changes_that_make_the_packs_hold_more_are_counted() {
        let mut s = store();
        let due = |s: &Store| s.pack_scan_due().unwrap();
        s.set_pack_switch("malware", true).unwrap();
        assert_eq!(due(&s), 1, "a pack switched on");
        s.set_pack_switch("malware", true).unwrap();
        assert_eq!(due(&s), 1, "already on");
        s.set_pack_switch("MW-1", false).unwrap();
        assert_eq!(due(&s), 1, "a rule switched off");
        s.set_pack_switch("MW-1", true).unwrap();
        assert_eq!(due(&s), 2, "a rule switched on again");
        s.write_pack_versions([Some("a"), Some("a")], None).unwrap();
        assert_eq!(due(&s), 2, "versions alone");
        s.write_pack_versions([Some("a"), Some("a")], Some(("lures", true)))
            .unwrap();
        assert_eq!(due(&s), 3, "a pack switched on, its versions as they were");
        s.write_pack_versions([Some("a"), Some("a")], Some(("lures", true)))
            .unwrap();
        assert_eq!(due(&s), 3, "already on");
        s.write_pack_versions([Some("b"), Some("b")], Some(("scams", true)))
            .unwrap();
        assert_eq!(due(&s), 3, "a pack switched on with versions that change");
        s.write_pack_versions([Some("b"), Some("b")], Some(("lures", false)))
            .unwrap();
        assert_eq!(due(&s), 3, "a pack switched off");
        s.set_pack_override("MW-1", Some("1\n1\nflag")).unwrap();
        assert_eq!(due(&s), 3, "an override that weakens");
        s.set_pack_override_strengthening("MW-1", None).unwrap();
        assert_eq!(due(&s), 4, "an override that strengthens");
        // Each change keeps the re-judge of every stored torrent due.
        assert!(get_i64(&s.conn, CORE_PASS_KEY).unwrap().is_some());
    }

    /// An override written by a caller that doesn't say which way it goes
    /// puts the re-judge of every stored torrent due, and records no scan.
    #[test]
    fn a_plain_override_puts_the_re_judge_due() {
        let mut s = store();
        for value in [Some("1\n1\ndrop"), Some("1\n1\nflag"), None] {
            s.conn
                .execute("DELETE FROM settings WHERE key = ?1", [CORE_PASS_KEY])
                .unwrap();
            let due = s.pack_scan_due().unwrap();
            s.set_pack_override("MW-1", value).unwrap();
            assert!(
                get_i64(&s.conn, CORE_PASS_KEY).unwrap().is_some(),
                "{value:?}"
            );
            assert_eq!(s.pack_scan_due().unwrap(), due, "{value:?}");
        }
    }

    /// A change that makes the packs hold more moves the core epoch: a
    /// write judged by an engine loaded ahead of it is put aside, and no
    /// such engine is recorded as covering the library.
    #[test]
    fn a_change_that_makes_the_packs_hold_more_moves_the_core_epoch() {
        let mut s = store();
        let a = stored(&s, 1);
        covered(&mut s, "c");
        let before = loaded(&s);
        note_strengthened(&s.conn).unwrap();
        assert_eq!(loaded(&s), before + 1);
        assert_eq!(s.pack_scan_due().unwrap(), 1);
        assert_eq!(crate::note_core_written(&s.conn, before, &[a]).unwrap(), 1);
        assert!(aside(&s, a));
        assert!(!s.seed_pack_scan_covered("ahead", before).unwrap());
        // It puts no re-judge of every stored torrent due by itself.
        assert_eq!(get_i64(&s.conn, CORE_PASS_KEY).unwrap(), None);
        // An engine loaded ahead of it keeps what it put aside waiting; one
        // loaded after it (`FilterState::core_epoch`) serves it.
        let generation = s.class_gen().unwrap();
        let lists = s.lists_epoch().unwrap();
        s.set_rejudged_by(generation, lists, before, &[], &[a])
            .unwrap()
            .unwrap();
        assert!(aside(&s, a));
        let reloaded = s.filter_state().unwrap().core_epoch;
        assert_eq!(reloaded, before + 1);
        s.set_rejudged_by(generation, lists, reloaded, &[], &[a])
            .unwrap()
            .unwrap();
        assert!(!aside(&s, a));
    }

    /// With something covered, a change that makes the packs hold more
    /// and nothing less puts no re-judge due: a library scan finds what it
    /// holds. With nothing covered, and for any other change, every stored
    /// torrent is judged again.
    #[test]
    fn only_a_strengthening_change_over_a_covered_library_skips_the_re_judge() {
        let mut s = store();
        let due = |s: &Store| get(&s.conn, CORE_PASS_KEY).unwrap().is_some();
        s.set_pack_switch("malware", true).unwrap();
        assert!(due(&s), "nothing covered");
        type Change = fn(&mut Store);
        let strengthening: [(&str, Change); 3] = [
            ("a pack on", |s| s.set_pack_switch("lures", true).unwrap()),
            ("a rule on", |s| s.set_pack_switch("MW-1", true).unwrap()),
            ("an override", |s| {
                s.set_pack_override_strengthening("MW-2", Some("1\n2\ndrop"))
                    .unwrap()
            }),
        ];
        s.set_pack_switch("MW-1", false).unwrap();
        for (what, change) in strengthening {
            covered(&mut s, what);
            change(&mut s);
            assert!(!due(&s), "{what}");
            assert_eq!(s.pack_scan_covered().unwrap().as_deref(), Some(what));
        }
        s.write_pack_versions([Some("a"), Some("a")], None).unwrap();
        let other: [(&str, Change); 5] = [
            ("a pack off", |s| s.set_pack_switch("lures", false).unwrap()),
            ("an override that weakens", |s| {
                s.set_pack_override("MW-2", Some("1\n2\nflag")).unwrap()
            }),
            ("versions alone", |s| {
                s.write_pack_versions([Some("b"), Some("b")], None).unwrap()
            }),
            ("a pack on with its versions", |s| {
                s.write_pack_versions([Some("c"), Some("c")], Some(("scams", true)))
                    .unwrap()
            }),
            ("defaults", |s| {
                s.conn
                    .execute(
                        "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, '1')",
                        [crate::PACKS_FRESH_KEY],
                    )
                    .unwrap();
                assert!(s.apply_pack_defaults(true, &["spam"], None).unwrap());
            }),
        ];
        for (what, change) in other {
            covered(&mut s, what);
            change(&mut s);
            assert!(due(&s), "{what}");
            assert_eq!(s.pack_scan_covered().unwrap(), None, "{what}");
        }
        // A pack switched on with its versions as they were.
        covered(&mut s, "as they were");
        s.write_pack_versions([Some("c"), Some("c")], Some(("lures", true)))
            .unwrap();
        assert!(!due(&s));
    }

    /// A write judged by an engine loaded ahead of a pack switched on over
    /// a covered library, and committed after it, is put aside.
    #[test]
    fn a_write_judged_ahead_of_a_pack_switched_on_is_put_aside() {
        let mut s = store();
        let a = stored(&s, 1);
        covered(&mut s, "c");
        let judged_at = s.filter_state().unwrap().core_epoch;
        s.set_pack_switch("malware", true).unwrap();
        assert!(get(&s.conn, CORE_PASS_KEY).unwrap().is_none());
        assert_eq!(
            crate::note_core_written(&s.conn, judged_at, &[a]).unwrap(),
            1
        );
        assert!(aside(&s, a));
    }

    /// Seeding the pack versions takes away what's covered and puts every
    /// stored torrent's re-judge due.
    #[test]
    fn seeding_the_pack_versions_puts_the_re_judge_due() {
        let mut s = store();
        covered(&mut s, "c");
        assert!(
            s.seed_pack_versions("MW-1@1", "SC-1", "SC-2", "rules")
                .unwrap()
                .is_some()
        );
        assert!(get(&s.conn, CORE_PASS_KEY).unwrap().is_some());
        assert_eq!(s.pack_scan_covered().unwrap(), None);
    }

    /// The core's own keys keep the seed closed whatever their type: a
    /// re-judge recorded as text, or a core epoch that isn't an integer.
    #[test]
    fn the_core_keys_keep_the_seed_closed() {
        let mut s = store();
        for (key, value) in [(CORE_PASS_KEY, "x"), (CORE_EPOCH_KEY, "x")] {
            complete(&s);
            s.conn
                .execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    [key, value],
                )
                .unwrap();
            assert!(!s.seed_pack_scan_covered("seed", 0).unwrap(), "{key}");
            s.conn
                .execute("DELETE FROM settings WHERE key = ?1", [key])
                .unwrap();
        }
        // A fresh store: no epoch reads as 0.
        assert!(s.seed_pack_scan_covered("seed", 0).unwrap());
    }

    #[test]
    fn covered_is_seeded_only_with_nothing_due() {
        let mut s = store();
        s.start_pack_scan(1, "t").unwrap();
        let epoch = loaded(&s);
        assert!(
            !s.seed_pack_scan_covered("seed", epoch).unwrap(),
            "a scan under way"
        );
        s.stop_pack_scan(1).unwrap();
        let epoch = loaded(&s);
        assert!(
            !s.seed_pack_scan_covered("seed", epoch).unwrap(),
            "a re-judge due"
        );
        complete(&s);
        assert!(
            !s.seed_pack_scan_covered("seed", epoch - 1).unwrap(),
            "loaded ahead of a change"
        );
        assert!(s.seed_pack_scan_covered("seed", epoch).unwrap());
        assert!(
            !s.seed_pack_scan_covered("again", epoch).unwrap(),
            "already recorded"
        );
        assert_eq!(s.pack_scan_covered().unwrap().as_deref(), Some("seed"));
    }
}
