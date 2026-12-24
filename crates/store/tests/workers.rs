//! Worker provenance and purge-by-worker (WK-12, V17), through the public
//! API: the commit write, promotion, the purge's steps (a property test:
//! exactly that worker's rows go), the preview counts and the snapshot
//! purge.

use std::collections::{BTreeMap, BTreeSet};

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_store::claims::{Claims, Confidence, Provenance};
use lodestar_store::import::{
    Completeness, Decision, ImportBatch, ImportCandidate, ImportRecord, ImportTorrent,
    NewImportJob, Phase, Privacy, Verification,
};
use lodestar_store::unverified::{Network, NewUnverified, Promoted};
use lodestar_store::workers::{
    MAX_WORKER_PURGE_STEP, RemoteRow, Settled, StoredFacts, WorkerTorrents,
};
use lodestar_store::{
    Error, Filtered, Inserted, NewTorrent, Prepared, PreparedTorrent, Refiled, SourceId, Store,
    StoreConfig, Touch, WriteBatch, flags,
};
use proptest::prelude::*;

#[path = "support/remote.rs"]
mod remote;

const T: i64 = 1_700_000_000;
const CODES: lodestar_store::SearchableCodes = lodestar_store::SearchableCodes {
    stage: 5,
    newly: 10,
    delay: 11,
};

fn mem() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

