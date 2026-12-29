//! The persisted benchmark dataset and the 10M report (M8-PERF-1,
//! architecture §3, plan 2026-11-06 §4.3).
//!
//! A dataset is a store and both search indexes built once from
//! [`synth::Generator`] into a folder the operator names, and reused by
//! `search-bench --dataset` and `size-report --dataset` after that. It is
//! keyed by [`Key`]: the dataset format, the generator's
//! [`synth::VERSION`], the seed and the torrent count. A folder whose key
//! differs is refused with a message naming both keys, so a number is
//! never reported against a corpus other than the one it names.
//!
//! **Never a user's data directory.** A folder is used only when it is new,
//! empty, or holds a `dataset.json`; anything else is refused before a
//! byte is written, and so is `$LODESTAR_DATA_DIR`.
//!
//! **Deterministic.** Nothing reads the clock: timestamps come from the
//! generator, scrapes from [`SCRAPED_AT`], and the year of Insights
//! rollups ends at [`ANCHOR_HOUR`]; the two bookkeeping columns the store
//! stamps with the clock are pinned to [`synth::EPOCH`] at the end. Two
//! clean builds with the same key give the same [`digest`], and the same
//! SQLite file, byte for byte but for the two header counters SQLite bumps
//! at each checkpoint (`bench/tests/dataset.rs`). One exception: zstd has
//! encoded one file tree two ways on macOS arm64, so the digest reads a
//! file-tree blob as the tree it decodes to, and the byte check excuses
//! blobs that differ only in how they encode the same tree
//! (`docs/decisions/2026-11-14-X-flake-dataset-macos.md`). Tantivy names
//! segments at random, so the indexes are compared by their documents, not
//! their bytes.
//!
//! **Read-only once built.** Rows that write (new torrent → searchable
//! under ingest) run on a [`scratch`] copy, so every run starts from the
//! same bytes.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lodestar_metainfo::Info;
use lodestar_pipeline::metric;
use lodestar_store::{
    CompactOptions, NewTorrent, SourceId, Store, StoreConfig, SwarmUpdate, TrackerCounts,
    WriteBatch, filetree,
};
use serde_json::{Value, json};

use crate::synth::{self, Generator};

/// The dataset layout and build recipe. Raise it when anything below
/// changes what a build writes (the constants, the phases, the rollups).
pub const FORMAT: u32 = 1;
/// The manifest beside the database.
pub const MANIFEST: &str = "dataset.json";
/// The store, as the search benchmark has always named it.
pub const DB: &str = "bench.db";
/// Torrents stored before the file-tree dictionary is trained, and its
/// samples (`size-report`'s defaults).
pub const TRAIN: usize = 20_000;
/// The trained dictionary's size (`size-report`'s default).
pub const DICT_SIZE: usize = 112 << 10;
/// The index writer's heap and commit interval (`search-bench`'s: fewer,
/// larger segments, as a live index's merges make them; X-search-files-5
/// measured 10M this way).
pub const INDEX_HEAP: usize = 512 << 20;
pub const COMMIT_EVERY: usize = 200_000;
/// When every synthetic scrape happened.
pub const SCRAPED_AT: i64 = 1_760_000_000;
/// The hour the year of rollups ends at: [`synth::EPOCH`]'s.
pub const ANCHOR_HOUR: i64 = synth::EPOCH / 3600;
/// Trackers in the synthetic scrape list, about a real default list.
const TRACKERS: usize = 20;

/// What a dataset was built from. Every field must match for reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub format: u32,
    pub generator: u32,
    pub seed: u64,
    pub torrents: u64,
}

impl Key {
    /// This build's key for `seed` and `torrents`.
    pub fn new(seed: u64, torrents: u64) -> Key {
        Key {
            format: FORMAT,
            generator: synth::VERSION,
            seed,
            torrents,
        }
    }

    pub fn to_json(self) -> Value {
        json!({
            "format": self.format,
            "generator": self.generator,
            "seed": self.seed,
            "torrents": self.torrents,
        })
    }

    fn from_json(v: &Value) -> Option<Key> {
        let n = |k: &str| v.get(k)?.as_u64();
        Some(Key {
            format: u32::try_from(n("format")?).ok()?,
            generator: u32::try_from(n("generator")?).ok()?,
            seed: n("seed")?,
            torrents: n("torrents")?,
        })
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "format {}, generator {}, seed {}, {} torrents",
            self.format, self.generator, self.seed, self.torrents
        )
    }
}

/// Why a folder can't be used. Nothing was written to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Its manifest names another key.
    Mismatch {
        dir: PathBuf,
        found: Key,
        wanted: Key,
    },
    /// Not empty and no manifest: possibly someone's data.
    NotADataset(PathBuf),
    /// `$LODESTAR_DATA_DIR` or a folder under it.
    DataDir(PathBuf),
    /// Built with another store schema: measuring it would measure a
    /// store migrated in place, not one this build wrote.
    StoreSchema {
        dir: PathBuf,
        found: i64,
        wanted: i64,
    },
    /// A manifest that can't be read.
    BadManifest(PathBuf, String),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Mismatch { dir, found, wanted } => write!(
                f,
                "{} holds a dataset built with {found}; this run asks for {wanted}. \
                 Name another folder, or delete this one to rebuild",
                dir.display()
            ),
            Refused::NotADataset(dir) => write!(
                f,
                "{} is not empty and has no {MANIFEST}: refusing to write to it \
                 (a dataset folder must be new, empty, or one this tool built)",
                dir.display()
            ),
            Refused::DataDir(dir) => write!(
                f,
                "{} is in $LODESTAR_DATA_DIR: a dataset is never built in a data directory",
                dir.display()
            ),
            Refused::StoreSchema { dir, found, wanted } => write!(
                f,
                "{} was built with store schema {found}; this build's is {wanted}. \
                 A dataset is never migrated in place: delete the folder to rebuild",
                dir.display()
            ),
            Refused::BadManifest(dir, why) => {
                write!(
                    f,
                    "{}: unreadable {MANIFEST}: {why}",
                    dir.join(MANIFEST).display()
                )
            }
        }
    }
}

impl std::error::Error for Refused {}

/// What generating cost and contained, as `size-report` prints it.
#[derive(Debug, Clone, Default)]
pub struct Totals {
    pub files: u64,
    pub info_bytes: u64,
    pub raw_tree_bytes: u64,
    pub generate_parse: Duration,
    pub store: Duration,
}

impl Totals {
    fn to_json(&self) -> Value {
        json!({
            "files": self.files,
            "info_bytes": self.info_bytes,
            "raw_tree_bytes": self.raw_tree_bytes,
        })
    }

    fn from_json(v: &Value) -> Totals {
        let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        Totals {
            files: n("files"),
            info_bytes: n("info_bytes"),
            raw_tree_bytes: n("raw_tree_bytes"),
            ..Totals::default()
        }
    }
}

