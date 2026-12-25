use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, TextEncoding};
use lodestar_store::rusqlite::types::Value;
use lodestar_store::{
    Inserted, Issued, NewTorrent, PreparedTorrent, SourceId, Store, StoreConfig, WriteBatch, flags,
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

/// A multi-file v1 info dict with `n` episode files.
fn season(name: &str, n: usize) -> Vec<u8> {
    let files = (1..=n)
        .map(|e| {
            d(vec![
                ("length", i(1_000_000 + e as i64)),
                (
                    "path",
                    OwnedValue::List(vec![b(format!("{name}.S01E{e:02}.1080p.WEB-DL.mkv"))]),
                ),
            ])
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", b(name)),
        ("piece length", i(1 << 20)),
        ("pieces", b(vec![0; n * 20])),
        ("x_publisher", b("someone")),
    ]))
}

fn single(name: &[u8], extra: Vec<(&str, OwnedValue)>) -> Vec<u8> {
    let mut entries = vec![
        ("length", i(5)),
        ("name", b(name)),
        ("piece length", i(16_384)),
        ("pieces", b([0; 20])),
    ];
    entries.extend(extra);
    to_vec(&d(entries))
}

fn hybrid() -> Vec<u8> {
    let tree = d(vec![(
        "a.bin",
        d(vec![(
            "",
            d(vec![("length", i(100)), ("pieces root", b([5; 32]))]),
        )]),
    )]);
    to_vec(&d(vec![
        ("file tree", tree),
        ("length", i(100)),
        ("meta version", i(2)),
        ("name", b("a.bin")),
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

fn mem() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

#[test]
fn file_database_is_configured() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let store = Store::open(&path, StoreConfig::default()).unwrap();
    let conn = store.connection();
    let pragma = |name: &str| -> String {
        let v: Value = conn
            .query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
            .unwrap();
        match v {
            Value::Integer(i) => i.to_string(),
            Value::Text(t) => t,
            other => format!("{other:?}"),
        }
    };
    assert_eq!(pragma("page_size"), "16384");
    assert_eq!(pragma("journal_mode"), "wal");
    assert_eq!(pragma("auto_vacuum"), "2"); // incremental
    assert_eq!(pragma("foreign_keys"), "1");
    assert_eq!(pragma("synchronous"), "1"); // normal
    let strict: i64 = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_list WHERE schema = 'main' AND strict = 0
             AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(strict, 0, "every table is STRICT");
    drop(store);
    // Reopening applies nothing new and keeps working.
    Store::open(&path, StoreConfig::default()).unwrap();
}

#[test]
fn insert_and_read_back() {
    let mut store = mem();
    let raw = season("Some.Show", 8);
    let info = Info::parse(&raw).unwrap();
    let [Inserted::New(id)] = store.insert(&[new(&info, &raw)]).unwrap()[..] else {
        panic!("expected one new row");
    };

    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.info_hash, info.primary_hash());
    assert_eq!(row.info_hash_v2, None);
    assert_eq!(row.name, "Some.Show");
    assert_eq!(row.name_raw, None);
    assert_eq!(row.size, info.total_size);
    assert_eq!(row.piece_len, 1 << 20);
    assert_eq!(row.piece_count, 8);
    assert_eq!(row.file_count, 8);
    assert_eq!(row.info_size, raw.len() as u64);
    assert_eq!(row.flags, 0);
    assert_eq!(row.discovered_at, 1_700_000_000);
    assert_eq!(row.metadata_at, 1_700_000_005);
    assert_eq!(row.last_seen_at, 1_700_000_000);

    let tree = store.files(id).unwrap().unwrap();
    assert_eq!(tree.files, info.files);
    assert_eq!(tree.encoding, TextEncoding::UTF8);
    assert_eq!(store.extra(id).unwrap(), None);
    // Archiving is off by default.
    assert_eq!(store.raw_info(id).unwrap(), None);
    assert_eq!(store.find(&info.primary_hash()).unwrap(), Some(id));
    assert_eq!(store.count().unwrap(), 1);
    assert!(store.torrent(id + 1).unwrap().is_none());
    assert!(store.files(id + 1).unwrap().is_none());
}

#[test]
fn duplicates_are_detected_within_and_across_batches() {
    let mut store = mem();
    let raw = season("Dup", 2);
    let info = Info::parse(&raw).unwrap();
    let out = store.insert(&[new(&info, &raw), new(&info, &raw)]).unwrap();
    assert_eq!(out, vec![Inserted::New(1), Inserted::Existing(1)]);
    assert_eq!(
        store.insert(&[new(&info, &raw)]).unwrap(),
        vec![Inserted::Existing(1)]
    );
    assert_eq!(store.count().unwrap(), 1);
}

#[test]
fn hybrid_is_found_under_both_hashes() {
    let mut store = mem();
    let raw = hybrid();
    let info = Info::parse(&raw).unwrap();
    let id = store.insert(&[new(&info, &raw)]).unwrap()[0].id();
    let v2 = info.v2.unwrap();
    assert_eq!(store.find(&info.v1.unwrap()).unwrap(), Some(id));
    assert_eq!(store.find(&v2.truncated()).unwrap(), Some(id));
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.info_hash_v2, Some(v2));
    assert_eq!(row.flags, flags::V2 | flags::HYBRID | flags::SINGLE_FILE);
    assert_eq!(
        store.files(id).unwrap().unwrap().files[0].pieces_root,
        Some([5; 32])
    );
}

#[test]
fn legacy_names_keep_raw_bytes() {
    let mut store = mem();
    let gbk = encoding_rs::GBK
        .encode("中文电视剧第一季高清")
        .0
        .into_owned();
    let raw = single(&gbk, vec![("private", i(1))]);
    let info = Info::parse(&raw).unwrap();
    let id = store.insert(&[new(&info, &raw)]).unwrap()[0].id();
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "中文电视剧第一季高清");
    let name_raw = row.name_raw.unwrap();
    assert_eq!(name_raw.raw, gbk);
    assert_eq!(name_raw.decode(), "中文电视剧第一季高清");
    assert_eq!(row.flags, flags::PRIVATE | flags::SINGLE_FILE);
    let tree = store.files(id).unwrap().unwrap();
    assert_eq!(tree.files[0].path, vec![gbk]);
    assert_eq!(tree.encoding, info.path_encoding);
}

