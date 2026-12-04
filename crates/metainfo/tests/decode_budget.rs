//! A parse's decode has a slot-memory budget: a multiple of its input with
//! a fixed ceiling. Legitimate shapes fit the multiple, and the ceiling
//! holds at both edges. Every shape is generated.

use lodestar_bencode::{DecodeOptions, ErrorKind, OwnedValue, to_vec};
use lodestar_metainfo::{DECODED_PER_BYTE, DECODED_SLACK, Error, Info, Limits, ParseOptions};
use proptest::prelude::*;

fn d(entries: Vec<(Vec<u8>, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(entries.into_iter().collect())
}

fn b(v: impl AsRef<[u8]>) -> OwnedValue {
    OwnedValue::Bytes(v.as_ref().to_vec())
}

fn k(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

/// The slot memory `raw` decodes into.
fn needed(raw: &[u8]) -> usize {
    let limits = lodestar_bencode::Limits {
        max_depth: 72,
        max_items: lodestar_metainfo::Limits::DEFAULT.max_items,
    };
    lodestar_bencode::decode_sized(raw, &DecodeOptions::lenient().with_limits(limits))
        .expect("decodes")
        .1
}

/// A v1 multi-file dict: `n` files of `segs` path segments, the first
/// unique and the rest of `seg` bytes.
fn v1(n: usize, segs: usize, seg: usize) -> Vec<u8> {
    let files = (0..n)
        .map(|i| {
            // A unique first segment, then `seg`-byte ones.
            let path = std::iter::once(b(format!("{i}")))
                .chain((1..segs).map(|_| b(vec![b'a'; seg])))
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
fn v2(n: usize, seg: usize) -> Vec<u8> {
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

/// Every legal shape decodes in fewer slot bytes than the budget gives per
/// byte of input, and parses: a change to how slots grow can't start
/// refusing legal torrents unnoticed.
#[test]
fn legitimate_shapes_fit_the_per_byte_budget() {
    for (what, raw) in [
        ("many one-segment files", v1(20_000, 1, 6)),
        ("many two-segment files", v1(20_000, 2, 8)),
        ("many one-byte segments", v1(10_000, 10, 1)),
        ("paths of 33 one-byte segments", v1(3_000, 33, 1)),
        ("paths of 64 one-byte segments", v1(2_000, 64, 1)),
        ("a v2 file tree", v2(20_000, 6)),
        ("longer names", v1(5_000, 3, 20)),
    ]
    .into_iter()
    .chain((1..=64).map(|segs| ("one-byte segments", v1(400, segs, 1))))
    {
        let n = needed(&raw);
        assert!(
            n <= raw.len() * DECODED_PER_BYTE,
            "{what}: {n} slot bytes for {} input bytes",
            raw.len()
        );
        Info::parse(&raw).unwrap_or_else(|e| panic!("{what}: {e}"));
    }
}

/// The ceiling at the defaults: room for every file at 8 path segments
/// (608 slot bytes each, on a 64-bit target), rounded up to a MiB.
#[test]
fn the_default_ceiling_holds_the_most_files() {
    assert_eq!(
        Limits::DEFAULT.decode_ceiling(),
        200_000usize.saturating_mul(608).div_ceil(1 << 20) << 20
    );
    // A whole parse reserves 1.6 times the ceiling, rounded up to a MiB.
    assert_eq!(
        Limits::DEFAULT.parse_reserve(),
        Limits::DEFAULT
            .decode_ceiling()
            .saturating_mul(8)
            .div_ceil(5)
            .div_ceil(1 << 20)
            << 20
    );
    assert_eq!(Limits::DEFAULT.parse_reserve() >> 20, 186);
    // And a torrent with that many files parses, at the deepest paths the
    // item limit allows them (six segments: nine values a file).
    let raw = v1(Limits::DEFAULT.max_files, 6, 1);
    let info = Info::parse(&raw).expect("the most files parse");
    assert_eq!(info.files.len(), Limits::DEFAULT.max_files);
}

/// The ceiling: an info dict whose decode takes just under it parses, and
/// one just over it is refused as too large, whatever its input size.
#[test]
fn the_ceiling_holds_at_both_edges() {
    let ceiling = Limits::DEFAULT.decode_ceiling();
    // One-byte segments: about 980 slot bytes a file.
    let files = |n| v1(n, 10, 1);
    let (mut under, mut over) = (1usize, 200_000usize);
    while under + 1 < over {
        let mid = (under + over) / 2;
        if needed(&files(mid)) <= ceiling {
            under = mid
        } else {
            over = mid
        }
    }
    let (fits, past) = (files(under), files(over));
    assert!(needed(&fits) <= ceiling && needed(&past) > ceiling);
    Info::parse(&fits).expect("just under the ceiling parses");
    match Info::parse(&past) {
        Err(Error::Bencode(e)) => assert_eq!(e.kind, ErrorKind::MemoryLimit),
        other => panic!("just over the ceiling: {other:?}"),
    }
}

/// A v1 info dict written straight to bytes: `segs[i]` is file `i`'s path
/// segment lengths (after a unique first segment). Lengths may be zero.
fn stream(segs: &[Vec<usize>]) -> Vec<u8> {
    let mut out = b"d5:filesl".to_vec();
    for (i, file) in segs.iter().enumerate() {
        out.extend_from_slice(b"d6:lengthi1e4:pathl");
        let id = i.to_string();
        out.extend_from_slice(format!("{}:{id}", id.len()).as_bytes());
        for &len in file {
            out.extend_from_slice(format!("{len}:").as_bytes());
            out.extend(std::iter::repeat_n(b'a', len));
        }
        out.extend_from_slice(b"ee");
    }
    out.extend_from_slice(b"e4:name1:n12:piece lengthi16384e6:pieces20:");
    out.extend_from_slice(&[0; 20]);
    out.push(b'e');
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Ordinary file lists (every segment at least a byte) always fit the
    /// per-byte budget, and parse.
    #[test]
    fn ordinary_file_lists_fit_and_parse(
        files in prop::collection::vec(
            prop::collection::vec(1usize..24, 0..63),
            1..1500,
        )
    ) {
        let raw = stream(&files);
        prop_assert!(needed(&raw) <= raw.len() * DECODED_PER_BYTE);
        prop_assert!(Info::parse(&raw).is_ok());
    }

    /// A parse is refused for its decoded size exactly when the decode
    /// needs more than the per-byte budget: any shape, empty segments
    /// included.
    #[test]
    fn the_per_byte_budget_decides_exactly(
        files in prop::collection::vec(
            prop::collection::vec(0usize..2, 0..64),
            1..3000,
        )
    ) {
        let raw = stream(&files);
        let budget = raw.len() * DECODED_PER_BYTE + DECODED_SLACK;
        let over = needed(&raw) > budget;
        let refused = matches!(
            Info::parse(&raw),
            Err(Error::Bencode(e)) if e.kind == ErrorKind::MemoryLimit
        );
        prop_assert_eq!(refused, over);
    }
}

/// The per-byte term refuses on its own, far under the ceiling: paths of
/// empty segments take more than it allows; the same paths of one-byte
/// segments fit.
#[test]
fn the_per_byte_term_refuses_under_the_ceiling() {
    let empty = stream(&vec![vec![0; 33]; 3000]);
    let needs = needed(&empty);
    assert!(needs < Limits::DEFAULT.decode_ceiling());
    assert!(needs > empty.len() * DECODED_PER_BYTE + DECODED_SLACK);
    match Info::parse(&empty) {
        Err(Error::Bencode(e)) => assert_eq!(e.kind, ErrorKind::MemoryLimit),
        other => panic!("{other:?}"),
    }
    assert!(Info::parse(&stream(&vec![vec![1; 33]; 3000])).is_ok());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// An explicit cap decides exactly as well: a decode whose need fits it
    /// parses, one that needs a byte more is refused, and the budget a
    /// parse is given is the least of the per-byte term, the ceiling and
    /// the cap.
    #[test]
    fn an_explicit_decode_cap_decides_exactly(
        files in prop::collection::vec(
            prop::collection::vec(1usize..8, 0..16),
            1..2000,
        ),
        under in 0usize..2,
    ) {
        let raw = stream(&files);
        let need = needed(&raw);
        let cap = need - under;
        let limits = Limits { max_decoded_bytes: cap, ..Limits::DEFAULT };
        prop_assert_eq!(
            limits.decode_budget(raw.len()),
            Limits::DEFAULT.decode_budget(raw.len()).min(cap)
        );
        let opts = ParseOptions { limits, ..ParseOptions::default() };
        match Info::parse_with(&raw, &opts) {
            Ok(_) => prop_assert_eq!(under, 0),
            Err(Error::Bencode(e)) if e.kind == ErrorKind::MemoryLimit => {
                prop_assert_eq!(under, 1)
            }
            Err(e) => prop_assert!(false, "{e:?}"),
        }
    }
}
