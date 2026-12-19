use std::collections::BTreeMap;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{
    Error, FileAttrs, Info, Limits, MetaVersion, ParseOptions, TextEncoding, TorrentFile, Warning,
    info_without_pieces,
};

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn b(s: impl AsRef<[u8]>) -> OwnedValue {
    OwnedValue::Bytes(s.as_ref().to_vec())
}

fn i(v: i64) -> OwnedValue {
    OwnedValue::Int(v)
}

fn l(items: Vec<OwnedValue>) -> OwnedValue {
    OwnedValue::List(items)
}

fn path(segs: &[&str]) -> OwnedValue {
    l(segs.iter().map(b).collect())
}

fn pieces(n: usize) -> OwnedValue {
    b(vec![0xAB; n * 20])
}

fn v1_file(segs: &[&str], len: i64) -> OwnedValue {
    d(vec![("length", i(len)), ("path", path(segs))])
}

fn multi(name: &str, files: Vec<OwnedValue>, piece_len: i64, n_pieces: usize) -> OwnedValue {
    d(vec![
        ("files", l(files)),
        ("name", b(name)),
        ("piece length", i(piece_len)),
        ("pieces", pieces(n_pieces)),
    ])
}

fn with(mut v: OwnedValue, key: &str, value: OwnedValue) -> OwnedValue {
    if let OwnedValue::Dict(m) = &mut v {
        m.insert(key.as_bytes().to_vec(), value);
    }
    v
}

fn without(mut v: OwnedValue, key: &str) -> OwnedValue {
    if let OwnedValue::Dict(m) = &mut v {
        m.remove(key.as_bytes());
    }
    v
}

fn parse(v: &OwnedValue) -> Result<Info, Error> {
    Info::parse(&to_vec(v))
}

#[test]
fn single_file_v1_matches_independent_hash() {
    let raw = [
        &b"d6:lengthi1000e4:name8:test.bin12:piece lengthi16384e6:pieces20:"[..],
        &[b'a'; 20],
        b"e",
    ]
    .concat();
    let info = Info::parse(&raw).unwrap();
    // Reference digests computed with Python's hashlib over the same bytes.
    assert_eq!(
        info.v1.unwrap().to_string(),
        "02d09e90bcc57b18b6897aad012331e9c884a8e1"
    );
    assert!(info.v2.is_none());
    assert_eq!(info.primary_hash(), info.v1.unwrap());
    assert_eq!(info.version, MetaVersion::V1);
    assert!(info.single_file);
    assert_eq!(info.name.decode(), "test.bin");
    assert_eq!(info.total_size, 1000);
    assert_eq!(info.piece_count, 1);
    assert_eq!(info.info_size, raw.len());
    assert_eq!(info.files.len(), 1);
    assert_eq!(info.files[0].path, vec![b"test.bin".to_vec()]);
    assert_eq!(info.path_encoding, TextEncoding::UTF8);
    assert!(info.warnings.is_empty());
    assert!(info.extra.is_none());
}

#[test]
fn multi_file_v1_full_capture() {
    let files = vec![
        with(
            v1_file(&["Show", "S01E01.mkv"], 30_000),
            "md5sum",
            b("0123456789abcdef0123456789ABCDEF"),
        ),
        with(
            d(vec![
                ("length", i(2_768)),
                ("path", path(&[".pad", "2768"])),
            ]),
            "attr",
            b("p"),
        ),
        with(
            with(v1_file(&["run.sh"], 0), "attr", b("xl")),
            "symlink path",
            path(&["bin", "real.sh"]),
        ),
        with(v1_file(&["Show", "hidden.nfo"], 100), "sha1", b([7u8; 20])),
        v1_file(&["_____padding_file_0_"], 50),
        with(v1_file(&["bad.bin"], 1), "ed2k", b("nothex")),
    ];
    let v = with(
        with(
            with(multi("Show.Pack", files, 16_384, 2), "private", i(1)),
            "source",
            b("TRK"),
        ),
        "x_cross_seed",
        b("abc"),
    );
    let info = parse(&v).unwrap();
    assert!(!info.single_file);
    assert!(info.private);
    assert_eq!(info.source.as_deref(), Some(&b"TRK"[..]));
    assert_eq!(info.files.len(), 6);
    assert_eq!(info.total_size, 30_000 + 100 + 1);
    assert_eq!(info.path_string(&info.files[0]), "Show/S01E01.mkv");
    assert_eq!(
        info.files[0].hashes.md5.unwrap(),
        [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef
        ]
    );
    assert!(info.files[1].is_padding());
    assert!(info.files[2].attrs.contains(FileAttrs::SYMLINK));
    assert!(info.files[2].attrs.contains(FileAttrs::EXECUTABLE));
    assert_eq!(
        info.files[2].symlink_target,
        Some(vec![b"bin".to_vec(), b"real.sh".to_vec()])
    );
    assert_eq!(info.files[3].hashes.sha1, Some([7u8; 20]));
    assert!(info.files[4].is_padding(), "legacy BitComet padding name");
    assert!(info.files[5].hashes.ed2k.is_none());
    assert!(info.warnings.contains(&Warning::BadFileHash));
    assert_eq!(info.extra.as_deref(), Some(&b"d12:x_cross_seed3:abce"[..]));
}

#[test]
fn piece_count_mismatch_is_a_warning() {
    let info = parse(&multi("x", vec![v1_file(&["a"], 40_000)], 16_384, 2)).unwrap();
    assert_eq!(
        info.warnings,
        vec![Warning::PieceCountMismatch {
            expected: 3,
            actual: 2
        }]
    );
}

