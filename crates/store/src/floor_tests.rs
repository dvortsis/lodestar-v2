//! Nothing stays stored under a floor hash: every path that adds to the
//! floor deletes the stored torrents under what it adds, in its own
//! transaction (a failure keeps neither change), the start-up sweep
//! deletes whatever is stored under any held hash on every start, and a
//! write judged before the floor grew is refused.

use rusqlite::params;

use crate::{
    CORE_EPOCH_KEY, CORE_JUDGED_KEY, CorePass, FAIL_AFTER_DELETE, FloorSource, Inserted,
    NewSubscription, PreparedTorrent, Refresh, SourceId, Store, StoreConfig, WriteBatch, floor,
};

pub(crate) const T: i64 = 1_700_000_000;

pub(crate) fn store() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

/// Stores a torrent under `v1`, and for a hybrid under `v2` as well (its
/// truncated v2 hash). Returns its id.
pub(crate) fn stored(s: &Store, v1: [u8; 20], v2: Option<[u8; 20]>) -> i64 {
    let v2 = v2.map(|h| {
        let mut v = [9u8; 32];
        v[..20].copy_from_slice(&h);
        v
    });
    s.conn
        .execute(
            "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
             VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
            params![&v1[..], v2.as_ref().map(|v| &v[..])],
        )
        .unwrap();
    s.conn.last_insert_rowid()
}

pub(crate) fn is_stored(s: &Store, id: i64) -> bool {
    s.conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM torrents WHERE id = ?1)",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

/// The torrents logged for the search indexer.
pub(crate) fn reindexed(s: &Store) -> Vec<i64> {
    s.conn
        .prepare("SELECT torrent_id FROM reindex_log ORDER BY seq")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn in_cs(s: &Store, h: [u8; 20]) -> bool {
    s.conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM cs_hashes WHERE hash = ?1)",
            [&h[..]],
            |r| r.get(0),
        )
        .unwrap()
}

pub(crate) fn list(s: &mut Store, floor: bool) -> i64 {
    s.add_subscription(&NewSubscription {
        url: if floor {
            "https://lists.invalid/floor"
        } else {
            "https://lists.invalid/plain"
        },
        name: "list",
        kind: 0,
        format: None,
        action: 0,
        floor,
        interval_secs: 86_400,
    })
    .unwrap()
}

fn packed(hashes: &[[u8; 20]]) -> Vec<u8> {
    hashes.iter().flatten().copied().collect()
}

pub(crate) fn updated(s: &mut Store, id: i64, hashes: &[[u8; 20]]) {
    let data = packed(hashes);
    s.record_refresh(
        id,
        T,
        &Refresh::Updated {
            data: &data,
            entries: hashes.len() as i64,
            etag: None,
            last_modified: None,
        },
    )
    .unwrap();
}

fn held_back(s: &mut Store, id: i64, hashes: &[[u8; 20]]) {
    let data = packed(hashes);
    s.record_refresh(
        id,
        T,
        &Refresh::Held {
            data: &data,
            entries: hashes.len() as i64,
            etag: None,
            last_modified: None,
            why: "held",
        },
    )
    .unwrap();
}

pub(crate) fn failing<R>(f: impl FnOnce() -> R) -> R {
    FAIL_AFTER_DELETE.with(|c| c.set(true));
    let out = f();
    FAIL_AFTER_DELETE.with(|c| c.set(false));
    out
}

#[test]
fn a_floor_hash_deletes_what_is_stored_under_either_form() {
    let mut s = store();
    let plain = stored(&s, [1; 20], None);
    let hybrid = stored(&s, [2; 20], Some([3; 20]));
    let other = stored(&s, [4; 20], None);
    // One by its v1 hash, the other by its truncated v2 hash only.
    let mut deleted = s.floor_hashes(&[[1; 20], [3; 20]], 1, T).unwrap();
    deleted.sort();
    assert_eq!(deleted, [plain, hybrid]);
    assert!(!is_stored(&s, plain) && !is_stored(&s, hybrid));
    assert!(is_stored(&s, other));
    assert_eq!(reindexed(&s), [plain, hybrid]);
}

#[test]
fn a_failed_floor_add_keeps_neither_change() {
    let mut s = store();
    let id = stored(&s, [1; 20], None);
    assert!(failing(|| s.floor_hashes(&[[1; 20]], 1, T)).is_err());
    assert!(is_stored(&s, id) && !in_cs(&s, [1; 20]));
    assert!(reindexed(&s).is_empty());

    assert!(failing(|| s.sync_floor_file("f.txt", &[[1; 20]], T)).is_err());
    assert!(is_stored(&s, id) && !in_cs(&s, [1; 20]));
    assert!(s.floor_files().unwrap().is_empty());

    let l = list(&mut s, true);
    let data = packed(&[[1; 20]]);
    let refresh = Refresh::Updated {
        data: &data,
        entries: 1,
        etag: None,
        last_modified: None,
    };
    assert!(failing(|| s.record_refresh(l, T, &refresh)).is_err());
    assert!(is_stored(&s, id));
    assert_eq!(s.subscription_data(l, false).unwrap(), None);

    // Each one, without the failure, deletes it.
    assert_eq!(s.floor_hashes(&[[1; 20]], 1, T).unwrap(), [id]);
    assert!(reindexed(&s) == [id] && in_cs(&s, [1; 20]));
}

#[test]
fn a_config_file_deletes_what_it_adds() {
    let mut s = store();
    let a = stored(&s, [1; 20], None);
    let b = stored(&s, [2; 20], Some([3; 20]));
    let c = stored(&s, [4; 20], None);
    s.sync_floor_file("f.txt", &[[1; 20], [3; 20]], T).unwrap();
    assert!(!is_stored(&s, a) && !is_stored(&s, b) && is_stored(&s, c));
    // An entry already listed was deleted under then: a second start
    // deletes nothing more, and a new entry is deleted at once.
    s.sync_floor_file("f.txt", &[[1; 20], [3; 20], [4; 20]], T + 1)
        .unwrap();
    assert!(!is_stored(&s, c));
    assert_eq!(reindexed(&s).len(), 3);
}

