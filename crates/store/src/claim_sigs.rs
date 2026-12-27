//! The payload signatures of the file lists that claims on stored torrents
//! give (`claim_sigs`), so a new key (CS-8a) finds the claims it matches
//! without reading them all (X-claims-index).
//!
//! Triggers on `torrent_claims` keep the table, whichever statement writes
//! or deletes a claim, through the SQL function `claim_sig`
//! ([`register`]). What was stored before the table came is filled in by
//! [`Fill`]. Until that's over, a lookup says so ([`torrents_with`]) and
//! answers nothing.

use lodestar_classify::payload::payload_sig;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, Result, Store, claims};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// The table's row for a claim that doesn't decode: every lookup finds it,
/// as whether a key matches it isn't known.
const UNREAD: i64 = 0;

/// The settings key of the torrent id up to which the claims stored before
/// the table are in it, or [`FILLED`]. Missing or unreadable, none is.
const PLACE_KEY: &str = "claims.sigs.place";
/// The settings key of the way of computing signatures the table was
/// filled with. Another one empties it and fills it again.
const WAY_KEY: &str = "claims.sigs.way";
/// This build's: raised when a file list's signature changes.
const WAY: i64 = 1;
const FILLED: i64 = i64::MAX;

/// `claim_sig(data)`: the signature of the file list in a stored claim,
/// `NULL` without one, [`UNREAD`] when it doesn't decode.
pub(crate) fn register(conn: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    conn.create_scalar_function("claim_sig", 1, flags, |ctx: &Context<'_>| {
        Ok(match ctx.get_raw(0) {
            ValueRef::Blob(data) => of_blob(data),
            _ => Some(UNREAD),
        })
    })
}

fn of_blob(data: &[u8]) -> Option<i64> {
    // A file list that makes this panic (a bug) counts as one that doesn't
    // decode: whoever looks for a key judges those claims.
    catch_unwind(|| match claims::decode(data) {
        Ok(c) => payload_sig(&c.file_infos()).map(|sig| sig as i64),
        Err(_) => Some(UNREAD),
    })
    .unwrap_or(Some(UNREAD))
}

fn setting(c: &Connection, key: &str) -> rusqlite::Result<i64> {
    Ok(
        c.prepare_cached("SELECT CAST(value AS INTEGER) FROM settings WHERE key = ?1")?
            .query_row([key], |r| r.get::<_, Option<i64>>(0))
            .optional()?
            .flatten()
            .unwrap_or(0),
    )
}

fn put(c: &Connection, key: &str, value: i64) -> rusqlite::Result<()> {
    c.prepare_cached(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )?
    .execute(params![key, value])?;
    Ok(())
}

fn filled(c: &Connection) -> rusqlite::Result<bool> {
    Ok(setting(c, WAY_KEY)? == WAY && setting(c, PLACE_KEY)? == FILLED)
}

/// The torrents with a claim whose file list has one of `keys`, or one that
/// doesn't decode, in id order: at most `limit`. `None` until every claim
/// is in the table, when what matches isn't known.
pub(crate) fn torrents_with(
    c: &Connection,
    keys: &[u64],
    limit: usize,
) -> Result<Option<Vec<i64>>> {
    if !filled(c)? {
        return Ok(None);
    }
    let mut stmt = c.prepare_cached(
        "SELECT DISTINCT torrent_id FROM claim_sigs WHERE sig = ?1
         ORDER BY torrent_id LIMIT ?2",
    )?;
    let mut out: Vec<i64> = Vec::new();
    let keys = keys.iter().map(|k| *k as i64).filter(|k| *k != UNREAD);
    for key in keys.chain([UNREAD]) {
        let rows = stmt.query_map(params![key, limit as i64], |r| r.get(0))?;
        for id in rows {
            out.push(id?);
        }
    }
    out.sort_unstable();
    out.dedup();
    out.truncate(limit);
    Ok(Some(out))
}

/// Puts the signatures of the claims stored before the table in it, a step
/// at a time ([`Fill::step`]).
///
/// The table is in the order of signatures, which is no order of the
/// claims: written as they're read, each would change another page of it.
/// So a batch of them is read first, sorted, and then written, neighbours
/// together. The place in the store moves once a whole batch is written.
/// A restart reads that batch again, and what's there already stays.
///
/// A claim changed or deleted between the two isn't written: each is looked
/// at again as it's written, so the table never has a row no claim gives.
#[derive(Debug, Default)]
pub struct Fill {
    /// The claims read, not all written yet: signature, torrent, source.
    batch: Vec<[i64; 3]>,
    /// How many of them are written.
    written: usize,
    /// The last claim read. `None`: from the store's place.
    after: Option<(i64, i64)>,
    /// The torrent the table has every claim up to.
    place: i64,
    /// The batch is whole, and is written now. Then every claim up to this
    /// torrent is in the table.
    through: Option<i64>,
    /// Fewer claims a batch than [`BATCH`], in tests.
    pub batch_size: Option<usize>,
}

