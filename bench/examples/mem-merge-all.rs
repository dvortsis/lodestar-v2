//! `mem-merge-all` (X-rebuild-scale): what one tantivy merge holds, as a
//! function of the documents it merges.
//!
//! It opens a built index directory (one of a data folder's
//! `index/<version>/torrents` or `.../files`), takes its searchable
//! segments smallest first until they hold `DOCS` documents (default:
//! all), merges them in one merge with one thread, and samples
//! `Anonymous` from smaps_rollup every 50 ms. It prints the documents
//! merged, the segments, the anonymous memory before and its peak during
//! the merge, and the seconds taken. Run it on a copy: the merge rewrites
//! the index.
//!
//! ```sh
//! cargo run --release -p lodestar-bench --features mimalloc-override \
//!     --example mem-merge-all -- COPY/index/v8-t2/files [DOCS]
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tantivy::{Index, IndexWriter};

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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::args()
        .nth(1)
        .ok_or("usage: mem-merge-all INDEX_DIR [DOCS]")?;
    let want: u64 = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(u64::MAX);
    let index = Index::open_in_dir(&dir)?;
    let mut metas = index.searchable_segment_metas()?;
    metas.sort_by_key(|m| m.num_docs());
    let mut ids = Vec::new();
    let mut docs = 0u64;
    for m in &metas {
        if docs >= want {
            break;
        }
        docs += u64::from(m.num_docs());
        ids.push(m.id());
    }
    if ids.len() < 2 {
        return Err("fewer than two segments to merge".into());
    }
    let mut writer: IndexWriter = index.writer_with_num_threads(1, 50 << 20)?;
    writer.set_merge_policy(Box::new(tantivy::indexer::NoMergePolicy));
    let before = anon();
    let peak = Arc::new(AtomicU64::new(before));
    let done = Arc::new(AtomicBool::new(false));
    let sampler = {
        let (peak, done) = (peak.clone(), done.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                peak.fetch_max(anon(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    let t0 = Instant::now();
    writer.merge(&ids).wait()?;
    let secs = t0.elapsed().as_secs_f64();
    done.store(true, Ordering::Relaxed);
    sampler.join().map_err(|_| "the sampler panicked")?;
    let peak = peak.load(Ordering::Relaxed);
    println!("docs,segments,anon_before,anon_peak,delta,secs");
    println!(
        "{docs},{},{before},{peak},{},{secs:.1}",
        ids.len(),
        peak.saturating_sub(before)
    );
    writer.wait_merging_threads()?;
    Ok(())
}
