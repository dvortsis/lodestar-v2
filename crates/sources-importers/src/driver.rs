//! The import driver (IMP-4, `docs/decisions/2026-10-31-IMP-4.md`): runs
//! one job from its adapter through the filter into the store.
//!
//! - **The source must still be the job's:** its identity is checked
//!   against the job's binding before anything is read, and the adapter
//!   checks it again before every batch.
//! - **Every record goes through the full filter,** as at ingest: the
//!   floor and the CS-1 hash list, subscribed lists, the core, packs and
//!   your rules, on the record's name and files. The store then checks
//!   tombstones, quarantine and the floor's hashes again in the batch's
//!   own transaction, so a held or deleted hash is never resurrected.
//! - **One transaction per batch:** the accepted records, their filter
//!   hits and the cursor advance commit together
//!   ([`Store::commit_import_batch`]). A crash anywhere replays from the
//!   last committed cursor and counts nothing twice.
//! - **One batch is read ahead** (X-import-throughput): the next batch is
//!   read before a batch commits, then prepared and judged on other threads
//!   while it commits on this one. Batches still commit one at a time and
//!   in order, and each was read from the job's unchanged source; a change
//!   is refused at the read after the batch read ahead. With an
//!   always-adult source set, judging reads the store, so each batch is
//!   read after the one before it commits.
//! - **Stopping is truthful:** the stop flag is checked between batches,
//!   and the job is paused with exactly what was committed. A batch in
//!   flight is either committed whole or not at all.
//!
//! Imports aren't DHT discoveries: the rows carry the adapter's own
//! registered source and [`flags::IMPORTED`], never the crawler's.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lodestar_classify::{Correction, file_infos};
use lodestar_filter::reclassify::{self, adult_hold, enrich_corrected};
use lodestar_filter::{Action, CoreRule, Engine, Facts, Item, Sealer, Verdict};
use lodestar_store::import::{
    BatchCommitted, Control, Decision, ImportBatch, ImportCandidate, ImportCounters, ImportJob,
    ImportRecord, ImportTorrent, Phase, Reason,
};
use lodestar_store::{
    ClassCorrection, Error, Filtered, Held, LISTED, Prepared, Preparer, SHADOW, SourceId, Store,
    flags,
};

use crate::{bitmagnet, magnetico};

/// An opened source, of either adapter.
pub enum Adapter {
    Magnetico(magnetico::Source),
    Bitmagnet(bitmagnet::Source),
}

impl std::fmt::Debug for Adapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Adapter({})", self.name())
    }
}

/// Why a source couldn't be read: the adapter's fixed label, and what it
/// means for a running job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRefusal {
    pub label: &'static str,
    /// The reason a running job blocks with; `None` when it fails.
    pub job_reason: Option<Reason>,
    /// The adapter's message, which names the safe step. Fixed text
    /// only: no names, hashes or row content.
    pub message: String,
}

impl From<magnetico::Refusal> for SourceRefusal {
    fn from(r: magnetico::Refusal) -> Self {
        SourceRefusal {
            label: r.label(),
            job_reason: r.job_reason(),
            message: r.to_string(),
        }
    }
}

impl From<bitmagnet::Refusal> for SourceRefusal {
    fn from(r: bitmagnet::Refusal) -> Self {
        SourceRefusal {
            label: r.label(),
            job_reason: r.job_reason(),
            message: r.to_string(),
        }
    }
}

/// One parent record, as its adapter normalised it.
enum Rec {
    Magnetico(magnetico::Record),
    Bitmagnet(bitmagnet::Record),
}

/// One source batch, of either adapter.
struct SourceBatch {
    records: Vec<Rec>,
    position: Vec<u8>,
    source_bytes: u64,
    findings: Vec<(&'static str, u64)>,
}

impl Adapter {
    /// The stable adapter name: the job's adapter and the registered
    /// source's plugin id.
    pub fn name(&self) -> &'static str {
        match self {
            Adapter::Magnetico(_) => magnetico::ADAPTER,
            Adapter::Bitmagnet(_) => bitmagnet::ADAPTER,
        }
    }

    pub fn version(&self) -> i64 {
        match self {
            Adapter::Magnetico(_) => magnetico::ADAPTER_VERSION,
            Adapter::Bitmagnet(_) => bitmagnet::ADAPTER_VERSION,
        }
    }

    /// The source identity `(dataset, schema_sig)` a job binds to.
    pub fn identity(&self) -> ([u8; 32], [u8; 32]) {
        match self {
            Adapter::Magnetico(s) => (s.identity().dataset, s.identity().schema_sig),
            Adapter::Bitmagnet(s) => (s.identity().dataset, s.identity().schema_sig),
        }
    }

    /// Cancels the running read, and every later one.
    pub fn canceller(&self) -> Arc<AtomicBool> {
        match self {
            Adapter::Magnetico(s) => s.canceller(),
            Adapter::Bitmagnet(s) => s.canceller(),
        }
    }

    async fn read(
        &mut self,
        position: &[u8],
        now: i64,
    ) -> Result<Option<SourceBatch>, SourceRefusal> {
        Ok(match self {
            Adapter::Magnetico(s) => s.read_batch(position, now)?.map(|b| SourceBatch {
                findings: b.findings.iter().collect(),
                records: b.records.into_iter().map(Rec::Magnetico).collect(),
                position: b.position,
                source_bytes: b.source_bytes,
            }),
            Adapter::Bitmagnet(s) => s.read_batch(position, now).await?.map(|b| SourceBatch {
                findings: b.findings.iter().collect(),
                records: b.records.into_iter().map(Rec::Bitmagnet).collect(),
                position: b.position,
                source_bytes: b.source_bytes,
            }),
        })
    }
}

