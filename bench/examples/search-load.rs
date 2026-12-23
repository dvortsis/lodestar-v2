//! `search-load` (X-search-load-10m): search latency per query class
//! under N concurrent clients, through the API's own router in process,
//! on a synthetic corpus where only a share of torrents carry a file
//! list, as a Bitmagnet import does (82 % `no_info` at 10M).
//!
//! ```sh
//! # Build once (a folder of its own), then measure. Pin to 4 cores to
//! # stand in for testerbox: taskset -c 0-3.
//! cargo run --release -p lodestar-bench --example search-load -- \
//!     build DIR --torrents 10000000 --file-share 0.18
//! taskset -c 0-3 target/release/examples/search-load \
//!     run DIR --clients 1,4 --secs 60 [--doc-cache off] [--first-seen]
//! ```
//!
//! `--doc-cache off` keeps no file clause's documents across searches;
//! `--first-seen` empties every in-process cache before each search, as
//! for a clause never seen before.
//!
//! The query mix is G-import-10M's (`docs/operations/imports/pilots/smoke/
//! smoke.py`, `queries`): tokens of a seeded sample of stored names;
//! keyword (a mid token, or a common and a mid one), rare, common, field
//! and file (`file:(<mid>)`, `file:(ext:flac size:>50MB) <common>`), 300
//! of each shape, shuffled, cycled by every client. A warm-up pass runs
//! every query once first; each phase then starts from a fresh router, so
//! its result cache is empty as R3b's restarted phases were.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use lodestar_api::{ApiState, Auth, router};
use lodestar_bench::dataset;
use lodestar_bench::synth::Generator;
use lodestar_metainfo::Info;
use lodestar_search::{SearchIndex, index_dir};
use lodestar_store::rusqlite::Connection;
use lodestar_store::{HotColumns, NewTorrent, SourceId, Store, StoreConfig, flags};
use rand::seq::{IndexedRandom, SliceRandom};
use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;
use tower::ServiceExt;

type Error = Box<dyn std::error::Error + Send + Sync>;

const SEED: u64 = 0x10_1a0d;
const QUERY_SEED: u64 = 20_261_216;
const NAMES_SAMPLE: usize = 1_000_000;

