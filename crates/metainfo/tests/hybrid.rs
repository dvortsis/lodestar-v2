//! Hybrid torrents (BEP 52): the v1 file list and the v2 file tree list the
//! same files, in the same order, with the same text.

use std::collections::BTreeMap;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Error, Info, MetaVersion, ParseOptions, TextEncoding};
use proptest::prelude::*;

const PIECE: u64 = 16_384;

fn b(s: impl AsRef<[u8]>) -> OwnedValue {
    OwnedValue::Bytes(s.as_ref().to_vec())
}

fn i(v: u64) -> OwnedValue {
    OwnedValue::Int(v as i64)
}

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn segs(p: &[Vec<u8>]) -> OwnedValue {
    OwnedValue::List(p.iter().map(b).collect())
}

fn disagree() -> Error {
    Error::Invalid {
        field: "file tree",
        reason: "doesn't match the file list",
    }
}

/// One file of a generated hybrid.
#[derive(Clone, Debug)]
struct Spec {
    path: Vec<String>,
    size: u64,
    /// How v1 writes the path.
    text: Form,
    /// A padding file follows it in v1.
    pad: Option<u64>,
}

/// How a v1 path is written.
#[derive(Clone, Copy, Debug)]
enum Form {
    Utf8,
    /// A GBK `path` beside its `path.utf-8`.
    GbkTwin,
    /// A GBK `path` alone.
    Gbk,
}

/// Parses with GBK as the hint for legacy text, as a `.torrent`'s
/// `encoding` key gives it.
fn parse_gbk(raw: &[u8]) -> Result<Info, Error> {
    let opts = ParseOptions {
        encoding_hint: Some(TextEncoding::from_encoding(encoding_rs::GBK)),
        ..ParseOptions::default()
    };
    Info::parse_with(raw, &opts)
}

/// A v2 tree leaf; a file with data gets a `pieces root` derived from `n`.
fn leaf(size: u64, n: usize) -> OwnedValue {
    let mut props = vec![("length", i(size))];
    if size > 0 {
        props.push(("pieces root", b([n as u8 + 1; 32])));
    }
    d(vec![("", d(props))])
}

fn insert(tree: &mut BTreeMap<Vec<u8>, OwnedValue>, path: &[String], node: OwnedValue) {
    let (first, rest) = path.split_first().unwrap();
    if rest.is_empty() {
        tree.insert(first.as_bytes().to_vec(), node);
        return;
    }
    let child = tree
        .entry(first.as_bytes().to_vec())
        .or_insert_with(|| OwnedValue::Dict(BTreeMap::new()));
    if let OwnedValue::Dict(m) = child {
        insert(m, rest, node);
    }
}

fn tree_of(files: &[Spec]) -> OwnedValue {
    let mut tree = BTreeMap::new();
    for (n, f) in files.iter().enumerate() {
        insert(&mut tree, &f.path, leaf(f.size, n));
    }
    OwnedValue::Dict(tree)
}

fn v1_entry(f: &Spec) -> OwnedValue {
    let utf8: Vec<Vec<u8>> = f.path.iter().map(|s| s.as_bytes().to_vec()).collect();
    let gbk = || -> Vec<Vec<u8>> {
        f.path
            .iter()
            .map(|s| encoding_rs::GBK.encode(s).0.into_owned())
            .collect()
    };
    match f.text {
        Form::Utf8 => d(vec![("length", i(f.size)), ("path", segs(&utf8))]),
        Form::GbkTwin => d(vec![
            ("length", i(f.size)),
            ("path", segs(&gbk())),
            ("path.utf-8", segs(&utf8)),
        ]),
        Form::Gbk => d(vec![("length", i(f.size)), ("path", segs(&gbk()))]),
    }
}

fn pad_entry(len: u64) -> OwnedValue {
    d(vec![
        ("attr", b("p")),
        ("length", i(len)),
        (
            "path",
            segs(&[b".pad".to_vec(), len.to_string().into_bytes()]),
        ),
    ])
}

