//! The file-tree blobs of metainfo's golden corpus stay byte for byte what
//! they were: every stored torrent has one.

use lodestar_metainfo::Info;
use lodestar_store::{BOUNDED_FROM, BlobCodec, Preparer, Store, StoreConfig};

/// FNV-1a over every blob, decompressed, in file-name order, 2026-12-24.
const BLOBS: u64 = 0x5f69_be8c_bf1f_3fa3;

#[test]
fn the_corpus_keeps_its_blobs() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../metainfo/tests/golden");
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "info"))
        .collect();
    names.sort();
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let (mut read, mut preparer) = (0, Preparer::from_dict(None, 3, false));
    let mut codec = BlobCodec::new(3);
    for path in names {
        let raw = std::fs::read(&path).unwrap();
        let Ok(info) = Info::parse(&raw) else {
            continue;
        };
        let blob = preparer.prepare(&info, None).unwrap().files;
        let blob = codec
            .decompress(blob.codec, blob.dict_id, &blob.data)
            .unwrap();
        for b in blob {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
        read += 1;
    }
    assert!(read >= 10, "{read}");
    assert_eq!(hash, BLOBS, "{hash:#x}");
}

/// Only a preparer away from the store bounds its compression: the store's
/// own writes a large list as its codec at the full level does.
#[test]
fn only_a_preparer_away_from_the_store_is_bounded() {
    let mut raw = b"d5:filesl".to_vec();
    for i in 0..40_000_u32 {
        let name = format!("{:08x}.mkv", i.wrapping_mul(2_654_435_761));
        raw.extend(format!("d6:lengthi{i}e4:pathl12:{name}ee").bytes());
    }
    raw.extend(b"e4:name1:n12:piece lengthi16384e6:pieces20:");
    raw.extend([0; 20]);
    raw.push(b'e');
    let info = Info::parse(&raw).unwrap();
    let tree = lodestar_store::filetree::encode(&info.files, info.path_encoding).unwrap();
    assert!(tree.len() > BOUNDED_FROM);
    let level = StoreConfig::default().compression_level;
    let full = BlobCodec::new(level).compress(&tree).unwrap();

    let store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let own = store.preparer().prepare(&info, None).unwrap().files;
    assert!(own == full, "as the store always wrote it");
    let mut away = Preparer::from_dict(None, level, false);
    let away = away.prepare(&info, None).unwrap().files;
    assert!(away != full);
    let read = |z: &lodestar_store::Compressed| {
        let mut codec = BlobCodec::new(level);
        codec.decompress(z.codec, z.dict_id, &z.data).unwrap()
    };
    assert!(read(&away) == tree);
}
