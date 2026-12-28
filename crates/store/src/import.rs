//! Imports (IMP-1, `docs/decisions/2026-10-30-IMP-1.md`; plan §6–§7):
//! durable jobs bound to a source identity, and the commit of one
//! destination batch.
//!
//! - **One transaction per batch,** on the store's single writer: the
//!   records with their provenance and quality, filter hits, reindex
//!   entries, the job's counters and its cursor. The caller acknowledges
//!   the source only after [`Store::commit_import_batch`] returns `Ok`. A
//!   batch at or below the cursor is [`BatchCommitted::Replayed`] and
//!   writes nothing, so a crash between commit and acknowledgement
//!   replays without counting twice.
//! - **Every record is checked** against tombstones, quarantine and the
//!   floor's hash list inside the transaction, whatever the caller's
//!   filter decision says: a decision can only make a record stricter.
//! - **An import never** downgrades a verified row, clears a private
//!   restriction, resurrects a tombstone or counts as a DHT discovery: a
//!   stored verified torrent only gains provenance.
//! - **Pause, cancel and blocking are truthful:** a batch commits only
//!   while its job is running, checked in the batch's own transaction.
//!
//! Credentials are never stored: a job holds a sealed secret's name.
//! `options` and the cursor's `position` are the adapter's opaque bytes;
//! they are never printed ([`ImportJob`]'s `Debug` gives their length).

use std::fmt;

use lodestar_metainfo::{InfoHash, InfoHashV2};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::{
    AdultMark, Error, Filtered, Held, Prepared, Result, SourceId, Store, add_sources, begin_write,
    filter, find_any, flags, insert_new, mark_adult_found, rules,
};

/// The version of this contract a job was created under.
pub const CONTRACT_VERSION: i64 = 1;
/// Longest adapter options blob.
pub const MAX_OPTIONS: usize = 4096;
/// Longest cursor position.
pub const MAX_POSITION: usize = 512;
/// Longest dataset id and schema signature.
pub const MAX_IDENTITY: usize = 64;
/// Longest candidate name, as the metainfo limit.
pub const MAX_NAME: usize = 4096;

/// Persisted enums: `code` is what's stored, append only.
macro_rules! codes {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $v:ident = $c:literal => $label:literal,)+ }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$vm])* $v = $c,)+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v,)+];

            pub fn code(self) -> i64 {
                self as i64
            }

            pub fn from_code(code: i64) -> Option<$name> {
                match code {
                    $($c => Some($name::$v),)+
                    _ => None,
                }
            }

            /// A fixed label, for logs, metrics and the API.
            pub fn label(self) -> &'static str {
                match self {
                    $($name::$v => $label,)+
                }
            }
        }
    };
}

codes! {
    /// Where a job is. Phases only move forward.
    Phase {
        Inspecting = 0 => "inspecting",
        Ready = 1 => "ready",
        /// Source batches are read and committed.
        Reading = 2 => "reading",
        /// The source is exhausted; the last batches drain.
        Committing = 3 => "committing",
        /// Everything is committed; waiting for the index to reach
        /// [`ImportJob::max_new_id`].
        Indexing = 4 => "indexing",
        Complete = 5 => "complete",
        /// Complete, with invalid records, dropped file rows or
        /// candidates to look at.
        CompleteWithIssues = 6 => "complete_with_issues",
    }
}

codes! {
    /// What's stopping a job, orthogonal to its phase.
    Control {
        /// Runnable.
        Running = 0 => "running",
        /// By you.
        Paused = 1 => "paused",
        /// With a [`Reason`]; resuming revalidates.
        Blocked = 2 => "blocked",
        Cancelled = 3 => "cancelled",
        Failed = 4 => "failed",
    }
}

codes! {
    /// Why a job is blocked or failed.
    Reason {
        NeedsCredentials = 0 => "needs_credentials",
        SourceChanged = 1 => "source_changed",
        SourceUnavailable = 2 => "source_unavailable",
        NoSpace = 3 => "no_space",
        /// It was running when the server stopped.
        Interrupted = 4 => "interrupted",
        StoreError = 5 => "store_error",
    }
}

codes! {
    /// How complete an imported row's file list is.
    Completeness {
        Unknown = 0 => "unknown",
        Partial = 1 => "partial",
        ReportedComplete = 2 => "reported_complete",
    }
}

codes! {
    /// Whether an imported row's metadata was checked against its hash.
    Verification {
        Unknown = 0 => "unknown",
        Unverified = 1 => "unverified",
        Verified = 2 => "verified",
        Conflicting = 3 => "conflicting",
    }
}

codes! {
    /// A record's declared privacy.
    Privacy {
        Unknown = 0 => "unknown",
        Public = 1 => "public",
        Private = 2 => "private",
    }
}

impl Privacy {
    /// The more restrictive of the two: private, then unknown, then
    /// public. So private is sticky.
    pub fn merge(self, other: Privacy) -> Privacy {
        let rank = |p: Privacy| match p {
            Privacy::Public => 0,
            Privacy::Unknown => 1,
            Privacy::Private => 2,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }
}

/// Repair reason bits (`import_quality.repair`, `import_candidates.missing`).
/// Recorded only: nothing schedules them yet (V14, CR-3).
pub mod repair {
    pub const MISSING_NAME: i64 = 1 << 0;
    pub const MISSING_SIZE: i64 = 1 << 1;
    pub const MISSING_FILES: i64 = 1 << 2;
    pub const INCONSISTENT_FILES: i64 = 1 << 3;
    pub const ALL: i64 = MISSING_NAME | MISSING_SIZE | MISSING_FILES | INCONSISTENT_FILES;
    /// Not a repair, and never in [`ALL`]: a row a source purge left
    /// behind, its info unknown and no job holding it. A fetch verified
    /// here makes it a plain row ([`crate::Store::write`]'s upgrade clears
    /// it with `flags::IMPORTED`); any other quality write drops it, as
    /// writes keep only [`ALL`]. Readers that predate it never act on it.
    pub const LEFT_BEHIND: i64 = 1 << 16;
}

/// A torrent's three independent states plus privacy.
///
/// Read through [`Store::import_quality`]: a row in `import_quality` wins;
/// without one, a torrent not flagged [`flags::IMPORTED`] was fetched from
/// the network (verified, complete, private only if its info dict says
/// so), and an imported one is a legacy import whose metadata is unknown,
/// except that a positive `info_size` shows a fetched and verified info
/// dict replaced it (the legacy importer always wrote 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quality {
    pub completeness: Completeness,
    pub verification: Verification,
    pub privacy: Privacy,
    /// [`repair`] bits.
    pub repair: i64,
}

/// A job's persisted counters. Parent records obey
/// [`ImportCounters::conserved`]; `files_dropped`, `partial` and
/// `source_bytes` are outside the sum.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportCounters {
    /// Parent records in committed batches.
    pub read: u64,
    pub new: u64,
    /// Already stored; provenance added.
    pub merged: u64,
    pub candidates: u64,
    /// Dropped by a filter rule, the floor or a tombstone.
    pub filtered: u64,
    pub quarantined: u64,
    pub invalid: u64,
    /// Malformed child rows the adapter dropped, whatever became of their
    /// parents.
    pub files_dropped: u64,
    /// New rows stored with a partial file list.
    pub partial: u64,
    /// Source bytes consumed by committed batches.
    pub source_bytes: u64,
}

impl ImportCounters {
    /// `read = new + merged + candidates + filtered + quarantined + invalid`.
    pub fn conserved(&self) -> bool {
        self.read
            == self.new
                + self.merged
                + self.candidates
                + self.filtered
                + self.quarantined
                + self.invalid
    }
}

/// One import job.
#[derive(Clone, PartialEq, Eq)]
pub struct ImportJob {
    pub id: i64,
    pub adapter: String,
    pub adapter_ver: i64,
    pub contract_ver: i64,
    pub dataset: Vec<u8>,
    pub schema_sig: Vec<u8>,
    pub phase: Phase,
    pub control: Control,
    pub reason: Option<Reason>,
    /// The adapter's options; never credentials.
    pub options: Vec<u8>,
    /// A sealed secret's name.
    pub credential: Option<String>,
    pub counters: ImportCounters,
    /// The last committed batch.
    pub seq: u64,
    /// Where the adapter resumes.
    pub position: Vec<u8>,
    /// The highest torrent id this job inserted.
    pub max_new_id: i64,
    /// This job's candidates still waiting (not stored, held or
    /// promoted since).
    pub open_candidates: u64,
    /// Bumped by every phase or control change, not by batches.
    pub revision: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
}

impl ImportJob {
    /// Cancelled, failed or complete: nothing changes it any more.
    pub fn is_finished(&self) -> bool {
        matches!(self.control, Control::Cancelled | Control::Failed)
            || matches!(self.phase, Phase::Complete | Phase::CompleteWithIssues)
    }
}

impl fmt::Debug for ImportJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportJob")
            .field("id", &self.id)
            .field("adapter", &self.adapter)
            .field("adapter_ver", &self.adapter_ver)
            .field("phase", &self.phase)
            .field("control", &self.control)
            .field("reason", &self.reason)
            .field("options_len", &self.options.len())
            .field("credential", &self.credential)
            .field("counters", &self.counters)
            .field("seq", &self.seq)
            .field("position_len", &self.position.len())
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

/// A job to create. Its `Debug` gives the options' length only.
#[derive(Clone, Copy)]
pub struct NewImportJob<'a> {
    /// The stable adapter name: `[a-z0-9_]`, at most 32 bytes.
    pub adapter: &'a str,
    pub adapter_ver: i64,
    /// The dataset's identity (a snapshot or database id, not a name).
    pub dataset: &'a [u8],
    /// A digest of the source schema the adapter read.
    pub schema_sig: &'a [u8],
    pub options: &'a [u8],
    /// A sealed secret's name: `[a-z0-9_-]`, at most 64 bytes.
    pub credential: Option<&'a str>,
    pub at: i64,
}

impl fmt::Debug for NewImportJob<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewImportJob")
            .field("adapter", &self.adapter)
            .field("adapter_ver", &self.adapter_ver)
            .field("options_len", &self.options.len())
            .field("credential", &self.credential)
            .finish_non_exhaustive()
    }
}

/// What the engine found when it checked a job before resuming it.
#[derive(Debug, Clone, Copy)]
pub struct Revalidation<'a> {
    /// The source identity the adapter sees now.
    pub dataset: &'a [u8],
    pub schema_sig: &'a [u8],
    /// The job's credential reference resolves (true when it has none).
    pub credential_ok: bool,
    pub space_ok: bool,
}

/// What a filter decided about one record: every hit (held, marked or
/// shadow), as ingest records them, and the `flags` marks of one it keeps.
/// The caller runs the filter engine on the record's name; the store adds
/// its own hash checks on top.
#[derive(Debug, Clone, Copy)]
pub struct Decision<'a> {
    pub hits: &'a [Filtered<'a>],
    /// [`flags::HIDDEN`], [`flags::DEMOTED`], [`flags::FLAGGED`].
    pub marks: i64,
    /// The hash a hash rule's hit matched (the engine's
    /// `matched_hash`): which of a candidate's hashes it's about.
    pub matched: Option<[u8; 20]>,
    /// The child-safety core holds it too, beneath the rule of yours, the
    /// pack or the list the hold names.
    pub core_beneath: bool,
}

impl Decision<'_> {
    /// How the record is held back, if a hit holds it: a tombstone beats
    /// quarantine.
    fn held(&self) -> Option<Held> {
        self.hits.iter().filter_map(|f| f.held).min()
    }
}

/// An imported torrent whose fields fill a canonical row.
#[derive(Debug, Clone, Copy)]
pub struct ImportTorrent<'a> {
    pub torrent: &'a Prepared,
    pub completeness: Completeness,
    /// Never [`Verification::Verified`]: promoting verified metadata
    /// from an import is IMP-06's.
    pub verification: Verification,
    pub privacy: Privacy,
    /// [`repair`] bits.
    pub repair: i64,
    /// The source's own date; `None` when unknown or a sentinel. It dates
    /// the row only when it's positive and not after the batch.
    pub source_at: Option<i64>,
    /// Malformed child rows dropped from this record by the adapter,
    /// counted whatever happens to the record.
    pub files_dropped: u32,
    pub decision: Decision<'a>,
}

/// A valid hash too incomplete for a canonical row. An empty name or a
/// zero size is stored as missing, never as a value.
#[derive(Debug, Clone, Copy)]
pub struct ImportCandidate<'a> {
    pub hash: InfoHash,
    pub hash_v2: Option<InfoHashV2>,
    pub name: Option<&'a [u8]>,
    pub size: Option<u64>,
    pub privacy: Privacy,
    pub source_at: Option<i64>,
    pub decision: Decision<'a>,
}

/// One parent record of a batch.
#[derive(Debug, Clone, Copy)]
pub enum ImportRecord<'a> {
    Torrent(ImportTorrent<'a>),
    Candidate(ImportCandidate<'a>),
    /// Rejected by the adapter with a fixed reason; counted only.
    Invalid,
}

/// One destination batch. Its `Debug` gives the position's length only.
#[derive(Clone, Copy)]
pub struct ImportBatch<'a> {
    pub job: i64,
    /// The cursor's `seq` plus one.
    pub seq: u64,
    /// Where the adapter resumes after this batch.
    pub position: &'a [u8],
    /// The adapter's registered source: its plugin id must be the job's
    /// adapter name.
    pub source: SourceId,
    pub source_bytes: u64,
    pub at: i64,
    /// The classification-rules generation the records were enriched
    /// under, as [`crate::WriteBatch::class_gen`].
    pub class_gen: Option<i64>,
    /// The lists epoch of the engine that judged the records, as
    /// [`crate::WriteBatch::lists_epoch`].
    pub lists_epoch: Option<i64>,
    pub records: &'a [ImportRecord<'a>],
}

impl fmt::Debug for ImportBatch<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportBatch")
            .field("job", &self.job)
            .field("seq", &self.seq)
            .field("position_len", &self.position.len())
            .field("records", &self.records.len())
            .finish_non_exhaustive()
    }
}

/// What happened to one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordOutcome {
    New(i64),
    /// Already stored: provenance added.
    Merged(i64),
    Candidate,
    Filtered,
    Quarantined,
    Invalid,
}

/// What [`Store::commit_import_batch`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchCommitted {
    Committed {
        /// One per record, in order.
        outcomes: Vec<RecordOutcome>,
        /// The job's counters after the batch.
        counters: ImportCounters,
        /// The classification rules changed since enrichment: new rows
        /// are marked for enriching again.
        stale_class: bool,
    },
    /// Already committed (a replay): nothing was written.
    Replayed { counters: ImportCounters },
}

/// The steps of a batch, for the crash tests' fail points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Records,
    Counters,
    Cursor,
    Commit,
    /// After the commit, before the caller hears of it.
    Acked,
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_AT: std::cell::Cell<Option<Step>> = const { std::cell::Cell::new(None) };
}

fn fail_point(step: Step) -> Result<()> {
    #[cfg(test)]
    if FAIL_AT.with(|f| f.get()) == Some(step) {
        return Err(Error::Invalid("fail point"));
    }
    let _ = step;
    Ok(())
}

const MARKS: i64 = flags::HIDDEN | flags::DEMOTED | flags::FLAGGED;

