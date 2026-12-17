//! X-sec-S1-25.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, info_without_pieces};
use lodestar_store::{
    BLOB_CHECK_KEY, Codec, Compressed, Inserted, NewTorrent, Prepared, PreparedTorrent, Preparer,
    SourceId, Store, StoreConfig, WriteBatch, filetree, flags,
};

const DHT: SourceId = SourceId::new(0).unwrap();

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

fn single(name: impl AsRef<[u8]>, more: Vec<(&str, OwnedValue)>) -> Vec<u8> {
    let mut entries = vec![
        ("length", i(5)),
        ("name", b(name)),
        ("piece length", i(16_384)),
        ("pieces", b([0; 20])),
    ];
    entries.extend(more);
    to_vec(&d(entries))
}

fn linked(name: &str) -> Vec<u8> {
    let files = vec![
        d(vec![
            ("length", i(5)),
            ("path", OwnedValue::List(vec![b("a.bin")])),
        ]),
        d(vec![
            ("attr", b("l")),
            ("length", i(0)),
            ("path", OwnedValue::List(vec![b("b.bin")])),
            ("symlink path", OwnedValue::List(vec![b("t1"), b("t2")])),
        ]),
    ];
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", b(name)),
        ("piece length", i(16_384)),
        ("pieces", b([0; 20])),
    ]))
}

fn new<'a>(info: &'a Info, raw: &'a [u8]) -> NewTorrent<'a> {
    NewTorrent {
        info,
        raw_info: Some(raw),
        discovered_at: 1_700_000_000,
        metadata_at: 1_700_000_005,
        extra_flags: 0,
        source: DHT,
    }
}

fn archiving() -> StoreConfig {
    StoreConfig {
        archive_raw: true,
        ..StoreConfig::default()
    }
}

fn insert(store: &mut Store, raw: &[u8]) -> i64 {
    let info = Info::parse(raw).unwrap();
    store.insert(&[new(&info, raw)]).unwrap()[0].id()
}

fn commit(store: &mut Store, p: &Prepared, extra_flags: i64) -> Inserted {
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: p,
                discovered_at: 1_700_000_000,
                metadata_at: 1_700_000_005,
                extra_flags,
                source: DHT,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap()
        .prepared[0]
}

/// Link targets in the stored tree, read from the row itself.
fn targets(store: &mut Store, id: i64) -> usize {
    let (c, dict_id, data): (i64, Option<i64>, Vec<u8>) = store
        .connection()
        .query_row(
            "SELECT codec, dict_id, data FROM torrent_files WHERE torrent_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let raw = lodestar_store::BlobCodec::new(3)
        .decompress(Codec::from_id(c).unwrap(), dict_id, &data)
        .unwrap();
    filetree::decode(&raw)
        .unwrap()
        .files
        .iter()
        .filter(|f| f.symlink_target.is_some())
        .count()
}

/// The archive copy as stored, read from the row itself.
fn stored_raw(store: &Store, id: i64) -> Option<Vec<u8>> {
    store
        .connection()
        .query_row(
            "SELECT data FROM torrent_raw WHERE torrent_id = ?1",
            [id],
            |r| r.get(0),
        )
        .ok()
}

#[test]
fn prepare_keeps_no_extra() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let id = insert(&mut store, &single("a", vec![("zz", b("text"))]));
    assert_eq!(store.extra(id).unwrap(), None);
    assert_eq!(stored_raw(&store, id), None);
    assert!(store.torrent(id).unwrap().is_some(), "the torrent is kept");
}

#[test]
fn prepare_keeps_archive_only_when_safe() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let plain = single("a", vec![("name.utf-8", b("a"))]);
    let id = insert(&mut store, &plain);
    assert_eq!(
        stored_raw(&store, id),
        Some(info_without_pieces(&plain).unwrap())
    );
    for raw in [
        single(b"b\xff", vec![("name.utf-8", b("c"))]),
        single("d", vec![("source", b("text"))]),
        linked("e"),
    ] {
        let id = insert(&mut store, &raw);
        assert_eq!(stored_raw(&store, id), None);
        assert!(store.torrent(id).unwrap().is_some(), "the torrent is kept");
    }
}

