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
