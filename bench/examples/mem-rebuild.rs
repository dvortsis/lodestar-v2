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
//! `REBUILD_YIELD_MS=N` sets how long each rebuild step waits for running
//! searches (`ServingConfig::rebuild_yield`; 0 never waits). With
//! `SEARCH`, it reports the searches' p50 and p95 at the end.
//!
//! `IDLE_S=N` keeps serving N seconds after the swap, with nothing else
//! running, and prints a row every 10 s with the file-backed resident
//! memory and how much of it is dirty (from smaps): clean file pages are
//! page cache the kernel can take back.
//!
//! `AFTER_S=N` keeps the searches running N seconds after the swap and
//! reports their p50 and p95 there too: the same searches with no
//! rebuild running.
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

/// File-backed resident memory and its dirty part, in bytes, from
/// smaps (0 off Linux).
fn file_backed() -> (u64, u64) {
    let Ok(smaps) = std::fs::read_to_string("/proc/self/smaps") else {
        return (0, 0);
    };
    let (mut file, mut rss, mut dirty) = (false, 0u64, 0u64);
    let kb = |l: &str| {
        l.split_whitespace()
            .nth(1)
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    for l in smaps.lines() {
        let mut f = l.split_whitespace();
        let first = f.next().unwrap_or("");
        if first.contains('-') && !first.ends_with(':') {
            // A mapping's header: the path, if any, is its sixth field.
            file = f.nth(4).is_some_and(|p| p.starts_with('/'));
        } else if file && first == "Rss:" {
            rss += kb(l);
        } else if file && (first == "Private_Dirty:" || first == "Shared_Dirty:") {
            dirty += kb(l);
        }
    }
    (rss, dirty)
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
            rebuild_yield: std::env::var("REBUILD_YIELD_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .map_or(
                    lodestar_search::searching::YIELD_AT_MOST,
                    Duration::from_millis,
                ),
            ..ServingConfig::default()
        },
    )?);
    let clients: usize = std::env::var("SEARCH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let done = Arc::new(AtomicBool::new(false));
    let searches = Arc::new(AtomicU64::new(0));
    let took = Arc::new(Latencies::new());
    let after = Arc::new(Latencies::new());
    let mut load = Vec::new();
    if clients > 0 {
        let qs = Arc::new(queries(&Store::open(&db, StoreConfig::default())?)?);
        for c in 0..clients {
            let (serving, qs, done, searches, took, after) = (
                serving.clone(),
                qs.clone(),
                done.clone(),
                searches.clone(),
                took.clone(),
                after.clone(),
            );
            load.push(std::thread::spawn(move || {
                let mut i = c * 7;
                while !done.load(Ordering::Relaxed) {
                    let node = &qs[i % qs.len()];
                    i += 1;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs() as i64);
                    let t = Instant::now();
                    // A query the rebuilding index can't answer yet errs; that's fine.
                    let _ = serving
                        .index()
                        .search_with_fallback(node, now, Sort::Relevance, 50, 0);
                    let into = if serving.rebuilding() { &took } else { &after };
                    into.add(t.elapsed());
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
    let after_s: u64 = std::env::var("AFTER_S")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if clients > 0 && after_s > 0 {
        // Only what runs from here on counts: the swap's own moments don't.
        after.clear();
        std::thread::sleep(Duration::from_secs(after_s));
    }
    done.store(true, Ordering::Relaxed);
    let idle: u64 = std::env::var("IDLE_S")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if idle > 0 {
        println!("t_s,phase,anon,file_rss,file_dirty");
        let from = Instant::now();
        while from.elapsed() < Duration::from_secs(idle) {
            std::thread::sleep(Duration::from_secs(10));
            let (rss, dirty) = file_backed();
            println!(
                "{:.0},idle,{},{rss},{dirty}",
                t0.elapsed().as_secs_f64(),
                anon()
            );
        }
    }
    for t in load {
        t.join().map_err(|_| "a search thread panicked")?;
    }
    for (what, v, secs) in [
        ("during the rebuild", &took, None),
        ("after the swap", &after, Some(after_s)),
    ] {
        let n = v.count();
        if n == 0 || secs == Some(0) {
            continue;
        }
        eprintln!(
            "searches {what}: {n}; p50 {:.1} ms, p95 {:.1} ms",
            v.quantile_ms(0.5),
            v.quantile_ms(0.95)
        );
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

/// Search latencies in a fixed histogram: 10 µs buckets to 1 s, and one
/// above. Its size never grows with the run, so it adds nothing to the
/// anonymous memory the harness measures.
struct Latencies {
    buckets: Vec<AtomicU64>,
}

impl Latencies {
    const STEP_US: u64 = 10;
    const BUCKETS: usize = 100_001;

    fn new() -> Latencies {
        Latencies {
            buckets: (0..Self::BUCKETS).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    fn add(&self, took: Duration) {
        let us = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        let i = usize::try_from(us / Self::STEP_US)
            .unwrap_or(usize::MAX)
            .min(Self::BUCKETS - 1);
        self.buckets[i].fetch_add(1, Ordering::Relaxed);
    }

    fn clear(&self) {
        for b in &self.buckets {
            b.store(0, Ordering::Relaxed);
        }
    }

    fn count(&self) -> u64 {
        self.buckets.iter().map(|b| b.load(Ordering::Relaxed)).sum()
    }

    /// The upper edge of the bucket holding quantile `q`, in ms.
    fn quantile_ms(&self, q: f64) -> f64 {
        let want = (self.count() as f64 * q).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (i, b) in self.buckets.iter().enumerate() {
            seen += b.load(Ordering::Relaxed);
            if seen >= want {
                return ((i as u64 + 1) * Self::STEP_US) as f64 / 1000.0;
            }
        }
        f64::INFINITY
    }
}
