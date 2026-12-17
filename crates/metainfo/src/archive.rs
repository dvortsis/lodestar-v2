//! Which info dictionaries the optional raw archive may keep.

use std::collections::HashSet;

use lodestar_bencode::{self as bencode, Dict, Encoder, List, Value};

use crate::hash::decode_hex;
use crate::info::{Info, Limits};

/// The name and file paths an archivable info dictionary holds, as raw
/// bytes. A caller keeps the archive copy only when they're the ones its
/// stored row has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveForms {
    pub name: Vec<u8>,
    /// Every non-empty file path, in dictionary order.
    pub paths: Vec<Vec<Vec<u8>>>,
}

/// Whether `raw`, an info dictionary with or without `pieces`, may be
/// archived. Anything that doesn't decode is refused; a caller drops the
/// archive copy and keeps the torrent.
pub fn archive_safe(raw: &[u8]) -> bool {
    archive_forms(raw).is_some()
}

/// The [`Info`] metainfo parses from an archived dictionary (one with or
/// without `pieces`), with the default options and no encoding hint, as a
/// fetched dictionary is parsed. `None` when it doesn't parse. A missing
/// `pieces` is read as empty: only the piece count depends on it.
pub fn archive_info(raw: &[u8]) -> Option<Info> {
    if raw.first() != Some(&b'd') {
        return None;
    }
    let value = bencode::decode_with(raw, &Limits::DEFAULT.decode_options(raw.len())).ok()?;
    let d = value.as_dict()?;
    let v1 = d.contains_key(b"length") || d.contains_key(b"files");
    if d.contains_key(b"pieces") || !v1 {
        return Info::parse(raw).ok();
    }
    let empty = Value::Bytes(b"");
    let mut entries: Vec<(&[u8], &Value<'_>)> = d.iter().collect();
    entries.push((b"pieces", &empty));
    entries.sort_unstable_by_key(|(k, _)| *k);
    let mut out = Vec::with_capacity(raw.len() + 12);
    Encoder::new(&mut out).dict(|e| {
        for (k, v) in entries {
            e.entry(k).value(v);
        }
    });
    Info::parse(&out).ok()
}

/// [`archive_safe`], returning the dictionary's [`ArchiveForms`] when it
/// may be archived.
pub fn archive_forms(raw: &[u8]) -> Option<ArchiveForms> {
    if raw.first() != Some(&b'd') {
        return None;
    }
    let value = bencode::decode_with(raw, &Limits::DEFAULT.decode_options(raw.len())).ok()?;
    info_forms(value.as_dict()?)
}

fn info_forms(d: &Dict<'_>) -> Option<ArchiveForms> {
    let name = match d.get(b"name") {
        Some(n) => n.as_bytes()?,
        None => b"",
    };
    let single = d.contains_key(b"length");
    let keys_ok = d.iter().all(|(k, v)| match k {
        b"name" | b"pieces" => v.as_bytes().is_some(),
        b"name.utf-8" => v.as_bytes() == Some(name),
        b"length" | b"meta version" | b"piece length" | b"private" => v.as_int().is_some(),
        b"files" | b"file tree" => true,
        _ => single && common_file_key(k, v),
    });
    if !keys_ok {
        return None;
    }
    let mut v1: Option<Vec<Vec<&[u8]>>> = None;
    if single {
        v1 = Some(vec![vec![name]]);
    }
    if let Some(files) = d.get(b"files") {
        v1.get_or_insert_with(Vec::new)
            .extend(v1_files(files.as_list()?)?);
    }
    let mut tree_paths = Vec::new();
    if let Some(tree) = d.get(b"file tree") {
        let listed: Option<HashSet<&[&[u8]]>> =
            v1.as_ref().map(|v| v.iter().map(Vec::as_slice).collect());
        let mut prefix = Vec::new();
        if !tree_ok(
            tree.as_dict()?,
            &mut prefix,
            listed.as_ref(),
            &mut tree_paths,
        ) {
            return None;
        }
    }
    let paths = v1.unwrap_or(tree_paths);
    let owned = |p: &Vec<&[u8]>| p.iter().map(|s| s.to_vec()).collect();
    Some(ArchiveForms {
        name: name.to_vec(),
        paths: paths.iter().filter(|p| !p.is_empty()).map(owned).collect(),
    })
}

/// Keys a file dictionary and a single-file info dictionary share.
fn common_file_key(k: &[u8], v: &Value<'_>) -> bool {
    match k {
        b"attr" => v.as_bytes().is_some_and(attr_ok),
        b"md5sum" | b"ed2k" => v.as_bytes().is_some_and(hash_ok::<16>),
        b"sha1" => v.as_bytes().is_some_and(hash_ok::<20>),
        _ => false,
    }
}

fn attr_ok(a: &[u8]) -> bool {
    a.iter().all(|c| matches!(c, b'p' | b'x' | b'h'))
}

fn hash_ok<const N: usize>(b: &[u8]) -> bool {
    b.len() == N || decode_hex::<N>(b).is_some()
}

/// The v1 file list's paths, or `None` when an entry isn't allowed.
fn v1_files<'a>(files: &List<'a>) -> Option<Vec<Vec<&'a [u8]>>> {
    let mut out = Vec::with_capacity(files.len());
    for f in files.iter() {
        let f = f.as_dict()?;
        let path = match f.get(b"path") {
            Some(p) => segments(p)?,
            None => Vec::new(),
        };
        let keys_ok = f.iter().all(|(k, v)| match k {
            b"length" => v.as_int().is_some(),
            b"path" => true,
            b"path.utf-8" => segments(v).is_some_and(|u| u == path),
            _ => common_file_key(k, v),
        });
        if !keys_ok {
            return None;
        }
        out.push(path);
    }
    Some(out)
}