fn info_bytes(name: &str, files: usize) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let mut e: Vec<(Vec<u8>, OwnedValue)> = vec![
        (b"name".to_vec(), b(name.as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(16_384)),
        (b"pieces".to_vec(), b(&[0; 20])),
    ];
    if files == 0 {
        e.push((b"length".to_vec(), OwnedValue::Int(5)));
    } else {
        let list = (0..files)
            .map(|f| {
                OwnedValue::Dict(
                    [
                        (b"length".to_vec(), OwnedValue::Int(1_000 + f as i64)),
                        (
                            b"path".to_vec(),
                            OwnedValue::List(vec![b(format!(
                                "{name}.part{f:03}.some.longer.file.name.mkv"
                            )
                            .as_bytes())]),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                )
            })
            .collect();
        e.push((b"files".to_vec(), OwnedValue::List(list)));
    }
    to_vec(&OwnedValue::Dict(e.into_iter().collect()))
}

fn prepared(store: &Store, name: &str) -> Prepared {
    store
        .preparer()
        .prepare(&Info::parse(&info_bytes(name, 0)).unwrap(), None)
        .unwrap()
}

/// What a commit of [`prepared`]'s torrent stores.
fn facts(store: &Store, name: &str) -> StoredFacts {
    StoredFacts::of(
        &prepared(store, name),
        &Info::parse(&info_bytes(name, 0)).unwrap(),
    )
}

fn pt(p: &Prepared, source: SourceId) -> PreparedTorrent<'_> {
    PreparedTorrent {
        torrent: p,
        discovered_at: T,
        metadata_at: T,
        extra_flags: 0,
        source,
        verified: true,
    }
}

fn dht(store: &mut Store) -> SourceId {
    store.register_source("dht", "1", T).unwrap()
}

/// Commits `ps` in one batch, prepared by `by` (empty: all local).
fn commit(store: &mut Store, ps: &[&Prepared], source: SourceId, by: &[u32]) -> Vec<Inserted> {
    let pts: Vec<_> = ps.iter().map(|p| pt(p, source)).collect();
    store
        .write(&WriteBatch {
            prepared: &pts,
            prepared_by: by,
            ..WriteBatch::default()
        })
        .unwrap()
        .prepared
}

fn count(store: &Store, sql: &str) -> i64 {
    store.connection().query_row(sql, [], |r| r.get(0)).unwrap()
}

fn ids(store: &Store, sql: &str) -> BTreeSet<i64> {
    let conn = store.connection();
    let mut stmt = conn.prepare(sql).unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn named(name: &str) -> Claims {
    Claims {
        name: Some(name.into()),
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
    }
}

/// A remote worker's new rows record it; the built-in worker's and a
/// batch with no `prepared_by` record nothing; a second delivery of a
/// stored torrent by another worker doesn't take it over.
#[test]
fn remote_commits_record_their_worker_and_local_ones_nothing() {
    let mut store = mem();
    let src = dht(&mut store);
    let (a, b, c, d) = (
        prepared(&store, "a"),
        prepared(&store, "b"),
        prepared(&store, "c"),
        prepared(&store, "d"),
    );
    let out = commit(&mut store, &[&a, &b, &c], src, &[0, 7, 9]);
    let id = |i: Inserted| i.stored().unwrap();
    assert_eq!(store.torrent_worker(id(out[0])).unwrap(), None);
    assert_eq!(store.torrent_worker(id(out[1])).unwrap(), Some(7));
    assert_eq!(store.torrent_worker(id(out[2])).unwrap(), Some(9));
    let local = commit(&mut store, &[&d], src, &[]);
    assert_eq!(store.torrent_worker(id(local[0])).unwrap(), None);
    // Already stored and complete: its metadata stays worker 7's.
    let again = commit(&mut store, &[&b], src, &[9]);
    assert_eq!(again[0], Inserted::Existing(id(out[1])));
    assert_eq!(store.torrent_worker(id(out[1])).unwrap(), Some(7));
    assert_eq!(count(&store, "SELECT count(*) FROM torrent_worker"), 2);
    assert_eq!(
        store.worker_torrents(7).unwrap(),
        WorkerTorrents {
            torrents: 1,
            with_claims: 0,
            upgraded: 0
        }
    );
    assert_eq!(store.worker_torrents(0).unwrap(), WorkerTorrents::default());
}

/// A single-machine install (every batch local) writes no row at all.
#[test]
fn a_single_machine_install_writes_nothing() {
    let mut store = mem();
    let src = dht(&mut store);
    for n in 0..20 {
        let p = prepared(&store, &format!("t{n}"));
        commit(&mut store, &[&p], src, if n % 2 == 0 { &[] } else { &[0] });
    }
    assert_eq!(count(&store, "SELECT count(*) FROM torrents"), 20);
    assert_eq!(count(&store, "SELECT count(*) FROM torrent_worker"), 0);
}

/// `prepared_by` that doesn't match `prepared` is refused, writing nothing.
#[test]
fn a_mismatched_prepared_by_is_refused() {
    let mut store = mem();
    let src = dht(&mut store);
    let (a, b) = (prepared(&store, "a"), prepared(&store, "b"));
    let pts = [pt(&a, src), pt(&b, src)];
    let err = store
        .write(&WriteBatch {
            prepared: &pts,
            prepared_by: &[7],
            ..WriteBatch::default()
        })
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    assert_eq!(count(&store, "SELECT count(*) FROM torrents"), 0);
}

/// A remote record that upgrades a partial import writes its metadata, so
/// the row records that worker.
#[test]
fn a_remote_upgrade_of_a_partial_import_takes_its_worker() {
    let mut store = mem();
    let src = dht(&mut store);
    let raw = info_bytes("pack", 3);
    let real = Info::parse(&raw).unwrap();
    let mut partial = real.clone();
    partial.files.clear();
    let id = store
        .insert(&[NewTorrent {
            info: &partial,
            raw_info: None,
            discovered_at: T,
            metadata_at: T,
            extra_flags: flags::IMPORTED | flags::FILES_PARTIAL,
            source: src,
        }])
        .unwrap()[0]
        .id();
    assert_eq!(store.torrent_worker(id).unwrap(), None);
    let p = store.preparer().prepare(&real, None).unwrap();
    let out = commit(&mut store, &[&p], src, &[5]);
    assert_eq!(out[0], Inserted::Existing(id));
    assert_eq!(
        store.torrent(id).unwrap().unwrap().flags & flags::FILES_PARTIAL,
        0
    );
    assert_eq!(store.torrent_worker(id).unwrap(), Some(5));
    // The preview names it as an import the purge deletes (WK-13).
    assert_eq!(
        store.worker_torrents(5).unwrap(),
        WorkerTorrents {
            torrents: 1,
            with_claims: 0,
            upgraded: 1
        }
    );
}

/// A remote worker's promotion records it, in the promotion's own
/// transaction; a local one records nothing. The preview counts the
/// torrents that carry a source's claims.
#[test]
fn a_remote_promotion_records_its_worker() {
    let mut store = mem();
    let src = dht(&mut store);
    let feed = store.register_source("nyaa", "1", T).unwrap();
    let (a, b) = (prepared(&store, "a"), prepared(&store, "b"));
    let claims = named("A");
    for p in [&a, &b] {
        store
            .put_unverified(&[NewUnverified {
                network: Network::Bt,
                key: &p.info_hash.0,
                source: feed,
                private_source: false,
                claims: Some(&claims),
                at: T,
            }])
            .unwrap();
    }
    let item = |s: &Store, p: &Prepared| {
        s.unverified(Network::Bt, &p.info_hash.0)
            .unwrap()
            .unwrap()
            .id
    };
    let (ia, ib) = (item(&store, &a), item(&store, &b));
    assert_eq!(
        store
            .promote_from(ia, &pt(&a, src), CODES, T, 7, None, None)
            .unwrap(),
        Promoted::Kept(ia)
    );
    assert_eq!(
        store.promote(ib, &pt(&b, src), CODES, T).unwrap(),
        Promoted::Kept(ib)
    );
    assert_eq!(store.torrent_worker(ia).unwrap(), Some(7));
    assert_eq!(store.torrent_worker(ib).unwrap(), None);
    let c = prepared(&store, "c");
    commit(&mut store, &[&c], src, &[7]);
    assert_eq!(
        store.worker_torrents(7).unwrap(),
        WorkerTorrents {
            torrents: 2,
            with_claims: 1,
            upgraded: 0
        }
    );
    // The purge takes the promoted torrent's claims with it.
    while !store.purge_worker_step(7, 10).unwrap().done {}
    assert!(store.torrent(ia).unwrap().is_none());
    assert_eq!(
        count(
            &store,
            &format!("SELECT count(*) FROM torrent_claims WHERE torrent_id = {ia}")
        ),
        0
    );
    assert!(store.torrent(ib).unwrap().is_some());
    assert_eq!(store.worker_torrents(7).unwrap(), WorkerTorrents::default());
}

/// The cap holds whatever limit is asked for.
#[test]
fn a_step_never_passes_the_cap() {
    let mut store = mem();
    let src = dht(&mut store);
    let n = MAX_WORKER_PURGE_STEP + 3;
    let ps: Vec<_> = (0..n).map(|i| prepared(&store, &format!("t{i}"))).collect();
    let refs: Vec<_> = ps.iter().collect();
    commit(&mut store, &refs, src, &vec![3; n]);
    let first = store.purge_worker_step(3, usize::MAX).unwrap();
    assert_eq!(first.deleted.len(), MAX_WORKER_PURGE_STEP);
    assert!(!first.done);
    let second = store.purge_worker_step(3, usize::MAX).unwrap();
    assert_eq!((second.deleted.len(), second.done), (3, true));
}

/// The rail under both purges (runner, #1190 review): a cluster-aware
/// write (one that names its workers) or a `promote_from` of a remote
/// worker's record without its worker is refused before anything is
/// written. The other paths are in `the_rail_covers_every_write_path`.
#[test]
fn a_remote_row_without_its_worker_is_refused() {
    let mut store = mem();
    let src = dht(&mut store);
    let (a, b) = (prepared(&store, "a"), prepared(&store, "b"));
    let remote = |p| PreparedTorrent {
        extra_flags: flags::REMOTE_UNVERIFIED,
        ..pt(p, src)
    };
    // A 0 entry for the remote record, beside an attributed local one.
    let err = store
        .write(&WriteBatch {
            prepared: &[remote(&a), pt(&b, src)],
            prepared_by: &[0, 7],
            ..WriteBatch::default()
        })
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    // The bit from the dict counts the same as the commit's.
    let mut flagged = prepared(&store, "c");
    flagged.flags |= flags::REMOTE_UNVERIFIED;
    let err = store
        .write(&WriteBatch {
            prepared: &[pt(&flagged, src)],
            prepared_by: &[0],
            ..WriteBatch::default()
        })
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    assert_eq!(
        count(&store, "SELECT count(*) FROM torrents"),
        0,
        "nothing written"
    );
    // Promotion with worker 0: refused, the item left as it was.
    let claims = named("A");
    store
        .put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &a.info_hash.0,
            source: src,
            private_source: false,
            claims: Some(&claims),
            at: T,
        }])
        .unwrap();
    let item = store
        .unverified(Network::Bt, &a.info_hash.0)
        .unwrap()
        .unwrap()
        .id;
    let err = store
        .promote_from(item, &remote(&a), CODES, T, 0, None, None)
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    assert!(
        store
            .unverified(Network::Bt, &a.info_hash.0)
            .unwrap()
            .is_some()
    );
    assert_eq!(count(&store, "SELECT count(*) FROM torrents"), 0);
    // With its worker, both go through and are attributed.
    assert_eq!(
        store
            .promote_from(item, &remote(&a), CODES, T, 7, None, None)
            .unwrap(),
        Promoted::Kept(item)
    );
    assert_eq!(store.torrent_worker(item).unwrap(), Some(7));
    let out = commit_remote(&mut store, &b, src, 7);
    assert_eq!(store.torrent_worker(out).unwrap(), Some(7));
    assert_eq!(store.unattributed_remote_torrents().unwrap().torrents, 0);
}