#[test]
fn raw_archive_strips_pieces() {
    let mut store = Store::open_in_memory(StoreConfig {
        archive_raw: true,
        ..StoreConfig::default()
    })
    .unwrap();
    let raw = single(b"a", vec![]);
    let info = Info::parse(&raw).unwrap();
    let id = store
        .insert(&[NewTorrent {
            extra_flags: flags::IMPORTED,
            ..new(&info, &raw)
        }])
        .unwrap()[0]
        .id();
    assert_eq!(
        store.raw_info(id).unwrap().as_deref(),
        Some(&b"d6:lengthi5e4:name1:a12:piece lengthi16384ee"[..])
    );
    assert_ne!(
        store.torrent(id).unwrap().unwrap().flags & flags::IMPORTED,
        0
    );
}

#[test]
fn ids_are_never_reused_and_children_cascade() {
    let mut store = mem();
    let a = single(b"a", vec![]);
    let b_ = single(b"b", vec![]);
    let info_a = Info::parse(&a).unwrap();
    let info_b = Info::parse(&b_).unwrap();
    let id_a = store.insert(&[new(&info_a, &a)]).unwrap()[0].id();
    store
        .connection()
        .execute("DELETE FROM torrents WHERE id = ?1", [id_a])
        .unwrap();
    assert!(store.files(id_a).unwrap().is_none(), "cascaded");
    let id_b = store.insert(&[new(&info_b, &b_)]).unwrap()[0].id();
    assert!(id_b > id_a);
}

/// STORE-03: what the store has issued, and raising it past a search
/// index that a power loss left ahead of it. Raising never lowers, and
/// the next torrent and log entry take the ids after it.
#[test]
fn issued_ids_are_raised_and_never_lowered() {
    let mut store = mem();
    let a = single(b"a", vec![]);
    let info_a = Info::parse(&a).unwrap();
    let id_a = store.insert(&[new(&info_a, &a)]).unwrap()[0].id();
    let issued = store.issued().unwrap();
    assert_eq!((issued.id, issued.stored), (id_a, id_a));
    assert_eq!(issued.reindex_seq, 0);

    assert!(store.raise_issued(id_a + 10, 7).unwrap());
    assert_eq!(
        store.issued().unwrap(),
        Issued {
            id: id_a + 10,
            reindex_seq: 7,
            stored: id_a,
        }
    );
    // Already there, or lower: nothing changes.
    assert!(!store.raise_issued(id_a + 10, 7).unwrap());
    assert!(!store.raise_issued(1, 1).unwrap());
    assert_eq!(store.issued().unwrap().id, id_a + 10);

    let b_ = single(b"b", vec![]);
    let info_b = Info::parse(&b_).unwrap();
    let id_b = store.insert(&[new(&info_b, &b_)]).unwrap()[0].id();
    assert_eq!(id_b, id_a + 11);
    store
        .connection()
        .execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id_b])
        .unwrap();
    assert_eq!(store.reindex_head().unwrap(), 8);
}

#[test]
fn trained_dictionary_shrinks_blobs_and_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    let raws: Vec<Vec<u8>> = (0..600)
        .map(|n| season(&format!("Show.Number.{n}.2024"), 3 + n % 10))
        .collect();
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    let batch: Vec<_> = infos.iter().zip(&raws).map(|(i, r)| new(i, r)).collect();
    store.insert(&batch).unwrap();
    let blob_bytes = |s: &Store| -> i64 {
        s.connection()
            .query_row("SELECT sum(length(data)) FROM torrent_files", [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    let before = blob_bytes(&store);

    assert_eq!(store.active_file_dict(), None);
    let dict = store.train_file_dict(1000, 16 << 10).unwrap().unwrap();
    assert_eq!(store.active_file_dict(), Some(dict));
    assert_eq!(store.recompress_files(100).unwrap(), 600);
    assert_eq!(store.recompress_files(100).unwrap(), 0, "idempotent");
    let after = blob_bytes(&store);
    assert!(after * 2 < before, "{after} vs {before}");
    drop(store);

    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    assert_eq!(store.active_file_dict(), Some(dict));
    for (n, info) in infos.iter().enumerate() {
        let tree = store.files(n as i64 + 1).unwrap().unwrap();
        assert_eq!(tree.files, info.files);
    }
}

#[test]
fn too_few_samples_skip_training() {
    let mut store = mem();
    let raw = season("x", 2);
    let info = Info::parse(&raw).unwrap();
    store.insert(&[new(&info, &raw)]).unwrap();
    assert_eq!(store.train_file_dict(100, 16 << 10).unwrap(), None);
}

#[test]
fn provenance_accumulates_source_bits() {
    let mut store = mem();
    let nyaa = store.register_source("nyaa", "1.0", 1).unwrap();
    let dht = store.register_source("dht", "1.0", 1).unwrap();
    assert_eq!((nyaa.get(), dht.get()), (0, 1));
    let raw = season("Show", 2);
    let info = Info::parse(&raw).unwrap();
    let id = store
        .insert(&[NewTorrent {
            source: nyaa,
            ..new(&info, &raw)
        }])
        .unwrap()[0]
        .id();
    let again = store
        .insert(&[NewTorrent {
            source: dht,
            ..new(&info, &raw)
        }])
        .unwrap();
    assert_eq!(again, vec![Inserted::Existing(id)]);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.sources, 0b11);
    assert_eq!(row.first_source, Some(nyaa));
}

#[test]
fn sources_register_once_and_cap_at_64() {
    let mut store = mem();
    let a = store.register_source("dht", "0.1", 10).unwrap();
    assert_eq!(store.register_source("dht", "0.2", 20).unwrap(), a);
    let rows = store.sources().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].version.as_str(), rows[0].added_at), ("0.2", 10));
    store
        .set_source_state(a, lodestar_store::SourceState::Paused)
        .unwrap();
    assert_eq!(
        store.sources().unwrap()[0].state,
        lodestar_store::SourceState::Paused
    );
    for i in 1..64 {
        store.register_source(&format!("p{i}"), "1", 0).unwrap();
    }
    assert!(matches!(
        store.register_source("one-too-many", "1", 0),
        Err(lodestar_store::Error::TooManySources)
    ));
    // Ids above 63 can't even be constructed.
    assert!(SourceId::new(64).is_none());
}