/// A complete dataset.
#[derive(Debug, Clone)]
pub struct Dataset {
    pub dir: PathBuf,
    pub key: Key,
    pub totals: Totals,
    /// Built (or finished) by this process: its memory isn't a steady
    /// state's.
    pub built_now: bool,
}

impl Dataset {
    pub fn db(&self) -> PathBuf {
        self.dir.join(DB)
    }

    /// The index root (`lodestar_search::index_dir` adds the version).
    pub fn index_root(&self) -> PathBuf {
        self.dir.join("index")
    }
}

/// The build's phases, in order; the manifest records the last one done,
/// so an interrupted build resumes after it.
const PHASES: [&str; 6] = [
    "stored", "enriched", "scraped", "rollups", "indexed", "complete",
];

fn read_manifest(dir: &Path) -> Result<Option<Value>, Refused> {
    let path = dir.join(MANIFEST);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| Refused::BadManifest(dir.into(), e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Refused::BadManifest(dir.into(), e.to_string())),
    }
}

fn write_manifest(dir: &Path, key: Key, phase: &str, totals: &Totals) -> std::io::Result<()> {
    let v = json!({
        "key": key.to_json(),
        "phase": phase,
        "totals": totals.to_json(),
        "store_schema": lodestar_store::latest_schema_version(),
        "search_schema": lodestar_search::schema::SCHEMA_VERSION,
    });
    let tmp = dir.join(format!("{MANIFEST}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&v).expect("json"))?;
    std::fs::rename(tmp, dir.join(MANIFEST))
}

/// Checks `dir` for `wanted` before anything is written: the manifest's
/// key and phase when it has one, `None` when it's new or empty.
pub fn check(dir: &Path, wanted: Key) -> Result<Option<(String, Totals)>, Refused> {
    if let Some(data) = std::env::var_os("LODESTAR_DATA_DIR")
        && inside(dir, Path::new(&data))
    {
        return Err(Refused::DataDir(dir.into()));
    }
    let Some(m) = read_manifest(dir)? else {
        let empty = match std::fs::read_dir(dir) {
            Ok(mut it) => it.next().is_none(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => return Err(Refused::BadManifest(dir.into(), e.to_string())),
        };
        return if empty {
            Ok(None)
        } else {
            Err(Refused::NotADataset(dir.into()))
        };
    };
    let found = m
        .get("key")
        .and_then(Key::from_json)
        .ok_or_else(|| Refused::BadManifest(dir.into(), "no key".into()))?;
    if found != wanted {
        return Err(Refused::Mismatch {
            dir: dir.into(),
            found,
            wanted,
        });
    }
    let schema = lodestar_store::latest_schema_version();
    match m.get("store_schema").and_then(Value::as_i64) {
        Some(found) if found == schema => {}
        found => {
            return Err(Refused::StoreSchema {
                dir: dir.into(),
                found: found.unwrap_or(0),
                wanted: schema,
            });
        }
    }
    let phase = m
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if !phase.is_empty() && !PHASES.contains(&phase.as_str()) {
        return Err(Refused::BadManifest(
            dir.into(),
            format!("unknown phase {phase}"),
        ));
    }
    Ok(Some((
        phase,
        Totals::from_json(m.get("totals").unwrap_or(&Value::Null)),
    )))
}

/// Whether `dir` is `data` or anywhere under it, for a `dir` that may not
/// exist yet (its nearest existing ancestor is resolved).
fn inside(dir: &Path, data: &Path) -> bool {
    let Ok(data) = data.canonicalize() else {
        return dir.starts_with(data);
    };
    let mut rest = Vec::new();
    let mut at = dir;
    loop {
        if let Ok(real) = at.canonicalize() {
            let full = rest.iter().rev().fold(real, |p, c| p.join(c));
            return full.starts_with(&data);
        }
        match (at.file_name(), at.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name.to_owned());
                at = if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                };
            }
            _ => return dir.starts_with(&data),
        }
    }
}

/// Opens the dataset for `key` in `dir`, building it (or finishing an
/// interrupted build) first. `log` gets one line per step.
///
/// A complete dataset whose index this build can't open (a search schema
/// or tokenizer version newer than the one it was built with: the index
/// folder is named by both) is re-indexed from its store, and every open
/// checks that the index holds the whole corpus, so no row ever runs on
/// an empty or partial index.
pub fn open_or_build(
    dir: &Path,
    key: Key,
    log: &mut dyn FnMut(&str),
) -> Result<Dataset, Box<dyn std::error::Error>> {
    build_until(dir, key, log, None)
}

/// Opens a finished dataset whose key matches, and never builds or
/// writes one: for a run as root (`--drop-caches`), so it can't leave
/// root-owned files that later runs without root can't replace.
pub fn open_built(dir: &Path, key: Key) -> Result<Dataset, Box<dyn std::error::Error>> {
    open_finished(
        dir,
        key,
        "build it first without root (the same command without --drop-caches)",
    )
}

/// [`open_built`] for any run that must not build (`search-bench
/// --built-only`): `first` ends the error, and says what to do instead.
pub fn open_finished(
    dir: &Path,
    key: Key,
    first: &str,
) -> Result<Dataset, Box<dyn std::error::Error>> {
    let (phase, totals) = match check(dir, key) {
        Ok(Some(found)) => found,
        Ok(None) => return Err(format!("no dataset at {}: {first}", dir.display()).into()),
        Err(e) => return Err(format!("{e}: {first}").into()),
    };
    if phase != "complete" {
        return Err(format!("the dataset at {} isn't finished: {first}", dir.display()).into());
    }
    let index_path = lodestar_search::index_dir(&dir.join("index"));
    if !index_path.is_dir() {
        return Err(format!(
            "the dataset at {} has no index in this build's format: {first}",
            dir.display()
        )
        .into());
    }
    verify_index(&index_path, key)?;
    Ok(Dataset {
        dir: dir.into(),
        key,
        totals,
        built_now: false,
    })
}

