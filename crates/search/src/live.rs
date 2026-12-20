//! Near-real-time indexing (architecture §8): one thread follows the
//! store through its own read-only connection, adds new torrents and
//! commits every couple of seconds or few thousand documents, so a new
//! torrent is searchable within the 5 s budget (§3).

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lodestar_store::Store;
use lodestar_store::reindex_prune::{self, ReindexReaders};

use crate::index::{CatchUp, Result, SearchIndex};
use crate::suggest::Titles;

#[derive(Debug, Clone)]
pub struct LiveConfig {
    /// Writer heap (§8: 256 MB).
    pub heap_bytes: usize,
    /// How often to look for new torrents when idle.
    pub poll: Duration,
    /// Commit at least this often while documents are pending...
    pub commit_every: Duration,
    /// ...or once this many are pending.
    pub commit_docs: usize,
    /// Torrents read from the store per step.
    pub batch: usize,
    /// Tests only: while above zero, a commit fails before it's written
    /// (counting down).
    #[cfg(test)]
    pub(crate) fail_commits: Option<Arc<AtomicU64>>,
    /// Tests only: the same, once the commit is on disk, as when the
    /// reader's reload fails.
    #[cfg(test)]
    pub(crate) fail_after_commits: Option<Arc<AtomicU64>>,
    /// Tests only: the purge pass's interval in place of [`PURGE_EVERY`].
    #[cfg(test)]
    pub(crate) purge_every: Option<Duration>,
}

impl LiveConfig {
    /// The purge pass's interval: [`PURGE_EVERY`].
    fn purge_every(&self) -> Duration {
        #[cfg(test)]
        if let Some(every) = self.purge_every {
            return every;
        }
        PURGE_EVERY
    }
}

impl Default for LiveConfig {
    fn default() -> Self {
        LiveConfig {
            heap_bytes: 256 << 20,
            poll: Duration::from_millis(500),
            commit_every: Duration::from_secs(2),
            commit_docs: 5000,
            batch: 1000,
            #[cfg(test)]
            fail_commits: None,
            #[cfg(test)]
            fail_after_commits: None,
            #[cfg(test)]
            purge_every: None,
        }
    }
}

/// The purge pass, which rewrites segments without their deleted
/// documents ([`crate::Indexer::purge_deleted_if_due`]), runs at most this
/// often: after a commit, or while the indexer is idle with nothing
/// pending. The first chance after a start runs it.
pub const PURGE_EVERY: Duration = Duration::from_secs(3600);

/// An error waits at least the poll interval before the indexer retries,
/// doubling up to this.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Counters for metrics and the status page.
#[derive(Debug, Default)]
pub struct IndexStats {
    /// Documents added or replaced since start, counted as they're
    /// committed (so once, even when an error makes them read twice).
    pub indexed: AtomicU64,
    /// The highest id searchable.
    pub watermark: AtomicI64,
    pub commits: AtomicU64,
    /// Errors reading the store or committing; the indexer retries each.
    pub errors: AtomicU64,
    /// The latest of them, as text.
    pub last_error: std::sync::Mutex<Option<String>>,
    /// Unix seconds of the last commit.
    pub last_commit: AtomicU64,
    /// X-index-watermark-guard: `reindex_log` and what holds its floor, as
    /// the live indexer last read them (after each prune batch); `None`
    /// until it has.
    pub reindex_log: std::sync::Mutex<Option<reindex_prune::LogStatus>>,
}

/// What a live indexer reports after each commit that made new torrents
/// searchable (B4): the SSE hub turns it into the `torrents` event and
/// the "N new" banner (§10.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Committed {
    /// Torrents new to the index in this commit. Re-indexed ones
    /// (`reindex_log`) aren't counted.
    pub docs_added: u64,
    /// How many of `docs_added` are Adult: indexed with `type:adult`,
    /// the term that hides them while "Show adult content" is off
    /// (§20.9), so whoever announces them can leave them out.
    pub adult_added: u64,
    /// The highest torrent id searchable after it.
    pub max_torrent_id: i64,
    /// Unix seconds.
    pub at: u64,
}

type Sink = Arc<dyn Fn(Committed) + Send + Sync>;

/// Where live indexers report their commits. [`Serving`](crate::Serving)
/// keeps one in its shared state and hands it to every live indexer it
/// starts (at open, at a swap, after a failed swap), so a sink set once
/// outlives an index swap. A rebuild's own commits never report.
///
/// The sink runs on the indexer's thread, after the commit, and must
/// not block: hand the value off and return. With no sink set, a commit
/// reports nothing.
///
/// It has two slots: the one [`CommitHook::set`] replaces (the SSE hub's)
/// and any number [`CommitHook::add`] appends (Insights' searchable-time
/// recorder, B11a), which `set` and `clear` leave alone.
#[derive(Default)]
pub struct CommitHook {
    sink: RwLock<Option<Sink>>,
    extra: RwLock<Vec<Sink>>,
}

impl std::fmt::Debug for CommitHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = self
            .sink
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        let extra = self
            .extra
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("CommitHook")
            .field("set", &set)
            .field("extra", &extra)
            .finish()
    }
}

