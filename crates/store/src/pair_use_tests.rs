//! A pair record stays while the store uses it and goes with the last use
//! ([`crate::pair_use`]): on every path that removes something, in the
//! one sweep over a whole store, and in the snapshots.

use rusqlite::params;

use super::floor_tests::{T, count, hold_row, list, stored, unstored_tables, updated};
use crate::pair_use::{AFTER_TABLE, PairSweep, RESTORED_KEY, SWEPT_KEY, Unnamed};
use crate::unverified::PurgeCursor;
use crate::{FloorSource, SourceId, Store, StoreConfig, pairs};

const X: [u8; 20] = [0xa1; 20];
const Y: [u8; 20] = [0xa2; 20];

/// A store with the DHT's source, an import job and the pair of `X` and
/// `Y`, which nothing uses yet.
fn store() -> Store {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    s.register_source("dht", "1", 1).unwrap();
    unstored_tables(&s);
    s.conn
        .execute(
            "INSERT INTO import_cursors (job, seq, position, at) VALUES (1, 0, x'', 0)",
            [],
        )
        .unwrap();
    pairs::record(&s.conn, &[X, Y]).unwrap();
    s
}

fn rows(s: &Store) -> i64 {
    count(s, "SELECT count(*) FROM swarm_pair_keys")
}

