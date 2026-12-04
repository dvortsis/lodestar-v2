//! X-hot-columns-count: the hot columns' torrent count at startup is the
//! number of torrents stored, on a rebuild from SQLite and from a snapshot.

use std::collections::BTreeMap;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_pipeline::{open_hot, save_hot};
use lodestar_store::{NewTorrent, Store, StoreConfig};

fn dict(name: &str) -> Vec<u8> {
    let mut d = BTreeMap::new();
    d.insert(b"length".to_vec(), OwnedValue::Int(5));
    d.insert(b"name".to_vec(), OwnedValue::from(name));
    d.insert(b"piece length".to_vec(), OwnedValue::Int(16_384));
    d.insert(b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20]));
    to_vec(&OwnedValue::Dict(d))
}

#[test]
fn the_start_count_is_the_torrents_stored() {
    const N: u64 = 5;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let hot_dir = dir.path().join("hot");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let source = store.register_source("test", "1", 1).unwrap();
    for i in 0..N {
        let raw = dict(&format!("count {i}"));
        let info = Info::parse(&raw).unwrap();
        store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source,
            }])
            .unwrap();
    }
    assert_eq!(store.count().unwrap(), N);

    let (hot, from_snapshot) = open_hot(&mut store, &hot_dir).unwrap();
    assert!(!from_snapshot);
    assert_eq!(hot.torrents(), N, "rebuilt from the store");

    save_hot(&mut store, &hot, &hot_dir).unwrap();
    let (back, from_snapshot) = open_hot(&mut store, &hot_dir).unwrap();
    assert!(from_snapshot);
    assert_eq!(back.torrents(), N, "from the snapshot");
}
