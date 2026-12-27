//! The library scan a change that makes the packs hold more runs (§20.6):
//! the stored torrents a pack rule may hold are put aside
//! (`LIST_PENDING`) for today's filter to judge
//! ([`crate::core_rejudge::judge_pending`]), so the change needs no
//! re-judge of every stored torrent.
//!
//! - **What it reads for.** On each engine reload the writer compares each
//!   pack rule's state ([`target`]) with the one the library was last
//!   covered under (`Store::pack_scan_covered`): the rules that are on and
//!   differ are scanned for ([`look`]). With nothing covered, the re-judge
//!   of every stored torrent stands for it, and what's covered is recorded
//!   once no re-judge is due.
//! - **How it reads.** Reader threads, each on its own read-only
//!   connection, claim runs of [`CHUNK`] ids up to the highest id stored
//!   when the scan started, and read them as the core re-judge's readers
//!   do: a few rows in one short read transaction
//!   ([`crate::core_rejudge::READ_ROWS`], [`READ_SLICE`]), ended before any
//!   is judged. Each torrent goes through the pack prefilter, and the rules
//!   it lets through through the exact check
//!   (`lodestar_filter::packs::prefilter::scan_matches`). A torrent that
//!   won't read, or whose check fails, counts as a match; a chunk whose
//!   reader fails is put aside whole.
//! - **What it writes.** Only the writer writes: what a chunk found, and
//!   how far the scan has read without a gap, in one transaction
//!   (`Store::pack_scan_progress`), so every match is put aside before the
//!   scan ends (`Store::finish_pack_scan`). A restart goes on from there.
//! - **The core goes first.** While the core re-judge has a pass due or
//!   under way ([`HeavyPermit`]), no reader claims a chunk: each finishes
//!   the one it holds and waits, holding no read transaction.
//! - **Falling back.** Readers that won't open, chunks that keep failing,
//!   or progress that won't write stop the scan, which puts the re-judge
//!   of every stored torrent due in the same transaction
//!   (`Store::stop_pack_scan`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lodestar_filter::packs::prefilter::{Prefilter, scan_matches};
use lodestar_filter::{Engine, Handle, PackRule, Sealer};
use lodestar_store::{Error, PackScan, Store, StoreConfig};

use crate::core_rejudge::{
    Fetched, READ_ROWS, READ_SLICE, begin_read, end_read, read_row, row_level,
};
use crate::enrich::Backfill;
use crate::readings::Other;
use crate::source_adult::AdultSources;

/// Ids a reader claims at a time.
pub const CHUNK: usize = 1024;

/// Chunks failed in a row, or progress that failed to write in a row,
/// before the scan stops.
pub const FAILURES_OFF: u32 = 3;

/// How long the scan waits for a reader to open before it stops.
pub const OPEN_DEADLINE: Duration = Duration::from_secs(30);

/// How often a waiting reader looks again whether it should stop.
const WAKE: Duration = Duration::from_millis(100);

/// The store's bit set of `rules` ([`PackRule::index`]).
pub fn mask(rules: &[PackRule]) -> u64 {
    rules.iter().fold(0, |m, r| m | (1 << r.index()))
}

/// The rules of the store's bit set `mask`.
pub fn rules(mask: u64) -> Vec<PackRule> {
    PackRule::ALL
        .into_iter()
        .filter(|r| mask & (1 << r.index()) != 0)
        .collect()
}