/// X-wk12-rail-full: every other path that could write a remote row
/// without its worker is refused too, before anything is written (the
/// whole batch, the import and local rows beside it included):
/// - a batch that names no workers;
/// - an import row (`WriteBatch::torrents`, `Store::insert`,
///   `Store::commit_import_batch`);
/// - `Store::promote`;
/// - a refile's flags (`Store::set_enrichments_at`).
///
/// Ordinary imports, local rows and attributed remote rows still go
/// through.
#[test]
fn the_rail_covers_every_write_path() {
    let mut store = mem();
    let src = dht(&mut store);
    let (a, b) = (prepared(&store, "a"), prepared(&store, "b"));
    let remote = |p| PreparedTorrent {
        extra_flags: flags::REMOTE_UNVERIFIED,
        ..pt(p, src)
    };
    let mut flagged = prepared(&store, "c");
    flagged.flags |= flags::REMOTE_UNVERIFIED;
    let raw = info_bytes("imported", 2);
    let info = Info::parse(&raw).unwrap();
    let import = |extra_flags| NewTorrent {
        info: &info,
        raw_info: None,
        discovered_at: T,
        metadata_at: T,
        extra_flags,
        source: src,
    };
    let refused = |store: &mut Store, batch: &WriteBatch<'_>| {
        let err = store.write(batch).unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{err:?}");
        assert_eq!(
            count(store, "SELECT count(*) FROM torrents"),
            0,
            "nothing written"
        );
    };
    // A batch that names no workers: the commit's bit or the dict's.
    for p in [remote(&a), pt(&flagged, src)] {
        refused(
            &mut store,
            &WriteBatch {
                torrents: &[import(flags::IMPORTED)],
                prepared: &[pt(&b, src), p],
                ..WriteBatch::default()
            },
        );
    }
    // An import row carrying the bit, with or without workers named for
    // the prepared rows beside it, and through `Store::insert`.
    let remote_import = flags::IMPORTED | flags::REMOTE_UNVERIFIED;
    refused(
        &mut store,
        &WriteBatch {
            torrents: &[import(remote_import)],
            ..WriteBatch::default()
        },
    );
    refused(
        &mut store,
        &WriteBatch {
            torrents: &[import(remote_import)],
            prepared: &[remote(&b)],
            prepared_by: &[7],
            ..WriteBatch::default()
        },
    );
    let err = store.insert(&[import(remote_import)]).unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    assert_eq!(count(&store, "SELECT count(*) FROM torrents"), 0);
    // `Store::promote` of a remote record (either bit): refused, the item
    // left as it was.
    let claims = named("A");
    store
        .put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &a.info_hash.0,
            source: src,
            private_source: false,
            claims: Some(&claims),
            at: T,
        }])
        .unwrap();
    let item = store
        .unverified(Network::Bt, &a.info_hash.0)
        .unwrap()
        .unwrap()
        .id;
    let mut flagged_a = a.clone();
    flagged_a.flags |= flags::REMOTE_UNVERIFIED;
    for t in [remote(&a), pt(&flagged_a, src)] {
        let err = store.promote(item, &t, CODES, T).unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{err:?}");
        assert_eq!(
            store
                .unverified(Network::Bt, &a.info_hash.0)
                .unwrap()
                .map(|i| i.id),
            Some(item)
        );
    }
    assert_eq!(count(&store, "SELECT count(*) FROM torrents"), 0);
    assert_eq!(count(&store, "SELECT count(*) FROM torrent_worker"), 0);
    // An owner import batch (IMP-1) whose row carries the dict's bit:
    // refused before its transaction, so the job's cursor and seq and
    // every table read the same as before.
    let job = import_job(&mut store);
    let e = prepared(&store, "e");
    let records = [
        import_record(&flagged),
        import_record(&e),
        ImportRecord::Candidate(ImportCandidate {
            hash: lodestar_metainfo::InfoHash([9; 20]),
            hash_v2: None,
            name: Some(b"Candidate"),
            size: None,
            privacy: Privacy::Unknown,
            source_at: None,
            decision: PASS,
        }),
    ];
    let job_before = store.import_job(job).unwrap().unwrap();
    let tables_before = table_counts(&store);
    let err = store
        .commit_import_batch(&import_batch(job, src, &records))
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    let job_after = store.import_job(job).unwrap().unwrap();
    assert_eq!(
        (job_after.seq, &job_after.position),
        (job_before.seq, &job_before.position)
    );
    assert!(job_after == job_before, "the job is unchanged");
    assert_eq!(table_counts(&store), tables_before);
    // Without the bit, the same batch commits.
    store
        .commit_import_batch(&import_batch(job, src, &records[1..]))
        .unwrap();
    assert_eq!(store.import_job(job).unwrap().unwrap().seq, 1);
    let imported_e = store.find(&e.info_hash).unwrap().unwrap();
    assert_eq!(store.torrent_worker(imported_e).unwrap(), None);
    // What's legitimate still goes through: an ordinary import, a local
    // row with no workers named, a local promotion, and an attributed
    // remote row; only the remote one is attributed.
    let out = store
        .write(&WriteBatch {
            torrents: &[import(flags::IMPORTED)],
            prepared: &[pt(&b, src)],
            ..WriteBatch::default()
        })
        .unwrap();
    let (imported, local) = (out.torrents[0].id(), out.prepared[0].id());
    assert_eq!(
        store.promote(item, &pt(&a, src), CODES, T).unwrap(),
        Promoted::Kept(item)
    );
    let attributed = commit_remote(&mut store, &flagged, src, 7);
    for id in [imported, local, item] {
        assert_eq!(store.torrent_worker(id).unwrap(), None, "{id}");
    }
    assert_eq!(store.torrent_worker(attributed).unwrap(), Some(7));
    assert_eq!(store.unattributed_remote_torrents().unwrap().torrents, 0);
    // A refile (§20.9) sets filter marks only: a privacy bit there is
    // refused before its transaction, and the row and its filter hits
    // stay as they were. A mark still goes through.
    let generation = store.class_gen().unwrap();
    let hashes = [b.info_hash.0];
    let refile = |flags| Refiled {
        id: local,
        filtered: Filtered {
            hashes: &hashes,
            rule: "U-1",
            action: 3,
            held: None,
            sealed: None,
            evidence: &[],
            at: T,
            expires_at: 0,
            adult_hold: false,
        },
        flags,
    };
    let row_before = store.torrent(local).unwrap().unwrap().flags;
    let tables_before = table_counts(&store);
    for bit in [
        flags::REMOTE_UNVERIFIED,
        flags::PRIVATE,
        flags::HIDDEN | flags::REMOTE_UNVERIFIED,
    ] {
        let err = store
            .set_enrichments_at(generation, &[], &[refile(bit)])
            .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{bit:#x}: {err:?}");
    }
    assert_eq!(store.torrent(local).unwrap().unwrap().flags, row_before);
    assert_eq!(table_counts(&store), tables_before);
    assert_eq!(store.unattributed_remote_torrents().unwrap().torrents, 0);
    store
        .set_enrichments_at(generation, &[], &[refile(flags::HIDDEN)])
        .unwrap()
        .unwrap();
    assert_ne!(
        store.torrent(local).unwrap().unwrap().flags & flags::HIDDEN,
        0
    );
    // A refused batch's touches aren't applied either.
    let feed = store.register_source("nyaa", "1", T).unwrap();
    let before = store.torrent(local).unwrap().unwrap();
    let stored = count(&store, "SELECT count(*) FROM torrents");
    let touch = Touch {
        hash: b.info_hash,
        sources: 1 << feed.get(),
        at: T + 7200,
        public: true,
    };
    let err = store
        .write(&WriteBatch {
            prepared: &[remote(&prepared(&store, "d"))],
            touches: &[touch],
            ..WriteBatch::default()
        })
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    let after = store.torrent(local).unwrap().unwrap();
    assert_eq!(
        (after.sources, after.last_seen_at),
        (before.sources, before.last_seen_at)
    );
    assert_eq!(count(&store, "SELECT count(*) FROM torrents"), stored);
}