const JOB_SELECT: &str = "SELECT j.id, s.adapter, j.adapter_ver, j.contract_ver, s.dataset,
         s.schema_sig, j.phase, j.control, j.reason, j.options, j.credential,
         j.read, j.new, j.merged, j.candidates, j.filtered, j.quarantined, j.invalid,
         j.files_dropped, j.partial, j.source_bytes, c.seq, c.position, j.max_new_id,
         j.revision, j.created_at, j.updated_at, j.finished_at,
         (SELECT count(*) FROM import_candidates WHERE job = j.id)
     FROM import_jobs j JOIN import_sources s ON s.id = j.source
     JOIN import_cursors c ON c.job = j.id";

fn job_row(r: &Row<'_>) -> rusqlite::Result<ImportJob> {
    let bad = |i: usize| rusqlite::Error::IntegralValueOutOfRange(i, r.get(i).unwrap_or(-1));
    let n = |i: usize| -> rusqlite::Result<u64> { Ok(r.get::<_, i64>(i)?.max(0) as u64) };
    Ok(ImportJob {
        id: r.get(0)?,
        adapter: r.get(1)?,
        adapter_ver: r.get(2)?,
        contract_ver: r.get(3)?,
        dataset: r.get(4)?,
        schema_sig: r.get(5)?,
        phase: Phase::from_code(r.get(6)?).ok_or_else(|| bad(6))?,
        control: Control::from_code(r.get(7)?).ok_or_else(|| bad(7))?,
        reason: r.get::<_, Option<i64>>(8)?.and_then(Reason::from_code),
        options: r.get(9)?,
        credential: r.get(10)?,
        counters: ImportCounters {
            read: n(11)?,
            new: n(12)?,
            merged: n(13)?,
            candidates: n(14)?,
            filtered: n(15)?,
            quarantined: n(16)?,
            invalid: n(17)?,
            files_dropped: n(18)?,
            partial: n(19)?,
            source_bytes: n(20)?,
        },
        seq: n(21)?,
        position: r.get(22)?,
        max_new_id: r.get(23)?,
        revision: r.get(24)?,
        created_at: r.get(25)?,
        updated_at: r.get(26)?,
        finished_at: r.get(27)?,
        open_candidates: n(28)?,
    })
}

fn load(conn: &Connection, id: i64) -> Result<ImportJob> {
    conn.prepare_cached(&format!("{JOB_SELECT} WHERE j.id = ?1"))?
        .query_row([id], job_row)
        .optional()?
        .ok_or(Error::NotFound("import job"))
}

fn charset_ok(s: &str, max: usize, extra: &[u8]) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || extra.contains(&b))
}

fn identity_ok(v: &[u8]) -> bool {
    (1..=MAX_IDENTITY).contains(&v.len())
}

/// A phase or control change, applied by [`Store::change_job`].
struct Change {
    phase: Phase,
    control: Control,
    reason: Option<Reason>,
}

/// `events.kind` codes for the trend annotations an import writes (§10.9.2
/// events), after `lodestar_pipeline::event`'s 1–5. Persisted: append
/// only. `detail` is `key=value` words: `job` and `source` always, `new`
/// and `merged` (the job's counters then) on `FINISHED`, `removed` on
/// `REMOVED`.
pub mod event {
    /// The job began reading its source (`ready → reading`).
    pub const STARTED: u32 = 6;
    /// It stopped writing records: reading ended (`indexing`), or it was
    /// cancelled or failed after it began.
    pub const FINISHED: u32 = 7;
    /// Its records were taken back; `removed` counts the torrents
    /// deleted, summed over the removal's steps.
    pub const REMOVED: u32 = 8;
}

/// The annotations a phase or control change writes, oldest first. A job
/// may skip phases forward, so one change can both begin and finish it.
fn change_events(before: &ImportJob, after: &ImportJob) -> Vec<u32> {
    let reading = Phase::Reading.code();
    let indexing = Phase::Indexing.code();
    let (began, begins) = (
        before.phase.code() >= reading,
        after.phase.code() >= reading,
    );
    let mut out = Vec::new();
    if begins && !began {
        out.push(event::STARTED);
    }
    let ended = matches!(after.control, Control::Cancelled | Control::Failed);
    if before.phase.code() < indexing
        && (after.phase.code() >= indexing || (ended && (began || begins)))
    {
        out.push(event::FINISHED);
    }
    out
}

impl Store {
    /// Creates a job at [`Phase::Inspecting`], with an empty cursor. At
    /// most one unfinished job may use a source identity.
    pub fn create_import_job(&mut self, job: &NewImportJob<'_>) -> Result<ImportJob> {
        if !charset_ok(job.adapter, 32, b"_") {
            return Err(Error::Invalid("import adapter name"));
        }
        if !identity_ok(job.dataset) || !identity_ok(job.schema_sig) {
            return Err(Error::Invalid("import source identity"));
        }
        if job.options.len() > MAX_OPTIONS {
            return Err(Error::Invalid("import options are too long"));
        }
        if job.credential.is_some_and(|c| !charset_ok(c, 64, b"_-")) {
            return Err(Error::Invalid(
                "a credential must be a sealed secret's name",
            ));
        }
        let tx = begin_write(&mut self.conn)?;
        tx.execute(
            "INSERT INTO import_sources (adapter, dataset, schema_sig) VALUES (?1, ?2, ?3)
             ON CONFLICT DO NOTHING",
            params![job.adapter, job.dataset, job.schema_sig],
        )?;
        let source: i64 = tx.query_row(
            "SELECT id FROM import_sources WHERE adapter = ?1 AND dataset = ?2 AND schema_sig = ?3",
            params![job.adapter, job.dataset, job.schema_sig],
            |r| r.get(0),
        )?;
        let open = tx
            .query_row(
                "SELECT 1 FROM import_jobs WHERE source = ?1 AND control < 3 AND phase < 5",
                [source],
                |_| Ok(()),
            )
            .optional()?;
        if open.is_some() {
            return Err(Error::Invalid(
                "an unfinished import job already uses this source",
            ));
        }
        tx.execute(
            "INSERT INTO import_jobs (source, adapter_ver, contract_ver, phase, control, options,
                 credential, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, 0, ?4, ?5, ?6, ?6)",
            params![
                source,
                job.adapter_ver,
                CONTRACT_VERSION,
                job.options,
                job.credential,
                job.at
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO import_cursors (job, seq, position, at) VALUES (?1, 0, x'', ?2)",
            params![id, job.at],
        )?;
        let created = load(&tx, id)?;
        tx.commit()?;
        Ok(created)
    }