fn usage() -> ExitCode {
    eprintln!(
        "usage: search-load build DIR [--torrents N] [--file-share F]\n       \
         search-load run DIR [--clients 1,4] [--secs S] [--only CLASS] \
         [--doc-cache off] [--first-seen]"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(cmd), Some(dir)) = (args.first(), args.get(1)) else {
        return usage();
    };
    let flag = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let dir = PathBuf::from(dir);
    let res = match cmd.as_str() {
        "build" => build(
            &dir,
            flag("--torrents")
                .map_or(Ok(10_000_000), |s| s.parse())
                .unwrap_or(0),
            flag("--file-share")
                .map_or(Ok(0.18), |s| s.parse())
                .unwrap_or(0.18),
        ),
        "run" => {
            let clients: Vec<usize> = flag("--clients")
                .unwrap_or_else(|| "1,4".into())
                .split(',')
                .filter_map(|s| s.parse().ok())
                .collect();
            let secs = flag("--secs").and_then(|s| s.parse().ok()).unwrap_or(60);
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(Error::from)
                .and_then(|rt| {
                    let mode = Mode {
                        doc_cache: flag("--doc-cache").as_deref() != Some("off"),
                        first_seen: args.iter().any(|a| a == "--first-seen"),
                    };
                    rt.block_on(run(&dir, &clients, secs, flag("--only").as_deref(), mode))
                })
        }
        _ => return usage(),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("search-load: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Stores `n` synthetic torrents, a `share` of them with their file list
/// and the rest as an import without one (no files, `FILES_PARTIAL`), then
/// enriches, scrapes and indexes them. Resumes from what's stored.
fn build(dir: &Path, n: usize, share: f64) -> Result<(), Error> {
    std::fs::create_dir_all(dir)?;
    let db = dir.join(dataset::DB);
    let mut store =
        Store::open(&db, StoreConfig::default()).map_err(|e| Error::from(e.to_string()))?;
    let have = store.count().map_err(|e| e.to_string())? as usize;
    let mut generator = Generator::new(SEED);
    let mut pick = ChaCha8Rng::seed_from_u64(SEED ^ 0xf11e);
    for _ in 0..have {
        generator.next_torrent();
        pick.random::<f64>();
    }
    let started = Instant::now();
    let mut done = have;
    while done < n {
        let take = (n - done).min(2000);
        let synth: Vec<_> = (0..take).map(|_| generator.next_torrent()).collect();
        let infos: Vec<(Info, bool)> = synth
            .iter()
            .map(|t| {
                let mut info = Info::parse(&t.info)?;
                let keep = pick.random::<f64>() < share;
                if !keep {
                    // As the Bitmagnet adapter maps a `no_info` row.
                    info.files.clear();
                    info.single_file = false;
                    info.info_size = 0;
                }
                Ok((info, keep))
            })
            .collect::<Result<_, lodestar_metainfo::Error>>()
            .map_err(|e| e.to_string())?;
        let batch: Vec<NewTorrent<'_>> = synth
            .iter()
            .zip(&infos)
            .map(|(t, (info, keep))| NewTorrent {
                info,
                raw_info: None,
                discovered_at: t.discovered_at,
                metadata_at: t.discovered_at + 5,
                extra_flags: flags::IMPORTED | if *keep { 0 } else { flags::FILES_PARTIAL },
                source: SourceId::new(0).expect("valid"),
            })
            .collect();
        store.insert(&batch).map_err(|e| e.to_string())?;
        done += take;
        if done % 200_000 < 2000 {
            eprintln!(
                "stored {done} ({:.0}/s)",
                (done - have) as f64 / started.elapsed().as_secs_f64()
            );
        }
    }
    let t = Instant::now();
    let mut after = 0;
    while let Some((last, _)) = lodestar_pipeline::enrich::enrich_stored(&mut store, after, 5000)
        .map_err(|e| e.to_string())?
    {
        after = last;
    }
    eprintln!("enriched in {:.0?}", t.elapsed());
    if !dir.join("scraped").exists() {
        dataset::scrape_all(&mut store, SEED).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("scraped"), b"")?;
        eprintln!("scraped");
    }
    store.checkpoint().map_err(|e| e.to_string())?;
    let index = SearchIndex::open(&index_dir(&dir.join("index"))).map_err(|e| e.to_string())?;
    let t = Instant::now();
    let mut indexer = index
        .writer(dataset::INDEX_HEAP)
        .map_err(|e| e.to_string())?;
    loop {
        let added = indexer
            .catch_up(&mut store, 20_000)
            .map_err(|e| e.to_string())?;
        if added == 0 {
            break;
        }
        if indexer.pending() >= dataset::COMMIT_EVERY {
            indexer.commit().map_err(|e| e.to_string())?;
            eprintln!(
                "indexed up to {} ({:.0}/s)",
                indexer.last_id(),
                indexer.last_id() as f64 / t.elapsed().as_secs_f64()
            );
        }
    }
    indexer.commit().map_err(|e| e.to_string())?;
    indexer.finish().map_err(|e| e.to_string())?;
    eprintln!(
        "built: {} torrents, {} index segments",
        index.num_docs(),
        index.segments()
    );
    Ok(())
}

/// smoke.py's `queries`, from a seeded sample of stored names.
fn queries(db: &Path) -> Result<Vec<(&'static str, String)>, Error> {
    let c = Connection::open(db)?;
    let max: i64 = c.query_row("SELECT max(id) FROM torrents", [], |r| r.get(0))?;
    let mut rng = ChaCha8Rng::seed_from_u64(QUERY_SEED);
    let mut ids: Vec<i64> = (0..NAMES_SAMPLE)
        .map(|_| rng.random_range(1..=max))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let mut stmt = c.prepare("SELECT name FROM torrents WHERE id = ?1")?;
    let mut toks: HashMap<String, usize> = HashMap::new();
    for id in ids {
        let name: Option<String> = stmt.query_row([id], |r| r.get(0)).ok();
        for t in name
            .unwrap_or_default()
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric() && c != '_')
        {
            if t.chars().count() >= 3 && !t.chars().all(|c| c.is_ascii_digit()) {
                *toks.entry(t.to_owned()).or_default() += 1;
            }
        }
    }
    let mut by: Vec<(String, usize)> = toks.into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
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
    let one = |v: &[&str], rng: &mut ChaCha8Rng| (*v.choose(rng).expect("tokens")).to_owned();
    for _ in 0..300 {
        out.push(("keyword", one(&mid, &mut rng)));
        let (c, m) = (one(&common, &mut rng), one(&mid, &mut rng));
        out.push(("keyword", format!("{c} {m}")));
        out.push(("rare", one(&rare, &mut rng)));
        out.push(("common", one(&common, &mut rng)));
        out.push(("field", one(&fields, &mut rng)));
        out.push(("file:mid", format!("file:({})", one(&mid, &mut rng))));
        out.push((
            "file:flac",
            format!("file:(ext:flac size:>50MB) {}", one(&common, &mut rng)),
        ));
    }
    out.shuffle(&mut rng);
    Ok(out)
}

struct App {
    router: Router,
    cookie: String,
    page: String,
}

impl App {
    async fn new(dir: &Path, index: &SearchIndex, hot: &Arc<HotColumns>) -> Result<App, Error> {
        let db = dir.join(dataset::DB);
        let auth_dir = tempfile::tempdir()?;
        let auth = Arc::new(Auth::load(&auth_dir.path().join("auth.json"), false)?);
        let state = ApiState {
            auth: auth.clone(),
            index: Some(index.clone().into()),
            reader: Arc::new(Mutex::new(
                Store::open_reader(&db, StoreConfig::default()).map_err(|e| e.to_string())?,
            )),
            filters: None,
            settings: None,
            adult: Default::default(),
            ops: None,
            insights: None,
            user_data: None,
            hot: Some(hot.clone()),
            events: None,
        };
        let router = Router::new().nest("/api/v1", router(state));
        let token = auth.setup_token().ok_or("no setup token")?;
        let mut req = Request::post("/api/v1/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(format!(
                r#"{{"token":"{token}","password":"correct horse battery","notice_version":{}}}"#,
                lodestar_api::legal::NOTICE_VERSION
            )))?;
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
        let resp = router.clone().oneshot(req).await?;
        let cookie = resp.headers()[header::SET_COOKIE]
            .to_str()?
            .split(';')
            .next()
            .ok_or("cookie")?
            .to_string();
        let body = axum::body::to_bytes(resp.into_body(), 1 << 16).await?;
        let body: serde_json::Value = serde_json::from_slice(&body)?;
        let page = body["page_value"].as_str().ok_or("page value")?.to_string();
        Ok(App {
            router,
            cookie,
            page,
        })
    }

    async fn search(&self, q: &str) -> Result<Duration, Error> {
        let uri = format!(
            "/api/v1/search?q={}&limit=50",
            q.bytes()
                .map(|b| match b {
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' => {
                        (b as char).to_string()
                    }
                    _ => format!("%{b:02X}"),
                })
                .collect::<String>()
        );
        let started = Instant::now();
        let mut req = Request::get(&uri)
            .header(header::COOKIE, &self.cookie)
            .header(lodestar_api::auth::PAGE_HEADER, &self.page)
            .body(Body::empty())?;
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
        let resp = self.router.clone().oneshot(req).await?;
        let status = resp.status();
        axum::body::to_bytes(resp.into_body(), 64 << 20).await?;
        let took = started.elapsed();
        if !status.is_success() {
            return Err(format!("{q}: {status}").into());
        }
        Ok(took)
    }
}