/// A batch whose position equals the one it was read from is refused.
fn advances(
    position: &[u8],
    batch: Option<SourceBatch>,
) -> Result<Option<SourceBatch>, SourceRefusal> {
    match batch {
        Some(b) if b.position == position => Err(SourceRefusal {
            label: "unexpected_reply",
            job_reason: None,
            message: "the source's reply didn't move the import forward. Check that the source \
                      is a supported database, then try again."
                .into(),
        }),
        b => Ok(b),
    }
}

impl Rec {
    /// The record as an unverified info dict, when it's a torrent.
    fn info(&self) -> Option<lodestar_metainfo::Info> {
        match self {
            Rec::Magnetico(magnetico::Record::Torrent(t)) => Some(t.info()),
            Rec::Bitmagnet(bitmagnet::Record::Torrent(t)) => Some(t.info()),
            _ => None,
        }
    }

    /// The IMP-1 torrent record, by the adapter's own mapping.
    fn torrent<'a>(&self, p: &'a Prepared, d: Decision<'a>) -> Option<ImportTorrent<'a>> {
        match self {
            Rec::Magnetico(magnetico::Record::Torrent(t)) => Some(t.import(p, d)),
            Rec::Bitmagnet(bitmagnet::Record::Torrent(t)) => Some(t.import(p, d)),
            _ => None,
        }
    }

    /// The IMP-1 candidate record, by the adapter's own mapping.
    fn candidate<'a>(&'a self, d: Decision<'a>) -> Option<ImportCandidate<'a>> {
        match self {
            Rec::Magnetico(magnetico::Record::Candidate(c)) => Some(c.import(d)),
            Rec::Bitmagnet(bitmagnet::Record::Candidate(c)) => Some(c.import(d)),
            _ => None,
        }
    }
}

/// The filter a run judges records with.
#[derive(Clone, Copy)]
pub struct Filter<'a> {
    pub engine: &'a Engine,
    /// Seals the name of a record the filter quarantines. Without one a
    /// quarantine keeps no name.
    pub sealer: Option<&'a Sealer>,
    /// How long a quarantine lasts.
    pub quarantine_secs: i64,
    /// The classification-rules generation ([`Store::class_gen`]) read
    /// *before* the engine's rules were loaded, as the writer reads it: if
    /// the rules change during the run, the store marks the new rows for
    /// enriching again.
    pub class_gen: i64,
}

impl std::fmt::Debug for Filter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Filter")
            .field("version", &self.engine.version)
            .field("sealer", &self.sealer.is_some())
            .finish_non_exhaustive()
    }
}

/// What a run may do besides reading.
#[derive(Clone, Copy)]
pub struct Options<'a> {
    /// The adapter's registered source ([`Store::register_source`] under
    /// the adapter's name).
    pub source: SourceId,
    pub filter: Filter<'a>,
    /// Set to stop between batches: the job is paused. Also cancel the
    /// adapter's running read ([`Adapter::canceller`]) to stop sooner.
    pub stop: &'a AtomicBool,
    /// Pause once this run has committed this many records (rounded up to
    /// a whole batch): a pilot of a big source.
    pub limit: Option<u64>,
    /// The clock, in Unix seconds.
    pub now: fn() -> i64,
    /// Called after each committed batch with the job's counters.
    pub progress: Option<&'a dyn Fn(&ImportCounters)>,
    /// Threads that prepare and judge a batch's records, at most
    /// [`MAX_PREPARE_THREADS`]; `0` takes the machine's cores. The rows and
    /// counters are the same whatever the number (X-import-rate-1m).
    pub threads: usize,
    /// Asked ahead of each batch's read: whether the store has room for
    /// one more. When it says no, the job blocks for space
    /// ([`Reason::NoSpace`]) with nothing more read or committed.
    pub room: Option<&'a dyn Fn() -> bool>,
}

impl std::fmt::Debug for Options<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("source", &self.source)
            .field("filter", &self.filter)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The source is exhausted: the job waits for the index (`indexing`).
    Exhausted,
    /// Stopped by you, or at the limit: paused, resumable.
    Paused,
    /// Blocked with a reason; resuming checks it again.
    Blocked(Reason),
    /// The source can't be imported (an unsupported or refused source).
    Failed,
    /// The job wasn't running when the run started or a batch committed
    /// (paused, blocked or finished elsewhere). Nothing was lost.
    NotRunning(Control),
}

/// What one run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub ended: Ended,
    /// The adapter's refusal label, when a refusal ended the run.
    pub refusal: Option<SourceRefusal>,
    /// Batches this run committed.
    pub batches: u64,
    /// Records this run committed.
    pub records: u64,
    /// The job's persisted counters after the run (all runs).
    pub counters: ImportCounters,
    /// This run's per-reason counts: the adapter's findings, plus
    /// `prepare_rejected` for torrents the store couldn't prepare
    /// (committed as invalid).
    pub findings: BTreeMap<&'static str, u64>,
}

/// A run that couldn't go on: a store error (the job is blocked with
/// `store_error` where that could still be written), or a job that can't
/// run at all.
#[derive(Debug)]
pub enum DriverError {
    Store(Error),
    /// The job isn't this adapter's, or is finished.
    Job(&'static str),
    /// A test's injected crash.
    #[cfg(test)]
    Crash(Fault),
}

impl std::fmt::Display for DriverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DriverError::Store(e) => e.fmt(f),
            DriverError::Job(m) => f.write_str(m),
            #[cfg(test)]
            DriverError::Crash(at) => write!(f, "crash at {at:?}"),
        }
    }
}