impl CommitHook {
    /// Reports every later commit to `sink`, replacing any earlier one.
    pub fn set(&self, sink: impl Fn(Committed) + Send + Sync + 'static) {
        *self.sink.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(sink));
    }

    /// Stops reporting to the sink [`CommitHook::set`] gave. Sinks
    /// [`CommitHook::add`] gave keep theirs.
    pub fn clear(&self) {
        *self.sink.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Also reports every later commit to `sink`, beside the one `set`
    /// gave, for as long as the hook lives. The same rule applies: it
    /// runs on the indexer's thread and must not block.
    pub fn add(&self, sink: impl Fn(Committed) + Send + Sync + 'static) {
        self.extra
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::new(sink));
    }

    /// Hands `c` to every sink. The locks are held only to clone the
    /// sinks, never while they run.
    pub(crate) fn publish(&self, c: Committed) {
        let sink = self
            .sink
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let extra = self
            .extra
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for sink in sink.iter().chain(&extra) {
            sink(c);
        }
    }
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Debug)]
pub struct LiveIndexer {
    stop: Arc<AtomicBool>,
    /// Set by [`LiveIndexer::stop_and_finish`]: the thread waits for its
    /// writer's merges before it ends.
    finish: Arc<AtomicBool>,
    stats: Arc<IndexStats>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl LiveIndexer {
    /// Starts following `store` (a reader connection) into `index`.
    pub fn spawn(index: SearchIndex, store: Store, config: LiveConfig) -> Result<LiveIndexer> {
        LiveIndexer::spawn_with_stats(index, store, config, Arc::default(), Arc::default())
    }

    /// The same, counting into `stats` and reporting commits to `hook`,
    /// which outlive this indexer: the serving handle keeps one of each
    /// across an index swap.
    pub fn spawn_with_stats(
        index: SearchIndex,
        mut store: Store,
        config: LiveConfig,
        stats: Arc<IndexStats>,
        hook: Arc<CommitHook>,
    ) -> Result<LiveIndexer> {
        // X-index-enospc-recover: a cut-short commit's file that can't be
        // cleared yet at the first open (the disk still full, say) is
        // retried below like any later error, so the start doesn't fail
        // on it; any other error does.
        let (indexer, initial) = match index.writer(config.heap_bytes) {
            Ok(w) => (Some(w), None),
            Err(e @ crate::index::Error::Unfinished(_)) => (None, Some(e)),
            Err(e) => return Err(e),
        };
        let watermark = match &indexer {
            Some(w) => w.last_id(),
            None => index.watermark()?,
        };
        // B7: the title FST follows this store, rebuilt off this thread.
        let titles = index.titles().clone();
        if let Some(path) = store.connection().path().filter(|p| !p.is_empty()) {
            titles.follow(path.into());
        }
        // X-reindex-log-prune: this index's committed `reindex_log`
        // watermark, recorded after each commit, and the prune below every
        // reader's, on a write connection of its own. Without one (an
        // in-memory store, a file it can't write) nothing is recorded or
        // pruned, and indexing carries on as before.
        let readers = store
            .connection()
            .path()
            .filter(|p| !p.is_empty())
            .and_then(|p| match ReindexReaders::open(p) {
                Ok(r) => Some(r),
                Err(e) => {
                    lodestar_log::log_event!(
                        crate::log_events::INDEXER_RETRY,
                        backoff_ms = 0u64,
                        error = crate::log_events::error(&e.into())
                    );
                    None
                }
            });
        let mut recorder = Recorder::new(readers);
        let stop = Arc::new(AtomicBool::new(false));
        let finish = Arc::new(AtomicBool::new(false));
        stats.watermark.store(watermark, Ordering::Relaxed);
        let (s, st, fin) = (stop.clone(), stats.clone(), finish.clone());
        let thread = std::thread::Builder::new()
            .name("indexer".into())
            .spawn(move || {
                // The highest id reported to the hook: a commit that got
                // to disk but failed after (a reader reload, say) reported
                // nothing, so a reopened writer reports the gap.
                let mut reported = watermark;
                let (mut first, mut initial) = (indexer, initial);
                let mut backoff = config.poll;
                loop {
                    // After an error, a fresh writer resumes from the
                    // committed watermarks, as after a crash: work since
                    // the last commit is read from the store again, so
                    // nothing is skipped or reported twice.
                    let opened = match (initial.take(), first.take()) {
                        (Some(e), _) => Err(e),
                        (None, Some(w)) => Ok(w),
                        (None, None) => index.writer(config.heap_bytes).and_then(|w| {
                            index.refresh()?;
                            report_gap(&index, &store, (&st, &hook), &mut reported, w.last_id());
                            Ok(w)
                        }),
                    };
                    let result = opened.and_then(|mut indexer| {
                        st.watermark.store(indexer.last_id(), Ordering::Relaxed);
                        follow(
                            &mut indexer,
                            &mut store,
                            &config,
                            (&st, &hook, &titles),
                            &s,
                            (&mut backoff, &mut reported),
                            &mut recorder,
                        )?;
                        // Dropped, the writer leaves a merge under way
                        // running, still writing in the index folder
                        // (X-bench-scratch-race).
                        // `follow` ended on reading the stop, which `end`
                        // stored with Release after the finish flag.
                        std::sync::atomic::fence(Ordering::Acquire);
                        if fin.load(Ordering::Relaxed) {
                            indexer.finish()?;
                        }
                        Ok(())
                    });
                    let Err(e) = result else { return Ok(()) };
                    // Counted and logged every time; the indexer never
                    // stops on an error, only when told to.
                    st.errors.fetch_add(1, Ordering::Relaxed);
                    *st.last_error.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(e.to_string());
                    lodestar_log::log_event!(
                        crate::log_events::INDEXER_RETRY,
                        backoff_ms = backoff.as_millis() as u64,
                        error = crate::log_events::error(&e)
                    );
                    if !pause(&s, backoff) {
                        // Stopping: what failed (the last commit, say) is
                        // what `stop` reports.
                        return Err(e);
                    }
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            })
            .map_err(crate::index::Error::Io)?;
        Ok(LiveIndexer {
            stop,
            finish,
            stats,
            thread: Some(thread),
        })
    }

    pub fn stats(&self) -> Arc<IndexStats> {
        self.stats.clone()
    }

    /// Commits what's pending and stops. A merge under way keeps running
    /// and ends on its own: a stop doesn't wait for it, so a large one
    /// can't hold a server's stop past its grace, and the next open
    /// collects what it leaves.
    pub fn stop(self) -> Result<()> {
        self.end(false)
    }

    /// [`LiveIndexer::stop`], then waits for the writer's merges, so
    /// nothing writes in the index folder after it returns (a tool about
    /// to remove the folder; X-bench-scratch-race). The server uses
    /// [`LiveIndexer::stop`].
    pub fn stop_and_finish(self) -> Result<()> {
        self.end(true)
    }

    fn end(mut self, finish: bool) -> Result<()> {
        self.finish.store(finish, Ordering::Relaxed);
        self.stop.store(true, Ordering::Release);
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            Some(Err(_)) => Err(crate::index::Error::Corrupt("indexer thread panicked")),
            None => Ok(()),
        }
    }
}

/// Follows the store into `indexer` until stopped, committing what's
/// pending at the end. Returns the first error, from the store or the
/// index, leaving the retry to the caller. A commit, or catching up with
/// nothing pending, resets `backoff`; a commit moves `reported` on.
fn follow(
    indexer: &mut crate::Indexer,
    store: &mut Store,
    config: &LiveConfig,
    (st, hook, titles): (&IndexStats, &CommitHook, &Arc<Titles>),
    stop: &AtomicBool,
    (backoff, reported): (&mut Duration, &mut i64),
    recorder: &mut Recorder,
) -> Result<()> {
    let mut since = Instant::now();
    let mut pending = Pending::default();
    // A commit makes a prune due; it runs once caught up, a batch per
    // idle poll, until nothing at or below the floor is left.
    let mut prune_due = true;
    // When the gauges last read the log: refreshed after every prune
    // attempt, and at least every `STATUS_EVERY` while idle, so a floor
    // that's stuck (a prune that deletes nothing) still shows.
    let mut published: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let step = indexer.catch_up_counted(store, config.batch)?;
        titles.set_behind(backlog(&step, config.batch));
        let CatchUp {
            added,
            adult_added: adult,
            replayed,
            covered,
            backfilled,
            passed,
        } = step;
        let replayed = replayed + backfilled;
        pending.added += added as u64;
        pending.adult += adult as u64;
        // A covered entry rewrote no document (X-reindex-dedupe).
        pending.indexed += (added + replayed - covered) as u64;
        let due = indexer.pending() >= config.commit_docs
            || (indexer.pending() > 0 && since.elapsed() >= config.commit_every);
        if due {
            commit(indexer, &mut pending, config, st, hook)?;
            titles.committed();
            // After the titles hear of the commit: a record that waits on
            // the store's writer mustn't open a window in which the commit
            // is counted but its title build not yet asked for.
            recorder.committed(indexer.reindex_seq());
            prune_due = true;
            (*backoff, *reported) = (config.poll, indexer.last_id());
            since = Instant::now();
        }
        // Ids only passed by (unreadable rows, say) are progress too: the
        // next batch follows at once.
        if added + replayed + passed == 0 {
            // Caught up with nothing pending: an error hours from now
            // starts its backoff afresh.
            if indexer.pending() == 0 {
                *backoff = config.poll;
                idle(indexer, config);
                // A record the store's writer refused is owed: tried again
                // here, with no new commit to carry it. Once it lands, the
                // floor may have moved, so a prune is due again.
                if recorder.flush() {
                    prune_due = true;
                }
                // A prune put off for a busy store waits for its retry.
                let mut pruned = false;
                if prune_due && let Some(due) = recorder.prune() {
                    (prune_due, pruned) = (due, true);
                }
                if pruned || published.is_none_or(|t| t.elapsed() >= STATUS_EVERY) {
                    recorder.publish(st);
                    published = Some(Instant::now());
                }
            }
            std::thread::sleep(config.poll);
        }
    }
    // Stopping (a swap or shutdown): this index's titles no longer
    // follow the store.
    titles.unfollow();
    if indexer.pending() > 0 {
        commit(indexer, &mut pending, config, st, hook)?;
        recorder.committed(indexer.reindex_seq());
        *reported = indexer.last_id();
    }
    Ok(())
}

/// How often, at least, the idle indexer refreshes the reindex log's
/// gauges (X-index-watermark-guard).
const STATUS_EVERY: Duration = Duration::from_secs(60);

/// `reindex_log` entries pruned per idle poll.
pub(crate) const PRUNE_BATCH: usize = 10_000;

