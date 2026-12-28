//! The filters API (architecture §20.7, §20.10–§20.12): the rule set,
//! the review queue, and changes to filtering.
//!
//! Every change goes through one protocol:
//! - `POST /filters/preview` returns what the change would do: an impact
//!   preview and, for a change that weakens protection, a plain-language
//!   effect warning. It never applies anything and never asks for the
//!   password.
//! - `POST /filters/apply` applies it. A weakening change is refused with
//!   428 and the same warning until it's sent again with the admin
//!   password, every time (§20.11). Strengthening changes need neither.
//!
//! No change is recorded anywhere: no author, reason or history. The one
//! previous rule set is kept for Undo (§20.5.6). The guardrails (the
//! locked floor, protective core actions, valid overrides and exceptions)
//! hold on this server whatever a client sends.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use lodestar_classify::ContentType;
use lodestar_filter::lists::SharedIps;
use lodestar_filter::load::{
    KIND_HASHES, KIND_KEYWORD, KIND_PAYLOAD, KIND_QUERY, STAND_INS_KEY, StandIns, decode_match,
    encode_match, rule_query, stored_rule_reads,
};
use lodestar_filter::packs::manifest::{self as pack_manifest, Manifest};
use lodestar_filter::packs::overrides::{
    self as pack_overrides, Effect as OverrideEffect, PackOverride, PackOverrides,
};
use lodestar_filter::packs::upgrade::{self as pack_upgrade, Applied};
use lodestar_filter::{
    Action, CoreRule, Doc, Engine, Exception, Facts, Fixture, Handle, HeldSet, Item,
    MAX_CLASS_RULES, Match, Origin, Override, Pack, PackRule, RuleRef, Sealer, Strength,
    turns_on_files, waits_for_files,
};
use lodestar_search::{Node, Units, parse_with};
use lodestar_store::{ExceptionRow, FloorSource, OverrideRow, RuleRow, RuleSet, Store};
use serde_json::{Value, json};
use utoipa::OpenApi;

use crate::ApiState;
use crate::auth::{self, auth_error};
use crate::dto::auth::OkResponse;
use crate::dto::filters::{
    AllowEntry, ApplyResponse, BlocksSizes, ClassRule, ClassRuleAdded, ClassRuleRemoved, Classes,
    Confirmed, ConfirmedEntry, ConfirmedSizes, CoreRuleState, CorrectResponse, Decision,
    DecisionCount, Detection, DetectionExample, ExceptionEntry, FixtureCounts, Fixtures, JobPhase,
    JobProgress, JobStarted, JobState, JobStatus, OverrideEntry, Overview, PackOverrideState,
    PackRuleState, PackState, PendingFloorEntry, QuarantineEntry, Queue, QueueQuery, RuleEntry,
    SameSizes, SameSizesQuery, Strictness, TestResponse, TestResult, TombstoneEntry, Tombstones,
    TombstonesQuery,
};
pub use crate::dto::filters::{
    Assessment, Change, ChangeBody, ClassRuleBody, CorrectBody, IdBody, MatchInput, Preview,
    Sample, SampleFile, StrictnessBody, TestBody,
};
use crate::error::{ApiError, ApiResult, internal};
use crate::extract::{ClientIp, Json as JsonBody, Path, Query, same_origin_json};
use crate::search::{SearchFailure, SearchGate};

mod clock;
mod packs;
mod standin;
pub use clock::{ClockTick, DatesRetry};
pub use standin::{Rejudged, stand_in_notice};

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(paths(
    overview,
    queue,
    tombstones,
    confirmed,
    same_sizes,
    fixtures,
    test,
    strictness,
    subscriptions::list,
    classes,
    correct,
    add_class_rule,
    remove_class_rule,
    preview,
    start_preview,
    preview_job,
    cancel_preview,
    apply
))]
pub(crate) struct ApiDoc;

mod subscriptions;

/// What the filters API works with. The store is the writable control
/// connection, not the ingest writer's.
#[derive(Debug)]
pub struct FiltersApi {
    pub store: Arc<Mutex<Store>>,
    pub engine: Arc<Handle>,
    pub held: Arc<HeldSet>,
    pub sealer: Option<Arc<Sealer>>,
    pub ips: Arc<SharedIps>,
    /// For finding the stored torrents a classification rule matches.
    pub index: Option<lodestar_search::SearchHandle>,
    /// Starts another background-enrichment pass in the pipeline.
    pub reenrich: Arc<AtomicBool>,
    pub jobs: PreviewJobs,
    /// How long a quarantine lasts (§20.3), for a torrent a correction
    /// relabels adult and filtering then holds back.
    pub quarantine_secs: i64,
    /// The server's shutdown, the only thing that stops a re-queue: a
    /// deadline never does, or a new rule's existing matches would stay
    /// unmarked. A re-queue cut short stays pending and runs again at the
    /// next start ([`FiltersApi::resume_requeues`]).
    pub shutdown: lodestar_search::CancelToken,
    /// The registered always-adult sources, as a bitset over source ids
    /// (X-source-adult; `lodestar_pipeline::Pipeline::adult_sources`). A
    /// correction never un-adults a torrent one of them found unless it
    /// says Not adult. Empty while none is registered.
    pub adult_sources: u64,
}

/// The replay window (§20.10).
const REPLAY_SECS: i64 = 30 * 86_400;
/// Stored torrents a payload's signature is looked up in, at most
/// ([`FiltersApi::payload_specific`]): more than one only to pass over a
/// partial or unreadable list.
const PAYLOAD_CANDIDATES: usize = 16;
/// Distinct payloads the overview looks up per request, at most
/// ([`FiltersApi::exceptions_never_applying`]).
const MAX_PAYLOAD_LOOKUPS: usize = 256;
/// Rows read for a preview.
const PREVIEW_ROWS: usize = 100_000;
/// Quarantine rows per review-queue page, at most and by default.
const QUEUE_PAGE: usize = 1_000;
/// Hashes listed per source of pending floor removals.
const PENDING_HASHES: usize = 1_000;
/// Floor entries one removal settles at most, and a request may name: a
/// larger pending list is removed in batches, each confirmed.
const MAX_FLOOR_BATCH: usize = 10_000;
/// Torrents of a report whose file sizes its preview reads, at most.
const REPORT_SIZES: usize = 16;

/// The filters routes (§20.7): all behind a session.
pub fn routes() -> Router<ApiState> {
    auth::protected(
        Router::new()
            .route("/filters", get(overview))
            .route("/filters/queue", get(queue))
            .route("/filters/tombstones", get(tombstones))
            .route("/filters/confirmed", get(confirmed))
            .route("/filters/same-sizes", get(same_sizes))
            .route("/filters/fixtures", get(fixtures))
            .route("/filters/test", post(test))
            .route("/filters/strictness", post(strictness))
            .route("/filters/subscriptions", get(subscriptions::list))
            .route("/classify", get(classes))
            .route("/classify/correct", post(correct))
            .route("/classify/rules", post(add_class_rule))
            .route("/classify/rules/remove", post(remove_class_rule))
            .route("/filters/preview", post(preview))
            .route("/filters/preview/jobs", post(start_preview))
            .route("/filters/preview/jobs/{id}", get(preview_job))
            .route("/filters/preview/jobs/{id}/cancel", post(cancel_preview))
            .route("/filters/apply", post(apply)),
    )
}

/// A 400 for a change or test the filters refuse.
fn bad(code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::bad_request(code, message.into())
}

fn not_found(code: &'static str, message: &'static str) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, code, message)
}

/// `hashes` and those paired with one, which their holds cover too: read
/// before a release, which can drop the pair with the hold.
fn with_partners(store: &Store, hashes: &[[u8; 20]]) -> ApiResult<Vec<[u8; 20]>> {
    let mut all = hashes.to_vec();
    all.extend(store.swarm_partners(hashes).map_err(internal)?);
    Ok(all)
}

fn conflict(code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, code, message.into())
}

fn nothing_held() -> ApiError {
    conflict("nothing_held", "No version of that list is held.")
}

fn internal_none() -> ApiError {
    internal("a subscribe change without a list")
}

/// The state changed since the preview so that this change now weakens
/// filtering (or weakens it differently): it must be previewed and
/// confirmed again.
fn changed_since_preview() -> ApiError {
    conflict(
        "changed_since_preview",
        "Filtering changed since this was previewed: preview it again.",
    )
}

fn hex20(s: &str) -> ApiResult<[u8; 20]> {
    let s = s.trim();
    if s.len() != 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad(
            "bad_hash",
            format!("{s:?} isn't a 40-digit info hash."),
        ));
    }
    let mut out = [0u8; 20];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex");
    }
    Ok(out)
}

fn hex(h: &[u8]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn floor_source(key: &str) -> ApiResult<FloorSource> {
    FloorSource::from_key(key).ok_or_else(|| {
        bad(
            "unknown_floor_source",
            "A floor source is file:<path> or list:<id>.",
        )
        .field("source")
    })
}

/// The pending entries of `source` a floor change names: `hashes`, or all.
fn pending_chosen(
    store: &Store,
    source: &FloorSource,
    hashes: Option<&[String]>,
) -> ApiResult<Vec<[u8; 20]>> {
    if hashes.is_some_and(|hs| hs.len() > MAX_FLOOR_BATCH) {
        return Err(bad(
            "too_many_hashes",
            format!("Settle at most {MAX_FLOOR_BATCH} floor entries at a time."),
        )
        .field("hashes"));
    }
    let pending = store.pending_floor_of(source).map_err(internal)?;
    let chosen: Vec<[u8; 20]> = match hashes {
        Some(hs) => {
            let hs: HashSet<[u8; 20]> = hs.iter().map(|h| hex20(h)).collect::<ApiResult<_>>()?;
            pending.into_iter().filter(|p| hs.contains(p)).collect()
        }
        None => pending,
    };
    if chosen.is_empty() {
        return Err(not_found(
            "floor_removal_not_found",
            "There's no such pending floor removal.",
        ));
    }
    Ok(chosen)
}

fn action(name: &str) -> ApiResult<Action> {
    [
        Action::Flag,
        Action::Demote,
        Action::Hide,
        Action::Quarantine,
        Action::Drop,
    ]
    .into_iter()
    .find(|a| a.as_str() == name)
    .ok_or_else(|| {
        bad(
            "unknown_action",
            "The action must be flag, demote, hide, quarantine or drop.",
        )
        .field("action")
    })
}

/// Stored query text as `GET /filters` lists it. Stored text reads with
/// [`Units::Stored`] (`KB`…`TB` in 1,024s) and what the editor sends back
/// reads as typed, so a row stored before typed units whose two readings
/// differ is listed as that stored reading written out, in bytes or IEC
/// units, which reads the same both ways: sending the listed text back
/// (the pack override editor resends its `unless`) keeps the row's match
/// set. Every other row, and one that doesn't read, is listed as stored.
/// A row near the parser's limit can write out past it: that listed text
/// is then refused when sent back, rather than read with another size.
fn listed(text: &str) -> String {
    match lodestar_filter::load::rule_query(text) {
        Some(stored) if parse_with(text, Units::Typed).ok().as_ref() != Some(&stored) => {
            stored.to_query()
        }
        _ => text.to_owned(),
    }
}

/// A query the user typed in the Filters editor: a rule or its `unless`,
/// an *Always allow* entry, an override's query or scope, an exception's
/// query, a classification rule, or the live test's draft. It reads sizes
/// as the search bar does ([`Units::Typed`], architecture §10.12), so a
/// rule typed as `size:>10GB` means what the same search does. Every
/// caller that stores it writes its `to_query()`, in bytes or IEC units,
/// which both readings and every release read the same way; stored text
/// is read back with `lodestar_filter::load::rule_query`
/// ([`Units::Stored`]), so existing rules keep their match set.
fn query(text: &str) -> ApiResult<Node> {
    let node = parse_with(text, Units::Typed).map_err(|e| {
        bad(
            "query_syntax",
            format!("The query doesn't parse: {}", e.message),
        )
        .span(e.start, e.end)
    })?;
    // The judge doesn't know an item's provenance: claims and fetched
    // metadata are judged alike, and its sources aren't known yet
    // (SRC-3), nor which sources identified it (ENR-11). A rule on them
    // would silently never match, or with `-`, match everything.
    if node.mentions_provenance() {
        return Err(bad(
            "provenance_in_rule",
            "Rules can't test verified:, source:, network:, sig:, a catalogue ID (imdb:, tmdb:, …) or \
             a /regex/. Filters judge what a torrent says it is, before search knows where it came \
             from or what it's a copy of.",
        ));
    }
    // What's stored must read back: a typed size can write out longer
    // than it was typed (`size:>10GB` is `size:>9765625KiB`), and stored
    // text past the parser's limit wouldn't load.
    let max = lodestar_search::query::MAX_QUERY_BYTES;
    if node.to_query().len() > max {
        return Err(bad(
            "query_syntax",
            format!("The query is over {max} bytes once written out in full."),
        ));
    }
    Ok(node)
}

fn days(d: Option<u32>, now: i64) -> Option<i64> {
    d.map(|d| now + i64::from(d.min(3650)) * 86_400)
}

impl MatchInput {
    fn to_match(&self) -> ApiResult<Match> {
        let given = [
            self.hashes.is_some(),
            self.keyword.is_some(),
            self.query.is_some(),
            self.payload.is_some(),
        ];
        if given.iter().filter(|g| **g).count() != 1 {
            return Err(bad(
                "bad_match",
                "Give exactly one of hashes, keyword, query or payload.",
            ));
        }
        if let Some(hs) = &self.hashes {
            if hs.is_empty() {
                return Err(bad("bad_match", "Give at least one hash.").field("hashes"));
            }
            return Ok(Match::Hashes(
                hs.iter().map(|h| hex20(h)).collect::<ApiResult<_>>()?,
            ));
        }
        if let Some(k) = &self.keyword {
            return Ok(Match::Keyword(k.clone()));
        }
        if let Some(q) = &self.query {
            return Ok(Match::Query(query(q)?));
        }
        let p = self.payload.as_deref().unwrap_or_default();
        u64::from_str_radix(p, 16)
            .ok()
            .filter(|_| p.len() == 16)
            .map(Match::Payload)
            .ok_or_else(|| {
                bad("bad_match", "A payload signature is 16 hex digits.").field("payload")
            })
    }
}

/// How far a preview has got (§20.10): shared with a running job, read by
/// `GET /filters/preview/jobs/{id}`.
#[derive(Debug, Default)]
pub struct Progress {
    phase: AtomicU8,
    done: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
}

const PHASES: [JobPhase; 4] = [
    JobPhase::Reading,
    JobPhase::Quarantine,
    JobPhase::Tombstones,
    JobPhase::Done,
];
const READING: u8 = 0;
const QUARANTINE: u8 = 1;
const TOMBSTONES: u8 = 2;
const DONE: u8 = 3;

impl Progress {
    fn begin(&self, phase: u8, total: usize) {
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total as u64, Ordering::Relaxed);
        self.phase.store(phase, Ordering::Release);
    }

    /// Counts `n` more items; refused once the job was cancelled.
    fn step(&self, n: u64) -> ApiResult<()> {
        self.done.fetch_add(n, Ordering::Relaxed);
        if self.cancelled.load(Ordering::Acquire) {
            return Err(conflict("preview_cancelled", "The preview was cancelled."));
        }
        Ok(())
    }

    /// Stops the preview at its next step.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    fn snapshot(&self) -> JobProgress {
        let phase = self.phase.load(Ordering::Acquire) as usize;
        JobProgress {
            done: self.done.load(Ordering::Relaxed),
            phase: PHASES[phase.min(PHASES.len() - 1)],
            total: self.total.load(Ordering::Relaxed),
        }
    }
}

/// A preview running in the background (§20.10), so a large one never
/// holds a request open and can be cancelled.
#[derive(Debug, Default)]
pub struct Job {
    progress: Progress,
    result: Mutex<Option<ApiResult<Assessment>>>,
    finished: Mutex<Option<Instant>>,
}

impl Job {
    fn finish(&self, result: ApiResult<Assessment>) {
        *self.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        *self.finished.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    /// What `GET /filters/preview/jobs/{id}` reports.
    fn status(&self) -> JobStatus {
        let result = self.result.lock().unwrap_or_else(|e| e.into_inner());
        let cancelled = self.progress.cancelled.load(Ordering::Acquire);
        let (state, assessment, error) = match result.as_ref() {
            None => (JobState::Running, None, None),
            Some(Ok(a)) => (JobState::Done, Some(a.clone()), None),
            Some(Err(_)) if cancelled => (JobState::Cancelled, None, None),
            Some(Err(e)) => (JobState::Failed, None, Some(e)),
        };
        JobStatus {
            assessment,
            error: error.map(ApiError::error_body),
            progress: self.progress.snapshot(),
            state,
            status: error.map(|e| e.status().as_u16()),
        }
    }

    fn finished_at(&self) -> Option<Instant> {
        *self.finished.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs the preview `f` for this job. If it panics, the job still
    /// finishes, with a 500, so it never holds a running slot for good.
    fn run(&self, f: impl FnOnce(&Progress) -> ApiResult<Assessment>) {
        struct Guard<'a>(&'a Job);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                if self.0.finished_at().is_none() {
                    self.0
                        .finish(Err(internal("a filter preview job panicked")));
                }
            }
        }
        let guard = Guard(self);
        let result = f(&self.progress);
        guard.0.finish(result);
    }
}

/// The preview jobs of this server; finished ones are kept for
/// [`JOB_KEEP`], at most [`MAX_RETAINED`] of them.
#[derive(Debug, Default)]
pub struct PreviewJobs {
    next: AtomicU64,
    jobs: Mutex<HashMap<u64, Arc<Job>>>,
    /// Assessments running now, of every kind: preview jobs, inline
    /// previews and apply ([`MAX_ASSESSMENTS`]).
    assessing: AssessSlots,
    /// Whether a sweep of torrents with another reading is running
    /// ([`FiltersApi::sweep_readings`]).
    sweeping: AtomicBool,
    /// Held while a change searches for what it puts aside
    /// ([`FiltersApi::run_plan`]).
    searching: Mutex<()>,
}

/// The [`MAX_ASSESSMENTS`] slots.
#[derive(Debug)]
struct AssessSlots(Arc<tokio::sync::Semaphore>);

impl Default for AssessSlots {
    fn default() -> Self {
        AssessSlots(Arc::new(tokio::sync::Semaphore::new(MAX_ASSESSMENTS)))
    }
}

/// Previews running at once, at most.
const MAX_JOBS: usize = 4;
/// Assessments running at once, at most, whatever started them: each
/// replays the stored catches, so they're bounded together.
pub const MAX_ASSESSMENTS: usize = 4;

/// How long apply waits for one of the [`MAX_ASSESSMENTS`] slots
/// before it answers `429 too_many_previews`. Previews don't wait.
pub const APPLY_SLOT_WAIT: Duration = Duration::from_secs(10);

/// One of the [`MAX_ASSESSMENTS`] slots, given back when dropped.
#[derive(Debug)]
pub struct AssessSlot(#[allow(dead_code)] tokio::sync::OwnedSemaphorePermit);

fn too_many_previews() -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "too_many_previews",
        "Too many previews are running: wait for one to finish, or cancel it.",
    )
}
/// Jobs kept at most, running ones included; the oldest finished go first.
const MAX_RETAINED: usize = 64;
/// How long a finished preview's result is kept.
const JOB_KEEP: Duration = Duration::from_secs(600);

impl PreviewJobs {
    fn jobs(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<Job>>> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.retain(|_, j| j.finished_at().is_none_or(|at| at.elapsed() < JOB_KEEP));
        jobs
    }

    /// A slot for one assessment, or `429 too_many_previews` when all
    /// [`MAX_ASSESSMENTS`] are taken.
    pub fn assessing(&self) -> ApiResult<AssessSlot> {
        self.assessing
            .0
            .clone()
            .try_acquire_owned()
            .map(AssessSlot)
            .map_err(|_| too_many_previews())
    }

    /// [`PreviewJobs::assessing`], waiting up to `wait` for a slot.
    pub async fn assessing_within(&self, wait: Duration) -> ApiResult<AssessSlot> {
        match tokio::time::timeout(wait, self.assessing.0.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Ok(AssessSlot(permit)),
            _ => Err(too_many_previews()),
        }
    }

    fn start(&self) -> ApiResult<(u64, Arc<Job>)> {
        let mut jobs = self.jobs();
        let running = jobs.values().filter(|j| j.finished_at().is_none()).count();
        if running >= MAX_JOBS {
            return Err(too_many_previews());
        }
        while jobs.len() >= MAX_RETAINED {
            let oldest = jobs
                .iter()
                .filter_map(|(id, j)| j.finished_at().map(|at| (at, *id)))
                .min();
            match oldest {
                Some((_, id)) => jobs.remove(&id),
                None => break,
            };
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let job = Arc::new(Job::default());
        jobs.insert(id, job.clone());
        Ok((id, job))
    }

    fn get(&self, id: u64) -> ApiResult<Arc<Job>> {
        self.jobs()
            .get(&id)
            .cloned()
            .ok_or_else(|| not_found("preview_not_found", "There's no such preview."))
    }
}

/// The current state, read once per preview.
struct Snapshot {
    /// Every rule's held hashes: `(quarantined, tombstoned)`, counted in
    /// full (the rows below are the newest only).
    held: HashMap<String, (usize, usize)>,
    quarantine: Vec<lodestar_store::Quarantined>,
    tombstones: Vec<lodestar_store::Tombstone>,
    hits: Vec<(String, u8, i64)>,
}

impl Snapshot {
    fn read(store: &Store, now: i64) -> lodestar_store::Result<Snapshot> {
        Ok(Snapshot {
            held: store
                .held_counts()?
                .into_iter()
                .map(|(r, q, t)| (r, (q, t)))
                .collect(),
            quarantine: store.quarantined(PREVIEW_ROWS)?,
            tombstones: store.tombstones(PREVIEW_ROWS)?,
            hits: store.hit_counts(now - REPLAY_SECS)?,
        })
    }

    /// The preview for changes scoped to whole rules.
    fn for_rules(&self, rules: &[String]) -> Preview {
        let hit = |r: &str| rules.iter().any(|x| x == r);
        let core = |r: &str| CoreRule::from_id(r).is_some();
        let mark = |a: u8| {
            [Action::Hide, Action::Demote, Action::Flag]
                .iter()
                .any(|m| m.code() == a)
        };
        let live: Vec<&(String, u8, i64)> = self
            .hits
            .iter()
            .filter(|(r, a, _)| hit(r) && a & lodestar_store::SHADOW == 0)
            .collect();
        let caught: i64 = live.iter().map(|(_, _, n)| n).sum();
        Preview {
            quarantine: rules
                .iter()
                .filter_map(|r| self.held.get(r))
                .map(|h| h.0)
                .sum(),
            tombstones: rules
                .iter()
                .filter_map(|r| self.held.get(r))
                .map(|h| h.1)
                .sum(),
            stored: live
                .iter()
                .filter(|(_, a, _)| mark(*a))
                .map(|(_, _, n)| *n as u64)
                .sum(),
            caught_30d: caught,
            core_caught_30d: live
                .iter()
                .filter(|(r, _, _)| core(r))
                .map(|(_, _, n)| n)
                .sum(),
            per_day: caught as f64 / 30.0,
            estimate: false,
            removed_from_floor: 0,
        }
    }

    /// Items the `before` engine holds and `after` doesn't, judged from
    /// their sealed names; exact for hash matches.
    fn rejudged(
        &self,
        before: &Engine,
        after: &Engine,
        sealer: Option<&Sealer>,
        now: i64,
        progress: &Progress,
    ) -> ApiResult<Preview> {
        let mut p = Preview {
            estimate: true,
            ..Preview::default()
        };
        progress.begin(QUARANTINE, self.quarantine.len());
        for q in &self.quarantine {
            progress.step(1)?;
            let name = sealer
                .zip(q.sealed.as_deref())
                .and_then(|(s, sealed)| s.open(sealed).ok())
                .unwrap_or_default();
            let hashes = [q.hash];
            let item = Item {
                hashes: &hashes,
                name: &name,
                files: &[],
                content_type: ContentType::Other,
            };
            let (b, a) = (
                before.judge(&item, None, now).decision,
                after.judge(&item, None, now).decision,
            );
            let released = match (b, a) {
                (Some(_), None) => true,
                // Held by evidence a name can't show (files): released if
                // the new rules let its exact hash through.
                (None, None) => {
                    let blank = Item { name: "", ..item };
                    after.judge(&blank, None, now).decision.is_none()
                        && released_by_hash(after, &q.hash, &q.rule)
                }
                _ => false,
            };
            if released {
                p.quarantine += 1;
            }
        }
        progress.begin(TOMBSTONES, self.tombstones.len());
        for chunk in self.tombstones.chunks(1024) {
            p.tombstones += chunk
                .iter()
                .filter(|t| released_by_hash(after, &t.hash, &t.rule))
                .count();
            progress.step(chunk.len() as u64)?;
        }
        Ok(p)
    }
}

/// The rules Undo would weaken, going from `before` (the current engine
/// and `current` set) to `after` (the kept `previous` set): a core rule
/// or pack rule it switches off, your rule it removes, disables or edits,
/// a rule it puts an exception back on, a pack rule whose override it
/// changes, and, as the other changes count them, every rule an override
/// it puts back could bypass, or every layer an allow entry it puts back
/// skips. An upper bound, like the override's: what Undo only
/// strengthens adds nothing.
fn loosened(
    before: &Engine,
    after: &Engine,
    current: &RuleSet,
    previous: &RuleSet,
    snap: &Snapshot,
    now: i64,
) -> Weaker {
    let mut ids: Vec<String> = Vec::new();
    let mut cs = false;
    for r in CoreRule::ALL {
        if before.core.switches.is_on(r) && !after.core.switches.is_on(r) {
            ids.push(r.id().to_owned());
            cs = true;
        }
    }
    for r in PackRule::ALL {
        if before.packs.is_on(r) && !after.packs.is_on(r) {
            ids.push(r.id().to_owned());
        }
    }
    // Kept as it is now, id and all, or it's weaker or gone.
    for r in current.rules.iter().filter(|r| r.enabled) {
        if !previous.rules.contains(r) {
            ids.push(format!("U-{}", r.id));
        }
    }
    let exception = |e: &ExceptionRow| (e.rule.clone(), e.kind, e.value.clone());
    let have: HashSet<_> = current.exceptions.iter().map(exception).collect();
    for e in previous
        .exceptions
        .iter()
        .filter(|e| !have.contains(&exception(e)))
    {
        cs |= child_safety(&e.rule);
        ids.push(e.rule.clone());
    }
    // Any pack override Undo puts back, changes or takes away: a lighter
    // one weakens its rule, and so does removing a heavier one.
    let value = |set: &'_ RuleSet, rule: &str| {
        set.pack_overrides
            .iter()
            .find(|(r, _)| r == rule)
            .map(|(_, v)| v.clone())
    };
    for (rule, _) in previous
        .pack_overrides
        .iter()
        .chain(&current.pack_overrides)
    {
        if value(previous, rule) != value(current, rule) {
            ids.push(rule.clone());
        }
    }
    let ov = |o: &OverrideRow| (o.kind, o.value.clone(), o.strength, o.scope.clone());
    let have: HashSet<_> = current.overrides.iter().map(ov).collect();
    let override_back = previous
        .overrides
        .iter()
        .filter(|o| o.expires_at.is_none_or(|t| t > now))
        .any(|o| !have.contains(&ov(o)));
    if override_back {
        // Every rule that isn't locked could be bypassed (AddOverride),
        // the child-safety core's included.
        cs = true;
        ids.extend(
            snap.hits
                .iter()
                .map(|(r, _, _)| r.clone())
                .filter(|r| !CoreRule::from_id(r).is_some_and(|c| c.locked())),
        );
    }
    let allow_back = previous
        .allow
        .iter()
        .any(|(_, q)| !current.allow.iter().any(|(_, c)| c == q));
    if allow_back {
        // Your rules, the packs and the lists (AddAllow); never the core.
        ids.extend(snap.hits.iter().map(|(r, _, _)| r.clone()).filter(|r| {
            matches!(
                RuleRef::from_id(r),
                Some(RuleRef::User(_) | RuleRef::Pack(_) | RuleRef::List(_))
            )
        }));
    }
    ids.sort();
    ids.dedup();
    Weaker {
        rules: ids,
        child_safety: cs,
    }
}

/// What Undo weakens ([`loosened`]).
struct Weaker {
    /// The rules whose 30-day figures the preview counts.
    rules: Vec<String>,
    /// It switches a child-safety rule off, puts an exception back on one,
    /// or puts back an override that can bypass them, whatever they
    /// caught ([`Assessment::loosens_child_safety`]).
    child_safety: bool,
}

/// A child-safety rule's code, or a hold by one (`CS-4a+…`): its code
/// starts `CS-`, as the screen reads it (CS-0a included).
fn child_safety(rule: &str) -> bool {
    rule.starts_with("CS-")
}

/// The rule set kept for one-step Undo ([`FiltersApi::previous_data`]),
/// read back: what Undo restores, and what its preview judges.
struct Previous {
    /// Without pack versions: Undo never restores them.
    set: RuleSet,
    /// Each unlocked core rule's switch; a rule the snapshot doesn't name
    /// is on.
    core: Vec<(CoreRule, bool)>,
}

impl Previous {
    fn parse(data: &[u8]) -> serde_json::Result<Previous> {
        let v: Value = serde_json::from_slice(data)?;
        let unhex = |s: &Value| -> Vec<u8> {
            let s = s.as_str().unwrap_or_default();
            // By bytes, so a corrupt (non-ASCII) value can't panic.
            s.as_bytes()
                .chunks_exact(2)
                .filter_map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
                .collect()
        };
        let arr = |k: &str| v[k].as_array().cloned().unwrap_or_default();
        let mut set = RuleSet {
            rules: arr("rules")
                .iter()
                .map(|r| RuleRow {
                    id: r["id"].as_i64().unwrap_or_default(),
                    query: r["query"].as_str().unwrap_or_default().to_owned(),
                    action: r["action"].as_u64().unwrap_or_default() as u8,
                    enabled: r["enabled"].as_bool().unwrap_or(true),
                    shadow_until: r["shadow_until"].as_i64(),
                    unless_query: r["unless"].as_str().map(str::to_owned),
                })
                .collect(),
            pack_switches: arr("packs")
                .iter()
                .filter_map(|p| Some((p[0].as_str()?.to_owned(), p[1].as_bool()?)))
                .collect(),
            overrides: arr("overrides")
                .iter()
                .map(|o| OverrideRow {
                    id: o["id"].as_i64().unwrap_or_default(),
                    kind: o["kind"].as_u64().unwrap_or_default() as u8,
                    value: unhex(&o["value"]),
                    strength: o["strength"].as_u64().unwrap_or_default() as u8,
                    scope: o["scope"].as_str().map(str::to_owned),
                    created_at: o["created_at"].as_i64().unwrap_or_default(),
                    expires_at: o["expires_at"].as_i64(),
                    shadow_until: o["shadow_until"].as_i64(),
                    hits: o["hits"].as_i64().unwrap_or_default(),
                })
                .collect(),
            exceptions: arr("exceptions")
                .iter()
                .map(|e| ExceptionRow {
                    id: e["id"].as_i64().unwrap_or_default(),
                    rule: e["rule"].as_str().unwrap_or_default().to_owned(),
                    kind: e["kind"].as_u64().unwrap_or_default() as u8,
                    value: unhex(&e["value"]),
                })
                .collect(),
            allow: arr("allow")
                .iter()
                .filter_map(|a| Some((a[0].as_i64()?, a[1].as_str()?.to_owned())))
                .collect(),
            // A snapshot from before RP-2 has none, as that set had none.
            pack_overrides: arr("pack_overrides")
                .iter()
                .filter_map(|o| {
                    let rule = o["rule"].as_str()?.to_owned();
                    let value = match o["text"].as_str() {
                        Some(t) => Ok(t.to_owned()),
                        None => Err(unhex(&o["hex"])),
                    };
                    Some((rule, value))
                })
                .collect(),
            // Never restored: Undo leaves the applied pack versions.
            ..RuleSet::default()
        };
        if v.get("packs_seeded").is_none() {
            // Taken before RP-0 split SC-2 out of SC-1: SC-2 gets SC-1's
            // switch and exceptions, as seeding gave it.
            set.pack_switches = pack_upgrade::copy_sc1_switch(&set.pack_switches);
            let mut next = set.exceptions.iter().map(|e| e.id).max().unwrap_or(0);
            let copies: Vec<ExceptionRow> = set
                .exceptions
                .iter()
                .filter(|e| e.rule == PackRule::Sc1.id())
                .map(|e| {
                    next += 1;
                    ExceptionRow {
                        id: next,
                        rule: PackRule::Sc2.id().to_owned(),
                        ..e.clone()
                    }
                })
                .collect();
            set.exceptions.extend(copies);
        }
        let core = CoreRule::ALL
            .into_iter()
            .filter(|r| !r.locked())
            .map(|r| {
                let on = arr("core")
                    .iter()
                    .find(|c| c[0].as_str() == Some(r.id()))
                    .and_then(|c| c[1].as_bool())
                    .unwrap_or(true);
                (r, on)
            })
            .collect();
        Ok(Previous { set, core })
    }
}

/// A stored torrent as SP-4's release hook reads it (RP-5).
struct StoredPayload {
    /// Its first swarm hash, the one ingest records its hits under.
    primary: [u8; 20],
    flags: i64,
    sig: u64,
}

/// The stored torrents among `hashes`, by any of their swarm hashes, once
/// each, with a payload specific enough to be in SP-4's set.
fn stored_payloads(store: &mut Store, hashes: &[[u8; 20]]) -> ApiResult<Vec<StoredPayload>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for h in hashes {
        let Some(id) = store
            .find(&lodestar_metainfo::InfoHash(*h))
            .map_err(internal)?
        else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        // Whether or not it's served: SP-4's set is the filter's own work,
        // and an original waiting to be judged keeps its signature.
        let (Some(row), Some(tree)) = (
            store.torrent_any(id).map_err(internal)?,
            store.files(id).map_err(internal)?,
        ) else {
            continue;
        };
        let files = lodestar_classify::file_infos(
            &tree.files,
            tree.encoding,
            lodestar_store::hold_sig::layout(row.piece_len, row.flags),
        );
        if let Some(sig) = lodestar_filter::spam_sigs::usable(lodestar_filter::payload_sig(&files))
        {
            out.push(StoredPayload {
                primary: row.info_hash.0,
                flags: row.flags,
                sig,
            });
        }
    }
    Ok(out)
}

/// The exceptions by hash to SP-2 and SP-3 in `set`, one per hash: those
/// whose originals' SP-4 signatures they release.
fn sp4_hash_exceptions(set: &RuleSet) -> HashSet<(PackRule, [u8; 20])> {
    set.exceptions
        .iter()
        .filter_map(|e| {
            let rule = PackRule::from_id(&e.rule)
                .filter(|r| matches!(r, PackRule::Sp2 | PackRule::Sp3))?;
            match decode_match(e.kind, &e.value)? {
                Match::Hashes(hs) => Some(hs.into_iter().map(move |h| (rule, h))),
                _ => None,
            }
        })
        .flatten()
        .collect()
}

/// Whether a hash-level entry (override or exception) in `engine` covers
/// this hash for this rule.
fn released_by_hash(engine: &Engine, hash: &[u8; 20], rule: &str) -> bool {
    let covers = |m: &Match| matches!(m, Match::Hashes(hs) if hs.contains(hash));
    let floor = CoreRule::from_id(rule).is_some_and(|r| r.locked());
    if floor {
        return false;
    }
    engine
        .overrides
        .iter()
        .any(|o| o.strength == Strength::Override && covers(&o.what))
        || engine
            .exceptions
            .iter()
            .any(|e| e.rule.id() == rule && covers(&e.what))
}

/// A review-queue cursor, `{at}.{hash}`: the last row of the page before.
fn queue_cursor(c: &str) -> ApiResult<(i64, [u8; 20])> {
    let bad_cursor = || bad("bad_cursor", "That isn't a review-queue cursor.").field("cursor");
    let (at, hash) = c.split_once('.').ok_or_else(bad_cursor)?;
    let at = at.parse().map_err(|_| bad_cursor())?;
    let hash = hex20(hash).map_err(|_| bad_cursor())?;
    Ok((at, hash))
}

fn pack_rules(id: &str) -> ApiResult<Vec<String>> {
    if let Some(p) = Pack::from_name(id) {
        return Ok(PackRule::ALL
            .into_iter()
            .filter(|r| r.pack() == p)
            .map(|r| r.id().to_owned())
            .collect());
    }
    PackRule::from_id(id)
        .map(|r| vec![r.id().to_owned()])
        .ok_or_else(|| {
            bad(
                "unknown_pack",
                format!("There's no pack or pack rule {id:?}."),
            )
        })
}

/// One pack rule by id (`MW-2`).
fn pack_rule(id: &str) -> ApiResult<PackRule> {
    PackRule::from_id(id).ok_or_else(|| {
        bad("unknown_pack_rule", format!("There's no pack rule {id:?}.")).field("rule")
    })
}

/// An override's action: one of [`pack_overrides::ACTIONS`].
fn override_action(name: &str) -> ApiResult<Action> {
    pack_overrides::action_named(name)
        .filter(|a| pack_overrides::ACTIONS.contains(a))
        .ok_or_else(|| {
            bad(
                "unknown_action",
                "A pack rule's action can be flag, demote, hide or drop.",
            )
            .field("action")
        })
}

/// What a pack-rule override change does to the rule as stored now (RP-2).
#[derive(Debug, Clone, PartialEq, Eq)]
struct OverrideChange {
    rule: PackRule,
    /// The override to write; `None` removes it.
    set: Option<PackOverride>,
    /// It lets more through, or holds more lightly, than what applies now.
    weakening: bool,
}

/// Reads a pack-rule override change against the store, as the next load
/// reads it: the engine can lag the store after an apply that failed
/// part-way. In the preview and again under the lock in apply, so a
/// change previewed as strengthening that weakens by then is refused
/// (§20.7's `changed_since_preview`).
///
/// Setting weakens when it has an `unless`, or its action is lighter than
/// what applies now (the rule's own, or a heavier override's). Removing
/// weakens when the override applies an action heavier than the rule's
/// own. A weakening override can't be set while the version this install
/// applied is in doubt: it would be bound to nothing it could be checked
/// against.
fn override_change(
    store: &Store,
    manifest: &Manifest,
    change: &Change,
) -> ApiResult<OverrideChange> {
    let set = store.rule_set().map_err(internal)?;
    let versions = pack_upgrade::PackVersions::resolve(manifest, &pack_upgrade::Rows::of(&set));
    let stored = PackOverrides::resolve(manifest, &versions, &set.pack_overrides);
    let top = |rule: PackRule| packs::applied_action(manifest, &versions, &stored, rule);
    match change {
        Change::SetPackOverride {
            rule,
            action: act,
            unless,
            ..
        } => {
            let r = pack_rule(rule)?;
            let action = override_action(act)?;
            let unless = unless
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(|u| query(u).map_err(|e| e.field("unless")))
                .transpose()?;
            // An `unless` that matches every torrent switches the rule off:
            // that's the pack switch's change, with its own warning.
            if unless.as_ref().is_some_and(|n| *n == Node::All) {
                return Err(bad(
                    "unless_matches_everything",
                    "This unless matches every torrent, which turns the rule off: switch the rule off instead.",
                )
                .field("unless"));
            }
            let unless = unless.map(|n| n.to_query());
            let weakening = pack_overrides::weakens(action, unless.is_some(), top(r));
            let base = pack_overrides::current_base(&versions, r);
            if weakening && base == pack_upgrade::UNKNOWN {
                return Err(conflict(
                    "pack_rule_in_doubt",
                    format!(
                        "The version of {rule} this install applied isn't known for sure, so an \
                         override that weakens it couldn't be checked against it. Set it again \
                         once the Filters & Safety notice about pack versions is resolved."
                    ),
                ));
            }
            Ok(OverrideChange {
                rule: r,
                set: Some(PackOverride {
                    base,
                    action,
                    unless,
                }),
                weakening,
            })
        }
        Change::RemovePackOverride { rule } => {
            let r = pack_rule(rule)?;
            if !set.pack_overrides.iter().any(|(id, _)| id == r.id()) {
                return Err(not_found("entry_not_found", "There's no such entry."));
            }
            let base = pack_overrides::base_action(manifest, &versions, r);
            let weakening = match stored.get(r).map(|l| &l.effect) {
                Some(OverrideEffect::Replace(a, _) | OverrideEffect::AtLeast(a)) => *a > base,
                Some(OverrideEffect::None) | None => false,
            };
            Ok(OverrideChange {
                rule: r,
                set: None,
                weakening,
            })
        }
        _ => Err(internal("not a pack-rule override change")),
    }
}

/// A `confirm_pack_override` as the `set_pack_override` it amounts to:
/// the stored override's action and `unless`, bound to the version that
/// applies now. Only an override whose base changed can be confirmed, and
/// only one that reads (one that doesn't is set again in full).
fn confirm_as_set(store: &Store, manifest: &Manifest, change: &Change) -> ApiResult<Change> {
    let Change::ConfirmPackOverride { rule, base } = change else {
        return Err(internal("not a confirm_pack_override"));
    };
    let r = pack_rule(rule)?;
    let set = store.rule_set().map_err(internal)?;
    let versions = pack_upgrade::PackVersions::resolve(manifest, &pack_upgrade::Rows::of(&set));
    let stored = PackOverrides::resolve(manifest, &versions, &set.pack_overrides);
    let o = stored
        .get(r)
        .ok_or_else(|| not_found("entry_not_found", "There's no such entry."))?;
    let (Some(action), false) = (o.decoded.action, o.unreadable()) else {
        return Err(conflict(
            "pack_override_unreadable",
            format!("Your override of {rule} can't be read: set it again in full, or remove it."),
        ));
    };
    if !o.changed {
        return Err(conflict(
            "pack_override_current",
            format!("Your override of {rule} is already bound to the version that applies."),
        ));
    }
    // The stored `unless` as its AST reads (`Units::Stored`), written out
    // in bytes or IEC units: the set reads it with `Units::Typed`, which
    // must not move a stored `KB`…`TB` bound (architecture §10.12).
    let unless = match &o.decoded.unless {
        Some(Some((_, node))) => Some(node.to_query()),
        _ => None,
    };
    Ok(Change::SetPackOverride {
        rule: rule.clone(),
        action: action.as_str().to_owned(),
        unless,
        base: *base,
    })
}

fn override_entry(
    what: &MatchInput,
    neutralize: bool,
    scope: Option<&str>,
    expires_days: Option<u32>,
    shadow_days: Option<u32>,
    now: i64,
) -> ApiResult<Override> {
    let o = Override {
        id: 0,
        what: what.to_match()?,
        strength: if neutralize {
            Strength::Neutralize
        } else {
            Strength::Override
        },
        scope: scope.map(query).transpose()?,
        expires_at: days(expires_days, now),
        shadow_until: days(shadow_days, now),
    };
    o.validate()
        .map_err(|e| bad("invalid_override", e.to_string()))?;
    Ok(o)
}

fn exception_entry(rule: &str, what: &MatchInput) -> ApiResult<Exception> {
    let rule = RuleRef::from_id(rule)
        .ok_or_else(|| bad("unknown_rule", format!("There's no rule {rule:?}.")).field("rule"))?;
    let e = Exception {
        id: 0,
        rule,
        what: what.to_match()?,
    };
    // A locked rule takes no exception at all: `validate` says so.
    if e.names_core_payload() && !matches!(e.rule, RuleRef::Core(r) if r.locked()) {
        return Err(bad(
            "exception_needs_hash",
            "An exception to a child-safety rule names the exact torrent or is a query. Allow the \
             torrent by its hash instead.",
        )
        .field("payload"));
    }
    e.validate()
        .map_err(|e| bad("invalid_exception", e.to_string()))?;
    Ok(e)
}

fn count_line(p: &Preview) -> String {
    let core = if p.core_caught_30d > 0 {
        format!(" ({} caught by the child-safety core)", p.core_caught_30d)
    } else {
        String::new()
    };
    let mut s = format!(
        "In the last 30 days the rules it affects decided {} items{core}, about {:.1} per day.",
        p.caught_30d, p.per_day
    );
    if p.quarantine + p.tombstones > 0 {
        s.push_str(&format!(
            " {} items in quarantine would be released and {} dropped items could be fetched again.",
            p.quarantine, p.tombstones
        ));
    }
    if p.stored > 0 {
        s.push_str(&format!(
            " Up to {} stored items would lose their hide, demote or flag mark.",
            p.stored
        ));
    }
    if p.estimate {
        s.push_str(" Counts come from names only, so treat them as estimates.");
    }
    s
}

/// The side effect of releasing an adult hold (§20.11): the relabel that
/// made the Adult-only checks apply may not be there when it's next seen.
const ADULT_HOLD_NOTE: &str = "It was held because your correction or an Is adult \
    classification rule made it adult. A correction is deleted with the torrent: if no Is \
    adult rule matches it when it's next seen, it's judged as detection classifies it, and if \
    that isn't adult, the Adult-only child-safety checks won't look at it.";

/// The warning for releasing a torrent held as too large to judge (CS-0a).
const TOO_LARGE_RELEASE: &str = "This torrent is too large for the child-safety core to judge, \
     so it was held. Releasing it removes the hold, and the next time it's seen it's held again \
     unless it has become small enough to judge. Safer: keep it held.";

/// The effect warning (§20.11): what it does, what else it lets
/// through, the numbers, and a safer alternative.
fn warning(change: &Change, p: &Preview, neutral: Option<&Preview>, adult_hold: bool) -> String {
    let n = count_line(p);
    match change {
        Change::CoreSwitch { rule, .. } => format!(
            "Turning off {rule} stops that child-safety check for every torrent. Other core \
             rules keep checking. {n} Safer: add an exception for the exact torrents it got \
             wrong, which keeps {rule} on for everything else."
        ),
        Change::PackSwitch { id, .. } => format!(
            "Switching off {id} stops it hiding or dropping malware, lures, fakes, spam, scams \
             or unauthorised copies it would have caught. {n} Safer: an exception for the \
             torrents it got wrong."
        ),
        Change::SetPackOverride { rule, unless, .. } => {
            let what = if unless.as_deref().is_some_and(|u| !u.is_empty()) {
                format!(
                    "Torrents your \"unless\" matches skip {rule} altogether, and the rest get the \
                     action you chose"
                )
            } else {
                format!("Torrents {rule} catches get a lighter action than it applies now")
            };
            format!(
                "{what}, so it may stop hiding or dropping malware, lures, fakes, spam or scams it \
                 would have caught. Other rules still check them. If a newer version of {rule} is \
                 accepted, this override pauses until you confirm it again. {n} Safer: an \
                 exception for the exact torrents it got wrong."
            )
        }
        Change::RemovePackOverride { rule } => {
            format!("Removing your override puts {rule} back to its own, lighter action. {n}")
        }
        Change::ConfirmPackOverride { rule, .. } => format!(
            "{rule} changed since you set your override, and your override would make the rule \
             as it is now hold less, or more lightly: confirming it again applies it to the new \
             version, so it may stop hiding or dropping malware, lures, fakes, spam or scams the \
             new version would catch. Other rules still check them. {n} Safer: keep it paused, \
             or set a new override for the new version."
        ),
        Change::UpdateRule { id, .. } | Change::RemoveRule { id } => format!(
            "This changes or removes your rule U-{id}, so it may stop catching what it caught. \
             {n} Safer: shadow the new version for a few days first."
        ),
        Change::AddOverride {
            what, neutralize, ..
        } => {
            let thing = what
                .keyword
                .as_ref()
                .map(|k| format!("\"{k}\""))
                .unwrap_or_else(|| "these torrents".into());
            if *neutralize {
                format!(
                    "Neutralizing {thing} stops the word from counting as evidence in every \
                     core rule that isn't locked and in the packs. Other evidence still counts. {n}"
                )
            } else {
                let safer = neutral.map_or_else(String::new, |q| {
                    format!(
                        " Safer: \"Neutralize term\" stops the word counting on its own while \
                         other signals still count; it would release {} items now.",
                        q.quarantine
                    )
                });
                format!(
                    "Overriding {thing} lets matching torrents skip every core rule that isn't \
                     locked, including the ones that detect explicit under-18 ages and code terms \
                     in file names, plus the packs and your rules. Abuse uploads can use the same \
                     words, so those would get through too. {n}{safer}"
                )
            }
        }
        Change::AddException { rule, .. } => format!(
            "This exception releases what it matches from {rule} only. Other rules still check \
             it. {n} Safer: the narrowest match, an exact torrent."
        ),
        Change::AddAllow { .. } => format!(
            "Everything this matches will skip your rules and the rule packs (malware, lures, \
             fakes, spam, scams, unauthorised copies). The child-safety core still applies. {n} Safer: narrow it, \
             for example to one media type."
        ),
        Change::RemoveCs1 { .. } => format!(
            "You marked this as abuse material. Taking it back lets it be fetched again, and with \
             it what only its file sizes blocked. Every rule then checks them afresh. Other holds \
             stay, but the review queue's own hold on it isn't restored. Deleted torrents, their names and files don't come back by themselves: \
             only if they're found again. {n}"
        ),
        Change::FalsePositive { .. } => format!(
            "This releases one torrent from the rule that held it, and from that rule only. \
             Other rules still check it, and future torrents with similar names are still \
             checked. It will be fetched and indexed. {n}{}",
            if adult_hold {
                format!(" {ADULT_HOLD_NOTE}")
            } else {
                String::new()
            }
        ),
        Change::Release { .. } if adult_hold => {
            format!(
                "Releasing this torrent fetches and indexes it the next time it's seen. {ADULT_HOLD_NOTE} Safer: keep it held."
            )
        }
        Change::Release { .. } => {
            "Releasing this torrent fetches and indexes it normally the next time it's seen. \
             Every rule checks it again then."
                .to_owned()
        }
        Change::RevealName { .. } => {
            "This shows the name of a torrent a filter held back. Nothing about it is stored."
                .to_owned()
        }
        Change::Subscribe { .. } => {
            "Marking this list as part of the locked floor blocks its torrents beyond any \
             override, and you can't release them while they're on it. Only do this for a \
             vetted child-abuse hash list."
                .to_owned()
        }
        Change::ResolveFloorRemoval { source, .. } => {
            let from = match FloorSource::from_key(source) {
                Some(FloorSource::File(path)) => format!("{path} no longer lists them"),
                Some(FloorSource::List(id)) => {
                    format!("the publisher of list {id} removed them")
                }
                None => "their source dropped them".to_owned(),
            };
            format!(
                "This removes {} entries from the locked floor, so those torrents can be fetched \
                 and indexed again. {from}, but a config file or a list can only add to the \
                 floor, so they stay blocked until you remove them here. A list's publisher can \
                 make mistakes or be compromised, and a file can be edited by anyone who can \
                 write to it: remove them only if you know why they were dropped. {} dropped \
                 items could be fetched again. Safer: keep them, which stops this notice and \
                 keeps them blocked.",
                p.removed_from_floor, p.tombstones
            )
        }
        Change::Undo => {
            "Undo puts back the previous rule set: changes made since are reverted, including \
             any that strengthened filtering."
                .to_owned()
        }
        _ => n,
    }
}

impl FiltersApi {
    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the payload `sig` names is specific (CS-8a's test), read
    /// from a stored torrent with that signature: found by `sig:` in the
    /// index, whatever its visibility, and confirmed on its own stored
    /// files. `None` when no stored torrent has it (or there's no search
    /// index to find one by). The first one confirmed decides. The search
    /// runs without the store lock.
    fn payload_specific(&self, sig: u64) -> ApiResult<Option<bool>> {
        let Some(search) = &self.index else {
            return Ok(None);
        };
        let index = search.index();
        // `payload_sig` alone: a torrent that holds `sig` only as its
        // flags' variant would take a candidate's place and never confirm.
        let compiled = index
            .query_payload_sig(
                &Node::All,
                sig,
                crate::unix_now(),
                &lodestar_search::CancelToken::new(),
            )
            .map_err(internal)?;
        let hits = index
            .search_page(
                &compiled,
                lodestar_search::Sort::Relevance,
                PAYLOAD_CANDIDATES,
                0,
            )
            .map_err(internal)?
            .hits;
        let mut store = self.store();
        for h in hits {
            let id = h.id as i64;
            let Some(row) = store.torrent_any(id).map_err(internal)? else {
                continue;
            };
            // A partial list isn't the payload.
            if row.flags & lodestar_store::flags::FILES_PARTIAL != 0 {
                continue;
            }
            // A list the store won't read is passed over, not an error.
            let Ok(Some(tree)) = store.files(id) else {
                continue;
            };
            let files = lodestar_classify::file_infos(
                &tree.files,
                tree.encoding,
                lodestar_store::hold_sig::layout(row.piece_len, row.flags),
            );
            if let Some(p) = lodestar_filter::payload_sig(&files).filter(|p| p.sig == sig) {
                return Ok(Some(p.specific));
            }
        }
        Ok(None)
    }

    /// Refuses a payload exception unless a stored torrent shows its
    /// payload is specific.
    fn check_payload_exception(&self, what: &MatchInput) -> ApiResult<()> {
        let Match::Payload(sig) = what.to_match()? else {
            return Ok(());
        };
        match self.payload_specific(sig)? {
            Some(true) => Ok(()),
            Some(false) => Err(bad(
                "payload_not_specific",
                "This payload is too common to make an exception for: other torrents can share \
                 its file sizes by chance. Make the exception for the torrent or a query instead.",
            )
            .field("payload")),
            None => Err(bad(
                "payload_unknown",
                "Lodestar has no torrent with this payload yet, so it can't check that the \
                 payload is specific enough to make an exception for.",
            )
            .field("payload")),
        }
    }

    /// What `change` would do, without doing it.
    pub fn assess(&self, change: &Change, now: i64) -> ApiResult<Assessment> {
        self.assess_tracked(change, now, &Progress::default())
    }

    /// What Undo would do: the kept rule set judged against the current
    /// one, as the other rule-layer changes are. `quarantine` and
    /// `tombstones` are what it would release now; the 30-day figures
    /// count the rules it weakens ([`loosened`]), so `core_caught_30d`
    /// is non-zero when it weakens a child-safety rule that caught
    /// anything. Undo never touches the floor (locked rules aren't
    /// restored, and subscriptions aren't in the kept set), so
    /// `removed_from_floor` stays 0. With nothing kept, or a kept set or
    /// current set that can't be read, it's the all-zero estimate: the
    /// preview never fails an Undo.
    fn undo_preview(
        &self,
        snap: &Snapshot,
        engine: &Engine,
        sealer: Option<&Sealer>,
        now: i64,
        progress: &Progress,
    ) -> ApiResult<(Preview, bool)> {
        let fallback = Preview {
            estimate: true,
            ..Preview::default()
        };
        let read = {
            let store = self.store();
            store
                .previous()
                .ok()
                .flatten()
                .and_then(|data| Previous::parse(&data).ok())
                .zip(store.rule_set().ok())
                .zip(store.filter_state().ok())
        };
        let Some(((previous, current), state)) = read else {
            return Ok((fallback, false));
        };
        // Both sides as stored: the engine can lag the store after an
        // apply that failed part-way, and Undo restores against the store.
        let mut before = Engine::clone(engine);
        let _ = before.load_rules(&current);
        for (rule, on) in &state.switches {
            if let Some(r) = CoreRule::from_id(rule) {
                let _ = before.core.switches.set(r, *on);
            }
        }
        let mut set = previous.set;
        // Undo leaves the applied pack versions as they are.
        set.pack_versions = current.pack_versions.clone();
        let mut after = Engine::clone(&before);
        let _ = after.load_rules(&set);
        for (r, on) in previous.core {
            let _ = after.core.switches.set(r, on);
        }
        let mut p = snap.rejudged(&before, &after, sealer, now, progress)?;
        let weaker = loosened(&before, &after, &current, &set, snap, now);
        let bound = snap.for_rules(&weaker.rules);
        p.stored = bound.stored;
        p.caught_30d = bound.caught_30d;
        p.core_caught_30d = bound.core_caught_30d;
        p.per_day = bound.per_day;
        Ok((p, weaker.child_safety))
    }

    /// [`FiltersApi::assess`], reporting progress. The store is locked
    /// only while the snapshot is read.
    pub fn assess_tracked(
        &self,
        change: &Change,
        now: i64,
        progress: &Progress,
    ) -> ApiResult<Assessment> {
        self.assess_with(change, now, progress, true)
    }

    /// [`FiltersApi::assess_tracked`]. `alternatives`: also judge the
    /// narrower alternative a warning can offer (a keyword override that
    /// neutralizes one rule), which costs a second replay. Apply leaves it
    /// out once the password is given, so each change is replayed once.
    fn assess_with(
        &self,
        change: &Change,
        now: i64,
        progress: &Progress,
        alternatives: bool,
    ) -> ApiResult<Assessment> {
        progress.begin(READING, 0);
        let snap = Snapshot::read(&self.store(), now).map_err(internal)?;
        let engine = self.engine.current();
        let sealer = self.sealer.as_deref();
        let mut a = Assessment::default();
        let rules = |ids: Vec<String>| snap.for_rules(&ids);
        match change {
            Change::CoreSwitch { rule, on } => {
                let r = CoreRule::from_id(rule).ok_or_else(|| {
                    bad("unknown_rule", format!("There's no rule {rule:?}.")).field("rule")
                })?;
                if r.locked() && !on {
                    let what = if r.floor() {
                        "part of the locked floor"
                    } else {
                        "locked"
                    };
                    return Err(conflict(
                        "floor_locked",
                        format!("{rule} is {what} and can't be switched off."),
                    ));
                }
                // As stored: the engine can lag the store after an apply
                // that failed part-way.
                let stored_on = self.store().core_switch(r.id()).map_err(internal)?;
                if !on && stored_on {
                    a.weakening = true;
                    // Every core rule is a child-safety rule.
                    a.loosens_child_safety = true;
                    a.preview = rules(vec![rule.clone()]);
                }
            }
            Change::PackSwitch { id, on } => {
                let ids = pack_rules(id)?;
                if !on {
                    a.weakening = true;
                    a.preview = rules(ids);
                }
            }
            Change::AddRule {
                query: q,
                action: act,
                unless,
                ..
            } => {
                query(q)?;
                action(act)?;
                unless.as_deref().map(query).transpose()?;
            }
            Change::UpdateRule {
                id,
                enabled,
                query: q,
                action: act,
                unless,
                shadow_days,
            } => {
                q.as_deref().map(query).transpose()?;
                act.as_deref().map(action).transpose()?;
                unless
                    .as_deref()
                    .filter(|u| !u.is_empty())
                    .map(query)
                    .transpose()?;
                let only_enabling = *enabled == Some(true)
                    && q.is_none()
                    && act.is_none()
                    && unless.is_none()
                    && shadow_days.is_none();
                if !only_enabling {
                    a.weakening = true;
                    a.preview = rules(vec![format!("U-{id}")]);
                }
            }
            Change::RemoveRule { id } => {
                a.weakening = true;
                a.preview = rules(vec![format!("U-{id}")]);
            }
            Change::SetPackOverride { .. }
            | Change::RemovePackOverride { .. }
            | Change::ConfirmPackOverride { .. } => {
                let store = self.store();
                let set;
                let change = if let Change::ConfirmPackOverride { .. } = change {
                    set = confirm_as_set(&store, &engine.manifest, change)?;
                    &set
                } else {
                    change
                };
                let o = override_change(&store, &engine.manifest, change)?;
                a.pack_base = o.set.as_ref().map(|s| s.base);
                if o.weakening {
                    a.weakening = true;
                    a.preview = rules(vec![o.rule.id().to_owned()]);
                }
            }
            Change::AcceptPackVersions {
                rules: ids,
                versions,
            } => {
                if versions
                    .as_ref()
                    .is_some_and(|v| v.len() > packs::MAX_NAMED)
                {
                    return Err(bad("too_many_versions", "That's more versions than exist.")
                        .field("versions"));
                }
                let acc = packs::acceptance(&self.store(), &engine.manifest, ids, now)?;
                // Nothing is released: the counts are what the accepted
                // versions hold in the replay window, from their shadow.
                a.preview = Preview {
                    caught_30d: acc.caught,
                    per_day: acc.caught as f64 / 30.0,
                    ..Preview::default()
                };
                a.weakening = acc.weakening;
                if acc.weakening {
                    a.warning = Some(packs::warning(&acc));
                }
                a.pack_versions = Some(acc.versions);
                a.pack_acceptance = Some(acc.impact);
            }
            Change::AddOverride {
                what,
                neutralize,
                scope,
                expires_days,
                shadow_days,
            } => {
                let o = override_entry(
                    what,
                    *neutralize,
                    scope.as_deref(),
                    *expires_days,
                    *shadow_days,
                    now,
                )?;
                a.weakening = true;
                // It can bypass every core rule that isn't locked.
                a.loosens_child_safety = true;
                let mut after = Engine::clone(&engine);
                after.overrides.push(Override {
                    id: u32::MAX,
                    ..o.clone()
                });
                a.preview = snap.rejudged(&engine, &after, sealer, now, progress)?;
                // Every non-floor rule could be bypassed: the replay's
                // upper bound.
                let bypassable: Vec<String> = snap
                    .hits
                    .iter()
                    .map(|(r, _, _)| r.clone())
                    .filter(|r| !CoreRule::from_id(r).is_some_and(|c| c.locked()))
                    .collect();
                let bound = rules(bypassable);
                a.preview.caught_30d = bound.caught_30d;
                a.preview.core_caught_30d = bound.core_caught_30d;
                a.preview.per_day = bound.per_day;
                if alternatives && what.keyword.is_some() && !neutralize {
                    let single = Override {
                        id: u32::MAX,
                        strength: Strength::Neutralize,
                        ..o
                    };
                    if single.validate().is_ok() {
                        let mut alt = Engine::clone(&engine);
                        alt.overrides.push(single);
                        a.neutralize = Some(snap.rejudged(&engine, &alt, sealer, now, progress)?);
                    }
                }
            }
            Change::AddException { rule, what } => {
                // The payload is looked up only in apply, once the password
                // is checked: the answer says whether a torrent is stored.
                let e = exception_entry(rule, what)?;
                a.weakening = true;
                a.loosens_child_safety = child_safety(rule);
                let mut after = Engine::clone(&engine);
                after.exceptions.push(Exception { id: u32::MAX, ..e });
                a.preview = snap.rejudged(&engine, &after, sealer, now, progress)?;
                let bound = rules(vec![rule.clone()]);
                a.preview.caught_30d = bound.caught_30d;
                a.preview.core_caught_30d = bound.core_caught_30d;
                a.preview.per_day = bound.per_day;
            }
            Change::AddAllow { query: q } => {
                let node = query(q)?;
                a.weakening = true;
                let mut after = Engine::clone(&engine);
                after.allow.push(lodestar_filter::Allow {
                    id: u32::MAX,
                    query: node,
                });
                a.preview = snap.rejudged(&engine, &after, sealer, now, progress)?;
                let layers: Vec<String> = snap
                    .hits
                    .iter()
                    .map(|(r, _, _)| r.clone())
                    .filter(|r| {
                        matches!(
                            RuleRef::from_id(r),
                            Some(RuleRef::User(_) | RuleRef::Pack(_) | RuleRef::List(_))
                        )
                    })
                    .collect();
                let bound = rules(layers);
                a.preview.caught_30d = bound.caught_30d;
                a.preview.per_day = bound.per_day;
            }
            Change::RemoveCs1 { hashes } => {
                if hashes.len() > MAX_FLOOR_BATCH {
                    return Err(bad(
                        "too_many_hashes",
                        format!("Take back at most {MAX_FLOOR_BATCH} torrents at a time."),
                    )
                    .field("hashes"));
                }
                let hs: Vec<[u8; 20]> =
                    hashes.iter().map(|h| hex20(h)).collect::<ApiResult<_>>()?;
                a.weakening = true;
                // Confirmed abuse material leaves the floor.
                a.loosens_child_safety = !hs.is_empty();
                let n = self.store().take_back_releases(&hs).map_err(internal)?;
                a.preview.tombstones = usize::try_from(n).unwrap_or(usize::MAX);
            }
            Change::FalsePositive { hash } => {
                let h = hex20(hash)?;
                let q = self
                    .store()
                    .quarantine_row(&h)
                    .map_err(internal)?
                    .ok_or_else(|| {
                        not_found("not_in_quarantine", "That torrent isn't in quarantine.")
                    })?;
                exception_entry(
                    &q.rule,
                    &MatchInput {
                        hashes: Some(vec![hash.clone()]),
                        ..MatchInput::default()
                    },
                )?;
                a.weakening = true;
                a.loosens_child_safety = child_safety(&q.rule);
                let bound = rules(vec![q.rule.clone()]);
                a.preview = Preview {
                    quarantine: 1,
                    ..bound
                };
            }
            Change::Release { hash } => {
                let h = hex20(hash)?;
                a.weakening = true;
                let store = self.store();
                let held = store.quarantine_row(&h).map_err(internal)?;
                let tombstone = store.tombstone_row(&h).map_err(internal)?;
                drop(store);
                a.preview.quarantine = usize::from(held.is_some());
                a.preview.tombstones = usize::from(tombstone.is_some());
                let held_by = held
                    .as_ref()
                    .map(|q| q.rule.split('+').next().unwrap_or(&q.rule));
                let tombstoned_by = tombstone.as_ref().map(|t| t.rule.as_str());
                a.loosens_child_safety =
                    held_by.is_some_and(child_safety) || tombstoned_by.is_some_and(child_safety);
                if held_by == Some(CoreRule::Cs0a.id()) {
                    a.warning = Some(TOO_LARGE_RELEASE.to_owned());
                }
            }
            Change::RevealName { hash } => {
                hex20(hash)?;
                a.weakening = true;
            }
            Change::Unsubscribe { id } | Change::PauseSubscription { id, enabled: false } => {
                let store = self.store();
                let sub = subscriptions::subscription(&store, *id)?;
                a.weakening = true;
                a.preview = rules(vec![subscriptions::rule_id(*id)]);
                a.preview.removed_from_floor = subscriptions::floor_leaving(&store, &engine, &sub)?;
            }
            Change::PauseSubscription { id, .. } => {
                subscriptions::subscription(&self.store(), *id)?;
            }
            Change::ResolveHeld { id, accept, .. } => {
                let store = self.store();
                let sub = subscriptions::subscription(&store, *id)?;
                let effect = subscriptions::held_effect(&store, &sub)?.ok_or_else(nothing_held)?;
                a.held_version = Some(effect.version.clone());
                // Any entry the held version drops stops being blocked,
                // whether it shrank or grew. A floor-marked list's removals
                // wait for a decision of their own (§2.7), so accepting one
                // releases nothing.
                if *accept && effect.floor_growth {
                    // Not weakening, but every new entry is locked in the
                    // floor: the effect warning and the password.
                    a.confirm = true;
                    a.warning = Some(subscriptions::floor_growth_warning(&sub));
                }
                if *accept && effect.loosens && !sub.floor {
                    let (quarantine, tombstones, _) =
                        subscriptions::dropped_holds(&store, *id, &effect.dropped)?;
                    a.weakening = true;
                    a.unblocked = Some(effect.unblocked);
                    // Exact: the list's holds on what it drops. The 30-day
                    // figures count the whole list, so they're left out.
                    a.preview = Preview {
                        quarantine,
                        tombstones,
                        ..Preview::default()
                    };
                }
            }
            Change::ResolveFloorRemoval {
                source,
                hashes,
                remove,
            } => {
                let mut chosen =
                    pending_chosen(&self.store(), &floor_source(source)?, hashes.as_deref())?;
                // A removal goes in batches the client can name back.
                if *remove {
                    chosen.truncate(MAX_FLOOR_BATCH);
                }
                a.floor_entries = Some(
                    chosen
                        .iter()
                        .take(MAX_FLOOR_BATCH)
                        .map(|h| hex(h))
                        .collect(),
                );
                if *remove {
                    a.weakening = true;
                    a.preview.tombstones =
                        self.store().tombstones_among(&chosen).map_err(internal)?;
                    a.preview.removed_from_floor = chosen.len();
                }
                a.settles = Some(chosen);
            }
            Change::Subscribe { .. } => {
                // Validated here too, so the preview reports what apply
                // would refuse.
                let new = subscriptions::check_subscribe(change)?;
                if let Some(n) = &new {
                    subscriptions::check_count(&self.store(), &n.url)?;
                }
                a.confirm = new.is_some_and(|n| n.floor);
            }
            Change::Undo => {
                a.weakening = true;
                (a.preview, a.loosens_child_safety) =
                    self.undo_preview(&snap, &engine, sealer, now, progress)?;
            }
            Change::RemoveOverride { .. }
            | Change::RemoveException { .. }
            | Change::RemoveAllow { .. } => {}
            // What it blocks besides these torrents. One read each, so a
            // long report says it only for the first ones.
            Change::Confirm { hash } => a.blocks_sizes = self.blocks_sizes([hash])?,
            Change::ReportAbuse { hashes } => {
                a.blocks_sizes = self.blocks_sizes(hashes.iter().take(REPORT_SIZES))?;
            }
        }
        a.confirm |= a.weakening;
        a.loosens_child_safety |= a.preview.removed_from_floor > 0;
        if a.confirm {
            let adult_hold = match change {
                Change::Release { hash } | Change::FalsePositive { hash } => {
                    let h = hex20(hash)?;
                    self.store().adult_hold(&h).map_err(internal)?
                }
                _ => false,
            };
            if a.warning.is_none() {
                a.warning = Some(warning(
                    change,
                    &a.preview,
                    a.neutralize.as_ref(),
                    adult_hold,
                ));
            }
        }
        if let (
            true,
            Change::Unsubscribe { id }
            | Change::PauseSubscription { id, .. }
            | Change::ResolveHeld { id, .. },
        ) = (a.weakening, change)
        {
            let sub = subscriptions::subscription(&self.store(), *id)?;
            let n = count_line(&a.preview);
            let unblocked = a.unblocked.unwrap_or_default();
            a.warning = Some(subscriptions::warning(
                change, &sub, &a.preview, unblocked, &n,
            ));
        }
        a.strictness = subscriptions::strictness_after(&self.store(), change)?;
        progress.begin(DONE, 0);
        Ok(a)
    }

    /// Seeds the pack versions if the store never was (RP-0). A seeding
    /// on a store that already had rules is recorded in the marker
    /// (`PackVersions::seeded_over_rules`): an upgrade from before RP-0, or
    /// an install whose version rows were all lost. The pipeline's start
    /// seeds first, so this is the fallback. Returns whether it seeded.
    fn seed_packs(&self, store: &mut Store, now: i64) -> ApiResult<bool> {
        let manifest = self.engine.current().manifest.clone();
        Ok(pack_upgrade::ensure_seeded(store, &manifest, now)
            .map_err(internal)?
            .is_some())
    }

    /// Records the pack-version conditions in `filter.stand_ins`
    /// (`packs.*` entries), replacing the ones recorded before: the
    /// Filters & Safety notice reads them (RP-0). Entries of other kinds
    /// are left as they are.
    fn note_pack_conditions(&self, store: &mut Store, now: i64) -> ApiResult<()> {
        // From the store's rows, as the next load reads them: the engine
        // can lag the store after an apply that failed part-way.
        let set = store.rule_set().map_err(internal)?;
        let manifest = self.engine.current().manifest.clone();
        let versions =
            pack_upgrade::PackVersions::resolve(&manifest, &pack_upgrade::Rows::of(&set));
        let mut labels = versions.labels();
        // Overrides whose rows don't read (RP-2): they fail closed, and are
        // listed until they read again or are removed.
        labels.extend(
            PackOverrides::resolve(&manifest, &versions, &set.pack_overrides)
                .iter()
                .filter(|o| o.unreadable())
                .map(|o| pack_overrides::label(o.rule)),
        );
        // SP-4's signature rows that didn't read at start (RP-5).
        labels.extend(self.engine.current().spam_sig_labels());
        let text = store.setting_text(STAND_INS_KEY).map_err(internal)?;
        let before = text
            .as_deref()
            .and_then(StandIns::decode)
            .unwrap_or_default();
        packs::note_shadows(store, &manifest)?;
        let after = before.with_packs(&labels, now);
        if after == before {
            return Ok(());
        }
        if after.0.is_empty() {
            store.update_settings_text(&[], &[STAND_INS_KEY])
        } else {
            store.set_settings_text(&[(STAND_INS_KEY, &after.encode())])
        }
        .map_err(internal)
    }

    /// At start: seeding if needed, the engine reloaded when it seeded,
    /// and the conditions recorded.
    fn start_packs(&self, now: i64) -> ApiResult<()> {
        let mut store = self.store();
        if self.seed_packs(&mut store, now)? {
            self.reload(&store)?;
        }
        self.note_pack_conditions(&mut store, now)?;
        let _ = packs::prune_review(&mut store);
        Ok(())
    }

    /// Accepts the pending versions of `rules` (RP-3 puts it behind
    /// `POST /filters/preview` and `apply` with the weakening assessment):
    /// the applied versions switch, the engine reloads, so the writer's
    /// sweeps re-judge through the ordinary rule-change path, and nothing
    /// is released (plan Q7). Not part of what Undo restores. Returns the
    /// record written.
    pub fn accept_pack_versions(&self, rules: &[PackRule], now: i64) -> ApiResult<Applied> {
        let mut guard = self.store();
        let store = &mut *guard;
        self.seed_packs(store, now)?;
        let manifest = self.engine.current().manifest.clone();
        let applied = pack_upgrade::accept(store, &manifest, rules, now).map_err(internal)?;
        self.reload(store)?;
        self.note_pack_conditions(store, now)?;
        Ok(applied)
    }

    fn reload(&self, store: &Store) -> ApiResult<()> {
        // The state first: its core epoch is read before everything else
        // the engine takes, so the engine never claims a core change it
        // hasn't loaded.
        let state = store.filter_state().map_err(internal)?;
        let set = store.rule_set().map_err(internal)?;
        let class_rules = store.class_rules().map_err(internal)?;
        for _note in self.engine.update_engine(|e| {
            // The core as of this epoch: the core re-judge waits for it.
            e.core_epoch = state.core_epoch;
            // Payload signatures the store holds join here. Remove CS-1
            // entry takes the ones it removes out of the engine itself, and
            // they're gone from the store, so this never brings one back.
            for sig in &state.cs_sigs {
                e.core.cs.add_sig(*sig);
            }
            for (rule, on) in &state.switches {
                if let Some(r) = CoreRule::from_id(rule) {
                    let _ = e.core.switches.set(r, *on);
                }
            }
            let mut notes = e.load_rules(&set);
            notes.extend(e.load_class_rules(&class_rules));
            notes
        }) {
            // The note names the rule's terms: filter details stay out of
            // the log (§1.8.8) unless their opt-in is on.
            lodestar_log::log_event!(crate::log_events::FILTERS_RULE_SKIPPED);
        }
        Ok(())
    }

    /// The current rule set, kept for one-step Undo once a change to it
    /// has succeeded.
    fn previous_data(&self, store: &Store) -> ApiResult<Vec<u8>> {
        let set = store.rule_set().map_err(internal)?;
        let switches = store.filter_state().map_err(internal)?.switches;
        let data = json!({
            "rules": set.rules.iter().map(|r| json!({
                "id": r.id, "query": r.query, "action": r.action, "enabled": r.enabled,
                "shadow_until": r.shadow_until, "unless": r.unless_query,
            })).collect::<Vec<_>>(),
            "packs": set.pack_switches,
            "overrides": set.overrides.iter().map(|o| json!({
                "id": o.id, "kind": o.kind, "value": hex(&o.value), "strength": o.strength,
                "scope": o.scope, "created_at": o.created_at, "expires_at": o.expires_at,
                "shadow_until": o.shadow_until, "hits": o.hits,
            })).collect::<Vec<_>>(),
            "exceptions": set.exceptions.iter().map(|e| json!({
                "id": e.id, "rule": e.rule, "kind": e.kind, "value": hex(&e.value),
            })).collect::<Vec<_>>(),
            "allow": set.allow,
            // As stored, readable or not: an unreadable row stays one.
            "pack_overrides": set.pack_overrides.iter().map(|(rule, v)| match v {
                Ok(t) => json!({"rule": rule, "text": t}),
                Err(b) => json!({"rule": rule, "hex": hex(b)}),
            }).collect::<Vec<_>>(),
            "core": switches,
            // Taken after RP-0's seeding: SC-2 has its own rows in it.
            "packs_seeded": true,
        });
        Ok(data.to_string().into_bytes())
    }

    fn undo(&self, store: &mut Store, searched: Option<&Searched>) -> ApiResult<()> {
        let data = store
            .previous()
            .map_err(internal)?
            .ok_or_else(|| conflict("nothing_to_undo", "There's nothing to undo."))?;
        let Previous { set, core } = Previous::parse(&data).map_err(internal)?;
        // The set being replaced becomes the one Undo goes back to.
        let replaced = self.previous_data(store)?;
        store
            .replace_rule_set_aside(
                &set,
                searched.and_then(Searched::aside),
                searched.map_or(&[][..], |s| &s.hashes[..]),
            )
            .map_err(internal)?;
        for (r, on) in core {
            store.set_core_switch(r.id(), on).map_err(internal)?;
        }
        store.save_previous(&replaced).map_err(internal)
    }

    /// Releases `hash`: its quarantine or tombstone, and, as the release
    /// hook (SP-4, RP-5), its payload signature if it's a stored torrent
    /// a spam rule hid, so its clones follow it. Returns whether there was
    /// anything to release.
    fn release(&self, store: &mut Store, hash: [u8; 20]) -> ApiResult<bool> {
        let covered = with_partners(store, &[hash])?;
        let had = store.release(&hash).map_err(internal)?;
        self.unhold(store, &covered)?;
        let followed = self.release_clones(store, &[hash], None)?;
        Ok(had || followed > 0)
    }

    /// SP-4 (RP-5) after a change that removed or restored exceptions
    /// (removing one, Undo, redo): an exception by hash to SP-2 or SP-3
    /// that's gone puts back the signature of the stored original it
    /// released, if that original is still hidden (or, for SP-3, demoted),
    /// so its clones are held again; one that's back removes it again.
    /// Only an original that rule decided: its newest stored hit
    /// (`filter_hits`, under its primary hash) names the rule with an
    /// action that feeds the set, and its mark is still on. A torrent your
    /// rule, or another pack rule, hid is never made an original by an
    /// exception that came and went. A signature already in the set is
    /// left as it is. One by payload that's gone can't be put back: the
    /// original isn't known. One read of `filter_hits` per rule and chunk
    /// of hashes ([`Store::latest_hits`]).
    fn follow_exceptions(
        &self,
        store: &mut Store,
        before: &HashSet<(PackRule, [u8; 20])>,
    ) -> ApiResult<()> {
        let after = sp4_hash_exceptions(&store.rule_set().map_err(internal)?);
        let by_rule = |set: HashSet<&(PackRule, [u8; 20])>, rule: PackRule| -> Vec<[u8; 20]> {
            set.into_iter()
                .filter(|(r, _)| *r == rule)
                .map(|(_, h)| *h)
                .collect()
        };
        let engine = self.engine.current();
        let mut restored = false;
        for rule in [PackRule::Sp2, PackRule::Sp3] {
            let back = by_rule(after.difference(before).collect(), rule);
            if !back.is_empty() {
                self.release_clones(store, &back, Some(rule))?;
            }
            let gone = by_rule(before.difference(&after).collect(), rule);
            if gone.is_empty() {
                continue;
            }
            let stored = stored_payloads(store, &gone)?;
            let primaries: Vec<[u8; 20]> = stored.iter().map(|t| t.primary).collect();
            // What the rule decided, as ingest recorded it.
            let hits = store.latest_hits(&primaries).map_err(internal)?;
            for t in stored {
                let decided = hits
                    .get(&t.primary)
                    .filter(|hit| hit.rule == rule.id())
                    .and_then(|hit| lodestar_filter::Action::from_code(hit.action))
                    .and_then(|a| lodestar_filter::spam_sigs::Original::of(rule, a));
                let Some(original) = decided else {
                    continue;
                };
                // Its mark still on: nothing has refiled it since.
                let mark = match original.action {
                    lodestar_filter::Action::Hide => lodestar_store::flags::HIDDEN,
                    _ => lodestar_store::flags::DEMOTED,
                };
                if t.flags & mark != 0 && engine.spam_sigs.get(t.sig).is_none() {
                    engine.spam_sigs.add(t.sig, original);
                    restored = true;
                }
            }
        }
        if restored {
            engine.spam_sigs.flush(store).map_err(internal)?;
        }
        Ok(())
    }

    /// SP-4's release hook (RP-5): removes from the signature set the
    /// payload signatures of the stored torrents among `hashes`, so the
    /// clones of an original that's released or excepted follow it. With
    /// `rule`, only a signature that rule added (an exception to SP-2
    /// leaves what SP-3 hid). A hash that isn't stored, or whose payload
    /// isn't specific, has none. A clone (its own newest hit, under its
    /// primary hash, is SP-4's) keeps its family held: an exception lets
    /// it through by its own mark, and a release has nothing of it to
    /// release. Returns how many were in the set.
    fn release_clones(
        &self,
        store: &mut Store,
        hashes: &[[u8; 20]],
        rule: Option<PackRule>,
    ) -> ApiResult<usize> {
        let engine = self.engine.current();
        if engine.spam_sigs.is_empty() {
            return Ok(0);
        }
        let stored: Vec<StoredPayload> = stored_payloads(store, hashes)?
            .into_iter()
            .filter(|t| engine.spam_sigs.get(t.sig).is_some())
            .collect();
        if stored.is_empty() {
            return Ok(0);
        }
        // Read only for signatures in the set: it scans `filter_hits`,
        // once per chunk of hashes.
        let primaries: Vec<[u8; 20]> = stored.iter().map(|t| t.primary).collect();
        let hits = store.latest_hits(&primaries).map_err(internal)?;
        let sigs: Vec<u64> = stored
            .iter()
            .filter(|t| {
                !hits
                    .get(&t.primary)
                    .is_some_and(|hit| hit.rule == PackRule::Sp4.id())
            })
            .map(|t| t.sig)
            .collect();
        if sigs.is_empty() {
            return Ok(0);
        }
        engine
            .spam_sigs
            .release(store, &sigs, rule)
            .map_err(internal)
    }

    /// Tells intake to refuse those of `hashes` the store holds: before the
    /// engine lets go of an entry whose hash was given a row in its place.
    fn hold(&self, store: &Store, hashes: &[[u8; 20]]) -> ApiResult<()> {
        let mut all = hashes.to_vec();
        all.extend(store.swarm_partners(hashes).map_err(internal)?);
        self.held
            .insert_held(&all, |hs| store.held_among(hs))
            .map_err(internal)
    }

    /// Tells intake to fetch again those of `hashes` the store no longer
    /// holds, asked under `HeldSet`'s lock: a writer batch that held one
    /// again since the release committed keeps it refused
    /// (`2026-10-31-B-held-exact.md`).
    /// An error after the release committed returns 500 and leaves the
    /// rest refused until the next start: over-strict, never loose.
    fn unhold(&self, store: &Store, hashes: &[[u8; 20]]) -> ApiResult<()> {
        // A hold counts for the hashes paired with its own too.
        let mut all = hashes.to_vec();
        all.extend(store.swarm_partners(hashes).map_err(internal)?);
        self.held
            .remove_released(&all, |hs| store.held_among(hs))
            .map_err(internal)
    }

    /// [`release`](Self::release) for many hashes: one transaction and one
    /// WAL scrub in the store, not one per hash.
    fn release_many(&self, store: &mut Store, hashes: &[[u8; 20]]) -> ApiResult<()> {
        let covered = with_partners(store, hashes)?;
        store.release_many(hashes).map_err(internal)?;
        self.unhold(store, &covered)?;
        self.release_clones(store, hashes, None).map(|_| ())
    }

    /// Releases everything `rules` hold, quarantine and tombstones: they
    /// stopped applying. The engine is reloaded from the store first, so
    /// a hash released early can't be held again by a rule that's gone.
    /// Returns how many hashes were released.
    fn release_rules(&self, store: &mut Store, rules: &[String]) -> ApiResult<usize> {
        self.reload(store)?;
        // Intake keeps refusing them until every chunk is in: over-strict
        // for the length of the release, never loose.
        let mut freed = Vec::new();
        // A chunk that failed leaves the ones before it released.
        let n = store.release_rules(rules, |hashes| freed.extend_from_slice(hashes));
        self.unhold(store, &freed)?;
        n.map_err(internal)
    }

    /// Applies `change`, whose `assessment` the caller has already
    /// checked the password for.
    pub fn apply(
        &self,
        change: &Change,
        assessment: Assessment,
        now: i64,
    ) -> ApiResult<ApplyResponse> {
        // Before the store lock: the check searches the index. The entry
        // is validated first, as the assessment does. Never in the
        // assessment: an exception always needs the password, and the
        // caller checks it before calling this, so the lookup's answer
        // (whether a torrent with the payload is stored) goes only to
        // someone who gave it.
        if let Change::AddException { rule, what } = change {
            exception_entry(rule, what)?;
            self.check_payload_exception(what)?;
        }
        // Before the store lock too: what the change puts aside is worked
        // out, and searched for, first ([`FiltersApi::aside_plan`]). Under
        // the lock it's worked out again: a change to the filter in between
        // has it searched for again, once; after that, only the hashes of
        // what it's worked out from under the lock are put aside, and the
        // rest is judged by the re-judge of every stored torrent.
        let mut plan = self.aside_plan(&self.store(), change, now)?;
        let mut searched = plan.as_ref().map(|p| self.run_plan(p, now));
        // A report or a confirmation that adds payload signatures has
        // their matches searched for too ([`FiltersApi::sig_aside`]). The
        // store checks, under the lock, that it searched for every one the
        // change adds.
        // Declared before the store guard, so it lets the change's log go
        // after the lock is released, on every way out, a panic too.
        let mut pin = PinGuard {
            api: self,
            key: None,
        };
        let sig_aside = match change {
            Change::ReportAbuse { hashes } if hashes.len() <= MAX_FLOOR_BATCH => hashes
                .iter()
                .map(|h| hex20(h).ok())
                .collect::<Option<Vec<[u8; 20]>>>()
                .and_then(|hs| self.sig_aside(&hs, now, &mut pin)),
            Change::Confirm { hash } => hex20(hash)
                .ok()
                .and_then(|h| self.sig_aside(&[h], now, &mut pin)),
            _ => None,
        };
        #[cfg(test)]
        if let Some(hook) = tests::PLANNED.with(std::cell::Cell::take) {
            hook(self);
        }
        let mut guard = self.store();
        let mut tries = 0;
        loop {
            let locked = self.aside_plan(&guard, change, now)?;
            if locked == plan {
                break;
            }
            tries += 1;
            if tries > 1 {
                searched = locked.map(|p| Searched {
                    ids: Vec::new(),
                    after: None,
                    hashes: p.hashes,
                });
                break;
            }
            drop(guard);
            plan = locked;
            searched = plan.as_ref().map(|p| self.run_plan(p, now));
            guard = self.store();
        }
        let store = &mut *guard;
        let out = self.apply_locked(
            store,
            change,
            assessment,
            now,
            searched.as_ref(),
            sig_aside.as_ref(),
        );
        if out.is_err() {
            // A step that failed after an earlier one committed a core
            // change leaves the engine behind the store's core, and the
            // core re-judge waits for it to catch up: reload. Best effort:
            // the error stands either way.
            let behind = store
                .setting_i64(lodestar_store::CORE_EPOCH_KEY)
                .ok()
                .flatten()
                .unwrap_or(0)
                > self.engine.current().core_epoch;
            if behind {
                let _ = self.reload(store);
            }
        }
        out
    }

    /// [`FiltersApi::apply`] under the store lock.
    fn apply_locked(
        &self,
        store: &mut Store,
        change: &Change,
        assessment: Assessment,
        now: i64,
        searched: Option<&Searched>,
        sig_aside: Option<&lodestar_store::SigAside>,
    ) -> ApiResult<ApplyResponse> {
        // Pack versions are seeded before anything writes a switch or an
        // exception, so the seeding's SC-1 → SC-2 copy sees the set as it
        // was (RP-0).
        self.seed_packs(store, now)?;
        let rule_layers = matches!(
            change,
            Change::CoreSwitch { .. }
                | Change::PackSwitch { .. }
                | Change::AddRule { .. }
                | Change::UpdateRule { .. }
                | Change::RemoveRule { .. }
                | Change::SetPackOverride { .. }
                | Change::RemovePackOverride { .. }
                | Change::ConfirmPackOverride { .. }
                | Change::AddOverride { .. }
                | Change::RemoveOverride { .. }
                | Change::AddException { .. }
                | Change::RemoveException { .. }
                | Change::AddAllow { .. }
                | Change::RemoveAllow { .. }
                | Change::FalsePositive { .. }
        );
        // Read before the change, saved only once it succeeds, so a
        // refused change never replaces what Undo goes back to.
        let previous = if rule_layers {
            Some(self.previous_data(store)?)
        } else {
            None
        };
        // SP-4 (RP-5): the exceptions by hash to SP-2 and SP-3 before a
        // change that can remove or restore them, so their originals'
        // signatures follow (`follow_exceptions`).
        let sp4_before = if matches!(change, Change::RemoveException { .. } | Change::Undo) {
            Some(sp4_hash_exceptions(&store.rule_set().map_err(internal)?))
        } else {
            None
        };
        let gone = || not_found("entry_not_found", "There's no such entry.");
        let mut out = ApplyResponse {
            applied: true,
            assessment,
            deleted: None,
            exception: None,
            id: None,
            name: None,
            released: None,
            removed: None,
            settled: None,
            version: 0,
        };
        match change {
            Change::CoreSwitch { rule, on } => {
                let r = CoreRule::from_id(rule).ok_or_else(|| {
                    bad("unknown_rule", format!("There's no rule {rule:?}.")).field("rule")
                })?;
                if r.locked() {
                    if !on {
                        return Err(conflict(
                            "floor_locked",
                            if r.floor() {
                                "The locked floor can't be switched off."
                            } else {
                                "A locked rule can't be switched off."
                            },
                        ));
                    }
                } else {
                    // As stored, under the store lock (the engine can lag
                    // the store after an apply that failed part-way).
                    let was_on = store.core_switch(r.id()).map_err(internal)?;
                    if !on && was_on && !out.assessment.confirm {
                        // Switched on since the preview, which then asked
                        // for no password: preview again.
                        return Err(changed_since_preview());
                    }
                    store.set_core_switch(r.id(), *on).map_err(internal)?;
                    if !on && was_on {
                        // What it holds is released and processed (§20.5.3).
                        out.released = Some(self.release_rules(store, &[r.id().to_owned()])?);
                    }
                }
            }
            Change::PackSwitch { id, on } => {
                let rules = pack_rules(id)?;
                // Off → on records the versions it was previewed against
                // (RP-0), in the same transaction as the switch.
                let manifest = self.engine.current().manifest.clone();
                pack_upgrade::set_pack_switch(store, &manifest, id, *on, now).map_err(internal)?;
                if !on {
                    out.released = Some(self.release_rules(store, &rules)?);
                }
            }
            Change::SetPackOverride { .. }
            | Change::RemovePackOverride { .. }
            | Change::ConfirmPackOverride { .. } => {
                // Read again under the lock: an accepted version or another
                // override since the preview can make it weaken, or weaken
                // against another version than the password confirmed.
                let manifest = self.engine.current().manifest.clone();
                let set;
                let change = if let Change::ConfirmPackOverride { .. } = change {
                    set = confirm_as_set(store, &manifest, change)?;
                    &set
                } else {
                    change
                };
                let o = override_change(store, &manifest, change)?;
                let bound = o.set.as_ref().map(|s| s.base);
                let sent = match change {
                    Change::SetPackOverride { base, .. } => *base,
                    _ => None,
                };
                // The password confirmed the override against the version
                // the client names back.
                let base_moved = o.set.is_some() && sent != bound;
                if o.weakening && (!out.assessment.confirm || base_moved) {
                    return Err(changed_since_preview());
                }
                out.assessment.pack_base = bound;
                let value = o.set.map(|s| s.encode());
                // SP-3 and SP-4 read what the writer counts at commit, which
                // a library scan doesn't: their overrides are judged by the
                // re-judge of every stored torrent.
                let at_commit = matches!(o.rule, PackRule::Sp3 | PackRule::Sp4);
                if o.weakening || at_commit {
                    store.set_pack_override(o.rule.id(), value.as_deref())
                } else {
                    store.set_pack_override_strengthening(o.rule.id(), value.as_deref())
                }
                .map_err(internal)?;
            }
            Change::AcceptPackVersions {
                rules: ids,
                versions,
            } => {
                // Read again under the lock: a shadow result that disagrees,
                // or another version pending, since the preview. The
                // password confirmed the versions the client names back.
                if versions
                    .as_ref()
                    .is_some_and(|v| v.len() > packs::MAX_NAMED)
                {
                    return Err(bad("too_many_versions", "That's more versions than exist.")
                        .field("versions"));
                }
                let manifest = self.engine.current().manifest.clone();
                let acc = packs::acceptance(store, &manifest, ids, now)?;
                let moved = versions.as_ref().is_some_and(|v| {
                    let mut v = v.clone();
                    v.sort();
                    let mut now = acc.versions.clone();
                    now.sort();
                    v != now
                });
                if moved || (acc.weakening && (!out.assessment.confirm || versions.is_none())) {
                    return Err(changed_since_preview());
                }
                // The marks first, so an acceptance never lands without
                // them; put back if the acceptance fails. (The acceptance
                // writes in a transaction of its own, in the engine's
                // crate.) Either way nothing is released.
                let before = packs::add_review(store, &acc.review)?;
                if let Err(e) = pack_upgrade::accept(store, &manifest, &acc.rules, now) {
                    let _ = packs::restore_review(store, before);
                    return Err(internal(e));
                }
                out.assessment.pack_versions = Some(acc.versions);
                out.assessment.pack_acceptance = Some(acc.impact);
            }
            Change::AddRule {
                query: q,
                action: act,
                unless,
                shadow_days,
            } => {
                let q = query(q)?.to_query();
                let unless = unless
                    .as_deref()
                    .map(query)
                    .transpose()?
                    .map(|u| u.to_query());
                let (code, shadow_until) = (action(act)?.code(), days(*shadow_days, now));
                let aside = searched.and_then(Searched::aside);
                let id = store
                    .add_rule_aside(&q, code, shadow_until, unless.as_deref(), aside)
                    .map_err(internal)?;
                out.id = Some(id);
            }
            Change::UpdateRule {
                id,
                query: q,
                action: act,
                unless,
                ..
            } => {
                let row = store
                    .rule_set()
                    .map_err(internal)?
                    .rules
                    .into_iter()
                    .find(|r| r.id == *id)
                    .ok_or_else(gone)?;
                // It failed closed while unreadable (lodestar_filter::load):
                // what it held then is released below, to be judged again
                // as fixed, never by the stand-in.
                let was_unreadable = !stored_rule_reads(&row.query)
                    || Action::from_code(row.action).is_none()
                    || row
                        .unless_query
                        .as_deref()
                        .is_some_and(|u| !stored_rule_reads(u));
                let row = updated_rule(row, change, now)?;
                let aside = searched.and_then(Searched::aside);
                store.update_rule_aside(&row, aside).map_err(internal)?;
                // Only a change that can fix it, which `assess` already
                // counts as weakening: an enable-only update needs no
                // password, so it never releases.
                if was_unreadable && (q.is_some() || act.is_some() || unless.is_some()) {
                    out.released = Some(self.release_rules(store, &[format!("U-{id}")])?);
                }
            }
            Change::RemoveRule { id } => {
                if !store.remove_rule(*id).map_err(internal)? {
                    return Err(gone());
                }
                out.released = Some(self.release_rules(store, &[format!("U-{id}")])?);
            }
            Change::AddOverride {
                what,
                neutralize,
                scope,
                expires_days,
                shadow_days,
            } => {
                let o = override_entry(
                    what,
                    *neutralize,
                    scope.as_deref(),
                    *expires_days,
                    *shadow_days,
                    now,
                )?;
                let (kind, value) = encode_match(&o.what);
                let strength = u8::from(o.strength == Strength::Neutralize);
                let id = store
                    .add_override(
                        kind,
                        &value,
                        strength,
                        o.scope.as_ref().map(Node::to_query).as_deref(),
                        now,
                        o.expires_at,
                        o.shadow_until,
                    )
                    .map_err(internal)?;
                out.id = Some(id);
            }
            Change::RemoveOverride { id } => {
                if !store.remove_override(*id).map_err(internal)? {
                    return Err(gone());
                }
            }
            Change::AddException { rule, what } => {
                let e = exception_entry(rule, what)?;
                let (kind, value) = encode_match(&e.what);
                let id = store
                    .add_exception(&e.rule.id(), kind, &value)
                    .map_err(internal)?;
                out.id = Some(id);
                // SP-4's release hook (RP-5): an exception for an original
                // removes its signature, so its clones follow. One for a
                // payload covers its clones directly; one by name or query
                // covers the clones it matches, at judging.
                if let RuleRef::Pack(r @ (PackRule::Sp2 | PackRule::Sp3)) = e.rule {
                    match &e.what {
                        Match::Hashes(hs) => {
                            self.release_clones(store, hs, Some(r))?;
                        }
                        Match::Payload(sig) => {
                            self.engine
                                .current()
                                .spam_sigs
                                .release(store, &[*sig], Some(r))
                                .map_err(internal)?;
                        }
                        Match::Keyword(_) | Match::Query(_) => {}
                    }
                }
            }
            Change::RemoveException { id } => {
                let (aside, hashes) =
                    searched.map_or((None, &[][..]), |s| (s.aside(), &s.hashes[..]));
                if !store
                    .remove_exception_aside(*id, aside, hashes)
                    .map_err(internal)?
                {
                    return Err(gone());
                }
            }
            Change::AddAllow { query: q } => {
                let id = store.add_allow(&query(q)?.to_query()).map_err(internal)?;
                out.id = Some(id);
            }
            Change::RemoveAllow { id } => {
                let aside = searched.and_then(Searched::aside);
                if !store.remove_allow_aside(*id, aside).map_err(internal)? {
                    return Err(gone());
                }
            }
            Change::ReportAbuse { hashes } => {
                if hashes.len() > MAX_FLOOR_BATCH {
                    return Err(bad(
                        "too_many_hashes",
                        format!("Report at most {MAX_FLOOR_BATCH} torrents at a time."),
                    )
                    .field("hashes"));
                }
                let hs: Vec<[u8; 20]> =
                    hashes.iter().map(|h| hex20(h)).collect::<ApiResult<_>>()?;
                // In the floor, with the payload signature of what's
                // stored under them (CS-8a), and gone from the store in one
                // transaction; the indexer drops the documents on its next
                // catch-up. What else is stored with that payload is put
                // aside to be judged at once.
                let floored = store
                    .report_cs_hashes_aside(&hs, Origin::Reported.code(), now, sig_aside)
                    .map_err(internal)?;
                // Refused from now on, and so are its renamed reposts.
                self.engine.update(|c| {
                    for h in &hs {
                        c.cs.add_hash(*h, Origin::Reported);
                    }
                    for s in &floored.sigs {
                        c.cs.add_sig(*s);
                    }
                });
                out.deleted = Some(floored.deleted.len());
            }
            Change::RemoveCs1 { hashes } => {
                let hs: Vec<[u8; 20]> =
                    hashes.iter().map(|h| hex20(h)).collect::<ApiResult<_>>()?;
                // The signatures no remaining entry gives go with them, and
                // of the holds on their hashes only the entries' own.
                let back = store.take_back_cs(&hs).map_err(internal)?;
                self.hold(store, &back.own)?;
                self.engine.update(|c| {
                    for h in &back.own {
                        c.cs.remove_hash(h);
                    }
                    for h in &back.kept {
                        c.cs.add_hash(*h, Origin::Imported);
                    }
                    for s in &back.sigs {
                        c.cs.remove_sig(*s);
                    }
                });
                // Then what only those signatures dropped: the engine no
                // longer drops it. What a failure leaves is released at
                // the next start.
                // Intake still refuses the hashes given where a hold that's
                // gone was in the queue: `unhold` asks the store of each.
                let mut freed = back.freed;
                freed.extend_from_slice(&hs);
                let released = store.release_unfounded(|hs| freed.extend_from_slice(hs));
                self.unhold(store, &freed)?;
                out.released = Some(released.map_err(internal)?);
                out.removed = Some(back.entries);
            }
            Change::FalsePositive { hash } => {
                let h = hex20(hash)?;
                let q = store
                    .quarantine_row(&h)
                    .map_err(internal)?
                    .ok_or_else(gone)?;
                let e = exception_entry(
                    &q.rule,
                    &MatchInput {
                        hashes: Some(vec![hash.clone()]),
                        ..MatchInput::default()
                    },
                )?;
                let (kind, value) = encode_match(&e.what);
                out.exception = Some(
                    store
                        .add_exception(&e.rule.id(), kind, &value)
                        .map_err(internal)?,
                );
                // The core's examples are kept as hashed tokens only.
                let name = self
                    .sealer
                    .as_deref()
                    .zip(q.sealed.as_deref())
                    .and_then(|(s, sealed)| s.open(sealed).ok());
                if let (RuleRef::Core(_), Some(name)) = (e.rule, name) {
                    let f = Fixture::of(&name, &[], ContentType::Other);
                    store
                        .add_fixture(&q.rule, false, &f.encode())
                        .map_err(internal)?;
                }
                self.release(store, h)?;
            }
            Change::Release { hash } => {
                let h = hex20(hash)?;
                if !self.release(store, h)? {
                    // Nothing removed, yet still held: a remote worker's
                    // floor report, which no release removes (WK-10d).
                    if store.held_among(&[h]).map_err(internal)?[0] {
                        return Err(conflict(
                            "held_by_worker_floor",
                            "A worker blocked this torrent under the locked floor, so it can't be \
                             released here. Removing that worker clears its blocks.",
                        ));
                    }
                    return Err(gone());
                }
            }
            Change::Confirm { hash } => {
                let h = hex20(hash)?;
                if store.quarantine_row(&h).map_err(internal)?.is_none() {
                    return Err(gone());
                }
                // In the floor with the payload signature its hold kept
                // (CS-8a), its quarantine row and sealed name gone, and
                // every stored torrent under it deleted (a quarantined
                // torrent isn't stored, but another of its swarm hashes may
                // have been), in one transaction.
                let floored = store
                    .confirm_cs_aside(&h, Origin::Confirmed.code(), now, sig_aside)
                    .map_err(internal)?;
                self.engine.update(|c| {
                    c.cs.add_hash(h, Origin::Confirmed);
                    for s in &floored.sigs {
                        c.cs.add_sig(*s);
                    }
                });
                out.deleted = Some(floored.deleted.len());
            }
            Change::RevealName { hash } => {
                let h = hex20(hash)?;
                let q = store
                    .quarantine_row(&h)
                    .map_err(internal)?
                    .ok_or_else(gone)?;
                let name = self
                    .sealer
                    .as_deref()
                    .zip(q.sealed.as_deref())
                    .and_then(|(s, sealed)| s.open(sealed).ok())
                    .ok_or_else(|| {
                        ApiError::new(
                            StatusCode::GONE,
                            "no_sealed_name",
                            "No sealed name is kept for that torrent.",
                        )
                    })?;
                out.name = Some(name);
            }
            Change::Subscribe { refresh_hours, .. } => {
                let new = subscriptions::check_subscribe(change)?.ok_or_else(internal_none)?;
                subscriptions::check_count(store, &new.url)?;
                let id = store
                    .add_subscription(&lodestar_store::NewSubscription {
                        url: &new.url,
                        name: &new.name,
                        kind: u8::from(new.ip),
                        format: new.format,
                        action: new.action.code(),
                        floor: new.floor,
                        interval_secs: i64::from(refresh_hours.unwrap_or(24).max(1)) * 3600,
                    })
                    .map_err(internal)?;
                out.id = Some(id);
            }
            Change::Unsubscribe { id } => {
                if !store.remove_subscription(*id).map_err(internal)? {
                    return Err(gone());
                }
                out.released = Some(self.release_list(store, *id)?);
            }
            Change::PauseSubscription { id, enabled } => {
                if *enabled {
                    let sub = subscriptions::subscription(store, *id)?;
                    if !sub.enabled {
                        subscriptions::check_total(store, &sub, sub.entries)?;
                    }
                }
                if !store
                    .set_subscription_enabled(*id, *enabled)
                    .map_err(internal)?
                {
                    return Err(gone());
                }
                if !enabled {
                    out.released = Some(self.release_list(store, *id)?);
                }
            }
            Change::ResolveHeld { id, accept, held } => {
                // Read again under the lock: a refresh since the preview
                // may have held another version. The password confirmed
                // the version the client names, so a loosening accept
                // applies only that one.
                let sub = subscriptions::subscription(store, *id)?;
                let effect = subscriptions::held_effect(store, &sub)?.ok_or_else(nothing_held)?;
                let loosens = *accept && effect.loosens && !sub.floor;
                // A floor-marked list's grown version locks its entries in
                // the floor: the password confirmed that very version.
                let locks = *accept && effect.floor_growth;
                if (loosens || locks)
                    && (!out.assessment.confirm || held.as_deref() != Some(effect.version.as_str()))
                {
                    return Err(changed_since_preview());
                }
                if *accept && sub.enabled {
                    subscriptions::check_total(store, &sub, effect.entries)?;
                }
                let holds = if loosens {
                    subscriptions::dropped_holds(store, *id, &effect.dropped)?.2
                } else {
                    Vec::new()
                };
                // An accepted version keeps the list's samples it holds
                // enough of (the applied version's included).
                let gate = match (
                    *accept,
                    store.subscription_data(*id, true).map_err(internal)?,
                ) {
                    (true, Some(data)) => {
                        let applied = store.subscription_data(*id, false).map_err(internal)?;
                        Some(lodestar_filter::lists::accepted_gate(
                            sub.kind == lodestar_filter::lists::KIND_IP,
                            sub.gate.as_deref(),
                            applied.as_deref(),
                            &data,
                            now,
                        ))
                    }
                    _ => None,
                };
                if !store
                    .resolve_held_gated(*id, *accept, now, gate.as_deref())
                    .map_err(internal)?
                {
                    return Err(nothing_held());
                }
                if loosens {
                    // The list's layer swaps first, so nothing released is
                    // held by it again.
                    lodestar_filter::lists::apply(store, &self.engine, &self.ips)
                        .map_err(internal)?;
                    out.released = Some(self.release_list_hashes(
                        store,
                        &subscriptions::rule_id(*id),
                        &holds,
                    )?);
                }
            }
            Change::ResolveFloorRemoval {
                source,
                hashes,
                remove,
            } => {
                let src = floor_source(source)?;
                // Without `hashes` (keeping only: a removal names them),
                // what the assessment counted, not whatever is pending by
                // now.
                let chosen = match (hashes, &out.assessment.settles) {
                    (None, Some(counted)) => counted.clone(),
                    _ => pending_chosen(store, &src, hashes.as_deref())?,
                };
                let done = store
                    .resolve_pending_floor(&src, Some(&chosen), *remove, now)
                    .map_err(internal)?;
                self.hold(store, &done.unblocked)?;
                // The store holds the floor; the engine follows it, for
                // what actually left it (an entry another file lists
                // stays). A list's own layer is rebuilt below.
                self.engine.update(|c| match (&src, remove) {
                    (FloorSource::File(_), true) => {
                        for h in &done.unblocked {
                            if c.cs.hash(h) == Some(Origin::Imported) {
                                c.cs.remove_hash(h);
                            }
                        }
                    }
                    (FloorSource::List(_), false) => {
                        for h in &done.settled {
                            c.cs.add_hash(*h, Origin::Imported);
                        }
                    }
                    _ => {}
                });
                self.release_many(store, &done.unblocked)?;
                out.settled = Some(done.settled.len());
            }
            Change::Undo => self.undo(store, searched)?,
        }
        #[cfg(test)]
        if FAIL_AFTER_CHANGE.with(std::cell::Cell::get) {
            return Err(internal("fail point"));
        }
        if let Some(p) = previous {
            store.save_previous(&p).map_err(internal)?;
        }
        if matches!(
            change,
            Change::Subscribe { .. }
                | Change::Unsubscribe { .. }
                | Change::PauseSubscription { .. }
                | Change::ResolveHeld { .. }
                | Change::ResolveFloorRemoval { .. }
        ) {
            lodestar_filter::lists::apply(store, &self.engine, &self.ips).map_err(internal)?;
        }
        self.reload(store)?;
        if let Some(before) = sp4_before {
            self.follow_exceptions(store, &before)?;
        }
        self.note_pack_conditions(store, now)?;
        // Best effort, after what must be recorded, and only after a
        // change that can end holds (the start prunes too, for expiries
        // and purges): the row only marks holds, so a line left over marks
        // a hold that's gone, which no page lists.
        if out.released.is_some()
            || matches!(
                change,
                Change::Release { .. }
                    | Change::FalsePositive { .. }
                    | Change::Confirm { .. }
                    | Change::AcceptPackVersions { .. }
                    | Change::Undo
            )
        {
            let _ = packs::prune_review(store);
        }
        out.version = self.engine.current().version;
        let version = lodestar_log::Count(out.version);
        lodestar_log::log_event!(
            crate::log_events::FILTERS_RULE_SET_UPDATED,
            version = version
        );
        // Built and written only while Filter change details is on.
        crate::log_events::log_change(change, out.version, crate::unix_now());
        Ok(out)
    }

    /// A list that stopped applying lets what it holds go. The list layer
    /// is rebuilt first, so nothing released is held by it again. Returns
    /// how many hashes were released.
    fn release_list(&self, store: &mut Store, id: i64) -> ApiResult<usize> {
        lodestar_filter::lists::apply(store, &self.engine, &self.ips).map_err(internal)?;
        self.release_rules(store, &[subscriptions::rule_id(id)])
    }

    /// Releases `rule`'s holds on `hashes` only (a list version that
    /// dropped them); holds by other rules stay.
    fn release_list_hashes(
        &self,
        store: &mut Store,
        rule: &str,
        hashes: &[[u8; 20]],
    ) -> ApiResult<usize> {
        let mut freed = Vec::new();
        let n = store.release_rule_hashes(rule, hashes, |h| freed.extend_from_slice(h));
        self.unhold(store, &freed)?;
        n.map_err(internal)
    }

    /// The saved exceptions that never apply: any to a locked rule, those
    /// by payload to a child-safety rule, and those whose payload a stored
    /// torrent shows isn't specific. One whose payload no stored torrent has isn't
    /// listed. Best effort: a lookup that fails leaves its exception
    /// unmarked, so the overview never depends on the search index. At
    /// most [`MAX_PAYLOAD_LOOKUPS`] distinct payloads are looked up.
    fn exceptions_never_applying(&self) -> HashSet<i64> {
        let Ok(set) = self.store().rule_set() else {
            return HashSet::new();
        };
        let mut known: HashMap<u64, Option<bool>> = HashMap::new();
        let mut out = HashSet::new();
        for e in &set.exceptions {
            let payload = match decode_match(e.kind, &e.value) {
                Some(Match::Payload(sig)) => Some(sig),
                _ => None,
            };
            if let Some(RuleRef::Core(r)) = RuleRef::from_id(&e.rule)
                && (r.locked() || payload.is_some())
            {
                out.insert(e.id);
                continue;
            }
            let Some(sig) = payload else {
                continue;
            };
            let specific = match known.get(&sig) {
                Some(&s) => s,
                None if known.len() >= MAX_PAYLOAD_LOOKUPS => None,
                None => {
                    let s = self.payload_specific(sig).ok().flatten();
                    known.insert(sig, s);
                    s
                }
            };
            if specific == Some(false) {
                out.insert(e.id);
            }
        }
        out
    }

    /// The rule set, switches and lists, as the Filters & Safety screens
    /// show them.
    pub fn overview(&self) -> ApiResult<Overview> {
        let never_applies = self.exceptions_never_applying();
        let engine = self.engine.current();
        let store = self.store();
        let set = store.rule_set().map_err(internal)?;
        let subs = store.subscriptions().map_err(internal)?;
        let now = crate::unix_now();
        let waits = |kind, value: &[u8]| matches!(decode_match(kind, value), Some(Match::Query(q)) if waits_for_files(&q));
        let entries_wait_for_files = set.exceptions.iter().any(|e| waits(e.kind, &e.value))
            || set
                .overrides
                .iter()
                .filter(|o| o.expires_at.is_none_or(|t| t > now))
                .any(|o| {
                    // A Neutralize entry's scope waits either way.
                    let scope_waits = if o.strength == 1 {
                        turns_on_files
                    } else {
                        waits_for_files
                    };
                    waits(o.kind, &o.value)
                        || o.scope
                            .as_deref()
                            .and_then(rule_query)
                            .is_some_and(|q| scope_waits(&q))
                });
        let mut list_entries = Vec::with_capacity(subs.len());
        for s in &subs {
            let read = store.list_counts(s.id, false).map_err(internal)?;
            list_entries.push(subscriptions::entry(s, read));
        }
        let pending = store.pending_floor().map_err(internal)?;
        let quarantine = store.quarantine_count().map_err(internal)?;
        let action_name = |code: u8| Action::from_code(code).map(|a| a.as_str().to_string());
        // As stored, as the next load reads them.
        let manifest = &engine.manifest;
        let versions = pack_upgrade::PackVersions::resolve(manifest, &pack_upgrade::Rows::of(&set));
        let stored_overrides = PackOverrides::resolve(manifest, &versions, &set.pack_overrides);
        let mut pack_conditions = versions.labels();
        pack_conditions.extend(
            stored_overrides
                .iter()
                .filter(|o| o.unreadable())
                .map(|o| pack_overrides::label(o.rule)),
        );
        // SP-4's signature rows that didn't read at start (RP-5).
        pack_conditions.extend(self.engine.current().spam_sig_labels());
        let pending_on = packs::pending_on(&set, &versions);
        if packs::shadow_in_doubt(&store)? {
            pack_conditions.push(packs::SHADOW_IN_DOUBT.to_owned());
        }
        if packs::review_unreadable(&store)? {
            pack_conditions.push(packs::REVIEW_UNREADABLE.to_owned());
        }
        Ok(Overview {
            allow: set
                .allow
                .iter()
                .map(|(id, q)| AllowEntry {
                    id: *id,
                    query: listed(q),
                })
                .collect(),
            core: CoreRule::ALL
                .iter()
                .map(|r| CoreRuleState {
                    action: r.action().as_str().to_string(),
                    floor: r.locked(),
                    id: r.id().to_string(),
                    on: engine.core.switches.is_on(*r),
                })
                .collect(),
            cs1_entries: engine.core.cs.len(),
            exceptions: set
                .exceptions
                .iter()
                .map(|e| {
                    let m = StoredMatch::of(e.kind, &e.value);
                    ExceptionEntry {
                        hashes: m.hashes,
                        id: e.id,
                        keyword: m.keyword,
                        never_applies: never_applies.contains(&e.id),
                        payload: m.payload,
                        query: m.query.as_deref().map(listed),
                        rule: e.rule.clone(),
                    }
                })
                .collect(),
            entries_wait_for_files,
            ip_ranges: self.ips.current().len(),
            overrides: set
                .overrides
                .iter()
                .map(|o| {
                    let m = StoredMatch::of(o.kind, &o.value);
                    OverrideEntry {
                        expires_at: o.expires_at,
                        hashes: m.hashes,
                        id: o.id,
                        keyword: m.keyword,
                        payload: m.payload,
                        query: m.query.as_deref().map(listed),
                        scope: o.scope.as_deref().map(listed),
                        shadow_until: o.shadow_until,
                        strength: if o.strength == 1 {
                            "neutralize"
                        } else {
                            "override"
                        }
                        .to_string(),
                    }
                })
                .collect(),
            // Entries a config file or a floor-marked list dropped, still
            // blocked until settled (§2.7).
            pending_floor_removals: pending
                .iter()
                .map(|p| PendingFloorEntry {
                    entries: p.hashes.len(),
                    hashes: p
                        .hashes
                        .iter()
                        .take(PENDING_HASHES)
                        .map(|h| hex(h))
                        .collect(),
                    kind: match p.source {
                        FloorSource::File(_) => "file",
                        FloorSource::List(_) => "list",
                    }
                    .to_string(),
                    name: match &p.source {
                        FloorSource::File(path) => path.clone(),
                        FloorSource::List(id) => subs
                            .iter()
                            .find(|s| s.id == *id)
                            .map_or_else(|| format!("list {id}"), |s| s.name.clone()),
                    },
                    source: p.source.key(),
                })
                .collect(),
            pack_conditions,
            packs: Pack::ALL
                .iter()
                .map(|p| PackState {
                    changelog: packs::lf(pack_manifest::changelog(*p)),
                    id: p.as_str().to_string(),
                    on: engine.packs.on.contains(p),
                    version: packs::pack_version(manifest, *p),
                    rules: PackRule::ALL
                        .iter()
                        .filter(|r| r.pack() == *p)
                        .map(|r| PackRuleState {
                            action: packs::applied_action(
                                manifest,
                                &versions,
                                &stored_overrides,
                                *r,
                            )
                            .as_str()
                            .to_string(),
                            applied: versions
                                .state(*r)
                                .applied
                                .filter(|v| *v != pack_upgrade::UNKNOWN),
                            base_action: pack_overrides::base_action(manifest, &versions, *r)
                                .as_str()
                                .to_string(),
                            base_changed: stored_overrides.get(*r).is_some_and(|o| o.changed),
                            id: r.id().to_string(),
                            on: engine.packs.is_on(*r),
                            pending: pending_on.iter().find(|(p, _)| p == r).map(|(_, v)| *v),
                            version: manifest.entry(*r).current().version,
                            pack_override: stored_overrides.get(*r).map(|o| PackOverrideState {
                                action: o.decoded.action.map(|a| a.as_str().to_string()),
                                base: o.decoded.base,
                                changed: o.changed,
                                paused: o.paused,
                                unless: o.unless_text().map(listed),
                                unreadable: o.unreadable(),
                            }),
                        })
                        .collect(),
                })
                .collect(),
            packs_seeded_over_rules: versions.seeded_over_rules,
            pending_pack_versions: packs::pending(manifest, &set, &versions),
            quarantine,
            rules: set
                .rules
                .iter()
                .map(|r| RuleEntry {
                    action: action_name(r.action),
                    enabled: r.enabled,
                    id: r.id,
                    query: listed(&r.query),
                    shadow_until: r.shadow_until,
                    unless: r.unless_query.as_deref().map(listed),
                })
                .collect(),
            subscriptions: list_entries,
            version: engine.version,
        })
    }

    /// Tombstones, newest first, never with names (none is kept): a page,
    /// with `adult` only adult holds, so one can be found and released.
    pub fn tombstones(&self, page: &TombstonesQuery) -> ApiResult<Tombstones> {
        let limit = page.limit.unwrap_or(QUEUE_PAGE);
        if !(1..=QUEUE_PAGE).contains(&limit) {
            return Err(bad("bad_limit", "limit must be 1–1000.").field("limit"));
        }
        let before = page.cursor.as_deref().map(queue_cursor).transpose()?;
        if page.listed && page.adult {
            return Err(
                bad("bad_parameter", "Ask for listed or for adult, not both.").field("listed"),
            );
        }
        let store = self.store();
        let (t, counts) = if page.listed {
            (
                store.listed_drops(before, limit + 1),
                Some(store.listed_drop_count().map_err(internal)?),
            )
        } else {
            (store.tombstones_before(before, page.adult, limit + 1), None)
        };
        let mut t = t.map_err(internal)?;
        let review = packs::review_set(&store)?;
        let more = t.len() > limit;
        t.truncate(limit);
        Ok(Tombstones {
            next_cursor: t
                .last()
                .filter(|_| more)
                .map(|l| format!("{}.{}", l.at, hex(&l.hash))),
            tombstones: t
                .iter()
                .map(|t| TombstoneEntry {
                    adult_hold: t.adult_hold,
                    at: t.at,
                    hash: hex(&t.hash),
                    listed: t.listed,
                    pack_review: review.contains(&(t.rule.clone(), t.hash)),
                    rule: t.rule.clone(),
                })
                .collect(),
            total: counts.map(|c| c.0),
            total_adult: counts.map(|c| c.1),
        })
    }

    /// What marking the first of `hashes` that has one as abuse material
    /// would block by its file sizes; `None` when each blocks only itself.
    fn blocks_sizes<'a>(
        &self,
        hashes: impl IntoIterator<Item = &'a String>,
    ) -> ApiResult<Option<BlocksSizes>> {
        for h in hashes {
            let found = self.store().payload_for(&hex20(h)?).map_err(internal)?;
            if let Some(p) = found {
                return Ok(Some(BlocksSizes {
                    bytes: p.bytes,
                    files: p.files,
                }));
            }
        }
        Ok(None)
    }

    /// How many stored torrents have the file sizes marking `hash` as
    /// abuse material would block, from the search index: `None` when it
    /// blocks no others, or the index can't say.
    pub fn same_sizes(&self, hash: &str, now: i64) -> ApiResult<SameSizes> {
        let found = self.store().payload_for(&hex20(hash)?).map_err(internal)?;
        Ok(SameSizes {
            stored: found.and_then(|p| self.stored_with(p.sig, now)),
        })
    }

    fn stored_with(&self, sig: u64, now: i64) -> Option<usize> {
        let index = self.index.as_ref()?.index();
        // As `sig_aside`: a field some documents lack can't say.
        if ["payload_sig", "payload_sig_flags"]
            .iter()
            .any(|f| index.availability(f) != lodestar_search::Availability::Ready)
            || index.resyncing()
        {
            return None;
        }
        let node = Node::Sig {
            sig: lodestar_search::query::sig_hex(sig),
        };
        let compiled = index.query_cancelled(&node, now, 0, &self.shutdown).ok()?;
        let (hits, _) = index
            .matching_ids(&compiled, lodestar_store::MAX_ASIDE)
            .ok()?;
        Some(hits.len())
    }

    /// The torrents you confirmed or reported (§20.5.2), newest first,
    /// never with names (none is kept).
    pub fn confirmed(&self, page: &QueueQuery) -> ApiResult<Confirmed> {
        let limit = page.limit.unwrap_or(QUEUE_PAGE);
        if !(1..=QUEUE_PAGE).contains(&limit) {
            return Err(bad("bad_limit", "limit must be 1–1000.").field("limit"));
        }
        let before = page.cursor.as_deref().map(queue_cursor).transpose()?;
        let mut e = self
            .store()
            .own_cs_entries(before, limit + 1)
            .map_err(internal)?;
        let more = e.len() > limit;
        e.truncate(limit);
        Ok(Confirmed {
            next_cursor: e
                .last()
                .filter(|_| more)
                .map(|l| format!("{}.{}", l.added_at, hex(&l.hashes[0]))),
            entries: e
                .iter()
                .map(|e| ConfirmedEntry {
                    added_at: e.added_at,
                    by_sizes: e
                        .payloads
                        .iter()
                        .map(|p| ConfirmedSizes {
                            bytes: p.payload.bytes,
                            dropped: p.dropped,
                            files: p.payload.files,
                            shared: p.shared,
                        })
                        .collect(),
                    hashes: e.hashes.iter().map(|h| hex(h)).collect(),
                    reported: e.reported,
                })
                .collect(),
        })
    }

    /// The review queue (§20.7): quarantine, never with names, and the
    /// replay window's decisions per rule.
    pub fn queue(&self, now: i64, page: &QueueQuery) -> ApiResult<Queue> {
        let limit = page.limit.unwrap_or(QUEUE_PAGE);
        if !(1..=QUEUE_PAGE).contains(&limit) {
            return Err(bad("bad_limit", "limit must be 1–1000.").field("limit"));
        }
        let before = page.cursor.as_deref().map(queue_cursor).transpose()?;
        let store = self.store();
        let mut q = store
            .quarantined_before(before, limit + 1)
            .map_err(internal)?;
        let more = q.len() > limit;
        q.truncate(limit);
        let next_cursor = q
            .last()
            .filter(|_| more)
            .map(|l| format!("{}.{}", l.at, hex(&l.hash)));
        let hits = store.hit_counts(now - REPLAY_SECS).map_err(internal)?;
        let review = packs::review_set(&store)?;
        Ok(Queue {
            decisions_30d: hits
                .iter()
                .map(|(rule, act, n)| DecisionCount {
                    action: Action::from_code(act & !lodestar_store::SHADOW)
                        .map(|a| a.as_str().to_string()),
                    count: *n,
                    rule: rule.clone(),
                    shadow: act & lodestar_store::SHADOW != 0,
                })
                .collect(),
            next_cursor,
            quarantine: q
                .iter()
                .map(|q| QuarantineEntry {
                    adult_hold: q.adult_hold,
                    at: q.at,
                    expires_at: q.expires_at,
                    hash: hex(&q.hash),
                    listed: q.listed,
                    pack_review: review.contains(&(q.rule.clone(), q.hash)),
                    rule: q.rule.clone(),
                    sealed: q.sealed.is_some(),
                })
                .collect(),
        })
    }
}

impl FiltersApi {
    /// How strict a candidate set of lists is (owner's decision §2.9):
    /// the IPv4 share it blocks, its IPv6 ranges, the torrents it drops,
    /// what kind of lists they are, and a warning level with its text.
    /// Lists already fetched are measured from their data; catalog lists
    /// not subscribed yet use the catalog's measurement.
    pub fn strictness(&self, body: &StrictnessBody) -> ApiResult<Strictness> {
        use lodestar_filter::strictness::{self, Candidate};
        let store = self.store();
        let subs = store.subscriptions().map_err(internal)?;
        let mut ids: Vec<i64> = Vec::new();
        let mut candidates = Vec::new();
        for key in &body.catalog {
            let e = strictness::catalog(key).ok_or_else(|| {
                bad("unknown_list", format!("There's no catalog list {key:?}.")).field("catalog")
            })?;
            match subs.iter().find(|s| s.url == e.url) {
                Some(s) => ids.push(s.id),
                None => candidates.push(Candidate::from_catalog(e)),
            }
        }
        ids.extend(&body.subscriptions);
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            let s = subs.iter().find(|s| s.id == id).ok_or_else(|| {
                not_found("subscription_not_found", "There's no such subscription.")
            })?;
            candidates.push(subscriptions::candidate(&store, s, false)?);
        }
        Ok(subscriptions::to_dto(&strictness::assess(&candidates)))
    }
}

/// A stored match (kind and value), as the overview lists it: one of the
/// four fields, or none for a kind this server doesn't know.
#[derive(Default)]
struct StoredMatch {
    hashes: Option<Vec<String>>,
    keyword: Option<String>,
    payload: Option<String>,
    query: Option<String>,
}

impl StoredMatch {
    fn of(kind: u8, value: &[u8]) -> StoredMatch {
        let text = || Some(String::from_utf8_lossy(value).into_owned());
        match kind {
            KIND_HASHES => StoredMatch {
                hashes: Some(value.chunks(20).map(hex).collect()),
                ..StoredMatch::default()
            },
            KIND_KEYWORD => StoredMatch {
                keyword: text(),
                ..StoredMatch::default()
            },
            KIND_QUERY => StoredMatch {
                query: text(),
                ..StoredMatch::default()
            },
            KIND_PAYLOAD => StoredMatch {
                payload: Some(hex(value)),
                ..StoredMatch::default()
            },
            _ => StoredMatch::default(),
        }
    }
}

/// Samples per test request.
const MAX_SAMPLES: usize = 50;

/// Corrections compared with detection per `GET /classify`.
const MAX_CORRECTIONS: usize = 10_000;
/// Corrections read per lock by `GET /classify`.
const CORRECTIONS_CHUNK: usize = 500;
/// Matches one classification rule change re-queues one by one: past them,
/// every stored torrent is.
const MAX_REQUEUE: usize = 1_000_000;

/// [`MAX_REQUEUE`], or what a test sets.
fn max_requeue() -> usize {
    #[cfg(test)]
    if let Some(n) = tests::REQUEUE_CAP.with(std::cell::Cell::get) {
        return n;
    }
    MAX_REQUEUE
}
/// Stored torrents [`FiltersApi::pre_scan`] reads per store lock, at most.
const PRE_SCAN_CHUNK: usize = 256;
/// Bytes of file paths [`FiltersApi::pre_scan`] reads per store lock, at
/// most: a chunk ends at the torrent that passes it.
const PRE_SCAN_BYTES: u64 = 16 << 20;
/// The biggest stored file list [`FiltersApi::pre_scan`] reads, as the
/// core re-judge reads them: past it, the torrent is put aside unread.
const PRE_SCAN_FILES: lodestar_store::FilesBound = lodestar_store::FilesBound {
    files: lodestar_filter::MAX_FILES,
    path_bytes: 32 << 20,
    segments: 2_000_000,
    raw_bytes: 64 << 20,
};

/// What a filter change puts aside, worked out from the store before the
/// change takes the store lock ([`FiltersApi::aside_plan`]), and again
/// under it: the change uses what was searched for only when the two
/// agree.
#[derive(Debug, PartialEq, Eq)]
struct AsidePlan {
    /// The filter state it's worked out from.
    key: Vec<u8>,
    /// Queries whose matches are put aside ([`FiltersApi::aside_for`]).
    queries: Vec<PlanQuery>,
    /// Torrents under these hashes, or a hash paired with one of them, are
    /// put aside.
    hashes: Vec<[u8; 20]>,
}

/// One query of an [`AsidePlan`]: what all its `parts` match.
#[derive(Debug, PartialEq, Eq)]
struct PlanQuery {
    parts: Vec<String>,
    /// The first part is the query of one of your rules that hides or
    /// holds back: one that won't read holds every torrent back
    /// (`lodestar_filter::load`).
    rule: bool,
}

impl AsidePlan {
    /// Adds `other`'s queries and hashes, and its key.
    fn join(&mut self, other: AsidePlan) {
        self.key.extend(other.key);
        self.queries.extend(other.queries);
        self.hashes.extend(other.hashes);
    }
}

/// A change's hold on the `reindex_log` ([`Store::pin_aside`]), let go
/// when it's dropped: the change's transaction lets it go when the change
/// reaches the store, and this when it doesn't, a panic included.
struct PinGuard<'a> {
    api: &'a FiltersApi,
    key: Option<String>,
}

impl Drop for PinGuard<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let _ = self.api.store().unpin_aside(&key);
        }
    }
}

/// What a filter change puts aside, as found for an [`AsidePlan`] before
/// the store lock.
struct Searched {
    /// The stored torrents found.
    ids: Vec<i64>,
    /// The highest torrent id read before they were found: the store puts
    /// aside every one stored after it. `None` when only `hashes` are put
    /// aside.
    after: Option<i64>,
    /// Torrents under these hashes, or a hash paired with one of them, are
    /// put aside too.
    hashes: Vec<[u8; 20]>,
}

impl Searched {
    /// The ids and the id they're read up to, as the store takes them.
    fn aside(&self) -> Option<(&[i64], i64)> {
        self.after.map(|after| (&self.ids[..], after))
    }
}

/// A key part: `bytes`, then its length, so parts can't run together.
fn key_part(key: &mut Vec<u8>, bytes: &[u8]) {
    key.extend_from_slice(bytes);
    key.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
}

/// The key part of your rule `r` as it stands.
fn rule_key(r: &RuleRow) -> Vec<u8> {
    let mut key = Vec::new();
    key_part(&mut key, &r.id.to_le_bytes());
    key_part(&mut key, r.query.as_bytes());
    key_part(&mut key, &[r.action, u8::from(r.enabled)]);
    key_part(&mut key, &r.shadow_until.unwrap_or(i64::MIN).to_le_bytes());
    key_part(
        &mut key,
        r.unless_query.as_deref().unwrap_or_default().as_bytes(),
    );
    key
}

/// Whether a change leaving your rule with `action`, on or off and in
/// shadow mode until `shadow_until`, puts its torrents aside: it hides or
/// holds back, is on, and isn't in shadow mode.
fn puts_aside(action: u8, enabled: bool, shadow_until: Option<i64>, now: i64) -> bool {
    matches!(
        Action::from_code(action),
        Some(Action::Hide | Action::Quarantine | Action::Drop)
    ) && enabled
        && !shadow_until.is_some_and(|t| t > now)
}

/// What your rule `r` puts aside at `now`, when it hides or holds back,
/// is on and isn't in shadow mode ([`puts_aside`]): what its query
/// matches.
fn rule_plan(r: &RuleRow, now: i64) -> Option<AsidePlan> {
    puts_aside(r.action, r.enabled, r.shadow_until, now).then(|| AsidePlan {
        key: rule_key(r),
        queries: vec![PlanQuery {
            parts: vec![r.query.clone()],
            rule: true,
        }],
        hashes: Vec::new(),
    })
}

/// What removing *Always allow* entry `id`, with query `q`, puts aside:
/// what its query matches.
fn allow_plan(id: i64, q: &str) -> AsidePlan {
    let mut key = Vec::new();
    key_part(&mut key, &id.to_le_bytes());
    key_part(&mut key, q.as_bytes());
    AsidePlan {
        key,
        queries: vec![PlanQuery {
            parts: vec![q.to_owned()],
            rule: false,
        }],
        hashes: Vec::new(),
    }
}

/// What removing exception `e` puts aside, when it's to one of your rules
/// (`rules`) that hides or holds back, is on and isn't in shadow mode:
/// - by torrent: those stored under its hashes;
/// - by query: what both its query and the rule's match;
/// - by keyword or payload signature: what the rule's own query matches.
fn exception_plan(
    e: &lodestar_store::ExceptionRow,
    rules: &[RuleRow],
    now: i64,
) -> Option<AsidePlan> {
    use lodestar_filter::load::{KIND_HASHES, KIND_QUERY};
    let id: i64 = e.rule.strip_prefix("U-")?.parse().ok()?;
    let rule = rules.iter().find(|r| r.id == id)?;
    if !puts_aside(rule.action, rule.enabled, rule.shadow_until, now) {
        return None;
    }
    let mut key = Vec::new();
    key_part(&mut key, &e.id.to_le_bytes());
    key_part(&mut key, e.rule.as_bytes());
    key_part(&mut key, &[e.kind]);
    key_part(&mut key, &e.value);
    key.extend(rule_key(rule));
    let (queries, hashes) = match e.kind {
        KIND_HASHES => (
            Vec::new(),
            e.value
                .chunks_exact(20)
                .map(|h| <[u8; 20]>::try_from(h).expect("20 bytes"))
                .collect(),
        ),
        KIND_QUERY => (
            vec![PlanQuery {
                parts: vec![
                    rule.query.clone(),
                    String::from_utf8_lossy(&e.value).into_owned(),
                ],
                rule: true,
            }],
            Vec::new(),
        ),
        _ => (
            vec![PlanQuery {
                parts: vec![rule.query.clone()],
                rule: true,
            }],
            Vec::new(),
        ),
    };
    Some(AsidePlan {
        key,
        queries,
        hashes,
    })
}

/// `node` as the filter reads it for the search index: each clause the
/// filter reads as never matching (swarm health, `seen:`, which a rule
/// sees as never scraped) never matches, so the index answers as the
/// filter does ([`never_scraped`]). Where `words` (a Neutralize entry is
/// on), with what it excludes left out ([`without_exclusions`]); where
/// `adult` (an Is adult rule is on, or a source is always adult), with
/// each part that reads the type matching everything ([`adult_as_any`]).
fn for_index(node: &Node, words: bool, adult: bool) -> Node {
    let node = never_scraped(node);
    let node = if words {
        without_exclusions(&node)
    } else {
        node
    };
    if adult { adult_as_any(&node) } else { node }
}

/// `node` with each clause on swarm health or `seen:` matching nothing,
/// as a filter rule reads them.
fn never_scraped(node: &Node) -> Node {
    use lodestar_search::query::{DateField, NumField};
    let never = || Node::Not {
        of: Box::new(Node::All),
    };
    match node {
        Node::Range {
            field: NumField::Seeders | NumField::Leechers | NumField::Trackers | NumField::Dht,
            ..
        } => never(),
        Node::Date {
            field: DateField::Seen,
            ..
        } => never(),
        Node::And { of } => Node::And {
            of: of.iter().map(never_scraped).collect(),
        },
        Node::Or { of } => Node::Or {
            of: of.iter().map(never_scraped).collect(),
        },
        Node::Not { of } => Node::Not {
            of: Box::new(never_scraped(of)),
        },
        Node::File { of } => Node::File {
            of: Box::new(never_scraped(of)),
        },
        n => n.clone(),
    }
}

/// `node` for the search index with each part that reads the junk score,
/// the torrent's size or the number of its files matching everything: a
/// rule reads detection's own score and the files themselves, which the
/// stored values can differ from. So does a part that excludes the largest
/// file: a rule reads none in a torrent that is only padding, the index a
/// size of 0. It matches wherever `node` does.
fn stored_as_any(node: &Node) -> Node {
    use lodestar_search::query::NumField;
    fn reads_stored(node: &Node) -> bool {
        match node {
            Node::Range { field, .. } => matches!(
                field,
                NumField::Junk | NumField::Size | NumField::Files | NumField::Largest
            ),
            Node::And { of } | Node::Or { of } => of.iter().any(reads_stored),
            Node::Not { of } => reads_stored(of),
            _ => false,
        }
    }
    match node {
        Node::Range {
            field: NumField::Junk | NumField::Size | NumField::Files,
            ..
        } => Node::All,
        Node::Not { of } if reads_stored(of) => Node::All,
        Node::And { of } => Node::And {
            of: of.iter().map(stored_as_any).collect(),
        },
        Node::Or { of } => Node::Or {
            of: of.iter().map(stored_as_any).collect(),
        },
        n => n.clone(),
    }
}

/// Whether what `node` matches in the search index can differ from what it
/// matches on detection's own reading for a torrent with claims: an
/// identification replaces the stored title's release (`year:`, `season:`,
/// `episode:` and the tags), and adds titles, which a part that excludes
/// words would read.
fn reads_claims(node: &Node) -> bool {
    use lodestar_search::query::NumField;
    match node {
        Node::Range { field, .. } => {
            matches!(field, NumField::Year | NumField::Season | NumField::Episode)
        }
        Node::Tag { .. } | Node::Flag { .. } | Node::Not { .. } => true,
        Node::And { of } | Node::Or { of } => of.iter().any(reads_claims),
        _ => false,
    }
}

/// `node` with each part it excludes left out: it matches wherever
/// `node` does, with any words taken away.
fn without_exclusions(node: &Node) -> Node {
    match node {
        Node::Not { .. } => Node::All,
        Node::And { of } => Node::And {
            of: of.iter().map(without_exclusions).collect(),
        },
        Node::Or { of } => Node::Or {
            of: of.iter().map(without_exclusions).collect(),
        },
        Node::File { of } => Node::File {
            of: Box::new(without_exclusions(of)),
        },
        n => n.clone(),
    }
}

/// `node` with each part that reads the type matching everything: a
/// clause that needs an adult torrent (`type:adult`, `adult:`), and any
/// excluded part that reads `type:` or `adult:`, since the filter reads
/// an adult torrent's type as adult. It matches wherever `node` does,
/// whatever type each torrent is stored with.
fn adult_as_any(node: &Node) -> Node {
    use lodestar_search::query::TagKey;
    match node {
        Node::Tag {
            key: TagKey::Adult, ..
        } => Node::All,
        Node::Tag {
            key: TagKey::Type,
            any,
        } if any.iter().any(|t| t == "adult") => Node::All,
        Node::Not { of } if of.mentions_tag(TagKey::Type) || of.mentions_tag(TagKey::Adult) => {
            Node::All
        }
        Node::And { of } => Node::And {
            of: of.iter().map(adult_as_any).collect(),
        },
        Node::Or { of } => Node::Or {
            of: of.iter().map(adult_as_any).collect(),
        },
        n => n.clone(),
    }
}

/// Which clauses [`Wider::of`] makes match everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wider {
    /// Those on the torrent's size or file count. `file:(size:…)` reads a
    /// file's size, and stays.
    sizes: bool,
    /// An excluded one on the size of its largest file: the index has a
    /// value for a torrent whose files are all padding, where the filter
    /// reads none.
    largest: bool,
}

impl Wider {
    const NONE: Wider = Wider {
        sizes: false,
        largest: false,
    };

    /// `node`, matching wherever it did and more: a clause matches
    /// everything, or nothing where it's excluded (`not`).
    fn of(self, node: &Node, not: bool) -> Node {
        use lodestar_search::query::NumField;
        let all = |of: &[Node]| of.iter().map(|n| self.of(n, not)).collect();
        match node {
            Node::Range { field, .. }
                if match field {
                    NumField::Size | NumField::Files => self.sizes,
                    NumField::Largest => self.largest && not,
                    _ => false,
                } =>
            {
                if not {
                    Node::Not {
                        of: Box::new(Node::All),
                    }
                } else {
                    Node::All
                }
            }
            Node::And { of } => Node::And { of: all(of) },
            Node::Or { of } => Node::Or { of: all(of) },
            Node::Not { of } => Node::Not {
                of: Box::new(self.of(of, !not)),
            },
            n => n.clone(),
        }
    }
}

/// `row` as Update rule `change` leaves it.
fn updated_rule(mut row: RuleRow, change: &Change, now: i64) -> ApiResult<RuleRow> {
    let Change::UpdateRule {
        query: q,
        action: act,
        enabled,
        unless,
        shadow_days,
        ..
    } = change
    else {
        return Ok(row);
    };
    if let Some(q) = q {
        row.query = query(q)?.to_query();
    }
    if let Some(a) = act {
        row.action = action(a)?.code();
    }
    if let Some(e) = enabled {
        row.enabled = *e;
    }
    if let Some(u) = unless {
        row.unless_query = if u.is_empty() {
            None
        } else {
            Some(query(u)?.to_query())
        };
    }
    if shadow_days.is_some() {
        row.shadow_until = days(*shadow_days, now);
    }
    Ok(row)
}
/// The `settings` key holding the re-queues not yet finished: a JSON list
/// of query texts, one per distinct query, written before the rule change
/// and removed once its marks are in.
const REQUEUE_PENDING: &str = "classify.requeue_pending";
/// Set (to `1`) past [`MAX_PENDING`] texts: a full re-mark of every stored
/// torrent, which covers the list. Its own key, so a binary that doesn't
/// know it leaves it alone, and the next start that does still runs it.
const REQUEUE_ALL: &str = "classify.requeue_all";
/// Distinct query texts pending at most. With search off nothing clears
/// them, so an admin changing many different rules would grow the list
/// without limit; past this it collapses into one full re-mark.
const MAX_PENDING: usize = 64;

/// What re-queues are pending.
#[derive(Debug, PartialEq)]
enum Pending {
    /// These query texts' matches.
    Texts(Vec<String>),
    /// Every stored torrent: the texts passed [`MAX_PENDING`].
    All,
}

fn pending_requeues(store: &Store) -> ApiResult<Pending> {
    if store.setting_text(REQUEUE_ALL).map_err(internal)?.is_some() {
        return Ok(Pending::All);
    }
    let text = store.setting_text(REQUEUE_PENDING).map_err(internal)?;
    // Unreadable (never written so): nothing can be recovered from it,
    // and it mustn't block rule changes, so it's started afresh.
    Ok(Pending::Texts(
        text.and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default(),
    ))
}

fn set_pending_requeues(store: &mut Store, pending: &Pending) -> ApiResult<()> {
    match pending {
        // Cleared: both keys, since a full re-mark covers the list too.
        Pending::Texts(list) if list.is_empty() => store
            .update_settings_text(&[], &[REQUEUE_PENDING, REQUEUE_ALL])
            .map_err(internal),
        Pending::Texts(list) => {
            let text = serde_json::to_string(list).map_err(internal)?;
            store
                .set_settings_text(&[(REQUEUE_PENDING, &text)])
                .map_err(internal)
        }
        Pending::All => store
            .update_settings_text(&[(REQUEUE_ALL, "1")], &[REQUEUE_PENDING])
            .map_err(internal),
    }
}

/// Records a re-queue of `query` as pending, before the rule change it
/// follows, so a stop anywhere after the change leaves it to redo. A query
/// already pending isn't added twice, so while there's no search index to
/// clear them the list holds one entry per query text; [`FiltersApi::requeue`] keeps an
/// entry a later rule change still needs. Past [`MAX_PENDING`] texts the
/// list becomes a full re-mark, which covers every query from then on.
/// `true` when it was added.
fn push_pending_requeue(store: &mut Store, query: &str) -> ApiResult<bool> {
    let Pending::Texts(mut list) = pending_requeues(store)? else {
        return Ok(false);
    };
    if list.iter().any(|q| q == query) {
        return Ok(false);
    }
    if list.len() >= MAX_PENDING {
        set_pending_requeues(store, &Pending::All)?;
        return Ok(true);
    }
    list.push(query.to_owned());
    set_pending_requeues(store, &Pending::Texts(list))?;
    Ok(true)
}

/// Clears one pending re-queue of `query` once its marks are in. A full
/// re-mark stays: one query's marks don't cover it.
fn drop_pending_requeue(store: &mut Store, query: &str) -> ApiResult<()> {
    let Pending::Texts(mut list) = pending_requeues(store)? else {
        return Ok(());
    };
    if let Some(i) = list.iter().position(|q| q == query) {
        list.remove(i);
        set_pending_requeues(store, &Pending::Texts(list))?;
    }
    Ok(())
}

/// The `settings` key holding the background sweep of torrents with
/// another reading ([`FiltersApi::sweep_readings`]) not yet finished:
/// `<run>:<after>`, the run it belongs to and the last id it reached.
const READINGS_SWEEP: &str = "classify.readings_sweep";
/// Stored torrent ids one step of the sweep covers, under one store lock.
#[cfg(not(test))]
const READINGS_CHUNK: i64 = 2_000;
#[cfg(test)]
const READINGS_CHUNK: i64 = 2;

/// The pending sweep's run and the last id it reached, if one is pending.
/// One that can't be read starts again from the first id.
fn readings_sweep(store: &Store) -> ApiResult<Option<(u64, i64)>> {
    let Some(text) = store.setting_text(READINGS_SWEEP).map_err(internal)? else {
        return Ok(None);
    };
    let parsed = text
        .split_once(':')
        .and_then(|(run, after)| Some((run.parse().ok()?, after.parse().ok()?)));
    Ok(Some(parsed.unwrap_or((0, 0))))
}

/// Records a sweep of every torrent with another reading, from the first
/// id, as a new run: one already going starts again.
fn push_readings_sweep(store: &mut Store) -> ApiResult<()> {
    let run = readings_sweep(store)?.map_or(0, |(run, _)| run.wrapping_add(1));
    store
        .set_settings_text(&[(READINGS_SWEEP, &format!("{run}:0"))])
        .map_err(internal)
}

/// A re-queue stopped by the server's shutdown.
fn stopping() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "server_stopping",
        "Lodestar is stopping. The change is saved, and its torrents are queued again at the next start.",
    )
}

/// A classification rule's query: it decides the type, so it can't test
/// the type itself (the index already holds corrected types).
fn class_query(text: &str) -> ApiResult<Node> {
    let node = query(text).map_err(|e| e.field("query"))?;
    if matches!(node, Node::All) {
        return Err(bad(
            "class_rule_needs_query",
            "A classification rule needs a query.",
        )
        .field("query"));
    }
    use lodestar_search::query::TagKey;
    if node.mentions_tag(TagKey::Type) || node.mentions_tag(TagKey::Adult) {
        return Err(bad(
            "class_rule_tests_type",
            "A classification rule decides the type, so its query can't test type: or adult:.",
        )
        .field("query"));
    }
    Ok(node)
}

impl FiltersApi {
    /// The core rules' hashed examples, run against the rules as they are
    /// (§20.8): how many each has and how many it still catches; and the
    /// pack corpora, each rule on its own (RP-1, RP-3).
    pub fn fixtures(&self) -> ApiResult<Fixtures> {
        let engine = self.engine.current();
        let store = self.store();
        let mut out = Vec::new();
        for r in CoreRule::ALL {
            let (mut must, mut must_not, mut failing) = (0, 0, 0);
            for (_, must_match, tokens) in store.fixtures(r.id()).map_err(internal)? {
                let Some(f) = Fixture::decode(&tokens) else {
                    lodestar_log::log_event!(
                        crate::log_events::FILTERS_FIXTURE_UNREADABLE,
                        rule = r.id()
                    );
                    continue;
                };
                let caught = engine.core.fixture_hits(&f).iter().any(|h| h.rule == r);
                if must_match {
                    must += 1;
                } else {
                    must_not += 1;
                }
                if caught != must_match {
                    failing += 1;
                }
            }
            out.push(FixtureCounts {
                failing,
                must_match: must,
                must_not_match: must_not,
                rule: r.id().to_string(),
            });
        }
        drop(store);
        Ok(Fixtures {
            core: out,
            packs: packs::corpus(&engine.manifest),
        })
    }

    /// Applies a classification correction (§20.9) and classifies the
    /// torrent again with it, so search sees it at the next index commit.
    pub fn correct(&self, body: &CorrectBody) -> ApiResult<CorrectResponse> {
        let hash = hex20(&body.hash)?;
        let mut store = self.store();
        let id = store
            .find(&lodestar_metainfo::InfoHash(hash))
            .map_err(internal)?
            .ok_or_else(|| not_found("torrent_not_found", "There's no torrent with that hash."))?;
        // One the store doesn't serve (waiting to be judged) is no torrent
        // here: nothing is written for it.
        if store.torrent(id).map_err(internal)?.is_none() {
            return Err(not_found(
                "torrent_not_found",
                "There's no torrent with that hash.",
            ));
        }
        let fix = lodestar_classify::Correction {
            adult: body.adult,
            not_junk: body.not_junk,
        };
        let stored = lodestar_store::ClassCorrection {
            adult: fix.adult,
            not_junk: fix.not_junk,
        };
        if !store.set_correction(id, stored).map_err(internal)? {
            return Err(not_found(
                "torrent_not_found",
                "There's no torrent with that hash.",
            ));
        }
        let (Some(row), Some(tree)) = (
            store.torrent(id).map_err(internal)?,
            store.files(id).map_err(internal)?,
        ) else {
            return Err(not_found(
                "torrent_not_found",
                "There's no torrent with that hash.",
            ));
        };
        let was_adult = store.content_type(id).map_err(internal)?
            == Some(lodestar_classify::ContentType::Adult.code());
        // An always-adult source among its finders: classified Is adult,
        // as the pipeline does, unless you said Not adult. Clearing a
        // correction or setting only Not junk never un-adults it. Only the
        // classification uses it: the stored correction is yours alone.
        let fix = lodestar_filter::reclassify::source_adult(fix, row.sources, self.adult_sources);
        let files = lodestar_classify::file_infos(
            &tree.files,
            tree.encoding,
            lodestar_store::hold_sig::layout(row.piece_len, row.flags),
        );
        // Under the lock, the generation can't move between reading it and
        // the write; the check still guards the order (§20.9).
        let generation = store.class_gen().map_err(internal)?;
        let engine = self.engine.current();
        let now = crate::unix_now();
        // Becoming adult, it's judged as adult too, as at ingest (§20.9).
        // Judged in each of its readings, as at ingest.
        let legacy = store.legacy_encoding(id, tree.encoding).map_err(internal)?;
        let other = lodestar_filter::readings::Other::of(&row.name, &files, legacy);
        // An always-adult source's find is judged as adult whatever your
        // correction says: the correction changes the classification only.
        let source_adult =
            lodestar_filter::reclassify::from_source(row.sources, self.adult_sources);
        let r = lodestar_filter::reclassify::reclassify_row_views(
            &row,
            &files,
            &other,
            fix,
            source_adult,
            was_adult,
            Some(&engine),
            now,
        );
        let refilings = r.refilings(&row, self.sealer.as_deref());
        let refiled: Vec<_> = refilings
            .iter()
            .map(|f| f.refiled(now, now + self.quarantine_secs))
            .collect();
        // Marked before the commit, so intake refuses them from before the
        // store holds them; settled against the store after it, whether it
        // held them, refused or failed (`2026-10-31-B-held-precommit.md`).
        // A failed settle holds them all: over-strict, never loose.
        let holding: Vec<[u8; 20]> = refilings
            .iter()
            .filter(|f| f.held.is_some())
            .flat_map(|f| f.hashes.iter().copied())
            .collect();
        let pending = self.held.pend(&holding);
        #[cfg(test)]
        if let Some(f) = tests::CORRECT_MARKED.get() {
            f(&store, &self.held, &holding);
        }
        let written = store.set_enrichments_at(generation, &[(id, r.enriched)], &refiled);
        let settled = pending.settle(|hs| store.held_among(hs));
        let written = written.map_err(internal)?;
        if written.is_none() {
            store.mark_unenriched(&[id]).map_err(internal)?;
            self.reenrich.store(true, Ordering::Release);
        }
        settled.map_err(internal)?;
        let held_by = refilings
            .into_iter()
            .find(|f| written.is_some() && f.held.is_some())
            .map(|f| f.rule);
        let c = r.class;
        Ok(CorrectResponse {
            adult_kind: c.adult_kind.map(|k| k.as_str().to_string()),
            held_by,
            junk: c.junk.score,
            content_type: c.content_type.as_str().to_string(),
        })
    }

    /// Your classification rules and how detection compares with your
    /// per-torrent corrections (§20.9): each correction is a fixture for
    /// adult detection, and the ones detection gets wrong are listed (up to
    /// 50) so a rule can cover their kind.
    pub fn classes(&self) -> ApiResult<Classes> {
        let rules = self.store().class_rules().map_err(internal)?;
        let (mut checked, mut disagree, mut seen) = (0, 0, 0);
        let mut wrong = Vec::new();
        let mut after = 0;
        while seen < MAX_CORRECTIONS {
            // A chunk read under the lock, classified outside it.
            let chunk = {
                let mut store = self.store();
                let page = store
                    .corrections_after(after, CORRECTIONS_CHUNK.min(MAX_CORRECTIONS - seen))
                    .map_err(internal)?;
                let mut rows = Vec::with_capacity(page.len());
                for (id, c) in &page {
                    let Some(adult) = c.adult else { continue };
                    if let (Some(row), Some(tree)) = (
                        store.torrent(*id).map_err(internal)?,
                        store.files(*id).map_err(internal)?,
                    ) {
                        rows.push((adult, row, tree));
                    }
                }
                (page.len(), page.last().map(|p| p.0), rows)
            };
            let (n, last, rows) = chunk;
            seen += n;
            for (adult, row, tree) in rows {
                let files = lodestar_classify::file_infos(
                    &tree.files,
                    tree.encoding,
                    lodestar_store::hold_sig::layout(row.piece_len, row.flags),
                );
                let detected = lodestar_classify::classify(&row.name, &files).content_type
                    == ContentType::Adult;
                checked += 1;
                if detected != adult {
                    disagree += 1;
                    if wrong.len() < 50 {
                        wrong.push(DetectionExample {
                            adult,
                            hash: hex(&row.info_hash.0),
                        });
                    }
                }
            }
            match last {
                Some(id) if n == CORRECTIONS_CHUNK => after = id,
                _ => break,
            }
        }
        Ok(Classes {
            corrections: seen,
            detection: Detection {
                checked,
                disagree,
                examples: wrong,
            },
            rules: rules
                .into_iter()
                .map(|(id, query, adult)| ClassRule {
                    adult,
                    id,
                    query: listed(&query),
                })
                .collect(),
        })
    }

    /// Adds a classification rule and queues the stored torrents it
    /// matches for classifying again.
    pub fn add_class_rule(&self, body: &ClassRuleBody, now: i64) -> ApiResult<ClassRuleAdded> {
        let node = class_query(&body.query)?;
        let text = node.to_query();
        let id = {
            let mut store = self.store();
            if store.class_rules().map_err(internal)?.len() >= MAX_CLASS_RULES {
                return Err(ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "too_many_class_rules",
                    format!(
                        "There are already {MAX_CLASS_RULES} classification rules: remove one, \
                         or widen one to cover more torrents."
                    ),
                ));
            }
            push_pending_requeue(&mut store, &text)?;
            if body.adult {
                push_readings_sweep(&mut store)?;
            }
            let id = store.add_class_rule(&text, body.adult).map_err(internal)?;
            self.rules_changed(&mut store)?;
            id
        };
        let queued = self.requeue(&node, &text, now)?;
        Ok(ClassRuleAdded {
            id,
            queued,
            truncated: false,
        })
    }

    /// Removes a classification rule; the torrents it matched are
    /// classified again without it.
    pub fn remove_class_rule(&self, id: i64, now: i64) -> ApiResult<ClassRuleRemoved> {
        let mut store = self.store();
        let missing = || {
            not_found(
                "class_rule_not_found",
                "There's no such classification rule.",
            )
        };
        // Pending before the removal, as for an added rule.
        let rules = store.class_rules().map_err(internal)?;
        let (q, adult) = rules
            .into_iter()
            .find(|r| r.0 == id)
            .map(|r| (r.1, r.2))
            .ok_or_else(missing)?;
        let added = push_pending_requeue(&mut store, &q)?;
        if !adult {
            push_readings_sweep(&mut store)?;
        }
        let Some(q) = store.remove_class_rule(id).map_err(internal)? else {
            // Only its own entry: one already there is another change's.
            // If its push collapsed the list to a full re-mark, that stays:
            // deliberately conservative, since the drop never clears it.
            if added {
                drop_pending_requeue(&mut store, &q)?;
            }
            return Err(missing());
        };
        // An unreadable Not adult rule was skipped while loaded, so it
        // marked nothing: nothing to classify again.
        if !adult && !stored_rule_reads(&q) {
            drop_pending_requeue(&mut store, &q)?;
            self.rules_changed(&mut store)?;
            return Ok(ClassRuleRemoved {
                queued: None,
                truncated: false,
            });
        }
        self.rules_changed(&mut store)?;
        drop(store);
        let queued = self.requeue_text(&q, now)?;
        Ok(ClassRuleRemoved {
            queued,
            truncated: false,
        })
    }

    /// After a classification-rule change: the engine first, then a new
    /// generation (§20.9). Any enrichment that sees the new generation then
    /// also sees the new rules; anything made under the old ones is either
    /// refused at its write or covered by [`FiltersApi::requeue`].
    fn rules_changed(&self, store: &mut Store) -> ApiResult<()> {
        self.reload(store)?;
        store.bump_class_gen().map_err(internal)?;
        // A pass even without a search index: torrents a rejected batch
        // left marked are picked up.
        self.reenrich.store(true, Ordering::Release);
        Ok(())
    }

    /// Marks the stored torrents `node` matches for background enrichment,
    /// plus every torrent the index hasn't caught up with
    /// ([`FiltersApi::requeue_marks`]), and starts a pass.
    /// The search runs without the store lock, and marks go in chunks.
    /// `None` without a search index: nothing is marked now, and the entry
    /// stays for the first start with search on.
    ///
    /// `text` is the pending entry it clears once done: only when a search
    /// index did the marking, and no rule change came after the marking
    /// began (the entries are deduped, so a later change of the same query
    /// may share this one). Without an index it stays, and the first start
    /// with search on does it. Only the server's shutdown stops it
    /// (`server_stopping`); stopped or failed, the entry stays, and
    /// [`FiltersApi::resume_requeues`] redoes it at the next start. Marking
    /// again is harmless: it only queues a torrent for one more enrichment.
    fn requeue(&self, node: &Node, text: &str, now: i64) -> ApiResult<Option<usize>> {
        // Every rule change up to this generation is in force before the
        // search starts, so these marks cover them all.
        let generation = self.store().class_gen().map_err(internal)?;
        let marked = self.requeue_marks(node, now)?;
        if marked.is_some() {
            let mut store = self.store();
            if store.class_gen().map_err(internal)? == generation {
                drop_pending_requeue(&mut store, text)?;
            }
        }
        Ok(marked)
    }

    /// [`FiltersApi::requeue`] for a stored query text; one that no longer
    /// parses re-queues everything.
    fn requeue_text(&self, text: &str, now: i64) -> ApiResult<Option<usize>> {
        #[cfg(test)]
        if tests::FAIL_REQUEUE.with(|f| f.borrow().as_deref() == Some(text)) {
            return Err(internal("injected"));
        }
        // A rule that didn't parse matched everything while it was loaded
        // (an Is adult one, lodestar_filter::load): everything is
        // classified again.
        let node = lodestar_filter::load::rule_query(text).unwrap_or(Node::All);
        self.requeue(&node, text, now)
    }

    /// What `change` puts aside to be judged at once (§20.3), worked out
    /// from `store`: `None` for any other change, or one that puts nothing
    /// aside.
    /// - **Your rule, added or changed,** when it hides or holds back, is
    ///   on and isn't in shadow mode: its query, its `unless` aside, so
    ///   never fewer than it acts on.
    /// - **Taking out an exception to such a rule** ([`exception_plan`]).
    /// - **Taking out an *Always allow* entry:** its query.
    /// - **Undo:** what the rule set it goes back to acts on that the
    ///   current one doesn't, among your rules, exceptions to them and
    ///   *Always allow*: each rule it brings back, or changes into one, as
    ///   above, and each exception and entry it drops, as above.
    fn aside_plan(&self, store: &Store, change: &Change, now: i64) -> ApiResult<Option<AsidePlan>> {
        let rule_plan = |r: &RuleRow| rule_plan(r, now);
        Ok(match change {
            Change::AddRule {
                query: q,
                action: act,
                shadow_days,
                ..
            } => rule_plan(&RuleRow {
                id: 0,
                query: query(q)?.to_query(),
                action: action(act)?.code(),
                enabled: true,
                shadow_until: days(*shadow_days, now),
                unless_query: None,
            }),
            Change::UpdateRule { id, .. } => {
                let set = store.rule_set().map_err(internal)?;
                match set.rules.into_iter().find(|r| r.id == *id) {
                    Some(row) => rule_plan(&updated_rule(row, change, now)?),
                    None => None,
                }
            }
            Change::RemoveAllow { id } => {
                let set = store.rule_set().map_err(internal)?;
                set.allow
                    .iter()
                    .find(|(a, _)| a == id)
                    .map(|(a, q)| allow_plan(*a, q))
            }
            Change::RemoveException { id } => {
                let set = store.rule_set().map_err(internal)?;
                set.exceptions
                    .iter()
                    .find(|e| e.id == *id)
                    .and_then(|e| exception_plan(e, &set.rules, now))
            }
            Change::Undo => {
                let Some(data) = store.previous().map_err(internal)? else {
                    return Ok(None);
                };
                let Ok(Previous { set, .. }) = Previous::parse(&data) else {
                    return Ok(None);
                };
                let current = store.rule_set().map_err(internal)?;
                let mut plan = AsidePlan {
                    key: Vec::new(),
                    queries: Vec::new(),
                    hashes: Vec::new(),
                };
                for r in &set.rules {
                    if !current.rules.iter().any(|c| rule_key(c) == rule_key(r))
                        && let Some(p) = rule_plan(r)
                    {
                        plan.join(p);
                    }
                }
                for e in &current.exceptions {
                    let kept = set
                        .exceptions
                        .iter()
                        .any(|p| p.rule == e.rule && p.kind == e.kind && p.value == e.value);
                    if !kept && let Some(p) = exception_plan(e, &set.rules, now) {
                        plan.join(p);
                    }
                }
                for (a, q) in &current.allow {
                    if !set.allow.iter().any(|(_, p)| p == q) {
                        plan.join(allow_plan(*a, q));
                    }
                }
                // Keyed by both sets: the one it goes back to, and the
                // current one.
                key_part(&mut plan.key, &data);
                key_part(&mut plan.key, &self.previous_data(store)?);
                (!plan.queries.is_empty() || !plan.hashes.is_empty()).then_some(plan)
            }
            _ => None,
        })
    }

    /// What a report or confirmation of `hashes` puts aside, found before
    /// the store lock: the payload signatures it would add as CS-8a keys
    /// ([`Store::cs_sigs_for`]), the stored torrents the search index
    /// holds under them, the id the index has read up to, past which the
    /// store puts aside every torrent, and the re-index it has read up to,
    /// past which the store puts aside every torrent whose re-index is
    /// logged. Matches are found by the indexed signature; others are
    /// judged by the core re-judge. `None` when it adds none, or with no
    /// index, an index whose documents don't all carry their signature
    /// yet, a read that fails, or more than [`lodestar_store::MAX_ASIDE`]:
    /// the store sets the core gate if the change adds a key.
    fn sig_aside(
        &self,
        hashes: &[[u8; 20]],
        now: i64,
        pin: &mut PinGuard<'_>,
    ) -> Option<lodestar_store::SigAside> {
        let cap = lodestar_store::MAX_ASIDE;
        let sigs = self.store().cs_sigs_for(hashes).ok()?;
        if sigs.is_empty() {
            return None;
        }
        let index = self.index.as_ref()?.index();
        // A field some documents lack yet (a backfill, or an older index
        // serving) can't say which torrents have a signature.
        if ["payload_sig", "payload_sig_flags"]
            .iter()
            .any(|f| index.availability(f) != lodestar_search::Availability::Ready)
            || index.resyncing()
        {
            return None;
        }
        // One change searches at a time, as `run_plan`'s do.
        let _searching = self
            .jobs
            .searching
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // First the log is held from where the prune has taken it to,
        // until the change commits: its transaction reads it. Without the
        // record, the store gates if the log moves past the search.
        pin.key = self.store().pin_aside().ok();
        // The lower of the two indexes' watermarks, as `aside_for` reads.
        let after = index.watermark().ok()?.min(index.files_watermark().ok()?);
        // Read before the refresh, as `aside_for` reads it: what it names
        // is searchable once the handle is refreshed (`reindex_watermark`).
        let reindexed = index.reindex_watermark().ok()?;
        index.refresh().ok()?;
        if index.resyncing() {
            return None;
        }
        let mut ids: Vec<i64> = Vec::new();
        for &sig in &sigs {
            let node = Node::Sig {
                sig: lodestar_search::query::sig_hex(sig),
            };
            let compiled = index.query_cancelled(&node, now, 0, &self.shutdown).ok()?;
            let (hits, truncated) = index.matching_ids(&compiled, cap).ok()?;
            if truncated {
                return None;
            }
            ids.extend(hits.into_iter().map(|id| id as i64));
            if ids.len() > cap {
                return None;
            }
        }
        ids.sort_unstable();
        ids.dedup();
        Some(lodestar_store::SigAside {
            sigs,
            ids,
            after,
            reindexed,
            pin: pin.key.clone(),
        })
    }

    /// What's found for `plan` before the store lock: the matches of its
    /// queries ([`FiltersApi::aside_for`]) and its hashes. Without matches
    /// (no index, a query that doesn't parse or run there, a read that
    /// fails, or more than [`lodestar_store::MAX_ASIDE`]), only the hashes:
    /// the queries' torrents are judged by the re-judge of every stored
    /// torrent.
    fn run_plan(&self, plan: &AsidePlan, now: i64) -> Searched {
        // A query of yours that won't read holds every torrent back: the
        // re-judge of every stored torrent judges them, and the search
        // finds nothing. Any other query that won't read matches nothing
        // in the filter: it's left out, and the rest are searched for.
        let mut nodes: Vec<Node> = Vec::new();
        let mut fails_closed = false;
        for q in &plan.queries {
            let read: Vec<Option<Node>> = q
                .parts
                .iter()
                .map(|p| lodestar_filter::load::rule_query(p))
                .collect();
            if q.rule && read.first().is_some_and(Option::is_none) {
                fails_closed = true;
            }
            if let Some(mut of) = read.into_iter().collect::<Option<Vec<Node>>>() {
                nodes.push(match of.len() {
                    1 => of.pop().expect("one part"),
                    _ => Node::And { of },
                });
            }
        }
        if fails_closed {
            nodes.clear();
        }
        let found = if nodes.is_empty() {
            None
        } else {
            // One change searches at a time: each reads the stored
            // torrents past the index's watermark.
            let _searching = self
                .jobs
                .searching
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.aside_for(&nodes, now)
        };
        let (ids, after) = found.map_or((Vec::new(), None), |(ids, after)| (ids, Some(after)));
        Searched {
            ids,
            after,
            hashes: plan.hashes.clone(),
        }
    }

    /// The stored torrents a filter change that acts on what `nodes`
    /// match puts aside, and the id they're read up to:
    /// - those the search index finds for any of `nodes`;
    /// - those stored after the index's watermark (the lower of the two
    ///   indexes'; with no index, every one), those whose re-index is
    ///   pending, and those you corrected, up to the highest id read
    ///   before them, that the filter matches with any of `nodes` when
    ///   each is read from the store ([`FiltersApi::pre_scan`]);
    /// - and, in the change's transaction, every one stored after that id.
    ///
    /// The index is searched with each query as the filter reads it
    /// ([`for_index`]): a Neutralize entry takes words away, an Is adult
    /// rule or an always-adult source reads a torrent as adult whatever
    /// type it's stored with, and a rule reads swarm health as never
    /// scraped. An excluded `largest:` matches everything, and so does a
    /// clause on the size or the file count while an index without the
    /// filter's own serves (one from before v10, during the rebuild)
    /// ([`Wider`]). More is then put aside than the queries match; where
    /// that's too many, the index is searched with the queries as they are.
    ///
    /// The search runs, and the stored torrents are read, before the
    /// change takes the store lock. `None` when a node can't run in the
    /// index, the store fails, or more than [`lodestar_store::MAX_ASIDE`]
    /// would be put aside, all of `nodes` together: the re-judge of every
    /// stored torrent judges them.
    fn aside_for(&self, nodes: &[Node], now: i64) -> Option<(Vec<i64>, i64)> {
        let older = self
            .index
            .as_ref()
            .is_some_and(|h| !h.index().reads_rule_sizes());
        // The widest first, each only where it changes a query.
        for wider in [
            Wider {
                sizes: older,
                largest: true,
            },
            Wider {
                sizes: older,
                largest: false,
            },
        ] {
            if nodes.iter().any(|n| wider.of(n, false) != *n) {
                let wide = self.aside_in(nodes, now, wider);
                if wide.is_some() {
                    return wide;
                }
            }
        }
        self.aside_in(nodes, now, Wider::NONE)
    }

    /// [`FiltersApi::aside_for`], the index searched as `wider` says.
    fn aside_in(&self, nodes: &[Node], now: i64, wider: Wider) -> Option<(Vec<i64>, i64)> {
        let cap = lodestar_store::MAX_ASIDE;
        let engine = self.engine.current();
        let mut ids: Vec<i64> = Vec::new();
        let mut watermark = 0;
        let mut reindexed = None;
        if let Some(index) = self.index.as_ref().map(|h| h.index()) {
            // An index catching up with the store may not match a row.
            if index.resyncing() {
                return None;
            }
            // The lower of the two indexes' watermarks: a torrent whose
            // files the file index hasn't reached is read with those past
            // it.
            watermark = index.watermark().ok()?.min(index.files_watermark().ok()?);
            reindexed = Some(index.reindex_watermark().ok()?);
            index.refresh().ok()?;
            if index.resyncing() {
                return None;
            }
            let widen = engine.neutralizes();
            let adult = engine.reads_adult() || self.adult_sources != 0;
            for node in nodes {
                let node = wider.of(&for_index(node, widen, adult), false);
                let compiled = index.query_rule(&node, now, &self.shutdown).ok()?;
                let (hits, truncated) = index.matching_ids(&compiled, cap).ok()?;
                if truncated {
                    return None;
                }
                ids.extend(hits.into_iter().map(|id| id as i64));
                ids.sort_unstable();
                ids.dedup();
                if ids.len() > cap {
                    return None;
                }
            }
        }
        // The highest id first: what's stored after it is put aside in the
        // change's own transaction. Enough ids are read past the watermark
        // that one more than the bound allows is among them when there are
        // more.
        let (through, past) = {
            let store = self.store();
            let through = store.max_id().ok()?;
            let found_past = ids.iter().filter(|id| **id > watermark).count();
            let limit = cap
                .saturating_sub(ids.len())
                .saturating_add(found_past)
                .saturating_add(1);
            let mut past: Vec<i64> = store
                .ids_after(watermark, limit)
                .ok()?
                .into_iter()
                .filter(|id| *id <= through)
                .collect();
            // At or under the watermark, the index reads a torrent as it
            // was stored when indexed, and with your corrections: those
            // whose re-index is pending, and those you corrected, are read
            // too.
            if let Some(seq) = reindexed {
                let pending = store.reindex_after(seq, cap.saturating_add(1)).ok()?;
                // Read after the entries: an entry the prune took before
                // the read is a torrent changed since the index, unread.
                if store.reindex_pruned_through().ok()? > seq {
                    return None;
                }
                if pending.len() > cap {
                    return None;
                }
                past.extend(pending.into_iter().map(|(_, id)| id));
            }
            let corrected = store.corrections(cap.saturating_add(1)).ok()?;
            if corrected.len() > cap {
                return None;
            }
            past.extend(corrected.into_iter().map(|(id, _)| id));
            past.retain(|id| *id <= through && ids.binary_search(id).is_err());
            past.sort_unstable();
            past.dedup();
            (through, past)
        };
        if ids.len() + past.len() > cap {
            return None;
        }
        ids.extend(self.pre_scan(&engine, nodes, &past, now)?);
        Some((ids, through))
    }

    /// Those of stored torrents `ids` that the filter matches with any of
    /// `nodes`, each read from the store as the re-judge of every stored
    /// torrent reads it: its name, files, facts and hashes (its own, and
    /// those paired with them), in each of its views, classified with
    /// your Not junk correction, and read as Adult too where your Is adult
    /// correction or an always-adult source makes it adult
    /// ([`lodestar_filter::Engine::user_queries_match`]). One that won't
    /// read, or is too large to judge or to read in another view, is
    /// kept: it's put aside.
    /// Read at most [`PRE_SCAN_CHUNK`] torrents and [`PRE_SCAN_BYTES`] of
    /// paths per store lock, and matched after it's released. `None` when
    /// the store fails.
    fn pre_scan(
        &self,
        engine: &lodestar_filter::Engine,
        nodes: &[Node],
        ids: &[i64],
        now: i64,
    ) -> Option<Vec<i64>> {
        struct Read {
            row: lodestar_store::TorrentRow,
            tree: lodestar_store::FileTree,
            hashes: Vec<[u8; 20]>,
            legacy: Option<lodestar_metainfo::TextEncoding>,
            correction: lodestar_classify::Correction,
        }
        let mut out = Vec::new();
        let mut next = 0;
        while next < ids.len() {
            let mut rows: Vec<(i64, Option<Read>)> = Vec::new();
            {
                let mut store = self.store();
                let mut bytes = 0u64;
                while next < ids.len() && rows.len() < PRE_SCAN_CHUNK && bytes < PRE_SCAN_BYTES {
                    let id = ids[next];
                    next += 1;
                    let row = match store.torrent_any(id) {
                        Ok(Some(row)) => row,
                        // Gone since: nothing to put aside.
                        Ok(None) => continue,
                        Err(_) => {
                            rows.push((id, None));
                            continue;
                        }
                    };
                    let read = (|| -> lodestar_store::Result<Option<Read>> {
                        let Some(tree) = store.files_bounded(id, &PRE_SCAN_FILES)? else {
                            return Ok(None);
                        };
                        let mut hashes: Vec<[u8; 20]> = std::iter::once(row.info_hash.0)
                            .chain(row.info_hash_v2.map(|h| h.truncated().0))
                            .collect();
                        hashes.dedup();
                        let partners = store.swarm_partners(&hashes)?;
                        hashes.extend(partners);
                        let legacy = store.legacy_encoding(id, tree.encoding)?;
                        let correction = store
                            .correction(id)?
                            .map(|c| lodestar_classify::Correction {
                                adult: c.adult,
                                not_junk: c.not_junk,
                            })
                            .unwrap_or_default();
                        Ok(Some(Read {
                            row,
                            tree,
                            hashes,
                            legacy,
                            correction,
                        }))
                    })();
                    let read = read.ok().flatten();
                    bytes = bytes.saturating_add(read.as_ref().map_or(0, |r| {
                        r.tree
                            .files
                            .iter()
                            .flat_map(|f| &f.path)
                            .map(|s| s.len() as u64)
                            .sum()
                    }));
                    rows.push((id, read));
                }
            }
            for (id, read) in rows {
                let Some(Read {
                    row,
                    tree,
                    hashes,
                    legacy,
                    correction,
                }) = read
                else {
                    out.push(id);
                    continue;
                };
                let files = lodestar_classify::file_infos(
                    &tree.files,
                    tree.encoding,
                    lodestar_store::hold_sig::layout(row.piece_len, row.flags),
                );
                let class = lodestar_classify::classify_corrected(
                    &row.name,
                    &files,
                    lodestar_classify::Correction {
                        adult: None,
                        not_junk: correction.not_junk,
                    },
                );
                let also_adult = correction.adult == Some(true)
                    || lodestar_filter::reclassify::from_source(row.sources, self.adult_sources);
                let facts = lodestar_filter::Facts {
                    class: &class,
                    size: row.size,
                    piece_len: row.piece_len,
                    flags: row.flags,
                    discovered_at: row.discovered_at,
                    now,
                };
                let item = lodestar_filter::Item {
                    hashes: &hashes,
                    name: &row.name,
                    files: &files,
                    content_type: class.content_type,
                };
                let matches = |item: &lodestar_filter::Item<'_>| {
                    engine.user_queries_match(item, Some(&facts), also_adult, nodes, now)
                };
                let mut hit = matches(&item);
                if !hit {
                    let other = lodestar_filter::readings::Other::of(&row.name, &files, legacy);
                    let read = other.each_view(|name, files| {
                        hit = hit
                            || matches(&lodestar_filter::Item {
                                name,
                                files,
                                ..item
                            });
                    });
                    hit |= read.is_err();
                }
                if hit {
                    out.push(id);
                }
            }
        }
        Some(out)
    }

    /// The marks of [`FiltersApi::requeue`]: every stored torrent `node`
    /// may match, however far the index is behind the store.
    /// - Those the index finds, searched with the query as the filter reads
    ///   it ([`for_index`]).
    /// - Those with claims, when the query reads what a claim can change in
    ///   the index ([`reads_claims`]): a rule reads detection's own.
    /// - Those stored after the lower of the two indexes' watermarks,
    ///   those whose re-index is pending, and those put aside until the
    ///   filter judges them: the index doesn't have them, or has them as
    ///   they were.
    /// - Every one ([`FiltersApi::mark_all`]) while the index is catching up
    ///   with the store, when the log no longer holds every change since
    ///   the index's last, or when more than [`MAX_REQUEUE`] match.
    fn requeue_marks(&self, node: &Node, now: i64) -> ApiResult<Option<usize>> {
        let Some(index) = self.index.as_ref().map(|h| h.index()) else {
            return Ok(None);
        };
        let Some((ids, watermark)) = self.requeue_ids(&index, node, now)? else {
            return self.mark_all().map(Some);
        };
        let mut n = 0;
        for chunk in ids.chunks(lodestar_store::MARK_CHUNK) {
            self.running()?;
            n += self.store().mark_unenriched(chunk).map_err(internal)?;
        }
        n += self.mark_after(watermark)?;
        self.reenrich.store(true, Ordering::Release);
        Ok(Some(n))
    }

    /// The stored torrents up to the index's watermark that
    /// [`FiltersApi::requeue_marks`] marks one by one, and that watermark;
    /// `None` when it marks every one.
    fn requeue_ids(
        &self,
        index: &lodestar_search::SearchIndex,
        node: &Node,
        now: i64,
    ) -> ApiResult<Option<(Vec<i64>, i64)>> {
        self.running()?;
        if index.resyncing() {
            return Ok(None);
        }
        // The log is held from where the prune has taken it to until it's
        // read below. Without the record, a prune in between shows in
        // `reindex_pruned_through`.
        let mut pin = PinGuard {
            api: self,
            key: None,
        };
        pin.key = self.store().pin_aside().ok();
        // The watermarks before the refresh and the search: what's past
        // them may not be searchable yet, so it's all marked.
        let watermark = index
            .watermark()
            .map_err(internal)?
            .min(index.files_watermark().map_err(internal)?);
        let reindexed = index.reindex_watermark().map_err(internal)?;
        index.refresh().map_err(internal)?;
        if index.resyncing() {
            return Ok(None);
        }
        let claimed = reads_claims(node);
        let node = {
            let engine = self.engine.current();
            let adult = engine.reads_adult() || self.adult_sources != 0;
            stored_as_any(&for_index(node, engine.neutralizes(), adult))
        };
        let compiled = index
            .query_cancelled(&node, now, 0, &self.shutdown)
            .map_err(|e| match e {
                lodestar_search::Error::Cancelled | lodestar_search::Error::OutOfTime => stopping(),
                e => internal(e),
            })?;
        self.running()?;
        let (ids, truncated) = index
            .matching_ids(&compiled, max_requeue())
            .map_err(internal)?;
        if truncated {
            return Ok(None);
        }
        #[cfg(test)]
        if let Some(hook) = tests::SEARCHED.with(std::cell::Cell::take) {
            hook(self);
        }
        let mut ids: Vec<i64> = ids
            .into_iter()
            .map(|id| id as i64)
            .filter(|id| *id <= watermark)
            .collect();
        let mut after = if claimed { 0 } else { watermark };
        while after < watermark {
            self.running()?;
            let page = self
                .store()
                .claimed_after(after, lodestar_store::MARK_CHUNK)
                .map_err(internal)?;
            let Some(&last) = page.last() else {
                break;
            };
            after = last;
            ids.extend(page.into_iter().filter(|id| *id <= watermark));
            if ids.len() > max_requeue() {
                return Ok(None);
            }
        }
        // Those put aside until the filter judges them, which the index
        // leaves out. Read after the search and before the log: one judged
        // since the search is in the log.
        let mut after = 0;
        while after < watermark {
            self.running()?;
            let page = self
                .store()
                .list_pending_after(after, lodestar_store::MARK_CHUNK)
                .map_err(internal)?;
            let Some(&last) = page.last() else {
                break;
            };
            after = last;
            ids.extend(page.into_iter().filter(|id| *id <= watermark));
            if ids.len() > max_requeue() {
                return Ok(None);
            }
        }
        // The changes logged up to now: a later one is enriched, or
        // marked, under the rules in force by then.
        let head = self.store().reindex_head().map_err(internal)?;
        let mut seq = reindexed;
        while seq < head {
            self.running()?;
            let page = self
                .store()
                .reindex_after(seq, lodestar_store::MARK_CHUNK)
                .map_err(internal)?;
            let Some(&(last, _)) = page.last() else {
                break;
            };
            seq = last;
            ids.extend(
                page.into_iter()
                    .map(|(_, id)| id)
                    .filter(|id| *id <= watermark),
            );
            if ids.len() > max_requeue() {
                return Ok(None);
            }
        }
        // Read after the entries: one the prune took before they were read
        // is a torrent changed since the index, unseen.
        if self.store().reindex_pruned_through().map_err(internal)? > reindexed {
            return Ok(None);
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(Some((ids, watermark)))
    }

    /// `server_stopping` once the server's shutdown has begun.
    fn running(&self) -> ApiResult<()> {
        if self.shutdown.is_stopped() {
            Err(stopping())
        } else {
            Ok(())
        }
    }

    /// Marks every stored torrent for background enrichment, and starts a
    /// pass. Returns how many are marked.
    fn mark_all(&self) -> ApiResult<usize> {
        let n = self.mark_after(0)?;
        self.reenrich.store(true, Ordering::Release);
        Ok(n)
    }

    /// Marks every stored torrent with an id above `after`, up to the
    /// highest stored now, a chunk per store lock, with the shutdown
    /// checked between chunks. A torrent stored later is enriched under
    /// the rules in force by then. One already marked isn't written again.
    fn mark_after(&self, after: i64) -> ApiResult<usize> {
        self.running()?;
        let last = self.store().max_id().map_err(internal)?;
        let (mut lo, mut n) = (after, 0);
        while lo < last {
            self.running()?;
            let hi = lo
                .saturating_add(lodestar_store::MARK_CHUNK as i64)
                .min(last);
            n += self
                .store()
                .mark_unenriched_range(lo, hi)
                .map_err(internal)?;
            lo = hi;
        }
        Ok(n)
    }

    /// Runs the pending sweep of torrents with another reading, if any:
    /// marks each stored torrent that may have one for background
    /// enrichment ([`lodestar_store::Store::mark_unenriched_readings`]),
    /// [`READINGS_CHUNK`] ids per store lock, recording how far it got
    /// after each step, and clears the key once past the last id. A new
    /// run recorded meanwhile starts it again from the first id. One sweep
    /// runs at a time; a call while one runs returns at once, and the one
    /// running picks up what was recorded. Only the shutdown stops it, and
    /// [`FiltersApi::resume_requeues`] goes on from where it stopped at the
    /// next start. Returns how many torrents it marked.
    pub fn sweep_readings(&self) -> ApiResult<usize> {
        let mut n = 0;
        loop {
            if self.jobs.sweeping.swap(true, Ordering::AcqRel) {
                return Ok(n);
            }
            let ran = self.sweep_readings_once(&mut n);
            self.jobs.sweeping.store(false, Ordering::Release);
            ran?;
            // One recorded after this sweep's last look, while it held the
            // slot, is run here.
            if readings_sweep(&self.store())?.is_none() {
                return Ok(n);
            }
        }
    }

    fn sweep_readings_once(&self, n: &mut usize) -> ApiResult<()> {
        loop {
            if self.shutdown.is_stopped() {
                return Err(stopping());
            }
            let mut store = self.store();
            let Some((run, after)) = readings_sweep(&store)? else {
                return Ok(());
            };
            let last = store.max_id().map_err(internal)?;
            if after >= last {
                store
                    .update_settings_text(&[], &[READINGS_SWEEP])
                    .map_err(internal)?;
                self.reenrich.store(true, Ordering::Release);
                return Ok(());
            }
            let to = after.saturating_add(READINGS_CHUNK).min(last);
            *n += store
                .mark_unenriched_readings(after, to)
                .map_err(internal)?;
            // Under the same lock as the read: a run recorded since isn't
            // written over.
            store
                .set_settings_text(&[(READINGS_SWEEP, &format!("{run}:{to}"))])
                .map_err(internal)?;
            drop(store);
            self.reenrich.store(true, Ordering::Release);
            #[cfg(test)]
            if let Some(hook) = tests::SWEPT.with(std::cell::Cell::get) {
                hook(self);
            }
        }
    }

    /// The full re-mark ([`Pending::All`]): marks every stored torrent, and
    /// clears it on the same terms as [`FiltersApi::requeue`] clears a
    /// text: only once an index is there and the marking is all done, with
    /// no rule change since it began. `None` without a search index.
    fn requeue_all(&self) -> ApiResult<Option<usize>> {
        if self.index.is_none() {
            return Ok(None);
        }
        self.running()?;
        let generation = self.store().class_gen().map_err(internal)?;
        let n = self.mark_all()?;
        #[cfg(test)]
        if let Some(hook) = tests::ALL_MARKED.with(std::cell::Cell::get) {
            hook(self);
        }
        self.running()?;
        let mut store = self.store();
        if store.class_gen().map_err(internal)? == generation
            && pending_requeues(&store)? == Pending::All
        {
            set_pending_requeues(&mut store, &Pending::Texts(Vec::new()))?;
        }
        Ok(Some(n))
    }

    /// Redoes the pending re-queues: those a stop cut short, and those
    /// made while search was off (run at every start, in the background;
    /// search is turned on by a restart). Each one an index finishes is
    /// cleared; without an index they all stay. One that fails stays and
    /// the rest still run: its error is logged where it happens, by type
    /// only (`api.internal_error`), never with the query. Only the
    /// shutdown stops the loop, and what's left stays for the next start.
    /// A full re-mark is one re-queue; failed, it stays and its error is
    /// returned. Returns how many an index finished.
    pub fn resume_requeues(&self, now: i64) -> ApiResult<usize> {
        // Pack versions are seeded at the first start that needs it, and
        // their conditions recorded (RP-0). The engine already applies
        // what seeding records, so a failure here loosens nothing: it's
        // logged where it happens and retried by the next change.
        let _ = self.start_packs(now);
        // First what stand-ins of rows that read again did: it may add a
        // full re-mark. Its failure is logged where it happens and leaves
        // them recorded.
        let _ = self.undo_stand_ins(now, false);
        // Read under its own statement: the store guard mustn't live on
        // into the re-queue, which takes the lock itself.
        // The sweep of torrents with another reading needs no index; its
        // failure is logged where it happens and leaves it recorded.
        let _ = self.sweep_readings();
        let pending = pending_requeues(&self.store())?;
        let pending = match pending {
            Pending::All => return Ok(self.requeue_all()?.map_or(0, |_| 1)),
            Pending::Texts(list) => list,
        };
        let mut done = 0;
        for text in &pending {
            match self.requeue_text(text, now) {
                Ok(Some(_)) => done += 1,
                Ok(None) => {}
                Err(e) if self.shutdown.is_stopped() => return Err(e),
                Err(_) => {}
            }
        }
        Ok(done)
    }

    /// Tries a draft rule and the current rules on examples (the editor's
    /// live preview). Nothing is stored or logged.
    pub fn test(&self, body: &TestBody, now: i64) -> ApiResult<TestResponse> {
        if body.samples.len() > MAX_SAMPLES {
            return Err(bad(
                "too_many_samples",
                format!("Send at most {MAX_SAMPLES} samples."),
            )
            .field("samples"));
        }
        let draft = body.query.as_deref().map(query).transpose()?;
        let unless = body.unless.as_deref().map(query).transpose()?;
        let engine = self.engine.current();
        let mut results = Vec::with_capacity(body.samples.len());
        for s in &body.samples {
            let files: Vec<lodestar_classify::FileInfo> = s
                .files
                .iter()
                // One past the core's cap is enough to show it held.
                .take(lodestar_filter::MAX_FILES + 1)
                .map(|f| {
                    let (path, size) = match f {
                        SampleFile::Path(p) => (p, 0),
                        SampleFile::Sized { path, size } => (path, *size),
                    };
                    lodestar_classify::FileInfo::new(
                        path.split('/').map(str::to_owned).collect(),
                        size,
                    )
                })
                .collect();
            let mut class = lodestar_classify::classify(&s.name, &files);
            if let Some(t) = s.content_type.as_deref() {
                class.content_type = ContentType::from_name(t).ok_or_else(|| {
                    bad("unknown_type", format!("There's no content type {t:?}.")).field("type")
                })?;
            }
            let facts = Facts {
                class: &class,
                size: files.iter().map(|f| f.size).sum(),
                piece_len: 0,
                flags: 0,
                discovered_at: now,
                now,
            };
            let item = Item {
                hashes: &[],
                name: &s.name,
                files: &files,
                content_type: class.content_type,
            };
            let doc = Doc::new(&item, Some(&facts));
            let matched = draft.as_ref().map(|q| {
                doc.matches(q, &[]) && !unless.as_ref().is_some_and(|u| doc.matches(u, &[]))
            });
            let v = engine.judge(&item, Some(&facts), now);
            results.push(TestResult {
                decision: v.decision.as_ref().map(|d| Decision {
                    action: d.action.as_str().to_string(),
                    rule: d.rule.id().to_string(),
                }),
                draft: matched,
                shadow: v.shadow.iter().map(|d| d.rule.id().to_string()).collect(),
            });
        }
        Ok(TestResponse { results })
    }
}

fn filters(s: &ApiState) -> ApiResult<Arc<FiltersApi>> {
    s.filters.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "filters_unavailable",
            "Filtering isn't available.",
        )
    })
}

/// The rule set, switches and lists.
#[utoipa::path(
    operation_id = "getFilters",get, path = "/filters", tag = "filters", responses((status = 200, body = Overview)))]
pub(crate) async fn overview(State(s): State<ApiState>) -> ApiResult<Json<Overview>> {
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.overview().map(Json))
        .await
        .map_err(internal)?
}

/// The review queue: quarantine (never with names) and the last 30 days'
/// decisions per rule.
#[utoipa::path(
    operation_id = "getFilterQueue",
    get,
    path = "/filters/queue",
    tag = "filters",
    params(QueueQuery),
    responses(
        (status = 200, body = Queue),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once), `bad_parameter` (`limit` isn't a whole number), `bad_limit` (`limit` outside 1–1000) or `bad_cursor` (not a review-queue cursor). Each names the parameter at fault in `field` where there is one."),
    )
)]
pub(crate) async fn queue(
    State(s): State<ApiState>,
    Query(page): Query<QueueQuery>,
) -> ApiResult<Json<Queue>> {
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.queue(crate::unix_now(), &page).map(Json))
        .await
        .map_err(internal)?
}

/// Tombstones (dropped torrents) by hash and rule, never with names, in
/// pages; `adult=true` lists only adult holds.
#[utoipa::path(
    operation_id = "getFilterTombstones",
    get,
    path = "/filters/tombstones",
    tag = "filters",
    params(TombstonesQuery),
    responses(
        (status = 200, body = Tombstones),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once), `bad_parameter` (`adult` or `listed` isn't a boolean, both are set, or `limit` isn't a whole number), `bad_limit` (`limit` outside 1–1000) or `bad_cursor` (not a review-queue cursor). Each names the parameter at fault in `field` where there is one."),
    )
)]
pub(crate) async fn tombstones(
    State(s): State<ApiState>,
    Query(page): Query<TombstonesQuery>,
) -> ApiResult<Json<Tombstones>> {
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.tombstones(&page).map(Json))
        .await
        .map_err(internal)?
}

/// The torrents you confirmed or reported as abuse material, by hash,
/// newest first, never with names; with what each also blocks by its file
/// sizes. `remove_cs1` with an entry's `hashes` takes it back.
#[utoipa::path(
    operation_id = "getFilterConfirmed",
    get,
    path = "/filters/confirmed",
    tag = "filters",
    params(QueueQuery),
    responses(
        (status = 200, body = Confirmed),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once), `bad_parameter` (`limit` isn't a whole number), `bad_limit` (`limit` outside 1–1000) or `bad_cursor` (not one of this list's). Each names the parameter at fault in `field` where there is one."),
    )
)]
pub(crate) async fn confirmed(
    State(s): State<ApiState>,
    Query(page): Query<QueueQuery>,
) -> ApiResult<Json<Confirmed>> {
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.confirmed(&page).map(Json))
        .await
        .map_err(internal)?
}

/// How many stored torrents have the same file sizes as `hash`, which
/// confirming or reporting it would remove. Read beside the preview, which
/// doesn't wait for it.
#[utoipa::path(
    operation_id = "getFilterSameSizes",
    get,
    path = "/filters/same-sizes",
    tag = "filters",
    params(SameSizesQuery),
    responses(
        (status = 200, body = SameSizes),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`bad_hash`, or `repeated_parameter`."),
    )
)]
pub(crate) async fn same_sizes(
    State(s): State<ApiState>,
    Query(q): Query<SameSizesQuery>,
) -> ApiResult<Json<SameSizes>> {
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.same_sizes(&q.hash, crate::unix_now()).map(Json))
        .await
        .map_err(internal)?
}

/// The core rules' hashed examples, run against the rules as they are,
/// and the pack corpora with counts and disagreements per rule.
#[utoipa::path(
    operation_id = "getFilterFixtures",
    get,
    path = "/filters/fixtures",
    tag = "filters",
    responses((status = 200, body = Fixtures))
)]
pub(crate) async fn fixtures(State(s): State<ApiState>) -> ApiResult<Json<Fixtures>> {
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.fixtures().map(Json))
        .await
        .map_err(internal)?
}

/// Tries a draft rule and the current rules on example torrents. Nothing
/// is stored or logged.
#[utoipa::path(
    operation_id = "testFilterRule",
    post,
    path = "/filters/test",
    tag = "filters",
    request_body = TestBody,
    responses((status = 200, body = TestResponse))
)]
pub(crate) async fn test(
    State(s): State<ApiState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<TestBody>,
) -> ApiResult<Json<TestResponse>> {
    same_origin_json(&headers)?;
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.test(&body, crate::unix_now()).map(Json))
        .await
        .map_err(internal)?
}

/// How strict a candidate set of lists is (§2.9, §20.13): what it
/// would block and a warning matched to it. Nothing is stored or
/// connected.
#[utoipa::path(
    operation_id = "assessListStrictness",
    post,
    path = "/filters/strictness",
    tag = "filters",
    request_body = StrictnessBody,
    responses((status = 200, body = Strictness))
)]
pub(crate) async fn strictness(
    State(s): State<ApiState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<StrictnessBody>,
) -> ApiResult<Json<Strictness>> {
    same_origin_json(&headers)?;
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.strictness(&body).map(Json))
        .await
        .map_err(internal)?
}

/// Your classification correction for one stored torrent; it's
/// classified again at once.
#[utoipa::path(
    operation_id = "correctClassification",
    post,
    path = "/classify/correct",
    tag = "classify",
    request_body = CorrectBody,
    responses((status = 200, body = CorrectResponse))
)]
pub(crate) async fn correct(
    State(s): State<ApiState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<CorrectBody>,
) -> ApiResult<Json<CorrectResponse>> {
    same_origin_json(&headers)?;
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.correct(&body).map(Json))
        .await
        .map_err(internal)?
}

/// Your classification rules, and how detection compares with your
/// corrections.
#[utoipa::path(
    operation_id = "getClassify",get, path = "/classify", tag = "classify", responses((status = 200, body = Classes)))]
pub(crate) async fn classes(State(s): State<ApiState>) -> ApiResult<Json<Classes>> {
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.classes().map(Json))
        .await
        .map_err(internal)?
}

/// Adds a classification rule; the stored torrents it matches are
/// classified again. At most 1,000 rules: past that, 422
/// `too_many_class_rules`.
#[utoipa::path(
    operation_id = "addClassRule",
    post,
    path = "/classify/rules",
    tag = "classify",
    request_body = ClassRuleBody,
    responses(
        (status = 200, body = ClassRuleAdded),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "`search_busy` (too many searches are running; with `Retry-After`): nothing was added.", headers(("Retry-After" = u32, description = "Seconds to wait, on `search_busy`."))),
    )
)]
pub(crate) async fn add_class_rule(
    State(s): State<ApiState>,
    gate: Option<Extension<SearchGate>>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<ClassRuleBody>,
) -> Result<Json<ClassRuleAdded>, SearchFailure> {
    same_origin_json(&headers)?;
    let gate = gate.map(|Extension(g)| g).unwrap_or_default();
    Ok(add_rule(filters(&s)?, gate, body).await?)
}

async fn add_rule(
    f: Arc<FiltersApi>,
    gate: SearchGate,
    body: ClassRuleBody,
) -> ApiResult<Json<ClassRuleAdded>> {
    in_requeue_slot(&gate, &f.clone(), move || {
        let added = f.add_class_rule(&body, crate::unix_now()).map(Json);
        // Started here, so it runs whether or not the client still waits.
        spawn_sweep(f);
        added
    })
    .await?
}

/// Runs a classification rule's change on the blocking pool. Its re-queue
/// searches the index, so with one it takes a search slot first, before
/// anything is stored: a busy answer (`search_busy`) changes nothing.
/// Only the server's shutdown stops the re-queue; the slot is held across
/// the filters' store lock. Without an index there's no search, and no
/// slot.
async fn in_requeue_slot<T: Send + 'static>(
    gate: &SearchGate,
    f: &FiltersApi,
    work: impl FnOnce() -> T + Send + 'static,
) -> ApiResult<T> {
    if f.index.is_none() {
        return tokio::task::spawn_blocking(work).await.map_err(internal);
    }
    let cancel = lodestar_search::CancelToken::new();
    crate::search::guarded(gate, &cancel, move |_| work())
        .await
        .map_err(ApiError::from)
}

/// Runs the pending sweep of torrents with another reading in the
/// background, after a classification-rule change. Its failure is logged
/// where it happens, and the sweep stays recorded.
fn spawn_sweep(f: Arc<FiltersApi>) {
    tokio::task::spawn_blocking(move || {
        let _ = f.sweep_readings();
    });
}

/// Removes a classification rule; the torrents it matched are classified
/// again without it.
#[utoipa::path(
    operation_id = "removeClassRule",
    post,
    path = "/classify/rules/remove",
    tag = "classify",
    request_body = IdBody,
    responses(
        (status = 200, body = ClassRuleRemoved),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "`search_busy` (too many searches are running; with `Retry-After`): nothing was removed.", headers(("Retry-After" = u32, description = "Seconds to wait, on `search_busy`."))),
    )
)]
pub(crate) async fn remove_class_rule(
    State(s): State<ApiState>,
    gate: Option<Extension<SearchGate>>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<IdBody>,
) -> Result<Json<ClassRuleRemoved>, SearchFailure> {
    same_origin_json(&headers)?;
    let gate = gate.map(|Extension(g)| g).unwrap_or_default();
    Ok(remove_rule(filters(&s)?, gate, body).await?)
}

async fn remove_rule(
    f: Arc<FiltersApi>,
    gate: SearchGate,
    body: IdBody,
) -> ApiResult<Json<ClassRuleRemoved>> {
    in_requeue_slot(&gate, &f.clone(), move || {
        // Read on its own: the removal takes the store lock itself.
        let rules = f.store().class_rules().map_err(internal);
        let removed = rules.and_then(|rules| {
            // An unreadable rule's removal re-queues every stored torrent.
            let unreadable = rules
                .iter()
                .any(|r| r.0 == body.id && !stored_rule_reads(&r.1));
            let removed = f.remove_class_rule(body.id, crate::unix_now())?;
            Ok((removed, unreadable))
        });
        // Started here, so they run whether or not the client still waits.
        spawn_sweep(f.clone());
        let (removed, requeued_all) = removed?;
        // The engine is reloaded: what stand-ins of rows that read again
        // did is judged again, after this change.
        f.undo_in_background(requeued_all);
        Ok(Json(removed))
    })
    .await?
}

/// Starts a preview in the background; poll it by its id.
#[utoipa::path(
    operation_id = "startFilterPreviewJob",
    post,
    path = "/filters/preview/jobs",
    tag = "filters",
    request_body = ChangeBody,
    responses((status = 202, body = JobStarted))
)]
pub(crate) async fn start_preview(
    State(s): State<ApiState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<ChangeBody>,
) -> ApiResult<(StatusCode, Json<JobStarted>)> {
    same_origin_json(&headers)?;
    let f = filters(&s)?;
    let slot = f.jobs.assessing()?;
    let (id, job) = f.jobs.start()?;
    let now = crate::unix_now();
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        job.run(|progress| f.assess_tracked(&body.change, now, progress));
    });
    Ok((StatusCode::ACCEPTED, Json(JobStarted { job: id })))
}

/// A preview job: progress while it runs, then the assessment (or the
/// error) once it's done.
#[utoipa::path(
    operation_id = "getFilterPreviewJob",
    get,
    path = "/filters/preview/jobs/{id}",
    tag = "filters",
    params(("id" = u64, Path, description = "The job's id.")),
    responses((status = 200, body = JobStatus))
)]
pub(crate) async fn preview_job(
    State(s): State<ApiState>,
    Path(id): Path<u64>,
) -> ApiResult<Json<JobStatus>> {
    Ok(Json(filters(&s)?.jobs.get(id)?.status()))
}

/// Cancels a preview job; it stops at its next step.
#[utoipa::path(
    operation_id = "cancelFilterPreviewJob",
    post,
    path = "/filters/preview/jobs/{id}/cancel",
    tag = "filters",
    params(("id" = u64, Path, description = "The job's id.")),
    request_body(content = Object, description = "Any JSON, such as `{}`."),
    responses((status = 200, body = OkResponse))
)]
pub(crate) async fn cancel_preview(
    State(s): State<ApiState>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> ApiResult<Json<OkResponse>> {
    same_origin_json(&headers)?;
    let job = filters(&s)?.jobs.get(id)?;
    job.progress.cancel();
    Ok(Json(OkResponse::OK))
}

/// What a change would do, without applying it or asking for the
/// password.
#[utoipa::path(
    operation_id = "previewFilterChange",
    post,
    path = "/filters/preview",
    tag = "filters",
    request_body = ChangeBody,
    responses((status = 200, body = Assessment))
)]
pub(crate) async fn preview(
    State(s): State<ApiState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<ChangeBody>,
) -> ApiResult<Json<Assessment>> {
    same_origin_json(&headers)?;
    let f = filters(&s)?;
    let slot = f.jobs.assessing()?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        f.assess(&body.change, crate::unix_now()).map(Json)
    })
    .await
    .map_err(internal)?
}

/// Applies a change. A change that weakens filtering is refused with 428
/// (`confirm_required`, the assessment beside the error) until it's sent
/// again with the admin password, every time (§20.11).
#[utoipa::path(
    operation_id = "applyFilterChange",
    post,
    path = "/filters/apply",
    tag = "filters",
    request_body = ChangeBody,
    responses((status = 200, body = ApplyResponse))
)]
pub(crate) async fn apply(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    JsonBody(body): JsonBody<ChangeBody>,
) -> ApiResult<Json<ApplyResponse>> {
    same_origin_json(&headers)?;
    let f = filters(&s)?;
    // An assessment slot, waited for (within a bound) before the password
    // is read, so a busy server never counts a password attempt.
    let assess = f.jobs.assessing_within(APPLY_SLOT_WAIT).await?;
    // A password slot, waited for here so no blocking thread waits.
    let slot = match body.password.as_deref() {
        Some(p) if !p.is_empty() => Some(
            s.auth
                .hash_slot()
                .await
                .map_err(|e| auth_error(e, "password"))?,
        ),
        _ => None,
    };
    let auth = s.auth.clone();
    let api = f.clone();
    let out = tokio::task::spawn_blocking(move || apply_change(&f, &auth, slot, assess, ip, body))
        .await
        .map_err(internal)??;
    // The engine is reloaded: what stand-ins of rows that read again did
    // is judged again, after this request.
    api.undo_in_background(false);
    Ok(out)
}

fn apply_change(
    f: &FiltersApi,
    auth: &auth::Auth,
    slot: Option<auth::HashSlot>,
    assess: AssessSlot,
    ip: IpAddr,
    body: ChangeBody,
) -> ApiResult<Json<ApplyResponse>> {
    let now = crate::unix_now();
    // A password, when one is sent, is checked before anything is
    // assessed: a wrong one is refused whatever the change.
    let password = body.password.as_deref().filter(|p| !p.is_empty());
    // Removing floor entries always takes the password, and the password
    // confirms the entries the warning listed: without them it's refused
    // before the password is read.
    if password.is_some()
        && let Change::ResolveFloorRemoval {
            hashes: None,
            remove: true,
            ..
        } = &body.change
    {
        return Err(bad(
            "floor_removal_needs_hashes",
            "Name the entries to remove: send back the floor_entries the warning listed as hashes.",
        )
        .field("hashes"));
    }
    if let Some(p) = password {
        let confirmed = match slot {
            Some(slot) => auth.confirm_with(&slot, ip, p),
            None => auth.confirm(ip, p),
        };
        confirmed.map_err(|e| auth_error(e, "password"))?;
    }
    let assessment = {
        let _slot = assess;
        // Without the password, the assessment rides beside the 428 as the
        // warning the client shows, alternatives included.
        f.assess_with(&body.change, now, &Progress::default(), password.is_none())?
    };
    if assessment.confirm {
        if password.is_none() {
            return Err(ApiError::new(
                StatusCode::PRECONDITION_REQUIRED,
                "confirm_required",
                "This change weakens filtering: read the warning and confirm with your password.",
            )
            .field("password")
            .assessment(assessment));
        }
        // The password confirms the entries the warning listed, so a
        // removal names them: what's pending can have grown since.
        if let Change::ResolveFloorRemoval {
            hashes: None,
            remove: true,
            ..
        } = &body.change
        {
            return Err(bad(
                "floor_removal_needs_hashes",
                "Name the entries to remove: send back the floor_entries the warning listed as hashes.",
            )
            .field("hashes"));
        }
        // Likewise a held version: the one the warning described.
        if let Change::ResolveHeld {
            accept: true,
            held: None,
            ..
        } = &body.change
        {
            return Err(bad(
                "held_needs_version",
                "Name the version to accept: send back the held_version the warning described as held.",
            )
            .field("held"));
        }
        // And an override's base: the version the warning was for.
        if let Change::SetPackOverride { base: None, .. }
        | Change::ConfirmPackOverride { base: None, .. } = &body.change
        {
            return Err(bad(
                "pack_override_needs_base",
                "Name the version the override is for: send back the pack_base the warning was for as base.",
            )
            .field("base"));
        }
        // And an acceptance's versions: the ones the warning was for.
        if let Change::AcceptPackVersions { versions: None, .. } = &body.change {
            return Err(bad(
                "pack_versions_needed",
                "Name the versions to accept: send back the pack_versions the warning was for as versions.",
            )
            .field("versions"));
        }
    }
    f.apply(&body.change, assessment, now).map(Json)
}

#[cfg(test)]
thread_local! {
    /// Fails [`FiltersApi::apply`] once the change itself has committed,
    /// for the test that a failure then leaves the engine as the store is.
    static FAIL_AFTER_CHANGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_filter::{Core, CsList, Lists, Switches};

    /// Runs in `correct` right after it marks its hashes pending, before
    /// its store write (`2026-10-31-B-held-precommit.md`).
    pub(super) type CorrectHook = fn(&Store, &HeldSet, &[[u8; 20]]);

    thread_local! {
        pub(super) static CORRECT_MARKED: std::cell::Cell<Option<CorrectHook>> =
            const { std::cell::Cell::new(None) };
        /// Runs in the full re-mark once its marks are in, before it clears.
        pub(super) static ALL_MARKED: std::cell::Cell<Option<fn(&FiltersApi)>> =
            const { std::cell::Cell::new(None) };
        /// Runs in the sweep of torrents with another reading after each
        /// step.
        pub(super) static SWEPT: std::cell::Cell<Option<fn(&FiltersApi)>> =
            const { std::cell::Cell::new(None) };
        /// Runs in `apply` once what the change puts aside is searched
        /// for, before the store lock.
        pub(super) static PLANNED: std::cell::Cell<Option<fn(&FiltersApi)>> =
            const { std::cell::Cell::new(None) };
        /// Runs in a re-queue between its search and its read of the log.
        pub(super) static SEARCHED: std::cell::Cell<Option<fn(&FiltersApi)>> =
            const { std::cell::Cell::new(None) };
        /// Stands in for [`MAX_REQUEUE`].
        pub(super) static REQUEUE_CAP: std::cell::Cell<Option<usize>> =
            const { std::cell::Cell::new(None) };
        /// A pending re-queue text that fails every time it's redone.
        pub(super) static FAIL_REQUEUE: std::cell::RefCell<Option<String>> =
            const { std::cell::RefCell::new(None) };
    }

    fn texts(list: &[&str]) -> Pending {
        Pending::Texts(list.iter().map(|q| (*q).to_owned()).collect())
    }

    /// Below the cap the texts are deduped; past it they collapse into one
    /// full re-mark, which no later push or single-text clear undoes.
    #[test]
    fn pending_requeues_collapse_into_a_full_remark_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        let qs: Vec<String> = (0..MAX_PENDING).map(|i| format!("word{i}")).collect();
        for q in &qs {
            assert!(push_pending_requeue(&mut store, q).unwrap());
            assert!(!push_pending_requeue(&mut store, q).unwrap(), "deduped");
        }
        let refs: Vec<&str> = qs.iter().map(String::as_str).collect();
        assert_eq!(pending_requeues(&store).unwrap(), texts(&refs));
        // A repeat at the cap is still deduped, not collapsed.
        assert!(!push_pending_requeue(&mut store, "word0").unwrap());
        assert_eq!(pending_requeues(&store).unwrap(), texts(&refs));
        // One more distinct text: a full re-mark.
        assert!(push_pending_requeue(&mut store, "one-more").unwrap());
        assert_eq!(pending_requeues(&store).unwrap(), Pending::All);
        assert_eq!(
            store.setting_text(REQUEUE_ALL).unwrap().as_deref(),
            Some("1")
        );
        assert_eq!(store.setting_text(REQUEUE_PENDING).unwrap(), None);
        assert!(!push_pending_requeue(&mut store, "later").unwrap());
        // No single text's clear undoes it.
        drop_pending_requeue(&mut store, "word0").unwrap();
        drop_pending_requeue(&mut store, "all").unwrap();
        assert_eq!(pending_requeues(&store).unwrap(), Pending::All);
    }

    /// A filter change made between the search for what a change puts
    /// aside and the change's store lock has it worked out again: taking
    /// out an exception after its rule is switched on puts aside what it
    /// covered.
    #[test]
    fn a_change_in_between_is_worked_out_again_under_the_lock() {
        use lodestar_bencode::{OwnedValue, to_vec};
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        store.register_source("dht", "1", 1).unwrap();
        let raw = to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(1 << 30)),
                (b"name".to_vec(), OwnedValue::Bytes(b"Garden Tour".to_vec())),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 16)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .collect(),
        ));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let id = store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: lodestar_store::SourceId::new(0).unwrap(),
            }])
            .unwrap()[0]
            .id();
        let rule = store
            .add_rule("garden", Action::Hide.code(), None, None)
            .unwrap();
        let mut row = store.rule_set().unwrap().rules[0].clone();
        row.enabled = false;
        store.update_rule(&row).unwrap();
        let exception = store
            .add_exception(&format!("U-{rule}"), 0, &info.primary_hash().0)
            .unwrap();
        let api = test_api(store);
        // Off when the change is worked out; on before its lock.
        PLANNED.with(|h| {
            h.set(Some(|api| {
                let mut store = api.store();
                let mut row = store.rule_set().unwrap().rules[0].clone();
                row.enabled = true;
                store.update_rule(&row).unwrap();
            }))
        });
        api.apply(
            &Change::RemoveException { id: exception },
            Assessment::default(),
            1_000,
        )
        .unwrap();
        PLANNED.with(|h| h.set(None));
        assert!(api.store().torrent(id).unwrap().is_none(), "put aside");
    }

    /// An API on `store` with an empty in-memory search index.
    fn test_api(store: Store) -> FiltersApi {
        test_api_on(Arc::new(Mutex::new(store)))
    }

    fn test_api_on(store: Arc<Mutex<Store>>) -> FiltersApi {
        FiltersApi {
            store,
            engine: Arc::new(Handle::new(Engine::new(Core::new(
                Lists::shipped().unwrap(),
                CsList::default(),
                Switches::default(),
            )))),
            held: Default::default(),
            sealer: None,
            ips: Default::default(),
            index: Some(lodestar_search::SearchIndex::in_memory().unwrap().into()),
            reenrich: Default::default(),
            jobs: Default::default(),
            quarantine_secs: 0,
            shutdown: Default::default(),
            adult_sources: 0,
        }
    }

    /// A file store of `names`, each a two-file torrent of one specific
    /// payload (CS-8a), indexed, and the API over it with that index.
    fn sig_library(names: &[&str]) -> (tempfile::TempDir, FiltersApi, Vec<i64>) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let multi = |name: &str| {
            let file = |n: u8, len: i64| {
                OwnedValue::Dict(
                    [
                        (b"length".to_vec(), OwnedValue::Int(len)),
                        (
                            b"path".to_vec(),
                            OwnedValue::List(vec![OwnedValue::Bytes(vec![b'a' + n])]),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                )
            };
            to_vec(&OwnedValue::Dict(
                [
                    (
                        b"files".to_vec(),
                        OwnedValue::List(vec![file(0, 70_001), file(1, 90_003)]),
                    ),
                    (
                        b"name".to_vec(),
                        OwnedValue::Bytes(name.as_bytes().to_vec()),
                    ),
                    (b"piece length".to_vec(), OwnedValue::Int(16_384)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20 * 10])),
                ]
                .into_iter()
                .collect(),
            ))
        };
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        let ids: Vec<i64> = names
            .iter()
            .map(|n| {
                let raw = multi(n);
                let info = lodestar_metainfo::Info::parse(&raw).unwrap();
                store
                    .insert(&[lodestar_store::NewTorrent {
                        info: &info,
                        raw_info: Some(&raw),
                        discovered_at: 1,
                        metadata_at: 1,
                        extra_flags: 0,
                        source: lodestar_store::SourceId::new(0).unwrap(),
                    }])
                    .unwrap()[0]
                    .id()
            })
            .collect();
        let index = lodestar_search::SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let api = FiltersApi {
            index: Some(index.into()),
            ..test_api(store)
        };
        (dir, api, ids)
    }

    /// In a hook: the last stored torrent changes, and every index has
    /// applied the log, so the prune takes what no reader holds.
    fn change_last_and_prune(api: &FiltersApi) {
        let store = api.store();
        let last = store.max_id().unwrap();
        let c = store.connection();
        c.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [last])
            .unwrap();
        c.execute(
            "INSERT INTO settings (key, value) VALUES ('reindex_reader:live', 1000000)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [],
        )
        .unwrap();
        c.execute(
            "DELETE FROM reindex_log WHERE seq <= (SELECT min(CAST(value AS INTEGER))
                 FROM settings WHERE substr(key, 1, 15) = 'reindex_reader:')",
            [],
        )
        .unwrap();
    }

    fn aside_pins(store: &Store) -> i64 {
        store
            .connection()
            .query_row(
                "SELECT count(*) FROM settings WHERE substr(key, 1, ?1) = ?2",
                lodestar_store::rusqlite::params![
                    lodestar_store::ASIDE_PIN_PREFIX.len() as i64,
                    lodestar_store::ASIDE_PIN_PREFIX
                ],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn hex_of(store: &Store, id: i64) -> String {
        let hash = store.torrent(id).unwrap().unwrap().info_hash.0;
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A report that adds a payload signature, with the `reindex_log`
    /// pruned as far as every index has applied it while the change waits
    /// for the store lock: the record the search holds keeps the entries
    /// its transaction reads, so the change puts its matches aside with no
    /// gate.
    #[test]
    fn the_log_a_signature_change_reads_is_kept_until_it_commits() {
        let (_dir, api, ids) = sig_library(&["Original Upload", "Renamed Repost", "Unrelated"]);
        let hex = hex_of(&api.store(), ids[0]);
        PLANNED.with(|h| h.set(Some(change_last_and_prune)));
        api.apply(
            &Change::ReportAbuse { hashes: vec![hex] },
            Assessment::default(),
            1_000,
        )
        .unwrap();
        PLANNED.with(|h| h.set(None));
        let store = api.store();
        assert!(store.core_gate_progress().unwrap().is_none(), "not gated");
        assert!(store.torrent(ids[1]).unwrap().is_none(), "the match");
        assert!(store.torrent(ids[2]).unwrap().is_none(), "changed since");
        assert_eq!(aside_pins(&store), 0, "let go");
    }

    /// A change that searched, and so holds the log, but never reaches the
    /// store (here a confirmation whose hold went in between) lets the log
    /// go all the same.
    #[test]
    fn a_change_that_never_reaches_the_store_lets_the_log_go() {
        let (_dir, api, _) = sig_library(&["Renamed Repost"]);
        let held = [0x51; 20];
        {
            let hashes = [held];
            let sig = lodestar_store::hold_sig::specific_sig(vec![70_001, 90_003]).unwrap();
            api.store()
                .write(&lodestar_store::WriteBatch {
                    filtered: &[lodestar_store::Filtered {
                        hashes: &hashes,
                        rule: "CS-2a",
                        action: 3,
                        held: Some(lodestar_store::Held::Quarantine),
                        sealed: Some(b"sealed"),
                        evidence: &[],
                        at: 10,
                        expires_at: 100_000,
                        adult_hold: false,
                    }],
                    hold_sigs: &[(held, sig.into())],
                    ..lodestar_store::WriteBatch::default()
                })
                .unwrap();
        }
        PLANNED.with(|h| {
            h.set(Some(|api| {
                let store = api.store();
                assert_eq!(aside_pins(&store), 1, "the search holds the log");
                store
                    .connection()
                    .execute("DELETE FROM quarantine", [])
                    .unwrap();
            }))
        });
        let hex: String = held.iter().map(|b| format!("{b:02x}")).collect();
        let out = api.apply(&Change::Confirm { hash: hex }, Assessment::default(), 1_000);
        PLANNED.with(|h| h.set(None));
        assert!(out.is_err(), "the hold is gone");
        assert_eq!(aside_pins(&api.store()), 0);
    }

    /// A change to your rules whose `reindex_log` is pruned after its
    /// search read it: what it read is put aside, with no gate.
    #[test]
    fn a_rule_change_whose_log_is_pruned_after_its_read_puts_its_torrents_aside() {
        let (_dir, api, ids) = sig_library(&["Renamed Repost", "Unrelated"]);
        PLANNED.with(|h| h.set(Some(change_last_and_prune)));
        api.apply(
            &Change::AddRule {
                query: "renamed".into(),
                action: "hide".into(),
                unless: None,
                shadow_days: None,
            },
            Assessment::default(),
            1_000,
        )
        .unwrap();
        PLANNED.with(|h| h.set(None));
        let store = api.store();
        assert!(store.core_gate_progress().unwrap().is_none(), "not gated");
        assert!(store.torrent(ids[0]).unwrap().is_none(), "the rule's own");
    }

    /// `n` stored torrents, each with a path in GBK (another reading),
    /// enriched.
    fn with_readings(n: usize) -> Store {
        use lodestar_bencode::{OwnedValue, to_vec};
        let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
        let mut store = Store::open_in_memory(Default::default()).unwrap();
        for i in 0..n {
            let file = OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(1 << 20)),
                    (
                        b"path".to_vec(),
                        OwnedValue::List(vec![OwnedValue::Bytes(
                            gbk.encode_exact(&format!("\u{7b2c}{i}.mp4")).unwrap(),
                        )]),
                    ),
                ]
                .into_iter()
                .collect(),
            );
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"files".to_vec(), OwnedValue::List(vec![file])),
                    (
                        b"name".to_vec(),
                        OwnedValue::Bytes(format!("Set {i}").into()),
                    ),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            let id = store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: None,
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: lodestar_store::SourceId::new(0).unwrap(),
                }])
                .unwrap()[0]
                .id();
            let tree = store.files(id).unwrap().unwrap();
            let files = lodestar_classify::file_infos(
                &tree.files,
                tree.encoding,
                lodestar_store::hold_sig::layout(1 << 20, 0),
            );
            let (e, _) = lodestar_filter::reclassify::enrich_corrected(
                &format!("Set {i}"),
                &files,
                Default::default(),
            );
            store.set_enrichments(&[(id, e)]).unwrap();
        }
        store
    }

    fn unenriched(store: &Store) -> Vec<i64> {
        store
            .unenriched(0, lodestar_classify::ENRICHMENT_VERSION, 100)
            .unwrap()
    }

    /// The sweep of torrents with another reading, stopped part-way by the
    /// shutdown, stays recorded where it got to, and the next start's run
    /// goes on from there and marks every one.
    #[test]
    fn a_stopped_readings_sweep_resumes_at_the_next_start() {
        let store = Arc::new(Mutex::new(with_readings(5)));
        assert!(unenriched(&store.lock().unwrap()).is_empty());
        let api = test_api_on(store.clone());
        push_readings_sweep(&mut api.store()).unwrap();
        SWEPT.with(|h| h.set(Some(|api| api.shutdown.cancel())));
        let stopped = api.sweep_readings();
        SWEPT.with(|h| h.set(None));
        assert!(stopped.is_err());
        let s = store.lock().unwrap();
        assert_eq!(readings_sweep(&s).unwrap(), Some((0, READINGS_CHUNK)));
        assert_eq!(unenriched(&s).len(), READINGS_CHUNK as usize);
        drop(s);
        let next = test_api_on(store.clone());
        next.resume_requeues(0).unwrap();
        let s = store.lock().unwrap();
        assert_eq!(readings_sweep(&s).unwrap(), None);
        assert_eq!(unenriched(&s).len(), 5);
    }

    /// A rule change while the sweep runs starts it again from the first
    /// id: what it marked ahead of the change is marked again.
    #[test]
    fn a_rule_change_mid_sweep_starts_it_again() {
        static STEPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let api = test_api(with_readings(5));
        push_readings_sweep(&mut api.store()).unwrap();
        SWEPT.with(|h| {
            h.set(Some(|api| {
                if STEPS.fetch_add(1, Ordering::Relaxed) == 0 {
                    // The first step's marks taken back, as if enriched
                    // again, then a rule change.
                    let mut store = api.store();
                    store
                        .connection()
                        .execute(
                            "UPDATE torrent_parsed SET parser_ver = ?1",
                            [lodestar_classify::ENRICHMENT_VERSION],
                        )
                        .unwrap();
                    push_readings_sweep(&mut store).unwrap();
                }
            }))
        });
        let marked = api.sweep_readings();
        SWEPT.with(|h| h.set(None));
        marked.unwrap();
        let store = api.store();
        assert_eq!(readings_sweep(&store).unwrap(), None);
        assert_eq!(unenriched(&store).len(), 5, "from the first id again");
    }

    /// A stored torrent whose newest filter hit is `rule`'s `action`, its
    /// mark on, and, with `in_set`, its signature in SP-4's set as the
    /// writer would have added it. Returns the API, its hash and its
    /// signature.
    fn sp4_stored(
        rule: &str,
        action: lodestar_filter::Action,
        in_set: Option<lodestar_filter::spam_sigs::Original>,
    ) -> (tempfile::TempDir, FiltersApi, [u8; 20], u64) {
        sp4_stored_as(rule, action, in_set, false)
    }

    /// [`sp4_stored`], hybrid (v1 and v2) when `hybrid`: its hash is then
    /// the truncated v2 one, while ingest records its hit under the v1.
    fn sp4_stored_as(
        rule: &str,
        action: lodestar_filter::Action,
        in_set: Option<lodestar_filter::spam_sigs::Original>,
        hybrid: bool,
    ) -> (tempfile::TempDir, FiltersApi, [u8; 20], u64) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        let size = 1_234_567_891;
        let mut dict: std::collections::BTreeMap<Vec<u8>, OwnedValue> = [
            (b"length".to_vec(), OwnedValue::Int(size)),
            (b"name".to_vec(), OwnedValue::Bytes(b"spam.mkv".to_vec())),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect();
        if hybrid {
            let leaf = OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(size)),
                    (b"pieces root".to_vec(), OwnedValue::Bytes(vec![5; 32])),
                ]
                .into_iter()
                .collect(),
            );
            let file = OwnedValue::Dict([(Vec::new(), leaf)].into_iter().collect());
            dict.insert(
                b"file tree".to_vec(),
                OwnedValue::Dict([(b"spam.mkv".to_vec(), file)].into_iter().collect()),
            );
            dict.insert(b"meta version".to_vec(), OwnedValue::Int(2));
        }
        let raw = to_vec(&OwnedValue::Dict(dict.into_iter().collect()));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let mark = match action {
            lodestar_filter::Action::Hide => lodestar_store::flags::HIDDEN,
            _ => lodestar_store::flags::DEMOTED,
        };
        store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: mark,
                source: lodestar_store::SourceId::new(0).unwrap(),
            }])
            .unwrap();
        let primary = info.primary_hash().0;
        let hash = if hybrid {
            let v2 = info.v2.expect("a hybrid").truncated().0;
            assert_ne!(v2, primary);
            v2
        } else {
            primary
        };
        store
            .write(&lodestar_store::WriteBatch {
                filtered: &[lodestar_store::Filtered {
                    // As ingest records it: under the first swarm hash.
                    hashes: &[primary, hash],
                    rule,
                    action: action.code(),
                    held: None,
                    sealed: None,
                    evidence: &[],
                    at: 1,
                    expires_at: 0,
                    adult_hold: false,
                }],
                ..Default::default()
            })
            .unwrap();
        let files = lodestar_classify::file_infos(
            &info.files,
            info.path_encoding,
            lodestar_classify::payload::Layout::of(&info),
        );
        let sig = lodestar_filter::spam_sigs::usable(lodestar_filter::payload_sig(&files)).unwrap();
        let api = test_api(store);
        if let Some(o) = in_set {
            let sigs = api.engine.current().spam_sigs.clone();
            sigs.add(sig, o);
            sigs.flush(&mut api.store()).unwrap();
        }
        (dir, api, hash, sig)
    }

    fn sp4_exception(rule: &str, hash: &[u8; 20]) -> Change {
        Change::AddException {
            rule: rule.into(),
            what: MatchInput {
                hashes: Some(vec![hex(hash)]),
                ..MatchInput::default()
            },
        }
    }

    /// SP-4's release hook (RP-5): an exception for a stored original SP-2
    /// hid, by its hash or its payload, or its release, removes its
    /// signature, in memory and in the store, so its clones follow. An
    /// exception to another rule leaves it. Undo puts it back, and redo
    /// removes it again.
    #[test]
    fn sp4_clones_follow_an_exception_or_a_release_of_the_original() {
        use lodestar_filter::Action;
        use lodestar_filter::spam_sigs::{Original, PREFIX, SpamSigs};
        const HID: Original = Original {
            rule: PackRule::Sp2,
            action: Action::Hide,
        };
        for how in ["hashes", "payload", "release", "another rule", "undo"] {
            let (_dir, mut api, hash, sig) = sp4_stored("SP-2", Action::Hide, Some(HID));
            let sigs = api.engine.current().spam_sigs.clone();
            match how {
                "hashes" => apply_change(&api, sp4_exception("SP-2", &hash)),
                "payload" => {
                    index_store(&mut api);
                    apply_change(&api, payload_exception("SP-2", sig));
                }
                "release" => apply_change(&api, Change::Release { hash: hex(&hash) }),
                "undo" => {
                    apply_change(&api, sp4_exception("SP-2", &hash));
                    assert!(sigs.get(sig).is_none());
                    apply_change(&api, Change::Undo);
                    assert_eq!(sigs.get(sig), Some(HID), "undone");
                    let again = SpamSigs::default();
                    again.load(&api.store().settings_with_prefix_raw(PREFIX).unwrap());
                    assert!(again.get(sig).is_some(), "undone, after a restart");
                    apply_change(&api, Change::Undo);
                }
                _ => apply_change(&api, sp4_exception("SP-3", &hash)),
            }
            let kept = how == "another rule";
            assert_eq!(sigs.get(sig).is_some(), kept, "{how}");
            // Written: a restart reads the same.
            let again = SpamSigs::default();
            again.load(&api.store().settings_with_prefix_raw(PREFIX).unwrap());
            assert_eq!(again.get(sig).is_some(), kept, "{how} after a restart");
        }
    }

    /// An exception that comes and goes never makes an original of a
    /// torrent SP-2 didn't hide (your rule hid it), and never overwrites
    /// a signature another original added (SP-3's demote stays SP-3's).
    #[test]
    fn sp4_undo_restores_only_what_the_rule_decided() {
        use lodestar_filter::Action;
        use lodestar_filter::spam_sigs::Original;
        // Hidden by your rule U-1: not an SP-2 original.
        let (_dir, api, hash, sig) = sp4_stored("U-1", Action::Hide, None);
        apply_change(&api, sp4_exception("SP-2", &hash));
        apply_change(&api, Change::Undo);
        assert_eq!(api.engine.current().spam_sigs.get(sig), None);
        // A genuine SP-2 original, its payload already in the set as an
        // SP-3 demote: the exception to SP-2 leaves SP-3's entry, and so
        // does its Undo.
        let sp3 = Original {
            rule: PackRule::Sp3,
            action: Action::Demote,
        };
        let (_dir, api, hash, sig) = sp4_stored("SP-2", Action::Hide, Some(sp3));
        apply_change(&api, sp4_exception("SP-2", &hash));
        assert_eq!(api.engine.current().spam_sigs.get(sig), Some(sp3));
        apply_change(&api, Change::Undo);
        assert_eq!(api.engine.current().spam_sigs.get(sig), Some(sp3));
    }

    /// A hybrid torrent named by its v2 hash: its hit is found under its
    /// primary hash, so Undo puts its signature back, and excepting a
    /// hybrid clone by that hash keeps its family held.
    #[test]
    fn sp4_a_hybrid_is_read_by_its_primary_hash() {
        use lodestar_filter::Action;
        use lodestar_filter::spam_sigs::Original;
        let hid = Original {
            rule: PackRule::Sp2,
            action: Action::Hide,
        };
        let (_dir, api, hash, sig) = sp4_stored_as("SP-2", Action::Hide, Some(hid), true);
        apply_change(&api, sp4_exception("SP-2", &hash));
        assert_eq!(api.engine.current().spam_sigs.get(sig), None);
        apply_change(&api, Change::Undo);
        assert_eq!(api.engine.current().spam_sigs.get(sig), Some(hid));
        let (_dir, api, hash, sig) = sp4_stored_as("SP-4", Action::Hide, Some(hid), true);
        apply_change(&api, sp4_exception("SP-2", &hash));
        assert_eq!(api.engine.current().spam_sigs.get(sig), Some(hid));
    }

    /// An exception of many hashes, past one read's chunk, with the
    /// original among them: its Undo puts the signature back, as one
    /// hash's does.
    #[test]
    fn sp4_undo_of_a_many_hash_exception() {
        use lodestar_filter::Action;
        use lodestar_filter::spam_sigs::Original;
        let hid = Original {
            rule: PackRule::Sp2,
            action: Action::Hide,
        };
        let (_dir, api, hash, sig) = sp4_stored("SP-2", Action::Hide, Some(hid));
        let mut hashes: Vec<String> = (0..lodestar_store::LATEST_HITS_CHUNK as u32 + 20)
            .map(|i| {
                let mut h = [0xaa; 20];
                h[..4].copy_from_slice(&i.to_le_bytes());
                hex(&h)
            })
            .collect();
        hashes.push(hex(&hash));
        let change = Change::AddException {
            rule: "SP-2".into(),
            what: MatchInput {
                hashes: Some(hashes),
                ..MatchInput::default()
            },
        };
        apply_change(&api, change);
        assert_eq!(api.engine.current().spam_sigs.get(sig), None);
        apply_change(&api, Change::Undo);
        assert_eq!(api.engine.current().spam_sigs.get(sig), Some(hid));
    }

    /// Releasing a clone, or excepting it by hash, frees only the clone:
    /// its own newest hit is SP-4's, so its original's signature stays and
    /// the rest of its family stays held.
    #[test]
    fn sp4_releasing_a_clone_keeps_its_family_held() {
        use lodestar_filter::Action;
        use lodestar_filter::spam_sigs::Original;
        let original = Original {
            rule: PackRule::Sp2,
            action: Action::Hide,
        };
        for change in ["release", "exception"] {
            let (_dir, api, hash, sig) = sp4_stored("SP-4", Action::Hide, Some(original));
            match change {
                // Nothing held and nothing of its own to release: gone.
                "release" => {
                    let c = Change::Release { hash: hex(&hash) };
                    if let Ok(a) = api.assess(&c, 1_000) {
                        assert!(api.apply(&c, a, 1_000).is_err());
                    }
                }
                _ => apply_change(&api, sp4_exception("SP-2", &hash)),
            }
            assert_eq!(
                api.engine.current().spam_sigs.get(sig),
                Some(original),
                "{change}"
            );
        }
    }

    /// A row of SP-4's set that didn't read at start is listed with the
    /// pack conditions, in `filter.stand_ins` and the overview (RP-5).
    #[test]
    fn an_unreadable_sp4_row_is_listed_with_the_pack_conditions() {
        let api = test_api(Store::open_in_memory(Default::default()).unwrap());
        let rows = vec![(
            format!("{}3", lodestar_filter::spam_sigs::PREFIX),
            Ok("not a row".to_owned()),
        )];
        assert_eq!(api.engine.current().load_spam_sigs(&rows).len(), 1);
        api.start_packs(500).unwrap();
        let record = api.store().setting_text(STAND_INS_KEY).unwrap().unwrap();
        assert!(record.contains("packs.sp4.row.3@500"), "{record}");
        let overview = api.overview().unwrap();
        assert!(
            overview
                .pack_conditions
                .contains(&"packs.sp4.row.3".to_owned()),
            "{:?}",
            overview.pack_conditions
        );
    }

    /// WK-10d: a remote worker's floor report isn't released here, and the
    /// answer says why rather than "not found".
    #[test]
    fn a_workers_floor_report_is_refused_with_its_reason() {
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        store.tombstone_from_worker(&[[4; 20]], 7, 1).unwrap();
        let api = test_api(store);
        let c = Change::Release {
            hash: hex(&[4; 20]),
        };
        let a = api.assess(&c, 1_000).unwrap();
        let err = api.apply(&c, a, 1_000).unwrap_err();
        assert_eq!(err.code(), "held_by_worker_floor");
        assert_eq!(
            api.store().held_among(&[[4; 20]]).unwrap(),
            vec![true],
            "still held"
        );
    }

    fn apply_change(api: &FiltersApi, change: Change) {
        let a = api.assess(&change, 1_000).unwrap();
        api.apply(&change, a, 1_000).unwrap();
    }

    /// Gives `api` a search index of everything its store holds, so a
    /// payload can be found by its signature.
    fn index_store(api: &mut FiltersApi) {
        let index = lodestar_search::SearchIndex::in_memory().unwrap();
        let mut w = index.writer(30 << 20).unwrap();
        while w.catch_up(&mut api.store(), 1000).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        api.index = Some(index.into());
    }

    /// An API whose store holds a single-file torrent per `(size, flags)`,
    /// indexed, and each torrent's payload signature.
    fn stored_payloads(
        torrents: &[(i64, i64)],
    ) -> (
        tempfile::TempDir,
        FiltersApi,
        Vec<lodestar_filter::PayloadSig>,
    ) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        let mut sigs = Vec::new();
        for (i, &(size, flags)) in torrents.iter().enumerate() {
            let dict: std::collections::BTreeMap<Vec<u8>, OwnedValue> = [
                (b"length".to_vec(), OwnedValue::Int(size)),
                (
                    b"name".to_vec(),
                    OwnedValue::Bytes(format!("file{i}.mkv").into_bytes()),
                ),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .collect();
            let raw = to_vec(&OwnedValue::Dict(dict.into_iter().collect()));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: flags,
                    source: lodestar_store::SourceId::new(0).unwrap(),
                }])
                .unwrap();
            let files = lodestar_classify::file_infos(
                &info.files,
                info.path_encoding,
                lodestar_classify::payload::Layout::of(&info),
            );
            sigs.push(lodestar_filter::payload_sig(&files).unwrap());
        }
        let mut api = test_api(store);
        index_store(&mut api);
        (dir, api, sigs)
    }

    fn payload_exception(rule: &str, sig: u64) -> Change {
        Change::AddException {
            rule: rule.into(),
            what: MatchInput {
                payload: Some(format!("{sig:016x}")),
                ..MatchInput::default()
            },
        }
    }

    /// Saving payload exceptions: each code, a hidden stored torrent, no
    /// search index, and the assessment answering the same for all.
    #[test]
    fn a_saved_exception_is_checked_on_apply() {
        let hidden = lodestar_store::flags::HIDDEN;
        let (_dir, mut api, sigs) =
            stored_payloads(&[(10_000, 0), (1_234_567_891, 0), (987_654_321, hidden)]);
        let (small, big, big_hidden) = (sigs[0], sigs[1], sigs[2]);
        assert!(!small.specific && big.specific && big_hidden.specific);
        let unknown = big.sig ^ 1;
        let cases = [
            (small.sig, Some("payload_not_specific")),
            (unknown, Some("payload_unknown")),
            (big.sig, None),
            (big_hidden.sig, None),
        ];
        // Assessed before anything is saved, all four read the same.
        let assessments: Vec<serde_json::Value> = cases
            .iter()
            .map(|&(sig, _)| {
                let a = api.assess(&payload_exception("SP-2", sig), 1_000).unwrap();
                assert!(a.weakening && a.confirm, "{sig:016x}");
                serde_json::to_value(&a).unwrap()
            })
            .collect();
        assert!(assessments.iter().all(|a| *a == assessments[0]));
        let mut saved = 0;
        for (sig, code) in cases {
            let applied = api.apply(
                &payload_exception("SP-2", sig),
                Assessment::default(),
                1_000,
            );
            match code {
                Some(code) => assert_eq!(applied.unwrap_err().code(), code, "{sig:016x}"),
                None => {
                    applied.unwrap();
                    saved += 1;
                }
            }
            let rows = api.store().rule_set().unwrap().exceptions.len();
            assert_eq!(rows, saved, "{sig:016x}");
        }
        // To a child-safety rule: refused, whatever is stored, before the
        // password is asked for.
        for (sig, _) in cases {
            let change = payload_exception("CS-4a", sig);
            let assessed = api.assess(&change, 1_000).unwrap_err();
            assert_eq!(assessed.code(), "exception_needs_hash");
            let applied = api.apply(&change, Assessment::default(), 1_000);
            assert_eq!(applied.unwrap_err().code(), "exception_needs_hash");
        }
        let locked = api.assess(&payload_exception("CS-8a", 1), 1_000);
        assert_eq!(locked.unwrap_err().code(), "invalid_exception");
        // With no search index nothing can be found: refused.
        api.index = None;
        let err = api
            .apply(
                &payload_exception("SP-2", big.sig),
                Assessment::default(),
                1_000,
            )
            .unwrap_err();
        assert_eq!(err.code(), "payload_unknown");
    }

    /// The save path reads stored torrents' files as judging does, over
    /// generated file lists with some files flagged as padding.
    #[test]
    fn saved_exception_view() {
        use lodestar_bencode::{OwnedValue, to_vec};
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
        // A small deterministic generator.
        let mut seed: u64 = 0x5eed;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        let mut views = Vec::new();
        for t in 0..12 {
            let files: Vec<OwnedValue> = (0..2 + next(4))
                .map(|i| {
                    let mut d = vec![
                        (
                            b"length".to_vec(),
                            OwnedValue::Int((1 + next(1 << 28)) as i64),
                        ),
                        (
                            b"path".to_vec(),
                            OwnedValue::List(vec![b(&format!("f{i}"))]),
                        ),
                    ];
                    if i > 0 && next(2) == 0 {
                        d.push((b"attr".to_vec(), b("p")));
                    }
                    OwnedValue::Dict(d.into_iter().collect())
                })
                .collect();
            let dict: std::collections::BTreeMap<Vec<u8>, OwnedValue> = [
                (b"files".to_vec(), OwnedValue::List(files)),
                (b"name".to_vec(), b(&format!("t{t}"))),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .collect();
            let raw = to_vec(&OwnedValue::Dict(dict.into_iter().collect()));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: lodestar_store::SourceId::new(0).unwrap(),
                }])
                .unwrap();
            let files = lodestar_classify::file_infos(
                &info.files,
                info.path_encoding,
                lodestar_classify::payload::Layout::of(&info),
            );
            views.push((
                lodestar_filter::payload_sig(&files).unwrap(),
                lodestar_filter::payload_sig_by_flags(&files),
            ));
        }
        assert!(views.iter().any(|(_, by_flags)| by_flags.is_some()));
        let mut api = test_api(store);
        index_store(&mut api);
        for (judged, by_flags) in &views {
            assert_eq!(
                api.payload_specific(judged.sig).unwrap(),
                Some(judged.specific)
            );
            if let Some(by_flags) = by_flags
                && views.iter().all(|(j, _)| j.sig != by_flags.sig)
            {
                assert_eq!(api.payload_specific(by_flags.sig).unwrap(), None);
            }
        }
    }

    /// The overview says when an exception, an override entry or its
    /// scope waits for the whole file list, and nothing when none does.
    #[test]
    fn the_overview_tells_when_an_entry_waits_for_files() {
        let waits = |add: &dyn Fn(&mut Store)| {
            let (_dir, api, _) = stored_payloads(&[]);
            add(&mut api.store());
            let o = api.overview().unwrap();
            let shown = serde_json::to_value(&o)
                .unwrap()
                .get("entries_wait_for_files")
                .is_some();
            assert_eq!(shown, o.entries_wait_for_files);
            shown
        };
        for (q, want) in [("alpha", false), ("alpha files:<9", true)] {
            assert_eq!(
                waits(&|s| {
                    s.add_exception("CS-4a", KIND_QUERY, q.as_bytes()).unwrap();
                }),
                want
            );
            for (kind, value, scope) in [(KIND_QUERY, q, None), (KIND_KEYWORD, "alpha", Some(q))] {
                assert_eq!(
                    waits(&|s| {
                        s.connection()
                            .execute(
                                "INSERT INTO override_list (kind, value, strength, scope, created_at)
                                 VALUES (?1, ?2, 0, ?3, 0)",
                                (kind, value.as_bytes(), scope),
                            )
                            .unwrap();
                    }),
                    want
                );
            }
        }
        // A Neutralize entry's scope waits where the missing files could
        // change it at all. An entry that has expired waits for nothing.
        for (strength, expires_at, want) in [
            (0, None, false),
            (1, None, true),
            (1, Some(i64::MAX), true),
            (1, Some(1), false),
        ] {
            assert_eq!(
                waits(&|s| {
                    s.connection()
                        .execute(
                            "INSERT INTO override_list
                                 (kind, value, strength, scope, created_at, expires_at)
                             VALUES (?1, CAST('alpha' AS BLOB), ?2, 'ext:nfo', 0, ?3)",
                            (KIND_KEYWORD, strength, expires_at),
                        )
                        .unwrap();
                }),
                want,
                "{strength} {expires_at:?}"
            );
        }
    }

    /// The overview's `never_applies` on stored exceptions of each kind,
    /// in the response, and without a search index. Nothing is removed.
    #[test]
    fn the_overview_marks_an_exception_that_never_applies() {
        let (_dir, mut api, sigs) = stored_payloads(&[(10_000, 0), (1_234_567_891, 0)]);
        let ids: Vec<i64> = {
            let mut store = api.store();
            [
                ("SP-2", KIND_PAYLOAD, sigs[0].sig.to_be_bytes().to_vec()),
                ("SP-2", KIND_PAYLOAD, sigs[1].sig.to_be_bytes().to_vec()),
                (
                    "SP-2",
                    KIND_PAYLOAD,
                    (sigs[1].sig ^ 1).to_be_bytes().to_vec(),
                ),
                ("CS-4a", KIND_HASHES, vec![9; 20]),
                ("CS-4a", KIND_PAYLOAD, sigs[1].sig.to_be_bytes().to_vec()),
                ("CS-8a", KIND_HASHES, vec![9; 20]),
                ("CS-8a", KIND_QUERY, b"alpha".to_vec()),
                ("CS-4a", KIND_QUERY, b"alpha".to_vec()),
            ]
            .iter()
            .map(|(rule, k, v)| store.add_exception(rule, *k, v).unwrap())
            .collect()
        };
        let marked = |api: &FiltersApi| -> Vec<(i64, bool)> {
            let o = api.overview().unwrap();
            o.exceptions
                .iter()
                .map(|e| (e.id, e.never_applies))
                .collect()
        };
        let want: Vec<(i64, bool)> = ids
            .iter()
            .map(|&id| (id, [0, 4, 5, 6].iter().any(|&i| id == ids[i])))
            .collect();
        assert_eq!(marked(&api), want);
        let o = api.overview().unwrap();
        let json = serde_json::to_value(&o.exceptions).unwrap();
        let fields: Vec<bool> = json
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e.get("never_applies").is_some())
            .collect();
        assert_eq!(
            fields,
            vec![true, false, false, false, true, true, true, false]
        );
        assert_eq!(api.store().rule_set().unwrap().exceptions.len(), 8, "kept");
        api.index = None;
        let none: Vec<(i64, bool)> = ids
            .iter()
            .map(|&id| (id, [4, 5, 6].iter().any(|&i| id == ids[i])))
            .collect();
        assert_eq!(marked(&api), none);
    }

    fn version_rows(api: &FiltersApi) -> Vec<Option<String>> {
        let store = api.store();
        pack_upgrade::APPLIED_KEYS
            .iter()
            .chain([&pack_upgrade::SEEDED_KEY])
            .map(|k| store.setting_text(k).unwrap())
            .collect()
    }

    fn pack(id: &str, on: bool) -> Change {
        Change::PackSwitch { id: id.into(), on }
    }

    /// RP-0 through the API: seeding before the first change (reported on
    /// a store with rules), SC-1's switch copied to SC-2, a wizard re-run
    /// and Undo/redo accepting nothing, and Undo after an acceptance
    /// leaving the versions.
    #[test]
    fn pack_versions_are_seeded_once_and_undo_leaves_them() {
        let mut store = old_store();
        // As before RP-0: scams on, SC-1 switched off.
        store.set_pack_switch("scams", true).unwrap();
        store.set_pack_switch("SC-1", false).unwrap();
        let api = test_api(store);
        api.start_packs(500).unwrap();
        let seeded = version_rows(&api);
        assert!(seeded.iter().all(Option::is_some), "{seeded:?}");
        assert!(
            api.store()
                .rule_set()
                .unwrap()
                .pack_switches
                .contains(&("SC-2".into(), false))
        );
        assert_eq!(
            api.engine.current().pack_versions.seeded_over_rules,
            Some(500),
            "seeding on a store with rules is reported"
        );
        assert_eq!(api.store().setting_text(STAND_INS_KEY).unwrap(), None);
        assert!(!api.engine.current().packs.is_on(PackRule::Sc2));
        // SC-2 has its own effect warning.
        assert!(api.assess(&pack("SC-2", false), 1_000).unwrap().weakening);
        assert!(!api.assess(&pack("SC-2", true), 1_000).unwrap().weakening);
        // The wizard turns malware on, then runs again: nothing changes.
        apply_change(&api, pack("malware", true));
        let on = version_rows(&api);
        apply_change(&api, pack("malware", true));
        assert_eq!(version_rows(&api), on);
        // Switched off, then Undo and redo: restoring "on" records nothing.
        apply_change(&api, pack("malware", false));
        let malware = || api.engine.current().packs.on.contains(&Pack::Malware);
        assert!(!malware());
        apply_change(&api, Change::Undo);
        assert!(malware());
        apply_change(&api, Change::Undo);
        assert!(!malware());
        apply_change(&api, Change::Undo);
        assert!(malware());
        assert_eq!(version_rows(&api), on);
        // An acceptance, then Undo: the versions stay.
        let accepted = api.accept_pack_versions(&[PackRule::Mw2], 2_000).unwrap();
        let rows = version_rows(&api);
        assert_eq!(rows[0].as_deref(), Some(accepted.encode().as_str()));
        apply_change(&api, Change::Undo);
        assert_eq!(version_rows(&api), rows);
        // The marker still carries the report.
        assert_eq!(rows[2].as_deref(), Some("rules@500"));
    }

    fn widened(c: &lodestar_filter::packs::Ctx<'_>) -> bool {
        c.matches(PackRule::Mw2) || c.name().contains("WIDEN")
    }

    fn real_mw2(c: &lodestar_filter::packs::Ctx<'_>) -> bool {
        c.matches(PackRule::Mw2)
    }

    /// The built-in manifest with MW-2 widened at version 2.
    fn bumped() -> Arc<lodestar_filter::packs::manifest::Manifest> {
        use lodestar_filter::packs::manifest::{Code, Direction, Manifest, RuleEntry, Version};
        let b = Manifest::builtin();
        let v = |version, f: fn(&lodestar_filter::packs::Ctx<'_>) -> bool| Version {
            version,
            direction: Direction::Widens,
            action: Action::Hide,
            code: Some(Code::Fn(f)),
        };
        let mut entries: Vec<RuleEntry> = PackRule::ALL
            .into_iter()
            .filter(|r| *r != PackRule::Mw2)
            .map(|r| b.entry(r).clone())
            .collect();
        entries.push(RuleEntry::new(
            PackRule::Mw2,
            true,
            vec![v(1, real_mw2), v(2, widened)],
        ));
        Arc::new(Manifest::new(entries).unwrap())
    }

    /// A store from before RP-DEF: its creating migration wrote no fresh
    /// marker.
    fn old_store() -> Store {
        let mut store = Store::open_in_memory(Default::default()).unwrap();
        store
            .update_settings_text(&[], &[pack_upgrade::FRESH_KEY])
            .unwrap();
        store
    }

    fn applied_record(api: &FiltersApi) -> pack_upgrade::Applied {
        let rows = version_rows(api);
        assert_eq!(rows[0], rows[1]);
        pack_upgrade::Applied::decode(rows[0].as_deref().unwrap()).unwrap()
    }

    /// RP-DEF: packs that are off on an existing install are offered, not
    /// flipped; turning one on through the preview and apply records its
    /// rules at their current versions, so nothing of it is pending.
    #[test]
    fn turning_a_pack_on_through_preview_and_apply_records_its_current_versions() {
        let api = test_api(old_store());
        api.engine.update_engine(|e| e.manifest = bumped());
        api.start_packs(500).unwrap();
        let e = api.engine.current();
        assert!(!e.packs.on.contains(&Pack::Malware), "not flipped");
        assert_eq!(applied_record(&api).get(PackRule::Mw2), Some(1));
        let change = pack("malware", true);
        let preview = api.assess(&change, 1_000).unwrap();
        assert!(!preview.weakening);
        api.apply(&change, preview, 1_000).unwrap();
        let e = api.engine.current();
        assert!(e.packs.on.contains(&Pack::Malware));
        let rec = applied_record(&api);
        for r in PackRule::ALL
            .into_iter()
            .filter(|r| r.pack() == Pack::Malware)
        {
            let current = e.manifest.entry(r).current().version;
            assert_eq!(rec.get(r), Some(current), "{}", r.id());
            assert!(!e.pack_versions.state(r).pending(), "{}", r.id());
        }
        assert_eq!(rec.get(PackRule::Mw2), Some(2));
        // The other packs stay off, with their explicit rows.
        let set = api.store().rule_set().unwrap();
        assert!(set.pack_switches.contains(&("spam".into(), false)));
    }

    /// RP-DEF: the API's seeding fallback seeds a fresh store as the
    /// pipeline's start does: every pack on at current versions.
    #[test]
    fn the_seeding_fallback_seeds_a_fresh_store_with_every_pack_on() {
        let api = test_api(Store::open_in_memory(Default::default()).unwrap());
        api.engine.update_engine(|e| e.manifest = bumped());
        api.start_packs(500).unwrap();
        let e = api.engine.current();
        assert!(Pack::ALL.iter().all(|p| e.packs.on.contains(p)));
        assert_eq!(applied_record(&api).get(PackRule::Mw2), Some(2));
        assert!(!e.pack_versions.state(PackRule::Mw2).pending());
        // Turning a pack off is weakening, as any other.
        assert!(api.assess(&pack("spam", false), 1_000).unwrap().weakening);
    }

    /// With a version really pending: a wizard re-run, Undo and redo leave
    /// it pending; acceptance switches it, and neither it nor the
    /// stand-in re-judge after it releases a hold the new version
    /// wouldn't make.
    #[test]
    fn a_pending_version_stays_pending_until_accepted_and_nothing_is_released() {
        let store = Store::open_in_memory(Default::default()).unwrap();
        let api = test_api(store);
        api.engine.update_engine(|e| e.manifest = bumped());
        api.start_packs(500).unwrap();
        let pending = || {
            api.engine
                .current()
                .pack_versions
                .state(PackRule::Mw2)
                .pending()
        };
        apply_change(&api, pack("malware", true));
        assert!(!pending(), "off → on records the current version");
        apply_change(&api, pack("MW-2", false));
        // Back to before the switch-on, by hand: MW-2 at version 1 again.
        {
            let mut store = api.store();
            let seed = pack_upgrade::seed_record(&api.engine.current().manifest).encode();
            store
                .set_settings_text(&[
                    (pack_upgrade::APPLIED_KEYS[0], &seed),
                    (pack_upgrade::APPLIED_KEYS[1], &seed),
                ])
                .unwrap();
            api.reload(&store).unwrap();
        }
        assert!(pending());
        // Undo restores MW-2 "on"; redo and Undo again: still pending.
        for _ in 0..3 {
            apply_change(&api, Change::Undo);
        }
        assert!(api.engine.current().packs.is_on(PackRule::Mw2));
        assert!(pending(), "Undo accepts nothing");
        // The wizard runs again with malware on: still pending.
        apply_change(&api, pack("malware", true));
        assert!(pending(), "on → on accepts nothing");
        // Holds made under version 1 that version 2 wouldn't change.
        {
            let store = api.store();
            let c = store.connection();
            c.execute(
                "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                 VALUES (?1, 'MW-2', NULL, 1, 9999999999)",
                [vec![1u8; 20]],
            )
            .unwrap();
            c.execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'MW-2', 1)",
                [vec![2u8; 20]],
            )
            .unwrap();
        }
        let count = |table: &str| -> i64 {
            api.store()
                .connection()
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        api.accept_pack_versions(&[PackRule::Mw2], 2_000).unwrap();
        assert!(!pending());
        let _ = api.undo_stand_ins(2_000, true);
        assert_eq!((count("quarantine"), count("tombstones")), (1, 1));
        // Undo after the acceptance leaves it accepted.
        apply_change(&api, Change::Undo);
        assert!(!pending());
    }

    /// A version-state condition is recorded in `filter.stand_ins`, and
    /// cleared when it's gone; other entries are left alone.
    #[test]
    fn pack_conditions_are_recorded_beside_stand_ins() {
        let mut store = Store::open_in_memory(Default::default()).unwrap();
        store
            .set_settings_text(&[(STAND_INS_KEY, "U-3@100"), (pack_upgrade::SEEDED_KEY, "1")])
            .unwrap();
        let api = test_api(store);
        api.start_packs(700).unwrap();
        let record = || api.store().setting_text(STAND_INS_KEY).unwrap();
        assert_eq!(record().as_deref(), Some("U-3@100 packs.lost@700"));
        // Still lost at the next change: the first time is kept.
        apply_change(&api, pack("malware", true));
        assert_eq!(record().as_deref(), Some("U-3@100 packs.lost@700"));
        api.accept_pack_versions(&PackRule::ALL, 800).unwrap();
        assert_eq!(record().as_deref(), Some("U-3@100"));
    }

    /// An Undo step saved before RP-0 gives SC-2 SC-1's switch and
    /// exceptions, as seeding did.
    #[test]
    fn undo_to_a_set_from_before_rp0_copies_sc1_to_sc2() {
        let mut store = Store::open_in_memory(Default::default()).unwrap();
        let old = json!({
            "rules": [], "overrides": [], "allow": [], "core": [],
            "packs": [["scams", true], ["SC-1", false]],
            "exceptions": [{"id": 4, "rule": "SC-1", "kind": 2, "value": hex(b"robux")}],
        });
        store.save_previous(old.to_string().as_bytes()).unwrap();
        let api = test_api(store);
        apply_change(&api, Change::Undo);
        let set = api.store().rule_set().unwrap();
        assert!(set.pack_switches.contains(&("SC-2".into(), false)));
        let sc2: Vec<_> = set.exceptions.iter().filter(|e| e.rule == "SC-2").collect();
        assert_eq!(sc2.len(), 1);
        assert_eq!(sc2[0].value, b"robux");
        let e = api.engine.current();
        assert!(!e.packs.is_on(PackRule::Sc2));
    }

    /// RP-DEF: an Undo to a rule set saved before RP-DEF (no pack rows)
    /// returns to that set's off state, and nothing seeds the packs on
    /// again at the next start.
    #[test]
    fn undo_to_a_set_from_before_rp_def_is_off_and_stays_off() {
        let api = test_api(Store::open_in_memory(Default::default()).unwrap());
        api.start_packs(500).unwrap();
        assert!(
            Pack::ALL
                .iter()
                .all(|p| api.engine.current().packs.on.contains(p))
        );
        let old = json!({
            "rules": [], "overrides": [], "allow": [], "core": [], "packs": [], "exceptions": [],
        });
        api.store()
            .save_previous(old.to_string().as_bytes())
            .unwrap();
        apply_change(&api, Change::Undo);
        let off = |api: &FiltersApi| {
            let e = api.engine.current();
            assert!(PackRule::ALL.iter().all(|r| !e.packs.is_on(*r)));
            assert!(api.store().rule_set().unwrap().pack_switches.is_empty());
        };
        off(&api);
        api.start_packs(600).unwrap();
        off(&api);
        assert!(
            pack_upgrade::ensure_seeded(
                &mut api.store(),
                &lodestar_filter::packs::manifest::Manifest::builtin(),
                700
            )
            .unwrap()
            .is_none()
        );
        off(&api);
    }

    /// A full re-mark is cleared only if no shutdown and no rule change
    /// came while it marked; otherwise it stays for the next start.
    #[test]
    fn a_full_remark_stopped_or_overtaken_stays_pending() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        set_pending_requeues(&mut store, &Pending::All).unwrap();
        let api = test_api(store);
        // A shutdown during the marking.
        ALL_MARKED.with(|h| h.set(Some(|api| api.shutdown.cancel())));
        assert!(api.resume_requeues(0).is_err());
        assert_eq!(pending_requeues(&api.store()).unwrap(), Pending::All);
        // The next start: the same file, a new shutdown token.
        drop(api);
        let api = test_api(Store::open(dir.path().join("t.db"), Default::default()).unwrap());
        // A rule change during the marking: a new generation.
        ALL_MARKED.with(|h| {
            h.set(Some(|api| {
                api.store().bump_class_gen().unwrap();
            }))
        });
        assert_eq!(api.resume_requeues(0).unwrap(), 1);
        assert_eq!(pending_requeues(&api.store()).unwrap(), Pending::All);
        // An older binary ran meanwhile: it doesn't know the full re-mark's
        // key, so it kept its own list beside it.
        api.store()
            .set_settings_text(&[(REQUEUE_PENDING, r#"["old"]"#)])
            .unwrap();
        assert_eq!(pending_requeues(&api.store()).unwrap(), Pending::All);
        // Undisturbed: done, so cleared, the list it covers too.
        ALL_MARKED.with(|h| h.set(None));
        assert_eq!(api.resume_requeues(0).unwrap(), 1);
        assert_eq!(pending_requeues(&api.store()).unwrap(), texts(&[]));
        assert_eq!(api.store().setting_text(REQUEUE_ALL).unwrap(), None);
        assert_eq!(api.store().setting_text(REQUEUE_PENDING).unwrap(), None);
    }

    /// One pending re-queue failing every time doesn't hold up the rest:
    /// it stays, and the others are done and cleared.
    #[test]
    fn a_failing_requeue_does_not_block_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        for q in ["fails", "lexb", "lexb", "other"] {
            push_pending_requeue(&mut store, q).unwrap();
        }
        assert_eq!(
            pending_requeues(&store).unwrap(),
            texts(&["fails", "lexb", "other"])
        );
        let api = test_api(store);
        FAIL_REQUEUE.with(|f| *f.borrow_mut() = Some("fails".into()));
        assert_eq!(api.resume_requeues(0).unwrap(), 2);
        assert_eq!(pending_requeues(&api.store()).unwrap(), texts(&["fails"]));
        // Only the shutdown stops the loop.
        api.shutdown.cancel();
        push_pending_requeue(&mut api.store(), "lexb").unwrap();
        assert!(api.resume_requeues(0).is_err());
        assert_eq!(
            pending_requeues(&api.store()).unwrap(),
            texts(&["fails", "lexb"])
        );
    }

    /// `correct` judges the torrent in each of its readings: a rule that
    /// matches only a reading of the kept name in its legacy encoding holds
    /// it.
    #[test]
    fn correct_judges_every_reading() {
        use lodestar_bencode::{OwnedValue, to_vec};
        use lodestar_filter::TermSet;
        let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
        let name = "Caf\u{e9}";
        let read = gbk.decode(name.as_bytes()).into_owned();
        let word = read.trim_start_matches("Caf").to_owned();
        let dict = |entries: Vec<(&str, OwnedValue)>| {
            OwnedValue::Dict(
                entries
                    .into_iter()
                    .map(|(k, v)| (k.as_bytes().to_vec(), v))
                    .collect(),
            )
        };
        let file = dict(vec![
            ("length", OwnedValue::Int(900 << 20)),
            (
                "path",
                OwnedValue::List(vec![OwnedValue::Bytes(
                    gbk.encode_exact("第一集.mp4").unwrap(),
                )]),
            ),
        ]);
        let raw = to_vec(&dict(vec![
            ("files", OwnedValue::List(vec![file])),
            ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
            ("piece length", OwnedValue::Int(1 << 20)),
            ("pieces", OwnedValue::Bytes(vec![0; 20])),
        ]));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        assert_eq!(info.legacy_encoding, gbk);
        assert_eq!(info.name.decode(), name);
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: lodestar_store::SourceId::new(0).unwrap(),
            }])
            .unwrap();
        let hash = info.primary_hash().0;
        let mut engine = Engine::new(Core::new(
            Lists {
                sexual: TermSet::of(&["lexa"]),
                child_roles: TermSet::of(&["rolea"]),
                codes: TermSet::of(&["codex"]),
            },
            CsList::default(),
            Switches::default(),
        ));
        engine.rules = lodestar_filter::RuleList::from(vec![lodestar_filter::UserRule {
            id: 1,
            query: lodestar_search::parse(&word).unwrap(),
            action: lodestar_filter::Action::Quarantine,
            enabled: true,
            shadow_until: None,
            unless: None,
        }]);
        let api = FiltersApi {
            store: Arc::new(Mutex::new(store)),
            engine: Arc::new(Handle::new(engine)),
            held: Default::default(),
            sealer: None,
            ips: Default::default(),
            index: None,
            reenrich: Default::default(),
            jobs: Default::default(),
            quarantine_secs: 86_400,
            shutdown: Default::default(),
            adult_sources: 0,
        };
        let r = api.correct(&CorrectBody {
            hash: hash.iter().map(|b| format!("{b:02x}")).collect(),
            adult: Some(true),
            not_junk: false,
        });
        assert_eq!(r.unwrap().held_by.as_deref(), Some("U-1"));
    }

    /// A hold counts for the hash paired with its own, and a release, by
    /// hash, of many, of a rule or by judging again, lets intake fetch both again, whether
    /// the pair's record stays (the core's hold) or goes with the hold.
    #[test]
    fn a_release_lets_both_hashes_be_fetched() {
        let (a, b) = ([0x5a; 20], [0x5b; 20]);
        for (rule, table, how) in [
            ("CS-4a", "tombstones", 0),
            ("P-1", "tombstones", 0),
            ("P-1", "quarantine", 0),
            ("P-1", "tombstones", 1),
            ("P-1", "tombstones", 2),
            ("P-1", "quarantine", 2),
            ("P-1", "quarantine", 3),
        ] {
            let (_dir, api, _) = sig_library(&["Plain"]);
            {
                let store = api.store();
                let c = store.connection();
                c.execute(
                    "INSERT INTO swarm_pair_keys (k, sealed)
                     VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))",
                    [&a[..], &b[..]],
                )
                .unwrap();
                let ends = if table == "quarantine" {
                    ", expires_at"
                } else {
                    ""
                };
                let end = if table == "quarantine" { ", 1" } else { "" };
                c.execute(
                    &format!("INSERT INTO {table} (hash, rule, at{ends}) VALUES (?1, ?2, 0{end})"),
                    lodestar_store::rusqlite::params![&a[..], rule],
                )
                .unwrap();
            }
            api.held.insert(a);
            api.held.insert(b);
            match how {
                0 => assert!(api.release(&mut api.store(), a).unwrap()),
                1 => api.release_many(&mut api.store(), &[a]).unwrap(),
                2 => {
                    let n = api.release_rules(&mut api.store(), &[rule.into()]);
                    assert_eq!(n.unwrap(), 1);
                }
                _ => {
                    let mut done = Default::default();
                    api.rejudge(rule, (0, 1), 2, &mut done).unwrap();
                    assert_eq!(done.released, 1);
                }
            }
            assert!(
                !api.held.contains(&a) && !api.held.contains(&b),
                "{rule} in {table}, {how}"
            );
        }
    }

    /// A hash that something else still holds when its entry goes, taken
    /// back or settled out of a file, is refused by intake at once: its row
    /// is new, and the set intake asks doesn't have it.
    #[test]
    fn intake_refuses_what_still_holds_once_an_entry_goes() {
        let (_dir, api, _) = sig_library(&["Plain"]);
        let (mine, files, free) = ([0x5a; 20], [0x5b; 20], [0x5c; 20]);
        let hex = |h: [u8; 20]| h.iter().map(|b| format!("{b:02x}")).collect::<String>();
        {
            let mut store = api.store();
            store.report_cs_hashes(&[mine], 1, 1).unwrap();
            store.sync_floor_file("f.txt", &[files, free], 1).unwrap();
            store.sync_floor_file("f.txt", &[], 2).unwrap();
            for h in [mine, files] {
                store
                    .connection()
                    .execute(
                        "INSERT INTO cs_drop_reports (hash, rule, at)
                         VALUES (?1, 'worker-floor:7', 5)",
                        [&h[..]],
                    )
                    .unwrap();
            }
        }
        assert!(!api.held.contains(&mine) && !api.held.contains(&files));
        for change in [
            Change::RemoveCs1 {
                hashes: vec![hex(mine)],
            },
            Change::ResolveFloorRemoval {
                source: "file:f.txt".into(),
                hashes: Some(vec![hex(files), hex(free)]),
                remove: true,
            },
        ] {
            api.apply(&change, Assessment::default(), 9).unwrap();
        }
        assert!(api.held.contains(&mine) && api.held.contains(&files));
        assert!(!api.held.contains(&free));
    }

    /// `correct` marks a new hold before its store write: at the mark the
    /// store doesn't hold it yet, and a release's M landing there (reading
    /// the store as not holding it) can't make it fetchable. After the
    /// write's reconcile it's held, as the store has it, with no mark left.
    #[test]
    fn correct_marks_a_new_hold_before_its_write() {
        use lodestar_bencode::{OwnedValue, to_vec};
        use lodestar_filter::TermSet;
        use std::sync::atomic::AtomicUsize;
        static HOOKS: AtomicUsize = AtomicUsize::new(0);
        fn marked(store: &Store, held: &HeldSet, hs: &[[u8; 20]]) {
            HOOKS.fetch_add(1, Ordering::Relaxed);
            assert!(!hs.is_empty() && held.pending_len() > 0);
            assert!(
                store.held_among(hs).unwrap().iter().all(|h| !h),
                "marked before the write"
            );
            held.remove_released(hs, |hs| store.held_among(hs)).unwrap();
            assert!(hs.iter().all(|h| held.contains(h)), "pending, so refused");
        }
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        let name = "Holiday Rolea one two three four five six seven eight nine Lexa.mp4";
        let raw = to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                (
                    b"name".to_vec(),
                    OwnedValue::Bytes(name.as_bytes().to_vec()),
                ),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .collect(),
        ));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: lodestar_store::SourceId::new(0).unwrap(),
            }])
            .unwrap();
        let hash = info.primary_hash().0;
        let api = FiltersApi {
            store: Arc::new(Mutex::new(store)),
            // Stand-in terms: only the Adult-only CS-5a catches them.
            engine: Arc::new(Handle::new(Engine::new(Core::new(
                Lists {
                    sexual: TermSet::of(&["lexa"]),
                    child_roles: TermSet::of(&["rolea"]),
                    codes: TermSet::of(&["codex"]),
                },
                CsList::default(),
                Switches::default(),
            )))),
            held: Default::default(),
            sealer: None,
            ips: Default::default(),
            index: None,
            reenrich: Default::default(),
            jobs: Default::default(),
            quarantine_secs: 86_400,
            shutdown: Default::default(),
            adult_sources: 0,
        };
        api.held.insert(hash);
        CORRECT_MARKED.set(Some(marked));
        let r = api.correct(&CorrectBody {
            hash: hash.iter().map(|b| format!("{b:02x}")).collect(),
            adult: Some(true),
            not_junk: false,
        });
        CORRECT_MARKED.set(None);
        assert_eq!(r.unwrap().held_by.as_deref(), Some("CS-5a"));
        assert_eq!(HOOKS.load(Ordering::Relaxed), 1, "the hook ran");
        assert!(api.held.contains(&hash));
        assert_eq!(api.held.pending_len(), 0);
        let stored: HashSet<_> = api
            .store()
            .filter_state()
            .unwrap()
            .held
            .into_iter()
            .map(|(h, _)| h)
            .collect();
        assert_eq!(api.held.snapshot(), stored);
    }

    fn done() -> ApiResult<Assessment> {
        Ok(Assessment::default())
    }

    #[test]
    fn a_cancelled_preview_reports_cancelled() {
        let jobs = PreviewJobs::default();
        let (_, job) = jobs.start().unwrap();
        assert_eq!(job.status().state, JobState::Running);
        job.progress.cancel();
        job.run(|p| p.step(1).map(|()| Assessment::default()));
        let st = job.status();
        assert_eq!(st.state, JobState::Cancelled);
        assert_eq!((st.error, st.status), (None, None));
        let (_, other) = jobs.start().unwrap();
        other.run(|_| Err(conflict("floor_locked", "x")));
        assert_eq!(other.status().state, JobState::Failed);
        assert_eq!(other.status().status, Some(409));
    }

    #[test]
    fn at_most_four_previews_run_at_once() {
        let jobs = PreviewJobs::default();
        let started: Vec<_> = (0..MAX_JOBS).map(|_| jobs.start().unwrap()).collect();
        let err = jobs.start().unwrap_err();
        assert_eq!(err.status(), StatusCode::TOO_MANY_REQUESTS);
        // One finishing frees a slot.
        started[0].1.run(|_| done());
        assert!(jobs.start().is_ok());
    }

    #[test]
    fn a_panicking_preview_finishes_with_a_500_and_frees_its_slot() {
        let jobs = PreviewJobs::default();
        let (id, job) = jobs.start().unwrap();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            job.run(|_| panic!("boom"));
        }));
        assert!(caught.is_err());
        let job = jobs.get(id).unwrap();
        assert!(job.finished_at().is_some());
        let result = job.result.lock().unwrap();
        let err = result.as_ref().unwrap().as_ref().unwrap_err();
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
        drop(result);
        for _ in 0..MAX_JOBS {
            jobs.start().unwrap();
        }
    }

    #[test]
    fn finished_previews_expire_and_are_capped() {
        let jobs = PreviewJobs::default();
        let (id, job) = jobs.start().unwrap();
        job.run(|_| done());
        assert!(jobs.get(id).is_ok());
        // Ten minutes on, it's gone on read.
        let old = Instant::now()
            .checked_sub(JOB_KEEP + Duration::from_secs(1))
            .unwrap();
        *job.finished.lock().unwrap() = Some(old);
        assert_eq!(jobs.get(id).unwrap_err().status(), StatusCode::NOT_FOUND);

        // At most 64 kept; the oldest finished go first, running ones stay.
        let (running, _) = jobs.start().unwrap();
        let mut first = None;
        for _ in 0..(MAX_RETAINED + 10) {
            let (id, job) = jobs.start().unwrap();
            job.run(|_| done());
            first.get_or_insert(id);
        }
        assert!(jobs.jobs().len() <= MAX_RETAINED);
        assert!(jobs.get(running).is_ok(), "a running job is never evicted");
        assert!(
            jobs.get(first.unwrap()).is_err(),
            "the oldest finished went"
        );
    }

    /// `n` decisions by `rule` inside the replay window of `now` 1,000.
    fn hits(api: &FiltersApi, rule: &str, n: u8) {
        let hashes: Vec<[u8; 20]> = (0..n).map(|i| [0xA0 + i; 20]).collect();
        let filtered: Vec<lodestar_store::Filtered<'_>> = hashes
            .iter()
            .map(|h| lodestar_store::Filtered {
                hashes: std::slice::from_ref(h),
                rule,
                action: Action::Quarantine.code(),
                held: None,
                sealed: None,
                evidence: &[],
                at: 1_000,
                expires_at: 0,
                adult_hold: false,
            })
            .collect();
        api.store()
            .write(&lodestar_store::WriteBatch {
                filtered: &filtered,
                ..Default::default()
            })
            .unwrap();
    }

    fn applied(api: &FiltersApi, change: Change) -> ApplyResponse {
        let a = api.assess(&change, 1_000).unwrap();
        api.apply(&change, a, 1_000).unwrap()
    }

    fn undo_of(api: &FiltersApi) -> Assessment {
        let a = api.assess(&Change::Undo, 1_000).unwrap();
        // Unchanged by the preview (§2.39).
        assert!(a.weakening && a.confirm);
        assert!(
            a.warning
                .as_deref()
                .is_some_and(|w| w.starts_with("Undo puts back"))
        );
        assert!(a.preview.estimate);
        // Undo never touches the floor.
        assert_eq!(a.preview.removed_from_floor, 0);
        a
    }

    fn undo_preview_of(api: &FiltersApi) -> Preview {
        undo_of(api).preview
    }

    fn loosens(api: &FiltersApi) -> bool {
        undo_of(api).loosens_child_safety
    }

    fn core(rule: &str, on: bool) -> Change {
        Change::CoreSwitch {
            rule: rule.into(),
            on,
        }
    }

    fn by_hash(hash: [u8; 20]) -> MatchInput {
        MatchInput {
            hashes: Some(vec![hex(&hash)]),
            ..MatchInput::default()
        }
    }

    fn memory_api() -> FiltersApi {
        test_api(Store::open_in_memory(Default::default()).unwrap())
    }

    /// An apply that fails after its change to the core committed still
    /// brings the engine up to the store's core, so the core re-judge
    /// (which waits for that) isn't left waiting.
    #[test]
    fn a_failed_apply_leaves_the_engine_at_the_stores_core() {
        let api = memory_api();
        apply_change(&api, core("CS-3a", false));
        FAIL_AFTER_CHANGE.with(|f| f.set(true));
        let failed = api.apply(&core("CS-3a", true), Assessment::default(), 1);
        FAIL_AFTER_CHANGE.with(|f| f.set(false));
        assert!(failed.is_err());
        let store = api.store();
        let epoch = store
            .setting_i64(lodestar_store::CORE_EPOCH_KEY)
            .unwrap()
            .unwrap();
        assert!(epoch > 0, "the change committed");
        assert_eq!(api.engine.current().core_epoch, epoch);
        // And the pass it put due can run with this engine.
        assert!(store.core_switch("CS-3a").unwrap());
    }

    /// An Undo that puts back a child-safety rule switched off counts
    /// that rule's catches (X-safety-undo-danger).
    #[test]
    fn undo_that_switches_a_cs_rule_back_off_counts_its_catches() {
        let api = memory_api();
        hits(&api, "CS-3a", 2);
        hits(&api, "CS-4a", 1);
        apply_change(&api, core("CS-3a", false));
        apply_change(&api, core("CS-3a", true));
        let p = undo_preview_of(&api);
        assert_eq!((p.core_caught_30d, p.caught_30d), (2, 2), "{p:?}");
        assert_eq!(p.per_day, 2.0 / 30.0);
        assert!(loosens(&api));
    }

    /// One that puts back an exception to a child-safety rule counts that
    /// rule's catches.
    #[test]
    fn undo_that_puts_back_a_cs_exception_counts_its_catches() {
        let api = memory_api();
        hits(&api, "CS-3a", 3);
        let id = applied(
            &api,
            Change::AddException {
                rule: "CS-3a".into(),
                what: by_hash([0x11; 20]),
            },
        )
        .id
        .expect("an exception id");
        apply_change(&api, Change::RemoveException { id });
        let p = undo_preview_of(&api);
        assert_eq!((p.core_caught_30d, p.caught_30d), (3, 3), "{p:?}");
        assert!(loosens(&api));
    }

    /// One that puts back an override counts every rule it could bypass,
    /// the unlocked child-safety rules included.
    #[test]
    fn undo_that_puts_back_an_override_counts_the_cs_rules_it_bypasses() {
        let api = memory_api();
        hits(&api, "CS-4a", 2);
        hits(&api, "MW-1", 1);
        let id = applied(
            &api,
            Change::AddOverride {
                what: by_hash([0x12; 20]),
                neutralize: false,
                scope: None,
                expires_days: None,
                shadow_days: None,
            },
        )
        .id
        .expect("an override id");
        apply_change(&api, Change::RemoveOverride { id });
        let p = undo_preview_of(&api);
        assert_eq!((p.core_caught_30d, p.caught_30d), (2, 3), "{p:?}");
        assert!(loosens(&api));
    }

    /// A pack loosened by Undo counts, but not as child safety.
    #[test]
    fn undo_that_switches_a_pack_back_off_is_not_child_safety() {
        let api = memory_api();
        hits(&api, "MW-1", 2);
        hits(&api, "CS-3a", 1);
        apply_change(&api, pack("malware", false));
        apply_change(&api, pack("malware", true));
        let p = undo_preview_of(&api);
        assert_eq!((p.core_caught_30d, p.caught_30d), (0, 2), "{p:?}");
        assert!(!loosens(&api));
    }

    /// An Undo that only strengthens (it switches a child-safety rule
    /// back on, takes an exception away) counts nothing.
    #[test]
    fn undo_that_only_strengthens_counts_nothing() {
        let api = memory_api();
        hits(&api, "CS-3a", 2);
        hits(&api, "CS-4a", 2);
        apply_change(&api, core("CS-3a", false));
        assert!(!loosens(&api));
        let p = undo_preview_of(&api);
        assert_eq!(
            p,
            Preview {
                estimate: true,
                ..Preview::default()
            }
        );

        let api = memory_api();
        hits(&api, "CS-3a", 2);
        apply_change(
            &api,
            Change::AddException {
                rule: "CS-3a".into(),
                what: by_hash([0x13; 20]),
            },
        );
        let p = undo_preview_of(&api);
        assert_eq!((p.core_caught_30d, p.caught_30d, p.quarantine), (0, 0, 0));
        assert!(!loosens(&api));
    }

    /// With nothing kept, or a kept set that can't be read, the preview is
    /// the all-zero estimate, and assessing never fails.
    #[test]
    fn undo_preview_falls_back_to_the_estimate() {
        let estimate = Preview {
            estimate: true,
            ..Preview::default()
        };
        let api = memory_api();
        hits(&api, "CS-3a", 2);
        assert_eq!(undo_preview_of(&api), estimate, "nothing kept");
        assert!(!loosens(&api));
        apply_change(&api, core("CS-3a", false));
        apply_change(&api, core("CS-3a", true));
        assert!(loosens(&api), "readable: it would switch CS-3a off");
        api.store().save_previous(b"{not json").unwrap();
        assert_eq!(undo_preview_of(&api), estimate, "unreadable");
        assert!(!loosens(&api));
        // Apply still refuses it as before.
        let a = api.assess(&Change::Undo, 1_000).unwrap();
        assert!(api.apply(&Change::Undo, a, 1_000).is_err());
    }

    /// The flag doesn't depend on catches: an Undo that switches off a
    /// child-safety rule that caught nothing still loosens child safety,
    /// though every count is 0.
    #[test]
    fn undo_that_switches_off_a_cs_rule_with_no_catches_still_loosens() {
        let api = memory_api();
        hits(&api, "MW-1", 1);
        apply_change(&api, core("CS-5a", false));
        apply_change(&api, core("CS-5a", true));
        let a = undo_of(&api);
        assert!(a.loosens_child_safety);
        assert_eq!((a.preview.core_caught_30d, a.preview.caught_30d), (0, 0));

        // An exception put back on a child-safety rule, no catches either.
        let api = memory_api();
        let id = applied(
            &api,
            Change::AddException {
                rule: "CS-5a".into(),
                what: by_hash([0x14; 20]),
            },
        )
        .id
        .unwrap();
        apply_change(&api, Change::RemoveException { id });
        assert!(loosens(&api));
    }

    /// The flag means the same for the other changes that loosen child
    /// safety (X-safety-toggles' list), and is false for the rest.
    #[test]
    fn the_flag_marks_every_change_that_loosens_child_safety() {
        let api = memory_api();
        let flag = |change: Change| api.assess(&change, 1_000).unwrap().loosens_child_safety;
        assert!(flag(core("CS-4a", false)), "a CS rule off");
        assert!(!flag(core("CS-4a", true)), "a CS rule on (already on)");
        assert!(!flag(pack("malware", false)), "a pack off");
        let exception = |rule: &str| Change::AddException {
            rule: rule.into(),
            what: by_hash([0x15; 20]),
        };
        assert!(flag(exception("CS-4a")), "an exception to a CS rule");
        assert!(!flag(exception("MW-1")), "an exception to a pack rule");
        assert!(
            flag(Change::AddOverride {
                what: by_hash([0x16; 20]),
                neutralize: false,
                scope: None,
                expires_days: None,
                shadow_days: None,
            }),
            "an override can bypass the CS core"
        );
        assert!(
            flag(Change::RemoveCs1 {
                hashes: vec![hex(&[0x17; 20])],
            }),
            "confirmed abuse leaves the floor"
        );
        assert!(!flag(Change::AddAllow {
            query: "type:movie".into()
        }));

        // Release and False positive: by the rule that holds it.
        for (rule, cs) in [("CS-4a", true), ("MW-4", false)] {
            let api = memory_api();
            let hash = [0x18; 20];
            api.store()
                .write(&lodestar_store::WriteBatch {
                    filtered: &[lodestar_store::Filtered {
                        hashes: std::slice::from_ref(&hash),
                        rule,
                        action: Action::Quarantine.code(),
                        held: Some(lodestar_store::Held::Quarantine),
                        sealed: None,
                        evidence: &[],
                        at: 1_000,
                        expires_at: 100_000,
                        adult_hold: false,
                    }],
                    ..Default::default()
                })
                .unwrap();
            for change in [
                Change::Release { hash: hex(&hash) },
                Change::FalsePositive { hash: hex(&hash) },
            ] {
                let a = api.assess(&change, 1_000).unwrap();
                assert_eq!(a.loosens_child_safety, cs, "{rule}: {change:?}");
            }
        }
    }

    /// An Undo that takes away or disables your rule counts its catches,
    /// but not as child safety.
    #[test]
    fn undo_that_takes_away_your_rule_counts_its_catches() {
        let api = memory_api();
        apply_change(
            &api,
            Change::AddRule {
                query: "ext:scr".into(),
                action: "hide".into(),
                unless: None,
                shadow_days: None,
            },
        );
        let id = api.store().rule_set().unwrap().rules[0].id;
        hits(&api, &format!("U-{id}"), 2);
        let p = undo_preview_of(&api);
        assert_eq!((p.core_caught_30d, p.caught_30d), (0, 2), "{p:?}");
        assert!(!loosens(&api));

        // Disabled again by Undo (the kept set has it off).
        apply_change(
            &api,
            Change::UpdateRule {
                id,
                query: None,
                action: None,
                enabled: Some(false),
                unless: None,
                shadow_days: None,
            },
        );
        apply_change(
            &api,
            Change::UpdateRule {
                id,
                query: None,
                action: None,
                enabled: Some(true),
                unless: None,
                shadow_days: None,
            },
        );
        assert_eq!(undo_preview_of(&api).caught_30d, 2);
    }

    /// An Undo that takes away a heavier pack override weakens that rule,
    /// and one that puts it back doesn't.
    #[test]
    fn undo_that_takes_away_a_pack_override_counts_its_rule() {
        let api = memory_api();
        hits(&api, "MW-1", 2);
        apply_change(
            &api,
            Change::SetPackOverride {
                rule: "MW-1".into(),
                action: "drop".into(),
                unless: None,
                base: None,
            },
        );
        let p = undo_preview_of(&api);
        assert_eq!((p.core_caught_30d, p.caught_30d), (0, 2), "{p:?}");
        assert!(!loosens(&api));
    }

    /// An Undo that puts back an allow entry counts your rules, the packs
    /// and the lists, never the core.
    #[test]
    fn undo_that_puts_back_an_allow_entry_skips_the_core() {
        let api = memory_api();
        hits(&api, "MW-1", 2);
        hits(&api, "CS-4a", 3);
        let id = applied(
            &api,
            Change::AddAllow {
                query: "type:movie".into(),
            },
        )
        .id
        .expect("an allow id");
        apply_change(&api, Change::RemoveAllow { id });
        let p = undo_preview_of(&api);
        assert_eq!((p.core_caught_30d, p.caught_30d), (0, 2), "{p:?}");
        assert!(!loosens(&api));
    }

    /// Both sides are read as stored: with the engine lagging the store
    /// (an apply that failed part-way), an Undo that switches a CS rule
    /// off still loosens child safety.
    #[test]
    fn undo_reads_the_switches_as_stored_when_the_engine_lags() {
        let api = memory_api();
        hits(&api, "CS-3a", 2);
        apply_change(&api, core("CS-3a", false));
        {
            let mut store = api.store();
            // Kept: CS-3a off. Stored now: on. The engine still has it off.
            let kept = api.previous_data(&store).unwrap();
            store.save_previous(&kept).unwrap();
            store.set_core_switch("CS-3a", true).unwrap();
        }
        assert!(
            !api.engine.current().core.switches.is_on(CoreRule::Cs3a),
            "the engine lags"
        );
        let a = undo_of(&api);
        assert!(a.loosens_child_safety);
        assert_eq!(a.preview.core_caught_30d, 2);
    }

    /// A corrupt kept set (non-ASCII where hex belongs) reads without
    /// panicking, and the preview still answers.
    #[test]
    fn a_corrupt_kept_value_does_not_panic() {
        let data = r#"{"exceptions": [{"id": 1, "rule": "CS-4a", "kind": 0, "value": "é1ab"}],
            "pack_overrides": [{"rule": "MW-1", "hex": "aé"}]}"#;
        let p = Previous::parse(data.as_bytes()).unwrap();
        // "é" is two bytes, so the pairs that follow are "1a" and a lone "b".
        assert_eq!(p.set.exceptions[0].value, vec![0x1a]);
        let api = memory_api();
        api.store().save_previous(data.as_bytes()).unwrap();
        assert!(api.assess(&Change::Undo, 1_000).is_ok());
    }

    /// A floor removal takes entries off the floor, so it loosens child
    /// safety (the `removed_from_floor` rule after the match); keeping
    /// them doesn't.
    #[test]
    fn a_floor_removal_loosens_child_safety() {
        let api = memory_api();
        let (a, b) = ([0xa1u8; 20], [0xb2u8; 20]);
        {
            let mut store = api.store();
            store
                .sync_floor_file("/config/blocked.txt", &[a, b], 1)
                .unwrap();
            // `b` dropped from the file: pending removal.
            store
                .sync_floor_file("/config/blocked.txt", &[a], 2)
                .unwrap();
        }
        let resolve = |remove| Change::ResolveFloorRemoval {
            source: "file:/config/blocked.txt".into(),
            hashes: None,
            remove,
        };
        let removing = api.assess(&resolve(true), 1_000).unwrap();
        assert_eq!(removing.preview.removed_from_floor, 1);
        assert!(removing.loosens_child_safety);
        let keeping = api.assess(&resolve(false), 1_000).unwrap();
        assert!(!keeping.loosens_child_safety);
    }

    /// Release reads a tombstone's rule too: releasing a hash only a CS
    /// rule tombstoned loosens child safety, one a pack rule did doesn't.
    #[test]
    fn releasing_a_cs_tombstone_loosens_child_safety() {
        for (rule, cs) in [("CS-4a", true), ("MW-4", false)] {
            let api = memory_api();
            let hash = [0x19; 20];
            api.store()
                .write(&lodestar_store::WriteBatch {
                    filtered: &[lodestar_store::Filtered {
                        hashes: std::slice::from_ref(&hash),
                        rule,
                        action: Action::Drop.code(),
                        held: Some(lodestar_store::Held::Tombstone),
                        sealed: None,
                        evidence: &[],
                        at: 1_000,
                        expires_at: 0,
                        adult_hold: false,
                    }],
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(api.store().quarantine_rule(&hash).unwrap(), None);
            let a = api
                .assess(&Change::Release { hash: hex(&hash) }, 1_000)
                .unwrap();
            assert_eq!(a.preview.tombstones, 1, "{rule}");
            assert_eq!(a.loosens_child_safety, cs, "{rule}");
        }
    }

    /// The current side is the engine reloaded from the stored set: with
    /// the engine lagging the store on a pack switch, an Undo that turns
    /// the pack back off still counts it.
    #[test]
    fn undo_reads_the_rule_set_as_stored_when_the_engine_lags() {
        let api = memory_api();
        hits(&api, "MW-1", 2);
        apply_change(&api, pack("malware", false));
        {
            let mut store = api.store();
            // Kept: malware off. Stored now: on. The engine still has it off.
            let kept = api.previous_data(&store).unwrap();
            store.save_previous(&kept).unwrap();
            store.set_pack_switch("malware", true).unwrap();
        }
        assert!(
            !api.engine.current().packs.is_on(PackRule::Mw1),
            "the engine lags"
        );
        let p = undo_preview_of(&api);
        assert_eq!((p.core_caught_30d, p.caught_30d), (0, 2), "{p:?}");
    }

    /// Exceptions match on their value too: a kept exception to a CS rule
    /// that differs from the current one only in what it matches is one
    /// Undo puts back.
    #[test]
    fn undo_compares_exceptions_by_value() {
        let api = memory_api();
        let exception = |b| Change::AddException {
            rule: "CS-5a".into(),
            what: by_hash([b; 20]),
        };
        let id = applied(&api, exception(0x21)).id.unwrap();
        let kept = api.previous_data(&api.store()).unwrap();
        apply_change(&api, Change::RemoveException { id });
        apply_change(&api, exception(0x22));
        // Kept: the exception for 0x21; now: the one for 0x22.
        api.store().save_previous(&kept).unwrap();
        assert!(loosens(&api));
    }

    /// Overrides match on their strength too: a kept Override where a
    /// Neutralize term on the same word is now is one Undo puts back.
    #[test]
    fn undo_compares_overrides_by_strength() {
        let api = memory_api();
        let keyword = |neutralize| Change::AddOverride {
            what: MatchInput {
                keyword: Some("lexb".into()),
                ..MatchInput::default()
            },
            neutralize,
            scope: None,
            expires_days: None,
            shadow_days: None,
        };
        let id = applied(&api, keyword(false)).id.unwrap();
        let kept = api.previous_data(&api.store()).unwrap();
        apply_change(&api, Change::RemoveOverride { id });
        apply_change(&api, keyword(true));
        // Kept: Override "lexb"; now: Neutralize term "lexb".
        api.store().save_previous(&kept).unwrap();
        assert!(loosens(&api));
    }

    /// The kept set parses as Undo restores it: unnamed core rules are on,
    /// locked ones are never listed.
    #[test]
    fn previous_reads_core_switches_as_undo_restores_them() {
        let p = Previous::parse(br#"{"core": [["CS-3a", false], ["CS-1a", false]]}"#).unwrap();
        assert!(p.core.contains(&(CoreRule::Cs3a, false)));
        assert!(p.core.contains(&(CoreRule::Cs4a, true)));
        assert!(p.core.iter().all(|(r, _)| !r.locked()));
        assert!(Previous::parse(b"[").is_err());
    }

    /// Apply replays an override once: the narrower alternative a warning
    /// offers is judged for previews (and the 428's warning), not once the
    /// password is given.
    #[test]
    fn override_apply_assesses_once() {
        let api = memory_api();
        let change = Change::AddOverride {
            what: MatchInput {
                keyword: Some("lexb".into()),
                ..MatchInput::default()
            },
            neutralize: false,
            scope: None,
            expires_days: None,
            shadow_days: None,
        };
        let preview = api.assess(&change, 1_000).unwrap();
        assert!(preview.neutralize.is_some(), "{preview:?}");
        let once = api
            .assess_with(&change, 1_000, &Progress::default(), false)
            .unwrap();
        assert!(once.neutralize.is_none(), "{once:?}");
        assert_eq!(
            (once.confirm, once.weakening, once.loosens_child_safety),
            (
                preview.confirm,
                preview.weakening,
                preview.loosens_child_safety
            )
        );
    }

    /// Assessments share one bound, whatever starts them.
    #[test]
    fn assessments_are_capped() {
        let jobs = PreviewJobs::default();
        let held: Vec<_> = (0..MAX_ASSESSMENTS)
            .map(|_| jobs.assessing().unwrap())
            .collect();
        let err = jobs.assessing().unwrap_err();
        assert_eq!(err.code(), "too_many_previews");
        drop(held);
        assert!(jobs.assessing().is_ok(), "slots come back when dropped");
    }

    /// Apply's wait for a slot is bounded: past it, the answer is busy.
    #[tokio::test(start_paused = true)]
    async fn apply_slot_wait_is_bounded() {
        let jobs = PreviewJobs::default();
        let held: Vec<_> = (0..MAX_ASSESSMENTS)
            .map(|_| jobs.assessing().unwrap())
            .collect();
        let err = jobs.assessing_within(APPLY_SLOT_WAIT).await.unwrap_err();
        assert_eq!(err.code(), "too_many_previews");
        drop(held);
        assert!(jobs.assessing_within(APPLY_SLOT_WAIT).await.is_ok());
    }

    /// Rows seeded per table.
    const MANY: usize = 100_001;

    /// The 20-byte hash of seeded row `i`.
    fn seeded_hash(i: usize) -> [u8; 20] {
        format!("{i:020}").as_bytes().try_into().unwrap()
    }

    /// Fills `table` (`quarantine` or `tombstones`) with [`MANY`] rows
    /// under `rule`, row `i` made at time `i`.
    fn seed_holds(api: &FiltersApi, table: &str, rule: &str) {
        let (cols, vals) = if table == "quarantine" {
            (
                "hash, rule, sealed, at, expires_at",
                "?1, NULL, i, 1000000000",
            )
        } else {
            ("hash, rule, at", "?1, i")
        };
        api.store()
            .connection()
            .execute(
                &format!(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
                     INSERT INTO {table} ({cols})
                     SELECT CAST(printf('%020d', i) AS BLOB), {vals} FROM n"
                ),
                lodestar_store::rusqlite::params![rule, MANY as i64],
            )
            .unwrap();
    }

    /// Every quarantine action finds its row by its hash.
    #[test]
    fn quarantine_actions_find_their_row_by_hash() {
        let mut api = memory_api();
        let sealer = Sealer::new(&[7; 32]);
        seed_holds(&api, "quarantine", "MW-4");
        let (first, next) = (seeded_hash(1), seeded_hash(2));
        api.store()
            .connection()
            .execute(
                "UPDATE quarantine SET sealed = ?1 WHERE hash = ?2",
                lodestar_store::rusqlite::params![
                    sealer.seal("a sealed name").unwrap(),
                    &first[..]
                ],
            )
            .unwrap();
        api.sealer = Some(Arc::new(sealer));

        let reveal = Change::RevealName { hash: hex(&first) };
        let a = api.assess(&reveal, 1_000).unwrap();
        let out = api.apply(&reveal, a, 1_000).unwrap();
        assert_eq!(out.name.as_deref(), Some("a sealed name"));

        let fp = Change::FalsePositive { hash: hex(&first) };
        let a = api.assess(&fp, 1_000).unwrap();
        assert_eq!(a.preview.quarantine, 1);
        let out = api.apply(&fp, a, 1_000).unwrap();
        assert!(out.exception.is_some());
        assert_eq!(api.store().quarantine_row(&first).unwrap(), None);

        let confirm = Change::Confirm { hash: hex(&next) };
        let a = api.assess(&confirm, 1_000).unwrap();
        api.apply(&confirm, a, 1_000).unwrap();
        assert_eq!(api.store().quarantine_row(&next).unwrap(), None);
        let in_floor: bool = api
            .store()
            .connection()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM cs_hashes WHERE hash = ?1)",
                [&next[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert!(in_floor, "in the floor");

        // A hash that isn't quarantined is refused.
        let absent = Change::FalsePositive {
            hash: hex(&[0xee; 20]),
        };
        let err = api.assess(&absent, 1_000).unwrap_err();
        assert_eq!(err.code(), "not_in_quarantine");
        for change in [
            Change::RevealName {
                hash: hex(&[0xee; 20]),
            },
            Change::Confirm {
                hash: hex(&[0xee; 20]),
            },
        ] {
            let a = api.assess(&change, 1_000).unwrap();
            let err = api.apply(&change, a, 1_000).unwrap_err();
            assert_eq!(err.code(), "entry_not_found", "{change:?}");
        }
    }

    /// Release's preview reads its own hash's rows: the counts and the
    /// child-safety flag come from them.
    #[test]
    fn release_assessment_counts_its_hash_rows() {
        let api = memory_api();
        seed_holds(&api, "tombstones", "MW-4");
        seed_holds(&api, "quarantine", "MW-4");
        let first = seeded_hash(1);
        api.store()
            .connection()
            .execute(
                "UPDATE tombstones SET rule = 'CS-4a' WHERE hash = ?1",
                [&first[..]],
            )
            .unwrap();
        let a = api
            .assess(&Change::Release { hash: hex(&first) }, 1_000)
            .unwrap();
        assert_eq!((a.preview.quarantine, a.preview.tombstones), (1, 1));
        assert!(a.loosens_child_safety);

        let last = seeded_hash(MANY);
        let a = api
            .assess(&Change::Release { hash: hex(&last) }, 1_000)
            .unwrap();
        assert_eq!((a.preview.quarantine, a.preview.tombstones), (1, 1));
        assert!(!a.loosens_child_safety);

        // An adult hold under the size rule: its rule read without the mark.
        let held = seeded_hash(2);
        api.store()
            .connection()
            .execute(
                "UPDATE quarantine SET rule = 'CS-0a+adult' WHERE hash = ?1",
                [&held[..]],
            )
            .unwrap();
        let a = api
            .assess(&Change::Release { hash: hex(&held) }, 1_000)
            .unwrap();
        assert_eq!(a.warning.as_deref(), Some(TOO_LARGE_RELEASE));
        assert!(a.loosens_child_safety);
    }

    /// The floor previews count every tombstone among their hashes.
    #[test]
    fn floor_previews_count_every_tombstone() {
        let api = memory_api();
        seed_holds(&api, "tombstones", "CS-1a");
        let (first, absent) = (seeded_hash(1), [0xee; 20]);
        let a = api
            .assess(
                &Change::RemoveCs1 {
                    hashes: vec![hex(&first), hex(&first), hex(&absent)],
                },
                1_000,
            )
            .unwrap();
        assert_eq!(a.preview.tombstones, 1);

        // A file-sourced floor entry dropped from its file.
        let (kept, dropped) = ([0xa1u8; 20], seeded_hash(2));
        {
            let mut store = api.store();
            store
                .sync_floor_file("/config/blocked.txt", &[kept, dropped], 1)
                .unwrap();
            store
                .sync_floor_file("/config/blocked.txt", &[kept], 2)
                .unwrap();
        }
        let a = api
            .assess(
                &Change::ResolveFloorRemoval {
                    source: "file:/config/blocked.txt".into(),
                    hashes: None,
                    remove: true,
                },
                1_000,
            )
            .unwrap();
        assert_eq!(a.preview.removed_from_floor, 1);
        assert_eq!(a.preview.tombstones, 1);
    }

    /// The overview counts every quarantined row.
    #[test]
    fn overview_counts_every_quarantined_row() {
        let api = memory_api();
        seed_holds(&api, "quarantine", "MW-4");
        assert_eq!(api.overview().unwrap().quarantine, MANY);
    }

    /// A stored single-file torrent of each of `sizes` bytes, indexed, and
    /// the API over them with that index.
    fn sized_library(sizes: &[i64]) -> (tempfile::TempDir, FiltersApi, Vec<i64>) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let piece = 1i64 << 22;
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), Default::default()).unwrap();
        let ids: Vec<i64> = sizes
            .iter()
            .enumerate()
            .map(|(i, len)| {
                let pieces = usize::try_from((len + piece - 1) / piece).unwrap();
                let raw = to_vec(&OwnedValue::Dict(
                    [
                        (b"length".to_vec(), OwnedValue::Int(*len)),
                        (
                            b"name".to_vec(),
                            OwnedValue::Bytes(format!("Garden Tour {i}.mkv").into_bytes()),
                        ),
                        (b"piece length".to_vec(), OwnedValue::Int(piece)),
                        (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20 * pieces])),
                    ]
                    .into_iter()
                    .collect(),
                ));
                let info = lodestar_metainfo::Info::parse(&raw).unwrap();
                store
                    .insert(&[lodestar_store::NewTorrent {
                        info: &info,
                        raw_info: Some(&raw),
                        discovered_at: 1,
                        metadata_at: 1,
                        extra_flags: 0,
                        source: lodestar_store::SourceId::new(0).unwrap(),
                    }])
                    .unwrap()[0]
                    .id()
            })
            .collect();
        let index = lodestar_search::SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let api = FiltersApi {
            index: Some(index.into()),
            ..test_api(store)
        };
        (dir, api, ids)
    }

    /// What the search bar finds for `typed` in `api`'s index.
    fn searched(api: &FiltersApi, typed: &str) -> Vec<i64> {
        let ast = crate::search::request_ast(None, Some(typed.into())).unwrap();
        let index = api.index.as_ref().unwrap().index();
        let compiled = index.query(&ast, 1_000);
        let (mut ids, truncated) = index.matching_ids(&compiled, 1_000).unwrap();
        assert!(!truncated);
        ids.sort_unstable();
        ids.into_iter().map(|id| id as i64).collect()
    }

    /// A rule typed in the editor as `size:>10MB` hides what the search
    /// bar's `size:>10MB` finds: over 10,000,000 bytes, not over 10 MiB
    /// (X-aud-filters-gb, architecture §10.12). It's stored in bytes or
    /// IEC units, which the stored reading the engine loads with reads
    /// the same way.
    #[test]
    fn a_typed_size_rule_hides_what_the_same_search_finds() {
        let sizes = [10_000_000, 10_000_001, 10_485_760, 10_485_761];
        let (_dir, api, ids) = sized_library(&sizes);
        let found = searched(&api, "size:>10MB");
        assert_eq!(found, ids[1..].to_vec(), "the search bar's set");
        api.apply(
            &Change::AddRule {
                query: "size:>10MB".into(),
                action: "hide".into(),
                unless: Some("size:>=10MiB".into()),
                shadow_days: None,
            },
            Assessment::default(),
            1_000,
        )
        .unwrap();
        let set = api.store().rule_set().unwrap();
        assert_eq!(set.rules[0].query, "size:>=10000001");
        assert_eq!(set.rules[0].unless_query.as_deref(), Some("size:>=10MiB"));
        let rule = lodestar_filter::load::rule_query(&set.rules[0].query).unwrap();
        assert_eq!(rule, parse_with("size:>10MB", Units::Typed).unwrap());
        // The rule's own set, put aside to be judged at once, is the
        // search's; its `unless` leaves out the two of 10 MiB or more.
        let store = api.store();
        let aside: Vec<i64> = ids
            .iter()
            .copied()
            .filter(|id| store.torrent(*id).unwrap().is_none())
            .collect();
        assert_eq!(aside, found);
        drop(store);
        // The engine judges as the search reads.
        let sample = |size: u64| Sample {
            name: "Garden Tour".into(),
            files: vec![SampleFile::Sized {
                path: "Garden Tour.mkv".into(),
                size,
            }],
            content_type: None,
        };
        let out = api
            .test(
                &TestBody {
                    query: Some("size:>10MB".into()),
                    unless: None,
                    samples: sizes.iter().map(|s| sample(*s as u64)).collect(),
                },
                1_000,
            )
            .unwrap();
        let drafts: Vec<Option<bool>> = out.results.iter().map(|r| r.draft).collect();
        assert_eq!(
            drafts,
            [Some(false), Some(true), Some(true), Some(true)],
            "the editor's live test reads as typed"
        );
        let rules: Vec<Option<&str>> = out
            .results
            .iter()
            .map(|r| r.decision.as_ref().map(|d| d.rule.as_str()))
            .collect();
        assert_eq!(rules, [None, Some("U-1"), None, None], "with its unless");
    }

    /// A rule stored before typed units keeps its match set: `size:<1GB`
    /// stays under 1 GiB, as stored text always reads, and another change
    /// in the editor neither rewrites it nor reads it again as typed.
    #[test]
    fn a_stored_rule_keeps_its_reading_when_the_editor_changes_another() {
        let (_dir, api, _ids) = sized_library(&[1]);
        api.store()
            .add_rule("size:<1GB", Action::Hide.code(), None, None)
            .unwrap();
        api.apply(
            &Change::AddRule {
                query: "size:<1GB".into(),
                action: "flag".into(),
                unless: None,
                shadow_days: None,
            },
            Assessment::default(),
            1_000,
        )
        .unwrap();
        let set = api.store().rule_set().unwrap();
        let texts: Vec<&str> = set.rules.iter().map(|r| r.query.as_str()).collect();
        assert_eq!(texts, ["size:<1GB", "size:<=999999999"]);
        let sample = Sample {
            name: "Garden Tour".into(),
            files: vec![SampleFile::Sized {
                path: "Garden Tour.mkv".into(),
                size: 1_000_000_500,
            }],
            content_type: None,
        };
        let out = api
            .test(
                &TestBody {
                    query: Some("size:<1GB".into()),
                    unless: None,
                    samples: vec![sample],
                },
                1_000,
            )
            .unwrap();
        let r = &out.results[0];
        assert_eq!(r.draft, Some(false), "typed: under 1,000,000,000 bytes");
        let d = r.decision.as_ref().expect("the stored rule still holds it");
        assert_eq!((d.rule.as_str(), d.action.as_str()), ("U-1", "hide"));
    }

    /// A row stored before typed units is listed as it reads, in bytes or
    /// IEC units, so sending the listed text back (an API client's
    /// `update_rule`, the pack override editor's `unless`) keeps its match
    /// set. A row both readings agree on is listed as stored.
    #[test]
    fn a_stored_row_is_listed_as_it_reads_so_resending_it_keeps_its_set() {
        let (_dir, api, _ids) = sized_library(&[1]);
        {
            let mut store = api.store();
            store
                .add_rule("size:<1GB", Action::Hide.code(), None, Some("size:<=2MB"))
                .unwrap();
            store
                .add_rule("ext:exe size:<1GiB", Action::Hide.code(), None, None)
                .unwrap();
            store.add_allow("size:>4TB").unwrap();
            store
                .set_pack_override("MW-2", Some("1\n0\nhide\nsize:<1GB"))
                .unwrap();
            store
                .add_override(
                    KIND_QUERY,
                    b"size:<1GB",
                    0,
                    Some("size:>2KB"),
                    1,
                    None,
                    None,
                )
                .unwrap();
            store
                .add_exception("U-1", KIND_QUERY, b"size:<3MB")
                .unwrap();
            store.add_class_rule("size:<5GB", false).unwrap();
        }
        let ov = api.overview().unwrap();
        let o = &ov.overrides[0];
        assert_eq!(o.query.as_deref(), Some("size:<1GiB"));
        assert_eq!(o.scope.as_deref(), Some("size:>2KiB"));
        assert_eq!(ov.exceptions[0].query.as_deref(), Some("size:<3MiB"));
        assert_eq!(api.classes().unwrap().rules[0].query, "size:<5GiB");
        let rules: Vec<(&str, Option<&str>)> = ov
            .rules
            .iter()
            .map(|r| (r.query.as_str(), r.unless.as_deref()))
            .collect();
        assert_eq!(
            rules,
            [
                ("size:<1GiB", Some("size:<=2MiB")),
                ("ext:exe size:<1GiB", None)
            ]
        );
        assert_eq!(ov.allow[0].query, "size:>4TiB");
        let mw2 = ov
            .packs
            .iter()
            .flat_map(|p| &p.rules)
            .find(|r| r.id == "MW-2")
            .unwrap();
        let unless = mw2.pack_override.as_ref().unwrap().unless.as_deref();
        assert_eq!(unless, Some("size:<1GiB"));
        // What the editor reads from the listed text is what the stored
        // text reads as.
        let stored = |t: &str| lodestar_filter::load::rule_query(t).unwrap();
        assert_eq!(query(unless.unwrap()).unwrap(), stored("size:<1GB"));
        assert_eq!(query("size:>4TiB").unwrap(), stored("size:>4TB"));
        // Resending the listed rule to change only its action keeps it.
        let id = ov.rules[0].id;
        api.apply(
            &Change::UpdateRule {
                id,
                enabled: None,
                query: Some(rules[0].0.into()),
                action: Some("flag".into()),
                unless: rules[0].1.map(str::to_owned),
                shadow_days: None,
            },
            Assessment::default(),
            1_000,
        )
        .unwrap();
        let set = api.store().rule_set().unwrap();
        let row = set.rules.iter().find(|r| r.id == id).unwrap();
        assert_eq!(stored(&row.query), stored("size:<1GB"));
        assert_eq!(
            stored(row.unless_query.as_deref().unwrap()),
            stored("size:<=2MB")
        );
    }

    /// A stored row near the parser's limit can write out past it once
    /// listed as it reads: sent back, that text is refused, not read with
    /// another size.
    #[test]
    fn a_listed_row_past_the_limit_is_refused_when_sent_back() {
        let max = lodestar_search::query::MAX_QUERY_BYTES;
        let stored = "size:1.1TB..1.3TB ".repeat(lodestar_search::query::MAX_CLAUSES);
        assert!(stored.len() <= max);
        assert!(lodestar_filter::load::rule_query(&stored).is_some());
        let shown = listed(&stored);
        assert!(shown.len() > max, "{}", shown.len());
        assert_eq!(query(&shown).unwrap_err().code(), "query_syntax");
        assert!(query(&stored).is_err(), "typed, it writes out too long too");
    }

    /// Confirming a pack override again keeps its stored `unless` as it
    /// reads: a `KB`…`TB` bound written before typed units goes back
    /// through the editor's typed reading as the same AST.
    #[test]
    fn confirming_an_override_keeps_its_stored_unless_reading() {
        let mut store = Store::open_in_memory(Default::default()).unwrap();
        store
            .set_pack_override("MW-2", Some("1\n0\nhide\nsize:<1GB"))
            .unwrap();
        let change = Change::ConfirmPackOverride {
            rule: "MW-2".into(),
            base: None,
        };
        let set = confirm_as_set(&store, &Manifest::builtin(), &change).unwrap();
        let Change::SetPackOverride {
            unless: Some(u), ..
        } = set
        else {
            panic!("{set:?}");
        };
        let stored = lodestar_filter::load::rule_query("size:<1GB").unwrap();
        assert_eq!(query(&u).unwrap(), stored, "{u}");
    }

    /// A query whose stored form is past the parser's limit is refused,
    /// though it fits as typed: stored, it wouldn't load.
    #[test]
    fn a_query_too_long_once_written_out_is_refused() {
        let max = lodestar_search::query::MAX_QUERY_BYTES;
        // 64 clauses, the most a query may hold, about half as long
        // typed as written out (`size:1074218750KiB..1269531250KiB`).
        let typed = "size:1.1TB..1.3TB ".repeat(lodestar_search::query::MAX_CLAUSES);
        assert!(typed.len() <= max);
        let ast = parse_with(&typed, Units::Typed).unwrap();
        assert!(ast.to_query().len() > max);
        let e = query(&typed).unwrap_err();
        assert_eq!(e.code(), "query_syntax");
        assert!(e.to_string().contains("written out in full"), "{e}");
    }

    /// One size clause as it can be typed (X-aud-filters-gb).
    fn typed_size() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        const UNITS: &[&str] = &[
            "", "b", "k", "kb", "KB", "kib", "m", "MB", "MiB", "G", "GB", "gB", "GiB", "t", "TB",
            "TiB",
        ];
        let amount = (
            0u64..100_000,
            prop::option::of(0u32..100),
            prop::sample::select(UNITS),
        )
            .prop_map(|(n, frac, u)| match frac {
                Some(f) => format!("{n}.{f}{u}"),
                None => format!("{n}{u}"),
            });
        (
            prop::sample::select(&["size", "largest", "piece"][..]),
            prop::sample::select(&["", ">", ">=", "<", "<=", "range", "open"][..]),
            amount.clone(),
            amount,
            any::<bool>(),
        )
            .prop_map(|(field, cmp, a, b, in_file)| {
                let clause = match cmp {
                    "range" => format!("{field}:{a}..{b}"),
                    "open" => format!("{field}:{a}..<{b}"),
                    _ => format!("{field}:{cmp}{a}"),
                };
                if in_file && field == "size" {
                    format!("garden file:({clause})")
                } else {
                    format!("garden {clause}")
                }
            })
    }

    proptest::proptest! {
        /// A typed rule and the same search read the same set: the editor
        /// reads the text as `/search` does, and what it stores loads as
        /// that AST under the stored reading (the engine's) and under the
        /// typed one, so neither a re-edit nor an older release moves it.
        #[test]
        fn a_typed_rule_reads_the_set_the_same_search_reads(typed in typed_size()) {
            let searched = crate::search::request_ast(None, Some(typed.clone())).ok();
            let ruled = query(&typed).ok();
            proptest::prop_assert_eq!(&ruled, &searched, "{}", typed);
            if let Some(ast) = searched {
                let stored = ast.to_query();
                proptest::prop_assert_eq!(
                    lodestar_filter::load::rule_query(&stored),
                    Some(ast.clone()),
                    "{} → {}", typed, stored
                );
                proptest::prop_assert_eq!(
                    parse_with(&stored, Units::Typed).ok(),
                    Some(ast),
                    "{} → {}", typed, stored
                );
            }
        }
    }

    /// What a classification rule marks, against an index that lags the
    /// store.
    mod requeue_lag {
        use super::*;
        use lodestar_search::SearchIndex;

        /// Three stored torrents, enriched, and the ids: the first and the
        /// last hold a file `a` and a file `b`.
        fn library() -> (tempfile::TempDir, FiltersApi, Vec<i64>) {
            let (dir, api, ids) = sig_library(&["First Set", "Second Set", "Third Set"]);
            enrich(&api);
            index_all(&api);
            assert!(unenriched(&api.store()).is_empty());
            (dir, api, ids)
        }

        fn enrich(api: &FiltersApi) {
            let mut store = api.store();
            for id in unenriched(&store) {
                let row = store.torrent(id).unwrap().unwrap();
                let tree = store.files(id).unwrap().unwrap();
                let files = lodestar_classify::file_infos(
                    &tree.files,
                    tree.encoding,
                    lodestar_store::hold_sig::layout(row.piece_len, row.flags),
                );
                let (e, _) = lodestar_filter::reclassify::enrich_corrected(
                    &row.name,
                    &files,
                    Default::default(),
                );
                store.set_enrichments(&[(id, e)]).unwrap();
            }
        }

        fn index_all(api: &FiltersApi) {
            let index = api.index.as_ref().unwrap().index();
            let mut w = index.writer(15 << 20).unwrap();
            w.catch_up(&mut api.store(), 100).unwrap();
            w.commit().unwrap();
            w.finish().unwrap();
        }

        fn rename(api: &FiltersApi, id: i64, name: &str) {
            let store = api.store();
            let c = store.connection();
            c.execute(
                "UPDATE torrents SET name = ?2 WHERE id = ?1",
                lodestar_store::rusqlite::params![id, name],
            )
            .unwrap();
            c.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])
                .unwrap();
        }

        /// Puts a stored torrent aside until the filter judges it.
        fn put_aside(api: &FiltersApi, id: i64) {
            let store = api.store();
            let c = store.connection();
            c.execute(
                "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
                [id, lodestar_store::flags::LIST_PENDING],
            )
            .unwrap();
            c.execute("INSERT INTO list_pending (id) VALUES (?1)", [id])
                .unwrap();
            c.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])
                .unwrap();
        }

        /// Adds the rule and returns what it says it queued, with every
        /// torrent now marked; nothing stays pending, and no hold on the
        /// log is left.
        fn rule(api: &FiltersApi, query: &str) -> (usize, Vec<i64>) {
            let added = api
                .add_class_rule(
                    &ClassRuleBody {
                        query: query.into(),
                        adult: true,
                    },
                    1_000,
                )
                .unwrap();
            assert!(!added.truncated);
            let store = api.store();
            assert_eq!(pending_requeues(&store).unwrap(), texts(&[]));
            assert_eq!(aside_pins(&store), 0);
            assert!(api.reenrich.load(Ordering::Acquire));
            (added.queued.unwrap(), unenriched(&store))
        }

        /// The control: an index that has caught up marks the matches and
        /// nothing else.
        #[test]
        fn a_caught_up_index_marks_the_matches_only() {
            let (_dir, api, ids) = library();
            assert_eq!(rule(&api, "second"), (1, vec![ids[1]]));
            let (_dir, api, _) = library();
            assert_eq!(rule(&api, "nomatch"), (0, vec![]));
            let (_dir, api, ids) = library();
            assert_eq!(rule(&api, "file:(size:>80KB)"), (3, ids));
        }

        #[test]
        fn a_row_waiting_for_its_reindex_is_marked() {
            let (_dir, api, ids) = library();
            rename(&api, ids[1], "Renamed Garden");
            assert_eq!(rule(&api, "garden"), (1, vec![ids[1]]));
        }

        /// Sends `request`, and leaves while its change is under way: the
        /// store is held from before it starts until the client is gone.
        /// Then waits for `done`.
        async fn leave<F: std::future::Future>(
            api: &FiltersApi,
            request: F,
            done: impl Fn(&Store) -> bool,
        ) {
            let store = api.store();
            {
                let mut request = Box::pin(request);
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(request.as_mut().poll(&mut cx).is_pending());
            }
            drop(store);
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while !done(&api.store()) {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the change finishes");
        }

        /// A client that leaves changes nothing: the rule added, its marks
        /// and the sweep that follows all finish.
        #[tokio::test]
        async fn a_rule_finishes_once_its_client_has_left() {
            let (_dir, api, ids) = library();
            let api = Arc::new(api);
            let body = ClassRuleBody {
                query: "second".into(),
                adult: true,
            };
            let request = add_rule(api.clone(), SearchGate::default(), body);
            leave(&api, request, |store| {
                store.class_rules().unwrap().len() == 1
                    && pending_requeues(store).unwrap() == texts(&[])
                    && readings_sweep(store).unwrap().is_none()
                    && unenriched(store) == [ids[1]]
            })
            .await;
        }

        /// So do a rule's removal, the sweep, and undoing what the
        /// stand-in of a rule that reads again did.
        #[tokio::test]
        async fn a_removal_finishes_once_its_client_has_left() {
            let (_dir, api, _) = library();
            let api = Arc::new(api);
            let body = ClassRuleBody {
                query: "second".into(),
                adult: false,
            };
            let id = api.add_class_rule(&body, 1_000).unwrap().id;
            api.sweep_readings().unwrap();
            enrich(&api);
            index_all(&api);
            api.store()
                .set_settings_text(&[(STAND_INS_KEY, "C-99@100")])
                .unwrap();
            let request = remove_rule(api.clone(), SearchGate::default(), IdBody { id });
            leave(&api, request, |store| {
                store.class_rules().unwrap().is_empty()
                    && readings_sweep(store).unwrap().is_none()
                    && store
                        .setting_text(STAND_INS_KEY)
                        .unwrap()
                        .is_none_or(|t| t.is_empty())
                    && pending_requeues(store).unwrap() == texts(&[])
                    // Undoing it classifies every torrent again.
                    && unenriched(store).len() == 3
            })
            .await;
        }

        /// A row put aside until the filter judges it isn't in the index.
        #[test]
        fn a_row_waiting_to_be_judged_is_marked() {
            let (_dir, api, ids) = library();
            put_aside(&api, ids[1]);
            index_all(&api);
            assert_eq!(rule(&api, "second"), (1, vec![ids[1]]));
        }

        #[test]
        fn a_row_only_the_file_index_lacks_is_marked() {
            let (_dir, api, _) = library();
            // A file index lost and begun again: it takes the log's head at
            // once, and its ids start from the first.
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().join("index");
            let catch_up = |limit: usize| {
                let index = SearchIndex::open(&at).unwrap();
                let mut w = index.writer(15 << 20).unwrap();
                w.catch_up(&mut api.store(), limit).unwrap();
                w.commit().unwrap();
                w.finish().unwrap();
                index
            };
            catch_up(100);
            std::fs::remove_dir_all(at.join("files")).unwrap();
            let index = catch_up(1);
            let head = api.store().reindex_head().unwrap();
            assert_eq!(index.reindex_watermark().unwrap(), head);
            assert!(index.files_watermark().unwrap() < index.watermark().unwrap());
            let api = FiltersApi {
                index: Some(index.into()),
                ..api
            };
            assert_eq!(rule(&api, "file:(size:>80KB)").1.len(), 3);
        }

        #[test]
        fn an_index_catching_up_marks_every_row() {
            for files in [false, true] {
                let (_dir, api, ids) = library();
                let index = api.index.as_ref().unwrap().index();
                index.start_resync_for_test(files, ids[2]);
                assert_eq!(rule(&api, "nomatch"), (3, ids));
            }
        }

        /// The log pruned past what the index has committed: what changed
        /// in between isn't known.
        #[test]
        fn a_log_pruned_past_the_index_marks_every_row() {
            let (_dir, api, ids) = library();
            rename(&api, ids[1], "Renamed Garden");
            change_last_and_prune(&api);
            assert_eq!(rule(&api, "garden"), (3, ids));
        }

        /// A prune while the re-queue searches takes nothing it reads.
        #[test]
        fn a_prune_during_the_search_loses_nothing() {
            let (_dir, api, ids) = library();
            rename(&api, ids[1], "Renamed Garden");
            SEARCHED.with(|h| h.set(Some(change_last_and_prune)));
            assert_eq!(rule(&api, "garden"), (2, vec![ids[1], ids[2]]));
        }

        /// More matches than are marked one by one: every row is.
        #[test]
        fn matches_past_the_cap_mark_every_row() {
            let (_dir, api, ids) = library();
            REQUEUE_CAP.with(|c| c.set(Some(1)));
            assert_eq!(rule(&api, "set"), (3, ids));
            let (_dir, api, ids) = library();
            assert_eq!(rule(&api, "second"), (1, vec![ids[1]]));
            // Nor are those the index doesn't have, or has as they were.
            let (_dir, api, ids) = library();
            put_aside(&api, ids[0]);
            put_aside(&api, ids[1]);
            index_all(&api);
            assert_eq!(rule(&api, "nomatch"), (3, ids));
            let (_dir, api, ids) = library();
            rename(&api, ids[0], "Renamed Garden");
            rename(&api, ids[1], "Renamed Garden");
            assert_eq!(rule(&api, "nomatch"), (3, ids));
            // Nor are those with claims, for a query a claim can change.
            let (_dir, api, ids) = library();
            for id in &ids[..2] {
                let mut store = api.store();
                let src = store.register_source("feed", "1", 0).unwrap();
                let claims = lodestar_store::claims::Claims {
                    name: Some("Claimed".into()),
                    ..Default::default()
                };
                assert!(store.put_claims(*id, src, &claims, false).unwrap());
            }
            index_all(&api);
            assert_eq!(rule(&api, "nomatch year:1999"), (3, ids));
            REQUEUE_CAP.with(|c| c.set(None));
        }

        /// A rule reads swarm health as never scraped, and so does the
        /// search for its matches.
        #[test]
        fn a_rule_that_excludes_swarm_health_marks_what_it_matches() {
            let (_dir, api, ids) = library();
            let hot = Arc::new(lodestar_store::HotColumns::new());
            hot.set_swarm(
                ids[1] as u64,
                lodestar_store::SwarmHot {
                    seeders: 9,
                    leechers: 0,
                    trackers: 1,
                    dht: 0,
                },
            );
            let index = SearchIndex::in_memory().unwrap().with_hot(hot);
            let api = FiltersApi {
                index: Some(index.into()),
                ..api
            };
            index_all(&api);
            assert_eq!(rule(&api, "second -seeders:>5"), (1, vec![ids[1]]));
        }

        /// The second torrent with its stored `column` as `stated`, indexed.
        fn stating(column: &str, stated: i64) -> (tempfile::TempDir, FiltersApi, Vec<i64>) {
            let (dir, api, ids) = library();
            {
                let store = api.store();
                let c = store.connection();
                c.execute(
                    &format!("UPDATE torrents SET {column} = ?2 WHERE id = ?1"),
                    [ids[1], stated],
                )
                .unwrap();
                c.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [ids[1]])
                    .unwrap();
            }
            index_all(&api);
            (dir, api, ids)
        }

        /// A rule's `size:` is the torrent's files' own, whatever size it
        /// states.
        #[test]
        fn a_size_rule_marks_by_the_files_own_size() {
            for (stated, q) in [
                (1 << 30, "second size:<200KB"),
                (1 << 30, "second -size:>200KB"),
                (1, "second size:>150KB"),
            ] {
                let (_dir, api, ids) = stating("size", stated);
                assert_eq!(rule(&api, q), (1, vec![ids[1]]), "{q}");
            }
        }

        /// And its `files:` is how many of them there are.
        #[test]
        fn a_files_rule_marks_by_the_files_own_number() {
            for (stated, q) in [
                (9, "second files:<3"),
                (9, "second -files:>2"),
                (1, "second files:>1"),
            ] {
                let (_dir, api, ids) = stating("file_count", stated);
                assert_eq!(rule(&api, q), (1, vec![ids[1]]), "{q}");
            }
        }

        /// `largest:` and `piece:` read the same in a rule and the index,
        /// also for a torrent that is only padding.
        #[test]
        fn largest_and_piece_rules_mark_what_they_match() {
            use lodestar_bencode::{OwnedValue, to_vec};
            let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
            let pad = OwnedValue::Dict(
                [
                    (b"attr".to_vec(), b(b"p")),
                    (b"length".to_vec(), OwnedValue::Int(0)),
                    (
                        b"path".to_vec(),
                        OwnedValue::List(vec![b(b".pad"), b(b"0")]),
                    ),
                ]
                .into_iter()
                .collect(),
            );
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"files".to_vec(), OwnedValue::List(vec![pad])),
                    (b"name".to_vec(), b(b"Padding Alone")),
                    (b"piece length".to_vec(), OwnedValue::Int(16_384)),
                    (b"pieces".to_vec(), b(&[0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            for (q, matches) in [
                ("largest:>80KB", 3),
                ("largest:<80KB", 0),
                ("-largest:>80KB", 1),
                ("-largest:<80KB", 4),
                ("piece:16KB", 4),
                ("-piece:16KB", 0),
            ] {
                let (_dir, api, _) = library();
                let info = lodestar_metainfo::Info::parse(&raw).unwrap();
                api.store()
                    .insert(&[lodestar_store::NewTorrent {
                        info: &info,
                        raw_info: Some(&raw),
                        discovered_at: 1,
                        metadata_at: 1,
                        extra_flags: 0,
                        source: lodestar_store::SourceId::new(0).unwrap(),
                    }])
                    .unwrap();
                enrich(&api);
                index_all(&api);
                let ids = api.store().unenriched(0, -1, 10).unwrap();
                let nodes = [rule_query(q).unwrap()];
                let engine = api.engine.current();
                let read = api.pre_scan(&engine, &nodes, &ids, 1_000).unwrap();
                assert_eq!(read.len(), matches, "{q}: what the rule matches");
                let marked = rule(&api, q).1;
                assert!(read.iter().all(|id| marked.contains(id)), "{q}");
            }
        }

        /// A rule reads detection's own junk score and title, whatever a
        /// claim made of the stored record.
        #[test]
        fn a_stored_record_a_claim_changed_is_marked_as_detected() {
            let changed = |edit: fn(&mut lodestar_classify::Record)| {
                let (dir, api, ids) = library();
                {
                    let mut store = api.store();
                    let src = store.register_source("feed", "1", 0).unwrap();
                    let claims = lodestar_store::claims::Claims {
                        name: Some("Claimed".into()),
                        ..Default::default()
                    };
                    assert!(store.put_claims(ids[1], src, &claims, false).unwrap());
                    let mut e = store.enrichment(ids[1]).unwrap().unwrap();
                    let mut record = lodestar_classify::Record::decode(&e.data).unwrap();
                    edit(&mut record);
                    e.junk_score = record.junk.score;
                    e.data = record.encode();
                    store.set_enrichments(&[(ids[1], e)]).unwrap();
                }
                index_all(&api);
                (dir, api, ids)
            };
            let mismatch: fn(&mut lodestar_classify::Record) =
                |r| r.junk.add(lodestar_classify::JunkReason::ClaimMismatch);
            let junk = {
                let (_dir, api, ids) = library();
                api.store().enrichment(ids[1]).unwrap().unwrap().junk_score
            };
            for q in [
                format!("second -junk:>{junk}"),
                format!("second junk:<{}", junk + 1),
            ] {
                let (_dir, api, ids) = changed(mismatch);
                assert_eq!(rule(&api, &q), (1, vec![ids[1]]), "{q}");
            }
            // And one stored below detection's: a lower bound.
            let (_dir, api, ids) = changed(|r| {
                r.junk.reasons.clear();
                r.junk.score = 0;
            });
            assert_eq!(rule(&api, "second junk:>=0"), (1, vec![ids[1]]));
            assert_eq!(rule(&api, "second junk:>0"), (1, vec![ids[1]]));
            let retitled: fn(&mut lodestar_classify::Record) = |r| {
                r.release.retain(|(k, _)| k != "year");
                r.release.push(("year".into(), "1999".into()));
            };
            let (_dir, api, ids) = changed(retitled);
            assert_eq!(rule(&api, "second -year:1999"), (1, vec![ids[1]]));
        }

        /// Rows already marked aren't written again, and are still counted.
        #[test]
        fn marking_again_writes_nothing() {
            let (_dir, api, ids) = library();
            let index = api.index.as_ref().unwrap().index();
            index.start_resync_for_test(false, ids[2]);
            assert_eq!(rule(&api, "one"), (3, ids.clone()));
            api.store()
                .connection()
                .execute_batch(
                    "CREATE TEMP TRIGGER no_writes BEFORE UPDATE ON main.torrent_parsed
                     BEGIN SELECT RAISE(ABORT, 'written again'); END",
                )
                .unwrap();
            assert_eq!(rule(&api, "two"), (3, ids.clone()));
            assert_eq!(api.store().mark_unenriched(&ids).unwrap(), 3);
        }
    }
}