const PASS: Decision<'static> = Decision {
    hits: &[],
    marks: 0,
    matched: None,
    core_beneath: false,
};

/// An IMP-1 job in `reading`, for the import-batch path.
fn import_job(store: &mut Store) -> i64 {
    let job = store
        .create_import_job(&NewImportJob {
            adapter: "dht",
            adapter_ver: 1,
            dataset: b"ds",
            schema_sig: b"sig",
            options: b"{}",
            credential: None,
            at: T,
        })
        .unwrap();
    let job = store
        .set_import_phase(job.id, job.revision, Phase::Ready, T)
        .unwrap();
    store
        .set_import_phase(job.id, job.revision, Phase::Reading, T)
        .unwrap()
        .id
}

fn import_record(p: &Prepared) -> ImportRecord<'_> {
    ImportRecord::Torrent(ImportTorrent {
        torrent: p,
        completeness: Completeness::ReportedComplete,
        verification: Verification::Unverified,
        privacy: Privacy::Public,
        repair: 0,
        source_at: None,
        files_dropped: 0,
        decision: PASS,
    })
}

fn import_batch<'a>(
    job: i64,
    source: SourceId,
    records: &'a [ImportRecord<'a>],
) -> ImportBatch<'a> {
    ImportBatch {
        job,
        seq: 1,
        position: b"pos",
        source,
        source_bytes: 1,
        at: T,
        class_gen: None,
        lists_epoch: None,
        records,
    }
}