/// [`open_or_build`], stopping once `stop_after` is done (tests: an
/// interrupted build).
#[doc(hidden)]
pub fn build_until(
    dir: &Path,
    key: Key,
    log: &mut dyn FnMut(&str),
    stop_after: Option<&str>,
) -> Result<Dataset, Box<dyn std::error::Error>> {
    let found = check(dir, key)?;
    let (mut phase, mut totals) = found.unwrap_or_default();
    let done = |phase: &str, step: &str| {
        PHASES.iter().position(|p| *p == phase) >= PHASES.iter().position(|p| *p == step)
            && !phase.is_empty()
    };
    let index_path = lodestar_search::index_dir(&dir.join("index"));
    if done(&phase, "complete") && !index_path.is_dir() {
        log(&format!(
            "no index for this build's search schema at {}: indexing the stored corpus",
            index_path.display()
        ));
        // Recorded, so an index rebuild a crash cuts short resumes from
        // the indexer's watermark instead of failing the coverage check.
        phase = "rollups".to_owned();
        write_manifest(dir, key, &phase, &totals)?;
        if stop_after == Some("reindex") {
            return Ok(Dataset {
                dir: dir.into(),
                key,
                totals,
                built_now: true,
            });
        }
    }
    if done(&phase, "complete") {
        verify_index(&index_path, key)?;
        return Ok(Dataset {
            dir: dir.into(),
            key,
            totals,
            built_now: false,
        });
    }
    std::fs::create_dir_all(dir)?;
    // A scratch copy left by an interrupted run is no part of a build.
    remove_scratch(dir)?;
    let n = usize::try_from(key.torrents)?;
    let db = dir.join(DB);
    let mut store = Store::open(&db, StoreConfig::default())?;
    let step = |phase: &mut String, name: &str, totals: &Totals| -> std::io::Result<bool> {
        *phase = name.to_owned();
        write_manifest(dir, key, name, totals)?;
        Ok(stop_after == Some(name))
    };
    let stopped = |key: Key, totals: Totals| Dataset {
        dir: dir.into(),
        key,
        totals,
        built_now: true,
    };
    if phase.is_empty() {
        write_manifest(dir, key, "", &totals)?;
    }
    if !done(&phase, "stored") {
        totals = store_all(&mut store, key.seed, n, log)?;
        if step(&mut phase, "stored", &totals)? {
            return Ok(stopped(key, totals));
        }
    }
    if !done(&phase, "enriched") {
        let started = Instant::now();
        let mut after = 0;
        while let Some((last, _)) =
            lodestar_pipeline::enrich::enrich_stored(&mut store, after, 5000)?
        {
            after = last;
        }
        log(&format!(
            "enriched in {:.0} s",
            started.elapsed().as_secs_f64()
        ));
        if step(&mut phase, "enriched", &totals)? {
            return Ok(stopped(key, totals));
        }
    }
    if !done(&phase, "scraped") {
        scrape_all(&mut store, key.seed)?;
        if step(&mut phase, "scraped", &totals)? {
            return Ok(stopped(key, totals));
        }
    }
    if !done(&phase, "rollups") {
        year_of_rollups(&mut store)?;
        if step(&mut phase, "rollups", &totals)? {
            return Ok(stopped(key, totals));
        }
    }
    store.checkpoint()?;
    if !done(&phase, "indexed") {
        // Here, so that a removal a crash cut short is taken up again.
        remove_other_indexes(&dir.join("index"), &index_path)?;
        let index = lodestar_search::SearchIndex::open(&index_path)?;
        index_all(&mut store, &index, log)?;
        if step(&mut phase, "indexed", &totals)? {
            return Ok(stopped(key, totals));
        }
    }
    // The store stamps two bookkeeping columns with the wall clock (when
    // each migration ran, when the dictionary was trained); nothing reads
    // them for search or sizes. Pinned, so a build is the same bytes.
    store.connection().execute_batch(&format!(
        "UPDATE schema_migrations SET applied_at = {e};
         UPDATE zstd_dicts SET created_at = {e};",
        e = synth::EPOCH
    ))?;
    store.checkpoint()?;
    drop(store);
    step(&mut phase, "complete", &totals)?;
    verify_index(&index_path, key)?;
    Ok(Dataset {
        dir: dir.into(),
        key,
        totals,
        built_now: true,
    })
}