    pub fn import_job(&self, id: i64) -> Result<Option<ImportJob>> {
        match load(&self.conn, id) {
            Ok(job) => Ok(Some(job)),
            Err(Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Up to `limit` jobs, newest first, with ids below `before` (for
    /// paging; `None` from the newest).
    pub fn import_jobs(&self, before: Option<i64>, limit: usize) -> Result<Vec<ImportJob>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "{JOB_SELECT} WHERE j.id < ?1 ORDER BY j.id DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![before.unwrap_or(i64::MAX), limit as i64], job_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One phase or control change against `revision`, in one transaction.
    fn change_job(
        &mut self,
        id: i64,
        revision: i64,
        at: i64,
        f: impl FnOnce(&ImportJob) -> Result<Option<Change>>,
    ) -> Result<ImportJob> {
        let tx = begin_write(&mut self.conn)?;
        let changed = change_in(&tx, id, revision, at, f)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Moves a running job forward. [`Phase::Complete`] is only reached
    /// from [`Phase::Indexing`], and is stored as
    /// [`Phase::CompleteWithIssues`] when it has invalid records, dropped
    /// file rows or candidates still waiting.
    pub fn set_import_phase(
        &mut self,
        id: i64,
        revision: i64,
        phase: Phase,
        at: i64,
    ) -> Result<ImportJob> {
        self.change_job(id, revision, at, |job| {
            if job.control != Control::Running {
                return Err(Error::Invalid("the import job isn't running"));
            }
            let phase = match phase {
                Phase::CompleteWithIssues => {
                    return Err(Error::Invalid("the store decides whether there are issues"));
                }
                Phase::Complete if job.phase != Phase::Indexing => {
                    return Err(Error::Invalid("an import completes only after indexing"));
                }
                Phase::Complete => {
                    let c = &job.counters;
                    if c.invalid > 0 || c.files_dropped > 0 || job.open_candidates > 0 {
                        Phase::CompleteWithIssues
                    } else {
                        Phase::Complete
                    }
                }
                p if p.code() <= job.phase.code() => {
                    return Err(Error::Invalid("import phases only move forward"));
                }
                p => p,
            };
            Ok(Some(Change {
                phase,
                control: Control::Running,
                reason: None,
            }))
        })
    }

    /// Completes every running [`Phase::Indexing`] job whose highest new
    /// id the index watermark (`index_watermark_hour`) has reached, each
    /// through [`Store::set_import_phase`], which picks
    /// [`Phase::CompleteWithIssues`] when it applies. A job with no new
    /// rows (`max_new_id` 0) completes at once. A paused or blocked job
    /// waits until it runs again. Only reads when nothing is due (one
    /// pass over `import_jobs`, a row per job), so it's cheap to call
    /// often.
    /// Returns the jobs completed, or the first error once every due job
    /// was tried.
    pub fn complete_indexed_import_jobs(&mut self, at: i64) -> Result<Vec<ImportJob>> {
        let due: Vec<(i64, i64)> = {
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, revision FROM import_jobs
                 WHERE phase = ?1 AND control = ?2
                   AND max_new_id <= (SELECT coalesce(max(last_id), 0) FROM index_watermark_hour)
                 ORDER BY id",
            )?;
            stmt.query_map(
                params![Phase::Indexing.code(), Control::Running.code()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<rusqlite::Result<_>>()?
        };
        let mut done = Vec::with_capacity(due.len());
        let mut failed = None;
        for (id, revision) in due {
            match self.set_import_phase(id, revision, Phase::Complete, at) {
                Ok(job) => done.push(job),
                // Paused, cancelled or removed since it was read: the
                // revision guard refuses, and the job waits or is gone.
                Err(Error::Invalid(_) | Error::NotFound(_)) => {}
                // One job's error doesn't hold the others back; the
                // first is returned once every job was tried.
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        failed.map_or(Ok(done), Err)
    }

    /// Pauses a running or blocked job. It stays paused across restarts.
    pub fn pause_import_job(&mut self, id: i64, revision: i64, at: i64) -> Result<ImportJob> {
        self.change_job(id, revision, at, |job| {
            Ok((job.control != Control::Paused).then_some(Change {
                phase: job.phase,
                control: Control::Paused,
                reason: None,
            }))
        })
    }

    /// Resumes a paused or blocked job after checking it again: a changed
    /// source, a missing credential or too little space blocks it with
    /// that reason instead. The cursor is kept either way.
    pub fn resume_import_job(
        &mut self,
        id: i64,
        revision: i64,
        check: &Revalidation<'_>,
        at: i64,
    ) -> Result<ImportJob> {
        // A job of a source that's purged, or being purged, writes nothing
        // under it again: refused in the change's own transaction, so a
        // purge begun meanwhile refuses it too.
        let tx = begin_write(&mut self.conn)?;
        if source_leaving(&tx, &load(&tx, id)?.adapter)? {
            return Err(Error::Invalid("the import job's source is purged"));
        }
        let changed = change_in(&tx, id, revision, at, |job| {
            if !matches!(job.control, Control::Paused | Control::Blocked) {
                return Err(Error::Invalid("the import job isn't paused or blocked"));
            }
            let reason = if check.dataset != job.dataset || check.schema_sig != job.schema_sig {
                Some(Reason::SourceChanged)
            } else if !check.credential_ok {
                Some(Reason::NeedsCredentials)
            } else if !check.space_ok {
                Some(Reason::NoSpace)
            } else {
                None
            };
            Ok(Some(Change {
                phase: job.phase,
                control: if reason.is_some() {
                    Control::Blocked
                } else {
                    Control::Running
                },
                reason,
            }))
        })?;
        tx.commit()?;
        Ok(changed)
    }

    /// Blocks a running job with a reason (the source went away, space ran
    /// low).
    pub fn block_import_job(
        &mut self,
        id: i64,
        revision: i64,
        reason: Reason,
        at: i64,
    ) -> Result<ImportJob> {
        self.change_job(id, revision, at, |job| {
            if job.control != Control::Running {
                return Err(Error::Invalid("the import job isn't running"));
            }
            Ok(Some(Change {
                phase: job.phase,
                control: Control::Blocked,
                reason: Some(reason),
            }))
        })
    }

    /// Cancels an unfinished job. What it committed stays.
    pub fn cancel_import_job(&mut self, id: i64, revision: i64, at: i64) -> Result<ImportJob> {
        self.change_job(id, revision, at, |job| {
            Ok(Some(Change {
                phase: job.phase,
                control: Control::Cancelled,
                reason: None,
            }))
        })
    }

    /// Fails an unfinished job. What it committed stays.
    pub fn fail_import_job(
        &mut self,
        id: i64,
        revision: i64,
        reason: Reason,
        at: i64,
    ) -> Result<ImportJob> {
        self.change_job(id, revision, at, |job| {
            Ok(Some(Change {
                phase: job.phase,
                control: Control::Failed,
                reason: Some(reason),
            }))
        })
    }

    /// At start: every job that was running and reads its source
    /// (inspecting to committing) is blocked as [`Reason::Interrupted`],
    /// so it resumes only through [`Store::resume_import_job`]'s checks.
    /// Paused jobs stay paused; indexing jobs read nothing and go on.
    /// Returns how many were blocked.
    pub fn interrupt_import_jobs(&mut self, at: i64) -> Result<usize> {
        let tx = begin_write(&mut self.conn)?;
        let n = tx.execute(
            "UPDATE import_jobs SET control = ?1, reason = ?2, revision = revision + 1,
                 updated_at = ?3
             WHERE control = ?4 AND phase <= ?5",
            params![
                Control::Blocked.code(),
                Reason::Interrupted.code(),
                at,
                Control::Running.code(),
                Phase::Committing.code()
            ],
        )?;
        tx.commit()?;
        Ok(n)
    }

    /// Commits one destination batch; see the module docs. The caller
    /// acknowledges the source only after this returns `Ok`.
    pub fn commit_import_batch(&mut self, batch: &ImportBatch<'_>) -> Result<BatchCommitted> {
        self.commit_import_batch_at(batch, None)
    }

    /// [`Store::commit_import_batch`], only while the classification
    /// generation is `holds_gen`, when it's given: the one your corrections
    /// were read at, for a batch that holds records with them
    /// ([`Error::CorrectionsMoved`]: nothing is written, and the caller
    /// judges it again).
    pub fn commit_import_batch_at(
        &mut self,
        batch: &ImportBatch<'_>,
        holds_gen: Option<i64>,
    ) -> Result<BatchCommitted> {
        if batch.position.len() > MAX_POSITION {
            return Err(Error::Invalid("import cursor position is too long"));
        }
        if batch.seq == 0 {
            return Err(Error::Invalid("import batches are numbered from 1"));
        }
        // WK-12's rail: an import names no worker, so a row carrying
        // `REMOTE_UNVERIFIED` could never be attributed. Refused before
        // the transaction, so the job's cursor and every table stay put.
        for r in batch.records {
            if let ImportRecord::Torrent(t) = r {
                crate::workers::check_import(t.torrent, 0)?;
            }
        }
        let Store {
            conn,
            codec,
            adult_mark,
            ..
        } = self;
        let adult_mark = *adult_mark;
        let tx = begin_write(conn)?;
        let max_before = crate::blob_check::max_id(&tx)?;
        let job = load(&tx, batch.job)?;
        if batch.seq <= job.seq {
            // The last batch again must resume where it left off: else the
            // adapter's numbering has drifted, and acknowledging would
            // lose a batch.
            if batch.seq == job.seq && batch.position != job.position {
                return Err(Error::Invalid("a replayed batch doesn't match the cursor"));
            }
            return Ok(BatchCommitted::Replayed {
                counters: job.counters,
            });
        }
        if batch.seq != job.seq + 1 {
            return Err(Error::Invalid("import batch out of sequence"));
        }
        if let Some(g) = holds_gen
            && crate::rules::class_gen(&tx)? != g
        {
            return Err(Error::CorrectionsMoved);
        }
        if job.control != Control::Running
            || !matches!(job.phase, Phase::Reading | Phase::Committing)
        {
            return Err(Error::ImportNotRunning);
        }
        let plugin: Option<String> = tx
            .prepare_cached("SELECT plugin FROM sources WHERE id = ?1")?
            .query_row([batch.source.get()], |r| r.get(0))
            .optional()?;
        if plugin.as_deref() != Some(job.adapter.as_str()) {
            return Err(Error::Invalid("the batch's source isn't the job's adapter"));
        }
        // A batch of a source that's purged, or being purged, writes
        // nothing: its job is cancelled in this transaction (a purge, once
        // begun, only ends in the source purged), and the importer stops
        // as for any job that isn't running.
        if crate::sources::purging_or_purged(&tx, batch.source)? {
            change_in(&tx, job.id, job.revision, batch.at, |_| {
                Ok(Some(Change {
                    phase: job.phase,
                    control: Control::Cancelled,
                    reason: None,
                }))
            })?;
            tx.commit()?;
            return Err(Error::ImportNotRunning);
        }
        let mut c = ImportCounters {
            read: batch.records.len() as u64,
            source_bytes: batch.source_bytes,
            ..ImportCounters::default()
        };
        let mut outcomes = Vec::with_capacity(batch.records.len());
        let mut new_ids = Vec::new();
        let mut deleted = Vec::new();
        for record in batch.records {
            let outcome = match record {
                ImportRecord::Torrent(t) => {
                    if t.torrent
                        .files
                        .dict_id
                        .is_some_and(|id| !codec.has_dict(id))
                    {
                        return Err(Error::Corrupt("prepared blob names an unknown dictionary"));
                    }
                    c.files_dropped += u64::from(t.files_dropped);
                    let o = commit_torrent(&tx, codec, batch, t, adult_mark, &mut deleted)?;
                    if let RecordOutcome::New(id) = o {
                        new_ids.push(id);
                        if t.completeness == Completeness::Partial {
                            c.partial += 1;
                        }
                    }
                    o
                }
                ImportRecord::Candidate(cand) => {
                    commit_candidate(&tx, batch, cand, adult_mark, &mut deleted)?
                }
                ImportRecord::Invalid => RecordOutcome::Invalid,
            };
            match outcome {
                RecordOutcome::New(_) => c.new += 1,
                RecordOutcome::Merged(_) => c.merged += 1,
                RecordOutcome::Candidate => c.candidates += 1,
                RecordOutcome::Filtered => c.filtered += 1,
                RecordOutcome::Quarantined => c.quarantined += 1,
                RecordOutcome::Invalid => c.invalid += 1,
            }
            outcomes.push(outcome);
        }
        // Judged by an engine older than the store's lists: put aside
        // until today's filter judges it.
        let stored: Vec<i64> = outcomes
            .iter()
            .filter_map(|o| match o {
                RecordOutcome::New(id) | RecordOutcome::Merged(id) => Some(*id),
                _ => None,
            })
            .collect();
        crate::list_pending::note_written(&tx, batch.lists_epoch.unwrap_or(0), &stored)?;
        let stale_class = match batch.class_gen {
            Some(g) if rules::class_gen(&tx)? != g => {
                let mut stmt = tx.prepare_cached(
                    "UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id = ?1",
                )?;
                for id in &new_ids {
                    stmt.execute([id])?;
                }
                true
            }
            _ => false,
        };
        fail_point(Step::Records)?;
        let i = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        tx.prepare_cached(
            "UPDATE import_jobs SET read = read + ?2, new = new + ?3, merged = merged + ?4,
                 candidates = candidates + ?5, filtered = filtered + ?6,
                 quarantined = quarantined + ?7, invalid = invalid + ?8,
                 files_dropped = files_dropped + ?9, partial = partial + ?10,
                 source_bytes = source_bytes + ?11, max_new_id = max(max_new_id, ?12),
                 updated_at = ?13
             WHERE id = ?1",
        )?
        .execute(params![
            batch.job,
            i(c.read),
            i(c.new),
            i(c.merged),
            i(c.candidates),
            i(c.filtered),
            i(c.quarantined),
            i(c.invalid),
            i(c.files_dropped),
            i(c.partial),
            i(c.source_bytes),
            new_ids.iter().copied().max().unwrap_or(0),
            batch.at,
        ])?;
        fail_point(Step::Counters)?;
        tx.prepare_cached(
            "UPDATE import_cursors SET seq = ?2, position = ?3, at = ?4 WHERE job = ?1",
        )?
        .execute(params![batch.job, i(batch.seq), batch.position, batch.at])?;
        fail_point(Step::Cursor)?;
        let counters = load(&tx, batch.job)?.counters;
        crate::blob_check::advance(&tx, max_before)?;
        fail_point(Step::Commit)?;
        tx.commit()?;
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        fail_point(Step::Acked)?;
        Ok(BatchCommitted::Committed {
            outcomes,
            counters,
            stale_class,
        })
    }

    /// The always-adult sources (this connection's [`AdultMark`],
    /// [`Store::set_adult_mark`]) among the finders of unverified items
    /// under `hashes`, as a bitset: the import driver judges such a record
    /// as adult before its commit (X-source-adult-2). `0`, with nothing
    /// read, while no always-adult source is set.
    pub fn adult_finders(&self, hashes: &[InfoHash]) -> Result<u64> {
        adult_finders(&self.conn, self.adult_mark, hashes)
    }

    /// Whether an always-adult source is set on this connection
    /// ([`Store::set_adult_mark`]): only then does
    /// [`Store::adult_finders`] read the store. Otherwise it answers `0`
    /// for any hashes, so the import driver can judge a batch without the
    /// store, while the batch before it commits (X-import-throughput).
    pub fn adult_finders_read(&self) -> bool {
        self.adult_mark.sources != 0
    }

    /// A stored torrent's [`Quality`], by the rule [`Quality`] states;
    /// `None` when it isn't stored.
    pub fn import_quality(&self, id: i64) -> Result<Option<Quality>> {
        quality(&self.conn, id)
    }

    /// Up to `limit` torrents a job touched, by id after `after`: each
    /// with whether the job inserted it (`true`) or only added
    /// provenance.
    pub fn import_job_members(
        &self,
        job: i64,
        after: i64,
        limit: usize,
    ) -> Result<Vec<(i64, bool)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT torrent_id, created FROM import_membership
             WHERE job = ?1 AND torrent_id > ?2 ORDER BY job, torrent_id LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![job, after, limit as i64], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? != 0))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Takes back up to `limit` of a job's records, in one transaction
    /// (IMP-4, master plan F17: rolling back a pilot). Call it again until
    /// [`Removed::done`].
    ///
    /// - A torrent the job inserted is deleted, and logged so the indexer
    ///   drops it. It's kept, losing only this job's provenance, when:
    ///   - another job touched it too: the oldest such job inherits the
    ///     insert, so removing that one later deletes it;
    ///   - a network fetch has verified it since;
    ///   - another source (the crawler, a peer finder) has reported it
    ///     since;
    ///   - you've kept something of your own on it: a note, label,
    ///     favourite, collection or classification correction.
    /// - A torrent the job merged into loses this job's provenance only.
    ///   Its source bit and a privacy the import made stricter stay:
    ///   other jobs of the adapter may share the bit, and a restriction is
    ///   never loosened.
    /// - The job's waiting candidates are deleted, except a private one: a
    ///   later job may have folded its private claim into it, and that
    ///   restriction mustn't be lost.
    /// - Filter hits, tombstones and quarantine the job wrote stay: they
    ///   are safety records, not imported data.
    ///
    /// The job's counters stay as its history. Only a job that reads its
    /// source no more (cancelled, failed, finished, or indexing) can be
    /// removed: a paused job resumed afterwards would skip what was
    /// removed, so it's refused: cancel it first.
    pub fn remove_import_job_records(&mut self, job: i64, limit: usize) -> Result<Removed> {
        let limit = limit.max(1);
        let tx = begin_write(&mut self.conn)?;
        let j = load(&tx, job)?;
        let reading = !matches!(j.control, Control::Cancelled | Control::Failed)
            && j.phase.code() <= Phase::Committing.code();
        if reading {
            return Err(Error::Invalid(
                "the import job can still read its source: cancel it first",
            ));
        }
        // The adapter's own source bit: any other means another source
        // has reported the torrent since.
        let adapter_bits: i64 = tx
            .prepare_cached("SELECT coalesce(sum(1 << id), 0) FROM sources WHERE plugin = ?1")?
            .query_row([&j.adapter], |r| r.get(0))?;
        let members: Vec<(i64, bool)> = {
            let mut stmt = tx.prepare_cached(
                "SELECT torrent_id, created FROM import_membership
                 WHERE job = ?1 ORDER BY job, torrent_id LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![job, limit as i64], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)? != 0))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut out = Removed::default();
        let mut gone = Vec::new();
        {
            let mut inherit = tx.prepare_cached(
                "UPDATE import_membership SET created = 1
                 WHERE torrent_id = ?1 AND job = (SELECT min(job) FROM import_membership
                                                  WHERE torrent_id = ?1 AND job != ?2)",
            )?;
            let mut seen =
                tx.prepare_cached("SELECT 1 FROM torrents WHERE id = ?1 AND sources & ~?2 != 0")?;
            let mut yours = tx.prepare_cached(
                "SELECT 1 FROM user_items WHERE torrent_id = ?1
                 UNION ALL SELECT 1 FROM collection_items WHERE torrent_id = ?1
                 UNION ALL SELECT 1 FROM class_corrections WHERE torrent_id = ?1",
            )?;
            let mut forget = tx.prepare_cached(
                "DELETE FROM import_membership WHERE torrent_id = ?1 AND job = ?2",
            )?;
            // Cached: the delete carries Insights' trigger.
            let mut delete = tx.prepare_cached("DELETE FROM torrents WHERE id = ?1")?;
            let mut log = tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
            for &(id, created) in &members {
                let kept = if !created {
                    &mut out.provenance
                } else if inherit.execute(params![id, job])? > 0 {
                    &mut out.kept_shared
                } else if quality(&tx, id)?
                    .is_some_and(|q| q.verification == Verification::Verified)
                {
                    &mut out.kept_verified
                } else if seen.exists(params![id, adapter_bits])? {
                    &mut out.kept_seen
                } else if yours.exists([id])? {
                    &mut out.kept_yours
                } else {
                    // Membership and quality cascade with the row.
                    gone.extend(crate::pair_use::hashes_of(&tx, id)?);
                    delete.execute([id])?;
                    log.execute([id])?;
                    out.torrents += 1;
                    continue;
                };
                forget.execute(params![id, job])?;
                *kept += 1;
            }
        }
        let room = limit.saturating_sub(members.len());
        {
            let mut stmt = tx.prepare_cached(
                "DELETE FROM import_candidates WHERE id IN
                     (SELECT id FROM import_candidates WHERE job = ?1 AND privacy != ?2
                      LIMIT ?3)
                 RETURNING hash, substr(hash_v2, 1, 20)",
            )?;
            let mut rows = stmt.query(params![job, Privacy::Private.code(), room as i64])?;
            while let Some(r) = rows.next()? {
                gone.extend(candidate_hashes(r)?);
                out.candidates += 1;
            }
        }
        crate::pair_use::forget(&tx, &gone)?;
        if out.torrents > 0 {
            annotate_removal(&tx, &j, out.torrents)?;
        }
        out.done = members.len() < limit && (out.candidates as usize) < room;
        if out.done {
            out.kept_private_candidates = tx
                .prepare_cached(
                    "SELECT count(*) FROM import_candidates WHERE job = ?1 AND privacy = ?2",
                )?
                .query_row(params![job, Privacy::Private.code()], |r| {
                    r.get::<_, i64>(0)
                })? as u64;
            // For the snapshots, which follow a removal that's finished.
            let key = crate::snapshots::JobKey {
                job,
                created: j.created_at,
            };
            crate::snapshots::record_removal(&tx, key)?;
        }
        tx.commit()?;
        Ok(out)
    }
}

/// The swarm hashes of a deleted candidate's row: its hash and truncated
/// v2 hash.
pub(crate) fn candidate_hashes(r: &rusqlite::Row<'_>) -> rusqlite::Result<Vec<[u8; 20]>> {
    let (v1, v2): (Vec<u8>, Option<Vec<u8>>) = (r.get(0)?, r.get(1)?);
    Ok(crate::pair_use::own(&v1, v2.as_deref()))
}

/// Adds `deleted` to the job's removal annotation, written at the first
/// step that deleted anything, so a job's removal is one event however
/// many steps it takes and however long it pauses between them. The
/// marker stays at the first step's time.
fn annotate_removal(tx: &Connection, job: &ImportJob, deleted: u64) -> Result<()> {
    let prefix = format!("job={} source={} removed=", job.id, job.adapter);
    let last: Option<(i64, String)> = tx
        .prepare_cached(
            "SELECT id, detail FROM events
             WHERE kind = ?1 AND instr(detail, ?2) = 1
             ORDER BY id DESC LIMIT 1",
        )?
        .query_row(params![event::REMOVED, prefix], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    match last {
        Some((id, detail)) => {
            let before: u64 = detail[prefix.len()..].parse().unwrap_or(0);
            tx.prepare_cached("UPDATE events SET detail = ?2 WHERE id = ?1")?
                .execute(params![id, format!("{prefix}{}", before + deleted)])?;
        }
        None => {
            tx.prepare_cached(
                "INSERT INTO events (at, kind, detail) VALUES (unixepoch(), ?1, ?2)",
            )?
            .execute(params![event::REMOVED, format!("{prefix}{deleted}")])?;
        }
    }
    Ok(())
}

/// What one [`Store::remove_import_job_records`] call did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removed {
    /// Torrents the job inserted, deleted.
    pub torrents: u64,
    /// Torrents the job inserted that another job touched too: kept, and
    /// now that job's to remove.
    pub kept_shared: u64,
    /// Torrents the job inserted that a network fetch verified since:
    /// kept.
    pub kept_verified: u64,
    /// Torrents the job inserted that another source reported since:
    /// kept.
    pub kept_seen: u64,
    /// Torrents the job inserted that hold something of yours: kept.
    pub kept_yours: u64,
    /// Stored torrents the job only merged into: provenance removed.
    pub provenance: u64,
    /// Waiting candidates deleted.
    pub candidates: u64,
    /// Private candidates of the job's that stay (set when `done`).
    pub kept_private_candidates: u64,
    /// Nothing of the job's is left to remove.
    pub done: bool,
}

impl Removed {
    /// Adds another call's counts; `done` is the latest call's.
    pub fn add(&mut self, other: Removed) {
        self.torrents += other.torrents;
        self.kept_shared += other.kept_shared;
        self.kept_verified += other.kept_verified;
        self.kept_seen += other.kept_seen;
        self.kept_yours += other.kept_yours;
        self.provenance += other.provenance;
        self.candidates += other.candidates;
        self.kept_private_candidates = other.kept_private_candidates;
        self.done = other.done;
    }
}

/// A waiting candidate as the refile sweep judges it
/// (`docs/decisions/2026-10-31-B-import-refile.md`). Its `Debug` gives the
/// name's length only: a candidate a rule now holds must not reach a log.
#[derive(Clone, PartialEq, Eq)]
pub struct WaitingCandidate {
    pub id: i64,
    pub hash: InfoHash,
    pub hash_v2: Option<InfoHashV2>,
    pub name: Option<Vec<u8>>,
    pub size: Option<u64>,
    pub source_at: Option<i64>,
}

impl WaitingCandidate {
    /// Its swarm hashes: the primary, and a hybrid's truncated v2 hash.
    pub fn hashes(&self) -> Vec<[u8; 20]> {
        let mut out = vec![self.hash.0];
        if let Some(t) = self.hash_v2.map(|h| h.truncated().0)
            && t != self.hash.0
        {
            out.push(t);
        }
        out
    }
}

impl fmt::Debug for WaitingCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitingCandidate")
            .field("id", &self.id)
            .field("name_len", &self.name.as_ref().map(Vec::len))
            .finish_non_exhaustive()
    }
}

/// A waiting candidate a filter rule now holds back, for
/// [`Store::refile_import_candidates`]. `filtered.held` is always set.
#[derive(Debug, Clone, Copy)]
pub struct RefiledCandidate<'a> {
    pub id: i64,
    /// As [`Decision::core_beneath`].
    pub core_beneath: bool,
    pub filtered: Filtered<'a>,
}

impl Store {
    /// Whether a torrent is stored under one of `hashes` or a hash paired
    /// with one.
    pub fn stored_under(&self, hashes: &[[u8; 20]]) -> Result<bool> {
        for h in crate::pairs::with_partners(&self.conn, hashes)? {
            if !crate::all_by_hash(&self.conn, &h)?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Up to `limit` waiting candidates after `after` (by id), of every
    /// job: one keyset page of the refile sweep.
    pub fn waiting_candidates(&self, after: i64, limit: usize) -> Result<Vec<WaitingCandidate>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, hash, hash_v2, name, size, source_at FROM import_candidates
             WHERE id > ?1 ORDER BY id LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![after, limit as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, Option<Vec<u8>>>(2)?,
                r.get::<_, Option<Vec<u8>>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, hash, v2, name, size, source_at) = row?;
            let hash: [u8; 20] = hash
                .try_into()
                .map_err(|_| Error::Corrupt("candidate hash length"))?;
            let hash_v2 = v2
                .map(|v| <[u8; 32]>::try_from(v).map(InfoHashV2))
                .transpose()
                .map_err(|_| Error::Corrupt("candidate v2 hash length"))?;
            out.push(WaitingCandidate {
                id,
                hash: InfoHash(hash),
                hash_v2,
                name,
                size: size.and_then(|s| u64::try_from(s).ok()),
                source_at,
            });
        }
        Ok(out)
    }

    /// Holds back waiting candidates a filter rule now matches, in one
    /// transaction, as an import would have held them: the decision is a
    /// filter hit, the hashes are tombstoned or quarantined (which deletes
    /// the candidate, `schema.rs`), and its job counts the record under
    /// `filtered` or `quarantined` instead of `candidates`, so
    /// [`ImportCounters::conserved`] still holds. A job left with no
    /// issue moves from [`Phase::CompleteWithIssues`] to
    /// [`Phase::Complete`]. Over a torrent you corrected, or one with
    /// verified details, a hold that isn't the child-safety core's or a
    /// hash rule's is a hit only (`spares_stored`); the candidate goes
    /// either way.
    ///
    /// `current` is asked inside the transaction whether the rules the
    /// candidates were judged under are still the engine's: when they
    /// aren't, nothing is written and this returns `None`. A release that
    /// follows a rule change waits for this transaction, so it always
    /// sees what was written here. Candidates already gone are skipped.
    /// Returns the ids of those it held back.
    pub fn refile_import_candidates(
        &mut self,
        refiled: &[RefiledCandidate<'_>],
        at: i64,
        current: impl FnOnce() -> bool,
    ) -> Result<Option<Vec<i64>>> {
        let tx = begin_write(&mut self.conn)?;
        if !current() {
            return Ok(None);
        }
        let mut jobs = std::collections::BTreeSet::new();
        let mut done = Vec::new();
        let mut gone = Vec::new();
        for r in refiled {
            let Some(held) = r.filtered.held else {
                continue;
            };
            let job: Option<i64> = tx
                .prepare_cached("SELECT job FROM import_candidates WHERE id = ?1")?
                .query_row([r.id], |row| row.get(0))
                .optional()?;
            let Some(job) = job else { continue };
            let hits = std::slice::from_ref(&r.filtered);
            let d = Decision {
                hits,
                marks: 0,
                matched: None,
                core_beneath: r.core_beneath,
            };
            if spares_stored(&tx, r.filtered.hashes, None, &d, false)? {
                filter::write(&tx, &hits_only(hits))?;
            } else {
                crate::write_holds(&tx, hits, &[])?;
            }
            // The hold's trigger deleted it when the hashes are its own;
            // this makes sure whatever the caller passed.
            let deleted = tx
                .prepare_cached(
                    "DELETE FROM import_candidates WHERE id = ?1
                     RETURNING hash, substr(hash_v2, 1, 20)",
                )?
                .query_row([r.id], candidate_hashes)
                .optional()?;
            gone.extend(deleted.unwrap_or_default());
            let (filtered, quarantined) = match held {
                Held::Tombstone => (1, 0),
                Held::Quarantine => (0, 1),
            };
            // A job counting no candidates while one waits is a broken
            // count: moving nothing keeps `filtered` and `quarantined` from
            // gaining a phantom one.
            let moved = tx
                .prepare_cached(
                    "UPDATE import_jobs SET candidates = candidates - 1,
                         filtered = filtered + ?2, quarantined = quarantined + ?3,
                         updated_at = ?4
                     WHERE id = ?1 AND candidates > 0",
                )?
                .execute(params![job, filtered, quarantined, at])?;
            debug_assert_eq!(moved, 1, "job {job} counts no candidates");
            jobs.insert(job);
            done.push(r.id);
        }
        crate::pair_use::forget(&tx, &gone)?;
        for job in jobs {
            tx.prepare_cached(
                "UPDATE import_jobs SET phase = ?2, revision = revision + 1
                 WHERE id = ?1 AND phase = ?3 AND invalid = 0 AND files_dropped = 0
                   AND NOT EXISTS (SELECT 1 FROM import_candidates WHERE job = ?1)",
            )?
            .execute(params![
                job,
                Phase::Complete.code(),
                Phase::CompleteWithIssues.code()
            ])?;
        }
        tx.commit()?;
        if !done.is_empty() {
            // The names leave the WAL too (§20.3: a hold keeps none in
            // the clear).
            self.scrub_wal();
        }
        Ok(Some(done))
    }
}

/// See [`Quality`] for the rule.
pub(crate) fn quality(conn: &Connection, id: i64) -> Result<Option<Quality>> {
    Ok(conn
        .prepare_cached(
            "SELECT t.flags, t.info_size, q.completeness, q.verification, q.privacy, q.repair
             FROM torrents t LEFT JOIN import_quality q ON q.torrent_id = t.id
             WHERE t.id = ?1",
        )?
        .query_row([id], |r| {
            let (flags, info_size): (i64, i64) = (r.get(0)?, r.get(1)?);
            if let Some(c) = r.get::<_, Option<i64>>(2)? {
                return Ok(Quality {
                    completeness: Completeness::from_code(c).unwrap_or(Completeness::Unknown),
                    verification: Verification::from_code(r.get(3)?)
                        .unwrap_or(Verification::Unknown),
                    privacy: Privacy::from_code(r.get(4)?).unwrap_or(Privacy::Unknown),
                    repair: r.get(5)?,
                });
            }
            let private = flags & flags::PRIVATE != 0;
            let verified = flags & flags::IMPORTED == 0 || info_size > 0;
            Ok(if verified {
                Quality {
                    completeness: Completeness::ReportedComplete,
                    verification: Verification::Verified,
                    privacy: if private {
                        Privacy::Private
                    } else {
                        Privacy::Public
                    },
                    repair: 0,
                }
            } else {
                Quality {
                    completeness: if flags & flags::FILES_PARTIAL != 0 {
                        Completeness::Partial
                    } else {
                        Completeness::Unknown
                    },
                    verification: Verification::Unknown,
                    privacy: if private {
                        Privacy::Private
                    } else {
                        Privacy::Unknown
                    },
                    repair: 0,
                }
            })
        })
        .optional()?)
}

/// [`Store`]'s job change, in `tx`: `f` says what `id` (read at
/// `revision`) becomes, if anything.
fn change_in(
    tx: &Transaction<'_>,
    id: i64,
    revision: i64,
    at: i64,
    f: impl FnOnce(&ImportJob) -> Result<Option<Change>>,
) -> Result<ImportJob> {
    let job = load(tx, id)?;
    if job.revision != revision {
        return Err(Error::Invalid("the import job changed since it was read"));
    }
    if job.is_finished() {
        return Err(Error::Invalid("the import job has finished"));
    }
    let Some(c) = f(&job)? else {
        return Ok(job);
    };
    let finished = matches!(c.control, Control::Cancelled | Control::Failed)
        || matches!(c.phase, Phase::Complete | Phase::CompleteWithIssues);
    tx.execute(
        "UPDATE import_jobs SET phase = ?2, control = ?3, reason = ?4,
             revision = revision + 1, updated_at = ?5,
             finished_at = CASE WHEN ?6 THEN ?5 ELSE finished_at END
         WHERE id = ?1",
        params![
            id,
            c.phase.code(),
            c.control.code(),
            c.reason.map(Reason::code),
            at,
            finished
        ],
    )?;
    let changed = load(tx, id)?;
    for kind in change_events(&job, &changed) {
        let mut detail = format!("job={id} source={}", changed.adapter);
        if kind == event::FINISHED {
            let c = &changed.counters;
            detail.push_str(&format!(" new={} merged={}", c.new, c.merged));
        }
        crate::insights::write(tx, &[], &[], &[crate::Event { at, kind, detail }])?;
    }
    Ok(changed)
}

/// Whether the source whose plugin is `adapter` is purged, or being
/// purged ([`crate::sources::purging_or_purged`]).
fn source_leaving(conn: &Connection, adapter: &str) -> Result<bool> {
    let id: Option<i64> = conn
        .prepare_cached("SELECT id FROM sources WHERE plugin = ?1")?
        .query_row([adapter], |r| r.get(0))
        .optional()?;
    match id {
        Some(id) => crate::sources::purging_or_purged(conn, crate::SourceId::from_sql(id)?),
        None => Ok(false),
    }
}

/// Writes a torrent's quality row, replacing any. `source_at` and
/// `imported_at` are kept when the row exists.
fn write_quality(
    conn: &Connection,
    id: i64,
    q: &Quality,
    source_at: Option<i64>,
    imported_at: Option<i64>,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO import_quality (torrent_id, completeness, verification, privacy, repair,
             source_at, imported_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (torrent_id) DO UPDATE SET completeness = excluded.completeness,
             verification = excluded.verification, privacy = excluded.privacy,
             repair = excluded.repair",
    )?
    .execute(params![
        id,
        q.completeness.code(),
        q.verification.code(),
        q.privacy.code(),
        q.repair & repair::ALL,
        source_at,
        imported_at
    ])?;
    Ok(())
}

/// Whether a swarm hash, or a hash paired with it, is already held: a
/// tombstone or the floor's hashes (`cs_hashes` and what floor-marked
/// lists hold: filtered), or quarantine. A held hash keeps nothing stored under it: every stored
/// torrent under the record's hashes is deleted, into `deleted`.
fn store_hold(
    tx: &Transaction<'_>,
    hashes: &[InfoHash],
    deleted: &mut Vec<i64>,
) -> Result<Option<Held>> {
    crate::floor::sync_lists(tx)?;
    let mut dropped = tx.prepare_cached(
        "SELECT 1 FROM tombstones WHERE hash = ?1
         UNION ALL SELECT 1 FROM cs_hashes WHERE hash = ?1
         UNION ALL SELECT 1 FROM temp.floor_lists WHERE hash = ?1",
    )?;
    let mut quarantined = tx.prepare_cached("SELECT 1 FROM quarantine WHERE hash = ?1")?;
    let mut held = None;
    // Only under the hashes that are held: a record can pair a held hash
    // with another torrent's, so what's stored under the other stays.
    let mut under = Vec::new();
    // A hash paired with one of them counts as its own (`crate::pairs`).
    for h in hashes {
        for p in crate::pairs::with_partners(tx, &[h.0])? {
            if dropped.exists([&p[..]])? {
                held = Some(Held::Tombstone);
                under.push(h.0);
                break;
            } else if quarantined.exists([&p[..]])? {
                held = held.or(Some(Held::Quarantine));
                under.push(h.0);
                break;
            }
        }
    }
    deleted.extend(crate::delete_stored_under(tx, &under)?);
    Ok(held)
}

fn held_outcome(held: Held) -> RecordOutcome {
    match held {
        Held::Tombstone => RecordOutcome::Filtered,
        Held::Quarantine => RecordOutcome::Quarantined,
    }
}

/// A stored torrent seen in an import: it gains the adapter's source bit
/// and the job's membership. A verified row changes nothing else; any
/// other may become private, never public.
fn merge(tx: &Transaction<'_>, id: i64, batch: &ImportBatch<'_>, privacy: Privacy) -> Result<()> {
    add_sources(tx, id, batch.source.bit() as u64)?;
    tx.prepare_cached(
        "INSERT INTO import_membership (torrent_id, job, created) VALUES (?1, ?2, 0)
         ON CONFLICT DO NOTHING",
    )?
    .execute(params![id, batch.job])?;
    let Some(q) = quality(tx, id)? else {
        return Ok(());
    };
    if q.verification == Verification::Verified {
        return Ok(());
    }
    let now = q.privacy.merge(privacy);
    if now == q.privacy {
        return Ok(());
    }
    write_quality(tx, id, &Quality { privacy: now, ..q }, None, None)?;
    if now == Privacy::Private {
        let marked = tx
            .prepare_cached(
                "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1 AND flags & ?2 = 0",
            )?
            .execute(params![id, flags::PRIVATE])?;
        if marked > 0 {
            tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
                .execute([id])?;
        }
    }
    Ok(())
}

/// The privacy a candidate under one of these hashes declared, if any.
fn candidate_privacy(tx: &Transaction<'_>, hashes: &[InfoHash]) -> Result<Option<Privacy>> {
    let mut stmt = tx.prepare_cached(
        "SELECT privacy FROM import_candidates WHERE hash = ?1
         UNION ALL
         SELECT privacy FROM import_candidates
         WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = ?1",
    )?;
    let mut out: Option<Privacy> = None;
    for h in hashes {
        let mut rows = stmt.query([&h.0[..]])?;
        while let Some(r) = rows.next()? {
            let p = Privacy::from_code(r.get(0)?).unwrap_or(Privacy::Unknown);
            out = Some(out.map_or(p, |o| o.merge(p)));
        }
    }
    Ok(out)
}

/// The always-adult sources in `mark` among the finders of unverified
/// items under `hashes`, as a bitset. A disabled or purged source's bit is
/// left out, as `Store::write` and `Store::promote` leave it out (SRC-14b;
/// the X-source-adult decisions leave that question to the runner).
fn adult_finders(conn: &Connection, mark: AdultMark, hashes: &[InfoHash]) -> Result<u64> {
    if mark.sources == 0 {
        return Ok(0);
    }
    let mut stmt = conn
        .prepare_cached("SELECT sources FROM unverified_items WHERE network = ?1 AND key = ?2")?;
    let mut bits = 0u64;
    for h in hashes {
        let found: Option<i64> = stmt
            .query_row(
                params![crate::unverified::Network::Bt as i64, &h.0[..]],
                |r| r.get(0),
            )
            .optional()?;
        bits |= found.unwrap_or(0) as u64;
    }
    let bits = bits & mark.sources;
    if bits == 0 {
        return Ok(0);
    }
    Ok(bits & !crate::sources::stopped_mask(conn)?)
}

/// A torrent an always-adult source has claimed, as an unverified item
/// under one of `hashes`, gains that source's bit, so every later
/// classification keeps it adult (X-source-adult-2). It's also marked for
/// the backfill in this transaction unless it's stored adult already, so
/// a record the driver judged before the claim arrived, or a stored row
/// an import merges into, is classified adult by the backfill even if
/// nothing else follows this commit.
fn adult_claimed(
    tx: &Transaction<'_>,
    id: i64,
    hashes: &[InfoHash],
    mark: AdultMark,
) -> Result<()> {
    let bits = adult_finders(tx, mark, hashes)?;
    if bits != 0 {
        add_sources(tx, id, bits)?;
        mark_adult_found(tx, mark, id)?;
    }
    Ok(())
}

/// Whether a hold is by a hash rule: the floor's hash entries (CS-1a,
/// CS-1b), a dropping list (`L-<id>`) or a worker's floor report. Such a
/// hold is about the hash, whatever text came with it.
pub(crate) fn by_hash_rule(rule: &str) -> bool {
    matches!(rule, "CS-1a" | "CS-1b")
        || rule
            .strip_prefix("L-")
            .is_some_and(|id| id.parse::<i64>().is_ok())
        || rule.starts_with(crate::WORKER_FLOOR_PREFIX)
}

/// Whether stored torrent `id` has verified, complete metadata: a whole
/// file list, fetched by this node rather than imported (an import never
/// claims verified metadata) or prepared by a remote worker this node
/// hasn't verified yet (`REMOTE_UNVERIFIED`).
pub(crate) fn verified_whole(tx: &Transaction<'_>, id: i64) -> Result<bool> {
    let fl: i64 = tx
        .prepare_cached("SELECT flags FROM torrents WHERE id = ?1")?
        .query_row([id], |r| r.get(0))?;
    if fl & (flags::FILES_PARTIAL | flags::REMOTE_UNVERIFIED) != 0 {
        return Ok(false);
    }
    Ok(quality(tx, id)?.is_none_or(|q| q.verification == Verification::Verified))
}

/// A candidate's hits, as written: under its own hash only. Its v2 hash
/// is only claimed (the import's text), so no hold is written under it:
/// that would hold another torrent the candidate names.
fn own_hits<'a>(cand_hash: &'a [[u8; 20]; 1], hits: &[Filtered<'a>]) -> Vec<Filtered<'a>> {
    hits.iter()
        .map(|f| Filtered {
            hashes: cand_hash,
            ..*f
        })
        .collect()
}

/// The stored row a record is judged over, found under one of its hashes.
struct Over {
    id: i64,
    /// Whether it, and every row under the record's own hashes, has
    /// verified, whole metadata ([`all_verified_whole`]).
    whole: bool,
}

/// Whether stored row `id`, and with `under` every stored row under those
/// hashes, has verified, whole metadata ([`verified_whole`]): which row a
/// lookup finds first never decides it.
fn all_verified_whole(tx: &Transaction<'_>, id: i64, under: Option<&[[u8; 20]]>) -> Result<bool> {
    if !verified_whole(tx, id)? {
        return Ok(false);
    }
    for h in under.unwrap_or_default() {
        for other in crate::all_by_hash(tx, h)? {
            if !verified_whole(tx, other)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Whether a record's hold leaves what's stored alone: it's recorded as a
/// hit and holds nothing. The one place that decides it, for the rows
/// under `own` (the record's own hashes), under a hash paired with one of
/// them, and `over`:
///
/// - a hash rule's hold on one of those hashes (`matched`,
///   [`Decision::matched`]) stands;
/// - any other is a hit only over a row with verified details
///   ([`Over::whole`]), which is judged by them;
/// - the child-safety core's stands otherwise, also beneath another
///   ([`Decision::core_beneath`]), and so does a hash rule's on a hash the
///   record only claims;
/// - the rest are a hit only when they reach any torrent with verified
///   details, or one you corrected. A record with files (`files`) was
///   judged with your correction of the row keyed by one of its own hashes,
///   so only the others' corrections count for it.
fn spares_stored(
    tx: &Transaction<'_>,
    own: &[[u8; 20]],
    over: Option<&Over>,
    d: &Decision<'_>,
    files: bool,
) -> Result<bool> {
    let reach = crate::pairs::with_partners(tx, own)?;
    let held = || d.hits.iter().filter(|f| f.held.is_some());
    // Which hash it matched isn't known: any the hit names.
    let about_own = |f: &Filtered<'_>| match d.matched {
        Some(m) => reach.contains(&m),
        None => f.hashes.iter().all(|h| reach.contains(h)),
    };
    if held().any(|f| by_hash_rule(f.rule) && about_own(f)) {
        return Ok(false);
    }
    if over.is_some_and(|o| o.whole) {
        return Ok(true);
    }
    if d.core_beneath || held().any(|f| by_hash_rule(f.rule) || f.rule.starts_with("CS-")) {
        return Ok(false);
    }
    let mut rows: Vec<i64> = over.map(|o| o.id).into_iter().collect();
    for h in &reach {
        rows.extend(crate::all_by_hash(tx, h)?);
    }
    let mut corrected =
        tx.prepare_cached("SELECT 1 FROM class_corrections WHERE torrent_id = ?1")?;
    let mut key = tx.prepare_cached("SELECT info_hash FROM torrents WHERE id = ?1")?;
    for id in rows {
        // `Store::correction_over` reads one such row, and no importer's
        // record has two: a record with files names a v1 hash only.
        let read = files && own.contains(&key.query_row([id], |r| r.get::<_, [u8; 20]>(0))?);
        if (!read && corrected.exists([id])?) || verified_whole(tx, id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `hits` as filter hits that hold nothing.
fn hits_only<'a>(hits: &[Filtered<'a>]) -> Vec<Filtered<'a>> {
    hits.iter()
        .map(|f| Filtered {
            held: None,
            sealed: None,
            ..*f
        })
        .collect()
}

/// Whether a candidate's `hashes` are all its own: a single hash, or each
/// one of stored row `id`'s own (its v1 hash or its truncated v2 hash).
/// Only a v2 hash that differs from the stored row's is merely claimed.
fn owns_hashes(tx: &Transaction<'_>, id: i64, hashes: &[InfoHash]) -> Result<bool> {
    if hashes.len() <= 1 {
        return Ok(true);
    }
    let (v1, v2): (Vec<u8>, Option<Vec<u8>>) = tx
        .prepare_cached(
            "SELECT info_hash, substr(info_hash_v2, 1, 20) FROM torrents WHERE id = ?1",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(hashes
        .iter()
        .all(|h| h.0[..] == v1[..] || v2.as_deref() == Some(&h.0[..])))
}

/// Writes the hold of a record held back over stored torrent `id`, once
/// [`spares_stored`] says it stands, and deletes what's stored under it.
///
/// `own_hashes`: the record's hashes are its own: a torrent record's come
/// from its info dict, and a candidate's are when it has one hash or each
/// is the stored row's own ([`owns_hashes`]). Then the hold is written
/// under them all. A candidate that pairs the stored row with a v2 hash it
/// claims is held under its own hash only, never the claimed one, and the
/// stored row `id` it was judged over goes too, unless a hash rule matched
/// the candidate's own hash: that says nothing of a row under the claimed
/// one.
fn held_over_stored(
    tx: &Transaction<'_>,
    id: i64,
    hashes: &[InfoHash],
    decision: &Decision<'_>,
    own_hashes: bool,
    deleted: &mut Vec<i64>,
) -> Result<()> {
    if own_hashes {
        let raw: Vec<[u8; 20]> = hashes.iter().map(|h| h.0).collect();
        deleted.extend(crate::write_holds(tx, decision.hits, &[])?);
        deleted.extend(crate::delete_stored_under(tx, &raw)?);
        return Ok(());
    }
    let own = [hashes[0].0];
    let hash_hold = decision
        .hits
        .iter()
        .any(|f| f.held.is_some() && by_hash_rule(f.rule));
    let about_own = match decision.matched {
        Some(m) => hash_hold && crate::pairs::with_partners(tx, &own)?.contains(&m),
        None => false,
    };
    deleted.extend(crate::write_holds(tx, &own_hits(&own, decision.hits), &[])?);
    if !about_own {
        let gone = crate::pair_use::hashes_of(tx, id)?;
        deleted.extend(crate::delete_stored_ids(tx, &[id])?);
        crate::pair_use::forget(tx, &gone)?;
    }
    Ok(())
}

fn commit_torrent(
    tx: &Transaction<'_>,
    codec: &crate::BlobCodec,
    batch: &ImportBatch<'_>,
    t: &ImportTorrent<'_>,
    adult_mark: AdultMark,
    deleted: &mut Vec<i64>,
) -> Result<RecordOutcome> {
    if t.verification == Verification::Verified {
        return Err(Error::Invalid("an import can't claim verified metadata"));
    }
    let p = t.torrent;
    let hashes: Vec<InfoHash> = p.swarm_hashes().collect();
    let raw: Vec<[u8; 20]> = hashes.iter().map(|h| h.0).collect();
    if let Some(held) = store_hold(tx, &hashes, deleted)? {
        return Ok(held_outcome(held));
    }
    if let Some(id) = find_any(tx, hashes.iter().copied())? {
        // A claim under any of the record's hashes concerns the stored row,
        // whatever becomes of this record.
        adult_claimed(tx, id, &hashes, adult_mark)?;
        if let Some(held) = t.decision.held() {
            let d = &t.decision;
            let over = Over {
                id,
                whole: all_verified_whole(tx, id, Some(&raw))?,
            };
            if spares_stored(tx, &raw, Some(&over), d, true)? {
                filter::write(tx, &hits_only(d.hits))?;
                return Ok(held_outcome(held));
            }
            held_over_stored(tx, id, &hashes, d, true, deleted)?;
            return Ok(held_outcome(held));
        }
        merge(tx, id, batch, t.privacy)?;
        return Ok(RecordOutcome::Merged(id));
    }
    // Stored under a paired hash only: as over a stored row.
    if let Some(held) = t.decision.held()
        && spares_stored(tx, &raw, None, &t.decision, true)?
    {
        filter::write(tx, &hits_only(t.decision.hits))?;
        return Ok(held_outcome(held));
    }
    deleted.extend(crate::write_holds(tx, t.decision.hits, &[])?);
    if let Some(held) = t.decision.held() {
        return Ok(held_outcome(held));
    }
    let mut privacy = t.privacy;
    if p.flags & flags::PRIVATE != 0 {
        privacy = privacy.merge(Privacy::Private);
    }
    if let Some(c) = candidate_privacy(tx, &hashes)? {
        privacy = privacy.merge(c);
    }
    let flags = p.flags
        | flags::IMPORTED
        | (t.decision.marks & MARKS)
        | if t.completeness == Completeness::Partial {
            flags::FILES_PARTIAL
        } else {
            0
        }
        | if privacy == Privacy::Private {
            flags::PRIVATE
        } else {
            0
        };
    // A source date in the future or not positive is a sentinel: the
    // row is dated by the import instead (`source_at` keeps it as given).
    let discovered_at = t
        .source_at
        .filter(|at| (1..=batch.at).contains(at))
        .unwrap_or(batch.at);
    // `insert_new` writes the enrichment too.
    let id = insert_new(tx, codec, p, flags, discovered_at, batch.at, batch.source)?;
    adult_claimed(tx, id, &hashes, adult_mark)?;
    tx.prepare_cached(
        "INSERT INTO import_quality (torrent_id, completeness, verification, privacy, repair,
             source_at, imported_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        id,
        t.completeness.code(),
        t.verification.code(),
        privacy.code(),
        t.repair & repair::ALL,
        t.source_at,
        batch.at
    ])?;
    tx.prepare_cached(
        "INSERT INTO import_membership (torrent_id, job, created) VALUES (?1, ?2, 1)",
    )?
    .execute(params![id, batch.job])?;
    Ok(RecordOutcome::New(id))
}

fn commit_candidate(
    tx: &Transaction<'_>,
    batch: &ImportBatch<'_>,
    cand: &ImportCandidate<'_>,
    adult_mark: AdultMark,
    deleted: &mut Vec<i64>,
) -> Result<RecordOutcome> {
    let mut hashes = vec![cand.hash];
    if let Some(v2) = cand
        .hash_v2
        .map(|h| h.truncated())
        .filter(|t| *t != cand.hash)
    {
        hashes.push(v2);
    }
    if let Some(held) = store_hold(tx, &hashes, deleted)? {
        return Ok(held_outcome(held));
    }
    if let Some(id) = find_any(tx, hashes.iter().copied())? {
        // As for a torrent record: a claim under its hashes concerns the
        // stored row, whatever becomes of this record.
        adult_claimed(tx, id, &hashes, adult_mark)?;
        if let Some(held) = cand.decision.held() {
            let own = owns_hashes(tx, id, &hashes)?;
            let raw: Vec<[u8; 20]> = hashes.iter().map(|h| h.0).collect();
            let under = if own { &raw[..] } else { &raw[..1] };
            let d = &cand.decision;
            let over = Over {
                id,
                whole: all_verified_whole(tx, id, own.then_some(&raw))?,
            };
            if spares_stored(tx, under, Some(&over), d, false)? {
                filter::write(tx, &hits_only(d.hits))?;
                return Ok(held_outcome(held));
            }
            held_over_stored(tx, id, &hashes, &cand.decision, own, deleted)?;
            return Ok(held_outcome(held));
        }
        merge(tx, id, batch, cand.privacy)?;
        return Ok(RecordOutcome::Merged(id));
    }
    if let Some(held) = cand.decision.held() {
        let own = [cand.hash.0];
        if spares_stored(tx, &own, None, &cand.decision, false)? {
            filter::write(tx, &hits_only(cand.decision.hits))?;
            return Ok(held_outcome(held));
        }
        deleted.extend(crate::write_holds(
            tx,
            &own_hits(&own, cand.decision.hits),
            &[],
        )?);
        return Ok(held_outcome(held));
    }
    // Never an empty name or a zero size: those are missing.
    let name = cand.name.filter(|n| (1..=MAX_NAME).contains(&n.len()));
    let size = cand
        .size
        .filter(|s| *s > 0)
        .and_then(|s| i64::try_from(s).ok());
    // One candidate per torrent identity, as in `torrents`. A record
    // under the swarm hashes of several stored candidates (a hybrid's v1
    // and v2 views stored apart) folds them into the oldest, so setting
    // its v2 hash can never collide with another row's.
    let mut ids = std::collections::BTreeSet::new();
    {
        let mut stmt = tx.prepare_cached(
            "SELECT id FROM import_candidates WHERE hash = ?1
             UNION ALL
             SELECT id FROM import_candidates
             WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = ?1",
        )?;
        for h in &hashes {
            for id in stmt.query_map([&h.0[..]], |r| r.get::<_, i64>(0))? {
                ids.insert(id?);
            }
        }
    }
    let mut rows = Vec::with_capacity(ids.len());
    {
        let mut read = tx.prepare_cached(
            "SELECT hash, hash_v2, name, size, privacy, source_at FROM import_candidates
             WHERE id = ?1",
        )?;
        for id in &ids {
            rows.push(read.query_row([id], |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    Folded {
                        hash_v2: r.get(1)?,
                        name: r.get(2)?,
                        size: r.get(3)?,
                        privacy: Privacy::from_code(r.get(4)?).unwrap_or(Privacy::Unknown),
                        source_at: r.get(5)?,
                    },
                ))
            })?);
        }
    }
    // The identity the record and the rows describe together: at most
    // one v2 hash, and at most one v1 (a hash that isn't the truncated
    // v2). Anything else is inconsistent source data: the record is
    // refused, and nothing is folded or dropped (runner, IMP-1 round 3).
    let record_v2 = cand.hash_v2.map(|h| h.0.to_vec());
    let mut v2s: Vec<&Vec<u8>> = record_v2
        .iter()
        .chain(rows.iter().filter_map(|(_, f)| f.hash_v2.as_ref()))
        .collect();
    v2s.sort();
    v2s.dedup();
    if v2s.len() > 1 {
        return Ok(RecordOutcome::Invalid);
    }
    let truncated = v2s.first().map(|v| &v[..20]);
    let mut v1s: Vec<&[u8]> = std::iter::once(&cand.hash.0[..])
        .chain(rows.iter().map(|(h, _)| &h[..]))
        .filter(|h| Some(*h) != truncated)
        .collect();
    v1s.sort();
    v1s.dedup();
    if v1s.len() > 1 {
        return Ok(RecordOutcome::Invalid);
    }
    // Keyed as `torrents` key a hybrid: by its v1 hash when one is known,
    // so a hold on either hash finds it. Every row holding that hash is
    // among those folded, so it can't collide.
    let key = v1s.first().map(|h| h.to_vec());
    filter::write(tx, cand.decision.hits)?;
    let row = match ids.first().copied() {
        Some(keep) => {
            // The oldest row's values win, then the others' in id order,
            // then the record's.
            let mut merged = Folded {
                hash_v2: record_v2,
                name: name.map(<[u8]>::to_vec),
                size,
                privacy: cand.privacy,
                source_at: cand.source_at,
            };
            for (_, row) in rows.into_iter().rev() {
                merged = row.over(merged);
            }
            let mut delete = tx.prepare_cached("DELETE FROM import_candidates WHERE id = ?1")?;
            for id in ids.iter().skip(1) {
                delete.execute([id])?;
            }
            tx.prepare_cached(
                "UPDATE import_candidates SET hash = coalesce(?7, hash), hash_v2 = ?2, name = ?3,
                     size = ?4, privacy = ?5, source_at = ?6
                 WHERE id = ?1",
            )?
            .execute(params![
                keep,
                merged.hash_v2,
                merged.name,
                merged.size,
                merged.privacy.code(),
                merged.source_at,
                key,
            ])?;
            keep
        }
        None => {
            insert_candidate(tx, batch, cand, name, size)?;
            tx.last_insert_rowid()
        }
    };
    // What's missing follows what's stored; a candidate never holds files.
    tx.prepare_cached(
        "UPDATE import_candidates SET missing = ?2
             | CASE WHEN name IS NULL THEN ?3 ELSE 0 END
             | CASE WHEN size IS NULL THEN ?4 ELSE 0 END
         WHERE id = ?1",
    )?
    .execute(params![
        row,
        repair::MISSING_FILES,
        repair::MISSING_NAME,
        repair::MISSING_SIZE
    ])?;
    Ok(RecordOutcome::Candidate)
}

/// A candidate's fields while several are folded into one.
struct Folded {
    hash_v2: Option<Vec<u8>>,
    name: Option<Vec<u8>>,
    size: Option<i64>,
    privacy: Privacy,
    source_at: Option<i64>,
}

impl Folded {
    /// `self`'s values where it has them, else `under`'s; privacy the
    /// more restrictive.
    fn over(self, under: Folded) -> Folded {
        Folded {
            hash_v2: self.hash_v2.or(under.hash_v2),
            name: self.name.or(under.name),
            size: self.size.or(under.size),
            privacy: self.privacy.merge(under.privacy),
            source_at: self.source_at.or(under.source_at),
        }
    }
}

fn insert_candidate(
    tx: &Transaction<'_>,
    batch: &ImportBatch<'_>,
    cand: &ImportCandidate<'_>,
    name: Option<&[u8]>,
    size: Option<i64>,
) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO import_candidates
             (hash, hash_v2, job, name, size, missing, privacy, source_at, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?9, ?6, ?7, ?8)",
    )?
    .execute(params![
        &cand.hash.0[..],
        cand.hash_v2.as_ref().map(|h| &h.0[..]),
        batch.job,
        name,
        size,
        cand.privacy.code(),
        cand.source_at,
        batch.at,
        repair::MISSING_FILES
            | if name.is_none() {
                repair::MISSING_NAME
            } else {
                0
            }
            | if size.is_none() {
                repair::MISSING_SIZE
            } else {
                0
            },
    ])?;
    Ok(())
}

/// Whether a torrent's privacy is private, by [`quality`]'s rule (sticky
/// across a verified upgrade).
pub(crate) fn sticky_private(conn: &Connection, id: i64) -> Result<bool> {
    Ok(quality(conn, id)?.is_some_and(|q| q.privacy == Privacy::Private))
}

/// A partial import whose info dict was fetched and verified: its quality
/// is written out as verified and complete, so it never depends on the
/// read rule again, with no repair reasons left. It's private when it was
/// or the info dict says so (`private`), else public.
pub(crate) fn verified_upgrade(conn: &Connection, id: i64, private: bool) -> Result<()> {
    let q = Quality {
        completeness: Completeness::ReportedComplete,
        verification: Verification::Verified,
        privacy: if private {
            Privacy::Private
        } else {
            Privacy::Public
        },
        repair: 0,
    };
    write_quality(conn, id, &q, None, None)
}

#[cfg(test)]
mod tests {
    use lodestar_metainfo::InfoHash;

