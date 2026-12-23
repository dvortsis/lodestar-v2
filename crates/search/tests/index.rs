//! The index against a real store: catch-up, queries, the watermark and
//! crash safety.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_search::{SearchIndex, Sort, index_dir};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig};

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn b(s: &str) -> OwnedValue {
    OwnedValue::Bytes(s.as_bytes().to_vec())
}

/// A multi-file v1 torrent.
fn torrent(name: &str, files: &[&str]) -> Vec<u8> {
    let files = files
        .iter()
        .map(|p| {
            d(vec![
                ("length", OwnedValue::Int(1000)),
                ("path", OwnedValue::List(p.split('/').map(b).collect())),
            ])
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", b(name)),
        ("piece length", OwnedValue::Int(1 << 16)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

fn store_with(torrents: &[Vec<u8>]) -> Store {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    add(&mut store, torrents);
    store
}

fn add(store: &mut Store, torrents: &[Vec<u8>]) {
    let infos: Vec<Info> = torrents.iter().map(|t| Info::parse(t).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(torrents)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_001,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    store.insert(&batch).unwrap();
}

const NOW: i64 = 1_700_000_100;

fn names(index: &SearchIndex, q: &str) -> Vec<String> {
    let n = index
        .search(&index.query(&lodestar_search::parse(q).unwrap(), NOW), 50)
        .unwrap()
        .hits;
    let mut n = index.names(&n).unwrap();
    n.sort();
    n
}

#[test]
fn indexes_the_store_and_finds_names_and_paths() {
    let mut store = store_with(&[
        torrent(
            "Show.Name.S01E02.1080p.WEB-DL.DD+5.1.x265-GRP",
            &["Show.Name.S01E02.mkv", "Sample/sample.mkv"],
        ),
        torrent("a8f3x", &["Some Documentary 2019/part1.mkv"]),
        torrent("千と千尋の神隠し", &["movie.mkv"]),
    ]);
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    assert_eq!(w.catch_up(&mut store, 100).unwrap(), 3);
    w.commit().unwrap();
    assert_eq!(index.num_docs(), 3);
    assert_eq!(index.watermark().unwrap(), 3);

    let show = vec!["Show.Name.S01E02.1080p.WEB-DL.DD+5.1.x265-GRP".to_string()];
    for q in [
        "web-dl",
        "webdl",
        "WEB DL",
        "s01e02",
        "x265",
        "dd+",
        "5.1",
        "show name 1080p",
    ] {
        assert_eq!(names(&index, q), show, "{q}");
    }
    // A name that says nothing is found through its files.
    assert_eq!(names(&index, "documentary 2019"), vec!["a8f3x".to_string()]);
    assert_eq!(
        names(&index, "千と千尋"),
        vec!["千と千尋の神隠し".to_string()]
    );
    assert!(
        names(&index, "documentary 2020").is_empty(),
        "every word must match"
    );
    assert_eq!(names(&index, "mkv").len(), 3);
    // The name field outranks a path-only match.
    let hits = index
        .search(
            &index.query(&lodestar_search::parse("sample").unwrap(), NOW),
            10,
        )
        .unwrap();
    assert_eq!(hits.total, 1);
}

#[test]
fn paths_match_words_and_compounds() {
    let mut store = store_with(&[torrent(
        "x",
        &[
            "Season 1/Show.S01E02.WEB-DL.mkv",
            "Season 1/extras one.txt",
            "two.txt",
        ],
    )]);
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    for q in ["webdl", "web-dl", "s01e02", "season", "one two", "extras"] {
        assert_eq!(names(&index, q), vec!["x".to_string()], "{q}");
    }
    assert!(names(&index, "three").is_empty());
}

#[test]
fn finds_torrents_by_any_swarm_hash() {
    let raw = torrent("by hash", &["f.bin"]);
    let hash = Info::parse(&raw).unwrap().primary_hash();
    let mut store = store_with(&[raw]);
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    // Nowhere to look it up is an error, never "not found".
    assert!(matches!(
        index.find_hash(&hash),
        Err(lodestar_search::Error::NoHashes)
    ));
    let index = index.with_hash_ids(std::sync::Arc::new(std::sync::Mutex::new(store)));
    assert_eq!(index.find_hash(&hash).unwrap(), Some(1));
    assert_eq!(index.find_hash(&InfoHash([7; 20])).unwrap(), None);
}

#[test]
fn the_watermark_survives_restarts_and_crashes() {
    let dir = tempfile::tempdir().unwrap();
    let path = index_dir(dir.path());
    let mut store = store_with(&[torrent("one", &["1.bin"]), torrent("two", &["2.bin"])]);
    {
        let index = SearchIndex::open(&path).unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 1).unwrap();
        w.commit().unwrap();
        // Added but never committed: as if we crashed here.
        w.catch_up(&mut store, 10).unwrap();
        assert_eq!(w.pending(), 1);
    }
    let index = SearchIndex::open(&path).unwrap();
    assert_eq!(index.watermark().unwrap(), 1);
    assert_eq!(index.num_docs(), 1);
    let mut w = index.writer(15 << 20).unwrap();
    add(&mut store, &[torrent("three", &["3.bin"])]);
    assert_eq!(
        w.catch_up(&mut store, 10).unwrap(),
        2,
        "two and three, once each"
    );
    w.commit().unwrap();
    assert_eq!(index.num_docs(), 3);
    assert_eq!(names(&index, "two"), vec!["two".to_string()]);
    assert_eq!(w.catch_up(&mut store, 10).unwrap(), 0);
}

/// That the indexer follows the store, not how fast: a busy CI runner can
/// starve its thread for seconds. The §3 budget (new torrent → searchable
/// in 5 s) is measured by `search-bench --gate`, on a quiet machine with
/// the production settings.
#[test]
fn the_live_indexer_follows_the_store() {
    use lodestar_search::{LiveConfig, LiveIndexer};
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("l.db");
    let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
    add(&mut writer, &[torrent("first", &["a.bin"])]);
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let index = SearchIndex::open(&index_dir(&dir.path().join("index"))).unwrap();
    let live = LiveIndexer::spawn(
        index.clone(),
        reader,
        LiveConfig {
            heap_bytes: 15 << 20,
            poll: Duration::from_millis(20),
            commit_every: Duration::from_millis(100),
            ..LiveConfig::default()
        },
    )
    .unwrap();
    // The deadline only stops a hang.
    let wait = |n: u64| {
        let start = Instant::now();
        while index.num_docs() < n {
            assert!(start.elapsed() < Duration::from_secs(60), "{n} indexed");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait(1);
    add(&mut writer, &[torrent("second", &["b.bin"])]);
    wait(2);
    assert_eq!(names(&index, "second"), vec!["second".to_string()]);
    let stats = live.stats();
    live.stop().unwrap();
    assert_eq!(
        stats.watermark.load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    assert_eq!(index.watermark().unwrap(), 2);
}

#[test]
fn upgraded_imports_are_reindexed() {
    use lodestar_store::flags;
    let raw = torrent("pack", &["Hidden.Gem.mkv", "other.txt"]);
    let real = Info::parse(&raw).unwrap();
    let mut partial = real.clone();
    partial.files.clear();
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let base = NewTorrent {
        info: &real,
        raw_info: Some(&raw),
        discovered_at: 1_700_000_000,
        metadata_at: 1_700_000_001,
        extra_flags: 0,
        source: SourceId::new(0).unwrap(),
    };
    store
        .insert(&[NewTorrent {
            info: &partial,
            raw_info: None,
            extra_flags: flags::IMPORTED | flags::FILES_PARTIAL,
            ..base
        }])
        .unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    assert!(names(&index, "gem").is_empty(), "no files known yet");
    store.insert(&[base]).unwrap();
    assert_eq!(w.catch_up(&mut store, 10).unwrap(), 1);
    w.commit().unwrap();
    assert_eq!(names(&index, "gem"), vec!["pack".to_string()]);
    assert_eq!(index.num_docs(), 1, "replaced, not duplicated");
    assert_eq!(w.catch_up(&mut store, 10).unwrap(), 0);
}

#[test]
fn browse_follows_new_segments_and_deletions() {
    use lodestar_search::{Sort, parse};
    use lodestar_store::flags;
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    add(
        &mut store,
        &[torrent("one", &["a"]), torrent("two", &["a", "b"])],
    );
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    let browse = || {
        let q = index.query(&parse("").unwrap(), NOW);
        let r = index
            .search_page(&q, Sort::Files { desc: true }, 10, 0)
            .unwrap();
        (index.names(&r.hits).unwrap(), r.total)
    };
    assert_eq!(browse(), (vec!["two".into(), "one".into()], 2));

    add(&mut store, &[torrent("three", &["a", "b", "c"])]);
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    assert_eq!(
        browse(),
        (vec!["three".into(), "two".into(), "one".into()], 3)
    );

    // An upgraded import is deleted and re-added in an older segment's
    // place; the cached top of that segment must not survive.
    let raw = torrent("pack", &["a", "b", "c", "d"]);
    let real = Info::parse(&raw).unwrap();
    let mut partial = real.clone();
    partial.files.clear();
    let base = NewTorrent {
        info: &real,
        raw_info: Some(&raw),
        discovered_at: 1_700_000_000,
        metadata_at: 1_700_000_001,
        extra_flags: 0,
        source: SourceId::new(0).unwrap(),
    };
    store
        .insert(&[NewTorrent {
            info: &partial,
            raw_info: None,
            extra_flags: flags::IMPORTED | flags::FILES_PARTIAL,
            ..base
        }])
        .unwrap();
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    assert_eq!(browse().1, 4);
    store.insert(&[base]).unwrap();
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    let (names, total) = browse();
    assert_eq!(total, 4, "replaced, not duplicated");
    assert_eq!(names[0], "pack", "the upgrade's four files sort first");
}

/// A multi-file v1 torrent with file sizes.
fn sized(name: &str, files: &[(&str, i64)]) -> Vec<u8> {
    let files = files
        .iter()
        .map(|(p, len)| {
            d(vec![
                ("length", OwnedValue::Int(*len)),
                ("path", OwnedValue::List(p.split('/').map(b).collect())),
            ])
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", b(name)),
        ("piece length", OwnedValue::Int(1 << 16)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

const GB: i64 = 1 << 30;

#[test]
fn enrichment_fields_are_searchable_once_enriched() {
    let movie = "The.Dark.Knight.2008.2160p.UHD.BluRay.x265.HDR.DV.Atmos-NTb";
    let show = "Show.Name.S02.1080p.WEB-DL.FRENCH-GRP";
    let doc = "a8f3x";
    let lure = "Free.Movie.2021.1080p";
    let mut store = store_with(&[
        sized(
            movie,
            &[
                (
                    "The.Dark.Knight.2008.2160p.UHD.BluRay.x265-NTb.mkv",
                    40 * GB,
                ),
                ("The.Dark.Knight.2008.2160p.UHD.BluRay.x265-NTb.nfo", 5_000),
            ],
        ),
        sized(
            show,
            &[
                ("Show.Name.S02E01.1080p.mkv", GB),
                ("Show.Name.S02E02.1080p.mkv", GB),
                ("Show.Name.S02E03.1080p.mkv", GB),
                ("Show.Name.S02.srt", 50_000),
            ],
        ),
        sized(
            doc,
            &[(
                "Some Documentary 2019/Some.Documentary.2019.720p.mkv",
                2 * GB,
            )],
        ),
        sized(lure, &[("Free.Movie.2021.1080p.mp4.exe", 2_000_000)]),
    ]);
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 100).unwrap();
    w.commit().unwrap();
    // Not enriched yet: no facets, and every junk score reads 0.
    assert!(names(&index, "res:2160p").is_empty());
    assert_eq!(names(&index, "junk:0").len(), 4);

    // The writer's backfill enriches them and logs them for reindexing.
    let (_, n) = lodestar_pipeline::enrich::enrich_stored(&mut store, 0, 100)
        .unwrap()
        .unwrap();
    assert_eq!(n, 4);
    assert_eq!(w.catch_up(&mut store, 100).unwrap(), 4);
    w.commit().unwrap();
    assert_eq!(index.num_docs(), 4);
    // An index built after the backfill reads the enrichment directly
    // and doesn't replay the log.
    let rebuilt = SearchIndex::in_memory().unwrap();
    let mut r = rebuilt.writer(15 << 20).unwrap();
    assert_eq!(r.catch_up(&mut store, 100).unwrap(), 4);
    assert_eq!(r.catch_up(&mut store, 100).unwrap(), 0);

    let one = |s: &str| vec![s.to_string()];
    let check = |q: &str, want: &[&str]| {
        let mut want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        want.sort();
        assert_eq!(names(&index, q), want, "{q}");
    };
    for q in [
        "res:2160p",
        "res:4k",
        "codec:x265",
        "hdr:dv audio:atmos",
        "group:NTB",
        "has:nfo",
        "year:2008",
        "year:2000..2010",
        "title:\"dark knight\"",
        "knight type:movie",
    ] {
        assert_eq!(names(&index, q), one(movie), "{q}");
    }
    for q in [
        "s:2",
        "s:1..3 res:1080p",
        "lang:french",
        "type:tv",
        "cat:subtitle",
    ] {
        assert_eq!(names(&index, q), one(show), "{q}");
    }
    check("s:1", &[]);
    // `e:` is the release's own episode; a pack's episodes are its
    // files' (`file:(…)`).
    check("e:2", &[]);
    for q in ["ambiguous:yes", "resolved:files", "title:documentary"] {
        assert_eq!(names(&index, q), one(doc), "{q}");
    }
    check("ambiguous:no", &[movie, show, lure]);
    check("junk:>=50", &[lure]);
    check("junk:<50", &[movie, show, doc]);
    // Shares: by count and by bytes, through the collector (with a word
    // to drive) and in the query (alone).
    check("cat:video=50", &[movie]);
    check("cat:video<=60", &[movie, lure]);
    check("bytes:video>=99", &[movie, show, doc]);
    check("cat:software=0", &[movie, show, doc]);
    check("mkv cat:software=0", &[movie, show, doc]);
    check("mkv bytes:video>=99 cat:video<=80", &[movie, show]);
    check("cat:software", &[lure]);
    check("type:movie,tv -cat:subtitle", &[movie, doc]);
}

fn ids(index: &SearchIndex, q: &str) -> Vec<u64> {
    let node = lodestar_search::parse(q).unwrap();
    let mut ids: Vec<u64> = index
        .search(&index.query(&node, NOW), 50)
        .unwrap()
        .hits
        .into_iter()
        .map(|h| h.id)
        .collect();
    ids.sort();
    ids
}

const MB: i64 = 1 << 20;

fn file_corpus() -> Vec<Vec<u8>> {
    vec![
        // 1: a lossless album with a big and a small track.
        sized(
            "Artist - Album (2019) [FLAC]",
            &[
                ("01 Opening.flac", 60 * MB),
                ("02 Interlude.flac", 20 * MB),
                ("cover.jpg", MB / 2),
            ],
        ),
        // 2: an MP3 album with one big file.
        sized(
            "Artist - Album (2019) [MP3]",
            &[("01 Opening.mp3", 80 * MB), ("02 Interlude.mp3", 8 * MB)],
        ),
        // 3: "dark" and "knight" in different files, not in one name.
        sized(
            "Misc Collection",
            &[
                ("dark matters.mkv", 700 * MB),
                ("knight rider.mkv", 700 * MB),
            ],
        ),
        // 4: both words in one file name.
        sized(
            "Batman Trilogy",
            &[
                ("The Dark Knight (2008).mkv", 30 * GB),
                ("Sample/sample.mkv", 20 * MB),
            ],
        ),
    ]
}

#[test]
fn file_clauses_match_within_one_file() {
    let mut store = store_with(&file_corpus());
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(30 << 20).unwrap();
    assert_eq!(w.catch_up(&mut store, 100).unwrap(), 4);
    w.commit().unwrap();
    assert_eq!(index.num_files(), 9);
    assert_eq!(index.files_watermark().unwrap(), 4);

    // Every inner clause must hold for the same file.
    assert_eq!(ids(&index, "file:(ext:flac size:>50MB)"), [1]);
    assert_eq!(ids(&index, "file:(ext:flac,mp3 size:>50MB)"), [1, 2]);
    assert!(ids(&index, "file:(ext:jpg size:>50MB)").is_empty());
    // Phrases and NEAR within one file name, which the torrent index's
    // paths (no positions) can't tell apart.
    assert_eq!(ids(&index, "file:\"dark knight\""), [4]);
    assert_eq!(ids(&index, "file:(dark NEAR/1 knight)"), [4]);
    assert_eq!(ids(&index, "file:(dark knight)"), [4]);
    assert_eq!(ids(&index, "path:dark path:knight"), [3, 4]);
    // Words match directories too; path: only directories.
    assert_eq!(ids(&index, "file:sample"), [4]);
    assert_eq!(ids(&index, "file:(path:sample ext:mkv)"), [4]);
    // Beside other clauses (checked in the collector), negated, nested
    // and alone (driving the query).
    assert_eq!(ids(&index, "album file:(opening size:>70MB)"), [2]);
    assert_eq!(ids(&index, "album -file:(ext:flac)"), [2]);
    assert_eq!(ids(&index, "batman | file:(ext:mp3)"), [2, 4]);
    assert_eq!(ids(&index, "file:(ext:mkv) -file:(path:sample)"), [3]);
    // Browse order with a file clause.
    let node = lodestar_search::parse("file:(ext:mkv)").unwrap();
    let page = index
        .search_page(
            &index.query(&node, NOW),
            lodestar_search::Sort::Size { desc: true },
            10,
            0,
        )
        .unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.hits[0].id, 4);

    // Matched files are positions in the torrent's file list.
    let node = lodestar_search::parse("album file:(opening | interlude) -x").unwrap();
    assert_eq!(index.matched_files(&node, 1, 10).unwrap(), [0, 1]);
    // Past the limit, the count still counts every match.
    assert_eq!(
        index.matched_files_counted(&node, 1, 1).unwrap(),
        (vec![0], 2)
    );
    assert_eq!(
        index.matched_files_counted(&node, 1, 10).unwrap(),
        (vec![0, 1], 2)
    );
    let node = lodestar_search::parse("file:(ext:flac size:>50MB)").unwrap();
    assert_eq!(index.matched_files(&node, 1, 10).unwrap(), [0]);
    assert!(index.matched_files(&node, 2, 10).unwrap().is_empty());
    assert_eq!(
        index.matched_files_counted(&node, 2, 10).unwrap(),
        (vec![], 0),
        "no match, no count"
    );
    // A whole page at once, with a prefix in a clause (SEARCH-05): the
    // fixed answers below are the check (`matched_files_counted` is this
    // function for one torrent, so the loop only shows the page is
    // split by torrent).
    let node = lodestar_search::parse("file:(open* | interl*)").unwrap();
    let cancel = lodestar_search::CancelToken::new();
    let page = index
        .matched_files_page(&node, &[1, 2, 3], 10, &cancel)
        .unwrap();
    for id in [1, 2, 3] {
        assert_eq!(
            page[&id],
            index.matched_files_counted(&node, id, 10).unwrap(),
            "torrent {id}"
        );
    }
    assert_eq!(page[&1], (vec![0, 1], 2));
    // It runs under the search's token: a stopped search gets no files.
    cancel.cancel();
    assert!(matches!(
        index.matched_files_page(&node, &[1, 2, 3], 10, &cancel),
        Err(lodestar_search::Error::Cancelled)
    ));
}

#[test]
fn an_index_left_behind_catches_up_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = index_dir(dir.path());
    let mut store = store_with(&file_corpus());
    {
        let index = SearchIndex::open(&path).unwrap();
        let mut w = index.writer(30 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
    }
    // As if a crash came between the two commits and the file index lost
    // everything: the torrent index keeps its documents, and the next
    // catch-up fills in the files without adding torrents twice.
    std::fs::remove_dir_all(path.join("files")).unwrap();
    let index = SearchIndex::open(&path).unwrap();
    assert_eq!(
        (index.watermark().unwrap(), index.files_watermark().unwrap()),
        (4, 0)
    );
    // An extension and an exclusion, so the file index answers (a lone
    // `ext:` and a bucketed size are the torrent index's terms,
    // X-search-files-4 and -5).
    assert!(ids(&index, "file:(ext:flac -zzqxnever)").is_empty());
    // A bucket clause on whole codes reads the torrent's own terms, which
    // the torrent index already has (X-search-files-5): it finds the
    // torrent before the file index catches up, with no matched files.
    assert_eq!(ids(&index, "file:(ext:flac size:>1)"), [1]);
    let flac = lodestar_search::parse("file:(ext:flac size:>1)").unwrap();
    assert!(index.matched_files(&flac, 1, 10).unwrap().is_empty());
    let mut w = index.writer(30 << 20).unwrap();
    w.catch_up(&mut store, 100).unwrap();
    w.commit().unwrap();
    assert_eq!(index.num_docs(), 4);
    assert_eq!(index.num_files(), 9);
    assert_eq!(ids(&index, "file:(ext:flac -zzqxnever)"), [1]);
}

/// A lease's stem fallback reuses the exact pass's verified `/…/`
/// clauses (RX-1): a wide pass with no budget left can't replace the
/// exact answer with a partial one.
#[test]
fn a_leases_stem_fallback_keeps_the_exact_passes_regex_matches() {
    let tdk = "The.Dark.Knight.2008.1080p.BluRay.x264-GRP";
    let kotz = "Knights.of.the.Zodiac.2023.1080p.WEB-DL.x264-GRP";
    let mut store = store_with(&[
        sized(tdk, &[("tdk.mkv", 10 * GB)]),
        sized(kotz, &[("kotz.mkv", 3 * GB)]),
    ]);
    lodestar_pipeline::enrich::enrich_stored(&mut store, 0, 100)
        .unwrap()
        .unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 100).unwrap();
    w.commit().unwrap();
    let index = std::sync::Arc::new(index);
    let node = lodestar_search::parse("knights -/zzz/").unwrap();
    // The exact pass verifies; the next seal, the wide pass's, finds the
    // budget spent.
    lodestar_search::regex_verify::stop_at_seal_on_this_thread(Some(1));
    let lease = lodestar_search::Lease::new(
        index,
        &node,
        NOW,
        Sort::Relevance,
        &lodestar_search::CancelToken::new(),
    );
    lodestar_search::regex_verify::stop_at_seal_on_this_thread(None);
    let lease = lease.unwrap();
    assert!(lease.stemmed());
    assert_eq!(lease.total().value, 2);
    assert!(!lease.regex_stopped());
}

#[test]
fn plurals_match_through_the_title_stem_as_a_fallback() {
    let tdk = "The.Dark.Knight.2008.1080p.BluRay.x264-GRP";
    let kotz = "Knights.of.the.Zodiac.2023.1080p.WEB-DL.x264-GRP";
    let mut store = store_with(&[
        sized(tdk, &[("tdk.mkv", 10 * GB)]),
        sized(kotz, &[("kotz.mkv", 3 * GB)]),
        sized(
            "Toy.Story.1995.1080p.BluRay.x264-GRP",
            &[("ts.mkv", 4 * GB)],
        ),
        sized(
            "Ghost.Stories.2017.720p.BluRay.x264-GRP",
            &[("gs.mkv", 2 * GB)],
        ),
        // The word only in a file name: the stem tier reads titles only.
        sized("Misc Stuff", &[("knight notes.txt", 10_000)]),
    ]);
    lodestar_pipeline::enrich::enrich_stored(&mut store, 0, 100)
        .unwrap()
        .unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 100).unwrap();
    w.commit().unwrap();
    let ranked = |q: &str| {
        let node = lodestar_search::parse(q).unwrap();
        let (r, stemmed) = index
            .search_with_fallback(&node, NOW, Sort::Relevance, 50, 0)
            .unwrap();
        (index.names(&r.hits).unwrap(), stemmed)
    };

    // The plain query is exact.
    assert_eq!(names(&index, "knights"), [kotz]);
    // Few exact matches: plural ↔ singular, both ways, exact first.
    assert_eq!(ranked("knights"), (vec![kotz.into(), tdk.into()], true));
    assert_eq!(
        ranked("knight"),
        (vec![tdk.into(), "Misc Stuff".into(), kotz.into()], true)
    );
    let (stories, _) = ranked("stories");
    assert_eq!(stories.len(), 2);
    assert!(stories[0].starts_with("Ghost.Stories"));
    // Every word must still match: by its exact form anywhere, or by
    // its stem in the title.
    assert_eq!(ranked("dark knights"), (vec![tdk.into()], true));
    assert_eq!(ranked("knights 1995"), (vec![], false));
    // title: takes stems too; phrases and other fields don't, and a
    // tier that finds nothing more isn't used.
    assert_eq!(ranked("title:knights").0.len(), 2);
    assert_eq!(ranked("\"dark knights\""), (vec![], false));
    assert_eq!(ranked("name:knights"), (vec![kotz.into()], false));
    assert_eq!(ranked("zzzz | knights").0.len(), 2);
    // Negated words stay exact: the tier widens, never excludes more.
    assert_eq!(ranked("1080p -knights").0.len(), 2);

    // With enough exact matches there's no fallback.
    let more: Vec<Vec<u8>> = (0..lodestar_search::STEM_FALLBACK_BELOW)
        .map(|i| sized(&format!("Knights.Collection.Part.{i}"), &[("k.mkv", GB)]))
        .collect();
    add(&mut store, &more);
    lodestar_pipeline::enrich::enrich_stored(&mut store, 0, 100)
        .unwrap()
        .unwrap();
    w.catch_up(&mut store, 100).unwrap();
    w.commit().unwrap();
    let (hits, stemmed) = ranked("knights");
    assert!(!stemmed);
    assert!(!hits.contains(&tdk.to_string()));
}

#[test]
fn hidden_torrents_stay_out_unless_asked_for() {
    use lodestar_store::flags;
    let shown = torrent("Open Day", &["a.mkv"]);
    let hidden = torrent("Hidden Day", &["b.mkv"]);
    let infos = [Info::parse(&shown).unwrap(), Info::parse(&hidden).unwrap()];
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let new = |i: usize, extra_flags: i64| NewTorrent {
        info: &infos[i],
        raw_info: None,
        discovered_at: 1_700_000_000,
        metadata_at: 1_700_000_001,
        extra_flags,
        source: SourceId::new(0).unwrap(),
    };
    store
        .insert(&[new(0, 0), new(1, flags::HIDDEN | flags::DEMOTED)])
        .unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 10).unwrap();
    w.commit().unwrap();
    let visible = |q: &str| {
        let ast = lodestar_search::parse(q).unwrap().without_hidden();
        let hits = index.search(&index.query(&ast, NOW), 50).unwrap().hits;
        let mut n = index.names(&hits).unwrap();
        n.sort();
        n
    };
    assert_eq!(visible("day"), vec!["Open Day".to_string()]);
    assert_eq!(visible(""), vec!["Open Day".to_string()]);
    assert_eq!(visible("day hidden:yes"), vec!["Hidden Day".to_string()]);
    assert_eq!(
        names(&index, "day demoted:yes"),
        vec!["Hidden Day".to_string()]
    );
    assert_eq!(names(&index, "day").len(), 2);
}

#[test]
fn matching_ids_share_one_limit_across_segments() {
    use lodestar_search::parse;
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    // Three commits, so three segments of two matching torrents each.
    for batch in 0..3 {
        add(
            &mut store,
            &[
                torrent(&format!("match {batch}a"), &["x"]),
                torrent(&format!("match {batch}b"), &["x"]),
                torrent(&format!("other {batch}"), &["x"]),
            ],
        );
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
    }
    let q = index.query(&parse("match").unwrap(), NOW);
    let (all, over) = index.matching_ids(&q, 100).unwrap();
    assert_eq!((all.len(), over), (6, false));
    let (some, over) = index.matching_ids(&q, 3).unwrap();
    assert_eq!((some.len(), over), (3, true), "3 in total, not per segment");
    let (exact, over) = index.matching_ids(&q, 6).unwrap();
    assert_eq!((exact.len(), over), (6, false));
}

/// B4b: the Adult count `catch_up_counted` reports for the "N new"
/// banner is exactly what `type:adult` finds, and re-indexing (a later
/// enrichment) adds to neither count.
#[test]
fn the_adult_count_matches_what_type_adult_finds() {
    let adult = |n: &str| torrent(&format!("{n}.XXX.1080p"), &["scene.mp4"]);
    let other = |n: &str| torrent(&format!("{n}.2019.1080p"), &["movie.mkv"]);
    let mut store = store_with(&[
        other("Big.Movie"),
        adult("Studio.Scene"),
        other("Other.Movie"),
        adult("Another.Clip"),
        other("Third.Movie"),
    ]);
    let (_, n) = lodestar_pipeline::enrich::enrich_stored(&mut store, 0, 100)
        .unwrap()
        .unwrap();
    assert_eq!(n, 5);
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    let c = w.catch_up_counted(&mut store, 100).unwrap();
    w.commit().unwrap();
    assert_eq!((c.added, c.adult_added), (5, 2));
    assert_eq!(names(&index, "type:adult").len(), c.adult_added);
    assert_eq!(names(&index, "-type:adult").len(), c.added - c.adult_added);

    // Not enriched yet: not Adult in the index either, so not counted.
    add(&mut store, &[adult("Fresh.Clip"), other("Fresh.Movie")]);
    let c = w.catch_up_counted(&mut store, 100).unwrap();
    w.commit().unwrap();
    assert_eq!((c.added, c.adult_added), (2, 0));
    assert_eq!(names(&index, "type:adult").len(), 2);
    // Enriched later: re-indexed, so neither count moves, though search
    // now finds it as Adult.
    lodestar_pipeline::enrich::enrich_stored(&mut store, 5, 100)
        .unwrap()
        .unwrap();
    let c = w.catch_up_counted(&mut store, 100).unwrap();
    w.commit().unwrap();
    assert_eq!((c.added, c.adult_added, c.replayed), (0, 0, 2));
    assert_eq!(names(&index, "type:adult").len(), 3);
}

// The population contract (SB-6): a tracked field an index was built
// without is backfilled, resumably, and reported truthfully meanwhile.

mod population {
    use super::*;
    use lodestar_search::files::{FileFields, file_docs};
    use lodestar_search::tokenizer::{NAME_TOKENIZER, NameTokenizer};
    use lodestar_search::{Availability, Generations};
    use std::path::Path;
    use tantivy::TantivyDocument;
    use tantivy::collector::Count;
    use tantivy::query::{AllQuery, TermQuery};
    use tantivy::schema::IndexRecordOption;

    const HEAP: usize = 15 << 20;

    fn movie(i: usize) -> Vec<u8> {
        torrent(
            &format!("Backfill.Movie.{i}.2010"),
            &[&format!("movie{i}.mkv")],
        )
    }

    /// A store of `n` single-movie torrents and a complete on-disk index
    /// of it under `root`.
    fn indexed(root: &Path, n: usize) -> Store {
        let mut store = Store::open(root.join("s.db"), StoreConfig::default()).unwrap();
        add(&mut store, &(0..n).map(movie).collect::<Vec<_>>());
        let index = SearchIndex::open(&index_dir(root)).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
        store
    }

    /// Rewrites the file index under `dir` as a build from before the
    /// file fields' producer would have left it: no document has
    /// `category` or `pieces_root`, and its payload's population part is
    /// `pop` (`None`: no part at all, as before SB-6).
    fn unpopulate_files(dir: &Path, store: &mut Store, pop: Option<&str>) {
        let files = dir.join("files");
        let index = tantivy::Index::open_in_dir(&files).unwrap();
        index
            .tokenizers()
            .register(NAME_TOKENIZER, NameTokenizer::default());
        let payload = index.load_metas().unwrap().payload.unwrap();
        let watermarks = payload.split(";pop:").next().unwrap().to_owned();
        let f: FileFields = lodestar_search::files::schema().1;
        let mut w = index.writer::<TantivyDocument>(HEAP).unwrap();
        w.delete_all_documents().unwrap();
        for id in store.ids_after(0, 100_000).unwrap() {
            let row = store.torrent(id).unwrap().unwrap();
            let tree = store.files(id).unwrap().unwrap();
            let layout = lodestar_store::hold_sig::layout(row.piece_len, row.flags);
            for d in file_docs(id as u64, &tree, layout) {
                let mut stripped = TantivyDocument::new();
                for (field, v) in d.to_document(&f).field_values() {
                    if field != f.category && field != f.pieces_root {
                        stripped.add_field_value(field, v);
                    }
                }
                w.add_document(stripped).unwrap();
            }
        }
        let mut prepared = w.prepare_commit().unwrap();
        prepared.set_payload(&match pop {
            Some(p) => format!("{watermarks};pop:{p}"),
            None => watermarks,
        });
        prepared.commit().unwrap();
    }

    /// File documents on disk under `dir`, in all and with `category:
    /// video` (every file here is an `.mkv`).
    fn file_counts(dir: &Path) -> (usize, usize) {
        let index = tantivy::Index::open_in_dir(dir.join("files")).unwrap();
        let searcher = index.reader().unwrap().searcher();
        let field = index.schema().get_field("category").unwrap();
        let video = TermQuery::new(
            tantivy::Term::from_field_text(field, "video"),
            IndexRecordOption::Basic,
        );
        (
            searcher.search(&AllQuery, &Count).unwrap(),
            searcher.search(&video, &Count).unwrap(),
        )
    }

    fn backfilling(done: i64, upto: i64) -> Availability {
        Availability::Backfilling { done, upto }
    }

    #[test]
    fn a_fresh_index_reports_fields_without_a_producer_and_nothing_else() {
        let mut store = store_with(&[movie(0)]);
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(&mut store, 10).unwrap();
        w.commit().unwrap();
        let un: Vec<(String, Availability)> = index
            .unpopulated()
            .into_iter()
            .map(|f| (f.field, f.availability))
            .collect();
        // RX-1 shipped the last field without a producer (`name_trigram`).
        assert_eq!(un, []);
        assert_eq!(index.availability("file.category"), Availability::Ready);
        assert_eq!(index.availability("file.pieces_root"), Availability::Ready);
        assert_eq!(index.availability("name"), Availability::Ready);
        // Only a complete field may be prefiltered on.
        assert!(index.availability("file.category").complete());
        assert!(index.availability("name_trigram").complete());
        assert!(index.availability("name").complete());
        let without = SearchIndex::in_memory()
            .unwrap()
            .with_generations(Generations::current().with("name_trigram", 0))
            .unwrap();
        let none = |f: &str| (f.to_owned(), Availability::NoProducer);
        let un: Vec<(String, Availability)> = without
            .unpopulated()
            .into_iter()
            .map(|f| (f.field, f.availability))
            .collect();
        assert_eq!(un, [none("name_trigram")]);
        assert!(!without.availability("name_trigram").complete());
    }

    #[test]
    fn a_backfill_restarted_mid_run_resumes_from_its_last_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = index_dir(tmp.path());
        let mut store = indexed(tmp.path(), 60);
        unpopulate_files(
            &dir,
            &mut store,
            Some("file.category=0,file.pieces_root=0,file.size_bucket=1"),
        );
        assert_eq!(file_counts(&dir), (60, 0));

        // The producer has shipped (generation 1 in this build): the
        // index holds 60 torrents built without it.
        let index = SearchIndex::open(&dir).unwrap();
        assert_eq!(index.availability("file.category"), backfilling(0, 60));
        assert_eq!(index.availability("file.size_bucket"), Availability::Ready);
        assert!(!index.availability("file.category").complete());
        let mut w = index.writer(HEAP).unwrap();
        // Nothing new to index, so the step's whole budget backfills.
        let c = w.catch_up_counted(&mut store, 25).unwrap();
        assert_eq!((c.added, c.replayed, c.backfilled), (0, 0, 25));
        w.commit().unwrap();
        assert_eq!(index.availability("file.category"), backfilling(25, 60));
        assert_eq!(file_counts(&dir), (60, 25));
        // More, but a crash before the commit loses it.
        assert_eq!(w.catch_up_counted(&mut store, 25).unwrap().backfilled, 25);
        drop(w);
        drop(index);

        let index = SearchIndex::open(&dir).unwrap();
        assert_eq!(
            index.availability("file.category"),
            backfilling(25, 60),
            "resumed from the commit"
        );
        let mut w = index.writer(HEAP).unwrap();
        let mut steps = 0;
        while index.availability("file.category") != Availability::Ready {
            assert!(steps < 10, "the backfill never finished");
            w.catch_up(&mut store, 10).unwrap();
            w.commit().unwrap();
            steps += 1;
        }
        assert_eq!(steps, 4, "35 left in steps of 10");
        assert_eq!(index.availability("file.pieces_root"), Availability::Ready);
        assert!(index.availability("file.category").complete());
        // Every file once, every one with its category.
        assert_eq!(file_counts(&dir), (60, 60));
        assert_eq!(index.num_files(), 60);
        // Nothing left to do, and nothing done twice.
        assert_eq!(w.catch_up_counted(&mut store, 10).unwrap().backfilled, 0);
        drop(w);
        drop(index);
        let index = SearchIndex::open(&dir).unwrap();
        assert!(
            index
                .unpopulated()
                .iter()
                .all(|f| !f.field.starts_with("file."))
        );
    }

    #[test]
    fn deletes_changes_and_new_torrents_during_a_backfill_are_honoured() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = index_dir(tmp.path());
        let mut store = indexed(tmp.path(), 40);
        unpopulate_files(
            &dir,
            &mut store,
            Some("file.category=0,file.pieces_root=0,file.size_bucket=1"),
        );
        let index = SearchIndex::open(&dir).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(&mut store, 10).unwrap();
        w.commit().unwrap();
        assert_eq!(index.availability("file.category"), backfilling(10, 40));

        // While it runs: one torrent already walked and one not yet are
        // deleted (as a filter holding them back after storage does),
        // torrents are enriched (each logged for reindexing), and new
        // torrents arrive past the walk's end.
        let hash = |id: i64| store.torrent(id).unwrap().unwrap().info_hash.0;
        let gone = [hash(5), hash(30)];
        assert_eq!(store.delete_torrents(&gone).unwrap(), [5, 30]);
        lodestar_pipeline::enrich::enrich_stored(&mut store, 0, 1000)
            .unwrap()
            .unwrap();
        add(&mut store, &(40..45).map(movie).collect::<Vec<_>>());

        let mut steps = 0;
        while index.availability("file.category") != Availability::Ready {
            assert!(steps < 20, "the backfill never finished");
            w.catch_up(&mut store, 10).unwrap();
            w.commit().unwrap();
            steps += 1;
        }
        // The walk ends where it started (40); new torrents are indexed
        // whole, deleted ones are gone from both indexes, and nothing is
        // there twice.
        while w.catch_up(&mut store, 10).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(index.num_docs(), 43);
        assert_eq!(file_counts(&dir), (43, 43));
        for i in [5, 30] {
            assert!(names(&index, &format!("backfill movie {}", i - 1)).is_empty());
        }
        assert_eq!(names(&index, "backfill movie 44").len(), 1);
        assert_eq!(names(&index, "backfill movie 6").len(), 1);
        // Enriched while it ran (the 38 left of the first 40), and
        // replayed from the log.
        assert_eq!(names(&index, "type:movie").len(), 38);
    }

    #[test]
    fn an_index_from_before_population_tracking_backfills_every_produced_field() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = index_dir(tmp.path());
        let mut store = indexed(tmp.path(), 12);
        unpopulate_files(&dir, &mut store, None);
        let index = SearchIndex::open(&dir).unwrap();
        for f in ["file.category", "file.pieces_root", "file.size_bucket"] {
            assert_eq!(index.availability(f), backfilling(0, 12), "{f}");
        }
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 5).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(index.availability("file.size_bucket"), Availability::Ready);
        assert_eq!(file_counts(&dir), (12, 12));
    }

    #[test]
    fn a_producer_bump_on_a_complete_index_walks_it_again() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = index_dir(tmp.path());
        let mut store = indexed(tmp.path(), 8);
        let next = Generations::current().get("name_trigram").unwrap() + 1;
        let shipped = Generations::current().with("name_trigram", next);
        let index = SearchIndex::open(&dir)
            .unwrap()
            .with_generations(shipped.clone())
            .unwrap();
        assert_eq!(index.availability("name_trigram"), backfilling(0, 8));
        assert_eq!(index.availability("payload_sig"), Availability::Ready);
        let mut w = index.writer(HEAP).unwrap();
        let c = w.catch_up_counted(&mut store, 100).unwrap();
        assert_eq!(c.backfilled, 8);
        w.commit().unwrap();
        assert_eq!(index.availability("name_trigram"), Availability::Ready);
        assert_eq!(index.num_docs(), 8, "replaced, not duplicated");
        drop(w);
        drop(index);
        // Recorded: the same build reopening has nothing to do, and a
        // build without the producer reports it as such.
        let index = SearchIndex::open(&dir)
            .unwrap()
            .with_generations(shipped)
            .unwrap();
        assert_eq!(index.availability("name_trigram"), Availability::Ready);
        let index = SearchIndex::open(&dir)
            .unwrap()
            .with_generations(Generations::current().with("name_trigram", 0))
            .unwrap();
        assert_eq!(index.availability("name_trigram"), Availability::NoProducer);
    }
}

/// SEARCH-03: a stored row this build can't read never stalls the
/// indexer. A file list it refuses (an unknown codec) only loses that
/// torrent its files; a torrent row that doesn't decode is passed by.
/// Either way the watermark moves on, and every torrent after it is
/// searchable, on a first build, on a replay, on the live indexer and on
/// a blue/green rebuild alike.
#[test]
fn an_unreadable_torrent_never_stalls_the_index() {
    use lodestar_search::{IndexVersion, LiveConfig, LiveIndexer, Rebuild};
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.db");
    let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
    add(
        &mut writer,
        &[
            torrent("alpha", &["a.bin"]),
            torrent("bravo", &["b.bin"]),
            torrent("charlie", &["c.bin"]),
            torrent("delta", &["d.bin"]),
        ],
    );
    // Enriched first: a torrent whose file list is refused is indexed by
    // name only once it has an enrichment record.
    lodestar_pipeline::enrich::enrich_stored(&mut writer, 0, 100)
        .unwrap()
        .unwrap();
    let c = writer.connection();
    // Bravo's file list in a codec this build doesn't know (one a newer
    // build wrote before a downgrade).
    c.execute(
        "UPDATE torrent_files SET codec = 99 WHERE torrent_id = 2",
        [],
    )
    .unwrap();
    // Charlie's row names an encoding without the raw name it decodes.
    c.execute(
        "UPDATE torrents SET name_raw = NULL, name_enc = 3 WHERE id = 3",
        [],
    )
    .unwrap();
    let expect = |index: &SearchIndex| {
        assert_eq!(names(index, "alpha"), vec!["alpha".to_string()]);
        assert_eq!(names(index, "bravo"), vec!["bravo".to_string()]);
        assert!(names(index, "charlie").is_empty());
        assert_eq!(names(index, "delta"), vec!["delta".to_string()]);
        // Bravo has no files to match (nor charlie); the others' do.
        assert_eq!(
            names(index, "file:(ext:bin)"),
            vec!["alpha".to_string(), "delta".to_string()]
        );
    };

    // A first build, then a replay of both bad rows.
    let mut reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let index = SearchIndex::open(&dir.path().join("first")).unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    // One at a time: a skipped id adds nothing, so step by the watermark.
    while w.last_id() < 4 {
        w.catch_up(&mut reader, 1).unwrap();
    }
    writer
        .connection()
        .execute("INSERT INTO reindex_log (torrent_id) VALUES (2), (3)", [])
        .unwrap();
    while w.catch_up(&mut reader, 10).unwrap() > 0 {}
    w.commit().unwrap();
    expect(&index);
    drop(w);

    // A rebuild reaches its snapshot and finishes.
    let root = dir.path().join("rebuild");
    let mut build = Rebuild::open(&root, IndexVersion::CURRENT, 15 << 20).unwrap();
    while !build.reached(4, reader.reindex_head().unwrap()) {
        build.step(&mut reader, 1).unwrap();
    }
    let built = SearchIndex::open(&build.finish().unwrap()).unwrap();
    expect(&built);

    // The live indexer follows past them with no error.
    let live_index = SearchIndex::open(&index_dir(&dir.path().join("live"))).unwrap();
    let live = LiveIndexer::spawn(
        live_index.clone(),
        Store::open_reader(&db, StoreConfig::default()).unwrap(),
        LiveConfig {
            heap_bytes: 15 << 20,
            poll: Duration::from_millis(20),
            commit_every: Duration::from_millis(50),
            batch: 1,
            ..LiveConfig::default()
        },
    )
    .unwrap();
    let stats = live.stats();
    let start = Instant::now();
    while live_index.watermark().unwrap() < 4 {
        let errors = stats.errors.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the live indexer stalled at {} with {errors} errors: {:?}",
            live_index.watermark().unwrap(),
            stats.last_error.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    live.stop().unwrap();
    assert_eq!(stats.errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    expect(&live_index);
}

/// SEARCH-03 fails closed on the `type:` tag that hides adult content
/// (B17's `-type:adult`): a torrent whose file list is refused is
/// indexed by name only with a readable enrichment record, and one whose
/// enrichment can't be read isn't indexed at all.
#[test]
fn an_unreadable_torrent_is_never_indexed_without_its_type_tag() {
    let adult = |n: &str| torrent(&format!("{n}.XXX.1080p"), &["scene.mp4"]);
    let mut store = store_with(&[
        torrent("Big.Movie.2019.1080p", &["movie.mkv"]),
        adult("Studio.Scene"),
        adult("Other.Clip"),
    ]);
    lodestar_pipeline::enrich::enrich_stored(&mut store, 0, 100)
        .unwrap()
        .unwrap();
    // Found after the enrichment pass: never enriched.
    add(&mut store, &[adult("Fresh.Clip")]);
    let c = store.connection();
    // Studio.Scene (enriched) and Fresh.Clip (not) lose their file lists.
    c.execute(
        "UPDATE torrent_files SET codec = 99 WHERE torrent_id IN (2, 4)",
        [],
    )
    .unwrap();
    // Other.Clip's enrichment doesn't decode.
    c.execute("UPDATE torrents SET junk_score = 999 WHERE id = 3", [])
        .unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    while w.catch_up(&mut store, 1).unwrap() > 0 {}
    w.commit().unwrap();
    assert_eq!(w.last_id(), 4, "every id is passed");
    assert_eq!(
        names(&index, "type:adult"),
        vec!["Studio.Scene.XXX.1080p".to_string()],
        "indexed by name, with its tag"
    );
    assert_eq!(
        names(&index, "-type:adult"),
        vec!["Big.Movie.2019.1080p".to_string()],
        "nothing untagged slips past the adult filter"
    );
}

/// SEARCH-04: a name stored decomposed (as macOS file names often are) is
/// found by the composed query an input method types, and the other way
/// round.
#[test]
fn a_decomposed_name_is_found_by_its_composed_query() {
    use unicode_normalization::UnicodeNormalization;
    let nfd: String = "機動戦士ガンダム.1979".nfd().collect();
    let jamo: String = "한국어.드라마".nfd().collect();
    let mut store = store_with(&[
        torrent(&nfd, &["a.mkv"]),
        torrent(&jamo, &["b.mkv"]),
        torrent("ｶﾞﾝﾀﾞﾑ.SEED", &["c.mkv"]),
    ]);
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    while w.catch_up(&mut store, 100).unwrap() > 0 {}
    w.commit().unwrap();
    assert_eq!(names(&index, "ガンダム").len(), 2, "NFD and half-width");
    assert_eq!(names(&index, "드라마"), vec![jamo.clone()]);
    let typed_nfd: String = "드라마".nfd().collect();
    assert_eq!(names(&index, &typed_nfd), vec![jamo]);
}