#[test]
fn ids_come_from_the_shared_sequence() {
    let mut store = mem();
    let seq = |s: &Store| -> i64 {
        s.connection()
            .query_row("SELECT next FROM id_seq", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(seq(&store), 1);
    let a = single(b"a", vec![]);
    let info = Info::parse(&a).unwrap();
    let id = store.insert(&[new(&info, &a)]).unwrap()[0].id();
    assert_eq!((id, seq(&store)), (1, 2));
    // Another item table taking id 2 from the sequence pushes torrents on.
    store
        .connection()
        .execute("UPDATE id_seq SET next = next + 1", [])
        .unwrap();
    let b_ = single(b"b", vec![]);
    let info = Info::parse(&b_).unwrap();
    assert_eq!(store.insert(&[new(&info, &b_)]).unwrap()[0].id(), 3);
    // A duplicate takes no id.
    store.insert(&[new(&info, &b_)]).unwrap();
    assert_eq!(seq(&store), 4);
}

#[test]
fn counters_add_up_inside_writes() {
    use lodestar_store::{CohortCount, Counter, Event, WriteBatch};
    let mut store = mem();
    let c = |value| Counter {
        hour: 470_000,
        metric: 1,
        dim: 2,
        key: 3,
        value,
    };
    let cohort = |count| CohortCount {
        cohort: 470_000,
        source: DHT,
        stage: 1,
        reason: 0,
        count,
    };
    let raw = single(b"a", vec![]);
    let info = Info::parse(&raw).unwrap();
    let torrents = [new(&info, &raw)];
    let events = [Event {
        at: 1_692_000_000,
        kind: 1,
        detail: "start".into(),
    }];
    store
        .write(&WriteBatch {
            torrents: &torrents,
            prepared: &[],
            touches: &[],
            counters: &[c(5), Counter { key: 4, ..c(1) }],
            cohorts: &[cohort(7)],
            queue: lodestar_store::QueueDelta::default(),
            events: &events,
            filtered: &[],
            swarm: &[],
            prepared_by: &[],
            class_gen: None,
            holds_gen: None,
            lists_epoch: None,
            core_epoch: None,
            hold_sigs: &[],
        })
        .unwrap();
    // A counters-only transaction (nothing to ingest).
    store
        .write(&WriteBatch {
            counters: &[c(2)],
            cohorts: &[cohort(1)],
            ..WriteBatch::default()
        })
        .unwrap();
    let got = store.rollup(1, 470_000, 470_001).unwrap();
    assert_eq!(got, vec![c(7), Counter { key: 4, ..c(1) }]);
    assert!(store.rollup(2, 0, i64::MAX).unwrap().is_empty());
    assert_eq!(store.cohorts(0, i64::MAX).unwrap(), vec![cohort(8)]);
    assert_eq!(store.events(0, i64::MAX).unwrap(), events);
    assert_eq!(store.count().unwrap(), 1);
    // The newest event of the asked kinds, by insertion order.
    let ev = |at, kind| Event {
        at,
        kind,
        detail: String::new(),
    };
    store
        .write(&WriteBatch {
            events: &[ev(10, 3), ev(5, 4), ev(20, 9)],
            ..WriteBatch::default()
        })
        .unwrap();
    assert_eq!(store.last_event(&[3, 4]).unwrap(), Some(ev(5, 4)));
    assert_eq!(store.last_event(&[3]).unwrap(), Some(ev(10, 3)));
    assert_eq!(
        store.last_event(&[1]).unwrap().map(|e| e.at),
        Some(1_692_000_000)
    );
    assert_eq!(store.last_event(&[42]).unwrap(), None);
    assert_eq!(store.last_event(&[]).unwrap(), None);
}

#[test]
fn fetch_queue_round_trips_and_is_replaced() {
    use lodestar_metainfo::InfoHash;
    use lodestar_store::QueuedKey;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("q.db");
    let key = |b: u8, priority| QueuedKey {
        info_hash: InfoHash([b; 20]),
        source: DHT,
        cohort: 470_000 + i64::from(b),
        strategy: 2,
        priority,
        attempts: 3,
        private_source: b % 2 == 1,
        held: None,
    };
    {
        let mut store = Store::open(&path, StoreConfig::default()).unwrap();
        store
            .save_fetch_queue(&[key(1, 0), key(2, 9), key(1, 5)])
            .unwrap();
    }
    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    // Highest priority first; a repeated hash keeps its first entry.
    assert_eq!(
        store.load_fetch_queue().unwrap(),
        vec![key(2, 9), key(1, 0)]
    );
    store.save_fetch_queue(&[key(3, 1)]).unwrap();
    assert_eq!(store.load_fetch_queue().unwrap(), vec![key(3, 1)]);
}

/// X-cluster-reconcile-keys: a saved key a remote worker held keeps its
/// holder and token, whatever the token's top bit (its 64-bit pattern is
/// stored); one with none comes back with none.
#[test]
fn fetch_queue_keeps_a_remote_holder_and_its_token() {
    use lodestar_metainfo::InfoHash;
    use lodestar_store::{QueueHolder, QueuedKey};
    let key = |b: u8, held| QueuedKey {
        info_hash: InfoHash([b; 20]),
        source: DHT,
        cohort: 470_000,
        strategy: 2,
        priority: 0,
        attempts: 0,
        private_source: false,
        held,
    };
    let high = QueueHolder {
        worker: u32::MAX,
        token: (u64::from(u32::MAX - 1) << 32) | 7,
    };
    let low = QueueHolder {
        worker: 3,
        token: (100 << 32) | 1,
    };
    let mut store = mem();
    let saved = [key(1, Some(high)), key(2, Some(low)), key(3, None)];
    store.save_fetch_queue(&saved).unwrap();
    let mut loaded = store.load_fetch_queue().unwrap();
    loaded.sort_by_key(|k| k.info_hash);
    assert_eq!(loaded, saved);
}

#[test]
fn touches_add_sources_and_report_misses() {
    use lodestar_metainfo::InfoHash;
    use lodestar_store::{Touch, WriteBatch};
    let mut store = mem();
    let raw = hybrid();
    let info = Info::parse(&raw).unwrap();
    let id = store.insert(&[new(&info, &raw)]).unwrap()[0].id();
    let v2_short = InfoHash(info.v2.unwrap().0[..20].try_into().unwrap());
    let written = store
        .write(&WriteBatch {
            touches: &[
                Touch {
                    hash: v2_short,
                    sources: 0b110,
                    at: 0,
                    public: true,
                },
                Touch {
                    hash: InfoHash([7; 20]),
                    sources: 1,
                    at: 0,
                    public: true,
                },
            ],
            ..WriteBatch::default()
        })
        .unwrap();
    assert_eq!(written.touched, vec![Some(id), None]);
    assert_eq!(store.torrent(id).unwrap().unwrap().sources, 0b111);
    let mut hashes = Vec::new();
    store.for_each_swarm_hash(|h| hashes.push(h)).unwrap();
    assert_eq!(hashes, vec![info.primary_hash(), v2_short]);
    assert_eq!(store.setting_i64("first_run").unwrap(), None);
    store.set_setting_i64("first_run", 5).unwrap();
    store.set_setting_i64("first_run", 6).unwrap();
    assert_eq!(store.setting_i64("first_run").unwrap(), Some(6));
}

#[test]
fn a_reader_sees_the_writers_commits_and_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    let mut writer = Store::open(&path, StoreConfig::default()).unwrap();
    let reader = Store::open_reader(&path, StoreConfig::default()).unwrap();
    assert!(reader.latest(5).unwrap().is_empty());
    for name in [b"a", b"b", b"c"] {
        let raw = single(name, vec![]);
        let info = Info::parse(&raw).unwrap();
        writer.insert(&[new(&info, &raw)]).unwrap();
    }
    let names: Vec<String> = reader
        .latest(2)
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, vec!["c", "b"]);
    assert!(
        reader
            .connection()
            .execute("DELETE FROM torrents", [])
            .is_err()
    );
    assert_eq!(writer.count().unwrap(), 3);
    // A database this build hasn't migrated can't be read.
    let empty = dir.path().join("empty.db");
    rusqlite_create(&empty);
    assert!(Store::open_reader(&empty, StoreConfig::default()).is_err());
}