#[test]
fn stored_trees_match_prepare() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let id = insert(&mut store, &linked("a"));
    let row = store.torrent(id).unwrap().unwrap();
    assert_ne!(row.flags & flags::SYMLINKS, 0, "flagged");
    assert_eq!(targets(&mut store, id), 0);
}

/// A row prepared elsewhere is held to what a local prepare keeps, for a
/// new torrent and for one a partial import stored first.
#[test]
fn commits_keep_what_prepare_would() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let raw = single("a", vec![]);
    let unsafe_raw = info_without_pieces(&single("a", vec![("zz", b("text"))])).unwrap();
    let info = Info::parse(&raw).unwrap();
    let mut p = Preparer::from_dict(None, 3, true)
        .prepare(&info, Some(&raw))
        .unwrap();
    p.extra = Some(to_vec(&d(vec![("zz", b("text"))])));
    p.raw = Some(unsafe_raw.clone());
    let id = commit(&mut store, &p, 0).id();
    assert_eq!(store.extra(id).unwrap(), None);
    assert_eq!(stored_raw(&store, id), None);

    let raw = single("b", vec![]);
    let real = Info::parse(&raw).unwrap();
    let mut partial = real.clone();
    partial.files.clear();
    let id = store
        .insert(&[NewTorrent {
            info: &partial,
            raw_info: None,
            extra_flags: flags::IMPORTED | flags::FILES_PARTIAL,
            ..new(&real, &raw)
        }])
        .unwrap()[0]
        .id();
    let mut p = Preparer::from_dict(None, 3, true)
        .prepare(&real, Some(&raw))
        .unwrap();
    p.extra = Some(to_vec(&d(vec![("zz", b("text"))])));
    p.raw = Some(unsafe_raw);
    assert_eq!(commit(&mut store, &p, 0), Inserted::Existing(id));
    assert_eq!(store.files(id).unwrap().unwrap().files.len(), 1, "upgraded");
    assert_eq!(store.extra(id).unwrap(), None);
    assert_eq!(stored_raw(&store, id), None);
}

#[test]
fn measure_refuses_a_tree_prepare_would_not_write() {
    let info = Info::parse(&linked("a")).unwrap();
    let preparer = Preparer::from_dict(None, 3, false);
    let blob = |files: &[lodestar_metainfo::File]| Compressed {
        codec: Codec::Raw,
        dict_id: None,
        data: filetree::encode(files, info.path_encoding).unwrap(),
    };
    let big = 1 << 20;
    assert!(
        preparer
            .measure_files(&blob(&info.files), big, big as u64, big as u64)
            .is_err()
    );
    let mut files = info.files.clone();
    for f in &mut files {
        f.symlink_target = None;
    }
    assert!(
        preparer
            .measure_files(&blob(&files), big, big as u64, big as u64)
            .is_ok()
    );
}

/// Writes side rows directly, past the store's checks.
fn plant(store: &Store, id: i64, raw: Option<&[u8]>, tree: Option<&[lodestar_metainfo::File]>) {
    let conn = store.connection();
    conn.execute(
        "INSERT OR REPLACE INTO torrent_extra (torrent_id, data) VALUES (?1, ?2)",
        lodestar_store::rusqlite::params![id, b"d2:zz4:texte".to_vec()],
    )
    .unwrap();
    if let Some(raw) = raw {
        conn.execute(
            "INSERT OR REPLACE INTO torrent_raw (torrent_id, data) VALUES (?1, ?2)",
            lodestar_store::rusqlite::params![id, raw],
        )
        .unwrap();
    }
    if let Some(files) = tree {
        let data = filetree::encode(files, lodestar_metainfo::TextEncoding::UTF8).unwrap();
        conn.execute(
            "UPDATE torrent_files SET codec = 0, dict_id = NULL, data = ?2 WHERE torrent_id = ?1",
            lodestar_store::rusqlite::params![id, data],
        )
        .unwrap();
    }
}

