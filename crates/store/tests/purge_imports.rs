//! A source purge and import records, through the import path itself: a
//! private claim that lives in the purged source's candidate row keeps
//! the hash private.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_store::import::{
    BatchCommitted, Completeness, Decision, ImportBatch, ImportCandidate, ImportRecord,
    ImportTorrent, NewImportJob, Phase, Privacy, RecordOutcome, Verification,
};
use lodestar_store::unverified::PurgeCursor;
use lodestar_store::{SourceId, SourceState, Store, StoreConfig, flags};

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

fn commit(store: &mut Store, (source, job): (SourceId, i64), records: &[ImportRecord<'_>]) {
    let out = store
        .commit_import_batch(&ImportBatch {
            job,
            seq: 1,
            position: b"pos",
            source,
            source_bytes: 1,
            at: T,
            class_gen: None,
            lists_epoch: None,
            records,
        })
        .unwrap();
    assert!(matches!(out, BatchCommitted::Committed { .. }), "{out:?}");
}

fn candidate(i: &Info, privacy: Privacy) -> ImportRecord<'_> {
    ImportRecord::Candidate(ImportCandidate {
        hash: i.primary_hash(),
        hash_v2: None,
        name: Some(b"Candidate.Name"),
        size: Some(5),
        privacy,
        source_at: Some(T - 100),
        decision: PASS,
    })
}

#[test]
fn a_private_claim_in_a_purged_sources_candidate_keeps_the_hash_private() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    store.register_source("dht", "1", T).unwrap();
    let i = info("Some.Release");
    // The purged source's job has the hash first; another source's job
    // says it's private, folded into that row.
    let purged = job(&mut store, "magnetico");
    commit(&mut store, purged, &[candidate(&i, Privacy::Unknown)]);
    let private = job(&mut store, "bitmagnet");
    commit(&mut store, private, &[candidate(&i, Privacy::Private)]);

    store
        .set_source_state(purged.0, SourceState::Disabled)
        .unwrap();
    let preview = store.purge_preview(purged.0).unwrap();
    let mut at = Some(PurgeCursor::START);
    let mut stripped = 0;
    while let Some(c) = at {
        let step = store.purge_source(purged.0, c, 1).unwrap();
        stripped += step.candidates_stripped;
        at = step.next;
    }
    assert_eq!((preview.candidates_stripped, stripped), (1, 1));
    let (name, size): (Option<Vec<u8>>, Option<i64>) = store
        .connection()
        .query_row("SELECT name, size FROM import_candidates", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((name, size), (None, None), "no text of the purged job's");

    // A later import of the hash with no private bit.
    let p = store.preparer().prepare(&i, None).unwrap();
    let later = job(&mut store, "importer");
    let out = store
        .commit_import_batch(&ImportBatch {
            job: later.1,
            seq: 1,
            position: b"pos",
            source: later.0,
            source_bytes: 1,
            at: T,
            class_gen: None,
            lists_epoch: None,
            records: &[ImportRecord::Torrent(ImportTorrent {
                torrent: &p,
                completeness: Completeness::ReportedComplete,
                verification: Verification::Unverified,
                privacy: Privacy::Unknown,
                repair: 0,
                source_at: Some(T - 50),
                files_dropped: 0,
                decision: PASS,
            })],
        })
        .unwrap();
    let BatchCommitted::Committed { outcomes, .. } = out else {
        panic!("{out:?}");
    };
    let RecordOutcome::New(id) = outcomes[0] else {
        panic!("{outcomes:?}");
    };
    let fl = store.torrent(id).unwrap().unwrap().flags;
    assert_ne!(fl & flags::PRIVATE, 0, "private by the kept claim");
    assert!(store.is_wanted(id).unwrap().is_none(), "never fetched");
}
