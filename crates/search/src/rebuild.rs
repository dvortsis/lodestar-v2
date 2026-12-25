//! Rebuilding the index for a new schema or tokenizer (architecture §8,
//! "Index evolution"): the newest complete older index keeps serving
//! while this build's index is built beside it, then readers and the
//! live indexer swap to the new one and the old directory is deleted.
//!
//! The index root holds one directory per version:
//!
//! - `v{schema}-t{tokenizer}`: complete. Only a finished build is ever
//!   given this name, by an atomic rename, so the name is the proof.
//! - `v{schema}-t{tokenizer}.building`: in progress. It's an ordinary
//!   index whose commit payloads carry its watermarks (§16), so an
//!   interrupted build resumes where its last commit left it. A
//!   `COMPLETE` marker is written after its final commit and before the
//!   rename, so a crash between the two only needs the rename.
//! - `*.trash`: an old directory renamed away before it's deleted, so a
//!   half-deleted index never keeps a complete-looking name.
//!
//! An exclusive lock on `.lock` in the root keeps a second instance out.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lodestar_store::reindex_prune::{self, ReindexReaders};
use lodestar_store::{Store, StoreConfig};
use tantivy::directory::{Directory, DirectoryLock, Lock, MmapDirectory};

use crate::cache::{CacheConfig, ResultCache};
use crate::hashes::StoreHashes;
use crate::index::{Compat, Error, Indexer, Result, SearchIndex};
use crate::lease::{LeaseConfig, Leases};
use crate::live::{CommitHook, Committed, IndexStats, LiveConfig, LiveIndexer};
use crate::schema::{SCHEMA_VERSION, TOKENIZER_VERSION};
use crate::space::{self, FreeSpace};
use crate::warm::{WARM_AT_MOST, Warmed};

const BUILDING: &str = ".building";
const TRASH: &str = ".trash";
/// Rounds in a row that what's left of the store may fail to shrink
/// before the build stops following it and leaves the rest to the swap
/// (X-rebuild-swap-mem).
const FOLLOW_PATIENCE: u32 = 3;
/// Written into a `.building` directory after its final commit.
const MARKER: &str = "COMPLETE";
const LOCK_FILE: &str = ".lock";

/// An index's schema and tokenizer versions, which name its directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IndexVersion {
    pub schema: u32,
    pub tokenizer: u32,
}

impl IndexVersion {
    /// This build's.
    pub const CURRENT: IndexVersion = IndexVersion {
        schema: SCHEMA_VERSION,
        tokenizer: TOKENIZER_VERSION,
    };

    /// The complete index's directory name, `v{schema}-t{tokenizer}`.
    pub fn dir_name(&self) -> String {
        format!("v{}-t{}", self.schema, self.tokenizer)
    }

    fn parse(name: &str) -> Option<IndexVersion> {
        let (s, t) = name.strip_prefix('v')?.split_once("-t")?;
        let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
        if !digits(s) || !digits(t) {
            return None;
        }
        Some(IndexVersion {
            schema: s.parse().ok()?,
            tokenizer: t.parse().ok()?,
        })
    }
}

impl Default for IndexVersion {
    fn default() -> Self {
        IndexVersion::CURRENT
    }
}

impl std::fmt::Display for IndexVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.dir_name())
    }
}

/// What an entry in the index root is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    Complete(IndexVersion),
    Building(IndexVersion),
    Trash,
}

fn classify(name: &str) -> Option<Entry> {
    if name.ends_with(TRASH) {
        return Some(Entry::Trash);
    }
    match name.strip_suffix(BUILDING) {
        Some(v) => IndexVersion::parse(v).map(Entry::Building),
        None => IndexVersion::parse(name).map(Entry::Complete),
    }
}

/// The index root's directories, by kind.
fn scan(root: &Path) -> Result<Vec<(PathBuf, Entry)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(root).map_err(Error::Io)? {
        let e = e.map_err(Error::Io)?;
        if !e.file_type().map_err(Error::Io)?.is_dir() {
            continue;
        }
        if let Some(kind) = e.file_name().to_str().and_then(classify) {
            out.push((e.path(), kind));
        }
    }
    Ok(out)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Makes a rename or a new file in `dir` durable. Windows can't open a
/// directory for this; NTFS journals the rename itself.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(f) = std::fs::File::open(dir) {
        let _ = f.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Tries a rename this many times before failing (about 10 s in all).
const RENAME_ATTEMPTS: u32 = 10;

/// Renames a directory, retrying with backoff. Windows refuses to rename
/// a directory while any file in it is open, and an antivirus or search
/// indexer opens freshly written segment files for a moment, so a
/// failure there is usually transient. Retrying keeps such a moment from
/// failing a whole rebuild (§11).
fn rename(from: &Path, to: &Path) -> Result<()> {
    rename_with(from, to, std::thread::sleep)
}

/// [`rename`], waiting between attempts with `sleep`, which tests pass
/// to act between attempts.
fn rename_with(from: &Path, to: &Path, mut sleep: impl FnMut(Duration)) -> Result<()> {
    let mut wait = Duration::from_millis(25);
    let mut attempt = 1;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => break,
            Err(e) if attempt < RENAME_ATTEMPTS && e.kind() != std::io::ErrorKind::NotFound => {
                lodestar_log::log_event!(
                    crate::log_events::RENAME_RETRY,
                    path = lodestar_log::Path::new(from),
                    attempt = lodestar_log::Count(u64::from(attempt)),
                    error = lodestar_log::Error::io(&e)
                );
                sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(4));
                attempt += 1;
            }
            Err(e) => return Err(Error::Io(e)),
        }
    }
    if let Some(parent) = to.parent() {
        sync_dir(parent);
    }
    Ok(())
}

/// Where a rebuild is, for the "Index rebuilding" banner (§10.4) and
/// Insights.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuildProgress {
    pub phase: RebuildPhase,
    /// Torrents in the new index so far (a resumed build starts with what
    /// it had).
    pub done: u64,
    /// Torrents in the store when the build started, raised as it follows
    /// the store past that (X-rebuild-swap-mem). What it doesn't follow,
    /// the swap adds. Torrents only: the `reindex_log` entries it replays
    /// aren't counted, so a long replay can sit at 100 %.
    pub total: u64,
    /// `reindex_log` entries replayed into the new index, apart from
    /// `done`, and torrents a population backfill re-indexed in it
    /// ([`crate::population`]).
    pub replayed: u64,
    /// Failed steps (each is retried), apart from the live indexer's.
    pub errors: u64,
    /// Unix seconds.
    pub started_at: u64,
    /// The index serving meanwhile, and the one being built.
    pub from: IndexVersion,
    pub to: IndexVersion,
    /// Fields of this build the serving index lacks: clauses on them
    /// match nothing until the swap ([`SearchIndex::missing_fields`]).
    pub unavailable: Vec<String>,
    /// Why the rebuild stopped, once [`RebuildPhase::Failed`].
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildPhase {
    /// Following the store into the new directory.
    Building,
    /// Caught up: waiting for merges, marking it complete, renaming it.
    Finishing,
    /// Moving readers and the live indexer to the new index.
    Swapping,
    /// It stopped on an error (logged); the old index keeps serving, and
    /// the next start resumes the build.
    Failed,
}

/// What one [`Rebuild::step`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Step {
    /// Torrents added.
    pub added: usize,
    /// `reindex_log` entries replayed.
    pub replayed: usize,
    /// Torrents a population backfill re-indexed. A build that resumes a
    /// directory written to other generations walks it; the walk isn't
    /// following the store, so [`Step::is_empty`] leaves it out, and what
    /// the swap leaves of it the new live indexer finishes.
    pub backfilled: usize,
    /// Ids passed by without adding a torrent (deleted, not served, or
    /// unreadable): still progress through the store.
    pub passed: usize,
}

impl Step {
    /// Nothing new from the store: caught up with it. A step that only
    /// passed ids by hasn't (a run of unreadable rows, SEARCH-03).
    pub fn is_empty(&self) -> bool {
        self.added == 0 && self.replayed == 0 && self.passed == 0
    }
}

/// A build of one version's index in its `.building` directory. The
/// serving handle drives it; it's public for tools and tests. The caller
/// must hold the root's lock (or know nothing else uses the root).
pub struct Rebuild {
    index: SearchIndex,
    indexer: Indexer,
    dir: PathBuf,
    final_dir: PathBuf,
}

impl std::fmt::Debug for Rebuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rebuild")
            .field("dir", &self.dir)
            .field("indexer", &self.indexer)
            .finish()
    }
}

impl Rebuild {
    /// Opens `version`'s `.building` directory under `root`, creating it
    /// or resuming from its watermarks.
    pub fn open(root: &Path, version: IndexVersion, heap_bytes: usize) -> Result<Rebuild> {
        Rebuild::open_in(root, version, heap_bytes, SearchIndex::open)
    }

    /// [`Rebuild::open`] as `config` sets it up: with its test faults,
    /// built to its generations (`search.trigram`).
    fn open_for(root: &Path, config: &ServingConfig) -> Result<Rebuild> {
        #[cfg(test)]
        if let Some(fault) = &config.build_write_fault {
            return Rebuild::open_in(root, config.version, config.live.heap_bytes, |d| {
                SearchIndex::open_with_write_fault(d, fault.clone())?
                    .with_generations(config.generations())
            });
        }
        Rebuild::open_in(root, config.version, config.live.heap_bytes, |d| {
            SearchIndex::open(d)?.with_generations(config.generations())
        })
    }

    fn open_in(
        root: &Path,
        version: IndexVersion,
        heap_bytes: usize,
        open: impl FnOnce(&Path) -> Result<SearchIndex>,
    ) -> Result<Rebuild> {
        let dir = root.join(format!("{}{BUILDING}", version.dir_name()));
        let index = open(&dir)?;
        let indexer = index.writer_merging(heap_bytes, crate::index::BUILD_MERGE_THREADS)?;
        Ok(Rebuild {
            index,
            indexer,
            dir,
            final_dir: root.join(version.dir_name()),
        })
    }

    /// Adds up to `batch` torrents, then replays up to `batch`
    /// `reindex_log` entries, as the live indexer does.
    pub fn step(&mut self, store: &mut Store, batch: usize) -> Result<Step> {
        let c = self.indexer.catch_up_counted(store, batch)?;
        Ok(Step {
            added: c.added,
            replayed: c.replayed,
            backfilled: c.backfilled,
            passed: c.passed,
        })
    }

    /// Whether it has followed the store up to torrent `id` and
    /// `reindex_log` entry `seq` (a snapshot taken when it started).
    pub fn reached(&self, id: i64, seq: i64) -> bool {
        self.indexer.reached(id, seq)
    }

    /// Torrents added or replaced since the last commit.
    pub fn pending(&self) -> usize {
        self.indexer.pending()
    }

    /// The highest torrent id added (committed or not).
    pub fn last_id(&self) -> i64 {
        self.indexer.last_id()
    }

    /// What's left before it reaches torrent `id` and `reindex_log` entry
    /// `seq`, at most ([`Indexer::behind`]).
    pub fn behind(&self, id: i64, seq: i64) -> u64 {
        self.indexer.behind(id, seq)
    }

    /// Commits with the watermarks: work up to here survives a crash.
    pub fn commit(&mut self) -> Result<()> {
        self.indexer.commit()
    }

    /// Documents committed.
    pub fn indexed(&self) -> u64 {
        self.index.num_docs()
    }

    /// Commits, waits for merges, writes the marker and renames the
    /// directory to its complete name, which it returns.
    pub fn finish(mut self) -> Result<PathBuf> {
        self.indexer.commit()?;
        let Rebuild {
            index,
            indexer,
            dir,
            final_dir,
        } = self;
        indexer.finish()?;
        // Every handle on the directory is closed before the rename,
        // which Windows requires.
        drop(index);
        mark_complete(&dir)?;
        rename(&dir, &final_dir)?;
        Ok(final_dir)
    }
}

impl Rebuild {
    /// Closes the build without committing and returns its folder. Its
    /// merges are waited for first (their errors don't matter: on a full
    /// disk they fail fast), so no file in the folder is still open or
    /// mapped, as Windows needs before the folder is removed or the build
    /// reopened.
    fn abandon(self) -> PathBuf {
        let Rebuild {
            index,
            indexer,
            dir,
            ..
        } = self;
        let _ = indexer.finish();
        drop(index);
        dir
    }
}

fn mark_complete(dir: &Path) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(dir.join(MARKER)).map_err(Error::Io)?;
    writeln!(f, "complete at {}", unix_now()).map_err(Error::Io)?;
    f.sync_all().map_err(Error::Io)?;
    sync_dir(dir);
    Ok(())
}

/// The highest torrent id in the store (0 when empty), found with a few
/// primary-key lookups: `ids_after(x, 1)` is empty exactly when `x` is at
/// least the highest id.
fn max_id(store: &Store) -> Result<i64> {
    let above = |x: i64| -> Result<bool> { Ok(!store.ids_after(x, 1)?.is_empty()) };
    if !above(0)? {
        return Ok(0);
    }
    // `lo` has an id above it, `hi` doesn't.
    let (mut lo, mut hi) = (0i64, 1i64);
    while above(hi)? {
        lo = hi;
        hi = hi.saturating_mul(2);
        if hi == i64::MAX {
            break;
        }
    }
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if above(mid)? {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Ok(hi)
}

/// The build's first record, which must be written before the live
/// indexer starts or the build reads anything (runner, X-reindex-log-prune):
/// waiting for the store's writer for up to [`FIRST_RECORD_WAIT`].
fn note_first(store_path: &Path, builder: &Rebuild) -> Result<()> {
    let r = ReindexReaders::open(store_path)?;
    r.set_waiting(
        reindex_prune::REBUILD,
        builder.indexer.reindex_seq(),
        FIRST_RECORD_WAIT,
    )?;
    Ok(())
}

/// How long a build's first record waits for the store's writer.
const FIRST_RECORD_WAIT: Duration = Duration::from_secs(10);

/// Records `builder`'s committed watermark as the build's reader
/// (X-reindex-log-prune). Called only straight after a commit, or before
/// the first step (a resumed build's committed one; 0 for a new build).
/// A failed write only leaves an older, lower record behind.
fn note_build(readers: Option<&ReindexReaders>, builder: &Rebuild) {
    if let Some(r) = readers {
        let _ = r.set(reindex_prune::REBUILD, builder.indexer.reindex_seq());
    }
}

/// What every served index ranks and filters with beyond its own fields
/// (§7, §8): the hot columns, the priors' weights and the penalty hook.
#[derive(Clone, Default)]
pub struct Ranking {
    pub hot: Option<Arc<lodestar_store::HotColumns>>,
    pub weights: crate::RankWeights,
    pub penalty: Option<crate::Penalty>,
}

impl std::fmt::Debug for Ranking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ranking")
            .field("hot", &self.hot.is_some())
            .field("weights", &self.weights)
            .field("penalty", &self.penalty.is_some())
            .finish()
    }
}

impl Ranking {
    /// `index` with these attached.
    pub fn apply(&self, index: SearchIndex) -> SearchIndex {
        let mut index = index.with_weights(self.weights);
        if let Some(hot) = &self.hot {
            index = index.with_hot(hot.clone());
        }
        if let Some(p) = &self.penalty {
            index = index.with_penalty(p.clone());
        }
        index
    }
}

/// Settings for [`Serving::open_or_rebuild`].
#[derive(Debug, Clone)]
pub struct ServingConfig {
    /// The live indexer's. A rebuild reads `batch` torrents per step and
    /// uses a writer of `heap_bytes` of its own, beside the live one.
    pub live: LiveConfig,
    /// For the indexers' read-only store connections.
    pub store: StoreConfig,
    /// A rebuild commits every this many torrents: fewer, larger commits
    /// than live indexing, since nobody waits to search them.
    pub rebuild_commit_docs: usize,
    /// The longest each rebuild step waits for searches to finish, so the
    /// rebuild leaves the cores to them (X-rebuild-scale-cpu):
    /// [`crate::searching::YIELD_AT_MOST`]. Zero never waits.
    pub rebuild_yield: Duration,
    /// The searches it yields to: [`crate::searching::SEARCHES`], the
    /// process's. Tests give their own.
    pub searches: &'static crate::searching::Gauge,
    /// The version to serve: [`IndexVersion::CURRENT`]. Only tests set
    /// another, to rebuild without bumping the real constants.
    pub version: IndexVersion,
    /// The searcher leases cursors read through ([`Serving::leases`]).
    pub leases: LeaseConfig,
    /// Applied to every index served, the one a rebuild swaps in too.
    pub ranking: Ranking,
    /// `search.trigram`: whether the indexes served and built write the
    /// trigram field `/…/` searches prefilter on. Off builds every
    /// document without it and refuses regex searches
    /// ([`crate::Error::RegexOff`]); see `doc::trigram_generations` for
    /// what a flip does to an existing index (X-trigram-switch).
    pub trigram: bool,
    /// The result cache's bounds ([`Serving::cache`]).
    pub cache: CacheConfig,
    /// Free space on the index's volume, checked before and during a
    /// rebuild (SEARCH-07): the volume's own figure. Only tests set
    /// another.
    #[doc(hidden)]
    pub free_space: FreeSpace,
    /// Tests only: while set, a rebuild that has caught up waits before
    /// finishing, so a test can act at that point.
    #[doc(hidden)]
    pub hold_before_finish: Option<Arc<AtomicBool>>,
    /// Tests only: while set, a rebuild waits before its first step, so
    /// a test can read the progress it resumed from.
    #[doc(hidden)]
    pub hold_before_start: Option<Arc<AtomicBool>>,
    /// Tests only: the new index's live indexer fails to start at the
    /// swap.
    #[cfg(test)]
    pub(crate) fail_live_at_swap: bool,
    /// Tests only: each new file in the build's folder that this returns
    /// true for fails as on a full disk.
    #[cfg(test)]
    pub(crate) build_write_fault: Option<crate::retry_dir::PathFault>,
    /// Tests only: this many rebuild steps fail after their writes.
    #[cfg(test)]
    pub(crate) fail_steps: Option<Arc<std::sync::atomic::AtomicUsize>>,
    /// Tests only: after a failed step, sets the first flag and waits
    /// while the second is set, before the back-off.
    #[cfg(test)]
    pub(crate) hold_in_backoff: Option<(Arc<AtomicBool>, Arc<AtomicBool>)>,
    /// Tests only: at the swap, once the old live indexer has stopped,
    /// sets the first flag and waits while the second is set, so torrents
    /// stored then reach readers only through the swap's own report.
    #[cfg(test)]
    pub(crate) hold_at_swap: Option<(Arc<AtomicBool>, Arc<AtomicBool>)>,
    /// Tests only: what the build left the swap to catch up (ids plus
    /// `reindex_log` entries, at most), and the most torrents the swap's
    /// catch-up held uncommitted at once.
    #[cfg(test)]
    pub(crate) swap_seen: Option<SwapSeen>,
    /// Tests only: called before each read of the store's head while the
    /// build follows it, so a test can grow the log between rounds.
    #[cfg(test)]
    pub(crate) follow_hook: Option<FollowHook>,
    /// Tests only: called once the swap has taken its snapshot of the
    /// store's head, before its catch-up (X-rebuild-scale).
    #[cfg(test)]
    pub(crate) after_snapshot: Option<FollowHook>,
    /// Tests only: set once the build waits at `hold_before_finish`.
    #[cfg(test)]
    pub(crate) finish_reached: Option<Arc<AtomicBool>>,
    /// Tests only: the start-up check can't remove a build folder the
    /// log was pruned past (X-index-watermark-guard).
    #[cfg(test)]
    pub(crate) keep_behind_build: bool,
}

