//! X-import-verify-refetch: which stored rows still want their verified
//! metadata ([`lodestar_store::wanted`]), and the verify feeder's walk
//! over them.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_store::unverified::{Network, NewUnverified};
use lodestar_store::wanted::Walk;
use lodestar_store::{
    NewTorrent, PreparedTorrent, SourceId, Store, StoreConfig, WriteBatch, flags,
};

const DHT: SourceId = SourceId::new(0).unwrap();
const T: i64 = 1_700_000_000;

fn raw(name: &str) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(5)),
            (b"name".to_vec(), b(name.as_bytes())),
            (b"piece length".to_vec(), OwnedValue::Int(16_384)),
            (b"pieces".to_vec(), b(&[0; 20])),
        ]
        .into_iter()
        .collect(),
    ))
}

fn mem() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

/// Stores `name` as a legacy import (no info dict, `info_size` 0) with
/// `extra` flags, or as a network fetch when `extra` has no `IMPORTED`.
/// Returns its id and hash.
fn put(store: &mut Store, name: &str, extra: i64) -> (i64, InfoHash) {
    let bytes = raw(name);
    let mut info = Info::parse(&bytes).unwrap();
    let imported = extra & flags::IMPORTED != 0;
    if imported {
        info.info_size = 0;
    }
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: (!imported).then_some(&bytes[..]),
            discovered_at: T,
            metadata_at: T,
            extra_flags: extra,
            source: DHT,
        }])
        .unwrap();
    let key = info.v1.unwrap();
    (store.find(&key).unwrap().unwrap(), key)
}

/// Delivers `name`'s verified dict, as a local fetch does.
fn verify(store: &mut Store, name: &str) {
    let bytes = raw(name);
    let info = Info::parse(&bytes).unwrap();
    let p = store.preparer().prepare(&info, Some(&bytes)).unwrap();
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &p,
                discovered_at: T,
                metadata_at: T,
                extra_flags: 0,
                source: DHT,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
}

fn all_wanted(store: &Store) -> Vec<i64> {
    let b = store.wanted_between(0, 1_000).unwrap();
    b.rows.iter().map(|r| r.0).collect()
}

#[test]
fn only_imports_that_can_be_looked_up_and_are_unverified_are_wanted() {
    let mut store = mem();
    let (complete, ck) = put(&mut store, "Complete", flags::IMPORTED);
    let (partial, _) = put(
        &mut store,
        "Partial",
        flags::IMPORTED | flags::FILES_PARTIAL,
    );
    let (network, _) = put(&mut store, "Network", 0);
    let (private, _) = put(&mut store, "Private", flags::IMPORTED | flags::PRIVATE);
    let (source, _) = put(
        &mut store,
        "Source",
        flags::IMPORTED | flags::PRIVATE_SOURCE,
    );
    // A private source reported the hash before it was imported: the item
    // stays beside the import and keeps the key private.
    let claimed_key = Info::parse(&raw("Claimed")).unwrap().v1.unwrap();
    let feed = store.register_source("feed", "1", T).unwrap();
    let claims = lodestar_store::claims::Claims {
        name: Some("Claimed".into()),
        size: Some(5),
        files: vec![],
        trackers: vec![],
        ids: vec![],
        description: None,
        publisher: None,
        provenance: lodestar_store::claims::Provenance {
            external_ref: None,
            published_at: None,
            confidence: lodestar_store::claims::Confidence::Medium,
        },
        adult: None,
        details: None,
    };
    store
        .put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &claimed_key.0,
            source: feed,
            private_source: true,
            claims: Some(&claims),
            at: T,
        }])
        .unwrap();
    let (claimed, _) = put(&mut store, "Claimed", flags::IMPORTED);
    assert!(
        store
            .unverified(Network::Bt, &claimed_key.0)
            .unwrap()
            .is_some()
    );

    // A partial file list wants a dict whatever its quality reads: one
    // with a dict's size, and a crawler backfill row that isn't an import.
    let (sized, _) = {
        let bytes = raw("Sized");
        let mut info = Info::parse(&bytes).unwrap();
        info.files.clear();
        store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: T,
                metadata_at: T,
                extra_flags: flags::IMPORTED | flags::FILES_PARTIAL,
                source: DHT,
            }])
            .unwrap();
        let k = info.v1.unwrap();
        (store.find(&k).unwrap().unwrap(), k)
    };
    let (backfill, _) = put(
        &mut store,
        "Backfill",
        flags::FILES_PARTIAL | flags::BACKFILL,
    );

    assert_eq!(all_wanted(&store), [complete, partial, sized, backfill]);
    assert_eq!(store.is_wanted(complete).unwrap().map(|w| w.key), Some(ck));
    for id in [network, private, source, claimed, 9_999] {
        assert_eq!(store.is_wanted(id).unwrap(), None, "{id}");
    }
    // A verified dict takes it out by itself.
    verify(&mut store, "Complete");
    assert_eq!(store.is_wanted(complete).unwrap(), None);
    assert_eq!(all_wanted(&store), [partial, sized, backfill]);
}

