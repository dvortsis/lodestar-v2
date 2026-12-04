//! What a legitimate info dict's decode takes in slot memory, against its
//! encoded size: the budget the parser gives the decoder
//! (`Limits::decode_budget`) must hold every shape metainfo accepts. Each
//! shape is generated, at sizes up to the default limits.

use lodestar_bencode::{DecodeOptions, OwnedValue, decode_with, to_vec};

fn d(entries: Vec<(Vec<u8>, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(entries.into_iter().collect())
}

fn b(v: impl AsRef<[u8]>) -> OwnedValue {
    OwnedValue::Bytes(v.as_ref().to_vec())
}

fn k(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

/// The least budget `raw` decodes within.
fn needed(raw: &[u8]) -> usize {
    let ok = |max| decode_with(raw, &DecodeOptions::lenient().with_max_bytes(max)).is_ok();
    let (mut lo, mut hi) = (0usize, 1usize);
    while !ok(hi) {
        hi *= 2;
    }
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if ok(mid) { hi = mid } else { lo = mid }
    }
    hi
}

/// A v1 multi-file dict: `n` files of `segs` path segments of `seg` bytes.
pub fn v1(n: usize, segs: usize, seg: usize) -> Vec<u8> {
    let files = (0..n)
        .map(|i| {
            let path = (0..segs)
                .map(|j| b(format!("{:0w$}", i * segs + j, w = seg)))
                .collect();
            d(vec![
                (k("length"), OwnedValue::Int(1)),
                (k("path"), OwnedValue::List(path)),
            ])
        })
        .collect();
    to_vec(&d(vec![
        (k("files"), OwnedValue::List(files)),
        (k("name"), b("n")),
        (k("piece length"), OwnedValue::Int(16_384)),
        (k("pieces"), b(vec![0; 20])),
    ]))
}

/// A v2 file tree: `n` files of one segment of `seg` bytes.
pub fn v2(n: usize, seg: usize) -> Vec<u8> {
    let tree = (0..n)
        .map(|i| {
            (
                format!("{i:0seg$}").into_bytes(),
                d(vec![(
                    Vec::new(),
                    d(vec![(k("length"), OwnedValue::Int(1))]),
                )]),
            )
        })
        .collect();
    to_vec(&d(vec![
        (k("file tree"), OwnedValue::Dict(tree)),
        (k("meta version"), OwnedValue::Int(2)),
        (k("name"), b("n")),
        (k("piece length"), OwnedValue::Int(16_384)),
    ]))
}

#[test]
#[ignore]
fn measure() {
    for (what, raw) in [
        ("v1 200k files, 1 seg of 6", v1(200_000, 1, 6)),
        ("v1 200k files, 2 segs of 8", v1(200_000, 2, 8)),
        ("v1 200k files, 10 segs of 1", v1(200_000, 10, 1)),
        ("v1 50k files, 40 segs of 1", v1(50_000, 40, 1)),
        ("v2 200k files, 6 bytes", v2(200_000, 6)),
        ("v1 20k files, 3 segs of 20", v1(20_000, 3, 20)),
    ] {
        let n = needed(&raw);
        println!(
            "{what}: {} bytes, needs {} ({:.1} MiB), ratio {:.2}",
            raw.len(),
            n,
            n as f64 / (1 << 20) as f64,
            n as f64 / raw.len() as f64
        );
    }
}