/// Every pack rule's state in `engine`, one `ID=fingerprint` line each
/// (`Engine::pack_fingerprint`): what a scan covers once done.
pub fn target(engine: &Engine) -> String {
    PackRule::ALL
        .iter()
        .map(|r| format!("{}={}", r.id(), engine.pack_fingerprint(*r)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The rules `engine` has on whose state isn't the one `covered` records:
/// what a scan reads for.
pub fn wanted(engine: &Engine, covered: &str) -> u64 {
    let lines: Vec<&str> = covered.lines().collect();
    let found: Vec<PackRule> = PackRule::ALL
        .into_iter()
        .filter(|r| {
            engine.packs.is_on(*r) && {
                let line = format!("{}={}", r.id(), engine.pack_fingerprint(*r));
                !lines.contains(&line.as_str())
            }
        })
        .collect();
    mask(&found)
}

/// The writer's look at the scan after an engine reload, with
/// `core_due` whether a re-judge of every stored torrent is due or under
/// way: records what's covered where nothing is and no re-judge is due,
/// starts or widens a scan for the rules that hold more, and returns the
/// scan under way.
pub fn look(store: &mut Store, engine: &Engine, core_due: bool) -> Result<Option<PackScan>, Error> {
    if !core_due {
        match store.pack_scan_covered()? {
            None => {
                store.seed_pack_scan_covered(&target(engine), engine.core_epoch)?;
            }
            Some(covered) => {
                let w = wanted(engine, &covered);
                if w != 0 {
                    store.start_pack_scan(w, &target(engine))?;
                }
            }
        }
    }
    store.pack_scan()
}

/// What one torrent's read came to.
enum Seen {
    Skip,
    Hit,
}

/// The ids among `ids` that may match one of `rules`, read on `store` in
/// short read transactions and judged with none open. `None` once
/// `abandoned` says so.
fn scan_ids(
    store: &mut Store,
    ids: &[i64],
    engine: &Engine,
    rules: &[PackRule],
    ctx: &Backfill<'_>,
    abandoned: &dyn Fn() -> bool,
) -> Result<Option<Vec<i64>>, Error> {
    let mut hits = Vec::new();
    let mut next = 0;
    while next < ids.len() {
        begin_read(store)?;
        let started = Instant::now();
        let mut group: Vec<(i64, Option<Fetched>)> = Vec::new();
        let mut failed = None;
        while next < ids.len()
            && group.len() < READ_ROWS
            && (group.is_empty() || started.elapsed() < READ_SLICE)
        {
            if abandoned() {
                end_read(store);
                return Ok(None);
            }
            let id = ids[next];
            next += 1;
            let fetched = crate::caught::unwound(|| read_row(store, id, 0, ctx));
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
        for (id, fetched) in group {
            let seen = match fetched {
                Some(Fetched::Gone | Fetched::Left) => Seen::Skip,
                Some(Fetched::Read(r)) => {
                    match crate::caught::unwound(|| may_match(&r, engine, rules)) {
                        Ok(true) | Err(_) => Seen::Hit,
                        Ok(false) => Seen::Skip,
                    }
                }
                // Won't read: today's filter judges it.
                None => Seen::Hit,
            };
            if matches!(seen, Seen::Hit) {
                hits.push(id);
            }
        }
    }
    Ok(Some(hits))
}

/// The prefilter, then the exact check for the rules it lets through.
fn may_match(r: &crate::core_rejudge::Read, engine: &Engine, rules: &[PackRule]) -> bool {
    #[cfg(test)]
    if test_hooks::PANIC_ON.with(|p| p.get()) == Some(r.row.id) {
        panic!("a check that fails");
    }
    let other = Other::of(&r.row.name, &r.files, r.legacy);
    let gate = Prefilter::new(&r.row.name, &r.files, &other);
    let through: Vec<PackRule> = rules
        .iter()
        .copied()
        .filter(|r| gate.may_match(*r))
        .collect();
    #[cfg(test)]
    let through: Vec<PackRule> = through
        .into_iter()
        .filter(|r| test_hooks::SKIP_RULE.with(|s| s.get()) != Some(*r))
        .collect();
    !through.is_empty() && scan_matches(engine, &r.row.name, &r.files, &other, r.not_junk, &through)
}

/// The scan under way read to its end on `store`, chunk by chunk, with
/// `engine`: what the writer's readers do, on one connection. Returns
/// whether a scan was there to finish.
pub fn scan_to_end(store: &mut Store, engine: &Engine, ctx: &Backfill<'_>) -> Result<bool, Error> {
    let Some(scan) = store.pack_scan()? else {
        return Ok(false);
    };
    let rules = rules(scan.rules);
    let mut through = scan.through;
    loop {
        let ids: Vec<i64> = store
            .ids_after(through, CHUNK)?
            .into_iter()
            .filter(|id| *id <= scan.top)
            .collect();
        let Some(&last) = ids.last() else {
            store.pack_scan_progress(scan.generation, &[], &[], scan.top)?;
            break;
        };
        let hits = scan_ids(store, &ids, engine, &rules, ctx, &|| false)?.unwrap_or_default();
        through = last;
        if !store.pack_scan_progress(scan.generation, &hits, &[], through)? {
            return Ok(false);
        }
    }
    store.finish_pack_scan(scan.generation)
}

/// The core re-judge's claim on the machine: while it has a pass due or
/// under way, the scan's readers claim nothing.
#[derive(Debug, Default)]
pub struct HeavyPermit {
    core: Mutex<bool>,
    changed: Condvar,
}

impl HeavyPermit {
    fn lock(&self) -> MutexGuard<'_, bool> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The core re-judge has a pass due or under way (`true`), or none.
    pub fn set_core(&self, running: bool) {
        let mut core = self.lock();
        if *core != running {
            *core = running;
            self.changed.notify_all();
        }
    }

    pub fn core_running(&self) -> bool {
        *self.lock()
    }

    /// Waits while the core re-judge runs. `false` once `stop` is set.
    fn wait_free(&self, stop: &AtomicBool) -> bool {
        let mut core = self.lock();
        while *core {
            if stop.load(Ordering::Acquire) {
                return false;
            }
            core = self
                .changed
                .wait_timeout(core, WAKE)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        !stop.load(Ordering::Acquire)
    }
}

/// What the readers need: the store's file and what the filter judges
/// with.
#[derive(Clone)]
pub struct Setup {
    pub path: PathBuf,
    pub config: StoreConfig,
    pub filter: Arc<Handle>,
    pub sealer: Option<Arc<Sealer>>,
    pub quarantine_secs: i64,
    pub adult: AdultSources,
    pub readers: usize,
    pub chunk: usize,
    /// Readers don't open their connection.
    #[cfg(test)]
    pub(crate) no_open: bool,
    /// The readers are counted only once each has ended: the order where
    /// a reader that won't open is gone before the count.
    #[cfg(test)]
    pub(crate) count_after_exit: bool,
    /// Asked before each chunk is read: `true` fails it.
    #[cfg(test)]
    pub(crate) fail_chunk: Option<TestHook>,
    /// Asked before each claim lists its ids: `true` fails the listing.
    #[cfg(test)]
    pub(crate) fail_listing: Option<TestHook>,
}

/// A test's say in whether a step fails.
#[cfg(test)]
pub(crate) type TestHook = Arc<dyn Fn() -> bool + Send + Sync>;

impl std::fmt::Debug for Setup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Setup")
            .field("readers", &self.readers)
            .finish_non_exhaustive()
    }
}

impl Setup {
    /// One reader per spare core, up to the core re-judge's
    /// ([`crate::core_rejudge::MAX_READERS`]).
    pub fn new(path: PathBuf, config: StoreConfig, filter: Arc<Handle>) -> Setup {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Setup {
            path,
            config,
            filter,
            sealer: None,
            quarantine_secs: 0,
            adult: AdultSources::default(),
            readers: cores
                .saturating_sub(1)
                .clamp(1, crate::core_rejudge::MAX_READERS),
            chunk: CHUNK,
            #[cfg(test)]
            no_open: false,
            #[cfg(test)]
            count_after_exit: false,
            #[cfg(test)]
            fail_chunk: None,
            #[cfg(test)]
            fail_listing: None,
        }
    }
}

/// A scan the readers work on.
#[derive(Debug, Clone)]
struct Job {
    generation: i64,
    rules: Vec<PackRule>,
    top: i64,
    /// The last id claimed.
    cursor: i64,
}

/// One chunk's result: ids in `(from, to]`.
#[derive(Debug)]
struct Posted {
    generation: i64,
    from: i64,
    to: i64,
    hits: Vec<i64>,
    failed: bool,
}

#[derive(Default)]
struct State {
    job: Option<Job>,
    posted: Vec<Posted>,
    /// Readers that opened their connection.
    opened: usize,
    /// Readers not yet ended: all of them at the start, each counting
    /// itself out as it ends.
    alive: usize,
}

struct Shared {
    state: Mutex<State>,
    /// One reader lists its claim's ids at a time, outside `state`'s lock.
    claiming: Mutex<()>,
    changed: Condvar,
    stop: AtomicBool,
    permit: Arc<HeavyPermit>,
    /// Wakes the writer when a chunk is posted.
    wake: Arc<tokio::sync::Notify>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The scan's reader threads.
struct Readers {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    started: Instant,
}

impl Readers {
    fn start(setup: &Setup, permit: Arc<HeavyPermit>, wake: Arc<tokio::sync::Notify>) -> Readers {
        let n = setup.readers.max(1);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                alive: n,
                ..State::default()
            }),
            changed: Condvar::new(),
            claiming: Mutex::new(()),
            stop: AtomicBool::new(false),
            permit,
            wake,
        });
        let threads: Vec<JoinHandle<()>> = (0..n)
            .filter_map(|i| {
                let (shared, setup) = (shared.clone(), setup.clone());
                std::thread::Builder::new()
                    .name(format!("change-scan-{i}"))
                    .spawn(move || work(&shared, &setup))
                    .ok()
            })
            .collect();
        #[cfg(test)]
        if setup.count_after_exit {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !threads.iter().all(JoinHandle::is_finished) && Instant::now() < deadline {
                std::thread::yield_now();
            }
        }
        // Each reader counts itself out as it ends (`Alive`), and may have
        // ended already: only the ones that never started are taken off
        // here. Setting the count to the threads started would count a
        // reader that ended back in, and a scan whose readers won't open
        // would then wait out OPEN_DEADLINE instead of stopping.
        let unstarted = n - threads.len();
        if unstarted > 0 {
            let mut st = shared.lock();
            st.alive = st.alive.saturating_sub(unstarted);
            shared.wake.notify_one();
        }
        Readers {
            shared,
            threads,
            started: Instant::now(),
        }
    }

    fn set_job(&self, job: Option<Job>) {
        let mut st = self.shared.lock();
        st.job = job;
        st.posted.clear();
        self.shared.changed.notify_all();
    }

    fn take_posted(&self) -> Vec<Posted> {
        std::mem::take(&mut self.shared.lock().posted)
    }

    /// No reader opened its connection within [`OPEN_DEADLINE`], or every
    /// reader is gone.
    fn failed(&self) -> bool {
        let st = self.shared.lock();
        st.alive == 0 || (st.opened == 0 && self.started.elapsed() >= OPEN_DEADLINE)
    }

    fn stop(mut self) {
        {
            let _st = self.shared.lock();
            self.shared.stop.store(true, Ordering::Release);
        }
        self.shared.changed.notify_all();
        self.shared.permit.changed.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

struct Alive<'a>(&'a Shared);

impl Drop for Alive<'_> {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        st.alive = st.alive.saturating_sub(1);
        self.0.wake.notify_one();
    }
}