/// The journal's entries that are `X`'s and `Y`'s lookup values.
fn keyed_entries(s: &Store) -> i64 {
    let ours: ([u8; 20], [u8; 20]) = (s.conn)
        .query_row(
            "SELECT pair_k(?1), pair_k(?2)",
            params![&X[..], &Y[..]],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let swept = (crate::pair_use::gone(&s.conn).unwrap().iter())
        .filter(|(k, _)| *k == ours.0 || *k == ours.1)
        .count();
    swept as i64
        + s.conn
            .query_row(
                "SELECT count(*) FROM snapshot_deletions WHERE hash IN (pair_k(?1), pair_k(?2))",
                params![&X[..], &Y[..]],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
}

fn gone(s: &Store, what: &str) {
    assert_eq!((rows(s), keyed_entries(s)), (0, 2), "{what}");
}

fn there(s: &Store, what: &str) {
    assert_eq!((rows(s), keyed_entries(s)), (2, 0), "{what}");
}

fn item(s: &Store, key: [u8; 20]) {
    s.conn
        .execute(
            "INSERT INTO unverified_items (id, network, key, source_id, sources, flags, claims,
                 first_at, last_at) VALUES ((SELECT next FROM id_seq), 0, ?1, 0, 1, 0, NULL, 0, 0)",
            [&key[..]],
        )
        .unwrap();
    s.conn
        .execute("UPDATE id_seq SET next = next + 1", [])
        .unwrap();
}

fn candidate(s: &Store, key: [u8; 20]) {
    s.conn
        .execute(
            "INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
             VALUES (?1, 1, CAST('y' AS BLOB), 6, 0, 0)",
            [&key[..]],
        )
        .unwrap();
}

fn purge_source(s: &mut Store) {
    let id = SourceId::new(0).unwrap();
    s.begin_source_purge(id, 5).unwrap();
    let mut at = Some(PurgeCursor::START);
    while let Some(from) = at {
        at = s.purge_source(id, from, 100).unwrap().next;
    }
}

/// `stored`, found by the DHT only.
fn found(s: &Store) -> i64 {
    let id = stored(s, X, Some(Y));
    s.conn
        .execute("UPDATE torrents SET sources = 1 WHERE id = ?1", [id])
        .unwrap();
    id
}

type Path = (&'static str, fn(&mut Store));

/// What removes the last thing stored under a pair removes the pair.
#[test]
fn a_pair_goes_with_what_was_stored_under_it() {
    let paths: [Path; 8] = [
        ("deleted by hash", |s| {
            found(s);
            s.delete_torrents(&[Y]).unwrap();
        }),
        ("a source's purge", |s| {
            found(s);
            purge_source(s);
        }),
        ("a source's purge, its items", |s| {
            item(s, Y);
            purge_source(s);
        }),
        ("a worker's purge", |s| {
            let id = found(s);
            s.conn
                .execute(
                    "INSERT INTO torrent_worker (torrent_id, worker) VALUES (?1, 7)",
                    [id],
                )
                .unwrap();
            assert_eq!(s.purge_worker_step(7, 10).unwrap().deleted, [id]);
        }),
        ("an item's age", |s| {
            item(s, X);
            assert_eq!(s.age_out_unverified(i64::MAX, 10).unwrap(), 1);
        }),
        ("an import job's candidates", |s| {
            candidate(s, Y);
            s.conn
                .execute("UPDATE import_jobs SET control = 3, phase = 5", [])
                .unwrap();
            assert_eq!(s.remove_import_job_records(1, 10).unwrap().candidates, 1);
        }),
        ("an import job's torrents", |s| {
            let id = stored(s, X, Some(Y));
            s.conn
                .execute("UPDATE import_jobs SET control = 3, phase = 5", [])
                .unwrap();
            s.conn
                .execute("INSERT INTO import_membership VALUES (?1, 1, 1)", [id])
                .unwrap();
            // Not one this node verified, which the removal keeps.
            s.conn
                .execute(
                    "INSERT INTO import_quality (torrent_id, completeness, verification,
                         privacy, repair) VALUES (?1, 1, 1, 0, 0)",
                    [id],
                )
                .unwrap();
            assert_eq!(s.remove_import_job_records(1, 10).unwrap().torrents, 1);
        }),
        ("the last of two", |s| {
            found(s);
            item(s, Y);
            s.delete_torrents(&[X]).unwrap();
            there(s, "an item is left");
            assert_eq!(s.age_out_unverified(i64::MAX, 10).unwrap(), 1);
        }),
    ];
    for (what, path) in paths {
        let mut s = store();
        there(&s, what);
        path(&mut s);
        gone(&s, what);
    }
}

type Use = (&'static str, fn(&mut Store, [u8; 20]));

/// Every way a store uses a hash.
const USES: [Use; 14] = [
    ("a tombstone", |s, h| hold_row(s, "tombstones", h)),
    ("quarantine", |s, h| hold_row(s, "quarantine", h)),
    ("the core's hashes", |s, h| {
        s.add_cs_hashes(&[h], 1, T).unwrap();
    }),
    ("a list", |s, h| {
        let id = list(s, false);
        updated(s, id, &[[1; 20], h]);
    }),
    ("a list that's off", |s, h| {
        let id = list(s, false);
        updated(s, id, &[h]);
        s.set_subscription_enabled(id, false).unwrap();
    }),
    ("a version held back", |s, h| {
        let id = list(s, false);
        updated(s, id, &[[1; 20]]);
        s.conn
            .execute(
                "INSERT INTO subscription_data (sub_id, pending, entries, data)
                 VALUES (?1, 1, 1, ?2)",
                params![id, &h[..]],
            )
            .unwrap();
    }),
    ("a floor-marked list", |s, h| {
        let id = list(s, true);
        updated(s, id, &[h]);
    }),
    ("a floor-marked list's pending removal", |s, h| {
        let id = list(s, true);
        updated(s, id, &[h, [1; 20]]);
        updated(s, id, &[[1; 20]]);
        assert_eq!(s.pending_floor_of(&FloorSource::List(id)).unwrap(), [h]);
    }),
    ("a drop by sizes covered by another hold", |s, h| {
        s.conn
            .execute(
                "INSERT INTO cs_sig_drops (hash, sig) VALUES (?1, 5)",
                [&h[..]],
            )
            .unwrap();
    }),
    ("a worker's report covered by another hold", |s, h| {
        s.conn
            .execute(
                "INSERT INTO cs_drop_reports (hash, rule, at) VALUES (?1, 'worker-floor:7', 1)",
                [&h[..]],
            )
            .unwrap();
    }),
    ("a torrent", |s, h| {
        stored(s, h, None);
    }),
    ("a torrent's v2 hash", |s, h| {
        stored(s, [0x99; 20], Some(h));
    }),
    ("an item", item_of),
    ("a candidate", candidate_of),
];

fn item_of(s: &mut Store, h: [u8; 20]) {
    item(s, h);
}

fn candidate_of(s: &mut Store, h: [u8; 20]) {
    candidate(s, h);
}

/// A pair either hash of which is still used stays, whichever hash it is,
/// after a removal and after the sweep.
#[test]
fn a_pair_in_use_stays() {
    for (what, used) in USES {
        for h in [X, Y] {
            let mut s = store();
            // Something else was stored under it, and goes.
            let id = stored(&s, X, Some(Y));
            s.conn
                .execute("DELETE FROM torrents WHERE id = ?1", [id])
                .unwrap();
            used(&mut s, h);
            assert_eq!(crate::pair_use::forget(&s.conn, &[X, Y]).unwrap(), 0);
            there(&s, what);
            assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(0));
            there(&s, what);
        }
    }
}

/// What goes from `s`, read as a snapshot whose live store journalled
/// `named`'s lookup values, and the walk that's left when `stop` says so.
fn following(
    s: &Store,
    named: &[&[u8; 20]],
    mut walk: Option<crate::pair_use::Walk>,
    stop: &dyn Fn() -> bool,
) -> (crate::pair_use::Going, Option<crate::pair_use::Walk>) {
    let lookups = crate::pair_key::lookups_of(&s.conn, None).unwrap();
    let entries = (named.iter())
        .map(|h| lookups.as_ref().unwrap().of(h))
        .collect();
    let follow = crate::pair_use::Follow {
        live: None,
        lookups: lookups.as_ref(),
        entries: &Default::default(),
        gone: &entries,
        unnamed: Unnamed::Looked,
        wait: false,
    };
    let going = follow.going(&s.conn, &mut walk, stop).unwrap();
    (going, walk)
}

/// A snapshot's walk stops when its time runs out, with nothing dropped,
/// and goes on from there; every way of using a hash is on it.
#[test]
fn a_snapshots_walk_goes_on_from_where_it_stopped() {
    for (what, used) in USES {
        let mut s = store();
        pairs::record(&s.conn, &[[3; 20], [4; 20]]).unwrap();
        // Not named by the journal, so it stays.
        pairs::record(&s.conn, &[[5; 20], [6; 20]]).unwrap();
        used(&mut s, X);
        let named = [&X, &Y, &[3; 20], &[4; 20]];
        // One page a pass, for each of the ten things it reads: the
        // last ends it.
        let mut walk = None;
        for pass in 0..9 {
            let asked = std::cell::Cell::new(false);
            let (going, on) = following(&s, &named, walk, &|| asked.replace(true));
            walk = on;
            assert!(going.is_empty(), "{what}, pass {pass}");
            assert_eq!((going.left, walk.is_some()), (true, true), "{what}, {pass}");
        }
        let (going, walk) = following(&s, &named, walk, &|| false);
        assert!(!going.is_empty() && !going.left && walk.is_none(), "{what}");
        going.drop_from(&s.conn).unwrap();
        assert_eq!(pairs::partners(&s.conn, &X).unwrap(), [Y], "{what}");
        assert_eq!(pairs::partners(&s.conn, &[5; 20]).unwrap(), [[6; 20]]);
        assert_eq!(rows(&s), 4, "{what}");
    }
}

/// Dropping one of a hash's pairs leaves the other whole, in the store and
/// in what it does next.
#[test]
fn one_of_two_pairs_goes_whole() {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    let h = |n: u8| [n; 20];
    pairs::record(&s.conn, &[h(8), h(9)]).unwrap();
    pairs::record(&s.conn, &[h(9), h(10)]).unwrap();
    let id = stored(&s, h(8), None);
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(2));
    assert_eq!(pairs::partners(&s.conn, &h(9)).unwrap(), [h(8)]);
    assert_eq!(pairs::partners(&s.conn, &h(8)).unwrap(), [h(9)]);
    assert!(pairs::partners(&s.conn, &h(10)).unwrap().is_empty());
    s.conn
        .execute("DELETE FROM torrents WHERE id = ?1", [id])
        .unwrap();
    crate::pair_use::make_due(&s.conn).unwrap();
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(2));
}