fn progress(store: &Store) -> Option<String> {
    store
        .connection()
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [BLOB_CHECK_KEY],
            |r| r.get(0),
        )
        .ok()
}

#[test]
fn open_checks_side_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    assert_eq!(progress(&store).as_deref(), Some("done:0"), "a new store");
    let safe_raw = single("a", vec![]);
    let kept = insert(&mut store, &safe_raw);
    let dropped = insert(&mut store, &single("b", vec![]));
    let linked_raw = linked("c");
    let link = insert(&mut store, &linked_raw);
    let link_info = Info::parse(&linked_raw).unwrap();
    plant(&store, kept, None, None);
    plant(
        &store,
        dropped,
        Some(&info_without_pieces(&single("b", vec![("zz", b("text"))])).unwrap()),
        None,
    );
    plant(&store, link, None, Some(&link_info.files));
    store
        .connection()
        .execute("DELETE FROM settings WHERE key = ?1", [BLOB_CHECK_KEY])
        .unwrap();
    assert_eq!(targets(&mut store, link), 1, "planted");
    drop(store);

    let mut store = Store::open(&path, archiving()).unwrap();
    assert_eq!(progress(&store), Some(format!("done:{link}")));
    for id in [kept, dropped, link] {
        assert_eq!(store.extra(id).unwrap(), None);
        assert!(store.torrent(id).unwrap().is_some(), "the torrent is kept");
    }
    assert_eq!(
        stored_raw(&store, kept),
        Some(info_without_pieces(&safe_raw).unwrap())
    );
    assert_eq!(stored_raw(&store, dropped), None);
    assert_eq!(targets(&mut store, link), 0);
    let tree = store.files(link).unwrap().unwrap();
    assert_eq!(tree.files.len(), 2, "the rest of the tree is kept");
    assert_eq!(tree.files[1].path, vec![b"b.bin".to_vec()]);
}

/// Rows written past the last open's mark, and side rows of any id, are
/// checked at the next open.
#[test]
fn rows_written_after_a_pass_are_checked_at_the_next_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    let first = insert(&mut store, &single("a", vec![]));
    assert_eq!(progress(&store), Some(format!("done:{first}")));
    // Rows written outside this store's commits: the mark stays behind.
    let later = insert(&mut store, &single("b", vec![]));
    let linked_raw = linked("c");
    let link = insert(&mut store, &linked_raw);
    let link_info = Info::parse(&linked_raw).unwrap();
    set_mark(&store, first);
    plant(&store, first, None, None);
    plant(
        &store,
        later,
        Some(&info_without_pieces(&single("b", vec![("zz", b("text"))])).unwrap()),
        None,
    );
    plant(&store, link, None, Some(&link_info.files));
    // A commit with rows above the mark leaves it where it is.
    let next = insert(&mut store, &single("d", vec![]));
    assert_eq!(progress(&store), Some(format!("done:{first}")));
    drop(store);

    let mut store = Store::open(&path, archiving()).unwrap();
    assert_eq!(progress(&store), Some(format!("done:{next}")));
    for id in [first, later, link] {
        assert_eq!(store.extra(id).unwrap(), None);
    }
    assert_eq!(stored_raw(&store, later), None);
    assert_eq!(targets(&mut store, link), 0);
    assert!(stored_raw(&store, first).is_some(), "below the mark");
}