/// The signatures a batch holds: 6 MB.
const BATCH: usize = 1 << 18;

/// The write-ahead log pages after which a step of the fill writes them to
/// the database: each step its own. Left to gather, they'd all fall to one
/// step, which on a slow disk takes long, and the writer waits. Other
/// writes keep their own number.
const FILL_CHECKPOINT: i64 = 1;

impl Fill {
    /// Reads or writes up to `limit` claims, and takes no more of them
    /// after `time`. `true` once every claim is in the table. After an
    /// error or a panic (a bug), the next step goes on from the store's place.
    pub fn step(&mut self, store: &mut Store, limit: usize, time: Duration) -> Result<bool> {
        let step = AssertUnwindSafe(|| self.try_step(store, limit.max(1), time));
        let done = catch_unwind(step).unwrap_or(Err(Error::Panicked));
        if done.is_err() {
            *self = Fill {
                batch_size: self.batch_size,
                ..Fill::default()
            };
        }
        done
    }

    /// The next step writes. A claim takes longer to write than to read, as
    /// it may be alone on its page of the table.
    pub fn writes(&self) -> bool {
        self.through.is_some()
    }

    fn try_step(&mut self, store: &mut Store, limit: usize, time: Duration) -> Result<bool> {
        let started = Instant::now();
        let late = || started.elapsed() >= time;
        if let Some(through) = self.through {
            return self.write(store, limit, through, late);
        }
        let after = match self.after {
            Some(after) => after,
            None => {
                if filled(&store.conn)? {
                    return Ok(true);
                }
                let tx = crate::begin_write(&mut store.conn)?;
                if setting(&tx, WAY_KEY)? != WAY {
                    tx.execute("DELETE FROM claim_sigs", [])?;
                    put(&tx, PLACE_KEY, 0)?;
                    put(&tx, WAY_KEY, WAY)?;
                }
                let place = setting(&tx, PLACE_KEY)?;
                tx.commit()?;
                self.place = place;
                (place, i64::MAX)
            }
        };
        let mut stmt = store.conn.prepare_cached(
            "SELECT torrent_id, source_id, data FROM torrent_claims
             WHERE (torrent_id, source_id) > (?1, ?2)
             ORDER BY torrent_id, source_id LIMIT ?3",
        )?;
        let mut rows = stmt.query(params![after.0, after.1, limit as i64])?;
        let (mut last, mut read, mut end) = (after, 0, false);
        while read < limit && (read == 0 || !late()) {
            let Some(r) = rows.next()? else {
                end = true;
                break;
            };
            last = (r.get(0)?, r.get(1)?);
            read += 1;
            if let Some(sig) = of_blob(r.get_ref(2)?.as_blob().unwrap_or_default()) {
                self.batch.push([sig, last.0, last.1]);
            }
        }
        self.after = Some(last);
        if end {
            self.through = Some(FILLED);
        } else if self.batch.len() >= self.batch_size.unwrap_or(BATCH) && last.0 - 1 > self.place {
            // The last torrent may have more claims.
            self.through = Some(last.0 - 1);
        }
        if self.through.is_some() {
            self.batch.sort_unstable();
        }
        Ok(false)
    }

    fn write(
        &mut self,
        store: &mut Store,
        limit: usize,
        through: i64,
        late: impl Fn() -> bool,
    ) -> Result<bool> {
        let mut to = self.written;
        let few = |c: &Connection, pages: i64| c.pragma_update(None, "wal_autocheckpoint", pages);
        let own = store
            .conn
            .pragma_query_value(None, "wal_autocheckpoint", |r| r.get(0))?;
        few(&store.conn, FILL_CHECKPOINT)?;
        // Put back whatever happens, a panic included.
        let wrote = catch_unwind(AssertUnwindSafe(|| -> Result<()> {
            let tx = crate::begin_write(&mut store.conn)?;
            {
                let mut add = tx.prepare_cached(
                    "INSERT OR IGNORE INTO claim_sigs (sig, torrent_id, source_id)
                     SELECT ?1, torrent_id, source_id FROM torrent_claims
                     WHERE torrent_id = ?2 AND source_id = ?3 AND claim_sig(data) = ?1",
                )?;
                for row in self.batch[self.written..].iter().take(limit) {
                    add.execute(*row)?;
                    to += 1;
                    if late() {
                        break;
                    }
                }
            }
            if to == self.batch.len() {
                put(&tx, PLACE_KEY, through)?;
            }
            Ok(tx.commit()?)
        }));
        few(&store.conn, own)?;
        wrote.unwrap_or(Err(Error::Panicked))?;
        self.written = to;
        if to < self.batch.len() {
            return Ok(false);
        }
        self.batch.clear();
        self.written = 0;
        self.through = None;
        self.place = through;
        Ok(through == FILLED)
    }
}

