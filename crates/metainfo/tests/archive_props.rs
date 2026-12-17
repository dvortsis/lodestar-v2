//! Property tests for `archive_safe`: it never panics, accepts the plain
//! dicts creators write, and refuses them once anything is added.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, archive_safe, info_without_pieces};
use proptest::prelude::*;

fn segment() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        3 => "[A-Za-z0-9 ._-]{1,12}".prop_map(String::into_bytes),
        1 => prop::collection::vec(any::<u8>(), 1..12),
    ]
}

fn path() -> impl Strategy<Value = Vec<Vec<u8>>> {
    prop::collection::vec(segment(), 1..4).prop_filter("padding-like", |p| p[0] != b".pad")
}

fn entries(e: Vec<(&str, OwnedValue)>) -> Vec<(Vec<u8>, OwnedValue)> {
    e.into_iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v))
        .collect()
}

fn list(p: &[Vec<u8>]) -> OwnedValue {
    OwnedValue::List(p.iter().cloned().map(OwnedValue::Bytes).collect())
}

/// A plain v1 dict: a name, files with paths and sizes, and with `twin`
/// each name and path also given as an identical `.utf-8` variant.
fn plain(name: &[u8], files: &[Vec<Vec<u8>>], twin: bool) -> Vec<(Vec<u8>, OwnedValue)> {
    let files = files
        .iter()
        .map(|p| {
            let mut e = entries(vec![("length", OwnedValue::Int(7)), ("path", list(p))]);
            if twin {
                e.push((b"path.utf-8".to_vec(), list(p)));
            }
            OwnedValue::Dict(e.into_iter().collect())
        })
        .collect();
    let mut e = entries(vec![
        ("files", OwnedValue::List(files)),
        ("name", OwnedValue::Bytes(name.to_vec())),
        ("piece length", OwnedValue::Int(16384)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]);
    if twin {
        e.push((b"name.utf-8".to_vec(), OwnedValue::Bytes(name.to_vec())));
    }
    e
}

fn enc(e: Vec<(Vec<u8>, OwnedValue)>) -> Vec<u8> {
    to_vec(&OwnedValue::Dict(e.into_iter().collect()))
}

proptest! {
    #[test]
    fn never_panics(raw in prop::collection::vec(any::<u8>(), 0..256)) {
        let _ = archive_safe(&raw);
        let mut d = b"d".to_vec();
        d.extend(&raw);
        let _ = archive_safe(&d);
    }

    #[test]
    fn plain_dicts_are_kept(
        name in segment(),
        files in prop::collection::vec(path(), 1..5),
        twin in any::<bool>(),
    ) {
        let raw = enc(plain(&name, &files, twin));
        prop_assume!(Info::parse(&raw).is_ok());
        prop_assert!(archive_safe(&raw));
        prop_assert!(archive_safe(&info_without_pieces(&raw).unwrap()));
    }

    #[test]
    fn any_added_key_is_refused(
        name in segment(),
        files in prop::collection::vec(path(), 1..5),
        key in "[a-z]{1,8}",
        value in segment(),
    ) {
        let known = [
            "attr", "ed2k", "file tree", "files", "length", "md5sum", "meta version", "name",
            "name.utf-8", "piece length", "pieces", "private", "sha1",
        ];
        prop_assume!(!known.contains(&key.as_str()));
        let mut e = plain(&name, &files, false);
        e.push((key.into_bytes(), OwnedValue::Bytes(value)));
        prop_assert!(!archive_safe(&enc(e)));
    }
}

/// Every byte string in `v` that isn't a structural key or a fixed-form
/// field, with the parent key it sits under.
fn texts<'a>(v: &'a OwnedValue, under: &[u8], out: &mut Vec<&'a [u8]>) {
    const KEYS: &[&[u8]] = &[
        b"attr",
        b"ed2k",
        b"file tree",
        b"files",
        b"length",
        b"md5sum",
        b"meta version",
        b"name",
        b"name.utf-8",
        b"path",
        b"path.utf-8",
        b"piece length",
        b"pieces",
        b"pieces root",
        b"private",
        b"sha1",
        b"symlink path",
        b"",
    ];
    const FIXED: &[&[u8]] = &[
        b"attr",
        b"ed2k",
        b"md5sum",
        b"pieces",
        b"pieces root",
        b"sha1",
    ];
    match v {
        OwnedValue::Bytes(b) if !FIXED.contains(&under) => out.push(b),
        OwnedValue::List(l) => l.iter().for_each(|x| texts(x, under, out)),
        OwnedValue::Dict(d) => {
            for (k, x) in d {
                // Inside a file tree every key but "" is a name.
                if (under == b"file tree" && !k.is_empty()) || !KEYS.contains(&k.as_slice()) {
                    out.push(k);
                }
                let next: &[u8] = if under == b"file tree" && !k.is_empty() {
                    b"file tree"
                } else {
                    k
                };
                texts(x, next, out);
            }
        }
        _ => {}
    }
}