/// One reader: claims chunks and posts what may match, until stopped.
fn work(shared: &Shared, setup: &Setup) {
    let _alive = Alive(shared);
    #[cfg(test)]
    if setup.no_open {
        return;
    }
    let Ok(mut store) = Store::open_reader(&setup.path, setup.config.clone()) else {
        return;
    };
    shared.lock().opened += 1;
    let ctx = Backfill {
        filter: Some(&setup.filter),
        sealer: setup.sealer.as_deref(),
        quarantine_secs: setup.quarantine_secs,
        adult: setup.adult,
    };
    loop {
        // The core goes first: no claim while it runs, and no read
        // transaction is held while waiting.
        if !shared.permit.wait_free(&shared.stop) {
            return;
        }
        let (job, from, ids) = match claim(shared, &store, setup) {
            Claimed::Chunk(job, from, ids) => (job, from, ids),
            Claimed::ListingFailed(job) => {
                // Nothing read and nothing claimed: counted as a failure,
                // and listed again.
                shared.lock().posted.push(Posted {
                    generation: job.generation,
                    from: job.cursor,
                    to: job.cursor,
                    hits: Vec::new(),
                    failed: true,
                });
                shared.wake.notify_one();
                continue;
            }
            Claimed::Nothing => {
                if shared.stop.load(Ordering::Acquire) {
                    return;
                }
                continue;
            }
        };
        let to = ids.last().copied().unwrap_or(job.top).min(job.top);
        let abandoned = || {
            shared.stop.load(Ordering::Acquire)
                || shared
                    .lock()
                    .job
                    .as_ref()
                    .is_none_or(|j| j.generation != job.generation)
        };
        let engine = setup.filter.current();
        let result = crate::caught::unwound(|| {
            #[cfg(test)]
            if setup.fail_chunk.as_ref().is_some_and(|f| f()) {
                return Err(Error::Invalid("a reader that fails"));
            }
            scan_ids(&mut store, &ids, &engine, &job.rules, &ctx, &abandoned)
        });
        end_read(&store);
        let posted = match result {
            Ok(Ok(Some(hits))) => Posted {
                generation: job.generation,
                from,
                to,
                hits,
                failed: false,
            },
            Ok(Ok(None)) => continue,
            Ok(Err(_)) | Err(_) => Posted {
                generation: job.generation,
                from,
                to,
                hits: Vec::new(),
                failed: true,
            },
        };
        shared.lock().posted.push(posted);
        shared.wake.notify_one();
    }
}

