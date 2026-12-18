//! The store's zstd reads refuse a blob the store didn't write, alone and
//! after a valid frame, at every site, with each site's corrupt-blob error.

use std::io;

use lodestar_store::{BlobCodec, Codec, Compressed, Error, Preparer, claims};

/// Blobs the store didn't write, built around a frame it did.
fn blobs() -> Vec<(&'static str, Vec<u8>)> {
    let mut codec = BlobCodec::new(3);
    let raw = b"a file tree's bytes, a file tree's bytes, a file tree's bytes".repeat(4);
    let z = codec.compress(&raw).unwrap();
    assert_eq!(z.codec, Codec::Zstd);
    let mut changed = z.data.clone();
    changed[0] = 0x27;
    vec![
        ("changed magic", changed.clone()),
        (
            "changed magic after a frame",
            [&z.data[..], &changed].concat(),
        ),
        ("two frames", [&z.data[..], &z.data].concat()),
    ]
}

#[test]
fn every_read_refuses_a_blob_the_store_did_not_write() {
    let mut codec = BlobCodec::new(3);
    let preparer = Preparer::from_dict(None, 3, false);
    let cap = 16 << 20;
    for (what, blob) in blobs() {
        let err = codec.decompress(Codec::Zstd, None, &blob).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{what}");

        let err = codec
            .decompress_capped(Codec::Zstd, None, &blob, cap)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{what}");

        let compressed = Compressed {
            codec: Codec::Zstd,
            dict_id: None,
            data: blob.clone(),
        };
        match preparer.decode_files(&compressed, cap, 1 << 16, 4 << 20) {
            Err(Error::Compression(e)) => {
                assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{what}")
            }
            other => panic!("{what}: {other:?}"),
        }

        let mut claims_blob = vec![claims::VERSION, 1];
        claims_blob.extend_from_slice(&blob);
        assert_eq!(
            claims::decode(&claims_blob),
            Err(claims::ClaimsError::Compression),
            "{what}"
        );
    }
}