#[test]
fn a_floor_list_deletes_once_its_version_passes_the_gate() {
    let mut s = store();
    let a = stored(&s, [1; 20], None);
    let b = stored(&s, [2; 20], Some([3; 20]));
    let l = list(&mut s, true);
    updated(&mut s, l, &[[1; 20]]);
    assert!(!is_stored(&s, a) && is_stored(&s, b));
    // Held back by the gate: nothing it adds is deleted yet.
    held_back(&mut s, l, &[[1; 20], [3; 20]]);
    assert!(is_stored(&s, b));
    // Accepted: what it adds is deleted with it.
    assert!(s.resolve_held(l, true, T).unwrap());
    assert!(!is_stored(&s, b));
    // A list that isn't part of the floor deletes nothing (its action
    // applies through the engine).
    let c = stored(&s, [5; 20], None);
    let plain = list(&mut s, false);
    updated(&mut s, plain, &[[5; 20]]);
    assert!(is_stored(&s, c));
}

#[test]
fn a_floor_list_switched_on_deletes_what_it_holds() {
    let mut s = store();
    let l = list(&mut s, true);
    updated(&mut s, l, &[[1; 20], [2; 20]]);
    // Its publisher drops [2]: it waits in the pending removals, still in
    // the floor.
    updated(&mut s, l, &[[1; 20]]);
    assert_eq!(
        s.pending_floor_of(&FloorSource::List(l)).unwrap(),
        [[2; 20]]
    );
    assert!(s.set_subscription_enabled(l, false).unwrap());
    // Paused, it holds nothing: stored meanwhile...
    let a = stored(&s, [1; 20], None);
    let b = stored(&s, [7; 20], Some([2; 20]));
    // ...and deleted when it's switched on again, pending removals too.
    assert!(s.set_subscription_enabled(l, true).unwrap());
    assert!(!is_stored(&s, a) && !is_stored(&s, b));
}

#[test]
fn keeping_a_lists_pending_removals_deletes_under_them() {
    let mut s = store();
    let l = list(&mut s, true);
    updated(&mut s, l, &[[1; 20], [2; 20]]);
    updated(&mut s, l, &[[1; 20]]);
    // Stored behind the floor's back.
    let a = stored(&s, [2; 20], None);
    s.resolve_pending_floor(&FloorSource::List(l), None, false, T)
        .unwrap();
    assert!(!is_stored(&s, a) && in_cs(&s, [2; 20]));
}

#[test]
fn a_confirmation_is_one_transaction() {
    let mut s = store();
    let id = stored(&s, [7; 20], Some([1; 20]));
    s.conn
        .execute(
            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
             VALUES (?1, 'P-1', NULL, 1, 99)",
            [&[1u8; 20][..]],
        )
        .unwrap();
    assert!(failing(|| s.confirm_cs_hash(&[1; 20], 0, T)).is_err());
    assert!(is_stored(&s, id) && !in_cs(&s, [1; 20]));
    assert_eq!(s.quarantined(10).unwrap().len(), 1);
    assert_eq!(s.confirm_cs_hash(&[1; 20], 0, T).unwrap(), [id]);
    assert!(in_cs(&s, [1; 20]) && s.quarantined(10).unwrap().is_empty());
}

/// A write judged before a floor-marked list grew is refused: the write
/// reads what the lists hold in its own transaction.
#[test]
fn a_write_judged_before_the_floor_grew_is_refused() {
    let mut s = store();
    let l = list(&mut s, true);
    updated(&mut s, l, &[[9; 20]]);
    let raw = b"d6:lengthi5e4:name1:a12:piece lengthi16384e6:pieces20:\
                \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0e";
    let info = lodestar_metainfo::Info::parse(raw).unwrap();
    let hash = info.primary_hash().0;
    let p = s.preparer().prepare(&info, Some(raw)).unwrap();
    let pt = PreparedTorrent {
        torrent: &p,
        discovered_at: 1,
        metadata_at: 1,
        extra_flags: 0,
        source: SourceId::new(0).unwrap(),
        verified: true,
    };
    // The list gains the torrent's hash after it was judged.
    updated(&mut s, l, &[[9; 20], hash]);
    let w = s
        .write(&WriteBatch {
            prepared: std::slice::from_ref(&pt),
            ..WriteBatch::default()
        })
        .unwrap();
    assert!(matches!(w.prepared[..], [Inserted::Held]));
    // And by a config file's entry the same way.
    let mut s = store();
    s.sync_floor_file("f.txt", &[hash], T).unwrap();
    let p = s.preparer().prepare(&info, Some(raw)).unwrap();
    let pt = PreparedTorrent { torrent: &p, ..pt };
    let w = s
        .write(&WriteBatch {
            prepared: std::slice::from_ref(&pt),
            ..WriteBatch::default()
        })
        .unwrap();
    assert!(matches!(w.prepared[..], [Inserted::Held]));
}

pub(crate) fn hold_row(s: &Store, table: &str, h: [u8; 20]) {
    let sql = if table == "tombstones" {
        "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'P-1', 1)".to_owned()
    } else {
        "INSERT INTO quarantine (hash, rule, sealed, at, expires_at) VALUES (?1, 'P-1', NULL, 1, 99)"
            .to_owned()
    };
    s.conn.execute(&sql, [&h[..]]).unwrap();
}

/// Stores one torrent under each kind of held hash, plus one that isn't
/// held, behind the floor's back.
fn held_everywhere(s: &mut Store) -> (Vec<i64>, i64) {
    let l = list(s, true);
    updated(s, l, &[[5; 20], [6; 20]]);
    updated(s, l, &[[5; 20]]);
    s.add_cs_hashes(&[[1; 20]], 1, T).unwrap();
    hold_row(s, "tombstones", [2; 20]);
    hold_row(s, "quarantine", [3; 20]);
    let ids = vec![
        stored(s, [1; 20], None),
        stored(s, [7; 20], Some([2; 20])),
        stored(s, [3; 20], None),
        stored(s, [5; 20], None),
        // Under the list's pending removal: still in the floor.
        stored(s, [8; 20], Some([6; 20])),
    ];
    (ids, stored(s, [4; 20], None))
}

