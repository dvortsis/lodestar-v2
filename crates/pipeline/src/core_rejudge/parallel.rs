//! X-rejudge-parallel: the core re-judge's first two phases read and judge
//! on reader threads, off the writer. Every write stays on the writer, in
//! id order, exactly as the serial pass makes it.
//!
//! **Chunks.** A worker claims the next contiguous run of ids after the
//! last one claimed ([`CHUNK`] of them), on its own read-only connection.
//! At the claim it reads the rules' generation, then the `reindex_log`
//! head: the chunk's snapshot. Every row is read after both.
//!
//! **Short read transactions (a constraint on every user of this pool,
//! X-pack-switch-scan-c's included).** A reader reads a few rows in one
//! read transaction, at most [`READ_SLICE`] (25 ms) and [`READ_ROWS`],
//! ends it, and only then judges them. The WAL scrub after a delete waits
//! 100 ms for every reader to be done with the WAL, and deleted data must
//! be overwritten (owner decision): a reader that held one transaction for
//! a whole chunk would keep the scrub from ever running.
//!
//! **In order.** The writer takes only the chunk that starts where the
//! pass stands (`after`), and commits it in batches of the serial pass's
//! size, so the breaker trips exactly as it does there. The pass's place
//! (and B1's gate mark with it) only ever moves over committed ids. A
//! chunk judged early waits; one late holds the pass where it is, and one
//! lost past [`LOST`] is judged by the writer.
//! Workers claim at most `2·N` chunks past the one the writer is on.
//!
//! **Changed since read.** Any write committed after a chunk's head was
//! read logs its torrent in `reindex_log` past that head, in the same
//! transaction: the writer judges it again itself before the batch
//! commits. So the log isn't pruned under a chunk still to commit, the
//! oldest such head is recorded as a reindex reader ([`READER_KEY`]); if
//! entries past a head are gone all the same, the writer judges the rest
//! of that chunk itself. A change to the rules moves their generation, and
//! the batch is rejected as the serial one is.
//!
//! **Compression dictionaries.** A reader loads the store's dictionaries
//! once, when it opens. A torrent written with a dictionary added since
//! won't read there: its chunk fails, the writer judges it itself, and
//! three such chunks turn the pool off.
//!
//! **Falling back.** Anything off the plan (a chunk that failed or was
//! lost, an engine reloaded, the pass somewhere the pool didn't expect,
//! the end of a phase) is the serial pass's to judge: the pool starts
//! again from where the pass stands. Readers that keep failing turn the
//! pool off.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lodestar_classify::FileInfo;
use lodestar_filter::reclassify::Stored;
use lodestar_filter::{Decision, Engine, Handle, Sealer};
use lodestar_store::{Error, Store, StoreConfig, TorrentRow};

use super::{Fetched, Judge, Row, judge_one, judge_read, read_row, row_level, unread};
use crate::enrich::Backfill;
use crate::readings::Other;
use crate::source_adult::AdultSources;

/// Ids a worker claims at a time: eight of the writer's batches, so the
/// writer's batches start where the serial pass's would. A chunk of
/// 50-file torrents takes about 140 ms to read and as long again to
/// judge, read in short transactions ([`READ_SLICE`]).
pub const CHUNK: usize = 2048;

/// Reader threads at most. One fewer than the machine's cores, so the
/// writer keeps one; at least one.
pub const MAX_READERS: usize = 4;

/// The `reindex_log` reader record the pool keeps
/// (`lodestar_store::reindex_prune`): the oldest head of a chunk not yet
/// committed, so the log isn't pruned past what the writer must still
/// look at.
pub const READER_KEY: &str = "reindex_reader:core_rejudge";

/// How long the writer waits for the chunk it needs before it takes it
/// as lost (a reader stuck on one torrent), judges that batch itself and
/// starts the readers again. Counted as a failed chunk.
pub const LOST: Duration = Duration::from_secs(30);

/// Chunks failed in a row before the pool turns itself off for this run.
const ERRORS_OFF: u32 = 3;

