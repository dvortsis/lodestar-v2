//! X-import-verify-refetch, item 3: a remote worker's partial upgrade
//! leaves an import with `REMOTE_UNVERIFIED` and a quality that reads
//! verified. A dict verified here replaces it; a remote worker's record
//! never does. Only `REMOTE_UNVERIFIED` is dropped: every other privacy
//! bit and the sticky-private restriction stay, and the row's marks are
//! the new verdict's.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_store::import::{Privacy, Verification};
use lodestar_store::{
    NewTorrent, PreparedTorrent, SourceId, Store, StoreConfig, WriteBatch, flags,
};

const DHT: SourceId = SourceId::new(0).unwrap();
const T: i64 = 1_700_000_000;
const WORKER: u32 = 7;

fn raw(name: &str, private: bool) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let mut e: Vec<(Vec<u8>, OwnedValue)> = vec![
        (b"length".to_vec(), OwnedValue::Int(5)),
        (b"name".to_vec(), b(name.as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(16_384)),
        (b"pieces".to_vec(), b(&[0; 20])),
    ];
    if private {
        e.push((b"private".to_vec(), OwnedValue::Int(1)));
    }
    to_vec(&OwnedValue::Dict(e.into_iter().collect()))
}

/// The real torrent's dict, and its key.
fn real() -> (Vec<u8>, InfoHash) {
    let r = raw("Real.Name", false);
    let key = Info::parse(&r).unwrap().v1.unwrap();
    (r, key)
}

/// `name`'s metadata under `key`: what an import or a worker says.
fn claimed(name: &str, key: InfoHash, private: bool) -> Info {
    let mut i = Info::parse(&raw(name, private)).unwrap();
    i.v1 = Some(key);
    i
}

fn mem() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

/// A legacy partial import under `key`, with `extra` flags; its id.
fn partial_import(store: &mut Store, key: InfoHash, extra: i64) -> i64 {
    let mut info = claimed("Imported.Text", key, false);
    info.files.clear();
    info.info_size = 0;
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: T,
            metadata_at: T,
            extra_flags: flags::IMPORTED | flags::FILES_PARTIAL | extra,
            source: DHT,
        }])
        .unwrap();
    store.find(&key).unwrap().unwrap()
}

/// A remote worker's record of `info`, committed with `extra` flags.
fn remote(store: &mut Store, info: &Info, extra: i64) {
    let p = store.preparer().prepare(info, None).unwrap();
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &p,
                discovered_at: T + 5,
                metadata_at: T + 5,
                extra_flags: flags::REMOTE_UNVERIFIED | extra,
                source: DHT,
                verified: true,
            }],
            prepared_by: &[WORKER],
            ..WriteBatch::default()
        })
        .unwrap();
}

/// This node's own fetch of the real dict, with the verdict's `marks`.
fn local(store: &mut Store, marks: i64) {
    let (r, _) = real();
    let info = Info::parse(&r).unwrap();
    let p = store.preparer().prepare(&info, Some(&r)).unwrap();
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &p,
                discovered_at: T + 10,
                metadata_at: T + 10,
                extra_flags: marks,
                source: DHT,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
}

fn verification(store: &Store, id: i64) -> Verification {
    store.import_quality(id).unwrap().unwrap().verification
}

/// The state item 3 found: the worker's upgrade wrote quality verified,
/// and the row keeps `REMOTE_UNVERIFIED` and the worker's attribution.
fn remote_upgraded(store: &mut Store, extra: i64, worker_private: bool) -> i64 {
    let (_, key) = real();
    let id = partial_import(store, key, extra);
    remote(
        store,
        &claimed("Worker.Name", key, worker_private),
        extra & flags::PRIVATE_SOURCE,
    );
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Worker.Name");
    assert_ne!(row.flags & flags::REMOTE_UNVERIFIED, 0);
    assert_eq!(row.flags & flags::FILES_PARTIAL, 0);
    assert_eq!(verification(store, id), Verification::Verified);
    assert_eq!(store.torrent_worker(id).unwrap(), Some(WORKER));
    id
}