#[test]
fn the_start_up_sweep_runs_every_start_from_either_side() {
    for extra in [0, 20 * crate::HELD_WEIGHT as u16] {
        let mut s = store();
        let (held, free) = held_everywhere(&mut s);
        // Held hashes nothing is stored under: with no more torrents, the
        // stored side is the smaller one...
        let unstored: Vec<[u8; 20]> = (0..10u8).map(|i| [200 + i; 20]).collect();
        s.add_cs_hashes(&unstored, 1, T).unwrap();
        // ...and with these unheld torrents, the costlier one.
        for i in 0..extra {
            let mut h = [100; 20];
            h[..2].copy_from_slice(&i.to_be_bytes());
            stored(&s, h, None);
        }
        let swept = s.sweep_held_stored().unwrap();
        assert_eq!(swept.by_torrent, extra == 0, "{extra}");
        let mut deleted = swept.deleted;
        deleted.sort();
        assert_eq!(deleted, held);
        assert!(is_stored(&s, free));
        // The next start finds nothing more...
        assert!(s.sweep_held_stored().unwrap().deleted.is_empty());
        // ...until a copy brings one back.
        let back = stored(&s, [3; 20], None);
        assert_eq!(s.sweep_held_stored().unwrap().deleted, [back]);
    }
}

#[test]
fn a_change_to_the_core_puts_the_rejudge_due_again() {
    let mut s = store();
    let current = 2;
    s.conn
        .execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)",
            params![CORE_JUDGED_KEY, current],
        )
        .unwrap();
    s.finish_core_rejudge(current).unwrap();
    assert_eq!(s.core_rejudge_due(current).unwrap(), None);
    // Switching a rule off, or on when it's on, changes nothing stored.
    s.set_core_switch("CS-3a", false).unwrap();
    assert_eq!(s.core_rejudge_due(current).unwrap(), None);
    // On again: due from the start, in the same transaction.
    s.set_core_switch("CS-3a", true).unwrap();
    let due = s.core_rejudge_due(current).unwrap().expect("due");
    assert_eq!((due.phase, due.start, due.after), (1, 0, 0));
    s.finish_core_rejudge(current).unwrap();
    s.set_core_switch("CS-3a", true).unwrap();
    assert_eq!(s.core_rejudge_due(current).unwrap(), None);
    // A new payload signature, and not the same one again.
    s.add_cs_sig(77, T).unwrap();
    assert!(s.core_rejudge_due(current).unwrap().is_some());
    s.finish_core_rejudge(current).unwrap();
    s.add_cs_sig(77, T).unwrap();
    assert_eq!(s.core_rejudge_due(current).unwrap(), None);
}

#[test]
fn a_pass_read_before_a_core_change_records_nothing_over_it() {
    let mut s = store();
    stored(&s, [1; 20], None);
    let stale = s.core_rejudge_due(2).unwrap().expect("never judged");
    let moved = CorePass { after: 50, ..stale };
    s.set_core_rejudge(2, &moved).unwrap();
    let read = s.core_rejudge_due(2).unwrap().unwrap();
    assert_eq!(read.after, 50);
    // The core changes while that batch is judged...
    s.set_core_switch("CS-3a", false).unwrap();
    s.set_core_switch("CS-3a", true).unwrap();
    assert_ne!(s.setting_i64(CORE_EPOCH_KEY).unwrap(), Some(read.epoch));
    // ...so its place and its finish are refused.
    s.set_core_rejudge(2, &CorePass { after: 90, ..read })
        .unwrap();
    assert!(!s.finish_core_rejudge_from(2, read.epoch).unwrap());
    let again = s.core_rejudge_due(2).unwrap().unwrap();
    assert_eq!((again.phase, again.after), (1, 0));
    assert!(s.finish_core_rejudge_from(2, again.epoch).unwrap());
    assert_eq!(s.core_rejudge_due(2).unwrap(), None);
}

#[test]
fn removing_an_override_exception_or_allow_puts_the_rejudge_due() {
    let mut s = store();
    s.seed_core_marker(2).unwrap();
    assert_eq!(s.core_rejudge_due(2).unwrap(), None);
    // Adding one is a change to the filter too (§20.3).
    let e = s.add_exception("CS-3a", 0, b"x").unwrap();
    assert!(s.core_rejudge_due(2).unwrap().is_some());
    s.finish_core_rejudge(2).unwrap();
    assert!(s.remove_exception(e).unwrap());
    assert!(s.core_rejudge_due(2).unwrap().is_some());
    s.finish_core_rejudge(2).unwrap();
    let a = s.add_allow("name:x").unwrap();
    s.finish_core_rejudge(2).unwrap();
    assert!(s.remove_allow(a).unwrap());
    assert!(s.core_rejudge_due(2).unwrap().is_some());
    s.finish_core_rejudge(2).unwrap();
    // Nothing removed: nothing due.
    assert!(!s.remove_allow(a).unwrap());
    assert_eq!(s.core_rejudge_due(2).unwrap(), None);
}

/// Sets up a source and an import job, for unverified items and import
/// candidates.
pub(crate) fn unstored_tables(s: &Store) {
    s.conn
        .execute_batch(
            "INSERT OR IGNORE INTO sources (id, plugin, version, state, added_at)
                 VALUES (0, 'dht', '1', 0, 0);
             INSERT INTO import_sources (id, adapter, dataset, schema_sig)
                 VALUES (1, 'magnetico', x'01', x'02');
             INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase, control,
                 options, created_at, updated_at) VALUES (1, 1, 1, 1, 2, 0, x'', 0, 0);",
        )
        .unwrap();
}

/// An unverified item under `item`, and import candidates under `cand` and
/// under another hash whose truncated v2 is `cand_v2`.
fn unstored(s: &Store, item: [u8; 20], cand: [u8; 20], cand_v2: [u8; 20]) {
    let mut v2 = [7u8; 32];
    v2[..20].copy_from_slice(&cand_v2);
    let other = [cand[0] ^ 0xff; 20];
    s.conn
        .execute(
            "INSERT INTO unverified_items (network, key, source_id, sources, flags, claims,
                 first_at, last_at) VALUES (0, ?1, 0, 1, 0, NULL, 0, 0)",
            [&item[..]],
        )
        .unwrap();
    s.conn
        .execute(
            "INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
                 VALUES (?1, 1, CAST('a' AS BLOB), 6, 0, 0)",
            [&cand[..]],
        )
        .unwrap();
    s.conn
        .execute(
            "INSERT INTO import_candidates (hash, hash_v2, job, name, missing, privacy, at)
                 VALUES (?1, ?2, 1, CAST('b' AS BLOB), 6, 0, 0)",
            params![&other[..], &v2[..]],
        )
        .unwrap();
}