#[test]
fn suspicious_paths_are_flagged() {
    let info = parse(&multi("x", vec![v1_file(&["..", "etc"], 1)], 16_384, 1)).unwrap();
    assert!(info.warnings.contains(&Warning::SuspiciousPath));
}

fn v2_leaf(len: i64, root: u8) -> OwnedValue {
    let mut props = vec![("length", i(len))];
    if len > 0 {
        props.push(("pieces root", b([root; 32])));
    }
    d(vec![("", d(props))])
}

fn v2_tree() -> OwnedValue {
    d(vec![
        (
            "dir",
            d(vec![
                ("b.mkv", v2_leaf(70_000, 2)),
                ("a.txt", v2_leaf(10, 1)),
            ]),
        ),
        ("empty.dat", v2_leaf(0, 0)),
    ])
}

#[test]
fn pure_v2() {
    let v = d(vec![
        ("file tree", v2_tree()),
        ("meta version", i(2)),
        ("name", b("v2 torrent")),
        ("piece length", i(16_384)),
    ]);
    let raw = to_vec(&v);
    let info = Info::parse(&raw).unwrap();
    assert_eq!(info.version, MetaVersion::V2);
    assert!(info.v1.is_none());
    let v2 = info.v2.unwrap();
    assert_eq!(info.primary_hash(), v2.truncated());
    assert_eq!(
        info.swarm_hashes().collect::<Vec<_>>(),
        vec![v2.truncated()]
    );
    let paths: Vec<_> = info.files.iter().map(|f| info.path_string(f)).collect();
    assert_eq!(paths, ["dir/a.txt", "dir/b.mkv", "empty.dat"]);
    assert_eq!(info.files[0].pieces_root, Some([1; 32]));
    assert_eq!(info.files[2].pieces_root, None);
    // Per-file piece alignment: ceil(10/16k) + ceil(70000/16k) + 0.
    assert_eq!(info.piece_count, 1 + 5);
    assert!(info.warnings.is_empty());
}

fn hybrid(v1_sizes: (i64, i64)) -> OwnedValue {
    let files = vec![
        v1_file(&["dir", "a.txt"], v1_sizes.0),
        with(v1_file(&[".pad", "16374"], 16_374), "attr", b("p")),
        v1_file(&["dir", "b.mkv"], v1_sizes.1),
        with(v1_file(&[".pad", "11920"], 11_920), "attr", b("p")),
        v1_file(&["empty.dat"], 0),
    ];
    with(
        with(multi("hy", files, 16_384, 6), "file tree", v2_tree()),
        "meta version",
        i(2),
    )
}

#[test]
fn hybrid_attaches_pieces_roots() {
    let info = parse(&hybrid((10, 70_000))).unwrap();
    assert_eq!(info.version, MetaVersion::Hybrid);
    assert!(info.v1.is_some() && info.v2.is_some());
    assert_eq!(info.swarm_hashes().count(), 2);
    assert_eq!(info.files.len(), 5);
    assert_eq!(info.files[0].pieces_root, Some([1; 32]));
    assert_eq!(info.files[2].pieces_root, Some([2; 32]));
    assert_eq!(info.total_size, 70_010);
    assert!(info.warnings.is_empty(), "{:?}", info.warnings);
}

#[test]
fn hybrid_sizes_must_agree() {
    assert_eq!(
        Info::parse(&to_vec(&hybrid((10, 69_999)))),
        Err(Error::Invalid {
            field: "file tree",
            reason: "doesn't match the file list"
        })
    );
}

#[test]
fn legacy_encoding_is_detected_and_raw_bytes_kept() {
    let gbk = |s: &str| encoding_rs::GBK.encode(s).0.into_owned();
    let files = vec![
        d(vec![
            ("length", i(1)),
            ("path", l(vec![b(gbk("第一集 高清中文字幕.mkv"))])),
        ]),
        d(vec![
            ("length", i(1)),
            ("path", l(vec![b(gbk("第二集 高清中文字幕.mkv"))])),
        ]),
    ];
    let v = d(vec![
        ("files", l(files)),
        ("name", b(gbk("电视剧合集"))),
        ("piece length", i(16_384)),
        ("pieces", pieces(1)),
    ]);
    let info = parse(&v).unwrap();
    assert_ne!(info.path_encoding, TextEncoding::UTF8);
    assert_eq!(info.name.decode(), "电视剧合集");
    assert_eq!(info.path_string(&info.files[1]), "第二集 高清中文字幕.mkv");
    assert_eq!(info.files[0].path[0], gbk("第一集 高清中文字幕.mkv"));
}

#[test]
fn utf8_keys_take_precedence() {
    let files = vec![d(vec![
        ("length", i(1)),
        ("path", l(vec![b(b"\xb5\xda\xd2\xbb")])),
        ("path.utf-8", path(&["第一"])),
    ])];
    let v = with(multi("??", files, 16_384, 1), "name.utf-8", b("名字"));
    let info = parse(&v).unwrap();
    assert_eq!(info.path_encoding, TextEncoding::UTF8);
    assert_eq!(info.name.decode(), "名字");
    assert_eq!(info.path_string(&info.files[0]), "第一");
}

#[test]
fn info_without_pieces_strips_only_pieces() {
    let v = multi("x", vec![v1_file(&["a"], 5)], 16_384, 1);
    let stripped = info_without_pieces(&to_vec(&v)).unwrap();
    assert_eq!(stripped, to_vec(&without(v, "pieces")));
}