/// Tests only: [`ServingConfig::swap_seen`]'s slot.
#[cfg(test)]
pub(crate) type SwapSeen = Arc<Mutex<Option<(u64, usize)>>>;

/// Tests only: [`ServingConfig::follow_hook`].
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct FollowHook(pub(crate) Arc<dyn Fn() + Send + Sync>);

#[cfg(test)]
impl std::fmt::Debug for FollowHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FollowHook")
    }
}

impl ServingConfig {
    /// The generations every index served or built here is built to.
    fn generations(&self) -> crate::Generations {
        crate::doc::trigram_generations(self.trigram)
    }
}

impl Default for ServingConfig {
    fn default() -> Self {
        ServingConfig {
            live: LiveConfig::default(),
            store: StoreConfig::default(),
            rebuild_commit_docs: 50_000,
            rebuild_yield: crate::searching::YIELD_AT_MOST,
            searches: &crate::searching::SEARCHES,
            version: IndexVersion::CURRENT,
            leases: LeaseConfig::default(),
            ranking: Ranking::default(),
            trigram: true,
            cache: CacheConfig::default(),
            free_space: FreeSpace::default(),
            hold_before_finish: None,
            hold_before_start: None,
            #[cfg(test)]
            fail_live_at_swap: false,
            #[cfg(test)]
            build_write_fault: None,
            #[cfg(test)]
            fail_steps: None,
            #[cfg(test)]
            hold_in_backoff: None,
            #[cfg(test)]
            hold_at_swap: None,
            #[cfg(test)]
            swap_seen: None,
            #[cfg(test)]
            follow_hook: None,
            #[cfg(test)]
            after_snapshot: None,
            #[cfg(test)]
            finish_reached: None,
            #[cfg(test)]
            keep_behind_build: false,
        }
    }
}

/// State shared with the background thread.
struct Shared {
    /// The serving index. A mutex held only to clone or replace the
    /// `Arc`, so a swap waits behind at most one clone: no stream of
    /// readers can hold it off, whatever the platform's lock policy.
    current: Mutex<Arc<SearchIndex>>,
    progress: Mutex<Option<RebuildProgress>>,
    live: Mutex<Option<LiveIndexer>>,
    stats: Arc<IndexStats>,
    /// Every live indexer reports its commits here, across swaps (B4).
    hook: Arc<CommitHook>,
    leases: Arc<Leases>,
    cache: Arc<ResultCache>,
    stop: AtomicBool,
    /// The most bytes the index root held when a rebuild measured it.
    disk_high_water: AtomicU64,
    /// What the start's warm-up read, once it has ended
    /// (X-cold-search-503).
    warmed: Mutex<Option<Warmed>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn update(&self, f: impl FnOnce(&mut RebuildProgress)) {
        if let Some(p) = lock(&self.progress).as_mut() {
            f(p);
        }
    }