impl std::error::Error for DriverError {}

impl From<Error> for DriverError {
    fn from(e: Error) -> Self {
        DriverError::Store(e)
    }
}

/// Where a test crashes the driver.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// A batch is in hand; nothing of it committed. Read just now, nothing
    /// is judged yet; read ahead, it's judged already.
    AfterRead,
    /// Half the batch's records are judged (read ahead: all of them).
    MidBatch,
    /// Everything judged, just before the commit.
    BeforeCommit,
    /// Committed, before the driver moves its cursor.
    AfterCommit,
}

#[cfg(test)]
thread_local! {
    /// `(fault, batch)`: crash there in the run's nth batch (from 1).
    pub(crate) static CRASH: std::cell::Cell<Option<(Fault, u64)>> =
        const { std::cell::Cell::new(None) };
    /// Runs at every fault point: a change made elsewhere mid-run.
    #[allow(clippy::type_complexity)]
    pub(crate) static HOOK: std::cell::RefCell<Option<Box<dyn FnMut(Fault, u64)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Off: every batch is read after the one before it commits, as with an
    /// always-adult source set (the read-ahead's parity test).
    pub(crate) static READ_AHEAD: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// Batches read ahead and judged while the one before them committed.
    pub(crate) static STAGED_AHEAD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether a run reads each batch ahead, while the one before it commits:
/// only when judging reads nothing from the store.
fn reads_ahead(store: &Store) -> bool {
    #[cfg(test)]
    if !READ_AHEAD.with(std::cell::Cell::get) {
        return false;
    }
    !store.adult_finders_read()
}

fn crash(at: Fault, batch: u64) -> Result<(), DriverError> {
    #[cfg(test)]
    HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().as_mut() {
            f(at, batch);
        }
    });
    #[cfg(test)]
    if CRASH.with(|c| c.get()) == Some((at, batch)) {
        return Err(DriverError::Crash(at));
    }
    let _ = (at, batch);
    Ok(())
}

/// One filter decision, owned until the batch is built.
struct Hit {
    rule: String,
    action: u8,
    held: Option<Held>,
    sealed: Option<Vec<u8>>,
    evidence: Vec<u8>,
    adult_hold: bool,
}

/// A record judged: what the store needs besides the record itself.
#[derive(Default)]
struct Judged {
    hashes: Vec<[u8; 20]>,
    hits: Vec<Hit>,
    marks: i64,
    /// The hash a hash rule's decision matched.
    matched: Option<[u8; 20]>,
    /// As [`Decision::core_beneath`], looked for where a torrent is stored
    /// that the hold reaches ([`cores_beneath`]).
    core_beneath: bool,
}

impl Judged {
    fn hold(&self) -> Option<&Hit> {
        self.hits.iter().find(|h| h.held.is_some())
    }

    /// How firm the child-safety core's hold on it is, as the filter ranks
    /// them (`lodestar_filter::stricter`): the floor, too large to judge
    /// (CS-0a), the action, an Adult-only rule. Of equals, an adult hold.
    /// `None` without one.
    fn core_hold(&self) -> Option<(bool, bool, u8, bool, bool)> {
        let held = self.hold()?;
        let rule = CoreRule::from_id(&held.rule)?;
        Some((
            rule.floor(),
            rule == CoreRule::Cs0a,
            held.action,
            rule.adult_only(),
            held.adult_hold,
        ))
    }
}