#[test]
fn rejections() {
    let base = multi("x", vec![v1_file(&["a"], 5)], 16_384, 1);
    let cases: Vec<(OwnedValue, &str)> = vec![
        (without(base.clone(), "name"), "missing field \"name\""),
        (without(base.clone(), "pieces"), "missing field \"pieces\""),
        (
            without(base.clone(), "files"),
            "missing field \"length or files\"",
        ),
        (with(base.clone(), "length", i(5)), "both length and files"),
        (with(base.clone(), "files", l(vec![])), "empty file list"),
        (
            with(base.clone(), "files", l(vec![v1_file(&["a"], -1)])),
            "negative",
        ),
        (
            with(base.clone(), "files", l(vec![v1_file(&[], 1)])),
            "empty path",
        ),
        (
            // Only padding may omit its path, and only symlinks their length.
            with(base.clone(), "files", l(vec![d(vec![("length", i(1))])])),
            "missing field \"path\"",
        ),
        (
            with(
                base.clone(),
                "files",
                l(vec![d(vec![("attr", b("hx")), ("path", path(&["a"]))])]),
            ),
            "missing field \"length\"",
        ),
        (
            d(vec![
                (
                    "file tree",
                    d(vec![("f", d(vec![("", d(vec![("attr", b("x"))]))]))]),
                ),
                ("meta version", i(2)),
                ("name", b("x")),
                ("piece length", i(16_384)),
            ]),
            "missing field \"length\"",
        ),
        (with(base.clone(), "pieces", b([0; 19])), "multiple of 20"),
        (with(base.clone(), "piece length", i(0)), "zero"),
        (with(base.clone(), "meta version", i(3)), "meta version 3"),
        (with(base.clone(), "name", i(3)), "should be a byte string"),
        (
            with(
                base.clone(),
                "files",
                l(vec![
                    v1_file(&["a"], i64::MAX),
                    v1_file(&["b"], i64::MAX),
                    v1_file(&["c"], 2),
                ]),
            ),
            "overflows",
        ),
        (
            with(
                with(base.clone(), "meta version", i(2)),
                "piece length",
                i(1000),
            ),
            "power of two",
        ),
        (
            d(vec![
                (
                    "file tree",
                    d(vec![(
                        "f",
                        d(vec![("", d(vec![("length", i(1))])), ("g", v2_leaf(1, 1))]),
                    )]),
                ),
                ("meta version", i(2)),
                ("name", b("x")),
                ("piece length", i(16_384)),
            ]),
            "both a file and a directory",
        ),
        (
            // Fits in u64 but not in a SQLite integer.
            with(
                base.clone(),
                "files",
                l(vec![v1_file(&["a"], i64::MAX), v1_file(&["b"], 1)]),
            ),
            "overflows",
        ),
        (b("not a dict"), "should be a dictionary"),
    ];
    for (v, expected) in cases {
        let err = parse(&v).unwrap_err().to_string();
        assert!(
            err.contains(expected),
            "{err:?} should mention {expected:?}"
        );
    }
}

#[test]
fn limits_are_enforced() {
    let opts = ParseOptions {
        limits: Limits {
            max_files: 2,
            max_path_depth: 3,
            max_path_bytes: 10,
            max_info_bytes: 400,
            ..Limits::DEFAULT
        },
        encoding_hint: None,
    };
    let check = |v: OwnedValue, expected: &str| {
        let err = Info::parse_with(&to_vec(&v), &opts)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(expected),
            "{err:?} should mention {expected:?}"
        );
    };
    let f = |segs: &[&str]| v1_file(segs, 1);
    check(
        multi("x", vec![f(&["a"]), f(&["b"]), f(&["c"])], 16_384, 1),
        "file count",
    );
    check(
        multi("x", vec![f(&["a", "b", "c", "d"])], 16_384, 1),
        "path depth",
    );
    check(
        multi("x", vec![f(&["abcdef", "ghijkl"])], 16_384, 1),
        "path length",
    );
    check(
        multi("x", vec![f(&["a"])], 16_384, 20),
        "over the 400-byte limit",
    );
}

#[test]
fn torrent_file_fields() {
    let info = multi("x", vec![v1_file(&["a"], 5)], 16_384, 1);
    let mut top = BTreeMap::new();
    top.insert(b"info".to_vec(), info.clone());
    top.insert(b"announce".to_vec(), b("udp://fallback"));
    top.insert(
        b"announce-list".to_vec(),
        l(vec![
            l(vec![b("udp://a"), b("udp://b")]),
            l(vec![]),
            l(vec![b("http://c")]),
        ]),
    );
    top.insert(b"creation date".to_vec(), i(1_700_000_000));
    top.insert(b"created by".to_vec(), b("mktorrent 1.1"));
    top.insert(b"comment".to_vec(), b(b"caf\xe9"));
    top.insert(b"encoding".to_vec(), b("windows-1252"));
    top.insert(b"url-list".to_vec(), b("http://seed"));
    let t = TorrentFile::parse(&to_vec(&OwnedValue::Dict(top.clone()))).unwrap();
    assert_eq!(t.info, parse(&info).unwrap());
    assert_eq!(
        t.announce,
        vec![vec!["udp://a", "udp://b"], vec!["http://c"]]
    );
    assert_eq!(t.creation_date, Some(1_700_000_000));
    assert_eq!(t.created_by.as_deref(), Some("mktorrent 1.1"));
    assert_eq!(t.comment.as_deref(), Some("café"));
    assert_eq!(t.url_list, vec!["http://seed"]);

    top.remove(&b"announce-list"[..]);
    top.insert(b"comment.utf-8".to_vec(), b("naïve"));
    top.insert(b"url-list".to_vec(), l(vec![b("http://1"), b("http://2")]));
    let t = TorrentFile::parse(&to_vec(&OwnedValue::Dict(top))).unwrap();
    assert_eq!(t.announce, vec![vec!["udp://fallback"]]);
    assert_eq!(t.comment.as_deref(), Some("naïve"));
    assert_eq!(t.url_list, vec!["http://1", "http://2"]);
}