/// A hybrid whose v1 list is `v1` (already in order) and whose tree lists
/// `tree`.
fn hybrid(name: &str, v1: Vec<OwnedValue>, tree: OwnedValue, covered: u64) -> Vec<u8> {
    to_vec(&d(vec![
        ("file tree", tree),
        ("files", OwnedValue::List(v1)),
        ("meta version", i(2)),
        ("name", b(name)),
        ("piece length", i(PIECE)),
        (
            "pieces",
            b(vec![0xAB; 20 * covered.div_ceil(PIECE).max(1) as usize]),
        ),
    ]))
}

fn v1_list(files: &[Spec]) -> (Vec<OwnedValue>, u64) {
    let mut out = Vec::new();
    let mut covered = 0;
    for f in files {
        out.push(v1_entry(f));
        covered += f.size;
        if let Some(p) = f.pad {
            out.push(pad_entry(p));
            covered += p;
        }
    }
    (out, covered)
}

/// Files in tree order, with prefix-free paths.
fn specs() -> impl Strategy<Value = Vec<Spec>> {
    let segment = prop::sample::select(vec![
        "a",
        "b",
        "dir",
        "é",
        "第一集",
        "ñandú",
        "x.mkv",
        "说明.txt",
        "Ω",
    ]);
    let file = (
        prop::collection::vec(segment, 1..4),
        prop_oneof![Just(0u64), 1u64..40_000],
        prop::sample::select(vec![Form::Utf8, Form::GbkTwin, Form::Gbk]),
        prop::option::of(1u64..PIECE),
    );
    prop::collection::vec(file, 1..7).prop_map(|raw| {
        let mut by_path: BTreeMap<Vec<String>, Spec> = BTreeMap::new();
        for (path, size, text, pad) in raw {
            let path: Vec<String> = path.into_iter().map(str::to_owned).collect();
            let clash = by_path
                .keys()
                .any(|p| p.starts_with(&path) || path.starts_with(p));
            if !clash {
                let encodable = path.iter().all(|s| !encoding_rs::GBK.encode(s).2);
                let text = if encodable { text } else { Form::Utf8 };
                by_path.insert(
                    path.clone(),
                    Spec {
                        path,
                        size,
                        text,
                        pad,
                    },
                );
            }
        }
        // Tree order: byte order of each segment, level by level.
        let mut files: Vec<Spec> = by_path.into_values().collect();
        files.sort_by(|a, b| {
            let key = |s: &Spec| {
                s.path
                    .iter()
                    .map(|x| x.as_bytes().to_vec())
                    .collect::<Vec<_>>()
            };
            key(a).cmp(&key(b))
        });
        files
    })
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Size,
    Segment,
    Swap,
    Drop,
    Extra,
    Depth,
}

fn changes() -> impl Strategy<Value = Change> {
    prop::sample::select(vec![
        Change::Size,
        Change::Segment,
        Change::Swap,
        Change::Drop,
        Change::Extra,
        Change::Depth,
    ])
}