/// A pair recorded while the sweep reads stays whole, though its hash has
/// another that goes.
#[test]
fn a_pair_recorded_during_a_sweep_stays_whole() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("s.db");
    let mut s = Store::open(&db, StoreConfig::default()).unwrap();
    let h = |n: u8| [n; 20];
    pairs::record(&s.conn, &[h(1), h(2)]).unwrap();
    s.add_cs_hashes(&[h(3)], 1, T).unwrap();
    let other = Store::open(&db, StoreConfig::default()).unwrap();
    let asked = std::cell::Cell::new(0);
    let swept = s.sweep_pairs(&|| {
        asked.set(asked.get() + 1);
        if asked.get() == 1 {
            pairs::record(&other.conn, &[h(3), h(1)]).unwrap();
        }
        false
    });
    assert_eq!(swept.unwrap(), PairSweep::Done(2));
    assert_eq!(pairs::partners(&s.conn, &h(1)).unwrap(), [h(3)]);
    assert_eq!(pairs::partners(&s.conn, &h(3)).unwrap(), [h(1)]);
}

/// Every way of using a hash counts when it's written after the sweep's
/// last read without the lock.
#[test]
fn a_use_written_just_before_the_drop_keeps_the_pair() {
    for (what, used) in USES {
        for h in [X, Y] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("s.db");
            let mut s = Store::open(&db, StoreConfig::default()).unwrap();
            s.register_source("dht", "1", 1).unwrap();
            unstored_tables(&s);
            pairs::record(&s.conn, &[X, Y]).unwrap();
            let other = std::cell::RefCell::new(Store::open(&db, StoreConfig::default()).unwrap());
            // Asked before each of three pages, then before the first drop.
            let asked = std::cell::Cell::new(0);
            let swept = s.sweep_pairs(&|| {
                asked.set(asked.get() + 1);
                if asked.get() == 4 {
                    used(&mut other.borrow_mut(), h);
                }
                false
            });
            assert_eq!(
                (swept.unwrap(), asked.get()),
                (PairSweep::Done(0), 4),
                "{what}"
            );
            there(&s, what);
        }
    }
}