/// ASCII names: the parser stores them byte for byte, so the oracle can
/// compare bytes.
fn ascii() -> impl Strategy<Value = Vec<u8>> {
    "[A-Za-z0-9 ._-]{1,12}".prop_map(String::into_bytes)
}

fn ascii_path() -> impl Strategy<Value = Vec<Vec<u8>>> {
    prop::collection::vec(ascii(), 1..4).prop_filter("padding-like", |p| p[0] != b".pad")
}

fn tree_of(paths: &[Vec<Vec<u8>>], extra_dir: Option<Vec<u8>>) -> OwnedValue {
    use std::collections::BTreeMap;
    fn put(node: &mut BTreeMap<Vec<u8>, OwnedValue>, path: &[Vec<u8>]) {
        if path.len() == 1 {
            let leaf = OwnedValue::Dict(
                [(
                    Vec::new(),
                    OwnedValue::Dict(
                        [
                            (b"length".to_vec(), OwnedValue::Int(7)),
                            (b"pieces root".to_vec(), OwnedValue::Bytes(vec![1; 32])),
                        ]
                        .into_iter()
                        .collect(),
                    ),
                )]
                .into_iter()
                .collect(),
            );
            node.insert(path[0].clone(), leaf);
            return;
        }
        let child = node
            .entry(path[0].clone())
            .or_insert_with(|| OwnedValue::Dict(Default::default()));
        if let OwnedValue::Dict(c) = child {
            put(c, &path[1..]);
        }
    }
    let mut root = BTreeMap::new();
    for p in paths {
        put(&mut root, p);
    }
    if let Some(d) = extra_dir {
        root.entry(d)
            .or_insert_with(|| OwnedValue::Dict(Default::default()));
    }
    OwnedValue::Dict(root.into_iter().collect())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]
    #[test]
    fn accepted_dicts_hold_only_parsed_text(
        name in ascii(),
        files in prop::collection::vec(ascii_path(), 1..4),
        tree_files in prop::collection::vec(ascii_path(), 0..3),
        extra_dir in prop::option::of(ascii()),
        twin in any::<bool>(),
        added in prop::option::of(("[a-z]{1,8}", ascii())),
        layout in 0u8..3,
    ) {
        // 0: a v1 file list, with a file tree only when there's more to put
        // in one; 1: a hybrid, the list's files in a tree too; 2: pure v2.
        let mut e = plain(&name, &files, twin);
        let mut all = files.clone();
        all.extend(tree_files.iter().cloned());
        let tree = match layout {
            0 => (!tree_files.is_empty() || extra_dir.is_some()).then_some(all),
            _ => Some(all),
        };
        if layout == 2 {
            e.retain(|(k, _)| k != b"files" && k != b"pieces");
        }
        if let Some(all) = tree {
            e.push((b"file tree".to_vec(), tree_of(&all, extra_dir)));
            e.push((b"meta version".to_vec(), OwnedValue::Int(2)));
        }
        if let Some((k, v)) = added {
            e.push((k.into_bytes(), OwnedValue::Bytes(v)));
        }
        let raw = enc(e.clone());
        // Most generated dicts are refused; only accepted ones are checked.
        if !archive_safe(&raw) {
            return Ok(());
        }
        let Ok(info) = Info::parse(&raw) else {
            return Ok(());
        };
        let mut allowed: Vec<&[u8]> = vec![&info.name.raw];
        for f in &info.files {
            allowed.extend(f.path.iter().map(Vec::as_slice));
        }
        let value = OwnedValue::Dict(e.into_iter().collect());
        let mut found = Vec::new();
        texts(&value, b"", &mut found);
        for t in found {
            prop_assert!(allowed.contains(&t), "{:?}", String::from_utf8_lossy(t));
        }
    }
}
