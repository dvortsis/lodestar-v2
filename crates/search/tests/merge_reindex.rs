//! X-import-merge-reindex: a stored torrent that gains a source, or loses
//! `PRIVATE_SOURCE`, is logged for reindexing in the same transaction, so
//! the index's `source:` terms and its `private_source` flag term follow
//! the store. Before the fix an import's merge, the crawler's sighting, a
//! fetch of a stored torrent and an unverified find of one changed the row
//! and left the index on the old values (G-import-50M's rehearsal:
//! `source:` missed every merged row). A change that changes nothing logs
//! nothing.

use std::path::Path;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::tokenizer::{NAME_TOKENIZER, NameTokenizer};
use lodestar_search::{SearchIndex, index_dir, parse};
use lodestar_store::import::{
    BatchCommitted, Completeness, Decision, ImportBatch, ImportRecord, ImportTorrent, NewImportJob,
    Phase, Privacy, RecordOutcome, Verification,
};
use lodestar_store::unverified::{Network, NewUnverified};
use lodestar_store::{Prepared, PreparedTorrent, Store, StoreConfig, Touch, WriteBatch, flags};
use tantivy::Term;
use tantivy::collector::Count;
use tantivy::query::TermQuery;
use tantivy::schema::IndexRecordOption;

const HEAP: usize = 15 << 20;
const NOW: i64 = 1_700_000_100;
const T: i64 = 1_700_000_000;
const PASS: Decision<'static> = Decision {
    hits: &[],
    marks: 0,
    matched: None,
    core_beneath: false,
};

fn prepared(store: &Store, name: &str) -> Prepared {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let info = to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(5)),
            (b"name".to_vec(), b(name.as_bytes())),
            (b"piece length".to_vec(), OwnedValue::Int(16_384)),
            (b"pieces".to_vec(), b(&[0; 20])),
        ]
        .into_iter()
        .collect(),
    ));
    store
        .preparer()
        .prepare(&Info::parse(&info).unwrap(), None)
        .unwrap()
}

/// An IMP-1 job of `adapter` that commits `p` as one batch; returns the
/// record's outcome.
fn import(store: &mut Store, adapter: &str, p: &Prepared) -> RecordOutcome {
    let src = store.register_source(adapter, "1", T).unwrap();
    let job = store
        .create_import_job(&NewImportJob {
            adapter,
            adapter_ver: 1,
            dataset: b"dataset",
            schema_sig: b"sig",
            options: b"{}",
            credential: None,
            at: T,
        })
        .unwrap();
    let job = store
        .set_import_phase(job.id, job.revision, Phase::Ready, T)
        .unwrap();
    let job = store
        .set_import_phase(job.id, job.revision, Phase::Reading, T + 10)
        .unwrap();
    let records = [ImportRecord::Torrent(ImportTorrent {
        torrent: p,
        completeness: Completeness::ReportedComplete,
        verification: Verification::Unverified,
        privacy: Privacy::Unknown,
        repair: 0,
        source_at: Some(T - 100),
        files_dropped: 0,
        decision: PASS,
    })];
    let r = store
        .commit_import_batch(&ImportBatch {
            job: job.id,
            seq: 1,
            position: b"pos",
            source: src,
            source_bytes: 1,
            at: T + 20,
            class_gen: None,
            lists_epoch: None,
            records: &records,
        })
        .unwrap();
    let BatchCommitted::Committed { outcomes, .. } = r else {
        panic!("{r:?}");
    };
    // Finished, so a later job may use the same source.
    for phase in [Phase::Committing, Phase::Indexing, Phase::Complete] {
        let job = store.import_job(job.id).unwrap().unwrap();
        store
            .set_import_phase(job.id, job.revision, phase, T + 30)
            .unwrap();
    }
    outcomes[0]
}

/// The crawler's fetch of `p`, the way the writer stores it.
fn fetch(store: &mut Store, p: &Prepared, source: &str, extra_flags: i64) {
    let source = store.register_source(source, "1", T).unwrap();
    let rows = [PreparedTorrent {
        torrent: p,
        discovered_at: T,
        metadata_at: T + 1,
        extra_flags,
        source,
        verified: true,
    }];
    store
        .write(&WriteBatch {
            prepared: &rows,
            ..WriteBatch::default()
        })
        .unwrap();
}

/// The crawler seeing a stored hash again (no fetch).
fn touch(store: &mut Store, p: &Prepared, source: &str, public: bool) {
    let source = store.register_source(source, "1", T).unwrap();
    let touches = [Touch {
        hash: p.info_hash,
        sources: 1u64 << source.get(),
        at: T + 30,
        public,
    }];
    store
        .write(&WriteBatch {
            touches: &touches,
            ..WriteBatch::default()
        })
        .unwrap();
}

/// The `reindex_log` head: one more for each entry logged.
fn logged(store: &Store) -> i64 {
    store.reindex_head().unwrap()
}

fn catch_up(index: &SearchIndex, store: &mut Store) {
    let mut w = index.writer(HEAP).unwrap();
    while w.catch_up(store, 1000).unwrap() > 0 {}
    w.commit().unwrap();
    w.finish().unwrap();
}

fn count(index: &SearchIndex, q: &str) -> usize {
    index
        .search(&index.query(&parse(q).unwrap(), NOW), 1000)
        .unwrap()
        .hits
        .len()
}