/// Removes the index folders of other search schemas and tokenizers
/// (`v<n>-t<n>`) under `root`, all but `keep`: nothing opens them again, yet
/// they'd take their gigabytes of the disk, be copied with every
/// [`scratch`], and count in the digest line. Anything else is left alone.
fn remove_other_indexes(root: &Path, keep: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for entry in entries {
        let entry = entry?;
        let ours = entry.file_name().to_str().is_some_and(is_index_dir);
        if ours && entry.file_type()?.is_dir() && entry.path() != keep {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Removes the title lists under `root`'s index folders. A run builds one
/// beside the index it suggests from and removes it when it ends; one that
/// was killed leaves it, until the index is next opened. It's no part of the
/// dataset, and left there it would count in the digest line, so an intact
/// library would seem to be another one.
fn remove_title_sets(root: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(is_index_dir) && entry.file_type()?.is_dir() {
            let titles = entry.path().join(TITLES);
            // Never through a link: that isn't one of ours, and the digest
            // refuses it.
            if std::fs::symlink_metadata(&titles).is_ok_and(|m| m.is_dir()) {
                std::fs::remove_dir_all(titles)?;
            }
        }
    }
    Ok(())
}

/// The folder a search index keeps its title list in (`TITLES_DIR` of
/// `lodestar_search`).
pub(crate) const TITLES: &str = "titles";

/// Whether `name` is one [`lodestar_search::index_dir`] gives: `v10-t2`.
fn is_index_dir(name: &str) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix('v')
        .and_then(|rest| rest.split_once("-t"))
        .is_some_and(|(schema, tokenizer)| number(schema) && number(tokenizer))
}

/// Fails unless the index at `path` holds every torrent of `key`.
fn verify_index(path: &Path, key: Key) -> Result<(), Box<dyn std::error::Error>> {
    let docs = lodestar_search::SearchIndex::open(path)?.num_docs();
    if docs != key.torrents {
        return Err(format!(
            "the dataset's index at {} holds {docs} torrents of {}: delete the folder to rebuild",
            path.display(),
            key.torrents
        )
        .into());
    }
    Ok(())
}

/// Stores `n` torrents as the pipeline does: [`TRAIN`] without a
/// dictionary, then a trained one, the first ones recompressed with it,
/// and the rest with it. A resumed build skips what's stored, trains only
/// if no dictionary was stored (a crash after training keeps that one),
/// and recompresses again, which rewrites only blobs not yet on it.
fn store_all(
    store: &mut Store,
    seed: u64,
    n: usize,
    log: &mut dyn FnMut(&str),
) -> Result<Totals, Box<dyn std::error::Error>> {
    let mut totals = Totals::default();
    let mut generator = Generator::new(seed);
    let have = (store.count()? as usize).min(n);
    // Totals cover the whole corpus, so the skipped part is counted too.
    for _ in 0..have {
        count(&generator.next_torrent(), &mut totals)?;
    }
    let first = TRAIN.min(n);
    if have < first {
        load(store, &mut generator, first - have, &mut totals)?;
    }
    if have <= first {
        let trained: bool =
            store
                .connection()
                .query_row("SELECT count(*) > 0 FROM zstd_dicts", [], |r| r.get(0))?;
        if !trained {
            store.train_file_dict(first, DICT_SIZE)?;
        }
        store.recompress_files(1000)?;
        log(&format!("stored {first}, dictionary trained"));
    }
    let started = Instant::now();
    let from = have.max(first);
    let mut done = from;
    while done < n {
        let take = (n - done).min(100_000);
        load(store, &mut generator, take, &mut totals)?;
        done += take;
        log(&format!(
            "stored {done} ({:.0}/s)",
            (done - from) as f64 / started.elapsed().as_secs_f64()
        ));
    }
    Ok(totals)
}

fn count(t: &synth::SynthTorrent, totals: &mut Totals) -> Result<(), Box<dyn std::error::Error>> {
    let info = Info::parse(&t.info)?;
    totals.files += info.files.len() as u64;
    totals.info_bytes += t.info.len() as u64;
    totals.raw_tree_bytes += filetree::encode(&info.files, info.path_encoding)?.len() as u64;
    Ok(())
}

/// Generates and inserts `n` torrents in batches of 1,000, counting them
/// into `totals` (`size-report`'s load).
pub fn load(
    store: &mut Store,
    generator: &mut Generator,
    n: usize,
    totals: &mut Totals,
) -> Result<(), Box<dyn std::error::Error>> {
    const BATCH: usize = 1000;
    let mut left = n;
    while left > 0 {
        let take = left.min(BATCH);
        left -= take;
        let t0 = Instant::now();
        let synth: Vec<_> = generator.by_ref().take(take).collect();
        let infos: Vec<Info> = synth
            .iter()
            .map(|t| Info::parse(&t.info))
            .collect::<Result<_, _>>()?;
        totals.generate_parse += t0.elapsed();
        for (t, info) in synth.iter().zip(&infos) {
            totals.files += info.files.len() as u64;
            totals.info_bytes += t.info.len() as u64;
            totals.raw_tree_bytes +=
                filetree::encode(&info.files, info.path_encoding)?.len() as u64;
        }
        let batch: Vec<_> = synth
            .iter()
            .zip(&infos)
            .map(|(t, info)| NewTorrent {
                info,
                raw_info: Some(&t.info),
                discovered_at: t.discovered_at,
                metadata_at: t.discovered_at + 5,
                extra_flags: 0,
                source: SourceId::new(0).expect("valid id"),
            })
            .collect();
        let t1 = Instant::now();
        store.insert(&batch)?;
        totals.store += t1.elapsed();
    }
    Ok(())
}

/// Writes one scrape result per stored torrent: about 40% of swarms are
/// live (a heavy tail of seeders, one to six of the 20 trackers reporting,
/// and history); the rest are dead.
pub fn scrape_all(store: &mut Store, seed: u64) -> Result<(), Box<dyn std::error::Error>> {
    let trackers = (0..TRACKERS)
        .map(|i| store.upsert_tracker(&format!("udp://tracker{i}.example:6969"), SCRAPED_AT))
        .collect::<Result<Vec<u16>, _>>()?;
    let mut after = 0;
    loop {
        let ids = store.ids_after(after, 5000)?;
        let Some(&last) = ids.last() else {
            return Ok(());
        };
        after = last;
        let updates: Vec<SwarmUpdate> = ids
            .iter()
            .map(|&id| synth_swarm(id, seed, &trackers))
            .collect();
        store.write(&WriteBatch {
            swarm: &updates,
            ..WriteBatch::default()
        })?;
    }
}

fn synth_swarm(id: i64, seed: u64, trackers: &[u16]) -> SwarmUpdate {
    // splitmix64: a cheap, well-mixed draw per torrent.
    let mut x = (id as u64 ^ seed).wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    let live = x % 100 < 40;
    let mut u = SwarmUpdate {
        torrent_id: id,
        at: SCRAPED_AT,
        seeders: 0,
        leechers: 0,
        completed: 0,
        trackers_reporting: 0,
        trackers_checked: trackers.len() as u16,
        dht: ((x >> 40) % 10 < 7).then_some((0, 0)),
        per_tracker: Vec::new(),
        next_scrape_at: SCRAPED_AT + 2 * 86_400,
        flags: 0,
        interest: false,
    };
    if live {
        // 70% of live swarms under 10 seeders, 25% under 100, 5% under 1,000.
        let scale = [10, 100, 1_000][((x >> 8) % 100 / 70 + (x >> 8) % 100 / 95) as usize];
        u.seeders = ((x >> 16) % scale) as u32;
        u.leechers = u.seeders / 3 + ((x >> 24) % 7) as u32;
        u.completed = u.seeders * 20 + ((x >> 32) % 100) as u32;
        let reporting = 1 + (x >> 44) % 6;
        let first = (x >> 50) as usize;
        u.per_tracker = (0..reporting as usize)
            .map(|k| TrackerCounts {
                tracker: trackers[(first + k * 7) % trackers.len()],
                seeders: u.seeders,
                leechers: u.leechers,
                completed: u.completed,
            })
            .collect();
        u.trackers_reporting = reporting as u16;
        u.dht = u.dht.map(|_| (u.seeders / 2, u.leechers / 2));
        u.next_scrape_at = SCRAPED_AT + 6 * 3600;
    }
    u
}

/// A busy crawler's hour of Insights rows: B11a's wide hour, every metric
/// code and all ten loss reasons (`examples/reporting-overhead.rs`
/// `wide_hour`): rollups as (metric, dim, key, value), cohorts as
/// (source, stage, reason, count).
type Hour = (Vec<(u32, u32, i64, i64)>, Vec<(i64, u8, u8, i64)>);

pub fn wide_hour() -> Hour {
    let mut r = Vec::new();
    for source in 0..2 {
        for strategy in 0..3 {
            r.push((1, source, strategy, 900));
            r.push((2, source, strategy, 300));
        }
        r.push((3, source, 0, 2));
        r.push((4, source, 0, 120));
    }
    for tracker in 0..8 {
        for outcome in 0..3 {
            r.push((5, tracker, outcome, 40));
        }
    }
    r.extend((0..17).map(|k| (9, 0, k, 3)));
    for t in 0..12 {
        r.push((10, t, 0, 10));
        r.push((10, t, 1, 2));
    }
    r.extend((80..110).map(|b| (11, 0, b, 4)));
    r.extend((0..2).map(|d| (12, d, 0, 3600)));
    for m in 6..=8 {
        r.extend((0..12).map(|k| (m, 0, k, 5)));
    }
    r.push((13, 0, 0, 1_000_000));
    r.push((14, 3, 0, 300));
    r.extend((1..=10).map(|reason| (14, 6, reason, 20)));
    r.extend((0..12).map(|t| (15, t, 0, 1)));
    let mut c = Vec::new();
    for source in 0..2 {
        for (stage, reason) in [(1, 0), (2, 0), (3, 0), (4, 0), (5, 0)] {
            c.push((source, stage, reason, 100));
        }
        c.extend((1..=10).map(|reason| (source, 6, reason, 10)));
    }
    (r, c)
}

/// A year of [`wide_hour`] ending at [`ANCHOR_HOUR`], with an index
/// watermark row an hour, compacted as the recorder does at the anchor
/// (30 days kept hourly).
fn year_of_rollups(store: &mut Store) -> Result<(), Box<dyn std::error::Error>> {
    let hour = wide_hour();
    {
        let c = store.connection();
        // From nothing, so a phase a crash cut short (compaction commits a
        // day at a time, adding into the day tables) never folds twice.
        // A new store has no Insights rows of its own.
        c.execute_batch(
            "BEGIN;
             DELETE FROM rollup_hour; DELETE FROM cohort_hour;
             DELETE FROM rollup_day; DELETE FROM cohort_day;
             DELETE FROM index_watermark_hour;
             UPDATE insights_state SET value = 0
                 WHERE key IN ('compacted_before_day', 'last_compaction_at');
             COMMIT;",
        )?;
        c.execute_batch("BEGIN")?;
        let mut r = c.prepare(
            "INSERT OR REPLACE INTO rollup_hour (hour, metric, dim, key, value) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        let mut k = c.prepare(
            "INSERT OR REPLACE INTO cohort_hour (cohort, source, stage, reason, count) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        let mut w = c.prepare(
            "INSERT OR REPLACE INTO index_watermark_hour (hour, last_id) VALUES (?1, ?2)",
        )?;
        for h in ANCHOR_HOUR - 365 * 24..ANCHOR_HOUR {
            for &(m, d, key, v) in &hour.0 {
                r.execute((h, m, d, key, v))?;
            }
            for &(s, st, re, n) in &hour.1 {
                k.execute((h, s, st, re, n))?;
            }
            w.execute((h, h * 100))?;
        }
        drop((r, k, w));
        c.execute_batch("COMMIT")?;
    }
    let r = store.compact_rollups(CompactOptions {
        now: ANCHOR_HOUR * 3600,
        keep_days: 30,
        hold_from_day: None,
        budget: Duration::from_secs(24 * 3600),
        kind: &metric::aggregation,
    })?;
    if !r.done {
        return Err("rollup compaction didn't finish".into());
    }
    Ok(())
}

/// Indexes the whole store into `index`, committing every
/// [`COMMIT_EVERY`] torrents.
fn index_all(
    store: &mut Store,
    index: &lodestar_search::SearchIndex,
    log: &mut dyn FnMut(&str),
) -> Result<(), Box<dyn std::error::Error>> {
    let started = Instant::now();
    let mut indexer = index.writer(INDEX_HEAP)?;
    loop {
        let added = indexer.catch_up(store, 20_000)?;
        if added == 0 {
            break;
        }
        if indexer.pending() >= COMMIT_EVERY {
            indexer.commit()?;
            log(&format!(
                "indexed up to id {} ({:.0}/s)",
                indexer.last_id(),
                indexer.last_id() as f64 / started.elapsed().as_secs_f64()
            ));
        }
    }
    indexer.commit()?;
    indexer.finish()?;
    Ok(())
}

/// The tables [`digest`] covers, in its order.
pub const DIGESTED: [&str; 13] = [
    "torrents",
    "torrent_files",
    "zstd_dicts",
    "swarm",
    "swarm_trackers",
    "swarm_history",
    "trackers",
    "rollup_hour",
    "cohort_hour",
    "rollup_day",
    "cohort_day",
    "index_watermark_hour",
    "insights_state",
];

/// FNV-1a, with a separator after each value so ("ab", "c") and
/// ("a", "bc") differ.
struct Fnv(u64);

impl Fnv {
    fn new() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    fn eat(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
        self.0 ^= 0xff;
        self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
    }

    fn value(&mut self, v: lodestar_store::rusqlite::types::ValueRef<'_>) {
        use lodestar_store::rusqlite::types::ValueRef;
        match v {
            ValueRef::Null => self.eat(b"N"),
            ValueRef::Integer(v) => self.eat(&v.to_le_bytes()),
            ValueRef::Real(v) => self.eat(&v.to_le_bytes()),
            ValueRef::Text(t) | ValueRef::Blob(t) => self.eat(t),
        }
    }
}

/// Calls `each` with every row of `table`, in the digest's order.
fn read_rows(
    c: &lodestar_store::rusqlite::Connection,
    table: &str,
    each: &mut dyn FnMut(
        &lodestar_store::rusqlite::Row<'_>,
        usize,
    ) -> lodestar_store::rusqlite::Result<()>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut stmt = c.prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2"))?;
    let cols = stmt.column_count();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        each(row, cols)?;
    }
    Ok(())
}