/// Every table's row count, by name.
fn table_counts(store: &Store) -> Vec<(String, i64)> {
    let names: Vec<String> = {
        let conn = store.connection();
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    names
        .into_iter()
        .map(|n| {
            let c = count(store, &format!("SELECT count(*) FROM \"{n}\""));
            (n, c)
        })
        .collect()
}

fn commit_remote(store: &mut Store, p: &Prepared, source: SourceId, worker: u32) -> i64 {
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                extra_flags: flags::REMOTE_UNVERIFIED,
                ..pt(p, source)
            }],
            prepared_by: &[worker],
            ..WriteBatch::default()
        })
        .unwrap()
        .prepared[0]
        .id()
}

/// WK-13b's S1: the bit is cleared on the one row the named worker's
/// record wrote, only while it's still set, with its reindex row in the
/// same transaction; every other case writes nothing.
#[test]
fn a_reverified_row_alone_loses_the_remote_bit() {
    let mut store = mem();
    let src = dht(&mut store);
    let a = prepared(&store, "worker-a");
    let b = prepared(&store, "worker-b");
    let local = prepared(&store, "local");
    let mut private = prepared(&store, "private");
    private.flags |= flags::PRIVATE;
    let id_a = commit_remote(&mut store, &a, src, 7);
    let id_p = commit_remote(&mut store, &private, src, 7);
    let id_b = commit_remote(&mut store, &b, src, 7);
    commit(&mut store, &[&local], src, &[]);
    let (ka, kb, kl) = (a.info_hash.0, b.info_hash.0, local.info_hash.0);
    let kp = private.info_hash.0;
    let reindexed = |s: &Store, id: i64| {
        count(
            s,
            &format!("SELECT count(*) FROM reindex_log WHERE torrent_id = {id}"),
        )
    };
    let flags_of =
        |s: &Store, id: i64| count(s, &format!("SELECT flags FROM torrents WHERE id = {id}"));
    let before = reindexed(&store, id_a);

    assert_eq!(
        store.remote_unverified(&ka, 7).unwrap(),
        RemoteRow::Pending(id_a)
    );
    assert_eq!(
        store.remote_unverified(&ka, 8).unwrap(),
        RemoteRow::OtherWorker
    );
    assert_eq!(
        store.remote_unverified(&ka, 0).unwrap(),
        RemoteRow::OtherWorker
    );
    assert_eq!(
        store.remote_unverified(&kl, 7).unwrap(),
        RemoteRow::Verified
    );
    assert_eq!(
        store.remote_unverified(&[9; 20], 7).unwrap(),
        RemoteRow::NotStored
    );
    assert_eq!(store.remote_unverified(&kp, 7).unwrap(), RemoteRow::Private);

    // Another worker, the built-in one, a local row, an unknown key or a
    // private row:
    // nothing written.
    let own = facts(&store, "worker-a");
    for (key, w, row) in [
        (ka, 8, RemoteRow::OtherWorker),
        (ka, 0, RemoteRow::OtherWorker),
        (kl, 7, RemoteRow::Verified),
        ([9; 20], 7, RemoteRow::NotStored),
        (kp, 7, RemoteRow::Private),
    ] {
        assert_eq!(
            store.settle_remote(&key, w, &own).unwrap(),
            Settled::Left(row)
        );
    }
    // Nor for a row that isn't what the dict says: it's handed back.
    let mut other = own.clone();
    other.size += 1;
    assert_eq!(
        store.settle_remote(&ka, 7, &other).unwrap(),
        Settled::Differs(Box::new(own.clone()))
    );
    assert_ne!(flags_of(&store, id_a) & flags::REMOTE_UNVERIFIED, 0);
    assert_ne!(flags_of(&store, id_p) & flags::REMOTE_UNVERIFIED, 0);
    assert_eq!(reindexed(&store, id_a), before);

    assert_eq!(
        store.settle_remote(&ka, 7, &own).unwrap(),
        Settled::Cleared(id_a)
    );
    assert_eq!(flags_of(&store, id_a) & flags::REMOTE_UNVERIFIED, 0);
    assert_eq!(reindexed(&store, id_a), before + 1);
    // Its other flags and its worker stay; the worker's other row keeps
    // the bit.
    assert_eq!(flags_of(&store, id_a), a.flags);
    assert_eq!(store.torrent_worker(id_a).unwrap(), Some(7));
    assert_ne!(flags_of(&store, id_b) & flags::REMOTE_UNVERIFIED, 0);
    assert_eq!(
        store.remote_unverified(&kb, 7).unwrap(),
        RemoteRow::Pending(id_b)
    );
    // Once only.
    assert_eq!(
        store.settle_remote(&ka, 7, &own).unwrap(),
        Settled::Left(RemoteRow::Verified)
    );
    assert_eq!(reindexed(&store, id_a), before + 1);
}