/// How long the writer waits for the chunk it needs before it gives the
/// rest of its work a turn.
pub const WAIT: Duration = Duration::from_millis(50);

/// Today's core on one stored torrent, shared with the readers.
pub type SharedJudge = Arc<
    dyn Fn(
            &TorrentRow,
            &[FileInfo],
            &Other<'_>,
            &Stored<'_>,
            &Engine,
            i64,
        ) -> Option<(Decision, bool)>
        + Send
        + Sync,
>;

/// Where a chunk's ids come from: up to `limit` ids after `after`,
/// ascending. The core re-judge's are every stored torrent's.
pub type IdSource = Arc<dyn Fn(&Store, i64, usize) -> Result<Vec<i64>, Error> + Send + Sync>;

/// Run by a reader before each chunk: the binary waits there while a
/// search runs (`lodestar_search::searching`), which the pipeline can't
/// see itself.
#[derive(Clone)]
pub struct YieldHook(Arc<dyn Fn() + Send + Sync>);

impl YieldHook {
    pub fn new(f: impl Fn() + Send + Sync + 'static) -> YieldHook {
        YieldHook(Arc::new(f))
    }
}

impl std::fmt::Debug for YieldHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("YieldHook")
    }
}

/// What the readers need: the store's file, and what the writer judges
/// with.
#[derive(Clone)]
pub struct Setup {
    pub path: PathBuf,
    pub config: StoreConfig,
    pub filter: Arc<Handle>,
    pub sealer: Option<Arc<Sealer>>,
    pub quarantine_secs: i64,
    pub adult: AdultSources,
    pub judge: SharedJudge,
    pub ids: IdSource,
    pub yield_hook: Option<YieldHook>,
    pub readers: usize,
    pub chunk: usize,
    /// [`LOST`] outside tests.
    pub lost: Duration,
    /// The readers are counted only once each has ended: the order where
    /// a reader that won't open is gone before the count.
    #[cfg(test)]
    pub(crate) count_after_exit: bool,
}

impl std::fmt::Debug for Setup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Setup")
            .field("readers", &self.readers)
            .field("chunk", &self.chunk)
            .finish_non_exhaustive()
    }
}

impl Setup {
    /// The core re-judge's readers on the store at `path`: today's core,
    /// every stored id, one reader per spare core up to [`MAX_READERS`].
    pub fn core(path: PathBuf, config: StoreConfig, filter: Arc<Handle>) -> Setup {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Setup {
            path,
            config,
            filter,
            sealer: None,
            quarantine_secs: 0,
            adult: AdultSources::default(),
            judge: Arc::new(lodestar_filter::reclassify::rejudge_core_views),
            ids: Arc::new(|s: &Store, after, limit| s.ids_after(after, limit)),
            yield_hook: None,
            readers: cores.saturating_sub(1).clamp(1, MAX_READERS),
            chunk: CHUNK,
            lost: LOST,
            #[cfg(test)]
            count_after_exit: false,
        }
    }
}

/// The pass a chunk was judged for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Key {
    pub start: i64,
    pub epoch: i64,
    pub phase: i64,
}

/// One chunk's judgments, and how far the writer has committed them.
struct Chunk {
    /// The pass it was judged for.
    key: Key,
    from: i64,
    to: i64,
    generation: i64,
    engine: Arc<Engine>,
    rows: Vec<(i64, Row)>,
    /// Rows the writer has taken.
    pos: usize,
    /// The `reindex_log` entries looked at so far, and the ids among them
    /// in this chunk: judged again on the writer.
    checked: i64,
    changed: HashSet<i64>,
    /// Entries past the head may be gone: the writer judges every row left.
    all_changed: bool,
}

impl Chunk {
    /// Where the writer's next batch from it starts.
    fn next_from(&self) -> i64 {
        match self.pos {
            0 => self.from,
            n => self.rows[n - 1].0,
        }
    }
}

