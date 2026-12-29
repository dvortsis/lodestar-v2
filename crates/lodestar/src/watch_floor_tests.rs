//! The watch folder over the real pipeline, from file to store and index
//! (G-v07's upload gate, `docs/decisions/2026-12-29-X-v07-gates.md`): a
//! file whose torrent the floor or the core blocks is deleted from the
//! folder, and its torrent isn't stored, indexed, queued or logged. What
//! stays is the block's own record. Names and terms are stand-ins, as in
//! the pipeline's own tests.

use std::collections::BTreeSet;
use std::sync::Arc;

use lodestar_classify::FileInfo;
use lodestar_filter::{Core, CsList, Engine, Handle, Lists, Sealer, Switches, TermSet};
use lodestar_pipeline::{Pipeline, PipelineConfig, StoreFilter, load_filter};
use lodestar_search::{LiveConfig, LiveIndexer, SearchIndex, Sort, parse};
use lodestar_store::{Store, StoreConfig};

use super::*;

/// A single-file `.torrent` with a tracker and a comment.
fn torrent(name: &str, size: u64, piece: u8) -> Vec<u8> {
    let mut v =
        b"d8:announce35:udp://tracker.example:6969/announce7:comment11:Qzfcomment ".to_vec();
    v.extend(format!("4:infod6:lengthi{size}e4:name{}:{name}", name.len()).bytes());
    v.extend(b"12:piece lengthi1048576e6:pieces");
    let pieces = size.div_ceil(1 << 20) as usize * 20;
    v.extend(format!("{pieces}:").bytes());
    v.extend(std::iter::repeat_n(piece, pieces));
    v.extend(b"ee");
    v
}

fn key(body: &[u8]) -> lodestar_metainfo::InfoHash {
    lodestar_pipeline::local_torrent::read(body).unwrap().key
}