fn rusqlite_create(path: &std::path::Path) {
    let conn = lodestar_store::rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);
         INSERT INTO schema_migrations VALUES (1, 0);",
    )
    .unwrap();
}

#[test]
fn partial_imports_are_upgraded_by_a_fetched_info_dict() {
    let mut store = mem();
    let raw = season("Big.Pack", 3);
    let real = Info::parse(&raw).unwrap();
    // An import that only knows the name and size.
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
    assert_eq!(store.partial_hashes(10).unwrap(), vec![real.primary_hash()]);
    assert_eq!(store.files(id).unwrap().unwrap().files.len(), 0);
    // Re-inserting the import changes nothing.
    store
        .insert(&[NewTorrent {
            info: &partial,
            raw_info: None,
            extra_flags: flags::IMPORTED | flags::FILES_PARTIAL,
            ..new(&real, &raw)
        }])
        .unwrap();
    assert_eq!(store.files(id).unwrap().unwrap().files.len(), 0);
    // The fetched info dict fills it in.
    let again = store.insert(&[new(&real, &raw)]).unwrap();
    assert_eq!(again, vec![Inserted::Existing(id)]);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(store.files(id).unwrap().unwrap().files.len(), 3);
    assert_eq!(row.file_count, 3);
    assert_eq!(row.flags & flags::FILES_PARTIAL, 0);
    assert_ne!(
        row.flags & flags::IMPORTED,
        0,
        "keeps its import provenance"
    );
    assert!(store.partial_hashes(10).unwrap().is_empty());
    assert_eq!(
        store.reindex_after(0, 10).unwrap(),
        vec![(1, id)],
        "queued for re-indexing"
    );
}

fn prepared<'a>(p: &'a lodestar_store::Prepared) -> PreparedTorrent<'a> {
    PreparedTorrent {
        torrent: p,
        discovered_at: 1_700_000_000,
        metadata_at: 1_700_000_005,
        extra_flags: 0,
        source: DHT,
        verified: true,
    }
}