/// Commits keep the mark at the highest id when nothing lies above it.
#[test]
fn commits_move_the_mark_over_their_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    assert_eq!(progress(&store).as_deref(), Some("done:0"));
    let a = insert(&mut store, &single("a", vec![]));
    assert_eq!(progress(&store), Some(format!("done:{a}")));
    let b = insert(&mut store, &linked("b"));
    assert_eq!(progress(&store), Some(format!("done:{b}")));
    let top: i64 = store
        .connection()
        .query_row("SELECT max(id) FROM torrents", [], |r| r.get(0))
        .unwrap();
    assert_eq!(top, b);
    // An open in between changes nothing.
    drop(store);
    let store = Store::open(&path, archiving()).unwrap();
    assert_eq!(progress(&store), Some(format!("done:{b}")));
}

fn set_mark(store: &Store, mark: i64) {
    store
        .connection()
        .execute(
            "UPDATE settings SET value = ?2 WHERE key = ?1",
            lodestar_store::rusqlite::params![BLOB_CHECK_KEY, format!("done:{mark}")],
        )
        .unwrap();
}

#[test]
fn an_interrupted_pass_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    let linked_raw = linked("c");
    let link = insert(&mut store, &linked_raw);
    let info = Info::parse(&linked_raw).unwrap();
    plant(&store, link, None, Some(&info.files));
    plant(
        &store,
        link,
        Some(&info_without_pieces(&single("z", vec![])).unwrap()),
        None,
    );
    // Stopped after the archive stage: only the trees are left.
    store
        .connection()
        .execute(
            "UPDATE settings SET value = ?2 WHERE key = ?1",
            lodestar_store::rusqlite::params![BLOB_CHECK_KEY, format!("files:{link}:0")],
        )
        .unwrap();
    drop(store);
    let mut store = Store::open(&path, archiving()).unwrap();
    assert_eq!(progress(&store), Some(format!("done:{link}")));
    assert_eq!(targets(&mut store, link), 0);
    assert!(
        stored_raw(&store, link).is_some(),
        "a finished stage isn't run again"
    );
}

#[test]
fn unreadable_progress_refuses_to_open() {
    for value in [
        "nonsense",
        "done",
        "raw:1:2",
        "files:1",
        "done:x",
        "raw:1:2:3:4",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let store = Store::open(&path, StoreConfig::default()).unwrap();
        store
            .connection()
            .execute(
                "UPDATE settings SET value = ?2 WHERE key = ?1",
                lodestar_store::rusqlite::params![BLOB_CHECK_KEY, value],
            )
            .unwrap();
        drop(store);
        assert!(
            Store::open(&path, StoreConfig::default()).is_err(),
            "{value}"
        );
    }
}

/// A copy a commit is handed must be the row's own.
#[test]
fn commits_keep_only_the_rows_own_archive() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let raw = linked_free("a", &["x.bin"]);
    let info = Info::parse(&raw).unwrap();
    let base = Preparer::from_dict(None, 3, true)
        .prepare(&info, Some(&raw))
        .unwrap();
    assert!(base.raw.is_some());
    let cases = [
        info_without_pieces(&single("other", vec![])).unwrap(),
        info_without_pieces(&linked_free("a", &["y.bin"])).unwrap(),
        info_without_pieces(&linked_free("a", &["x.bin", "y.bin"])).unwrap(),
    ];
    for (i, other) in cases.into_iter().enumerate() {
        let mut p = base.clone();
        p.info_hash.0[0] ^= 1 + i as u8;
        p.raw = Some(other);
        let id = commit(&mut store, &p, 0).id();
        assert_eq!(stored_raw(&store, id), None, "case {i}");
    }
    let id = commit(&mut store, &base, 0).id();
    assert_eq!(stored_raw(&store, id), base.raw);
}

fn linked_free(name: &str, paths: &[&str]) -> Vec<u8> {
    let files = paths
        .iter()
        .map(|p| {
            d(vec![
                ("length", i(5)),
                ("path", OwnedValue::List(vec![b(p)])),
            ])
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", b(name)),
        ("piece length", i(16_384)),
        ("pieces", b([0; 20])),
    ]))
}