#[test]
fn only_a_dict_verified_here_replaces_a_workers_upgrade() {
    let mut store = mem();
    let id = remote_upgraded(&mut store, 0, false);
    // Another worker's word changes nothing.
    let (_, key) = real();
    remote(&mut store, &claimed("Other.Worker", key, false), 0);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Worker.Name");
    assert_ne!(row.flags & flags::REMOTE_UNVERIFIED, 0);
    assert_eq!(store.torrent_worker(id).unwrap(), Some(WORKER));

    local(&mut store, 0);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Real.Name");
    assert_eq!(row.flags & flags::REMOTE_UNVERIFIED, 0, "settled here");
    assert_ne!(row.flags & flags::IMPORTED, 0, "provenance stays");
    assert_eq!(verification(&store, id), Verification::Verified);
    assert_eq!(
        store.torrent_worker(id).unwrap(),
        None,
        "the columns are this node's, not the worker's"
    );
}

#[test]
fn every_other_privacy_bit_and_sticky_private_stay() {
    // A private source's import, and a worker that said BEP 27 private:
    // the real dict is public, but neither restriction is lifted.
    let mut store = mem();
    let id = remote_upgraded(&mut store, flags::PRIVATE_SOURCE, true);
    let before = store.torrent(id).unwrap().unwrap().flags;
    assert_ne!(before & flags::PRIVATE_SOURCE, 0);
    assert_ne!(before & flags::PRIVATE, 0);
    // Found here by a private source too: a public find would lift
    // `PRIVATE_SOURCE` before any upgrade (`make_public`), as it always
    // has. The upgrade itself keeps it.
    local(&mut store, flags::PRIVATE_SOURCE);
    let after = store.torrent(id).unwrap().unwrap().flags;
    assert_eq!(after & flags::REMOTE_UNVERIFIED, 0);
    assert_eq!(
        after & (flags::PRIVATE | flags::PRIVATE_SOURCE),
        flags::PRIVATE | flags::PRIVATE_SOURCE
    );
    assert_eq!(
        store.import_quality(id).unwrap().unwrap().privacy,
        Privacy::Private
    );

    // A private import (sticky, IMP-1) stays private too.
    let mut store = mem();
    let id = remote_upgraded(&mut store, flags::PRIVATE, false);
    local(&mut store, 0);
    let row = store.torrent(id).unwrap().unwrap();
    assert_ne!(row.flags & flags::PRIVATE, 0);
    assert_eq!(row.flags & flags::REMOTE_UNVERIFIED, 0);
}

#[test]
fn the_upgraded_row_carries_the_new_verdicts_marks_only() {
    let mut store = mem();
    let (_, key) = real();
    let id = partial_import(&mut store, key, 0);
    // The worker's record was judged by its own text and marked.
    remote(
        &mut store,
        &claimed("Worker.Name", key, false),
        flags::HIDDEN,
    );
    assert_ne!(store.torrent(id).unwrap().unwrap().flags & flags::HIDDEN, 0);
    local(&mut store, flags::FLAGGED);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Real.Name");
    assert_eq!(
        row.flags & flags::HIDDEN,
        0,
        "the worker's text's mark is gone"
    );
    assert_ne!(row.flags & flags::FLAGGED, 0, "the real dict's verdict");
}

// An upgrade requires the dict's hashes to include the row's own, and a
// v2 hash the row carries is the dict's or isn't kept (the runner's
// review of #1563).

/// A hybrid dict (v1 and v2) named `name`, and its hashes: v1, truncated
/// v2 and the full v2.
fn hybrid(name: &str) -> (Vec<u8>, InfoHash, [u8; 20], [u8; 32]) {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let dict = |e: Vec<(&[u8], OwnedValue)>| {
        OwnedValue::Dict(e.into_iter().map(|(k, v)| (k.to_vec(), v)).collect())
    };
    let leaf = dict(vec![
        (b"length", OwnedValue::Int(100)),
        (b"pieces root", b(&[5; 32])),
    ]);
    let tree = dict(vec![(name.as_bytes(), dict(vec![(b"", leaf)]))]);
    let raw = to_vec(&dict(vec![
        (b"file tree", tree),
        (b"length", OwnedValue::Int(100)),
        (b"meta version", OwnedValue::Int(2)),
        (b"name", b(name.as_bytes())),
        (b"piece length", OwnedValue::Int(16_384)),
        (b"pieces", b(&[9; 20])),
    ]));
    let info = Info::parse(&raw).unwrap();
    let v2 = info.v2.unwrap();
    (raw, info.v1.unwrap(), v2.truncated().0, v2.0)
}