fn commit(store: &mut Store, p: &lodestar_store::Prepared) -> Inserted {
    store
        .write(&WriteBatch {
            prepared: &[prepared(p)],
            ..WriteBatch::default()
        })
        .unwrap()
        .prepared[0]
}

/// Preparing ahead (§19.4) stores exactly what an in-transaction insert
/// stores: the same row, file blob and extra keys.
#[test]
fn prepared_inserts_match_direct_inserts() {
    for raw in [
        season("Some.Show.S01", 4),
        single(b"Caf\xe9.mkv", vec![("x_cross_seed", b("abc"))]),
        hybrid(),
    ] {
        let info = Info::parse(&raw).unwrap();
        let mut direct = mem();
        let a = direct.insert(&[new(&info, &raw)]).unwrap()[0].id();
        let mut ahead = mem();
        let p = ahead.preparer().prepare(&info, Some(&raw)).unwrap();
        let swarm: Vec<_> = p.swarm_hashes().collect();
        assert_eq!(swarm, info.swarm_hashes().collect::<Vec<_>>());
        let Inserted::New(b) = commit(&mut ahead, &p) else {
            panic!("new torrent")
        };
        assert_eq!(direct.torrent(a).unwrap(), ahead.torrent(b).unwrap());
        assert_eq!(direct.files(a).unwrap(), ahead.files(b).unwrap());
        assert_eq!(direct.extra(a).unwrap(), ahead.extra(b).unwrap());
        // Committing it again only adds the source.
        assert_eq!(commit(&mut ahead, &p), Inserted::Existing(b));
    }
}

#[test]
fn prepared_blobs_must_name_a_known_dictionary() {
    let mut store = mem();
    let raw = season("Pack", 2);
    let info = Info::parse(&raw).unwrap();
    let mut p = store.preparer().prepare(&info, Some(&raw)).unwrap();
    p.files.dict_id = Some(99);
    let err = store
        .write(&WriteBatch {
            prepared: &[prepared(&p)],
            ..WriteBatch::default()
        })
        .unwrap_err();
    assert!(err.to_string().contains("unknown dictionary"), "{err}");
    assert_eq!(store.count().unwrap(), 0, "the transaction rolled back");
}

#[test]
fn a_prepared_fetch_upgrades_a_partial_import() {
    let mut store = mem();
    let raw = season("Big.Pack", 3);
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
    let p = store.preparer().prepare(&real, Some(&raw)).unwrap();
    // Unverified (an import of the same dict) changes nothing.
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                verified: false,
                ..prepared(&p)
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    assert_eq!(store.files(id).unwrap().unwrap().files.len(), 0);
    assert_eq!(commit(&mut store, &p), Inserted::Existing(id));
    assert_eq!(store.files(id).unwrap().unwrap().files.len(), 3);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.flags & flags::FILES_PARTIAL, 0);
    assert_ne!(row.flags & flags::IMPORTED, 0);
}

#[test]
fn verified_partial_upgrades_replace_names_encodings_and_archive() {
    let legacy = encoding_rs::GBK
        .encode("中文电视剧第一季高清")
        .0
        .into_owned();
    for (imported_name, verified_name) in [
        (legacy.as_slice(), b"Verified.Name.mkv".as_slice()),
        (b"Imported.Name".as_slice(), legacy.as_slice()),
    ] {
        for archive_raw in [false, true] {
            for ahead in [false, true] {
                let config = StoreConfig {
                    archive_raw,
                    ..StoreConfig::default()
                };
                let mut store = Store::open_in_memory(config.clone()).unwrap();
                let mut reference = Store::open_in_memory(config).unwrap();
                let raw = single(verified_name, vec![]);
                let real = Info::parse(&raw).unwrap();
                let expected_id = reference.insert(&[new(&real, &raw)]).unwrap()[0].id();
                let mut partial = real.clone();
                partial.name = Info::parse(&single(imported_name, vec![])).unwrap().name;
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
                let before = store.torrent(id).unwrap().unwrap();
                let p = store.preparer().prepare(&real, Some(&raw)).unwrap();
                // An unverified duplicate must not make imported claims authoritative.
                store
                    .write(&WriteBatch {
                        prepared: &[PreparedTorrent {
                            verified: false,
                            ..prepared(&p)
                        }],
                        ..WriteBatch::default()
                    })
                    .unwrap();
                assert_eq!(store.torrent(id).unwrap().unwrap().name, before.name);
                assert_eq!(store.raw_info(id).unwrap(), None);
                if ahead {
                    assert_eq!(commit(&mut store, &p), Inserted::Existing(id));
                } else {
                    assert_eq!(
                        store.insert(&[new(&real, &raw)]).unwrap(),
                        [Inserted::Existing(id)]
                    );
                }
                let row = store.torrent(id).unwrap().unwrap();
                let expected = reference.torrent(expected_id).unwrap().unwrap();
                assert_eq!(row.name, expected.name);
                assert_eq!(row.name_raw, expected.name_raw);
                assert_eq!(
                    store.raw_info(id).unwrap(),
                    reference.raw_info(expected_id).unwrap()
                );
                assert_eq!(row.flags & flags::FILES_PARTIAL, 0);
                assert_ne!(row.flags & flags::IMPORTED, 0);
                assert_eq!(row.discovered_at, before.discovered_at);
                assert_eq!(store.reindex_after(0, 10).unwrap().len(), 1);
            }
        }
    }
}