/// What this server or its owner puts on a row is never a difference, and
/// stays: every flag of its own, and a correction of the category.
#[test]
fn a_rows_own_marks_are_never_a_difference() {
    let mut store = mem();
    let src = dht(&mut store);
    let a = prepared(&store, "marked");
    let id = commit_remote(&mut store, &a, src, 7);
    let marks = flags::SET_HERE & !(flags::PRIVATE_SOURCE | flags::FILES_PARTIAL);
    store
        .connection()
        .execute(
            "UPDATE torrents SET flags = flags | ?2, content_type = 3, junk_score = 9
             WHERE id = ?1",
            [id, marks],
        )
        .unwrap();
    let own = facts(&store, "marked");
    assert_eq!(
        store.settle_remote(&a.info_hash.0, 7, &own).unwrap(),
        Settled::Cleared(id)
    );
    let left = count(&store, "SELECT flags FROM torrents");
    assert_eq!(left, a.flags | (marks & !flags::REMOTE_UNVERIFIED));
}

/// A row that a source's purge emptied isn't a worker's to check.
#[test]
fn an_emptied_row_isnt_checked() {
    let mut store = mem();
    let src = dht(&mut store);
    let a = prepared(&store, "emptied");
    let id = commit_remote(&mut store, &a, src, 7);
    store
        .connection()
        .execute(
            "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
            [id, flags::FILES_PARTIAL],
        )
        .unwrap();
    let own = facts(&store, "emptied");
    assert_eq!(
        store.settle_remote(&a.info_hash.0, 7, &own).unwrap(),
        Settled::Left(RemoteRow::OtherWorker)
    );
}

/// Every flag is sorted: said by the dict, or set by this server.
#[test]
fn every_flag_is_sorted_for_the_check() {
    let source = include_str!("../src/lib.rs");
    let start = source.find("pub mod flags {").expect("the flags");
    let body = &source[start..start + source[start..].find("\n}").expect("its end")];
    let all = (body.lines())
        .filter_map(|l| l.trim().strip_suffix(';')?.split_once(": i64 = 1 << "))
        .map(|(_, bit)| 1i64 << bit.parse::<u32>().expect("a bit"))
        .fold(0, |a, b| a | b);
    assert!(all.count_ones() >= 17, "{all:b}");
    assert_eq!(flags::FROM_DICT | flags::SET_HERE, all);
    assert_eq!(flags::FROM_DICT & flags::SET_HERE, 0);
}