impl Store {
    /// The torrents with a claim whose file list has one of `keys`, or one
    /// that doesn't decode, at most `limit`; `None` while the table isn't
    /// filled ([`Fill`]).
    pub fn torrents_claimed_with(&self, keys: &[u64], limit: usize) -> Result<Option<Vec<i64>>> {
        torrents_with(&self.conn, keys, limit)
    }

    /// Whether every claim's signature is in the table.
    pub fn claim_sigs_filled(&self) -> Result<bool> {
        Ok(filled(&self.conn)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claims::{ClaimedFile, Claims};
    use crate::{SourceId, StoreConfig};
    use proptest::prelude::*;

    fn claims(size: Option<u64>) -> Claims {
        Claims {
            name: Some("x".into()),
            files: size
                .map(|size| ClaimedFile {
                    path: "a/b.mkv".into(),
                    size: Some(size),
                })
                .into_iter()
                .collect(),
            ..Claims::default()
        }
    }

    fn key(size: u64) -> u64 {
        payload_sig(&claims(Some(size)).file_infos()).unwrap()
    }

    fn source(id: u8) -> SourceId {
        SourceId::new(id).unwrap()
    }

    const TORRENTS: i64 = 6;

    fn store() -> Store {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        for name in ["dht", "a", "b"] {
            s.register_source(name, "1", 1).unwrap();
        }
        for id in 1..=TORRENTS {
            add(&s, id);
        }
        s
    }

    fn add(s: &Store, id: i64) {
        s.conn
            .execute(
                "INSERT OR IGNORE INTO torrents (id, info_hash, name, size, piece_len,
                     piece_count, file_count, info_size, flags, discovered_at, metadata_at,
                     last_seen_at)
                 VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 0, 0, 0)",
                params![id, [id as u8; 20]],
            )
            .unwrap();
    }

    fn fill(s: &mut Store, limit: usize) {
        fill_on(s, &mut Fill::default(), limit);
    }

    fn fill_on(s: &mut Store, fill: &mut Fill, limit: usize) {
        for _ in 0..200 {
            if fill.step(s, limit, Duration::MAX).unwrap() {
                return;
            }
        }
        panic!("never filled");
    }

    /// Takes the table back to what a store from before it has.
    fn unfilled(s: &Store) {
        s.conn
            .execute_batch(
                "DELETE FROM claim_sigs;
                 DELETE FROM settings WHERE key LIKE 'claims.sigs.%';",
            )
            .unwrap();
    }