/// A sweep stopped before the drop leaves each pair's two rows; the next
/// drops them, in one row of the journal.
#[test]
fn a_sweep_stopped_before_the_drop_leaves_pairs_whole() {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    let h = |n: u8| [n; 20];
    for n in 0..5 {
        pairs::record(&s.conn, &[h(2 * n), h(2 * n + 1)]).unwrap();
    }
    let asked = std::cell::Cell::new(0);
    let swept = s.sweep_pairs(&|| {
        asked.set(asked.get() + 1);
        asked.get() == 4
    });
    assert_eq!(swept.unwrap(), PairSweep::Stopped);
    for n in 0..5 {
        assert_eq!(pairs::partners(&s.conn, &h(2 * n)).unwrap(), [h(2 * n + 1)]);
        assert_eq!(pairs::partners(&s.conn, &h(2 * n + 1)).unwrap(), [h(2 * n)]);
    }
    assert!(s.pair_sweep_due().unwrap());
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(10));
    assert_eq!(rows(&s), 0);
    let gone = crate::pair_use::gone(&s.conn).unwrap();
    assert_eq!(gone.len(), 10);
    assert!(
        gone.iter()
            .all(|(_, at)| *at == gone[0].1 && *at > 1_700_000_000)
    );
    crate::pair_use::drop_gone(&s.conn, gone[0].1).unwrap();
    assert_eq!(crate::pair_use::gone(&s.conn).unwrap().len(), 10);
    crate::pair_use::drop_gone(&s.conn, gone[0].1 + 1).unwrap();
    assert!(crate::pair_use::gone(&s.conn).unwrap().is_empty());
}

/// What a sweep drops leaves the write-ahead log too.
#[test]
fn a_sweep_scrubs_the_write_ahead_log() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("s.db");
    let mut s = Store::open(&db, StoreConfig::default()).unwrap();
    s.conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    pairs::record(&s.conn, &[X, Y]).unwrap();
    let sealed: [u8; 20] = (s.conn)
        .query_row("SELECT sealed FROM swarm_pair_keys LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    let has = |name: &str| {
        let bytes = std::fs::read(dir.path().join(name)).unwrap_or_default();
        bytes.windows(20).any(|w| w == sealed)
    };
    assert!(has("s.db-wal"));
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(2));
    assert!(!has("s.db-wal") && !has("s.db"));
}