/// What a reader's claim came to.
enum Claimed {
    /// Ids in `(from, last]`, `last` at most the scan's top.
    Chunk(Job, i64, Vec<i64>),
    /// Listing the ids failed: nothing is claimed.
    ListingFailed(Job),
    /// Stopped, the core started a pass, or the scan changed meanwhile.
    Nothing,
}

/// Waits for a scan with ids left to claim, then claims the next run of
/// ids after its cursor, up to its top. One reader lists at a time,
/// outside the state's lock; the cursor moves only over ids listed.
fn claim(shared: &Shared, store: &Store, setup: &Setup) -> Claimed {
    let _one = shared.claiming.lock().unwrap_or_else(|e| e.into_inner());
    let job = {
        let mut st = shared.lock();
        loop {
            if shared.stop.load(Ordering::Acquire) || shared.permit.core_running() {
                return Claimed::Nothing;
            }
            if let Some(job) = st.job.as_ref().filter(|j| j.cursor < j.top).cloned() {
                break job;
            }
            st = shared
                .changed
                .wait_timeout(st, WAKE)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    };
    #[cfg(test)]
    if setup.fail_listing.as_ref().is_some_and(|f| f()) {
        return Claimed::ListingFailed(job);
    }
    let ids: Vec<i64> = match store.ids_after(job.cursor, setup.chunk.max(1)) {
        Ok(ids) => ids.into_iter().filter(|id| *id <= job.top).collect(),
        Err(_) => return Claimed::ListingFailed(job),
    };
    let from = job.cursor;
    let to = ids.last().copied().unwrap_or(job.top);
    let mut st = shared.lock();
    match st.job.as_mut() {
        Some(j) if j.generation == job.generation && j.cursor == from => {
            j.cursor = to;
            Claimed::Chunk(job, from, ids)
        }
        _ => Claimed::Nothing,
    }
}

/// The writer's side of the scan: its readers, how far the scan has read
/// without a gap, and what it found that isn't written yet.
#[derive(Default)]
pub struct ChangeScan {
    pub permit: Arc<HeavyPermit>,
    wake: Arc<tokio::sync::Notify>,
    readers: Option<Readers>,
    scan: Option<PackScan>,
    /// Chunks read past `scan.through`, by their first id (exclusive).
    done: BTreeMap<i64, i64>,
    /// Found or failed, and not yet written.
    hits: Vec<i64>,
    failed: Vec<(i64, i64)>,
    /// An engine reload, or a start, to look at.
    look_due: bool,
    failures: u32,
    write_failures: u32,
    /// With no readers, chunks are read on the writer's store.
    inline: bool,
    /// Looks that fail before one is read.
    #[cfg(test)]
    pub(crate) fail_look: u32,
    /// Turns that panicked since a write last landed ([`Self::start_over`]).
    crashes: u32,
    /// Panics stopped it under these rules already.
    crashed_out: bool,
}

impl std::fmt::Debug for ChangeScan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeScan")
            .field("scan", &self.scan)
            .finish_non_exhaustive()
    }
}