/// The store's dictionaries, to decode its file-tree blobs with.
fn dictionaries(
    c: &lodestar_store::rusqlite::Connection,
) -> Result<lodestar_store::BlobCodec, Box<dyn std::error::Error>> {
    let mut codec = lodestar_store::BlobCodec::new(0);
    let mut stmt = c.prepare("SELECT id, data FROM zstd_dicts")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
    for row in rows {
        let (id, data) = row?;
        codec.add_dict(id, data);
    }
    Ok(codec)
}

/// A `torrent_files` row's blob as the digest reads it: the tree it
/// decodes to, so two encodings of one tree are the same (zstd at the
/// store's settings has given two encodings of one tree on macOS arm64;
/// see `docs/decisions/2026-11-14-X-flake-dataset-macos.md`). A blob that
/// won't decode fails the read, naming its torrent: a dataset that holds
/// one is broken, whatever the other store holds.
fn file_tree(
    codec: &mut lodestar_store::BlobCodec,
    row: &lodestar_store::rusqlite::Row<'_>,
) -> lodestar_store::rusqlite::Result<Vec<u8>> {
    let torrent: i64 = row.get(0)?;
    let id: i64 = row.get(1)?;
    let dict: Option<i64> = row.get(2)?;
    let data: Vec<u8> = row.get(3)?;
    let failed = |why: String| {
        lodestar_store::rusqlite::Error::FromSqlConversionFailure(
            3,
            lodestar_store::rusqlite::types::Type::Blob,
            format!("torrent {torrent}'s file tree won't decode: {why}").into(),
        )
    };
    let kind =
        lodestar_store::Codec::from_id(id).ok_or_else(|| failed(format!("unknown codec {id}")))?;
    codec
        .decompress(kind, dict, &data)
        .map_err(|e| failed(e.to_string()))
}

/// The digest's reading of one column: `torrent_files.data` as its tree,
/// every other column as it is.
fn column(
    table: &str,
    i: usize,
    codec: &mut lodestar_store::BlobCodec,
    row: &lodestar_store::rusqlite::Row<'_>,
    h: &mut Fnv,
) -> lodestar_store::rusqlite::Result<()> {
    if table == "torrent_files" && i == 3 {
        h.eat(&file_tree(codec, row)?);
    } else {
        h.value(row.get_ref(i)?);
    }
    Ok(())
}