#[derive(Default)]
struct State {
    key: Option<Key>,
    /// Bumped by every restart: a result from an older round is dropped.
    round: u64,
    /// The last id claimed.
    cursor: i64,
    /// Where the writer is expected next: the pool restarts from where it
    /// really is otherwise.
    expect: i64,
    /// Chunks claimed and not yet committed, by first id, with their heads.
    open: BTreeMap<i64, i64>,
    /// Chunks judged, by first id.
    ready: BTreeMap<i64, Result<Chunk, Error>>,
    /// Listing found nothing after this id.
    end: Option<i64>,
    /// A claim failed: none until the restart.
    blocked: bool,
    /// Readers not yet ended: all of them at the start, each counting
    /// itself out as it ends ([`Alive`]).
    alive: usize,
    errors: u32,
    off: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    stop: AtomicBool,
    round: AtomicU64,
    #[cfg(test)]
    claims: AtomicU64,
    /// Results readers have tried to post, kept or dropped, and those
    /// dropped as from before a restart.
    #[cfg(test)]
    posted: AtomicU64,
    #[cfg(test)]
    dropped: AtomicU64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What the writer takes from the pool for its next batch.
pub(crate) enum Next {
    /// Up to a batch of rows from `after`, judged under `generation` by
    /// `engine`.
    Rows {
        rows: Vec<(i64, Row)>,
        generation: i64,
        engine: Arc<Engine>,
    },
    /// The chunk isn't judged yet: the writer does other work meanwhile.
    Wait,
    /// The serial pass judges this batch.
    Serial,
}

/// The pool of reader threads. Owned by the writer; stopped with
/// [`Prefetch::stop`], which also drops its reader record.
pub struct Prefetch {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    current: Option<Chunk>,
    /// The reader record as last written.
    recorded: Option<i64>,
    readers: usize,
    /// Since when the writer has waited for the chunk at this id.
    waiting: Option<(i64, Instant)>,
    lost: Duration,
    /// Rows handed over as a reader judged them.
    handed: u64,
}

impl std::fmt::Debug for Prefetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prefetch")
            .field("readers", &self.readers)
            .finish_non_exhaustive()
    }
}