/// How long the store's writer may hold off the live index's `reindex_log`
/// record, or its prune, before that's logged as a failed step: the
/// store's own busy timeout, which every other store connection waits
/// (X-indexer-start-retry). Each try still waits at most
/// [`reindex_prune::BUSY`], so indexing never waits on the writer: a
/// refused record is owed and tried again at the next commit or idle
/// poll, and a refused prune at the next idle poll.
///
/// For the record, the time counts from its first refusal until it lands,
/// over however many commits; for the prune, from its first refusal since
/// the last commit made it due. A failure is logged at most once per this
/// interval while it lasts.
pub const RECORD_PATIENCE: Duration = Duration::from_secs(5);

/// While a record or a prune is being refused, an idle poll tries it
/// again at most this often.
const RETRY_EVERY: Duration = Duration::from_secs(1);

/// The live index's `reindex_log` bookkeeping (X-reindex-log-prune): its
/// committed watermark as the live reader's, and the prune below every
/// reader's, on the write connection [`ReindexReaders`] opens. Without
/// one, it does nothing.
///
/// A record that's never written is safe (the older, lower value holds
/// the floor lower), and so is a prune that's put off. So a store that's
/// only busy, as when start-up work holds its writer (the 50M gate's 2 to
/// 4 lines in each start's first 30 s), isn't a failed step until it has
/// lasted [`RECORD_PATIENCE`]; any other error is one at once. Each is
/// still tried again.
struct Recorder {
    readers: Option<ReindexReaders>,
    /// The committed watermark not yet recorded.
    owed: Option<i64>,
    record: Refusals,
    prune: Refusals,
}

impl Recorder {
    fn new(readers: Option<ReindexReaders>) -> Recorder {
        Recorder {
            readers,
            owed: None,
            record: Refusals::default(),
            prune: Refusals::default(),
        }
    }

    /// Records `seq`, which the index has just committed, as the live
    /// reader's watermark. The commit makes the prune due afresh.
    fn committed(&mut self, seq: i64) {
        if self.readers.is_some() {
            self.owed = Some(seq);
            self.prune = Refusals::default();
            let _ = self.try_record();
        }
    }

    /// At an idle poll: tries an owed record again, if a retry is due.
    /// Whether it was written.
    fn flush(&mut self) -> bool {
        self.record.retry_due(Instant::now()) && self.try_record()
    }

    /// Tries the owed record, if there is one. Whether it was written.
    fn try_record(&mut self) -> bool {
        let (Some(r), Some(seq)) = (&self.readers, self.owed) else {
            return false;
        };
        match r.set(reindex_prune::LIVE, seq) {
            Ok(()) => {
                self.owed = None;
                self.record = Refusals::default();
                true
            }
            Err(e) => {
                self.record.refused(&e, Instant::now());
                false
            }
        }
    }

    /// One batch of the prune; whether another is due: a full batch went,
    /// or a busy store put it off (tried again at an idle poll, at most
    /// every [`RETRY_EVERY`]). Any other failure leaves the prune to the
    /// next commit. `None` when it wasn't tried: a retry isn't due yet.
    fn prune(&mut self) -> Option<bool> {
        let Some(r) = &self.readers else {
            return Some(false);
        };
        if !self.prune.retry_due(Instant::now()) {
            return None;
        }
        Some(match r.prune(PRUNE_BATCH) {
            Ok(n) => {
                self.prune = Refusals::default();
                n == PRUNE_BATCH
            }
            Err(e) => {
                self.prune.refused(&e, Instant::now());
                e.is_busy()
            }
        })
    }

    /// Publishes the log's status for the gauges. A read that fails keeps
    /// the last one: the gauges are best effort.
    fn publish(&self, st: &IndexStats) {
        if let Some(status) = self.readers.as_ref().and_then(|r| r.status().ok()) {
            *st.reindex_log.lock().unwrap_or_else(|e| e.into_inner()) = Some(status);
        }
    }
}

/// A run of refusals of one write (the record, or the prune), reset when
/// it succeeds.
#[derive(Debug, Default, Clone, Copy)]
struct Refusals {
    /// When the store started refusing it as busy, in an unbroken run.
    busy_since: Option<Instant>,
    /// When a refusal was last logged.
    logged: Option<Instant>,
    /// When it was last refused.
    refused: Option<Instant>,
}

impl Refusals {
    /// Notes a refusal at `now`, and logs it as an indexer step that's
    /// tried again (`backoff_ms` 0: indexing doesn't wait) when
    /// [`Refusals::note`] says so.
    fn refused(&mut self, e: &lodestar_store::Error, now: Instant) {
        if self.note(e.is_busy(), now) {
            lodestar_log::log_event!(
                crate::log_events::INDEXER_RETRY,
                backoff_ms = 0u64,
                error = crate::log_events::store_error(e)
            );
        }
    }

    /// Notes a refusal at `now`; whether to log it. A busy store only
    /// once it has refused for [`RECORD_PATIENCE`]; any other error at
    /// once. Either at most once per [`RECORD_PATIENCE`].
    fn note(&mut self, busy: bool, now: Instant) -> bool {
        self.refused = Some(now);
        if busy {
            let since = *self.busy_since.get_or_insert(now);
            if now.duration_since(since) < RECORD_PATIENCE {
                return false;
            }
        } else {
            self.busy_since = None;
        }
        let due = self
            .logged
            .is_none_or(|t| now.duration_since(t) >= RECORD_PATIENCE);
        if due {
            self.logged = Some(now);
        }
        due
    }

    /// Whether to try again at `now`: at once unless it was refused less
    /// than [`RETRY_EVERY`] ago.
    fn retry_due(&self, now: Instant) -> bool {
        self.refused
            .is_none_or(|t| now.duration_since(t) >= RETRY_EVERY)
    }
}

/// Whether a catch-up step says more is waiting (an import's drain): a
/// full step of new or changed torrents. Title builds wait until a step
/// comes back short. A population backfill fills every step while its
/// walk lasts, so it isn't counted and never holds titles back.
fn backlog(step: &CatchUp, batch: usize) -> bool {
    step.added + step.replayed >= batch
}

/// What's been read since the last commit, for the counters and the hook.
#[derive(Default)]
struct Pending {
    /// Torrents new to the index, and how many of them are Adult.
    added: u64,
    adult: u64,
    /// Those plus the re-indexed ones.
    indexed: u64,
}

/// Idle with everything committed: a due purge pass doesn't wait for the
/// next commit. Until the interval has passed this returns at once.
fn idle(indexer: &mut crate::Indexer, config: &LiveConfig) -> usize {
    indexer.purge_deleted_if_due(config.purge_every())
}

fn commit(
    indexer: &mut crate::Indexer,
    pending: &mut Pending,
    config: &LiveConfig,
    st: &IndexStats,
    hook: &CommitHook,
) -> Result<()> {
    #[cfg(test)]
    let fail = |n: &Option<Arc<AtomicU64>>| {
        // Only the indexer thread counts down; the test only sets it.
        n.as_ref().is_some_and(|n| {
            let left = n.load(Ordering::Relaxed);
            left > 0 && {
                n.store(left - 1, Ordering::Relaxed);
                true
            }
        })
    };
    #[cfg(test)]
    if fail(&config.fail_commits) {
        return Err(crate::index::Error::Corrupt("test: the commit failed"));
    }
    indexer.commit()?;
    #[cfg(test)]
    if fail(&config.fail_after_commits) {
        return Err(crate::index::Error::Corrupt(
            "test: failed after the commit",
        ));
    }
    // Scheduled in the background: the commit doesn't wait for it.
    indexer.purge_deleted_if_due(config.purge_every());
    let Pending {
        added,
        adult,
        indexed,
    } = std::mem::take(pending);
    st.indexed.fetch_add(indexed, Ordering::Relaxed);
    st.watermark.store(indexer.last_id(), Ordering::Relaxed);
    st.commits.fetch_add(1, Ordering::Relaxed);
    let now = unix_now();
    st.last_commit.store(now, Ordering::Relaxed);
    if added > 0 {
        hook.publish(Committed {
            docs_added: added,
            adult_added: adult,
            max_torrent_id: indexer.last_id(),
            at: now,
        });
    }
    Ok(())
}