pub(crate) fn count(s: &Store, sql: &str) -> i64 {
    s.conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

pub(crate) fn unstored_left(s: &Store) -> (i64, i64) {
    (
        count(s, "SELECT count(*) FROM unverified_items"),
        count(s, "SELECT count(*) FROM import_candidates"),
    )
}

/// What a floor-marked list adds takes the unverified items and import
/// candidates under it too, as a floor hash's own triggers do: when its
/// version is applied, when a held version is accepted, and when it's
/// switched on again. Each is journalled for the snapshot purge.
#[test]
fn a_floor_list_clears_unverified_items_and_candidates() {
    let (a, b, c) = ([0x31; 20], [0x32; 20], [0x33; 20]);
    // Applied.
    let mut s = store();
    unstored_tables(&s);
    unstored(&s, a, b, c);
    let l = list(&mut s, true);
    updated(&mut s, l, &[a, b, c]);
    assert_eq!(unstored_left(&s), (0, 0));
    assert!(count(&s, "SELECT count(*) FROM snapshot_deletions") >= 3);
    // A held version, then accepted.
    let mut s = store();
    unstored_tables(&s);
    let l = list(&mut s, true);
    updated(&mut s, l, &[[0x3f; 20]]);
    unstored(&s, a, b, c);
    held_back(&mut s, l, &[[0x3f; 20], a, b, c]);
    assert_eq!(unstored_left(&s), (1, 2), "held: nothing yet");
    assert!(s.resolve_held(l, true, T).unwrap());
    assert_eq!(unstored_left(&s), (0, 0));
    // Switched on again.
    let mut s = store();
    unstored_tables(&s);
    let l = list(&mut s, true);
    updated(&mut s, l, &[a, b, c]);
    assert!(s.set_subscription_enabled(l, false).unwrap());
    unstored(&s, a, b, c);
    assert!(s.set_subscription_enabled(l, true).unwrap());
    assert_eq!(unstored_left(&s), (0, 0));
    // A list that isn't part of the floor leaves them.
    let mut s = store();
    unstored_tables(&s);
    unstored(&s, a, b, c);
    let plain = list(&mut s, false);
    updated(&mut s, plain, &[a, b, c]);
    assert_eq!(unstored_left(&s), (1, 2));
}

/// The start-up sweep takes the unverified items and import candidates
/// under a held hash too, whichever side it walks.
#[test]
fn the_sweep_clears_unverified_items_and_candidates() {
    for (by_torrent, by_row) in [(false, false), (true, true), (true, false), (false, true)] {
        let mut s = store();
        unstored_tables(&s);
        let l = list(&mut s, true);
        updated(&mut s, l, &[[0x41; 20]]);
        hold_row(&s, "tombstones", [0x42; 20]);
        // Behind the floor's back: written after the list and the hold.
        unstored(&s, [0x41; 20], [0x42; 20], [0x41; 20]);
        // Not held: stays.
        s.conn
            .execute(
                "INSERT INTO unverified_items (network, key, source_id, sources, flags, claims,
                     first_at, last_at) VALUES (0, ?1, 0, 1, 0, NULL, 0, 0)",
                [&[0x4f; 20][..]],
            )
            .unwrap();
        let lists = super::floor::list_hashes(&s.conn).unwrap();
        let swept = s.sweep_held_stored_by(by_torrent, by_row, &lists).unwrap();
        // The item under the list's hash, the candidate under the
        // tombstone, and the one whose truncated v2 is listed.
        let how = format!("by torrent {by_torrent}, by row {by_row}");
        assert_eq!(swept.unstored, 3, "{how}");
        assert_eq!(unstored_left(&s), (1, 0), "{how}");
    }
}

/// Each walk crosses its batch boundaries: held torrents at the last
/// place of one batch, the first of the next and the one after are all
/// deleted, and nothing unheld beside them.
#[test]
fn each_walk_crosses_its_batch_boundaries() {
    let n = crate::SWEEP_BATCH;
    for by_torrent in [false, true] {
        let mut s = store();
        // Ids 1..=2n+2 stored, in that order: by torrent, positions
        // n-1, n and n+1 sit either side of the first boundary.
        let h = |i: usize| {
            let mut h = [0u8; 20];
            h[..8].copy_from_slice(&(i as u64).to_be_bytes());
            h[19] = 1;
            h
        };
        let ids: Vec<i64> = (0..2 * n + 2).map(|i| stored(&s, h(i), None)).collect();
        // By hash, the held side is walked: as many held hashes as
        // there are stored torrents, in key order (`h` sorts by `i`),
        // most of them stored under nothing.
        let picks = [n - 1, n, n + 1];
        // Unstored fillers sort right after the stored hash of the same
        // index; leaving the picks' own fillers out puts the picks at held
        // positions n-1, n and n+1 as well.
        let floor: Vec<[u8; 20]> = (0..2 * n + 2)
            .map(|i| {
                let mut x = h(i);
                if !picks.contains(&i) {
                    x[19] = 2;
                }
                x
            })
            .collect();
        s.conn.execute_batch("BEGIN").unwrap();
        for f in &floor {
            s.conn
                .execute(
                    "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 2, 1)",
                    [&f[..]],
                )
                .unwrap();
        }
        s.conn.execute_batch("COMMIT").unwrap();
        let swept = s
            .sweep_held_stored_by(by_torrent, false, &Default::default())
            .unwrap();
        let mut deleted = swept.deleted;
        deleted.sort();
        let want: Vec<i64> = picks.iter().map(|&i| ids[i]).collect();
        assert_eq!(deleted, want, "by torrent: {by_torrent}");
        assert!(is_stored(&s, ids[n - 2]) && is_stored(&s, ids[n + 2]));
    }
}