/// Commits `raw` as this node's own fetch, with no marks.
fn local_dict(store: &mut Store, raw: &[u8]) {
    let info = Info::parse(raw).unwrap();
    let p = store.preparer().prepare(&info, Some(raw)).unwrap();
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &p,
                discovered_at: T + 10,
                metadata_at: T + 10,
                extra_flags: 0,
                source: DHT,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
}

/// The row's flags, read past `torrent`'s hiding of a pending row.
fn flags_of(store: &Store, id: i64) -> i64 {
    store
        .connection()
        .query_row("SELECT flags FROM torrents WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap()
}

fn v2_of(store: &Store, id: i64) -> Option<Vec<u8>> {
    store
        .connection()
        .query_row(
            "SELECT info_hash_v2 FROM torrents WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

/// The review's first case: a worker's record for import H1 carries the
/// v2 of an unrelated hybrid D'. This node's own fetch of D' finds H1 by
/// that v2; it isn't H1's dict, so H1 keeps what it had, loses the claim,
/// and D' is stored as its own torrent.
#[test]
fn a_dict_reaching_a_row_by_a_claimed_v2_is_stored_as_its_own() {
    let mut store = mem();
    let (_, key) = real();
    let id = partial_import(&mut store, key, 0);
    let (d_raw, d_v1, d_trunc, d_v2) = hybrid("Other Torrent");
    let mut worker = claimed("Worker.Name", key, false);
    worker.v2 = Some(lodestar_metainfo::InfoHashV2(d_v2));
    remote(&mut store, &worker, 0);
    assert_eq!(v2_of(&store, id), Some(d_v2.to_vec()), "the worker's word");
    let marks = flags::V2 | flags::HYBRID;
    assert_ne!(flags_of(&store, id) & flags::V2, 0, "marked v2");

    local_dict(&mut store, &d_raw);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Worker.Name", "H1 isn't rewritten");
    assert_ne!(row.flags & flags::REMOTE_UNVERIFIED, 0, "nor settled");
    assert_eq!(v2_of(&store, id), None, "the claim D' disproves is gone");
    // With its v2 marks: a v1 torrent again, so its magnet names its v1
    // hash and its search doc carries neither `v2` nor `hybrid` (both read
    // these two columns).
    assert_eq!(row.flags & marks, 0);
    assert_eq!(row.info_hash_v2, None);
    let d = store.find(&d_v1).unwrap().expect("D' stored as its own");
    assert_ne!(d, id);
    assert_eq!(store.torrent(d).unwrap().unwrap().name, "Other Torrent");
    assert_eq!(store.find(&InfoHash(d_trunc)).unwrap(), Some(d));
}

/// The review's second case: a v2 a worker wrote doesn't survive this
/// node's upgrade of the row: the row takes the dict's own (none, for a
/// v1 dict), so it never carries a swarm hash nothing here verified.
#[test]
fn a_workers_v2_gives_way_to_the_dict_verified_here() {
    let mut store = mem();
    let (raw, key) = real();
    let id = partial_import(&mut store, key, 0);
    let mut worker = claimed("Worker.Name", key, false);
    worker.v2 = Some(lodestar_metainfo::InfoHashV2([0x7e; 32]));
    remote(&mut store, &worker, 0);
    assert!(v2_of(&store, id).is_some());

    local_dict(&mut store, &raw);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Real.Name");
    assert_eq!(row.flags & flags::REMOTE_UNVERIFIED, 0);
    assert_eq!(v2_of(&store, id), None, "the dict's own: none");
    assert_eq!(store.find(&InfoHash([0x7e; 20])).unwrap(), None);
}

/// An import's own v2 claim that isn't the dict's: the dict verified
/// here, under the row's own key, disproves it, so the row is upgraded
/// with the dict's v2 (none, for a v1 dict) and isn't wanted again. One
/// that is the dict's is kept. A v2 this node vouched for that differs
/// blocks the upgrade.
#[test]
fn an_imports_v2_claim_gives_way_to_the_dict_and_a_vouched_one_does_not() {
    // A v1 dict for a row whose import claimed a v2: upgraded, v2 gone.
    let mut store = mem();
    let (raw, key) = real();
    let mut info = claimed("Imported.Text", key, false);
    info.files.clear();
    info.info_size = 0;
    info.v2 = Some(lodestar_metainfo::InfoHashV2([0x6d; 32]));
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
    let id = store.find(&key).unwrap().unwrap();
    assert!(store.is_wanted(id).unwrap().is_some());
    local_dict(&mut store, &raw);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Real.Name");
    assert_eq!(row.flags & flags::FILES_PARTIAL, 0, "upgraded");
    assert_eq!(row.flags & (flags::V2 | flags::HYBRID), 0);
    assert_eq!(v2_of(&store, id), None);
    assert_eq!(store.is_wanted(id).unwrap(), None, "not wanted again");

    // The same with a complete import not verified here.
    let mut store = mem();
    let mut info = claimed("Imported.Text", key, false);
    info.v2 = Some(lodestar_metainfo::InfoHashV2([0x6d; 32]));
    info.info_size = 0;
    let importer = store.register_source("magnetico", "1", T).unwrap();
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: T,
            metadata_at: T,
            extra_flags: flags::IMPORTED,
            source: importer,
        }])
        .unwrap();
    let id = store.find(&key).unwrap().unwrap();
    assert_ne!(verification(&store, id), Verification::Verified);
    local_dict(&mut store, &raw);
    assert_eq!(store.torrent(id).unwrap().unwrap().name, "Real.Name");
    assert_eq!(v2_of(&store, id), None);
    assert_eq!(verification(&store, id), Verification::Verified);

    // A partial row this node fetched (its v2 vouched for): kept as it is.
    let mut store = mem();
    let mut info = claimed("Fetched.Partial", key, false);
    info.files.clear();
    info.info_size = 0;
    info.v2 = Some(lodestar_metainfo::InfoHashV2([0x6d; 32]));
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: T,
            metadata_at: T,
            extra_flags: flags::FILES_PARTIAL,
            source: DHT,
        }])
        .unwrap();
    let id = store.find(&key).unwrap().unwrap();
    local_dict(&mut store, &raw);
    let (name, row_flags): (String, i64) = store
        .connection()
        .query_row(
            "SELECT name, flags FROM torrents WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(name, "Fetched.Partial");
    assert_ne!(row_flags & flags::FILES_PARTIAL, 0, "not upgraded");
    assert_eq!(v2_of(&store, id), Some(vec![0x6d; 32]));

    // The hybrid whose v2 the import claimed rightly: upgraded, v2 kept.
    let mut store = mem();
    let (d_raw, d_v1, _, d_v2) = hybrid("Hybrid Import");
    let mut info = claimed("Imported.Text", d_v1, false);
    info.files.clear();
    info.info_size = 0;
    info.v2 = Some(lodestar_metainfo::InfoHashV2(d_v2));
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
    let id = store.find(&d_v1).unwrap().unwrap();
    local_dict(&mut store, &d_raw);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Hybrid Import");
    assert_eq!(row.flags & flags::FILES_PARTIAL, 0);
    assert_eq!(v2_of(&store, id), Some(d_v2.to_vec()));
}