impl Prefetch {
    /// Starts `setup.readers` reader threads, idle until the writer asks
    /// for a pass.
    pub fn start(setup: Setup) -> Prefetch {
        let readers = setup.readers.max(1);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                alive: readers,
                ..State::default()
            }),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
            round: AtomicU64::new(0),
            #[cfg(test)]
            claims: AtomicU64::new(0),
            #[cfg(test)]
            posted: AtomicU64::new(0),
            #[cfg(test)]
            dropped: AtomicU64::new(0),
        });
        let threads = (0..readers)
            .filter_map(|i| {
                let (shared, setup) = (shared.clone(), setup.clone());
                std::thread::Builder::new()
                    .name(format!("core-rejudge-{i}"))
                    .spawn(move || work(&shared, &setup))
                    .ok()
            })
            .collect::<Vec<_>>();
        #[cfg(test)]
        if setup.count_after_exit {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !threads.iter().all(JoinHandle::is_finished) {
                let running = threads.iter().filter(|t| !t.is_finished()).count();
                assert!(
                    Instant::now() < deadline,
                    "{running} of {} readers still running before the count",
                    threads.len()
                );
                std::thread::yield_now();
            }
        }
        // Each reader counts itself out as it ends ([`Alive`]), and may
        // have ended already: only the ones that never started are taken
        // off here. Setting the count to the threads started would count a
        // reader that ended back in: a pool whose readers won't open
        // wouldn't be off, and the writer would wait out [`LOST`] on each
        // of the [`ERRORS_OFF`] chunks that turn it off, judging none of
        // them meanwhile.
        let unstarted = readers - threads.len();
        if unstarted > 0 {
            let mut st = shared.lock();
            st.alive = st.alive.saturating_sub(unstarted);
            shared.changed.notify_all();
        }
        Prefetch {
            shared,
            threads,
            current: None,
            recorded: None,
            readers,
            waiting: None,
            lost: setup.lost,
            handed: 0,
        }
    }

    /// The pool gave up for this run: readers that wouldn't open, or
    /// chunks that kept failing.
    pub fn is_off(&self) -> bool {
        let st = self.shared.lock();
        st.off || st.alive == 0
    }

    /// Stops the readers, waits for them, and drops the reader record.
    pub fn stop(mut self, store: &mut Store) -> Result<(), Error> {
        self.halt();
        clear_record(store)
    }

    fn halt(&mut self) {
        // Under the lock: a reader between its check of `stop` and its
        // wait would otherwise miss the wake-up and never end.
        {
            let _st = self.shared.lock();
            self.shared.stop.store(true, Ordering::Release);
        }
        self.shared.changed.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }

    /// The writer's next batch for pass `key` from `after`: at most
    /// `limit` rows, every row changed since its chunk was read judged
    /// again here on `store`. `engine` is the one the writer judges with.
    #[allow(
        clippy::too_many_arguments,
        reason = "the batch's inputs, as rejudge_with's"
    )]
    pub(crate) fn next(
        &mut self,
        store: &mut Store,
        key: Key,
        after: i64,
        engine: &Arc<Engine>,
        limit: usize,
        ctx: &Backfill<'_>,
        judge: &Judge<'_>,
        wait: Duration,
    ) -> Result<Next, Error> {
        if self.is_off() {
            return Ok(Next::Serial);
        }
        if let Some(c) = &self.current {
            if !Arc::ptr_eq(&c.engine, engine) {
                // The engine was reloaded part way through the chunk: what's
                // left of it was judged by the old one.
                self.restart(store, key, after)?;
                return Ok(Next::Serial);
            }
            if c.next_from() != after {
                // A batch from it was rejected, or the serial pass judged
                // here: what's left of it may be out of date.
                self.restart(store, key, after)?;
            }
        }
        if self.current.is_none() {
            let resync = {
                let st = self.shared.lock();
                st.key != Some(key) || st.expect != after
            };
            if resync {
                self.restart(store, key, after)?;
            }
            match self.take(after, wait) {
                Taken::Chunk(c) if Arc::ptr_eq(&c.engine, engine) && c.key == key => {
                    self.waiting = None;
                    self.current = Some(*c);
                }
                Taken::Chunk(_) => {
                    // Judged by an engine since reloaded, or for another
                    // pass or phase (a reader from before a restart).
                    self.restart(store, key, after)?;
                    return Ok(Next::Serial);
                }
                Taken::Failed => {
                    self.restart(store, key, after)?;
                    return Ok(Next::Serial);
                }
                Taken::Wait => {
                    if self.waiting.is_none_or(|(at, _)| at != after) {
                        self.waiting = Some((after, Instant::now()));
                    }
                    let since = self.waiting.map_or_else(Instant::now, |(_, t)| t);
                    if since.elapsed() < self.lost {
                        return Ok(Next::Wait);
                    }
                    // Lost: a reader is stuck on it. Counted as failed.
                    self.waiting = None;
                    {
                        let mut st = self.shared.lock();
                        st.errors += 1;
                        if st.errors >= ERRORS_OFF {
                            st.off = true;
                        }
                    }
                    self.restart(store, key, after)?;
                    return Ok(Next::Serial);
                }
                Taken::Serial => return Ok(Next::Serial),
            }
        }
        let c = self.current.as_mut().expect("a chunk");
        look_for_changes(store, c)?;
        let now = crate::unix_now();
        let end = (c.pos + limit.max(1)).min(c.rows.len());
        let mut rows = Vec::with_capacity(end - c.pos);
        for i in c.pos..end {
            let id = c.rows[i].0;
            let row = if c.all_changed || c.changed.contains(&id) {
                match judge_one(store, id, key.phase, engine, ctx, now, judge) {
                    Ok(row) => row,
                    Err(e) => {
                        // Rows taken already are gone from it: the pool
                        // starts again from where the pass stands.
                        self.current = None;
                        self.shared.lock().expect = i64::MIN;
                        return Err(e);
                    }
                }
            } else {
                self.handed += 1;
                std::mem::replace(&mut c.rows[i].1, Row::Gone)
            };
            rows.push((id, row));
        }
        c.pos = end;
        let (generation, engine) = (c.generation, c.engine.clone());
        if c.pos == c.rows.len() {
            let (from, to) = (c.from, c.to);
            self.current = None;
            let floor = {
                let mut st = self.shared.lock();
                st.open.remove(&from);
                st.expect = to;
                self.shared.changed.notify_all();
                // The oldest head still to commit, or the log's head when
                // none is: read under the lock, so a later claim reads a
                // head at least that.
                match st.open.values().copied().min() {
                    Some(h) => h,
                    None => store.reindex_head()?,
                }
            };
            if self.recorded.is_none_or(|r| floor > r) {
                store.set_setting_i64(READER_KEY, floor)?;
                self.recorded = Some(floor);
            }
        }
        Ok(Next::Rows {
            rows,
            generation,
            engine,
        })
    }

    /// Starts the pool again for `key` from `after`: the reader record goes
    /// to the log's head first, so no head a reader reads after this is
    /// pruned under it.
    fn restart(&mut self, store: &mut Store, key: Key, after: i64) -> Result<(), Error> {
        self.current = None;
        // A chunk claimed again gets its own wait.
        self.waiting = None;
        let head = store.reindex_head()?;
        if self.recorded != Some(head) {
            store.set_setting_i64(READER_KEY, head)?;
            self.recorded = Some(head);
        }
        let mut st = self.shared.lock();
        st.key = Some(key);
        st.round += 1;
        self.shared.round.store(st.round, Ordering::Release);
        st.cursor = after;
        st.expect = after;
        st.open.clear();
        st.ready.clear();
        st.end = None;
        st.blocked = false;
        self.shared.changed.notify_all();
        Ok(())
    }

    /// The chunk from `after`, waiting up to `wait` for it.
    fn take(&mut self, after: i64, wait: Duration) -> Taken {
        let deadline = Instant::now() + wait;
        let mut st = self.shared.lock();
        loop {
            match st.ready.remove(&after) {
                Some(Ok(c)) => {
                    st.errors = 0;
                    return Taken::Chunk(Box::new(c));
                }
                Some(Err(_)) => {
                    st.errors += 1;
                    if st.errors >= ERRORS_OFF {
                        st.off = true;
                    }
                    return Taken::Failed;
                }
                None => {}
            }
            if st.end == Some(after) || st.alive == 0 || st.off {
                return Taken::Serial;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Taken::Wait;
            }
            st = self
                .shared
                .changed
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    #[cfg(test)]
    pub(crate) fn claims(&self) -> u64 {
        self.shared.claims.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn posted(&self) -> u64 {
        self.shared.posted.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn judged_ahead(&self) -> usize {
        self.shared.lock().ready.len()
    }

    /// Rows handed over as a reader judged them, not judged again here.
    pub(crate) fn handed(&self) -> u64 {
        self.handed
    }
}

impl Drop for Prefetch {
    fn drop(&mut self) {
        self.halt();
    }
}

enum Taken {
    Chunk(Box<Chunk>),
    Failed,
    Wait,
    Serial,
}

/// Drops the pool's reader record: once its pass is done, and at a start
/// that finds none due, so a crash never leaves the log's floor held.
pub fn clear_record(store: &mut Store) -> Result<(), Error> {
    if store.setting_i64(READER_KEY)?.is_some() {
        store.update_settings_text(&[], &[READER_KEY])?;
    }
    Ok(())
}

/// Adds the rows of `c` logged since it was last looked at. When entries
/// past what it has looked at may be gone (pruned), every row left is
/// judged again.
fn look_for_changes(store: &Store, c: &mut Chunk) -> Result<(), Error> {
    if c.all_changed {
        return Ok(());
    }
    const PAGE: usize = 4096;
    let start = c.checked;
    loop {
        let page = store.reindex_after(c.checked, PAGE)?;
        for &(seq, id) in &page {
            c.checked = seq;
            if id > c.from && id <= c.to {
                c.changed.insert(id);
            }
        }
        if page.len() < PAGE {
            break;
        }
    }
    // Read after the entries: a prune between the two shows here.
    if store.reindex_pruned_through()? > start {
        c.all_changed = true;
    }
    Ok(())
}

/// Ends the reader's thread with it counted out.
struct Alive<'a>(&'a Shared);

impl Drop for Alive<'_> {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        st.alive = st.alive.saturating_sub(1);
        self.0.changed.notify_all();
    }
}