/// The v1 files after one change to file `k` (or its neighbour); `None`
/// where the change doesn't apply to these files.
fn changed(files: &[Spec], change: Change, k: usize) -> Option<Vec<Spec>> {
    let mut out = files.to_vec();
    let k = k % out.len();
    match change {
        Change::Size => out[k].size += 1,
        Change::Segment => out[k].path.last_mut().unwrap().push('x'),
        Change::Swap => {
            if out.len() < 2 {
                return None;
            }
            let k = k.min(out.len() - 2);
            out.swap(k, k + 1);
        }
        Change::Drop => {
            if out.len() < 2 {
                return None;
            }
            out.remove(k);
        }
        Change::Extra => out.push(Spec {
            path: vec!["zz-extra".into()],
            size: 1,
            text: Form::Utf8,
            pad: None,
        }),
        Change::Depth => out[k].path.insert(0, "d".into()),
    }
    Some(out)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn a_consistent_hybrid_is_accepted(files in specs()) {
        let (v1, covered) = v1_list(&files);
        let raw = hybrid("h", v1, tree_of(&files), covered);
        let info = parse_gbk(&raw).unwrap();
        prop_assert_eq!(info.version, MetaVersion::Hybrid);
        let kept: Vec<_> = info.files.iter().filter(|f| !f.is_padding()).collect();
        prop_assert_eq!(kept.len(), files.len());
        for (n, (got, want)) in kept.iter().zip(&files).enumerate() {
            prop_assert_eq!(info.path_string(got), want.path.join("/"));
            prop_assert_eq!(got.size, want.size);
            let root = (want.size > 0).then_some([n as u8 + 1; 32]);
            prop_assert_eq!(got.pieces_root, root);
        }
    }

    #[test]
    fn one_change_to_the_file_list_is_refused(
        files in specs(),
        change in changes(),
        k in any::<usize>(),
    ) {
        let Some(v1_files) = changed(&files, change, k) else {
            return Ok(());
        };
        let (v1, covered) = v1_list(&v1_files);
        let raw = hybrid("h", v1, tree_of(&files), covered);
        prop_assert_eq!(parse_gbk(&raw).map(|_| ()), Err(disagree()));
    }

    #[test]
    fn a_single_file_hybrid_pairs_its_name(
        name in "[a-z]{1,8}",
        size in 0u64..40_000,
        renamed in any::<bool>(),
        resized in any::<bool>(),
    ) {
        let v1_name = if renamed { format!("{name}x") } else { name.clone() };
        let v1_size = size + u64::from(resized);
        let tree = d(vec![(name.as_str(), leaf(size, 0))]);
        let raw = to_vec(&d(vec![
            ("file tree", tree),
            ("length", i(v1_size)),
            ("meta version", i(2)),
            ("name", b(&v1_name)),
            ("piece length", i(PIECE)),
            ("pieces", b(vec![0xAB; 20 * v1_size.div_ceil(PIECE).max(1) as usize])),
        ]));
        let parsed = Info::parse(&raw);
        if renamed || resized {
            prop_assert_eq!(parsed.map(|_| ()), Err(disagree()));
        } else {
            let info = parsed.unwrap();
            prop_assert!(info.single_file);
            prop_assert_eq!(info.files[0].pieces_root, (size > 0).then_some([1; 32]));
        }
    }
}

/// A two-file hybrid whose second file's v1 entry is `second` and whose
/// tree has `tree_second` under the same position.
fn pair(second: OwnedValue, tree_second: (&str, OwnedValue)) -> Result<Info, Error> {
    let tree = d(vec![("a", leaf(1, 0)), tree_second]);
    let v1 = vec![
        d(vec![("length", i(1)), ("path", segs(&[b"a".to_vec()]))]),
        pad_entry(PIECE - 1),
        second,
    ];
    Info::parse(&hybrid("h", v1, tree, PIECE + 1))
}

fn file(path: &[u8], size: u64) -> OwnedValue {
    d(vec![("length", i(size)), ("path", segs(&[path.to_vec()]))])
}

#[test]
fn hybrid_text_agrees_after_nfc_only() {
    // NFD in v1, NFC in the tree.
    assert!(pair(file("e\u{301}".as_bytes(), 1), ("é", leaf(1, 1))).is_ok());
    // A compatibility form is a different name.
    assert_eq!(
        pair(file("ﬁ".as_bytes(), 1), ("fi", leaf(1, 1))).map(|_| ()),
        Err(disagree())
    );
}

#[test]
fn hybrid_text_must_be_the_same_name() {
    for v1 in ["?", "??", "\u{fffd}"] {
        assert_eq!(
            pair(file(v1.as_bytes(), 1), ("é", leaf(1, 1))).map(|_| ()),
            Err(disagree()),
            "{v1}"
        );
    }
    // A tree segment that isn't UTF-8 pairs with nothing.
    let tree = OwnedValue::Dict(BTreeMap::from([
        (b"a".to_vec(), leaf(1, 0)),
        (b"\xff".to_vec(), leaf(1, 1)),
    ]));
    let v1 = vec![file(b"a", 1), pad_entry(PIECE - 1), file(b"\xff", 1)];
    assert_eq!(
        Info::parse(&hybrid("h", v1, tree, PIECE + 1)).map(|_| ()),
        Err(disagree())
    );
}