/// Runs the job until its source is exhausted, it's stopped, or a refusal
/// or store error ends it. The job must be running (`resume` it first).
///
/// An offline caller, with the server stopped, may tune the store's
/// connection for it first ([`Store::set_bulk_writes`]): the store's own
/// connection settings are left as they are here.
pub async fn run(
    store: &mut Store,
    job_id: i64,
    adapter: &mut Adapter,
    opts: &Options<'_>,
) -> Result<Report, DriverError> {
    let mut job = load(store, job_id)?;
    if job.adapter != adapter.name() {
        return Err(DriverError::Job("the import job is another adapter's"));
    }
    if job.is_finished() {
        return Err(DriverError::Job("the import job has finished"));
    }
    let mut report = Report {
        ended: Ended::Exhausted,
        refusal: None,
        batches: 0,
        records: 0,
        counters: job.counters,
        findings: BTreeMap::new(),
    };
    if job.control != Control::Running {
        report.ended = Ended::NotRunning(job.control);
        return Ok(report);
    }
    // The source must be the one the job (and so its cursor) is bound to.
    let (dataset, schema_sig) = adapter.identity();
    if job.dataset != dataset || job.schema_sig != schema_sig {
        job = store.block_import_job(job.id, job.revision, Reason::SourceChanged, (opts.now)())?;
        report.ended = Ended::Blocked(Reason::SourceChanged);
        report.counters = job.counters;
        return Ok(report);
    }
    for phase in [Phase::Ready, Phase::Reading] {
        if job.phase.code() < phase.code() {
            job = store.set_import_phase(job.id, job.revision, phase, (opts.now)())?;
        }
    }
    let threads = match opts.threads {
        0 => prepare_threads(),
        n => n.min(MAX_PREPARE_THREADS),
    };
    let mut preparers: Vec<Preparer> = (0..threads).map(|_| store.preparer()).collect();
    // The next batch is read before this one commits, then prepared and
    // judged while it commits (X-import-throughput), unless judging needs
    // the store: with an always-adult source set, a batch's claims are read
    // after the batch before it commits, as before.
    let read_ahead = reads_ahead(store);
    let mut ahead: Option<Ahead> = None;
    // A batch judged with your corrections as they were before one moved:
    // judged again, before the one read ahead.
    let mut again: Option<(i64, SourceBatch, Staged)> = None;
    let mut seq = job.seq;
    let mut position = job.position.clone();
    loop {
        if job.phase.code() > Phase::Committing.code() {
            break;
        }
        if opts.stop.load(Ordering::Relaxed) || opts.limit.is_some_and(|l| report.records >= l) {
            return pause(store, job.id, report, opts);
        }
        let now = (opts.now)();
        if opts.room.is_some_and(|room| !room()) {
            report.ended = Ended::Blocked(Reason::NoSpace);
            return match change(store, job.id, |s, j| {
                s.block_import_job(j.id, j.revision, Reason::NoSpace, now)
            })? {
                Ok(j) => {
                    report.counters = j.counters;
                    Ok(report)
                }
                Err(c) => not_running(store, job.id, report, c),
            };
        }
        // A batch read ahead was read from this position, and is judged
        // already when the source gave one.
        let next = match again.take() {
            Some((now, batch, staged)) => Some((now, Ok(Some(batch)), Some(staged))),
            None => ahead.take().map(|a| (a.now, a.read, a.staged)),
        };
        let (now, read, staged) = match next {
            Some(next) => next,
            None => {
                let read = adapter
                    .read(&position, now)
                    .await
                    .and_then(|b| advances(&position, b));
                (now, read, None)
            }
        };
        let batch = match read {
            Ok(Some(b)) => b,
            Ok(None) => {
                // Exhausted: everything is committed, so the job waits for
                // the index.
                for phase in [Phase::Committing, Phase::Indexing] {
                    if load(store, job.id)?.phase.code() < phase.code() {
                        match change(store, job.id, |s, j| {
                            s.set_import_phase(j.id, j.revision, phase, now)
                        })? {
                            Ok(j) => job = j,
                            Err(c) => return not_running(store, job.id, report, c),
                        }
                    }
                }
                report.counters = job.counters;
                return Ok(report);
            }
            Err(r) if r.label == "cancelled" => return pause(store, job.id, report, opts),
            Err(r) => {
                let changed = match r.job_reason {
                    Some(reason) => {
                        report.ended = Ended::Blocked(reason);
                        change(store, job.id, |s, j| {
                            s.block_import_job(j.id, j.revision, reason, now)
                        })?
                    }
                    None => {
                        report.ended = Ended::Failed;
                        change(store, job.id, |s, j| {
                            s.fail_import_job(j.id, j.revision, Reason::SourceUnavailable, now)
                        })?
                    }
                };
                report.refusal = Some(r);
                return match changed {
                    Ok(j) => {
                        report.counters = j.counters;
                        Ok(report)
                    }
                    Err(c) => not_running(store, job.id, report, c),
                };
            }
        };
        let n = report.batches + 1;
        crash(Fault::AfterRead, n)?;
        let mut staged = match staged {
            Some(staged) => {
                crash(Fault::MidBatch, n)?;
                staged
            }
            None => stage(
                &mut preparers,
                &batch.records,
                &opts.filter,
                now,
                // Claimed by an always-adult source (an unverified item
                // under its hash): judged and stored as adult
                // (X-source-adult-2). A read error counts as adult; the
                // commit's own reads fail the same way.
                |hashes| store.adult_finders(hashes).map_or(true, |b| b != 0),
                || crash(Fault::MidBatch, n),
            )?,
        };
        let holds_gen = follow_corrections(store, &opts.filter, &batch.records, &mut staged, now)?;
        let Staged {
            prepared,
            judged,
            prepare_rejected,
            ..
        } = &staged;
        let prepare_rejected = *prepare_rejected;
        let quarantine_until = now.saturating_add(opts.filter.quarantine_secs);
        let filtered: Vec<Vec<Filtered<'_>>> = judged
            .iter()
            .map(|j| {
                j.hits
                    .iter()
                    .map(|h| Filtered {
                        hashes: &j.hashes,
                        rule: &h.rule,
                        action: h.action | LISTED,
                        held: h.held,
                        sealed: h.sealed.as_deref(),
                        evidence: &h.evidence,
                        at: now,
                        expires_at: quarantine_until,
                        adult_hold: h.adult_hold,
                    })
                    .collect()
            })
            .collect();
        let records: Vec<ImportRecord<'_>> = batch
            .records
            .iter()
            .zip(prepared)
            .zip(judged.iter().zip(&filtered))
            .map(|((rec, p), (j, hits))| {
                let d = Decision {
                    hits,
                    marks: j.marks,
                    matched: j.matched,
                    core_beneath: j.core_beneath,
                };
                match p {
                    Some(p) => rec.torrent(p, d).map(ImportRecord::Torrent),
                    None => rec.candidate(d).map(ImportRecord::Candidate),
                }
                .unwrap_or(ImportRecord::Invalid)
            })
            .collect();
        crash(Fault::BeforeCommit, n)?;
        let commit = ImportBatch {
            job: job.id,
            seq: seq + 1,
            position: &batch.position,
            source: opts.source,
            source_bytes: batch.source_bytes,
            at: now,
            class_gen: Some(opts.filter.class_gen),
            lists_epoch: Some(opts.filter.engine.lists_epoch),
            records: &records,
        };
        // Not ahead of a stop, or of the batch that reaches the limit.
        let committed = if read_ahead
            && ahead.is_none()
            && !opts.stop.load(Ordering::Relaxed)
            && !opts
                .limit
                .is_some_and(|l| report.records + records.len() as u64 >= l)
        {
            let next_now = (opts.now)();
            let next = adapter
                .read(&batch.position, next_now)
                .await
                .and_then(|b| advances(&batch.position, b));
            match next {
                Ok(Some(next)) => {
                    // The one writer commits on this thread; the next batch
                    // is prepared and judged on the others meanwhile. Its
                    // claims are none: no always-adult source is set.
                    let filter = &opts.filter;
                    let (committed, staged) = std::thread::scope(|s| {
                        let staging = s.spawn(|| {
                            stage(
                                &mut preparers,
                                &next.records,
                                filter,
                                next_now,
                                |_| false,
                                || Ok(()),
                            )
                        });
                        let committed = store.commit_import_batch_at(&commit, holds_gen);
                        let staged = staging
                            .join()
                            .unwrap_or_else(|e| std::panic::resume_unwind(e));
                        (committed, staged)
                    });
                    ahead = Some(Ahead {
                        now: next_now,
                        read: Ok(Some(next)),
                        staged: Some(staged?),
                    });
                    #[cfg(test)]
                    STAGED_AHEAD.with(|c| c.set(c.get() + 1));
                    committed
                }
                // The source's end, or a refusal: it ends the run once
                // this batch is committed, as if read after it.
                next => {
                    ahead = Some(Ahead {
                        now: next_now,
                        read: next,
                        staged: None,
                    });
                    store.commit_import_batch_at(&commit, holds_gen)
                }
            }
        } else {
            store.commit_import_batch_at(&commit, holds_gen)
        };
        match committed {
            Ok(BatchCommitted::Committed { counters, .. }) => {
                crash(Fault::AfterCommit, n)?;
                seq += 1;
                position = batch.position;
                report.batches += 1;
                report.records += records.len() as u64;
                report.counters = counters;
                if let Some(p) = opts.progress {
                    p(&counters);
                }
                for (label, count) in &batch.findings {
                    *report.findings.entry(label).or_default() += count;
                }
                if prepare_rejected > 0 {
                    *report.findings.entry("prepare_rejected").or_default() += prepare_rejected;
                }
            }
            // Already committed: carry on from what the store holds, and
            // read again from there.
            Ok(BatchCommitted::Replayed { .. }) => {
                ahead = None;
                let j = load(store, job.id)?;
                (seq, position) = (j.seq, j.position);
            }
            // Nothing was written: judged again with your corrections as
            // they are now.
            Err(Error::CorrectionsMoved) => {
                again = Some((now, batch, staged));
                continue;
            }
            Err(Error::ImportNotRunning) => {
                let j = load(store, job.id)?;
                report.ended = Ended::NotRunning(j.control);
                report.counters = j.counters;
                return Ok(report);
            }
            Err(e) => {
                // Best effort: a store that can't commit may not take the
                // block either; the restart's interrupt covers that.
                if let Ok(j) = load(store, job.id) {
                    let _ = store.block_import_job(j.id, j.revision, Reason::StoreError, now);
                }
                return Err(e.into());
            }
        }
        job = load(store, job.id)?;
    }
    report.counters = job.counters;
    Ok(report)
}

