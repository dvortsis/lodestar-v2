//! `mem-rebuild` (X-rebuild-scale): the search rebuild's memory, by phase
//! and by allocation site, on a copy of a real data folder.
//!
//! It opens the store (migrating it, as `serve` does), then
//! `Serving::open_or_rebuild` with the server's settings (`search.heap_mib`
//! 256), and samples until the swap. With nothing else in the process,
//! what it holds is the search crate's: the old index serving, the
//! rebuild's writers and its follow, and the swap.
//!
//! Measure anonymous memory with the release build's allocator: the
//! `mimalloc-override` feature (or a musl build). In a plain glibc build
//! SQLite allocates from glibc's per-thread arenas, which over-report by
//! hundreds of MB (`docs/decisions/2026-12-18-X-rebuild-scale-mem.md`).
//!
//! ```sh
//! # anonymous memory with the allocator `serve` uses:
//! cargo run --release -p lodestar-bench --features mimalloc-override --example mem-rebuild -- DATA_DIR
//! # dhat: the heap's peak and what held it (writes dhat-heap.json):
//! cargo run --release -p lodestar-bench --features dhat-heap --example mem-rebuild -- DATA_DIR
//! ```
//!
//! `REPLAY=N` logs a `reindex_log` entry for every torrent, N a second,
//! from a second connection while the rebuild runs: what the server's
//! enrichment does, which the build replays.
//!
//! `STOP_AT=N` stops the rebuild once N torrents are built and exits
//! cleanly (dhat writes its profile then): dhat runs about a tenth as
//! fast.
//!
//! `SEARCH=N` runs N threads of searches back to back while the rebuild
//! runs: G-rebuild-10M's mix (keyword, rare, common, field and file
//! queries from the store's own names), on whichever index serves.
//!
//! `DATA_DIR` is a copy: the rebuild writes its new index there. It prints
//! one CSV row a second: seconds, phase, done, total, replayed, the
//! measure (`Anonymous` from smaps_rollup, or dhat's current bytes) and,
//! under dhat, its peak so far.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use lodestar_search::{LiveConfig, Serving, ServingConfig, Sort, parse};
use lodestar_store::{Store, StoreConfig};

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[cfg(not(feature = "dhat-heap"))]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// `Anonymous` from smaps_rollup, in bytes (0 off Linux).
fn anon() -> u64 {
    std::fs::read_to_string("/proc/self/smaps_rollup")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Anonymous:"))
                .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        })
        .map_or(0, |kb| kb * 1024)
}

#[cfg(feature = "dhat-heap")]
fn measure() -> (u64, u64) {
    let s = dhat::HeapStats::get();
    (s.curr_bytes as u64, s.max_bytes as u64)
}

