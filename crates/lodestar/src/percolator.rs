//! The percolator (architecture §8, "Saved searches → alerts"): after
//! each NRT commit, every active saved search runs against only the
//! torrents indexed since its watermark, and its hits become alerts.
//!
//! - **Never slows a commit** (owner §1.6.3): the commit hook's sink only
//!   raises an atomic `through` (the highest searchable id) and wakes the
//!   task. Commits close together coalesce into one run.
//! - **A run:** the searches due up to `through`, most behind first;
//!   [`lodestar_search::percolate`] on the serving index (taken afresh,
//!   so a swap is followed), within a time budget and a per-search range
//!   cap; [`Store::record_percolation`] on the task's own connection;
//!   then the `alerts` SSE events ([`lodestar_api::alerts::announce`]).
//!   What a run didn't reach, the next one does, straight away.
//! - **Restarts lose and repeat nothing:** at start `through` is the
//!   index's watermark, and each search resumes from its stored one. Hits
//!   and the watermark move in one transaction, at-or-below-watermark hits
//!   are skipped, and `alerts` is unique per (search, torrent).
//! - **Bounded:** [`Store::prune_alerts`] keeps each search's newest
//!   [`PercolatorConfig::keep`] alerts, at start and hourly (never per
//!   commit: each prune that deletes scrubs the WAL).
//! - **Live queries** (`POST /search/live`, B-search-live) join each run
//!   once its saved searches are recorded and announced, as count-only
//!   entries on what's left of the same budget, with the same range cap
//!   ([`lodestar_api::search_live::percolate_live`]). So they never
//!   delay an alert; when the budget runs out first they're `more`, and
//!   the next run (straight away) takes them. One whose `/…/` pattern ran
//!   out of time, or was cut by the run's budget, waits before it runs
//!   again (a cut always one step, a stop of its own longer each time),
//!   and runs after the plain ones; the pass is `more` only while an
//!   entry with work that isn't waiting is left, so it can't spin.
//! - **Promoted torrents** (SRC-2b, `docs/decisions/2026-11-02-SRC-2b.md`)
//!   keep an id below the watermarks, so the range never reaches them.
//!   `promote` queues each one durably ([`Store::promoted_due`]); after
//!   the saved searches, a run takes up to [`PROMOTED_BATCH`] of them that
//!   the serving index has applied, matches each against the searches
//!   that existed when it was promoted and have passed its id, and
//!   records the hits and drops the rows in one transaction
//!   ([`Store::record_promoted_rows`]). A merge adds no torrent, so it's
//!   not queued. A search held as the forward run is (GS-0: `sig:` during
//!   the `payload_sig` backfill) keeps its row queued, and later batches
//!   step past it, until it can run (X-percolate-promoted-hold,
//!   `docs/decisions/2026-11-12-X-percolate-promoted-hold.md`).
//! - **Logs** name saved-search ids and counts, never a query or a
//!   torrent name (§12.1).
//! - **Fixture mode** never starts it (`fixture::unless_offline`), so the
//!   fixture's alert counts hold.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lodestar_api::AdultVisibility;
use lodestar_api::events::EventHub;
use lodestar_search::{
    CancelToken, CommitHook, Due, Node, PercolateLimits, SearchHandle, SearchIndex, percolate,
    percolate_one,
};
use lodestar_store::{Alert, PromotedDue, SearchHits, Store};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::services::BoxError;

/// How far one run goes, and how many alerts a search keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PercolatorConfig {
    /// A run stops starting searches after this long; the rest run next.
    pub budget: Duration,
    /// Ids one search covers per run, so a catch-up after downtime is
    /// several short runs.
    pub max_range: i64,
    /// Alerts kept per saved search: the newest recorded (a promoted
    /// torrent's alert is new though its id is old, SRC-2b). A run
    /// records at most this many per search too.
    pub keep: usize,
    /// How often alerts are pruned to `keep`.
    pub prune_every: Duration,
    /// After a failed run, the next waits this long (or for a commit).
    pub retry: Duration,
    /// An idle task looks at the promoted queue this often: an index
    /// commit that only replays `reindex_log` (a promotion) doesn't wake
    /// it, since the commit hook reports new torrents only (SRC-2b).
    pub promoted_poll: Duration,
}

impl Default for PercolatorConfig {
    fn default() -> Self {
        PercolatorConfig {
            budget: Duration::from_secs(2),
            max_range: 100_000,
            keep: 1_000,
            prune_every: Duration::from_secs(3600),
            retry: Duration::from_secs(5),
            promoted_poll: Duration::from_secs(10),
        }
    }
}

/// Queued promotions one run takes at most: each is one tiny search per
/// saved search, so a batch stays well inside the budget.
pub const PROMOTED_BATCH: usize = 256;

/// Held rows [`Seen::held`] remembers at most. A row past it isn't
/// remembered, so its retry reruns every due search, which alerts'
/// uniqueness makes safe; it only costs those searches again.
const HELD_CAP: usize = 16 * PROMOTED_BATCH;

/// What the commit hook hands the task.
#[derive(Debug, Default)]
struct Wake {
    /// The highest torrent id searchable, as reported; only grows.
    through: AtomicI64,
    notify: Notify,
}

/// Adds the percolator's sink to `hook`: it raises `through` and wakes
/// the task, nothing more, so it can't hold up the indexer's thread.
fn listen(hook: &CommitHook) -> Arc<Wake> {
    let wake = Arc::new(Wake::default());
    let w = wake.clone();
    hook.add(move |c| {
        w.through.fetch_max(c.max_torrent_id, Ordering::Relaxed);
        w.notify.notify_one();
    });
    wake
}

/// What one run did, for the log and the tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Run {
    /// Searches that ran.
    pub searches: usize,
    /// Alerts recorded.
    pub alerts: usize,
    /// `alerts` events published.
    pub events: usize,
    /// Searches skipped because their stored query couldn't be read.
    pub unreadable: usize,
    /// Another run straight away would find more to do.
    pub more: bool,
    /// The alerts themselves (ids and torrent ids only).
    pub created: Vec<Alert>,
    /// Live queries that ran, after the saved searches.
    pub live: usize,
    /// Promoted torrents percolated, and what that took.
    pub promoted: usize,
    pub promoted_took: Duration,
    /// Promoted torrents left queued on a held search.
    pub promoted_held: usize,
}

/// What the task remembers between runs.
#[derive(Debug, Default)]
pub struct Seen {
    /// Saved searches already logged as unreadable, so each is logged
    /// once per process rather than every run.
    unreadable: HashSet<i64>,
    /// Where the next promoted batch starts: past the rows the last one
    /// left queued (0: the queue's head).
    promoted_after: i64,
    /// Queued promotions left waiting on held searches, by
    /// `reindex_log` seq: the searches to retry them with (the others
    /// already ran). Lost on a restart, when every search reruns. At most
    /// [`HELD_CAP`] rows.
    held: HashMap<i64, Vec<i64>>,
    /// Saved searches whose `/…/` verify stopped at its budget, by id:
    /// when (unix seconds) they may run again, and the wait that set
    /// ([`REGEX_BACKOFF`]).
    regex_backoff: HashMap<i64, (i64, i64)>,
    /// When each was last logged as stopped ([`REGEX_WARN_EVERY`]).
    regex_warned: HashMap<i64, i64>,
}

/// A saved search whose `/…/` verify keeps stopping is logged at most
/// this often, in seconds (RX-1, S8-12): each run retries it, and a line
/// per run would flood the log.
const REGEX_WARN_EVERY: i64 = 3600;
/// How long a saved search whose verify stopped waits before it runs
/// again, in seconds: the first wait, doubled each time it stops again,
/// up to the last. Without it, a pattern that always takes its whole
/// budget would run first in every run (its watermark stays lowest),
/// spend the run's budget and starve every search after it.
const REGEX_BACKOFF: (i64, i64) = (60, 3600);

impl Seen {
    /// Saved search `id` stopped at its regex budget at `now` (unix
    /// seconds): it waits (see [`REGEX_BACKOFF`]), and it's logged unless
    /// it was less than [`REGEX_WARN_EVERY`] ago. Whether it logged.
    fn regex_stopped(&mut self, id: i64, now: i64) -> bool {
        let wait = self
            .regex_backoff
            .get(&id)
            .map_or(REGEX_BACKOFF.0, |(_, w)| (w * 2).min(REGEX_BACKOFF.1));
        self.regex_backoff
            .insert(id, (now.saturating_add(wait), wait));
        // Entries past the window go first, so the map holds at most the
        // searches logged in the last hour.
        self.regex_warned
            .retain(|_, at| now.saturating_sub(*at) < REGEX_WARN_EVERY);
        if self.regex_warned.contains_key(&id) {
            return false;
        }
        self.regex_warned.insert(id, now);
        lodestar_log::log_event!(
            lodestar_search::log_events::PERCOLATE_REGEX_STOPPED,
            saved_search = lodestar_log::Count(id.unsigned_abs())
        );
        true
    }

    /// Forgets the regex waits and warnings of saved searches not in
    /// `regex` (deleted, saved again without a `/…/` term, or paused), so
    /// the maps hold only searches that can still stop. A paused search's
    /// wait starts over when it's resumed, which is accepted: it runs at
    /// once, and waits again only if it stops again.
    fn prune_regex(&mut self, regex: &HashSet<i64>) {
        self.regex_backoff.retain(|id, _| regex.contains(id));
        self.regex_warned.retain(|id, _| regex.contains(id));
    }

    /// Whether saved search `id` is waiting after a regex stop at `now`.
    fn regex_waiting(&self, id: i64, now: i64) -> bool {
        self.regex_backoff
            .get(&id)
            .is_some_and(|(until, _)| now < *until)
    }

    /// Saved search `id` ran whole: its wait is over.
    fn regex_ran(&mut self, id: i64) {
        self.regex_backoff.remove(&id);
    }

    /// Remembers `held` rows' held searches, while there's room (see
    /// [`HELD_CAP`]). A row already remembered is always updated: its
    /// held set only shrinks.
    fn hold(&mut self, held: Vec<(i64, Vec<i64>)>) {
        for (seq, searches) in held {
            if self.held.len() < HELD_CAP || self.held.contains_key(&seq) {
                self.held.insert(seq, searches);
            }
        }
    }
}