    fn set_phase(&self, phase: RebuildPhase) {
        self.update(|p| p.phase = phase);
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Measures the index root (the serving index, the build and any
    /// leftovers) into the high-water mark. A file that vanishes during
    /// the walk (a merge) only lowers this one reading.
    fn note_disk(&self, root: &Path) {
        self.disk_high_water
            .fetch_max(dir_bytes(root), Ordering::Relaxed);
    }

    /// Sleeps up to `d`, waking early when stopping. Returns whether to
    /// go on.
    fn pause(&self, d: Duration) -> bool {
        let step = Duration::from_millis(20);
        let mut left = d;
        while !left.is_zero() && !self.stopping() {
            let s = left.min(step);
            std::thread::sleep(s);
            left -= s;
        }
        !self.stopping()
    }
}

/// The index that serves searches, with the live indexer that follows
/// the store into it, and the background rebuild when this build's index
/// doesn't exist yet. Readers take [`Serving::index`] once per query, so
/// they move to the new index between queries; a searcher lease keeps
/// the index it was taken from, whose directory is deleted only once the
/// last lease on it is gone.
pub struct Serving {
    shared: Arc<Shared>,
    background: Mutex<Option<JoinHandle<()>>>,
    sweeper: Mutex<Option<JoinHandle<()>>>,
    /// The start's warm-up ([`spawn_warmer`]), if its thread started.
    warmer: Mutex<Option<JoinHandle<()>>>,
    root: PathBuf,
    /// Released last, after the threads have stopped.
    _lock: DirectoryLock,
}

impl std::fmt::Debug for Serving {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Serving")
            .field("root", &self.root)
            .field("progress", &self.progress())
            .finish_non_exhaustive()
    }
}

/// How long a busy index lock is tried again on Windows (X-win-restart-
/// followups). Windows releases a lock left on a closed file, or held by a
/// process that ended, "depending upon available system resources"
/// (`LockFileEx`), and tantivy releases its lock only by closing the file.
/// So a quick restart (the portable relaunch, a service restart) can find
/// the previous run's lock still held for a moment. On Unix a closed file's
/// lock is gone at once, so a busy lock there is another running instance,
/// refused at once.
#[cfg(windows)]
const LOCK_WAIT: Duration = Duration::from_secs(10);
#[cfg(not(windows))]
const LOCK_WAIT: Duration = Duration::ZERO;
/// How often it's tried meanwhile.
const LOCK_POLL: Duration = Duration::from_millis(100);

/// Takes the exclusive lock on the index root. On Windows a busy lock is
/// tried again for up to [`LOCK_WAIT`] ([`retry_busy`]); after that, and at
/// once elsewhere, it's [`Error::Locked`]. Only opening the lock file can
/// fail with an I/O error, which is never retried: tantivy 0.27 reports
/// every failed try-lock as busy, so a filesystem that refuses locks is
/// tried for the whole wait on Windows, then reported as in use.
fn lock_root(root: &Path) -> Result<DirectoryLock> {
    let dir = MmapDirectory::open(root)?;
    let lock = Lock {
        filepath: PathBuf::from(LOCK_FILE),
        is_blocking: false,
    };
    retry_busy(
        || dir.acquire_lock(&lock),
        LOCK_WAIT,
        LOCK_POLL,
        Instant::now,
        std::thread::sleep,
    )
    .map_err(|e| {
        use tantivy::directory::error::LockError;
        match e {
            LockError::LockBusy => Error::Locked(root.to_path_buf()),
            LockError::IoError(io) => Error::LockFailed {
                root: root.to_path_buf(),
                error: std::io::Error::new(io.kind(), io.to_string()),
            },
        }
    })
}

/// Calls `attempt` until it gives anything but a busy lock, or `wait` has
/// passed since the first call, sleeping `poll` between calls. The clock
/// and the sleep are passed in, so the loop is tested on every platform
/// without waiting. A `wait` of zero is one attempt.
fn retry_busy<T>(
    mut attempt: impl FnMut() -> std::result::Result<T, tantivy::directory::error::LockError>,
    wait: Duration,
    poll: Duration,
    now: impl Fn() -> Instant,
    mut sleep: impl FnMut(Duration),
) -> std::result::Result<T, tantivy::directory::error::LockError> {
    use tantivy::directory::error::LockError;
    let start = now();
    loop {
        match attempt() {
            Err(LockError::LockBusy) if now().saturating_duration_since(start) < wait => {
                sleep(poll);
            }
            other => return other,
        }
    }
}

impl Serving {
    /// Opens the index under `root` (e.g. `data/index`) and starts the
    /// live indexer, reading the store at `store_path`.
    ///
    /// When `config.version`'s index isn't complete, the newest complete
    /// older index serves while it's built in the background, and the
    /// handle swaps to it once it has caught up with the store. With
    /// nothing older to serve (a new install, or only indexes too
    /// different to query), this version's index is opened directly and
    /// fills as the live indexer catches up, as it always did.
    ///
    /// Fails with [`Error::Locked`] while another handle serves `root`,
    /// and with the error itself when an older index can't be opened
    /// (rather than discarding it).
    pub fn open_or_rebuild(
        root: &Path,
        store_path: &Path,
        config: ServingConfig,
    ) -> Result<Serving> {
        std::fs::create_dir_all(root).map_err(Error::Io)?;
        let dir_lock = lock_root(root)?;
        let want = config.version;
        let final_dir = root.join(want.dir_name());
        let building = root.join(format!("{}{BUILDING}", want.dir_name()));
        // A crash between the marker and the rename: only the rename is
        // left to do.
        if !final_dir.exists() && building.join(MARKER).exists() {
            rename(&building, &final_dir)?;
        }
        let open_reader = || Store::open_reader(store_path, config.store.clone());
        // The folders a rollback moved the index aside to go first, on a
        // thread of their own: whatever this start opens or builds, and
        // without holding it up.
        let aside = root.to_path_buf();
        if std::thread::Builder::new()
            .name("index-aside".into())
            .spawn(move || purge_moved_aside(&aside))
            .is_err()
        {
            purge_moved_aside(root);
        }

        let mut from = None;
        let (serving, writable) = if final_dir.exists() {
            (SearchIndex::open(&final_dir)?, true)
        } else if let Some((v, index, compat)) = newest_servable(root, want, false)? {
            from = Some(v);
            (index, compat == Compat::Exact)
        } else {
            // Nothing older to serve, so a partial build is the best
            // index there is: it becomes this version's and fills live.
            if building.exists() {
                rename(&building, &final_dir)?;
            }
            (SearchIndex::open(&final_dir)?, true)
        };
        let serving = config
            .ranking
            .apply(serving)
            .with_generations(config.generations())?
            .with_hash_ids(Arc::new(StoreHashes::open(
                store_path,
                config.store.clone(),
            )?));
        // STORE-03: before the live indexer or a build takes another id.
        // A build in progress is checked too, when this start resumes it.
        let resumed = (from.is_some() && building.exists())
            .then(|| SearchIndex::open(&building))
            .transpose()?;
        let mut checked = vec![(&serving, writable)];
        checked.extend(resumed.as_ref().map(|b| (b, true)));
        repair_store_behind(store_path, &config, &checked)?;
        drop(checked);
        // A build folder the log was pruned past that couldn't be removed:
        // no build this start, rather than resume it and lose entries.
        let build_ok = guard_pruned(
            store_path,
            &config,
            (&serving, writable),
            resumed,
            &building,
        )?;

        // Opened before any thread starts, so a broken store or directory
        // fails the start cleanly.
        // A build refused for want of space: its progress, `Failed`.
        let mut refused = None;
        let build = match from {
            Some(from) => {
                let store = open_reader()?;
                let progress = |done, error: Option<String>| -> Result<RebuildProgress> {
                    Ok(RebuildProgress {
                        phase: if error.is_some() {
                            RebuildPhase::Failed
                        } else {
                            RebuildPhase::Building
                        },
                        done,
                        total: store.count()?,
                        replayed: 0,
                        errors: 0,
                        started_at: unix_now(),
                        from,
                        to: want,
                        unavailable: serving.missing_fields().to_vec(),
                        error,
                    })
                };
                // SEARCH-07: room for the new index beside the serving one,
                // checked before anything is written. Short of it, nothing
                // is built and a build left from before goes; the serving
                // index carries on, and the next start checks again.
                // A build that stopped for space before needs more than it
                // had then (`SPACE_NEEDED`), so it isn't started again only
                // to stop at the same place.
                let serving_bytes = dir_bytes(&root.join(from.dir_name()));
                let held = dir_bytes(&building);
                let need = space::needed(serving_bytes, held)
                    .max(recorded_need(root, want).saturating_sub(held));
                match config.free_space.of(root).filter(|&free| free < need) {
                    _ if !build_ok => {
                        refused = Some(progress(
                            0,
                            Some(
                                "a build the reindex log was pruned past couldn't be removed"
                                    .to_owned(),
                            ),
                        )?);
                        None
                    }
                    Some(_) => {
                        let e = out_of_space(
                            Short::AtStart,
                            root,
                            want,
                            building.clone(),
                            None,
                            serving_bytes,
                            &config.free_space,
                        );
                        refused = Some(progress(0, Some(e.to_string()))?);
                        None
                    }
                    None => {
                        let builder = Rebuild::open_for(root, &config)?;
                        // X-reindex-log-prune: the build's record before the
                        // live indexer starts, which could prune what a
                        // resumed build still needs. Without it the build
                        // doesn't start (runner).
                        match note_first(store_path, &builder) {
                            Ok(()) => {
                                // What the build covers at least; it follows
                                // the store on from there while that pays,
                                // and the swap adds the rest
                                // (`rebuild_and_swap`).
                                let snapshot = (max_id(&store)?, store.reindex_head()?);
                                let progress = progress(builder.indexed(), None)?;
                                Some((store, builder, snapshot, progress))
                            }
                            Err(e) => {
                                // Its folder goes, as one refused for space
                                // does: kept with no record, the live
                                // indexer would prune entries it still has
                                // to replay, and a later start would resume
                                // from it and lose them.
                                if let Err(io) = discard(&builder.abandon()) {
                                    lodestar_log::log_event!(
                                        crate::log_events::STOP_FAILED,
                                        what = "remove_building",
                                        error = lodestar_log::Error::io(&io)
                                    );
                                }
                                refused = Some(progress(0, Some(e.to_string()))?);
                                None
                            }
                        }
                    }
                }
            }
            None => None,
        };
        let stats = Arc::new(IndexStats::default());
        let hook = Arc::new(CommitHook::default());
        let live = if writable {
            Some(LiveIndexer::spawn_with_stats(
                serving.clone(),
                open_reader()?,
                config.live.clone(),
                stats.clone(),
                hook.clone(),
            )?)
        } else {
            None
        };
        let shared = Arc::new(Shared {
            current: Mutex::new(Arc::new(serving)),
            progress: Mutex::new(None),
            live: Mutex::new(live),
            stats,
            hook,
            leases: Arc::new(Leases::new(config.leases.clone())),
            cache: Arc::new(ResultCache::new(config.cache.clone())),
            stop: AtomicBool::new(false),
            disk_high_water: AtomicU64::new(0),
            warmed: Mutex::new(None),
        });
        if let Some(p) = refused {
            *lock(&shared.progress) = Some(p);
        }

        let every = sweep_every(&config.leases);
        let thread = std::thread::Builder::new().name("index-rebuild".into());
        let (sh, root_buf) = (shared.clone(), root.to_path_buf());
        let store_path = store_path.to_path_buf();
        let background = match build {
            Some((store, builder, snapshot, progress)) => {
                lodestar_log::log_event!(
                    crate::log_events::REBUILD_STARTED,
                    schema = lodestar_log::Count(u64::from(want.schema)),
                    tokenizer = lodestar_log::Count(u64::from(want.tokenizer)),
                    serving_schema = lodestar_log::Count(u64::from(progress.from.schema)),
                    serving_tokenizer = lodestar_log::Count(u64::from(progress.from.tokenizer))
                );
                *lock(&shared.progress) = Some(progress);
                thread.spawn(move || {
                    let done =
                        rebuild_and_swap(&sh, builder, store, snapshot, &store_path, &config);
                    match done {
                        Ok(Some(retired)) => {
                            if wait_released(&sh, &retired) {
                                clean(&sh, &root_buf, want);
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            // A stop for space logged its own line.
                            if !matches!(e, Error::NoSpace { .. }) {
                                lodestar_log::log_event!(
                                    crate::log_events::REBUILD_FAILED,
                                    schema = lodestar_log::Count(u64::from(want.schema)),
                                    tokenizer = lodestar_log::Count(u64::from(want.tokenizer)),
                                    error = crate::log_events::error(&e)
                                );
                            }
                            sh.update(|p| {
                                p.phase = RebuildPhase::Failed;
                                p.error = Some(e.to_string());
                            });
                        }
                    }
                })
            }
            None => {
                // No build runs: a record a build left (stopped for space,
                // or given up) no longer holds back the prune. Kept while
                // its folder is (one that couldn't be removed): the next
                // start resumes from it.
                if !building.exists()
                    && let Ok(r) = ReindexReaders::open(&store_path)
                {
                    let _ = r.clear(reindex_prune::REBUILD);
                }
                thread.spawn(move || clean(&sh, &root_buf, want))
            }
        }
        .map_err(Error::Io)?;
        let sweeper = match spawn_sweeper(&shared, every) {
            Ok(t) => t,
            Err(e) => {
                // No `Serving` to stop the rebuild thread: it stops
                // itself, and is joined before the error returns, so it
                // never outlives the start that failed.
                shared.stop.store(true, Ordering::Relaxed);
                let _ = background.join();
                return Err(e);
            }
        };
        // Only a head start for the first searches: a start goes on
        // without it.
        let warmer = match spawn_warmer(&shared) {
            Ok(t) => Some(t),
            Err(e) => {
                crate::warm::failed("start", "none", lodestar_log::Error::io(&e));
                None
            }
        };
        Ok(Serving {
            shared,
            background: Mutex::new(Some(background)),
            sweeper: Mutex::new(Some(sweeper)),
            warmer: Mutex::new(warmer),
            root: root.to_path_buf(),
            _lock: dir_lock,
        })
    }

    /// The index to run the next query on.
    pub fn index(&self) -> Arc<SearchIndex> {
        lock(&self.shared.current).clone()
    }

    /// The rebuild under way, or `None` when this build's index serves.
    pub fn progress(&self) -> Option<RebuildProgress> {
        lock(&self.shared.progress).clone()
    }

    /// The disk high-water mark of the rebuild this handle ran: the most
    /// bytes the index root held at its commits, at its finish and right
    /// after its swap, while the old index still existed (G-rebuild-10M
    /// reports it). 0 when no rebuild ran; kept after the swap.
    pub fn disk_high_water(&self) -> u64 {
        self.shared.disk_high_water.load(Ordering::Relaxed)
    }

    /// What the start's warm-up of the serving index read, once it has
    /// ended; `None` while it runs (or if its thread couldn't start).
    pub fn warmed(&self) -> Option<Warmed> {
        *lock(&self.shared.warmed)
    }

    /// Whether an older index is serving while the new one is built.
    pub fn rebuilding(&self) -> bool {
        self.progress().is_some()
    }

    /// The live indexer's counters, kept across the swap.
    pub fn stats(&self) -> Arc<IndexStats> {
        self.shared.stats.clone()
    }

    /// Where the live indexer reports its commits; it keeps reporting
    /// there after a swap. Set its sink once the listener exists: commits
    /// before that report nothing.
    pub fn commit_hook(&self) -> &Arc<CommitHook> {
        &self.shared.hook
    }

    /// The searcher leases taken on the indexes this handle serves.
    pub fn leases(&self) -> &Arc<Leases> {
        &self.shared.leases
    }

    /// The result cache over the indexes this handle serves.
    pub fn cache(&self) -> &Arc<ResultCache> {
        &self.shared.cache
    }

    /// Stops the rebuild (which commits what it has, to resume next
    /// time) and the live indexer (which commits what's pending).
    pub fn shutdown(self) -> Result<()> {
        self.halt(false)
    }

    /// [`Serving::shutdown`], then waits for the live indexer's merges
    /// and, up to `timeout`, for a title build under way, so nothing
    /// writes in the index's folder after it returns `true`: for a tool
    /// about to remove the folder (X-bench-scratch-race). `false` when the
    /// title build is still going. Only the last writer's merges are waited
    /// for: not those left by an earlier [`Serving::stop`], by a rebuild
    /// that was stopped or swapped in, or by a writer reopened after an
    /// error. The server doesn't call this.
    pub fn shutdown_and_finish(self, timeout: Duration) -> Result<bool> {
        self.halt(true)?;
        Ok(self.index().titles().close(timeout))
    }

    /// [`Serving::shutdown`] through a shared handle; later calls do
    /// nothing.
    pub fn stop(&self) -> Result<()> {
        self.halt(false)
    }

    /// `finish`: waits for the live indexer's merges too.
    fn halt(&self, finish: bool) -> Result<()> {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = lock(&self.sweeper).take() {
            t.thread().unpark();
            let _ = t.join();
        }
        // It sees the stop before its next chunk.
        if let Some(t) = lock(&self.warmer).take() {
            let _ = t.join();
        }
        if let Some(t) = lock(&self.background).take() {
            // The thread logs its own errors.
            let _ = t.join();
        }
        match lock(&self.shared.live).take() {
            Some(live) if finish => live.stop_and_finish(),
            Some(live) => live.stop(),
            None => Ok(()),
        }
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        if let Err(e) = self.halt(false) {
            lodestar_log::log_event!(
                crate::log_events::STOP_FAILED,
                what = "index",
                error = crate::log_events::error(&e)
            );
        }
    }
}

/// Expired leases are dropped at least this often, so they don't pin
/// their searchers and merged-away segment files until the next lease
/// is taken.
const SWEEP_AT_MOST_EVERY: Duration = Duration::from_secs(30);

/// How often the sweeper runs: a quarter of the lease ttl, at most
/// [`SWEEP_AT_MOST_EVERY`], so an idle lease goes within 1.25 ttl.
fn sweep_every(config: &LeaseConfig) -> Duration {
    (config.ttl / 4).clamp(Duration::from_millis(1), SWEEP_AT_MOST_EVERY)
}

/// Sweeps the leases every `every` until stopping. It parks between
/// sweeps; [`Serving::stop`] unparks it.
fn spawn_sweeper(shared: &Arc<Shared>, every: Duration) -> Result<JoinHandle<()>> {
    let sh = shared.clone();
    std::thread::Builder::new()
        .name("lease-sweep".into())
        .spawn(move || {
            while !sh.stopping() {
                std::thread::park_timeout(every);
                if !sh.stopping() {
                    sh.leases.sweep();
                    let serving = lock(&sh.current).clone();
                    sh.cache.sweep(&serving);
                }
            }
        })
        .map_err(Error::Io)
}

/// Reads the serving index's [`crate::warm::WARM`] columns into the page
/// cache once, on a thread of its own, so the first searches after a
/// start don't fault them in at random (X-cold-search-503). It ends at
/// [`WARM_AT_MOST`], when the handle stops, or when a swap retires the
/// index it's warming (the new one was just written). What it read is
/// [`Serving::warmed`], logged as `search.index_warmed`.
fn spawn_warmer(shared: &Arc<Shared>) -> std::io::Result<JoinHandle<()>> {
    let sh = shared.clone();
    std::thread::Builder::new()
        .name("index-warm".into())
        .spawn(move || {
            let started = Instant::now();
            let index = lock(&sh.current).clone();
            let warmed = index.warm(WARM_AT_MOST, &|| warm_should_stop(&sh, &index));
            crate::warm::ended(&warmed, started.elapsed());
            *lock(&sh.warmed) = Some(warmed);
        })
}

/// Whether the start's warm-up of `index` should end before its next
/// chunk: the handle is stopping, or a swap retired `index` (the one
/// swapped in was just written). Takes `current`'s mutex only to compare.
fn warm_should_stop(shared: &Shared, index: &Arc<SearchIndex>) -> bool {
    shared.stopping() || !Arc::ptr_eq(&lock(&shared.current), index)
}

/// Tries to open an older index this many times before failing the
/// start: an antivirus scan or a share hiccup is no reason to discard it.
const OPEN_ATTEMPTS: u32 = 5;

/// The newest complete index older than `want` that can serve this
/// build's queries. One without the fields every search needs is a
/// schema mismatch and is passed over; one that won't open is retried,
/// then fails the start, so a healthy index is never discarded over a
/// transient error.
/// `quiet` leaves the skips and retries unlogged: STORE-03's check runs
/// it once before `open_or_rebuild` does, which logs them.
fn newest_servable(
    root: &Path,
    want: IndexVersion,
    quiet: bool,
) -> Result<Option<(IndexVersion, SearchIndex, Compat)>> {
    let mut older: Vec<(IndexVersion, PathBuf)> = scan(root)?
        .into_iter()
        .filter_map(|(path, e)| match e {
            Entry::Complete(v) if v < want => Some((v, path)),
            _ => None,
        })
        .collect();
    older.sort_by_key(|o| std::cmp::Reverse(o.0));
    for (v, path) in older {
        // No index there at all (a crash while creating it): nothing to
        // keep.
        if !path.join("meta.json").exists() || !path.join("files").join("meta.json").exists() {
            if !quiet {
                lodestar_log::log_event!(
                    crate::log_events::VERSION_SKIPPED,
                    schema = lodestar_log::Count(u64::from(v.schema)),
                    tokenizer = lodestar_log::Count(u64::from(v.tokenizer)),
                    reason = "empty"
                );
            }
            continue;
        }
        let mut wait = Duration::from_millis(100);
        let mut attempt = 1;
        let opened = loop {
            match SearchIndex::open_existing(&path) {
                Err(e) if attempt < OPEN_ATTEMPTS => {
                    if !quiet {
                        lodestar_log::log_event!(
                            crate::log_events::OPEN_RETRY,
                            schema = lodestar_log::Count(u64::from(v.schema)),
                            tokenizer = lodestar_log::Count(u64::from(v.tokenizer)),
                            attempt = lodestar_log::Count(u64::from(attempt)),
                            error = crate::log_events::error(&e)
                        );
                    }
                    std::thread::sleep(wait);
                    wait *= 2;
                    attempt += 1;
                }
                other => break other?,
            }
        };
        match opened {
            Some((index, compat)) => return Ok(Some((v, index, compat))),
            None if quiet => {}
            None => lodestar_log::log_event!(
                crate::log_events::VERSION_SKIPPED,
                schema = lodestar_log::Count(u64::from(v.schema)),
                tokenizer = lodestar_log::Count(u64::from(v.tokenizer)),
                reason = "incompatible"
            ),
        }
    }
    Ok(None)
}

/// Builds to the snapshot and on to the store's head while that pays
/// (X-rebuild-swap-mem), finishes, and swaps the new index in. On a
/// swap, it returns the retired index's [`SearchIndex::holders`]; `None`
/// when stopped first, and what's committed is resumed next time.
fn rebuild_and_swap(
    shared: &Shared,
    mut builder: Rebuild,
    mut store: Store,
    snapshot: (i64, i64),
    store_path: &Path,
    config: &ServingConfig,
) -> Result<Option<Weak<()>>> {
    if let Some(hold) = &config.hold_before_start {
        while hold.load(Ordering::Relaxed) && shared.pause(Duration::from_millis(5)) {}
    }
    let root = builder
        .dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    shared.note_disk(&root);
    // SEARCH-07: the start checked there was room for the build
    // (`open_or_rebuild`). Below the floor while it runs, or on a write the
    // full disk refuses, it stops, and its folder goes, so the space it
    // took comes back to the serving index and the store.
    let from = lock(&shared.progress).as_ref().map(|p| p.from);
    let serving_bytes = from.map_or(0, |v| dir_bytes(&root.join(v.dir_name())));
    let floor = space::floor(serving_bytes);
    // A write the full disk refused, or any failure once the volume is
    // below the floor (a full disk can also surface as tantivy's writer
    // dying): retrying would only wait for space.
    let full = |e: Option<&Error>| {
        e.is_some_and(space::is_disk_full) || config.free_space.of(&root).is_some_and(|f| f < floor)
    };
    let stop_for_space = |dir: PathBuf, builder: Option<Rebuild>| {
        let path = dir.clone();
        let e = out_of_space(
            Short::WhileBuilding { floor },
            &root,
            config.version,
            dir,
            builder,
            serving_bytes,
            &config.free_space,
        );
        // Its folder is gone, so the next build starts afresh and needs
        // no entry: its record no longer holds the prune back. Kept while
        // the folder is (one that couldn't be removed).
        if !path.exists()
            && let Ok(r) = ReindexReaders::open(store_path)
        {
            let _ = r.clear(reindex_prune::REBUILD);
        }
        e
    };
    // X-reindex-log-prune: the build's committed `reindex_log` watermark
    // holds the prune's floor while it runs (0 for a new build until its
    // first commit), so no entry it still has to replay goes. Its first
    // record was written before the live indexer started
    // (`note_first`); later ones are best effort: a failed one leaves an
    // older, lower value, which only holds the floor lower.
    let readers = ReindexReaders::open(store_path).ok();
    let mut wait = config.live.poll;
    // X-rebuild-swap-mem: what the store takes while the build runs (new
    // torrents, and `reindex_log` entries such as an enrichment pass's,
    // one a torrent) is the swap's to catch up, with the live indexer
    // paused. So the build follows the store past the snapshot it started
    // from, to its current head, for as long as what's left is more than
    // one commit's worth and still reaching new lows: a log growing faster
    // than the build replays it is left to the swap, whose catch-up
    // commits as it goes ([`swap_catch_up`]).
    let (mut upto_id, mut upto_seq) = snapshot;
    let mut left_min = u64::MAX;
    let mut stalled = 0;
    loop {
        while !builder.reached(upto_id, upto_seq) {
            if shared.stopping() {
                builder.commit()?;
                return Ok(None);
            }
            // Searches first: each step waits, up to `rebuild_yield`, while
            // one runs (X-rebuild-scale-cpu).
            if !config.rebuild_yield.is_zero() {
                config.searches.yield_to_searches(config.rebuild_yield);
            }
            let stepped = builder
                .step(&mut store, config.live.batch)
                .and_then(|step| {
                    if !step.is_empty() && builder.pending() >= config.rebuild_commit_docs {
                        builder.commit()?;
                        note_build(readers.as_ref(), &builder);
                        shared.note_disk(&root);
                    }
                    Ok(step)
                });
            // Tests: the step fails after its writes, as a writer error can.
            #[cfg(test)]
            let stepped = stepped.and_then(|step| {
                let failing = config.fail_steps.as_ref().is_some_and(|n| {
                    n.load(Ordering::SeqCst) > 0 && n.fetch_sub(1, Ordering::SeqCst) > 0
                });
                if failing {
                    return Err(Error::Corrupt("test: the step failed after its writes"));
                }
                Ok(step)
            });
            match stepped {
                // Caught up: torrents at the end deleted since the snapshot.
                Ok(step) if step.is_empty() => break,
                Ok(step) => {
                    wait = config.live.poll;
                    shared.update(|p| {
                        p.done += step.added as u64;
                        p.replayed += (step.replayed + step.backfilled) as u64;
                        // The last step can run past the snapshot.
                        p.total = p.total.max(p.done);
                    });
                    if full(None) {
                        return Err(stop_for_space(builder.dir.clone(), Some(builder)));
                    }
                }
                Err(e) if full(Some(&e)) => {
                    return Err(stop_for_space(builder.dir.clone(), Some(builder)));
                }
                Err(e) => {
                    // A busy database; anything else repeats and is logged
                    // each time.
                    shared.update(|p| p.errors += 1);
                    lodestar_log::log_event!(
                        crate::log_events::REBUILD_RETRY,
                        error = crate::log_events::error(&e)
                    );
                    // What the failed step did since the last commit is
                    // dropped with its writer, and the build resumes from that
                    // commit, as the live indexer does: nothing half-applied
                    // is skipped on the retry (SEARCH-06).
                    let dir = builder.abandon();
                    builder = loop {
                        #[cfg(test)]
                        if let Some((reached, hold)) = &config.hold_in_backoff {
                            reached.store(true, Ordering::SeqCst);
                            while hold.load(Ordering::SeqCst)
                                && shared.pause(Duration::from_millis(5))
                            {
                            }
                        }
                        if !shared.pause(wait) {
                            // Stopping: what's committed is resumed next time.
                            return Ok(None);
                        }
                        wait = (wait * 2).min(Duration::from_secs(30));
                        match Rebuild::open_for(&root, config) {
                            Ok(b) => break b,
                            Err(e) if full(Some(&e)) => return Err(stop_for_space(dir, None)),
                            Err(e) => {
                                shared.update(|p| p.errors += 1);
                                lodestar_log::log_event!(
                                    crate::log_events::REBUILD_RETRY,
                                    error = crate::log_events::error(&e)
                                );
                            }
                        }
                    };
                    let indexed = builder.indexed();
                    shared.update(|p| p.done = indexed);
                }
            }
        }
        #[cfg(test)]
        if let Some(grow) = &config.follow_hook {
            (grow.0)();
        }
        // The store's head now. A read that fails (a busy database) is
        // counted and logged, and tried once more after a poll; a second
        // failure leaves the rest to the swap, whose catch-up is bounded
        // either way.
        let head = || max_id(&store).and_then(|id| Ok((id, store.reindex_head()?)));
        let failed = |e: &Error| {
            shared.update(|p| p.errors += 1);
            lodestar_log::log_event!(
                crate::log_events::REBUILD_RETRY,
                error = crate::log_events::error(e)
            );
        };
        let now = match head() {
            Ok(now) => now,
            Err(e) => {
                failed(&e);
                if !shared.pause(config.live.poll) {
                    break;
                }
                match head() {
                    Ok(now) => now,
                    Err(e) => {
                        failed(&e);
                        break;
                    }
                }
            }
        };
        let left = builder.behind(now.0, now.1);
        if left <= config.rebuild_commit_docs as u64 {
            break;
        }
        // A burst (a bulk write to `reindex_log`) is followed: it ends, and
        // what's left reaches a new low. Only a log that keeps the build
        // from a new low round after round is left to the swap; measured
        // against the lowest seen, not the round before, so an
        // oscillating backlog (1000, 999, 1000, 999, ...) ends too.
        if left < left_min {
            left_min = left;
            stalled = 0;
        } else {
            stalled += 1;
            if stalled >= FOLLOW_PATIENCE {
                break;
            }
        }
        (upto_id, upto_seq) = now;
        // The torrents it follows on to count in the progress's total.
        let more = (now.0 - builder.last_id()).max(0) as u64;
        shared.update(|p| p.total = p.total.max(p.done + more));
    }
    #[cfg(test)]
    let left_to_swap = if config.swap_seen.is_some() {
        max_id(&store)
            .and_then(|id| Ok(builder.behind(id, store.reindex_head()?)))
            .unwrap_or(u64::MAX)
    } else {
        0
    };
    if let Some(hold) = &config.hold_before_finish {
        #[cfg(test)]
        if let Some(reached) = &config.finish_reached {
            reached.store(true, Ordering::SeqCst);
        }
        while hold.load(Ordering::Relaxed) && shared.pause(Duration::from_millis(5)) {}
    }
    if shared.stopping() {
        builder.commit()?;
        return Ok(None);
    }
    shared.set_phase(RebuildPhase::Finishing);
    let building = builder.dir.clone();
    let final_dir = match builder.finish() {
        Ok(dir) => dir,
        // Not renamed yet: the folder is still the build's to remove.
        Err(e) if building.exists() && full(Some(&e)) => {
            return Err(stop_for_space(building, None));
        }
        Err(e) => return Err(e),
    };
    // Built: what a build that stopped for space needed no longer applies.
    clear_need(&root);
    shared.note_disk(&root);
    if shared.stopping() {
        // Complete on disk: the next start serves it.
        return Ok(None);
    }
    shared.set_phase(RebuildPhase::Swapping);
    let new = config
        .ranking
        .apply(SearchIndex::open(&final_dir)?)
        .with_generations(config.generations())?
        .with_hash_ids(Arc::new(StoreHashes::open(
            store_path,
            config.store.clone(),
        )?));
    // The old live indexer stops (committing) before the new index's
    // last catch-up, so everything readers could see in the old index is
    // in the new one when they move.
    let old_live = lock(&shared.live).take();
    let old_followed = old_live.is_some();
    if let Some(old) = old_live
        && let Err(e) = old.stop()
    {
        lodestar_log::log_event!(
            crate::log_events::STOP_FAILED,
            what = "old_indexer",
            error = crate::log_events::error(&e)
        );
    }
    // What readers can find now; torrents past it are new to them at the
    // swap, and no live indexer reported them.
    let visible = lock(&shared.current).watermark();
    #[cfg(test)]
    if let Some((reached, hold)) = &config.hold_at_swap {
        reached.store(true, Ordering::Relaxed);
        while hold.load(Ordering::Relaxed) && shared.pause(Duration::from_millis(5)) {}
    }
    let mut fresh = None;
    // The new index's committed `reindex_log` watermark, once its catch-up
    // has committed (X-reindex-log-prune).
    let mut handed = None;
    let started = (|| {
        let mut w =
            new.writer_merging(config.live.heap_bytes, crate::index::BUILD_MERGE_THREADS)?;
        // The head now, with the old live indexer stopped: everything
        // readers could find in the old index is at or below it.
        let upto = (max_id(&store)?, store.reindex_head()?);
        #[cfg(test)]
        if let Some(after) = &config.after_snapshot {
            (after.0)();
        }
        let Some(_most) = swap_catch_up(
            &mut w,
            &mut store,
            config.live.batch,
            config.rebuild_commit_docs,
            upto,
            &|| shared.stopping(),
        )?
        else {
            return Ok(None);
        };
        #[cfg(test)]
        if let Some(seen) = &config.swap_seen {
            *lock(seen) = Some((left_to_swap, _most));
        }
        w.commit()?;
        handed = Some(w.reindex_seq());
        let last = w.last_id();
        w.finish()?;
        // A count that fails only leaves those torrents unannounced.
        if let Ok(visible) = visible {
            fresh = stored_between(&store, visible, last)
                .and_then(|n| Ok((n, new.adult_between(visible, last)?)))
                .ok()
                .map(|n| (n, last));
        }
        #[cfg(test)]
        if config.fail_live_at_swap {
            return Err(Error::Corrupt("test: the new live indexer didn't start"));
        }
        LiveIndexer::spawn_with_stats(
            new.clone(),
            store,
            config.live.clone(),
            shared.stats.clone(),
            shared.hook.clone(),
        )
        .map(Some)
    })();
    let live = match started {
        Ok(Some(live)) => {
            // The new index is the live one from here: its committed
            // watermark is the live reader's, and the build's record goes,
            // before the new live indexer's first commit records afresh.
            // Best effort: if the first write fails, the build's record
            // stays and holds the floor at or below this (the safe side).
            if let (Some(r), Some(n)) = (&readers, handed)
                && r.set(reindex_prune::LIVE, n).is_ok()
            {
                let _ = r.clear(reindex_prune::REBUILD);
            }
            live
        }
        // Stopping mid-catch-up, after a commit: the new index is complete
        // on disk, so the next start serves it and follows the store.
        Ok(None) => return Ok(None),
        Err(e) => {
            // The new index may be complete on disk, so the next start
            // serves it from its committed watermark: the build's record
            // holds the floor there, below what the restarted old indexer
            // records, until that start (X-reindex-log-prune).
            if let (Some(r), Some(n)) = (&readers, handed) {
                let _ = r.set(reindex_prune::REBUILD, n);
            }
            // The old index keeps serving, so it must keep following the
            // store. Its indexer was stopped above, and the store
            // connection went with the failed start: open another.
            if old_followed {
                restart_old(shared, store_path, config);
            }
            return Err(e);
        }
    };
    *lock(&shared.live) = Some(live);
    let old = std::mem::replace(&mut *lock(&shared.current), Arc::new(new));
    // Nothing cached reads the new index.
    shared.cache.clear();
    if let Some(((docs_added, adult_added), max_torrent_id)) = fresh.filter(|f| f.0.0 > 0) {
        shared.hook.publish(Committed {
            docs_added,
            adult_added,
            max_torrent_id,
            at: unix_now(),
        });
    }
    // Only now is the swap finished: `rebuilding()` turns false after the
    // swap's commit is reported, so a caller waiting on it sees that commit.
    *lock(&shared.progress) = None;
    // The old index is still there, and the new one's catch-up wrote more.
    shared.note_disk(&root);
    lodestar_log::log_event!(
        crate::log_events::SWAPPED,
        disk_high_water_bytes = lodestar_log::Count(shared.disk_high_water.load(Ordering::Relaxed))
    );
    Ok(Some(old.holders()))
}

/// STORE-03: a power loss can roll back the store's newest commits (WAL
/// with `synchronous=NORMAL` is consistent, not durable) after an index
/// committed the torrents they held, and a restored backup can do the
/// same. Then the index's watermarks are past what the store has issued,
/// and the store would issue those ids again: never indexed (they're
/// under the watermark), and found under the stale documents.
///
/// Each index in `indexes` (with whether it takes writes) is compared
/// with the store. If one is ahead, the documents of torrents above the
/// store's highest id are deleted from each writable index, then the
/// store's id and `reindex_log` sequences are raised past every index.
/// The indexes go first: a start that stops in between finds the index
/// still ahead and repairs again. Once repaired, nothing differs, so a
/// later start changes and logs nothing.
fn repair_store_behind(
    store_path: &Path,
    config: &ServingConfig,
    indexes: &[(&SearchIndex, bool)],
) -> Result<()> {
    let mut high = (0, 0);
    for (index, _) in indexes {
        let (id, seq) = index.high_water()?;
        high = (high.0.max(id), high.1.max(seq));
    }
    // Read first: a write connection only when there's a repair to make.
    let issued = Store::open_reader(store_path, config.store.clone())?.issued()?;
    if high.0 <= issued.id && high.1 <= issued.reindex_seq {
        return Ok(());
    }
    let mut store = Store::open(store_path, config.store.clone())?;
    // `reindex_log` entries the index applied are gone: so may be the
    // changes they recorded, so every document is read again.
    let resync = high.1 > issued.reindex_seq;
    for (index, writable) in indexes {
        let ahead = index.high_water()?.0 > issued.stored;
        if *writable && (ahead || resync) {
            let mut w = index.writer(config.live.heap_bytes)?;
            if ahead {
                w.drop_above(issued.stored)?;
            }
            if resync {
                w.resync()?;
            }
            w.finish()?;
        }
    }
    store.raise_issued(high.0, high.1)?;
    lodestar_log::log_event!(
        crate::log_events::STORE_BEHIND_INDEX,
        index_id = high.0 as u64,
        store_id = issued.id as u64,
        index_seq = high.1 as u64,
        store_seq = issued.reindex_seq as u64
    );
    Ok(())
}

/// STORE-03, run before anything writes to the store: by the server at
/// start, and by each command that issues torrent ids or logs
/// `reindex_log` entries: the indexes under `root` (the one [`Serving::open_or_rebuild`]
/// would serve, and a `.building` one it would resume) are compared with
/// the store at `store_path`, and the store is repaired if one is ahead
/// (see `repair_store_behind`). Start-up writes `reindex_log` entries of
/// its own (a blocklist's deletions) before the index opens: run after
/// them, the repair would raise the sequence past those entries and the
/// index would never apply them. A command run after a crash, before the
/// server's next start, would issue the lost ids again and hide the
/// fault from that start. Holds the root's lock while it runs, and does
/// nothing if a running server holds it; `open_or_rebuild` checks again.
pub fn repair_store_behind_index(
    root: &Path,
    store_path: &Path,
    config: &ServingConfig,
) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    // A running server holds it: its own start checked, so a command run
    // beside it leaves the index alone and goes on.
    let _lock = match lock_root(root) {
        Err(Error::Locked(_)) => return Ok(()),
        lock => lock?,
    };
    let want = config.version;
    let final_dir = root.join(want.dir_name());
    let building = root.join(format!("{}{BUILDING}", want.dir_name()));
    let mut open = Vec::new();
    if final_dir.exists() {
        open.push((SearchIndex::open(&final_dir)?, true));
    } else if let Some((_, index, compat)) = newest_servable(root, want, true)? {
        open.push((index, compat == Compat::Exact));
    }
    // A build this start resumes: none once this version is complete.
    if building.exists() && !final_dir.exists() {
        open.push((SearchIndex::open(&building)?, true));
    }
    let checked: Vec<(&SearchIndex, bool)> = open.iter().map(|(i, w)| (i, *w)).collect();
    repair_store_behind(store_path, config, &checked)
}

/// Removes a build's `.building` folder. A file something still held (a
/// reader's map, the antivirus) can refuse the removal for a moment on
/// Windows: tried again briefly, then logged. True once it's gone.
fn discard_building(dir: &Path) -> bool {
    let mut pause = Duration::from_millis(100);
    for attempt in 1..=5 {
        match discard(dir) {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(e) if attempt == 5 => lodestar_log::log_event!(
                crate::log_events::STOP_FAILED,
                what = "remove_building",
                error = lodestar_log::Error::io(&e)
            ),
            Err(_) => {
                std::thread::sleep(pause);
                pause *= 2;
            }
        }
    }
    // Renamed to trash but not yet removed: gone from where a start
    // would resume it.
    !dir.exists()
}

/// X-index-watermark-guard, at start, before the live indexer (the only
/// thing that prunes `reindex_log`) or a build reads the log: an index
/// whose committed `reindex_log` watermark is below the highest seq the
/// prune may have taken ([`Store::reindex_pruned_through`]) has missed
/// entries it can no longer replay (a folder restored or rolled back
/// without the store, a build resumed after its record was lost). An
/// empty index starts at the log's head, so it never is.
///
/// - The served index, when writable: resynced in place
///   ([`crate::Indexer::resync_through`]), serving meanwhile.
/// - A build this start would resume: its folder is discarded, and the
///   build starts afresh from the rows. Its record goes once the folder
///   has; a folder that can't be removed keeps it, and the next start
///   checks again.
///
/// A read-only older index doesn't follow the log; the build replaces it.
/// Logged once per index acted on. False when a build folder it had to
/// discard is still there: this start mustn't resume it.
fn guard_pruned(
    store_path: &Path,
    config: &ServingConfig,
    serving: (&SearchIndex, bool),
    resumed: Option<SearchIndex>,
    building: &Path,
) -> Result<bool> {
    let behind = |index: &SearchIndex, through: i64| -> Result<Option<i64>> {
        let seq = index.reindex_watermark()?;
        Ok((index.high_water()?.0 > 0 && seq < through).then_some(seq))
    };
    let through = Store::open_reader(store_path, config.store.clone())?.reindex_pruned_through()?;
    if let (index, true) = serving
        && let Some(seq) = behind(index, through)?
    {
        let mut w = index.writer(config.live.heap_bytes)?;
        w.resync_through(through)?;
        w.finish()?;
        lodestar_log::log_event!(
            crate::log_events::INDEX_BEHIND_LOG,
            index_seq = seq as u64,
            pruned_through = through as u64,
            action = "resync"
        );
    }
    if let Some(index) = resumed
        && let Some(seq) = behind(&index, through)?
    {
        drop(index);
        lodestar_log::log_event!(
            crate::log_events::INDEX_BEHIND_LOG,
            index_seq = seq as u64,
            pruned_through = through as u64,
            action = "discard_build"
        );
        #[cfg(test)]
        let gone = !config.keep_behind_build && discard_building(building);
        #[cfg(not(test))]
        let gone = discard_building(building);
        if !gone {
            return Ok(false);
        }
        if let Ok(r) = ReindexReaders::open(store_path) {
            let _ = r.clear(reindex_prune::REBUILD);
        }
    }
    Ok(true)
}

/// Where a build ran short of space (SEARCH-07).
#[derive(Clone, Copy)]
enum Short {
    /// The start found less free than the build needs; nothing was built.
    AtStart,
    /// The build dropped below `floor` (or a write was refused) while it
    /// ran.
    WhileBuilding { floor: u64 },
}

/// Ends a build for want of space (SEARCH-07): closes it, removes its
/// `.building` folder so the space it took comes back, and logs it. The
/// error gives the free space the build needs from nothing and the free
/// space measured once the folder is gone, so the two compare. A build
/// that ran short while it ran records that it needs more than it had
/// (`SPACE_NEEDED`): the next start won't begin it with less.
fn out_of_space(
    short: Short,
    root: &Path,
    want: IndexVersion,
    dir: PathBuf,
    builder: Option<Rebuild>,
    serving: u64,
    free_space: &FreeSpace,
) -> Error {
    if let Some(builder) = builder {
        builder.abandon();
    }
    // What a running build had: its folder and what was still free.
    let had = match short {
        Short::WhileBuilding { .. } => {
            dir_bytes(&dir).saturating_add(free_space.of(root).unwrap_or(0))
        }
        Short::AtStart => 0,
    };
    discard_building(&dir);
    let mut need = space::needed(serving, 0).max(recorded_need(root, want));
    if let Short::WhileBuilding { floor } = short {
        // It had at least the estimate and still ran short.
        need = need.max(had).saturating_add(floor);
        record_need(root, want, need);
    }
    let free = free_space.of(root).unwrap_or(0);
    lodestar_log::log_event!(
        crate::log_events::REBUILD_NO_SPACE,
        need_bytes = lodestar_log::Count(need),
        free_bytes = lodestar_log::Count(free)
    );
    Error::NoSpace { need, free }
}

/// A file beside the index's versioned folders, never inside one: the
/// version a build that stopped for space was building and the free
/// space it needs from nothing, as `<folder name> <bytes>`. The next
/// start asks for that much before it writes anything; a build that
/// finishes removes it. The folder scan ignores files, so nothing else
/// reads it.
const SPACE_NEEDED: &str = "rebuild-space-needed";

/// What [`SPACE_NEEDED`] records for building `want`: 0 when it's missing,
/// unreadable or for another version.
fn recorded_need(root: &Path, want: IndexVersion) -> u64 {
    std::fs::read_to_string(root.join(SPACE_NEEDED))
        .ok()
        .and_then(|t| {
            let (name, bytes) = t.trim().split_once(' ')?;
            (name == want.dir_name()).then(|| bytes.parse().ok())?
        })
        .unwrap_or(0)
}

/// Records `need` for building `want` in [`SPACE_NEEDED`]. A failure only
/// loses the record: the next start checks the estimate as before.
fn record_need(root: &Path, want: IndexVersion, need: u64) {
    if std::fs::write(
        root.join(SPACE_NEEDED),
        format!("{} {need}\n", want.dir_name()),
    )
    .is_ok()
    {
        sync_dir(root);
    }
}

fn clear_need(root: &Path) {
    let _ = std::fs::remove_file(root.join(SPACE_NEEDED));
}

/// Bytes in the files under `dir`, at any depth; what can't be read
/// counts as nothing.
fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            Ok(_) => e.metadata().map_or(0, |m| m.len()),
            Err(_) => 0,
        })
        .sum()
}