#[test]
fn hybrid_legacy_text_pairs_by_its_decoded_reading() {
    let gbk = encoding_rs::GBK
        .encode("第二集 正片内容.mkv")
        .0
        .into_owned();
    let info = pair(file(&gbk, 1), ("第二集 正片内容.mkv", leaf(1, 1)));
    let info = info.unwrap();
    assert_eq!(info.path_encoding.name(), "GBK");
    assert_eq!(info.files[2].pieces_root, Some([2; 32]));
}

fn link(target: &[&str]) -> OwnedValue {
    d(vec![
        ("attr", b("l")),
        ("length", i(0)),
        (
            "symlink path",
            segs(
                &target
                    .iter()
                    .map(|s| s.as_bytes().to_vec())
                    .collect::<Vec<_>>(),
            ),
        ),
    ])
}

#[test]
fn hybrid_symlinks_agree_in_flag_and_target() {
    let v1_link = |target: &[&str]| {
        let mut e = link(target);
        if let OwnedValue::Dict(m) = &mut e {
            m.insert(b"path".to_vec(), segs(&[b"l".to_vec()]));
        }
        e
    };
    let tree_link = |target: &[&str]| d(vec![("", link(target))]);
    assert!(pair(v1_link(&["a"]), ("l", tree_link(&["a"]))).is_ok());
    assert_eq!(
        pair(v1_link(&["a"]), ("l", tree_link(&["b"]))).map(|_| ()),
        Err(disagree())
    );
    assert_eq!(
        pair(file(b"l", 0), ("l", tree_link(&["a"]))).map(|_| ()),
        Err(disagree())
    );
    assert_eq!(
        pair(v1_link(&["a"]), ("l", leaf(0, 1))).map(|_| ()),
        Err(disagree())
    );
}

#[test]
fn pure_v2_and_v1_are_not_paired() {
    // A `file tree` beside a v1 list without `meta version` 2 is v1 only.
    let tree = d(vec![("other", leaf(1, 0))]);
    let raw = to_vec(&d(vec![
        ("file tree", tree),
        ("files", OwnedValue::List(vec![file(b"a", 1)])),
        ("name", b("h")),
        ("piece length", i(PIECE)),
        ("pieces", b([0xAB; 20])),
    ]));
    assert_eq!(Info::parse(&raw).unwrap().version, MetaVersion::V1);
}

#[test]
fn hybrid_text_pairs_by_its_reading_in_the_path_encoding() {
    // A GBK torrent stores `一.mkv` as GBK bytes D2 BB, which are also the
    // UTF-8 bytes of `һ.mkv` (U+04BB). The tree's `һ.mkv` is other text.
    let gbk = encoding_rs::GBK
        .encode("第二集 正片内容.mkv")
        .0
        .into_owned();
    let tree = OwnedValue::Dict(BTreeMap::from([
        (b"a".to_vec(), leaf(1, 0)),
        ("һ.mkv".as_bytes().to_vec(), leaf(1, 1)),
        ("第二集 正片内容.mkv".as_bytes().to_vec(), leaf(1, 2)),
    ]));
    let v1 = |second: &str| {
        vec![
            file(b"a", 1),
            pad_entry(PIECE - 1),
            file(second.as_bytes(), 1),
            pad_entry(PIECE - 1),
            file(&gbk, 1),
        ]
    };
    let parse = |second: &str| Info::parse(&hybrid("h", v1(second), tree.clone(), 2 * PIECE + 1));
    assert_eq!(parse("一.mkv").map(|_| ()), Err(disagree()));
    assert!(parse("һ.mkv").is_ok());
}