/// What the writer's turn did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Turn {
    /// A scan ended: its state is covered.
    pub finished: bool,
    /// A scan stopped: the re-judge of every stored torrent is due.
    pub stopped: bool,
}

impl ChangeScan {
    pub fn new() -> ChangeScan {
        ChangeScan {
            look_due: true,
            inline: true,
            ..ChangeScan::default()
        }
    }

    /// What wakes the writer when a chunk is posted.
    pub fn waker(&self) -> Arc<tokio::sync::Notify> {
        self.wake.clone()
    }

    /// The engine reloaded: look at the rules again.
    pub fn engine_changed(&mut self) {
        self.look_due = true;
        self.crashed_out = false;
    }

    /// The writer's turn, on its store: looks after a reload (`core_due`:
    /// a re-judge of every stored torrent is due or under way), starts
    /// readers on the scan under way, writes what they found, and ends or
    /// stops the scan.
    pub fn turn(
        &mut self,
        store: &mut Store,
        engine: &Engine,
        core_due: bool,
        setup: Option<&Setup>,
    ) -> Result<Turn, Error> {
        self.permit.set_core(core_due);
        let mut turn = Turn::default();
        if self.crashes >= FAILURES_OFF && !core_due {
            if self.crashed_out {
                // The re-judge has stood for it under these rules: nothing
                // is left to look for until they change.
                self.crashes = 0;
                self.look_due = false;
                crate::log_events::stalled("library_scan", "rules_change_or_restart");
                return Ok(turn);
            }
            // It ends whichever scan is under way. Tried again until the
            // re-judge is due.
            let generation = self.scan.as_ref().map_or(0, |s| s.generation);
            let stopped = self.stop_scan(store, generation)?;
            (self.crashes, self.crashed_out) = (0, true);
            return Ok(stopped);
        }
        if self.look_due && !core_due {
            #[cfg(test)]
            crate::caught::tests::crash(store, "scan_look");
            #[cfg(test)]
            if self.fail_look > 0 {
                self.fail_look -= 1;
                return Err(Error::Invalid("a look that fails"));
            }
            // Looked at only once it's read: a failure looks again at the
            // next turn.
            let scan = look(store, engine, core_due)?;
            self.look_due = false;
            self.follow(scan, setup);
        }
        let Some(scan) = self.scan.clone() else {
            return Ok(turn);
        };
        let posted = match &self.readers {
            Some(r) => r.take_posted(),
            // No readers (a store with no file to open again): a chunk
            // is read here, one a turn.
            None if setup.is_none() && self.inline => self.inline_chunk(store, engine, &scan)?,
            None => Vec::new(),
        };
        self.absorb(posted, scan.generation);
        let mut through = scan.through;
        while let Some(to) = self.done.remove(&through) {
            through = to;
        }
        if self.write_failures >= FAILURES_OFF {
            return self.stop_scan(store, scan.generation);
        }
        if through > scan.through || !self.hits.is_empty() || !self.failed.is_empty() {
            #[cfg(test)]
            crate::caught::tests::crash(store, "scan_progress");
            match store.pack_scan_progress(scan.generation, &self.hits, &self.failed, through) {
                Ok(current) => {
                    self.write_failures = 0;
                    self.crashes = 0;
                    self.hits.clear();
                    self.failed.clear();
                    if !current {
                        // Ended or taken away (a rollback, a re-judge put
                        // due): look again.
                        self.drop_scan();
                        self.look_due = true;
                        return Ok(turn);
                    }
                    if let Some(s) = self.scan.as_mut() {
                        s.through = through;
                    }
                }
                Err(e) => {
                    // Kept, and written at the next turn.
                    self.write_failures += 1;
                    let mut back = self.done.clone();
                    if through > scan.through {
                        back.insert(scan.through, through);
                    }
                    self.done = back;
                    return Err(e);
                }
            }
        }
        // What failed is written (put aside) first: then the re-judge of
        // every stored torrent stands for the rest.
        if self.failures >= FAILURES_OFF || self.readers.as_ref().is_some_and(Readers::failed) {
            return self.stop_scan(store, scan.generation);
        }
        if through >= scan.top {
            turn.finished = store.finish_pack_scan(scan.generation)?;
            self.drop_scan();
            self.look_due = true;
        }
        Ok(turn)
    }

