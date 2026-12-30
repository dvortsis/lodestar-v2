//! Search latency benchmark (architecture §3, §14 M2 exit criteria).
//!
//! Builds (or reuses) a synthetic store and index, derives a realistic
//! query mix from the synthetic names, and reports latency percentiles per
//! query class, end to end: parse, compile, search a page of 50 and load
//! the hits' rows from SQLite, as the API does. With `--gate` it exits
//! non-zero when a p95 target is missed.
//!
//! A second table runs the same classes the way `/search` does since
//! B5a: a searcher lease (snapshot, count, stem tier) with its first page,
//! then a page deep into the results through cursors. It also checks
//! the sampled count estimate (what `total_approx` reports at scale)
//! against the exact count on every query of at least
//! [`ESTIMATE_FROM`] matches, gated at [`estimate_tolerance`].
//!
//! A third table times `/facets` (B6): a lease, then every facet group
//! and histogram for it, for a broad word alone and with selections that
//! need disjunctive passes of their own, gated at [`FACETS`].
//!
//! A fourth times `/suggest` (B7) for each kind of item, under the base
//! query `/search` runs (hidden and Adult torrents left out), gated at
//! [`SUGGEST`], after building the title FST and reporting its size.
//!
//! A fifth runs each class with a word nothing matches appended, so it
//! returns nothing, and times the zero-result recovery pass `/search`
//! then runs (decision B-search-recovery): a count of the query without
//! each of its top-level clauses, under the default visibility, sharing
//! one deadline. Gated at [`RECOVERY`], a little above that deadline, and
//! the passes it cut short are counted.
//!
//! A sixth runs the keyword classes with collapse-by-group on (GS-3), as
//! `/search?collapse=group` does: a lease, the groups count and the first
//! collapsed page. Reported, not gated: G-v07-scale measures the keyword
//! p95 with collapse on at 10M, and that decides whether "Group
//! versions" stays on by default (owner-decisions §2.66).
//!
//! Last, it times new torrent → searchable (§3) through the live indexer
//! at its production settings, gated at [`NRT_MAX`]. The unit tests only
//! check that the indexer follows the store: a wall-clock budget there
//! failed whenever a busy CI runner starved it.
//!
//! **As the server runs them** (X-bench-10m-honest): the same allocator with
//! `serve`'s settings ([`serve_env`]), and a token and a budget of its own
//! for every request. A query its budget cut short is counted, printed and
//! noted in the report, and its time counts as at least that budget, so a
//! class can't pass by giving up. The one exception is the recovery pass:
//! stopping at its deadline is what it's for, and its limit is above that
//! deadline, so read its count of cut passes.
//!
//! **Limits:** each row says whether its limit is §3's or the build
//! runner's guard ([`Limit`]).
//!
//! **10M mode** (`--dataset DIR`, M8-PERF-1): the corpus is a persisted
//! [`dataset`] (built once, keyed by generator version and seed, refused
//! on a mismatch), with swarm data read from the store as the server
//! loads it. Every table above runs, each p95 a row against its §3
//! budget, plus cold start to the first query, the Insights rows, new
//! torrent → searchable under a background ingest (on a scratch copy, so the dataset stays as built)
//! and steady-state RSS; `--low-resource` runs the RQ8 subset. `--json`
//! writes every row against its §3 budget with the machine, the dataset
//! key and the revision (`bench/README.md`). Without `--dataset` the run
//! is the CI gate's.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lodestar_bench::dataset::{self, RUNNER, Row, SPEC, Status, slug};
use lodestar_bench::latency_baseline::{self, Baseline};
use lodestar_bench::memory::{self, Mapped, Memory};
use lodestar_bench::serve_env;
use lodestar_bench::synth::{self, Generator};
use lodestar_metainfo::Info;
use lodestar_search::hashes::StoreHashes;
use lodestar_search::query::TagKey;
use lodestar_search::recovery;
use lodestar_search::regex_verify::VERIFY_BUDGET;
use lodestar_search::suggest::{self, Shown};
use lodestar_search::{
    CancelToken, FacetParams, FirstRead, Lease, LiveConfig, LiveIndexer, Node, SearchIndex, Sort,
    Start, facets, index_dir, parse, with_filters,
};
use lodestar_store::{HotColumns, NewTorrent, RollupBy, SourceId, Store, StoreConfig};
use rand::seq::IndexedRandom;
use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;

/// The server's allocator (`crates/lodestar/src/main.rs`); `main` sets it
/// up as `serve` does ([`serve_env`]).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The clock every table ranks against, cold start's first page included.
const NOW: i64 = 2_000_000_000;

/// What a p95 is held to, and whose figure that is.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Limit {
    /// Gated: the p95 may be this at most.
    at: Duration,
    /// [`SPEC`] or [`RUNNER`].
    from: &'static str,
    /// A tighter figure the p95 is shown against, not gated.
    wanted: Option<Duration>,
    /// The §3 row it answers to, or what it guards.
    row: &'static str,
}

impl Limit {
    const fn spec(ms: u64, row: &'static str) -> Limit {
        Limit {
            at: Duration::from_millis(ms),
            from: SPEC,
            wanted: None,
            row,
        }
    }

    const fn runner(ms: u64, row: &'static str) -> Limit {
        Limit {
            from: RUNNER,
            ..Limit::spec(ms, row)
        }
    }

    const fn wanting(self, ms: u64) -> Limit {
        Limit {
            wanted: Some(Duration::from_millis(ms)),
            ..self
        }
    }
}

/// §3: keyword search top 50, p95.
const KEYWORD: Limit = Limit::spec(30, "Keyword search, top 50");
/// §3: file-level query joined to torrents, p95: cold and warm alike.
const FILE: Limit = Limit::spec(150, "File-level query joined to torrents");
/// A word beside a file clause: the same §3 row, and the keyword figure
/// wanted of it.
const WORD_FILE: Limit = FILE.wanting(30);
/// §3: full-name regex (trigram prefilter + verify), p95.
const REGEX: Limit = Limit::spec(500, "Full-name regex (trigram prefilter + verify)");
/// §3: filter-only browse over the whole corpus, cached per index
/// generation, p95.
const BROWSE: Limit = Limit::spec(50, "Filter-only browse");
/// A swarm sort that misses the browse cache. §3's browse row is the
/// cached one, so this is a guard against regressions, with §3's cached
/// figure wanted.
const COLD_SORT: Limit =
    Limit::runner(75, "Browse by a swarm sort, cache miss (guard)").wanting(50);
/// §3: facets for the same query (a separate request), p95.
const FACETS: Limit = Limit::spec(100, "Facets for the same query");
/// §3: typeahead / suggest, p95.
const SUGGEST: Limit = Limit::spec(15, "Typeahead / suggest");
/// The zero-result recovery pass (decision B-search-recovery). Its counts
/// share a deadline of 20 ms (`recovery::RECOVERY_BUDGET`), so the p95 of
/// passes that reach it is a little over 20: the guard leaves room for the
/// stop, not for more counting.
const RECOVERY: Limit = Limit::runner(30, "Zero-result recovery pass (decision B-search-recovery)");
/// The server's budget for one `/search` request once it has a slot
/// (`lodestar_api::SEARCH_BUDGET`).
const SEARCH_BUDGET: Duration = Duration::from_secs(10);
/// The same for `/facets` (`crates/api/src/facets.rs`, `BUDGET`).
const FACETS_BUDGET: Duration = Duration::from_secs(5);
/// The same for `/suggest` (`crates/api/src/suggest.rs`, `BUDGET`).
const SUGGEST_BUDGET: Duration = Duration::from_secs(2);
/// Recovery passes timed per class, at most.
const RECOVERY_QUERIES: usize = 100;
/// Matches nothing in the synthetic corpus (its words are drawn from the
/// generator's vocabulary).
const NO_MATCH: &str = "zzqxjnomatch";
/// The deep-cursor class reads this many pages of 50 before timing one.
const DEEP_PAGES: usize = 20;
/// The estimate samples a sixteenth of the documents, so its relative
/// error has a standard deviation of about `1 / sqrt(matches / 16)`
/// (`lodestar_search` `count.rs`). Each query is gated at four of them:
/// 11% at 20,000 matches, 3.6% at 200,000 (the least the API reports as
/// estimated), 1.1% at 2M.
fn estimate_tolerance(exact: usize) -> f64 {
    4.0 / (exact as f64 / 16.0).sqrt()
}
/// Counts checked: smaller ones are always counted exactly.
const ESTIMATE_FROM: usize = 20_000;
/// §3: new torrent → searchable.
const NRT_MAX: Duration = Duration::from_secs(5);
/// Torrents stored one at a time, each timed until it's searchable.
const NRT_ROUNDS: usize = 10;
/// A torrent never indexed fails the run here rather than hanging it.
const NRT_GIVE_UP: Duration = Duration::from_secs(120);
/// §3: Insights overview and stage-page queries (rollups only), p95.
const INSIGHTS: Limit = Limit::spec(50, "Insights overview / stage-page queries (rollups only)");
/// §3: steady-state memory at 10M with default caches, "< 1 GB": decimal,
/// the stricter reading.
const RSS_MAX: u64 = 1_000_000_000;
/// Plan 2026-11-06 RQ8: steady-state memory in low-resource mode, "< 512 MB".
const RSS_MAX_LOW: u64 = 512_000_000;
/// Which memory both limits above count: Lodestar's own, without the
/// library and index files the system keeps loaded and takes back when it
/// needs the room (the owner, `docs/owner-decisions.md` §2.146; for the
/// low-resource limit, the runner's reading of it). Both figures are always
/// reported.
const RSS_HELD: Held = Held::OwnAndShared;
/// The trickle ingest while steady-state RSS is sampled: about the
/// crawler gate's 100 a minute, twice over.
const STEADY_INGEST: u64 = 4;

const USAGE: &str = "\
Usage: search-bench [--torrents N] [--queries N] [--dir PATH] [--seed S] [--no-hot] [--gate]
                    [--only TEXT] [--commit-every N] [--baseline PATH]
                    [--dataset DIR [--built-only] [--low-resource] [--steady-secs N]
                     [--ingest-rate N] [--nrt-rounds N] [--drop-caches]] [--json PATH]

  --torrents N   corpus size (default 1000000)
  --queries N    queries per class (default 300)
  --commit-every N
                 index commits every N torrents (default 200000): fewer,
                 larger segments, as a live index's merges make them
  --dir PATH     keep the store and index here and reuse them next run
  --seed S       generator seed (default 1)
  --no-hot       search without hot columns (no swarm data, text-only
                 ranking, no swarm classes)
  --gate         exit 1 if a p95 target or the NRT budget is missed
  --only TEXT    run only the classes whose name contains TEXT
  --baseline PATH
                 also hold each p95 row to the committed baseline
                 (bench/search/baseline-200k.txt): with --gate, exit 1 when
                 a row is over 4x its baseline and over 1 ms above it, or a
                 baseline row wasn't measured

The NRT check stores 10 more torrents, so a reused --dir grows by 10.

10M mode (bench/README.md):
  --dataset DIR  use (or build once) the persisted dataset for --seed and
                 --torrents in DIR; a dataset with another key is refused.
                 Every §3 row runs (so --no-hot and --only are refused);
                 writing rows use a scratch copy
  --built-only   fail unless DIR holds the finished dataset with an index
                 in this build's format: never build or index anything
  --low-resource the RQ8 rows only, against the low-resource budgets
  --steady-secs N  steady-state RSS: seconds of mixed queries sampled
                 after warm-up (default 60)
  --ingest-rate N  background ingest for new → searchable, torrents a
                 second (default 100)
  --nrt-rounds N rounds timed under that ingest (default 50)
  --drop-caches  drop the OS page cache before cold start (needs root)
  --json PATH    write the report (every row against its §3 budget)";

struct Args {
    torrents: usize,
    queries: usize,
    dir: Option<PathBuf>,
    seed: u64,
    hot: bool,
    gate: bool,
    only: Option<String>,
    commit_every: usize,
    dataset: Option<PathBuf>,
    built_only: bool,
    low_resource: bool,
    steady_secs: u64,
    ingest_rate: u64,
    nrt_rounds: usize,
    drop_caches: bool,
    json: Option<PathBuf>,
    baseline: Option<PathBuf>,
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        torrents: 1_000_000,
        queries: 300,
        dir: None,
        seed: 1,
        hot: true,
        gate: false,
        only: None,
        commit_every: 200_000,
        dataset: None,
        built_only: false,
        low_resource: false,
        steady_secs: 60,
        ingest_rate: 100,
        nrt_rounds: 50,
        drop_caches: false,
        json: None,
        baseline: None,
    };
    let mut it = std::env::args().skip(1);
    let mut dataset_only = None;
    while let Some(arg) = it.next() {
        if [
            "--built-only",
            "--low-resource",
            "--steady-secs",
            "--ingest-rate",
            "--nrt-rounds",
            "--drop-caches",
        ]
        .contains(&arg.as_str())
        {
            dataset_only = Some(arg.clone());
        }
        let mut value = |name: &str| it.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--torrents" => {
                a.torrents = value("--torrents")?.parse().map_err(|_| "bad --torrents")?
            }
            "--queries" => a.queries = value("--queries")?.parse().map_err(|_| "bad --queries")?,
            "--dir" => a.dir = Some(PathBuf::from(value("--dir")?)),
            "--seed" => a.seed = value("--seed")?.parse().map_err(|_| "bad --seed")?,
            "--no-hot" => a.hot = false,
            "--gate" => a.gate = true,
            "--only" => a.only = Some(value("--only")?),
            "--commit-every" => {
                a.commit_every = value("--commit-every")?
                    .parse()
                    .map_err(|_| "bad --commit-every")?
            }
            "--dataset" => a.dataset = Some(PathBuf::from(value("--dataset")?)),
            "--built-only" => a.built_only = true,
            "--low-resource" => a.low_resource = true,
            "--steady-secs" => {
                a.steady_secs = value("--steady-secs")?
                    .parse()
                    .map_err(|_| "bad --steady-secs")?
            }
            "--ingest-rate" => {
                a.ingest_rate = value("--ingest-rate")?
                    .parse()
                    .map_err(|_| "bad --ingest-rate")?
            }
            "--nrt-rounds" => {
                a.nrt_rounds = value("--nrt-rounds")?
                    .parse()
                    .map_err(|_| "bad --nrt-rounds")?
            }
            "--drop-caches" => a.drop_caches = true,
            "--json" => a.json = Some(PathBuf::from(value("--json")?)),
            "--baseline" => a.baseline = Some(PathBuf::from(value("--baseline")?)),
            "-h" | "--help" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n\n{USAGE}")),
        }
    }
    if a.dataset.is_some() && a.dir.is_some() {
        return Err("--dataset and --dir are different corpora: name one".into());
    }
    if a.dataset.is_some() && (!a.hot || a.only.is_some()) {
        // The report must hold every row: no swarm classes, or only
        // some classes, would leave §3 rows out of it.
        return Err("--dataset runs every row: --no-hot and --only don't apply".into());
    }
    if a.dataset.is_some() && a.baseline.is_some() {
        // The baseline is CI's 200k figures; the 10M rows have their own
        // budgets and runner.
        return Err("--baseline is for the 200k run: --dataset doesn't take it".into());
    }
    if let (None, Some(flag)) = (&a.dataset, dataset_only) {
        return Err(format!("{flag} needs --dataset"));
    }
    if a.nrt_rounds == 0 || a.ingest_rate == 0 || a.steady_secs == 0 {
        return Err("--nrt-rounds, --ingest-rate and --steady-secs must be positive".into());
    }
    Ok(a)
}