#[cfg(not(feature = "dhat-heap"))]
fn measure() -> (u64, u64) {
    (anon(), 0)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "dhat-heap")]
    let _profiler = dhat::Profiler::new_heap();

    let dir = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("usage: mem-rebuild DATA_DIR")?,
    );
    let db = dir.join("lodestar.db");
    let heap_mib: usize = std::env::var("HEAP_MIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256);
    // The store's migrations, as `serve` runs them first.
    drop(Store::open(&db, StoreConfig::default())?);
    let replay: u64 = std::env::var("REPLAY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let t0 = Instant::now();
    if replay > 0 {
        let db = db.clone();
        std::thread::spawn(move || {
            let store = Store::open(&db, StoreConfig::default()).expect("a writer");
            let mut after = 0i64;
            loop {
                let started = Instant::now();
                let ids = store.ids_after(after, replay as usize).expect("ids");
                let Some(&last) = ids.last() else { break };
                let tx = store.connection().unchecked_transaction().expect("tx");
                for id in &ids {
                    tx.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])
                        .expect("log");
                }
                tx.commit().expect("commit");
                after = last;
                std::thread::sleep(Duration::from_secs(1).saturating_sub(started.elapsed()));
            }
        });
    }
    let serving = Arc::new(Serving::open_or_rebuild(
        &dir.join("index"),
        &db,
        ServingConfig {
            live: LiveConfig {
                heap_bytes: heap_mib << 20,
                ..LiveConfig::default()
            },
            ..ServingConfig::default()
        },
    )?);
    let clients: usize = std::env::var("SEARCH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let done = Arc::new(AtomicBool::new(false));
    let searches = Arc::new(AtomicU64::new(0));
    let mut load = Vec::new();
    if clients > 0 {
        let qs = Arc::new(queries(&Store::open(&db, StoreConfig::default())?)?);
        for c in 0..clients {
            let (serving, qs, done, searches) =
                (serving.clone(), qs.clone(), done.clone(), searches.clone());
            load.push(std::thread::spawn(move || {
                let mut i = c * 7;
                while !done.load(Ordering::Relaxed) {
                    let node = &qs[i % qs.len()];
                    i += 1;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs() as i64);
                    // A query the rebuilding index can't answer yet errs; that's fine.
                    let _ = serving
                        .index()
                        .search_with_fallback(node, now, Sort::Relevance, 50, 0);
                    searches.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }
    }
    let stop_at: u64 = std::env::var("STOP_AT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(u64::MAX);
    println!("t_s,phase,done,total,replayed,measure,peak,searches");
    let mut most = 0u64;
    loop {
        let p = serving.progress();
        let (now, peak) = measure();
        most = most.max(now);
        match &p {
            Some(p) => println!(
                "{:.0},{:?},{},{},{},{},{},{}",
                t0.elapsed().as_secs_f64(),
                p.phase,
                p.done,
                p.total,
                p.replayed,
                now,
                peak,
                searches.load(Ordering::Relaxed)
            ),
            None => println!(
                "{:.0},serving,,,,{},{},{}",
                t0.elapsed().as_secs_f64(),
                now,
                peak,
                searches.load(Ordering::Relaxed)
            ),
        }
        if !serving.rebuilding() || p.as_ref().is_some_and(|p| p.done >= stop_at) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    eprintln!(
        "swapped after {:.0} s; the measure's most at a sample: {} MB",
        t0.elapsed().as_secs_f64(),
        most / 1_000_000
    );
    done.store(true, Ordering::Relaxed);
    for t in load {
        t.join().map_err(|_| "a search thread panicked")?;
    }
    Arc::into_inner(serving)
        .ok_or("the search threads still hold the server")?
        .shutdown()?;
    Ok(())
}

/// G-rebuild-10M's query mix (`smoke.py`'s `queries`), from the tokens
/// of up to 200,000 of the store's names.
fn queries(store: &Store) -> Result<Vec<lodestar_search::Node>, Box<dyn std::error::Error>> {
    let mut stmt = store
        .connection()
        .prepare("SELECT name FROM torrents LIMIT 200000")?;
    let mut toks = std::collections::HashMap::<String, u32>::new();
    for name in stmt.query_map([], |r| r.get::<_, String>(0))? {
        for t in name?.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
            if t.chars().count() >= 3 && !t.chars().all(|c| c.is_ascii_digit()) {
                *toks.entry(t.to_owned()).or_default() += 1;
            }
        }
    }
    let mut by: Vec<_> = toks.into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let common: Vec<&str> = by.iter().take(40).map(|t| t.0.as_str()).collect();
    let rare: Vec<&str> = by
        .iter()
        .filter(|t| t.1 <= 3)
        .take(2000)
        .map(|t| t.0.as_str())
        .collect();
    let mid: Vec<&str> = by
        .iter()
        .filter(|t| (4..=100).contains(&t.1))
        .take(2000)
        .map(|t| t.0.as_str())
        .collect();
    let fields = [
        "size:>1GB",
        "files:>=10",
        "ext:mkv",
        "size:700MB..1.5GB",
        "largest:>2GB",
        "discovered:2024-01-01..2024-12-31",
    ];
    let mut out = Vec::new();
    for i in 0..300 {
        for q in [
            pick(&mid, i).to_owned(),
            format!("{} {}", pick(&common, i), pick(&mid, i + 1)),
            pick(&rare, i).to_owned(),
            pick(&common, i + 2).to_owned(),
            fields[i % fields.len()].to_owned(),
            format!("file:({})", pick(&mid, i + 3)),
            format!("file:(ext:flac size:>50MB) {}", pick(&common, i + 4)),
        ] {
            if let Ok(node) = parse(&q) {
                out.push(node);
            }
        }
    }
    if out.is_empty() {
        return Err("no query parsed".into());
    }
    Ok(out)
}

/// The `i`th pick from `v`, spread by a fixed stride instead of a random
/// one (no rand dependency).
fn pick<'a>(v: &[&'a str], i: usize) -> &'a str {
    v.get((i * 7919) % v.len().max(1))
        .copied()
        .unwrap_or("linux")
}