/// A digest of the dataset's content: every torrent row, file tree and
/// swarm row in id order, the dictionary, and the rollups, by FNV-1a.
/// Equal for two builds with the same key; it names no file's bytes, so
/// it also checks a copy. A file tree counts by its torrent, codec,
/// dictionary and the tree it decodes to, not its compressed bytes, and
/// one that won't decode fails it; the dictionaries count by their bytes.
pub fn digest(db: &Path) -> Result<u64, Box<dyn std::error::Error>> {
    use lodestar_store::rusqlite::{Connection, OpenFlags};
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut codec = dictionaries(&c)?;
    let mut h = Fnv::new();
    for table in DIGESTED {
        h.eat(table.as_bytes());
        read_rows(&c, table, &mut |row, cols| {
            for i in 0..cols {
                column(table, i, &mut codec, row, &mut h)?;
            }
            Ok(())
        })?;
    }
    Ok(h.0)
}

/// Why [`digest_line`] gives no line for a folder.
#[derive(Debug)]
pub enum NoDigest {
    /// Not a dataset this tool built (or one it may never touch, or an
    /// unreadable manifest): it must never be deleted.
    Foreign(Refused),
    /// Nothing there, or a dataset this tool built that isn't a finished
    /// one for this key and store schema, or whose content can't be read:
    /// safe to rebuild.
    Unusable(String),
}

impl fmt::Display for NoDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoDigest::Foreign(e) => e.fmt(f),
            NoDigest::Unusable(why) => f.write_str(why),
        }
    }
}

/// The line `bench/datasets/10m.digest` holds for the finished dataset in
/// `dir`: its key, the store schema and [`content_sha256`] (X-sec-S5-08-09).
/// Bench 10M reuses a dataset only when this line equals the committed one.
/// It opens the store read-only and changes nothing of the dataset's. It
/// removes only title lists a killed run left ([`remove_title_sets`]).
pub fn digest_line(dir: &Path, key: Key) -> Result<String, NoDigest> {
    let phase = match check(dir, key) {
        Ok(Some((phase, _))) => phase,
        Ok(None) => {
            return Err(NoDigest::Unusable(format!(
                "no dataset at {}",
                dir.display()
            )));
        }
        Err(e @ (Refused::Mismatch { .. } | Refused::StoreSchema { .. })) => {
            return Err(NoDigest::Unusable(e.to_string()));
        }
        Err(e) => return Err(NoDigest::Foreign(e)),
    };
    if phase != "complete" {
        return Err(NoDigest::Unusable(format!(
            "the dataset at {} isn't finished",
            dir.display()
        )));
    }
    remove_title_sets(&dir.join("index")).map_err(|e| {
        NoDigest::Unusable(format!(
            "a title list left in the dataset at {} can't be removed: {e}",
            dir.display()
        ))
    })?;
    let sha = content_sha256(dir).map_err(|e| {
        NoDigest::Unusable(format!(
            "the dataset at {} can't be read: {e}",
            dir.display()
        ))
    })?;
    Ok(format!(
        "format={} generator={} seed={} torrents={} store_schema={} sha256={sha}",
        key.format,
        key.generator,
        key.seed,
        key.torrents,
        lodestar_store::latest_schema_version()
    ))
}

/// SHA-256 over what the bins read of a dataset: the manifest's bytes;
/// the store's schema (every table, index, view and trigger in
/// `sqlite_master`) and every row of every table, in key order, once
/// `PRAGMA integrity_check` has found every index consistent with its table;
/// and every file under `index/` (its relative path, size and bytes, in path
/// order). Not the store file's bytes: a read-only open leaves SQLite's side
/// files beside it, so they aren't stable across runs. Anything under
/// `index/` but a plain file or folder is an error.
pub fn content_sha256(dir: &Path) -> Result<String, String> {
    use lodestar_store::rusqlite::types::ValueRef;
    use lodestar_store::rusqlite::{Connection, OpenFlags};
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    hash_file(&mut h, MANIFEST, &dir.join(MANIFEST))?;

    let sql = |e: lodestar_store::rusqlite::Error| format!("{DB}: {e}");
    let c =
        Connection::open_with_flags(dir.join(DB), OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql)?;
    let check: Vec<String> = c
        .prepare("PRAGMA integrity_check")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
        .map_err(sql)?;
    if check != ["ok"] {
        return Err(format!(
            "{DB} fails its integrity check: {}",
            check.join("; ")
        ));
    }
    let value = |h: &mut Sha256, v: ValueRef<'_>| {
        let (tag, bytes): (u8, Vec<u8>) = match v {
            ValueRef::Null => (b'N', Vec::new()),
            ValueRef::Integer(i) => (b'I', i.to_le_bytes().to_vec()),
            ValueRef::Real(r) => (b'R', r.to_le_bytes().to_vec()),
            ValueRef::Text(t) => (b'T', t.to_vec()),
            ValueRef::Blob(b) => (b'B', b.to_vec()),
        };
        h.update([tag]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(&bytes);
    };
    let mut tables = Vec::new();
    {
        let mut s = c
            .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name")
            .map_err(sql)?;
        let mut rows = s.query([]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            for i in 0..4 {
                value(&mut h, row.get_ref(i).map_err(sql)?);
            }
            let (kind, name, text): (String, String, Option<String>) = (
                row.get(0).map_err(sql)?,
                row.get(1).map_err(sql)?,
                row.get(3).map_err(sql)?,
            );
            let text = text.unwrap_or_default().to_ascii_uppercase();
            if kind == "table" && !text.starts_with("CREATE VIRTUAL TABLE") {
                tables.push((name, text.contains("WITHOUT ROWID")));
            }
        }
    }
    for (table, without_rowid) in tables {
        let quoted = format!("\"{}\"", table.replace('"', "\"\""));
        let order = if without_rowid {
            let mut s = c
                .prepare(&format!(
                    "SELECT name FROM pragma_table_info({}) WHERE pk > 0 ORDER BY pk",
                    sql_text(&table)
                ))
                .map_err(sql)?;
            let keys: Vec<String> = s
                .query_map([], |r| r.get(0))
                .map_err(sql)?
                .collect::<Result<_, _>>()
                .map_err(sql)?;
            keys.iter()
                .map(|k| format!("\"{}\"", k.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            "rowid".to_owned()
        };
        h.update(table.as_bytes());
        h.update([0]);
        let mut s = c
            .prepare(&format!("SELECT * FROM {quoted} ORDER BY {order}"))
            .map_err(sql)?;
        let cols = s.column_count();
        let mut rows = s.query([]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            for i in 0..cols {
                value(&mut h, row.get_ref(i).map_err(sql)?);
            }
        }
    }

    let mut files = Vec::new();
    let mut todo = vec![(dir.join("index"), "index".to_owned())];
    while let Some((at, rel)) = todo.pop() {
        let entries = std::fs::read_dir(&at).map_err(|e| format!("{rel}: {e}"))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("{rel}: {e}"))?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|n| format!("a file name that isn't UTF-8: {n:?}"))?;
            let rel = format!("{rel}/{name}");
            let kind = std::fs::symlink_metadata(entry.path())
                .map_err(|e| format!("{rel}: {e}"))?
                .file_type();
            if kind.is_dir() {
                todo.push((entry.path(), rel));
            } else if kind.is_file() {
                files.push((rel, entry.path()));
            } else {
                return Err(format!("{rel} is neither a file nor a folder"));
            }
        }
    }
    files.sort();
    for (rel, path) in files {
        hash_file(&mut h, &rel, &path)?;
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A string as an SQL literal.
fn sql_text(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// One file into a digest: its name, a separator, its size and its bytes.
fn hash_file(h: &mut sha2::Sha256, rel: &str, path: &Path) -> Result<(), String> {
    use sha2::Digest;
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("{rel}: {e}"))?;
    let size = f.metadata().map_err(|e| format!("{rel}: {e}"))?.len();
    h.update(rel.as_bytes());
    h.update([0]);
    h.update(size.to_le_bytes());
    let mut buf = vec![0u8; 1 << 20];
    let mut read = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("{rel}: {e}"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        read += n as u64;
    }
    if read != size {
        return Err(format!("{rel} changed while it was read"));
    }
    Ok(())
}

/// A row's first two columns as text, and each column's hash.
type KeyedRow = (String, Vec<u64>);

/// Where two datasets' content differs, for a test's failure message:
/// each table that differs, its row counts, and its first differing row
/// (by its first two columns, and the column that differs). `None` when
/// they hold the same content.
pub fn explain_difference(
    a: &Path,
    b: &Path,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    use lodestar_store::rusqlite::{Connection, OpenFlags};
    let open = |p: &Path| Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY);
    let (ca, cb) = (open(a)?, open(b)?);
    let rows = |c: &Connection, table: &str| -> Result<Vec<KeyedRow>, Box<dyn std::error::Error>> {
        let mut codec = dictionaries(c)?;
        let mut out = Vec::new();
        read_rows(c, table, &mut |row, cols| {
            let text = |i: usize| -> String {
                use lodestar_store::rusqlite::types::ValueRef;
                match row.get_ref(i) {
                    Ok(ValueRef::Integer(v)) => v.to_string(),
                    Ok(ValueRef::Text(t)) => String::from_utf8_lossy(t).into_owned(),
                    Ok(other) => format!("{:?}", other.data_type()),
                    Err(e) => e.to_string(),
                }
            };
            let key = format!(
                "({}, {})",
                text(0),
                if cols > 1 { text(1) } else { String::new() }
            );
            let mut each = Vec::with_capacity(cols);
            for i in 0..cols {
                let mut h = Fnv::new();
                column(table, i, &mut codec, row, &mut h)?;
                each.push(h.0);
            }
            out.push((key, each));
            Ok(())
        })?;
        Ok(out)
    };
    let mut found = Vec::new();
    for table in DIGESTED {
        let (ra, rb) = (rows(&ca, table)?, rows(&cb, table)?);
        if ra == rb {
            continue;
        }
        let first = ra.iter().zip(&rb).position(|(x, y)| x != y);
        let detail = match first {
            Some(i) => {
                let col = ra[i].1.iter().zip(&rb[i].1).position(|(x, y)| x != y);
                format!("row {i}: {} against {}, column {col:?}", ra[i].0, rb[i].0)
            }
            None => "one is a prefix of the other".to_owned(),
        };
        found.push(format!(
            "{table} ({} and {} rows; {detail})",
            ra.len(),
            rb.len()
        ));
    }
    Ok((!found.is_empty()).then(|| found.join("; ")))
}

