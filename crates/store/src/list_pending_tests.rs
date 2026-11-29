//! What's stored under a hash a dropping list adds is put aside in the
//! list change's own transaction, and nothing serves it until today's
//! filter judges it: every path that adds to such a list does so (a
//! failure keeps neither change), a write judged by an engine older than
//! the store's lists is put aside too, and a judgment sets exactly the
//! marks it gives and serves the torrent again once the engine is current.

use rusqlite::params;

use crate::list_pending::FAIL_AFTER_HIDE;
use crate::{
    Filtered, NewSubscription, PreparedTorrent, Refiled, Refresh, SourceId, Store, StoreConfig,
    WriteBatch, flags,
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

fn list(s: &mut Store, kind: u8, floor: bool) -> i64 {
    let n: i64 = s
        .conn
        .query_row("SELECT count(*) FROM subscriptions", [], |r| r.get(0))
        .unwrap();
    let url = format!("https://lists.invalid/list{n}");
    s.add_subscription(&NewSubscription {
        url: &url,
        name: "list",
        kind,
        format: None,
        action: 4,
        floor,
        interval_secs: 86_400,
    })
    .unwrap()
}

fn packed(hashes: &[[u8; 20]]) -> Vec<u8> {
    hashes.iter().flatten().copied().collect()
}

fn updated(s: &mut Store, id: i64, hashes: &[[u8; 20]]) -> crate::Result<usize> {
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

/// Whether `id` waits to be judged: its bit, and its row, which agree.
fn waits(s: &Store, id: i64) -> bool {
    let bit = s.torrent_any(id).unwrap().unwrap().flags & flags::LIST_PENDING != 0;
    let row: bool = s
        .conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM list_pending WHERE id = ?1)",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bit, row, "the bit and the row agree");
    bit
}

fn reindexed(s: &Store) -> Vec<i64> {
    s.conn
        .prepare("SELECT torrent_id FROM reindex_log ORDER BY seq")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn a_dropping_list_puts_aside_what_it_adds_under_either_hash_form() {
    let mut s = store();
    let (x, y, z) = ([1; 20], [2; 20], [3; 20]);
    let a = stored(&s, x, None);
    let hybrid = stored(&s, [4; 20], Some(y));
    let other = stored(&s, z, None);
    let l = list(&mut s, 0, false);
    assert_eq!(s.lists_epoch().unwrap(), 0);
    updated(&mut s, l, &[x, y]).unwrap();
    assert!(waits(&s, a) && waits(&s, hybrid) && !waits(&s, other));
    assert_eq!(reindexed(&s), [a, hybrid], "logged for the indexer");
    assert_eq!(s.lists_epoch().unwrap(), 1);
    // Nothing serves them.
    assert!(s.torrent(a).unwrap().is_none() && s.torrent(hybrid).unwrap().is_none());
    assert!(s.torrent(other).unwrap().is_some());
    assert!(s.latest(10).unwrap().iter().all(|r| r.id == other));
    // A version that adds nothing moves nothing; one that drops a hash
    // leaves its torrent waiting to be judged.
    updated(&mut s, l, &[x]).unwrap();
    assert_eq!(s.lists_epoch().unwrap(), 1);
    assert!(waits(&s, hybrid));
    updated(&mut s, l, &[x, z]).unwrap();
    assert!(waits(&s, other));
    assert_eq!(s.lists_epoch().unwrap(), 2);
    assert_eq!(s.list_pending_after(0, 10).unwrap(), [a, hybrid, other]);
    // A row goes with its torrent.
    s.conn
        .execute("DELETE FROM torrents WHERE id = ?1", [a])
        .unwrap();
    assert_eq!(s.list_pending_count().unwrap(), 2);
}

#[test]
fn every_path_that_adds_to_a_dropping_list_puts_aside() {
    let mut s = store();
    let (x, y) = ([1; 20], [2; 20]);
    let a = stored(&s, x, None);
    let b = stored(&s, y, None);
    // A held version puts nothing aside until it's accepted.
    let l = list(&mut s, 0, false);
    held_back(&mut s, l, &[x]);
    assert!(!waits(&s, a));
    assert!(s.resolve_held(l, true, T).unwrap());
    assert!(waits(&s, a));
    // A list switched off and on again: what it holds.
    let m = list(&mut s, 0, false);
    s.set_subscription_enabled(m, false).unwrap();
    updated(&mut s, m, &[y]).unwrap();
    assert!(!waits(&s, b), "a list that's off adds nothing");
    s.set_subscription_enabled(m, true).unwrap();
    assert!(waits(&s, b));
    // Neither an IP list nor a floor list puts anything aside (the floor
    // deletes instead).
    let c = stored(&s, [5; 20], None);
    let ip = list(&mut s, 1, false);
    updated(&mut s, ip, &[[5; 20]]).unwrap();
    assert!(!waits(&s, c));
    let f = list(&mut s, 0, true);
    let before = s.lists_epoch().unwrap();
    updated(&mut s, f, &[[5; 20]]).unwrap();
    assert!(s.torrent_any(c).unwrap().is_none(), "the floor deletes it");
    assert_eq!(s.lists_epoch().unwrap(), before);
}

#[test]
fn a_failed_list_change_keeps_neither_change() {
    let mut s = store();
    let x = [1; 20];
    let a = stored(&s, x, None);
    let l = list(&mut s, 0, false);
    FAIL_AFTER_HIDE.with(|f| f.set(true));
    let r = updated(&mut s, l, &[x]);
    FAIL_AFTER_HIDE.with(|f| f.set(false));
    assert!(r.is_err());
    assert!(!waits(&s, a));
    assert_eq!(s.subscription_data(l, false).unwrap(), None);
    assert_eq!(s.lists_epoch().unwrap(), 0);
    assert!(reindexed(&s).is_empty());
}

fn prepared(s: &Store, name: &str) -> crate::Prepared {
    use lodestar_bencode::{OwnedValue, to_vec};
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
    s.preparer().prepare(&info, Some(&raw)).unwrap()
}

fn write(s: &mut Store, name: &str, lists_epoch: Option<i64>) -> i64 {
    let p = prepared(s, name);
    let w = s
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &p,
                discovered_at: T,
                metadata_at: T,
                extra_flags: 0,
                source: SourceId::new(0).unwrap(),
                verified: true,
            }],
            lists_epoch,
            ..WriteBatch::default()
        })
        .unwrap();
    w.prepared[0].stored().unwrap()
}

