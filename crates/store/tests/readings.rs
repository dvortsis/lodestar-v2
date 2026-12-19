//! A stored torrent's other readings (`lodestar_metainfo::other_readings`)
//! read back from its row are the ones its parse gave, and an archive copy
//! is kept only where each of its text fields reads as those readings
//! hold. Synthetic, generated inputs only.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, TextEncoding, archive_forms, other_reading, other_readings};
use lodestar_store::{BLOB_CHECK_KEY, NewTorrent, SourceId, Store, StoreConfig};
use proptest::prelude::*;

const DHT: SourceId = SourceId::new(0).unwrap();
const CAP: usize = 1 << 20;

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

fn list(segs: &[Vec<u8>]) -> OwnedValue {
    OwnedValue::List(segs.iter().map(b).collect())
}

fn enc(label: &str) -> TextEncoding {
    TextEncoding::for_label(label.as_bytes()).unwrap()
}

/// A field: its text, and whether it's written in the torrent's legacy
/// encoding (else as UTF-8).
type Field = (String, bool);

/// A generated multi-file info dict: each name and path segment is a text
/// written in UTF-8 or in `legacy`; a file may carry a `path.utf-8` twin
/// of its path.
fn info_dict(legacy: TextEncoding, name: &Field, files: &[(Vec<Field>, bool)]) -> Option<Vec<u8>> {
    let write = |(text, in_legacy): &Field| -> Option<Vec<u8>> {
        if *in_legacy {
            legacy.encode_exact(text)
        } else {
            Some(text.clone().into_bytes())
        }
    };
    let mut list_v = Vec::new();
    for (path, twin) in files {
        let segs: Vec<Vec<u8>> = path.iter().map(write).collect::<Option<_>>()?;
        let mut f = vec![("length", OwnedValue::Int(1)), ("path", list(&segs))];
        if *twin {
            let utf8: Vec<Vec<u8>> = path.iter().map(|(t, _)| t.clone().into_bytes()).collect();
            f.push(("path.utf-8", list(&utf8)));
        }
        list_v.push(d(f));
    }
    let n = files.len();
    Some(to_vec(&d(vec![
        ("files", OwnedValue::List(list_v)),
        ("name", b(write(name)?)),
        ("piece length", OwnedValue::Int(16_384)),
        ("pieces", b(vec![0; n.div_ceil(16_384) * 20])),
    ])))
}

const TEXTS: &[&str] = &[
    "第一集 高清中文字幕",
    "日本語のファイル名",
    "電視劇合集",
    "한국어 자막",
    "Sample",
    "第二季",
    "ファイル",
    "合集.mkv",
    "Ελληνικά",
];

fn field() -> impl Strategy<Value = Field> {
    (0..TEXTS.len(), any::<bool>()).prop_map(|(i, l)| (TEXTS[i].to_owned(), l))
}

fn torrent() -> impl Strategy<Value = (usize, Field, Vec<(Vec<Field>, bool)>)> {
    let files = prop::collection::vec((prop::collection::vec(field(), 1..3), any::<bool>()), 1..5);
    (0..4usize, field(), files)
}

const LEGACY: [&str; 4] = ["gbk", "shift_jis", "big5", "euc-kr"];

fn insert(store: &mut Store, raw: &[u8], info: &Info) -> i64 {
    store
        .insert(&[NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_005,
            extra_flags: 0,
            source: DHT,
        }])
        .unwrap()[0]
        .id()
}

/// What the store gives for a row: its name, its tree's paths decoded,
/// and its legacy encoding.
fn row_view(store: &mut Store, id: i64) -> Option<lodestar_metainfo::OtherReadings> {
    let row = store.torrent_any(id).unwrap().unwrap();
    let tree = store.files(id).unwrap().unwrap();
    let legacy = store.legacy_encoding(id, tree.encoding).unwrap().unwrap();
    let paths: Vec<Vec<String>> = tree
        .files
        .iter()
        .map(|f| {
            f.path
                .iter()
                .map(|s| tree.encoding.decode(s).into_owned())
                .collect()
        })
        .collect();
    other_readings(
        &row.name,
        paths.iter().map(|p| p.iter().map(String::as_str)),
        legacy,
        CAP,
    )
    .unwrap()
}