#[test]
fn open_checks_each_copy_against_its_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    let id = insert(&mut store, &linked_free("a", &["x.bin"]));
    let other = info_without_pieces(&linked_free("a", &["y.bin"])).unwrap();
    plant(&store, id, Some(&other), None);
    store
        .connection()
        .execute("DELETE FROM settings WHERE key = ?1", [BLOB_CHECK_KEY])
        .unwrap();
    drop(store);
    let store = Store::open(&path, archiving()).unwrap();
    assert_eq!(stored_raw(&store, id), None);
}

#[test]
fn open_finishes_past_many_rows_and_unreadable_trees() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    let ids: Vec<i64> = (0..1500)
        .map(|n| insert(&mut store, &single(format!("t{n}"), vec![])))
        .collect();
    for id in &ids {
        plant(&store, *id, None, None);
    }
    let link = insert(&mut store, &linked("c"));
    store
        .connection()
        .execute(
            "UPDATE torrent_files SET codec = 250 WHERE torrent_id = ?1",
            [link],
        )
        .unwrap();
    store
        .connection()
        .execute("DELETE FROM settings WHERE key = ?1", [BLOB_CHECK_KEY])
        .unwrap();
    drop(store);
    let store = Store::open(&path, archiving()).unwrap();
    assert!(progress(&store).unwrap().starts_with("done:"));
    let left: i64 = store
        .connection()
        .query_row("SELECT count(*) FROM torrent_extra", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_restored_copy_is_checked_at_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let copy = dir.path().join("copy.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    let id = insert(&mut store, &single("a", vec![]));
    plant(&store, id, None, None);
    store
        .connection()
        .execute("DELETE FROM settings WHERE key = ?1", [BLOB_CHECK_KEY])
        .unwrap();
    store
        .connection()
        .execute("VACUUM INTO ?1", [copy.to_str().unwrap()])
        .unwrap();
    drop(store);
    let store = Store::open(&copy, archiving()).unwrap();
    assert!(progress(&store).unwrap().starts_with("done:"));
    assert_eq!(store.extra(id).unwrap(), None);
}

/// A row name, its raw name, and the archived dict's name.
type NameCase = (String, Option<(Vec<u8>, u8)>, Vec<u8>);

#[test]
fn a_rows_raw_name_must_be_its_name() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let raw = linked_free("a", &["x.bin"]);
    let info = Info::parse(&raw).unwrap();
    let base = Preparer::from_dict(None, 3, true)
        .prepare(&info, Some(&raw))
        .unwrap();
    assert_eq!(base.name_raw, None);
    let cp1251 = lodestar_metainfo::TextEncoding::for_label(b"windows-1251").unwrap();
    let cp1252 = lodestar_metainfo::TextEncoding::for_label(b"windows-1252").unwrap();
    let text = "Тестовый архив с русским названием";
    let bytes = encoding_rs::WINDOWS_1251.encode(text).0.into_owned();
    let name_a = String::from_utf8_lossy(&bytes).into_owned();
    let name_b = cp1252.decode(&bytes).into_owned();
    // (row name, raw name, the archived dict's name), every path the same.
    let cases: Vec<NameCase> = vec![
        ("a".into(), Some((b"a".to_vec(), 0)), b"a".to_vec()),
        ("a".into(), Some((b"a".to_vec(), 250)), b"a".to_vec()),
        (name_a.clone(), Some((bytes.clone(), 0)), bytes.clone()),
        (name_a, Some((bytes.clone(), cp1251.id())), bytes.clone()),
        (name_b, Some((bytes.clone(), cp1252.id())), bytes.clone()),
    ];
    for (n, (name, name_raw, archived)) in cases.into_iter().enumerate() {
        let mut p = base.clone();
        p.info_hash.0[0] ^= 1 + n as u8;
        p.name = name;
        p.name_raw = name_raw;
        let mut dict = linked_free("a", &["x.bin"]);
        if archived != b"a" {
            dict = to_vec(&d(vec![
                (
                    "files",
                    OwnedValue::List(vec![d(vec![
                        ("length", i(5)),
                        ("path", OwnedValue::List(vec![b("x.bin")])),
                    ])]),
                ),
                ("name", b(&archived)),
                ("piece length", i(16_384)),
                ("pieces", b([0; 20])),
            ]));
        }
        p.raw = Some(info_without_pieces(&dict).unwrap());
        let id = commit(&mut store, &p, 0).id();
        assert_eq!(stored_raw(&store, id), None, "case {n}");
    }
    let id = commit(&mut store, &base, 0).id();
    assert_eq!(stored_raw(&store, id), base.raw, "the control is kept");

    // A legacy name whose raw bytes decode to the row's name is kept.
    let gbk = encoding_rs::GBK.encode("中文名称").0.into_owned();
    let raw = to_vec(&d(vec![
        ("length", i(5)),
        ("name", b(&gbk)),
        ("piece length", i(16_384)),
        ("pieces", b([0; 20])),
    ]));
    let id = insert(&mut store, &raw);
    assert_eq!(
        stored_raw(&store, id),
        Some(info_without_pieces(&raw).unwrap())
    );

    // At open too.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    let id = insert(&mut store, &single("other", vec![]));
    store
        .connection()
        .execute(
            "UPDATE torrents SET name = 'a', name_raw = CAST('other' AS BLOB), name_enc = 0
             WHERE id = ?1",
            [id],
        )
        .unwrap();
    store
        .connection()
        .execute("DELETE FROM settings WHERE key = ?1", [BLOB_CHECK_KEY])
        .unwrap();
    drop(store);
    let store = Store::open(&path, archiving()).unwrap();
    assert_eq!(stored_raw(&store, id), None);
}