fn segments<'a>(v: &Value<'a>) -> Option<Vec<&'a [u8]>> {
    v.as_list()?.iter().map(Value::as_bytes).collect()
}

/// Walks a v2 file tree, collecting its file paths. Recursion depth is
/// bounded by the bencode depth limit.
fn tree_ok<'a>(
    node: &Dict<'a>,
    prefix: &mut Vec<&'a [u8]>,
    listed: Option<&HashSet<&[&'a [u8]]>>,
    out: &mut Vec<Vec<&'a [u8]>>,
) -> bool {
    if node.is_empty() {
        return false;
    }
    for (name, child) in node.iter() {
        let Some(child) = child.as_dict() else {
            return false;
        };
        prefix.push(name);
        let ok = match child.get(b"") {
            Some(props) => {
                let ok = child.len() == 1
                    && props.as_dict().is_some_and(props_ok)
                    && listed.is_none_or(|l| l.contains(prefix.as_slice()));
                if ok {
                    out.push(prefix.clone());
                }
                ok
            }
            None => tree_ok(child, prefix, listed, out),
        };
        prefix.pop();
        if !ok {
            return false;
        }
    }
    true
}

fn props_ok(p: &Dict<'_>) -> bool {
    p.iter().all(|(k, v)| match k {
        b"length" => v.as_int().is_some(),
        b"pieces root" => v.as_bytes().is_some_and(|r| r.len() == 32),
        b"attr" => v.as_bytes().is_some_and(attr_ok),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_bencode::{Encoder, OwnedValue};

    fn b(s: &str) -> OwnedValue {
        OwnedValue::Bytes(s.as_bytes().to_vec())
    }

    fn dict(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
        OwnedValue::Dict(
            entries
                .into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    }

    fn path(segs: &[&str]) -> OwnedValue {
        OwnedValue::List(segs.iter().map(|s| b(s)).collect())
    }

    fn enc(v: &OwnedValue) -> Vec<u8> {
        let mut out = Vec::new();
        Encoder::new(&mut out).value(v);
        out
    }

    fn single(extra: Vec<(&str, OwnedValue)>) -> Vec<u8> {
        let mut e = vec![
            ("length", OwnedValue::Int(5)),
            ("name", b("a.txt")),
            ("piece length", OwnedValue::Int(16384)),
            ("pieces", OwnedValue::Bytes(vec![0; 20])),
        ];
        e.extend(extra);
        enc(&dict(e))
    }

    fn file(segs: &[&str], extra: Vec<(&str, OwnedValue)>) -> OwnedValue {
        let mut e = vec![("length", OwnedValue::Int(5)), ("path", path(segs))];
        e.extend(extra);
        dict(e)
    }

    fn multi(files: Vec<OwnedValue>, extra: Vec<(&str, OwnedValue)>) -> Vec<u8> {
        let mut e = vec![
            ("files", OwnedValue::List(files)),
            ("name", b("dir")),
            ("piece length", OwnedValue::Int(16384)),
            ("pieces", OwnedValue::Bytes(vec![0; 20])),
        ];
        e.extend(extra);
        enc(&dict(e))
    }

    fn leaf() -> OwnedValue {
        dict(vec![(
            "",
            dict(vec![
                ("length", OwnedValue::Int(5)),
                ("pieces root", OwnedValue::Bytes(vec![1; 32])),
            ]),
        )])
    }

    fn tree_dict(tree: OwnedValue, name: &str) -> Vec<u8> {
        enc(&dict(vec![
            ("file tree", tree),
            ("meta version", OwnedValue::Int(2)),
            ("name", b(name)),
            ("piece length", OwnedValue::Int(16384)),
        ]))
    }

    fn hybrid(tree_name: &str) -> Vec<u8> {
        multi(
            vec![file(&["y.bin"], vec![])],
            vec![
                ("file tree", dict(vec![(tree_name, leaf())])),
                ("meta version", OwnedValue::Int(2)),
            ],
        )
    }

    fn single_hybrid(tree_name: &str) -> Vec<u8> {
        single(vec![
            ("file tree", dict(vec![(tree_name, leaf())])),
            ("meta version", OwnedValue::Int(2)),
        ])
    }

    const HEX: &str = "00112233445566778899aabbccddeeff";

    #[test]
    fn accepted_cases() {
        let cases = [
            single(vec![]),
            single(vec![("private", OwnedValue::Int(1))]),
            single(vec![("name.utf-8", b("a.txt"))]),
            single(vec![
                ("md5sum", b(HEX)),
                ("sha1", OwnedValue::Bytes(vec![7; 20])),
            ]),
            multi(vec![file(&["x", "y.bin"], vec![("attr", b("x"))])], vec![]),
            multi(
                vec![file(&["y.bin"], vec![("path.utf-8", path(&["y.bin"]))])],
                vec![("name.utf-8", b("dir"))],
            ),
            tree_dict(dict(vec![("d", dict(vec![("f", leaf())]))]), "d"),
            hybrid("y.bin"),
            single_hybrid("a.txt"),
        ];
        for (i, c) in cases.iter().enumerate() {
            assert!(archive_safe(c), "case {i}");
        }
    }

    #[test]
    fn forms_are_the_names_and_paths() {
        let f = archive_forms(&multi(
            vec![file(&["x", "y.bin"], vec![]), file(&["z"], vec![])],
            vec![],
        ))
        .unwrap();
        assert_eq!(f.name, b"dir");
        assert_eq!(
            f.paths,
            vec![vec![b"x".to_vec(), b"y.bin".to_vec()], vec![b"z".to_vec()]]
        );
        let f = archive_forms(&single(vec![])).unwrap();
        assert_eq!(f.paths, vec![vec![b"a.txt".to_vec()]]);
        let tree = dict(vec![("d", dict(vec![("f", leaf())]))]);
        let f = archive_forms(&tree_dict(tree, "d")).unwrap();
        assert_eq!(f.paths, vec![vec![b"d".to_vec(), b"f".to_vec()]]);
    }

    #[test]
    fn refused_cases() {
        let link_leaf = dict(vec![(
            "",
            dict(vec![
                ("length", OwnedValue::Int(0)),
                ("attr", b("l")),
                ("symlink path", path(&["t"])),
            ]),
        )]);
        let odd_leaf = dict(vec![(
            "",
            dict(vec![
                ("length", OwnedValue::Int(5)),
                ("pieces root", OwnedValue::Bytes(vec![1; 32])),
                ("zz", b("text")),
            ]),
        )]);
        let cases = [
            b"".to_vec(),
            b"le".to_vec(),
            b"d4:name".to_vec(),
            single(vec![("md5sum", b("not a hash"))]),
            single(vec![("sha1", b(HEX))]),
            single(vec![("zz", b("text"))]),
            single(vec![("zz", OwnedValue::Int(1))]),
            single(vec![("source", b("text"))]),
            multi(vec![file(&["y.bin"], vec![("zz", b("text"))])], vec![]),
            single(vec![("name.utf-8", b("b.txt"))]),
            single(vec![("name.utf-8", OwnedValue::Int(1))]),
            multi(
                vec![file(&["y.bin"], vec![("path.utf-8", path(&["z.bin"]))])],
                vec![],
            ),
            single(vec![("attr", b("l"))]),
            multi(
                vec![file(
                    &["y.bin"],
                    vec![("attr", b("l")), ("symlink path", path(&["t"]))],
                )],
                vec![],
            ),
            tree_dict(dict(vec![("a", link_leaf)]), "a"),
            tree_dict(dict(vec![("f", odd_leaf)]), "f"),
            single(vec![("private", b("text"))]),
            single(vec![("attr", OwnedValue::Int(1))]),
            hybrid("z.bin"),
            single_hybrid("b.txt"),
            tree_dict(dict(vec![("f", leaf()), ("g", dict(vec![]))]), "f"),
            tree_dict(
                dict(vec![("f", leaf()), ("g", dict(vec![("h", dict(vec![]))]))]),
                "f",
            ),
            multi(
                vec![file(&["y.bin"], vec![])],
                vec![
                    (
                        "file tree",
                        dict(vec![("y.bin", leaf()), ("g", dict(vec![]))]),
                    ),
                    ("meta version", OwnedValue::Int(2)),
                ],
            ),
            multi(
                vec![file(&["y.bin"], vec![])],
                vec![("sha1", OwnedValue::Bytes(vec![7; 20]))],
            ),
            multi(vec![file(&["y.bin"], vec![])], vec![("attr", b("x"))]),
        ];
        for (i, c) in cases.iter().enumerate() {
            assert!(!archive_safe(c), "case {i}");
        }
    }
}