#[test]
fn torrent_info_hash_uses_exact_raw_bytes() {
    // Non-canonical (unsorted) info dict: the hash must cover the bytes as
    // sent, not a canonical re-encoding.
    let info_raw = [
        &b"d4:name1:x12:piece lengthi16384e6:lengthi5e6:pieces20:"[..],
        &[0u8; 20],
        b"e",
    ]
    .concat();
    let torrent = [&b"d4:info"[..], &info_raw, b"e"].concat();
    let t = TorrentFile::parse(&torrent).unwrap();
    assert_eq!(t.info, Info::parse(&info_raw).unwrap());
    assert_eq!(t.info.info_size, info_raw.len());
}

#[test]
fn bep47_padding_and_symlink_shapes() {
    let link = |target: OwnedValue| {
        d(vec![
            ("attr", b("l")),
            ("path", path(&["link"])),
            ("symlink path", target),
        ])
    };
    let files = vec![
        v1_file(&["a"], 1),
        // An empty path list is as good as none for padding.
        d(vec![
            ("attr", b("p")),
            ("length", i(10)),
            ("path", l(vec![])),
        ]),
        link(path(&["a"])),
        // Targets go through the bounded path parser; a bad one is dropped.
        link(b("not a list")),
        link(l(vec![b("x"); 100])),
    ];
    let info = parse(&multi("x", files, 16_384, 1)).unwrap();
    assert_eq!(info.files[1].path, [b".pad".to_vec(), b"padding".to_vec()]);
    assert!(info.files[1].is_padding());
    assert_eq!(info.total_size, 1);
    assert_eq!(info.files[2].symlink_target, Some(vec![b"a".to_vec()]));
    for f in &info.files[2..] {
        assert_eq!(f.size, 0);
        assert!(f.attrs.contains(FileAttrs::SYMLINK));
    }
    assert_eq!(info.files[3].symlink_target, None);
    assert_eq!(info.files[4].symlink_target, None, "over max_path_depth");

    // An explicit length is still taken as given.
    let files = vec![with(link(path(&["a"])), "length", i(7))];
    assert_eq!(
        parse(&multi("x", files, 16_384, 1)).unwrap().files[0].size,
        7
    );
}

#[test]
fn v2_symlink_targets_are_bounded() {
    let opts = ParseOptions {
        limits: Limits {
            max_path_bytes: 8,
            ..Limits::DEFAULT
        },
        encoding_hint: None,
    };
    let link = |target: &[&str]| {
        d(vec![(
            "",
            d(vec![("attr", b("l")), ("symlink path", path(target))]),
        )])
    };
    let v = d(vec![
        (
            "file tree",
            d(vec![
                ("long", link(&["123456789"])),
                ("ok", link(&["dir", "f"])),
            ]),
        ),
        ("meta version", i(2)),
        ("name", b("x")),
        ("piece length", i(16_384)),
    ]);
    let info = Info::parse_with(&to_vec(&v), &opts).unwrap();
    assert_eq!(info.files[0].symlink_target, None);
    assert_eq!(
        info.files[1].symlink_target,
        Some(vec![b"dir".to_vec(), b"f".to_vec()])
    );
}

#[test]
fn utf8_overrides_correct_a_wrong_encoding_guess() {
    let gbk = |s: &str| encoding_rs::GBK.encode(s).0.into_owned();
    let files = vec![
        d(vec![
            ("length", i(1)),
            ("path", l(vec![b(gbk("第一集 高清"))])),
            ("path.utf-8", path(&["第一集 高清"])),
        ]),
        d(vec![
            ("length", i(1)),
            ("path", l(vec![b(gbk("第二集 高清"))])),
        ]),
    ];
    let v = multi("x", files, 16_384, 1);
    // A wrong hint stands in for a wrong statistical guess: the pair of
    // `path` and `path.utf-8` shows the creator wrote GBK.
    let opts = ParseOptions {
        encoding_hint: TextEncoding::for_label(b"euc-kr"),
        ..ParseOptions::default()
    };
    let info = Info::parse_with(&to_vec(&v), &opts).unwrap();
    assert_eq!(info.path_encoding.name(), "GBK");
    assert_eq!(info.files[1].path[0], gbk("第二集 高清"));
    assert_eq!(info.path_string(&info.files[0]), "第一集 高清");
    assert_eq!(info.path_string(&info.files[1]), "第二集 高清");

    // A pair that matches no encoding (a wrong override) changes nothing.
    let files = vec![
        d(vec![
            ("length", i(1)),
            ("path", l(vec![b(b"\xff\xfe")])),
            ("path.utf-8", path(&["第一集"])),
        ]),
        d(vec![
            ("length", i(1)),
            ("path", l(vec![b(gbk("第二集 高清"))])),
        ]),
    ];
    let info = Info::parse_with(&to_vec(&multi("x", files, 16_384, 1)), &opts).unwrap();
    assert_eq!(info.path_encoding.name(), "EUC-KR");
}