    /// The table, and what it should be: read from the claims themselves.
    fn rows(s: &Store) -> (Vec<[i64; 3]>, Vec<[i64; 3]>) {
        let read = |sql: &str| -> Vec<[i64; 3]> {
            let mut stmt = s.conn.prepare(sql).unwrap();
            let rows = stmt.query_map([], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]));
            rows.unwrap().collect::<rusqlite::Result<_>>().unwrap()
        };
        let mut want: Vec<[i64; 3]> = Vec::new();
        for id in 1..=TORRENTS {
            for c in s.claim_blobs_after((id - 1, source(63)), 100).unwrap() {
                if c.torrent_id == id
                    && let Some(sig) = of_blob(&c.data)
                {
                    want.push([sig, id, i64::from(c.source.get())]);
                }
            }
        }
        want.sort_unstable();
        (
            read("SELECT sig, torrent_id, source_id FROM claim_sigs ORDER BY 1, 2, 3"),
            want,
        )
    }

    #[derive(Debug, Clone)]
    enum Op {
        Put(i64, u8, Option<u64>),
        /// A claim that doesn't decode.
        Odd(i64, u8),
        DropClaims(i64),
        DropTorrent(i64),
        /// Every claim of a source, in one statement.
        Purge(u8),
        /// A step of the fill, or a restart, which loses its batch.
        Fill(usize, bool),
        Restart,
    }

    fn op() -> impl Strategy<Value = Op> {
        let id = || 1..=TORRENTS;
        prop_oneof![
            6 => (id(), 1..3u8, prop::option::weighted(0.8, 1..5u64))
                .prop_map(|(i, s, f)| Op::Put(i, s, f)),
            1 => (id(), 1..3u8).prop_map(|(i, s)| Op::Odd(i, s)),
            1 => id().prop_map(Op::DropClaims),
            1 => id().prop_map(Op::DropTorrent),
            1 => (1..3u8).prop_map(Op::Purge),
            4 => (1..4usize, any::<bool>()).prop_map(|(n, late)| Op::Fill(n, late)),
            1 => Just(Op::Restart),
        ]
    }

    fn apply(s: &mut Store, going: &mut Fill, op: &Op) {
        match *op {
            Op::Put(id, from, size) => {
                add(s, id);
                s.put_claims(id, source(from), &claims(size), false)
                    .unwrap();
            }
            Op::Odd(id, from) => {
                add(s, id);
                s.conn
                    .execute(
                        "INSERT INTO torrent_claims (torrent_id, source_id, flags, data)
                         VALUES (?1, ?2, 0, x'ffffffffffffffff')
                         ON CONFLICT DO UPDATE SET data = excluded.data",
                        params![id, from],
                    )
                    .unwrap();
            }
            Op::DropClaims(id) => {
                add(s, id);
                s.drop_unreadable_claims(id, None).unwrap();
            }
            Op::DropTorrent(id) => {
                s.delete_torrents(&[[id as u8; 20]]).unwrap();
            }
            Op::Purge(from) => {
                s.conn
                    .execute("DELETE FROM torrent_claims WHERE source_id = ?1", [from])
                    .unwrap();
            }
            Op::Fill(limit, late) => {
                let time = if late { Duration::ZERO } else { Duration::MAX };
                going.step(s, limit, time).unwrap();
            }
            Op::Restart => {
                *going = Fill {
                    batch_size: going.batch_size,
                    ..Fill::default()
                }
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Whatever writes and deletes claims, before the table, while it's
        /// filled and after: a lookup answers only once the table has every
        /// claim, and it never has one too many.
        #[test]
        fn the_table_follows_the_claims(
            before in prop::collection::vec(op(), 0..12),
            after in prop::collection::vec(op(), 0..40),
            size in 1..6usize,
        ) {
            let mut s = store();
            let mut going = Fill { batch_size: Some(size), ..Fill::default() };
            for op in before.iter().filter(|op| !matches!(op, Op::Fill(..))) {
                apply(&mut s, &mut going, op);
            }
            unfilled(&s);
            for op in &after {
                apply(&mut s, &mut going, op);
                let (got, want) = rows(&s);
                prop_assert!(got.iter().all(|r| want.contains(r)), "{:?} {:?}", got, want);
                if s.claim_sigs_filled().unwrap() {
                    prop_assert_eq!(got, want);
                } else {
                    prop_assert!(s.torrents_claimed_with(&[1], 9).unwrap().is_none());
                }
            }
            fill_on(&mut s, &mut going, 2);
            prop_assert!(s.claim_sigs_filled().unwrap());
            let (got, want) = rows(&s);
            prop_assert_eq!(got, want);
        }
    }

    /// A lookup gives the torrents with a claim that has one of the keys, or
    /// that doesn't decode, whatever its source says.
    #[test]
    fn a_lookup_finds_the_matches_and_what_wont_read() {
        let mut s = store();
        for op in [
            Op::Put(1, 1, Some(7)),
            Op::Put(1, 2, Some(7)),
            Op::Put(2, 1, Some(8)),
            Op::Put(3, 2, Some(7)),
            Op::Put(4, 1, None),
            Op::Odd(5, 2),
        ] {
            apply(&mut s, &mut Fill::default(), &op);
        }
        s.conn
            .execute_batch(
                "PRAGMA foreign_keys = OFF; PRAGMA ignore_check_constraints = ON;
                 UPDATE torrent_claims SET source_id = 200 WHERE torrent_id = 3;",
            )
            .unwrap();
        assert_eq!(
            s.torrents_claimed_with(&[key(7)], 9).unwrap(),
            None,
            "not filled"
        );
        fill(&mut s, 2);
        let found = |keys: &[u64], limit| s.torrents_claimed_with(keys, limit).unwrap().unwrap();
        assert_eq!(found(&[key(7)], 9), [1, 3, 5]);
        assert_eq!(found(&[key(7), key(8)], 9), [1, 2, 3, 5]);
        assert_eq!(found(&[key(9)], 9), [5]);
        assert_eq!(found(&[key(7)], 2), [1, 3], "at most the limit");
    }

    /// Another way of computing signatures: the table is filled again, and
    /// answers nothing meanwhile.
    #[test]
    fn another_way_fills_the_table_again() {
        let mut s = store();
        apply(&mut s, &mut Fill::default(), &Op::Put(1, 1, Some(7)));
        fill(&mut s, 9);
        s.conn
            .execute("UPDATE claim_sigs SET sig = 1 WHERE torrent_id = 1", [])
            .unwrap();
        put(&s.conn, WAY_KEY, WAY + 1).unwrap();
        assert!(!s.claim_sigs_filled().unwrap());
        assert_eq!(s.torrents_claimed_with(&[1], 9).unwrap(), None);
        fill(&mut s, 9);
        let (got, want) = rows(&s);
        assert_eq!(got, want);
    }

    /// Claims changed or deleted between the fill's read and its write,
    /// their source's or torrent's purge included, aren't written as they
    /// were.
    #[test]
    fn what_goes_while_its_batch_waits_leaves_no_row() {
        let mut s = store();
        for id in 1..=4 {
            apply(&mut s, &mut Fill::default(), &Op::Put(id, 1, Some(7)));
        }
        apply(&mut s, &mut Fill::default(), &Op::Put(4, 2, Some(7)));
        unfilled(&s);
        let mut going = Fill::default();
        assert!(!going.step(&mut s, 9, Duration::MAX).unwrap());
        assert!(going.writes());
        apply(&mut s, &mut Fill::default(), &Op::Put(1, 1, Some(8)));
        apply(&mut s, &mut Fill::default(), &Op::DropTorrent(2));
        apply(&mut s, &mut Fill::default(), &Op::Purge(2));
        assert!(going.step(&mut s, 9, Duration::MAX).unwrap());
        let (got, want) = rows(&s);
        assert_eq!((got.len(), &got), (3, &want));
    }

    /// A row that's there already stops no claim's write.
    #[test]
    fn a_row_there_already_stops_no_write() {
        let mut s = store();
        for (id, size) in [(1, 7), (2, 8)] {
            s.conn
                .execute(
                    "INSERT INTO claim_sigs (sig, torrent_id, source_id) VALUES (?1, ?2, 1)",
                    params![key(size) as i64, id],
                )
                .unwrap();
        }
        // Written, and changed to it.
        apply(&mut s, &mut Fill::default(), &Op::Put(1, 1, Some(7)));
        apply(&mut s, &mut Fill::default(), &Op::Put(2, 1, Some(9)));
        apply(&mut s, &mut Fill::default(), &Op::Put(2, 1, Some(8)));
        let (got, want) = rows(&s);
        assert_eq!(got, want);
    }

    /// A claim moved to another source or torrent takes its row along.
    #[test]
    fn a_moved_claim_keeps_its_signature() {
        let mut s = store();
        apply(&mut s, &mut Fill::default(), &Op::Put(1, 1, Some(7)));
        for to in ["source_id = 2", "torrent_id = 2"] {
            let sql = format!("UPDATE torrent_claims SET {to}");
            assert_eq!(s.conn.execute(&sql, []).unwrap(), 1);
            let (got, want) = rows(&s);
            assert_eq!((got.len(), &got), (1, &want), "{to}");
        }
    }

    /// Out of time from the start, a step still takes one claim.
    #[test]
    fn a_step_out_of_time_still_gets_on() {
        let mut s = store();
        for id in 1..=3 {
            apply(&mut s, &mut Fill::default(), &Op::Put(id, 1, Some(7)));
        }
        unfilled(&s);
        let mut going = Fill::default();
        let done = (0..20).any(|_| going.step(&mut s, 9, Duration::ZERO).unwrap());
        assert!(done, "never filled");
        let (got, want) = rows(&s);
        assert_eq!(got, want);
    }

    /// The store's place is a torrent whose claims are all in the table,
    /// and a restart goes on from it.
    #[test]
    fn a_batch_ends_with_a_whole_torrent() {
        let mut s = store();
        for id in 1..=4 {
            for from in [1, 2] {
                apply(&mut s, &mut Fill::default(), &Op::Put(id, from, Some(7)));
            }
        }
        unfilled(&s);
        let begin = || Fill {
            batch_size: Some(3),
            ..Fill::default()
        };
        // Three claims read, all written: the second torrent has one more.
        let mut going = begin();
        for (limit, place) in [(3, 0), (2, 0), (2, 1)] {
            assert!(!going.step(&mut s, limit, Duration::MAX).unwrap());
            assert_eq!(setting(&s.conn, PLACE_KEY).unwrap(), place);
        }
        assert_eq!(rows(&s).0.len(), 3);
        fill_on(&mut s, &mut begin(), 1);
        let (got, want) = rows(&s);
        assert_eq!(got, want);
    }
}