/// One run up to `through` (see the module docs). `hub` gets the
/// `alerts` events when given.
pub fn run_once(
    index: &SearchIndex,
    store: &mut Store,
    hub: Option<(&EventHub, &AdultVisibility)>,
    through: i64,
    config: &PercolatorConfig,
    now: i64,
    seen: &mut Seen,
) -> Result<Run, BoxError> {
    // Only the searches it holds a wait or warning for are looked up.
    let held: HashSet<i64> = seen
        .regex_backoff
        .keys()
        .chain(seen.regex_warned.keys())
        .copied()
        .collect();
    if !held.is_empty() {
        let mut regex = HashSet::new();
        for id in held {
            let still = store.saved_search(id)?.is_some_and(|s| {
                !s.paused && serde_json::from_str::<Node>(&s.ast).is_ok_and(|n| n.has_regex())
            });
            if still {
                regex.insert(id);
            }
        }
        seen.prune_regex(&regex);
    }
    let mut due = store.percolation_due(through)?;
    due.sort_by_key(|s| (s.watermark, s.id));
    let mut run = Run::default();
    let mut parsed = Vec::with_capacity(due.len());
    for s in &due {
        match serde_json::from_str::<Node>(&s.ast) {
            Ok(node) => {
                seen.unreadable.remove(&s.id);
                parsed.push((s.id, s.watermark, alert_query(node)));
            }
            Err(_) => {
                // Skipped, not moved past: once its query is saved again
                // it catches up from where it was.
                run.unreadable += 1;
                if seen.unreadable.insert(s.id) {
                    lodestar_log::log_event!(
                        crate::logging::events::ALERTS_SEARCH_UNREADABLE,
                        saved_search = lodestar_log::Count(s.id.unsigned_abs())
                    );
                }
            }
        }
    }
    // The AST each search ran with: one paused or edited meanwhile is
    // left alone when the run is recorded.
    let asts: HashMap<i64, &str> = due.iter().map(|s| (s.id, s.ast.as_str())).collect();
    // A search waiting after a regex stop (see `REGEX_BACKOFF`) sits this
    // run out, keeping its watermark.
    let due: Vec<Due<'_>> = parsed
        .iter()
        .filter(|(id, ..)| !seen.regex_waiting(*id, now))
        .map(|(id, watermark, node)| forward_due(*id, *watermark, node))
        .collect();
    let cancel = CancelToken::new().with_budget(config.budget);
    let limits = PercolateLimits {
        keep: config.keep,
        max_range: config.max_range,
    };
    let p = percolate(index, &due, through, limits, now, &cancel)?;
    // Left where they were, and retried once their wait is over (S8-12).
    for id in &p.regex_stopped {
        seen.regex_stopped(*id, now);
    }
    for m in &p.matched {
        seen.regex_ran(m.id);
    }
    run.searches = p.matched.len();
    run.more = p.more();
    // One transaction per range end: a search capped short of `through`
    // moves only as far as it ran.
    let mut by_end: BTreeMap<i64, Vec<(SearchHits<'_>, &str)>> = BTreeMap::new();
    for m in &p.matched {
        let ast = asts.get(&m.id).copied().unwrap_or_default();
        by_end.entry(m.through).or_default().push((
            SearchHits {
                saved_search_id: m.id,
                torrent_ids: &m.torrent_ids,
            },
            ast,
        ));
    }
    let mut failed: Option<BoxError> = None;
    for (end, hits) in &by_end {
        match store.record_percolation_unchanged(*end, hits, now) {
            Ok(created) => run.created.extend(created),
            Err(e) => {
                failed = Some(e.into());
                break;
            }
        }
    }
    if failed.is_none() {
        let started = Instant::now();
        let promoted = run_promoted(index, store, &cancel, now, &mut run, seen);
        run.promoted_took = started.elapsed();
        failed = promoted.err();
    }
    run.alerts = run.created.len();
    // Announced even when a later transaction failed: the earlier ones
    // are committed and already show in the list and the badge.
    if let Some((hub, adult)) = hub
        && !run.created.is_empty()
    {
        match lodestar_api::alerts::announce(hub, store, &run.created, adult) {
            Ok(n) => run.events = n,
            // `internal` logged the store error behind it. The alerts
            // are recorded and show in the list and the badge; only the
            // live event is lost.
            Err(_) => lodestar_log::log_event!(crate::logging::events::ALERTS_ANNOUNCE_FAILED),
        }
    }
    // Live queries, after the alerts are out, on what's left of the
    // budget. They keep no store state, so a failure here only costs
    // their counts this run.
    if let Some((hub, _)) = hub
        && let Ok(live) = lodestar_api::search_live::percolate_live(
            index,
            hub.live(),
            through,
            limits,
            now,
            &cancel,
            run.searches > 0,
        )
    {
        run.live = live.ran;
        run.more |= live.more;
    }
    if let Some(e) = failed {
        return Err(e);
    }
    if run.searches > 0 || run.unreadable > 0 || run.promoted > 0 {
        lodestar_log::log_event!(
            crate::logging::events::ALERTS_RUN,
            searches = lodestar_log::Count(run.searches as u64),
            through = lodestar_log::Count(through.unsigned_abs()),
            alerts = lodestar_log::Count(run.alerts as u64),
            unreadable = lodestar_log::Count(run.unreadable as u64),
            more = run.more,
            promoted = lodestar_log::Count(run.promoted as u64),
            promoted_ms = lodestar_log::Count(run.promoted_took.as_millis() as u64)
        );
    }
    Ok(run)
}

/// Percolates up to [`PROMOTED_BATCH`] queued promotions (see the module
/// docs) on what's left of `cancel`'s budget, adding their alerts to
/// `run`. Rows the budget didn't reach stay queued and `run.more` is set.
///
/// A row with a search that's held (X-percolate-promoted-hold, see
/// [`matched_promoted`]) stays queued too, and its other searches'
/// hits are recorded at once. The next batch starts past it
/// ([`Seen::promoted_after`]), so held rows never stall the queue, and
/// once a batch reaches the queue's end the next run starts from its
/// head again, retrying them. On a retry only the searches still held
/// run ([`Seen::held`]); after a restart every due search runs again and
/// the alerts it already made are not made twice.
fn run_promoted(
    index: &SearchIndex,
    store: &mut Store,
    cancel: &CancelToken,
    now: i64,
    run: &mut Run,
    seen: &mut Seen,
) -> Result<(), BoxError> {
    // The entry first, then the reader: a torrent the entry names is in
    // what the refreshed reader sees.
    let applied = index.reindex_watermark()?;
    let rows = store.promoted_due_after(seen.promoted_after, applied, PROMOTED_BATCH)?;
    // An index rebuilt from empty commits the log's head before its ids
    // reach a promoted one: the row waits until both indexes' ids do, or
    // it would be matched without its document (or its files, for a
    // `file:(…)` clause) and lost.
    let indexed = index.watermark()?.min(index.files_watermark()?);
    if rows.is_empty() {
        // Past the end: the next run retries the held rows from the head.
        seen.promoted_after = 0;
        return Ok(());
    }
    index.refresh()?;
    // Every active search; one with an unreadable query gets nothing (the
    // forward run logs it).
    let searches = store.percolation_due(i64::MAX)?;
    let parsed: Vec<(i64, i64, &str, Node)> = searches
        .iter()
        .filter_map(|s| {
            let node = serde_json::from_str::<Node>(&s.ast).ok()?;
            Some((s.id, s.watermark, s.ast.as_str(), alert_query(node)))
        })
        .collect();
    let mut hits: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    // The run's first row always finishes, whatever the forward run left
    // of the budget, so the queue moves however busy the runs are.
    let first = CancelToken::new();
    let mut done = Vec::new();
    let mut held = Vec::new();
    // The batch was read to its end: neither the budget nor the index
    // stopped it.
    let mut whole = true;
    let mut stopped = false;
    for (i, row) in rows.iter().enumerate() {
        // A row the index hasn't reached waits for a later commit (or the
        // idle poll): not `more`, which would spin until it's indexed.
        if row.torrent_id > indexed {
            whole = false;
            break;
        }
        let token = if i == 0 { &first } else { cancel };
        let only = seen.held.get(&row.seq).map(Vec::as_slice);
        let mut regex_stopped = Vec::new();
        // Searches waiting after a regex stop don't run: held, as if
        // they had stopped again.
        let waiting: HashSet<i64> = parsed
            .iter()
            .map(|p| p.0)
            .filter(|id| seen.regex_waiting(*id, now))
            .collect();
        let matched = matched_promoted(
            index,
            &parsed,
            row,
            only,
            now,
            token,
            &mut hits,
            (&waiting, &mut regex_stopped),
        )?;
        for id in regex_stopped {
            seen.regex_stopped(id, now);
        }
        match matched {
            None => {
                stopped = true;
                whole = false;
                break;
            }
            Some(h) if h.is_empty() => {
                done.push(row.seq);
                run.promoted += 1;
            }
            Some(h) => {
                held.push((row.seq, h));
                run.promoted_held += 1;
            }
        }
    }
    // Where the next batch starts: past every row this one examined,
    // unless the queue's end (or a row the index hasn't reached) came
    // first, when the next run retries the held rows from the head.
    let examined = done.len() + held.len();
    let after = if whole && rows.len() == PROMOTED_BATCH {
        rows[examined - 1].seq
    } else if stopped {
        examined
            .checked_sub(1)
            .map_or(seen.promoted_after, |i| rows[i].seq)
    } else {
        0
    };
    // Only rows that were percolated make another run worth having at
    // once: a batch of held rows waits for a commit or the idle poll.
    run.more |= stopped || (whole && rows.len() == PROMOTED_BATCH && !done.is_empty());
    if done.is_empty() && hits.is_empty() {
        seen.promoted_after = after;
        seen.hold(held);
        return Ok(());
    }
    let asts: HashMap<i64, &str> = parsed.iter().map(|p| (p.0, p.2)).collect();
    let results: Vec<(SearchHits<'_>, &str)> = hits
        .iter()
        .map(|(id, torrent_ids)| {
            (
                SearchHits {
                    saved_search_id: *id,
                    torrent_ids,
                },
                asts.get(id).copied().unwrap_or_default(),
            )
        })
        .collect();
    run.created
        .extend(store.record_promoted_rows(&done, &results, now)?);
    // Only once recorded: after a failed write the same batch is taken
    // again, with every search.
    seen.promoted_after = after;
    for seq in &done {
        seen.held.remove(seq);
    }
    seen.hold(held);
    Ok(())
}

/// Matches one promoted torrent against the searches it's due for: those
/// that existed when it was promoted and whose watermark has passed its
/// id (a search below it meets it in its own range), or only those in
/// `only` (the ones held last time). `None` when the budget stopped it
/// before they all ran; otherwise the searches held, which is empty once
/// the row is done. A search that fails in the index is passed over, so
/// one bad query can't hold the queue.
///
/// **Held:** each runs as a forward run does ([`forward_due`]'s
/// `hold_unresolved`), so `percolate` leaves out a search whose query
/// needs a field it can't answer for yet (GS-0: a `sig:<info hash>`
/// during the `payload_sig` backfill). One left out that reads a
/// population-tracked field ([`Node::population_fields`]) is held: it
/// matched nothing because it didn't run, and its row stays queued.
/// So is one whose `/…/` verify stopped at its regex budget (S8-12,
/// [`lodestar_search::Percolation::regex_stopped`], added to
/// `regex_stopped` for the caller to log): what it matched isn't known.
/// A `/…/` search isn't held for `search.trigram` off: [`percolate_one`]
/// runs it on the one name (X-trigram-switch).
#[allow(clippy::too_many_arguments)]
fn matched_promoted(
    index: &SearchIndex,
    searches: &[(i64, i64, &str, Node)],
    row: &PromotedDue,
    only: Option<&[i64]>,
    now: i64,
    cancel: &CancelToken,
    hits: &mut BTreeMap<i64, Vec<i64>>,
    (waiting, regex_stopped): (&HashSet<i64>, &mut Vec<i64>),
) -> Result<Option<Vec<i64>>, BoxError> {
    let due: Vec<Due<'_>> = searches
        .iter()
        .filter(|(id, watermark, ..)| *id <= row.searches_through && *watermark >= row.torrent_id)
        .filter(|(id, ..)| only.is_none_or(|o| o.contains(id)))
        .map(|(id, _, _, node)| promoted_due(*id, row.torrent_id, node))
        .collect();
    if due.is_empty() || row.torrent_id <= 0 {
        return Ok(Some(Vec::new()));
    }
    // Waiting after a regex stop: held without running.
    let (wait, due): (Vec<Due<'_>>, Vec<Due<'_>>) =
        due.into_iter().partition(|d| waiting.contains(&d.id));
    let mut held: Vec<i64> = wait.iter().map(|d| d.id).collect();
    if due.is_empty() {
        return Ok(Some(held));
    }
    let p = percolate_one(index, &due, row.torrent_id, now, cancel)?;
    if p.stopped {
        return Ok(None);
    }
    // A torrent the snapshot no longer reaches (removed since, and the
    // highest id) matches nothing: the row is done, never held for ever
    // on a search `percolate` passed over because its range was empty.
    if p.snapshot_max < row.torrent_id {
        return Ok(Some(Vec::new()));
    }
    let ran: HashSet<i64> = p
        .matched
        .iter()
        .map(|m| m.id)
        .chain(p.failed.iter().copied())
        .collect();
    regex_stopped.extend_from_slice(&p.regex_stopped);
    // With `search.trigram` off a `/…/` search still runs here, on the
    // one name (`percolate_one`, X-trigram-switch), so nothing is held
    // for it: its frozen watermark never reaches this id again.
    held.extend(
        due.iter()
            .filter(|d| {
                !ran.contains(&d.id)
                    && (!d.query.population_fields().is_empty() || p.regex_stopped.contains(&d.id))
            })
            .map(|d| d.id),
    );
    for m in p.matched {
        if m.torrent_ids.contains(&row.torrent_id) {
            hits.entry(m.id).or_default().push(row.torrent_id);
        }
    }
    Ok(Some(held))
}

/// A saved search's forward run from its watermark. It's held while a
/// `sig:<info hash>` can't resolve every reference (GS-0): its watermark
/// would otherwise move past clones that then never alert.
fn forward_due(id: i64, watermark: i64, query: &Node) -> Due<'_> {
    Due {
        id,
        watermark,
        query,
        utc_offset: 0,
        count_only: false,
        stems: false,
        stoppable: false,
        hold_unresolved: true,
    }
}

/// A saved search's one-off pass over a promoted torrent. Held as a
/// forward run is: its promotion row stays queued while it's held
/// ([`matched_promoted`]), so the pass runs once the backfill is done
/// instead of missing the clones of references not yet reached.
fn promoted_due(id: i64, torrent_id: i64, query: &Node) -> Due<'_> {
    Due {
        watermark: torrent_id - 1,
        ..forward_due(id, 0, query)
    }
}

/// Keeps each saved search's newest `keep` alerts.
fn prune(store: &mut Store, keep: usize) {
    match store.prune_alerts(keep) {
        Ok(0) => {}
        Ok(n) => lodestar_log::log_event!(
            crate::logging::events::ALERTS_PRUNED,
            alerts = lodestar_log::Count(n as u64)
        ),
        Err(e) => lodestar_log::log_event!(
            crate::logging::events::ALERTS_PRUNE_FAILED,
            error = lodestar_log::Error::new(&e)
        ),
    }
}