#[test]
fn resolved_paths_respect_the_byte_limit() {
    // Decoding legacy text to UTF-8 (case 3) can triple its length.
    let gbk = |s: &str| encoding_rs::GBK.encode(s).0.into_owned();
    let files = |target: Vec<u8>, extra: &[u8]| {
        vec![
            d(vec![
                ("length", i(1)),
                ("path", path(&["???"])),
                ("path.utf-8", path(&["한국어"])),
            ]),
            d(vec![
                ("length", i(1)),
                (
                    "path",
                    l(vec![b(
                        [gbk("第二集 高清中文字幕"), extra.to_vec()].concat()
                    )]),
                ),
            ]),
            d(vec![
                ("attr", b("l")),
                ("path", l(vec![b(gbk("最新一集"))])),
                ("symlink path", l(vec![b(target)])),
            ]),
        ]
    };
    let max = Limits::DEFAULT.max_path_bytes;
    let info = parse(&multi("x", files(vec![0xff; max], b""), 16_384, 1)).unwrap();
    assert_eq!(info.path_encoding, TextEncoding::UTF8);
    assert!(info.files[2].attrs.contains(FileAttrs::SYMLINK));
    assert_eq!(info.files[2].symlink_target, None, "grew past the limit");
    for f in &info.files {
        assert!(f.path.iter().map(Vec::len).sum::<usize>() <= max);
    }

    let err = parse(&multi("x", files(b"t".to_vec(), &[0xff; 3000]), 16_384, 1)).unwrap_err();
    assert_eq!(
        err,
        Error::LimitExceeded {
            what: "path length",
            limit: max
        }
    );
}

#[test]
fn non_charset_hints_are_ignored() {
    let files = vec![d(vec![
        ("length", i(1)),
        ("path", l(vec![b(b"caf\xe9 cr\xe8me")])),
    ])];
    let v = multi("x", files, 16_384, 1);
    for label in [&b"utf-16le"[..], b"replacement", b"x-user-defined"] {
        let opts = ParseOptions {
            encoding_hint: TextEncoding::for_label(label),
            ..ParseOptions::default()
        };
        let info = Info::parse_with(&to_vec(&v), &opts).unwrap();
        assert!(
            ["windows-1252", "ISO-8859-2", "ISO-8859-15"].contains(&info.path_encoding.name()),
            "{label:?} gave {:?}",
            info.path_encoding
        );
    }
}

#[test]
fn raw_info_is_the_hashed_span_whatever_the_encoding_key_says() {
    // A GBK name; the top-level `encoding` key lies outside the hash.
    let info_raw = [
        &b"d6:lengthi5e4:name4:"[..],
        &[0xd6, 0xd0, 0xce, 0xc4],
        b"12:piece lengthi16384e6:pieces20:",
        &[0u8; 20],
        b"e",
    ]
    .concat();
    let file = |enc: &str| {
        [
            format!("d8:encoding{}:{enc}4:info", enc.len()).as_bytes(),
            &info_raw,
            b"e",
        ]
        .concat()
    };
    let (a, b) = (file("windows-1252"), file("shift_jis"));
    let ra = TorrentFile::raw_info(&a, &Limits::DEFAULT).unwrap();
    let rb = TorrentFile::raw_info(&b, &Limits::DEFAULT).unwrap();
    assert_eq!(ra, &info_raw[..]);
    assert_eq!(rb, &info_raw[..]);
    // Parsed with no hint, both are the same Info, as from BEP 9.
    assert_eq!(Info::parse(ra).unwrap(), Info::parse(rb).unwrap());
    // The whole-file parse takes the hint, which is why callers that
    // judge names use the raw span.
    assert_ne!(
        TorrentFile::parse(&a).unwrap().info.name,
        TorrentFile::parse(&b).unwrap().info.name
    );
    assert!(matches!(
        TorrentFile::raw_info(b"d4:infoi1ee", &Limits::DEFAULT),
        Err(Error::WrongType { .. })
    ));
    assert!(matches!(
        TorrentFile::raw_info(b"de", &Limits::DEFAULT),
        Err(Error::MissingField("info"))
    ));
}

/// Options with only the two combined path budgets changed.
fn budget(segments: usize, bytes: usize) -> ParseOptions {
    ParseOptions {
        limits: Limits {
            max_total_path_segments: segments,
            max_total_path_bytes: bytes,
            ..Limits::DEFAULT
        },
        encoding_hint: None,
    }
}

/// Parses `v` at exactly its cost, then one segment and one byte under it.
fn holds_at_the_edge(v: &OwnedValue, segments: usize, bytes: usize) {
    holds_at_the_edge_in(v, segments, bytes, None);
}

fn holds_at_the_edge_in(
    v: &OwnedValue,
    segments: usize,
    bytes: usize,
    encoding_hint: Option<TextEncoding>,
) {
    let raw = to_vec(v);
    let budget = |segments, bytes| ParseOptions {
        encoding_hint,
        ..budget(segments, bytes)
    };
    assert!(Info::parse_with(&raw, &budget(segments, bytes)).is_ok());
    assert_eq!(
        Info::parse_with(&raw, &budget(segments - 1, bytes)),
        Err(Error::LimitExceeded {
            what: "total path segments",
            limit: segments - 1
        })
    );
    assert_eq!(
        Info::parse_with(&raw, &budget(segments, bytes - 1)),
        Err(Error::LimitExceeded {
            what: "total path bytes",
            limit: bytes - 1
        })
    );
}