fn pct(xs: &mut [Duration], p: f64) -> f64 {
    xs.sort_unstable();
    let i = ((xs.len() as f64 - 1.0) * p / 100.0).round() as usize;
    xs[i.min(xs.len() - 1)].as_secs_f64() * 1000.0
}

/// What a run turns off, for the comparison columns.
#[derive(Clone, Copy)]
struct Mode {
    /// The file clauses' document cache across searches.
    doc_cache: bool,
    /// Every search starts with empty in-process caches (the result,
    /// file-set and document caches), as a clause seen for the first
    /// time does.
    first_seen: bool,
}

async fn run(
    dir: &Path,
    clients: &[usize],
    secs: u64,
    only: Option<&str>,
    mode: Mode,
) -> Result<(), Error> {
    let db = dir.join(dataset::DB);
    let index = SearchIndex::open(&index_dir(&dir.join("index"))).map_err(|e| e.to_string())?;
    let hot = Arc::new(HotColumns::new());
    Store::open_reader(&db, StoreConfig::default())
        .map_err(|e| e.to_string())?
        .load_hot(&hot)
        .map_err(|e| e.to_string())?;
    hot.epoch();
    let mut index = index.with_hot(hot.clone());
    if !mode.doc_cache {
        index = index.with_doc_cache_budget(0);
    }
    let mut qs = queries(&db)?;
    if let Some(o) = only {
        qs.retain(|(c, _)| c.starts_with(o));
    }
    let qs = Arc::new(qs);
    eprintln!(
        "corpus {} torrents, {} segments; {} queries; {} cores",
        index.num_docs(),
        index.segments(),
        qs.len(),
        std::thread::available_parallelism().map_or(0, |n| n.get())
    );
    // Warm-up: every query once, one client.
    let app = App::new(dir, &index, &hot).await?;
    let t = Instant::now();
    for (_, q) in qs.iter() {
        app.search(q).await?;
    }
    eprintln!("warm-up {:.1?}", t.elapsed());
    for &n in clients {
        // A fresh router: an empty result cache, as a restarted phase.
        index.clear_cache();
        let app = Arc::new(App::new(dir, &index, &hot).await?);
        let next = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let mut tasks = Vec::new();
        for _ in 0..n {
            let (app, qs, next, stop) = (app.clone(), qs.clone(), next.clone(), stop.clone());
            let index = index.clone();
            tasks.push(tokio::spawn(async move {
                let mut lat: Vec<(&'static str, Duration)> = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    if mode.first_seen {
                        index.clear_cache();
                    }
                    let (c, q) = &qs[next.fetch_add(1, Ordering::Relaxed) % qs.len()];
                    lat.push((c, app.search(q).await?));
                }
                Ok::<_, Error>(lat)
            }));
        }
        let cpu0 = cpu_secs();
        tokio::time::sleep(Duration::from_secs(secs)).await;
        stop.store(true, Ordering::Relaxed);
        let mut by: HashMap<&str, Vec<Duration>> = HashMap::new();
        let mut all = Vec::new();
        for t in tasks {
            for (c, d) in t.await?? {
                if c.starts_with("file:") {
                    by.entry("file").or_default().push(d);
                }
                by.entry(c).or_default().push(d);
                all.push(d);
            }
        }
        let cores = (cpu_secs() - cpu0) / secs as f64;
        let ((hits, misses), (entries, bytes)) = index.doc_cache_stats();
        println!(
            "clients {n}: {} queries, {:.1} q/s, process {cores:.2} cores, all p95 {:.1} ms",
            all.len(),
            all.len() as f64 / secs as f64,
            pct(&mut all, 95.0)
        );
        println!(
            "  doc cache since start: {hits} hits, {misses} misses; {entries} entries, {bytes} B"
        );
        let mut names: Vec<&&str> = by.keys().collect();
        names.sort();
        for c in names.into_iter().copied().collect::<Vec<_>>() {
            let xs = by.get_mut(c).expect("class");
            println!(
                "  {c:<8} n {:>6}  p50 {:>7.1}  p95 {:>7.1}  max {:>7.1} ms",
                xs.len(),
                pct(xs, 50.0),
                pct(xs, 95.0),
                pct(xs, 100.0)
            );
        }
    }
    Ok(())
}

/// This process's CPU time (user + system), from /proc.
fn cpu_secs() -> f64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let rest = s.rsplit_once(')').map_or("", |r| r.1);
    let f: Vec<&str> = rest.split_whitespace().collect();
    let tick = 100.0;
    let get = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    (get(11) + get(12)) / tick
}