/// Documents carrying the `flag` term `name`, read from the index's files:
/// the query language has no `flag:` field for `private_source`, which
/// the API's `flags` reads from the document.
fn flagged(root: &Path, name: &str) -> usize {
    let index = tantivy::Index::open_in_dir(index_dir(root)).unwrap();
    index
        .tokenizers()
        .register(NAME_TOKENIZER, NameTokenizer::default());
    index.tokenizers().register(
        lodestar_search::schema::TRIGRAM_TOKENIZER,
        lodestar_search::schema::trigram_analyzer(),
    );
    let f = index.schema().get_field("flag").unwrap();
    let searcher = index.reader().unwrap().searcher();
    let q = TermQuery::new(Term::from_field_text(f, name), IndexRecordOption::Basic);
    searcher.search(&q, &Count).unwrap()
}

fn open(root: &Path) -> (Store, SearchIndex) {
    let store = Store::open(root.join("s.db"), StoreConfig::default()).unwrap();
    let index = SearchIndex::open(&index_dir(root)).unwrap();
    (store, index)
}

#[test]
fn an_imports_merge_reaches_the_index_and_a_repeat_logs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, index) = open(tmp.path());
    let p = prepared(&store, "merged");
    assert!(matches!(
        import(&mut store, "magnetico", &p),
        RecordOutcome::New(_)
    ));
    catch_up(&index, &mut store);
    assert_eq!(count(&index, "source:magnetico"), 1);
    assert_eq!(count(&index, "source:bitmagnet"), 0);

    let before = logged(&store);
    assert!(matches!(
        import(&mut store, "bitmagnet", &p),
        RecordOutcome::Merged(_)
    ));
    assert_eq!(logged(&store), before + 1, "the new source bit is logged");
    catch_up(&index, &mut store);
    assert_eq!(
        count(&index, "source:bitmagnet"),
        1,
        "the merge reached the index"
    );
    assert_eq!(count(&index, "source:magnetico"), 1);
    assert_eq!(index.num_docs(), 1, "replaced, not duplicated");

    // A third job of a source the row already has changes nothing.
    let before = logged(&store);
    assert!(matches!(
        import(&mut store, "bitmagnet", &p),
        RecordOutcome::Merged(_)
    ));
    assert_eq!(
        logged(&store),
        before,
        "a merge that changes nothing logs nothing"
    );
}

#[test]
fn a_crawler_touch_logs_a_new_source_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, index) = open(tmp.path());
    let p = prepared(&store, "touched");
    import(&mut store, "magnetico", &p);
    catch_up(&index, &mut store);
    assert_eq!(count(&index, "source:dht"), 0);

    let before = logged(&store);
    touch(&mut store, &p, "dht", false);
    assert_eq!(logged(&store), before + 1);
    touch(&mut store, &p, "dht", false);
    assert_eq!(logged(&store), before + 1, "a repeat sighting logs nothing");
    catch_up(&index, &mut store);
    assert_eq!(count(&index, "source:dht"), 1);
}

#[test]
fn a_fetch_of_a_stored_torrent_reaches_the_index() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, index) = open(tmp.path());
    let p = prepared(&store, "fetched");
    fetch(&mut store, &p, "dht", 0);
    catch_up(&index, &mut store);
    let before = logged(&store);
    fetch(&mut store, &p, "nyaa", 0);
    assert!(logged(&store) > before);
    catch_up(&index, &mut store);
    assert_eq!(count(&index, "source:nyaa"), 1);
    let before = logged(&store);
    fetch(&mut store, &p, "nyaa", 0);
    assert_eq!(logged(&store), before, "nothing new, nothing logged");
}

#[test]
fn a_public_sighting_clears_private_source_in_the_index() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, index) = open(tmp.path());
    let p = prepared(&store, "private-source");
    fetch(&mut store, &p, "tracker", flags::PRIVATE_SOURCE);
    catch_up(&index, &mut store);
    assert_eq!(flagged(tmp.path(), "private_source"), 1);

    // A private sighting by a source the row already has changes nothing.
    let before = logged(&store);
    touch(&mut store, &p, "tracker", false);
    assert_eq!(logged(&store), before);

    // The same source seen publicly: only the flag flips, and it's logged.
    touch(&mut store, &p, "tracker", true);
    assert_eq!(logged(&store), before + 1);
    touch(&mut store, &p, "tracker", true);
    assert_eq!(logged(&store), before + 1, "already public: nothing logged");
    catch_up(&index, &mut store);
    assert_eq!(
        flagged(tmp.path(), "private_source"),
        0,
        "gone after the drain"
    );
}

#[test]
fn an_unverified_find_of_a_stored_torrent_reaches_the_index() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, index) = open(tmp.path());
    let p = prepared(&store, "found-again");
    fetch(&mut store, &p, "dht", 0);
    catch_up(&index, &mut store);
    let feed = store.register_source("feed", "1", T).unwrap();
    let put = |store: &mut Store| {
        store
            .put_unverified(&[NewUnverified {
                network: Network::Bt,
                key: &p.info_hash.0,
                source: feed,
                private_source: false,
                claims: None,
                at: T + 40,
            }])
            .unwrap();
    };
    let before = logged(&store);
    put(&mut store);
    assert_eq!(
        logged(&store),
        before + 1,
        "the stored row gains the feed's bit"
    );
    put(&mut store);
    assert_eq!(logged(&store), before + 1, "a repeat find logs nothing");
    catch_up(&index, &mut store);
    assert_eq!(count(&index, "source:feed"), 1);
    assert_eq!(index.num_docs(), 1);
}