#[test]
fn combined_path_budget_counts_every_layout() {
    // v1: dir/a.txt, dir/b.mkv and a link whose target is a/b.
    let files = vec![
        v1_file(&["dir", "a.txt"], 1),
        v1_file(&["dir", "b.mkv"], 1),
        d(vec![
            ("attr", b("l")),
            ("path", path(&["link"])),
            ("symlink path", path(&["a", "b"])),
        ]),
    ];
    holds_at_the_edge(&multi("x", files, 16_384, 1), 2 + 2 + 1 + 2, 8 + 8 + 4 + 2);

    // A single file is charged its name.
    let single = d(vec![
        ("length", i(1)),
        ("name", b("single")),
        ("piece length", i(16_384)),
        ("pieces", pieces(1)),
    ]);
    holds_at_the_edge(&single, 1, 6);

    // v2: each file is charged its whole path, the shared `dir` included.
    let v2 = d(vec![
        ("file tree", v2_tree()),
        ("meta version", i(2)),
        ("name", b("v2")),
        ("piece length", i(16_384)),
    ]);
    holds_at_the_edge(&v2, 2 + 2 + 1, 8 + 8 + 9);

    // Hybrid: the stored v1 list costs more than the tree, so it decides.
    holds_at_the_edge(&hybrid((10, 70_000)), 2 + 2 + 2 + 2 + 1, 8 + 9 + 8 + 9 + 9);

    // Hybrid: here the tree costs more than the v1 list, so it decides.
    // The v1 path is GBK (2 bytes a character), the tree's UTF-8 (3).
    let gbk = encoding_rs::GBK.encode("第一集").0.into_owned();
    let v1 = d(vec![("length", i(1)), ("path", l(vec![b(gbk)]))]);
    let tree = d(vec![("第一集", v2_leaf(1, 1))]);
    let wide_tree = with(
        with(multi("hy", vec![v1], 16_384, 1), "file tree", tree),
        "meta version",
        i(2),
    );
    let hint = Some(TextEncoding::from_encoding(encoding_rs::GBK));
    holds_at_the_edge_in(&wide_tree, 1, 9, hint);
}

#[test]
fn combined_path_budget_holds_after_decoding() {
    // Legacy GBK paths decoded to UTF-8 (one labelled path can't be written
    // in GBK) grow past a byte budget the input bytes fit in.
    let gbk = |s: &str| encoding_rs::GBK.encode(s).0.into_owned();
    let files = vec![
        d(vec![
            ("length", i(1)),
            ("path", path(&["???"])),
            ("path.utf-8", path(&["한국어"])),
        ]),
        d(vec![
            ("length", i(1)),
            (
                "path",
                l(vec![b(
                    [gbk("第二集 高清中文字幕"), vec![0xff; 1000]].concat()
                )]),
            ),
        ]),
    ];
    let raw = to_vec(&multi("x", files, 16_384, 1));
    let input_bytes = 9 + 19 + 1000;
    let info = Info::parse_with(&raw, &budget(10, input_bytes * 4)).unwrap();
    assert_eq!(info.path_encoding, TextEncoding::UTF8);
    let built: usize = info.files.iter().flat_map(|f| &f.path).map(Vec::len).sum();
    assert!(built > input_bytes + 1000, "decoding grew the paths");
    assert_eq!(
        Info::parse_with(&raw, &budget(10, input_bytes)),
        Err(Error::LimitExceeded {
            what: "total path bytes",
            limit: input_bytes
        })
    );
}

#[test]
fn budget_fuzz_seeds_reach_the_file_tree() {
    let seed = |name: &str| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/seeds/metainfo")
            .join(name);
        Info::parse(&std::fs::read(path).unwrap()).unwrap()
    };
    let deep = seed("budget-deep-tree.info");
    assert_eq!(deep.files.len(), 1);
    assert_eq!(deep.files[0].path.len(), Limits::DEFAULT.max_path_depth);
    assert_eq!(seed("budget-wide-tree.info").files.len(), 256);
    // The tree is walked and paired with the file list, which differs.
    let raw = |name: &str| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/seeds/metainfo")
            .join(name);
        std::fs::read(path).unwrap()
    };
    assert_eq!(
        Info::parse(&raw("budget-hybrid-mismatch.info")),
        Err(Error::Invalid {
            field: "file tree",
            reason: "doesn't match the file list"
        })
    );
    let paths: Vec<_> = seed("budget-noncanonical.info")
        .files
        .iter()
        .map(|f| f.path.concat())
        .collect();
    assert_eq!(paths, [&b"ab"[..], b"ay", b"z"]);
}

fn gbk(s: &str) -> Vec<u8> {
    encoding_rs::GBK.encode(s).0.into_owned()
}

fn shift_jis(s: &str) -> Vec<u8> {
    encoding_rs::SHIFT_JIS.encode(s).0.into_owned()
}

