//! Nothing stays stored under a floor hash: every path that adds to the
//! floor deletes the stored torrents under what it adds, in its own
//! transaction (a failure keeps neither change), the start-up sweep
//! deletes whatever is stored under any held hash on every start, and a
//! write judged before the floor grew is refused.

use rusqlite::params;

use crate::{
    CORE_EPOCH_KEY, CORE_JUDGED_KEY, CorePass, FAIL_AFTER_DELETE, FloorSource, Inserted,
    NewSubscription, PreparedTorrent, Refresh, SourceId, Store, StoreConfig, WriteBatch,
};

const T: i64 = 1_700_000_000;

fn store() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

/// Stores a torrent under `v1`, and for a hybrid under `v2` as well (its
/// truncated v2 hash). Returns its id.
fn stored(s: &Store, v1: [u8; 20], v2: Option<[u8; 20]>) -> i64 {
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

fn is_stored(s: &Store, id: i64) -> bool {
    s.conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM torrents WHERE id = ?1)",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

/// The torrents logged for the search indexer.
fn reindexed(s: &Store) -> Vec<i64> {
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

fn list(s: &mut Store, floor: bool) -> i64 {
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

fn updated(s: &mut Store, id: i64, hashes: &[[u8; 20]]) {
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

fn failing<R>(f: impl FnOnce() -> R) -> R {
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
    // Stored by a path that doesn't judge (an older build, say).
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

fn hold_row(s: &Store, table: &str, h: [u8; 20]) {
    let sql = if table == "tombstones" {
        "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'P-1', 1)".to_owned()
    } else {
        "INSERT INTO quarantine (hash, rule, sealed, at, expires_at) VALUES (?1, 'P-1', NULL, 1, 99)"
            .to_owned()
    };
    s.conn.execute(&sql, [&h[..]]).unwrap();
}

/// Stores one torrent under each kind of held hash, plus one that isn't
/// held, behind the floor's back (as a restored copy would hold them).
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
    for extra in [0, 20] {
        let mut s = store();
        let (held, free) = held_everywhere(&mut s);
        // Held hashes nothing is stored under: with no more torrents, the
        // stored side is the smaller one...
        let unstored: Vec<[u8; 20]> = (0..10u8).map(|i| [200 + i; 20]).collect();
        s.add_cs_hashes(&unstored, 1, T).unwrap();
        // ...and with these unheld torrents, the bigger one.
        for i in 0..extra {
            stored(&s, [100 + i; 20], None);
        }
        let swept = s.sweep_floor_stored().unwrap();
        assert_eq!(swept.by_torrent, extra == 0, "{extra}");
        let mut deleted = swept.deleted;
        deleted.sort();
        assert_eq!(deleted, held);
        assert!(is_stored(&s, free));
        // The next start finds nothing more...
        assert!(s.sweep_floor_stored().unwrap().deleted.is_empty());
        // ...until a copy brings one back.
        let back = stored(&s, [3; 20], None);
        assert_eq!(s.sweep_floor_stored().unwrap().deleted, [back]);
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
    let e = s.add_exception("CS-3a", 0, b"x").unwrap();
    assert_eq!(s.core_rejudge_due(2).unwrap(), None);
    assert!(s.remove_exception(e).unwrap());
    assert!(s.core_rejudge_due(2).unwrap().is_some());
    s.finish_core_rejudge(2).unwrap();
    let a = s.add_allow("name:x").unwrap();
    assert!(s.remove_allow(a).unwrap());
    assert!(s.core_rejudge_due(2).unwrap().is_some());
    s.finish_core_rejudge(2).unwrap();
    // Nothing removed: nothing due.
    assert!(!s.remove_allow(a).unwrap());
    assert_eq!(s.core_rejudge_due(2).unwrap(), None);
}