/// Rows below the mark that the open pass doesn't look at again are read
/// back as a commit would write them.
#[test]
fn reads_hold_to_the_commit_check() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    let id = insert(&mut store, &single("a", vec![]));
    let linked_raw = linked("c");
    let link = insert(&mut store, &linked_raw);
    drop(store);
    let mut store = Store::open(&path, archiving()).unwrap();
    assert_eq!(progress(&store), Some(format!("done:{link}")));
    let link_info = Info::parse(&linked_raw).unwrap();
    plant(
        &store,
        id,
        Some(&info_without_pieces(&single("a", vec![("zz", b("text"))])).unwrap()),
        None,
    );
    plant(&store, link, None, Some(&link_info.files));
    let stored: Option<Vec<u8>> = store
        .connection()
        .query_row(
            "SELECT data FROM torrent_raw WHERE torrent_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(stored.is_some(), "planted");
    assert_eq!(store.raw_info(id).unwrap(), None);
    assert_eq!(targets(&mut store, link), 1, "planted");
    let tree = store.files(link).unwrap().unwrap();
    assert_eq!(tree.files.len(), 2);
    assert!(tree.files.iter().all(|f| f.symlink_target.is_none()));
}

#[test]
fn measure_refuses_a_utf8_tree_that_is_not() {
    let preparer = Preparer::from_dict(None, 3, false);
    let file = lodestar_metainfo::File {
        path: vec![vec![b'a', 0xff, b'b']],
        size: 5,
        attrs: Default::default(),
        symlink_target: None,
        pieces_root: None,
        hashes: Default::default(),
    };
    let blob = |enc| Compressed {
        codec: Codec::Raw,
        dict_id: None,
        data: filetree::encode(std::slice::from_ref(&file), enc).unwrap(),
    };
    let big = 1 << 20;
    let measure = |enc| preparer.measure_files(&blob(enc), big, big as u64, big as u64);
    assert!(measure(lodestar_metainfo::TextEncoding::UTF8).is_err());
    let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
    assert!(measure(gbk).is_ok());
}

