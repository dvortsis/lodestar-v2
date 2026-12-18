//! `mem-rebuild` (X-rebuild-scale): the search rebuild's memory, by phase
//! and by allocation site, on a copy of a real data folder.
//!
//! It opens the store (migrating it, as `serve` does), then
//! `Serving::open_or_rebuild` with the server's settings (`search.heap_mib`
//! 256), and samples until the swap. With nothing else in the process,
//! what it holds is the search crate's: the old index serving, the
//! rebuild's writers and its follow, and the swap.
//!
//! ```sh
//! # anonymous memory with the allocator `serve` uses:
//! cargo run --release -p lodestar-bench --example mem-rebuild -- DATA_DIR
//! # dhat: the heap's peak and what held it (writes dhat-heap.json):
//! cargo run --release -p lodestar-bench --features dhat-heap --example mem-rebuild -- DATA_DIR
//! ```
//!
//! `DATA_DIR` is a copy: the rebuild writes its new index there. It prints
//! one CSV row a second: seconds, phase, done, total, replayed, the
//! measure (`Anonymous` from smaps_rollup, or dhat's current bytes) and,
//! under dhat, its peak so far.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lodestar_search::{LiveConfig, Serving, ServingConfig};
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

    let dir = PathBuf::from(std::env::args().nth(1).ok_or("usage: mem-rebuild DATA_DIR")?);
    let db = dir.join("lodestar.db");
    let heap_mib: usize = std::env::var("HEAP_MIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256);
    // The store's migrations, as `serve` runs them first.
    drop(Store::open(&db, StoreConfig::default())?);
    let t0 = Instant::now();
    let serving = Serving::open_or_rebuild(
        &dir.join("index"),
        &db,
        ServingConfig {
            live: LiveConfig {
                heap_bytes: heap_mib << 20,
                ..LiveConfig::default()
            },
            ..ServingConfig::default()
        },
    )?;
    println!("t_s,phase,done,total,replayed,measure,peak");
    let mut most = 0u64;
    loop {
        let p = serving.progress();
        let (now, peak) = measure();
        most = most.max(now);
        match &p {
            Some(p) => println!(
                "{:.0},{:?},{},{},{},{},{}",
                t0.elapsed().as_secs_f64(),
                p.phase,
                p.done,
                p.total,
                p.replayed,
                now,
                peak
            ),
            None => println!("{:.0},serving,,,,{},{}", t0.elapsed().as_secs_f64(), now, peak),
        }
        if !serving.rebuilding() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    eprintln!(
        "swapped after {:.0} s; the measure's most at a sample: {} MB",
        t0.elapsed().as_secs_f64(),
        most / 1_000_000
    );
    serving.shutdown()?;
    Ok(())
}