/// The swap's last catch-up with the store, while no live indexer runs:
/// it stops once it has reached `upto`, the store's head as the swap
/// found it once the old live indexer stopped, or earlier if a step finds
/// nothing (ids can have gaps). The new live indexer takes the rest
/// (X-rebuild-scale). A
/// population walk the new index still has (a build resumed by one with
/// other generations) advances at most one bounded batch per step here,
/// the last step included, and its live indexer finishes it: it never
/// holds up the swap.
///
/// It commits whenever `commit_docs` torrents were added or replaced since
/// the last commit (X-rebuild-swap-mem). Until a commit, the writers keep
/// every delete they were asked for in memory (tantivy's delete queue, a
/// boxed term weight with a 1 KiB score cache each, two for a replayed
/// entry), so a catch-up of millions of `reindex_log` entries committed
/// once at the end held gigabytes. The commits are the new index's own:
/// nothing reads it until the swap publishes it, after the caller's final
/// commit, and a crash before then resumes from the last one. Returns the
/// most torrents it held uncommitted at once, or `None` when `stopping`
/// asked it to stop: it does so after a commit, so the work it did stays,
/// and the next start serves the new index (complete on disk) and follows
/// the store from there.
fn swap_catch_up(
    w: &mut Indexer,
    store: &mut Store,
    batch: usize,
    commit_docs: usize,
    upto: (i64, i64),
    stopping: &dyn Fn() -> bool,
) -> Result<Option<usize>> {
    let mut most = 0;
    loop {
        // Up to the head as the swap found it, not the head now: a store
        // growing faster than the catch-up commits would hold the swap
        // forever (a stall seen on Windows CI). What came after is the new
        // live indexer's, as soon as readers move.
        if w.reached(upto.0, upto.1) {
            return Ok(Some(most));
        }
        let c = w.catch_up_counted(store, batch)?;
        most = most.max(w.pending());
        if c.added + c.replayed + c.passed == 0 {
            return Ok(Some(most));
        }
        if w.pending() >= commit_docs {
            w.commit()?;
            if stopping() {
                return Ok(None);
            }
        }
    }
}

/// Torrents stored with ids in `(after, upto]`.
pub(crate) fn stored_between(store: &Store, mut after: i64, upto: i64) -> Result<u64> {
    let mut n = 0;
    while after < upto {
        let ids = store.ids_after(after, 10_000)?;
        let Some(&last) = ids.last() else { break };
        n += ids.iter().filter(|&&id| id <= upto).count() as u64;
        after = last;
    }
    Ok(n)
}

/// Starts a live indexer on the index serving now, through a new store
/// connection: after a failed swap, so the old index doesn't stop taking
/// new torrents until a restart.
fn restart_old(shared: &Shared, store_path: &Path, config: &ServingConfig) {
    let old = lock(&shared.current).as_ref().clone();
    let started = Store::open_reader(store_path, config.store.clone())
        .map_err(Error::from)
        .and_then(|store| {
            LiveIndexer::spawn_with_stats(
                old,
                store,
                config.live.clone(),
                shared.stats.clone(),
                shared.hook.clone(),
            )
        });
    match started {
        Ok(live) => *lock(&shared.live) = Some(live),
        Err(e) => lodestar_log::log_event!(
            crate::log_events::OLD_INDEXER_RESTART_FAILED,
            error = crate::log_events::error(&e)
        ),
    }
}