#[test]
fn a_write_judged_by_an_older_engine_is_put_aside() {
    let mut s = store();
    // Before any list change, no write waits.
    let first = write(&mut s, "first", None);
    assert!(!waits(&s, first));
    let l = list(&mut s, 0, false);
    updated(&mut s, l, &[[1; 20]]).unwrap();
    assert_eq!(s.lists_epoch().unwrap(), 1);
    let older = write(&mut s, "older", Some(0));
    let unjudged = write(&mut s, "unjudged", None);
    let current = write(&mut s, "current", Some(1));
    assert!(waits(&s, older) && waits(&s, unjudged));
    assert!(!waits(&s, current));
}

fn refiled<'a>(id: i64, hashes: &'a [[u8; 20]], fl: i64) -> Refiled<'a> {
    Refiled {
        id,
        filtered: Filtered {
            hashes,
            rule: "U-1",
            action: 1,
            held: None,
            sealed: None,
            evidence: &[],
            at: T,
            expires_at: T,
            adult_hold: false,
        },
        flags: fl,
    }
}

fn hits(s: &Store) -> i64 {
    s.conn
        .query_row("SELECT count(*) FROM filter_hits", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_judgment_sets_exactly_its_marks_and_serves_once_current() {
    let mut s = store();
    let x = [1; 20];
    let a = stored(&s, x, None);
    s.conn
        .execute(
            "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
            params![a, flags::HIDDEN | flags::DEMOTED],
        )
        .unwrap();
    let l = list(&mut s, 0, false);
    updated(&mut s, l, &[x]).unwrap();
    let generation = s.class_gen().unwrap();
    let flags_of = |s: &Store| s.torrent_any(a).unwrap().unwrap().flags;
    // An engine behind the store's lists: the marks follow its verdict,
    // but the torrent keeps waiting.
    s.set_rejudged_at(generation, 0, &[], &[a])
        .unwrap()
        .unwrap();
    assert_eq!(
        flags_of(&s) & (flags::HIDDEN | flags::DEMOTED),
        0,
        "cleared"
    );
    assert!(waits(&s, a));
    assert_eq!(hits(&s), 0);
    // A current one: exactly the mark it gives, a hit for it, served.
    let hs = [x];
    s.set_rejudged_at(generation, 1, &[refiled(a, &hs, flags::FLAGGED)], &[a])
        .unwrap()
        .unwrap();
    assert_eq!(
        flags_of(&s) & (flags::HIDDEN | flags::DEMOTED | flags::FLAGGED),
        flags::FLAGGED
    );
    assert!(!waits(&s, a));
    assert!(s.torrent(a).unwrap().is_some());
    assert_eq!(hits(&s), 1);
    // The same verdict again writes no hit.
    s.set_rejudged_at(generation, 1, &[refiled(a, &hs, flags::FLAGGED)], &[a])
        .unwrap()
        .unwrap();
    assert_eq!(hits(&s), 1);
    // A moved generation writes nothing; a bit that isn't a mark is
    // refused.
    assert!(
        s.set_rejudged_at(generation + 1, 1, &[], &[a])
            .unwrap()
            .is_none()
    );
    assert!(
        s.set_rejudged_at(generation, 1, &[refiled(a, &hs, flags::PRIVATE)], &[a])
            .is_err()
    );
    assert_eq!(flags_of(&s) & flags::FLAGGED, flags::FLAGGED);
}

#[test]
fn kept_marks_are_only_added_to() {
    let mut s = store();
    let a = stored(&s, [1; 20], None);
    s.conn
        .execute(
            "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
            params![a, flags::HIDDEN | flags::MARKS_KEPT],
        )
        .unwrap();
    let generation = s.class_gen().unwrap();
    let flags_of = |s: &Store| s.torrent_any(a).unwrap().unwrap().flags;
    // No rule gives it a mark today: the kept one stays.
    s.set_rejudged_at(generation, 0, &[], &[a])
        .unwrap()
        .unwrap();
    assert_ne!(flags_of(&s) & flags::HIDDEN, 0);
    // A mark a current rule gives is added beside it.
    let hs = [[1; 20]];
    s.set_rejudged_at(generation, 0, &[refiled(a, &hs, flags::FLAGGED)], &[a])
        .unwrap()
        .unwrap();
    assert_eq!(
        flags_of(&s) & (flags::HIDDEN | flags::FLAGGED),
        flags::HIDDEN | flags::FLAGGED
    );
}