/// Fills the store with `n` synthetic torrents and indexes them.
fn build(
    store: &mut Store,
    index: &SearchIndex,
    seed: u64,
    n: usize,
    commit_every: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let have = (store.count()? as usize).min(n);
    let mut generator = Generator::new(seed);
    if have < n {
        for _ in 0..have {
            generator.next_torrent();
        }
    }
    let started = Instant::now();
    let mut left = n - have;
    while left > 0 {
        let take = left.min(2000);
        left -= take;
        let synth: Vec<_> = (0..take).map(|_| generator.next_torrent()).collect();
        let infos: Vec<Info> = synth
            .iter()
            .map(|t| Info::parse(&t.info))
            .collect::<Result<_, _>>()?;
        let batch: Vec<NewTorrent<'_>> = synth
            .iter()
            .zip(&infos)
            .map(|(t, info)| NewTorrent {
                info,
                raw_info: None,
                discovered_at: t.discovered_at,
                metadata_at: t.discovered_at + 5,
                extra_flags: 0,
                source: SourceId::new(0).expect("valid"),
            })
            .collect();
        store.insert(&batch)?;
        let done = n - left;
        if done % 100_000 < 2000 {
            eprintln!(
                "  stored {done} ({:.0}/s)",
                (done - have) as f64 / started.elapsed().as_secs_f64()
            );
        }
    }
    // Enrichment (§6), as the writer's background pass stores it. Only
    // missing or outdated records are derived, so a stored corpus is
    // enriched once per parser version.
    let started = Instant::now();
    let mut after = 0;
    let mut enriched = 0;
    while let Some((last, n)) = lodestar_pipeline::enrich::enrich_stored(store, after, 5000)? {
        after = last;
        enriched += n;
    }
    if enriched > 0 {
        eprintln!(
            "  enriched {enriched} ({:.0}/s)",
            enriched as f64 / started.elapsed().as_secs_f64()
        );
    }
    // The index catches up from its watermark, so a new schema version
    // reuses the stored corpus.
    let started = Instant::now();
    let mut indexer = index.writer(512 << 20)?;
    loop {
        let added = indexer.catch_up(store, 20_000)?;
        if added == 0 {
            break;
        }
        if indexer.pending() >= commit_every {
            indexer.commit()?;
            eprintln!(
                "  indexed up to id {} ({:.0}/s)",
                indexer.last_id(),
                indexer.last_id() as f64 / started.elapsed().as_secs_f64()
            );
        }
    }
    indexer.commit()?;
    indexer.finish()?;
    Ok(())
}

/// Hot columns (§7) for every stored torrent, from the synthetic swarm
/// distribution, as the scraper would leave them.
fn hot_columns(store: &Store, seed: u64) -> Result<HotColumns, Box<dyn std::error::Error>> {
    let hot = HotColumns::new();
    let mut after = 0;
    loop {
        let ids = store.ids_after(after, 100_000)?;
        let Some(&last) = ids.last() else {
            break;
        };
        for id in ids {
            let id = id as u64;
            if let Some(s) = synth::swarm(seed, id) {
                hot.set_swarm(id, s);
            }
            hot.touch(id, synth::last_seen(seed, id));
        }
        after = last;
    }
    Ok(hot)
}

/// Words from synthetic names, with how often they occur.
fn vocabulary(seed: u64, sample: usize) -> (Vec<String>, Vec<Vec<String>>) {
    let mut generator = Generator::new(seed);
    let mut freq: HashMap<String, usize> = HashMap::new();
    let mut names = Vec::new();
    for _ in 0..sample {
        let t = generator.next_torrent();
        let Ok(info) = Info::parse(&t.info) else {
            continue;
        };
        let words: Vec<String> = info
            .name
            .decode()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 3)
            .map(str::to_lowercase)
            .collect();
        for w in &words {
            *freq.entry(w.clone()).or_default() += 1;
        }
        if words.len() >= 3 {
            names.push(words);
        }
    }
    let mut by_freq: Vec<(String, usize)> = freq.into_iter().collect();
    by_freq.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    (by_freq.into_iter().map(|(w, _)| w).collect(), names)
}

struct Class {
    name: &'static str,
    /// `None`: reported, not gated.
    target: Option<Limit>,
    /// Empty the browse cache before each query.
    cold: bool,
    sort: Sort,
    queries: Vec<String>,
}

fn classes(seed: u64, per_class: usize, hot: bool) -> Vec<Class> {
    let (words, names) = vocabulary(seed ^ 0x5eed, 20_000);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let common = &words[..words.len().min(100)];
    let rare = &words[words.len() / 2..];
    let mut make = |f: &mut dyn FnMut(&mut ChaCha8Rng) -> String| {
        (0..per_class).map(|_| f(&mut rng)).collect::<Vec<_>>()
    };
    let pick = |rng: &mut ChaCha8Rng, v: &[String]| v.choose(rng).expect("vocabulary").clone();
    let adjacent = |rng: &mut ChaCha8Rng, n: usize| {
        let name = names.choose(rng).expect("names");
        let start = rng.random_range(0..=name.len() - n);
        name[start..start + n].join(" ")
    };
    let browse = [
        "",
        "size:>4GB",
        "ext:mkv",
        "files:>=10 size:<500MB",
        "ext:flac,mp3",
        "private:no size:1GB..8GB",
    ];
    let file_clauses = [
        "file:(ext:mkv size:>1GB)",
        "file:(ext:flac size:>20MB)",
        "file:sample",
        "file:(ext:mp4,mkv -path:sample)",
    ];
    let facets = [
        "type:movie",
        "res:1080p",
        "codec:h265 res:2160p",
        "cat:video>=80",
        "type:music bytes:audio>=50",
        "type:tv junk:<20",
        "year:2015..2020",
        "has:nfo -type:software",
    ];
    let swarm_filters = [
        "seeders:>=5",
        "seeders:>=1 trackers:>=2",
        "seeders:0",
        "dht:>100",
        "leechers:>=10",
        "-seeders:0",
    ];
    let mut out = vec![
        Class {
            name: "1 common word",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| pick(r, common)),
        },
        Class {
            name: "1 rare word",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| pick(r, rare)),
        },
        Class {
            name: "2 words",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| adjacent(r, 2)),
        },
        Class {
            name: "3 words",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| adjacent(r, 3)),
        },
        Class {
            name: "phrase",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| format!("\"{}\"", adjacent(r, 2))),
        },
        Class {
            name: "word + filter",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| {
                format!(
                    "{} {}",
                    pick(r, common),
                    browse[r.random_range(1..browse.len())]
                )
            }),
        },
        // Enrichment facets (§6): keyword tags, multi-valued numbers,
        // junk and category shares.
        Class {
            name: "word + facets",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| {
                format!(
                    "{} {}",
                    pick(r, common),
                    facets[r.random_range(0..facets.len())]
                )
            }),
        },
        // File clauses (§8): the file index first, then the torrent query
        // filtered by the matching torrents.
        Class {
            name: "word + file clause",
            target: Some(WORD_FILE),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| {
                format!(
                    "{} {}",
                    pick(r, common),
                    file_clauses[r.random_range(0..file_clauses.len())]
                )
            }),
        },
        // §3's browse target is for results cached per index generation;
        // the cold figure shows what a cache miss costs.
        Class {
            name: "browse (cached)",
            target: Some(BROWSE),
            cold: false,
            sort: Sort::Discovered { desc: true },
            queries: make(&mut |r| browse[r.random_range(0..browse.len())].to_string()),
        },
        Class {
            name: "browse (cold)",
            target: None,
            cold: true,
            sort: Sort::Discovered { desc: true },
            queries: make(&mut |r| browse[r.random_range(0..browse.len())].to_string()),
        },
    ];
    if !hot {
        return out;
    }
    // Swarm health (§7 hot columns, M4): filters and sorts read the hot
    // columns by torrent id for every match.
    out.extend([
        Class {
            name: "word + swarm filter",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| {
                format!(
                    "{} {}",
                    pick(r, common),
                    swarm_filters[r.random_range(0..swarm_filters.len())]
                )
            }),
        },
        Class {
            name: "word by seeders",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Seeders { desc: true },
            queries: make(&mut |r| pick(r, common)),
        },
        Class {
            name: "trackers:>=3 browse",
            target: Some(BROWSE),
            cold: false,
            sort: Sort::Discovered { desc: true },
            queries: make(&mut |_| "trackers:>=3".to_string()),
        },
        Class {
            name: "browse by seeders",
            target: Some(BROWSE),
            cold: false,
            sort: Sort::Seeders { desc: true },
            queries: make(&mut |r| browse[r.random_range(0..browse.len())].to_string()),
        },
        // A cache miss reads the hot column for every match: the path a
        // fresh epoch takes after each scrape write, so it's guarded too.
        Class {
            name: "by seeders (cold)",
            target: Some(COLD_SORT),
            cold: true,
            sort: Sort::Seeders { desc: true },
            queries: make(&mut |r| browse[r.random_range(0..browse.len())].to_string()),
        },
        Class {
            name: "by trackers (cold)",
            target: Some(COLD_SORT),
            cold: true,
            sort: Sort::Trackers { desc: true },
            queries: make(&mut |r| browse[r.random_range(0..browse.len())].to_string()),
        },
        // Hot predicates under an OR can't be lifted: they run as a
        // constant-score query checking each candidate (`CheckQuery`).
        Class {
            name: "word + OR'd swarm",
            target: Some(KEYWORD),
            cold: false,
            sort: Sort::Relevance,
            queries: make(&mut |r| {
                let a = swarm_filters[r.random_range(0..swarm_filters.len())];
                let b = swarm_filters[r.random_range(0..swarm_filters.len())];
                format!("{} ({a} | {b})", pick(r, common))
            }),
        },
        // `/…/` (RX-1): the trigram prefilter, then each candidate's
        // stored name verified. Words are alphanumeric, so safe as
        // literals.
        Class {
            name: "regex",
            target: Some(REGEX),
            cold: true,
            sort: Sort::Relevance,
            queries: make(&mut |r| match r.random_range(0..4) {
                0 => format!("/{}/", pick(r, rare)),
                1 => {
                    let pair = adjacent(r, 2).replace(' ', "[ ._-]+");
                    format!("/{pair}/")
                }
                2 => format!("/{}.{{0,20}}(19|20)\\d\\d/", pick(r, common)),
                _ => format!("/(?-i){}\\w*/", pick(r, rare)),
            }),
        },
    ]);
    out
}

fn pct(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

/// The §3 row a class answers to.
fn budget_row(target: Option<Limit>) -> &'static str {
    target.map_or("Filter-only browse, cache miss (reported)", |t| t.row)
}

/// Whether a class runs in this mode: low-resource mode (plan RQ8) has
/// no file index and no trigram field, so no file clause and no regex.
fn offered(a: &Args, c: &Class) -> bool {
    !(a.low_resource && (c.name.contains("file") || c.name == "regex"))
}