#[test]
fn a_raw_name_is_stored_only_as_an_exact_decoding() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let cp1251 = lodestar_metainfo::TextEncoding::for_label(b"windows-1251").unwrap();
    let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
    let bytes = encoding_rs::WINDOWS_1251
        .encode("Тестовый архив")
        .0
        .into_owned();
    let name_a = String::from_utf8_lossy(&bytes).into_owned();
    let raw = linked_free("a", &["x.bin"]);
    let info = Info::parse(&raw).unwrap();
    let base = Preparer::from_dict(None, 3, true)
        .prepare(&info, Some(&raw))
        .unwrap();
    // (row name, raw name, whether the raw name is stored)
    let cases: Vec<(String, (Vec<u8>, u8), bool)> = vec![
        (name_a.clone(), (bytes.clone(), 0), false),
        (name_a, (bytes.clone(), cp1251.id()), false),
        ("a\u{fffd}".into(), (vec![b'a', 0x81], gbk.id()), false),
        (
            cp1251.decode(&bytes).into_owned(),
            (bytes.clone(), cp1251.id()),
            true,
        ),
    ];
    for (n, (name, name_raw, stored)) in cases.into_iter().enumerate() {
        let mut p = base.clone();
        p.info_hash.0[0] ^= 1 + n as u8;
        p.name = name.clone();
        p.name_raw = Some(name_raw.clone());
        let id = commit(&mut store, &p, 0).id();
        let row = store.torrent(id).unwrap().expect("the row stays");
        assert_eq!(row.name, name, "case {n}");
        assert_eq!(
            row.name_raw.map(|t| t.raw),
            stored.then_some(name_raw.0),
            "case {n}"
        );
        assert_eq!(stored_raw(&store, id), None, "case {n}: no archive");
    }
}

/// A dict with the given name bytes and file paths (one segment each).
fn named_files(name: &[u8], paths: &[&[u8]]) -> Vec<u8> {
    let files = paths
        .iter()
        .map(|p| {
            d(vec![
                ("length", i(5)),
                ("path", OwnedValue::List(vec![b(p)])),
            ])
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", b(name)),
        ("piece length", i(16_384)),
        ("pieces", b([0; 20])),
    ]))
}

fn gbk() -> lodestar_metainfo::TextEncoding {
    lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap()
}

/// GBK bytes for 中文名称.mkv: valid GBK, not valid UTF-8.
const GBK_PATH: &[u8] = &[
    0xd6, 0xd0, 0xce, 0xc4, 0xc3, 0xfb, 0xb3, 0xc6, b'.', b'm', b'k', b'v',
];

/// A GBK torrent's prepared row, with its raw name set to `raw` in `enc`
/// and its name to that decoding, as a row prepared elsewhere may arrive.
fn row_named(raw: &[u8], enc: lodestar_metainfo::TextEncoding) -> (Prepared, Vec<u8>) {
    let dict = named_files(GBK_PATH, &[GBK_PATH]);
    let info = Info::parse(&dict).unwrap();
    let mut p = Preparer::from_dict(None, 3, true)
        .prepare(&info, Some(&dict))
        .unwrap();
    p.name = enc.decode_exact(raw).expect("decodes exactly").into_owned();
    p.name_raw = Some((raw.to_vec(), enc.id()));
    (p, dict)
}

#[test]
fn raw_name_rule_case_c() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let (p, _) = row_named("Ελληνικά".as_bytes(), gbk());
    let id = commit(&mut store, &p, 0).id();
    let row = store.torrent(id).unwrap().expect("the row stays");
    assert_eq!(row.name, p.name);
    assert!(row.name_raw.is_none());
    assert_eq!(stored_raw(&store, id), None);
}