/// A hash with two partners keeps both its pairs while it's held, in
/// whichever order the holds are read.
#[test]
fn a_held_hash_keeps_every_pair_of_its_own() {
    for (h, p, q) in [(5u8, 1u8, 9u8), (5, 9, 1), (1, 5, 9), (9, 5, 1)] {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        let (h, p, q) = ([h; 20], [p; 20], [q; 20]);
        pairs::record(&s.conn, &[h, p]).unwrap();
        pairs::record(&s.conn, &[h, q]).unwrap();
        hold_row(&s, "tombstones", h);
        hold_row(&s, "tombstones", p);
        assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(0));
        assert_eq!(pairs::partners(&s.conn, &q).unwrap(), [h]);
        // And in a snapshot, whose journal can name one of the rows alone.
        for n in [&h, &p, &q] {
            assert!(following(&s, &[n], None, &|| false).0.is_empty());
        }
        assert_eq!(rows(&s), 4);
    }
}

/// A row and its journal entries go in one transaction, or neither does.
#[test]
fn a_pair_and_its_journal_entry_go_together() {
    let mut s = store();
    let id = found(&s);
    s.conn
        .execute_batch(
            "CREATE TEMP TRIGGER stop BEFORE DELETE ON main.swarm_pair_keys
                 BEGIN SELECT RAISE(ABORT, 'stop'); END;",
        )
        .unwrap();
    assert!(s.delete_torrents(&[X]).is_err());
    assert_eq!(count(&s, "SELECT count(*) FROM torrents"), 1, "{id}");
    there(&s, "a failed removal");
    s.conn.execute_batch("DROP TRIGGER temp.stop").unwrap();
    // And the other way round: the entry fails.
    s.conn
        .execute_batch(
            "CREATE TEMP TRIGGER stop BEFORE INSERT ON main.snapshot_deletions
                 WHEN new.hash = pair_k(x'a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2')
                 BEGIN SELECT RAISE(ABORT, 'stop'); END;",
        )
        .unwrap();
    assert!(s.delete_torrents(&[X]).is_err());
    assert!(s.delete_torrents(&[X]).is_err(), "still stored");
    there(&s, "a failed entry");
    s.conn.execute_batch("DROP TRIGGER temp.stop").unwrap();
    // The sweep's, too: it isn't marked done.
    s.conn.execute("DELETE FROM torrents", []).unwrap();
    s.conn
        .execute_batch(
            "CREATE TEMP TRIGGER stop BEFORE INSERT ON main.settings
                 WHEN new.key LIKE 'pairs.gone:%'
                 BEGIN SELECT RAISE(ABORT, 'stop'); END;",
        )
        .unwrap();
    assert!(s.sweep_pairs(&|| false).is_err());
    there(&s, "a failed sweep");
    assert!(s.pair_sweep_due().unwrap());
    s.conn.execute_batch("DROP TRIGGER temp.stop").unwrap();
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(2));
    gone(&s, "the sweep");
}

fn held_by(s: &Store, table: &str, h: [u8; 20], rule: &str) {
    let sql = match table {
        "tombstones" => "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, 1)",
        _ => "INSERT INTO quarantine (hash, rule, at, expires_at) VALUES (?1, ?2, 1, 99)",
    };
    s.conn.execute(sql, params![&h[..], rule]).unwrap();
}

/// A hold that ends lets its pair go, but not one of the child-safety
/// core's or of a floor-marked list's.
#[test]
fn a_pair_goes_with_the_hold_that_ends() {
    let ends: [Path; 4] = [
        ("expiry", |s| {
            s.purge_filter(100, 0).unwrap();
        }),
        ("a release", |s| {
            s.release(&X).unwrap();
        }),
        ("releases", |s| {
            s.release_many(&[X]).unwrap();
        }),
        ("a rule's release", |s| {
            let rule = s
                .conn
                .query_row("SELECT rule FROM quarantine", [], |r| r.get(0))
                .unwrap();
            s.release_rules(&[rule], |_| {}).unwrap();
        }),
    ];
    for (what, end) in ends {
        for (rule, goes) in [
            ("P-1", true),
            ("L-1", true),
            ("L-2", false),
            ("L-9", false),
            ("CS-2a", false),
        ] {
            let mut s = store();
            assert_eq!(list(&mut s, false), 1);
            assert_eq!(list(&mut s, true), 2);
            held_by(&s, "quarantine", X, rule);
            end(&mut s);
            assert_eq!(count(&s, "SELECT count(*) FROM quarantine"), 0, "{what}");
            if goes {
                gone(&s, &format!("{what}, {rule}"));
            } else {
                there(&s, &format!("{what}, {rule}"));
            }
        }
        // Held under its other hash as well, it stays.
        let mut s = store();
        held_by(&s, "quarantine", X, "P-1");
        held_by(&s, "tombstones", Y, "P-2");
        end(&mut s);
        there(&s, what);
    }
    // An adult hold's expiry leaves a tombstone.
    let mut s = store();
    held_by(&s, "quarantine", X, "P-1+adult");
    s.purge_filter(100, 0).unwrap();
    assert_eq!(count(&s, "SELECT count(*) FROM tombstones"), 1);
    there(&s, "an adult hold");
}