/// Whether the view of `text` holds `reading`.
fn holds(text: &str, legacy: TextEncoding, reading: &str) -> bool {
    reading == text || other_reading(text, legacy).is_some_and(|v| v.contains(reading))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn row_readings_equal_parsed_readings((e, name, files) in torrent()) {
        let legacy = enc(LEGACY[e]);
        let Some(raw) = info_dict(legacy, &name, &files) else {
            return Ok(());
        };
        let Ok(info) = Info::parse(&raw) else {
            return Ok(());
        };
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let id = insert(&mut store, &raw, &info);
        prop_assert_eq!(row_view(&mut store, id), info.other_readings(CAP).unwrap());
    }

    #[test]
    fn an_archived_copy_holds_the_rows_text((e, name, files) in torrent()) {
        let legacy = enc(LEGACY[e]);
        let Some(raw) = info_dict(legacy, &name, &files) else {
            return Ok(());
        };
        let Ok(info) = Info::parse(&raw) else {
            return Ok(());
        };
        let mut store = Store::open_in_memory(StoreConfig {
            archive_raw: true,
            ..StoreConfig::default()
        })
        .unwrap();
        let id = insert(&mut store, &raw, &info);
        let Some(copy) = store.raw_info(id).unwrap() else {
            return Ok(());
        };
        // The copy's text, read as UTF-8 and in the torrent's legacy
        // encoding, reads as the row's view holds.
        let row = store.torrent_any(id).unwrap().unwrap();
        let tree = store.files(id).unwrap().unwrap();
        let l = store.legacy_encoding(id, tree.encoding).unwrap().unwrap();
        let forms = archive_forms(&copy).unwrap();
        let read = |raw: &[u8], text: &str| {
            holds(text, l, &String::from_utf8_lossy(raw)) && holds(text, l, &l.decode(raw))
        };
        prop_assert!(read(&forms.name, &row.name));
        prop_assert_eq!(forms.paths.len(), tree.files.len());
        for (raw, f) in forms.paths.iter().zip(&tree.files) {
            for (r, s) in raw.iter().zip(&f.path) {
                prop_assert!(read(r, &tree.encoding.decode(s)));
            }
        }
    }
}

/// A store holding one archived torrent whose tree is kept as UTF-8 text
/// with a legacy encoding beside it; its path, the torrent's id and its
/// legacy encoding.
fn archived_legacy(dir: &std::path::Path) -> (std::path::PathBuf, i64, TextEncoding) {
    let gbk = enc("gbk");
    let path = dir.join("lodestar.db");
    let seg = |t: &str| gbk.encode_exact(t).unwrap();
    // A legacy path beside a UTF-8 one the legacy encoding can't write.
    let files = vec![
        d(vec![
            ("length", OwnedValue::Int(1)),
            ("path", list(&[seg("第一集 高清中文字幕.mkv")])),
        ]),
        d(vec![
            ("length", OwnedValue::Int(1)),
            ("path", list(&[seg("第二集 高清中文字幕.mkv")])),
        ]),
        d(vec![
            ("length", OwnedValue::Int(1)),
            ("path", list(&["한국어".as_bytes().to_vec()])),
        ]),
    ];
    let raw = to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", b("Synthetic")),
        ("piece length", OwnedValue::Int(16_384)),
        ("pieces", b([0; 20])),
    ]));
    let info = Info::parse(&raw).unwrap();
    assert_eq!(info.path_encoding, TextEncoding::UTF8);
    assert_ne!(info.legacy_encoding, TextEncoding::UTF8);
    let mut store = Store::open(&path, archiving()).unwrap();
    let id = insert(&mut store, &raw, &info);
    assert!(
        store.raw_info(id).unwrap().is_some(),
        "kept, its encoding known"
    );
    (path, id, info.legacy_encoding)
}