/// A batch read ahead of the one committing: what its read gave, and,
/// when that was records, the records prepared and judged.
struct Ahead {
    now: i64,
    read: Result<Option<SourceBatch>, SourceRefusal>,
    staged: Option<Staged>,
}

/// A batch's records prepared and judged, in the batch's order.
struct Staged {
    prepared: Vec<Option<Prepared>>,
    judged: Vec<Judged>,
    /// Your correction each was judged with ([`follow_corrections`]).
    corrected: Vec<ClassCorrection>,
    /// Torrents the store couldn't prepare: committed as invalid.
    prepare_rejected: u64,
}

/// Judges again each torrent in `staged` that's over a stored one you
/// corrected, with your correction of it (§20.9), as the writer judges a
/// fetched one. Runs on the writer's thread, once the batch before it is
/// committed. Returns the classification generation the corrections were
/// read at when a record is held, for the commit to check.
fn follow_corrections(
    store: &Store,
    filter: &Filter<'_>,
    records: &[Rec],
    staged: &mut Staged,
    now: i64,
) -> Result<Option<i64>, DriverError> {
    let generation = store.class_gen()?;
    let any = !store.corrections(1)?.is_empty();
    let rows = records.iter().zip(&mut staged.prepared);
    for ((rec, p), (j, with)) in rows.zip(staged.judged.iter_mut().zip(&mut staged.corrected)) {
        let Some(p) = p else { continue };
        let own = if any {
            store.correction_over(&j.hashes)?
        } else {
            ClassCorrection::default()
        };
        if own == *with {
            continue;
        }
        let Some(info) = rec.info() else { continue };
        let hashes: Vec<_> = p.swarm_hashes().collect();
        // A read error counts as adult, as when it was first judged.
        let adult = store.adult_finders(&hashes).map_or(true, |b| b != 0);
        *j = judge_corrected(filter, p, &info, rec, adult, own, now);
        *with = own;
    }
    cores_beneath(store, filter, records, staged, now)?;
    // A record without files reads corrections in the batch's transaction.
    let mut torrents = staged.judged.iter().zip(&staged.prepared);
    let held = torrents.any(|(j, p)| p.is_some() && j.hits.iter().any(|h| h.held.is_some()));
    Ok(held.then_some(generation))
}

