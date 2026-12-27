//! memh PER_SEC STAGE,STAGE,... IDLE_SECS : real ingest path; at each stage the feed
//! pauses IDLE_SECS and the idle floor is read.
use std::alloc::{GlobalAlloc, Layout};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use lodestar_bench::synth::Generator;
use lodestar_metainfo::{Info, InfoHash};
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_search::{LiveConfig, Ranking, Serving, ServingConfig};
use lodestar_sources::{BoxFuture, Consent, Fetcher, Found, Kind, Manifest, Network, PluginError, Priority, Risk, SourceCtx, SourcePlugin};
use lodestar_store::{Store, StoreConfig};

#[cfg(not(feature = "dhat-heap"))]
mod counting {
    use super::*;
    pub static LIVE: AtomicI64 = AtomicI64::new(0);
    pub struct C(pub mimalloc::MiMalloc);
    unsafe impl GlobalAlloc for C {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 { LIVE.fetch_add(l.size() as i64, Relaxed); unsafe { self.0.alloc(l) } }
        unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 { LIVE.fetch_add(l.size() as i64, Relaxed); unsafe { self.0.alloc_zeroed(l) } }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) { LIVE.fetch_sub(l.size() as i64, Relaxed); unsafe { self.0.dealloc(p, l) } }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 { LIVE.fetch_add(n as i64 - l.size() as i64, Relaxed); unsafe { self.0.realloc(p, l, n) } }
    }
    #[global_allocator]
    static A: C = C(mimalloc::MiMalloc);
}
#[cfg(feature = "dhat-heap")]
#[global_allocator]
static A: dhat::Alloc = dhat::Alloc;

fn live() -> i64 {
    #[cfg(not(feature = "dhat-heap"))]
    { counting::LIVE.load(Relaxed) }
    #[cfg(feature = "dhat-heap")]
    { dhat::HeapStats::get().curr_bytes as i64 }
}

type Pending = Arc<Mutex<HashMap<InfoHash, Vec<u8>>>>;
static MANIFEST: Manifest = Manifest { id: "synth", name: "Synthetic torrents", version: "1", kinds: &[Kind::Discovery], networks: &[Network::Bt], endpoints: &[], risk: Risk::Low, consent: Consent::None, default_priority: Priority::Normal, enabled_by_default: true, always_adult: false, finds_private: false };

struct Synth { limit: Arc<AtomicU64>, per_sec: Arc<AtomicU64>, pending: Pending }
impl SourcePlugin for Synth {
    fn manifest(&self) -> &Manifest { &MANIFEST }
    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async move {
            let mut g = Generator::new(7);
            let peer: SocketAddr = "198.51.100.7:6881".parse().unwrap();
            let mut due = tokio::time::Instant::now();
            let mut n = 0;
            loop {
                tokio::select! { _ = tokio::time::sleep_until(due) => {}, _ = ctx.shutdown.requested() => return Ok(()) }
                due = due.max(tokio::time::Instant::now() - Duration::from_millis(50)) + Duration::from_secs(1) / self.per_sec.load(Relaxed) as u32;
                if n >= self.limit.load(Relaxed) { due = tokio::time::Instant::now() + Duration::from_millis(20); continue; }
                n += 1;
                let t = g.next_torrent();
                let Ok(info) = Info::parse(&t.info) else { continue };
                let key = info.primary_hash();
                self.pending.lock().unwrap().insert(key, t.info);
                ctx.emitter.emit(Found::key(key, 0).with_peers(vec![peer])).await.map_err(|_| PluginError("closed".into()))?;
            }
        })
    }
}
struct Serves(Pending);
impl Fetcher for Serves {
    fn fetch(&self, _p: SocketAddr, key: InfoHash) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let info = self.0.lock().unwrap().remove(&key);
        Box::pin(async move { Ok(Fetched { info: info.ok_or(FailureKind::Refused)?, v2: false, encrypted: false, pex: Vec::new(), client: None }) })
    }
}

fn status(k: &str) -> f64 {
    std::fs::read_to_string("/proc/self/status").unwrap().lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.split_whitespace().next()?.parse::<f64>().ok()).unwrap_or(0.0) / 1024.0
}
fn committed() -> f64 {
    let Ok(j) = mimalloc::MiMalloc::stats_json() else { return -1.0 };
    let v: serde_json::Value = serde_json::from_slice(j.to_bytes()).unwrap_or_default();
    v["process"]["commit_current"].as_f64().unwrap_or(-1.0) / 1048576.0
}
fn sqlite() -> f64 { lodestar_store::memstats::sqlite_memory_used().map_or(-1.0, |v| v as f64 / 1048576.0) }

