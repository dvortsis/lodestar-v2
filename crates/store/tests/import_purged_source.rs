//! An import writes nothing under a source that's purged, or being
//! purged: a batch is refused and its job cancelled, and a job can't be
//! resumed under one.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_store::import::{
    BatchCommitted, Completeness, Control, Decision, ImportBatch, ImportCandidate, ImportRecord,
    ImportTorrent, NewImportJob, Phase, Privacy, Revalidation, Verification,
};
use lodestar_store::unverified::PurgeCursor;
use lodestar_store::{Error, Prepared, SourceId, SourceState, Store, StoreConfig};

const T: i64 = 1_700_000_000;
const PASS: Decision<'static> = Decision {
    hits: &[],
    marks: 0,
    matched: None,
    core_beneath: false,
};

fn info(name: &str) -> Info {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let e: Vec<(Vec<u8>, OwnedValue)> = vec![
        (b"length".to_vec(), OwnedValue::Int(5)),
        (b"name".to_vec(), b(name.as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(16_384)),
        (b"pieces".to_vec(), b(&[0; 20])),
    ];
    Info::parse(&to_vec(&OwnedValue::Dict(e.into_iter().collect()))).unwrap()
}

/// A reading job of a source whose plugin is `adapter`.
fn job(store: &mut Store, adapter: &'static str) -> (SourceId, i64) {
    let src = store.register_source(adapter, "1", T).unwrap();
    let job = store
        .create_import_job(&NewImportJob {
            adapter,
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
    (src, job.id)
}

fn batch<'a>(
    (source, job): (SourceId, i64),
    seq: u64,
    records: &'a [ImportRecord<'a>],
) -> ImportBatch<'a> {
    ImportBatch {
        job,
        seq,
        position: b"pos",
        source,
        source_bytes: 1,
        at: T,
        class_gen: None,
        lists_epoch: None,
        records,
    }
}

fn records<'a>(p: &'a Prepared, i: &Info) -> [ImportRecord<'a>; 2] {
    [
        ImportRecord::Torrent(ImportTorrent {
            torrent: p,
            completeness: Completeness::ReportedComplete,
            verification: Verification::Unverified,
            privacy: Privacy::Unknown,
            repair: 0,
            source_at: Some(T - 50),
            files_dropped: 0,
            decision: PASS,
        }),
        ImportRecord::Candidate(ImportCandidate {
            hash: lodestar_metainfo::InfoHash([0xee ^ i.primary_hash().0[0]; 20]),
            hash_v2: None,
            name: Some(b"Candidate.Name"),
            size: Some(5),
            privacy: Privacy::Unknown,
            source_at: Some(T - 50),
            decision: PASS,
        }),
    ]
}

/// Rows the import path writes: torrents, memberships and candidates.
fn written(store: &Store) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT (SELECT count(*) FROM torrents) + (SELECT count(*) FROM import_membership)
                 + (SELECT count(*) FROM import_candidates)",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

fn purge(store: &mut Store, source: SourceId) {
    store
        .set_source_state(source, SourceState::Disabled)
        .unwrap();
    store.begin_source_purge(source, T + 10).unwrap();
    let mut cursor = Some(PurgeCursor::START);
    while let Some(c) = cursor {
        cursor = store.purge_source(source, c, 100).unwrap().next;
    }
}

fn control(store: &Store, job: i64) -> Control {
    store.import_job(job).unwrap().unwrap().control
}

#[test]
fn an_import_under_a_source_being_purged_writes_nothing() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let j = job(&mut store, "magnetico");
    let i = info("Some.Release");
    let p = store.preparer().prepare(&i, None).unwrap();
    // Its purge has begun, and not ended.
    purge(&mut store, j.0);
    let before = written(&store);
    let r = store.commit_import_batch(&batch(j, 1, &records(&p, &i)));
    assert!(matches!(r, Err(Error::ImportNotRunning)), "{r:?}");
    assert_eq!(written(&store), before);
    assert_eq!(control(&store, j.1), Control::Cancelled);
}

#[test]
fn an_import_under_a_purged_source_writes_nothing() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let j = job(&mut store, "magnetico");
    let i = info("Some.Release");
    let p = store.preparer().prepare(&i, None).unwrap();
    // A batch before the purge goes in; one after it doesn't.
    let first = store
        .commit_import_batch(&batch(j, 1, &records(&p, &i)))
        .unwrap();
    assert!(matches!(first, BatchCommitted::Committed { .. }));
    purge(&mut store, j.0);
    store.finish_source_purge(j.0, T + 20).unwrap();
    let before = written(&store);
    let i2 = info("Another.Release");
    let p2 = store.preparer().prepare(&i2, None).unwrap();
    let r = store.commit_import_batch(&batch(j, 2, &records(&p2, &i2)));
    assert!(matches!(r, Err(Error::ImportNotRunning)), "{r:?}");
    assert_eq!(written(&store), before);
    assert_eq!(control(&store, j.1), Control::Cancelled);
}

#[test]
fn a_job_under_a_source_being_purged_is_not_resumed() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let j = job(&mut store, "magnetico");
    let other = job(&mut store, "bitmagnet");
    for id in [j.1, other.1] {
        let job = store.import_job(id).unwrap().unwrap();
        store.pause_import_job(id, job.revision, T + 1).unwrap();
    }
    purge(&mut store, j.0);
    let check = Revalidation {
        dataset: b"ds-1",
        schema_sig: b"sig-1",
        credential_ok: true,
        space_ok: true,
    };
    let job = store.import_job(j.1).unwrap().unwrap();
    let r = store.resume_import_job(j.1, job.revision, &check, T + 30);
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
    assert_eq!(control(&store, j.1), Control::Paused);
    // Another source's job resumes.
    let job = store.import_job(other.1).unwrap().unwrap();
    let resumed = store
        .resume_import_job(other.1, job.revision, &check, T + 30)
        .unwrap();
    assert_eq!(resumed.control, Control::Running);
}