#[test]
fn partial_upgrade_archive_and_name_roll_back_with_the_transaction() {
    let mut store = Store::open_in_memory(StoreConfig {
        archive_raw: true,
        ..StoreConfig::default()
    })
    .unwrap();
    let raw = single(b"Verified.Name.mkv", vec![]);
    let real = Info::parse(&raw).unwrap();
    let mut partial = real.clone();
    partial.name = Info::parse(&single(b"Imported.Name", vec![])).unwrap().name;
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
    let stale = b"de";
    store
        .connection()
        .execute(
            "INSERT INTO torrent_raw (torrent_id, data) VALUES (?1, ?2)",
            lodestar_store::rusqlite::params![id, &stale[..]],
        )
        .unwrap();
    let before = store.torrent(id).unwrap().unwrap();
    store
        .connection()
        .execute_batch(
            "CREATE TRIGGER fail_upgrade_reindex BEFORE INSERT ON reindex_log BEGIN
             SELECT RAISE(ABORT, 'injected reindex failure'); END;",
        )
        .unwrap();
    let p = store.preparer().prepare(&real, Some(&raw)).unwrap();
    assert!(
        store
            .write(&WriteBatch {
                prepared: &[prepared(&p)],
                ..WriteBatch::default()
            })
            .is_err()
    );
    assert_eq!(store.torrent(id).unwrap().unwrap(), before);
    let kept: Vec<u8> = store
        .connection()
        .query_row(
            "SELECT data FROM torrent_raw WHERE torrent_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, stale, "the stored copy is unchanged");
    assert!(store.files(id).unwrap().unwrap().files.is_empty());
    assert!(store.reindex_after(0, 10).unwrap().is_empty());
    store
        .connection()
        .execute_batch("DROP TRIGGER fail_upgrade_reindex")
        .unwrap();
    assert_eq!(commit(&mut store, &p), Inserted::Existing(id));
    assert_eq!(
        store.torrent(id).unwrap().unwrap().name,
        "Verified.Name.mkv"
    );
    assert_eq!(store.raw_info(id).unwrap(), p.raw);
}

fn enriched(version: i64, junk: u8) -> lodestar_store::Enriched {
    lodestar_store::Enriched {
        version,
        content_type: 1,
        junk_score: junk,
        comp: vec![1, 1, 1, 5],
        data: b"title\tShow".to_vec(),
    }
}

#[test]
fn enrichment_is_stored_with_a_prepared_torrent_and_backfilled() {
    let mut store = mem();
    // One torrent prepared with enrichment, one inserted without (an
    // import, or stored before enrichment existed).
    let raw = season("Show.S01", 2);
    let info = Info::parse(&raw).unwrap();
    let mut p = store.preparer().prepare(&info, Some(&raw)).unwrap();
    p.enrichment = Some(enriched(7, 0));
    let Inserted::New(a) = commit(&mut store, &p) else {
        panic!()
    };
    assert_eq!(store.enrichment(a).unwrap(), Some(enriched(7, 0)));
    let raw_b = season("Other", 1);
    let info_b = Info::parse(&raw_b).unwrap();
    let b = store.insert(&[new(&info_b, &raw_b)]).unwrap()[0].id();
    assert_eq!(store.enrichment(b).unwrap(), None);

    // The backfill scan finds the missing one, and the outdated one for a
    // newer version.
    assert_eq!(store.unenriched(0, 7, 10).unwrap(), vec![b]);
    assert_eq!(store.unenriched(0, 8, 10).unwrap(), vec![a, b]);
    assert_eq!(store.unenriched(a, 8, 10).unwrap(), vec![b]);

    let seq = store.reindex_after(0, 100).unwrap().len();
    assert_eq!(
        store
            .set_enrichments(&[(b, enriched(8, 40)), (999, enriched(8, 0))])
            .unwrap(),
        1,
        "missing ids are skipped"
    );
    assert_eq!(store.enrichment(b).unwrap(), Some(enriched(8, 40)));
    assert_eq!(store.unenriched(0, 8, 10).unwrap(), vec![a]);
    // Re-enriched torrents are queued for re-indexing.
    let log = store.reindex_after(0, 100).unwrap();
    assert_eq!(log.len(), seq + 1);
    assert_eq!(log.last().unwrap().1, b);
}

#[test]
fn deleted_rows_leave_no_trace_in_the_file() {
    // secure_delete: a purged value is zeroed, not left in a free page that
    // a copy of the data folder could recover.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::open(&path, StoreConfig::default()).unwrap();
    let conn = store.connection();
    let secret = "purged-quarantine-name-7f3a9c";
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('probe', ?1)",
        [secret],
    )
    .unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    assert!(contains(&std::fs::read(&path).unwrap(), secret.as_bytes()));

    conn.execute("DELETE FROM settings WHERE key = 'probe'", [])
        .unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let file = std::fs::read(&path).unwrap();
    assert!(
        !contains(&file, secret.as_bytes()),
        "the deleted value survived"
    );
    let wal = std::fs::read(dir.path().join("t.db-wal")).unwrap_or_default();
    assert!(!contains(&wal, secret.as_bytes()), "the WAL kept the value");
}

#[test]
fn deleted_torrents_leave_no_trace_on_disk() {
    // The WAL is truncated after the delete, so the frames written when
    // the torrent went in go too, and secure_delete zeroes the freed pages
    // in the main file. (Names are capped at 4 KiB, under the 16 KiB page,
    // so the overflow-page case is covered by the quarantine test in
    // filter.rs.)
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    let marker = "deleted-torrent-marker-91d2";
    let name: String = (0..4_000u32)
        .map(|i| char::from(b'a' + ((i.wrapping_mul(2_654_435_761) >> 24) % 26) as u8))
        .chain(marker.chars())
        .collect();
    let raw = single(name.as_bytes(), vec![]);
    let info = Info::parse(&raw).unwrap();
    store.insert(&[new(&info, &raw)]).unwrap();
    let on_disk = || {
        let mut all = std::fs::read(&path).unwrap();
        all.extend(std::fs::read(dir.path().join("t.db-wal")).unwrap_or_default());
        all
    };
    assert!(
        contains(&on_disk(), marker.as_bytes()),
        "the name was written"
    );
    let gone = store.delete_torrents(&[info.primary_hash().0]).unwrap();
    assert_eq!(gone.len(), 1);
    assert!(
        !contains(&on_disk(), marker.as_bytes()),
        "the deleted name survived"
    );
}