/// Every kind of hold the sweep reads deletes what's stored under it,
/// from either side and under either hash form, across the batch
/// boundaries: the floor's hash entries, a floor-marked list, a tombstone
/// and a quarantine row. Held torrents at the last place of one batch, the
/// first of the next and the one after go, and nothing beside them.
#[test]
fn every_hold_kind_sweeps_across_the_batch_boundaries_from_either_side() {
    #[derive(Debug, Clone, Copy)]
    enum Kind {
        Floor,
        List,
        Tombstone,
        Quarantine,
    }
    let n = crate::SWEEP_BATCH;
    // Sorted by `i` first, so each index's hashes sit together in key
    // order: its v1 (tag 1), an unstored filler (tag 2), its v2 (tag 3).
    let h = |i: usize, tag: u8| {
        let mut h = [0u8; 20];
        h[..8].copy_from_slice(&(i as u64).to_be_bytes());
        h[19] = tag;
        h
    };
    let picks = [n - 1, n, n + 1];
    for kind in [Kind::Floor, Kind::List, Kind::Tombstone, Kind::Quarantine] {
        for by_torrent in [false, true] {
            for via_v2 in [false, true] {
                let how = format!("{kind:?}, by torrent {by_torrent}, via v2 {via_v2}");
                let mut s = store();
                // One held hash per index, in key order: the pick's own
                // (its v1 or v2), or an unstored filler, so the picks sit
                // at held positions n-1, n and n+1 too.
                let held: Vec<[u8; 20]> = (0..2 * n + 2)
                    .map(|i| match (picks.contains(&i), via_v2) {
                        (false, _) => h(i, 2),
                        (true, false) => h(i, 1),
                        (true, true) => h(i, 3),
                    })
                    .collect();
                // The holds first: each kind's own path deletes what's
                // stored under what it adds, so the torrents come after,
                // behind the floor's back.
                match kind {
                    Kind::Floor => s.add_cs_hashes(&held, 1, T).unwrap(),
                    Kind::List => {
                        let l = list(&mut s, true);
                        updated(&mut s, l, &held);
                    }
                    Kind::Tombstone | Kind::Quarantine => {
                        let table = if matches!(kind, Kind::Tombstone) {
                            "tombstones"
                        } else {
                            "quarantine"
                        };
                        s.conn.execute_batch("BEGIN").unwrap();
                        for x in &held {
                            hold_row(&s, table, *x);
                        }
                        s.conn.execute_batch("COMMIT").unwrap();
                    }
                }
                s.conn.execute_batch("BEGIN").unwrap();
                let ids: Vec<i64> = (0..2 * n + 2)
                    .map(|i| stored(&s, h(i, 1), Some(h(i, 3))))
                    .collect();
                s.conn.execute_batch("COMMIT").unwrap();
                let lists = floor::list_hashes(&s.conn).unwrap();
                let swept = s.sweep_held_stored_by(by_torrent, false, &lists).unwrap();
                let mut deleted = swept.deleted;
                deleted.sort();
                let want: Vec<i64> = picks.iter().map(|&i| ids[i]).collect();
                assert_eq!(deleted, want, "{how}");
                assert!(
                    is_stored(&s, ids[n - 2]) && is_stored(&s, ids[n + 2]),
                    "{how}"
                );
            }
        }
    }
}

/// The walk of unverified items and import candidates by row, and the
/// walk of a floor-marked list's hashes, cross their batch boundaries too: matches
/// at positions n-1, n and n+1 all go, and nothing beside them.
#[test]
fn the_row_and_list_walks_cross_their_batch_boundaries() {
    let n = crate::SWEEP_BATCH;
    let h = |i: usize, tag: u8| {
        let mut h = [0u8; 20];
        h[..8].copy_from_slice(&(i as u64).to_be_bytes());
        h[19] = tag;
        h
    };
    let picks = [n - 1, n, n + 1];
    // By row: items in id order, the picks under held hashes.
    let mut s = store();
    unstored_tables(&s);
    for &i in &picks {
        hold_row(&s, "tombstones", h(i, 1));
    }
    s.conn.execute_batch("BEGIN").unwrap();
    for i in 0..2 * n + 2 {
        s.conn
            .execute(
                "INSERT INTO unverified_items (id, network, key, source_id, sources, flags,
                     claims, first_at, last_at) VALUES (?1, 0, ?2, 0, 1, 0, NULL, 0, 0)",
                params![i as i64 + 1, &h(i, 1)[..]],
            )
            .unwrap();
    }
    // Candidates in id order too: the picks held, the middle one through
    // its truncated v2 hash alone.
    for i in 0..2 * n + 2 {
        let (hash, v2) = if i == n {
            let mut v = [8u8; 32];
            v[..20].copy_from_slice(&h(i, 1));
            (h(i, 4), Some(v))
        } else {
            (h(i, if picks.contains(&i) { 1 } else { 4 }), None)
        };
        s.conn
            .execute(
                "INSERT INTO import_candidates (id, hash, hash_v2, job, name, missing, privacy, at)
                     VALUES (?1, ?2, ?3, 1, CAST('c' AS BLOB), 6, 0, 0)",
                params![i as i64 + 1, &hash[..], v2.as_ref().map(|v| &v[..])],
            )
            .unwrap();
    }
    s.conn.execute_batch("COMMIT").unwrap();
    let swept = s
        .sweep_held_stored_by(true, true, &Default::default())
        .unwrap();
    assert_eq!(swept.unstored, 6);
    for i in [n - 2, n + 2] {
        assert_eq!(
            count(
                &s,
                &format!(
                    "SELECT count(*) FROM import_candidates WHERE id = {}",
                    i + 1
                )
            ),
            1
        );
    }
    for i in [n - 2, n + 2] {
        assert_eq!(
            count(
                &s,
                &format!("SELECT count(*) FROM unverified_items WHERE id = {}", i + 1)
            ),
            1
        );
    }
    // A floor-marked list's hashes, walked in chunks: the picks stored.
    let mut s = store();
    let l = list(&mut s, true);
    let listed: Vec<[u8; 20]> = (0..2 * n + 2).map(|i| h(i, 2)).collect();
    updated(&mut s, l, &listed);
    // Behind the floor's back: stored after the list.
    let ids: Vec<i64> = (0..2 * n + 2)
        .map(|i| stored(&s, if picks.contains(&i) { h(i, 2) } else { h(i, 3) }, None))
        .collect();
    let lists = super::floor::list_hashes(&s.conn).unwrap();
    let mut deleted = s
        .sweep_held_stored_by(false, false, &lists)
        .unwrap()
        .deleted;
    deleted.sort();
    let want: Vec<i64> = picks.iter().map(|&i| ids[i]).collect();
    assert_eq!(deleted, want);
    assert!(is_stored(&s, ids[n - 2]) && is_stored(&s, ids[n + 2]));
}

