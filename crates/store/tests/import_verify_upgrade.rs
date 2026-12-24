//! IMP-01: a verified info dict upgrades an imported row whose metadata
//! isn't verified, whether its file list is partial or complete, through
//! the store's one commit path (`commit_one`, which upload, the watch
//! folder, a torrent-cache file and a network fetch all reach through
//! `Store::write`'s prepared rows). A row already verified is left alone.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_store::import::{
    BatchCommitted, Completeness, Decision, ImportBatch, ImportRecord, ImportTorrent, NewImportJob,
    Phase, Privacy, RecordOutcome, Verification, repair,
};
use lodestar_store::{
    NewTorrent, Prepared, PreparedTorrent, SourceId, Store, StoreConfig, WriteBatch, flags,
};

const DHT: SourceId = SourceId::new(0).unwrap();
const T: i64 = 1_700_000_000;

fn info_bytes(name: &str, files: &[(&str, i64)], private: bool) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let mut e: Vec<(Vec<u8>, OwnedValue)> = vec![
        (b"name".to_vec(), b(name.as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(16_384)),
        (b"pieces".to_vec(), b(&[0; 20])),
    ];
    if files.is_empty() {
        e.push((b"length".to_vec(), OwnedValue::Int(5)));
    } else {
        let list = files
            .iter()
            .map(|(path, len)| {
                OwnedValue::Dict(
                    [
                        (b"length".to_vec(), OwnedValue::Int(*len)),
                        (b"path".to_vec(), OwnedValue::List(vec![b(path.as_bytes())])),
                    ]
                    .into_iter()
                    .collect(),
                )
            })
            .collect();
        e.push((b"files".to_vec(), OwnedValue::List(list)));
    }
    if private {
        e.push((b"private".to_vec(), OwnedValue::Int(1)));
    }
    to_vec(&OwnedValue::Dict(e.into_iter().collect()))
}

/// The verified dict: two files, under `Real.Name`.
fn real(private: bool) -> (Vec<u8>, Info) {
    let raw = info_bytes("Real.Name", &[("a.mkv", 3), ("b.srt", 2)], private);
    let info = Info::parse(&raw).unwrap();
    (raw, info)
}

/// What an import says about the same hash: its own name and one file
/// that adds up to the same total, so the row is complete, not partial.
fn imported_text(verified: &Info) -> Info {
    let mut i = Info::parse(&info_bytes("Imported.Text", &[], false)).unwrap();
    i.v1 = verified.v1;
    i
}

fn mem() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

/// Imports `p` through a job, with `verification` and `privacy`, and
/// returns its id. `marks` is the import's own judgment.
fn import(
    store: &mut Store,
    p: &Prepared,
    completeness: Completeness,
    verification: Verification,
    privacy: Privacy,
    marks: i64,
) -> i64 {
    let src = store.register_source("bitmagnet", "1", T).unwrap();
    let job = store
        .create_import_job(&NewImportJob {
            adapter: "bitmagnet",
            adapter_ver: 1,
            dataset: b"ds-1",
            schema_sig: b"sig-1",
            options: b"",
            credential: None,
            at: T,
        })
        .unwrap();
    let job = store
        .set_import_phase(job.id, job.revision, Phase::Ready, T)
        .unwrap();
    let job = store
        .set_import_phase(job.id, job.revision, Phase::Reading, T)
        .unwrap();
    let records = [ImportRecord::Torrent(ImportTorrent {
        torrent: p,
        completeness,
        verification,
        privacy,
        repair: if completeness == Completeness::Partial {
            repair::MISSING_FILES
        } else {
            0
        },
        source_at: Some(T - 100),
        files_dropped: 0,
        decision: Decision {
            hits: &[],
            marks,
            matched: None,
            core_beneath: false,
        },
    })];
    let out = store
        .commit_import_batch(&ImportBatch {
            job: job.id,
            seq: 1,
            position: b"pos",
            source: src,
            source_bytes: 1,
            at: T,
            class_gen: None,
            lists_epoch: None,
            records: &records,
        })
        .unwrap();
    let BatchCommitted::Committed { outcomes, .. } = out else {
        panic!("not committed: {out:?}");
    };
    let RecordOutcome::New(id) = outcomes[0] else {
        panic!("{outcomes:?}");
    };
    id
}