    use super::*;
    use crate::StoreConfig;

    const T: i64 = 1_700_000_000;
    const PASS: Decision<'static> = Decision {
        hits: &[],
        marks: 0,
        matched: None,
        core_beneath: false,
    };

    fn prepared(store: &Store, name: &str) -> Prepared {
        let raw = format!(
            "d6:lengthi5e4:name{}:{name}12:piece lengthi16384e6:pieces20:",
            name.len()
        );
        let mut raw = raw.into_bytes();
        raw.extend([0; 20]);
        raw.push(b'e');
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        store.preparer().prepare(&info, None).unwrap()
    }

    fn reading(store: &mut Store) -> ImportJob {
        let job = store
            .create_import_job(&NewImportJob {
                adapter: "magnetico",
                adapter_ver: 1,
                dataset: b"ds",
                schema_sig: b"sig",
                options: b"",
                credential: None,
                at: T,
            })
            .unwrap();
        let job = store
            .set_import_phase(job.id, job.revision, Phase::Reading, T)
            .unwrap();
        assert_eq!(job.contract_ver, CONTRACT_VERSION);
        job
    }

    fn state(store: &Store, id: i64) -> (ImportJob, i64, i64, i64) {
        let n = |sql: &str| store.conn.query_row(sql, [], |r| r.get(0)).unwrap();
        (
            store.import_job(id).unwrap().unwrap(),
            n("SELECT count(*) FROM torrents"),
            n("SELECT count(*) FROM import_candidates"),
            n("SELECT count(*) FROM import_membership"),
        )
    }