fn lock(store: &Mutex<Store>) -> std::sync::MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts the percolator over `search`'s serving index, reporting through
/// `hook` (the serving index's commit hook, which outlives swaps). It
/// stops when `stopped` turns true or its sender is gone, and returns at
/// once without doing anything if it's already stopped (fixture mode).
#[cfg(test)]
pub fn spawn(
    search: SearchHandle,
    hook: &CommitHook,
    store: Store,
    hub: Arc<EventHub>,
    adult: AdultVisibility,
    stopped: watch::Receiver<bool>,
    config: PercolatorConfig,
) -> JoinHandle<()> {
    spawn_with(search, hook, store, hub, adult, stopped, config, None)
}

/// [`spawn`], waking `notify` after each run that recorded alerts: the
/// notification dispatcher's wake (X-notify-dispatch). A wake is never
/// waited on, so the dispatcher can't hold the percolator back.
#[allow(clippy::too_many_arguments)]
pub fn spawn_with(
    search: SearchHandle,
    hook: &CommitHook,
    store: Store,
    hub: Arc<EventHub>,
    adult: AdultVisibility,
    mut stopped: watch::Receiver<bool>,
    config: PercolatorConfig,
    notify: Option<Arc<tokio::sync::Notify>>,
) -> JoinHandle<()> {
    if *stopped.borrow() {
        return tokio::spawn(async {});
    }
    // Before the watermark is read, so no commit falls between the two.
    let wake = listen(hook);
    let store = Arc::new(Mutex::new(store));
    tokio::spawn(async move {
        {
            let (search, store, wake) = (search.clone(), store.clone(), wake.clone());
            let keep = config.keep;
            let _ = tokio::task::spawn_blocking(move || {
                match search.index().watermark() {
                    Ok(w) => {
                        wake.through.fetch_max(w, Ordering::Relaxed);
                    }
                    Err(e) => lodestar_log::log_event!(
                        crate::logging::events::ALERTS_WATERMARK_FAILED,
                        error = lodestar_log::Error::new(&e)
                    ),
                }
                prune(&mut lock(&store), keep);
            })
            .await;
        }
        let mut next_prune = tokio::time::Instant::now() + config.prune_every;
        let seen = Arc::new(Mutex::new(Seen::default()));
        // Catch up at start: searches may be behind the index.
        let mut more = true;
        loop {
            if !more {
                tokio::select! {
                    biased;
                    _ = stopped.wait_for(|s| *s) => return,
                    () = wake.notify.notified() => {}
                    () = tokio::time::sleep_until(next_prune) => {}
                    () = tokio::time::sleep(config.promoted_poll) => {}
                }
            } else if *stopped.borrow() || stopped.has_changed().is_err() {
                return;
            }
            let prune_now = tokio::time::Instant::now() >= next_prune;
            if prune_now {
                next_prune = tokio::time::Instant::now() + config.prune_every;
            }
            let through = wake.through.load(Ordering::Relaxed);
            let (search, store, hub, adult, seen) = (
                search.clone(),
                store.clone(),
                hub.clone(),
                adult.clone(),
                seen.clone(),
            );
            let ran = tokio::task::spawn_blocking(move || {
                let mut store = lock(&store);
                if prune_now {
                    prune(&mut store, config.keep);
                }
                let started = Instant::now();
                let run = run_once(
                    &search.index(),
                    &mut store,
                    Some((&hub, &adult)),
                    through,
                    &config,
                    crate::unix_now(),
                    &mut seen.lock().unwrap_or_else(PoisonError::into_inner),
                );
                (run, started.elapsed())
            })
            .await;
            more = match ran {
                Ok((Ok(run), took)) => {
                    if run.alerts > 0
                        && let Some(notify) = &notify
                    {
                        notify.notify_one();
                    }
                    if run.alerts > 0 {
                        let mut searches: Vec<i64> =
                            run.created.iter().map(|a| a.saved_search_id).collect();
                        searches.dedup();
                        searches.sort_unstable();
                        searches.dedup();
                        lodestar_log::log_event!(
                            crate::logging::events::ALERTS_FOUND,
                            alerts = lodestar_log::Count(run.alerts as u64),
                            searches = lodestar_log::Count(searches.len() as u64),
                            events = lodestar_log::Count(run.events as u64),
                            took_ms = lodestar_log::Count(took.as_millis() as u64)
                        );
                    }
                    run.more
                }
                Ok((Err(e), _)) => {
                    lodestar_log::log_event!(
                        crate::logging::events::ALERTS_RUN_FAILED,
                        panicked = false,
                        error = lodestar_log::Error::new(&e)
                    );
                    retry(&mut stopped, &wake, config.retry).await
                }
                Err(e) => {
                    lodestar_log::log_event!(
                        crate::logging::events::ALERTS_RUN_FAILED,
                        panicked = true,
                        error = lodestar_log::Error::new(&e)
                    );
                    retry(&mut stopped, &wake, config.retry).await
                }
            };
        }
    })
}

/// Waits out `delay` (or a commit) after a failure; whether to run again
/// at once. A stop ends the wait and the task notices it next.
async fn retry(stopped: &mut watch::Receiver<bool>, wake: &Wake, delay: Duration) -> bool {
    tokio::select! {
        biased;
        _ = stopped.wait_for(|s| *s) => {}
        () = wake.notify.notified() => {}
        () = tokio::time::sleep(delay) => {}
    }
    true
}

/// A saved search's query as alerts run it: unverified items stay out
/// unless it names `verified:` itself, as in a search (§18.6, SRC-3).
fn alert_query(node: Node) -> Node {
    node.without_unverified()
}

#[cfg(test)]
mod tests {
    /// GS-0 and X-percolate-promoted-hold: both the forward run and a
    /// promoted torrent's pass wait for the `payload_sig` backfill.
    #[test]
    fn forward_runs_and_promoted_passes_both_hold() {
        let q = Node::All;
        let f = super::forward_due(3, 40, &q);
        assert!(f.hold_unresolved);
        assert_eq!((f.id, f.watermark, f.count_only), (3, 40, false));
        let p = super::promoted_due(3, 41, &q);
        assert!(p.hold_unresolved);
        assert_eq!((p.id, p.watermark, p.count_only), (3, 40, false));
    }

    #[test]
    fn alerts_leave_unverified_items_out_unless_asked() {
        use lodestar_search::parse;
        assert_eq!(
            super::alert_query(parse("movie").unwrap()),
            parse("movie verified:yes,imported").unwrap()
        );
        assert_eq!(
            super::alert_query(Node::All),
            parse("verified:yes,imported").unwrap()
        );
        let asked = parse("movie verified:yes,no").unwrap();
        assert_eq!(super::alert_query(asked.clone()), asked);
    }

    use std::sync::atomic::AtomicBool;

    use lodestar_search::{LiveConfig, LiveIndexer, Serving, ServingConfig, parse};
    use lodestar_store::claims::Claims;
    use lodestar_store::unverified::{Network, NewUnverified, Promoted};
    use lodestar_store::{
        NewTorrent, PreparedTorrent, SavedSearchInput, SearchableCodes, SourceId, StoreConfig,
        flags,
    };

    use super::*;

    const NOW: i64 = 1_700_000_100;

    /// A single-file torrent's info dictionary, bencoded.
    fn info(name: &str) -> Vec<u8> {
        let mut raw = b"d6:lengthi2000000000e4:name".to_vec();
        raw.extend(format!("{}:{name}", name.len()).bytes());
        raw.extend(b"12:piece lengthi65536e6:pieces20:");
        raw.extend([0u8; 20]);
        raw.push(b'e');
        raw
    }

    fn add(store: &mut Store, names: &[String]) -> Vec<i64> {
        let raws: Vec<Vec<u8>> = names.iter().map(|n| info(n)).collect();
        let infos: Vec<_> = raws
            .iter()
            .map(|r| lodestar_metainfo::Info::parse(r).unwrap())
            .collect();
        let batch: Vec<NewTorrent<'_>> = infos
            .iter()
            .zip(&raws)
            .map(|(info, raw)| NewTorrent {
                info,
                raw_info: Some(raw),
                discovered_at: NOW,
                metadata_at: NOW,
                extra_flags: 0,
                source: SourceId::new(0).unwrap(),
            })
            .collect();
        store
            .insert(&batch)
            .unwrap()
            .into_iter()
            .map(|i| i.id())
            .collect()
    }

    /// Torrent `i` is `Show.{i}`, with `Even` when `i` is even.
    fn names(from: usize, to: usize) -> Vec<String> {
        (from..to)
            .map(|i| {
                if i % 2 == 0 {
                    format!("Show.{i}.Even")
                } else {
                    format!("Show.{i}")
                }
            })
            .collect()
    }

    fn save(store: &mut Store, name: &str, q: &str, watermark: i64) -> i64 {
        let ast = serde_json::to_string(&parse(q).unwrap()).unwrap();
        store
            .create_saved_search(
                &SavedSearchInput {
                    name,
                    query: q,
                    ast: &ast,
                    sort: None,
                    alert: true,
                    rss: false,
                    channels: 0,
                    paused: false,
                },
                watermark,
                0,
            )
            .unwrap()
    }

    struct Setup {
        _dir: tempfile::TempDir,
        db: std::path::PathBuf,
        store: Store,
        index: SearchIndex,
    }

