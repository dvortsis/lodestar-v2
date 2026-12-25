//! Collections (architecture §7): named, ordered lists of torrents.
//!
//! Positions are integers within a collection, ascending; appends go after
//! the last one, and a reorder rewrites them densely. A torrent is in a
//! collection at most once. Deleting a collection or a torrent removes its
//! entries.

use rusqlite::{OptionalExtension, Transaction, named_params, params};

use crate::saved::SHOWN;
use crate::user_data::{check_name, check_note, sql_limit};
use crate::{Error, Result, Store, flags};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collection {
    pub id: i64,
    pub name: String,
    pub note: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub items: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectionItem {
    pub torrent_id: i64,
    pub position: i64,
    pub added_at: i64,
}

const COLUMNS: &str = "c.id, c.name, c.note, c.created_at, c.updated_at,
    (SELECT count(*) FROM collection_items i WHERE i.collection_id = c.id)";

/// [`COLUMNS`] with `items` counting the entries [`SHOWN`] keeps
/// (`:hidden`, `:type` as [`Store::unread_shown`] takes them).
fn shown_columns() -> String {
    format!(
        "c.id, c.name, c.note, c.created_at, c.updated_at,
         (SELECT count(*) FROM collection_items i JOIN torrents t ON t.id = i.torrent_id
          WHERE i.collection_id = c.id AND {SHOWN})"
    )
}

/// `:hidden` for [`SHOWN`]: filter-hidden torrents count unless asked for.
fn hidden_mask(hidden_ok: bool) -> i64 {
    if hidden_ok { 0 } else { flags::HIDDEN }
}

fn count(tx: &Transaction<'_>, sql: &str, id: Option<i64>) -> Result<u64> {
    let mut stmt = tx.prepare_cached(sql)?;
    Ok(match id {
        Some(id) => stmt.query_row([id], |r| crate::get_u64(r, 0))?,
        None => stmt.query_row([], |r| crate::get_u64(r, 0))?,
    })
}

fn item(r: &rusqlite::Row<'_>) -> rusqlite::Result<CollectionItem> {
    Ok(CollectionItem {
        torrent_id: r.get(0)?,
        position: r.get(1)?,
        added_at: r.get(2)?,
    })
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Collection> {
    Ok(Collection {
        id: r.get(0)?,
        name: r.get(1)?,
        note: r.get(2)?,
        created_at: r.get(3)?,
        updated_at: r.get(4)?,
        items: crate::get_u64(r, 5)?,
    })
}

fn check(name: &str, note: Option<&str>) -> Result<()> {
    check_name(name)?;
    note.map(check_note).transpose()?;
    Ok(())
}

fn exists(tx: &Transaction<'_>, id: i64) -> Result<()> {
    let known: bool = tx
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM collections WHERE id = ?1)")?
        .query_row([id], |r| r.get(0))?;
    if known {
        Ok(())
    } else {
        Err(Error::NotFound("collection"))
    }
}

fn touch(tx: &Transaction<'_>, id: i64, now: i64) -> Result<()> {
    tx.prepare_cached("UPDATE collections SET updated_at = ?2 WHERE id = ?1")?
        .execute(params![id, now])?;
    Ok(())
}

impl Store {
    /// Collections kept at most.
    pub const MAX_COLLECTIONS: u64 = 1_000;
    /// Entries in one collection at most.
    pub const MAX_COLLECTION_ENTRIES: u64 = 10_000;
    /// Entries across every collection at most.
    pub const MAX_ALL_COLLECTION_ENTRIES: u64 = 100_000;

    /// Makes a collection; [`Error::Full`] (`"collections"`) when
    /// [`Store::MAX_COLLECTIONS`] already exist.
    pub fn create_collection(&mut self, name: &str, note: Option<&str>, now: i64) -> Result<i64> {
        check(name, note)?;
        let tx = crate::begin_write(&mut self.conn)?;
        if count(&tx, "SELECT count(*) FROM collections", None)? >= Self::MAX_COLLECTIONS {
            return Err(Error::Full("collections"));
        }
        tx.execute(
            "INSERT INTO collections (name, note, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
            params![name, note, now],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    /// Renames a collection and sets its note; `false` if it doesn't exist.
    pub fn update_collection(
        &mut self,
        id: i64,
        name: &str,
        note: Option<&str>,
        now: i64,
    ) -> Result<bool> {
        check(name, note)?;
        let tx = crate::begin_write(&mut self.conn)?;
        let old: Option<(String, Option<String>)> = tx
            .prepare_cached("SELECT name, note FROM collections WHERE id = ?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((old_name, old_note)) = old else {
            return Ok(false);
        };
        tx.execute(
            "UPDATE collections SET name = ?2, note = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, name, note, now],
        )?;
        tx.commit()?;
        // The old text stays in WAL frames until a scrub (§2.17).
        if old_name != name || (old_note.is_some() && old_note.as_deref() != note) {
            self.after_user_delete();
        }
        Ok(true)
    }

    /// Deletes a collection and its entries (not the torrents).
    pub fn delete_collection(&mut self, id: i64) -> Result<bool> {
        let deleted = self
            .conn
            .execute("DELETE FROM collections WHERE id = ?1", [id])?;
        if deleted > 0 {
            self.after_user_delete();
        }
        Ok(deleted > 0)
    }

    pub fn collection(&self, id: i64) -> Result<Option<Collection>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM collections c WHERE c.id = ?1"
            ))?
            .query_row([id], row)
            .optional()?)
    }

    /// Every collection, most recently changed first.
    pub fn collections(&self) -> Result<Vec<Collection>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM collections c ORDER BY c.updated_at DESC, c.id DESC"
        ))?;
        let rows = stmt.query_map([], row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every collection, most recently changed first, with `items`
    /// counting only the entries that may be shown: never a torrent the
    /// store doesn't serve, a filter-hidden one unless `hidden_ok`, or one
    /// classified as `hidden_type` (Adult's code while it's hidden). One
    /// query, whatever the collections hold.
    pub fn collections_shown(
        &self,
        hidden_ok: bool,
        hidden_type: Option<u8>,
    ) -> Result<Vec<Collection>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {} FROM collections c ORDER BY c.updated_at DESC, c.id DESC",
            shown_columns()
        ))?;
        let rows = stmt.query_map(
            named_params! { ":hidden": hidden_mask(hidden_ok), ":type": hidden_type },
            row,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One collection as [`Store::collections_shown`] counts it.
    pub fn collection_shown(
        &self,
        id: i64,
        hidden_ok: bool,
        hidden_type: Option<u8>,
    ) -> Result<Option<Collection>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT {} FROM collections c WHERE c.id = :id",
                shown_columns()
            ))?
            .query_row(
                named_params! {
                    ":id": id,
                    ":hidden": hidden_mask(hidden_ok),
                    ":type": hidden_type,
                },
                row,
            )
            .optional()?)
    }

    /// Up to `limit` of a collection's shown entries (as
    /// [`Store::collections_shown`] decides) in order, after the first
    /// `skip` of them. Paging by place among the shown entries, not by
    /// stored position, keeps a page from telling how many were left out;
    /// [`Store::MAX_COLLECTION_ENTRIES`] bounds what `skip` passes over.
    pub fn collection_shown_items(
        &self,
        id: i64,
        skip: usize,
        limit: usize,
        hidden_ok: bool,
        hidden_type: Option<u8>,
    ) -> Result<Vec<CollectionItem>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT i.torrent_id, i.position, i.added_at
             FROM collection_items i JOIN torrents t ON t.id = i.torrent_id
             WHERE i.collection_id = :id AND {SHOWN}
             ORDER BY i.position LIMIT :limit OFFSET :skip"
        ))?;
        let rows = stmt.query_map(
            named_params! {
                ":id": id,
                ":hidden": hidden_mask(hidden_ok),
                ":type": hidden_type,
                ":limit": sql_limit(limit),
                ":skip": sql_limit(skip),
            },
            item,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The ids of the collections a torrent is in, in id order (the
    /// drawer's "In collections").
    pub fn collections_of(&self, torrent_id: i64) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT collection_id FROM collection_items WHERE torrent_id = ?1
             ORDER BY collection_id",
        )?;
        let rows = stmt.query_map([torrent_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A collection's entries in order: up to `limit` after position
    /// `after` (the previous page's last), or from the start.
    pub fn collection_items(
        &self,
        id: i64,
        after: Option<i64>,
        limit: usize,
    ) -> Result<Vec<CollectionItem>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT torrent_id, position, added_at FROM collection_items
             WHERE collection_id = ?1 AND position > ?2 ORDER BY position LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![id, after.unwrap_or(i64::MIN), sql_limit(limit)],
            item,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Appends torrents to a collection in the order given; ones already
    /// in it stay where they are. All or nothing: an unknown collection or
    /// torrent is [`Error::NotFound`], and passing
    /// [`Store::MAX_COLLECTION_ENTRIES`] (`"collection entries"`) or
    /// [`Store::MAX_ALL_COLLECTION_ENTRIES`] (`"entries in all
    /// collections"`) is [`Error::Full`]; either adds none. Returns how
    /// many were added.
    pub fn add_to_collection(&mut self, id: i64, torrent_ids: &[i64], now: i64) -> Result<usize> {
        let tx = crate::begin_write(&mut self.conn)?;
        exists(&tx, id)?;
        let mut next: i64 = tx
            .prepare_cached(
                "SELECT coalesce(max(position), 0) + 1 FROM collection_items
                 WHERE collection_id = ?1",
            )?
            .query_row([id], |r| r.get(0))?;
        let mut added = 0;
        {
            let mut known =
                tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM torrents WHERE id = ?1)")?;
            let mut insert = tx.prepare_cached(
                "INSERT INTO collection_items (collection_id, torrent_id, position, added_at)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
            )?;
            for &t in torrent_ids {
                if !known.query_row([t], |r| r.get::<_, bool>(0))? {
                    return Err(Error::NotFound("torrent"));
                }
                if insert.execute(params![id, t, next, now])? > 0 {
                    next += 1;
                    added += 1;
                }
            }
        }
        if added > 0 {
            let here = "SELECT count(*) FROM collection_items WHERE collection_id = ?1";
            if count(&tx, here, Some(id))? > Self::MAX_COLLECTION_ENTRIES {
                return Err(Error::Full("collection entries"));
            }
            let all = "SELECT count(*) FROM collection_items";
            if count(&tx, all, None)? > Self::MAX_ALL_COLLECTION_ENTRIES {
                return Err(Error::Full("entries in all collections"));
            }
            touch(&tx, id, now)?;
        }
        tx.commit()?;
        Ok(added)
    }

    /// Removes torrents from a collection; returns how many were in it.
    pub fn remove_from_collection(
        &mut self,
        id: i64,
        torrent_ids: &[i64],
        now: i64,
    ) -> Result<usize> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut removed = 0;
        {
            let mut stmt = tx.prepare_cached(
                "DELETE FROM collection_items WHERE collection_id = ?1 AND torrent_id = ?2",
            )?;
            for &t in torrent_ids {
                removed += stmt.execute(params![id, t])?;
            }
        }
        if removed > 0 {
            touch(&tx, id, now)?;
        }
        tx.commit()?;
        if removed > 0 {
            self.after_user_delete();
        }
        Ok(removed)
    }

    /// Puts a collection's entries in the order given, which must name
    /// each of its torrents exactly once ([`Error::Invalid`] otherwise, so
    /// a reorder from a stale page can't drop or duplicate entries).
    pub fn reorder_collection(&mut self, id: i64, torrent_ids: &[i64], now: i64) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        exists(&tx, id)?;
        let mut current: Vec<i64> = {
            let mut stmt = tx.prepare_cached(
                "SELECT torrent_id FROM collection_items WHERE collection_id = ?1",
            )?;
            stmt.query_map([id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        current.sort_unstable();
        let mut given = torrent_ids.to_vec();
        given.sort_unstable();
        if current != given {
            return Err(Error::Invalid("a reorder must list every entry once"));
        }
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE collection_items SET position = ?3
                 WHERE collection_id = ?1 AND torrent_id = ?2",
            )?;
            for (i, &t) in torrent_ids.iter().enumerate() {
                stmt.execute(params![id, t, i as i64 + 1])?;
            }
        }
        touch(&tx, id, now)?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::user_data::{delete_torrent, test_store};

    fn order(s: &Store, id: i64) -> Vec<i64> {
        s.collection_items(id, None, 100)
            .unwrap()
            .iter()
            .map(|i| i.torrent_id)
            .collect()
    }

    #[test]
    fn lifecycle() {
        let mut s = test_store(10);
        let id = s.create_collection("Road trip", None, 10).unwrap();
        assert_eq!(s.add_to_collection(id, &[5, 2, 5, 9], 20).unwrap(), 3);
        assert_eq!(order(&s, id), [5, 2, 9]);
        // Already there: stays put; new ones go last.
        assert_eq!(s.add_to_collection(id, &[2, 1], 30).unwrap(), 1);
        assert_eq!(order(&s, id), [5, 2, 9, 1]);
        let c = s.collection(id).unwrap().unwrap();
        assert_eq!((c.items, c.created_at, c.updated_at), (4, 10, 30));

        let page = s.collection_items(id, None, 2).unwrap();
        let rest = s.collection_items(id, Some(page[1].position), 10).unwrap();
        assert_eq!(
            rest.iter().map(|i| i.torrent_id).collect::<Vec<_>>(),
            [9, 1]
        );

        s.reorder_collection(id, &[1, 9, 5, 2], 40).unwrap();
        assert_eq!(order(&s, id), [1, 9, 5, 2]);
        assert_eq!(s.add_to_collection(id, &[3], 50).unwrap(), 1);
        assert_eq!(order(&s, id), [1, 9, 5, 2, 3]);

        assert_eq!(s.remove_from_collection(id, &[9, 7], 60).unwrap(), 1);
        assert_eq!(order(&s, id), [1, 5, 2, 3]);
        assert_eq!(s.collections_of(5).unwrap(), [id]);

        assert!(s.update_collection(id, "Trip", Some("summer"), 70).unwrap());
        let c = s.collection(id).unwrap().unwrap();
        assert_eq!(
            (c.name.as_str(), c.note.as_deref()),
            ("Trip", Some("summer"))
        );
        assert!(!s.update_collection(999, "x", None, 0).unwrap());
    }

    #[test]
    fn refusals_change_nothing() {
        let mut s = test_store(5);
        let id = s.create_collection("A", None, 0).unwrap();
        s.add_to_collection(id, &[1, 2], 0).unwrap();
        assert!(matches!(
            s.add_to_collection(id, &[3, 99], 1),
            Err(Error::NotFound("torrent"))
        ));
        assert!(matches!(
            s.add_to_collection(999, &[1], 1),
            Err(Error::NotFound("collection"))
        ));
        assert_eq!(order(&s, id), [1, 2], "all or nothing");
        for bad in [&[2][..], &[2, 1, 1], &[2, 1, 3], &[]] {
            assert!(matches!(
                s.reorder_collection(id, bad, 1),
                Err(Error::Invalid(_))
            ));
        }
        assert_eq!(order(&s, id), [1, 2]);
        assert!(s.create_collection("", None, 0).is_err());
        assert!(s.create_collection("B", Some(""), 0).is_err());
        assert_eq!(s.collections().unwrap().len(), 1);
    }

    #[test]
    fn deletes_cascade_and_ids_are_never_reused() {
        let mut s = test_store(5);
        let a = s.create_collection("A", None, 0).unwrap();
        let b = s.create_collection("B", None, 1).unwrap();
        s.add_to_collection(a, &[1, 2], 0).unwrap();
        s.add_to_collection(b, &[2], 0).unwrap();
        assert_eq!(
            s.collections()
                .unwrap()
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            [b, a]
        );

        delete_torrent(&s, 2);
        assert_eq!(order(&s, a), [1]);
        assert_eq!(s.collection(b).unwrap().unwrap().items, 0);

        assert!(s.delete_collection(a).unwrap());
        assert!(!s.delete_collection(a).unwrap());
        assert!(s.collections_of(1).unwrap().is_empty());
        let entries: i64 = s
            .conn
            .query_row("SELECT count(*) FROM collection_items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(entries, 0);
        s.delete_collection(b).unwrap();
        assert!(s.create_collection("C", None, 2).unwrap() > b);
    }

    /// Adds `n` torrents (ids after the highest) in one statement.
    fn more_torrents(s: &Store, n: i64) {
        s.conn
            .execute(
                "WITH RECURSIVE k(i) AS (
                     SELECT coalesce(max(id), 0) + 1 FROM torrents
                     UNION ALL SELECT i + 1 FROM k
                     WHERE i < (SELECT coalesce(max(id), 0) FROM torrents) + ?1)
                 INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                 SELECT i, randomblob(20), 'x', 0, 0, 0, 0, 0, 0, 0, 0, 0 FROM k",
                [n],
            )
            .unwrap();
    }

    /// Fills collection `id` with torrents `1..=n` directly.
    fn fill(s: &Store, id: i64, n: i64) {
        s.conn
            .execute(
                "INSERT INTO collection_items (collection_id, torrent_id, position, added_at)
                 SELECT ?1, id, id, 0 FROM torrents WHERE id <= ?2",
                [id, n],
            )
            .unwrap();
    }

    fn entries(s: &Store, id: Option<i64>) -> u64 {
        let sql = match id {
            Some(_) => "SELECT count(*) FROM collection_items WHERE collection_id = ?1",
            None => "SELECT count(*) FROM collection_items WHERE ?1 IS NULL",
        };
        s.conn
            .query_row(sql, [id], |r| crate::get_u64(r, 0))
            .unwrap()
    }

    #[test]
    fn collections_stop_at_the_cap() {
        let mut s = test_store(0);
        s.conn
            .execute(
                "WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM k WHERE i < ?1)
                 INSERT INTO collections (name, created_at, updated_at) SELECT 'c', 0, 0 FROM k",
                [Store::MAX_COLLECTIONS as i64 - 1],
            )
            .unwrap();
        s.create_collection("last", None, 1).unwrap();
        assert!(matches!(
            s.create_collection("one more", None, 2),
            Err(Error::Full("collections"))
        ));
        assert_eq!(
            s.collections().unwrap().len() as u64,
            Store::MAX_COLLECTIONS
        );
        let first = s.collections().unwrap().last().unwrap().id;
        assert!(s.delete_collection(first).unwrap());
        s.create_collection("room again", None, 3).unwrap();
    }

    #[test]
    fn a_collection_stops_at_its_cap_and_a_crossing_add_adds_nothing() {
        let cap = Store::MAX_COLLECTION_ENTRIES as i64;
        let mut s = test_store(0);
        more_torrents(&s, cap + 5);
        let id = s.create_collection("big", None, 0).unwrap();
        fill(&s, id, cap - 1);
        // Two new would make cap + 1: refused whole.
        assert!(matches!(
            s.add_to_collection(id, &[cap, cap + 1], 5),
            Err(Error::Full("collection entries"))
        ));
        assert_eq!(entries(&s, Some(id)), Store::MAX_COLLECTION_ENTRIES - 1);
        assert_eq!(s.collection(id).unwrap().unwrap().updated_at, 0);
        // One already there and one new: exactly the cap.
        assert_eq!(s.add_to_collection(id, &[1, cap], 6).unwrap(), 1);
        assert_eq!(entries(&s, Some(id)), Store::MAX_COLLECTION_ENTRIES);
        // Full: only ones already in it go through, adding none.
        assert_eq!(s.add_to_collection(id, &[2, 3], 7).unwrap(), 0);
        assert!(matches!(
            s.add_to_collection(id, &[cap + 1], 8),
            Err(Error::Full("collection entries"))
        ));
        assert_eq!(entries(&s, Some(id)), Store::MAX_COLLECTION_ENTRIES);
        // Removing one makes room for one.
        assert_eq!(s.remove_from_collection(id, &[1], 9).unwrap(), 1);
        assert_eq!(s.add_to_collection(id, &[cap + 1], 10).unwrap(), 1);
    }

    #[test]
    fn all_collections_together_stop_at_their_cap() {
        let per = Store::MAX_COLLECTION_ENTRIES as i64;
        let all = Store::MAX_ALL_COLLECTION_ENTRIES as i64;
        let mut s = test_store(0);
        more_torrents(&s, per);
        // Full collections up to one short of the total.
        let mut left = all - 1;
        while left > 0 {
            let id = s.create_collection("c", None, 0).unwrap();
            fill(&s, id, left.min(per));
            left -= left.min(per);
        }
        assert_eq!(entries(&s, None), Store::MAX_ALL_COLLECTION_ENTRIES - 1);
        let id = s.create_collection("new", None, 0).unwrap();
        assert!(matches!(
            s.add_to_collection(id, &[1, 2], 1),
            Err(Error::Full("entries in all collections"))
        ));
        assert_eq!(entries(&s, Some(id)), 0, "all or nothing");
        assert_eq!(s.add_to_collection(id, &[1], 2).unwrap(), 1);
        assert_eq!(entries(&s, None), Store::MAX_ALL_COLLECTION_ENTRIES);
        assert!(matches!(
            s.add_to_collection(id, &[2], 3),
            Err(Error::Full("entries in all collections"))
        ));
        assert_eq!(entries(&s, None), Store::MAX_ALL_COLLECTION_ENTRIES);
    }

    /// While the core gate is set, a collection lists and counts only
    /// the entries the core has judged again.
    #[test]
    fn a_collection_leaves_out_what_the_core_gate_holds_back() {
        let mut s = test_store(4);
        let c = s.create_collection("c", None, 1).unwrap();
        s.add_to_collection(c, &[1, 2, 3], 2).unwrap();
        let shown = |s: &Store| {
            s.collection_shown_items(c, 0, 10, false, None)
                .unwrap()
                .iter()
                .map(|i| i.torrent_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(&s), [1, 2, 3]);
        s.set_core_switch("CS-3a", false).unwrap();
        s.set_core_switch("CS-3a", true).unwrap();
        assert!(shown(&s).is_empty());
        assert_eq!(s.collections_shown(false, None).unwrap()[0].items, 0);
        // The claims are judged: the re-judge alone moves it.
        s.set_core_gate_claims(crate::GATE_DONE, i64::MAX).unwrap();
        let pass = s.core_rejudge_due(1).unwrap().unwrap();
        let second = crate::CorePass {
            phase: 2,
            after: 2,
            ..pass
        };
        s.set_core_rejudge(1, &second).unwrap();
        assert_eq!(shown(&s), [1, 2]);
        assert_eq!(s.collections_shown(false, None).unwrap()[0].items, 2);
        s.finish_core_rejudge(1).unwrap();
        assert_eq!(shown(&s), [1, 2, 3]);
    }

    /// The SQL rule against the per-row one the API applies
    /// (`discover::withheld` on `Store::torrent` and `Store::enrichment`),
    /// over every mix of the bits it reads.
    #[test]
    fn shown_entries_match_the_per_row_rule() {
        let adult = lodestar_classify::ContentType::Adult.code();
        let mut s = test_store(0);
        // id - 1's bits: hidden, unserved, Adult type, parsed row, other
        // flags (private, demoted).
        more_torrents(&s, 64);
        for id in 1..=64i64 {
            let b = id - 1;
            let mut f = 0;
            if b & 1 != 0 {
                f |= flags::HIDDEN;
            }
            if b & 2 != 0 {
                f |= flags::UNSERVED;
            }
            if b & 16 != 0 {
                f |= flags::PRIVATE | flags::DEMOTED;
            }
            let ty: Option<u8> = match (b & 4 != 0, b & 32 != 0) {
                (true, _) => Some(adult),
                (false, true) => None,
                (false, false) => Some(0),
            };
            s.conn
                .execute(
                    "UPDATE torrents SET flags = ?2, content_type = ?3 WHERE id = ?1",
                    rusqlite::params![id, f, ty],
                )
                .unwrap();
            if b & 8 != 0 {
                s.conn
                    .execute(
                        "INSERT INTO torrent_parsed (torrent_id, parser_ver, data) VALUES (?1, 1, x'')",
                        [id],
                    )
                    .unwrap();
            }
        }
        let id = s.create_collection("all", None, 0).unwrap();
        // Out of id order, so paging follows positions.
        let order: Vec<i64> = (1..=64).rev().collect();
        s.add_to_collection(id, &order, 0).unwrap();
        for hidden_ok in [false, true] {
            for adult_shown in [false, true] {
                let ty = (!adult_shown).then_some(adult);
                let want: Vec<i64> = order
                    .iter()
                    .copied()
                    .filter(|&t| {
                        let Some(row) = s.torrent(t).unwrap() else {
                            return false;
                        };
                        let e = s.enrichment(t).unwrap();
                        let is_adult = e.is_some_and(|e| e.content_type == adult);
                        !((!adult_shown && is_adult)
                            || (!hidden_ok && row.flags & flags::HIDDEN != 0))
                    })
                    .collect();
                assert!(!want.is_empty() && want.len() < order.len());
                let c = s.collection_shown(id, hidden_ok, ty).unwrap().unwrap();
                assert_eq!(c.items, want.len() as u64, "{hidden_ok} {adult_shown}");
                let listed = s.collections_shown(hidden_ok, ty).unwrap();
                assert_eq!(listed[0].items, want.len() as u64);
                let mut got = Vec::new();
                while let page = s
                    .collection_shown_items(id, got.len(), 5, hidden_ok, ty)
                    .unwrap()
                    && !page.is_empty()
                {
                    got.extend(page.iter().map(|i| i.torrent_id));
                }
                assert_eq!(got, want, "{hidden_ok} {adult_shown}");
            }
        }
        assert!(s.collection_shown(id + 1, false, None).unwrap().is_none());
    }

    /// The timings in `docs/decisions/2026-12-17-X-crfix-api-keys.md`:
    /// `cargo test --release -p lodestar-store --lib collections_timings --
    /// --ignored --nocapture`. 200,000 torrents, a tenth filter-hidden, a
    /// seventh classified Adult (half of them with a parsed row). The old
    /// count read each entry's row and enrichment; the new one is
    /// [`Store::collection_shown`]. Prints; asserts only that they agree.
    #[test]
    #[ignore = "a timing, not a check; run by hand in release"]
    fn collections_timings() {
        use std::time::Instant;
        let adult = lodestar_classify::ContentType::Adult.code();
        let n = 200_000i64;
        let setup = |s: &Store| {
            more_torrents(s, n);
            s.conn
                .execute_batch(&format!(
                    "UPDATE torrents SET flags = {} WHERE id % 10 = 0;
                     UPDATE torrents SET content_type = {adult} WHERE id % 7 = 0;
                     INSERT INTO torrent_parsed (torrent_id, parser_ver, data)
                         SELECT id, 1, x'' FROM torrents WHERE id % 2 = 0;",
                    flags::HIDDEN
                ))
                .unwrap();
        };
        let ty = Some(adult);
        let mut s = test_store(0);
        setup(&s);
        for size in [1_000i64, 10_000] {
            let id = s.create_collection("big", None, 0).unwrap();
            let ids: Vec<i64> = (1..=size).map(|i| (i * 3) % n + 1).collect();
            s.add_to_collection(id, &ids, 0).unwrap();
            let t = Instant::now();
            let mut old = 0u64;
            let mut after = None;
            loop {
                let page = s.collection_items(id, after, 200).unwrap();
                for it in &page {
                    let row = s.torrent(it.torrent_id).unwrap();
                    let e = s.enrichment(it.torrent_id).unwrap();
                    if row.is_some_and(|r| r.flags & flags::HIDDEN == 0)
                        && !e.is_some_and(|e| e.content_type == adult)
                    {
                        old += 1;
                    }
                }
                if page.len() < 200 {
                    break;
                }
                after = page.last().map(|i| i.position);
            }
            let walk = t.elapsed();
            let t = Instant::now();
            let shown = s.collection_shown(id, false, ty).unwrap().unwrap().items;
            let count = t.elapsed();
            let t = Instant::now();
            let skip = usize::try_from(shown).unwrap() - 50;
            let last = s.collection_shown_items(id, skip, 50, false, ty).unwrap();
            let page = t.elapsed();
            assert_eq!((old, last.len()), (shown, 50));
            println!(
                "{size} entries: per-entry walk {walk:?}; count {count:?} ({shown} shown); \
                 last page of 50 {page:?}"
            );
            assert!(s.delete_collection(id).unwrap());
        }
        // `GET /collections` at the caps' worst shape for it: 1,000
        // collections of 100 entries (100,000 in all).
        let mut s = test_store(0);
        setup(&s);
        for k in 0..1_000i64 {
            let id = s.create_collection("c", None, k).unwrap();
            let ids: Vec<i64> = (1..=100).map(|i| (i * 7 + k * 101) % n + 1).collect();
            s.add_to_collection(id, &ids, 0).unwrap();
        }
        let t = Instant::now();
        let all = s.collections_shown(false, ty).unwrap();
        println!("list of {} collections: {:?}", all.len(), t.elapsed());
    }
}