/// Queries in flight when a lease's limit runs out.
const RELEASE_SLACK: Duration = Duration::from_secs(60);

/// Waits until nothing holds the retired index (no lease, no query in
/// flight), so its files aren't deleted from under a reader (Windows
/// can't delete a mapped file at all). Expired leases are dropped while
/// waiting. A lease lives at most [`LeaseConfig::max_age`]; past that
/// (plus [`RELEASE_SLACK`]) whatever still holds it isn't a lease, and the
/// deletion goes ahead, retried as usual. `false` when stopping: the
/// next start deletes it.
fn wait_released(shared: &Shared, retired: &Weak<()>) -> bool {
    let limit = shared.leases.config().max_age + RELEASE_SLACK;
    let start = Instant::now();
    let mut wait = Duration::from_millis(10);
    loop {
        shared.leases.sweep();
        if retired.strong_count() == 0 {
            return true;
        }
        if start.elapsed() >= limit {
            lodestar_log::log_event!(crate::log_events::RETIRED_STILL_OPEN);
            return true;
        }
        if !shared.pause(wait) {
            return false;
        }
        wait = (wait * 2).min(Duration::from_secs(1));
    }
}

/// Deletes what `want` makes obsolete: older complete indexes, other
/// versions' partial builds, this version's partial build once it's
/// complete, and trash. Newer versions are left for a downgrade's sake.
/// Windows can't delete a file while it's mapped, and readers may still
/// hold the old index for a moment, so failures are retried with backoff
/// and, after that, at the next start.
fn clean(shared: &Shared, root: &Path, want: IndexVersion) {
    let mut wait = Duration::from_millis(50);
    for attempt in 0..CLEAN_ATTEMPTS {
        match clean_once(root, want) {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => lodestar_log::log_event!(
                crate::log_events::CLEANUP_RETRY,
                error = crate::log_events::error(&e)
            ),
        }
        if attempt + 1 == CLEAN_ATTEMPTS || !shared.pause(wait) {
            break;
        }
        wait = (wait * 2).min(Duration::from_secs(10));
    }
    lodestar_log::log_event!(crate::log_events::CLEANUP_LEFT);
}

const CLEAN_ATTEMPTS: u32 = 20;

/// One pass; `true` when nothing obsolete is left.
fn clean_once(root: &Path, want: IndexVersion) -> Result<bool> {
    let complete = root.join(want.dir_name()).exists();
    let mut clean = true;
    for (path, entry) in scan(root)? {
        let obsolete = match entry {
            Entry::Trash => true,
            Entry::Complete(v) => v < want && complete,
            Entry::Building(v) => v != want || complete,
        };
        if !obsolete {
            continue;
        }
        if let Err(e) = discard(&path) {
            lodestar_log::log_event!(
                crate::log_events::CLEANUP_RETRY,
                error = lodestar_log::Error::io(&e)
            );
            clean = false;
        }
    }
    Ok(clean)
}

/// What `lodestar rollback` names the index root it moves aside:
/// `<root>.before-rollback-<YYYYMMDD>-<HHMMSS>`, beside the root.
const ASIDE: &str = ".before-rollback-";

/// The entries beside `root` that a rollback moved the index aside to, or
/// that their removal left as trash: named exactly
/// `<root name>.before-rollback-<YYYYMMDD>-<HHMMSS>`, with or without the
/// trash suffix. Nothing reads a folder of that name again: the index is
/// rebuilt from the store. Nothing else is listed, and the root itself
/// never is.
fn moved_aside(root: &Path) -> Result<Vec<PathBuf>> {
    let (Some(parent), Some(name)) = (root.parent(), root.file_name().and_then(|n| n.to_str()))
    else {
        return Ok(Vec::new());
    };
    let prefix = format!("{name}{ASIDE}");
    let mut out = Vec::new();
    for e in std::fs::read_dir(parent).map_err(Error::Io)? {
        let e = e.map_err(Error::Io)?;
        let Some(stamp) = e
            .file_name()
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix).map(str::to_owned))
        else {
            continue;
        };
        let stamp = stamp.strip_suffix(TRASH).unwrap_or(&stamp);
        if is_stamp(stamp) {
            out.push(e.path());
        }
    }
    Ok(out)
}

/// Removes, once, what [`moved_aside`] lists beside `root`. Each failure
/// is logged and left for the next start. Returns whether nothing was
/// left.
fn purge_moved_aside(root: &Path) -> bool {
    let paths = match moved_aside(root) {
        Ok(paths) => paths,
        Err(e) => {
            lodestar_log::log_event!(
                crate::log_events::CLEANUP_RETRY,
                error = crate::log_events::error(&e)
            );
            return false;
        }
    };
    let mut clean = true;
    for path in paths {
        if let Err(e) = discard_aside(&path) {
            lodestar_log::log_event!(
                crate::log_events::CLEANUP_RETRY,
                error = lodestar_log::Error::io(&e)
            );
            clean = false;
        }
    }
    if !clean {
        lodestar_log::log_event!(crate::log_events::CLEANUP_LEFT);
    }
    clean
}

/// `YYYYMMDD-HHMMSS`, digits only.
fn is_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 15
        && b[8] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 8 || c.is_ascii_digit())
}

/// Removes one entry [`moved_aside`] lists. A link (a symlink, or a
/// junction on Windows) is removed itself, never what it points to; a
/// folder goes through trash, as [`discard`] does; anything else is left.
fn discard_aside(path: &Path) -> std::io::Result<()> {
    let kind = match std::fs::symlink_metadata(path) {
        Ok(m) => m.file_type(),
        // Gone already: an earlier entry's removal took it.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if kind.is_symlink() {
        // A link to a folder is a directory entry on Windows.
        return std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path));
    }
    if kind.is_dir() {
        return discard(path);
    }
    Ok(())
}