    /// A store with `n` torrents, all indexed.
    fn setup(n: usize) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        add(&mut store, &names(0, n));
        let index = SearchIndex::in_memory().unwrap();
        index_all(&index, &mut store);
        Setup {
            _dir: dir,
            db,
            store,
            index,
        }
    }

    fn index_all(index: &SearchIndex, store: &mut Store) {
        let mut w = index.writer(15 << 20).unwrap();
        while w.catch_up(store, 10_000).unwrap() > 0 {}
        w.commit().unwrap();
    }

    fn alert_ids(store: &Store, id: i64) -> Vec<i64> {
        let mut t: Vec<i64> = store
            .alerts(id, None, usize::MAX)
            .unwrap()
            .iter()
            .map(|a| a.torrent_id)
            .collect();
        t.sort_unstable();
        t
    }

    fn evens(from: i64, to: i64) -> Vec<i64> {
        // Ids start at 1 for torrent 0, so even names have odd ids.
        (from..=to).filter(|id| (id - 1) % 2 == 0).collect()
    }

    fn quick() -> PercolatorConfig {
        PercolatorConfig::default()
    }

    #[test]
    fn only_the_new_range_alerts_and_a_paused_search_waits() {
        let mut s = setup(40);
        let even = save(&mut s.store, "even", "Even", 20);
        let paused = save(&mut s.store, "paused", "Even", 20);
        let mut p = s.store.saved_search(paused).unwrap().unwrap();
        p.paused = true;
        s.store
            .update_saved_search(
                paused,
                &SavedSearchInput {
                    name: &p.name,
                    query: &p.query,
                    ast: &p.ast,
                    sort: None,
                    alert: p.alert,
                    rss: p.rss,
                    channels: 0,
                    paused: true,
                },
                0,
                0,
            )
            .unwrap();
        let run = run_once(
            &s.index,
            &mut s.store,
            None,
            30,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!((run.searches, run.more), (1, false));
        assert_eq!(alert_ids(&s.store, even), evens(21, 30));
        assert!(alert_ids(&s.store, paused).is_empty());
        assert_eq!(s.store.saved_search(paused).unwrap().unwrap().watermark, 20);
        // Up to the end.
        run_once(
            &s.index,
            &mut s.store,
            None,
            40,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!(alert_ids(&s.store, even), evens(21, 40));
    }

    #[test]
    fn rerunning_or_a_fresh_task_adds_nothing() {
        let mut s = setup(30);
        let id = save(&mut s.store, "even", "Even", 0);
        let first = run_once(
            &s.index,
            &mut s.store,
            None,
            30,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!(first.alerts, 15);
        let again = run_once(
            &s.index,
            &mut s.store,
            None,
            30,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!((again.searches, again.alerts), (0, 0));
        // A crash after the run but before the watermark was seen: the
        // same range recorded again adds nothing (B8's unique key).
        let hits: Vec<i64> = evens(1, 30);
        assert!(
            s.store
                .record_percolation(
                    30,
                    &[SearchHits {
                        saved_search_id: id,
                        torrent_ids: &hits
                    }],
                    NOW
                )
                .unwrap()
                .is_empty()
        );
        // A fresh connection, as after a restart.
        let mut fresh = Store::open(&s.db, StoreConfig::default()).unwrap();
        let run = run_once(
            &s.index,
            &mut fresh,
            None,
            30,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!(run.alerts, 0);
        assert_eq!(alert_ids(&fresh, id), evens(1, 30));
    }

    #[test]
    fn a_capped_catch_up_loses_nothing() {
        let mut s = setup(250);
        let a = save(&mut s.store, "even", "Even", 0);
        let b = save(&mut s.store, "all", "Show", 100);
        let config = PercolatorConfig {
            max_range: 40,
            ..quick()
        };
        let mut runs = 0;
        loop {
            let run = run_once(
                &s.index,
                &mut s.store,
                None,
                250,
                &config,
                NOW,
                &mut Seen::default(),
            )
            .unwrap();
            runs += 1;
            if !run.more {
                break;
            }
            assert!(runs < 20);
        }
        assert_eq!(runs, 7, "250 ids at 40 a run, most behind first");
        assert_eq!(alert_ids(&s.store, a), evens(1, 250));
        assert_eq!(alert_ids(&s.store, b), (101..=250).collect::<Vec<_>>());
        for id in [a, b] {
            assert_eq!(s.store.saved_search(id).unwrap().unwrap().watermark, 250);
        }
    }

    #[test]
    fn keep_bounds_a_run_and_pruning_bounds_the_rest() {
        let mut s = setup(60);
        let id = save(&mut s.store, "all", "Show", 0);
        let config = PercolatorConfig {
            keep: 10,
            ..quick()
        };
        run_once(
            &s.index,
            &mut s.store,
            None,
            30,
            &config,
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!(alert_ids(&s.store, id), (21..=30).collect::<Vec<_>>());
        run_once(
            &s.index,
            &mut s.store,
            None,
            60,
            &config,
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!(alert_ids(&s.store, id).len(), 20);
        prune(&mut s.store, 10);
        assert_eq!(alert_ids(&s.store, id), (51..=60).collect::<Vec<_>>());
    }

    #[test]
    fn the_budget_stops_a_run_and_the_next_resumes_it() {
        let mut s = setup(20);
        let ids: Vec<i64> = (0..5)
            .map(|i| save(&mut s.store, &format!("s{i}"), "Even", 0))
            .collect();
        let spent = PercolatorConfig {
            budget: Duration::ZERO,
            ..quick()
        };
        let run = run_once(
            &s.index,
            &mut s.store,
            None,
            20,
            &spent,
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!((run.searches, run.alerts, run.more), (0, 0, true));
        for id in &ids {
            assert_eq!(s.store.saved_search(*id).unwrap().unwrap().watermark, 0);
        }
        let run = run_once(
            &s.index,
            &mut s.store,
            None,
            20,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!((run.searches, run.alerts, run.more), (5, 50, false));
    }

    #[test]
    fn an_unreadable_query_is_skipped_and_kept_where_it_was() {
        let mut s = setup(10);
        let good = save(&mut s.store, "good", "Even", 0);
        let bad = s
            .store
            .create_saved_search(
                &SavedSearchInput {
                    name: "bad",
                    query: "x",
                    ast: r#"{"op":"no such op"}"#,
                    sort: None,
                    alert: true,
                    rss: false,
                    channels: 0,
                    paused: false,
                },
                0,
                0,
            )
            .unwrap();
        let run = run_once(
            &s.index,
            &mut s.store,
            None,
            10,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!((run.searches, run.unreadable, run.more), (1, 1, false));
        assert_eq!(alert_ids(&s.store, good).len(), 5);
        assert_eq!(s.store.saved_search(bad).unwrap().unwrap().watermark, 0);
    }

    /// An import as another indexer's database gives it: no info dict,
    /// so the index says `verified:imported` (X-import-verified-no).
    fn add_import(store: &mut Store, name: &str) -> i64 {
        let raw = info(name);
        let parsed = lodestar_metainfo::Info::parse(&raw).unwrap();
        let mut p = store.preparer().prepare(&parsed, None).unwrap();
        p.info_size = 0;
        let rows = [PreparedTorrent {
            torrent: &p,
            discovered_at: NOW,
            metadata_at: NOW,
            extra_flags: flags::IMPORTED,
            source: SourceId::new(0).unwrap(),
            verified: true,
        }];
        store
            .write(&lodestar_store::WriteBatch {
                prepared: &rows,
                ..Default::default()
            })
            .unwrap();
        store.find(&p.info_hash).unwrap().unwrap()
    }

    /// X-saved-verified-rewrite: saved searches made with Show unverified
    /// before imports had their own value keep finding imports, from
    /// their watermark on, and the rewrite runs once.
    #[test]
    fn a_rewritten_show_unverified_alert_finds_imports_without_refiring() {
        let mut s = setup(10);
        let top = save(&mut s.store, "top", "Even verified:yes,no", 0);
        let reversed = save(&mut s.store, "reversed", "Even verified:no,yes", 0);
        let nested = save(&mut s.store, "nested", "Even (verified:yes,no | zzz)", 0);
        let yes = save(&mut s.store, "yes", "Even verified:yes", 0);
        let has_imported = save(&mut s.store, "has", "Even verified:yes,imported", 0);
        let negated = save(&mut s.store, "negated", "Even -verified:yes,no", 0);
        let bad = s
            .store
            .create_saved_search(
                &SavedSearchInput {
                    name: "bad",
                    query: "x",
                    ast: r#"{"op":"no such op"}"#,
                    sort: None,
                    alert: true,
                    rss: false,
                    channels: 0,
                    paused: false,
                },
                0,
                0,
            )
            .unwrap();
        let run = |s: &mut Setup, through| {
            run_once(
                &s.index,
                &mut s.store,
                None,
                through,
                &quick(),
                NOW,
                &mut Seen::default(),
            )
            .unwrap()
        };
        run(&mut s, 10);
        let old = evens(1, 10);
        assert_eq!(alert_ids(&s.store, top), old);
        let ids = [top, reversed, nested, yes, has_imported, negated, bad];
        let before: Vec<_> = ids
            .iter()
            .map(|&id| s.store.saved_search(id).unwrap().unwrap())
            .collect();

        // The start after the upgrade.
        let n = s
            .store
            .rewrite_saved_verified(crate::services::rewrite_saved_ast)
            .unwrap()
            .unwrap();
        assert_eq!((n.rewritten, n.unparseable, n.too_long), (4, 1, 0));
        for b in &before {
            let a = s.store.saved_search(b.id).unwrap().unwrap();
            let all = "verified:yes,imported,no";
            if [top, reversed, nested, negated].contains(&b.id) {
                assert!(a.query.contains(all), "{}", a.query);
                let node: Node = serde_json::from_str(&a.ast).unwrap();
                assert_eq!(node, parse(&a.query).unwrap(), "{}", a.query);
                assert_eq!(
                    (a.watermark, a.updated_at, a.paused),
                    (b.watermark, b.updated_at, b.paused)
                );
            } else {
                assert_eq!(&a, b, "{} is untouched", b.name);
            }
        }
        // A second start does nothing.
        assert_eq!(
            s.store
                .rewrite_saved_verified(crate::services::rewrite_saved_ast)
                .unwrap(),
            None
        );

        // An import and a crawled torrent arrive.
        let import = add_import(&mut s.store, "Show.Import.Even");
        let crawled = add(&mut s.store, &["Show.Crawled.Even".into()])[0];
        index_all(&s.index, &mut s.store);
        let created = run(&mut s, crawled.max(import)).alerts;
        let new = {
            let mut v = vec![import, crawled];
            v.sort_unstable();
            v
        };
        let with = |old: &[i64], new: &[i64]| {
            let mut v = [old, new].concat();
            v.sort_unstable();
            v
        };
        for id in [top, reversed, nested, has_imported] {
            assert_eq!(alert_ids(&s.store, id), with(&old, &new), "search {id}");
        }
        // `verified:yes` alone now means hashed here.
        assert_eq!(alert_ids(&s.store, yes), with(&old, &[crawled]));
        // Matched nothing before #1139, and still matches nothing.
        assert!(alert_ids(&s.store, negated).is_empty());
        // No old hit fired again: two new alerts each for four searches,
        // one for `verified:yes`.
        assert_eq!(created, 4 * 2 + 1);
        assert_eq!(
            s.store.saved_search(bad).unwrap().unwrap().ast,
            before[6].ast
        );
    }

    /// A rebuild swaps a new index in partway through a capped catch-up:
    /// every match is recorded once.
    #[test]
    fn a_swap_midway_neither_loses_nor_repeats() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let root = tmp.path().join("index");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        add(&mut store, &names(0, 300));
        let old = lodestar_search::IndexVersion::CURRENT;
        {
            let index = SearchIndex::open(&root.join(old.dir_name())).unwrap();
            index_all(&index, &mut store);
        }
        let new = lodestar_search::IndexVersion {
            tokenizer: old.tokenizer + 1,
            ..old
        };
        let hold = Arc::new(AtomicBool::new(true));
        let serving = Arc::new(
            Serving::open_or_rebuild(
                &root,
                &db,
                ServingConfig {
                    live: LiveConfig {
                        heap_bytes: 15 << 20,
                        poll: Duration::from_millis(20),
                        commit_every: Duration::from_millis(50),
                        ..LiveConfig::default()
                    },
                    version: new,
                    hold_before_finish: Some(hold.clone()),
                    ..ServingConfig::default()
                },
            )
            .unwrap(),
        );
        let handle = SearchHandle::serving(serving.clone());
        let id = save(&mut store, "even", "Even", 0);
        let config = PercolatorConfig {
            max_range: 70,
            ..quick()
        };
        let before = handle.index();
        run_once(
            &handle.index(),
            &mut store,
            None,
            300,
            &config,
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        run_once(
            &handle.index(),
            &mut store,
            None,
            300,
            &config,
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!(store.saved_search(id).unwrap().unwrap().watermark, 140);
        // Let the rebuild finish and swap.
        hold.store(false, Ordering::Relaxed);
        let start = Instant::now();
        while serving.rebuilding() || Arc::ptr_eq(&before, &handle.index()) {
            assert!(start.elapsed() < Duration::from_secs(60), "the swap");
            std::thread::sleep(Duration::from_millis(10));
        }
        while run_once(
            &handle.index(),
            &mut store,
            None,
            300,
            &config,
            NOW,
            &mut Seen::default(),
        )
        .unwrap()
        .more
        {}
        assert_eq!(alert_ids(&store, id), evens(1, 300));
        drop((before, handle));
        Arc::try_unwrap(serving).unwrap().shutdown().unwrap();
    }

    const CODES: SearchableCodes = SearchableCodes {
        stage: 5,
        newly: 10,
        delay: 11,
    };

    /// A feed's unverified item for `name`: its id, below every torrent
    /// stored after it.
    fn unverified(store: &mut Store, name: &str) -> i64 {
        let feed = store.register_source("feed", "1", NOW).unwrap();
        let raw = info(name);
        let parsed = lodestar_metainfo::Info::parse(&raw).unwrap();
        let hash = store.preparer().prepare(&parsed, None).unwrap().info_hash.0;
        let claims = Claims {
            name: Some(name.into()),
            ..Claims::default()
        };
        store
            .put_unverified(&[NewUnverified {
                network: Network::Bt,
                key: &hash,
                source: feed,
                private_source: false,
                claims: Some(&claims),
                at: NOW,
            }])
            .unwrap();
        store.unverified(Network::Bt, &hash).unwrap().unwrap().id
    }

    /// Its verified metadata arrives: `name`'s info dict promotes item `id`.
    fn promote(store: &mut Store, id: i64, name: &str, extra_flags: i64) -> Promoted {
        let raw = info(name);
        let parsed = lodestar_metainfo::Info::parse(&raw).unwrap();
        let prepared = store.preparer().prepare(&parsed, None).unwrap();
        store
            .promote(
                id,
                &PreparedTorrent {
                    torrent: &prepared,
                    discovered_at: NOW,
                    metadata_at: NOW,
                    extra_flags,
                    source: SourceId::new(0).unwrap(),
                    verified: true,
                },
                CODES,
                NOW,
            )
            .unwrap()
    }

    /// An unverified item `Promo.Even` below 20 indexed torrents, and a
    /// search for `Promo` (and one for `Even`) whose watermark has passed
    /// it: the forward run will never reach the item's id.
    fn promo_setup() -> (Setup, i64, i64, i64) {
        let mut s = setup(0);
        let item = unverified(&mut s.store, "Promo.Even");
        add(&mut s.store, &names(0, 20));
        index_all(&s.index, &mut s.store);
        let w = s.index.watermark().unwrap();
        assert!(w > item);
        let promo = save(&mut s.store, "promo", "Promo", w);
        let even = save(&mut s.store, "even", "Even", w);
        (s, item, promo, even)
    }

    fn run(s: &mut Setup, through: i64) -> Run {
        run_once(
            &s.index,
            &mut s.store,
            None,
            through,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap()
    }

    #[test]
    fn a_promoted_id_below_the_watermark_alerts_once() {
        let (mut s, item, promo, even) = promo_setup();
        let w = s.index.watermark().unwrap();
        assert_eq!(
            promote(&mut s.store, item, "Promo.Even", 0),
            Promoted::Kept(item)
        );
        // Not before the index has applied the promotion.
        let r = run(&mut s, w);
        assert_eq!((r.promoted, r.alerts), (0, 0));
        assert!(alert_ids(&s.store, promo).is_empty());
        index_all(&s.index, &mut s.store);
        let r = run(&mut s, w);
        assert_eq!((r.promoted, r.alerts, r.more), (1, 2, false));
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
        assert_eq!(alert_ids(&s.store, even), vec![item]);
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
        // Nothing twice.
        let r = run(&mut s, w);
        assert_eq!((r.promoted, r.alerts), (0, 0));
        assert_eq!(s.store.saved_search(promo).unwrap().unwrap().watermark, w);
    }

    #[test]
    fn a_crash_between_hit_and_cursor_replays_without_duplicates() {
        let (mut s, item, promo, even) = promo_setup();
        let w = s.index.watermark().unwrap();
        promote(&mut s.store, item, "Promo.Even", 0);
        index_all(&s.index, &mut s.store);
        let due = s.store.promoted_due(i64::MAX, 10).unwrap();
        assert_eq!(due.len(), 1);
        // The state a crash would leave if the hits and the row weren't one
        // transaction (they are): `promo`'s hit committed, its queue row
        // not. The row stays, and the replay matches the same id again.
        let ast = s.store.saved_search(promo).unwrap().unwrap().ast;
        let created = s
            .store
            .record_promoted(
                due[0].seq - 1,
                &[(
                    SearchHits {
                        saved_search_id: promo,
                        torrent_ids: &[item],
                    },
                    ast.as_str(),
                )],
                NOW,
            )
            .unwrap();
        assert_eq!(created.len(), 1);
        assert_eq!(s.store.promoted_due(i64::MAX, 10).unwrap(), due);
        // A restart: the row is read from the file again.
        s.store = Store::open(&s.db, StoreConfig::default()).unwrap();
        let r = run(&mut s, w);
        assert_eq!((r.promoted, r.alerts), (1, 1), "only `even` is new");
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
        assert_eq!(alert_ids(&s.store, even), vec![item]);
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
    }

    #[test]
    fn restart_continuity_and_no_backfill() {
        let (mut s, item, promo, _) = promo_setup();
        let w = s.index.watermark().unwrap();
        promote(&mut s.store, item, "Promo.Even", 0);
        // Created after the promotion, at the index's watermark: like any
        // new search, it doesn't alert on what came before it.
        let later = save(&mut s.store, "later", "Promo", w);
        index_all(&s.index, &mut s.store);
        // Restart before the percolator ran.
        s.store = Store::open(&s.db, StoreConfig::default()).unwrap();
        run(&mut s, w);
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
        assert!(alert_ids(&s.store, later).is_empty());
    }

    #[test]
    fn a_merge_held_or_hidden_promotion_does_not_alert() {
        let (mut s, item, promo, even) = promo_setup();
        let w = s.index.watermark().unwrap();
        // Merged: the crawler stored the hash before its item was fetched.
        let merged = unverified(&mut s.store, "Promo.Merged.Even");
        let stored = add(&mut s.store, &["Promo.Merged.Even".to_string()])[0];
        assert_eq!(
            promote(&mut s.store, merged, "Promo.Merged.Even", 0),
            Promoted::Merged(stored)
        );
        // Held: a CS-1 hash arrived before its metadata.
        // Held: a hybrid whose other hash is CS-1 (holding the item's own
        // key would take the item with it, V14).
        let held = unverified(&mut s.store, "Promo.Held.Even");
        let raw = info("Promo.Held.Even");
        let parsed = lodestar_metainfo::Info::parse(&raw).unwrap();
        let mut hybrid = s.store.preparer().prepare(&parsed, None).unwrap();
        hybrid.info_hash_v2 = Some(lodestar_metainfo::InfoHashV2([0xcd; 32]));
        s.store.add_cs_hashes(&[[0xcd; 20]], 0, NOW).unwrap();
        let got = s
            .store
            .promote(
                held,
                &PreparedTorrent {
                    torrent: &hybrid,
                    discovered_at: NOW,
                    metadata_at: NOW,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                    verified: true,
                },
                CODES,
                NOW,
            )
            .unwrap();
        assert_eq!(got, Promoted::Held);
        // Hidden by a filter rule.
        assert_eq!(
            promote(&mut s.store, item, "Promo.Even", flags::HIDDEN),
            Promoted::Kept(item)
        );
        assert_eq!(s.store.promoted_due(i64::MAX, 10).unwrap().len(), 1);
        index_all(&s.index, &mut s.store);
        let through = s.index.watermark().unwrap();
        run(&mut s, through);
        // The merged torrent alerts once, in its own range, as any new
        // torrent; the promotion that found it adds nothing.
        assert_eq!(alert_ids(&s.store, promo), vec![item, stored]);
        assert!(stored > w);
        // A hidden torrent's alert is never shown or counted (B8).
        let shown: Vec<i64> = s
            .store
            .shown_alerts(even, None, 10, None, false)
            .unwrap()
            .iter()
            .map(|a| a.torrent_id)
            .collect();
        assert_eq!(shown, vec![stored]);
        assert_eq!(s.store.unread_shown(None).unwrap(), 2, "`stored` twice");
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
    }

    /// Info hashes that can't be looked up fail the promoted torrent's
    /// pass, and its row stays queued: the alert arrives once the store
    /// reads again, and once only (X-index-bytes).
    #[test]
    fn a_promoted_torrent_waits_out_a_failed_hash_look_up() {
        use lodestar_search::hashes::{Hash, HashIds, Resolved};
        #[derive(Default)]
        struct Flaky(AtomicBool, Resolved);
        impl HashIds for Flaky {
            fn ids(
                &self,
                hashes: &[Hash],
                cancel: &CancelToken,
            ) -> lodestar_search::Result<Resolved> {
                if self.0.load(Ordering::Relaxed) {
                    return Err(lodestar_store::Error::Invalid("injected").into());
                }
                self.1.ids(hashes, cancel)
            }
        }
        let (mut s, item, promo, _) = promo_setup();
        let raw = info("Promo.Even");
        let hash = lodestar_metainfo::Info::parse(&raw).unwrap().v1.unwrap();
        let w = s.index.watermark().unwrap();
        let by_hash = save(&mut s.store, "by hash", &format!("hash:{hash}"), w);
        let ids = Arc::new(Flaky(
            AtomicBool::new(true),
            Resolved::from([(hash.0, vec![item as u64])]),
        ));
        s.index = s.index.clone().with_hash_ids(ids.clone());
        assert_eq!(
            promote(&mut s.store, item, "Promo.Even", 0),
            Promoted::Kept(item)
        );
        index_all(&s.index, &mut s.store);
        let through = s.index.watermark().unwrap();
        let mut seen = Seen::default();
        let mut try_run = |s: &mut Setup| {
            run_once(
                &s.index,
                &mut s.store,
                None,
                through,
                &quick(),
                NOW,
                &mut seen,
            )
        };
        assert!(try_run(&mut s).is_err());
        assert!(alert_ids(&s.store, by_hash).is_empty());
        assert_eq!(
            s.store.promoted_due(i64::MAX, 10).unwrap().len(),
            1,
            "queued"
        );

        ids.0.store(false, Ordering::Relaxed);
        for _ in 0..2 {
            try_run(&mut s).unwrap();
            assert_eq!(alert_ids(&s.store, by_hash), vec![item]);
            assert_eq!(alert_ids(&s.store, promo), vec![item]);
            assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
        }
    }

    /// The runner's case: the index's log seq passed the promotion before
    /// its ids reached the promoted one (a rebuild from empty, a backlog).
    #[test]
    fn a_row_the_index_has_not_reached_waits_without_spinning() {
        let mut s = setup(0);
        add(&mut s.store, &names(0, 5));
        let item = unverified(&mut s.store, "Promo.Even");
        add(&mut s.store, &names(5, 20));
        let promo = save(&mut s.store, "promo", "Promo", 21);
        assert_eq!(
            promote(&mut s.store, item, "Promo.Even", 0),
            Promoted::Kept(item)
        );
        s.index = SearchIndex::in_memory().unwrap();
        let mut w = s.index.writer(15 << 20).unwrap();
        w.catch_up(&mut s.store, 2).unwrap();
        w.commit().unwrap();
        assert!(s.index.watermark().unwrap() < item);
        let applied = s.index.reindex_watermark().unwrap();
        assert_eq!(
            s.store.promoted_due(applied, 10).unwrap().len(),
            1,
            "applied"
        );
        for _ in 0..3 {
            let r = run(&mut s, 2);
            assert_eq!((r.promoted, r.more), (0, false), "it waits, not spins");
        }
        assert_eq!(s.store.promoted_due(i64::MAX, 10).unwrap().len(), 1);
        while w.catch_up(&mut s.store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        let r = run(&mut s, 2);
        assert_eq!((r.promoted, r.more), (1, false));
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
    }

    /// The file index lost its documents (a crash between the two
    /// commits): it takes the log's head at once but its ids start again,
    /// so a promoted id it hasn't reached waits, then alerts once.
    #[test]
    fn a_row_the_file_index_has_not_reached_waits() {
        let mut s = setup(0);
        add(&mut s.store, &names(0, 5));
        let item = unverified(&mut s.store, "Promo.Even");
        add(&mut s.store, &names(5, 20));
        let promo = save(&mut s.store, "promo", "Promo", 21);
        let path = s._dir.path().join("index");
        {
            let index = SearchIndex::open(&path).unwrap();
            index_all(&index, &mut s.store);
        }
        promote(&mut s.store, item, "Promo.Even", 0);
        std::fs::remove_dir_all(path.join("files")).unwrap();
        s.index = SearchIndex::open(&path).unwrap();
        let mut w = s.index.writer(15 << 20).unwrap();
        w.catch_up(&mut s.store, 2).unwrap();
        w.commit().unwrap();
        let seq = s.store.promoted_due(i64::MAX, 1).unwrap()[0].seq;
        assert!(s.index.reindex_watermark().unwrap() >= seq, "applied");
        assert!(s.index.watermark().unwrap() >= item);
        assert!(s.index.files_watermark().unwrap() < item);
        let r = run(&mut s, 2);
        assert_eq!((r.promoted, r.more), (0, false), "it waits for the files");
        while w.catch_up(&mut s.store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        let r = run(&mut s, 2);
        assert_eq!(r.promoted, 1);
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
    }

    /// A search still below the promoted id meets it in its own range,
    /// once, and the promoted pass adds nothing to it.
    #[test]
    fn a_search_below_the_promoted_id_alerts_once() {
        let (mut s, item, promo, _) = promo_setup();
        let w = s.index.watermark().unwrap();
        let low = save(&mut s.store, "low", "Promo", 0);
        promote(&mut s.store, item, "Promo.Even", 0);
        index_all(&s.index, &mut s.store);
        let r = run(&mut s, w);
        assert_eq!(r.promoted, 1);
        assert_eq!(alert_ids(&s.store, low), vec![item]);
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
        let again = run(&mut s, w);
        assert_eq!((again.alerts, again.promoted), (0, 0));
    }

    #[test]
    fn an_unreadable_search_does_not_hold_the_queue() {
        let (mut s, item, promo, even) = promo_setup();
        let w = s.index.watermark().unwrap();
        let e = s.store.saved_search(even).unwrap().unwrap();
        s.store
            .update_saved_search(
                even,
                &SavedSearchInput {
                    name: &e.name,
                    query: &e.query,
                    ast: r#"{"op":"no such op"}"#,
                    sort: None,
                    alert: true,
                    rss: false,
                    channels: 0,
                    paused: false,
                },
                0,
                0,
            )
            .unwrap();
        promote(&mut s.store, item, "Promo.Even", 0);
        index_all(&s.index, &mut s.store);
        let r = run(&mut s, w);
        assert_eq!((r.promoted, r.unreadable), (1, 0));
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
        assert!(alert_ids(&s.store, even).is_empty());
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
    }

    /// Quarantined after promotion, before the percolator ran: it's
    /// deleted, so nothing alerts and the row is still consumed.
    #[test]
    fn a_quarantined_promotion_does_not_alert() {
        let (mut s, item, promo, _) = promo_setup();
        let w = s.index.watermark().unwrap();
        promote(&mut s.store, item, "Promo.Even", 0);
        index_all(&s.index, &mut s.store);
        let raw = info("Promo.Even");
        let parsed = lodestar_metainfo::Info::parse(&raw).unwrap();
        let hash = s
            .store
            .preparer()
            .prepare(&parsed, None)
            .unwrap()
            .info_hash
            .0;
        assert_eq!(s.store.delete_torrents(&[hash]).unwrap(), vec![item]);
        index_all(&s.index, &mut s.store);
        let r = run(&mut s, w);
        assert_eq!((r.promoted, r.alerts), (1, 0));
        assert!(alert_ids(&s.store, promo).is_empty());
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
    }

    #[test]
    fn a_full_batch_leaves_the_rest_for_the_next_run() {
        let mut s = setup(0);
        let items: Vec<i64> = (0..PROMOTED_BATCH + 3)
            .map(|i| unverified(&mut s.store, &format!("Promo.{i}")))
            .collect();
        add(&mut s.store, &names(0, 5));
        index_all(&s.index, &mut s.store);
        let w = s.index.watermark().unwrap();
        let promo = save(&mut s.store, "promo", "Promo", w);
        for (i, id) in items.iter().enumerate() {
            promote(&mut s.store, *id, &format!("Promo.{i}"), 0);
        }
        index_all(&s.index, &mut s.store);
        let first = run(&mut s, w);
        assert_eq!((first.promoted, first.more), (PROMOTED_BATCH, true));
        let second = run(&mut s, w);
        assert_eq!((second.promoted, second.more), (3, false));
        assert_eq!(alert_ids(&s.store, promo), items);
    }

    /// A saved search whose regex keeps running out of time is logged
    /// once an hour, not every run, and waits longer each time (RX-1,
    /// S8-12).
    #[test]
    fn a_regex_stop_is_logged_at_most_hourly_and_backs_off() {
        let mut seen = Seen::default();
        let hour = REGEX_WARN_EVERY;
        assert!(seen.regex_stopped(1, 0));
        assert!(seen.regex_waiting(1, 59) && !seen.regex_waiting(1, 60));
        assert!(!seen.regex_stopped(1, 60));
        // Twice the wait now.
        assert!(seen.regex_waiting(1, 179) && !seen.regex_waiting(1, 180));
        assert!(seen.regex_stopped(2, 60));
        assert!(!seen.regex_stopped(1, hour - 1));
        assert!(seen.regex_stopped(1, hour));
        assert!(!seen.regex_stopped(2, hour));
        // Only the last hour's are remembered.
        assert!(!seen.regex_stopped(1, 2 * hour - 1));
        assert_eq!(seen.regex_warned.len(), 1);
        assert!(seen.regex_stopped(2, 2 * hour));
        // The wait stops growing at an hour, and ends once it runs whole.
        for _ in 0..10 {
            seen.regex_stopped(3, 0);
        }
        assert_eq!(seen.regex_backoff[&3].1, REGEX_BACKOFF.1);
        seen.regex_ran(3);
        assert!(!seen.regex_waiting(3, 0));
    }

    /// A saved search deleted, saved again without a `/…/` term, or
    /// paused, is forgotten by the regex waits and warnings on the next
    /// run (a resumed one runs at once).
    #[test]
    fn regex_waits_are_forgotten_for_searches_gone_or_without_a_regex() {
        let mut s = setup(4);
        let gone = save(&mut s.store, "gone", "/show/", 0);
        let plain = save(&mut s.store, "plain", "/show/", 0);
        let kept = save(&mut s.store, "kept", "/show/", 0);
        let paused = save(&mut s.store, "paused", "/show/", 0);
        let mut seen = Seen::default();
        for id in [gone, plain, kept, paused] {
            seen.regex_stopped(id, NOW);
        }
        s.store.delete_saved_search(gone).unwrap();
        let p = s.store.saved_search(paused).unwrap().unwrap();
        s.store
            .update_saved_search(
                paused,
                &SavedSearchInput {
                    name: &p.name,
                    query: &p.query,
                    ast: &p.ast,
                    sort: None,
                    alert: p.alert,
                    rss: p.rss,
                    channels: 0,
                    paused: true,
                },
                0,
                0,
            )
            .unwrap();
        let p = s.store.saved_search(plain).unwrap().unwrap();
        let ast = serde_json::to_string(&parse("show").unwrap()).unwrap();
        s.store
            .update_saved_search(
                plain,
                &SavedSearchInput {
                    name: &p.name,
                    query: "show",
                    ast: &ast,
                    sort: None,
                    alert: p.alert,
                    rss: p.rss,
                    channels: 0,
                    paused: false,
                },
                0,
                0,
            )
            .unwrap();
        run_once(&s.index, &mut s.store, None, 4, &quick(), NOW, &mut seen).unwrap();
        let mut left: Vec<i64> = seen.regex_backoff.keys().copied().collect();
        left.sort_unstable();
        assert_eq!(left, [kept]);
        assert_eq!(
            seen.regex_warned.keys().copied().collect::<Vec<_>>(),
            [kept]
        );
    }

    /// Runs `f` with every regex verify on this thread out of time at
    /// once, as a pattern too slow for its budget would be.
    fn regex_out_of_time<T>(f: impl FnOnce() -> T) -> T {
        lodestar_search::regex_verify::set_budget_on_this_thread(Some(Duration::ZERO));
        let out = f();
        lodestar_search::regex_verify::set_budget_on_this_thread(None);
        out
    }

    /// S8-12: a saved search whose regex stops never advances its
    /// watermark, and doesn't starve the searches after it, even when it
    /// takes the run's whole budget: it waits, they run, and it alerts on
    /// its retry.
    #[test]
    fn a_stopped_regex_keeps_its_watermark_and_starves_nothing() {
        let mut s = setup(30);
        // Lower id, so it's first in every run.
        let slow = save(&mut s.store, "slow", r"/even/", 0);
        let even = save(&mut s.store, "even", "Even", 0);
        let mut seen = Seen::default();
        let run = |s: &mut Setup, now: i64, seen: &mut Seen| {
            run_once(&s.index, &mut s.store, None, 30, &quick(), now, seen).unwrap()
        };
        // `slow`'s verify stops: not recorded, and it waits. `even`, after
        // it in the run, still runs.
        let r = regex_out_of_time(|| run(&mut s, NOW, &mut seen));
        assert_eq!((r.searches, r.more), (1, false));
        assert_eq!(alert_ids(&s.store, even), evens(1, 30));
        assert_eq!(s.store.saved_search(slow).unwrap().unwrap().watermark, 0);
        assert!(alert_ids(&s.store, slow).is_empty());
        assert!(seen.regex_waiting(slow, NOW));
        // While it waits it sits the runs out, even with time to verify
        // (its watermark stays): a pattern that always takes the whole
        // budget can't spend every run's, first in each, and starve the
        // searches after it.
        let r = run(&mut s, NOW + 1, &mut seen);
        assert_eq!((r.searches, r.more), (0, false));
        assert_eq!(s.store.saved_search(slow).unwrap().unwrap().watermark, 0);
        // Its wait over, with time to verify: the same range, alerted.
        let r = run(&mut s, NOW + REGEX_BACKOFF.0, &mut seen);
        assert_eq!((r.searches, r.more), (1, false));
        assert_eq!(alert_ids(&s.store, slow), evens(1, 30));
        assert_eq!(s.store.saved_search(slow).unwrap().unwrap().watermark, 30);
        assert!(!seen.regex_waiting(slow, NOW + REGEX_BACKOFF.0));
    }

    /// S8-12 on a promotion: a search whose regex stopped holds the row
    /// (the others' hits are recorded at once), and it alerts once the
    /// row is retried with time to verify.
    #[test]
    fn a_stopped_regex_holds_a_promoted_row_until_its_retry() {
        let (mut s, item, promo, even) = promo_setup();
        let w = s.index.watermark().unwrap();
        let slow = save(&mut s.store, "slow", "/promo/", w);
        promote(&mut s.store, item, "Promo.Even", 0);
        index_all(&s.index, &mut s.store);
        let mut seen = Seen::default();
        let run = |s: &mut Setup, now: i64, seen: &mut Seen| {
            run_once(&s.index, &mut s.store, None, w, &quick(), now, seen).unwrap()
        };
        let r = regex_out_of_time(|| run(&mut s, NOW, &mut seen));
        assert_eq!((r.promoted, r.promoted_held, r.alerts), (0, 1, 2));
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
        assert_eq!(alert_ids(&s.store, even), vec![item]);
        assert!(alert_ids(&s.store, slow).is_empty());
        assert_eq!(s.store.promoted_due(i64::MAX, 10).unwrap().len(), 1);
        // Still waiting: held again without running.
        let r = run(&mut s, NOW + 1, &mut seen);
        assert_eq!((r.promoted, r.alerts), (0, 0));
        // Retried after the wait: it alerts, once, and the row is done.
        let r = run(&mut s, NOW + REGEX_BACKOFF.0, &mut seen);
        assert_eq!((r.promoted, r.alerts), (1, 1));
        assert_eq!(alert_ids(&s.store, slow), vec![item]);
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
        let r = run(&mut s, NOW + REGEX_BACKOFF.0, &mut seen);
        assert_eq!(r.alerts, 0);
    }

    /// X-trigram-switch: with `search.trigram` off, a `/…/` search's
    /// forward run waits, but a promoted torrent's one-off pass runs it
    /// on the one name. So the row is done at once, with every alert, and
    /// nothing stays queued for as long as the setting is off; turned
    /// back on, the pattern catches up on the rest and repeats nothing.
    #[test]
    fn a_pattern_alerts_on_a_promoted_row_while_the_trigram_index_is_off() {
        let (mut s, item, promo, even) = promo_setup();
        let w = s.index.watermark().unwrap();
        let pattern = save(&mut s.store, "pattern", "/promo/", w);
        let off = lodestar_search::Generations::current().with("name_trigram", 0);
        s.index = s.index.clone().with_generations(off).unwrap();
        assert!(s.index.regex_off());
        promote(&mut s.store, item, "Promo.Even", 0);
        index_all(&s.index, &mut s.store);
        let r = run(&mut s, w);
        assert_eq!((r.promoted, r.promoted_held, r.alerts), (1, 0, 3));
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
        assert_eq!(alert_ids(&s.store, even), vec![item]);
        assert_eq!(alert_ids(&s.store, pattern), vec![item]);
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
        // The pattern's forward run is still passed over: its watermark
        // stays where it was saved.
        assert_eq!(s.store.saved_search(pattern).unwrap().unwrap().watermark, w);
        // Back on: the grams are backfilled, and nothing alerts twice.
        let on = lodestar_search::Generations::current();
        s.index = s.index.clone().with_generations(on).unwrap();
        assert!(!s.index.regex_off());
        index_all(&s.index, &mut s.store);
        let r = run(&mut s, w);
        assert_eq!((r.promoted, r.promoted_held, r.alerts), (0, 0, 0));
        assert_eq!(alert_ids(&s.store, pattern), vec![item]);
    }

    /// `Seen::held` stops growing at `HELD_CAP`; a row it already holds
    /// is still updated, and a row it can't take just reruns every
    /// search on its retry.
    #[test]
    fn the_held_map_is_capped() {
        let mut seen = Seen::default();
        let rows = |from: i64, to: i64| (from..to).map(|seq| (seq, vec![7, 8])).collect();
        seen.hold(rows(1, HELD_CAP as i64 + 100));
        assert_eq!(seen.held.len(), HELD_CAP);
        assert!(!seen.held.contains_key(&(HELD_CAP as i64 + 1)));
        seen.hold(vec![(1, vec![8]), (HELD_CAP as i64 + 1, vec![8])]);
        assert_eq!(seen.held.len(), HELD_CAP);
        assert_eq!(seen.held[&1], [8]);
        assert!(!seen.held.contains_key(&(HELD_CAP as i64 + 1)));
        // Room again once rows are done.
        seen.held.remove(&2);
        seen.hold(rows(HELD_CAP as i64 + 1, HELD_CAP as i64 + 2));
        assert!(seen.held.contains_key(&(HELD_CAP as i64 + 1)));
    }

    /// The on-disk index under `dir`, resolving info hashes in the store
    /// there, as the server's does.
    fn open_on_disk(dir: &std::path::Path) -> SearchIndex {
        let ids =
            lodestar_search::hashes::StoreHashes::open(&dir.join("t.db"), StoreConfig::default());
        SearchIndex::open(&lodestar_search::index_dir(dir))
            .unwrap()
            .with_hash_ids(Arc::new(ids.unwrap()))
    }

    /// A store and an on-disk index (so it can be reopened mid-backfill)
    /// with an unverified item `Promo.Even` (id 1) below 20 indexed
    /// torrents. Every fixture torrent is one 2 GB file, so all share one
    /// payload signature: each is a clone of every other.
    fn disk_setup() -> (Setup, i64) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let item = unverified(&mut store, "Promo.Even");
        add(&mut store, &names(0, 20));
        let index = open_on_disk(dir.path());
        index_all(&index, &mut store);
        assert!(index.watermark().unwrap() > item);
        let s = Setup {
            _dir: dir,
            db,
            store,
            index,
        };
        (s, item)
    }

    /// `sig:<info hash of torrent i>`.
    fn sig_of(i: usize) -> String {
        let raw = info(&names(0, 20)[i]);
        let v1 = lodestar_metainfo::Info::parse(&raw).unwrap().v1.unwrap();
        format!("sig:{v1}")
    }

    /// GS-0's walk under way: the index reopened with `payload_sig` one
    /// generation on, so the field is backfilled over every torrent again
    /// and `sig:<info hash>` is held until it's done.
    fn start_backfill(s: &mut Setup) {
        let gens = lodestar_search::Generations::current();
        let next = gens.get("payload_sig").unwrap() + 1;
        s.index = open_on_disk(s._dir.path())
            .with_generations(gens.with("payload_sig", next))
            .unwrap();
        assert_backfilling(&s.index);
    }

    fn assert_backfilling(index: &SearchIndex) {
        assert!(
            matches!(
                index.availability("payload_sig"),
                lodestar_search::Availability::Backfilling { .. }
            ),
            "{:?}",
            index.availability("payload_sig")
        );
    }

    /// One small indexer step: the queued promotions' `reindex_log`
    /// entries are applied and the walk moves a torrent or so.
    fn step(s: &mut Setup) {
        let mut w = s.index.writer(15 << 20).unwrap();
        w.catch_up(&mut s.store, 1).unwrap();
        w.commit().unwrap();
    }

    fn finish_backfill(s: &mut Setup) {
        index_all(&s.index, &mut s.store);
        assert_eq!(
            s.index.availability("payload_sig"),
            lodestar_search::Availability::Ready
        );
    }

    fn run_seen(s: &mut Setup, through: i64, seen: &mut Seen) -> Run {
        run_once(&s.index, &mut s.store, None, through, &quick(), NOW, seen).unwrap()
    }

    /// The brief's first two cases: during the backfill a promoted clone
    /// of `sig:<H>` isn't alerted, nor lost; an unrelated search on the
    /// same row alerts at once; once the field is Ready the next run
    /// alerts the clone exactly once.
    #[test]
    fn a_held_promotion_waits_for_the_backfill_and_alerts_once() {
        let (mut s, item) = disk_setup();
        let w = s.index.watermark().unwrap();
        let sig = save(&mut s.store, "sig", &sig_of(5), w);
        let promo = save(&mut s.store, "promo", "Promo", w);
        start_backfill(&mut s);
        promote(&mut s.store, item, "Promo.Even", 0);
        step(&mut s);
        assert_backfilling(&s.index);
        let mut seen = Seen::default();
        let r = run_seen(&mut s, w, &mut seen);
        assert_eq!((r.promoted, r.promoted_held, r.more), (0, 1, false));
        assert_eq!(alert_ids(&s.store, promo), vec![item], "not held");
        assert!(alert_ids(&s.store, sig).is_empty());
        assert_eq!(s.store.promoted_due(i64::MAX, 10).unwrap().len(), 1);
        // Still backfilling: every run retries it, finds it still held,
        // writes nothing and asks for no run straight away.
        step(&mut s);
        assert_backfilling(&s.index);
        for _ in 0..3 {
            let r = run_seen(&mut s, w, &mut seen);
            assert_eq!((r.promoted, r.promoted_held, r.alerts), (0, 1, 0));
            assert!(!r.more, "doesn't spin");
            assert_eq!(s.store.promoted_due(i64::MAX, 10).unwrap().len(), 1);
        }

        finish_backfill(&mut s);
        let r = run_seen(&mut s, w, &mut seen);
        assert_eq!((r.promoted, r.promoted_held, r.alerts), (1, 0, 1));
        assert_eq!(alert_ids(&s.store, sig), vec![item]);
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
        assert!(seen.held.is_empty());
        let r = run_seen(&mut s, w, &mut seen);
        assert_eq!((r.promoted, r.alerts), (0, 0));
    }

    /// The held set is inferred: `percolate` returns none, and giving it
    /// one needs `crates/search`. This pins the inference to the hold:
    /// mid-backfill `percolate` leaves the `sig:` search out of both
    /// `matched` and `failed` and runs the others, and `matched_promoted`
    /// reports exactly that search held; once Ready, none.
    #[test]
    fn the_held_set_is_what_percolate_holds() {
        let (mut s, item) = disk_setup();
        let w = s.index.watermark().unwrap();
        let sig = save(&mut s.store, "sig", &sig_of(5), w);
        let promo = save(&mut s.store, "promo", "Promo", w);
        let source = save(&mut s.store, "source", "source:dht", w);
        start_backfill(&mut s);
        promote(&mut s.store, item, "Promo.Even", 0);
        step(&mut s);
        s.index.refresh().unwrap();
        let searches = s.store.percolation_due(i64::MAX).unwrap();
        let parsed: Vec<(i64, i64, &str, Node)> = searches
            .iter()
            .map(|x| {
                let node = serde_json::from_str::<Node>(&x.ast).unwrap();
                (x.id, x.watermark, x.ast.as_str(), alert_query(node))
            })
            .collect();
        let row = s.store.promoted_due(i64::MAX, 1).unwrap().remove(0);
        let limits = PercolateLimits {
            keep: 1,
            max_range: 1,
        };
        let due: Vec<Due<'_>> = parsed
            .iter()
            .map(|(id, _, _, n)| promoted_due(*id, row.torrent_id, n))
            .collect();
        let p = percolate(
            &s.index,
            &due,
            row.torrent_id,
            limits,
            NOW,
            &CancelToken::new(),
        )
        .unwrap();
        assert!(!p.stopped && p.failed.is_empty());
        let ran: Vec<i64> = p.matched.iter().map(|m| m.id).collect();
        // `source:` reads a population-tracked field too, but it's
        // complete here, so it runs: only what `percolate` holds is held.
        assert_eq!(ran, [promo, source]);
        let held = |s: &Setup| {
            let mut hits = BTreeMap::new();
            matched_promoted(
                &s.index,
                &parsed,
                &row,
                None,
                NOW,
                &CancelToken::new(),
                &mut hits,
                (&HashSet::new(), &mut Vec::new()),
            )
            .unwrap()
        };
        assert_eq!(held(&s), Some(vec![sig]));
        finish_backfill(&mut s);
        s.index.refresh().unwrap();
        assert_eq!(held(&s), Some(vec![]));
    }

    /// Under a spent budget each run finishes one row and stops at the
    /// next. The cursor moves past a held row, so the rows behind it
    /// still go, one a run, and the held one waits for Ready.
    #[test]
    fn a_spent_budget_steps_past_a_held_row() {
        let (mut s, item) = disk_setup();
        let w = s.index.watermark().unwrap();
        let sig = save(&mut s.store, "sig", &sig_of(5), w);
        // Past `sig`'s watermark, so not due for it.
        let free: Vec<i64> = (0..2)
            .map(|i| unverified(&mut s.store, &format!("Promo.Late.{i}")))
            .collect();
        add(&mut s.store, &names(20, 22));
        index_all(&s.index, &mut s.store);
        let w2 = s.index.watermark().unwrap();
        let promo = save(&mut s.store, "promo", "Promo", w2);
        start_backfill(&mut s);
        promote(&mut s.store, item, "Promo.Even", 0);
        for (i, id) in free.iter().enumerate() {
            promote(&mut s.store, *id, &format!("Promo.Late.{i}"), 0);
        }
        let mut w = s.index.writer(15 << 20).unwrap();
        w.catch_up(&mut s.store, 3).unwrap();
        w.commit().unwrap();
        drop(w);
        assert_backfilling(&s.index);
        let spent = PercolatorConfig {
            budget: Duration::ZERO,
            ..quick()
        };
        let mut seen = Seen::default();
        let mut go = |s: &mut Setup| {
            run_once(&s.index, &mut s.store, None, w2, &spent, NOW, &mut seen).unwrap()
        };
        let counts = |r: &Run| (r.promoted, r.promoted_held, r.more);
        // The held row first (it's the run's first, so it finishes), then
        // stopped at the next.
        assert_eq!(counts(&go(&mut s)), (0, 1, true));
        assert_eq!(counts(&go(&mut s)), (1, 0, true));
        assert_eq!(alert_ids(&s.store, promo), [item, free[0]]);
        let r = go(&mut s);
        assert_eq!((r.promoted, r.promoted_held), (1, 0));
        assert_eq!(alert_ids(&s.store, promo), [item, free[0], free[1]]);
        assert_eq!(s.store.promoted_due(i64::MAX, 10).unwrap().len(), 1);
        // From the head again, every run: still held, nothing alerted,
        // and no run straight away.
        for _ in 0..3 {
            let r = go(&mut s);
            assert_eq!(counts(&r), (0, 1, false));
            assert_eq!(r.alerts, 0);
        }
        assert_eq!(s.store.promoted_due(i64::MAX, 10).unwrap().len(), 1);
        finish_backfill(&mut s);
        let r = go(&mut s);
        assert_eq!(r.promoted, 1);
        assert!(alert_ids(&s.store, sig).contains(&item));
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
    }

    /// A restart while a row is held: it's still queued, and runs once
    /// after Ready; the search that already alerted on it doesn't again.
    #[test]
    fn a_held_promotion_survives_a_restart() {
        let (mut s, item) = disk_setup();
        let w = s.index.watermark().unwrap();
        let sig = save(&mut s.store, "sig", &sig_of(5), w);
        let promo = save(&mut s.store, "promo", "Promo", w);
        start_backfill(&mut s);
        promote(&mut s.store, item, "Promo.Even", 0);
        step(&mut s);
        let r = run_seen(&mut s, w, &mut Seen::default());
        assert_eq!((r.promoted_held, r.alerts), (1, 1));
        // The restart: the store reopened from the file, a fresh task.
        s.store = Store::open(&s.db, StoreConfig::default()).unwrap();
        assert_eq!(s.store.promoted_due(i64::MAX, 10).unwrap().len(), 1);
        finish_backfill(&mut s);
        let r = run_seen(&mut s, w, &mut Seen::default());
        assert_eq!((r.promoted, r.promoted_held), (1, 0));
        assert_eq!(
            r.created
                .iter()
                .map(|a| (a.saved_search_id, a.torrent_id))
                .collect::<Vec<_>>(),
            [(sig, item)],
            "`promo` already had it"
        );
        assert_eq!(alert_ids(&s.store, sig), vec![item]);
        assert_eq!(alert_ids(&s.store, promo), vec![item]);
        assert!(s.store.promoted_due(i64::MAX, 10).unwrap().is_empty());
    }

    /// A full batch of held rows doesn't stall the queue: the next run
    /// takes the rows past it, and the one after retries the held rows
    /// with only their held search. None spins.
    #[test]
    fn held_rows_do_not_stall_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let held: Vec<i64> = (0..PROMOTED_BATCH)
            .map(|i| unverified(&mut store, &format!("Promo.{i}")))
            .collect();
        add(&mut store, &names(0, 20));
        let index = open_on_disk(dir.path());
        index_all(&index, &mut store);
        let mut s = Setup {
            _dir: dir,
            db,
            store,
            index,
        };
        let w = s.index.watermark().unwrap();
        // Due for the held rows only: the later items are past its
        // watermark, and the forward run meets them in its own range.
        let sig = save(&mut s.store, "sig", &sig_of(5), w);
        let free: Vec<i64> = (0..3)
            .map(|i| unverified(&mut s.store, &format!("Promo.Late.{i}")))
            .collect();
        add(&mut s.store, &names(20, 25));
        index_all(&s.index, &mut s.store);
        let w2 = s.index.watermark().unwrap();
        let promo = save(&mut s.store, "promo", "Promo", w2);
        start_backfill(&mut s);
        for (i, id) in held.iter().enumerate() {
            promote(&mut s.store, *id, &format!("Promo.{i}"), 0);
        }
        for (i, id) in free.iter().enumerate() {
            promote(&mut s.store, *id, &format!("Promo.Late.{i}"), 0);
        }
        let mut w = s.index.writer(15 << 20).unwrap();
        w.catch_up(&mut s.store, PROMOTED_BATCH + 3).unwrap();
        w.commit().unwrap();
        drop(w);
        assert_backfilling(&s.index);
        let mut seen = Seen::default();

        let first = run_seen(&mut s, w2, &mut seen);
        assert_eq!(
            (first.promoted, first.promoted_held, first.more),
            (0, PROMOTED_BATCH, false),
            "a batch of held rows doesn't spin"
        );
        assert_eq!(first.alerts, PROMOTED_BATCH, "`promo` ran on them");
        let second = run_seen(&mut s, w2, &mut seen);
        assert_eq!((second.promoted, second.promoted_held), (3, 0));
        let mut all: Vec<i64> = held.iter().chain(&free).copied().collect();
        all.sort_unstable();
        assert_eq!(alert_ids(&s.store, promo), all);
        assert_eq!(
            s.store.promoted_due(i64::MAX, 1000).unwrap().len(),
            PROMOTED_BATCH
        );
        // From the head again: only `sig` is retried, and it's held.
        let third = run_seen(&mut s, w2, &mut seen);
        assert_eq!(
            (
                third.promoted,
                third.promoted_held,
                third.alerts,
                third.more
            ),
            (0, PROMOTED_BATCH, 0, false)
        );
        assert!(alert_ids(&s.store, sig).is_empty());

        finish_backfill(&mut s);
        // The cursor is past the batch (the third run read a full one):
        // this run finds the end and the next starts from the head.
        let fourth = run_seen(&mut s, w2, &mut seen);
        assert_eq!(fourth.promoted, 0);
        let fifth = run_seen(&mut s, w2, &mut seen);
        assert_eq!((fifth.promoted, fifth.promoted_held), (PROMOTED_BATCH, 0));
        // The forward run, no longer held, adds the torrents past `w`.
        let alerted = alert_ids(&s.store, sig);
        assert!(held.iter().all(|id| alerted.contains(id)), "{alerted:?}");
        assert!(s.store.promoted_due(i64::MAX, 1000).unwrap().is_empty());
    }

    /// The cost of one full batch, for the decisions file:
    /// `cargo test --release -p lodestar promoted_batch_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement"]
    fn promoted_batch_cost() {
        let mut s = setup(0);
        let items: Vec<i64> = (0..PROMOTED_BATCH)
            .map(|i| unverified(&mut s.store, &format!("Promo.{i}")))
            .collect();
        add(&mut s.store, &names(0, 10_000));
        index_all(&s.index, &mut s.store);
        let w = s.index.watermark().unwrap();
        for i in 0..20 {
            let q = if i % 2 == 0 { "Promo" } else { "Show Even" };
            save(&mut s.store, &format!("s{i}"), q, w);
        }
        for (i, id) in items.iter().enumerate() {
            promote(&mut s.store, *id, &format!("Promo.{i}"), 0);
        }
        index_all(&s.index, &mut s.store);
        let config = PercolatorConfig {
            budget: Duration::from_secs(60),
            ..quick()
        };
        let r = run_once(
            &s.index,
            &mut s.store,
            None,
            w,
            &config,
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!(r.promoted, PROMOTED_BATCH);
        println!(
            "{} promoted x 20 searches: {:?}, {} alerts",
            r.promoted, r.promoted_took, r.alerts
        );
    }

    /// The sink only raises an atomic and wakes: with the task never
    /// running at all, the indexer commits everything as fast as without.
    #[test]
    fn a_stalled_task_never_delays_a_commit() {
        let mut s = setup(0);
        let hook = Arc::new(CommitHook::default());
        let wake = listen(&hook);
        // Nobody ever waits on `wake`, and the task's store is locked.
        let stalled = Mutex::new(Store::open(&s.db, StoreConfig::default()).unwrap());
        let _held = lock(&stalled);
        let reader = Store::open_reader(&s.db, StoreConfig::default()).unwrap();
        let live = LiveIndexer::spawn_with_stats(
            s.index.clone(),
            reader,
            LiveConfig {
                heap_bytes: 15 << 20,
                poll: Duration::from_millis(10),
                commit_every: Duration::from_millis(20),
                commit_docs: 50,
                batch: 50,
            },
            Arc::default(),
            hook.clone(),
        )
        .unwrap();
        let stats = live.stats();
        let start = Instant::now();
        for chunk in 0..10 {
            add(&mut s.store, &names(chunk * 100, chunk * 100 + 100));
        }
        while stats.watermark.load(Ordering::Relaxed) < 1000 {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the indexer stalled"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(stats.commits.load(Ordering::Relaxed) >= 2);
        live.stop().unwrap();
        assert_eq!(wake.through.load(Ordering::Relaxed), 1000);
    }

    /// The log names saved-search ids and counts, never a query or a
    /// torrent name. The capture is [`crate::test_log`]'s, so every
    /// thread's events reach it; the secrets are spelled so no other test
    /// logs them.
    #[test]
    fn logs_carry_no_query_or_name() {
        crate::test_log::install();

        let mut s = setup(0);
        add(&mut s.store, &["Zq7SecretTorrent.1080p".to_string()]);
        index_all(&s.index, &mut s.store);
        save(&mut s.store, "Zq7MineSearch", "Zq7SecretTorrent", 0);
        // Ids are never reused: this gives the broken search an id no
        // other test's search has, so its lines here are its own.
        for _ in 0..500 {
            let id = save(&mut s.store, "filler", "x", 0);
            s.store.delete_saved_search(id).unwrap();
        }
        let broken = s
            .store
            .create_saved_search(
                &SavedSearchInput {
                    name: "Zq7BrokenSearch",
                    query: "Zq7PrivateQueryText",
                    ast: r#"{"op":"Zq7PrivateQueryText"}"#,
                    sort: None,
                    alert: true,
                    rss: false,
                    channels: 0,
                    paused: false,
                },
                0,
                0,
            )
            .unwrap();
        let mut seen = Seen::default();
        let run = run_once(&s.index, &mut s.store, None, 1, &quick(), NOW, &mut seen).unwrap();
        assert_eq!((run.alerts, run.unreadable), (1, 1));
        // Still unreadable next run: counted, not logged again.
        let run = run_once(&s.index, &mut s.store, None, 1, &quick(), NOW, &mut seen).unwrap();
        assert_eq!(run.unreadable, 1);
        prune(&mut s.store, 0);
        let log = crate::test_log::text();
        let line = format!("saved_search={broken} event=\"alerts.search_unreadable\"");
        assert_eq!(log.matches(&line).count(), 1, "{log}");
        assert!(log.contains("alerts=1 event=\"alerts.pruned\""), "{log}");
        // No name, query or torrent name: each holds `Zq7`.
        assert!(!log.contains("Zq7"), "{log}");
    }

    /// Live queries join a run after its saved searches are recorded and
    /// announced, and count what each would show. Measured at 200 saved
    /// searches and the most live queries a hub holds (256): the saved
    /// part of the run is timed alone, then the live part.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_queries_follow_the_saved_searches() {
        use lodestar_api::events::{EventSources, EventsConfig};
        use lodestar_api::search_live::percolate_live;

        let mut s = setup(4000);
        let mut saved = Vec::new();
        for i in 0..200 {
            let q = if i == 0 { "Even" } else { "Show" };
            saved.push(save(&mut s.store, &format!("s{i}"), q, 2000));
        }
        let hub = EventHub::start(EventsConfig::default(), EventSources::default());
        let live = hub.live();
        for i in 0..256u64 {
            let q = parse(if i % 2 == 0 { "Even" } else { "Show" }).unwrap();
            live.register(i / 4, &q, false, 0, 2000).unwrap();
        }
        assert_eq!(live.len(), 256);
        // The saved part alone: what a run without live queries costs.
        let started = Instant::now();
        let run = run_once(
            &s.index,
            &mut s.store,
            None,
            4000,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        let saved_took = started.elapsed();
        assert_eq!((run.searches, run.live, run.more), (200, 0, false));
        assert_eq!(alert_ids(&s.store, saved[0]), evens(2001, 4000));
        // The live part, over the same range.
        let started = Instant::now();
        let limits = PercolateLimits {
            keep: quick().keep,
            max_range: quick().max_range,
        };
        let token = CancelToken::new().with_budget(quick().budget);
        let lr = percolate_live(&s.index, live, 4000, limits, NOW, &token, false).unwrap();
        let live_took = started.elapsed();
        assert_eq!((lr.ran, lr.more), (256, false));
        // 128 x 1000 evens and 128 x 2000 of everything.
        assert_eq!(lr.matched, 128 * 1000 + 128 * 2000);
        eprintln!(
            "2000 new torrents: 200 saved searches {saved_took:?}, then 256 live queries {live_took:?}"
        );
        // Through run_once: saved searches first, then the live ones.
        hub.close();
        let hub = EventHub::start(EventsConfig::default(), EventSources::default());
        for i in 0..256u64 {
            let q = parse("Show").unwrap();
            hub.live().register(i / 4, &q, false, 0, 3000).unwrap();
        }
        save(&mut s.store, "late", "Show", 3000);
        let run = run_once(
            &s.index,
            &mut s.store,
            Some((&hub, &AdultVisibility::default())),
            4000,
            &quick(),
            NOW,
            &mut Seen::default(),
        )
        .unwrap();
        assert_eq!(
            (run.searches, run.alerts, run.live, run.more),
            (1, 1000, 256, false)
        );
        hub.close();
    }

    /// The task over a live index: a commit becomes alerts within the
    /// 5 s target (§3), here with 200 active searches, timed from the
    /// commit that makes the new torrents searchable, as the percolator
    /// hears of it; and in fixture mode it never starts. (What the events
    /// carry is tested with `announce`, in the API's `tests/alerts.rs`.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_task_turns_commits_into_alerts_quickly() {
        use lodestar_api::events::{EventSources, EventsConfig};

        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let root = tmp.path().join("index");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        add(&mut store, &names(0, 100));
        let serving = Arc::new(
            Serving::open_or_rebuild(
                &root,
                &db,
                ServingConfig {
                    // The real commit cadence: every 2 s.
                    live: LiveConfig {
                        heap_bytes: 15 << 20,
                        ..LiveConfig::default()
                    },
                    ..ServingConfig::default()
                },
            )
            .unwrap(),
        );
        let handle = SearchHandle::serving(serving.clone());
        // Caught up: the index has the first 100.
        while handle.index().watermark().unwrap() < 100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mark = handle.index().watermark().unwrap();
        let mut searches = Vec::new();
        for i in 0..200 {
            let q = if i == 0 { "Even" } else { "Show" };
            searches.push(save(&mut store, &format!("s{i}"), q, mark));
        }
        let hub = EventHub::start(EventsConfig::default(), EventSources::default());

        // Fixture mode hands it a receiver already stopped (`fixture::gate`):
        // nothing is added to the hook, read or run.
        let stopped = watch::channel(true).1;
        let noop = spawn(
            handle.clone(),
            serving.commit_hook(),
            Store::open(&db, StoreConfig::default()).unwrap(),
            hub.clone(),
            AdultVisibility::default(),
            stopped,
            quick(),
        );
        noop.await.unwrap();
        assert!(format!("{:?}", serving.commit_hook()).contains("extra: 0"));

        // When the commit carrying the new torrents is reported: through
        // the hook the task listens on, after the reader has reloaded.
        // Added before the task's sink, so it runs first.
        let landed = Arc::new(std::sync::OnceLock::new());
        let l = landed.clone();
        serving.commit_hook().add(move |c| {
            if c.max_torrent_id > mark {
                let _ = l.set(Instant::now());
            }
        });
        let (stop, stopped) = watch::channel(false);
        let task = spawn(
            handle.clone(),
            serving.commit_hook(),
            Store::open(&db, StoreConfig::default()).unwrap(),
            hub.clone(),
            AdultVisibility::default(),
            stopped,
            quick(),
        );
        let start = Instant::now();
        add(&mut store, &names(100, 110));
        let first = searches[0];
        loop {
            if alert_ids(&store, first).len() == 5 {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let alerted = Instant::now();
        // Commit-to-alert. Store-to-commit (up to one 2 s commit interval
        // and the commit itself) is the indexer's share, "new torrent →
        // searchable", which `search-bench --gate` holds to 5 s on a quiet
        // machine: reported here, not asserted (X-flake-shutdown-percolator).
        let landed = *landed.get().expect("the commit was reported");
        let (indexed, took) = (landed - start, alerted - landed);
        eprintln!("at 200 searches: store-to-commit {indexed:?}, commit-to-alert {took:?}");
        assert!(
            took < Duration::from_secs(5),
            "commit-to-alert {took:?} (store-to-commit {indexed:?})"
        );
        // Every search got there; the last ones recorded too.
        let last = *searches.last().unwrap();
        while alert_ids(&store, last).len() < 10 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.send(true).unwrap();
        task.await.unwrap();
        hub.close();
        drop(handle);
        Arc::try_unwrap(serving).unwrap().shutdown().unwrap();
    }
    /// A quiet instance: a promotion's commit adds no torrent, so the
    /// hook doesn't wake the task; the idle poll finds it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_task_alerts_on_a_promotion_with_no_new_torrents() {
        use lodestar_api::events::{EventSources, EventsConfig};

        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let item = unverified(&mut store, "Promo.Even");
        add(&mut store, &names(0, 20));
        let serving = Arc::new(
            Serving::open_or_rebuild(
                &tmp.path().join("index"),
                &db,
                ServingConfig {
                    live: LiveConfig {
                        heap_bytes: 15 << 20,
                        ..LiveConfig::default()
                    },
                    ..ServingConfig::default()
                },
            )
            .unwrap(),
        );
        let handle = SearchHandle::serving(serving.clone());
        let deadline = Instant::now() + Duration::from_secs(30);
        while handle.index().watermark().unwrap() < 21 {
            assert!(Instant::now() < deadline, "the index caught up");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let promo = save(&mut store, "promo", "Promo", 21);
        let hub = EventHub::start(EventsConfig::default(), EventSources::default());
        let (stop, stopped) = watch::channel(false);
        let task = spawn(
            handle.clone(),
            serving.commit_hook(),
            Store::open(&db, StoreConfig::default()).unwrap(),
            hub.clone(),
            AdultVisibility::default(),
            stopped,
            PercolatorConfig {
                promoted_poll: Duration::from_millis(200),
                ..quick()
            },
        );
        assert_eq!(
            promote(&mut store, item, "Promo.Even", 0),
            Promoted::Kept(item)
        );
        while alert_ids(&store, promo).is_empty() {
            assert!(Instant::now() < deadline, "the promotion alerted");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(alert_ids(&store, promo), vec![item]);
        stop.send(true).unwrap();
        task.await.unwrap();
        hub.close();
        drop(handle);
        Arc::try_unwrap(serving).unwrap().shutdown().unwrap();
    }
}