/// Delivers the verified dict as every verified path does: a prepared
/// row with `verified: true`, which finds the imported row stored.
fn deliver(store: &mut Store, raw: &[u8], extra_flags: i64) {
    let info = Info::parse(raw).unwrap();
    let p = store.preparer().prepare(&info, Some(raw)).unwrap();
    let w = store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &p,
                discovered_at: T + 10,
                metadata_at: T + 10,
                extra_flags,
                source: DHT,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    assert!(
        matches!(w.prepared[0], lodestar_store::Inserted::Existing(_)),
        "{:?}",
        w.prepared[0]
    );
}

fn quality(store: &Store, id: i64) -> (Completeness, Verification, Privacy, i64) {
    let q = store.import_quality(id).unwrap().unwrap();
    (q.completeness, q.verification, q.privacy, q.repair)
}

fn reindexed(store: &Store, id: i64) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT count(*) FROM reindex_log WHERE torrent_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

fn file_count(store: &mut Store, id: i64) -> usize {
    store.files(id).unwrap().unwrap().files.len()
}

/// The verified name, files, piece data and quality replace the import's.
fn assert_upgraded(store: &mut Store, id: i64, privacy: Privacy) {
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Real.Name");
    assert_eq!(file_count(store, id), 2);
    assert_ne!(row.info_size, 0, "the verified dict's size");
    assert_ne!(row.flags & flags::IMPORTED, 0, "provenance stays");
    assert_eq!(row.flags & flags::FILES_PARTIAL, 0);
    assert_eq!(
        quality(store, id),
        (
            Completeness::ReportedComplete,
            Verification::Verified,
            privacy,
            0
        )
    );
}

#[test]
fn a_verified_dict_upgrades_a_complete_unverified_import() {
    for verification in [
        Verification::Unknown,
        Verification::Unverified,
        Verification::Conflicting,
    ] {
        let mut store = mem();
        let (raw, verified) = real(false);
        let text = imported_text(&verified);
        let p = store.preparer().prepare(&text, None).unwrap();
        let id = import(
            &mut store,
            &p,
            Completeness::ReportedComplete,
            verification,
            Privacy::Public,
            0,
        );
        let row = store.torrent(id).unwrap().unwrap();
        assert_eq!(row.flags & flags::FILES_PARTIAL, 0, "complete, not partial");
        assert_eq!(row.name, "Imported.Text");
        let before = reindexed(&store, id);
        deliver(&mut store, &raw, 0);
        assert_upgraded(&mut store, id, Privacy::Public);
        assert!(
            reindexed(&store, id) > before,
            "{verification:?}: the upgraded row is read again by the index"
        );
    }
}

#[test]
fn an_upgrade_judges_the_verified_dict_not_the_imported_text() {
    let mut store = mem();
    let (raw, verified) = real(false);
    let p = store
        .preparer()
        .prepare(&imported_text(&verified), None)
        .unwrap();
    // The import's text earned marks; the verified dict's commit carries
    // none of its own.
    let id = import(
        &mut store,
        &p,
        Completeness::ReportedComplete,
        Verification::Unverified,
        Privacy::Public,
        flags::HIDDEN | flags::DEMOTED,
    );
    let marks = flags::HIDDEN | flags::DEMOTED;
    assert_eq!(store.torrent(id).unwrap().unwrap().flags & marks, marks);
    deliver(&mut store, &raw, 0);
    assert_eq!(
        store.torrent(id).unwrap().unwrap().flags & marks,
        0,
        "the imported text's judgment doesn't carry over"
    );
    // A verdict on the verified dict is what the row keeps.
    let mut store = mem();
    let id = import(
        &mut store,
        &p,
        Completeness::ReportedComplete,
        Verification::Unverified,
        Privacy::Public,
        0,
    );
    deliver(&mut store, &raw, flags::FLAGGED);
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.flags & flags::FLAGGED, flags::FLAGGED);
    assert_eq!(row.name, "Real.Name");
}