fn ms_f(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// A p95 row in milliseconds against `target`; `row` names it when there's
/// none.
fn p95_row(id: String, row: &'static str, p95: Duration, target: Option<Limit>) -> Row {
    let Some(t) = target else {
        return Row::measured(id, row, ms_f(p95), "ms", None);
    };
    Row::measured(id, t.row, ms_f(p95), "ms", Some(ms_f(t.at))).limited(t.from, t.wanted.map(ms_f))
}

/// A row this mode doesn't offer, against the limit it would have had.
fn off_row(id: String, target: Option<Limit>, why: &str) -> Row {
    let row = Row::without(
        id,
        budget_row(target),
        "ms",
        target.map(|t| ms_f(t.at)),
        Status::Off(why.into()),
    );
    match target {
        Some(t) => row.limited(t.from, t.wanted.map(ms_f)),
        None => row,
    }
}

/// A table's last column: the limit, whose it is, how the p95 did, and how
/// many queries were cut short.
fn verdict(target: Option<Limit>, p95: Duration, cut: usize) -> String {
    let mut out = match target {
        Some(t) => format!(
            "p95 ≤ {} ms ({}) {}",
            t.at.as_millis(),
            t.from,
            if p95 <= t.at { "PASS" } else { "FAIL" }
        ),
        None => "(not gated)".to_string(),
    };
    if let Some(wanted) = target.and_then(|t| t.wanted) {
        let how = if p95 <= wanted { "within" } else { "over" };
        out += &format!(", {how} the {} ms wanted", wanted.as_millis());
    }
    if cut > 0 {
        out += &format!(", {cut} CUT SHORT");
    }
    out
}

/// The times of one class's requests, and how many of them their budget cut
/// short: those gave part of the answer, or none.
#[derive(Debug, Default)]
struct Times {
    all: Vec<Duration>,
    cut: usize,
    /// The shortest budget that cut one.
    budget: Option<Duration>,
}

impl Times {
    fn push(&mut self, took: Duration) {
        self.all.push(took);
    }

    /// A request `budget` cut short. It counts as at least that long,
    /// however soon it ended: a class can't look fast by giving up.
    fn push_cut(&mut self, took: Duration, budget: Duration) {
        self.all.push(took.max(budget));
        self.cut += 1;
        self.budget = Some(self.budget.map_or(budget, |b| b.min(budget)));
    }

    /// A `/search` request: whether a regex stopped at its budget, or
    /// `None` when the whole request ran out of its own.
    fn push_search(&mut self, took: Duration, stopped: Option<bool>) {
        match stopped {
            Some(false) => self.push(took),
            Some(true) => self.push_cut(took, VERIFY_BUDGET),
            None => self.push_cut(took, SEARCH_BUDGET),
        }
    }

    fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    fn sort(&mut self) {
        self.all.sort();
    }

    /// Of the sorted times.
    fn pct(&self, p: f64) -> Duration {
        pct(&self.all, p)
    }

    fn max(&self) -> Duration {
        *self.all.last().expect("timed")
    }

    /// What the report says of the class's cut requests.
    fn note(&self) -> Option<String> {
        self.budget.map(|budget| {
            format!(
                "{} of {} queries were cut short at their budget, and count as at least {} ms each",
                self.cut,
                self.all.len(),
                budget.as_millis()
            )
        })
    }
}

/// Hits a page of `/search` has, here as by the API's default.
const PAGE: usize = 50;
/// What `/search` reads a new lease for: its first page, found by the pass
/// that counts (`ResultCache::search`). A search that finds nothing, and so
/// takes a recovery pass, starts the same way.
const FIRST_PAGE: FirstRead = FirstRead::Page {
    offset: 0,
    limit: PAGE,
};

/// A new lease as the server's routes take one, for what the route reads
/// first: [`FIRST_PAGE`] for `/search`, `collapse::first_read` for a
/// collapsed one, and [`FirstRead::Count`] for `/facets`
/// (`ResultCache::facets`). Never [`Lease::new`], which reads more.
fn lease_for(
    first: FirstRead,
    index: &Arc<SearchIndex>,
    ast: &Node,
    now: i64,
    sort: Sort,
    cancel: &CancelToken,
) -> lodestar_search::Result<Lease> {
    Lease::new_at(index.clone(), ast, now, 0, sort, first, cancel)
}

/// Runs one request as the server does, with a token and a `budget` of its
/// own, and times it: what it gave, or `None` when it ran out of its budget.
fn request<T>(
    budget: Duration,
    f: impl FnOnce(&CancelToken) -> Result<T, Box<dyn std::error::Error>>,
) -> Result<(Option<T>, Duration), Box<dyn std::error::Error>> {
    let started = Instant::now();
    let cancel = CancelToken::new().with_budget(budget);
    match f(&cancel) {
        Ok(v) => Ok((Some(v), started.elapsed())),
        Err(e) if out_of_time(e.as_ref()) => Ok((None, started.elapsed())),
        Err(e) => Err(e),
    }
}

fn out_of_time(e: &(dyn std::error::Error + 'static)) -> bool {
    matches!(
        e.downcast_ref::<lodestar_search::Error>(),
        Some(lodestar_search::Error::OutOfTime)
    )
}

fn run(
    a: &Args,
    rows: &mut Vec<Row>,
    ds: Option<&dataset::Dataset>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let mut ok = true;
    // Before anything else in this process opens the dataset.
    if let Some(ds) = ds {
        cold_start(a, ds, rows)?;
    }
    let dir = match ds {
        Some(ds) => ds.dir.clone(),
        None => a.dir.clone().unwrap_or_else(|| tmp.path().to_path_buf()),
    };
    std::fs::create_dir_all(&dir)?;
    let db = dir.join(dataset::DB);
    let mut index = SearchIndex::open(&index_dir(&dir.join("index")))?;
    if ds.is_none() {
        let mut store = Store::open(&db, StoreConfig::default())?;
        build(&mut store, &index, a.seed, a.torrents, a.commit_every)?;
        store.checkpoint()?;
    }
    index = index.with_hash_ids(Arc::new(StoreHashes::open(&db, StoreConfig::default())?));
    let reader = Store::open_reader(&db, StoreConfig::default())?;
    if a.hot {
        let hot = match ds {
            // As the server loads them without a snapshot: from SQLite.
            Some(_) => {
                let hot = HotColumns::new();
                reader.load_hot(&hot)?;
                hot
            }
            None => hot_columns(&reader, a.seed)?,
        };
        let hot = Arc::new(hot);
        // Settle the epoch the loading writes started.
        hot.epoch();
        index = index.with_hot(hot);
    }
    let docs = index.num_docs();
    let now = NOW;
    println!("Lodestar search benchmark");
    println!(
        "  corpus      {docs} torrents, {} index segments",
        index.segments()
    );
    println!(
        "  swarm       {}",
        if a.hot {
            "hot columns from the synthetic swarm distribution"
        } else {
            "none (--no-hot)"
        }
    );
    println!("  allocator   {}", serve_env::describe());
    println!(
        "  per class   {} queries, top 50, rows loaded from SQLite\n",
        a.queries
    );
    println!(
        "  {:<24} {:>8} {:>8} {:>8} {:>8} {:>10}  target",
        "class", "p50", "p95", "p99", "max", "mean hits"
    );

    for class in classes(a.seed, a.queries, a.hot)
        .into_iter()
        .filter(|c| a.only.as_deref().is_none_or(|o| c.name.contains(o)))
        .filter(|c| offered(a, c))
    {
        // Warm caches the way a running server would be.
        for q in class.queries.iter().take(20) {
            let ast = parse(q)?;
            index.search_with_fallback(&ast, now, class.sort, 50, 0)?;
        }
        let mut times = Times::default();
        let mut total_hits = 0usize;
        let mut fallbacks = 0usize;
        for q in &class.queries {
            if class.cold {
                index.clear_cache();
            }
            let started = Instant::now();
            let ast = parse(q)?;
            // As the API searches: with the stem tier when few match.
            let (results, stemmed) = index.search_with_fallback(&ast, now, class.sort, 50, 0)?;
            fallbacks += usize::from(stemmed);
            for h in &results.hits {
                reader.torrent(h.id as i64)?;
            }
            // This path compiles under a token of its own, and its results
            // don't say that a regex stopped at its budget: the time does.
            let took = started.elapsed();
            if took >= VERIFY_BUDGET && ast.has_regex() {
                times.push_cut(took, VERIFY_BUDGET);
            } else {
                times.push(took);
            }
            total_hits += results.total;
        }
        times.sort();
        let p95 = times.pct(0.95);
        ok &= class.target.is_none_or(|t| p95 <= t.at);
        rows.push(
            p95_row(
                format!("search.{}.p95", slug(class.name)),
                budget_row(class.target),
                p95,
                class.target,
            )
            .noted(times.note()),
        );
        let ms = |d: Duration| format!("{:.2}", d.as_secs_f64() * 1000.0);
        println!(
            "  {:<24} {:>8} {:>8} {:>8} {:>8} {:>10}  {}",
            class.name,
            ms(times.pct(0.5)),
            ms(p95),
            ms(times.pct(0.99)),
            ms(times.max()),
            total_hits / class.queries.len(),
            verdict(class.target, p95, times.cut)
        );
        if fallbacks > 0 {
            println!("  {:<24} {fallbacks} widened by the stem tier", "");
        }
    }
    ok &= api_path(a, &index, &reader, now, rows)?;
    collapse_path(a, &index, &reader, now, rows)?;
    ok &= recovery_path(a, &index, now, rows)?;
    if a.low_resource {
        // RQ8: not offered in low-resource mode, so never a pass.
        const NO_FILES: &str = "low-resource mode has no file index";
        const NO_TRIGRAMS: &str = "low-resource mode has no trigram field";
        rows.push(off_row(
            "search.broad-file-cold.p95".into(),
            Some(FILE),
            NO_FILES,
        ));
        rows.push(off_row(
            "search.broad-file-warm.p95".into(),
            Some(FILE),
            NO_FILES,
        ));
        // Every class `offered()` drops, with its `/search` and recovery
        // rows, so an off row is never mistaken for one that went missing.
        for class in classes(a.seed, 1, a.hot)
            .into_iter()
            .filter(|c| !offered(a, c))
        {
            let regex = class.name == "regex";
            let why = if regex { NO_TRIGRAMS } else { NO_FILES };
            let name = slug(class.name);
            rows.push(off_row(format!("search.{name}.p95"), class.target, why));
            rows.push(off_row(format!("search.api.{name}.p95"), class.target, why));
            // A regex's recovery is never timed (`recovery_path`).
            if !regex {
                rows.push(off_row(
                    format!("search.recovery.{name}.p95"),
                    Some(RECOVERY),
                    why,
                ));
            }
        }
    } else {
        ok &= file_sets_path(a, &index, &reader, &db, now, rows)?;
    }
    ok &= facets_path(a, &index, now, rows)?;
    ok &= suggest_path(a, &index, &reader, now, rows)?;
    let Some(ds) = ds else {
        ok &= nrt(a, &index, &db, rows)?;
        return Ok(ok);
    };
    ok &= insights_path(&reader, rows)?;
    drop((index, reader));
    // The rows that write, on a scratch copy: the dataset stays as built.
    let scratch = dataset::scratch(ds)?;
    let mut titles = None;
    let written = (|| {
        let mut index = SearchIndex::open(&index_dir(&scratch.join("index")))?;
        titles = Some(Arc::clone(index.titles()));
        let db = scratch.join(dataset::DB);
        index = index.with_hash_ids(Arc::new(StoreHashes::open(&db, StoreConfig::default())?));
        let reader = Store::open_reader(&db, StoreConfig::default())?;
        if a.hot {
            let hot = HotColumns::new();
            reader.load_hot(&hot)?;
            hot.epoch();
            index = index.with_hot(Arc::new(hot));
        }
        let mut ok = steady_rss(a, ds, &index, &reader, &db, now, rows)?;
        drop(reader);
        ok &= nrt(a, &index, &db, rows)?;
        ok &= nrt_under_ingest(a, &index, &db, rows)?;
        Ok::<_, Box<dyn std::error::Error>>(ok)
    })();
    // A title build the live indexers started may still be writing in
    // the copy: it ends before the copy is removed (X-bench-scratch-race).
    let removed = if titles.as_ref().is_none_or(|t| t.close(BACKGROUND_WAIT)) {
        dataset::drop_scratch(ds)
    } else {
        Err(std::io::Error::other(
            "a title build in the scratch copy didn't end",
        ))
    };
    // The run's own error first: a failed removal mustn't hide it.
    ok &= written?;
    removed?;
    if a.low_resource {
        // The switches architecture §3 names for the mode that this build
        // doesn't have: until it does, the mode isn't what was measured.
        for (id, what) in [
            ("low_resource.switch.trigram_off", "the trigram field"),
            ("low_resource.switch.file_index_off", "the file index"),
            (
                "low_resource.switch.small_caches_and_merge_threads",
                "smaller caches and fewer merge threads",
            ),
        ] {
            rows.push(Row::without(
                id,
                "Low-resource mode (§3, plan RQ8)",
                "",
                None,
                Status::Unavailable(format!("this build has no low-resource switch for {what}")),
            ));
        }
    }
    Ok(ok)
}

/// How long the bench waits for background work in its scratch copy to
/// end before removing it.
const BACKGROUND_WAIT: Duration = Duration::from_secs(120);

/// New torrent → searchable (§3) over the whole corpus, through a live
/// indexer at its production settings ([`LiveConfig::default`]): each
/// round stores one torrent and times it until the index counts it.
/// Gated on the slowest round.
fn nrt(
    a: &Args,
    index: &SearchIndex,
    db: &Path,
    rows: &mut Vec<Row>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mut store = Store::open(db, StoreConfig::default())?;
    let live = LiveIndexer::spawn(
        index.clone(),
        Store::open_reader(db, StoreConfig::default())?,
        LiveConfig::default(),
    )?;
    // Another seed: torrents the corpus doesn't have.
    let mut generator = Generator::new(a.seed ^ 0x6e72_7400);
    let stats = live.stats();
    let mut times = Vec::with_capacity(NRT_ROUNDS);
    let mut rounds = Vec::with_capacity(NRT_ROUNDS);
    // What each round took and was waiting for (X-bench-nrt-rounds), also
    // when the run ends early.
    let explain = |rounds: &[String]| {
        println!(
            "\n  each round, storing + searchable{}: {}",
            if Stalled::now().0.is_some() {
                " (waits for disk, processor)"
            } else {
                ""
            },
            rounds.join(", ")
        );
        let last = stats
            .last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(e) = last.as_ref() {
            println!("  the indexer's last error: {e}");
        }
    };
    let errors = || stats.errors.load(std::sync::atomic::Ordering::Relaxed);
    let round = |stored: Duration, took: Duration, stalled: Stalled, failed: u64| {
        format!(
            "{:.2}+{:.2} s{}{}",
            stored.as_secs_f64(),
            took.as_secs_f64(),
            stalled.since(Stalled::now()),
            match errors() - failed {
                0 => String::new(),
                n => format!(" with {n} indexer errors"),
            }
        )
    };
    for _ in 0..NRT_ROUNDS {
        let t = generator.next_torrent();
        let info = Info::parse(&t.info)?;
        let want = index.num_docs() + 1;
        let (stalled, failed, storing) = (Stalled::now(), errors(), Instant::now());
        store.insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: t.discovered_at,
            metadata_at: t.discovered_at + 5,
            extra_flags: 0,
            source: SourceId::new(0).expect("valid"),
        }])?;
        let stored = storing.elapsed();
        let started = Instant::now();
        while index.num_docs() < want {
            if started.elapsed() > NRT_GIVE_UP {
                rounds.push(round(stored, started.elapsed(), stalled, failed));
                explain(&rounds);
                live.stop_and_finish()?;
                return Err("the live indexer never indexed a new torrent".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let took = started.elapsed();
        times.push(took);
        rounds.push(round(stored, took, stalled, failed));
    }
    explain(&rounds);
    // Its merges end too: the scratch copy is removed after (X-bench-scratch-race).
    live.stop_and_finish()?;
    times.sort();
    let worst = *times.last().expect("rounds");
    let pass = worst <= NRT_MAX;
    rows.push(
        Row::measured(
            "nrt.idle.max",
            "New torrent → searchable",
            worst.as_secs_f64(),
            "s",
            Some(NRT_MAX.as_secs_f64()),
        )
        .limited(SPEC, None),
    );
    let secs = |d: Duration| format!("{:.2} s", d.as_secs_f64());
    println!(
        "\n  new torrent → searchable ({NRT_ROUNDS} rounds, production live indexer): p50 {}, max {}  max < {} s (§3) {}",
        secs(pct(&times, 0.5)),
        secs(worst),
        NRT_MAX.as_secs(),
        if pass { "PASS" } else { "FAIL" }
    );
    Ok(pass)
}

/// How long, in all, some task on this machine has waited for its disk
/// and for its processor (Linux's `/proc/pressure`), this process's own
/// waits included. `None` where the system doesn't say. Reading it adds no
/// load.
#[derive(Clone, Copy)]
struct Stalled(Option<[u64; 2]>);

impl Stalled {
    fn now() -> Stalled {
        let read = |what: &str| {
            std::fs::read_to_string(format!("/proc/pressure/{what}"))
                .ok()
                .and_then(|text| some_total(&text))
        };
        Stalled(read("io").zip(read("cpu")).map(|(io, cpu)| [io, cpu]))
    }

    /// The waits from `self` to `end`, for a line of rounds.
    fn since(self, end: Stalled) -> String {
        match (self.0, end.0) {
            (Some(a), Some(b)) => {
                let s = |i: usize| b[i].saturating_sub(a[i]) as f64 / 1e6;
                format!(" ({:.2}, {:.2})", s(0), s(1))
            }
            _ => String::new(),
        }
    }
}

/// The microseconds in a pressure file's `some … total=` field.
fn some_total(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    line.split_once("total=")?.1.trim().parse().ok()
}

/// The classes as `/search` runs them: a lease and its first page (gated
/// like the table above), a page [`DEEP_PAGES`] deep through cursors
/// (reported), and the count estimates against exact counts (gated).
fn api_path(
    a: &Args,
    index: &SearchIndex,
    reader: &Store,
    now: i64,
    rows: &mut Vec<Row>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let index = Arc::new(index.clone());
    let ms = |d: Duration| format!("{:.2}", d.as_secs_f64() * 1000.0);
    println!(
        "\n  as /search runs them: a searcher lease and its first page; then page {DEEP_PAGES} through cursors"
    );
    println!(
        "  {:<24} {:>8} {:>8} {:>8} {:>10} {:>10}  target",
        "class", "p50", "p95", "max", "deep p95", "checked"
    );
    let mut ok = true;
    // The worst error as a share of its query's tolerance, and the
    // worst error itself.
    let mut worst: f64 = 0.0;
    let mut worst_err: f64 = 0.0;
    for class in classes(a.seed, a.queries, a.hot)
        .into_iter()
        .filter(|c| a.only.as_deref().is_none_or(|o| c.name.contains(o)))
        .filter(|c| offered(a, c))
    {
        let mut times = Times::default();
        let mut deep = Times::default();
        let mut estimated = 0usize;
        // One page and its rows: a request of its own, like every page of
        // a real client's.
        let page_of = |lease: &Lease, start: Start, cancel: &CancelToken| {
            let page = lease.page(start, PAGE, cancel)?;
            for h in &page.hits {
                reader.torrent(h.id as i64)?;
            }
            Ok::<_, Box<dyn std::error::Error>>(page)
        };
        for (n, q) in class.queries.iter().enumerate() {
            if class.cold {
                index.clear_cache();
            }
            let (answer, took) = request(SEARCH_BUDGET, |cancel| {
                let ast = parse(q)?.without_hidden();
                let lease = lease_for(FIRST_PAGE, &index, &ast, now, class.sort, cancel)?;
                let page = page_of(&lease, Start::Offset(0), cancel)?;
                Ok((lease, page))
            })?;
            // Part of the answer: a real client is told so.
            let stopped = answer.as_ref().map(|(lease, _)| lease.regex_stopped());
            times.push_search(took, stopped);
            let Some((lease, page)) = answer else {
                continue;
            };
            // The estimate's error, wherever it sampled and enough match
            // for the count to be one an index would estimate at scale.
            // Not of a regex that stopped: its matches are a part.
            if stopped == Some(false) {
                let cancel = CancelToken::new();
                let sampled = lease.sampled_estimate(&cancel)?;
                let exact = lease.exact_total(&cancel)?.value;
                if sampled.approx && exact >= ESTIMATE_FROM {
                    estimated += 1;
                    let err = (sampled.value as f64 - exact as f64).abs() / exact as f64;
                    worst = worst.max(err / estimate_tolerance(exact));
                    worst_err = worst_err.max(err);
                }
            }
            // Deep pages for a sample: each cursor page scans the
            // matches again, so they cost about a first page each. A page
            // of a regex that stopped is part of the answer however deep it
            // is, so it counts as cut, too.
            if n % 10 == 0 {
                let mut next = page.next;
                for _ in 1..DEEP_PAGES {
                    let Some(p) = next else { break };
                    next = lease.page(Start::After(p), PAGE, &CancelToken::new())?.next;
                }
                if let Some(p) = next {
                    let (page, took) = request(SEARCH_BUDGET, |cancel| {
                        page_of(&lease, Start::After(p), cancel)
                    })?;
                    deep.push_search(took, page.map(|_| lease.regex_stopped()));
                }
            }
        }
        times.sort();
        deep.sort();
        let p95 = times.pct(0.95);
        ok &= class.target.is_none_or(|t| p95 <= t.at);
        rows.push(
            p95_row(
                format!("search.api.{}.p95", slug(class.name)),
                budget_row(class.target),
                p95,
                class.target,
            )
            .noted(times.note()),
        );
        if !deep.is_empty() {
            rows.push(
                p95_row(
                    format!("search.api.{}.deep.p95", slug(class.name)),
                    "Keyword search, a page deep through cursors (reported)",
                    deep.pct(0.95),
                    None,
                )
                .noted(deep.note()),
            );
        }
        println!(
            "  {:<24} {:>8} {:>8} {:>8} {:>10} {:>10}  {}",
            class.name,
            ms(times.pct(0.5)),
            ms(p95),
            ms(times.max()),
            if deep.is_empty() {
                "—".to_string()
            } else {
                ms(deep.pct(0.95))
            },
            estimated,
            verdict(class.target, p95, times.cut)
        );
    }
    let pass = worst <= 1.0;
    rows.push(
        Row::measured(
            "search.count-estimate.worst-share-of-tolerance",
            "Keyword search: count \"≈\" above 100k hits",
            worst,
            "share",
            Some(1.0),
        )
        .limited(RUNNER, None),
    );
    println!(
        "  count estimates: worst error {:.2}%, {:.0}% of its query's tolerance (4σ) {}",
        worst_err * 100.0,
        worst * 100.0,
        if pass { "PASS" } else { "FAIL" }
    );
    Ok(ok && pass)
}

/// The keyword classes as `/search?collapse=group` runs them (GS-3): a
/// lease, its groups count, the first collapsed page of 50 and its rows.
/// Reported against [`KEYWORD`]'s figure, not gated (module docs).
fn collapse_path(
    a: &Args,
    index: &SearchIndex,
    reader: &Store,
    now: i64,
    rows: &mut Vec<Row>,
) -> Result<(), Box<dyn std::error::Error>> {
    use lodestar_search::collapse;
    let index = Arc::new(index.clone());
    let ms = |d: Duration| format!("{:.2}", d.as_secs_f64() * 1000.0);
    let of = |sorted: &[Duration]| {
        if sorted.is_empty() {
            "—".to_string()
        } else {
            ms(pct(sorted, 0.95))
        }
    };
    println!("\n  collapse=group (GS-3): a lease, the groups count and the first collapsed page");
    println!(
        "  {:<24} {:>8} {:>8} {:>8} {:>10} {:>10} {:>10} {:>12}  target",
        "class", "p50", "p95", "max", "groups95", "page95", "cursor95", "torr/groups"
    );
    for class in classes(a.seed, a.queries, a.hot).into_iter().filter(|c| {
        matches!(c.target, Some(KEYWORD | WORD_FILE))
            && !c.cold
            && a.only.as_deref().is_none_or(|o| c.name.contains(o))
    }) {
        let mut times = Times::default();
        let (mut counting, mut paging, mut cursor) = (Vec::new(), Vec::new(), Vec::new());
        let (mut torrents, mut groups) = (0usize, 0usize);
        for q in &class.queries {
            let (answer, took) = request(SEARCH_BUDGET, |cancel| {
                let ast = parse(q)?.without_hidden();
                let first = collapse::first_read(0, PAGE);
                let lease = lease_for(first, &index, &ast, now, class.sort, cancel)?;
                if let Err(why) = collapse::available(&lease) {
                    return Ok(Err(why));
                }
                let t = Instant::now();
                let g = collapse::groups(&lease, false, cancel)?;
                counting.push(t.elapsed());
                let t = Instant::now();
                let page = collapse::page(&lease, Start::Offset(0), PAGE, cancel)?;
                paging.push(t.elapsed());
                for r in &page.rows {
                    reader.torrent(r.hit.id as i64)?;
                }
                Ok(Ok((lease, g, page)))
            })?;
            let (lease, g, page) = match answer {
                Some(Ok(answer)) => answer,
                Some(Err(why)) => {
                    println!("  {:<24} ungrouped: {}", class.name, why.code());
                    break;
                }
                None => {
                    times.push_cut(took, SEARCH_BUDGET);
                    continue;
                }
            };
            times.push(took);
            // The second page, from the first's cursor: the path that
            // checks groups served before. Timed apart, after the total
            // (a first request never reads it).
            if let Some(next) = page.next {
                let t = Instant::now();
                collapse::page(&lease, Start::After(next), PAGE, &CancelToken::new())?;
                cursor.push(t.elapsed());
            }
            torrents += lease.total().value;
            groups += g.value;
        }
        if times.is_empty() {
            continue;
        }
        times.sort();
        counting.sort();
        paging.sort();
        cursor.sort();
        let p95 = times.pct(0.95);
        // Reported for G-v07-scale, never gated here.
        rows.push(
            p95_row(
                format!("search.collapse.{}.p95", slug(class.name)),
                "Keyword search with collapse=group (reported, G-v07-scale)",
                p95,
                None,
            )
            .noted(times.note()),
        );
        println!(
            "  {:<24} {:>8} {:>8} {:>8} {:>10} {:>10} {:>10} {:>12.2}  p95 ≤ {} ms {} {}",
            class.name,
            ms(times.pct(0.5)),
            ms(p95),
            ms(times.max()),
            of(&counting),
            of(&paging),
            of(&cursor),
            torrents as f64 / groups.max(1) as f64,
            KEYWORD.at.as_millis(),
            if p95 <= KEYWORD.at { "within" } else { "over" },
            verdict(None, p95, times.cut)
        );
    }
    Ok(())
}

/// Zero-result recovery as `/search` runs it: each class's queries with
/// [`NO_MATCH`] appended, a lease that finds nothing (timed, reported),
/// then the recovery pass on that lease (gated at [`RECOVERY`]).
/// Every query is restricted as the API's default visibility restricts
/// it: filter-hidden torrents left out and Adult hidden.
fn recovery_path(
    a: &Args,
    index: &SearchIndex,
    now: i64,
    rows: &mut Vec<Row>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let index = Arc::new(index.clone());
    let adult_hidden = [Node::Not {
        of: Box::new(Node::Tag {
            key: TagKey::Type,
            any: vec!["adult".into()],
        }),
    }];
    let shown = |n: Node| with_filters(n.without_hidden(), &adult_hidden);
    let ms = |d: Duration| format!("{:.2}", d.as_secs_f64() * 1000.0);
    println!("\n  zero results: each class with a word nothing matches, then the recovery pass");
    println!(
        "  {:<24} {:>8} {:>8} {:>8} {:>8} {:>8}  target",
        "class", "search95", "p50", "p95", "max", "cut"
    );
    let mut ok = true;
    for class in classes(a.seed, a.queries.min(RECOVERY_QUERIES), a.hot)
        .into_iter()
        .filter(|c| a.only.as_deref().is_none_or(|o| c.name.contains(o)))
        // Each removal keeps the `/…/` clause and verifies its candidates
        // again, so a regex's recovery is cut by the budget by design
        // (RX-1); the regex class itself is timed above.
        .filter(|c| c.name != "regex")
        .filter(|c| offered(a, c))
    {
        let mut searches = Vec::with_capacity(class.queries.len());
        let mut times = Times::default();
        for q in &class.queries {
            if class.cold {
                index.clear_cache();
            }
            let ast = parse(&format!("{q} {NO_MATCH}"))?;
            // The search and its recovery are one request, with one token. A
            // search that finds nothing in 10 s stops the run: there'd be
            // no recovery to time.
            let cancel = CancelToken::new().with_budget(SEARCH_BUDGET);
            let started = Instant::now();
            let query = shown(ast.clone());
            let lease = lease_for(FIRST_PAGE, &index, &query, now, class.sort, &cancel)?;
            searches.push(started.elapsed());
            if lease.total().value != 0 {
                return Err(format!("{q} {NO_MATCH}: matched {}", lease.total().value).into());
            }
            let removals = recovery::removals(&ast);
            if removals.is_empty() {
                continue;
            }
            let started = Instant::now();
            let queries: Vec<Node> = removals.into_iter().map(|(_, w)| shown(w)).collect();
            let totals = recovery::totals_on(&lease, &queries, &cancel, recovery::RECOVERY_BUDGET)?;
            let took = started.elapsed();
            if totals.iter().any(Option::is_none) {
                times.push_cut(took, recovery::RECOVERY_BUDGET);
            } else {
                times.push(took);
            }
        }
        // A browse of everything has one clause with the word: nothing
        // to remove, so nothing to time.
        if times.is_empty() {
            continue;
        }
        searches.sort();
        times.sort();
        let p95 = times.pct(0.95);
        ok &= p95 <= RECOVERY.at;
        rows.push(
            p95_row(
                format!("search.recovery.{}.p95", slug(class.name)),
                RECOVERY.row,
                p95,
                Some(RECOVERY),
            )
            .noted(times.note()),
        );
        println!(
            "  {:<24} {:>8} {:>8} {:>8} {:>8} {:>8}  {}",
            class.name,
            ms(pct(&searches, 0.95)),
            ms(times.pct(0.5)),
            ms(p95),
            ms(times.max()),
            times.cut,
            // Its own column says how many were cut.
            verdict(Some(RECOVERY), p95, 0)
        );
    }
    Ok(ok)
}

/// Broad `file:(…)` clauses, which match a large share of the corpus
/// (X-search-files-perf): the torrents each matches and the bytes its
/// id sets need against the file-set cache's budget, then the search
/// with a cold cache (emptied before each query) and a warm one (all the
/// clauses in turn, so they compete for the budget), with the warm
/// loop's cache hit rate. A concurrent cold class (four size clauses at
/// once, one reader each) is reported, not gated. Cold and warm are both gated at
/// [`FILE`], §3's file-level row.
fn file_sets_path(
    a: &Args,
    index: &SearchIndex,
    reader: &Store,
    db: &std::path::Path,
    now: i64,
    rows: &mut Vec<Row>,
) -> Result<bool, Box<dyn std::error::Error>> {
    if a.only
        .as_deref()
        .is_some_and(|o| !"broad file clauses".contains(o))
    {
        return Ok(true);
    }
    let broad = [
        "file:mkv",
        "file:(ext:mkv)",
        "file:(ext:srt)",
        "file:(ext:flac,mp3)",
        "file:(ext:jpg)",
        "file:(size:>100MB)",
        "file:(ext:mkv,mp4,avi -path:sample)",
        "file:(size:>1GB)",
        "file:(ext:mkv size:>1GB)",
    ];
    let (words, _) = vocabulary(a.seed ^ 0x5eed, 20_000);
    let common = &words[..words.len().min(100)];
    let mut rng = ChaCha8Rng::seed_from_u64(a.seed ^ 0xf11e5);
    let ms = |d: Duration| format!("{:.2}", d.as_secs_f64() * 1000.0);
    let search = |q: &str| -> Result<Duration, Box<dyn std::error::Error>> {
        let started = Instant::now();
        let ast = parse(q)?;
        let (results, _) = index.search_with_fallback(&ast, now, Sort::Relevance, 50, 0)?;
        for h in &results.hits {
            reader.torrent(h.id as i64)?;
        }
        Ok(started.elapsed())
    };
    println!("\n  broad file clauses: the file-set cache at scale");
    // Each clause's cold time, three runs with the cache emptied each
    // time: the best and the median, its cost against the corpus size
    // (X-search-files-3).
    println!(
        "  {:<36} {:>10} {:>10} {:>10} {:>10} {:>10}",
        "clause", "torrents", "ids×8 MiB", "cached MiB", "cold best", "cold med"
    );
    for q in broad {
        let ast = parse(q)?;
        let mut runs = [Duration::ZERO; 3];
        let mut matched = 0;
        for run in &mut runs {
            index.clear_cache();
            let started = Instant::now();
            matched = index.search(&index.query(&ast, now), 1)?.total;
            *run = started.elapsed();
        }
        runs.sort();
        let cached = index.cache_usage().file_set_bytes;
        let mib = |b: f64| format!("{:.2}", b / f64::from(1 << 20));
        println!(
            "  {:<36} {:>10} {:>10} {:>10} {:>10} {:>10}",
            q,
            matched,
            mib(matched as f64 * 8.0),
            mib(cached as f64),
            ms(runs[0]),
            ms(runs[1])
        );
    }
    let mut cold = Vec::with_capacity(a.queries);
    let mut warm = Vec::with_capacity(a.queries);
    let queries: Vec<String> = (0..a.queries)
        .map(|i| {
            let clause = broad[i % broad.len()];
            // Half alone (a browse), half under a common word.
            if i % 2 == 0 {
                clause.to_string()
            } else {
                format!("{} {clause}", common.choose(&mut rng).expect("vocabulary"))
            }
        })
        .collect();
    for q in &queries {
        index.clear_cache();
        cold.push(search(q)?);
    }
    // Four different size clauses at once, the cache emptied before each
    // round: what concurrent cold users see (X-file-clause-cold). Every
    // thread's time is one sample.
    let mut cold4 = Vec::with_capacity(a.queries);
    let mut readers = (0..4)
        .map(|_| Store::open_reader(db, StoreConfig::default()))
        .collect::<Result<Vec<_>, _>>()?;
    let sizes = [10, 25, 50, 100, 200, 400, 700, 1000];
    for round in 0..a.queries.div_ceil(4) {
        index.clear_cache();
        let qs: Vec<String> = (0..4)
            .map(|k| format!("file:(size:>{}MB)", sizes[(round * 4 + k) % sizes.len()]))
            .collect();
        // A `Store` reader is one SQLite connection, so each thread owns one,
        // opened once and handed back each round. The barrier starts the four
        // timers together, so the queries overlap.
        let barrier = std::sync::Barrier::new(4);
        let done = std::thread::scope(|s| {
            let hs: Vec<_> = std::mem::take(&mut readers)
                .into_iter()
                .zip(&qs)
                .map(|(r, q)| {
                    let barrier = &barrier;
                    s.spawn(move || -> Result<(Duration, Store), String> {
                        barrier.wait();
                        let started = Instant::now();
                        let ast = parse(q).map_err(|e| e.to_string())?;
                        let (res, _) = index
                            .search_with_fallback(&ast, now, Sort::Relevance, 50, 0)
                            .map_err(|e| e.to_string())?;
                        for h in &res.hits {
                            r.torrent(h.id as i64).map_err(|e| e.to_string())?;
                        }
                        Ok((started.elapsed(), r))
                    })
                })
                .collect();
            hs.into_iter()
                .map(|h| h.join().expect("cold4 thread"))
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| format!("cold4: {e}"))?;
        let times: Vec<Duration> = done
            .into_iter()
            .map(|(t, r)| {
                readers.push(r);
                t
            })
            .collect();
        cold4.extend(times);
    }
    index.clear_cache();
    for q in queries.iter().take(broad.len() * 2) {
        search(q)?;
    }
    let (hits0, misses0) = index.file_cache_hits();
    for q in &queries {
        warm.push(search(q)?);
    }
    let (hits, misses) = index.file_cache_hits();
    let (hits, misses) = (hits - hits0, misses - misses0);
    let usage = index.cache_usage();
    println!(
        "  warm cache: {:.1}% of segment lookups hit; {} sets, {:.2} MiB held",
        100.0 * hits as f64 / (hits + misses).max(1) as f64,
        usage.file_set_entries,
        usage.file_set_bytes as f64 / f64::from(1 << 20)
    );
    println!(
        "  {:<30} {:>8} {:>8} {:>8} {:>8}  target",
        "class", "p50", "p95", "p99", "max"
    );
    let mut ok = true;
    for (name, times, target) in [
        ("broad file (cold)", &mut cold, Some(FILE)),
        // Reported, not gated, until the size index is decided.
        ("broad file (cold, 4 at once)", &mut cold4, None),
        ("broad file (warm)", &mut warm, Some(FILE)),
    ] {
        times.sort();
        let p95 = pct(times, 0.95);
        ok &= target.is_none_or(|t| p95 <= t.at);
        rows.push(p95_row(
            format!("search.{}.p95", slug(name)),
            "File-level query, four at once (reported)",
            p95,
            target,
        ));
        println!(
            "  {:<30} {:>8} {:>8} {:>8} {:>8}  {}",
            name,
            ms(pct(times, 0.5)),
            ms(p95),
            ms(pct(times, 0.99)),
            ms(*times.last().expect("queries")),
            verdict(target, p95, 0)
        );
    }
    Ok(ok)
}

/// `/facets` as the API runs it: a lease for the query, then every term
/// facet and histogram over it. "broad word" is one pass for all groups;
/// the selections add one disjunctive pass each.
fn facets_path(
    a: &Args,
    index: &SearchIndex,
    now: i64,
    rows: &mut Vec<Row>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let index = Arc::new(index.clone());
    let (words, _) = vocabulary(a.seed ^ 0x5eed, 20_000);
    let common = &words[..words.len().min(100)];
    let mut rng = ChaCha8Rng::seed_from_u64(a.seed ^ 0xface7);
    let selections = [
        "res:1080p,2160p",
        "type:movie,tv",
        "ext:mkv -ext:exe",
        "lang:en private:no",
        "res:1080p type:movie",
    ];
    let mut broad = Vec::new();
    let mut selected = Vec::new();
    for _ in 0..a.queries {
        let w = common.choose(&mut rng).expect("vocabulary");
        broad.push(w.clone());
        let s = selections[rng.random_range(0..selections.len())];
        selected.push(format!("{w} {s}"));
    }
    // The whole corpus: the shared pass at its widest (sampled at scale).
    let browse = vec![String::new(); a.queries.min(50)];
    // Browsing with selections: the widest disjunctive passes, each over
    // most of the corpus (near the sampling threshold at 1M torrents).
    let browse_selected: Vec<String> = (0..a.queries.min(50))
        .map(|i| selections[i % selections.len()].to_string())
        .collect();
    let ms = |d: Duration| format!("{:.2}", d.as_secs_f64() * 1000.0);
    println!("\n  /facets: a lease, then every term facet and histogram");
    println!(
        "  {:<24} {:>8} {:>8} {:>8} {:>10}  target",
        "class", "p50", "p95", "max", "mean hits"
    );
    let mut ok = true;
    for (name, queries) in [
        ("broad word", &broad),
        ("word + selections", &selected),
        ("browse everything", &browse),
        ("browse + selections", &browse_selected),
    ] {
        let mut times = Times::default();
        let mut hits = 0usize;
        for q in queries {
            let (got, took) = request(FACETS_BUDGET, |cancel| {
                let ast = parse(q)?.without_hidden();
                let lease =
                    lease_for(FirstRead::Count, &index, &ast, now, Sort::Relevance, cancel)?;
                Ok(facets(&lease, &ast, &[], &FacetParams::default(), cancel)?)
            })?;
            match got {
                Some(got) => {
                    times.push(took);
                    hits += got.matches as usize;
                }
                None => times.push_cut(took, FACETS_BUDGET),
            }
        }
        times.sort();
        let p95 = times.pct(0.95);
        ok &= p95 <= FACETS.at;
        rows.push(
            p95_row(
                format!("facets.{}.p95", slug(name)),
                FACETS.row,
                p95,
                Some(FACETS),
            )
            .noted(times.note()),
        );
        println!(
            "  {:<24} {:>8} {:>8} {:>8} {:>10}  {}",
            name,
            ms(times.pct(0.5)),
            ms(p95),
            ms(times.max()),
            hits / queries.len(),
            verdict(Some(FACETS), p95, times.cut)
        );
    }
    Ok(ok)
}

/// Runs `f`, sampling the resident set every few milliseconds: its
/// result and the highest sample.
fn peak_rss<T>(f: impl FnOnce() -> T) -> (T, Option<u64>) {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let done = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(AtomicU64::new(memory::resident().unwrap_or(0)));
    let sampler = {
        let (done, peak) = (done.clone(), peak.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                if let Some(r) = memory::resident() {
                    peak.fetch_max(r, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };
    let out = f();
    done.store(true, Ordering::Relaxed);
    let _ = sampler.join();
    if let Some(r) = memory::resident() {
        peak.fetch_max(r, Ordering::Relaxed);
    }
    let p = peak.load(Ordering::Relaxed);
    (out, (p > 0).then_some(p))
}

/// `/suggest` as the API runs it, per kind of item, after building the
/// title FST from the store (its build time and memory are reported).
fn suggest_path(
    a: &Args,
    index: &SearchIndex,
    store: &Store,
    now: i64,
    rows: &mut Vec<Row>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let base = memory::resident();
    let started = Instant::now();
    let (built, build_peak) = peak_rss(|| index.titles().rebuild_from(store));
    built?;
    let built = started.elapsed();
    let steady = memory::resident();
    let set = index.titles().current().ok_or("no title set")?;
    println!(
        "\n  /suggest: title FST of {} titles from {} torrents, built in {:.1} s, {:.1} MB in memory",
        set.len(),
        set.torrents(),
        built.as_secs_f64(),
        set.memory_bytes() as f64 / 1e6
    );
    // A swap: the old set serves while the new directory's set builds,
    // in its own folder as the server builds it (X-import-drain-memory).
    // It reads through the bench's store connection, which maps the file
    // (the server's builder reads unmapped), so file-backed pages of the
    // store can show in this peak where the server's wouldn't.
    let swap_dir = tempfile::tempdir()?;
    let (second, swap_peak) =
        peak_rss(|| suggest::TitleSet::build_in(store, Some(swap_dir.path())));
    let second = second?;
    let mb = |b: Option<u64>, from: Option<u64>| match (b, from) {
        (Some(b), Some(f)) => format!("{:+.0} MB", (b as f64 - f as f64) / 1e6),
        _ => "—".to_string(),
    };
    println!(
        "  RSS over the process before: one set {}, building it peaks at {}; a swap (old set, new set and its build) peaks at {} (store read mapped, unlike the server's builder)",
        mb(steady, base),
        mb(build_peak, base),
        mb(swap_peak, base)
    );
    drop(second);
    let (words, names) = vocabulary(a.seed ^ 0x5eed, 20_000);
    let common = &words[..words.len().min(100)];
    // Common words of letters only, long enough to misspell.
    let letters: Vec<String> = common
        .iter()
        .filter(|w| w.len() >= 5 && w.bytes().all(|b| b.is_ascii_lowercase()))
        .cloned()
        .collect();
    let mut rng = ChaCha8Rng::seed_from_u64(a.seed ^ 0x0506_6357);
    let cut = |w: &str, n: usize| w.chars().take(n).collect::<String>();
    let mut make = |f: &mut dyn FnMut(&mut ChaCha8Rng) -> String| {
        (0..a.queries).map(|_| f(&mut rng)).collect::<Vec<_>>()
    };
    let values = [
        "res:", "res:10", "ext:m", "lang:", "group:", "group:r", "codec:h", "type:", "hdr:",
        "audio:a",
    ];
    let chips = [
        "2160p", "x265", "mkv", "1080p", "flac", "2019", "hevc", "french",
    ];
    let classes: Vec<(&str, Vec<String>)> = vec![
        (
            "title prefix",
            make(&mut |r| {
                let name = names.choose(r).expect("names");
                let n = r.random_range(1..=3usize);
                format!("{} {}", name[0], cut(&name[1], n))
            }),
        ),
        (
            "short prefix",
            make(&mut |r| cut(common.choose(r).expect("words"), 2)),
        ),
        (
            "field value",
            make(&mut |r| values.choose(r).expect("values").to_string()),
        ),
        (
            "smart chip",
            make(&mut |r| {
                format!(
                    "{} {}",
                    common.choose(r).expect("words"),
                    chips.choose(r).expect("chips")
                )
            }),
        ),
        (
            "did you mean",
            make(&mut |r| {
                // A common word with one letter changed (one edit): it
                // finds nothing, so the fuzzy pass runs.
                let mut w: Vec<char> = letters.choose(r).expect("words").chars().collect();
                let i = r.random_range(1..w.len());
                w[i] = if w[i] == 'z' {
                    'a'
                } else {
                    (w[i] as u8 + 1) as char
                };
                // Typed (a space after it), not being typed.
                let mut w: String = w.into_iter().collect();
                w.push(' ');
                w
            }),
        ),
        (
            "did you mean, 32 words",
            make(&mut |r| {
                // Misspellings everywhere: only those nearest the caret
                // are looked at.
                (0..32)
                    .map(|_| {
                        let mut w: Vec<char> = letters.choose(r).expect("words").chars().collect();
                        let i = r.random_range(1..w.len());
                        w[i] = if w[i] == 'z' {
                            'a'
                        } else {
                            (w[i] as u8 + 1) as char
                        };
                        w.into_iter().collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
                    + " "
            }),
        ),
        (
            "field name",
            make(&mut |r| {
                cut(
                    ["re", "ex", "si", "ty", "co", "la"]
                        .choose(r)
                        .expect("names"),
                    2,
                )
            }),
        ),
    ];
    // `/search`'s base query: hidden and Adult torrents left out.
    let no_adult = [Node::Not {
        of: Box::new(Node::Tag {
            key: TagKey::Type,
            any: vec!["adult".into()],
        }),
    }];
    let restrict = move |n: Node| with_filters(n.without_hidden(), &no_adult);
    let shown = Shown {
        adult: false,
        hidden: false,
    };
    let ms = |d: Duration| format!("{:.2}", d.as_secs_f64() * 1000.0);
    println!(
        "  {:<24} {:>8} {:>8} {:>8} {:>10}  target",
        "class", "p50", "p95", "max", "mean items"
    );
    let mut ok = true;
    for (name, queries) in &classes {
        let run = |q: &str, cancel: &CancelToken| {
            let req = suggest::Request {
                q,
                pos: None,
                limit: suggest::DEFAULT_LIMIT,
                shown,
                restrict: &restrict,
                now,
            };
            suggest::suggest(index, &req, cancel)
        };
        for q in queries.iter().take(20) {
            run(q, &CancelToken::new())?;
        }
        let mut times = Times::default();
        let mut items = 0usize;
        for q in queries {
            match request(SUGGEST_BUDGET, |cancel| Ok(run(q, cancel)?))? {
                (Some(got), took) => {
                    times.push(took);
                    items += got.len();
                }
                (None, took) => times.push_cut(took, SUGGEST_BUDGET),
            }
        }
        times.sort();
        let p95 = times.pct(0.95);
        ok &= p95 <= SUGGEST.at;
        rows.push(
            p95_row(
                format!("suggest.{}.p95", slug(name)),
                SUGGEST.row,
                p95,
                Some(SUGGEST),
            )
            .noted(times.note()),
        );
        println!(
            "  {:<24} {:>8} {:>8} {:>8} {:>10}  {}",
            name,
            ms(times.pct(0.5)),
            ms(p95),
            ms(times.max()),
            items / queries.len(),
            verdict(Some(SUGGEST), p95, times.cut)
        );
    }
    Ok(ok)
}

/// Drops the OS page cache (root only): whether it was dropped.
fn drop_page_cache() -> bool {
    // `sync` first, so dirty pages are written and can be dropped.
    // By absolute path: this runs as root, so never through `PATH`.
    let synced = ["/bin/sync", "/usr/bin/sync"].iter().any(|p| {
        std::process::Command::new(p)
            .status()
            .is_ok_and(|s| s.success())
    });
    synced && std::fs::write("/proc/sys/vm/drop_caches", "3\n").is_ok()
}

/// Cold start to the first query: open the store and the index, load
/// the hot columns from SQLite (a start without a snapshot, the slower
/// path), and answer the UI's first page (everything, newest first)
/// with its rows. Reported (§3 sets no number), with whether the OS
/// page cache was dropped first: without `--drop-caches` as root, the
/// files may be cached and the figure is a lower bound. A dataset this
/// process just built is in the page cache, so the row is unmeasured.
fn cold_start(
    a: &Args,
    ds: &dataset::Dataset,
    rows: &mut Vec<Row>,
) -> Result<(), Box<dyn std::error::Error>> {
    const ROW: &str = "Cold start to the first query (reported)";
    if ds.built_now {
        for part in ["open", "first_query"] {
            rows.push(Row::without(
                format!("cold_start.{part}"),
                ROW,
                "s",
                None,
                Status::Unmeasured(
                    "the dataset was built by this process: run again to measure".into(),
                ),
            ));
        }
        return Ok(());
    }
    let dropped = a.drop_caches && drop_page_cache();
    let cache = if dropped {
        "page-cache-dropped"
    } else {
        "page-cache-as-found"
    };
    let started = Instant::now();
    let reader = Store::open_reader(ds.db(), StoreConfig::default())?;
    let index = SearchIndex::open(&index_dir(&ds.index_root()))?;
    let hot = HotColumns::new();
    reader.load_hot(&hot)?;
    hot.epoch();
    let index = index.with_hot(Arc::new(hot));
    let opened = started.elapsed();
    // `/search`'s base query: hidden and Adult torrents left out.
    let no_adult = [Node::Not {
        of: Box::new(Node::Tag {
            key: TagKey::Type,
            any: vec!["adult".into()],
        }),
    }];
    let (results, _) = index.search_with_fallback(
        &with_filters(parse("")?.without_hidden(), &no_adult),
        NOW,
        Sort::Discovered { desc: true },
        50,
        0,
    )?;
    for h in &results.hits {
        reader.torrent(h.id as i64)?;
    }
    let first = started.elapsed();
    println!(
        "  cold start ({cache}): store, index and hot columns open in {:.2} s; first page answered at {:.2} s",
        opened.as_secs_f64(),
        first.as_secs_f64()
    );
    for (part, d) in [("open", opened), ("first_query", first)] {
        rows.push(Row::measured(
            format!("cold_start.{cache}.{part}"),
            ROW,
            d.as_secs_f64(),
            "s",
            None,
        ));
    }
    if a.drop_caches && !dropped {
        rows.push(Row::without(
            "cold_start.page-cache-dropped.first_query",
            ROW,
            "s",
            None,
            Status::Unmeasured("--drop-caches needs root to write /proc/sys/vm/drop_caches".into()),
        ));
    }
    Ok(())
}

/// The API's longest hourly window (`crates/api/src/insights.rs`
/// `HOURLY_MAX`): wider ranges, or ones reaching below the compaction
/// boundary, are read in whole UTC days.
const INSIGHTS_HOURLY_MAX: i64 = 7 * 24;
/// The API's retry horizon and the overview's yield baseline
/// (`RETRY_HORIZON_HOURS`, `BASELINE_FROM_H`).
const INSIGHTS_RETRY_H: i64 = 72;
/// The overview's stall window (`STALL_HOURS`): its "now" reads start an
/// hour before it.
const INSIGHTS_STALL_H: i64 = 2;
const INSIGHTS_BASELINE_H: i64 = INSIGHTS_RETRY_H + 24 + 7 * 24;

/// One period's store reads, as the overview's `read_period` makes them:
/// day tables below the compaction boundary `compacted`, hourly rows
/// above it, and the most recent cohorts raw. Returns the rows read.
fn insights_period(
    store: &Store,
    from_h: i64,
    to_h: i64,
    compacted: i64,
) -> Result<usize, Box<dyn std::error::Error>> {
    use lodestar_pipeline::metric as m;
    let grain = if to_h - from_h <= INSIGHTS_HOURLY_MAX && from_h >= compacted {
        1
    } else {
        24
    };
    let (from_h, to_h) = if grain == 24 {
        (from_h.div_euclid(24) * 24, (to_h + 23).div_euclid(24) * 24)
    } else {
        (from_h, to_h)
    };
    let cb = if grain == 24 {
        compacted.clamp(from_h, to_h)
    } else {
        from_h
    };
    let cut = (to_h - INSIGHTS_RETRY_H).max(cb);
    let (from_d, cb_d) = (from_h.div_euclid(24), cb.div_euclid(24));
    let mut n = 0;
    // `compacted_days`.
    if cb > from_h {
        for (metric, by) in [
            (m::NEWLY_SEARCHABLE, RollupBy::All),
            (m::STORED, RollupBy::Hour),
            (m::FUNNEL_EVENTS, RollupBy::HourDim),
            (m::COVERAGE, RollupBy::HourDim),
            (m::TIME_TO_SEARCHABLE, RollupBy::HourKey),
            // `overview_serve`, here and below.
            (m::SEARCHES, RollupBy::All),
            (m::SEARCH_LATENCY, RollupBy::All),
        ] {
            n += store.rollup_day_sums(metric, from_d, cb_d, by)?.len();
            n += store.rollup_straggler_sums(metric, from_h, cb, by)?.len();
        }
    }
    n += store
        .rollup_sums_each(
            m::NEWLY_SEARCHABLE,
            cb,
            to_h,
            [RollupBy::HourKey, RollupBy::DimKey],
        )?
        .iter()
        .map(Vec::len)
        .sum::<usize>();
    for (metric, end, by) in [
        (m::STORED, to_h, RollupBy::Hour),
        (m::COVERAGE, to_h, RollupBy::HourDim),
        (m::TIME_TO_SEARCHABLE, cut, RollupBy::Key),
        (m::FUNNEL_EVENTS, to_h, RollupBy::Dim),
        (m::SEARCHES, to_h, RollupBy::All),
        (m::SEARCH_LATENCY, to_h, RollupBy::All),
    ] {
        n += store.rollup_sums(metric, cb, end, by)?.len();
    }
    n += store
        .rollup_sums(m::TIME_TO_SEARCHABLE, cut, to_h, RollupBy::HourKey)?
        .len();
    if cb > from_h {
        n += store.cohort_day_sums(from_d, cb_d)?.len();
        n += store.cohort_sums(from_h, cb, 24)?.len();
    }
    n += store.cohort_sums(cb, cut, grain)?.len();
    n += store.cohorts(cut, to_h)?.len();
    Ok(n)
}

/// One request's store reads, uncached: the overview (the range, the
/// period before it, the current hours, the yield baseline and the
/// events) or the stage pages (every summed metric and the searchable
/// gauge, by day below the boundary). Returns the rows read.
fn insights_reads(
    store: &Store,
    from_h: i64,
    to_h: i64,
    stages: bool,
) -> Result<usize, Box<dyn std::error::Error>> {
    use lodestar_pipeline::metric as m;
    let compacted = store.insights_state()?.compacted_before_day * 24;
    if !stages {
        let span = to_h - from_h;
        let mut n = insights_period(store, from_h, to_h, compacted)?;
        n += insights_period(store, from_h - span, from_h, compacted)?;
        n += store.cohorts(to_h - INSIGHTS_RETRY_H, to_h + 1)?.len();
        n += store
            .rollup_sums(m::STORED, to_h - INSIGHTS_STALL_H - 1, to_h, RollupBy::Hour)?
            .len();
        n += store
            .rollup_sums(
                m::COVERAGE,
                to_h - INSIGHTS_STALL_H - 1,
                to_h,
                RollupBy::HourDim,
            )?
            .len();
        n += store
            .cohorts(to_h - INSIGHTS_BASELINE_H, to_h - INSIGHTS_RETRY_H)?
            .len();
        n += store.events(from_h * 3600, to_h * 3600)?.len();
        return Ok(n);
    }
    let cb = compacted.clamp(from_h, to_h);
    let (from_d, cb_d) = (from_h.div_euclid(24), cb.div_euclid(24));
    let mut n = 0;
    let mut read = |metric: u32, by: RollupBy| -> Result<(), Box<dyn std::error::Error>> {
        if cb > from_h {
            n += store.rollup_day_sums(metric, from_d, cb_d, by)?.len();
            n += store.rollup_straggler_sums(metric, from_h, cb, by)?.len();
        }
        n += store.rollup_sums(metric, cb, to_h, by)?.len();
        Ok(())
    };
    for metric in [
        m::WORKER_LEASES,
        m::COVERAGE,
        m::HARVESTED,
        m::REDISCOVERED,
        m::DROPPED,
        m::FUNNEL_EVENTS,
        m::STORED,
        m::NEWLY_SEARCHABLE,
        m::REMOVED,
    ] {
        read(metric, RollupBy::All)?;
    }
    read(m::SEARCHABLE, RollupBy::Hour)?;
    if cb > from_h {
        n += store.cohort_day_sums(from_d, cb_d)?.len();
        n += store.cohort_sums(from_h, cb, 24)?.len();
    }
    n += store.cohort_sums(cb, to_h, 24)?.len();
    Ok(n)
}

/// Insights overview and stage-page queries (§3: rollups only, < 50 ms)
/// over the dataset's year of rollups, for each range the UI offers
/// (`all` is the year), with no cache: a range's first open, the slow
/// case.
fn insights_path(store: &Store, rows: &mut Vec<Row>) -> Result<bool, Box<dyn std::error::Error>> {
    const RUNS: usize = 50;
    let to = dataset::ANCHOR_HOUR;
    println!("\n  Insights reads (store, uncached), {RUNS} runs a range");
    println!(
        "  {:<24} {:>8} {:>8} {:>8} {:>10}  target",
        "range", "p50", "p95", "max", "rows read"
    );
    let mut ok = true;
    for stages in [false, true] {
        for (range, hours) in [
            ("24h", 24),
            ("7d", 7 * 24),
            ("30d", 30 * 24),
            ("all", 365 * 24),
        ] {
            let mut times = Vec::with_capacity(RUNS);
            let mut read = 0;
            for _ in 0..RUNS {
                let started = Instant::now();
                read = insights_reads(store, to - hours, to, stages)?;
                times.push(started.elapsed());
            }
            times.sort();
            let p95 = pct(&times, 0.95);
            ok &= p95 <= INSIGHTS.at;
            let page = if stages { "stages" } else { "overview" };
            println!(
                "  {:<24} {:>8.2} {:>8.2} {:>8.2} {:>10}  {}",
                format!("{page} {range}"),
                ms_f(pct(&times, 0.5)),
                ms_f(p95),
                ms_f(*times.last().expect("runs")),
                read,
                verdict(Some(INSIGHTS), p95, 0)
            );
            rows.push(p95_row(
                format!("insights.{page}.{range}.p95"),
                INSIGHTS.row,
                p95,
                Some(INSIGHTS),
            ));
        }
    }
    Ok(ok)
}

/// What a background ingest reached.
struct Ingested {
    rate: f64,
    asked: u64,
}

impl Ingested {
    /// Below 90% of the rate asked, a measurement under it flatters.
    fn starved(&self) -> Option<String> {
        (self.rate < 0.9 * self.asked as f64).then(|| {
            format!(
                "the ingest reached {:.0}/s of {}/s asked",
                self.rate, self.asked
            )
        })
    }
}

/// Sets its flag when dropped, on return or unwind alike: what stops a
/// scoped helper thread that loops until the flag is set.
struct SetOnDrop<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for SetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Runs `f` while a live indexer at its production settings follows the
/// store at `db` and a second thread inserts `rate` new torrents a
/// second through `store`, paced by elapsed time (every 100 ms, as many
/// as the rate owes). `f` gets the store to insert into as well.
fn under_ingest<T>(
    a: &Args,
    index: &SearchIndex,
    db: &Path,
    store: &std::sync::Mutex<Store>,
    rate: u64,
    seed: u64,
    f: impl FnOnce() -> Result<T, Box<dyn std::error::Error>>,
) -> Result<(T, Ingested), Box<dyn std::error::Error>> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let config = LiveConfig {
        // Low-resource: the one cache this bench can shrink.
        heap_bytes: if a.low_resource {
            64 << 20
        } else {
            LiveConfig::default().heap_bytes
        },
        ..LiveConfig::default()
    };
    let live = LiveIndexer::spawn(
        index.clone(),
        Store::open_reader(db, StoreConfig::default())?,
        config,
    )?;
    let stop = AtomicBool::new(false);
    let ingested = AtomicU64::new(0);
    let started = Instant::now();
    let out = std::thread::scope(|s| {
        let background = s.spawn(|| -> Result<(), String> {
            let mut generator = Generator::new(seed);
            while !stop.load(Ordering::Relaxed) {
                let owed = (rate as f64 * started.elapsed().as_secs_f64()) as u64;
                let done = ingested.load(Ordering::Relaxed);
                if owed > done {
                    let mut store = store.lock().map_err(|e| e.to_string())?;
                    for _ in done..owed {
                        insert(&mut store, &generator.next_torrent()).map_err(|e| e.to_string())?;
                    }
                    ingested.store(owed, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        });
        let out = {
            // Set on unwind too, so a panic in `f` can't leave the
            // ingest thread looping and the scope waiting for it.
            let _stop = SetOnDrop(&stop);
            f()
        };
        let bg = background
            .join()
            .map_err(|_| "the ingest thread panicked".to_string())
            .and_then(|r| r);
        (out, bg)
    });
    let elapsed = started.elapsed();
    // Its merges end too: the scratch copy is removed after (X-bench-scratch-race).
    let stopped = live.stop_and_finish();
    let (out, bg) = out;
    let out = out?;
    bg?;
    stopped?;
    Ok((
        out,
        Ingested {
            rate: ingested.load(Ordering::Relaxed) as f64 / elapsed.as_secs_f64(),
            asked: rate,
        },
    ))
}

/// Stores one synthetic torrent.
fn insert(store: &mut Store, t: &synth::SynthTorrent) -> Result<Info, Box<dyn std::error::Error>> {
    let info = Info::parse(&t.info)?;
    store.insert(&[NewTorrent {
        info: &info,
        raw_info: None,
        discovered_at: t.discovered_at,
        metadata_at: t.discovered_at + 5,
        extra_flags: 0,
        source: SourceId::new(0).expect("valid"),
    }])?;
    Ok(info)
}

/// What a memory limit can be held to ([`RSS_HELD`]), each a row of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// `VmRSS`: every page in memory, the mapped files included.
    Everything,
    /// `RssAnon` + `RssShmem`: what the system can't take back.
    OwnAndShared,
}

impl Held {
    const ALL: [Held; 2] = [Held::Everything, Held::OwnAndShared];

    /// The row with the highest of any sample.
    fn id(self) -> &'static str {
        match self {
            Held::Everything => "rss.steady.max",
            Held::OwnAndShared => "rss.steady.own-and-shared",
        }
    }

    fn of(self, m: &Memory) -> u64 {
        match self {
            Held::Everything => m.resident,
            Held::OwnAndShared => m.own + m.shared,
        }
    }
}

/// The highest of each figure of [`Held`] over `samples`, as rows: the one
/// that is `held` against `max` (a limit `from` sets), the other reported.
fn held_rows(
    samples: &[Memory],
    held: Held,
    row: &'static str,
    max: u64,
    from: &'static str,
) -> Vec<Row> {
    Held::ALL
        .into_iter()
        .filter_map(|which| {
            let top = samples.iter().map(|m| which.of(m)).max()?;
            let gated = which == held;
            // `< max` as a row's `<=`: one byte under.
            let budget = gated.then(|| mb(max - 1));
            let measured = Row::measured(which.id(), row, mb(top), "MB", budget);
            Some(match gated {
                true => measured.limited(from, None),
                false => measured,
            })
        })
        .collect()
}

/// Steady-state memory (§3: < 1 GB at 10M with default caches; RQ8: < 512 MB
/// in low-resource mode), as a server holds it: the scratch copy's
/// index with hot columns and the title set, a live indexer at its
/// production heap following a trickle ingest ([`STEADY_INGEST`]), and a
/// mixed load of keyword, browse and facet queries. One pass of the mix
/// warms the caches; then the load runs for `--steady-secs` while a
/// sampler reads the process's memory every 250 ms. Gated on the highest
/// sample of the figure [`RSS_HELD`] names. The other figure of [`Held`]
/// is reported, and so is the median `VmRSS`; the highest and the median
/// `VmRSS` come with what they consist of ([`memory_parts`]). The highest `RssAnon` of any sample is reported
/// too. The process's own earlier tables stay in it, so the figure errs
/// high. A dataset built by this process is no steady state (the build's
/// memory stays mapped): unmeasured.
fn steady_rss(
    a: &Args,
    ds: &dataset::Dataset,
    index: &SearchIndex,
    reader: &Store,
    db: &Path,
    now: i64,
    rows: &mut Vec<Row>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let (row, max, from) = if a.low_resource {
        (
            "Steady-state RSS, low-resource mode (plan RQ8)",
            RSS_MAX_LOW,
            "plan RQ8",
        )
    } else {
        ("Steady-state RSS at 10M, default caches", RSS_MAX, SPEC)
    };
    let without = |status| {
        // `< max` as a row's `<=`: one byte under.
        Row::without(RSS_HELD.id(), row, "MB", Some(mb(max - 1)), status).limited(from, None)
    };
    if ds.built_now {
        rows.push(without(Status::Unmeasured(
            "the dataset was built by this process: run again to measure".into(),
        )));
        return Ok(true);
    }
    if memory::read().is_none() {
        rows.push(without(Status::Unavailable(
            "no /proc/self/status with its parts on this platform".into(),
        )));
        return Ok(true);
    }
    // As the kernel names the mapped files.
    let mapped_db = db.canonicalize()?;
    let mapped_index = index_dir(&db.with_file_name("index")).canonicalize()?;
    index.titles().rebuild_from(reader)?;
    let lease_index = Arc::new(index.clone());
    let mix: Vec<(String, Sort, bool)> = classes(a.seed, 20, a.hot)
        .into_iter()
        .filter(|c| offered(a, c))
        .flat_map(|c| {
            let sort = c.sort;
            c.queries.into_iter().map(move |q| (q, sort, false))
        })
        .chain(["", "type:movie", "res:1080p"].map(|q| (q.to_string(), Sort::Relevance, true)))
        .collect();
    let one = |n: usize| -> Result<(), Box<dyn std::error::Error>> {
        let (q, sort, facet) = &mix[n % mix.len()];
        let ast = parse(q)?.without_hidden();
        if *facet {
            let cancel = CancelToken::new();
            let lease = lease_for(FirstRead::Count, &lease_index, &ast, now, *sort, &cancel)?;
            facets(&lease, &ast, &[], &FacetParams::default(), &cancel)?;
        } else {
            let (results, _) = index.search_with_fallback(&ast, now, *sort, 50, 0)?;
            for h in &results.hits {
                reader.torrent(h.id as i64)?;
            }
        }
        Ok(())
    };
    let store = std::sync::Mutex::new(Store::open(db, StoreConfig::default())?);
    let samples = std::sync::Mutex::new(Vec::new());
    let done = std::sync::atomic::AtomicBool::new(false);
    let ((queries, ()), ingest) = under_ingest(
        a,
        index,
        db,
        &store,
        STEADY_INGEST,
        a.seed ^ 0x57ea_d700,
        || {
            for n in 0..mix.len() {
                one(n)?;
            }
            let deadline = Instant::now() + Duration::from_secs(a.steady_secs);
            std::thread::scope(|s| {
                s.spawn(|| {
                    while !done.load(std::sync::atomic::Ordering::Relaxed) {
                        if let Some(memory) = memory::read()
                            && let Ok(mut s) = samples.lock()
                        {
                            let mapped = memory::read_mapped(&mapped_db, &mapped_index);
                            s.push(Sample { memory, mapped });
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                });
                // Set on unwind too, so a panicking query can't leave
                // the sampler looping and the scope waiting for it.
                let _done = SetOnDrop(&done);
                let mut n = 0;
                while Instant::now() < deadline {
                    one(n)?;
                    n += 1;
                }
                Ok((n, ()))
            })
        },
    )?;
    let mut samples: Vec<Sample> = samples.into_inner().map_err(|e| e.to_string())?;
    samples.sort_by_key(|s| s.memory.resident);
    let (Some(top), Some(top_own)) = (
        samples.last().copied(),
        samples.iter().map(|s| s.memory.own).max(),
    ) else {
        rows.push(without(Status::Unmeasured("no sample was taken".into())));
        return Ok(true);
    };
    let median = samples[samples.len() / 2];
    let readings: Vec<Memory> = samples.iter().map(|s| s.memory).collect();
    let held = held_rows(&readings, RSS_HELD, row, max, from);
    let pass = held.iter().all(|r| r.status != Status::Fail);
    let highest = |which: Held| readings.iter().map(|m| which.of(m)).max().unwrap_or(0);
    println!(
        "\n  steady-state RSS over {} s ({queries} queries, live indexer and {:.1} torrents/s ingest, {} samples): VmRSS median {:.0} MB, max {:.0} MB (own and shared max {:.0} MB, RssAnon max {:.0} MB)  {} < {:.0} MB ({from}) {}",
        a.steady_secs,
        ingest.rate,
        samples.len(),
        mb(median.memory.resident),
        mb(top.memory.resident),
        mb(highest(Held::OwnAndShared)),
        mb(top_own),
        match RSS_HELD {
            Held::Everything => "VmRSS max",
            Held::OwnAndShared => "own and shared max",
        },
        mb(max),
        if pass { "PASS" } else { "FAIL" }
    );
    rows.extend(held);
    rows.push(Row::measured(
        "rss.steady.median",
        row,
        mb(median.memory.resident),
        "MB",
        None,
    ));
    // The highest of any sample: informational, not a gate.
    rows.push(Row::measured(
        "rss.steady.anon",
        row,
        mb(top_own),
        "MB",
        None,
    ));
    println!(
        "  {:<18} {:>8} {:>8} {:>8} {:>8} {:>8} {:>14} {:>11} {:>8}",
        "in MB",
        "VmRSS",
        "own",
        "shared",
        "files",
        "= store",
        "torrent index",
        "file index",
        "rest"
    );
    for (which, sample) in [("median", median), ("max", top)] {
        let parts = memory_parts(which, &sample);
        let cells: Vec<String> = parts
            .iter()
            .map(|(_, b)| format!("{:.0}", mb(*b)))
            .collect();
        let cell = |n: usize| cells.get(n).map_or("—", String::as_str);
        println!(
            "  {:<18} {:>8.0} {:>8} {:>8} {:>8} {:>8} {:>14} {:>11} {:>8}",
            format!("{which} sample"),
            mb(sample.memory.resident),
            cell(0),
            cell(1),
            cell(2),
            cell(3),
            cell(4),
            cell(5),
            cell(6),
        );
        for (id, bytes) in parts {
            rows.push(Row::measured(
                id,
                "Steady-state RSS, in parts (reported)",
                mb(bytes),
                "MB",
                None,
            ));
        }
    }
    Ok(pass)
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1e6
}

/// One reading of the process's memory. The mapped files are read right
/// after the rest, so their sum may differ a little from its `files`.
#[derive(Debug, Clone, Copy)]
struct Sample {
    memory: Memory,
    /// `None` where `/proc/self/smaps` can't be read.
    mapped: Option<Mapped>,
}

/// What the resident memory of the `which` ("median" or "max") sample
/// consists of, as row ids and bytes: the process's own memory, shared
/// memory and mapped files, which add up to its `VmRSS`; then the mapped
/// files by what they are. All of one sample, so the parts belong together.
fn memory_parts(which: &str, sample: &Sample) -> Vec<(String, u64)> {
    let m = &sample.memory;
    let mut parts = vec![("own", m.own), ("shared", m.shared), ("files", m.files)];
    if let Some(f) = &sample.mapped {
        parts.extend([
            ("files.store", f.store),
            ("files.torrent-index", f.torrent_index),
            ("files.file-index", f.file_index),
            ("files.rest", f.rest),
        ]);
    }
    parts
        .into_iter()
        .map(|(part, bytes)| (format!("rss.steady.{which}.{part}"), bytes))
        .collect()
}

/// New torrent → searchable (§3, < 5 s) under a background ingest at
/// `--ingest-rate` torrents a second: each round stores one probe
/// torrent among the ingest and times it until the index finds its hash.
/// Gated on the slowest round, as the idle check is, and reported with
/// the p95 and the ingest rate reached; both latency rows are unmeasured
/// when the ingest fell short of the rate asked, since a starved ingest
/// flatters them.
fn nrt_under_ingest(
    a: &Args,
    index: &SearchIndex,
    db: &Path,
    rows: &mut Vec<Row>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let store = std::sync::Mutex::new(Store::open(db, StoreConfig::default())?);
    let (mut times, ingest) = under_ingest(
        a,
        index,
        db,
        &store,
        a.ingest_rate,
        a.seed ^ 0x1e57_0000,
        || {
            let mut probes = Generator::new(a.seed ^ 0x7072_6f62);
            let mut times = Vec::with_capacity(a.nrt_rounds);
            for _ in 0..a.nrt_rounds {
                let t = probes.next_torrent();
                let info = {
                    let mut store = store.lock().map_err(|e| e.to_string())?;
                    insert(&mut store, &t)?
                };
                let hash = info.swarm_hashes().next().ok_or("a probe without a hash")?;
                let started = Instant::now();
                while index.find_hash(&hash)?.is_none() {
                    if started.elapsed() > NRT_GIVE_UP {
                        return Err("the live indexer never indexed a probe torrent".into());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                times.push(started.elapsed());
            }
            Ok(times)
        },
    )?;
    times.sort();
    let p95 = pct(&times, 0.95);
    let worst = *times.last().expect("rounds");
    let starved = ingest.starved();
    let pass = worst <= NRT_MAX && starved.is_none();
    println!(
        "  new torrent → searchable under ingest ({} rounds, {:.0} torrents/s reached of {} asked): p50 {:.2} s, p95 {:.2} s, max {:.2} s  max < {} s (§3) {}",
        a.nrt_rounds,
        ingest.rate,
        a.ingest_rate,
        pct(&times, 0.5).as_secs_f64(),
        p95.as_secs_f64(),
        worst.as_secs_f64(),
        NRT_MAX.as_secs(),
        match (&starved, worst <= NRT_MAX) {
            (Some(_), _) => "UNMEASURED (ingest starved)",
            (None, true) => "PASS",
            (None, false) => "FAIL",
        }
    );
    rows.extend(ingest_rows(worst, p95, &ingest));
    Ok(pass || starved.is_some())
}

/// The rows of `nrt_under_ingest`: both latency rows are unmeasured when
/// the ingest was starved; the rate reached is measured either way.
fn ingest_rows(worst: Duration, p95: Duration, ingest: &Ingested) -> Vec<Row> {
    const ROW: &str = "New torrent → searchable";
    let starved = ingest.starved();
    let row = |id: &str, value: f64, budget| match &starved {
        Some(why) => Row::without(id, ROW, "s", budget, Status::Unmeasured(why.clone())),
        None => Row::measured(id, ROW, value, "s", budget),
    };
    vec![
        row(
            "nrt.ingest.max",
            worst.as_secs_f64(),
            Some(NRT_MAX.as_secs_f64()),
        )
        .limited(SPEC, None),
        row("nrt.ingest.p95", p95.as_secs_f64(), None),
        Row::measured("nrt.ingest.rate", ROW, ingest.rate, "torrents/s", None),
    ]
}

fn read_baseline(path: &Path) -> Result<Baseline, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    Baseline::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Prints every baseline row against this run's p95 and says whether all
/// are within the tolerance ([`lodestar_bench::latency_baseline`]).
fn against_baseline(a: &Args, baseline: &Baseline, rows: &[Row]) -> bool {
    let measured: BTreeMap<String, f64> = rows
        .iter()
        .filter(|r| r.unit == "ms")
        .filter_map(|r| Some((r.id.clone(), r.value?)))
        .collect();
    // --only and --no-hot leave classes out by design.
    let complete = a.only.is_none() && a.hot;
    let compared = latency_baseline::compare(baseline, &measured, complete);
    println!(
        "\n  against the baseline (fails past {}x and {} ms above it)",
        latency_baseline::TOLERANCE,
        latency_baseline::FLOOR_MS
    );
    println!(
        "  {:<40} {:>9} {:>9} {:>7}",
        "row", "baseline", "p95", "ratio"
    );
    let mut ok = true;
    for c in &compared {
        ok &= c.pass;
        let verdict = if c.pass { "PASS" } else { "FAIL" };
        match c.measured {
            Some(m) => println!(
                "  {:<40} {:>9.2} {:>9.2} {:>6.2}x  {verdict}",
                c.id,
                c.baseline,
                m,
                m / c.baseline
            ),
            None => println!(
                "  {:<40} {:>9.2} {:>9} {:>7}  {verdict}: not measured (a renamed or dropped class needs a new baseline)",
                c.id, c.baseline, "—", "—"
            ),
        }
    }
    let unbased = measured
        .keys()
        .filter(|id| !baseline.0.contains_key(*id))
        .count();
    println!("  {unbased} other ms rows have no baseline (reported above, not compared)");
    ok
}

fn main() -> ExitCode {
    // First: before any thread, and before the allocator holds much.
    serve_env::restart_as_serve();
    let a = match args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };
    let ds = match &a.dataset {
        Some(dir) => {
            let key = dataset::Key::new(a.seed, a.torrents as u64);
            eprintln!("dataset {} ({key})", dir.display());
            // As root (`--drop-caches`), only an existing dataset: a build
            // would leave root-owned files the later runs can't replace.
            let opened = if a.drop_caches {
                dataset::open_built(dir, key)
            } else if a.built_only {
                let first = "run size-report on it first, which builds what's missing";
                dataset::open_finished(dir, key, first)
            } else {
                dataset::open_or_build(dir, key, &mut |l| eprintln!("  {l}"))
            };
            match opened {
                Ok(ds) => Some(ds),
                Err(e) => {
                    eprintln!("error: {e}");
                    // The report is written even so, naming the error.
                    if let Some(path) = &a.json {
                        let rows = [Row::without(
                            "run",
                            "The whole run",
                            "",
                            None,
                            Status::Unmeasured(format!("the dataset couldn't be opened: {e}")),
                        )];
                        let report = dataset::report(
                            "search-bench",
                            if a.low_resource {
                                "low-resource"
                            } else {
                                "default"
                            },
                            Some(key),
                            Some(dir.as_path()),
                            &rows,
                        );
                        if let Err(e) = dataset::write_report(path, &report) {
                            eprintln!("error: writing {}: {e}", path.display());
                        }
                    }
                    return ExitCode::FAILURE;
                }
            }
        }
        None => None,
    };
    // Read before the run, so a bad file fails in seconds, not minutes.
    let baseline = match a.baseline.as_deref().map(read_baseline).transpose() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let mut rows = Vec::new();
    let mut result = run(&a, &mut rows, ds.as_ref());
    if let (Some(b), Ok(ok)) = (&baseline, &mut result) {
        *ok &= against_baseline(&a, b, &rows);
    }
    if let Err(e) = &result {
        eprintln!("error: {e}");
        rows.push(Row::without(
            "run",
            "The whole run",
            "",
            None,
            Status::Unmeasured(format!("the run stopped: {e}")),
        ));
    }
    if let Some(path) = &a.json {
        let mode = if a.low_resource {
            "low-resource"
        } else {
            "default"
        };
        let report = dataset::report(
            "search-bench",
            mode,
            ds.as_ref().map(|d| d.key),
            ds.as_ref().map(|d| d.dir.as_path()),
            &rows,
        );
        if let Err(e) = dataset::write_report(path, &report) {
            eprintln!("error: writing {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    }
    if ds.is_some() {
        println!("\n  verdict: {}", dataset::verdict(&rows));
    }
    match result {
        // 10M mode passes only when every row does: an unavailable or
        // unmeasured row is no pass.
        Ok(ok) if ds.is_some() => {
            if a.gate && !(ok && dataset::verdict(&rows) == "pass") {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) if a.gate => ExitCode::FAILURE,
        Ok(false) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by_id<'a>(rows: &'a [Row], id: &str) -> &'a Row {
        rows.iter().find(|r| r.id == id).expect(id)
    }

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_round_names_the_waits_of_its_own_time() {
        let file = "some avg10=0.00 avg60=0.10 avg300=0.02 total=3153640\n\
                    full avg10=0.00 avg60=0.09 avg300=0.02 total=3107958\n";
        assert_eq!(some_total(file), Some(3_153_640));
        assert_eq!(some_total("full avg10=0.00 total=1\n"), None);
        assert_eq!(some_total("some avg10=0.00\n"), None);
        let from = Stalled(Some([1_000_000, 40_000]));
        let to = Stalled(Some([8_260_000, 60_000]));
        assert_eq!(from.since(to), " (7.26, 0.02)");
        assert_eq!(from.since(Stalled(None)), "");
        assert_eq!(Stalled(None).since(to), "");
    }

    /// The limits as the decisions set them (X-bench-10m-honest): a change
    /// here is a change of a §3 figure or of a runner's guard.
    #[test]
    fn every_class_is_held_to_its_own_limit() {
        let held = |name: &str| {
            let class = classes(1, 1, true).into_iter().find(|c| c.name == name);
            let limit = class.expect(name).target;
            limit.map(|l| (l.at.as_millis(), l.from, l.wanted.map(|w| w.as_millis())))
        };
        for name in [
            "1 common word",
            "phrase",
            "word + filter",
            "word + OR'd swarm",
        ] {
            assert_eq!(held(name), Some((30, "§3", None)), "{name}");
        }
        assert_eq!(held("word + file clause"), Some((150, "§3", Some(30))));
        for name in [
            "browse (cached)",
            "trackers:>=3 browse",
            "browse by seeders",
        ] {
            assert_eq!(held(name), Some((50, "§3", None)), "{name}");
        }
        for name in ["by seeders (cold)", "by trackers (cold)"] {
            assert_eq!(held(name), Some((75, "runner", Some(50))), "{name}");
        }
        assert_eq!(held("browse (cold)"), None);
        assert_eq!(held("regex"), Some((500, "§3", None)));
        for (limit, at, from) in [
            (FILE, 150, SPEC),
            (FACETS, 100, SPEC),
            (SUGGEST, 15, SPEC),
            (INSIGHTS, 50, SPEC),
            (RECOVERY, 30, RUNNER),
        ] {
            assert_eq!((limit.at, limit.from), (at * MS, from), "{}", limit.row);
        }
        assert!(RECOVERY.at > recovery::RECOVERY_BUDGET);
    }

    /// A query cut short counts as its whole budget, so a class whose
    /// queries give up at once fails, and says why.
    #[test]
    fn a_class_cannot_pass_by_giving_up() {
        let mut times = Times::default();
        for _ in 0..90 {
            times.push(10 * MS);
        }
        assert_eq!(times.note(), None);
        for _ in 0..10 {
            times.push_cut(MS / 10, VERIFY_BUDGET);
        }
        times.sort();
        let p95 = times.pct(0.95);
        assert_eq!(p95, VERIFY_BUDGET);
        let text = verdict(Some(REGEX), p95, times.cut);
        assert_eq!(text, "p95 ≤ 500 ms (§3) FAIL, 10 CUT SHORT");
        let row = p95_row("r".into(), "", p95, Some(REGEX)).noted(times.note());
        assert_eq!(row.status, Status::Fail);
        assert_eq!(
            row.note.as_deref(),
            Some(
                "10 of 100 queries were cut short at their budget, and count as at least 2000 ms each"
            )
        );
        // One that took longer keeps its own time.
        let mut slow = Times::default();
        slow.push_cut(3 * VERIFY_BUDGET, VERIFY_BUDGET);
        assert_eq!(slow.max(), 3 * VERIFY_BUDGET);
    }

    /// A page of `/search`, the first or a deep one, by how it ended.
    #[test]
    fn a_search_cut_by_its_regex_or_its_budget_is_counted() {
        for (stopped, took, cut) in [
            (Some(false), MS, 0),
            (Some(true), VERIFY_BUDGET, 1),
            (None, SEARCH_BUDGET, 1),
        ] {
            let mut times = Times::default();
            times.push_search(MS, stopped);
            assert_eq!((times.max(), times.cut), (took, cut), "{stopped:?}");
            assert_eq!(times.note().is_some(), cut == 1, "{stopped:?}");
        }
    }

    /// Too few to move the p95: the class passes, and still says so.
    #[test]
    fn a_passing_class_names_its_cut_queries() {
        assert_eq!(
            verdict(Some(REGEX), 43 * MS, 3),
            "p95 ≤ 500 ms (§3) PASS, 3 CUT SHORT"
        );
        assert_eq!(verdict(None, MS, 0), "(not gated)");
    }

    #[test]
    fn a_wanted_figure_is_shown_and_never_gates() {
        for (p95, text) in [
            (20, "p95 ≤ 150 ms (§3) PASS, within the 30 ms wanted"),
            (31, "p95 ≤ 150 ms (§3) PASS, over the 30 ms wanted"),
            (151, "p95 ≤ 150 ms (§3) FAIL, over the 30 ms wanted"),
        ] {
            assert_eq!(verdict(Some(WORD_FILE), p95 * MS, 0), text);
            let row = p95_row("r".into(), "", p95 * MS, Some(WORD_FILE));
            assert_eq!(row.status == Status::Pass, p95 <= 150, "{p95}");
            assert_eq!((row.limit_from, row.wanted), (Some("§3"), Some(30.0)));
        }
    }

    /// Two requests in a row: the first spends its whole regex budget, and
    /// the second still has its own. With one token for both, the second
    /// would get the first's deadline, already past.
    #[test]
    fn every_request_has_a_budget_of_its_own() {
        const HOUR: Duration = Duration::from_secs(3600);
        let deadline = |budget: Duration| {
            let (at, _) = request(HOUR, |cancel| Ok(cancel.regex_deadline(budget))).unwrap();
            at.expect("within an hour")
        };
        let spent = deadline(Duration::ZERO);
        assert!(deadline(HOUR) >= spent + HOUR);
    }

    #[test]
    fn a_request_out_of_time_is_told_from_one_that_failed() {
        let (none, _) = request(Duration::ZERO, |cancel| Ok(cancel.check()?)).unwrap();
        assert!(none.is_none());
        assert!(request(SEARCH_BUDGET, |_| Err::<(), _>("broken".into())).is_err());
    }

    /// The API's budgets, mirrored here because the bench doesn't link it.
    #[test]
    fn the_budgets_are_the_servers() {
        assert_eq!(SEARCH_BUDGET, lodestar_api::SEARCH_BUDGET);
        let source = |file: &str| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../crates/api/src")
                .join(file);
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        };
        for (file, budget) in [("facets.rs", FACETS_BUDGET), ("suggest.rs", SUGGEST_BUDGET)] {
            let line = format!(
                "pub const BUDGET: Duration = Duration::from_secs({});",
                budget.as_secs()
            );
            assert!(source(file).contains(&line), "{file} no longer has {line}");
        }
    }

    /// The limit is on one figure and the other is reported, whichever is
    /// held; each is the highest of any reading of its own. The one held is
    /// Lodestar's own memory (`docs/owner-decisions.md` §2.146).
    #[test]
    fn the_memory_limit_is_held_to_one_figure_and_both_are_reported() {
        let read = |own: u64, shared: u64, files: u64| Memory {
            resident: (own + shared + files) * 1_000_000,
            own: own * 1_000_000,
            shared: shared * 1_000_000,
            files: files * 1_000_000,
        };
        assert_eq!(RSS_HELD, Held::OwnAndShared);
        // The most in all, and the most of the process's own.
        let samples = [read(400, 5, 900), read(450, 10, 100)];
        for (held, max, other, failed) in [
            (Held::Everything, 1305.0, 460.0, true),
            (Held::OwnAndShared, 460.0, 1305.0, false),
        ] {
            let rows = held_rows(&samples, held, "row", RSS_MAX, SPEC);
            assert_eq!(rows.len(), 2);
            let gated = by_id(&rows, held.id());
            assert_eq!(gated.value, Some(max));
            assert_eq!(gated.budget, Some(999.999_999));
            assert_eq!(gated.limit_from, Some(SPEC));
            assert_eq!(gated.status == Status::Fail, failed, "{held:?}");
            let reported = rows.iter().find(|r| r.id != held.id()).unwrap();
            assert_eq!(reported.value, Some(other));
            assert_eq!(reported.status, Status::Reported);
            assert_eq!((reported.budget, reported.limit_from), (None, None));
        }
        assert!(held_rows(&[], Held::Everything, "row", RSS_MAX, SPEC).is_empty());
    }

    #[test]
    fn the_memory_parts_add_up_and_have_stable_ids() {
        let mut sample = Sample {
            memory: Memory {
                resident: 100,
                own: 40,
                shared: 1,
                files: 59,
            },
            mapped: Some(Mapped {
                store: 9,
                torrent_index: 30,
                file_index: 19,
                rest: 1,
            }),
        };
        let parts = memory_parts("max", &sample);
        assert_eq!(parts[..3].iter().map(|p| p.1).sum::<u64>(), 100);
        assert_eq!(parts[3..].iter().map(|p| p.1).sum::<u64>(), 59);
        let ids: Vec<&str> = parts.iter().map(|p| p.0.as_str()).collect();
        assert_eq!(
            ids,
            [
                "rss.steady.max.own",
                "rss.steady.max.shared",
                "rss.steady.max.files",
                "rss.steady.max.files.store",
                "rss.steady.max.files.torrent-index",
                "rss.steady.max.files.file-index",
                "rss.steady.max.files.rest",
            ]
        );
        sample.mapped = None;
        assert_eq!(memory_parts("median", &sample).len(), 3);
    }

    /// Without the guard, the scope would wait forever on the helper.
    #[test]
    fn a_panic_in_the_work_still_stops_the_helper_thread() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let stop = AtomicBool::new(false);
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::thread::scope(|s| {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::yield_now();
                    }
                });
                let _stop = SetOnDrop(&stop);
                panic!("a query panicked");
            })
        }));
        assert!(run.is_err());
        assert!(stop.load(Ordering::Relaxed));
    }

    #[test]
    fn an_ingest_below_90_percent_of_the_rate_asked_is_starved() {
        assert!(
            Ingested {
                rate: 89.0,
                asked: 100
            }
            .starved()
            .is_some()
        );
        assert!(
            Ingested {
                rate: 90.0,
                asked: 100
            }
            .starved()
            .is_none()
        );
    }

    #[test]
    fn a_starved_ingest_leaves_both_latencies_unmeasured_and_the_rate_measured() {
        let fast = Duration::from_millis(100);
        let rows = ingest_rows(
            fast,
            fast,
            &Ingested {
                rate: 50.0,
                asked: 100,
            },
        );
        for id in ["nrt.ingest.max", "nrt.ingest.p95"] {
            let r = by_id(&rows, id);
            assert!(matches!(r.status, Status::Unmeasured(_)), "{id}");
            assert_eq!(r.value, None, "{id}");
        }
        assert_eq!(by_id(&rows, "nrt.ingest.rate").value, Some(50.0));

        // Fed at the rate asked, the same latencies are a pass.
        let rows = ingest_rows(
            fast,
            fast,
            &Ingested {
                rate: 100.0,
                asked: 100,
            },
        );
        assert_eq!(by_id(&rows, "nrt.ingest.max").status, Status::Pass);
        assert_eq!(by_id(&rows, "nrt.ingest.max").value, Some(0.1));
        // And over the 5 s budget, a fail.
        let rows = ingest_rows(
            Duration::from_secs(6),
            fast,
            &Ingested {
                rate: 100.0,
                asked: 100,
            },
        );
        assert_eq!(by_id(&rows, "nrt.ingest.max").status, Status::Fail);
    }
}