#[test]
fn the_walk_reads_a_bounded_window_and_says_where_to_go_on() {
    let mut store = mem();
    let ids: Vec<i64> = (0..10)
        .map(|i| put(&mut store, &format!("T{i}"), flags::IMPORTED).0)
        .collect();
    // Every other one verified: the window still covers four ids.
    for i in (0..10).step_by(2) {
        verify(&mut store, &format!("T{i}"));
    }
    let b = store.wanted_between(ids[0] - 1, 4).unwrap();
    assert_eq!(b.max_id, ids[9]);
    assert_eq!(b.next, ids[3]);
    assert_eq!(
        b.rows.iter().map(|r| r.0).collect::<Vec<_>>(),
        [ids[1], ids[3]]
    );
    let b = store.wanted_between(b.next, 100).unwrap();
    assert_eq!(b.next, ids[9], "stops at the highest id");
    assert_eq!(
        b.rows.iter().map(|r| r.0).collect::<Vec<_>>(),
        [ids[5], ids[7], ids[9]]
    );
    let b = store.wanted_between(b.next, 100).unwrap();
    assert!(b.rows.is_empty());
    assert_eq!(b.next, ids[9], "the end: nothing past it");
}

#[test]
fn the_walk_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    {
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        assert_eq!(store.verify_walk().unwrap(), Walk::default());
        store
            .set_verify_walk(Walk {
                cursor: 42,
                pass_started: T,
                rest_until: T + 9,
            })
            .unwrap();
    }
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    assert_eq!(
        store.verify_walk().unwrap(),
        Walk {
            cursor: 42,
            pass_started: T,
            rest_until: T + 9,
        }
    );
}

/// Stores a hybrid legacy import of `name` (v1 and v2 hashes), with
/// `extra` flags; its id, primary hash and truncated v2 hash.
fn put_hybrid(store: &mut Store, name: &str, v2: u8, extra: i64) -> (i64, InfoHash, [u8; 20]) {
    let mut info = Info::parse(&raw(name)).unwrap();
    info.info_size = 0;
    info.v2 = Some(lodestar_metainfo::InfoHashV2([v2; 32]));
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: T,
            metadata_at: T,
            extra_flags: flags::IMPORTED | extra,
            source: DHT,
        }])
        .unwrap();
    let key = info.v1.unwrap();
    (store.find(&key).unwrap().unwrap(), key, [v2; 20])
}

/// Both reads, the walk's and the point check, agree a row isn't wanted.
fn excluded(store: &Store, id: i64) {
    assert_eq!(store.is_wanted(id).unwrap(), None, "{id}: is_wanted");
    assert!(!all_wanted(store).contains(&id), "{id}: the walk");
}

/// The review's case (B1): every exclusion of the live gate, under either
/// of a hybrid's hashes, for both reads. A tombstone or quarantine row
/// beside a stored row (before the next held sweep) keeps it out too.
#[test]
fn every_privacy_and_hold_exclusion_holds_for_both_reads() {
    let mut store = mem();
    // A private source's item under the truncated v2 hash only.
    let feed = store.register_source("feed", "1", T).unwrap();
    let claims = lodestar_store::claims::Claims {
        name: Some("Claimed".into()),
        size: Some(5),
        files: vec![],
        trackers: vec![],
        ids: vec![],
        description: None,
        publisher: None,
        provenance: lodestar_store::claims::Provenance {
            external_ref: None,
            published_at: None,
            confidence: lodestar_store::claims::Confidence::Medium,
        },
        adult: None,
        details: None,
    };
    store
        .put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &[0x22; 20],
            source: feed,
            private_source: true,
            claims: Some(&claims),
            at: T,
        }])
        .unwrap();
    let (by_v2_item, _, _) = put_hybrid(&mut store, "V2 Item", 0x22, 0);
    let (remote, _, _) = put_hybrid(&mut store, "Remote", 0x33, 0);
    store
        .connection()
        .execute(
            "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
            lodestar_store::rusqlite::params![remote, flags::REMOTE_UNVERIFIED],
        )
        .unwrap();
    let (tomb_v1, tk, _) = put_hybrid(&mut store, "Tomb V1", 0x44, 0);
    let (tomb_v2, _, tv2) = put_hybrid(&mut store, "Tomb V2", 0x55, 0);
    let (quar_v1, qk, _) = put_hybrid(&mut store, "Quar V1", 0x66, 0);
    let (quar_v2, _, qv2) = put_hybrid(&mut store, "Quar V2", 0x77, 0);
    let (kept, kk, kv2) = put_hybrid(&mut store, "Kept", 0x88, 0);
    let c = store.connection();
    for h in [&tk.0, &tv2] {
        c.execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-1a', ?2)",
            lodestar_store::rusqlite::params![&h[..], T],
        )
        .unwrap();
    }
    for h in [&qk.0, &qv2] {
        c.execute(
            "INSERT INTO quarantine (hash, rule, at, expires_at) VALUES (?1, 'U-1', ?2, ?3)",
            lodestar_store::rusqlite::params![&h[..], T, T + 86_400],
        )
        .unwrap();
    }
    for id in [by_v2_item, remote, tomb_v1, tomb_v2, quar_v1, quar_v2] {
        excluded(&store, id);
    }
    // The hybrid with none of these is wanted by both, which give its v2
    // hash too, for the caller's floor and hold checks.
    let w = lodestar_store::wanted::Wanted {
        key: kk,
        v2: Some(kv2),
    };
    assert_eq!(store.is_wanted(kept).unwrap(), Some(w));
    assert_eq!(all_wanted(&store), [kept]);
    assert_eq!(store.wanted_between(0, 1_000).unwrap().rows, [(kept, w)]);
}