#[test]
fn a_relabelled_torrent_held_back_leaves_no_trace_on_disk() {
    // An Is-adult relabel (§20.9) that quarantines a stored torrent
    // deletes it in `set_enrichments_at`: its name goes from the file and
    // the WAL too.
    use lodestar_store::{Filtered, Held, Refiled};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    let marker = "relabelled-torrent-marker-3e8a";
    let raw = single(format!("Some.Name.{marker}").as_bytes(), vec![]);
    let info = Info::parse(&raw).unwrap();
    let [Inserted::New(id)] = store.insert(&[new(&info, &raw)]).unwrap()[..] else {
        panic!("expected one new row");
    };
    let on_disk = || {
        let mut all = std::fs::read(&path).unwrap();
        all.extend(std::fs::read(dir.path().join("t.db-wal")).unwrap_or_default());
        all
    };
    assert!(
        contains(&on_disk(), marker.as_bytes()),
        "the name was written"
    );
    let hashes = [info.primary_hash().0];
    let refiled = Refiled {
        id,
        filtered: Filtered {
            hashes: &hashes,
            rule: "CS-5a+adult",
            action: 4,
            held: Some(Held::Quarantine),
            sealed: Some(b"sealed"),
            evidence: &[],
            at: 10,
            expires_at: 20,
            adult_hold: true,
        },
        flags: 0,
    };
    let g = store.class_gen().unwrap();
    store.set_enrichments_at(g, &[], &[refiled]).unwrap();
    assert!(store.torrent(id).unwrap().is_none(), "the torrent is gone");
    assert!(
        !contains(&on_disk(), marker.as_bytes()),
        "the relabelled torrent's name survived"
    );
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// X-source-adult's crash window (SRC-13b): a write marks, in its own
/// transaction, each row it stores or touches that an always-adult source
/// has found and that isn't stored adult, so the backfill classifies it if
/// the pipeline's second transaction never commits.
#[test]
fn a_write_marks_rows_an_always_adult_source_found() {
    const ADULT_CODE: u8 = 9;
    let mut store = mem();
    let adult = SourceId::new(3).unwrap();
    let mark = lodestar_store::AdultMark {
        sources: 1 << adult.get(),
        content_type: ADULT_CODE,
    };
    let stored = |store: &mut Store, name: &str, content_type: u8| {
        let raw = season(name, 1);
        let info = Info::parse(&raw).unwrap();
        let mut p = store.preparer().prepare(&info, Some(&raw)).unwrap();
        p.enrichment = Some(lodestar_store::Enriched {
            content_type,
            ..enriched(7, 0)
        });
        let id = commit(store, &p).stored().unwrap();
        (id, info.primary_hash())
    };
    let (plain, plain_hash) = stored(&mut store, "Plain", 1);
    let (already, already_hash) = stored(&mut store, "Already", ADULT_CODE);
    let (untouched, _) = stored(&mut store, "Untouched", 1);
    let touch = |hash, source: SourceId| lodestar_store::Touch {
        hash,
        sources: 1 << source.get(),
        at: 0,
        public: true,
    };
    // No mask set: an always-adult sighting marks nothing.
    store
        .write(&WriteBatch {
            touches: &[touch(plain_hash, adult)],
            ..WriteBatch::default()
        })
        .unwrap();
    assert!(store.unenriched(0, 7, 10).unwrap().is_empty());

    store.set_adult_mark(mark);
    let dht_only = stored(&mut store, "Dht.Only", 1).0;
    store
        .write(&WriteBatch {
            touches: &[touch(plain_hash, adult), touch(already_hash, adult)],
            ..WriteBatch::default()
        })
        .unwrap();
    // The sighting's row is marked by the write itself; one stored adult,
    // one only the DHT found and one not in the batch aren't.
    let marked = store.unenriched(0, 7, 10).unwrap();
    assert_eq!(marked, vec![plain]);
    for id in [already, untouched, dht_only] {
        assert!(!marked.contains(&id));
    }

    // A prepared insert by the always-adult source is marked too, unless
    // it's stored adult.
    let by_adult = {
        let raw = season("By.Adult", 1);
        let info = Info::parse(&raw).unwrap();
        let mut p = store.preparer().prepare(&info, Some(&raw)).unwrap();
        p.enrichment = Some(enriched(7, 0));
        let w = store
            .write(&WriteBatch {
                prepared: &[PreparedTorrent {
                    source: adult,
                    ..prepared(&p)
                }],
                ..WriteBatch::default()
            })
            .unwrap();
        w.prepared[0].stored().unwrap()
    };
    assert_eq!(store.unenriched(0, 7, 10).unwrap(), vec![plain, by_adult]);

    // Your own Not adult correction wins (X-source-adult), so its row is
    // never marked: nothing would clear the mark.
    let (corrected, corrected_hash) = stored(&mut store, "Corrected", 1);
    store
        .set_correction(
            corrected,
            lodestar_store::ClassCorrection {
                adult: Some(false),
                not_junk: false,
            },
        )
        .unwrap();
    store
        .write(&WriteBatch {
            touches: &[touch(corrected_hash, adult)],
            ..WriteBatch::default()
        })
        .unwrap();
    assert!(!store.unenriched(0, 7, 10).unwrap().contains(&corrected));
}

/// SEARCH-03: a value in one row that this build can't decode is a row
/// fault, which a reader walking many rows passes by; a busy store or an
/// I/O failure isn't.
#[test]
fn a_value_that_does_not_decode_is_a_row_fault() {
    use lodestar_store::Error;
    use lodestar_store::rusqlite::{self, ffi};
    let mut store = mem();
    let raw = season("Fault.Show", 2);
    let info = Info::parse(&raw).unwrap();
    let [Inserted::New(id)] = store.insert(&[new(&info, &raw)]).unwrap()[..] else {
        panic!("expected one new row");
    };
    let c = store.connection();
    c.execute(
        "UPDATE torrent_files SET codec = 99 WHERE torrent_id = ?1",
        [id],
    )
    .unwrap();
    c.execute(
        "UPDATE torrents SET name_raw = NULL, name_enc = 3 WHERE id = ?1",
        [id],
    )
    .unwrap();
    let files = store.files(id).unwrap_err();
    assert!(files.is_row_fault(), "{files}");
    let row = store.torrent(id).unwrap_err();
    assert!(row.is_row_fault(), "{row}");

    let sqlite = |code| Error::Sqlite(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None));
    assert!(!sqlite(ffi::SQLITE_BUSY).is_row_fault());
    assert!(!sqlite(ffi::SQLITE_IOERR).is_row_fault());
    assert!(!sqlite(ffi::SQLITE_CORRUPT).is_row_fault());
    let conversion = Error::Sqlite(rusqlite::Error::IntegralValueOutOfRange(0, -1));
    assert!(conversion.is_row_fault());
    // The store maps any I/O error to `Compression`: not a row fault.
    let io = Error::Compression(std::io::Error::from(std::io::ErrorKind::Other));
    assert!(!io.is_row_fault());
}