/// The folder writing rows run in: a copy of the store and indexes, made
/// fresh by [`scratch`].
pub fn scratch_dir(dir: &Path) -> PathBuf {
    dir.join("scratch")
}

fn remove_scratch(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(scratch_dir(dir)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A fresh copy of `ds`'s store and indexes to write to (the copy
/// reflinks where the filesystem can). Returns its folder, laid out as
/// the dataset is; the caller removes it with [`drop_scratch`].
pub fn scratch(ds: &Dataset) -> std::io::Result<PathBuf> {
    remove_scratch(&ds.dir)?;
    let to = scratch_dir(&ds.dir);
    std::fs::create_dir_all(&to)?;
    std::fs::copy(ds.db(), to.join(DB))?;
    copy_tree(&ds.index_root(), &to.join("index"))?;
    Ok(to)
}

/// Removes the scratch copy.
pub fn drop_scratch(ds: &Dataset) -> std::io::Result<()> {
    remove_scratch(&ds.dir)
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

// ── The report ──────────────────────────────────────────────────────────

/// The JSON report's format. Raise it when a field changes meaning.
pub const REPORT_FORMAT: u32 = 1;

/// A row's outcome. Only [`Status::Pass`] and [`Status::Reported`] (no
/// budget) and [`Status::Off`] (not offered in this mode, by design)
/// leave a report able to pass.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Pass,
    Fail,
    /// Measured; §3 sets no number for it.
    Reported,
    /// The build can't do it yet (the reason says what's missing).
    Unavailable(String),
    /// It ran but the value can't be trusted (the reason says why).
    Unmeasured(String),
    /// Not offered in this mode by design (low-resource regex and file
    /// queries).
    Off(String),
}

/// One measured line.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Stable, e.g. `search.keyword.1-common-word.p95`.
    pub id: String,
    /// The §3 row it answers to, e.g. "Keyword search, top 50".
    pub budget_row: &'static str,
    pub value: Option<f64>,
    pub unit: &'static str,
    /// Passes when `value <= budget`.
    pub budget: Option<f64>,
    /// Who set `budget`: [`SPEC`], [`RUNNER`] or a plan's name. `None`
    /// where the tool doesn't say.
    pub limit_from: Option<&'static str>,
    /// A tighter figure to read the value against. Never gated.
    pub wanted: Option<f64>,
    /// What else a reader must know of the figure, a passing one too: the
    /// queries that were cut short.
    pub note: Option<String>,
    pub status: Status,
}

/// [`Row::limit_from`]: architecture §3 sets the limit.
pub const SPEC: &str = "§3";
/// [`Row::limit_from`]: the build runner set it, against regressions; §3
/// has no figure for the row.
pub const RUNNER: &str = "runner";

impl Row {
    /// A value against an upper bound (`None`: reported only).
    pub fn measured(
        id: impl Into<String>,
        budget_row: &'static str,
        value: f64,
        unit: &'static str,
        budget: Option<f64>,
    ) -> Row {
        let status = match budget {
            _ if !value.is_finite() || value < 0.0 => {
                Status::Unmeasured(format!("value {value} is not a measurement"))
            }
            Some(b) if value <= b => Status::Pass,
            Some(_) => Status::Fail,
            None => Status::Reported,
        };
        Row {
            id: id.into(),
            budget_row,
            value: Some(value),
            unit,
            budget,
            limit_from: None,
            wanted: None,
            note: None,
            status,
        }
    }

    /// A row with no value.
    pub fn without(
        id: impl Into<String>,
        budget_row: &'static str,
        unit: &'static str,
        budget: Option<f64>,
        status: Status,
    ) -> Row {
        Row {
            id: id.into(),
            budget_row,
            value: None,
            unit,
            budget,
            limit_from: None,
            wanted: None,
            note: None,
            status,
        }
    }

    /// The row with who set its limit, and the figure wanted, if any.
    pub fn limited(self, from: &'static str, wanted: Option<f64>) -> Row {
        Row {
            limit_from: Some(from),
            wanted,
            ..self
        }
    }

    /// The row with a note.
    pub fn noted(self, note: Option<String>) -> Row {
        Row { note, ..self }
    }

    fn to_json(&self) -> Value {
        let (status, reason) = match &self.status {
            Status::Pass => ("pass", None),
            Status::Fail => ("fail", None),
            Status::Reported => ("reported", None),
            Status::Unavailable(r) => ("unavailable", Some(r)),
            Status::Unmeasured(r) => ("unmeasured", Some(r)),
            Status::Off(r) => ("off", Some(r)),
        };
        json!({
            "id": self.id,
            "budget_row": self.budget_row,
            "value": self.value,
            "unit": self.unit,
            "budget": self.budget,
            "limit_from": self.limit_from,
            "wanted": self.wanted,
            "note": self.note,
            "status": status,
            "reason": reason,
        })
    }
}

/// A row id's slug: lowercase ASCII letters and digits, anything else
/// one dash ("file index (smart)" is `file-index-smart`).
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

/// The verdict over every row: `fail` if any row failed, else
/// `incomplete` if any is unavailable or unmeasured, else `pass`.
pub fn verdict(rows: &[Row]) -> &'static str {
    if rows.iter().any(|r| r.status == Status::Fail) {
        "fail"
    } else if rows
        .iter()
        .any(|r| matches!(r.status, Status::Unavailable(_) | Status::Unmeasured(_)))
    {
        "incomplete"
    } else {
        "pass"
    }
}