#[derive(Default)]
struct Win { a: Vec<f64>, l: Vec<f64> }
impl Win {
    fn push(&mut self) { self.a.push(status("RssAnon:")); self.l.push(live() as f64 / 1048576.0); }
    fn show(&mut self, tag: &str, stored: u64, serving: &Serving, t: Instant) {
        let st = |v: &Vec<f64>| { let mut s = v.clone(); s.sort_by(f64::total_cmp); (s.iter().sum::<f64>() / s.len().max(1) as f64, s.first().copied().unwrap_or(0.0), s.last().copied().unwrap_or(0.0)) };
        let (am, an, ax) = st(&self.a); let (lm, ln, lx) = st(&self.l);
        println!("{tag} {stored} t={} rss {am:.1} [{an:.1} {ax:.1}] last {:.1} | live {lm:.1} [{ln:.1} {lx:.1}] last {:.1} | committed {:.0} sqlite {:.1} file {:.0} segs {:?} commits {}",
            t.elapsed().as_secs(), self.a.last().unwrap_or(&0.0), self.l.last().unwrap_or(&0.0), committed(), sqlite(), status("RssFile:"), serving.index().segment_counts(), serving.stats().commits.load(Relaxed));
        *self = Win::default();
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    #[cfg(feature = "dhat-heap")]
    let _p = dhat::Profiler::new_heap();
    let mut args = std::env::args().skip(1);
    let per_sec0: u64 = args.next().unwrap().parse().unwrap(); let per_sec = Arc::new(AtomicU64::new(per_sec0));
    let stages: Vec<(u64, u64)> = args.next().unwrap().split(',').map(|s| { let (n, r) = s.split_once('@').unwrap_or((s, "0")); let r: u64 = r.parse().unwrap(); (n.parse().unwrap(), if r == 0 { per_sec0 } else { r }) }).collect();
    let idle: u64 = args.next().unwrap().parse().unwrap();
    let dir = tempfile::tempdir_in(std::env::var("MEMH_DIR").unwrap()).unwrap();
    let db = dir.path().join("lodestar.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    let (hot, _) = lodestar_pipeline::open_hot(&mut store, dir.path()).unwrap();
    let hot = Arc::new(hot);
    let ms = |k: &str, d: u64| Duration::from_millis(std::env::var(k).ok().and_then(|s| s.parse().ok()).unwrap_or(d));
    let live = LiveConfig { commit_every: ms("COMMIT_MS", 2000), poll: ms("POLL_MS", 500), ..LiveConfig::default() };
    let serving = Serving::open_or_rebuild(&dir.path().join("index"), &db, ServingConfig { live, ranking: Ranking { hot: Some(hot.clone()), ..Ranking::default() }, ..ServingConfig::default() }).unwrap();
    if let Some(n) = std::env::var("TITLES_SECS").ok().and_then(|s| s.parse().ok()) {
        serving.index().titles().set_interval(Duration::from_secs(n));
    }
    let pending: Pending = Arc::default();
    let limit = Arc::new(AtomicU64::new(0));
    let pipeline = Pipeline::start_with(PipelineConfig { hot: Some(hot), gate_follows_index: true, ..PipelineConfig::default() }, store,
        vec![Arc::new(Synth { limit: limit.clone(), per_sec: per_sec.clone(), pending: pending.clone() })], Arc::new(Serves(pending))).await.unwrap();
    let gate = pipeline.monitor().gate().clone();
    serving.commit_hook().add(move |c| gate.searchable(c.max_torrent_id, c.at as i64));
    let t = Instant::now();
    let mut w = Win::default(); w.push(); w.show("start", 0, &serving, t);
    let stored = || pipeline.writer_stats().stored.load(Relaxed);
    let every: u64 = std::env::var("EVERY").ok().and_then(|s| s.parse().ok()).unwrap_or(10_000);
    let mut next = every;
    for (s, r) in stages {
        per_sec.store(r, Relaxed);
        limit.store(s, Relaxed);
        let (mut last, mut since) = (0, Instant::now());
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            w.push();
            let n = stored();
            if n != last { last = n; since = Instant::now(); }
            if n >= next { w.show("feed", n, &serving, t); next = (n / every + 1) * every; }
            if n >= s || (n + s / 50 > s && since.elapsed().as_secs() > 5) || since.elapsed().as_secs() > 60 { break; }
        }
        w = Win::default();
        for i in 1..=idle * 4 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            w.push();
            if i % (idle * 2) == 0 { w.show("idle", stored(), &serving, t); }
        }
    }
    #[cfg(feature = "dhat-heap")]
    drop(_p);
    println!("db bytes {}", std::fs::metadata(&db).unwrap().len());
    pipeline.shutdown().await.unwrap();
    serving.shutdown().unwrap();
}