/// A claimed chunk, before it's judged.
struct Claim {
    round: u64,
    key: Key,
    from: i64,
    to: i64,
    generation: i64,
    head: i64,
    ids: Vec<i64>,
}

/// One reader: claims chunks in order and judges them until stopped.
fn work(shared: &Shared, setup: &Setup) {
    let _alive = Alive(shared);
    let Ok(mut store) = Store::open_reader(&setup.path, setup.config.clone()) else {
        return;
    };
    let window = 2 * setup.readers.max(1);
    loop {
        if let Some(hook) = &setup.yield_hook {
            (hook.0)();
        }
        let Some(claim) = claim(shared, &store, setup, window) else {
            return;
        };
        let judged = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let engine = setup.filter.current();
            judge_chunk(shared, &mut store, setup, &claim, &engine)
                .map(|rows| rows.map(|rows| (rows, engine)))
        }));
        // A panic part way through a group leaves its transaction open.
        end_read(&store);
        let result = match judged {
            Ok(Ok(Some((rows, engine)))) => Ok(Chunk {
                key: claim.key,
                from: claim.from,
                to: claim.to,
                generation: claim.generation,
                engine,
                rows,
                pos: 0,
                checked: claim.head,
                changed: HashSet::new(),
                all_changed: false,
            }),
            // Abandoned: stopped, or restarted.
            Ok(Ok(None)) => continue,
            Ok(Err(e)) => Err(e),
            Err(_) => Err(Error::Invalid("a core re-judge reader failed")),
        };
        let mut st = shared.lock();
        // A reader from before a restart: its chunk is for a pass, phase
        // or place the writer has left.
        if st.round == claim.round {
            st.ready.insert(claim.from, result);
            shared.changed.notify_all();
        } else {
            #[cfg(test)]
            shared.dropped.fetch_add(1, Ordering::AcqRel);
        }
        #[cfg(test)]
        shared.posted.fetch_add(1, Ordering::AcqRel);
    }
}