/// The sweep drops what nothing uses, once. It's due again after a
/// blocklist is removed, and not after a floor-marked one is.
#[test]
fn the_sweep_runs_once_and_after_a_list_is_removed() {
    let mut s = store();
    pairs::record(&s.conn, &[[1; 20], [2; 20]]).unwrap();
    stored(&s, [2; 20], None);
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(2));
    assert_eq!(keyed_entries(&s), 2);
    assert_eq!(pairs::partners(&s.conn, &[1; 20]).unwrap(), [[2; 20]]);
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::NotDue);
    let (plain, floor) = (list(&mut s, false), list(&mut s, true));
    updated(&mut s, plain, &[X]);
    pairs::record(&s.conn, &[X, Y]).unwrap();
    s.remove_subscription(floor).unwrap();
    assert!(!s.pair_sweep_due().unwrap());
    // A new version that drops the hash doesn't make it due.
    updated(&mut s, plain, &[[3; 20]]);
    assert!(!s.pair_sweep_due().unwrap());
    s.remove_subscription(plain).unwrap();
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(2));
}

/// A sweep that's stopped, or can't read a hold, a list or the key, drops
/// nothing and stays due.
#[test]
fn a_sweep_in_doubt_drops_nothing() {
    let mut s = store();
    assert_eq!(s.sweep_pairs(&|| true).unwrap(), PairSweep::Stopped);
    let unread: [Path; 5] = [
        ("a list that isn't whole hashes", |s| {
            let id = list(s, false);
            updated(s, id, &[[1; 20]]);
            s.conn
                .execute("UPDATE subscription_data SET data = zeroblob(33)", [])
                .unwrap();
        }),
        ("a pending removal that isn't a hash", |s| {
            s.conn
                .execute(
                    "INSERT INTO settings (key, value) VALUES ('floor.pending:list:1', 'x')",
                    [],
                )
                .unwrap();
        }),
        ("a core hash of another length", |s| {
            odd(s, "cs_hashes (hash, origin, added_at)", "1, 1");
        }),
        ("a tombstone of another length", |s| {
            odd(s, "tombstones (hash, rule, at)", "'P-1', 1");
        }),
        ("a quarantined hash of another length", |s| {
            odd(s, "quarantine (hash, rule, at, expires_at)", "'P-1', 1, 99");
        }),
    ];
    for (what, make) in unread {
        let mut s = store();
        make(&mut s);
        let swept = s.sweep_pairs(&|| false).unwrap();
        assert_eq!(swept, PairSweep::Unreadable, "{what}");
        there(&s, what);
        assert!(s.pair_sweep_due().unwrap(), "{what}");
    }
    // A list no removal can read either.
    let mut s = store();
    let id = list(&mut s, false);
    updated(&mut s, id, &[[1; 20]]);
    s.conn
        .execute("UPDATE subscription_data SET data = zeroblob(33)", [])
        .unwrap();
    found(&s);
    assert_eq!(s.delete_torrents(&[X]).unwrap().len(), 1);
    there(&s, "a removal beside an unreadable list");
    // Another key than the one that wrote the records.
    let mut s = store();
    let other = crate::pair_key::PairKey::from_seal_key(&[9; 32]);
    crate::pair_key::register(&s.conn, Some(other)).unwrap();
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Unreadable);
    assert_eq!(rows(&s), 2);
    let mut s = store();
    s.conn
        .execute(
            "UPDATE settings SET value = 'other' WHERE key = 'pairs.key_check'",
            [],
        )
        .unwrap();
    assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Unreadable);
    there(&s, "records another key wrote");
    // No key: the functions refuse.
    let mut s = store();
    crate::pair_key::register(&s.conn, None).unwrap();
    assert!(s.sweep_pairs(&|| false).is_err());
    assert_eq!(rows(&s), 2);
    assert!(s.pair_sweep_due().unwrap());
}

