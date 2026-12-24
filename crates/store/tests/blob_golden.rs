//! The file-tree blobs of metainfo's golden corpus stay byte for byte what
//! they were: every stored torrent has one.

use lodestar_metainfo::Info;
use lodestar_store::{BlobCodec, Preparer};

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