/// The saved queue's rows come and go in the transaction that writes the
/// counts of their finds and ends: both land, or neither. A purged source's
/// rows aren't added.
#[test]
fn queue_rows_come_and_go_with_their_counts() {
    use lodestar_metainfo::InfoHash;
    use lodestar_store::{CohortCount, QueueDelta, QueueHolder, QueuedKey, SourceState};
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let feed = store.register_source("feed", "1", 0).unwrap();
    let gone = (store.register_source_as("gone", "1", SourceState::Purged, 0)).unwrap();
    let key = |b: u8, source| QueuedKey {
        info_hash: InfoHash([b; 20]),
        source,
        cohort: 470_000,
        strategy: 2,
        priority: 0,
        attempts: 0,
        private_source: b == 2,
        held: None,
    };
    let count = |stage, count| CohortCount {
        cohort: 470_000,
        source: feed,
        stage,
        reason: 0,
        count,
    };
    let rows = |store: &Store| {
        let mut rows = store.load_fetch_queue().unwrap();
        rows.sort_by_key(|r| r.info_hash.0);
        rows
    };
    store
        .write(&WriteBatch {
            cohorts: &[count(1, 3)],
            queue: QueueDelta {
                added: &[key(1, feed), key(2, feed), key(3, feed), key(4, gone)],
                ended: &[],
            },
            ..WriteBatch::default()
        })
        .unwrap();
    assert_eq!(rows(&store), [key(1, feed), key(2, feed), key(3, feed)]);
    // A refresh changes the rows there are, clears every other holder, and
    // adds none.
    let held = |k: QueuedKey, worker| QueuedKey {
        priority: 9,
        attempts: 4,
        held: Some(QueueHolder {
            worker,
            token: u64::MAX,
        }),
        ..k
    };
    let first = [
        held(key(1, feed), 7),
        held(key(2, feed), 8),
        held(key(9, feed), 9),
    ];
    store.refresh_fetch_queue(&first).unwrap();
    assert_eq!(rows(&store), [first[0], first[1], key(3, feed)]);
    // Of two entries for one key, the first counts.
    (store.refresh_fetch_queue(&[held(key(3, feed), 5), key(3, feed)])).unwrap();
    let freed = |k: QueuedKey| QueuedKey { held: None, ..k };
    assert_eq!(
        rows(&store),
        [freed(first[0]), freed(first[1]), held(key(3, feed), 5)]
    );
    // A write that fails leaves the counts and the rows as they were.
    let refused = store.write(&WriteBatch {
        cohorts: &[count(4, 1)],
        queue: QueueDelta {
            added: &[key(5, feed)],
            ended: &[(InfoHash([1; 20]), feed)],
        },
        prepared_by: &[1],
        ..WriteBatch::default()
    });
    assert!(refused.is_err());
    assert_eq!(rows(&store).len(), 3);
    assert_eq!(store.cohorts(0, i64::MAX).unwrap(), [count(1, 3)]);
    // Ended and found again in one batch: the new find's row.
    let again = QueuedKey {
        cohort: 470_001,
        ..key(3, feed)
    };
    store
        .write(&WriteBatch {
            cohorts: &[count(4, 1)],
            queue: QueueDelta {
                added: &[again],
                ended: &[(InfoHash([1; 20]), feed), (InfoHash([3; 20]), feed)],
            },
            ..WriteBatch::default()
        })
        .unwrap();
    assert_eq!(rows(&store), [freed(first[1]), again]);
    assert_eq!(
        store.cohorts(0, i64::MAX).unwrap(),
        [count(1, 3), count(4, 1)]
    );
    // The start's: rows out, their ends counted, and the settings, at once.
    store
        .start_fetch_queue(
            &[InfoHash([2; 20])],
            &[count(4, 1)],
            &[],
            &[("a", 5), ("b", 5)],
        )
        .unwrap();
    assert_eq!(rows(&store), [again]);
    assert_eq!(
        store.cohorts(0, i64::MAX).unwrap(),
        [count(1, 3), count(4, 2)]
    );
    let set = ["a", "b"].map(|k| store.setting_i64(k).unwrap());
    assert_eq!(set, [Some(5), Some(5)]);
}