/// A row whose hash is 32 bytes, which the table's check refuses.
fn odd(s: &Store, into: &str, rest: &str) {
    s.conn
        .execute_batch(&format!(
            "PRAGMA ignore_check_constraints = 1;
             INSERT INTO {into} VALUES (zeroblob(32), {rest});
             PRAGMA ignore_check_constraints = 0;"
        ))
        .unwrap();
}

/// What another connection writes while the sweep reads counts: a torrent
/// that takes its item's id, a new torrent, a hold, a candidate under an id
/// used before, and a new pair.
#[test]
fn a_sweep_sees_what_is_written_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("s.db");
    let mut s = Store::open(&db, StoreConfig::default()).unwrap();
    s.register_source("dht", "1", 1).unwrap();
    unstored_tables(&s);
    let h = |n: u8| [n; 20];
    for n in [1, 3, 5, 7, 9] {
        pairs::record(&s.conn, &[h(n), h(n + 1)]).unwrap();
    }
    candidate(&s, h(0x30));
    let other = Store::open(&db, StoreConfig::default()).unwrap();
    // Stores a torrent under the next shared id, as an item that's then
    // promoted, or alone.
    let promoted = move |c: &Store, h: [u8; 20]| {
        item(c, h);
        let id = c.conn.last_insert_rowid();
        c.conn.execute("DELETE FROM unverified_items", []).unwrap();
        let t = stored(c, h, None);
        c.conn
            .execute("UPDATE torrents SET id = ?2 WHERE id = ?1", [t, id])
            .unwrap();
    };
    let mut reads = 0;
    AFTER_TABLE.set(Some(Box::new(move || {
        reads += 1;
        match reads {
            1 => promoted(&other, h(2)),
            2 => hold_row(&other, "tombstones", h(3)),
            _ => {
                promoted(&other, h(9));
                other
                    .conn
                    .execute("DELETE FROM import_candidates", [])
                    .unwrap();
                candidate(&other, h(6));
                pairs::record(&other.conn, &[h(11), h(12)]).unwrap();
            }
        }
    })));
    let swept = s.sweep_pairs(&|| false).unwrap();
    AFTER_TABLE.set(None);
    // The pair of 7 and 8 goes.
    assert_eq!(swept, PairSweep::Done(2));
    for n in [1, 3, 5, 9, 11] {
        assert_eq!(pairs::partners(&s.conn, &h(n)).unwrap(), [h(n + 1)], "{n}");
    }
    assert!(!s.pair_sweep_due().unwrap());
    assert_eq!(s.setting_i64(SWEPT_KEY).unwrap(), Some(1));
}

/// A blocklist removed while the sweep reads has it due again, and the
/// next one drops what only that list named.
#[test]
fn a_list_removed_during_a_sweep_has_it_due_again() {
    for swept_before in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut s = Store::open(&db, StoreConfig::default()).unwrap();
        pairs::record(&s.conn, &[X, Y]).unwrap();
        let named = list(&mut s, false);
        updated(&mut s, named, &[X]);
        if swept_before {
            assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(0));
            crate::pair_use::make_due(&s.conn).unwrap();
        }
        // Asked before each page and once more after the lists are read.
        let asked = std::cell::Cell::new(0);
        let other = std::cell::RefCell::new(Store::open(&db, StoreConfig::default()).unwrap());
        let swept = s.sweep_pairs(&|| {
            asked.set(asked.get() + 1);
            if asked.get() == 4 {
                other.borrow_mut().remove_subscription(named).unwrap();
            }
            false
        });
        assert_eq!((swept.unwrap(), asked.get()), (PairSweep::Done(0), 4));
        assert!(s.pair_sweep_due().unwrap());
        assert_eq!(s.sweep_pairs(&|| false).unwrap(), PairSweep::Done(2));
        assert!(!s.pair_sweep_due().unwrap());
    }
}