/// A hybrid info dict: its raw bytes, v1 hash and truncated v2 hash.
pub(crate) fn hybrid(name: &str) -> (Vec<u8>, [u8; 20], [u8; 20]) {
    use lodestar_bencode::{OwnedValue, to_vec};
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let leaf = OwnedValue::Dict(
        [(
            b"".to_vec(),
            OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(5)),
                    (b"pieces root".to_vec(), b(&[5; 32])),
                ]
                .into_iter()
                .collect(),
            ),
        )]
        .into_iter()
        .collect(),
    );
    let raw = to_vec(&OwnedValue::Dict(
        [
            (
                b"file tree".to_vec(),
                OwnedValue::Dict([(name.as_bytes().to_vec(), leaf)].into_iter().collect()),
            ),
            (b"length".to_vec(), OwnedValue::Int(5)),
            (b"meta version".to_vec(), OwnedValue::Int(2)),
            (b"name".to_vec(), b(name.as_bytes())),
            (b"piece length".to_vec(), OwnedValue::Int(16_384)),
            (b"pieces".to_vec(), b(&[0; 20])),
        ]
        .into_iter()
        .collect(),
    ));
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    let v1 = info.primary_hash().0;
    let v2 = info.v2.unwrap().truncated().0;
    assert_ne!(v1, v2);
    (raw, v1, v2)
}

/// An unverified item and an import candidate keyed by `key` alone.
pub(crate) fn keyed_by(s: &Store, key: [u8; 20]) -> i64 {
    s.conn
        .execute(
            "INSERT INTO unverified_items (network, key, source_id, sources, flags, claims,
                 first_at, last_at) VALUES (0, ?1, 0, 1, 0, NULL, 0, 0)",
            [&key[..]],
        )
        .unwrap();
    let id = s.conn.last_insert_rowid();
    s.conn
        .execute(
            "INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
                 VALUES (?1, 1, CAST('y' AS BLOB), 6, 0, 0)",
            [&key[..]],
        )
        .unwrap();
    id
}

pub(crate) fn held_under(s: &Store, h: [u8; 20]) -> bool {
    s.held_among(&[h]).unwrap()[0]
}

/// A hybrid whose v1 hash is held never comes in under its v2 hash: a
/// fetch (prepared or not) or a promotion of an item keyed by the v2 hash
/// is held before anything is stored, and the unverified items and import
/// candidates keyed by the v2 hash go in the same transaction. A
/// tombstone or quarantine row is copied to the v2 hash as it is (rule,
/// sealed name, times), a kept or adult hold included; a floor hash writes
/// no row for it. That holds whatever held the v1 hash: a tombstone, a
/// quarantine row (a kept one, an adult one), the floor or a floor-marked
/// list.
#[test]
fn a_held_hash_holds_its_hybrids_other_hash() {
    for (k, how) in ["tombstone", "quarantine", "kept", "adult", "floor", "list"]
        .into_iter()
        .enumerate()
    {
        for path in ["prepared", "torrents", "promote"] {
            let mut s = store();
            unstored_tables(&s);
            let (raw, x, y) = hybrid(&format!("h{k}{path}"));
            match how {
                "tombstone" => hold_row(&s, "tombstones", x),
                "quarantine" => hold_row(&s, "quarantine", x),
                "floor" => s.add_cs_hashes(&[x], 1, T).unwrap(),
                "kept" | "adult" => {
                    let rule = if how == "kept" {
                        "CS-0a"
                    } else {
                        "CS-5a+adult"
                    };
                    s.conn
                        .execute(
                            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                             VALUES (?1, ?2, x'0102', 7, 77)",
                            params![&x[..], rule],
                        )
                        .unwrap();
                }
                _ => {
                    let l = list(&mut s, true);
                    updated(&mut s, l, &[x]);
                }
            }
            let item = keyed_by(&s, y);
            // A row stored under the v2 hash alone (another record's).
            let mut only_y = [6u8; 32];
            only_y[..20].copy_from_slice(&y);
            s.conn
                .execute(
                    "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len,
                         piece_count, file_count, info_size, flags, discovered_at,
                         metadata_at, last_seen_at)
                     VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                    params![&[0xeeu8; 20][..], &only_y[..]],
                )
                .unwrap();
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            let p = s.preparer().prepare(&info, Some(&raw)).unwrap();
            let pt = PreparedTorrent {
                torrent: &p,
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: SourceId::new(0).unwrap(),
                verified: true,
            };
            let what = format!("{how} {path}");
            match path {
                "prepared" => {
                    let w = s
                        .write(&WriteBatch {
                            prepared: std::slice::from_ref(&pt),
                            ..WriteBatch::default()
                        })
                        .unwrap();
                    assert!(matches!(w.prepared[..], [Inserted::Held]), "{what}");
                }
                "torrents" => {
                    let w = s
                        .insert(&[crate::NewTorrent {
                            info: &info,
                            raw_info: Some(&raw),
                            discovered_at: 1,
                            metadata_at: 1,
                            extra_flags: 0,
                            source: SourceId::new(0).unwrap(),
                        }])
                        .unwrap();
                    assert!(matches!(w[..], [Inserted::Held]), "{what}");
                }
                _ => {
                    let got = s
                        .promote(
                            item,
                            &pt,
                            crate::SearchableCodes {
                                stage: 5,
                                newly: 10,
                                delay: 11,
                            },
                            T,
                        )
                        .unwrap();
                    assert_eq!(got, crate::unverified::Promoted::Held, "{what}");
                }
            }
            assert_eq!(count(&s, "SELECT count(*) FROM torrents"), 0, "{what}");
            assert_eq!(unstored_left(&s), (0, 0), "{what}");
            let row = |h: [u8; 20]| -> Vec<String> {
                let mut out = Vec::new();
                for sql in [
                    "SELECT rule || ' ' || at FROM tombstones WHERE hash = ?1",
                    "SELECT rule || ' ' || quote(sealed) || ' ' || at || ' ' || expires_at
                     FROM quarantine WHERE hash = ?1",
                ] {
                    let mut stmt = s.conn.prepare(sql).unwrap();
                    out.extend(
                        stmt.query_map([&h[..]], |r| r.get::<_, String>(0))
                            .unwrap()
                            .map(Result::unwrap),
                    );
                }
                out
            };
            if matches!(how, "floor" | "list") {
                // No row: the floor's own entries decide what it holds.
                assert!(row(y).is_empty(), "{what}");
            } else {
                assert!(held_under(&s, y), "{what}: the hold covers the v2 hash");
                assert_eq!(row(y), row(x), "{what}: copied as it is");
            }
        }
    }
}