#[test]
fn a_private_import_stays_private_through_the_upgrade() {
    let mut store = mem();
    let (raw, verified) = real(false);
    let p = store
        .preparer()
        .prepare(&imported_text(&verified), None)
        .unwrap();
    let id = import(
        &mut store,
        &p,
        Completeness::ReportedComplete,
        Verification::Unverified,
        Privacy::Private,
        0,
    );
    // The verified dict says public; the restriction is sticky (IMP-1).
    deliver(&mut store, &raw, 0);
    assert_upgraded(&mut store, id, Privacy::Private);
    assert_ne!(
        store.torrent(id).unwrap().unwrap().flags & flags::PRIVATE,
        0
    );
}

#[test]
fn a_verified_private_dict_makes_a_public_import_private() {
    let mut store = mem();
    let (raw, verified) = real(true);
    let p = store
        .preparer()
        .prepare(&imported_text(&verified), None)
        .unwrap();
    let id = import(
        &mut store,
        &p,
        Completeness::ReportedComplete,
        Verification::Unverified,
        Privacy::Public,
        0,
    );
    deliver(&mut store, &raw, 0);
    assert_upgraded(&mut store, id, Privacy::Private);
}

#[test]
fn a_partial_import_still_upgrades() {
    let mut store = mem();
    let (raw, verified) = real(false);
    let mut text = imported_text(&verified);
    text.files.clear();
    let p = store.preparer().prepare(&text, None).unwrap();
    let id = import(
        &mut store,
        &p,
        Completeness::Partial,
        Verification::Unverified,
        Privacy::Public,
        0,
    );
    assert_ne!(
        store.torrent(id).unwrap().unwrap().flags & flags::FILES_PARTIAL,
        0
    );
    deliver(&mut store, &raw, 0);
    assert_upgraded(&mut store, id, Privacy::Public);
}

#[test]
fn a_verified_import_is_left_alone() {
    let mut store = mem();
    let (raw, verified) = real(false);
    let p = store
        .preparer()
        .prepare(&imported_text(&verified), None)
        .unwrap();
    let id = import(
        &mut store,
        &p,
        Completeness::ReportedComplete,
        Verification::Unverified,
        Privacy::Public,
        0,
    );
    deliver(&mut store, &raw, 0);
    assert_upgraded(&mut store, id, Privacy::Public);
    let before = reindexed(&store, id);
    // A second verified dict under the same hash (the same torrent, a
    // later delivery) rewrites nothing.
    let mut other = Info::parse(&info_bytes("Other.Name", &[], false)).unwrap();
    other.v1 = verified.v1;
    let q = store.preparer().prepare(&other, None).unwrap();
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &q,
                discovered_at: T + 20,
                metadata_at: T + 20,
                extra_flags: 0,
                source: DHT,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    assert_eq!(store.torrent(id).unwrap().unwrap().name, "Real.Name");
    assert_eq!(reindexed(&store, id), before, "nothing to read again");
}

#[test]
fn a_network_row_is_never_rewritten() {
    let mut store = mem();
    let (raw, verified) = real(false);
    store
        .insert(&[NewTorrent {
            info: &verified,
            raw_info: Some(&raw),
            discovered_at: T,
            metadata_at: T,
            extra_flags: 0,
            source: DHT,
        }])
        .unwrap();
    let id = store.find(&verified.v1.unwrap()).unwrap().unwrap();
    let mut other = Info::parse(&info_bytes("Other.Name", &[], false)).unwrap();
    other.v1 = verified.v1;
    let q = store.preparer().prepare(&other, None).unwrap();
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &q,
                discovered_at: T + 20,
                metadata_at: T + 20,
                extra_flags: 0,
                source: DHT,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    assert_eq!(store.torrent(id).unwrap().unwrap().name, "Real.Name");
}

