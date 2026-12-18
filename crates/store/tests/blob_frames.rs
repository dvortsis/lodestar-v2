//! The store's zstd reads refuse a blob the store didn't write, alone and
//! after a valid frame, at every site, with each site's corrupt-blob error.

use std::io;

use lodestar_store::{BlobCodec, Codec, Compressed, Error, Preparer, claims};

/// The text of the store's error for such a blob.
const REFUSED: &str = "blob isn't a single zstd frame";

/// Blobs the store didn't write, built around `frame`, one it did.
fn blobs(frame: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    let mut changed = frame.to_vec();
    changed[0] = 0x27;
    let skippable = [0x50, 0x2A, 0x4D, 0x18, 4, 0, 0, 0, 1, 2, 3, 4];
    vec![
        ("changed magic", changed.clone()),
        ("changed magic after a frame", [frame, &changed].concat()),
        ("two frames", [frame, frame].concat()),
        ("trailing bytes", [frame, &[0][..]].concat()),
        ("skippable frame first", [&skippable[..], frame].concat()),
        (
            "skippable frame after a frame",
            [frame, &skippable[..]].concat(),
        ),
    ]
}

fn assert_refused(err: &io::Error, what: &str) {
    assert_eq!(err.kind(), io::ErrorKind::Other, "{what}");
    assert_eq!(err.to_string(), REFUSED, "{what}");
}

#[test]
fn every_read_refuses_a_blob_the_store_did_not_write() {
    let mut codec = BlobCodec::new(3);
    let raw = b"a file tree's bytes, a file tree's bytes, a file tree's bytes".repeat(4);
    let z = codec.compress(&raw).unwrap();
    assert_eq!(z.codec, Codec::Zstd);
    let preparer = Preparer::from_dict(None, 3, false);
    let cap = 16 << 20;
    for (what, blob) in blobs(&z.data) {
        let err = codec.decompress(Codec::Zstd, None, &blob).unwrap_err();
        assert_refused(&err, what);

        let err = codec
            .decompress_capped(Codec::Zstd, None, &blob, cap)
            .unwrap_err();
        assert_refused(&err, what);

        let compressed = Compressed {
            codec: Codec::Zstd,
            dict_id: None,
            data: blob,
        };
        match preparer.decode_files(&compressed, cap, 1 << 16, 4 << 20) {
            Err(Error::Compression(e)) => assert_refused(&e, what),
            other => panic!("{what}: {other:?}"),
        }
    }

    let plain = claims::encode_plain(&claims::Claims::default()).unwrap();
    let frame = zstd::bulk::compress(&plain, 3).unwrap();
    let mut good = vec![claims::VERSION, 1];
    good.extend_from_slice(&frame);
    assert_eq!(claims::decode(&good), Ok(claims::Claims::default()));
    for (what, body) in blobs(&frame) {
        let mut blob = vec![claims::VERSION, 1];
        blob.extend_from_slice(&body);
        assert_eq!(
            claims::decode(&blob),
            Err(claims::ClaimsError::Compression),
            "{what}"
        );
    }
}