fn archiving() -> StoreConfig {
    StoreConfig {
        archive_raw: true,
        ..StoreConfig::default()
    }
}

/// Sets the row's recorded legacy encoding and raw name, and has the next
/// open check every archive copy.
fn recheck(path: &std::path::Path, id: i64, legacy_enc: Option<i64>) {
    let store = Store::open(path, archiving()).unwrap();
    store
        .connection()
        .execute(
            "UPDATE torrents SET legacy_enc = ?2, name_raw = NULL, name_enc = NULL
             WHERE id = ?1",
            lodestar_store::rusqlite::params![id, legacy_enc],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE settings SET value = ?1 WHERE key = ?2",
            [format!("recheck:{id}:0:{id}"), BLOB_CHECK_KEY.to_owned()],
        )
        .unwrap();
}

fn copies(store: &Store, id: i64) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT count(*) FROM torrent_raw WHERE torrent_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

/// A row with no legacy encoding recorded records the one metainfo reads
/// in its archive copy when the store checks the copy, and keeps it; the
/// check then goes back to where it was.
#[test]
fn a_copy_records_its_rows_legacy_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let (path, id, legacy) = archived_legacy(dir.path());
    recheck(&path, id, None);
    let mut store = Store::open(&path, archiving()).unwrap();
    assert_eq!(store.archive_copies_dropped(), 0);
    assert_eq!(copies(&store, id), 1);
    let tree = store.files(id).unwrap().unwrap();
    assert_eq!(
        store.legacy_encoding(id, tree.encoding).unwrap(),
        Some(legacy)
    );
    let stage: String = store
        .connection()
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [BLOB_CHECK_KEY],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stage, format!("done:{id}"));
}

/// Runs `sql` on row `id`, clears its legacy encoding and raw name, and
/// sets the check's stage to `stage`, for the next open.
fn set_up(path: &std::path::Path, id: i64, sql: &str, stage: &str) {
    let store = Store::open(path, archiving()).unwrap();
    let c = store.connection();
    c.execute(
        "UPDATE torrents SET legacy_enc = NULL, name_raw = NULL, name_enc = NULL
         WHERE id = ?1",
        [id],
    )
    .unwrap();
    c.execute(sql, [id]).unwrap();
    c.execute(
        "UPDATE settings SET value = ?1 WHERE key = ?2",
        [stage, BLOB_CHECK_KEY],
    )
    .unwrap();
}

fn stage(store: &Store) -> String {
    store
        .connection()
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [BLOB_CHECK_KEY],
            |r| r.get(0),
        )
        .unwrap()
}