/// `engine` with nothing that can name a hold in the core's place: none of
/// your rules, the packs or the lists.
fn core_only(engine: &Engine) -> Engine {
    let mut core = engine.clone();
    core.rules = Default::default();
    core.packs = Default::default();
    core.lists = Vec::new();
    core
}

/// Looks beneath each hold in `staged` that a rule of yours, a pack or a
/// list names, where it reaches a stored torrent: whether the child-safety
/// core holds the record too, with your correction or without it.
fn cores_beneath(
    store: &Store,
    filter: &Filter<'_>,
    records: &[Rec],
    staged: &mut Staged,
    now: i64,
) -> Result<(), DriverError> {
    let core = std::cell::OnceCell::new();
    let rows = records.iter().zip(&mut staged.prepared);
    for ((rec, p), (j, own)) in rows.zip(staged.judged.iter_mut().zip(&staged.corrected)) {
        j.core_beneath = false;
        if j.hold().is_none() || j.core_hold().is_some() || !store.stored_under(&j.hashes)? {
            continue;
        }
        let core = Filter {
            engine: core.get_or_init(|| core_only(filter.engine)),
            ..*filter
        };
        j.core_beneath = match (p, rec.info()) {
            (Some(p), Some(info)) => {
                let hashes: Vec<_> = p.swarm_hashes().collect();
                let adult = store.adult_finders(&hashes).map_or(true, |b| b != 0);
                let none = ClassCorrection::default();
                let mut holds = |own| {
                    let j = judge_torrent(&core, p, &info, rec, adult, own, now);
                    j.core_hold().is_some()
                };
                holds(none) || (*own != none && holds(*own))
            }
            _ => judge_candidate(&core, rec, now).core_hold().is_some(),
        };
    }
    Ok(())
}

/// Prepares and judges a batch's records. Preparing (the file tree's
/// encoding and compression) and judging are most of a record's cost and
/// need no store: they run on several threads, each record on its own,
/// and every result keeps the batch's order.
///
/// `adult` says whether an always-adult source claims a prepared torrent
/// (from the store, on the writer's thread); `mid` runs halfway through
/// the records, before they're judged (the crash tests' `MidBatch`).
fn stage(
    preparers: &mut [Preparer],
    records: &[Rec],
    filter: &Filter<'_>,
    now: i64,
    adult: impl Fn(&[lodestar_metainfo::InfoHash]) -> bool,
    mid: impl Fn() -> Result<(), DriverError>,
) -> Result<Staged, DriverError> {
    let ready = prepare_all(preparers, records);
    let mut work = Vec::with_capacity(ready.len());
    let mut prepare_rejected = 0;
    for (i, ready) in ready.into_iter().enumerate() {
        if i == records.len() / 2 {
            mid()?;
        }
        let job = match ready {
            Some((info, Ok(p))) => {
                let hashes: Vec<_> = p.swarm_hashes().collect();
                let adult = adult(&hashes);
                Judge::Torrent(Box::new((p, info, adult)))
            }
            // A record the store can't prepare is committed as invalid
            // (IMP-2).
            Some((_, Err(_))) => {
                prepare_rejected += 1;
                Judge::Invalid
            }
            None => Judge::Candidate,
        };
        work.push((&records[i], job));
    }
    let (prepared, judged) = par_map(work, preparers.len(), |(rec, job)| match job {
        Judge::Torrent(t) => {
            let (mut p, info, adult) = *t;
            let own = ClassCorrection::default();
            let j = judge_torrent(filter, &mut p, &info, rec, adult, own, now);
            (Some(p), j)
        }
        Judge::Invalid => (None, Judged::default()),
        Judge::Candidate => (None, judge_candidate(filter, rec, now)),
    })
    .into_iter()
    .unzip();
    Ok(Staged {
        corrected: vec![ClassCorrection::default(); records.len()],
        prepared,
        judged,
        prepare_rejected,
    })
}

/// Threads that prepare a batch's records: the machine's cores, at most
/// [`MAX_PREPARE_THREADS`]. The writer (this thread) reads the store and
/// commits.
fn prepare_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, MAX_PREPARE_THREADS)
}

/// The most threads [`prepare_all`] uses. Past four, the single writer is
/// the limit (X-import-rate-1m).
const MAX_PREPARE_THREADS: usize = 4;

/// One record's judging, once it's prepared and its claims are read.
enum Judge {
    /// A prepared torrent, its info dict, and whether an always-adult
    /// source claims it.
    Torrent(Box<(Prepared, lodestar_metainfo::Info, bool)>),
    /// No info dict: judged as a candidate.
    Candidate,
    /// The store refused to prepare it: committed as invalid.
    Invalid,
}

/// `f` over `items` on up to `threads` threads, one contiguous run each,
/// with the results in the items' order. Few items run on this thread.
fn par_map<T: Send, R: Send>(items: Vec<T>, threads: usize, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    if threads < 2 || items.len() < MIN_PARALLEL_RECORDS {
        return items.into_iter().map(f).collect();
    }
    let per = items.len().div_ceil(threads);
    let mut runs = Vec::with_capacity(threads);
    let mut rest = items.into_iter();
    loop {
        let run: Vec<T> = rest.by_ref().take(per).collect();
        if run.is_empty() {
            break;
        }
        runs.push(run);
    }
    let f = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = runs
            .into_iter()
            .map(|run| s.spawn(move || run.into_iter().map(f).collect::<Vec<R>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    })
}