/// The whole report: the machine, the dataset, the revision, the rows.
pub fn report(tool: &str, mode: &str, key: Option<Key>, dir: Option<&Path>, rows: &[Row]) -> Value {
    json!({
        "report_format": REPORT_FORMAT,
        "tool": tool,
        "mode": mode,
        "verdict": verdict(rows),
        "machine": machine(dir),
        "dataset": key.map(Key::to_json),
        "git": git(),
        "rows": rows.iter().map(Row::to_json).collect::<Vec<_>>(),
    })
}

/// Writes `report` to `path` (through a temporary file, so a reader
/// never sees half of one).
pub fn write_report(path: &Path, report: &Value) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(report).expect("json"))?;
    std::fs::rename(tmp, path)
}

/// Cores, memory, CPU, kernel and the dataset disk's kind. Linux reads
/// `/proc` and `/sys`; anything unreadable is `null`, never a guess.
pub fn machine(dir: Option<&Path>) -> Value {
    let read = |p: &str| std::fs::read_to_string(p).ok();
    let meminfo = read("/proc/meminfo");
    let mem = meminfo.as_deref().and_then(|m| {
        let kb: u64 = m
            .lines()
            .find_map(|l| l.strip_prefix("MemTotal:"))?
            .trim()
            .trim_end_matches("kB")
            .trim()
            .parse()
            .ok()?;
        Some(kb * 1024)
    });
    let cpu = read("/proc/cpuinfo").and_then(|c| {
        c.lines()
            .find_map(|l| l.strip_prefix("model name"))
            .and_then(|l| l.split_once(':'))
            .map(|(_, v)| v.trim().to_owned())
    });
    json!({
        "cores": std::thread::available_parallelism().ok().map(|n| n.get()),
        "memory_bytes": mem,
        "cpu": cpu,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "kernel": read("/proc/sys/kernel/osrelease").map(|s| s.trim().to_owned()),
        "disk": dir.map(disk_kind),
    })
}

/// "nvme", "ssd", "hdd" or "unknown" for the block device holding `dir`
/// (an overlay or network filesystem has none: "unknown").
pub fn disk_kind(dir: &Path) -> &'static str {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::metadata(dir) else {
            return "unknown";
        };
        let dev = meta.dev();
        let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
        let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
        let Ok(sys) = std::fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")) else {
            return "unknown";
        };
        // A partition's queue is its disk's.
        let rotational = [
            sys.join("queue/rotational"),
            sys.join("../queue/rotational"),
        ]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok());
        if sys.to_string_lossy().contains("nvme") {
            return "nvme";
        }
        match rotational.as_deref().map(str::trim) {
            Some("0") => "ssd",
            Some("1") => "hdd",
            _ => "unknown",
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        "unknown"
    }
}

/// The revision measured: `$GITHUB_SHA` in CI, else `git rev-parse`, and
/// whether the tree had changes.
pub fn git() -> Value {
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let rev = std::env::var("GITHUB_SHA")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| run(&["rev-parse", "HEAD"]));
    let dirty = run(&["status", "--porcelain", "--untracked-files=no"]).map(|s| !s.is_empty());
    json!({ "rev": rev, "dirty": dirty })
}

#[cfg(test)]
mod tests {
    use super::{inside, is_index_dir};
    use std::path::Path;

    #[test]
    fn inside_the_data_dir_is_any_folder_under_it_existing_or_not() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir_all(data.join("sub")).unwrap();
        std::fs::create_dir_all(root.path().join("data2")).unwrap();
        assert!(inside(&data, &data));
        assert!(inside(&data.join("sub"), &data), "an existing subfolder");
        assert!(
            inside(&data.join("new/deeper"), &data),
            "two levels down, not created yet"
        );
        assert!(
            inside(&data.join("sub/../sub/x"), &data),
            "through a `..` that stays inside"
        );
        assert!(
            !inside(&root.path().join("data2"), &data),
            "a sibling sharing a prefix"
        );
        assert!(!inside(&root.path().join("data2/x"), &data));
        assert!(
            !inside(&data.join("../elsewhere"), &data),
            "a `..` that leaves it"
        );
        assert!(!inside(root.path(), &data), "its parent");
    }

    #[test]
    fn only_an_index_folders_name_is_one() {
        let ours = lodestar_search::index_dir(Path::new("index"));
        assert!(is_index_dir(ours.file_name().unwrap().to_str().unwrap()));
        assert!(is_index_dir("v9-t12"));
        for other in [
            "",
            "v",
            "v10",
            "v10-t",
            "v-t3",
            "v10-t2.bak",
            "vx-t3",
            "10-t3",
        ] {
            assert!(!is_index_dir(other), "{other}");
        }
    }

    #[test]
    fn a_relative_path_resolves_against_the_working_directory() {
        let cwd = std::env::current_dir().unwrap();
        assert!(inside(Path::new("not-created-yet/x"), &cwd));
        assert!(inside(Path::new("."), &cwd));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_into_the_data_dir_is_inside_it() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&data, &link).unwrap();
        assert!(inside(&link, &data));
        assert!(inside(&link.join("new"), &data));
    }
}