fn recorded(store: &Store, id: i64) -> Option<i64> {
    store
        .connection()
        .query_row("SELECT legacy_enc FROM torrents WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap()
}

/// The check over every archive copy ends at the mark it was given, below
/// the last row it read: the rows above the mark are then checked as new.
#[test]
fn a_recheck_ends_at_its_mark() {
    let dir = tempfile::tempdir().unwrap();
    let (path, id, _) = archived_legacy(dir.path());
    let mut store = Store::open(&path, archiving()).unwrap();
    let raw = to_vec(&d(vec![
        ("length", OwnedValue::Int(1)),
        ("name", b("Second.mkv")),
        ("piece length", OwnedValue::Int(16_384)),
        ("pieces", b([0; 20])),
    ]));
    let second = insert(&mut store, &raw, &Info::parse(&raw).unwrap());
    assert!(second > id);
    drop(store);
    // A raw name a commit wouldn't store, on both rows: the rows above the
    // mark are checked again once the recheck is done, the rest are not.
    set_up(
        &path,
        id,
        "UPDATE torrents SET name_raw = x'01', name_enc = 0 WHERE id >= ?1",
        &format!("recheck:{second}:0:{id}"),
    );
    let store = Store::open(&path, archiving()).unwrap();
    assert_eq!(stage(&store), format!("done:{second}"));
    let name_raw = |id: i64| -> Option<Vec<u8>> {
        store
            .connection()
            .query_row("SELECT name_raw FROM torrents WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_eq!(name_raw(id), Some(vec![1]));
    assert_eq!(name_raw(second), None);
}

/// A row marked `REMOTE_UNVERIFIED` records no legacy encoding from its
/// copy.
#[test]
fn an_unverified_row_records_no_legacy_encoding_from_its_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (path, id, _) = archived_legacy(dir.path());
    let sql = format!(
        "UPDATE torrents SET flags = flags | {} WHERE id = ?1",
        lodestar_store::flags::REMOTE_UNVERIFIED
    );
    set_up(&path, id, &sql, &format!("recheck:{id}:0:{id}"));
    let store = Store::open(&path, archiving()).unwrap();
    assert_eq!(stage(&store), format!("done:{id}"));
    assert_eq!(recorded(&store, id), None);
}

/// A copy dropped by the check leaves its row's legacy encoding unrecorded.
#[test]
fn a_dropped_copy_records_no_legacy_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let (path, id, _) = archived_legacy(dir.path());
    set_up(
        &path,
        id,
        "UPDATE torrents SET name_raw = x'01', name_enc = 0 WHERE id = ?1",
        &format!("recheck:{id}:0:{id}"),
    );
    let store = Store::open(&path, archiving()).unwrap();
    assert_eq!(store.archive_copies_dropped(), 1);
    assert_eq!(copies(&store, id), 0);
    assert_eq!(recorded(&store, id), None);
}

/// A copy whose row records a legacy encoding the copy's text doesn't read
/// within is dropped when the store checks it, and counted.
#[test]
fn a_copy_the_row_cant_read_is_dropped_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    let (path, id, _) = archived_legacy(dir.path());
    recheck(&path, id, Some(i64::from(TextEncoding::UTF8.id())));
    let store = Store::open(&path, archiving()).unwrap();
    assert_eq!(store.archive_copies_dropped(), 1);
    assert_eq!(copies(&store, id), 0);
}

/// Every row a commit writes records its legacy encoding, UTF-8 included;
/// a row with none recorded reads one from its raw name or file tree, or
/// has none.
#[test]
fn the_legacy_encoding_is_recorded_for_every_row() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let raw = info_dict(
        TextEncoding::UTF8,
        &("Ελληνικά".to_owned(), false),
        &[(vec![("Sample.mkv".to_owned(), false)], false)],
    )
    .unwrap();
    let info = Info::parse(&raw).unwrap();
    let id = insert(&mut store, &raw, &info);
    let tree = store.files(id).unwrap().unwrap();
    assert_eq!(
        store.legacy_encoding(id, tree.encoding).unwrap(),
        Some(TextEncoding::UTF8)
    );
    let recorded: Option<i64> = store
        .connection()
        .query_row("SELECT legacy_enc FROM torrents WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(recorded, Some(0));
    store
        .connection()
        .execute("UPDATE torrents SET legacy_enc = NULL", [])
        .unwrap();
    assert_eq!(store.legacy_encoding(id, tree.encoding).unwrap(), None);
    let gbk = enc("gbk");
    assert_eq!(store.legacy_encoding(id, gbk).unwrap(), Some(gbk));
}

/// A torrent prepared from no info dict (an import's row, `info_size` 0)
/// records no legacy encoding.
#[test]
fn a_row_with_no_info_dict_records_no_legacy_encoding() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let raw = info_dict(
        enc("gbk"),
        &("第一集 高清中文字幕".to_owned(), true),
        &[(vec![("Sample.mkv".to_owned(), false)], false)],
    )
    .unwrap();
    let mut info = Info::parse(&raw).unwrap();
    assert!(
        store
            .preparer()
            .prepare(&info, None)
            .unwrap()
            .legacy_enc
            .is_some()
    );
    info.info_size = 0;
    assert_eq!(
        store.preparer().prepare(&info, None).unwrap().legacy_enc,
        None
    );
    let id = store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_005,
            extra_flags: 0,
            source: DHT,
        }])
        .unwrap()[0]
        .id();
    let recorded: Option<i64> = store
        .connection()
        .query_row("SELECT legacy_enc FROM torrents WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(recorded, None);
}