/// Batches smaller than this are prepared and judged on this thread alone.
const MIN_PARALLEL_RECORDS: usize = 64;

/// Each record's info dict and its prepared rows (`None` for a record with
/// no info dict, which is judged as a candidate), in the records' order.
/// The records are split into one contiguous run per preparer; a preparer
/// gives the same rows whichever thread it runs on.
fn prepare_all(
    preparers: &mut [Preparer],
    records: &[Rec],
) -> Vec<Option<(lodestar_metainfo::Info, Result<Prepared, Error>)>> {
    let one = |preparer: &mut Preparer, recs: &[Rec]| {
        recs.iter()
            .map(|rec| {
                rec.info().map(|info| {
                    let p = preparer.prepare(&info, None);
                    (info, p)
                })
            })
            .collect::<Vec<_>>()
    };
    if preparers.len() < 2 || records.len() < MIN_PARALLEL_RECORDS {
        return one(&mut preparers[0], records);
    }
    let per = records.len().div_ceil(preparers.len());
    std::thread::scope(|s| {
        let runs: Vec<_> = records
            .chunks(per)
            .zip(preparers.iter_mut())
            .map(|(recs, preparer)| s.spawn(move || one(preparer, recs)))
            .collect();
        runs.into_iter()
            .flat_map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    })
}

fn load(store: &Store, id: i64) -> Result<ImportJob, DriverError> {
    store
        .import_job(id)?
        .ok_or(DriverError::Job("no such import job"))
}

fn pause(
    store: &mut Store,
    id: i64,
    mut report: Report,
    opts: &Options<'_>,
) -> Result<Report, DriverError> {
    let now = (opts.now)();
    match change(store, id, |s, j| s.pause_import_job(j.id, j.revision, now))? {
        Ok(j) => {
            report.ended = Ended::Paused;
            report.counters = j.counters;
            Ok(report)
        }
        Err(c) => not_running(store, id, report, c),
    }
}