/// A row with no raw name: only the copy decides.
#[test]
fn archived_name_and_path_rule() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let dict = named_files(GBK_PATH, &[GBK_PATH, b"b.bin"]);
    let copy = info_without_pieces(&dict).unwrap();
    let prepare = |dict: &[u8]| {
        let info = Info::parse(dict).unwrap();
        Preparer::from_dict(None, 3, true)
            .prepare(&info, Some(dict))
            .unwrap()
    };
    // A copy whose name isn't the row's, and one whose paths aren't.
    let mut renamed = prepare(&dict);
    renamed.name = "other".into();
    let repathed = prepare(&named_files(GBK_PATH, &[GBK_PATH, b"c.bin"]));
    for (n, mut p) in [renamed, repathed].into_iter().enumerate() {
        p.name_raw = None;
        p.raw = Some(copy.clone());
        let id = commit(&mut store, &p, 0).id();
        assert_eq!(stored_raw(&store, id), None, "case {n}");
    }
    // The control.
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let id = insert(&mut store, &dict);
    assert_eq!(stored_raw(&store, id), Some(copy));
}

/// A GBK torrent whose stored path segment doesn't read alike as UTF-8.
/// The row and the copy agree; no copy is kept.
#[test]
fn archived_text_must_read_alike() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let gbk_text = |s: &str| encoding_rs::GBK.encode(s).0.into_owned();
    let segment = "专a.mkv";
    let dict = named_files(
        GBK_PATH,
        &[
            &gbk_text("第一集 高清中文字幕版本.mkv"),
            &gbk_text("第二集 高清中文字幕版本.mkv"),
            segment.as_bytes(),
        ],
    );
    let info = Info::parse(&dict).unwrap();
    assert_eq!(info.path_encoding, gbk());
    let stored = &info.files[2].path[0];
    assert_eq!(info.path_encoding.decode(stored), segment);
    assert!(std::str::from_utf8(stored).is_ok_and(|t| t != segment));
    let mut p = Preparer::from_dict(None, 3, true)
        .prepare(&info, Some(&dict))
        .unwrap();
    p.raw = Some(info_without_pieces(&dict).unwrap());
    let id = commit(&mut store, &p, 0).id();
    assert!(store.torrent(id).unwrap().is_some(), "the torrent is kept");
    assert_eq!(stored_raw(&store, id), None);
}

#[test]
fn open_clears_raw_names_a_commit_would_not_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, archiving()).unwrap();
    let kept = insert(&mut store, &named_files(GBK_PATH, &[GBK_PATH]));
    let tagged = insert(&mut store, &single("t", vec![]));
    let row_b = insert(&mut store, &single("l", vec![]));
    let kept_raw = store.torrent(kept).unwrap().unwrap().name_raw;
    assert!(kept_raw.is_some(), "the control has a raw name");
    let set = |id: i64, raw: &[u8], enc: i64| {
        store
            .connection()
            .execute(
                "UPDATE torrents SET name_raw = ?2, name_enc = ?3 WHERE id = ?1",
                lodestar_store::rusqlite::params![id, raw, enc],
            )
            .unwrap();
    };
    set(tagged, b"t", 0);
    set(row_b, b"l\x81", i64::from(gbk().id()));
    store
        .connection()
        .execute("DELETE FROM settings WHERE key = ?1", [BLOB_CHECK_KEY])
        .unwrap();
    drop(store);
    let store = Store::open(&path, archiving()).unwrap();
    assert_eq!(store.torrent(kept).unwrap().unwrap().name_raw, kept_raw);
    for id in [tagged, row_b] {
        let row = store.torrent(id).unwrap().expect("the row stays");
        assert!(row.name_raw.is_none(), "{id}");
    }
}

#[test]
fn raw_name_rule_case_d() {
    let mut store = Store::open_in_memory(archiving()).unwrap();
    let jis = lodestar_metainfo::TextEncoding::for_label(b"iso-2022-jp").unwrap();
    let (p, _) = row_named(b"\x1b(IABCD\x1b(B", jis);
    let id = commit(&mut store, &p, 0).id();
    let row = store.torrent(id).unwrap().expect("the row stays");
    assert_eq!(row.name, p.name);
    assert!(row.name_raw.is_none());
}