/// Renames a directory to trash, then deletes it.
fn discard(path: &Path) -> std::io::Result<()> {
    let trash = if path.to_string_lossy().ends_with(TRASH) {
        path.to_path_buf()
    } else {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(TRASH);
        let trash = path.with_file_name(name);
        match std::fs::symlink_metadata(&trash) {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&trash)?,
            // A file or a link in the way: removed itself.
            Ok(_) => std::fs::remove_file(&trash).or_else(|_| std::fs::remove_dir(&trash))?,
            Err(_) => {}
        }
        std::fs::rename(path, &trash)?;
        trash
    };
    std::fs::remove_dir_all(&trash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::FileFields;

    /// X-win-restart-followups: the busy-lock retry, on a fake clock that
    /// each sleep moves on. Returns the result and the attempts made.
    fn retried(
        answers: Vec<std::result::Result<u8, tantivy::directory::error::LockError>>,
        wait: Duration,
    ) -> (
        std::result::Result<u8, tantivy::directory::error::LockError>,
        usize,
    ) {
        use std::cell::Cell;
        let start = Instant::now();
        let elapsed = Cell::new(Duration::ZERO);
        let mut answers = answers.into_iter();
        let attempts = Cell::new(0usize);
        let got = retry_busy(
            || {
                attempts.set(attempts.get() + 1);
                answers
                    .next()
                    .unwrap_or(Err(tantivy::directory::error::LockError::LockBusy))
            },
            wait,
            LOCK_POLL,
            || start + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );
        (got, attempts.get())
    }

    /// The folders a rollback moved the index aside to go at the next
    /// clean-up, trash left by an interrupted removal too. Nothing else
    /// beside the root is touched: the live root, a folder whose name only
    /// looks like one, or a file of that name.
    #[test]
    fn the_clean_up_removes_only_the_folders_a_rollback_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("index");
        let want = IndexVersion::CURRENT;
        std::fs::create_dir_all(root.join(want.dir_name())).unwrap();
        std::fs::write(root.join(want.dir_name()).join("meta.json"), b"{}").unwrap();
        let aside = dir.path().join("index.before-rollback-20261112-101010");
        std::fs::create_dir_all(aside.join("v1")).unwrap();
        std::fs::write(aside.join("v1").join("seg.store"), b"old names").unwrap();
        let trash = dir
            .path()
            .join("index.before-rollback-20261113-090000.trash");
        std::fs::create_dir_all(&trash).unwrap();
        let kept = [
            dir.path().join("index.before-rollback-mine"),
            dir.path().join("index.before-rollback-2026111-101010"),
            dir.path().join("other.before-rollback-20261112-101010"),
        ];
        for k in &kept {
            std::fs::create_dir_all(k).unwrap();
        }
        let file = dir.path().join("index.before-rollback-20261114-101010");
        std::fs::write(&file, b"a file").unwrap();

        assert!(purge_moved_aside(&root));
        assert!(!aside.exists() && !trash.exists());
        assert!(kept.iter().all(|k| k.exists()), "{kept:?}");
        assert!(file.exists(), "only folders and links are removed");
        assert!(root.join(want.dir_name()).join("meta.json").exists());
    }

    /// A file where a moved-aside folder's trash would go is removed with
    /// it, so the folder's removal doesn't fail on it; a file of that name
    /// alone is left.
    #[test]
    fn a_file_in_the_trash_name_does_not_stop_the_removal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("index");
        std::fs::create_dir_all(&root).unwrap();
        let aside = dir.path().join("index.before-rollback-20261112-101010");
        std::fs::create_dir_all(&aside).unwrap();
        std::fs::write(aside.join("x"), b"x").unwrap();
        let in_the_way = dir
            .path()
            .join("index.before-rollback-20261112-101010.trash");
        std::fs::write(&in_the_way, b"a file").unwrap();
        let lone = dir
            .path()
            .join("index.before-rollback-20261113-101010.trash");
        std::fs::write(&lone, b"a file").unwrap();

        assert!(purge_moved_aside(&root));
        assert!(!aside.exists() && !in_the_way.exists());
        assert!(lone.exists(), "a file alone is left");
    }

    /// Opening the index removes the moved-aside folders whatever it
    /// opens, a version rebuild still to come included.
    #[test]
    fn opening_removes_the_moved_aside_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("index");
        let aside = dir.path().join("index.before-rollback-20261112-101010");
        std::fs::create_dir_all(aside.join("v1")).unwrap();
        let store = dir.path().join("l.db");
        drop(Store::open(&store, lodestar_store::StoreConfig::default()).unwrap());
        let serving = Serving::open_or_rebuild(&root, &store, ServingConfig::default()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while aside.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!aside.exists(), "still there after 20 s");
        serving.shutdown().unwrap();
    }

    /// A link of that name is removed itself, never the folder it points
    /// to.
    #[cfg(unix)]
    #[test]
    fn a_moved_aside_link_is_removed_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("index");
        std::fs::create_dir_all(&root).unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.txt"), b"keep").unwrap();
        let link = dir.path().join("index.before-rollback-20261112-101010");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(purge_moved_aside(&root));
        assert!(
            std::fs::symlink_metadata(&link).is_err(),
            "the link is gone"
        );
        assert!(target.join("keep.txt").exists(), "its target is untouched");
    }

    /// A junction of that name is removed itself, never the folder it
    /// points to.
    #[cfg(windows)]
    #[test]
    fn a_moved_aside_junction_is_removed_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("index");
        std::fs::create_dir_all(&root).unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.txt"), b"keep").unwrap();
        let link = dir.path().join("index.before-rollback-20261112-101010");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");

        assert!(purge_moved_aside(&root));
        assert!(
            std::fs::symlink_metadata(&link).is_err(),
            "the junction is gone"
        );
        assert!(target.join("keep.txt").exists(), "its target is untouched");
    }

    #[test]
    fn a_busy_lock_that_frees_is_taken() {
        use tantivy::directory::error::LockError;
        let (got, attempts) = retried(
            vec![Err(LockError::LockBusy), Err(LockError::LockBusy), Ok(7)],
            Duration::from_secs(10),
        );
        assert_eq!((got.ok(), attempts), (Some(7), 3));
    }

    #[test]
    fn a_lock_busy_past_the_wait_is_refused() {
        use tantivy::directory::error::LockError;
        // Tried at 0, 100, …, 1,000 ms: at the deadline it's given up.
        let (got, attempts) = retried(Vec::new(), Duration::from_secs(1));
        assert!(matches!(got, Err(LockError::LockBusy)));
        assert_eq!(attempts, 11);
        // No wait (Unix): refused at once.
        let (got, attempts) = retried(Vec::new(), Duration::ZERO);
        assert!(matches!(got, Err(LockError::LockBusy)));
        assert_eq!(attempts, 1);
    }

    /// Unix waits for nothing: a busy lock there is another instance.
    #[cfg(not(windows))]
    #[test]
    fn unix_never_waits_for_the_lock() {
        assert_eq!(LOCK_WAIT, Duration::ZERO);
    }

    #[test]
    fn a_lock_io_error_is_never_retried() {
        use tantivy::directory::error::LockError;
        let io = LockError::IoError(Arc::new(std::io::Error::other("denied")));
        let (got, attempts) = retried(vec![Err(io), Ok(1)], Duration::from_secs(10));
        assert!(matches!(got, Err(LockError::IoError(_))));
        assert_eq!(attempts, 1);
    }

    /// The real lock: held by one handle, it's refused to another once the
    /// wait is over (at once on Unix), and taken once released.
    #[test]
    fn the_index_root_is_locked_once() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock_root(dir.path()).unwrap();
        assert!(matches!(lock_root(dir.path()), Err(Error::Locked(_))));
        drop(held);
        assert!(lock_root(dir.path()).is_ok());
    }
    use crate::schema::Fields;
    use crate::{LiveConfig, TorrentDoc};
    use tantivy::TantivyDocument;

    #[test]
    fn a_rename_blocked_for_a_moment_is_retried() {
        // Stands in for a file held open by a scanner on Windows: the
        // target is in the way (a non-empty directory) until the first
        // retry's wait, which fails the rename on every platform. It's
        // cleared there, on this thread: cleared from another thread, a
        // retry could land between `remove_dir_all` emptying the target
        // and removing it, rename onto the empty directory (POSIX allows
        // that), and leave the removal facing a full one.
        let tmp = tempfile::tempdir().unwrap();
        let (from, to) = (tmp.path().join("v2-t1.building"), tmp.path().join("v2-t1"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("meta.json"), b"{}").unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("busy"), b"").unwrap();
        let mut waits = Vec::new();
        rename_with(&from, &to, |d| {
            if waits.is_empty() {
                std::fs::remove_dir_all(&to).unwrap();
            }
            waits.push(d);
        })
        .unwrap();
        assert_eq!(waits, [Duration::from_millis(25)], "one retry");
        assert!(to.join("meta.json").exists() && !from.exists());
        // A missing source isn't transient: it fails at once.
        let mut waited = false;
        assert!(rename_with(&from, &tmp.path().join("x"), |_| waited = true).is_err());
        assert!(!waited);
        // Something that stays in the way fails after every attempt,
        // backing off up to 4 s.
        std::fs::create_dir_all(from.join("d")).unwrap();
        let mut waits = Vec::new();
        assert!(rename_with(&from, &to, |d| waits.push(d)).is_err());
        assert_eq!(waits.len() as u32, RENAME_ATTEMPTS - 1);
        assert_eq!(waits[..3], [25, 50, 100].map(Duration::from_millis));
        assert_eq!(waits.last(), Some(&Duration::from_secs(4)));
    }

    #[test]
    fn the_swaps_catch_up_takes_new_torrents_and_leaves_a_walk_to_the_live_indexer() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..200 {
            add(&mut store, &format!("Walked.{i}.mkv"));
        }
        let index = SearchIndex::open(&tmp.path().join("v")).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        drop(index);
        // Reopened by a build whose producer shipped (a resumed build
        // with other generations), with torrents arriving meanwhile.
        let gens = crate::Generations::current();
        let next = gens.get("payload_sig").unwrap() + 1;
        let gens = gens.with("payload_sig", next);
        let index = SearchIndex::open(&tmp.path().join("v"))
            .unwrap()
            .with_generations(gens)
            .unwrap();
        for i in 0..5 {
            add(&mut store, &format!("Fresh.{i}.mkv"));
        }
        let mut w = index.writer(HEAP).unwrap();
        swap_catch_up(&mut w, &mut store, 10, 1_000, FAR, &|| false).unwrap();
        w.commit().unwrap();
        assert_eq!(index.watermark().unwrap(), 205, "every new torrent");
        // A bounded part of the walk at most (a batch a step), not all
        // 200: the live indexer does the rest.
        match index.availability("payload_sig") {
            crate::Availability::Backfilling { done, upto: 200 } => {
                assert!(done > 0 && done <= 20, "{done}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn names_parse_by_kind() {
        let v = |schema, tokenizer| IndexVersion { schema, tokenizer };
        assert_eq!(classify("v4-t1"), Some(Entry::Complete(v(4, 1))));
        assert_eq!(classify("v12-t3.building"), Some(Entry::Building(v(12, 3))));
        assert_eq!(classify("v4-t1.trash"), Some(Entry::Trash));
        assert_eq!(classify("v4-t1.building.trash"), Some(Entry::Trash));
        for bad in [
            "v4",
            "v-t1",
            "v4-t",
            "v+4-t1",
            "x4-t1",
            "v4-t1.old",
            "files",
        ] {
            assert_eq!(classify(bad), None, "{bad}");
        }
        assert_eq!(
            IndexVersion::CURRENT.dir_name(),
            format!("v{SCHEMA_VERSION}-t{TOKENIZER_VERSION}")
        );
        assert!(v(3, 9) < v(4, 1) && v(4, 1) < v(4, 2));
    }

    /// An older index's schema: this build's, except that `junk` has an
    /// inverted index too, a field this build dropped is left over, and
    /// the fields in `drop` didn't exist yet.
    fn older_schema(current: &tantivy::schema::Schema, drop: &[&str]) -> tantivy::schema::Schema {
        use tantivy::schema::{FAST, FieldEntry, INDEXED, Schema};
        let mut b = Schema::builder();
        b.add_text_field("legacy", tantivy::schema::STRING);
        for (_, entry) in current.fields() {
            match entry.name() {
                name if drop.contains(&name) => continue,
                "junk" => b.add_field(FieldEntry::new_u64("junk".into(), (FAST | INDEXED).into())),
                _ => b.add_field(entry.clone()),
            };
        }
        b.build()
    }

    fn create_old(dir: &Path, drop: &[&str], drop_files: &[&str]) {
        std::fs::create_dir_all(dir.join("files")).unwrap();
        tantivy::Index::create_in_dir(dir, older_schema(&crate::schema::build().0, drop)).unwrap();
        tantivy::Index::builder()
            .schema(older_schema(&crate::files::schema().0, drop_files))
            .settings(crate::files::settings())
            .create_in_dir(dir.join("files"))
            .unwrap();
    }

    /// B13b: an index from before v7 has no `title_identity`, so the
    /// identity term isn't offered there and the caller searches without
    /// it, never reading the absent field as "no versions".
    #[test]
    fn an_index_without_the_identity_field_offers_no_identity_term() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("v6-t1");
        create_old(&dir, &["title_identity"], &[]);
        let (old, _) = SearchIndex::open_existing(&dir).unwrap().unwrap();
        assert!(old.missing_fields().iter().any(|f| f == "title_identity"));
        let node = crate::parse("up").unwrap();
        let cancel = crate::CancelToken::new();
        assert!(
            old.query_title_identity(&node, 1, 0, 0, &cancel)
                .unwrap()
                .is_none()
        );
    }

    /// `doc` without the values of fields the index lacks.
    fn strip(doc: TantivyDocument) -> TantivyDocument {
        let mut out = TantivyDocument::new();
        for (f, v) in doc.field_values() {
            if f != crate::compile::ABSENT {
                out.add_field_value(f, v);
            }
        }
        out
    }

    /// Fills an older index the way the build that made it would have:
    /// documents carry only the fields it has.
    fn fill_old(dir: &Path, store: &mut Store, fields: &Fields, file_fields: &FileFields) {
        let open = |d: &Path| {
            let index = tantivy::Index::open_in_dir(d).unwrap();
            index.tokenizers().register(
                crate::tokenizer::NAME_TOKENIZER,
                crate::tokenizer::NameTokenizer::default(),
            );
            index.tokenizers().register(
                crate::schema::TRIGRAM_TOKENIZER,
                crate::schema::trigram_analyzer(),
            );
            index.writer::<TantivyDocument>(15 << 20).unwrap()
        };
        let (mut w, mut fw) = (open(dir), open(&dir.join("files")));
        for id in store.ids_after(0, 10_000).unwrap() {
            let row = store.torrent(id).unwrap().unwrap();
            let tree = store.files(id).unwrap().unwrap();
            w.add_document(strip(TorrentDoc::new(&row, &tree).to_document(fields)))
                .unwrap();
            for d in crate::files::file_docs(
                id as u64,
                &tree,
                lodestar_store::hold_sig::layout(row.piece_len, row.flags),
            ) {
                fw.add_document(strip(d.to_document(file_fields))).unwrap();
            }
        }
        w.commit().unwrap();
        fw.commit().unwrap();
    }

    /// Stores a torrent named `name`; returns its v1 hash.
    fn add(store: &mut Store, name: &str) -> lodestar_metainfo::InfoHash {
        use lodestar_bencode::{OwnedValue, to_vec};
        let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
        let d = |e: Vec<(&str, OwnedValue)>| {
            OwnedValue::Dict(
                e.into_iter()
                    .map(|(k, v)| (k.as_bytes().to_vec(), v))
                    .collect(),
            )
        };
        let raw = to_vec(&d(vec![
            ("length", OwnedValue::Int(2_000_000_000)),
            ("name", b(name)),
            ("piece length", OwnedValue::Int(1 << 16)),
            ("pieces", OwnedValue::Bytes(vec![0; 20])),
        ]));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1_700_000_000,
                metadata_at: 1_700_000_001,
                extra_flags: 0,
                source: lodestar_store::SourceId::new(0).unwrap(),
            }])
            .unwrap();
        info.v1.expect("a v1 torrent")
    }

    const NOW: i64 = 1_700_000_100;

    fn found(index: &SearchIndex, q: &str) -> usize {
        let node = crate::parse(q).unwrap();
        index.search(&index.query(&node, NOW), 10).unwrap().total
    }

    fn found_sorted(index: &SearchIndex, q: &str, sort: crate::Sort) -> usize {
        let node = crate::parse(q).unwrap();
        index
            .search_with_fallback(&node, NOW, sort, 10, 0)
            .unwrap()
            .0
            .total
    }

    #[test]
    fn an_older_index_lacking_new_fields_serves_until_the_swap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..50 {
            add(&mut writer, &format!("Old.Show.{i}.1080p.mkv"));
        }
        let old = IndexVersion {
            schema: 1,
            tokenizer: 1,
        };
        let new = IndexVersion {
            schema: 2,
            tokenizer: 1,
        };

        // Lacking a field every search needs is a schema mismatch.
        let broken = root.join("v0-t1");
        create_old(&broken, &["text"], &[]);
        assert!(SearchIndex::open_existing(&broken).unwrap().is_none());

        // `size` (a sort), `tag` (facets) and the files' `ext` are newer
        // than this index.
        let dir = root.join(old.dir_name());
        create_old(&dir, &["size", "tag"], &["ext"]);
        let (probe, compat) = SearchIndex::open_existing(&dir).unwrap().unwrap();
        assert_eq!(compat, Compat::ReadOnly);
        assert_eq!(probe.missing_fields(), ["size", "tag", "file.ext"]);
        assert!(matches!(probe.writer(HEAP), Err(Error::ReadOnly)));
        fill_old(&dir, &mut writer, probe.fields(), probe.file_fields());
        drop(probe);
        // Enriched after the old index was built: only the new one has
        // the tags.
        lodestar_pipeline::enrich::enrich_stored(&mut writer, 0, 100)
            .unwrap()
            .unwrap();

        let hold = Arc::new(AtomicBool::new(true));
        let config = ServingConfig {
            live: LiveConfig {
                heap_bytes: HEAP,
                poll: Duration::from_millis(20),
                commit_every: Duration::from_millis(100),
                batch: 10,
                ..LiveConfig::default()
            },
            rebuild_commit_docs: 20,
            version: new,
            hold_before_finish: Some(hold.clone()),
            ..ServingConfig::default()
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        let p = serving.progress().unwrap();
        assert_eq!(p.from, old, "the newest servable");
        assert_eq!(p.unavailable, ["size", "tag", "file.ext"]);
        let index = serving.index();
        // Queries compiled for this build run on it without errors; a
        // clause on a field it lacks matches nothing.
        assert_eq!(found(&index, "old show"), 50);
        assert_eq!(found(&index, "old show junk:0"), 50);
        assert_eq!(found(&index, "res:1080p"), 0);
        assert_eq!(found(&index, "old show size:>1"), 0);
        assert_eq!(found(&index, "size:>1 | show"), 50);
        // The file index lacks `ext`; a one-atom `file:(ext:…)` is the
        // torrent index's own `ext`, which this one has (X-search-files-4).
        assert_eq!(found(&index, "file:(ext:mkv show)"), 0);
        assert_eq!(found(&index, "file:(ext:mkv)"), 50);
        assert_eq!(found(&index, "file:(show)"), 50);
        // A sort on a missing field falls back to relevance.
        let by_size = crate::Sort::Size { desc: true };
        assert!(!index.sort_available(by_size));
        assert_eq!(found_sorted(&index, "show", by_size), 50);
        drop(index);

        hold.store(false, Ordering::Relaxed);
        let start = std::time::Instant::now();
        while serving.rebuilding() {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(5));
        }
        let index = serving.index();
        assert!(index.missing_fields().is_empty());
        assert_eq!(found(&index, "res:1080p"), 50);
        assert_eq!(found(&index, "old show size:>1"), 50);
        assert_eq!(found(&index, "file:(ext:mkv)"), 50);
        assert!(index.sort_available(by_size));
        assert_eq!(found_sorted(&index, "show", by_size), 50);
        drop(index);
        add(&mut writer, "New.Show.mkv");
        while found(&serving.index(), "new show") == 0 {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(5));
        }
        serving.shutdown().unwrap();
    }

    const HEAP: usize = 15 << 20;

    /// An index of this build's schema under `root`, filled from `store`,
    /// that a build with a newer tokenizer serves (and keeps following)
    /// while it rebuilds.
    fn exact_old(root: &Path, store: &mut Store) -> (IndexVersion, IndexVersion) {
        let old = IndexVersion::CURRENT;
        let index = SearchIndex::open(&root.join(old.dir_name())).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(store, 100_000).unwrap();
        w.commit().unwrap();
        w.finish().unwrap();
        let new = IndexVersion {
            tokenizer: old.tokenizer + 1,
            ..old
        };
        (old, new)
    }

    fn quick(version: IndexVersion) -> ServingConfig {
        ServingConfig {
            live: LiveConfig {
                heap_bytes: HEAP,
                poll: Duration::from_millis(20),
                commit_every: Duration::from_millis(50),
                batch: 50,
                ..LiveConfig::default()
            },
            rebuild_commit_docs: 100,
            version,
            // The test volume's own free space never decides a test.
            free_space: FreeSpace::new(|_| None),
            // Other tests' searches never slow a build: only the yield's
            // own tests set one.
            rebuild_yield: Duration::ZERO,
            searches: own_searches(),
            ..ServingConfig::default()
        }
    }

    #[test]
    fn expired_leases_are_swept_without_another_search() {
        use crate::{CancelToken, Lease, LeaseConfig, SearchHandle};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        add(&mut writer, "Old.Show.mkv");
        // This build's index exists: nothing to rebuild.
        let (current, _) = exact_old(&root, &mut writer);
        let config = ServingConfig {
            leases: LeaseConfig {
                ttl: Duration::from_millis(100),
                ..LeaseConfig::default()
            },
            ..quick(current)
        };
        let serving = Arc::new(Serving::open_or_rebuild(&root, &db, config).unwrap());
        assert!(!serving.rebuilding());
        let handle = SearchHandle::serving(serving.clone());
        let cancel = CancelToken::new();
        let node = crate::parse("show").unwrap();
        let lease = Arc::new(
            Lease::new(handle.index(), &node, NOW, crate::Sort::Relevance, &cancel).unwrap(),
        );
        let held = Arc::downgrade(&lease);
        handle.leases().insert(lease, 1);
        // Nothing takes or reads a lease again; the sweeper drops it, and
        // with it the searcher it pinned. It leaves the map first and is
        // dropped after the lock, so wait for the drop itself.
        wait_for("the sweep", || held.upgrade().is_none());
        assert!(handle.leases().is_empty());
        drop(handle);
        Arc::try_unwrap(serving).unwrap().shutdown().unwrap();
    }

    /// X-flake-ingest-bench-folder: after `shutdown_and_finish` the title
    /// builds have ended for good, and the folder can go.
    #[test]
    fn shutdown_and_finish_ends_the_title_builds_too() {
        let dir = tempfile::tempdir().unwrap();
        let (root, db) = (dir.path().join("index"), dir.path().join("s.db"));
        drop(Store::open(&db, StoreConfig::default()).unwrap());
        let serving = Serving::open_or_rebuild(&root, &db, ServingConfig::default()).unwrap();
        let titles = serving.index().titles().clone();
        assert!(
            serving
                .shutdown_and_finish(Duration::from_secs(60))
                .unwrap()
        );
        // A builder woken from its wait still counts until its thread ends.
        let end = Instant::now() + Duration::from_secs(10);
        while titles.is_running() {
            assert!(Instant::now() < end, "the builder didn't end");
            std::thread::sleep(Duration::from_millis(5));
        }
        titles.follow(db);
        assert!(!titles.is_running(), "a build started after the end");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_sweeper_runs_at_a_quarter_ttl_and_stops_at_once() {
        use crate::LeaseConfig;
        let every = |ttl| {
            sweep_every(&LeaseConfig {
                ttl,
                ..LeaseConfig::default()
            })
        };
        assert_eq!(every(Duration::from_secs(600)), SWEEP_AT_MOST_EVERY);
        assert_eq!(every(Duration::from_secs(60)), Duration::from_secs(15));
        assert_eq!(every(Duration::ZERO), Duration::from_millis(1));
        // Stopping unparks it rather than waiting out its 30 s.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        let (current, _) = exact_old(&root, &mut writer);
        let serving = Serving::open_or_rebuild(&root, &db, quick(current)).unwrap();
        let start = std::time::Instant::now();
        serving.shutdown().unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn a_start_warms_every_planned_column_of_the_serving_index() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        add(&mut writer, "Old.Show.mkv");
        let (current, _) = exact_old(&root, &mut writer);
        let serving = Serving::open_or_rebuild(&root, &db, quick(current)).unwrap();
        wait_for("the warm-up", || serving.warmed().is_some());
        let warmed = serving.warmed().unwrap();
        // Every planned column of the serving index, whole: what a
        // warm-up run by hand on the same snapshot reads.
        assert!(
            warmed.bytes > 0 && warmed.columns > 0 && !warmed.capped && !warmed.stopped,
            "{warmed:?}"
        );
        assert_eq!(warmed, serving.index().warm(WARM_AT_MOST, &|| false));
        serving.shutdown().unwrap();
    }

    /// The one-time walk that gives an existing index this build's size
    /// codes (X-files-si-floors) doesn't hold the warm-up back: with the
    /// walk incomplete from before the start until after the warm-up
    /// ended, it still reads the file index's `size` column whole, which
    /// file-size clauses are answered from until the walk completes.
    #[test]
    fn a_start_warms_the_size_column_while_the_bucket_walk_is_incomplete() {
        use crate::{Availability, Generations};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..20 {
            add(&mut writer, &format!("Old.{i}.mkv"));
        }
        // This build's schema, its size codes a generation behind.
        let bucket = ["file_bucket", "file_ext_bucket"];
        let older = bucket.iter().fold(Generations::current(), |g, f| {
            let before = g.get(f).unwrap() - 1;
            g.with(f, before)
        });
        let current = IndexVersion::CURRENT;
        let index = SearchIndex::open(&root.join(current.dir_name()))
            .unwrap()
            .with_generations(older)
            .unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut writer, 100_000).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
        drop(index);

        // The live indexer never reaches a commit, so the walk can't
        // complete, however long the warm-up takes.
        let mut config = quick(current);
        config.live.commit_every = Duration::from_secs(3600);
        config.live.commit_docs = usize::MAX;
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        assert!(!serving.rebuilding(), "a walk, not a rebuild");
        let index = serving.index();
        let walking = |when: &str| {
            for f in bucket {
                let now = index.availability(f);
                assert!(
                    matches!(now, Availability::Backfilling { .. }),
                    "{when}: {f} {now:?}"
                );
            }
            assert!(!index.bucket_terms_ready(None), "{when}");
        };
        walking("at the start");
        wait_for("the warm-up", || serving.warmed().is_some());
        walking("once warmed");

        let warmed = serving.warmed().unwrap();
        let files = index.files_searcher();
        assert_eq!(files.num_docs(), 20, "a size in the column per file");
        // `files.size` is the first column; all three were read whole.
        assert_eq!(warmed.whole, 3, "{warmed:?}");
        assert!(!warmed.capped && !warmed.stopped, "{warmed:?}");
        assert_eq!(warmed, index.warm(WARM_AT_MOST, &|| false));
        serving.shutdown().unwrap();
    }

    /// The warm-up's stop turns true when a swap retires its index or the
    /// handle stops, and a stop joins its thread.
    #[test]
    fn the_warm_up_stops_at_a_swap_or_a_stop_and_halt_joins_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        add(&mut writer, "Old.Show.mkv");
        let (current, _) = exact_old(&root, &mut writer);
        let serving = Serving::open_or_rebuild(&root, &db, quick(current)).unwrap();
        let shared = &serving.shared;
        let index = lock(&shared.current).clone();
        assert!(!warm_should_stop(shared, &index));
        // Another index swapped in retires this one.
        let (other, _) = crate::testing::index_with(2, 1);
        let kept = std::mem::replace(&mut *lock(&shared.current), Arc::new(other));
        assert!(warm_should_stop(shared, &index));
        *lock(&shared.current) = kept;
        assert!(!warm_should_stop(shared, &index));
        // A stop ends it, and joins the thread: what it read is recorded.
        serving.stop().unwrap();
        assert!(warm_should_stop(shared, &index));
        assert!(lock(&serving.warmer).is_none(), "joined");
        assert!(serving.warmed().is_some(), "{:?}", serving.warmed());
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let start = std::time::Instant::now();
        while !done() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_lease_reads_its_snapshot_across_a_swap_and_the_old_index_waits_for_it() {
        use crate::{CancelToken, Lease, LeaseConfig, SearchHandle, Start};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..300 {
            add(&mut writer, &format!("Old.Show.{i}.1080p.mkv"));
        }
        let (old, new) = exact_old(&root, &mut writer);
        let hold = Arc::new(AtomicBool::new(true));
        // A TTL no pause on a slow runner comes near, so the scroll never
        // depends on how long a step takes; the lease ends at the end by
        // eviction (one per client), not by the clock. Expiry has its own
        // test (`expired_leases_are_swept_without_another_search`).
        let config = ServingConfig {
            hold_before_finish: Some(hold.clone()),
            leases: LeaseConfig {
                ttl: Duration::from_secs(600),
                per_client: 1,
                ..LeaseConfig::default()
            },
            ..quick(new)
        };
        let serving = Arc::new(Serving::open_or_rebuild(&root, &db, config).unwrap());
        let handle = SearchHandle::serving(serving.clone());
        assert_eq!(serving.progress().unwrap().from, old);

        // The first page, from the old index; the rest through the lease.
        let cancel = CancelToken::new();
        let node = crate::parse("show").unwrap();
        let lease =
            Lease::new(handle.index(), &node, NOW, crate::Sort::Relevance, &cancel).unwrap();
        let want: Vec<u64> = lease
            .page(Start::Offset(0), 1_000, &cancel)
            .unwrap()
            .hits
            .iter()
            .map(|h| h.id)
            .collect();
        assert_eq!(want.len(), 300);
        let first = lease.page(Start::Offset(0), 37, &cancel).unwrap();
        let mut got: Vec<u64> = first.hits.iter().map(|h| h.id).collect();
        let mut next = first.next;
        let id = handle.leases().insert(Arc::new(lease), 1);
        let page = |next: &mut Option<crate::Position>, got: &mut Vec<u64>| {
            let lease = handle.leases().get(&id, 1).unwrap();
            let p = lease
                .page(Start::After(next.unwrap()), 37, &cancel)
                .unwrap();
            got.extend(p.hits.iter().map(|h| h.id));
            *next = p.next;
        };
        page(&mut next, &mut got);

        // Commits land on the old index, then the swap happens, mid-scroll.
        for i in 0..20 {
            add(&mut writer, &format!("New.Show.{i}.mkv"));
        }
        wait_for("the old index to take the new torrents", || {
            found(&serving.index(), "new show") == 20
        });
        page(&mut next, &mut got);
        hold.store(false, Ordering::Relaxed);
        wait_for("the swap", || !serving.rebuilding());
        let old_dir = root.join(old.dir_name());
        assert!(old_dir.exists(), "a lease still reads the old index");
        while next.is_some() {
            page(&mut next, &mut got);
            assert!(old_dir.exists());
        }
        let unique: std::collections::HashSet<u64> = got.iter().copied().collect();
        assert_eq!(unique.len(), got.len(), "a duplicate across the swap");
        assert_eq!(got, want, "the snapshot's hits, in its order");
        // New searches read the new index, with everything.
        assert_eq!(found(&serving.index(), "show"), 320);

        // Once the lease is gone (the client's next one takes its place),
        // the old directory goes.
        let fresh =
            Lease::new(handle.index(), &node, NOW, crate::Sort::Relevance, &cancel).unwrap();
        let fresh = handle.leases().insert(Arc::new(fresh), 1);
        assert!(
            handle.leases().get(&id, 1).is_err(),
            "the old lease is gone"
        );
        wait_for("the old index to be deleted", || !old_dir.exists());
        assert!(handle.leases().get(&fresh, 1).is_ok());
        drop(handle);
        Arc::try_unwrap(serving).unwrap().shutdown().unwrap();
    }

    #[test]
    fn a_failed_swap_leaves_the_old_index_serving_and_following_the_store() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..40 {
            add(&mut writer, &format!("Old.Show.{i}.mkv"));
        }
        let (old, new) = exact_old(&root, &mut writer);
        let config = ServingConfig {
            fail_live_at_swap: true,
            ..quick(new)
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        wait_for("the swap to fail", || {
            serving.progress().unwrap().phase == RebuildPhase::Failed
        });
        let index = serving.index();
        assert!(index.missing_fields().is_empty());
        assert_eq!(found(&index, "old show"), 40);
        drop(index);
        assert!(root.join(old.dir_name()).exists());
        // The old index's indexer was stopped for the swap; it's running
        // again, so new torrents still become searchable.
        add(&mut writer, "Fresh.Thing.mkv");
        wait_for("the restarted indexer", || {
            found(&serving.index(), "fresh thing") == 1
        });
        serving.shutdown().unwrap();
    }

    /// X-index-watermark-guard: the start-up check leaves an empty index
    /// and one the log still covers as they are, resyncs one the prune
    /// passed, and discards a build folder the prune passed.
    #[test]
    fn the_guard_acts_only_on_an_index_the_prune_passed() {
        use lodestar_store::reindex_prune::{LIVE, REBUILD, ReindexReaders};
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..10 {
            add(&mut writer, &format!("Guard.Item.{i}.mkv"));
        }
        let readers = ReindexReaders::open(&db).unwrap();
        // Logged and pruned: `n` entries naming stored torrents.
        let log_and_prune = |writer: &Store, n: i64| {
            for id in 1..=n {
                writer
                    .connection()
                    .execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])
                    .unwrap();
            }
            readers.set(LIVE, writer.reindex_head().unwrap()).unwrap();
            while readers.prune(1000).unwrap() > 0 {}
            writer.reindex_pruned_through().unwrap()
        };
        let config = quick(IndexVersion::CURRENT);
        let guard = |index: &SearchIndex, resumed: Option<SearchIndex>, building: &Path| {
            assert!(guard_pruned(&db, &config, (index, true), resumed, building).unwrap());
        };
        let missing = tmp.path().join("no-build");
        let through = log_and_prune(&writer, 3);
        assert_eq!(through, 3);

        // Empty: it starts at the log's head, so it's left alone.
        let index = SearchIndex::open(&tmp.path().join("live")).unwrap();
        guard(&index, None, &missing);
        assert_eq!(index.reindex_watermark().unwrap(), 0, "empty: untouched");
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut writer, 100).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
        assert_eq!(index.reindex_watermark().unwrap(), through);
        // Covered: at the pruned point.
        guard(&index, None, &missing);
        assert_eq!(
            index.reindex_watermark().unwrap(),
            through,
            "covered: untouched"
        );

        // Passed: resynced, its watermark raised to the pruned point.
        let through = log_and_prune(&writer, 4);
        assert_eq!(through, 7);
        guard(&index, None, &missing);
        assert_eq!(index.reindex_watermark().unwrap(), through, "resynced");
        assert!(
            index.reindex_watermark().unwrap() >= writer.reindex_pruned_through().unwrap(),
            "no longer behind: a later start leaves it, and its walk, alone"
        );

        // A build folder the prune passed: discarded.
        let building = tmp.path().join("v-building");
        let build = SearchIndex::open(&building).unwrap();
        let mut w = build.writer(HEAP).unwrap();
        while w.catch_up(&mut writer, 100).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
        let through = log_and_prune(&writer, 2);
        assert!(build.reindex_watermark().unwrap() < through);
        // One that can't be removed: reported, so the start doesn't
        // resume it, and its record stays.
        readers.set(REBUILD, 0).unwrap();
        let kept = ServingConfig {
            keep_behind_build: true,
            ..quick(IndexVersion::CURRENT)
        };
        let again = SearchIndex::open(&building).unwrap();
        assert!(!guard_pruned(&db, &kept, (&index, true), Some(again), &building).unwrap());
        assert!(building.is_dir());
        assert_eq!(readers.get(REBUILD).unwrap(), Some(0), "the record stays");
        guard(&index, Some(build), &building);
        assert!(!building.exists(), "the build's folder goes");
        assert_eq!(readers.get(REBUILD).unwrap(), None, "and its record");
    }

    /// X-index-watermark-guard, through a whole start: a build folder the
    /// log was pruned past that can't be removed isn't resumed. The start
    /// reports the build failed, keeps the folder, and the old index
    /// serves and follows the store. Once the folder can go, the next
    /// start discards it and builds from the rows, losing nothing.
    #[test]
    fn a_behind_build_folder_that_cant_be_removed_is_never_resumed() {
        use lodestar_store::reindex_prune::{LIVE, ReindexReaders};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..10 {
            add(&mut writer, &format!("Kept.Item.{i}.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        // A build folder with no record, caught up, then passed by the
        // prune.
        let building = root.join(format!("{}{BUILDING}", new.dir_name()));
        {
            let build = SearchIndex::open(&building).unwrap();
            let mut w = build.writer(HEAP).unwrap();
            while w.catch_up(&mut writer, 100).unwrap() > 0 {}
            w.commit().unwrap();
            w.finish().unwrap();
        }
        let gone = writer.torrent(4).unwrap().unwrap().info_hash.0;
        writer.delete_torrents(&[gone]).unwrap();
        let readers = ReindexReaders::open(&db).unwrap();
        readers.set(LIVE, writer.reindex_head().unwrap()).unwrap();
        while readers.prune(1000).unwrap() > 0 {}

        let serving = Serving::open_or_rebuild(
            &root,
            &db,
            ServingConfig {
                keep_behind_build: true,
                ..quick(new)
            },
        )
        .unwrap();
        assert_eq!(
            serving.progress().unwrap().phase,
            RebuildPhase::Failed,
            "not resumed"
        );
        assert!(building.is_dir(), "kept");
        add(&mut writer, "Fresh.Thing.mkv");
        wait_for("the old index following", || {
            found(&serving.index(), "fresh thing") == 1
        });
        serving.shutdown().unwrap();
        assert!(building.is_dir(), "still kept");

        let serving = Serving::open_or_rebuild(&root, &db, quick(new)).unwrap();
        wait_for("the build from the rows", || !serving.rebuilding());
        let index = serving.index();
        assert_eq!(
            found(&index, "kept item"),
            9,
            "the deleted torrent stays gone"
        );
        assert_eq!(found(&index, "fresh thing"), 1);
        drop(index);
        serving.shutdown().unwrap();
    }

    /// X-reindex-log-prune: a swap that fails after the new index is
    /// complete leaves the build's record at the new index's committed
    /// watermark, so the restarted old indexer's prune keeps every entry
    /// the next start's new index still has to replay.
    #[test]
    fn a_failed_swap_keeps_what_the_new_index_still_needs() {
        use lodestar_store::reindex_prune::{LIVE, REBUILD, ReindexReaders};
        use lodestar_store::{Touch, WriteBatch};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        let hashes: Vec<_> = (0..40)
            .map(|i| add(&mut writer, &format!("Old.Show.{i}.mkv")))
            .collect();
        let (_, new) = exact_old(&root, &mut writer);
        let serving = Serving::open_or_rebuild(
            &root,
            &db,
            ServingConfig {
                fail_live_at_swap: true,
                ..quick(new)
            },
        )
        .unwrap();
        wait_for("the swap to fail", || {
            serving.progress().unwrap().phase == RebuildPhase::Failed
        });
        let readers = ReindexReaders::open(&db).unwrap();
        let held = readers
            .get(REBUILD)
            .unwrap()
            .expect("the build's record stays");
        // Changes after the failed swap, to torrents the new index holds.
        // `add` stores under source 0: that one first, so nyaa's bit is new.
        writer.register_source("dht", "1", 1).unwrap();
        let nyaa = writer.register_source("nyaa", "1", 1).unwrap();
        let touches: Vec<Touch> = hashes[..5]
            .iter()
            .map(|h| Touch {
                hash: *h,
                sources: 1u64 << nyaa.get(),
                at: 2,
                public: false,
            })
            .collect();
        writer
            .write(&WriteBatch {
                touches: &touches,
                ..WriteBatch::default()
            })
            .unwrap();
        let head = writer.reindex_head().unwrap();
        assert!(head > held, "head {head}, held {held}");
        // The old index applies them and records past the new index's.
        wait_for("the old index's replay", || {
            found(&serving.index(), "source:nyaa") == 5
        });
        wait_for("the old index's record", || {
            readers.get(LIVE).unwrap() == Some(head)
        });
        assert!(
            readers.entries().unwrap() >= head - held,
            "nothing above the build's record went"
        );
        serving.shutdown().unwrap();
        // The next start serves the new index, complete on disk, from its
        // committed watermark: the changes reach it.
        let serving = Serving::open_or_rebuild(&root, &db, quick(new)).unwrap();
        wait_for("the new index's replay", || {
            found(&serving.index(), "source:nyaa") == 5
        });
        wait_for("the build's record cleared", || {
            readers.get(REBUILD).unwrap().is_none()
        });
        serving.shutdown().unwrap();
    }

    /// SEARCH-06: a replayed `reindex_log` entry whose document read fails
    /// is applied in full when the same build steps again, as the serving
    /// handle's rebuild once did after an error: the torrent stays in the
    /// new index.
    #[test]
    fn a_rebuild_step_that_fails_mid_replay_keeps_the_torrent() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, db) = (tmp.path().join("index"), tmp.path().join("s.db"));
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..30 {
            add(&mut writer, &format!("Replay.Show.{i}.mkv"));
        }
        let mut store = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let version = IndexVersion {
            tokenizer: IndexVersion::CURRENT.tokenizer + 1,
            ..IndexVersion::CURRENT
        };
        let mut build = Rebuild::open(&root, version, HEAP).unwrap();
        while !build.reached(30, 0) {
            build.step(&mut store, 50).unwrap();
        }
        build.commit().unwrap();
        // Torrent 7 changes once the build has passed it, and reading its
        // document fails the first time it's replayed.
        writer
            .connection()
            .execute("INSERT INTO reindex_log (torrent_id) VALUES (7)", [])
            .unwrap();
        build.indexer.fail_doc = Some(7);
        assert!(build.step(&mut store, 50).is_err());
        let head = store.reindex_head().unwrap();
        while !build.reached(30, head) {
            build.step(&mut store, 50).unwrap();
        }
        let index = SearchIndex::open(&build.finish().unwrap()).unwrap();
        assert_eq!(found(&index, "replay show"), 30);
        assert_eq!(found(&index, "\"replay show 6\""), 1);
    }

    /// SEARCH-07: the disk fills during a build. The write it refuses
    /// stops the build for space, with no retrying, and its folder goes;
    /// the old index keeps serving and following the store.
    #[test]
    fn a_build_on_a_full_disk_stops_and_removes_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, db) = (tmp.path().join("index"), tmp.path().join("s.db"));
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..300 {
            add(&mut writer, &format!("Old.Show.{i}.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        let (full, hit) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let hold = Arc::new(AtomicBool::new(true));
        let fault = {
            let (full, hit) = (full.clone(), hit.clone());
            crate::retry_dir::PathFault(Arc::new(move |_: &Path| {
                let refused = full.load(Ordering::SeqCst);
                hit.fetch_or(refused, Ordering::SeqCst);
                refused
            }))
        };
        // The volume reads as full once a write has been refused, as a
        // real one does. tantivy can report the refused write as its
        // writer dying, with the I/O error's kind lost, so the floor, not
        // only `is_disk_full` (tested on each wrapping in `space`), must
        // stop the build on the first error.
        let free = {
            let hit = hit.clone();
            FreeSpace::new(move |_| {
                Some(if hit.load(Ordering::SeqCst) {
                    0
                } else {
                    u64::MAX
                })
            })
        };
        let config = ServingConfig {
            hold_before_start: Some(hold.clone()),
            build_write_fault: Some(fault),
            free_space: free,
            ..quick(new)
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        full.store(true, Ordering::SeqCst);
        hold.store(false, Ordering::Relaxed);
        wait_for("the build to stop for space", || {
            serving
                .progress()
                .is_some_and(|p| p.phase == RebuildPhase::Failed)
        });
        assert!(hit.load(Ordering::SeqCst), "a write was refused");
        let p = serving.progress().unwrap();
        assert_eq!(p.errors, 0, "stopped at once, not retried: {p:?}");
        assert!(
            p.error
                .as_deref()
                .is_some_and(|e| e.contains("not enough free disk space")),
            "{p:?}"
        );
        let building = root.join(format!("{}{BUILDING}", new.dir_name()));
        wait_for("the build's folder to go", || !building.exists());
        assert_eq!(found(&serving.index(), "old show"), 300);
        add(&mut writer, "Still.Followed.mkv");
        wait_for("the old index to follow the store", || {
            found(&serving.index(), "still followed") == 1
        });
        serving.shutdown().unwrap();
    }

    /// SEARCH-06: a step that fails after its writes drops them with the
    /// writer and the build resumes from its last commit: the swap holds
    /// every torrent exactly once.
    #[test]
    fn a_failed_step_reopens_the_build_from_its_last_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, db) = (tmp.path().join("index"), tmp.path().join("s.db"));
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..300 {
            add(&mut writer, &format!("Old.Show.{i}.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        let hold = Arc::new(AtomicBool::new(true));
        let config = ServingConfig {
            fail_steps: Some(Arc::new(std::sync::atomic::AtomicUsize::new(2))),
            hold_before_finish: Some(hold.clone()),
            ..quick(new)
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        wait_for("the build to catch up", || {
            serving.progress().is_some_and(|p| p.done == 300)
        });
        let p = serving.progress().unwrap();
        assert_eq!(p.errors, 2, "{p:?}");
        hold.store(false, Ordering::Relaxed);
        wait_for("the swap", || !serving.rebuilding());
        assert_eq!(found(&serving.index(), "old show"), 300);
        assert_eq!(serving.index().num_docs(), 300);
        serving.shutdown().unwrap();
    }

    /// SEARCH-06: a stop while a failed step backs off ends the build with
    /// what's committed, and the next start resumes and swaps it.
    #[test]
    fn a_stop_during_the_back_off_resumes_at_the_next_start() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, db) = (tmp.path().join("index"), tmp.path().join("s.db"));
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..300 {
            add(&mut writer, &format!("Old.Show.{i}.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        let (reached, hold) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(true)),
        );
        let config = ServingConfig {
            fail_steps: Some(Arc::new(std::sync::atomic::AtomicUsize::new(1))),
            hold_in_backoff: Some((reached.clone(), hold.clone())),
            ..quick(new)
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        wait_for("the back-off", || reached.load(Ordering::SeqCst));
        serving.shutdown().unwrap();
        let building = root.join(format!("{}{BUILDING}", new.dir_name()));
        assert!(building.exists(), "the build is kept to resume");

        let serving = Serving::open_or_rebuild(&root, &db, quick(new)).unwrap();
        wait_for("the swap", || !serving.rebuilding());
        assert!(root.join(new.dir_name()).exists());
        assert_eq!(found(&serving.index(), "old show"), 300);
        assert_eq!(serving.index().num_docs(), 300);
        serving.shutdown().unwrap();
    }

    /// SEARCH-03: a run of unreadable rows longer than a step passes ids by
    /// without adding any. Such a step isn't "caught up", for the build or
    /// for the swap's last catch-up, so neither stops at the run.
    #[test]
    fn a_run_of_unreadable_rows_is_progress_not_the_end() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..200 {
            add(&mut writer, &format!("Run.{i}.mkv"));
        }
        writer
            .connection()
            .execute(
                "UPDATE torrents SET name_raw = NULL, name_enc = 3 WHERE id BETWEEN 51 AND 150",
                [],
            )
            .unwrap();
        let mut store = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let version = IndexVersion {
            tokenizer: IndexVersion::CURRENT.tokenizer + 1,
            ..IndexVersion::CURRENT
        };
        let mut build = Rebuild::open(&tmp.path().join("index"), version, HEAP).unwrap();
        assert_eq!(build.step(&mut store, 50).unwrap().added, 50);
        let run = build.step(&mut store, 50).unwrap();
        assert_eq!((run.added, run.passed), (0, 50));
        assert!(!run.is_empty(), "{run:?}");
        drop(build);

        let index = SearchIndex::open(&tmp.path().join("swap")).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        swap_catch_up(&mut w, &mut store, 50, 1_000, FAR, &|| false).unwrap();
        assert_eq!(w.last_id(), 200);
        w.commit().unwrap();
        assert_eq!(found(&index, "run"), 100);
    }

    /// Logs `n` `reindex_log` entries, cycling over torrent ids 1..=`ids`:
    /// as an enrichment pass does, one entry a torrent.
    fn log_entries(store: &Store, ids: i64, n: i64) {
        // One transaction: a commit per row is slow enough on Windows to
        // run a test past its deadline.
        let tx = store.connection().unchecked_transaction().unwrap();
        for i in 0..n {
            tx.execute(
                "INSERT INTO reindex_log (torrent_id) VALUES (?1)",
                [i % ids + 1],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }

    /// No bound on the swap's catch-up in these tests: the store holds
    /// still while it runs.
    const FAR: (i64, i64) = (i64::MAX, i64::MAX);

    /// X-rebuild-scale: the swap's catch-up stops at the head as the swap
    /// found it. A store that grows faster than the catch-up commits (one
    /// writer adding 30 torrents for every 10 the catch-up commits) can't
    /// hold the swap: before, it ran until the store stopped growing (the
    /// stall on Windows CI, #1542).
    #[test]
    fn the_swaps_catch_up_stops_at_the_head_it_found() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..100 {
            add(&mut writer, &format!("Seen.{i}.mkv"));
        }
        let mut store = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let index = SearchIndex::open(&tmp.path().join("v")).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        for i in 100..150 {
            add(&mut writer, &format!("Seen.{i}.mkv"));
        }
        let upto = (max_id(&store).unwrap(), store.reindex_head().unwrap());
        let (writer, grown) = (Mutex::new(writer), std::cell::Cell::new(0));
        let grow = || {
            // A bounded guard, so a broken bound fails rather than hangs.
            if grown.get() >= 100 {
                return true;
            }
            for k in 0..30 {
                add(
                    &mut lock(&writer),
                    &format!("Later.{}.{k}.mkv", grown.get()),
                );
            }
            grown.set(grown.get() + 1);
            false
        };
        let done = swap_catch_up(&mut w, &mut store, 10, 10, upto, &grow).unwrap();
        assert!(done.is_some(), "chased the head: {} rounds", grown.get());
        assert!(w.reached(upto.0, upto.1));
        assert!(grown.get() <= 5, "{} rounds", grown.get());
        w.commit().unwrap();
        assert_eq!(found(&index, "seen"), 150);
    }

    /// X-rebuild-scale: what's written after the swap's snapshot reaches
    /// the new index through its live indexer, which starts from the
    /// watermarks the swap committed: a delete and a filter's flag (both
    /// logged in `reindex_log`, as the store does), a rename, and a new
    /// torrent.
    #[test]
    fn writes_after_the_swaps_snapshot_reach_the_new_index() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..20 {
            add(&mut writer, &format!("Snapshot.Movie.{i}.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        let writer = Arc::new(Mutex::new(writer));
        let after: FollowHook = {
            let writer = writer.clone();
            FollowHook(Arc::new(move || {
                let mut w = lock(&writer);
                // The blocklist's delete, which logs its own entry.
                let hash = w.torrent(7).unwrap().unwrap().info_hash.0;
                assert_eq!(w.delete_torrents(&[hash]).unwrap(), vec![7]);
                w.connection()
                    .execute_batch(&format!(
                        "UPDATE torrents SET flags = flags | {} WHERE id = 3;
                         UPDATE torrents SET name = 'Renamed.After.Snapshot' WHERE id = 4;
                         INSERT INTO reindex_log (torrent_id) VALUES (3), (4);",
                        lodestar_store::flags::LIST_PENDING
                    ))
                    .unwrap();
                add(&mut w, "Arrived.After.Snapshot.mkv");
            }))
        };
        let config = ServingConfig {
            after_snapshot: Some(after),
            ..quick(new)
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        wait_for("the swap", || !serving.rebuilding());
        // Each against the torrent's own name (torrent `n` is
        // `Snapshot.Movie.{n - 1}`). The renamed one keeps its file's
        // name, which searches match too, so only its new name is checked.
        wait_for("the new live indexer applies all four", || {
            let index = serving.index();
            found(&index, "renamed after snapshot") == 1
                && found(&index, "arrived after snapshot") == 1
                && found(&index, "snapshot movie 6") == 0
                && found(&index, "snapshot movie 2") == 0
        });
        let index = serving.index();
        assert_eq!(found(&index, "snapshot movie 5"), 1, "the rest untouched");
        serving.shutdown().unwrap();
    }

    /// X-rebuild-scale: the swap's snapshot comes after the old live
    /// indexer stops. A torrent and a delete written in between are in
    /// the index readers get at the switch: the new live indexer commits
    /// only after an hour here, so only the swap's own catch-up can have
    /// put them there. With the snapshot taken first, they'd be missing.
    #[test]
    fn writes_before_the_swaps_snapshot_are_in_the_index_at_the_switch() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..20 {
            add(&mut writer, &format!("Order.Movie.{i}.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        let (reached, hold) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(true)),
        );
        let mut config = ServingConfig {
            hold_at_swap: Some((reached.clone(), hold.clone())),
            ..quick(new)
        };
        config.live.commit_every = Duration::from_secs(3600);
        config.live.commit_docs = 1_000_000;
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        // The old live indexer has stopped; the snapshot isn't taken yet.
        wait_for("the swap's hold", || reached.load(Ordering::Relaxed));
        // The blocklist's delete, which logs its own entry.
        let hash = writer.torrent(7).unwrap().unwrap().info_hash.0;
        assert_eq!(writer.delete_torrents(&[hash]).unwrap(), vec![7]);
        add(&mut writer, "Between.Stop.And.Snapshot.mkv");
        hold.store(false, Ordering::Relaxed);
        wait_for("the swap", || !serving.rebuilding());
        let index = serving.index();
        assert_eq!(found(&index, "between stop snapshot"), 1, "added");
        assert_eq!(found(&index, "order movie 6"), 0, "deleted");
        assert_eq!(found(&index, "order movie 5"), 1);
        serving.shutdown().unwrap();
    }

    /// X-rebuild-swap-mem: the swap's catch-up commits every
    /// `commit_docs`, so the deletes tantivy keeps until a commit (two a
    /// replayed entry) stay bounded however long the backlog. The proxy
    /// is the uncommitted count at its most, not memory or time.
    #[test]
    fn the_swaps_catch_up_commits_as_it_goes() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..100 {
            add(&mut store, &format!("Logged.{i}.mkv"));
        }
        let index = SearchIndex::open(&tmp.path().join("v")).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        log_entries(&store, 100, 1_000);
        let head = store.reindex_head().unwrap();
        let most = swap_catch_up(&mut w, &mut store, 10, 50, FAR, &|| false)
            .unwrap()
            .unwrap();
        // A call adds up to a batch of torrents and replays up to a batch
        // of entries before the check: 50 + 2 × 10 at most, not 1,000.
        assert!(most < 50 + 2 * 10, "{most}");
        assert!(w.reached(100, head));
        w.commit().unwrap();
        assert_eq!(found(&index, "logged"), 100, "each replaced, none twice");
    }

    /// A crash in the middle of the swap's catch-up keeps what it
    /// committed: the next writer resumes from there, not from the build,
    /// and replays only the rest.
    #[test]
    fn a_crash_mid_catch_up_resumes_from_its_last_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..100 {
            add(&mut store, &format!("Resumed.{i}.mkv"));
        }
        let dir = tmp.path().join("v");
        let index = SearchIndex::open(&dir).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        let before = index.high_water().unwrap().1;
        // Not a multiple of the cadence: the last 25 are uncommitted when
        // the catch-up returns.
        log_entries(&store, 100, 1_025);
        let head = store.reindex_head().unwrap();
        swap_catch_up(&mut w, &mut store, 10, 50, FAR, &|| false).unwrap();
        assert!(w.pending() > 0, "something to lose");
        // The crash: no final commit, the writer dropped.
        drop(w);
        drop(index);
        let index = SearchIndex::open(&dir).unwrap();
        let (_, seq) = index.high_water().unwrap();
        assert!(
            seq > before && seq < head && seq >= head - 70,
            "kept {before} -> {seq} of {head}"
        );
        let mut w = index.writer(HEAP).unwrap();
        let c = w.catch_up_counted(&mut store, 1000).unwrap();
        assert_eq!(c.replayed as i64, head - seq, "only what the crash lost");
        assert!(w.reached(100, head));
        w.commit().unwrap();
        assert_eq!(found(&index, "resumed"), 100);
    }

    /// A stop asked for during the swap's catch-up ends it after a
    /// commit, so a shutdown never waits for a long log to drain.
    #[test]
    fn a_stop_ends_the_swaps_catch_up_after_a_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..100 {
            add(&mut store, &format!("Stopped.{i}.mkv"));
        }
        let dir = tmp.path().join("v");
        let index = SearchIndex::open(&dir).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 1000).unwrap() > 0 {}
        w.commit().unwrap();
        log_entries(&store, 100, 1_000);
        let head = store.reindex_head().unwrap();
        assert_eq!(
            swap_catch_up(&mut w, &mut store, 10, 50, FAR, &|| true).unwrap(),
            None
        );
        assert_eq!(w.pending(), 0, "it stopped right after a commit");
        drop(w);
        let (_, seq) = index.high_water().unwrap();
        assert!(seq < head, "stopped early: {seq} of {head}");
    }

    /// X-rebuild-swap-mem: entries logged after the build's snapshot (an
    /// enrichment pass logs one a torrent while the build runs) are
    /// followed by the build, not left to the swap, so the swap starts at
    /// most a commit's worth behind. The build here is a resumed one that
    /// already has every torrent, so its snapshot is reached at once: what
    /// the log takes after it is all that's left.
    #[test]
    fn the_build_follows_the_log_past_its_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..300 {
            add(&mut writer, &format!("Followed.{i}.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        {
            let mut build = Rebuild::open(&root, new, HEAP).unwrap();
            while !build.step(&mut writer, 1000).unwrap().is_empty() {}
            build.commit().unwrap();
        }
        let hold = Arc::new(AtomicBool::new(true));
        let seen = Arc::new(Mutex::new(None));
        let config = ServingConfig {
            hold_before_start: Some(hold.clone()),
            swap_seen: Some(seen.clone()),
            ..quick(new)
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        // After the snapshot, before the first step: 600 entries, six
        // times a commit's worth (`quick`: 100).
        log_entries(&writer, 300, 600);
        hold.store(false, Ordering::Relaxed);
        wait_for("the swap", || !serving.rebuilding());
        let (left, most) = lock(&seen).unwrap();
        assert!(left <= 100, "the swap was left {left}");
        assert!(most <= 100 + 2 * 50, "{most}");
        assert_eq!(found(&serving.index(), "followed"), 300);
        serving.shutdown().unwrap();
    }

    /// Entries logged once the build has stopped following are the swap's:
    /// its catch-up, committing as it goes, takes them within the bound.
    #[test]
    fn a_log_growing_at_the_finish_is_left_to_the_bounded_swap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..200 {
            add(&mut writer, &format!("Chased.{i}.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        let finish = Arc::new(AtomicBool::new(true));
        let reached = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(None));
        let config = ServingConfig {
            hold_before_finish: Some(finish.clone()),
            finish_reached: Some(reached.clone()),
            swap_seen: Some(seen.clone()),
            ..quick(new)
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        // The build has stopped following and waits to finish: now the log
        // grows by 2,000, all of it the swap's.
        wait_for("the build to reach its finish", || {
            reached.load(Ordering::SeqCst)
        });
        log_entries(&writer, 200, 2_000);
        finish.store(false, Ordering::Relaxed);
        wait_for("the swap", || !serving.rebuilding());
        let (_, most) = lock(&seen).unwrap();
        assert!(most <= 100 + 2 * 50, "the swap held {most} uncommitted");
        assert_eq!(found(&serving.index(), "chased"), 200);
        serving.shutdown().unwrap();
    }

    /// Builds 300 torrents' index, then has the follow loop see `grow(n)`
    /// new log entries in its round n (none past round ten, so a broken
    /// rule ends rather than hangs). Each round's growth stays above the
    /// follow threshold (100) but small: every 100 replayed is a commit,
    /// slow on Windows. Checks the swap took the rest, with
    /// its catch-up bounded, and returns the rounds followed.
    fn follow_rounds(grow: fn(i64) -> i64) -> usize {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..300 {
            add(&mut writer, &format!("Outgrown.{i}.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        {
            let mut build = Rebuild::open(&root, new, HEAP).unwrap();
            while !build.step(&mut writer, 1000).unwrap().is_empty() {}
            build.commit().unwrap();
        }
        let writer = Arc::new(Mutex::new(writer));
        let rounds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook: FollowHook = {
            let (writer, rounds) = (writer.clone(), rounds.clone());
            FollowHook(Arc::new(move || {
                let n = rounds.fetch_add(1, Ordering::SeqCst) as i64 + 1;
                if n <= 10 {
                    log_entries(&lock(&writer), 300, grow(n));
                }
            }))
        };
        let seen = Arc::new(Mutex::new(None));
        let config = ServingConfig {
            follow_hook: Some(hook),
            swap_seen: Some(seen.clone()),
            ..quick(new)
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        wait_for("the swap", || !serving.rebuilding());
        let (left, most) = lock(&seen).unwrap();
        assert!(left > 100, "the swap took the rest: {left}");
        assert!(most <= 100 + 2 * 50, "{most}");
        assert_eq!(found(&serving.index(), "outgrown"), 300);
        serving.shutdown().unwrap();
        rounds.load(Ordering::SeqCst)
    }

    /// A log that outgrows the build round after round isn't chased
    /// forever: after `FOLLOW_PATIENCE` rounds in a row without a new low
    /// in what's left, the build stops following, and the bounded swap
    /// takes the rest. Here each round logs more than the last.
    #[test]
    fn a_log_outgrowing_the_build_is_followed_only_so_long() {
        // One round that set a low (the first), then FOLLOW_PATIENCE that
        // didn't.
        assert_eq!(
            follow_rounds(|n| 150 * n),
            1 + FOLLOW_PATIENCE as usize,
            "followed for too long, or not at all"
        );
    }

    #[test]
    fn an_oscillating_log_is_followed_only_so_long() {
        // 200, 199, 200, 199, ...: two new lows, then FOLLOW_PATIENCE
        // rounds at or above the lowest. Measured against the round
        // before, it would never end (only the test's ten-round cap would).
        assert_eq!(
            follow_rounds(|n| if n % 2 == 1 { 200 } else { 199 }),
            2 + FOLLOW_PATIENCE as usize,
            "followed for too long, or not at all"
        );
    }

    /// X-rebuild-scale-cpu: the merge threads each writer is set up with,
    /// as it records them: `writer` gives tantivy's four, `writer_merging`
    /// at least one, and a build's writer `BUILD_MERGE_THREADS` (the
    /// swap's catch-up writer is set up by the same call). That tantivy
    /// then runs that many is its own contract (`num_merge_threads`).
    #[test]
    fn the_rebuilds_writers_merge_one_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let live = SearchIndex::open(&tmp.path().join("live")).unwrap();
        let w = live.writer(HEAP).unwrap();
        assert_eq!(
            w.merge_threads(),
            (crate::MERGE_THREADS, crate::MERGE_THREADS)
        );
        drop(w);
        // At least one, whatever it's asked for.
        let w = live.writer_merging(HEAP, 0).unwrap();
        assert_eq!(w.merge_threads(), (1, 1));
        drop(w);
        let build = Rebuild::open(&tmp.path().join("root"), IndexVersion::CURRENT, HEAP).unwrap();
        assert_eq!(
            build.indexer.merge_threads(),
            (crate::BUILD_MERGE_THREADS, crate::BUILD_MERGE_THREADS)
        );
        assert_eq!(crate::BUILD_MERGE_THREADS, 1);
    }

    /// A test's own searches, apart from the process's (other tests search
    /// in parallel).
    fn own_searches() -> &'static crate::searching::Gauge {
        Box::leak(Box::new(crate::searching::Gauge::new()))
    }

    /// X-rebuild-scale-cpu: while a search runs, each rebuild step first
    /// waits `rebuild_yield` for it.
    #[test]
    fn the_rebuild_waits_for_a_running_search() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..100 {
            add(&mut writer, &format!("Show.{i}.1080p.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        let searches = own_searches();
        let running = searches.start();
        let yield_for = Duration::from_millis(40);
        let mut config = quick(new);
        // Ten steps of ten torrents.
        config.live.batch = 10;
        config.rebuild_yield = yield_for;
        config.searches = searches;
        let start = Instant::now();
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        wait_for("the swap", || !serving.rebuilding());
        let took = start.elapsed();
        assert!(took >= yield_for * 10, "it didn't wait: {took:?}");
        assert_eq!(found(&serving.index(), "show"), 100);
        drop(running);
        serving.shutdown().unwrap();
    }

    /// X-rebuild-scale-cpu: with no search running, no step waits, however
    /// long `rebuild_yield` is.
    #[test]
    fn the_rebuild_never_waits_with_no_search_running() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..100 {
            add(&mut writer, &format!("Show.{i}.1080p.mkv"));
        }
        let (_, new) = exact_old(&root, &mut writer);
        let mut config = quick(new);
        config.live.batch = 10;
        // Ten steps that each waited this long would take 100 minutes,
        // past `wait_for`'s deadline.
        config.rebuild_yield = Duration::from_secs(600);
        config.searches = own_searches();
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        wait_for("the swap", || !serving.rebuilding());
        assert_eq!(found(&serving.index(), "show"), 100);
        serving.shutdown().unwrap();
    }

    /// X-rebuild-scale-cpu (goal 3): with no lease and no query holding
    /// it, the old index is deleted soon after the swap, not at the lease
    /// limit (an hour) plus its slack.
    #[test]
    fn with_nothing_holding_it_the_old_index_goes_right_after_the_swap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..50 {
            add(&mut writer, &format!("Show.{i}.1080p.mkv"));
        }
        let (old, new) = exact_old(&root, &mut writer);
        let config = quick(new);
        assert!(config.leases.max_age >= Duration::from_secs(3600));
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        let old_dir = root.join(old.dir_name());
        assert!(old_dir.exists());
        wait_for("the swap", || !serving.rebuilding());
        // `wait_for`'s deadline (60 s) is far inside the lease limit.
        wait_for("the old index to be deleted", || !old_dir.exists());
        assert!(root.join(new.dir_name()).exists());
        assert_eq!(found(&serving.index(), "show"), 50);
        serving.shutdown().unwrap();
    }
}