/// One job change the driver makes. When the store refuses it because the
/// job was paused, cancelled or finished elsewhere meanwhile, that's
/// `Ok(Err(control))`: a truthful [`Ended::NotRunning`], not a fault.
fn change(
    store: &mut Store,
    id: i64,
    f: impl FnOnce(&mut Store, &ImportJob) -> lodestar_store::Result<ImportJob>,
) -> Result<Result<ImportJob, Control>, DriverError> {
    let j = load(store, id)?;
    match f(store, &j) {
        Ok(j) => Ok(Ok(j)),
        Err(e @ Error::Invalid(_)) => {
            let now = load(store, id)?;
            if now.control != Control::Running || now.is_finished() {
                Ok(Err(now.control))
            } else {
                Err(e.into())
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn not_running(
    store: &Store,
    id: i64,
    mut report: Report,
    control: Control,
) -> Result<Report, DriverError> {
    report.ended = Ended::NotRunning(control);
    report.counters = load(store, id)?.counters;
    Ok(report)
}

/// A torrent record through enrichment and the filter, as ingest judges a
/// fetched one (`pipeline::worker::prepare_one`): the hash lists first,
/// then the name and files.
///
/// `adult`: an always-adult source has claimed it, so it's stored adult
/// and judged as adult too, the stricter verdict standing
/// ([`reclassify::judge_source_adult`]). The store gives the row that
/// source's bit in the commit, so it stays adult.
///
/// `own`: your correction of the stored torrent it's over. Is adult is
/// judged as adult too, Not junk with no junk score, and Not adult changes
/// the type only.
fn judge_torrent(
    filter: &Filter<'_>,
    p: &mut Prepared,
    info: &lodestar_metainfo::Info,
    rec: &Rec,
    adult: bool,
    own: ClassCorrection,
    now: i64,
) -> Judged {
    let adult = adult || own.adult == Some(true);
    let hashes: Vec<[u8; 20]> = p.swarm_hashes().map(|h| h.0).collect();
    let files = file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(info),
    );
    let read = Correction {
        adult: None,
        not_junk: own.not_junk,
    };
    let (enriched, class) = enrich_corrected(&p.name, &files, read);
    p.enrichment = Some(enriched);
    let import = rec.torrent(
        p,
        Decision {
            hits: &[],
            marks: 0,
            matched: None,
            core_beneath: false,
        },
    );
    let source_at = import.as_ref().and_then(|t| t.source_at);
    // Judged as the commit will store it: a partial record's list is
    // marked partial (`lodestar_store::import`).
    let partial = import
        .as_ref()
        .is_some_and(|t| t.completeness == lodestar_store::import::Completeness::Partial);
    let flags = p.flags
        | if partial {
            lodestar_store::flags::FILES_PARTIAL
        } else {
            0
        };
    let facts = Facts {
        class: &class,
        size: p.size,
        piece_len: p.piece_len,
        flags,
        discovered_at: source_at.filter(|at| (1..=now).contains(at)).unwrap_or(now),
        now,
    };
    let item = Item {
        hashes: &hashes,
        name: &p.name,
        files: &files,
        content_type: class.content_type,
    };
    // A hash on the floor's or a dropping list first, either way, as
    // `judge_with_rules` and the pipeline's claims judge do; then, for a
    // claimed record, both readings, so a Not adult rule never un-adults it.
    // Each of its other readings is judged the same way, and the heaviest
    // verdict stands; what the rules change is the kept reading's.
    let judge = |item: &Item<'_>| match filter.engine.blocked_hash(item.hashes) {
        None if adult => reclassify::judge_source_adult(filter.engine, item, &facts, now),
        _ => reclassify::judge_with_rules(filter.engine, item, &class, &facts, now),
    };
    let (verdict, fix) = judge(&item);
    let other = lodestar_filter::readings::Other::of(&p.name, &files, p.legacy_encoding());
    let verdict = other.heaviest(filter.engine, &item, verdict, |alt| judge(alt).0);
    let fix = match own.adult {
        Some(_) => reclassify::rule_fix(own.adult, &class),
        None => fix,
    };
    // Your correction, your classification rule or the source changes
    // what's stored (§20.9).
    if fix.is_some() {
        let c = Correction { adult: fix, ..read };
        p.enrichment = Some(enrich_corrected(&p.name, &files, c).0);
    }
    judged(filter, hashes, &p.name, verdict, fix)
}

/// [`judge_torrent`] with your correction `own`, which never lifts a hold
/// by the child-safety core, as the writer's commit judges one: the record
/// is judged without it too, and a hold the core makes then stands.
fn judge_corrected(
    filter: &Filter<'_>,
    p: &mut Prepared,
    info: &lodestar_metainfo::Info,
    rec: &Rec,
    adult: bool,
    own: ClassCorrection,
    now: i64,
) -> Judged {
    let none = ClassCorrection::default();
    if own == none {
        return judge_torrent(filter, p, info, rec, adult, none, now);
    }
    let mut plain = judge_torrent(filter, p, info, rec, adult, none, now);
    let beneath = plain.hold().is_some() && plain.core_hold().is_none();
    if beneath {
        // A rule of yours, a pack or a list is named: the core's own beneath.
        let engine = core_only(filter.engine);
        let core = Filter {
            engine: &engine,
            ..*filter
        };
        plain = judge_torrent(&core, p, info, rec, adult, none, now);
    }
    let with = judge_torrent(filter, p, info, rec, adult, own, now);
    // One beneath gives way to a drop, as it did without your correction.
    let drops = |j: &Judged| j.hold().is_some_and(|h| h.held == Some(Held::Tombstone));
    let stands = beneath && drops(&with);
    if plain.core_hold() > with.core_hold() && !stands {
        plain
    } else {
        with
    }
}

/// A candidate through the filter, as the writer's refile sweep judges it
/// (`lodestar_filter::reclassify::judge_candidate`).
fn judge_candidate(filter: &Filter<'_>, rec: &Rec, now: i64) -> Judged {
    let Some(c) = rec.candidate(Decision {
        hits: &[],
        marks: 0,
        matched: None,
        core_beneath: false,
    }) else {
        return Judged::default();
    };
    let name = c.name.map(String::from_utf8_lossy).unwrap_or_default();
    let base = reclassify::Candidate {
        hash: c.hash.0,
        hash_v2: c.hash_v2.map(|h| h.0),
        name: "",
        size: c.size,
        source_at: c.source_at,
    };
    let j = reclassify::judge_candidate(
        filter.engine,
        reclassify::Candidate {
            name: &name,
            ..base
        },
        now,
    );
    // Judged in each of its name's readings too; what the rules change is
    // the kept reading's.
    let raw = c.name.unwrap_or_default();
    let verdict =
        lodestar_filter::readings::heaviest_of_bytes(filter.engine, raw, &name, j.verdict, |n| {
            reclassify::judge_candidate(
                filter.engine,
                reclassify::Candidate { name: n, ..base },
                now,
            )
            .verdict
        });
    judged(filter, j.hashes, &name, verdict, j.fix)
}

/// The hits to record, as the writer records ingest's (one per decision,
/// held, marked or shadow), and the marks of a record that's kept.
fn judged(
    filter: &Filter<'_>,
    hashes: Vec<[u8; 20]>,
    name: &str,
    verdict: Verdict,
    fix: Option<bool>,
) -> Judged {
    let held = match verdict.decision.as_ref().map(|d| d.action) {
        Some(Action::Drop) => Some(Held::Tombstone),
        Some(Action::Quarantine) => Some(Held::Quarantine),
        _ => None,
    };
    let marks = match verdict.decision.as_ref().map(|d| d.action) {
        Some(Action::Hide) => flags::HIDDEN,
        Some(Action::Demote) => flags::DEMOTED,
        Some(Action::Flag) => flags::FLAGGED,
        _ => 0,
    };
    let sealed = (held == Some(Held::Quarantine))
        .then(|| filter.sealer.and_then(|s| s.seal(name).ok()))
        .flatten();
    let mut hits = Vec::new();
    if let Some(d) = &verdict.decision {
        hits.push(Hit {
            rule: d.rule.id(),
            action: d.action.code(),
            held,
            sealed: sealed.clone(),
            evidence: d.evidence_codes(),
            // Held by the Adult-only core only because your rule made it
            // adult: a tombstone when the quarantine ends (§20.9).
            adult_hold: fix == Some(true) && adult_hold(d),
        });
    }
    for d in &verdict.shadow {
        hits.push(Hit {
            rule: d.rule.id(),
            action: d.action.code() | SHADOW,
            held: None,
            sealed: None,
            evidence: d.evidence_codes(),
            adult_hold: false,
        });
    }
    // From the decision that stands: a hash rule's hit there names the
    // hash; any other leaves it unnamed, judged as a content rule's.
    let matched = verdict
        .decision
        .as_ref()
        .and_then(|d| filter.engine.matched_hash(d, &hashes));
    Judged {
        hashes,
        hits,
        marks,
        matched,
        core_beneath: false,
    }
}

#[cfg(test)]
mod tests;