/// Reports torrents a commit wrote but never reported, because it failed
/// after reaching the disk: those in `(reported, last]`, counted as the
/// swap counts them, and counts them in [`IndexStats::indexed`]. A count
/// that fails only leaves them unannounced.
fn report_gap(
    index: &SearchIndex,
    store: &Store,
    (st, hook): (&IndexStats, &CommitHook),
    reported: &mut i64,
    last: i64,
) {
    if last <= *reported {
        return;
    }
    let counted = crate::rebuild::stored_between(store, *reported, last)
        .and_then(|n| Ok((n, index.adult_between(*reported, last)?)));
    match counted {
        Ok((docs_added, adult_added)) if docs_added > 0 => {
            st.indexed.fetch_add(docs_added, Ordering::Relaxed);
            hook.publish(Committed {
                docs_added,
                adult_added,
                max_torrent_id: last,
                at: unix_now(),
            });
        }
        Ok(_) => {}
        Err(e) => lodestar_log::log_event!(
            crate::log_events::INDEXER_COUNT_FAILED,
            error = crate::log_events::error(&e)
        ),
    }
    *reported = last;
}

/// Sleeps up to `d`, waking early when stopping. Returns whether to go on.
fn pause(stop: &AtomicBool, d: Duration) -> bool {
    let step = Duration::from_millis(20);
    let mut left = d;
    while !left.is_zero() && !stop.load(Ordering::Relaxed) {
        let s = left.min(step);
        std::thread::sleep(s);
        left -= s;
    }
    !stop.load(Ordering::Relaxed)
}

