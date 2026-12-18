//! `reindex-replay` (X-reindex-dedupe): how many `reindex_log` entries
//! each torrent gets from an import-style merge and an enrichment pass,
//! how close a torrent's entries sit in the log, and how long the live
//! indexer's catch-up takes to replay them.
//!
//! It stores, enriches and indexes N synthetic torrents, then imports N
//! more (and merges a new source into every tenth stored one) and runs
//! the enrichment pass the new ones get, without the index following,
//! and keeps that state as a snapshot. Each run catches up a copy of
//! the snapshot the way the live indexer does (steps of 1,000, a commit
//! every 5,000 documents) and reports the time.
//!
//! ```sh
//! cargo run --release -p lodestar-bench --example reindex-replay -- 1000000 /tmp/replay
//! ```

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use lodestar_bench::synth::Generator;
use lodestar_metainfo::Info;
use lodestar_search::SearchIndex;
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig, Touch, WriteBatch};

/// The live indexer's step and commit size (`LiveConfig::default`).
const STEP: usize = 1000;
const COMMIT_DOCS: usize = 5000;
const HEAP: usize = 256 << 20;

/// Stores `n` synthetic torrents found by `source`, in batches of 1,000.
fn insert(store: &mut Store, generator: &mut Generator, source: SourceId, n: u64) {
    let mut batch = Vec::new();
    let mut added = 0;
    while added < n {
        let t = generator.next_torrent();
        let Ok(info) = Info::parse(&t.info) else {
            continue;
        };
        batch.push((info, t.discovered_at));
        added += 1;
        if batch.len() == 1000 || added == n {
            let rows: Vec<NewTorrent> = batch
                .iter()
                .map(|(info, at)| NewTorrent {
                    info,
                    raw_info: None,
                    discovered_at: *at,
                    metadata_at: *at,
                    extra_flags: 0,
                    source,
                })
                .collect();
            store.insert(&rows).unwrap();
            batch.clear();
        }
    }
}

fn enrich_all(store: &mut Store) {
    while lodestar_pipeline::enrich::enrich_stored(store, 0, 5000)
        .unwrap()
        .is_some()
    {}
}