/// Waits for room in the window, then claims the next chunk, under the
/// lock, so chunks are claimed in id order and each head is recorded
/// before the writer can raise the reader record past it. Its snapshot is
/// the rules' generation, then the `reindex_log` head, each read on its
/// own (no transaction is held): every row is read after both. `None`
/// once stopped.
fn claim(shared: &Shared, store: &Store, setup: &Setup, window: usize) -> Option<Claim> {
    let mut st = shared.lock();
    loop {
        if shared.stop.load(Ordering::Acquire) {
            return None;
        }
        if st.key.is_none() || st.end.is_some() || st.blocked || st.off || st.open.len() >= window {
            st = shared.changed.wait(st).unwrap_or_else(|e| e.into_inner());
            continue;
        }
        let key = st.key.expect("a pass");
        let from = st.cursor;
        let read = (|| {
            let generation = store.class_gen()?;
            let head = store.reindex_head()?;
            let ids = (setup.ids)(store, from, setup.chunk.max(1))?;
            Ok::<_, Error>((generation, head, ids))
        })();
        match read {
            Ok((generation, head, ids)) if !ids.is_empty() => {
                let to = *ids.last().expect("not empty");
                st.cursor = to;
                st.open.insert(from, head);
                #[cfg(test)]
                shared.claims.fetch_add(1, Ordering::AcqRel);
                return Some(Claim {
                    round: st.round,
                    key,
                    from,
                    to,
                    generation,
                    head,
                    ids,
                });
            }
            // Nothing after it: the end of the phase, the serial pass's.
            Ok(_) => st.end = Some(from),
            // The writer judges from here itself; no claim until restarted.
            Err(e) => {
                st.ready.insert(from, Err(e));
                st.blocked = true;
            }
        }
        shared.changed.notify_all();
    }
}