impl Drop for LiveIndexer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU8;

    use lodestar_store::StoreConfig;

    use super::*;
    use crate::{IndexVersion, Serving, ServingConfig};

    const HEAP: usize = 15 << 20;

    /// An index of ten torrents with the third removed from the store and
    /// its delete applied, not committed: the writer and the index.
    fn removed_one() -> (crate::Indexer, SearchIndex) {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        for i in 0..10 {
            add(&mut store, &format!("Purge.{i}.mkv"));
        }
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        let gone = store.torrent(3).unwrap().unwrap().info_hash.0;
        store.delete_torrents(&[gone]).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        (w, index)
    }

    /// The torrent index's deleted documents, once merges are done.
    fn deleted_after(w: crate::Indexer, index: &SearchIndex) -> u32 {
        w.finish().unwrap();
        let (raw, _) = index.raw();
        raw.searchable_segment_metas()
            .unwrap()
            .iter()
            .map(|m| m.num_deleted_docs())
            .sum()
    }

    /// X-indexer-start-retry: a busy store is logged only once it has
    /// refused for the patience, any other error at once, and either at
    /// most once per patience while it lasts.
    #[test]
    fn refusals_are_logged_after_the_patience_and_at_most_once_per_it() {
        use super::{RECORD_PATIENCE as P, Refusals};
        let t0 = Instant::now();
        let at = |d: Duration| t0 + d;
        let ms = Duration::from_millis;

        let mut busy = Refusals::default();
        assert!(!busy.note(true, t0), "the first refusal");
        assert!(!busy.note(true, at(P - ms(1))), "within the patience");
        assert!(busy.note(true, at(P)), "at the patience");
        assert!(!busy.note(true, at(P + ms(10))), "logged just now");
        assert!(!busy.note(true, at(P * 2 - ms(1))));
        assert!(busy.note(true, at(P * 2)), "once per patience");

        let mut other = Refusals::default();
        assert!(other.note(false, t0), "any other error at once");
        assert!(!other.note(false, at(ms(500))), "not at every poll");
        assert!(other.note(false, at(P)));
        // A busy run after it starts its own patience.
        assert!(!other.note(true, at(P + ms(1))));
        assert!(!other.note(true, at(P * 2)), "busy for under the patience");
        assert!(other.note(true, at(P * 2 + ms(1))));

        // Retries wait `RETRY_EVERY` after a refusal; none before one.
        assert!(Refusals::default().retry_due(t0));
        let mut r = Refusals::default();
        r.note(true, t0);
        assert!(!r.retry_due(at(super::RETRY_EVERY - ms(1))));
        assert!(r.retry_due(at(super::RETRY_EVERY)));
    }

    fn purging(every: Duration) -> LiveConfig {
        LiveConfig {
            purge_every: Some(every),
            ..LiveConfig::default()
        }
    }

    /// A commit runs a due purge pass: the removed torrent's segment is
    /// rewritten without it.
    #[test]
    fn a_commit_runs_a_due_purge_pass() {
        let (mut w, index) = removed_one();
        let (st, hook) = (IndexStats::default(), CommitHook::default());
        let mut pending = Pending::default();
        commit(&mut w, &mut pending, &purging(Duration::ZERO), &st, &hook).unwrap();
        assert_eq!(deleted_after(w, &index), 0);
    }

    /// Idle with nothing pending, a due purge pass runs too; before its
    /// interval nothing does.
    #[test]
    fn an_idle_indexer_runs_a_due_purge_pass() {
        let (mut w, index) = removed_one();
        let (st, hook) = (IndexStats::default(), CommitHook::default());
        let hour = purging(Duration::from_secs(3600));
        commit(&mut w, &mut Pending::default(), &hour, &st, &hook).unwrap();
        assert_eq!(idle(&mut w, &hour), 0, "not due");
        assert!(idle(&mut w, &purging(Duration::ZERO)) > 0);
        assert_eq!(deleted_after(w, &index), 0);
    }

    fn add(store: &mut Store, name: &str) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
        let raw = to_vec(&OwnedValue::Dict(
            [
                ("length", OwnedValue::Int(1 << 20)),
                ("name", b(name)),
                ("piece length", OwnedValue::Int(1 << 16)),
                ("pieces", OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
        ));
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
    }

    fn quick() -> LiveConfig {
        LiveConfig {
            heap_bytes: HEAP,
            poll: Duration::from_millis(10),
            commit_every: Duration::from_millis(30),
            batch: 50,
            ..LiveConfig::default()
        }
    }

    /// A hook collecting what it's handed.
    fn collecting() -> (Arc<CommitHook>, Arc<Mutex<Vec<Committed>>>) {
        let hook = Arc::new(CommitHook::default());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        hook.set(move |c| s.lock().unwrap().push(c));
        (hook, seen)
    }

    /// An indexer whose counters don't move this long is stuck.
    const STALL: Duration = Duration::from_secs(30);
    /// A backstop: one that keeps moving without getting there.
    const HANG: Duration = Duration::from_secs(300);

    /// What the indexer has done: torrents indexed, commits, errors.
    fn progress(stats: &IndexStats) -> (u64, u64, u64) {
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        (get(&stats.indexed), get(&stats.commits), get(&stats.errors))
    }

    /// Waits until `done`. Fails at once, with the error, when the
    /// indexer reports more than `errors` errors in all or its thread has
    /// ended, and when its counters stop moving for [`STALL`].
    fn eventually(
        stats: &IndexStats,
        thread: Option<&JoinHandle<Result<()>>>,
        errors: u64,
        what: &str,
        mut done: impl FnMut() -> bool,
    ) {
        let (start, mut last) = (Instant::now(), progress(stats));
        let mut moved = start;
        while !done() {
            let now = progress(stats);
            let error = || stats.last_error.lock().unwrap().clone();
            assert!(now.2 <= errors, "{what}: the indexer failed: {:?}", error());
            assert!(
                !thread.is_some_and(JoinHandle::is_finished),
                "{what}: the indexer stopped: {:?}",
                error()
            );
            if now != last {
                (last, moved) = (now, Instant::now());
            }
            assert!(moved.elapsed() < STALL, "{what}: stalled at {now:?}");
            assert!(start.elapsed() < HANG, "{what}: never got there");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits until the reports add up to `n` torrents, failing as
    /// [`eventually`] does past `errors` errors.
    fn wait_for(
        stats: &IndexStats,
        thread: Option<&JoinHandle<Result<()>>>,
        errors: u64,
        seen: &Mutex<Vec<Committed>>,
        n: u64,
    ) -> Vec<Committed> {
        let sum = || {
            seen.lock()
                .unwrap()
                .iter()
                .map(|c| c.docs_added)
                .sum::<u64>()
        };
        eventually(
            stats,
            thread,
            errors,
            &format!("reports adding up to {n}"),
            || sum() >= n,
        );
        seen.lock().unwrap().clone()
    }

    /// Segment files (not meta.json, locks or the managed list) in `dir`.
    fn segment_files(dir: &std::path::Path) -> u64 {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                e.file_type().unwrap().is_file()
                    && !n.starts_with('.')
                    && !n.ends_with(".json")
                    && !n.ends_with(".lock")
            })
            .count() as u64
    }

    #[test]
    fn a_full_step_is_a_backlog() {
        let step = |added, replayed, backfilled| CatchUp {
            added,
            adult_added: 0,
            replayed,
            covered: 0,
            backfilled,
            passed: 0,
        };
        assert!(backlog(&step(50, 0, 0), 50));
        assert!(backlog(&step(30, 20, 0), 50));
        assert!(!backlog(&step(49, 0, 0), 50));
        assert!(!backlog(&step(0, 0, 0), 50));
        // A population backfill's walk never holds titles back.
        assert!(!backlog(&step(0, 0, 50), 50));
        assert!(!backlog(&step(10, 0, 40), 50));
    }

    /// Torrents named `names` in one transaction, so the indexer finds
    /// them all at once.
    fn add_all(store: &mut Store, names: &[String]) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let raws: Vec<Vec<u8>> = names
            .iter()
            .map(|name| {
                let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
                to_vec(&OwnedValue::Dict(
                    [
                        ("length", OwnedValue::Int(1 << 20)),
                        ("name", b(name)),
                        ("piece length", OwnedValue::Int(1 << 16)),
                        ("pieces", OwnedValue::Bytes(vec![0; 20])),
                    ]
                    .into_iter()
                    .map(|(k, v)| (k.as_bytes().to_vec(), v))
                    .collect(),
                ))
            })
            .collect();
        let infos: Vec<_> = raws
            .iter()
            .map(|r| lodestar_metainfo::Info::parse(r).unwrap())
            .collect();
        let rows: Vec<_> = infos
            .iter()
            .zip(&raws)
            .map(|(info, raw)| lodestar_store::NewTorrent {
                info,
                raw_info: Some(raw),
                discovered_at: 1_700_000_000,
                metadata_at: 1_700_000_001,
                extra_flags: 0,
                source: lodestar_store::SourceId::new(0).unwrap(),
            })
            .collect();
        store.insert(&rows).unwrap();
    }

    fn enrich_all(store: &mut Store) {
        while lodestar_pipeline::enrich::enrich_stored(store, 0, 500)
            .unwrap()
            .is_some()
        {}
    }

    /// X-import-drain-memory: while the indexer reads a backlog in full
    /// steps, no title build starts, whatever it commits; once it has
    /// caught up, the set is built again and has the new titles.
    #[test]
    fn titles_wait_for_a_backlog_and_build_once_caught_up() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, dir) = (tmp.path().join("s.db"), tmp.path().join("index"));
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        let first: Vec<String> = (0..11)
            .map(|i| format!("First.Title.{i}.2001.mkv"))
            .collect();
        add_all(&mut writer, &first);
        enrich_all(&mut writer);
        let index = SearchIndex::open(&dir).unwrap();
        let titles = index.titles().clone();
        titles.set_interval(Duration::from_millis(1));
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        // One torrent a step: every step of a backlog is full.
        let config = LiveConfig {
            batch: 1,
            ..quick()
        };
        let live = LiveIndexer::spawn(index.clone(), reader, config).unwrap();
        let (stats, thread) = (live.stats(), live.thread.as_ref());
        let shown = crate::suggest::Shown {
            adult: false,
            hidden: false,
        };
        let has = |p: &str| {
            titles
                .current()
                .is_some_and(|s| !s.lookup(p, shown, 1).is_empty())
        };
        eventually(&stats, thread, 0, "the first 11 indexed and built", || {
            stats.indexed.load(Ordering::Relaxed) >= 11
                && !titles.is_behind()
                && !titles.is_running()
                && has("first title")
        });
        let before = titles.current().unwrap();
        // A backlog, found all at once.
        let backlog: Vec<String> = (0..2000)
            .map(|i| format!("Fresh.Title.{i}.2002.mkv"))
            .collect();
        add_all(&mut writer, &backlog);
        let start = Instant::now();
        while !titles.is_behind() {
            assert!(start.elapsed() < Duration::from_secs(10), "never behind");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut checked = 0;
        loop {
            // Behind across all three reads: no build can have started.
            let (b1, current, running, b2) = (
                titles.is_behind(),
                titles.current().unwrap(),
                titles.is_running(),
                titles.is_behind(),
            );
            if !(b1 && b2) {
                break;
            }
            assert!(Arc::ptr_eq(&current, &before), "a build ran while behind");
            assert!(!running, "a builder started while behind");
            checked += 1;
            assert!(start.elapsed() < Duration::from_secs(300), "still behind");
        }
        assert!(checked > 0);
        assert!(stats.commits.load(Ordering::Relaxed) > 0);
        // Caught up: the new titles arrive (their enrichment is replayed).
        enrich_all(&mut writer);
        eventually(
            &stats,
            thread,
            0,
            "the new titles after catching up",
            || has("fresh title"),
        );
        live.stop().unwrap();
    }

    /// X-mmap-cache-prune: the prune after each commit keeps only live
    /// mappings. One-document commits make (and merge away) far more
    /// segment files than stay live; after one more commit, which prunes,
    /// the gauge holds about the live files, not every file ever mapped.
    #[test]
    fn the_mmap_caches_keep_only_live_files_across_commits_and_merges() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, dir) = (tmp.path().join("s.db"), tmp.path().join("index"));
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        let index = SearchIndex::open(&dir).unwrap();
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let config = LiveConfig {
            batch: 1,
            commit_docs: 1,
            ..quick()
        };
        let live = LiveIndexer::spawn(index.clone(), reader, config).unwrap();
        let (stats, thread) = (live.stats(), live.thread.as_ref());
        for i in 0..40 {
            add(&mut writer, &format!("Drip.{i}"));
            let want = i + 1;
            eventually(&stats, thread, 0, "each torrent committed", || {
                stats.indexed.load(Ordering::Relaxed) >= want
            });
        }
        let commits = stats.commits.load(Ordering::Relaxed);
        assert!(commits >= 40, "{commits} commits");
        // One more commit after the merges so far: its prune sets the gauge.
        add(&mut writer, "Drip.last");
        eventually(&stats, thread, 0, "the last commit", || {
            stats.indexed.load(Ordering::Relaxed) >= 41
        });
        let [main, files] = index.mmap_cache_entries().unwrap();
        let live_files = [segment_files(&dir), segment_files(&dir.join("files"))];
        // A merge still running (or its files awaiting deletion) can sit
        // between the prune and the count: a few segments of slack.
        for (entries, on_disk) in [main, files].into_iter().zip(live_files) {
            assert!(entries > 0, "the prune ran");
            assert!(
                entries <= on_disk + 18,
                "{entries} entries, {on_disk} live files"
            );
        }
        // Every commit wrote a segment of several files in each index: the
        // caches kept a small part of what they mapped.
        assert!(
            main + files < commits * 4,
            "{main} + {files} after {commits} commits"
        );
        live.stop().unwrap();
    }

    /// X-bench-scratch-race: after `stop_and_finish`, every segment file in
    /// both indexes belongs to a segment the index lists: nothing
    /// half-merged, nothing merged away left behind. One-document commits
    /// start merges, but tantivy has no hook to hold one mid-flight, so
    /// this checks the state `stop_and_finish` promises rather than
    /// forcing the race a plain `stop` can lose.
    #[test]
    fn stop_and_finish_leaves_no_merge_running() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, dir) = (tmp.path().join("s.db"), tmp.path().join("index"));
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        let index = SearchIndex::open(&dir).unwrap();
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let config = LiveConfig {
            batch: 1,
            commit_docs: 1,
            ..quick()
        };
        let live = LiveIndexer::spawn(index.clone(), reader, config).unwrap();
        let (stats, thread) = (live.stats(), live.thread.as_ref());
        for i in 0..24 {
            add(&mut writer, &format!("Merge.{i}"));
            let want = i + 1;
            eventually(&stats, thread, 0, "each torrent committed", || {
                stats.indexed.load(Ordering::Relaxed) >= want
            });
        }
        live.stop_and_finish().unwrap();
        drop(index);
        // The merges' clean-up can't delete what this index's searchers
        // still mapped, and Windows can't delete a mapped file: the
        // merged-away files stay there until the next open collects them.
        if cfg!(windows) {
            return;
        }
        for dir in [dir.clone(), dir.join("files")] {
            let listed: std::collections::HashSet<String> = tantivy::Index::open_in_dir(&dir)
                .unwrap()
                .searchable_segment_ids()
                .unwrap()
                .into_iter()
                .map(|id| id.uuid_string())
                .collect();
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if !e.file_type().unwrap().is_file()
                    || name.starts_with('.')
                    || name.ends_with(".json")
                    || name.ends_with(".lock")
                {
                    continue;
                }
                let stem = name.split('.').next().unwrap_or_default();
                assert!(
                    listed.contains(stem),
                    "{name} in {} belongs to no listed segment",
                    dir.display()
                );
            }
        }
    }

    /// Opening an existing index maps its live segments and prunes: the
    /// gauge starts at exactly the live files.
    #[test]
    fn opening_an_index_starts_its_mmap_caches_at_the_live_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, dir) = (tmp.path().join("s.db"), tmp.path().join("index"));
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..5 {
            add(&mut writer, &format!("Reopen.{i}"));
        }
        let index = SearchIndex::open(&dir).unwrap();
        let mut indexer = index.writer(HEAP).unwrap();
        let mut reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        indexer.catch_up(&mut reader, 100).unwrap();
        indexer.commit().unwrap();
        indexer.finish().unwrap();
        drop(index);
        let reopened = SearchIndex::open(&dir).unwrap();
        let [main, files] = reopened.mmap_cache_entries().unwrap();
        assert!(main > 0 && files > 0);
        assert!(main <= segment_files(&dir), "{main}");
        assert!(files <= segment_files(&dir.join("files")), "{files}");
        assert_eq!(SearchIndex::in_memory().unwrap().mmap_cache_entries(), None);
    }

    #[test]
    fn each_commit_reports_once_with_its_count_and_watermark() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..3 {
            add(&mut writer, &format!("Batch.One.{i}"));
        }
        let index = SearchIndex::open(&tmp.path().join("index")).unwrap();
        let (hook, seen) = collecting();
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let config = LiveConfig {
            // One commit per batch here, whatever the timing.
            commit_every: Duration::from_secs(3600),
            commit_docs: 3,
            ..quick()
        };
        let live = LiveIndexer::spawn_with_stats(
            index.clone(),
            reader,
            config,
            Arc::default(),
            hook.clone(),
        )
        .unwrap();
        let (stats, thread) = (live.stats(), live.thread.as_ref());
        let first = wait_for(&stats, thread, 0, &seen, 3);
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!((first[0].docs_added, first[0].max_torrent_id), (3, 3));
        assert!(first[0].at > 0);
        // What the report names is searchable when it arrives.
        assert_eq!(index.watermark().unwrap(), 3);
        for i in 0..3 {
            add(&mut writer, &format!("Batch.Two.{i}"));
        }
        let both = wait_for(&stats, thread, 0, &seen, 6);
        assert_eq!(both.len(), 2, "{both:?}");
        assert_eq!((both[1].docs_added, both[1].max_torrent_id), (3, 6));
        // Without a sink, commits go on and report nothing.
        hook.clear();
        for i in 0..3 {
            add(&mut writer, &format!("Unreported.{i}"));
        }
        eventually(&stats, thread, 0, "the watermark reaches 9", || {
            index.watermark().unwrap() >= 9
        });
        live.stop().unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    /// A sink `add` gave runs beside the one `set` gave, and outlives
    /// `set` replacing it and `clear`.
    #[test]
    fn added_sinks_report_beside_the_set_one() {
        let (hook, seen) = collecting();
        let extra = Arc::new(Mutex::new(Vec::new()));
        let e = extra.clone();
        hook.add(move |c| e.lock().unwrap().push(c));
        let c = |n| Committed {
            docs_added: n,
            adult_added: 0,
            max_torrent_id: n as i64,
            at: 1,
        };
        hook.publish(c(1));
        hook.set(|_| {});
        hook.publish(c(2));
        hook.clear();
        hook.publish(c(3));
        assert_eq!(*seen.lock().unwrap(), [c(1)]);
        assert_eq!(*extra.lock().unwrap(), [c(1), c(2), c(3)]);
        assert!(format!("{hook:?}").contains("extra: 1"));
    }

    /// Whether both indexes' latest commits have replayed the store's
    /// `reindex_log` up to `head`.
    fn replayed_to(index: &SearchIndex, head: i64) -> bool {
        let tag = format!(";reindex:{head};");
        [index.raw().0, index.raw_files().0].iter().all(|i| {
            i.load_metas()
                .unwrap()
                .payload
                .is_some_and(|p| p.contains(&tag))
        })
    }

    #[test]
    fn the_indexer_recovers_by_itself_once_a_full_disk_has_space() {
        recovers_from_a_full_disk(false);
    }

    #[test]
    fn a_restart_after_a_full_disk_recovers_with_no_reindex() {
        recovers_from_a_full_disk(true);
    }

    /// What a full disk fails, in [`recovers_from_a_full_disk`]: nothing,
    /// the commits' delete files only, or every new file (new segments
    /// too, which kills tantivy's writer).
    const ROOM: u8 = 0;
    const DELETE_FILES: u8 = 1;
    const EVERY_FILE: u8 = 2;

    /// X-index-enospc-recover: three times over, the disk fills while
    /// every torrent waits to be re-indexed, so each commit fails (in the
    /// second round, with tantivy's writer killed). Once there is space
    /// again the indexer recovers by itself, in place or after a stop
    /// during the full window and a restart: each replacement
    /// lands once, nothing is counted twice, nothing a cut-short commit
    /// left stays behind, and it stops cleanly.
    fn recovers_from_a_full_disk(restart: bool) {
        const N: u64 = 20;
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let dir = tmp.path().join("index");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        add_all(
            &mut writer,
            &(0..N).map(|i| format!("Full.{i}")).collect::<Vec<_>>(),
        );
        let full = Arc::new(AtomicU8::new(ROOM));
        let fault = {
            let full = full.clone();
            crate::retry_dir::PathFault(Arc::new(move |p: &std::path::Path| {
                match full.load(Ordering::SeqCst) {
                    DELETE_FILES => p.extension().is_some_and(|e| e == "del"),
                    EVERY_FILE => true,
                    _ => false,
                }
            }))
        };
        let (hook, seen) = collecting();
        let spawn = |index: &SearchIndex| {
            let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
            LiveIndexer::spawn_with_stats(
                index.clone(),
                reader,
                quick(),
                Arc::default(),
                hook.clone(),
            )
            .unwrap()
        };
        let mut index = SearchIndex::open_with_write_fault(&dir, fault.clone()).unwrap();
        let mut live = spawn(&index);
        wait_for(&live.stats(), live.thread.as_ref(), 0, &seen, N);
        // Counted by indexers stopped since.
        let mut indexed_before = 0;
        for (round, what) in [DELETE_FILES, EVERY_FILE, DELETE_FILES]
            .into_iter()
            .enumerate()
        {
            let stats = live.stats();
            let errors = stats.errors.load(Ordering::Relaxed);
            full.store(what, Ordering::SeqCst);
            writer
                .connection()
                .execute(
                    "INSERT INTO reindex_log (torrent_id) \
                     SELECT id FROM torrents WHERE flags & ?1 = 0",
                    [lodestar_store::flags::UNSERVED],
                )
                .unwrap();
            let head = writer.reindex_head().unwrap();
            // With every write failing, tantivy's indexing worker dies on
            // its first segment in each attempt. Whether a later add
            // ("writer was killed") or the commit (the write's own error)
            // reports it depends on timing, so wait for failures only.
            eventually(
                &stats,
                live.thread.as_ref(),
                u64::MAX,
                "commits failing on the full disk",
                || stats.errors.load(Ordering::Relaxed) >= errors + 3,
            );
            let allowed = if restart {
                // Stopped with the disk still full: the last commit fails,
                // or the stop lands between retries with nothing pending.
                // Either way the next open recovers.
                let _ = live.stop();
                indexed_before += stats.indexed.load(Ordering::Relaxed);
                full.store(ROOM, Ordering::SeqCst);
                drop(index);
                index = SearchIndex::open_with_write_fault(&dir, fault.clone()).unwrap();
                live = spawn(&index);
                0
            } else {
                full.store(ROOM, Ordering::SeqCst);
                // A commit already under way may fail once more.
                stats.errors.load(Ordering::Relaxed) + 1
            };
            let stats = live.stats();
            let want = N * (round as u64 + 2);
            eventually(
                &stats,
                live.thread.as_ref(),
                allowed,
                &format!("round {round}: the re-indexes committed"),
                || {
                    replayed_to(&index, head)
                        && indexed_before + stats.indexed.load(Ordering::Relaxed) >= want
                },
            );
        }
        let stats = live.stats();
        live.stop().unwrap();

        assert_eq!(index.num_docs(), N, "each torrent once");
        assert_eq!(index.raw_files().1.searcher().num_docs(), N);
        let reported: u64 = seen.lock().unwrap().iter().map(|c| c.docs_added).sum();
        assert_eq!(reported, N, "reported once");
        // Each torrent added once and replaced once a round, whatever the
        // retries.
        let indexed = indexed_before + stats.indexed.load(Ordering::Relaxed);
        assert_eq!(indexed, 4 * N, "counted once");
        for (i, root) in [
            (index.raw().0, dir.clone()),
            (index.raw_files().0, dir.join("files")),
        ] {
            let left = crate::unfinished::unfinished_deletes(i, &root);
            assert!(left.is_empty(), "{left:?}");
        }
    }

    /// X-index-enospc-recover: a stale delete file that can't be removed
    /// yet when the indexer starts (the disk still full, say) doesn't fail
    /// the start. The open is retried like any later failure, and once the
    /// file goes the indexer clears it and commits.
    #[test]
    fn a_stale_delete_file_that_wont_go_yet_doesnt_fail_the_start() {
        const N: u64 = 5;
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let dir = tmp.path().join("index");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        add_all(
            &mut writer,
            &(0..N).map(|i| format!("Stale.{i}")).collect::<Vec<_>>(),
        );
        let stale = Arc::new(Mutex::new(None::<std::ffi::OsString>));
        let fault = {
            let stale = stale.clone();
            crate::retry_dir::PathFault(Arc::new(move |p: &std::path::Path| {
                let name = stale.lock().unwrap();
                name.as_deref().is_some_and(|n| p.file_name() == Some(n))
            }))
        };
        let (hook, seen) = collecting();
        let spawn = |index: &SearchIndex| {
            let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
            LiveIndexer::spawn_with_stats(
                index.clone(),
                reader,
                quick(),
                Arc::default(),
                hook.clone(),
            )
        };
        let index = SearchIndex::open_with_delete_fault(&dir, fault).unwrap();
        let live = spawn(&index).unwrap();
        wait_for(&live.stats(), live.thread.as_ref(), 0, &seen, N);
        live.stop().unwrap();

        let metas = index.raw().0.load_metas().unwrap();
        let name = format!(
            "{}.{}.del",
            metas.segments[0].id().uuid_string(),
            metas.opstamp + 2
        );
        std::fs::write(dir.join(&name), b"cut short").unwrap();
        *stale.lock().unwrap() = Some(name.clone().into());

        let live = spawn(&index).expect("the start doesn't fail on it");
        let stats = live.stats();
        eventually(
            &stats,
            live.thread.as_ref(),
            u64::MAX,
            "the open retried",
            || stats.errors.load(Ordering::Relaxed) >= 2,
        );
        add_all(&mut writer, &["Stale.new".to_owned()]);
        *stale.lock().unwrap() = None;
        let errors = stats.errors.load(Ordering::Relaxed) + 1;
        wait_for(&stats, live.thread.as_ref(), errors, &seen, N + 1);
        live.stop().unwrap();
        assert!(!dir.join(&name).exists(), "the stale file stayed");
        assert_eq!(index.num_docs(), N + 1);
    }

    #[test]
    fn a_commit_that_fails_is_retried_and_nothing_is_skipped_or_counted_twice() {
        recovers_from_a_failed_commit(false);
    }

    #[test]
    fn a_commit_that_fails_once_on_disk_is_still_reported_once() {
        recovers_from_a_failed_commit(true);
    }

    /// One commit fails (a sharing violation on Windows, say), before it
    /// reaches the disk or, with `after`, once it has (a reader reload).
    /// Either way the indexer goes on, every torrent is indexed and
    /// reported once, and the counters say what happened.
    fn recovers_from_a_failed_commit(after: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..3 {
            add(&mut writer, &format!("Before.{i}"));
        }
        let index = SearchIndex::open(&tmp.path().join("index")).unwrap();
        let (hook, seen) = collecting();
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let fail = Arc::new(AtomicU64::new(0));
        let config = LiveConfig {
            commit_every: Duration::from_secs(3600),
            commit_docs: 3,
            fail_commits: (!after).then(|| fail.clone()),
            fail_after_commits: after.then(|| fail.clone()),
            ..quick()
        };
        let live =
            LiveIndexer::spawn_with_stats(index.clone(), reader, config, Arc::default(), hook)
                .unwrap();
        let (stats, thread) = (live.stats(), live.thread.as_ref());
        wait_for(&stats, thread, 0, &seen, 3);
        fail.store(1, Ordering::Relaxed);
        for i in 0..3 {
            add(&mut writer, &format!("After.{i}"));
        }
        let got = wait_for(&stats, thread, 1, &seen, 6);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!((got[1].docs_added, got[1].max_torrent_id), (3, 6));
        assert_eq!(index.watermark().unwrap(), 6);
        assert_eq!(index.num_docs(), 6, "added once");
        assert_eq!(stats.indexed.load(Ordering::Relaxed), 6, "counted once");
        assert_eq!(stats.errors.load(Ordering::Relaxed), 1);
        let error = stats.last_error.lock().unwrap().clone();
        let want = if after {
            "corrupt index: test: failed after the commit"
        } else {
            "corrupt index: test: the commit failed"
        };
        assert_eq!(error.as_deref(), Some(want));
        // X-mmap-cache-prune: a commit that failed before reaching the disk
        // skipped its prune, and one that failed after had already pruned;
        // either way the recovering writer's commit pruned again, without
        // a panic, and the caches hold no more than the live files.
        let dir = tmp.path().join("index");
        let [main, files] = index.mmap_cache_entries().unwrap();
        assert!(main > 0 && files > 0, "pruned after the recovery");
        assert!(main <= segment_files(&dir), "{main}");
        assert!(files <= segment_files(&dir.join("files")), "{files}");
        live.stop().unwrap();
    }

    #[test]
    fn re_indexing_alone_reports_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        add(&mut writer, "Only.One");
        let index = SearchIndex::open(&tmp.path().join("index")).unwrap();
        let (hook, seen) = collecting();
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let live =
            LiveIndexer::spawn_with_stats(index.clone(), reader, quick(), Arc::default(), hook)
                .unwrap();
        let stats = live.stats();
        wait_for(&stats, live.thread.as_ref(), 0, &seen, 1);
        let commits = stats.commits.load(Ordering::Relaxed);
        // New enrichment logs a re-index of the same torrent.
        lodestar_pipeline::enrich::enrich_stored(&mut writer, 0, 100)
            .unwrap()
            .unwrap();
        eventually(
            &stats,
            live.thread.as_ref(),
            0,
            "a commit for the re-index",
            || stats.commits.load(Ordering::Relaxed) != commits,
        );
        live.stop().unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// B4b: each report says how many of its torrents are Adult, as the
    /// index stores them (`type:adult`).
    #[test]
    fn a_report_counts_its_adult_torrents() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for name in [
            "Big.Movie.2019.1080p.mkv",
            "Studio.Scene.XXX.1080p.mp4",
            "Other.Movie.2018.720p.mkv",
            "Another.Clip.XXX.720p.mp4",
            "Third.Movie.2017.2160p.mkv",
        ] {
            add(&mut writer, name);
        }
        lodestar_pipeline::enrich::enrich_stored(&mut writer, 0, 100)
            .unwrap()
            .unwrap();
        let index = SearchIndex::open(&tmp.path().join("index")).unwrap();
        let (hook, seen) = collecting();
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let config = LiveConfig {
            commit_every: Duration::from_secs(3600),
            commit_docs: 5,
            ..quick()
        };
        let live =
            LiveIndexer::spawn_with_stats(index.clone(), reader, config, Arc::default(), hook)
                .unwrap();
        let got = wait_for(&live.stats(), live.thread.as_ref(), 0, &seen, 5);
        live.stop().unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].docs_added, got[0].adult_added), (5, 2));
        // The swap counts the same way, from the index itself.
        assert_eq!(index.adult_between(0, 5).unwrap(), 2);
        assert_eq!(index.adult_between(2, 5).unwrap(), 1);
        assert_eq!(index.adult_between(0, 1).unwrap(), 0);
        assert_eq!(index.adult_between(1, 2).unwrap(), 1);
        assert_eq!(index.adult_between(4, 5).unwrap(), 0);
    }

    /// An index of this build's version under `root`, filled from
    /// `store`, which a build with a newer tokenizer serves and keeps
    /// following while it rebuilds.
    fn exact_old(root: &Path, store: &mut Store) -> IndexVersion {
        let old = IndexVersion::CURRENT;
        let index = SearchIndex::open(&root.join(old.dir_name())).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(store, 100_000).unwrap();
        w.commit().unwrap();
        w.finish().unwrap();
        IndexVersion {
            tokenizer: old.tokenizer + 1,
            ..old
        }
    }

    #[test]
    fn the_hook_survives_a_swap_and_counts_every_torrent_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..20 {
            add(&mut writer, &format!("Old.{i}"));
        }
        let new = exact_old(&root, &mut writer);
        let hold = Arc::new(AtomicBool::new(true));
        let config = ServingConfig {
            live: quick(),
            rebuild_commit_docs: 5,
            version: new,
            hold_before_finish: Some(hold.clone()),
            ..ServingConfig::default()
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        assert!(serving.rebuilding());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        serving
            .commit_hook()
            .set(move |c| s.lock().unwrap().push(c));
        // Before the swap: the old index's indexer reports.
        add(&mut writer, "Before.Swap");
        let stats = serving.stats();
        wait_for(&stats, None, 0, &seen, 1);
        // The rebuild's own commits (20 torrents, in fours) reported
        // nothing.
        assert_eq!(seen.lock().unwrap().len(), 1);
        // Torrents stored while the swap runs are reported once, by the
        // swap or by the new indexer.
        let adding = {
            let db = db.clone();
            std::thread::spawn(move || {
                let mut w = Store::open(&db, StoreConfig::default()).unwrap();
                for i in 0..30 {
                    add(&mut w, &format!("During.{i}"));
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
        };
        hold.store(false, Ordering::Relaxed);
        // The rebuild's own progress says whether it's moving.
        let (start, mut last) = (Instant::now(), serving.progress());
        let mut moved = start;
        while let Some(p) = serving.progress() {
            assert_ne!(p.phase, crate::RebuildPhase::Failed, "{p:?}");
            if last.as_ref() != Some(&p) {
                (last, moved) = (Some(p), Instant::now());
            }
            assert!(moved.elapsed() < STALL, "the rebuild stalled: {last:?}");
            assert!(start.elapsed() < HANG, "the rebuild never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
        adding.join().unwrap();
        // After it: the new index's indexer reports to the same hook.
        add(&mut writer, "After.Swap");
        let got = wait_for(&stats, None, 0, &seen, 32);
        assert_eq!(got.iter().map(|c| c.docs_added).sum::<u64>(), 32, "{got:?}");
        assert_eq!(got.iter().map(|c| c.max_torrent_id).max(), Some(52));
        serving.shutdown().unwrap();
    }

    /// Stores `name` with its classification in one transaction, as the
    /// pipeline's writer does, so no indexer can see it unclassified.
    fn add_classified(store: &mut Store, name: &str) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
        let raw = to_vec(&OwnedValue::Dict(
            [
                ("length", OwnedValue::Int(1 << 20)),
                ("name", b(name)),
                ("piece length", OwnedValue::Int(1 << 16)),
                ("pieces", OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
        ));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let mut prepared = store.preparer().prepare(&info, Some(&raw)).unwrap();
        prepared.enrichment = Some(lodestar_pipeline::enrich::enrich(
            &prepared.name,
            &info.files,
            info.path_encoding,
            lodestar_classify::payload::Layout::of(&info),
        ));
        store
            .write(&lodestar_store::WriteBatch {
                prepared: &[lodestar_store::PreparedTorrent {
                    torrent: &prepared,
                    discovered_at: 1_700_000_000,
                    metadata_at: 1_700_000_001,
                    extra_flags: 0,
                    source: lodestar_store::SourceId::new(0).unwrap(),
                    verified: true,
                }],
                ..lodestar_store::WriteBatch::default()
            })
            .unwrap();
    }

    /// B4b-r2: torrents only the swap makes visible (stored after the old
    /// indexer stopped) are reported by the swap, with their Adult count.
    #[test]
    fn the_swap_reports_its_adult_torrents() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..20 {
            add(&mut writer, &format!("Old.{i}"));
        }
        let new = exact_old(&root, &mut writer);
        let hold = Arc::new(AtomicBool::new(true));
        let (reached, at_swap) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(true)),
        );
        let config = ServingConfig {
            live: quick(),
            rebuild_commit_docs: 5,
            version: new,
            hold_before_finish: Some(hold.clone()),
            hold_at_swap: Some((reached.clone(), at_swap.clone())),
            ..ServingConfig::default()
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        serving
            .commit_hook()
            .set(move |c| s.lock().unwrap().push(c));
        hold.store(false, Ordering::Relaxed);
        let start = Instant::now();
        while !reached.load(Ordering::Relaxed) {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(5));
        }
        // The old indexer has stopped; the new one hasn't started.
        add_classified(&mut writer, "Swap.Scene.XXX.1080p.mp4");
        add_classified(&mut writer, "Swap.Movie.2019.1080p.mkv");
        add_classified(&mut writer, "Swap.Clip.XXX.720p.mp4");
        at_swap.store(false, Ordering::Relaxed);
        while serving.rebuilding() {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(5));
        }
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1, "{got:?}");
        let c = got[0];
        assert_eq!((c.docs_added, c.adult_added, c.max_torrent_id), (3, 2, 23));
        serving.shutdown().unwrap();
    }
}