#[test]
fn a_dict_upgrades_only_the_row_under_its_own_hash() {
    // A partial row that isn't an import (its v2 vouched for, so never
    // cleared) shares the dict's v2 under another v1: not upgraded.
    let mut store = mem();
    let (d_raw, _, _, d_v2) = hybrid("Hybrid Dict");
    let (_, other) = real();
    let mut info = claimed("Partial.Text", other, false);
    info.files.clear();
    info.info_size = 0;
    info.v2 = Some(lodestar_metainfo::InfoHashV2(d_v2));
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: T,
            metadata_at: T,
            extra_flags: flags::FILES_PARTIAL,
            source: DHT,
        }])
        .unwrap();
    let id = store.find(&other).unwrap().unwrap();
    local_dict(&mut store, &d_raw);
    let (name, row_flags): (String, i64) = store
        .connection()
        .query_row(
            "SELECT name, flags FROM torrents WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(name, "Partial.Text");
    assert_ne!(row_flags & flags::FILES_PARTIAL, 0, "not upgraded");
}

/// The review's item 3: the dict's v2 hash is another row's already (the
/// unique `torrents_v2` index). The upgrade keeps the row's v2 empty and
/// upgrades the rest, and the batch it came in commits whole.
#[test]
fn a_dicts_v2_held_by_another_row_never_fails_the_batch() {
    let mut store = mem();
    let (d_raw, d_v1, d_trunc, d_v2) = hybrid("Hybrid Partial");
    let id = partial_import(&mut store, d_v1, 0);
    assert_eq!(v2_of(&store, id), None);
    // Another row, fetched here, holds the hybrid's v2 under another key.
    let (_, other) = real();
    let mut info = claimed("Holder", other, false);
    info.v2 = Some(lodestar_metainfo::InfoHashV2(d_v2));
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: T,
            metadata_at: T,
            extra_flags: 0,
            source: DHT,
        }])
        .unwrap();
    let holder = store.find(&other).unwrap().unwrap();
    // The hybrid's dict, fetched here, in one batch with another torrent.
    let (e_raw, e_v1, _, _) = hybrid("Elsewhere");
    let prep = |store: &Store, raw: &[u8]| {
        store
            .preparer()
            .prepare(&Info::parse(raw).unwrap(), Some(raw))
            .unwrap()
    };
    let (p, e) = (prep(&store, &d_raw), prep(&store, &e_raw));
    let one = |torrent| PreparedTorrent {
        torrent,
        discovered_at: T + 10,
        metadata_at: T + 10,
        extra_flags: 0,
        source: DHT,
        verified: true,
    };
    store
        .write(&WriteBatch {
            prepared: &[one(&p), one(&e)],
            ..WriteBatch::default()
        })
        .expect("the batch commits");
    let (name, row_flags): (String, i64) = store
        .connection()
        .query_row(
            "SELECT name, flags FROM torrents WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(name, "Hybrid Partial");
    assert_eq!(row_flags & flags::FILES_PARTIAL, 0, "upgraded");
    assert_eq!(row_flags & (flags::V2 | flags::HYBRID), 0);
    assert_eq!(v2_of(&store, id), None, "the v2 stays the holder's");
    assert_eq!(store.find(&InfoHash(d_trunc)).unwrap(), Some(holder));
    assert!(store.find(&e_v1).unwrap().is_some(), "the rest committed");
}