    /// Stops the scan: the re-judge of every stored torrent stands for it.
    fn stop_scan(&mut self, store: &mut Store, generation: i64) -> Result<Turn, Error> {
        store.stop_pack_scan(generation)?;
        self.drop_scan();
        self.look_due = true;
        Ok(Turn {
            finished: false,
            stopped: true,
        })
    }

    /// The next chunk past what's read, on the writer's own store.
    fn inline_chunk(
        &mut self,
        store: &mut Store,
        engine: &Engine,
        scan: &PackScan,
    ) -> Result<Vec<Posted>, Error> {
        let mut from = scan.through;
        while let Some(to) = self.done.get(&from) {
            from = *to;
        }
        if from >= scan.top {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = match store.ids_after(from, CHUNK) {
            Ok(ids) => ids.into_iter().filter(|id| *id <= scan.top).collect(),
            // Counted as a failure, as a reader's listing is.
            Err(_) => {
                return Ok(vec![Posted {
                    generation: scan.generation,
                    from,
                    to: from,
                    hits: Vec::new(),
                    failed: true,
                }]);
            }
        };
        let to = ids.last().copied().unwrap_or(scan.top);
        let ctx = Backfill {
            filter: None,
            sealer: None,
            quarantine_secs: 0,
            adult: AdultSources::default(),
        };
        let rules = rules(scan.rules);
        let (hits, failed) = match scan_ids(store, &ids, engine, &rules, &ctx, &|| false) {
            Ok(hits) => (hits.unwrap_or_default(), false),
            Err(_) => (Vec::new(), true),
        };
        Ok(vec![Posted {
            generation: scan.generation,
            from,
            to,
            hits,
            failed,
        }])
    }

    /// What the readers posted for `generation`: found, failed, and read.
    fn absorb(&mut self, posted: Vec<Posted>, generation: i64) {
        for p in posted {
            if p.generation != generation {
                continue;
            }
            if p.failed {
                self.failures += 1;
                // A listing that failed read nothing: no range to put
                // aside, and none read.
                if p.from == p.to {
                    continue;
                }
                self.failed.push((p.from + 1, p.to));
            } else {
                self.failures = 0;
            }
            self.hits.extend(p.hits);
            self.done.insert(p.from, p.to);
        }
    }

    /// Readers on `scan`, from where it stands.
    fn follow(&mut self, scan: Option<PackScan>, setup: Option<&Setup>) {
        match scan {
            Some(s) if self.scan.as_ref().map(|c| c.generation) != Some(s.generation) => {
                self.done.clear();
                self.hits.clear();
                self.failed.clear();
                self.failures = 0;
                if s.through < s.top
                    && self.readers.is_none()
                    && let Some(setup) = setup
                {
                    self.readers = Some(Readers::start(
                        setup,
                        self.permit.clone(),
                        self.wake.clone(),
                    ));
                }
                if let Some(r) = &self.readers {
                    r.set_job(Some(Job {
                        generation: s.generation,
                        rules: rules(s.rules),
                        top: s.top,
                        cursor: s.through,
                    }));
                }
                self.scan = Some(s);
            }
            Some(_) => {}
            None => self.drop_scan(),
        }
    }

    /// A turn panicked (a bug): what this keeps of the scan may be half
    /// done, so the scan is read again from the store's place. After a few
    /// in a row it stops, as after writes that keep failing.
    pub fn start_over(&mut self) {
        self.drop_scan();
        self.look_due = true;
        self.crashes += 1;
    }

    fn drop_scan(&mut self) {
        self.scan = None;
        self.done.clear();
        self.hits.clear();
        self.failed.clear();
        self.failures = 0;
        self.write_failures = 0;
        if let Some(r) = self.readers.take() {
            r.stop();
        }
    }

    /// Stops the readers, as the writer stops. What they found and the
    /// writer didn't write is read again at the next start.
    pub fn stop(&mut self) {
        if let Some(r) = self.readers.take() {
            r.stop();
        }
    }

    /// A scan is under way.
    pub fn scanning(&self) -> bool {
        self.scan.is_some()
    }
}

#[cfg(test)]
pub(crate) mod test_hooks {
    thread_local! {
        /// Panics in the check of this torrent, on the thread that sets it.
        pub static PANIC_ON: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
        /// Leaves this rule out of the check, on the thread that sets it.
        pub static SKIP_RULE: std::cell::Cell<Option<lodestar_filter::PackRule>> = const { std::cell::Cell::new(None) };
    }
}

#[cfg(test)]
mod tests;