/// A store whose first `n` torrents are enriched and indexed, then an
/// import of `n` more: new torrents, and a merge into every tenth stored
/// one (a new source bit), then the enrichment pass the new ones get.
/// The index hasn't followed any of it yet.
fn build(dir: &Path, n: u64) {
    std::fs::create_dir_all(dir).unwrap();
    let mut store = Store::open(dir.join("s.db"), StoreConfig::default()).unwrap();
    // The first source registered gets id 0: the crawler's, before the
    // import's.
    let dht = store.register_source("dht", "1", 1).unwrap();
    let import = store.register_source("import", "1", 1).unwrap();
    let mut generator = Generator::new(7);
    let started = Instant::now();
    insert(&mut store, &mut generator, dht, n);
    enrich_all(&mut store);
    let index = SearchIndex::open(&dir.join("index")).unwrap();
    let mut w = index.writer(HEAP).unwrap();
    while w.catch_up(&mut store, 100_000).unwrap() > 0 {}
    w.commit().unwrap();
    w.finish().unwrap();
    eprintln!(
        "stored, enriched and indexed {n} in {:.0} s",
        started.elapsed().as_secs_f64()
    );
    let head = store.reindex_head().unwrap();

    let started = Instant::now();
    let mut after = 0;
    loop {
        let ids = store.ids_after(after, 10_000).unwrap();
        let Some(&last) = ids.last() else { break };
        let touches: Vec<Touch> = ids
            .iter()
            .filter(|&&id| id % 10 == 0)
            .map(|&id| Touch {
                hash: store.torrent(id).unwrap().unwrap().info_hash,
                sources: 1u64 << import.get(),
                at: 2_000_000_000,
                public: false,
            })
            .collect();
        store
            .write(&WriteBatch {
                touches: &touches,
                ..WriteBatch::default()
            })
            .unwrap();
        after = last;
    }
    let merged = store.reindex_head().unwrap() - head;
    insert(&mut store, &mut generator, import, n);
    enrich_all(&mut store);
    eprintln!(
        "imported {n} new, merged {merged}, enriched in {:.0} s; log head {}",
        started.elapsed().as_secs_f64(),
        store.reindex_head().unwrap()
    );
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).unwrap();
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let n: u64 = args.next().map_or(1_000_000, |a| a.parse().unwrap());
    let root = std::path::PathBuf::from(args.next().unwrap_or_else(|| "/tmp/replay".into()));
    let snapshot = root.join(format!("snapshot-{n}"));
    if !snapshot.join("done").exists() {
        let _ = std::fs::remove_dir_all(&snapshot);
        build(&snapshot, n);
        std::fs::write(snapshot.join("done"), b"").unwrap();
    }

    // The log the index still has to replay, in order.
    let store = Store::open_reader(snapshot.join("s.db"), StoreConfig::default()).unwrap();
    let index = SearchIndex::open(&snapshot.join("index")).unwrap();
    let from = index.reindex_watermark().unwrap();
    let indexed_to = index.watermark().unwrap();
    drop(index);
    let mut log = Vec::new();
    let mut after = from;
    loop {
        let rows = store.reindex_after(after, 100_000).unwrap();
        let Some(&(last, _)) = rows.last() else { break };
        log.extend(rows.into_iter().map(|(_, id)| id));
        after = last;
    }
    drop(store);
    let entries = log.len();
    let mut per_id: HashMap<i64, u32> = HashMap::new();
    for &id in &log {
        *per_id.entry(id).or_default() += 1;
    }
    // Entries whose torrent comes up again later in the same step of
    // `STEP`, or within `window` entries: what a per-step or a
    // look-ahead dedupe would skip.
    let repeats_within = |window: usize| {
        let mut next: HashMap<i64, usize> = HashMap::new();
        let mut skipped = 0usize;
        for (i, &id) in log.iter().enumerate().rev() {
            if next.get(&id).is_some_and(|&j| j - i <= window) {
                skipped += 1;
            }
            next.insert(id, i);
        }
        skipped
    };
    let in_step = {
        let mut skipped = 0;
        for chunk in log.chunks(STEP) {
            let mut seen = std::collections::HashSet::new();
            for &id in chunk.iter().rev() {
                if !seen.insert(id) {
                    skipped += 1;
                }
            }
        }
        skipped
    };
    println!(
        "entries {entries}, distinct ids {}, entries per id {:.2}",
        per_id.len(),
        entries as f64 / per_id.len().max(1) as f64
    );
    println!("repeats within one step of {STEP}: {in_step}");
    println!(
        "entries for torrents the catch-up adds itself (above id {indexed_to}): {}",
        log.iter().filter(|&&id| id > indexed_to).count()
    );
    for window in [STEP, 10_000, 100_000, 1_000_000] {
        println!(
            "repeats within {window} entries: {}",
            repeats_within(window)
        );
    }

    // The replay, from a copy.
    let work = root.join(format!("work-{n}"));
    let _ = std::fs::remove_dir_all(&work);
    copy_dir(&snapshot, &work);
    let mut store = Store::open_reader(work.join("s.db"), StoreConfig::default()).unwrap();
    let index = SearchIndex::open(&work.join("index")).unwrap();
    let mut w = index.writer(HEAP).unwrap();
    let started = Instant::now();
    let (mut replayed, mut added, mut covered) = (0, 0, 0);
    loop {
        let c = w.catch_up_counted(&mut store, STEP).unwrap();
        replayed += c.replayed;
        added += c.added;
        covered += c.covered;
        if w.pending() >= COMMIT_DOCS {
            w.commit().unwrap();
        }
        if c.added + c.replayed + c.backfilled + c.passed == 0 {
            break;
        }
    }
    w.commit().unwrap();
    w.finish().unwrap();
    println!(
        "caught up: {added} added, {replayed} entries replayed ({covered} covered by the adds), in {:.1} s",
        started.elapsed().as_secs_f64()
    );
    let _ = std::fs::remove_dir_all(&work);
}