/// The tables with a text or blob value that holds `needle`.
fn tables_with(store: &Store, needle: &[u8]) -> BTreeSet<String> {
    use lodestar_store::rusqlite::types::ValueRef;
    let conn = store.connection();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut found = BTreeSet::new();
    for t in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let cols = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            if (0..cols).any(|i| {
                matches!(row.get_ref(i).unwrap(), ValueRef::Text(b) | ValueRef::Blob(b)
                    if b.windows(needle.len()).any(|w| w == needle))
            }) {
                found.insert(t.clone());
            }
        }
    }
    found
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|r| {
            r.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Polls for a minute: the watch takes a file on the second of its 10 s
/// polls that sees it unchanged.
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_files_in_the_folder_are_never_stored_indexed_or_kept() {
    crate::test_log::install();
    let (root, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    const REPOST: u64 = 734_003_201;
    let kept = torrent("Qzfkept Harbour Walk 2021 1080p.mkv", 100, 1);
    let blocked = [
        // On the block list, by its info hash (CS-1).
        (
            "Zqf1.torrent",
            torrent("Qzflisted Plain Film 2020.mkv", 100, 2),
        ),
        // The same files as a blocked torrent, under another name (CS-8a).
        (
            "Zqf2.torrent",
            torrent("Qzfrepost Plain Film 2019.mkv", REPOST, 3),
        ),
        // A name the core's stand-in terms hold.
        ("Zqf3.torrent", torrent("Qzfheld rolea lexa.mp4", 100, 4)),
    ];
    let hashes: Vec<[u8; 20]> = blocked.iter().map(|(_, b)| key(b).0).collect();

    // The block list as the store keeps it, read by the server's loader.
    let db = data.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    store.add_cs_hashes(&hashes[..1], 2, 1).unwrap();
    let files = [FileInfo::new(vec!["other.mkv".into()], REPOST)];
    let sig = lodestar_filter::payload_sig(&files).unwrap();
    assert!(sig.specific);
    store.add_cs_sig(sig.sig, 1).unwrap();
    let filter = Arc::new(Handle::new(Engine::new(Core::new(
        Lists {
            sexual: TermSet::of(&["lexa"]),
            child_roles: TermSet::of(&["rolea"]),
            codes: TermSet::of(&["codex"]),
        },
        CsList::default(),
        Switches::default(),
    ))));
    let notes = load_filter(&filter, &StoreFilter::read(&store).unwrap());
    assert!(notes.is_empty(), "{notes:?}");

    let reader = || Store::open_reader(&db, StoreConfig::default()).unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let live = LiveIndexer::spawn(
        index.clone(),
        reader(),
        LiveConfig {
            heap_bytes: 15 << 20,
            poll: Duration::from_millis(20),
            commit_every: Duration::from_millis(50),
            ..LiveConfig::default()
        },
    )
    .unwrap();
    let total = |q: &str| {
        index
            .search_with_fallback(&parse(q).unwrap(), 0, Sort::Relevance, 10, 0)
            .unwrap()
            .0
            .total
    };
    let pipeline = Pipeline::start(
        PipelineConfig {
            flush_every: Duration::from_millis(100),
            batch_wait: Duration::from_millis(20),
            filter,
            sealer: Some(Arc::new(Sealer::new(&Sealer::generate_key().unwrap()))),
            ..PipelineConfig::default()
        },
        store,
        Vec::new(),
    )
    .await
    .unwrap();

    // `Zqf9` sorts last, so the poll that takes it has judged the others.
    std::fs::write(root.path().join("Zqf9.torrent"), &kept).unwrap();
    for (name, body) in &blocked {
        std::fs::write(root.path().join(name), body).unwrap();
    }
    let (settings, rx) = watch::channel(Watch {
        folder: root.path().to_string_lossy().into_owned(),
        after: After::Move,
    });
    let watching = follow(
        rx,
        data.path().to_owned(),
        pipeline.uploads(),
        Arc::new(StoreHolds::new(db.clone(), StoreConfig::default())),
    );
    until("the ordinary file taken", || {
        names(&root.path().join(ADDED)) == ["Zqf9.torrent"]
    })
    .await;
    until("the ordinary torrent searchable", || total("qzfkept") == 1).await;

    // What the user is told: counts in the log, and nothing else.
    let line = |id: &str| {
        crate::test_log::text()
            .lines()
            .find(|l| l.contains(id))
            .map(str::to_owned)
    };
    until("the log lines", || {
        line("watch.took").is_some() && line("watch.removed").is_some()
    })
    .await;
    let (took, removed) = (line("watch.took").unwrap(), line("watch.removed").unwrap());
    assert!(
        took.contains("added=1") && took.contains("failed=0"),
        "{took}"
    );
    assert!(
        removed.contains("removed=3") && removed.contains("errors=0"),
        "{removed}"
    );
    // The files are gone: not left, not moved to `added/` or `failed/`.
    assert_eq!(names(&root.path().join(ADDED)), ["Zqf9.torrent"]);
    assert!(names(&root.path().join(FAILED)).is_empty());
    assert_eq!(names(root.path()), [ADDED, FAILED]);

    drop(settings);
    watching.await.unwrap();
    // The writer has flushed everything it was handed once it's down.
    let store = pipeline.shutdown().await.unwrap();
    assert_eq!(store.count().unwrap(), 1);
    let id = store.find(&key(&kept)).unwrap().expect("stored");
    until("the index caught up", || {
        live.stats()
            .watermark
            .load(std::sync::atomic::Ordering::Relaxed)
            >= id
    })
    .await;
    // Each hash is only where Lodestar records what it blocks: not in the
    // fetch queue, a source's claims or anything an output reads. The one
    // on the list was there before, and its file adds nothing.
    let records: [(&str, &[&str]); 3] = [
        ("qzflisted", &["cs_hashes"]),
        ("qzfrepost", &["cs_sig_drops", "filter_hits", "tombstones"]),
        ("qzfheld", &["filter_hits", "quarantine"]),
    ];
    for (hash, (word, tables)) in hashes.iter().zip(records) {
        assert!(
            store
                .find(&lodestar_metainfo::InfoHash(*hash))
                .unwrap()
                .is_none()
        );
        assert_eq!(total(word), 0, "{word}");
        let holding: Vec<String> = tables_with(&store, hash).into_iter().collect();
        assert_eq!(holding, tables, "{word}");
    }
    assert_eq!(total("harbour"), 1);
    // `held_any` is what the watch, the crawler and the start-up sweep ask.
    assert_eq!(store.held_any(&hashes).unwrap(), [true; 3]);
    for text in ["Qzflisted", "Qzfrepost", "Qzfheld"] {
        assert!(tables_with(&store, text.as_bytes()).is_empty(), "{text}");
        assert!(!crate::test_log::text().contains(text), "{text}");
    }
    // The search finds what is stored, so its misses mean something.
    assert!(!tables_with(&store, b"Qzfkept").is_empty());
    assert!(
        !crate::test_log::text().contains("Zqf"),
        "a file name in the log"
    );
}