/// A remote worker's hybrid isn't proof that its hashes are one
/// torrent's: a held result leaves the other hash's hold rows as they
/// were.
#[test]
fn a_remote_hybrid_extends_no_hold() {
    let mut s = store();
    unstored_tables(&s);
    let (raw, x, y) = hybrid("remote");
    hold_row(&s, "tombstones", x);
    keyed_by(&s, y);
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    let p = s.preparer().prepare(&info, Some(&raw)).unwrap();
    let pt = PreparedTorrent {
        torrent: &p,
        discovered_at: 1,
        metadata_at: 1,
        extra_flags: crate::flags::REMOTE_UNVERIFIED,
        source: SourceId::new(0).unwrap(),
        verified: true,
    };
    let w = s
        .write(&WriteBatch {
            prepared: std::slice::from_ref(&pt),
            prepared_by: &[3],
            ..WriteBatch::default()
        })
        .unwrap();
    assert!(matches!(w.prepared[..], [Inserted::Held]));
    assert!(!held_under(&s, y));
    assert_eq!(unstored_left(&s), (1, 1));
}

/// Nor through a promotion: a remote worker's hybrid, promoted under the
/// hash that isn't held, is held and extends nothing to that hash.
#[test]
fn a_remote_promotion_extends_no_hold() {
    let mut s = store();
    unstored_tables(&s);
    let (raw, x, y) = hybrid("remote.promotion");
    hold_row(&s, "tombstones", x);
    let item = keyed_by(&s, y);
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    let p = s.preparer().prepare(&info, Some(&raw)).unwrap();
    let pt = PreparedTorrent {
        torrent: &p,
        discovered_at: 1,
        metadata_at: 1,
        extra_flags: crate::flags::REMOTE_UNVERIFIED,
        source: SourceId::new(0).unwrap(),
        verified: true,
    };
    let codes = crate::SearchableCodes {
        stage: 5,
        newly: 10,
        delay: 11,
    };
    let got = s.promote_from(item, &pt, codes, T, 3, None, None).unwrap();
    assert_eq!(got, crate::unverified::Promoted::Held);
    assert_eq!(count(&s, "SELECT count(*) FROM torrents"), 0);
    assert!(!held_under(&s, y));
    // The candidate keyed by the other hash stays: nothing was extended.
    assert_eq!(count(&s, "SELECT count(*) FROM import_candidates"), 1);
}

/// A promotion judged by an engine behind the store's lists, or naming
/// none, has what it stores wait to be judged; one judged by a current
/// engine doesn't.
#[test]
fn a_promotion_judged_by_an_older_engine_waits() {
    let mut s = store();
    unstored_tables(&s);
    s.conn
        .execute(
            "INSERT INTO settings (key, value) VALUES (?1, 2)",
            [crate::LISTS_EPOCH_KEY],
        )
        .unwrap();
    let codes = crate::SearchableCodes {
        stage: 5,
        newly: 10,
        delay: 11,
    };
    for (name, epoch, waits) in [
        ("promoted.older", Some(1), true),
        ("promoted.unjudged", None, true),
        ("promoted.current", Some(2), false),
    ] {
        let (raw, x, _) = hybrid(name);
        // An item whose id came from the sequence, as an item's does.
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
                params![item, &x[..]],
            )
            .unwrap();
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let p = s.preparer().prepare(&info, Some(&raw)).unwrap();
        let pt = PreparedTorrent {
            torrent: &p,
            discovered_at: 1,
            metadata_at: 1,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
            verified: true,
        };
        let got = s.promote_from(item, &pt, codes, T, 0, epoch, None).unwrap();
        let crate::unverified::Promoted::Kept(id) = got else {
            panic!("{name}: {got:?}");
        };
        let flags = s.torrent_any(id).unwrap().unwrap().flags;
        assert_eq!(flags & crate::flags::LIST_PENDING != 0, waits, "{name}");
    }
    assert_eq!(s.list_pending_count().unwrap(), 2);
}

/// Two stores on one file, as the writer's and the API's connections.
fn two(dir: &std::path::Path) -> (Store, Store) {
    let path = dir.join("lodestar.db");
    let a = Store::open(&path, StoreConfig::default()).unwrap();
    let b = Store::open(&path, StoreConfig::default()).unwrap();
    (a, b)
}

/// `s`'s copy of what floor-marked lists hold, brought up to date in a
/// transaction of its own, and how many whole rebuilds that took.
fn synced(s: &Store) -> (std::collections::BTreeSet<[u8; 20]>, u64) {
    let before = super::floor::REBUILDS.with(std::cell::Cell::get);
    let tx = s.conn.unchecked_transaction().unwrap();
    super::floor::sync_lists(&tx).unwrap();
    let got = tx
        .prepare("SELECT hash FROM temp.floor_lists")
        .unwrap()
        .query_map([], |r| r.get::<_, Vec<u8>>(0))
        .unwrap()
        .map(|h| <[u8; 20]>::try_from(h.unwrap()).unwrap())
        .collect();
    tx.commit().unwrap();
    (
        got,
        super::floor::REBUILDS.with(std::cell::Cell::get) - before,
    )
}