/// Each field that is valid UTF-8 reads as UTF-8; the rest read in the
/// detected encoding.
#[test]
fn each_field_reads_as_utf8_where_it_is_utf8() {
    let legacy = "第一集 高清中文字幕版本";
    let files = vec![
        d(vec![("length", i(1)), ("path", l(vec![b(gbk(legacy))]))]),
        d(vec![("length", i(1)), ("path", path(&["Ελληνικά.txt"]))]),
    ];
    let info = parse(&multi("Συλλογή ταινιών", files, 16_384, 1)).unwrap();
    assert_eq!(info.name.decode(), "Συλλογή ταινιών");
    assert_eq!(info.name.encoding, TextEncoding::UTF8);
    assert_eq!(info.path_string(&info.files[0]), legacy);
    assert_eq!(info.path_string(&info.files[1]), "Ελληνικά.txt");

    // The UTF-8 text GBK can write keeps the legacy bytes.
    let files = vec![
        d(vec![("length", i(1)), ("path", l(vec![b(gbk(legacy))]))]),
        d(vec![("length", i(1)), ("path", path(&["高清.txt"]))]),
    ];
    let info = parse(&multi("x", files, 16_384, 1)).unwrap();
    assert_eq!(info.path_encoding.name(), "GBK");
    assert_eq!(info.files[0].path, vec![gbk(legacy)]);
    assert_eq!(info.path_string(&info.files[1]), "高清.txt");

    // A single-file torrent: the name is the path.
    let v = d(vec![
        ("length", i(1)),
        ("name", b("Ελληνικά.txt")),
        ("piece length", i(16_384)),
        ("pieces", pieces(1)),
    ]);
    let info = parse(&v).unwrap();
    assert_eq!(info.path_string(&info.files[0]), "Ελληνικά.txt");

    // Symlink targets follow the same rule.
    let files = vec![
        d(vec![
            ("length", i(1)),
            (
                "path",
                l(vec![b(shift_jis("日本語のファイル名とフォルダ"))]),
            ),
        ]),
        d(vec![
            ("attr", b("l")),
            ("path", path(&["link"])),
            ("symlink path", path(&["Ελληνικά"])),
        ]),
    ];
    let info = parse(&multi("x", files, 16_384, 1)).unwrap();
    let target = &info.files[1].symlink_target.as_ref().unwrap()[0];
    assert_eq!(info.path_encoding.decode(target), "Ελληνικά");
}

/// A legacy field that is valid UTF-8 must agree with its `.utf-8` twin,
/// or stand in for it with placeholders.
#[test]
fn a_legacy_field_and_its_twin_agree() {
    let named = |legacy: &[u8], twin: &str| {
        let v = multi("x", vec![v1_file(&["a"], 1)], 16_384, 1);
        with(with(v, "name", b(legacy)), "name.utf-8", b(twin))
    };
    let pathed = |legacy: &[u8], twin: &str| {
        let f = d(vec![
            ("length", i(1)),
            ("path", l(vec![b(legacy)])),
            ("path.utf-8", path(&[twin])),
        ]);
        multi("x", vec![f], 16_384, 1)
    };
    let accepted: &[(&[u8], &str)] = &[
        (b"same", "same"),
        ("Ελληνικά".as_bytes(), "Ελληνικά"),
        (b"???", "한국어"),
        (b"? ?.srt", "한 국.srt"),
        ("\u{fffd}.srt".as_bytes(), "한.srt"),
        (b"a??b", "a\u{1f600}b"),
        ("a\u{fffd}b".as_bytes(), "a\u{1f600}b"),
        ("\u{fffd}?".as_bytes(), "한국어 자막"),
        (&[0xb8, 0xdf, 0xc7, 0xe5], "高清"),
    ];
    for (legacy, twin) in accepted {
        assert!(parse(&named(legacy, twin)).is_ok(), "name {twin}");
        assert!(parse(&pathed(legacy, twin)).is_ok(), "path {twin}");
    }
    let refused: &[(&[u8], &str)] = &[
        (b"other", "same"),
        ("Ελληνικά".as_bytes(), "Ελληνικα"),
        (b"?.srt", "한국.srt"),
        (b"a?b", "ab"),
        (b"?x", "한"),
        // One ASCII character off.
        (b"samf", "same"),
        (b"?.srx", "한.srt"),
        // Placeholders beside another non-ASCII character.
        ("?é".as_bytes(), "한국"),
        ("\u{fffd}ü.srt".as_bytes(), "한국.srt"),
        // A placeholder count that is neither one per character nor one
        // per UTF-16 unit.
        (b"??.srt", "한.srt"),
        (b"?x", "\u{1f600}x"),
        (b"???x", "\u{1f600}x"),
        ("\u{fffd}\u{fffd}x".as_bytes(), "\u{1f600}x"),
    ];
    // Paths of a different length.
    for (legacy, twin) in [(&["a"][..], &["a", "b"][..]), (&["a", "b"], &["a"])] {
        let f = d(vec![
            ("length", i(1)),
            ("path", path(legacy)),
            ("path.utf-8", path(twin)),
        ]);
        let got = parse(&multi("x", vec![f], 16_384, 1));
        assert!(
            matches!(
                got,
                Err(Error::Invalid {
                    field: "path.utf-8",
                    ..
                })
            ),
            "{legacy:?} {twin:?}: {got:?}"
        );
    }
    for (legacy, twin) in refused {
        let name = parse(&named(legacy, twin));
        assert!(
            matches!(
                name,
                Err(Error::Invalid {
                    field: "name.utf-8",
                    ..
                })
            ),
            "name {twin}: {name:?}"
        );
        let path = parse(&pathed(legacy, twin));
        assert!(
            matches!(
                path,
                Err(Error::Invalid {
                    field: "path.utf-8",
                    ..
                })
            ),
            "path {twin}: {path:?}"
        );
    }
}