#[test]
fn an_unverified_delivery_never_upgrades() {
    let mut store = mem();
    let (raw, verified) = real(false);
    let p = store
        .preparer()
        .prepare(&imported_text(&verified), None)
        .unwrap();
    let id = import(
        &mut store,
        &p,
        Completeness::ReportedComplete,
        Verification::Unverified,
        Privacy::Public,
        0,
    );
    let info = Info::parse(&raw).unwrap();
    let r = store.preparer().prepare(&info, Some(&raw)).unwrap();
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &r,
                discovered_at: T + 10,
                metadata_at: T + 10,
                extra_flags: 0,
                source: DHT,
                verified: false,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    assert_eq!(store.torrent(id).unwrap().unwrap().name, "Imported.Text");
    assert_eq!(quality(&store, id).1, Verification::Unverified);
}

/// A verified promotion of an unverified item (§18.5) onto a stored
/// complete-but-unverified import upgrades it, as `commit_one` does.
#[test]
fn a_verified_promotion_upgrades_a_complete_unverified_import() {
    use lodestar_store::claims::{Claims, Confidence, Provenance};
    use lodestar_store::unverified::{Network, NewUnverified, Promoted};
    let claims = Claims {
        name: Some("Feed.Name".into()),
        size: Some(5),
        files: vec![],
        trackers: vec![],
        ids: vec![],
        description: None,
        publisher: None,
        provenance: Provenance {
            external_ref: None,
            published_at: None,
            confidence: Confidence::Medium,
        },
        adult: None,
        details: None,
    };
    let mut store = mem();
    let (raw, verified) = real(false);
    let key = verified.v1.unwrap();
    let feed = store.register_source("nyaa", "1", T).unwrap();
    store
        .put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &key.0,
            source: feed,
            private_source: false,
            claims: Some(&claims),
            at: T,
        }])
        .unwrap();
    let item = store
        .unverified(Network::Bt, &key.0)
        .unwrap()
        .expect("the item")
        .id;
    let p = store
        .preparer()
        .prepare(&imported_text(&verified), None)
        .unwrap();
    let id = import(
        &mut store,
        &p,
        Completeness::ReportedComplete,
        Verification::Unverified,
        Privacy::Public,
        0,
    );
    assert_ne!(id, item);
    let r = store.preparer().prepare(&verified, Some(&raw)).unwrap();
    let codes = lodestar_store::SearchableCodes {
        stage: 5,
        newly: 10,
        delay: 11,
    };
    let promoted = store
        .promote(
            item,
            &PreparedTorrent {
                torrent: &r,
                discovered_at: T + 10,
                metadata_at: T + 10,
                extra_flags: 0,
                source: DHT,
                verified: true,
            },
            codes,
            T + 10,
        )
        .unwrap();
    assert_eq!(promoted, Promoted::Merged(id));
    assert_upgraded(&mut store, id, Privacy::Public);
}

/// WK-9: a remote worker's record never rewrites a complete row it
/// matches, so it leaves a complete unverified import as it was. A dict
/// verified here still upgrades it afterwards.
#[test]
fn a_remote_record_never_rewrites_a_complete_import() {
    let mut store = mem();
    let (raw, verified) = real(false);
    let p = store
        .preparer()
        .prepare(&imported_text(&verified), None)
        .unwrap();
    let id = import(
        &mut store,
        &p,
        Completeness::ReportedComplete,
        Verification::Unverified,
        Privacy::Public,
        0,
    );
    let r = store.preparer().prepare(&verified, Some(&raw)).unwrap();
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: &r,
                discovered_at: T + 10,
                metadata_at: T + 10,
                extra_flags: flags::REMOTE_UNVERIFIED,
                source: DHT,
                verified: true,
            }],
            prepared_by: &[7],
            ..WriteBatch::default()
        })
        .unwrap();
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, "Imported.Text");
    assert_eq!(row.flags & flags::REMOTE_UNVERIFIED, 0);
    assert_eq!(quality(&store, id).1, Verification::Unverified);
    assert_eq!(store.torrent_worker(id).unwrap(), None, "not the worker's");
    deliver(&mut store, &raw, 0);
    assert_upgraded(&mut store, id, Privacy::Public);
}