/// A copy behind by changes that only added catches up by what they
/// added, without a rebuild, while their added hashes are kept; one
/// behind a change that took something away, or further behind than the
/// kept changes, is rebuilt. Either way it holds what the lists hold.
#[test]
fn a_copy_behind_only_additions_catches_up_by_them() {
    let dir = tempfile::tempdir().unwrap();
    let (mut a, b) = two(dir.path());
    let l = list(&mut a, true);
    let h = |i: u8| [i; 20];
    updated(&mut a, l, &[h(1)]);
    let truth = |a: &Store| super::floor::list_hashes(&a.conn).unwrap();
    assert_eq!(synced(&b), (truth(&a), 1), "first sync: whole");
    updated(&mut a, l, &[h(1), h(2)]);
    updated(&mut a, l, &[h(1), h(2), h(3)]);
    assert_eq!(synced(&b), (truth(&a), 0), "two additions behind");
    assert_eq!(synced(&b).1, 0, "current: nothing to do");
    // Switched off: what it held leaves the floor.
    a.set_subscription_enabled(l, false).unwrap();
    assert_eq!(synced(&b), (truth(&a), 1), "a removal: rebuilt");
    assert!(truth(&a).is_empty());
    // Switched on again: an addition.
    a.set_subscription_enabled(l, true).unwrap();
    assert_eq!(synced(&b), (truth(&a), 0));
    // Further behind than the kept changes.
    for i in 0..super::floor::LIST_DELTAS as u8 + 1 {
        let hs: Vec<[u8; 20]> = (1..=4 + i).map(h).collect();
        updated(&mut a, l, &hs);
    }
    assert_eq!(synced(&b), (truth(&a), 1), "too far behind: rebuilt");
    assert_eq!(
        count(&a, "SELECT count(*) FROM floor_lists_delta"),
        super::floor::LIST_DELTAS,
        "only the latest are kept"
    );
    // An addition too large to keep: rebuilt.
    let big: Vec<[u8; 20]> = (0..=super::floor::DELTA_MAX as u32)
        .map(|i| {
            let mut h = [0xaa; 20];
            h[..4].copy_from_slice(&i.to_be_bytes());
            h
        })
        .collect();
    synced(&b);
    updated(&mut a, l, &big);
    assert_eq!(synced(&b), (truth(&a), 1), "a large addition: rebuilt");
}

mod sync_props {
    use proptest::prelude::*;

    use super::*;

    #[derive(Debug, Clone)]
    enum Op {
        /// A new version of list 0 or 1: these hashes (from a few).
        Version(usize, Vec<u8>),
        Enabled(usize, bool),
        /// Settles list 0 or 1's pending removals, out of the floor or
        /// kept in it.
        Settle(usize, bool),
        Remove(usize),
        /// The second store's copy brought up to date.
        Sync,
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => (0..2usize, proptest::collection::vec(0..12u8, 0..6))
                .prop_map(|(l, hs)| Op::Version(l, hs)),
            1 => (0..2usize, any::<bool>()).prop_map(|(l, on)| Op::Enabled(l, on)),
            1 => (0..2usize, any::<bool>()).prop_map(|(l, r)| Op::Settle(l, r)),
            1 => (0..2usize).prop_map(Op::Remove),
            3 => Just(Op::Sync),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Over any sequence of changes, a copy brought up to date at any
        /// point holds exactly what the floor-marked lists hold.
        #[test]
        fn a_synced_copy_holds_what_the_lists_hold(ops in proptest::collection::vec(op(), 1..40)) {
            let dir = tempfile::tempdir().unwrap();
            let (mut a, b) = two(dir.path());
            let mut ids = [list(&mut a, true), 0];
            ids[1] = a
                .add_subscription(&NewSubscription {
                    url: "https://lists.invalid/floor-2",
                    name: "list",
                    kind: 0,
                    format: None,
                    action: 0,
                    floor: true,
                    interval_secs: 86_400,
                })
                .unwrap();
            for op in ops {
                match op {
                    Op::Version(l, hs) => {
                        if ids[l] != 0 {
                            let hs: Vec<[u8; 20]> = hs.iter().map(|i| [*i; 20]).collect();
                            updated(&mut a, ids[l], &hs);
                        }
                    }
                    Op::Enabled(l, on) => {
                        if ids[l] != 0 {
                            a.set_subscription_enabled(ids[l], on).unwrap();
                        }
                    }
                    Op::Settle(l, remove) => {
                        if ids[l] != 0 {
                            a.resolve_pending_floor(&FloorSource::List(ids[l]), None, remove, T)
                                .unwrap();
                        }
                    }
                    Op::Remove(l) => {
                        if ids[l] != 0 {
                            a.remove_subscription(ids[l]).unwrap();
                            ids[l] = 0;
                        }
                    }
                    Op::Sync => {
                        let truth = super::super::floor::list_hashes(&a.conn).unwrap();
                        prop_assert_eq!(synced(&b).0, truth);
                    }
                }
            }
            let truth = super::super::floor::list_hashes(&a.conn).unwrap();
            prop_assert_eq!(synced(&b).0, truth);
        }
    }
}

/// [`Store::held_any`] holds a hash for every kind of hold the start-up
/// sweep covers, and a hash paired with a held one, and nothing else.
#[test]
fn held_any_covers_every_hold_kind() {
    let h = |i: u8| [i; 20];
    for kind in ["floor", "list", "tombstone", "quarantine", "partner"] {
        let mut s = store();
        let held = h(1);
        match kind {
            "floor" => s.add_cs_hashes(&[held], 1, T).unwrap(),
            "list" => {
                let l = list(&mut s, true);
                updated(&mut s, l, &[held]);
            }
            "tombstone" => hold_row(&s, "tombstones", held),
            "quarantine" => hold_row(&s, "quarantine", held),
            _ => {
                hold_row(&s, "tombstones", h(9));
                s.conn
                    .execute(
                        "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                        params![&h(9)[..], &held[..]],
                    )
                    .unwrap();
            }
        }
        // A list that isn't floor-marked holds nothing here.
        let plain = list(&mut s, false);
        updated(&mut s, plain, &[h(3)]);
        assert_eq!(
            s.held_any(&[held, h(2), h(3)]).unwrap(),
            vec![true, false, false],
            "{kind}"
        );
    }
}