    /// A job's removal is one annotation, however long it pauses between
    /// steps; another job's removal is its own.
    #[test]
    fn a_removal_is_one_annotation_per_job() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = reading(&mut store);
        let b = store
            .create_import_job(&NewImportJob {
                adapter: "magnetico",
                adapter_ver: 1,
                dataset: b"ds2",
                schema_sig: b"sig",
                options: b"",
                credential: None,
                at: T,
            })
            .unwrap();
        annotate_removal(&store.conn, &a, 2).unwrap();
        // Resumed a day later.
        store
            .conn
            .execute("UPDATE events SET at = at - 86400", [])
            .unwrap();
        annotate_removal(&store.conn, &a, 3).unwrap();
        annotate_removal(&store.conn, &b, 1).unwrap();
        let mut stmt = store
            .conn
            .prepare("SELECT detail FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        let details: Vec<String> = stmt
            .query_map([event::REMOVED], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            details,
            [
                format!("job={} source=magnetico removed=5", a.id),
                format!("job={} source=magnetico removed=1", b.id),
            ]
        );
    }

    /// A crash at each step of the transaction leaves nothing behind, and
    /// the replay commits once; a crash after the commit, before the
    /// caller hears of it, replays as `Replayed` with the same counters.
    #[test]
    fn a_crash_at_every_step_replays_exactly_once() {
        for step in [
            Step::Records,
            Step::Counters,
            Step::Cursor,
            Step::Commit,
            Step::Acked,
        ] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let src = store.register_source("magnetico", "1", T).unwrap();
            let job = reading(&mut store);
            let a = prepared(&store, "Alpha");
            let records = [
                ImportRecord::Torrent(ImportTorrent {
                    torrent: &a,
                    completeness: Completeness::Partial,
                    verification: Verification::Unknown,
                    privacy: Privacy::Unknown,
                    repair: repair::MISSING_FILES,
                    source_at: None,
                    files_dropped: 2,
                    decision: PASS,
                }),
                ImportRecord::Candidate(ImportCandidate {
                    hash: InfoHash([3; 20]),
                    hash_v2: None,
                    name: None,
                    size: Some(9),
                    privacy: Privacy::Public,
                    source_at: None,
                    decision: PASS,
                }),
                ImportRecord::Invalid,
            ];
            let batch = ImportBatch {
                job: job.id,
                seq: 1,
                position: b"after-1",
                source: src,
                source_bytes: 64,
                at: T,
                class_gen: None,
                lists_epoch: None,
                records: &records,
            };
            let untouched = state(&store, job.id);

            FAIL_AT.with(|f| f.set(Some(step)));
            let crashed = store.commit_import_batch(&batch);
            FAIL_AT.with(|f| f.set(None));
            assert!(crashed.is_err(), "{step:?}");

            let first = store.commit_import_batch(&batch).unwrap();
            let after = state(&store, job.id);
            if step == Step::Acked {
                assert!(matches!(first, BatchCommitted::Replayed { .. }), "{step:?}");
            } else {
                assert!(
                    matches!(first, BatchCommitted::Committed { .. }),
                    "{step:?}"
                );
                assert_eq!((untouched.1, untouched.2, untouched.3), (0, 0, 0));
            }
            let c = after.0.counters;
            assert_eq!(
                c,
                ImportCounters {
                    read: 3,
                    new: 1,
                    merged: 0,
                    candidates: 1,
                    filtered: 0,
                    quarantined: 0,
                    invalid: 1,
                    files_dropped: 2,
                    partial: 1,
                    source_bytes: 64,
                },
                "{step:?}"
            );
            assert!(c.conserved());
            assert_eq!((after.0.seq, &after.0.position[..]), (1, &b"after-1"[..]));
            assert_eq!((after.1, after.2, after.3), (1, 1, 1), "{step:?}");
            assert_eq!(
                store.commit_import_batch(&batch).unwrap(),
                BatchCommitted::Replayed { counters: c }
            );
            assert_eq!(state(&store, job.id), after, "{step:?}");
        }
    }

    #[test]
    fn an_import_cannot_claim_verified_metadata() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("magnetico", "1", T).unwrap();
        let job = reading(&mut store);
        let a = prepared(&store, "Alpha");
        let records = [ImportRecord::Torrent(ImportTorrent {
            torrent: &a,
            completeness: Completeness::ReportedComplete,
            verification: Verification::Verified,
            privacy: Privacy::Public,
            repair: 0,
            source_at: None,
            files_dropped: 0,
            decision: PASS,
        })];
        let batch = ImportBatch {
            job: job.id,
            seq: 1,
            position: b"",
            source: src,
            source_bytes: 0,
            at: T,
            class_gen: None,
            lists_epoch: None,
            records: &records,
        };
        assert!(store.commit_import_batch(&batch).is_err());
        assert_eq!(state(&store, job.id).1, 0);
    }

    /// An import batch judged by an engine behind the store's lists, or
    /// naming none, has what it stores wait to be judged; one judged by a
    /// current engine doesn't.
    #[test]
    fn an_import_judged_by_an_older_engine_waits() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("magnetico", "1", T).unwrap();
        let job = reading(&mut store);
        store
            .connection()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, 2)",
                [crate::LISTS_EPOCH_KEY],
            )
            .unwrap();
        let names = ["Older", "Unjudged", "Current"];
        let epochs = [Some(1), None, Some(2)];
        let ps: Vec<_> = names.iter().map(|n| prepared(&store, n)).collect();
        for (i, (p, epoch)) in ps.iter().zip(epochs).enumerate() {
            let records = [ImportRecord::Torrent(ImportTorrent {
                torrent: p,
                completeness: Completeness::ReportedComplete,
                verification: Verification::Unknown,
                privacy: Privacy::Public,
                repair: 0,
                source_at: None,
                files_dropped: 0,
                decision: PASS,
            })];
            store
                .commit_import_batch(&ImportBatch {
                    job: job.id,
                    seq: i as u64 + 1,
                    position: b"",
                    source: src,
                    source_bytes: 0,
                    at: T,
                    class_gen: None,
                    lists_epoch: epoch,
                    records: &records,
                })
                .unwrap();
        }
        let waits = |name: &str| -> bool {
            store
                .connection()
                .query_row(
                    "SELECT flags & ?2 != 0 FROM torrents WHERE name = ?1",
                    params![name, crate::flags::LIST_PENDING],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert!(waits("Older") && waits("Unjudged"));
        assert!(!waits("Current"));
        assert_eq!(store.list_pending_count().unwrap(), 2);
    }

    /// A candidate under a pure v2 torrent's truncated hash goes when the
    /// torrent is stored, by any path, and isn't journalled.
    #[test]
    fn a_stored_torrent_replaces_its_candidate() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("magnetico", "1", T).unwrap();
        let job = reading(&mut store);
        let candidates: Vec<ImportRecord<'_>> = [[1u8; 20], [2; 20]]
            .into_iter()
            .map(|h| {
                ImportRecord::Candidate(ImportCandidate {
                    hash: InfoHash(h),
                    hash_v2: None,
                    name: Some(b"c"),
                    size: None,
                    privacy: Privacy::Unknown,
                    source_at: None,
                    decision: PASS,
                })
            })
            .collect();
        store
            .commit_import_batch(&ImportBatch {
                job: job.id,
                seq: 1,
                position: b"",
                source: src,
                source_bytes: 0,
                at: T,
                class_gen: None,
                lists_epoch: None,
                records: &candidates,
            })
            .unwrap();
        let mut v2 = [0u8; 32];
        v2[..20].copy_from_slice(&[2; 20]);
        for (id, hash, v2) in [(1, [1u8; 20], None), (2, [7; 20], Some(v2))] {
            store
                .conn
                .execute(
                    "INSERT INTO torrents (id, info_hash, info_hash_v2, name, size, piece_len,
                         piece_count, file_count, info_size, flags, discovered_at, metadata_at,
                         last_seen_at)
                     VALUES (?1, ?2, ?3, 'x', 1, 1, 1, 1, 1, 0, 0, 0, 0)",
                    params![id, &hash[..], v2.as_ref().map(|v| &v[..])],
                )
                .unwrap();
        }
        let n = |sql: &str| -> i64 { store.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(n("SELECT count(*) FROM import_candidates"), 0);
        assert_eq!(n("SELECT count(*) FROM snapshot_deletions"), 0);
    }

    /// A refile judged under rules that changed before it commits writes
    /// nothing: no hold, no hit, no counter.
    #[test]
    fn a_stale_refile_writes_nothing() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("magnetico", "1", T).unwrap();
        let job = reading(&mut store);
        let records = [ImportRecord::Candidate(ImportCandidate {
            hash: InfoHash([1; 20]),
            hash_v2: None,
            name: Some(b"c"),
            size: None,
            privacy: Privacy::Unknown,
            source_at: None,
            decision: PASS,
        })];
        store
            .commit_import_batch(&ImportBatch {
                job: job.id,
                seq: 1,
                position: b"",
                source: src,
                source_bytes: 0,
                at: T,
                class_gen: None,
                lists_epoch: None,
                records: &records,
            })
            .unwrap();
        let before = state(&store, job.id);
        let id = store.waiting_candidates(0, 1).unwrap()[0].id;
        let hashes = [[1u8; 20]];
        let refiled = |held| RefiledCandidate {
            core_beneath: false,
            id,
            filtered: Filtered {
                hashes: &hashes,
                rule: "1",
                action: 5,
                held: Some(held),
                sealed: None,
                evidence: &[],
                at: T,
                expires_at: T + 1,
                adult_hold: false,
            },
        };
        for held in [Held::Tombstone, Held::Quarantine] {
            let r = store
                .refile_import_candidates(&[refiled(held)], T, || false)
                .unwrap();
            assert_eq!(r, None);
        }
        let n = |sql: &str| -> i64 { store.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(state(&store, job.id), before);
        assert_eq!(n("SELECT count(*) FROM tombstones"), 0);
        assert_eq!(n("SELECT count(*) FROM quarantine"), 0);
        assert_eq!(n("SELECT count(*) FROM filter_hits"), 0);
        // Current, it holds the candidate back, once.
        let r = store
            .refile_import_candidates(&[refiled(Held::Tombstone)], T, || true)
            .unwrap();
        assert_eq!(r, Some(vec![id]));
        let r = store
            .refile_import_candidates(&[refiled(Held::Tombstone)], T, || true)
            .unwrap();
        assert_eq!(r, Some(vec![]), "already gone");
        let job = store.import_job(job.id).unwrap().unwrap();
        assert_eq!((job.counters.candidates, job.counters.filtered), (0, 1));
        assert!(job.counters.conserved());

        // A waiting candidate its job no longer counts (a broken count):
        // no counter gains a phantom one (debug builds stop at the assert,
        // and the transaction rolls back).
        let more = [ImportRecord::Candidate(ImportCandidate {
            hash: InfoHash([2; 20]),
            ..match records[0] {
                ImportRecord::Candidate(c) => c,
                _ => unreachable!(),
            }
        })];
        store
            .commit_import_batch(&ImportBatch {
                job: job.id,
                seq: 2,
                position: b"",
                source: src,
                source_bytes: 0,
                at: T,
                class_gen: None,
                lists_epoch: None,
                records: &more,
            })
            .unwrap();
        let id = store.waiting_candidates(0, 1).unwrap()[0].id;
        store
            .conn
            .execute(
                "UPDATE import_jobs SET candidates = 0 WHERE id = ?1",
                [job.id],
            )
            .unwrap();
        let other = [[2u8; 20]];
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let held = RefiledCandidate {
                core_beneath: false,
                id,
                filtered: Filtered {
                    hashes: &other,
                    ..refiled(Held::Quarantine).filtered
                },
            };
            store.refile_import_candidates(&[held], T, || true)
        }));
        assert_eq!(r.is_err(), cfg!(debug_assertions));
        let after = store.import_job(job.id).unwrap().unwrap();
        assert_eq!(
            (
                after.counters.candidates,
                after.counters.filtered,
                after.counters.quarantined
            ),
            (0, 1, 0)
        );
    }

    /// An always-adult source's unverified item under an imported hash
    /// (X-source-adult-2): a crash before the commit leaves nothing; the
    /// commit gives the new row that source's bit and marks it for the
    /// backfill in the same transaction; a later merge into a row that
    /// lacks the bit does the same. Nothing is read without a mark.
    #[test]
    fn an_always_adult_claim_gives_an_import_its_bit_and_mark() {
        const ADULT: u8 = 9;
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("magnetico", "1", T).unwrap();
        let adult = store.register_source("sukebei", "1", T).unwrap();
        let other = store.register_source("nyaa", "1", T).unwrap();
        let mark = AdultMark {
            sources: adult.bit() as u64,
            content_type: ADULT,
        };
        let job = reading(&mut store);
        let mut a = prepared(&store, "Alpha");
        a.enrichment = Some(crate::Enriched {
            version: 1,
            content_type: 1,
            junk_score: 0,
            comp: Vec::new(),
            data: Vec::new(),
        });
        let mut b = prepared(&store, "Beta");
        b.enrichment = a.enrichment.clone();
        // Unverified items: Alpha's found by the adult source and another,
        // Beta's by the other only.
        for (p, bits) in [
            (&a, adult.bit() as u64 | other.bit() as u64),
            (&b, other.bit() as u64),
        ] {
            store
                .conn
                .execute(
                    "INSERT INTO unverified_items (network, key, source_id, sources, flags,
                         claims, first_at, last_at)
                     VALUES (0, ?1, ?2, ?3, 0, NULL, 0, 0)",
                    params![&p.info_hash.0[..], other.get(), bits as i64],
                )
                .unwrap();
        }
        assert_eq!(store.adult_finders(&[a.info_hash]).unwrap(), 0, "no mark");
        store.set_adult_mark(mark);
        assert_eq!(
            store.adult_finders(&[b.info_hash, a.info_hash]).unwrap(),
            adult.bit() as u64
        );
        // A disabled source's bit is left out, as the writer leaves it out.
        store
            .set_source_state(adult, crate::SourceState::Disabled)
            .unwrap();
        assert_eq!(store.adult_finders(&[a.info_hash]).unwrap(), 0);
        store.enable_source(adult, None).unwrap();
        let torrent = |p| {
            ImportRecord::Torrent(ImportTorrent {
                torrent: p,
                completeness: Completeness::ReportedComplete,
                verification: Verification::Unknown,
                privacy: Privacy::Unknown,
                repair: 0,
                source_at: None,
                files_dropped: 0,
                decision: PASS,
            })
        };
        let records = [torrent(&a), torrent(&b)];
        let batch = |seq| ImportBatch {
            job: job.id,
            seq,
            position: b"",
            source: src,
            source_bytes: 0,
            at: T,
            class_gen: None,
            lists_epoch: None,
            records: &records,
        };
        let row = |store: &Store, p: &Prepared| -> Option<(u64, i64)> {
            store
                .conn
                .query_row(
                    "SELECT t.sources, p.parser_ver FROM torrents t
                     JOIN torrent_parsed p ON p.torrent_id = t.id WHERE t.info_hash = ?1",
                    [&p.info_hash.0[..]],
                    |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)),
                )
                .optional()
                .unwrap()
        };

        // A crash inside the transaction: nothing at all.
        FAIL_AT.with(|f| f.set(Some(Step::Records)));
        let crashed = store.commit_import_batch(&batch(1));
        FAIL_AT.with(|f| f.set(None));
        assert!(crashed.is_err());
        assert_eq!(row(&store, &a), None);

        // Committed: Alpha has the adult bit (and no other finder's) and is
        // marked; Beta is untouched.
        store.commit_import_batch(&batch(1)).unwrap();
        let (sources, ver) = row(&store, &a).unwrap();
        assert_eq!(sources, src.bit() as u64 | adult.bit() as u64);
        assert_eq!(ver, 0, "marked for the backfill");
        assert_eq!(row(&store, &b).unwrap(), (src.bit() as u64, 1));

        // A merge into a row that lacks the bit (stored before the claim
        // was seen): it gains it and is marked.
        store
            .conn
            .execute(
                "UPDATE torrents SET sources = ?1 WHERE info_hash = ?2",
                params![src.bit(), &a.info_hash.0[..]],
            )
            .unwrap();
        let unmark = "UPDATE torrent_parsed SET parser_ver = 1";
        store.conn.execute(unmark, []).unwrap();
        store.commit_import_batch(&batch(2)).unwrap();
        assert_eq!(row(&store, &a).unwrap(), (sources, 0));
        assert_eq!(row(&store, &b).unwrap(), (src.bit() as u64, 1));

        // Stored adult already: it gains the bit, but isn't marked.
        store
            .conn
            .execute(
                "UPDATE torrents SET sources = ?1, content_type = ?2 WHERE info_hash = ?3",
                params![src.bit(), ADULT, &a.info_hash.0[..]],
            )
            .unwrap();
        store.conn.execute(unmark, []).unwrap();
        store.commit_import_batch(&batch(3)).unwrap();
        assert_eq!(row(&store, &a).unwrap(), (sources, 1));

        // A candidate (no info dict) under the stored row's hash merges the
        // same way: the bit and the mark.
        store
            .conn
            .execute(
                "UPDATE torrents SET sources = ?1, content_type = 1 WHERE info_hash = ?2",
                params![src.bit(), &a.info_hash.0[..]],
            )
            .unwrap();
        store.conn.execute(unmark, []).unwrap();
        let cand = [ImportRecord::Candidate(ImportCandidate {
            hash: a.info_hash,
            hash_v2: None,
            name: Some(b"Alpha"),
            size: Some(5),
            privacy: Privacy::Unknown,
            source_at: None,
            decision: PASS,
        })];
        let merged = store
            .commit_import_batch(&ImportBatch {
                seq: 4,
                records: &cand,
                ..batch(4)
            })
            .unwrap();
        let BatchCommitted::Committed { outcomes, .. } = merged else {
            panic!("{merged:?}");
        };
        assert!(
            matches!(outcomes[..], [RecordOutcome::Merged(_)]),
            "{outcomes:?}"
        );
        assert_eq!(row(&store, &a).unwrap(), (sources, 0));
    }

    #[test]
    fn privacy_merges_to_the_more_restrictive() {
        use Privacy::*;
        for (a, b, want) in [
            (Public, Public, Public),
            (Public, Unknown, Unknown),
            (Unknown, Private, Private),
            (Private, Public, Private),
            (Private, Unknown, Private),
        ] {
            assert_eq!(a.merge(b), want);
            assert_eq!(b.merge(a), want);
        }
    }

    /// A held import record over a stored torrent: a hold by a hash rule,
    /// or one over a row that's partial, wins and deletes it with the
    /// hold; a content rule's hold over a verified, whole row only records
    /// the hit. A hash already held deletes what's stored under it.
    #[test]
    fn a_held_record_over_a_stored_torrent() {
        let n = |s: &Store, sql: &str| -> i64 { s.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        let stored_at = |s: &Store, h: [u8; 20], fl: i64| {
            s.conn
                .execute(
                    "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                         file_count, info_size, flags, discovered_at, metadata_at,
                         last_seen_at)
                     VALUES (?1, 'x', 1, 1, 1, 1, 1, ?2, 0, 0, 0)",
                    params![&h[..], fl],
                )
                .unwrap();
        };
        // (rule, the stored row's flags, whether the row stays), for a
        // candidate with one hash, which is its own. One that pairs a
        // different, claimed v2 hash is below.
        let cases = [
            ("P-1", 0, true),
            ("U-4", 0, true),
            ("L-3", 0, false),
            ("CS-1b", 0, false),
            ("worker-floor:2", 0, false),
            ("P-1", flags::FILES_PARTIAL, false),
            ("L-3", flags::FILES_PARTIAL, false),
        ];
        for (rule, fl, stays) in cases {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let src = store.register_source("magnetico", "1", T).unwrap();
            let job = reading(&mut store);
            stored_at(&store, [1; 20], fl);
            let hashes = [[1u8; 20]];
            let hit = [Filtered {
                hashes: &hashes,
                rule,
                action: 4,
                held: Some(Held::Tombstone),
                sealed: None,
                evidence: &[],
                at: T,
                expires_at: T,
                adult_hold: false,
            }];
            let records = [ImportRecord::Candidate(ImportCandidate {
                hash: InfoHash([1; 20]),
                hash_v2: None,
                name: Some(b"c"),
                size: None,
                privacy: Privacy::Unknown,
                source_at: None,
                decision: Decision {
                    hits: &hit,
                    marks: 0,
                    matched: None,
                    core_beneath: false,
                },
            })];
            store
                .commit_import_batch(&ImportBatch {
                    job: job.id,
                    seq: 1,
                    position: b"",
                    source: src,
                    source_bytes: 0,
                    at: T,
                    class_gen: None,
                    lists_epoch: None,
                    records: &records,
                })
                .unwrap();
            let rows = n(&store, "SELECT count(*) FROM torrents");
            let tombs = n(&store, "SELECT count(*) FROM tombstones");
            let hits = n(&store, "SELECT count(*) FROM filter_hits");
            assert_eq!(rows == 1, stays, "{rule} {fl}");
            assert_eq!(tombs == 0, stays, "{rule} {fl}");
            assert_eq!(hits, 1, "{rule} {fl}: the hit is recorded either way");
            assert_eq!(n(&store, "SELECT count(*) FROM reindex_log") == 0, stays);
        }
        // A torrent record held by a hash rule over a verified, whole row
        // with its hash: the hold wins and the row goes.
        for (rule, stays) in [("L-3", false), ("CS-1b", false), ("P-1", true)] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let src = store.register_source("magnetico", "1", T).unwrap();
            let job = reading(&mut store);
            let p = prepared(&store, "held.record");
            stored_at(&store, p.info_hash.0, 0);
            let hashes = [p.info_hash.0];
            let hit = [Filtered {
                hashes: &hashes,
                rule,
                action: 4,
                held: Some(Held::Tombstone),
                sealed: None,
                evidence: &[],
                at: T,
                expires_at: T,
                adult_hold: false,
            }];
            let records = [ImportRecord::Torrent(ImportTorrent {
                torrent: &p,
                completeness: Completeness::Partial,
                verification: Verification::Unknown,
                privacy: Privacy::Unknown,
                repair: 0,
                source_at: None,
                files_dropped: 0,
                decision: Decision {
                    hits: &hit,
                    marks: 0,
                    matched: None,
                    core_beneath: false,
                },
            })];
            store
                .commit_import_batch(&ImportBatch {
                    job: job.id,
                    seq: 1,
                    position: b"",
                    source: src,
                    source_bytes: 0,
                    at: T,
                    class_gen: None,
                    lists_epoch: None,
                    records: &records,
                })
                .unwrap();
            assert_eq!(
                n(&store, "SELECT count(*) FROM torrents") == 1,
                stays,
                "{rule}"
            );
        }
        // A hold on a hybrid torrent record over two rows, a v1-only one and
        // one under its truncated v2 hash alone, one of them partial. A
        // rule's or a pack's leaves both: one has verified details. The
        // core's takes both, as its hold covers both, also beneath a rule.
        // Either row may be the partial one: which row a lookup finds first
        // never decides it.
        for (partial_first, (rule, core_beneath, stays)) in
            [true, false].into_iter().flat_map(|p| {
                [
                    ("P-1", false, true),
                    ("U-1", false, true),
                    ("U-1", true, false),
                    ("CS-4a", false, false),
                ]
                .map(|c| (p, c))
            })
        {
            use lodestar_bencode::{OwnedValue, to_vec};
            let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
            let leaf = OwnedValue::Dict(
                [(
                    b"".to_vec(),
                    OwnedValue::Dict(
                        [
                            (b"length".to_vec(), OwnedValue::Int(5)),
                            (b"pieces root".to_vec(), b(&[5; 32])),
                        ]
                        .into_iter()
                        .collect(),
                    ),
                )]
                .into_iter()
                .collect(),
            );
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (
                        b"file tree".to_vec(),
                        OwnedValue::Dict([(b"h".to_vec(), leaf)].into_iter().collect()),
                    ),
                    (b"length".to_vec(), OwnedValue::Int(5)),
                    (b"meta version".to_vec(), OwnedValue::Int(2)),
                    (b"name".to_vec(), b(b"h")),
                    (b"piece length".to_vec(), OwnedValue::Int(16_384)),
                    (b"pieces".to_vec(), b(&[0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let p = store.preparer().prepare(&info, None).unwrap();
            let src = store.register_source("magnetico", "1", T).unwrap();
            let job = reading(&mut store);
            let hs: Vec<[u8; 20]> = p.swarm_hashes().map(|h| h.0).collect();
            assert_eq!(hs.len(), 2);
            let (first, second) = if partial_first {
                (flags::FILES_PARTIAL, 0)
            } else {
                (0, flags::FILES_PARTIAL)
            };
            stored_at(&store, hs[0], first);
            let mut v2_only = [3u8; 32];
            v2_only[..20].copy_from_slice(&hs[1]);
            store
                .conn
                .execute(
                    "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len,
                         piece_count, file_count, info_size, flags, discovered_at,
                         metadata_at, last_seen_at)
                     VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, ?3, 0, 0, 0)",
                    params![&[0x77u8; 20][..], &v2_only[..], second],
                )
                .unwrap();
            let hit = [Filtered {
                hashes: &hs,
                rule,
                action: 4,
                held: Some(Held::Tombstone),
                sealed: None,
                evidence: &[],
                at: T,
                expires_at: T,
                adult_hold: false,
            }];
            let records = [ImportRecord::Torrent(ImportTorrent {
                torrent: &p,
                completeness: Completeness::Partial,
                verification: Verification::Unknown,
                privacy: Privacy::Unknown,
                repair: 0,
                source_at: None,
                files_dropped: 0,
                decision: Decision {
                    hits: &hit,
                    marks: 0,
                    matched: None,
                    core_beneath,
                },
            })];
            store
                .commit_import_batch(&ImportBatch {
                    job: job.id,
                    seq: 1,
                    position: b"",
                    source: src,
                    source_bytes: 0,
                    at: T,
                    class_gen: None,
                    lists_epoch: None,
                    records: &records,
                })
                .unwrap();
            // Both or neither: nothing stays stored under a held hash.
            let what = format!("{partial_first} {rule} {core_beneath}");
            let gone = if stays { 0 } else { 2 };
            for (table, rows) in [
                ("torrents", 2 - gone),
                ("tombstones", gone),
                ("reindex_log", gone),
                ("filter_hits", 1),
            ] {
                let sql = format!("SELECT count(*) FROM {table}");
                assert_eq!(n(&store, &sql), rows, "{table}: {what}");
            }
        }
        // A hash already held: the record is refused and the stored torrent
        // under it deleted, as the hold's own write would have.
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("magnetico", "1", T).unwrap();
        let job = reading(&mut store);
        stored_at(&store, [2; 20], 0);
        store
            .conn
            .execute(
                "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 2, 1)",
                [&[2u8; 20][..]],
            )
            .unwrap();
        let records = [ImportRecord::Candidate(ImportCandidate {
            hash: InfoHash([2; 20]),
            hash_v2: None,
            name: Some(b"c"),
            size: None,
            privacy: Privacy::Unknown,
            source_at: None,
            decision: PASS,
        })];
        store
            .commit_import_batch(&ImportBatch {
                job: job.id,
                seq: 1,
                position: b"",
                source: src,
                source_bytes: 0,
                at: T,
                class_gen: None,
                lists_epoch: None,
                records: &records,
            })
            .unwrap();
        assert_eq!(n(&store, "SELECT count(*) FROM torrents"), 0);
    }

    /// A candidate pairs a stored torrent's hash with a held one as its
    /// claimed v2: the record is refused, and nothing stored under the
    /// hash that isn't held goes. A hash rule's hold on a candidate is
    /// judged like a content rule's over a verified, whole row: the row
    /// stays. Over a row a remote worker prepared and this node hasn't
    /// verified, a content rule's hold wins.
    #[test]
    fn a_candidate_deletes_only_what_its_holds_cover() {
        let n = |s: &Store, sql: &str| -> i64 { s.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        let stored_at = |s: &Store, h: [u8; 20], fl: i64| {
            s.conn
                .execute(
                    "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                         file_count, info_size, flags, discovered_at, metadata_at,
                         last_seen_at)
                     VALUES (?1, 'x', 1, 1, 1, 1, 1, ?2, 0, 0, 0)",
                    params![&h[..], fl],
                )
                .unwrap();
        };
        let commit = |s: &mut Store, cand: ImportCandidate<'_>| {
            let src = s.register_source("magnetico", "1", T).unwrap();
            let job = reading(s);
            let records = [ImportRecord::Candidate(cand)];
            s.commit_import_batch(&ImportBatch {
                job: job.id,
                seq: 1,
                position: b"",
                source: src,
                source_bytes: 0,
                at: T,
                class_gen: None,
                lists_epoch: None,
                records: &records,
            })
            .unwrap();
        };
        let mut v2 = [9u8; 32];
        v2[..20].copy_from_slice(&[6; 20]);
        // Stored under [5]; [6] is in the floor; the candidate is [5] with
        // [6] as its claimed v2.
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        stored_at(&store, [5; 20], 0);
        store
            .conn
            .execute(
                "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 2, 1)",
                [&[6u8; 20][..]],
            )
            .unwrap();
        commit(
            &mut store,
            ImportCandidate {
                hash: InfoHash([5; 20]),
                hash_v2: Some(lodestar_metainfo::InfoHashV2(v2)),
                name: Some(b"c"),
                size: None,
                privacy: Privacy::Unknown,
                source_at: None,
                decision: PASS,
            },
        );
        assert_eq!(n(&store, "SELECT count(*) FROM torrents"), 1);

        let hashes = [[5u8; 20], [6; 20]];
        let hit = |rule| Filtered {
            hashes: &hashes,
            rule,
            action: 4,
            held: Some(Held::Tombstone),
            sealed: None,
            evidence: &[],
            at: T,
            expires_at: T,
            adult_hold: false,
        };
        for (rule, fl, stays) in [("L-3", 0, true), ("P-1", flags::REMOTE_UNVERIFIED, false)] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            stored_at(&store, [5; 20], fl);
            crate::pairs::record(&store.conn, &[[5; 20], [7; 20]]).unwrap();
            // Another torrent, stored under the hash the candidate claims
            // as its v2.
            stored_at(&store, [6; 20], 0);
            let hits = [hit(rule)];
            commit(
                &mut store,
                ImportCandidate {
                    hash: InfoHash([5; 20]),
                    hash_v2: Some(lodestar_metainfo::InfoHashV2(v2)),
                    name: Some(b"c"),
                    size: None,
                    privacy: Privacy::Unknown,
                    source_at: None,
                    decision: Decision {
                        hits: &hits,
                        marks: 0,
                        matched: None,
                        core_beneath: false,
                    },
                },
            );
            let left = |s: &Store| n(s, "SELECT count(*) FROM torrents");
            assert_eq!(left(&store), if stays { 2 } else { 1 }, "{rule}");
            let paired = n(&store, "SELECT count(*) FROM swarm_pair_keys");
            assert_eq!(paired, 2, "{rule}: [5] is stored or held");
            assert_eq!(n(&store, "SELECT count(*) FROM filter_hits"), 1, "{rule}");
            // No hold under the claimed hash: the next start's sweep
            // leaves the other torrent.
            let held_v2 = format!(
                "SELECT count(*) FROM tombstones WHERE hash = x'{}'",
                "06".repeat(20)
            );
            assert_eq!(n(&store, &held_v2), 0, "{rule}");
            store.sweep_held_stored().unwrap();
            assert_eq!(left(&store), if stays { 2 } else { 1 }, "{rule}");
        }
        // A row stored under the claimed hash alone goes, with the pair of
        // its own hashes, which nothing uses then.
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        stored_at(&store, [6; 20], flags::REMOTE_UNVERIFIED);
        crate::pairs::record(&store.conn, &[[6; 20], [8; 20]]).unwrap();
        let hits = [hit("P-1")];
        commit(
            &mut store,
            ImportCandidate {
                hash: InfoHash([5; 20]),
                hash_v2: Some(lodestar_metainfo::InfoHashV2(v2)),
                name: Some(b"c"),
                size: None,
                privacy: Privacy::Unknown,
                source_at: None,
                decision: Decision {
                    hits: &hits,
                    marks: 0,
                    matched: None,
                    core_beneath: false,
                },
            },
        );
        assert_eq!(n(&store, "SELECT count(*) FROM torrents"), 0);
        assert_eq!(n(&store, "SELECT count(*) FROM swarm_pair_keys"), 0);
        // A hybrid candidate whose two hashes are both the stored row's own,
        // found by either: a hash rule's hold deletes the row and holds
        // both hashes.
        for (own, other) in [([5u8; 20], [6u8; 20]), ([6; 20], [5; 20])] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let mut row_v2 = [4u8; 32];
            row_v2[..20].copy_from_slice(&[6; 20]);
            store
                .conn
                .execute(
                    "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len,
                         piece_count, file_count, info_size, flags, discovered_at,
                         metadata_at, last_seen_at)
                     VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 0, 0, 0)",
                    params![&[5u8; 20][..], &row_v2[..]],
                )
                .unwrap();
            let mut claimed = [9u8; 32];
            claimed[..20].copy_from_slice(&other);
            let both = [own, other];
            let hits = [Filtered {
                hashes: &both,
                ..hit("CS-1b")
            }];
            commit(
                &mut store,
                ImportCandidate {
                    hash: InfoHash(own),
                    hash_v2: Some(lodestar_metainfo::InfoHashV2(claimed)),
                    name: Some(b"c"),
                    size: None,
                    privacy: Privacy::Unknown,
                    source_at: None,
                    decision: Decision {
                        hits: &hits,
                        marks: 0,
                        matched: None,
                        core_beneath: false,
                    },
                },
            );
            assert_eq!(n(&store, "SELECT count(*) FROM torrents"), 0, "{own:?}");
            assert_eq!(n(&store, "SELECT count(*) FROM tombstones"), 2, "{own:?}");
        }
        // A held candidate with nothing stored under its own hash holds
        // only that hash too.
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        stored_at(&store, [6; 20], 0);
        let hits = [hit("P-1")];
        commit(
            &mut store,
            ImportCandidate {
                hash: InfoHash([8; 20]),
                hash_v2: Some(lodestar_metainfo::InfoHashV2(v2)),
                name: Some(b"c"),
                size: None,
                privacy: Privacy::Unknown,
                source_at: None,
                decision: Decision {
                    hits: &hits,
                    marks: 0,
                    matched: None,
                    core_beneath: false,
                },
            },
        );
        store.sweep_held_stored().unwrap();
        assert_eq!(n(&store, "SELECT count(*) FROM torrents"), 1);
    }

    /// A candidate that pairs a stored row's hash with a claimed v2: a
    /// hash rule's hold on it applies when the rule matched the
    /// candidate's own hash, and is written under that hash, whose row
    /// goes; the torrent under the claimed hash stays. A match on the
    /// claimed hash is judged as a content rule's over the verified, whole
    /// row, which stays.
    #[test]
    fn a_claimed_pair_holds_by_hash_only_on_its_own_hash() {
        let n = |s: &Store, sql: &str| -> i64 { s.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        let mut v2 = [9u8; 32];
        v2[..20].copy_from_slice(&[6; 20]);
        let hashes = [[5u8; 20], [6; 20]];
        for (matched, own_held) in [([5u8; 20], true), ([6; 20], false)] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            for h in hashes {
                store
                    .conn
                    .execute(
                        "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                             file_count, info_size, flags, discovered_at, metadata_at,
                             last_seen_at)
                         VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 0, 0, 0)",
                        [&h[..]],
                    )
                    .unwrap();
            }
            let hits = [Filtered {
                hashes: &hashes,
                rule: "L-3",
                action: 4,
                held: Some(Held::Tombstone),
                sealed: None,
                evidence: &[],
                at: T,
                expires_at: T,
                adult_hold: false,
            }];
            let src = store.register_source("magnetico", "1", T).unwrap();
            let job = reading(&mut store);
            let records = [ImportRecord::Candidate(ImportCandidate {
                hash: InfoHash([5; 20]),
                hash_v2: Some(lodestar_metainfo::InfoHashV2(v2)),
                name: Some(b"c"),
                size: None,
                privacy: Privacy::Unknown,
                source_at: None,
                decision: Decision {
                    hits: &hits,
                    marks: 0,
                    matched: Some(matched),
                    core_beneath: false,
                },
            })];
            store
                .commit_import_batch(&ImportBatch {
                    job: job.id,
                    seq: 1,
                    position: b"",
                    source: src,
                    source_bytes: 0,
                    at: T,
                    class_gen: None,
                    lists_epoch: None,
                    records: &records,
                })
                .unwrap();
            let under = |h: u8, table: &str| {
                n(
                    &store,
                    &format!(
                        "SELECT count(*) FROM {table} WHERE {} = x'{}'",
                        if table == "torrents" {
                            "info_hash"
                        } else {
                            "hash"
                        },
                        format!("{h:02x}").repeat(20)
                    ),
                )
            };
            let what = format!("{matched:?}");
            assert_eq!(under(5, "torrents"), i64::from(!own_held), "{what}");
            assert_eq!(under(5, "tombstones"), i64::from(own_held), "{what}");
            assert_eq!(
                under(6, "torrents"),
                1,
                "{what}: the claimed hash's torrent stays"
            );
            assert_eq!(under(6, "tombstones"), 0, "{what}: nothing held under it");
        }
    }

    #[test]
    fn codes_round_trip() {
        for p in Phase::ALL {
            assert_eq!(Phase::from_code(p.code()), Some(*p));
        }
        for c in Control::ALL {
            assert_eq!(Control::from_code(c.code()), Some(*c));
        }
        for r in Reason::ALL {
            assert_eq!(Reason::from_code(r.code()), Some(*r));
        }
        assert_eq!(Phase::from_code(7), None);
        assert_eq!(Reason::NeedsCredentials.label(), "needs_credentials");
    }
}