/// A `.utf-8` key that is present but can't be read refuses the torrent,
/// unless it holds the plain field's own bytes.
#[test]
fn an_unreadable_twin_must_hold_the_plain_bytes() {
    let long = vec![b'a'; Limits::DEFAULT.max_path_bytes + 1];
    let pathed = |legacy: OwnedValue, twin: OwnedValue| {
        let f = d(vec![
            ("length", i(1)),
            ("path", legacy),
            ("path.utf-8", twin),
        ]);
        parse(&multi("x", vec![f], 16_384, 1))
    };
    let refused = [
        (l(vec![b("a.txt")]), l(vec![b(b"b\xff.txt")])),
        (l(vec![b("a.txt")]), l(vec![b(&long)])),
        (l(vec![b("a.txt")]), l(vec![i(1)])),
        (l(vec![b("a.txt")]), b("a.txt")),
        (l(vec![b("a.txt")]), l(vec![])),
    ];
    for (legacy, twin) in refused {
        let got = pathed(legacy, twin.clone());
        assert!(
            matches!(
                got,
                Err(Error::Invalid {
                    field: "path.utf-8",
                    ..
                })
            ),
            "{twin:?}: {got:?}"
        );
    }
    // Byte-equal to `path`: `path` is used.
    let info = pathed(l(vec![b(b"a\xff.txt")]), l(vec![b(b"a\xff.txt")])).unwrap();
    assert_eq!(info.files[0].path, vec![b"a\xff.txt".to_vec()]);

    let named = |name: &[u8], twin: OwnedValue| {
        let v = multi("x", vec![v1_file(&["a"], 1)], 16_384, 1);
        parse(&with(with(v, "name", b(name)), "name.utf-8", twin))
    };
    let long = vec![0xff; Limits::DEFAULT.max_name_bytes + 1];
    for twin in [b(b"b\xff"), b(&long), i(1)] {
        let got = named(b"a", twin.clone());
        assert!(
            matches!(
                got,
                Err(Error::Invalid {
                    field: "name.utf-8",
                    ..
                })
            ),
            "{twin:?}: {got:?}"
        );
    }
    let info = named(b"a\xff", b(b"a\xff")).unwrap();
    assert_eq!(info.name.raw, b"a\xff");
}

/// A plain `name` or `path` that isn't UTF-8 reads in the torrent's legacy
/// encoding as its `.utf-8` twin does.
#[test]
fn a_plain_field_reads_as_its_twin() {
    let gbk = |s: &str| encoding_rs::GBK.encode(s).0.into_owned();
    let named = |plain: Vec<u8>, twin: &str| {
        let v = multi("x", vec![v1_file(&["a"], 1)], 16_384, 1);
        with(with(v, "name", b(plain)), "name.utf-8", b(twin))
    };
    let pathed = |plain: Vec<Vec<u8>>, twin: &[&str]| {
        // A second legacy file gives detection enough GBK text.
        let f = d(vec![
            ("length", i(1)),
            ("path", l(plain.into_iter().map(b).collect())),
            ("path.utf-8", path(twin)),
        ]);
        let g = d(vec![
            ("length", i(1)),
            ("path", l(vec![b(gbk("第二集 高清中文字幕"))])),
        ]);
        multi("x", vec![f, g], 16_384, 1)
    };
    let twin = "第一集 高清中文字幕";
    let info = parse(&named(gbk(twin), twin)).unwrap();
    assert_eq!(info.name.decode(), twin);
    assert_eq!(info.legacy_encoding.name(), "GBK");
    assert!(parse(&pathed(vec![gbk(twin)], &[twin])).is_ok());
    // Another text, a segment more, or one ASCII character off: refused.
    let refused = [
        pathed(vec![gbk("第三集 高清中文字幕")], &[twin]),
        pathed(vec![gbk("第一集"), gbk("高清中文字幕")], &[twin]),
        pathed(
            vec![gbk("第一集 高清中文字幕.mkv")],
            &[&format!("{twin}.mkx")],
        ),
        named(gbk("电视剧合集 第二季 高清版本"), twin),
    ];
    for v in &refused {
        assert!(
            matches!(parse(v), Err(Error::Invalid { .. })),
            "{:?}",
            parse(v)
        );
    }
}

/// The legacy encoding is reported where only the plain fields beside
/// twins are in it, and is UTF-8 where every field is UTF-8.
#[test]
fn the_legacy_encoding_is_reported() {
    let gbk = |s: &str| encoding_rs::GBK.encode(s).0.into_owned();
    let twin = "第一集 高清中文字幕";
    let f = d(vec![
        ("length", i(1)),
        ("path", l(vec![b(gbk(twin))])),
        ("path.utf-8", path(&[twin])),
    ]);
    let info = parse(&multi("Plain", vec![f], 16_384, 1)).unwrap();
    assert_eq!(info.path_encoding, TextEncoding::UTF8);
    assert_eq!(info.legacy_encoding.name(), "GBK");
    let view = info.other_readings(1 << 20).unwrap().unwrap();
    assert!(view.paths[0][0].ends_with(twin));
    assert_ne!(view.paths[0][0], twin);
    let info = parse(&multi("Plain", vec![v1_file(&[twin], 1)], 16_384, 1)).unwrap();
    assert_eq!(info.legacy_encoding, TextEncoding::UTF8);
    assert_eq!(info.other_readings(1 << 20), Ok(None));
}
