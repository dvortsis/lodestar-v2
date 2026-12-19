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
//!
//! The store doesn't know the pack rules: rules are a bit set and states
//! are text, both the caller's.

use rusqlite::{Connection, OptionalExtension, params};

use crate::{CORE_PASS_KEY, Result, Store};

/// Each pack rule's state the library was last scanned or judged under.
pub const PACK_SCAN_COVERED_KEY: &str = "filter.pack_scan.covered";

/// The count of changes that made the packs hold more.
pub const PACK_SCAN_DUE_KEY: &str = "filter.pack_scan.due";

/// The last scan's generation: it goes up with each scan started or
/// widened, and is kept once the scan ends.
pub const PACK_SCAN_GEN_KEY: &str = "filter.pack_scan.gen";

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

fn get_i64(c: &Connection, key: &str) -> Result<Option<i64>> {
    Ok(
        c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?,
    )
}

fn get_text(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(
        c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?,
    )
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

/// In `c`'s transaction, a change that makes the packs hold more: counted.
pub(crate) fn note_strengthened(c: &Connection) -> Result<()> {
    add_one(c, PACK_SCAN_DUE_KEY)
}

fn read(c: &Connection) -> Result<Option<PackScan>> {
    let Some(rules) = get_i64(c, PACK_SCAN_RULES_KEY)? else {
        return Ok(None);
    };
    Ok(Some(PackScan {
        generation: get_i64(c, PACK_SCAN_GEN_KEY)?.unwrap_or(0),
        rules: rules as u64,
        top: get_i64(c, PACK_SCAN_TOP_KEY)?.unwrap_or(0),
        through: get_i64(c, PACK_SCAN_THROUGH_KEY)?.unwrap_or(0),
        target: get_text(c, PACK_SCAN_TARGET_KEY)?.unwrap_or_default(),
    }))
}

fn clear(c: &Connection) -> Result<()> {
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

    /// The count of changes that made the packs hold more.
    pub fn pack_scan_due(&self) -> Result<i64> {
        Ok(get_i64(&self.conn, PACK_SCAN_DUE_KEY)?.unwrap_or(0))
    }

    /// Records `covered` as the state the library was judged under, where
    /// none is recorded, no scan is under way and no re-judge of every
    /// stored torrent is due. Returns whether it recorded it.
    pub fn seed_pack_scan_covered(&mut self, covered: &str) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let seeded = get_text(&tx, PACK_SCAN_COVERED_KEY)?.is_none()
            && read(&tx)?.is_none()
            && get_i64(&tx, CORE_PASS_KEY)?.is_none();
        if seeded {
            put(&tx, PACK_SCAN_COVERED_KEY, &covered)?;
        }
        tx.commit()?;
        Ok(seeded)
    }

    /// Starts a scan of `rules`, to cover `target` once done.
    /// - With none under way: from the first torrent, up to the highest id
    ///   stored.
    /// - With one under way that reads every rule of `rules`: it goes on
    ///   from where it is, covering `target` once done.
    /// - Otherwise it starts again from the first torrent, with its rules
    ///   and `rules` together, up to the highest id stored.
    ///
    /// Each start goes up a generation.
    pub fn start_pack_scan(&mut self, rules: u64, target: &str) -> Result<PackScan> {
        let tx = crate::begin_write(&mut self.conn)?;
        let under_way = read(&tx)?;
        let scan = match under_way {
            Some(s) if s.rules & rules == rules => PackScan {
                target: target.to_owned(),
                ..s
            },
            s => {
                let generation = get_i64(&tx, PACK_SCAN_GEN_KEY)?.unwrap_or(0) + 1;
                let top: i64 =
                    tx.query_row("SELECT coalesce(max(id), 0) FROM torrents", [], |r| {
                        r.get(0)
                    })?;
                PackScan {
                    generation,
                    rules: rules | s.map_or(0, |s| s.rules),
                    top,
                    through: 0,
                    target: target.to_owned(),
                }
            }
        };
        put(&tx, PACK_SCAN_GEN_KEY, &scan.generation)?;
        put(&tx, PACK_SCAN_RULES_KEY, &(scan.rules as i64))?;
        put(&tx, PACK_SCAN_TOP_KEY, &scan.top)?;
        put(&tx, PACK_SCAN_THROUGH_KEY, &scan.through)?;
        put(&tx, PACK_SCAN_TARGET_KEY, &scan.target)?;
        tx.commit()?;
        Ok(scan)
    }

    /// In one transaction, puts aside the stored torrents `ids` and every
    /// one in `ranges` (inclusive), and records that the scan of
    /// `generation` has read every torrent up to `through`. A generation
    /// that isn't the one under way records nothing of its progress; what
    /// it found is put aside all the same. Returns whether it was the one
    /// under way.
    pub fn pack_scan_progress(
        &mut self,
        generation: i64,
        ids: &[i64],
        ranges: &[(i64, i64)],
        through: i64,
    ) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        put_aside(&tx, ids, ranges)?;
        let current = read(&tx)?.filter(|s| s.generation == generation);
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
    /// Returns whether it ended it.
    pub fn finish_pack_scan(&mut self, generation: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let done = read(&tx)?.filter(|s| s.generation == generation && s.read_all());
        if let Some(s) = &done {
            put(&tx, PACK_SCAN_COVERED_KEY, &s.target)?;
            clear(&tx)?;
        }
        tx.commit()?;
        Ok(done.is_some())
    }

    /// Ends the scan of `generation` where it can't go on, and puts the
    /// re-judge of every stored torrent due in the same transaction: that
    /// judges what the scan would have put aside. Its target becomes what
    /// the library is covered under. Returns whether it ended it.
    pub fn stop_pack_scan(&mut self, generation: i64) -> Result<bool> {
        let tx = crate::begin_write(&mut self.conn)?;
        let stopped = read(&tx)?.filter(|s| s.generation == generation);
        if let Some(s) = &stopped {
            crate::filter::core_due_from_start(&tx)?;
            put(&tx, PACK_SCAN_COVERED_KEY, &s.target)?;
            clear(&tx)?;
        }
        tx.commit()?;
        Ok(stopped.is_some())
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
        // Rules it reads already: it goes on, covering the new state.
        let same = s.start_pack_scan(0b01, "t2").unwrap();
        assert_eq!(
            (same.generation, same.through, same.target.as_str()),
            (1, a, "t2")
        );
        // A rule it doesn't read: it starts again with both.
        let b = stored(&s, 2);
        let wider = s.start_pack_scan(0b10, "t3").unwrap();
        assert_eq!(
            (wider.generation, wider.rules, wider.top, wider.through),
            (2, 0b11, b, 0)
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

    #[test]
    fn a_stopped_scan_puts_the_re_judge_due() {
        let mut s = store();
        stored(&s, 1);
        s.start_pack_scan(1, "target").unwrap();
        assert_eq!(get_i64(&s.conn, CORE_PASS_KEY).unwrap(), None);
        assert!(!s.stop_pack_scan(2).unwrap());
        assert_eq!(get_i64(&s.conn, CORE_PASS_KEY).unwrap(), None);
        assert!(s.stop_pack_scan(1).unwrap());
        assert!(get_i64(&s.conn, CORE_PASS_KEY).unwrap().is_some());
        assert_eq!(s.pack_scan().unwrap(), None);
        assert_eq!(s.pack_scan_covered().unwrap().as_deref(), Some("target"));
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
        s.write_pack_versions([Some("a"), Some("a")], Some(("lures", true)))
            .unwrap();
        assert_eq!(due(&s), 3, "a pack switched on with its versions");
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

    #[test]
    fn covered_is_seeded_only_with_nothing_due() {
        let mut s = store();
        s.start_pack_scan(1, "t").unwrap();
        assert!(
            !s.seed_pack_scan_covered("seed").unwrap(),
            "a scan under way"
        );
        s.stop_pack_scan(1).unwrap();
        s.conn
            .execute(
                "DELETE FROM settings WHERE key = ?1",
                [PACK_SCAN_COVERED_KEY],
            )
            .unwrap();
        assert!(!s.seed_pack_scan_covered("seed").unwrap(), "a re-judge due");
        s.conn
            .execute("DELETE FROM settings WHERE key = ?1", [CORE_PASS_KEY])
            .unwrap();
        assert!(s.seed_pack_scan_covered("seed").unwrap());
        assert!(
            !s.seed_pack_scan_covered("again").unwrap(),
            "already recorded"
        );
        assert_eq!(s.pack_scan_covered().unwrap().as_deref(), Some("seed"));
    }
}