/// A sweep with none recorded says when it began, for the snapshots, even
/// if it's stopped, and a later one leaves that.
#[test]
fn a_sweep_records_when() {
    let at = |s: &Store| s.setting_i64(RESTORED_KEY).unwrap();
    let mut s = store();
    assert_eq!(at(&s), None);
    assert_eq!(s.sweep_pairs(&|| true).unwrap(), PairSweep::Stopped);
    assert!(at(&s).is_some_and(|t| t > 1_700_000_000));
    // As in a restored copy: none recorded, but the other's time.
    s.set_setting_i64(RESTORED_KEY, 7).unwrap();
    s.sweep_pairs(&|| false).unwrap();
    assert!(at(&s).is_some_and(|t| t > 1_700_000_000));
    s.set_setting_i64(RESTORED_KEY, 7).unwrap();
    crate::pair_use::make_due(&s.conn).unwrap();
    s.sweep_pairs(&|| false).unwrap();
    assert_eq!(at(&s), Some(7));
    // Also when a list was removed before it.
    let mut s = store();
    crate::pair_use::make_due(&s.conn).unwrap();
    s.sweep_pairs(&|| false).unwrap();
    assert!(at(&s).is_some());
}

/// What the sweep costs: `cargo test --release -p lodestar-store --lib
/// sweep_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn sweep_cost() {
    const STORED: u32 = 3_000_000;
    const HELD: u32 = 1_000_000;
    const PAIRS: u32 = 2_000_000;
    let h = |i: u32, b: u8| {
        let mut o = [b; 20];
        o[..4].copy_from_slice(&i.wrapping_mul(2_654_435_761).to_be_bytes());
        o
    };
    let dir = tempfile::tempdir().unwrap();
    let mut s = Store::open(dir.path().join("s.db"), StoreConfig::default()).unwrap();
    let id = list(&mut s, false);
    let listed: Vec<u8> = (0..HELD).flat_map(|i| h(i, 4)).collect();
    let tx = s.conn.transaction().unwrap();
    {
        let mut t = tx
            .prepare(
                "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count, file_count,
                     info_size, flags, discovered_at, metadata_at, last_seen_at)
                 VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
            )
            .unwrap();
        for i in 0..STORED {
            t.execute([&h(i, 1)[..]]).unwrap();
        }
        let mut t = tx
            .prepare("INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'P-1', 1)")
            .unwrap();
        for i in 0..HELD {
            t.execute([&h(i, 2)[..]]).unwrap();
        }
        // Half in use.
        for i in 0..PAIRS {
            let first = if i % 2 == 0 { h(i, 1) } else { h(i, 7) };
            pairs::record(&tx, &[first, h(i, 8)]).unwrap();
        }
        tx.execute(
            "INSERT INTO subscription_data (sub_id, pending, entries, data) VALUES (?1, 0, ?2, ?3)",
            params![id, HELD, listed],
        )
        .unwrap();
    }
    tx.execute("UPDATE id_seq SET next = ?1", [STORED + 1])
        .unwrap();
    tx.commit().unwrap();
    // As a snapshot whose journal names one row nothing uses.
    let lookups = crate::pair_key::lookups_of(&s.conn, None).unwrap();
    {
        let follow = crate::pair_use::Follow {
            live: None,
            lookups: lookups.as_ref(),
            entries: &Default::default(),
            gone: &[lookups.as_ref().unwrap().of(&h(1, 8))].into(),
            unnamed: Unnamed::Looked,
            wait: false,
        };
        let t = std::time::Instant::now();
        let going = follow.going(&s.conn, &mut None, &|| false).unwrap();
        assert!(!going.is_empty());
        println!("a snapshot's walk: {:.2?}", t.elapsed());
    }
    for (what, held) in [("with the holds and the list", true), ("without", false)] {
        if !held {
            s.conn
                .execute_batch("DELETE FROM tombstones; DELETE FROM subscription_data;")
                .unwrap();
            s.conn
                .execute("DELETE FROM settings WHERE key = ?1", [SWEPT_KEY])
                .unwrap();
        }
        let t = std::time::Instant::now();
        let done = s.sweep_pairs(&|| false).unwrap();
        println!(
            "{STORED} stored, {HELD} held, {HELD} listed, {PAIRS} pairs, {what}: {done:?} in {:.2?}",
            t.elapsed()
        );
    }
}