/// Ruling 4 (c): the rows a pre-V17 build's workers wrote, with
/// `REMOTE_UNVERIFIED` and no `torrent_worker` row, are counted and purged
/// on their own; local rows and attributed remote rows stay.
#[test]
fn unattributed_remote_rows_are_purged_alone() {
    let mut store = mem();
    let src = dht(&mut store);
    let ps: Vec<_> = (0..9).map(|i| prepared(&store, &format!("t{i}"))).collect();
    let write = |store: &mut Store, p: &Prepared, remote: bool, by: &[u32]| {
        let t = PreparedTorrent {
            extra_flags: if remote { flags::REMOTE_UNVERIFIED } else { 0 },
            ..pt(p, src)
        };
        store
            .write(&WriteBatch {
                prepared: &[t],
                prepared_by: by,
                ..WriteBatch::default()
            })
            .unwrap()
            .prepared[0]
            .id()
    };
    // As a v0.5.2 coordinator stored them: flagged, no worker recorded.
    // This build refuses to write such a row, so they're made with SQL.
    let old: Vec<i64> = ps[..5]
        .iter()
        .map(|p| {
            let id = write(&mut store, p, false, &[]);
            remote::mark_remote_unverified(&store, id);
            id
        })
        .collect();
    let attributed: Vec<i64> = ps[5..7]
        .iter()
        .map(|p| write(&mut store, p, true, &[4]))
        .collect();
    let local: Vec<i64> = ps[7..]
        .iter()
        .map(|p| write(&mut store, p, false, &[]))
        .collect();
    assert_eq!(
        store.unattributed_remote_torrents().unwrap(),
        WorkerTorrents {
            torrents: 5,
            with_claims: 0,
            upgraded: 0
        }
    );
    let sweep = |store: &mut Store| {
        let (mut deleted, mut after, mut steps) = (Vec::new(), 0, 0);
        loop {
            let s = store.purge_unattributed_remote_step(after, 2).unwrap();
            assert!(s.deleted.len() <= 2);
            deleted.extend(s.deleted);
            steps += 1;
            match s.next {
                Some(n) => {
                    assert!(n > after, "the cursor moves on");
                    after = n;
                }
                None => return (deleted, steps),
            }
        }
    };
    let (deleted, steps) = sweep(&mut store);
    assert_eq!(deleted, old);
    assert_eq!(steps, 3, "2 + 2 + 1, one pass");
    for id in &old {
        assert!(store.torrent(*id).unwrap().is_none());
    }
    for id in attributed.iter().chain(&local) {
        assert!(store.torrent(*id).unwrap().is_some(), "{id} kept");
    }
    assert_eq!(store.worker_torrents(4).unwrap().torrents, 2);
    assert_eq!(
        store.unattributed_remote_torrents().unwrap(),
        WorkerTorrents::default()
    );
    assert_eq!(count(&store, "SELECT count(*) FROM snapshot_deletions"), 5);
    let logged = ids(&store, "SELECT torrent_id FROM reindex_log");
    assert!(old.iter().all(|id| logged.contains(id)));
    // One pass is complete: after V17 a remote row is attributed as it's
    // written, so a sweep after the first finds nothing new.
    let late = prepared(&store, "late");
    let late = write(&mut store, &late, true, &[4]);
    let (again, _) = sweep(&mut store);
    assert!(again.is_empty());
    assert!(store.torrent(late).unwrap().is_some());
    assert_eq!(
        store.unattributed_remote_torrents().unwrap(),
        WorkerTorrents::default()
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Purge-by-worker deletes exactly that worker's torrents, in any step
    /// size, and nothing else: other workers' rows and provenance, local
    /// rows, and rows the worker only saw again. Each deleted id is queued
    /// for the indexer and each hash journalled for the snapshot purge,
    /// and no other.
    #[test]
    fn purge_by_worker_removes_exactly_its_rows(
        by in proptest::collection::vec(0u32..=4, 1..40),
        again in proptest::collection::vec((0usize..40, 0u32..=4), 0..10),
        target in 1u32..=4,
        step in 1usize..8,
    ) {
        let mut store = mem();
        let src = dht(&mut store);
        let ps: Vec<_> = (0..by.len()).map(|i| prepared(&store, &format!("t{i}"))).collect();
        let refs: Vec<_> = ps.iter().collect();
        let out = commit(&mut store, &refs, src, &by);
        // Seen again by other workers or the built-in one: provenance
        // stays the first's.
        for &(i, w) in &again {
            if let Some(p) = ps.get(i) {
                commit(&mut store, &[p], src, &[w]);
            }
        }
        let id_of: Vec<i64> = out.iter().map(|i| i.stored().unwrap()).collect();
        let want: BTreeSet<i64> = id_of
            .iter()
            .zip(&by)
            .filter(|&(_, &w)| w == target)
            .map(|(&id, _)| id)
            .collect();
        let before: BTreeMap<i64, Option<u32>> = id_of
            .iter()
            .map(|&id| (id, store.torrent_worker(id).unwrap()))
            .collect();
        prop_assert_eq!(store.worker_torrents(target).unwrap().torrents, want.len() as u64);
        let logged_before = ids(&store, "SELECT torrent_id FROM reindex_log");
        let journal_before = count(&store, "SELECT count(*) FROM snapshot_deletions");
        prop_assert_eq!(journal_before, 0);

        let mut deleted = Vec::new();
        loop {
            let s = store.purge_worker_step(target, step).unwrap();
            prop_assert!(s.deleted.len() <= step);
            deleted.extend(s.deleted);
            if s.done {
                break;
            }
        }
        let deleted_set: BTreeSet<i64> = deleted.iter().copied().collect();
        prop_assert_eq!(deleted.len(), deleted_set.len(), "each once");
        prop_assert_eq!(&deleted_set, &want);
        for (&id, &w) in &before {
            let stored = store.torrent(id).unwrap().is_some();
            prop_assert_eq!(stored, !want.contains(&id));
            if !want.contains(&id) {
                prop_assert_eq!(store.torrent_worker(id).unwrap(), w);
            }
        }
        let logged: BTreeSet<i64> = ids(&store, "SELECT torrent_id FROM reindex_log")
            .difference(&logged_before)
            .copied()
            .collect();
        prop_assert_eq!(&logged, &want);
        let want_hashes: BTreeSet<Vec<u8>> = id_of
            .iter()
            .zip(&ps)
            .filter(|(id, _)| want.contains(id))
            .map(|(_, p)| p.info_hash.0.to_vec())
            .collect();
        let conn = store.connection();
        let mut stmt = conn.prepare("SELECT hash FROM snapshot_deletions").unwrap();
        let journal: BTreeSet<Vec<u8>> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        prop_assert_eq!(journal, want_hashes);
        drop(stmt);
        prop_assert_eq!(store.worker_torrents(target).unwrap(), WorkerTorrents::default());
        prop_assert!(store.purge_worker_step(target, step).unwrap().done);
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// The snapshot purge (owner §2.21): a worker's purged torrents leave a
/// snapshot taken before the purge, with their `torrent_worker` rows;
/// another worker's and local torrents stay in it.
#[test]
fn a_purged_workers_torrents_leave_the_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    let src = dht(&mut store);
    let names = [
        "PurgedWorkerMarker.one",
        "PurgedWorkerMarker.two",
        "KeptWorkerMarker",
        "KeptLocalMarker",
    ];
    let ps: Vec<_> = names.iter().map(|n| prepared(&store, n)).collect();
    let refs: Vec<_> = ps.iter().collect();
    commit(&mut store, &refs, src, &[7, 7, 9, 0]);
    // A snapshot of this V17 store, as the next migration would take it.
    let snap = dir.path().join("lodestar.pre-v18.db");
    store
        .connection()
        .execute("VACUUM INTO ?1", [snap.to_string_lossy()])
        .unwrap();
    while !store.purge_worker_step(7, 1).unwrap().done {}
    let report = store.purge_snapshots(now(), 0);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.torrents, 2, "{report:?}");
    let bytes = std::fs::read(&snap).unwrap();
    let has = |m: &str| bytes.windows(m.len()).any(|w| w == m.as_bytes());
    assert!(
        !has("PurgedWorkerMarker"),
        "no purged name left in the file"
    );
    assert!(has("KeptWorkerMarker") && has("KeptLocalMarker"));
    let conn = lodestar_store::rusqlite::Connection::open(&snap).unwrap();
    let rows: Vec<(String, Option<i64>)> = conn
        .prepare(
            "SELECT t.name, w.worker FROM torrents t
             LEFT JOIN torrent_worker w ON w.torrent_id = t.id ORDER BY t.name",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("KeptLocalMarker".to_string(), None),
            ("KeptWorkerMarker".to_string(), Some(9)),
        ]
    );
    let orphans: i64 = conn
        .query_row(
            "SELECT count(*) FROM torrent_worker WHERE torrent_id NOT IN (SELECT id FROM torrents)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphans, 0);
    let fk: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(fk, 0, "no child row left without its torrent");
    let ok: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
}

/// WK-12's step measurement (runner ruling 6): on a store of 1M torrents
/// with file lists, how long one purge step of each size holds the write
/// lock. Run with `cargo test --release -p lodestar-store --test workers
/// purge_step_time -- --ignored --nocapture`. Sizes over
/// [`MAX_WORKER_PURGE_STEP`] are clamped to it; the decisions file's 2048
/// and 4096 rows were measured with the cap raised to 4096 for that run.
#[test]
#[ignore = "measurement; writes a ~700 MB store"]
fn purge_step_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lodestar.db");
    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    // 1M torrents with ~500-byte file blobs, parsed records and claims on
    // some, every 4th a remote worker's: the deletes walk real indexes and
    // carry every trigger and cascade a crawl's rows do.
    store
        .connection()
        .execute_batch(
            "BEGIN;
             INSERT INTO sources (id, plugin, version, state, added_at) VALUES (1, 'nyaa', '1', 0, 0)
                 ON CONFLICT DO NOTHING;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000000)
             INSERT INTO torrents (id, info_hash, info_hash_v2, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at, sources)
             SELECT i, randomblob(20), CASE WHEN i % 10 = 0 THEN randomblob(32) END,
                 'Some.Release.Name.2024.1080p.WEB-DL.x264-GROUP.' || i,
                 i, 16384, 1, 12, 100, 16384, 0, 0, 0, 3 FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000000)
             INSERT INTO torrent_files (torrent_id, codec, data) SELECT i, 0, randomblob(500) FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000000)
             INSERT INTO torrent_claims (torrent_id, source_id, flags, data)
                 SELECT i, 1, 0, randomblob(200) FROM n WHERE i % 8 = 0;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000000)
             INSERT INTO torrent_worker (torrent_id, worker) SELECT i, 7 FROM n WHERE i % 4 = 0;
             UPDATE id_seq SET next = 1000001;
             COMMIT;",
        )
        .unwrap();
    let bytes = std::fs::metadata(&path).unwrap().len();
    let mut lines = Vec::new();
    for limit in [256, 512, MAX_WORKER_PURGE_STEP, 2048, 4096] {
        let mut times = Vec::new();
        for _ in 0..5 {
            let t = std::time::Instant::now();
            let s = store.purge_worker_step(7, limit).unwrap();
            times.push(t.elapsed());
            assert_eq!(s.deleted.len(), limit.min(MAX_WORKER_PURGE_STEP));
        }
        times.sort();
        lines.push(format!(
            "limit {limit} (deletes {}): median {:?}, max {:?}",
            limit.min(MAX_WORKER_PURGE_STEP),
            times[2],
            times[4]
        ));
    }
    eprintln!(
        "1M torrents, {} MB:\n{}",
        bytes / 1_000_000,
        lines.join("\n")
    );
}