/// How long a reader keeps one read transaction open, at most (and one
/// torrent's reads past it). The WAL scrub after a delete waits 100 ms
/// for every reader to be done with the WAL (`SCRUB_WAIT` in the store),
/// so a reader never holds one nearly that long: deleted data is
/// overwritten (owner decision). Judging runs between transactions.
pub const READ_SLICE: Duration = Duration::from_millis(25);

/// Torrents read in one read transaction at most.
pub(crate) const READ_ROWS: usize = 1024;

/// Judges a claimed chunk, every row as the serial pass judges it: read
/// in short transactions ([`READ_SLICE`]), each ended before the rows it
/// read are judged. `None` when the pool stopped or restarted meanwhile.
fn judge_chunk(
    shared: &Shared,
    store: &mut Store,
    setup: &Setup,
    claim: &Claim,
    engine: &Engine,
) -> Result<Option<Vec<(i64, Row)>>, Error> {
    let ctx = Backfill {
        filter: Some(&setup.filter),
        sealer: setup.sealer.as_deref(),
        quarantine_secs: setup.quarantine_secs,
        adult: setup.adult,
    };
    let now = crate::unix_now();
    let judge = |row: &TorrentRow,
                 files: &[FileInfo],
                 other: &Other<'_>,
                 stored: &Stored<'_>,
                 e: &Engine,
                 now: i64| (setup.judge)(row, files, other, stored, e, now);
    let abandoned = || {
        shared.stop.load(Ordering::Acquire) || shared.round.load(Ordering::Acquire) != claim.round
    };
    let mut rows = Vec::with_capacity(claim.ids.len());
    let mut next = 0;
    while next < claim.ids.len() {
        // One group's reads, in one short transaction. `None` for a
        // torrent whose rows won't read, or whose read panicked.
        begin_read(store)?;
        let started = Instant::now();
        let mut group: Vec<(i64, Option<Fetched>)> = Vec::new();
        let mut failed = None;
        while next < claim.ids.len()
            && group.len() < READ_ROWS
            && (group.is_empty() || started.elapsed() < READ_SLICE)
        {
            if abandoned() {
                end_read(store);
                return Ok(None);
            }
            let id = claim.ids[next];
            next += 1;
            let fetched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                read_row(store, id, claim.key.phase, &ctx)
            }));
            match fetched {
                Ok(Ok(f)) => group.push((id, Some(f))),
                Ok(Err(e)) if !row_level(&e) => {
                    failed = Some(e);
                    break;
                }
                Ok(Err(_)) | Err(_) => group.push((id, None)),
            }
        }
        end_read(store);
        if let Some(e) = failed {
            return Err(e);
        }
        // Judged with no transaction open.
        for (id, fetched) in group {
            let row = match fetched {
                Some(Fetched::Gone) => Row::Gone,
                Some(Fetched::Left) => Row::Left,
                Some(Fetched::Read(r)) => {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        judge_read(&r, engine, &ctx, now, &judge)
                    })) {
                        Ok(row) => row,
                        Err(_) => unread(store, id, engine)?,
                    }
                }
                None => unread(store, id, engine)?,
            };
            rows.push((id, row));
        }
    }
    Ok(Some(rows))
}

pub(crate) fn begin_read(store: &Store) -> Result<(), Error> {
    store.connection().execute_batch("BEGIN")?;
    Ok(())
}

pub(crate) fn end_read(store: &Store) {
    if !store.connection().is_autocommit() {
        let _ = store.connection().execute_batch("COMMIT");
        if !store.connection().is_autocommit() {
            let _ = store.connection().execute_batch("ROLLBACK");
        }
    }
}