/// A pure v2 dict whose v2 hash another row holds: its row's own key is
/// that hash, so it has no other to stand on, and isn't upgraded.
#[test]
fn a_pure_v2_dict_whose_v2_another_row_holds_is_not_upgraded() {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let dict = |e: Vec<(&[u8], OwnedValue)>| {
        OwnedValue::Dict(e.into_iter().map(|(k, v)| (k.to_vec(), v)).collect())
    };
    let leaf = dict(vec![
        (b"length", OwnedValue::Int(100)),
        (b"pieces root", b(&[5; 32])),
    ]);
    let tree = dict(vec![(b"Pure".as_slice(), dict(vec![(b"", leaf)]))]);
    let raw = to_vec(&dict(vec![
        (b"file tree", tree),
        (b"meta version", OwnedValue::Int(2)),
        (b"name", b(b"Pure")),
        (b"piece length", OwnedValue::Int(16_384)),
    ]));
    let info = Info::parse(&raw).unwrap();
    assert!(info.v1.is_none());
    let v2 = info.v2.unwrap();
    let key = InfoHash(v2.truncated().0);
    let mut store = mem();
    let id = partial_import(&mut store, key, 0);
    // A row fetched here holds the same v2 under its own v1 key (set
    // directly: a write would have found the import by that hash).
    let (_, other) = real();
    let holder = claimed("Holder", other, false);
    store
        .insert(&[NewTorrent {
            info: &holder,
            raw_info: None,
            discovered_at: T,
            metadata_at: T,
            extra_flags: 0,
            source: DHT,
        }])
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE torrents SET info_hash_v2 = ?2, flags = flags | ?3 WHERE info_hash = ?1",
            lodestar_store::rusqlite::params![&other.0[..], &v2.0[..], flags::V2 | flags::HYBRID],
        )
        .unwrap();
    local_dict(&mut store, &raw);
    let (name, row_flags): (String, i64) = store
        .connection()
        .query_row(
            "SELECT name, flags FROM torrents WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(name, "Imported.Text");
    assert_ne!(row_flags & flags::FILES_PARTIAL, 0, "not upgraded");
}