/// A row's stored hashes read back as written: a v1 row's primary alone;
/// a hybrid's primary and full v2 hash, both in its swarm hashes; a pure
/// v2 row's truncated v2 hash once. No row, none.
#[test]
fn a_rows_stored_hashes_read_back() {
    let mut store = mem();
    let src = dht(&mut store);
    let v1 = prepared(&store, "v1 only");
    let mut hybrid = prepared(&store, "hybrid");
    hybrid.info_hash_v2 = Some(lodestar_metainfo::InfoHashV2([3; 32]));
    let mut v2 = prepared(&store, "v2 only");
    v2.info_hash = lodestar_metainfo::InfoHash([4; 20]);
    v2.info_hash_v2 = Some(lodestar_metainfo::InfoHashV2([4; 32]));
    let ids: Vec<i64> = [&v1, &hybrid, &v2]
        .into_iter()
        .map(|p| commit_remote(&mut store, p, src, 7))
        .collect();
    let read = |id| store.stored_hashes(id).unwrap().unwrap();
    let r = read(ids[0]);
    assert_eq!((r.primary, r.v2), (v1.info_hash.0, None));
    assert_eq!(r.swarm(), vec![v1.info_hash.0]);
    let r = read(ids[1]);
    assert_eq!((r.primary, r.v2), (hybrid.info_hash.0, Some([3; 32])));
    assert_eq!(r.swarm(), vec![hybrid.info_hash.0, [3; 20]]);
    let r = read(ids[2]);
    assert_eq!((r.primary, r.v2), ([4; 20], Some([4; 32])));
    assert_eq!(r.swarm(), vec![[4; 20]]);
    assert_eq!(store.stored_hashes(i64::MAX).unwrap(), None);
}
