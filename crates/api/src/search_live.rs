//! `POST /search/live` and `DELETE /search/live/{id}` (B-search-live): a
//! count of the new matches for the query a page shows, delivered as
//! `search_live` events on `/events` (decision B-search-recovery, part 4).
//!
//! - **In memory only.** A registration is the query as `/search` runs it
//!   ([`crate::search::base_query`]`(ast, visibility).query()`), with the
//!   visibility read at registration, a watermark and a counter. No store
//!   rows; a restart forgets them all.
//! - **Visibility can't be outlived.** Each registration remembers whether
//!   Adult was shown when it was made; every read of the registry first
//!   drops those made under another setting, so after "Show adult
//!   content" changes, every earlier registration is gone (the client
//!   registers again). Hidden, Adult and filter-hidden torrents never
//!   count: the stored query carries the clauses that leave them out, and
//!   quarantined or dropped torrents are never indexed (§20).
//! - **Matching** is the percolator's: after each commit it runs these as
//!   count-only entries ([`percolate_live`]) once the alerts of
//!   that run are recorded and announced, on what's left of the same
//!   budget, with the same range cap. Live queries never delay an alert.
//! - **Delivery** is per session, never broadcast: each `/events`
//!   connection of the session that made a registration gets its count at
//!   most once per [`LiveConfig::every`], counts in between combined.
//! - **The same tier as the page:** the stem fallback (§8) is decided at
//!   registration as a search's lease decides it, so a query the page
//!   showed stemmed results for counts stem matches too.
//! - **Bounds:** [`LiveConfig::per_session`] per session (one more
//!   replaces the oldest), [`LiveConfig::total`] in all. A registration
//!   is released [`LiveConfig::grace`] after its session's last `/events`
//!   connection closes (so a reconnect keeps it, count and all), after
//!   [`LiveConfig::idle`] when no connection ever opened, or when a
//!   `content` settings save may have changed what's visible.
//! - **No `since` or `through` ids while Adult is hidden**, as with
//!   `torrents`' `max_id`: ids are sequential, so the gap between two
//!   would tell how many hidden torrents arrived.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use lodestar_search::{
    CancelToken, Due, FirstRead, Lease, Node, PercolateLimits, Result as SearchResult, SearchIndex,
    Sort, percolate,
};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::dto::auth::OkResponse;
use crate::dto::events::{SearchLiveEvent, SearchLiveRegistration, SearchLiveRequest};
use crate::error::{ApiError, ApiResult, internal};
use crate::events::{EventHub, session_of};
use crate::extract::{Json, Path, Peer, same_origin_json};
use crate::search::{
    self, AdultVisibility, SearchFailure, SearchGate, Visibility, base_query, request_ast,
    search_error, tz_param,
};
use crate::{ApiState, unix_now};

/// How many live queries, for how long, and how often they're delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveConfig {
    /// Registrations per session; one more replaces its oldest.
    pub per_session: usize,
    /// Registrations in all; past it, a 429.
    pub total: usize,
    /// A registration made while its session has no `/events`
    /// connection is released after this long, unless one opens.
    pub idle: Duration,
    /// A registration is released this long after its session's last
    /// `/events` connection closes, unless one opens again: long enough
    /// for `EventSource`'s reconnect (5 s), short for a closed tab.
    pub grace: Duration,
    /// At most one `search_live` event per connection per registration
    /// this often (§10.13's throttle cadence).
    pub every: Duration,
}

impl Default for LiveConfig {
    fn default() -> Self {
        LiveConfig {
            per_session: 4,
            // Four for each of the hub's 64 streams.
            total: 256,
            // Short, so connectionless registrations can't hold the
            // global cap for long (runner, #272).
            idle: Duration::from_secs(60),
            grace: Duration::from_secs(30),
            every: Duration::from_secs(5),
        }
    }
}

/// The registry of live queries. The hub owns one ([`EventHub::live`]).
pub struct LiveQueries {
    config: LiveConfig,
    adult: AdultVisibility,
    state: Mutex<LiveState>,
}

impl std::fmt::Debug for LiveQueries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = self.lock();
        f.debug_struct("LiveQueries")
            .field("registrations", &st.regs.len())
            .field("sessions", &st.sessions.len())
            .finish()
    }
}

#[derive(Default)]
struct LiveState {
    /// The next internal key; keys are never reused.
    next_key: i64,
    regs: Vec<Reg>,
    sessions: HashMap<u64, Session>,
}

/// A session with `/events` connections open.
struct Session {
    streams: usize,
    /// Bumped when one of its registrations' counts grows.
    changed: watch::Sender<u64>,
}

struct Reg {
    /// The public id: random, so it names nothing about other sessions.
    id: String,
    /// The percolator's key for it.
    key: i64,
    session: u64,
    query: Arc<Node>,
    utc_offset: i32,
    /// Runs on the stem tier, as the page's search did.
    stems: bool,
    /// Whether Adult was shown when it was made.
    adult: bool,
    /// The highest id already counted.
    watermark: i64,
    matched: u64,
    /// When it's released, while its session has no `/events`
    /// connection; `None` while it has one.
    expires: Option<Instant>,
    /// After its `/…/` verify ran out of time: when it may run again
    /// ([`RegexWait`]).
    regex_wait: Option<RegexWait>,
}

/// A live query's wait after its `/…/` verify ran out of time.
#[derive(Debug, Clone, Copy)]
struct RegexWait {
    /// When it may run again.
    until: Instant,
    /// The doubling step its stops (and repeated cuts) have reached;
    /// `None` while only a single cut has happened.
    step: Option<Duration>,
    /// Cuts by the run's budget in a row.
    cuts: u32,
}

#[cfg(test)]
impl RegexWait {
    /// The wait that set `until`.
    fn wait(&self) -> Duration {
        if self.cuts == 1 {
            REGEX_BACKOFF.0
        } else {
            self.step.unwrap_or(REGEX_BACKOFF.0)
        }
    }
}

/// How long a live query whose `/…/` verify ran out of time sits out:
/// the first wait, doubled each time it stops again, up to the last. It
/// would otherwise take each pass's budget first in every pass.
const REGEX_BACKOFF: (Duration, Duration) = (Duration::from_secs(60), Duration::from_secs(3600));

/// A query as a registration would store it: [`LiveQueries::prepare`].
#[derive(Debug, Clone)]
pub struct Prepared {
    /// The query with its visibility clauses.
    pub query: Node,
    /// Whether Adult was shown when it was prepared.
    pub adult: bool,
}

/// One live query due to run, as [`LiveQueries::due`] hands it out.
#[derive(Debug, Clone)]
pub struct LiveDue {
    pub key: i64,
    pub watermark: i64,
    pub query: Arc<Node>,
    pub utc_offset: i32,
    pub stems: bool,
}

/// Why a registration was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRefused {
    /// [`LiveConfig::total`] are registered.
    Full,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl LiveQueries {
    pub fn new(config: LiveConfig, adult: AdultVisibility) -> LiveQueries {
        LiveQueries {
            config,
            adult,
            state: Mutex::default(),
        }
    }

    pub fn config(&self) -> LiveConfig {
        self.config
    }

    fn lock(&self) -> MutexGuard<'_, LiveState> {
        lock(&self.state)
    }

    /// The registry under its lock, with what's no longer valid dropped:
    /// registrations made under another Adult setting than `shown`, and
    /// those past their expiry. Visibility is read by the caller, outside
    /// the lock (it may take the settings' own).
    fn screened(&self, shown: bool) -> MutexGuard<'_, LiveState> {
        let mut st = self.lock();
        let now = Instant::now();
        st.regs
            .retain(|r| r.adult == shown && r.expires.is_none_or(|t| now < t));
        st
    }

    /// Drops every registration: a `content` settings save may have
    /// changed what's visible (the client registers again). Eager, so an
    /// on-off-on change nobody saw in between still drops them.
    pub fn clear(&self) {
        self.lock().regs.clear();
    }

    /// Registrations held now.
    pub fn len(&self) -> usize {
        self.screened(self.adult.shown()).regs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `ast` as `/search` would run it now: with the visibility clauses
    /// of this moment, and the Adult setting they were made under.
    pub fn prepare(&self, ast: &Node, hidden: bool) -> Prepared {
        let adult = self.adult.shown();
        Prepared {
            query: base_query(ast, Visibility::session(hidden, adult)).query(),
            adult,
        }
    }

    /// [`LiveQueries::prepare`] and [`LiveQueries::insert`] on the exact
    /// tier.
    pub fn register(
        &self,
        session: u64,
        ast: &Node,
        hidden: bool,
        utc_offset: i32,
        since: i64,
    ) -> Result<SearchLiveRegistration, LiveRefused> {
        let p = self.prepare(ast, hidden);
        self.insert(session, p, utc_offset, false, since)
    }

    /// Whether [`LiveQueries::insert`] would take a registration for
    /// `session` now: one at its per-session cap replaces its oldest,
    /// any other needs room under the total. `insert` decides again.
    pub fn admits(&self, session: u64) -> bool {
        let st = self.screened(self.adult.shown());
        let mine = st.regs.iter().filter(|r| r.session == session).count();
        mine >= self.config.per_session.max(1) || st.regs.len() < self.config.total
    }

    /// Registers `p` for `session`, counting matches after `since`. One
    /// prepared under a visibility that has changed since is dropped at
    /// the next read, before it can count.
    pub fn insert(
        &self,
        session: u64,
        p: Prepared,
        utc_offset: i32,
        stems: bool,
        since: i64,
    ) -> Result<SearchLiveRegistration, LiveRefused> {
        let Prepared { query, adult } = p;
        let shown = self.adult.shown();
        let mut st = self.screened(shown);
        let mine: Vec<usize> = (0..st.regs.len())
            .filter(|&i| st.regs[i].session == session)
            .collect();
        if mine.len() >= self.config.per_session.max(1) {
            // The oldest: registrations are kept in the order made.
            st.regs.remove(mine[0]);
        } else if st.regs.len() >= self.config.total {
            return Err(LiveRefused::Full);
        }
        let expires = match st.sessions.get(&session) {
            Some(s) if s.streams > 0 => None,
            _ => Some(Instant::now() + self.config.idle),
        };
        st.next_key += 1;
        let key = st.next_key;
        let id = format!("{:016x}", rand::random::<u64>());
        st.regs.push(Reg {
            id: id.clone(),
            key,
            session,
            query: Arc::new(query),
            utc_offset,
            stems,
            adult,
            watermark: since,
            matched: 0,
            expires,
            regex_wait: None,
        });
        Ok(SearchLiveRegistration {
            id,
            // Prepared while Adult was shown but hidden since: no id
            // (and the registration is dropped at the next read).
            since: (adult && shown).then_some(since),
        })
    }

    /// Releases `session`'s registration `id`; false when it has none by
    /// that id (another session's included).
    pub fn release(&self, session: u64, id: &str) -> bool {
        let mut st = self.screened(self.adult.shown());
        let before = st.regs.len();
        st.regs.retain(|r| !(r.session == session && r.id == id));
        st.regs.len() < before
    }

    /// An `/events` connection of `session` opened: its registrations no
    /// longer expire.
    pub(crate) fn opened(&self, session: u64) {
        let mut st = self.lock();
        // What has already expired stays released: a reconnect after the
        // grace doesn't revive it.
        let now = Instant::now();
        st.regs.retain(|r| r.expires.is_none_or(|t| now < t));
        st.sessions
            .entry(session)
            .or_insert_with(|| Session {
                streams: 0,
                changed: watch::channel(0).0,
            })
            .streams += 1;
        for r in st.regs.iter_mut().filter(|r| r.session == session) {
            r.expires = None;
        }
    }

    /// An `/events` connection of `session` closed: with its last one,
    /// its registrations are released after [`LiveConfig::grace`] unless
    /// one opens again.
    pub(crate) fn closed(&self, session: u64) {
        let mut st = self.lock();
        let Some(s) = st.sessions.get_mut(&session) else {
            return;
        };
        s.streams = s.streams.saturating_sub(1);
        if s.streams == 0 {
            st.sessions.remove(&session);
            let at = Instant::now() + self.config.grace;
            for r in st.regs.iter_mut().filter(|r| r.session == session) {
                r.expires = Some(at);
            }
        }
    }

    /// What tells `session`'s connections that a count grew; `None` when
    /// it has no connection open.
    pub(crate) fn watch(&self, session: u64) -> Option<watch::Receiver<u64>> {
        self.lock()
            .sessions
            .get(&session)
            .map(|s| s.changed.subscribe())
    }

    /// The registrations to run, most behind first; those with a `/…/`
    /// term go after plain ones, and those whose pattern has run out of
    /// time before after those, so a pattern never holds a plain one back.
    pub fn due(&self) -> Vec<LiveDue> {
        let st = self.screened(self.adult.shown());
        let now = Instant::now();
        let mut due: Vec<((bool, bool), LiveDue)> = st
            .regs
            .iter()
            // Waiting after a regex stop: it sits this pass out.
            .filter(|r| r.regex_wait.is_none_or(|w| now >= w.until))
            .map(|r| {
                (
                    (r.regex_wait.is_some(), r.query.has_regex()),
                    LiveDue {
                        key: r.key,
                        watermark: r.watermark,
                        query: r.query.clone(),
                        utc_offset: r.utc_offset,
                        stems: r.stems,
                    },
                )
            })
            .collect();
        due.sort_by_key(|(heavy, d)| (*heavy, d.watermark, d.key));
        due.into_iter().map(|(_, d)| d).collect()
    }

    /// Adds a run's counts: `(key, from, through, count)` for each that
    /// ran from watermark `from`. A registration released, or dropped by
    /// a visibility change, since it was handed out is left alone, as is
    /// one whose watermark has moved (counted once, never twice).
    pub fn record(&self, ran: &[(i64, i64, i64, u64)]) {
        let mut st = self.screened(self.adult.shown());
        let st = &mut *st;
        let mut grew: Vec<u64> = Vec::new();
        for &(key, from, through, count) in ran {
            if let Some(r) = st
                .regs
                .iter_mut()
                .find(|r| r.key == key && r.watermark == from)
            {
                r.watermark = through;
                r.matched += count;
                if count > 0 && !grew.contains(&r.session) {
                    grew.push(r.session);
                }
            }
        }
        for session in grew {
            if let Some(s) = st.sessions.get(&session) {
                s.changed.send_modify(|v| *v = v.wrapping_add(1));
            }
        }
    }

    /// Live queries `stopped` (keys) ran out of their own regex time: each
    /// waits, longer each time (see [`REGEX_BACKOFF`]). One `cut` by the
    /// run's budget mid-verify waits the first step, leaving the doubling
    /// alone, since one cut says little of the pattern; cut again and
    /// again (as on a busy node, where live entries get only what saved
    /// searches left), it doubles too, from the second cut. Those in
    /// `ran` ran whole, and everything resets.
    fn regex_ran(&self, stopped: &[i64], cut: &[i64], ran: &[i64]) {
        let (first, last) = REGEX_BACKOFF;
        let double =
            |step: Option<Duration>, from: Duration| step.map_or(from, |w| (w * 2).min(last));
        let mut st = self.lock();
        let now = Instant::now();
        for r in st.regs.iter_mut() {
            let prev = r.regex_wait;
            let (step, cuts) = prev.map_or((None, 0), |w| (w.step, w.cuts));
            if stopped.contains(&r.key) {
                let wait = double(step, first);
                r.regex_wait = Some(RegexWait {
                    until: now + wait,
                    step: Some(wait),
                    cuts: 0,
                });
            } else if cut.contains(&r.key) {
                let cuts = cuts + 1;
                let (wait, step) = if cuts == 1 {
                    (first, step)
                } else {
                    let w = double(step, (first * 2).min(last));
                    (w, Some(w))
                };
                r.regex_wait = Some(RegexWait {
                    until: now + wait,
                    step,
                    cuts,
                });
            } else if ran.contains(&r.key) {
                r.regex_wait = None;
            }
        }
    }

    /// The events `session`'s connection has yet to see: each of its
    /// registrations whose count isn't what `sent` last told it.
    /// `sent` is that connection's own record.
    pub(crate) fn updates(
        &self,
        session: u64,
        sent: &mut HashMap<String, u64>,
    ) -> Vec<SearchLiveEvent> {
        let st = self.screened(self.adult.shown());
        let mut out = Vec::new();
        let mut held = Vec::new();
        for r in st.regs.iter().filter(|r| r.session == session) {
            held.push(r.id.as_str());
            if r.matched > 0 && sent.get(&r.id) != Some(&r.matched) {
                sent.insert(r.id.clone(), r.matched);
                out.push(SearchLiveEvent {
                    id: r.id.clone(),
                    matched: r.matched,
                    through: r.adult.then_some(r.watermark),
                });
            }
        }
        sent.retain(|id, _| held.contains(&id.as_str()));
        out
    }
}

/// What one run of the live queries did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveRun {
    /// Live queries that ran.
    pub ran: usize,
    /// Matches they counted.
    pub matched: u64,
    /// Another run straight away would find more to do.
    pub more: bool,
}

/// Runs `live`'s registrations against `index` up to `through`, as
/// count-only entries of [`percolate`], and adds their counts. The
/// percolator calls it after a run's alerts, with the same token,
/// so they share one budget and live queries only get what's left. After
/// the alerts ran (`after_saved`), even the first can be stopped
/// inside its scan, so a nearly spent budget isn't overrun; otherwise the
/// first always completes, so a run that starts one finishes one.
pub fn percolate_live(
    index: &SearchIndex,
    live: &LiveQueries,
    through: i64,
    limits: PercolateLimits,
    now: i64,
    cancel: &CancelToken,
    after_saved: bool,
) -> SearchResult<LiveRun> {
    let due = live.due();
    if due.is_empty() {
        return Ok(LiveRun::default());
    }
    let entries: Vec<Due<'_>> = due
        .iter()
        .map(|d| Due {
            id: d.key,
            watermark: d.watermark,
            query: &d.query,
            utc_offset: d.utc_offset,
            count_only: true,
            stems: d.stems,
            stoppable: after_saved,
            hold_unresolved: false,
        })
        .collect();
    let p = percolate(index, &entries, through, limits, now, cancel)?;
    let ran_keys: Vec<i64> = p.matched.iter().map(|m| m.id).collect();
    // A pattern the run's budget cut waits too: live entries get only what
    // the alerts left of the budget, so it would otherwise be first,
    // and cut, every pass.
    live.regex_ran(&p.regex_stopped, &p.regex_cut, &ran_keys);
    let from: HashMap<i64, i64> = due.iter().map(|d| (d.key, d.watermark)).collect();
    let settled: std::collections::HashSet<i64> = ran_keys
        .iter()
        .chain(&p.regex_stopped)
        .chain(&p.regex_cut)
        .chain(&p.failed)
        .copied()
        .collect();
    let upto = through.min(p.snapshot_max);
    let left = due
        .iter()
        .filter(|d| d.watermark < upto && !settled.contains(&d.key))
        .count();
    let ran: Vec<(i64, i64, i64, u64)> = p
        .matched
        .iter()
        .filter_map(|m| Some((m.id, *from.get(&m.id)?, m.through, m.count)))
        .collect();
    live.record(&ran);
    Ok(LiveRun {
        ran: ran.len(),
        matched: ran.iter().map(|r| r.3).sum(),
        // After a stop, more only while an entry with work didn't run:
        // one that stopped or was cut waits now, so this can't spin, and
        // plain entries behind a cut one run at once.
        more: p.capped > 0 || (p.stopped && left > 0),
    })
}

/// The highest torrent id the serving searcher can see now.
fn searchable(index: &SearchIndex) -> SearchResult<i64> {
    let limits = PercolateLimits {
        keep: 0,
        max_range: 1,
    };
    Ok(percolate(index, &[], i64::MAX, limits, 0, &CancelToken::new())?.snapshot_max)
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "events_unavailable",
        "Live updates aren't available right now.",
    )
}

fn not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "live_query_not_found",
        "There's no live query with that id.",
    )
}

/// Registers a live query: the count of new matches for `q` (or `ast`)
/// arrives as `search_live` events on `/events`, to this session only.
///
/// The query is validated and bounded as `/search` bounds it, and runs
/// with the same visibility: torrents a filter rule hid unless `hidden`,
/// and no Adult while "Show adult content" is off. Changing that setting
/// releases every live query: register again. A session holds at most 4
/// (a fifth replaces the oldest); one is released 30 s after the
/// session's last `/events` connection closes (a reconnect keeps it),
/// after 60 s if no connection opens, on a `content` settings save,
/// or with `DELETE /search/live/{id}`. Register again after a `settings`
/// event for `content`, or when a `search_live` id you hold is no longer
/// known (a 404 on `DELETE`). Swarm clauses (`seeders:`…) match nothing
/// at index time, so a query with one counts only what it can see then.
/// Where the percolator doesn't run (fixture mode), nothing is counted.
/// Any `/events` connection of the session keeps its registrations, whatever
/// its `topics`.
#[utoipa::path(
    operation_id = "registerSearchLive",
    post,
    path = "/search/live",
    tag = "search",
    request_body = SearchLiveRequest,
    responses(
        (status = 200, body = SearchLiveRegistration),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`query_syntax` (with `start` and `end`, except with reason `regex_off`: a `/…/` term while the server's trigram index is off), `q_and_ast`, `invalid_ast` or `bad_tz`."),
        (status = 401, body = crate::dto::error::ErrorEnvelope, description = "No session (`login_required`)."),
        (status = 403, body = crate::dto::error::ErrorEnvelope, description = "`cross_origin`."),
        (status = 415, body = crate::dto::error::ErrorEnvelope, description = "`not_json`: send `Content-Type: application/json`."),
        (
            status = 429,
            body = crate::dto::error::ErrorEnvelope,
            description = "Too many live queries are registered (`too_many_live_queries`).",
            headers(("Retry-After" = u32, description = "Seconds to wait."))
        ),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "Search is off (`search_disabled`), live updates aren't served (`events_unavailable`), too many searches are running (`search_busy`, with `Retry-After`), the search ran past its 10 s budget (`search_timeout`: narrow it), or `search_cancelled`.", headers(("Retry-After" = u32, description = "Seconds to wait, on `search_busy`."))),
    )
)]
pub(crate) async fn register(
    State(s): State<ApiState>,
    hub: Option<Extension<Arc<EventHub>>>,
    Peer(peer): Peer,
    headers: HeaderMap,
    gate: Option<Extension<SearchGate>>,
    Json(body): Json<SearchLiveRequest>,
) -> Result<Response, SearchFailure> {
    same_origin_json(&headers)?;
    let ast = request_ast(body.ast, body.q)?;
    let tz = tz_param(body.tz)?;
    let Some(Extension(hub)) = hub else {
        return Err(unavailable().into());
    };
    let Some(search) = s.index.clone() else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "search_disabled",
            "Search is turned off.",
        )
        .into());
    };
    let session = session_of(&s.auth, &headers, peer);
    // Refused before any search work when there's no room for it.
    if !hub.live().admits(session) {
        return Ok(too_many());
    }
    let prepared = hub.live().prepare(&ast, body.hidden.unwrap_or(false));
    // The count the page starts from, under the store's core gate as the
    // page's own search is. The registration keeps the query unbounded:
    // it counts what arrives from then on, the gate set or not, each
    // torrent judged as it's stored.
    let visibility = crate::search::core_gate(
        &s,
        Visibility::session(body.hidden.unwrap_or(false), prepared.adult),
    )
    .await?;
    let query = base_query(&ast, visibility).query();
    // The tier the page's search took (§8's stem fallback, decided by the
    // count as a lease decides it), and where counting starts. A client
    // that goes away cancels it. It takes a search slot and the search's
    // budget, as `/search` does (SEARCH-05).
    let cancel = CancelToken::new();
    let _guard = cancel.cancel_on_drop();
    let gate = gate.map(|Extension(g)| g).unwrap_or_default();
    let (stems, since) = search::guarded(&gate, &cancel, move |cancel| {
        let lease = Lease::new_at(
            search.index(),
            &query,
            unix_now(),
            tz * 60,
            Sort::Relevance,
            FirstRead::Count,
            &cancel,
        )?;
        Ok::<_, lodestar_search::Error>((lease.stemmed(), searchable(lease.index())?))
    })
    .await
    .map_err(ApiError::from)?
    .map_err(|e| match e {
        // `search.trigram` off: refused as `/search` refuses it; past
        // the budget, `search_timeout`.
        lodestar_search::Error::RegexOff
        | lodestar_search::Error::OutOfTime
        | lodestar_search::Error::Cancelled => search_error(e),
        e => internal(e),
    })?;
    match hub.live().insert(session, prepared, tz * 60, stems, since) {
        Ok(reg) => Ok(axum::Json(reg).into_response()),
        Err(LiveRefused::Full) => Ok(too_many()),
    }
}

/// `429 too_many_live_queries`, with `Retry-After`.
fn too_many() -> Response {
    let mut res = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "too_many_live_queries",
        "Too many live queries are registered; try again shortly.",
    )
    .into_response();
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(60u32));
    res
}

/// Releases one of this session's live queries.
#[utoipa::path(
    operation_id = "releaseSearchLive",
    delete,
    path = "/search/live/{id}",
    tag = "search",
    params(("id" = String, Path, description = "The registration's id.")),
    request_body(content = Object, description = "Any JSON, such as `{}`."),
    responses(
        (status = 200, body = OkResponse),
        (status = 403, body = crate::dto::error::ErrorEnvelope, description = "`cross_origin`."),
        (status = 415, body = crate::dto::error::ErrorEnvelope, description = "`not_json`: send `Content-Type: application/json`."),
        (status = 401, body = crate::dto::error::ErrorEnvelope, description = "No session (`login_required`)."),
        (status = 404, body = crate::dto::error::ErrorEnvelope, description = "`live_query_not_found`: none by that id for this session (it may have been released already)."),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "Live updates aren't served (`events_unavailable`)."),
    )
)]
pub(crate) async fn release(
    State(s): State<ApiState>,
    hub: Option<Extension<Arc<EventHub>>>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<axum::Json<OkResponse>> {
    same_origin_json(&headers)?;
    let Some(Extension(hub)) = hub else {
        return Err(unavailable());
    };
    let session = session_of(&s.auth, &headers, peer);
    if id.len() > 64 || !hub.live().release(session, &id) {
        return Err(not_found());
    }
    Ok(axum::Json(OkResponse::OK))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::Request;
    use lodestar_bencode::{OwnedValue, to_vec};
    use lodestar_classify::Correction;
    use lodestar_metainfo::Info;
    use lodestar_search::parse;
    use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig, flags};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::events::{EventSources, EventsConfig};
    use crate::{Auth, testing::router};

    /// "Show adult content", flipped by the test.
    fn adult() -> (Arc<AtomicBool>, AdultVisibility) {
        let shown = Arc::new(AtomicBool::new(false));
        let s = shown.clone();
        (
            shown,
            AdultVisibility::follow(move || s.load(Ordering::SeqCst)),
        )
    }

    fn live(config: LiveConfig) -> (Arc<AtomicBool>, LiveQueries) {
        let (shown, v) = adult();
        (shown, LiveQueries::new(config, v))
    }

    fn q(text: &str) -> Node {
        parse(text).unwrap()
    }

    fn ids(l: &LiveQueries, session: u64) -> Vec<String> {
        l.lock()
            .regs
            .iter()
            .filter(|r| r.session == session)
            .map(|r| r.id.clone())
            .collect()
    }

    /// `admits` answers as `insert` then decides, in every state: room
    /// under the total, a session at its own cap (which replaces), and
    /// a full table.
    #[test]
    fn admits_agrees_with_insert() {
        for (total, per_session) in [(1, 1), (3, 2), (6, 4)] {
            let (_, l) = live(LiveConfig {
                total,
                per_session,
                ..LiveConfig::default()
            });
            for step in 0..(2 * total + 2) {
                let session = (step % 3) as u64;
                let admitted = l.admits(session);
                let inserted = l.register(session, &q("x"), false, 0, 0).is_ok();
                assert_eq!(admitted, inserted, "total {total}, step {step}");
            }
        }
    }

    #[test]
    fn a_fifth_replaces_the_oldest_and_the_total_is_capped() {
        let (_, l) = live(LiveConfig {
            total: 6,
            ..LiveConfig::default()
        });
        let made: Vec<String> = (0..5)
            .map(|i| l.register(1, &q(&format!("w{i}")), false, 0, 0).unwrap().id)
            .collect();
        assert_eq!(ids(&l, 1), made[1..]);
        l.register(2, &q("a"), false, 0, 0).unwrap();
        l.register(2, &q("b"), false, 0, 0).unwrap();
        // Six in all: a new session is refused, a full one still replaces.
        assert_eq!(l.register(3, &q("c"), false, 0, 0), Err(LiveRefused::Full));
        l.register(1, &q("d"), false, 0, 0).unwrap();
        assert_eq!(l.len(), 6);
        // Ids are random, not sequential.
        assert_ne!(made[0], made[1]);
        assert_eq!(made[0].len(), 16);
    }

    #[test]
    fn a_session_releases_only_its_own() {
        let (_, l) = live(LiveConfig::default());
        let a = l.register(1, &q("a"), false, 0, 0).unwrap().id;
        assert!(!l.release(2, &a));
        assert!(l.release(1, &a));
        assert!(!l.release(1, &a));
        assert!(l.is_empty());
    }

    #[test]
    fn the_stored_query_carries_the_visibility_clauses() {
        let (shown, l) = live(LiveConfig::default());
        let reg = l.register(1, &q("movie"), false, 0, 42).unwrap();
        assert_eq!(reg.since, None, "no ids while Adult is hidden");
        let query = l.due()[0].query.clone();
        assert_eq!(
            *query,
            base_query(&q("movie"), Visibility::session(false, false)).query()
        );
        assert!(
            query.to_query().contains("-type:adult"),
            "{}",
            query.to_query()
        );
        assert!(query.to_query().contains("hidden"), "{}", query.to_query());
        // Turning Adult on drops it; one made now carries no Adult clause
        // and says where it starts.
        shown.store(true, Ordering::SeqCst);
        assert!(l.is_empty());
        let reg = l.register(1, &q("movie"), true, 0, 42).unwrap();
        assert_eq!(reg.since, Some(42));
        // Unverified items stay hidden (§18.6).
        assert_eq!(*l.due()[0].query, q("movie verified:yes,imported"));
        // And turning it off again drops that one.
        shown.store(false, Ordering::SeqCst);
        assert!(l.due().is_empty());
    }

    #[test]
    fn counts_are_recorded_once_and_delivered_when_they_change() {
        let (shown, l) = live(LiveConfig::default());
        l.opened(1);
        let rx = l.watch(1).unwrap();
        let a = l.register(1, &q("a"), false, 0, 10).unwrap().id;
        let key = l.due()[0].key;
        l.record(&[(key, 10, 20, 3)]);
        assert!(rx.has_changed().unwrap());
        // A stale run (from an old watermark) is ignored.
        l.record(&[(key, 10, 20, 3)]);
        // A run with nothing new moves the watermark but tells no one.
        let mut rx2 = l.watch(1).unwrap();
        rx2.mark_unchanged();
        l.record(&[(key, 20, 25, 0)]);
        assert!(!rx2.has_changed().unwrap());
        let mut sent = HashMap::new();
        let e = l.updates(1, &mut sent);
        assert_eq!(
            e,
            [SearchLiveEvent {
                id: a.clone(),
                matched: 3,
                through: None
            }]
        );
        assert!(l.updates(1, &mut sent).is_empty(), "unchanged: nothing");
        assert!(l.updates(2, &mut HashMap::new()).is_empty(), "not theirs");
        // A visibility change drops it, counts and all.
        shown.store(true, Ordering::SeqCst);
        l.record(&[(key, 25, 30, 1)]);
        assert!(l.updates(1, &mut sent).is_empty());
        assert!(sent.is_empty());
    }

    /// Waits, at most 10 s, until `l` holds `n`; a short sleep paces the
    /// polling.
    fn wait_for_len(l: &LiveQueries, n: usize) {
        let start = std::time::Instant::now();
        while l.len() != n {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "held {}",
                l.len()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The last connection closing releases a session's queries after the
    /// grace; a reconnect within it keeps them, counts and all.
    #[test]
    fn the_last_connection_closing_releases_a_sessions_queries() {
        let (_, l) = live(LiveConfig {
            grace: Duration::from_millis(200),
            ..LiveConfig::default()
        });
        l.opened(1);
        l.opened(1);
        l.opened(2);
        let a = l.register(1, &q("a"), false, 0, 0).unwrap().id;
        l.register(2, &q("b"), false, 0, 0).unwrap();
        l.closed(1);
        l.closed(2);
        assert!(
            l.lock()
                .regs
                .iter()
                .all(|r| (r.session == 1) == r.expires.is_none())
        );
        assert!(l.watch(2).is_none());
        // Session 1 reconnects: its count carries on.
        let key = l.lock().regs.iter().find(|r| r.id == a).unwrap().key;
        l.record(&[(key, 0, 9, 2)]);
        l.closed(1);
        l.opened(1);
        assert_eq!(matched(&l, &a), 2);
        // Session 2 never did: released after the grace.
        wait_for_len(&l, 1);
        assert_eq!(ids(&l, 1), [a]);
        // A close it never saw changes nothing.
        l.closed(9);
    }

    /// A reconnect after the grace doesn't revive what it released.
    #[test]
    fn a_reconnect_after_the_grace_finds_nothing() {
        let (_, l) = live(LiveConfig {
            grace: Duration::from_millis(50),
            ..LiveConfig::default()
        });
        l.opened(1);
        l.register(1, &q("a"), false, 0, 0).unwrap();
        l.closed(1);
        let start = std::time::Instant::now();
        while l.lock().regs[0].expires.is_some_and(|t| Instant::now() < t) {
            assert!(start.elapsed() < Duration::from_secs(10), "never expired");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Expired but not yet swept: opening must not bring it back.
        assert_eq!(l.lock().regs.len(), 1);
        l.opened(1);
        assert!(l.lock().regs.is_empty());
    }

    #[test]
    fn a_connectionless_registration_is_short_lived() {
        let (_, l) = live(LiveConfig::default());
        l.register(1, &q("a"), false, 0, 0).unwrap();
        let expires = l.lock().regs[0].expires.unwrap();
        let left = expires.duration_since(Instant::now());
        assert!(
            left <= Duration::from_secs(60) && left > Duration::from_secs(50),
            "{left:?}"
        );
    }

    /// Prepared while Adult was shown, inserted after it was hidden: no
    /// id in the answer, and it never runs.
    #[test]
    fn a_registration_raced_by_a_visibility_change_never_counts() {
        let (shown, l) = live(LiveConfig::default());
        shown.store(true, Ordering::SeqCst);
        let p = l.prepare(&q("scene"), false);
        shown.store(false, Ordering::SeqCst);
        let reg = l.insert(1, p, 0, false, 42).unwrap();
        assert_eq!(reg.since, None);
        assert!(l.due().is_empty());
    }

    #[test]
    fn a_content_save_drops_every_registration() {
        let (_, l) = live(LiveConfig::default());
        l.register(1, &q("a"), false, 0, 0).unwrap();
        l.register(2, &q("b"), true, 0, 0).unwrap();
        l.clear();
        assert!(l.is_empty());
    }

    /// Without a connection, a registration lasts `idle`; with one, it
    /// doesn't expire.
    #[test]
    fn an_idle_registration_expires() {
        let (_, l) = live(LiveConfig {
            idle: Duration::from_millis(200),
            ..LiveConfig::default()
        });
        l.opened(2);
        let kept = l.register(2, &q("b"), false, 0, 0).unwrap().id;
        l.register(1, &q("a"), false, 0, 0).unwrap();
        wait_for_len(&l, 1);
        assert_eq!(ids(&l, 2), [kept]);
        // A connection opening stops the clock.
        l.register(3, &q("c"), false, 0, 0).unwrap();
        l.opened(3);
        assert!(l.lock().regs.iter().all(|r| r.expires.is_none()));
    }

    // The visibility tests: a corpus of torrents a filter rule hid, and
    // one of Adult torrents, give 0 while they're hidden.

    /// In id order: two films, one a filter rule hid, two detected Adult.
    const TORRENTS: [(&str, i64); 5] = [
        ("Big.Movie.2019.1080p.mkv", 0),
        ("Other.Movie.2018.720p.mkv", 0),
        ("Secret.Movie.2019.1080p.mkv", flags::HIDDEN),
        ("Studio.Scene.XXX.1080p.mp4", 0),
        ("Another.Scene.XXX.720p.mp4", 0),
    ];

    fn raw(name: &str) -> Vec<u8> {
        let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
        to_vec(&OwnedValue::Dict(
            [
                ("length", OwnedValue::Int(1 << 30)),
                ("name", b(name)),
                ("piece length", OwnedValue::Int(1 << 16)),
                ("pieces", OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
        ))
    }

    /// The torrents stored and enriched; indexed when the test commits.
    pub(crate) fn corpus(dir: &std::path::Path) -> Store {
        let mut store = Store::open(dir.join("t.db"), StoreConfig::default()).unwrap();
        let raws: Vec<Vec<u8>> = TORRENTS.iter().map(|(n, _)| raw(n)).collect();
        let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
        let batch: Vec<NewTorrent<'_>> = infos
            .iter()
            .zip(&raws)
            .zip(TORRENTS)
            .map(|((info, raw), (_, extra_flags))| NewTorrent {
                info,
                raw_info: Some(raw),
                discovered_at: 1_700_000_000,
                metadata_at: 1_700_000_100,
                extra_flags,
                source: SourceId::new(0).unwrap(),
            })
            .collect();
        store.insert(&batch).unwrap();
        for id in 1..=TORRENTS.len() as i64 {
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
                Correction::default(),
            );
            store.set_enrichments(&[(id, e)]).unwrap();
        }
        store
    }

    const LIMITS: PercolateLimits = PercolateLimits {
        keep: 1000,
        max_range: 100_000,
    };

    fn matched(l: &LiveQueries, id: &str) -> u64 {
        l.lock().regs.iter().find(|r| r.id == id).unwrap().matched
    }

    #[test]
    fn a_commit_counts_only_what_search_would_show() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory().unwrap();
        let (shown, l) = live(LiveConfig::default());
        // Registered before anything is searchable.
        assert_eq!(searchable(&index).unwrap(), 0);
        let reg = |text: &str, hidden: bool| l.register(1, &q(text), hidden, 0, 0).unwrap().id;
        let movie = reg("movie", false);
        let secret = reg("secret", false);
        let secret_asked = reg("secret", true);
        let scene = reg("scene", false);
        // A second session for the explicit `type:adult`.
        let adult_asked = l.register(2, &q("type:adult"), true, 0, 0).unwrap().id;
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let through = searchable(&index).unwrap();
        assert_eq!(through, 5);
        let run =
            percolate_live(&index, &l, through, LIMITS, 0, &CancelToken::new(), false).unwrap();
        assert_eq!((run.ran, run.matched, run.more), (5, 3, false));
        assert_eq!(matched(&l, &movie), 2, "the hidden one isn't counted");
        assert_eq!(matched(&l, &secret), 0, "hidden only: 0");
        assert_eq!(matched(&l, &secret_asked), 1, "asked for with hidden=true");
        assert_eq!(matched(&l, &scene), 0, "Adult only: 0");
        assert_eq!(matched(&l, &adult_asked), 0, "type:adult while hidden: 0");
        // Nothing new: nothing runs again.
        let again =
            percolate_live(&index, &l, through, LIMITS, 0, &CancelToken::new(), false).unwrap();
        assert_eq!(again.matched, 0);
        assert_eq!(matched(&l, &movie), 2);
        // Showing Adult drops every registration; one made now counts
        // Adult, from where it starts.
        shown.store(true, Ordering::SeqCst);
        assert!(l.is_empty());
        let scene = l.register(1, &q("scene"), false, 0, 3).unwrap().id;
        percolate_live(&index, &l, through, LIMITS, 0, &CancelToken::new(), false).unwrap();
        assert_eq!(matched(&l, &scene), 2);
    }

    /// A query the page's search served from the stem tier counts stem
    /// matches too; one it served exact doesn't.
    #[test]
    fn the_stem_tier_counts_as_the_page_did() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory().unwrap();
        let (_, l) = live(LiveConfig::default());
        let reg = |stems| {
            let p = l.prepare(&q("movies"), false);
            l.insert(1, p, 0, stems, 0).unwrap().id
        };
        let (exact, stemmed) = (reg(false), reg(true));
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        percolate_live(&index, &l, 5, LIMITS, 0, &CancelToken::new(), false).unwrap();
        assert_eq!((matched(&l, &exact), matched(&l, &stemmed)), (0, 2));
    }

    #[test]
    fn a_spent_budget_runs_nothing_and_leaves_it_for_later() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let (_, l) = live(LiveConfig::default());
        let movie = l.register(1, &q("movie"), false, 0, 0).unwrap().id;
        let spent = CancelToken::new().with_budget(Duration::ZERO);
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &spent, false).unwrap();
        assert_eq!((run.ran, run.more), (0, true));
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &CancelToken::new(), false).unwrap();
        assert_eq!((run.ran, run.more), (1, false));
        assert_eq!(matched(&l, &movie), 2);
    }

    /// A live query whose regex runs out of time keeps its watermark,
    /// doesn't make the pass report `more`, and sits out the passes until
    /// its wait is over, so it can't take each pass's budget first.
    #[test]
    fn a_live_regex_that_runs_out_of_time_waits() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let (_, l) = live(LiveConfig::default());
        let slow = l.register(1, &q("/movie/"), false, 0, 0).unwrap().id;
        let movie = l.register(1, &q("movie"), false, 0, 0).unwrap().id;
        lodestar_search::regex_verify::set_budget_on_this_thread(Some(Duration::ZERO));
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &CancelToken::new(), false);
        lodestar_search::regex_verify::set_budget_on_this_thread(None);
        let run = run.unwrap();
        assert_eq!((run.ran, run.more), (1, false));
        assert_eq!((matched(&l, &slow), matched(&l, &movie)), (0, 2));
        // Not retried before its wait is over, even with time to verify.
        let key = l.lock().regs.iter().find(|r| r.id == slow).unwrap().key;
        assert!(l.due().iter().all(|d| d.key != key));
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &CancelToken::new(), false).unwrap();
        assert_eq!((run.ran, run.more), (0, false));
        assert_eq!(matched(&l, &slow), 0);
        // Its wait over, it runs from where it was, and counts.
        {
            let mut st = l.lock();
            let r = st.regs.iter_mut().find(|r| r.id == slow).unwrap();
            let w = r.regex_wait.as_mut().unwrap();
            assert_eq!(w.wait(), REGEX_BACKOFF.0);
            w.until -= w.wait();
        }
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &CancelToken::new(), false).unwrap();
        assert_eq!((run.ran, run.more), (1, false));
        assert_eq!(matched(&l, &slow), 2);
        assert!(l.lock().regs.iter().all(|r| r.regex_wait.is_none()));
    }

    /// After the alerts ran, a live pattern gets only what's left of
    /// the run's budget. Cut by that budget mid-verify, it waits too, and
    /// the pass doesn't report `more`.
    #[test]
    fn a_live_regex_cut_by_the_runs_budget_waits() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let (_, l) = live(LiveConfig::default());
        let slow = l.register(1, &q("/movie/"), false, 0, 0).unwrap().id;
        // The run's token stops as the pattern starts verifying.
        let run_token = CancelToken::new();
        lodestar_search::regex_verify::cancel_at_seal_on_this_thread(run_token.clone(), 0);
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &run_token, true).unwrap();
        assert_eq!((run.ran, run.more), (0, false));
        assert_eq!(matched(&l, &slow), 0);
        let key = l.lock().regs.iter().find(|r| r.id == slow).unwrap().key;
        assert!(
            l.due().iter().all(|d| d.key != key),
            "not due before its wait"
        );
    }

    /// A plain entry behind a cut pattern still counts on the same
    /// wakeup: after the cut, the pass reports `more` while it hasn't
    /// run, and the rerun reaches it. Entries that stopped before go
    /// after plain ones.
    #[test]
    fn a_plain_live_query_behind_a_cut_pattern_runs_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let (_, l) = live(LiveConfig::default());
        let heavy: Vec<String> = (0..3)
            .map(|_| l.register(1, &q("/movie/"), false, 0, 0).unwrap().id)
            .collect();
        let plain = l.register(1, &q("movie"), false, 0, 0).unwrap().id;
        // The plain one goes first; the run's budget runs out as the
        // first pattern verifies.
        let run_token = CancelToken::new();
        lodestar_search::regex_verify::cancel_at_seal_on_this_thread(run_token.clone(), 1);
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &run_token, true).unwrap();
        assert_eq!(
            (run.ran, run.more),
            (1, true),
            "the other patterns are still to run"
        );
        assert_eq!(matched(&l, &plain), 2);
        // The rerun at once: the cut one waits, the rest run.
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &CancelToken::new(), true).unwrap();
        assert_eq!((run.ran, run.more), (2, false));
        assert_eq!(matched(&l, &heavy[0]), 0);
        assert_eq!(matched(&l, &heavy[1]), 2);
        // Once its wait is over, one that stopped before runs after the
        // plain ones, even at a lower watermark.
        {
            let mut st = l.lock();
            let r = st.regs.iter_mut().find(|r| r.id == heavy[0]).unwrap();
            r.regex_wait.as_mut().unwrap().until -= REGEX_BACKOFF.0;
        }
        let plain_key = l.lock().regs.iter().find(|r| r.id == plain).unwrap().key;
        let late = |l: &LiveQueries| l.lock().regs.iter().find(|r| r.id == heavy[0]).unwrap().key;
        let order: Vec<i64> = l.due().iter().map(|d| d.key).collect();
        assert_eq!(order.last(), Some(&late(&l)));
        assert!(order.contains(&plain_key));
    }

    /// A stop at the pattern's own deadline doubles its wait. One cut by
    /// the run's budget waits the first step and leaves the doubling
    /// alone; cuts in a row double from the second; a whole run resets
    /// everything.
    #[test]
    fn live_retry_pacing_follows_stops_and_repeated_cuts() {
        let (_, l) = live(LiveConfig::default());
        let id = l.register(1, &q("/movie/"), false, 0, 0).unwrap().id;
        let key = l.lock().regs.iter().find(|r| r.id == id).unwrap().key;
        let step = REGEX_BACKOFF.0;
        let cut = |l: &LiveQueries| l.regex_ran(&[], &[key], &[]);
        let stop = |l: &LiveQueries| l.regex_ran(&[key], &[], &[]);
        let ran = |l: &LiveQueries| l.regex_ran(&[], &[], &[key]);
        // Runs `f` and checks the real time it may run again: `expected`
        // from when it ran.
        let waits = |l: &LiveQueries, f: &dyn Fn(&LiveQueries), expected: Duration| {
            let t0 = Instant::now();
            f(l);
            let t1 = Instant::now();
            let until = l
                .lock()
                .regs
                .iter()
                .find(|r| r.key == key)
                .unwrap()
                .regex_wait
                .unwrap()
                .until;
            assert!(
                t0 + expected <= until && until <= t1 + expected,
                "expected a wait of {expected:?}"
            );
        };
        // Cuts in a row: 1, 2, then 4 steps.
        waits(&l, &cut, step);
        waits(&l, &cut, step * 2);
        waits(&l, &cut, step * 4);
        // A whole run resets it all: the next cut waits one step again,
        // and so does the first own stop after it.
        ran(&l);
        assert!(l.lock().regs.iter().all(|r| r.regex_wait.is_none()));
        waits(&l, &cut, step);
        waits(&l, &stop, step);
        waits(&l, &stop, step * 2);
        // A single cut between stops neither lengthens nor resets them.
        waits(&l, &cut, step);
        waits(&l, &stop, step * 4);
        // A second cut in a row doubles on from the stops' step.
        cut(&l);
        waits(&l, &cut, step * 8);
        // Capped.
        for _ in 0..10 {
            stop(&l);
        }
        waits(&l, &stop, REGEX_BACKOFF.1);
        cut(&l);
        waits(&l, &cut, REGEX_BACKOFF.1);
    }

    /// Fresh entries with a `/…/` term go after plain ones, so a plain
    /// entry counts on the first pass even when patterns registered
    /// before it are cut.
    #[test]
    fn a_plain_live_query_runs_before_fresh_patterns() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let (_, l) = live(LiveConfig::default());
        for _ in 0..3 {
            l.register(1, &q("/movie/"), false, 0, 0).unwrap();
        }
        let plain = l.register(1, &q("movie"), false, 0, 0).unwrap().id;
        let plain_key = l.lock().regs.iter().find(|r| r.id == plain).unwrap().key;
        assert_eq!(l.due().first().map(|d| d.key), Some(plain_key));
        let run_token = CancelToken::new();
        // The run's budget runs out at the second verify.
        lodestar_search::regex_verify::cancel_at_seal_on_this_thread(run_token.clone(), 1);
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &run_token, true).unwrap();
        assert_eq!((run.ran, run.more), (1, true));
        assert_eq!(matched(&l, &plain), 2);
    }

    /// `more` after a stop counts only entries with work that neither
    /// ran nor settled: one stopped at its own deadline, one that
    /// failed, and one already caught up don't keep the pass going.
    #[test]
    fn settled_and_caught_up_entries_dont_ask_for_more() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let setup = || {
            let (_, l) = live(LiveConfig::default());
            (l, CancelToken::new())
        };
        // Its own deadline, then the next one cut.
        let (l, run_token) = setup();
        let own = l.register(1, &q("/movie/"), false, 0, 0).unwrap().id;
        let cut = l.register(1, &q("/movie/"), false, 0, 0).unwrap().id;
        lodestar_search::regex_verify::stop_at_seal_on_this_thread(Some(0));
        lodestar_search::regex_verify::cancel_at_seal_on_this_thread(run_token.clone(), 1);
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &run_token, true);
        lodestar_search::regex_verify::stop_at_seal_on_this_thread(None);
        let run = run.unwrap();
        assert_eq!((run.ran, run.more), (0, false));
        let waits = |l: &LiveQueries, id: &str| {
            l.lock()
                .regs
                .iter()
                .find(|r| r.id == id)
                .unwrap()
                .regex_wait
                .map(|w| w.cuts)
        };
        assert_eq!((waits(&l, &own), waits(&l, &cut)), (Some(0), Some(1)));
        // One that failed (over the clause cap: a stored node the parser
        // didn't make), then one cut.
        let (l, run_token) = setup();
        let five = Node::And {
            of: (0..=lodestar_search::MAX_REGEX_CLAUSES)
                .map(|_| q("/movie/"))
                .collect(),
        };
        l.register(1, &five, false, 0, 0).unwrap();
        l.register(1, &q("/movie/"), false, 0, 0).unwrap();
        lodestar_search::regex_verify::cancel_at_seal_on_this_thread(run_token.clone(), 0);
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &run_token, true).unwrap();
        assert_eq!((run.ran, run.more), (0, false));
        // One caught up already, then one cut.
        let (l, run_token) = setup();
        let done = l.register(1, &q("movie"), false, 0, 5).unwrap().id;
        l.register(1, &q("/movie/"), false, 0, 0).unwrap();
        lodestar_search::regex_verify::cancel_at_seal_on_this_thread(run_token.clone(), 0);
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &run_token, true).unwrap();
        assert_eq!((run.ran, run.more), (0, false));
        assert_eq!(matched(&l, &done), 0);
        // One that ran to the end of its range, then one cut.
        let (l, run_token) = setup();
        let plain = l.register(1, &q("movie"), false, 0, 0).unwrap().id;
        l.register(1, &q("/movie/"), false, 0, 0).unwrap();
        lodestar_search::regex_verify::cancel_at_seal_on_this_thread(run_token.clone(), 1);
        let run = percolate_live(&index, &l, 5, LIMITS, 0, &run_token, true).unwrap();
        assert_eq!((run.ran, run.more), (1, false));
        assert_eq!(matched(&l, &plain), 2);
    }

    /// Export (and Torznab) refuse a lease whose `/…/` term ran out of
    /// time, rather than serve what was checked in time as the whole.
    #[test]
    fn a_stopped_regex_lease_is_refused_whole() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = std::sync::Arc::new(SearchIndex::in_memory().unwrap());
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let lease = |token: &CancelToken| {
            lodestar_search::Lease::new(
                index.clone(),
                &q("/movie/"),
                0,
                lodestar_search::Sort::Relevance,
                token,
            )
            .unwrap()
        };
        assert!(crate::export::whole(lease(&CancelToken::new())).is_ok());
        let spent = CancelToken::new();
        spent.regex_deadline(Duration::ZERO);
        let e = crate::export::whole(lease(&spent)).err().unwrap();
        assert_eq!(e.code(), "regex_stopped");
        // The lease export's query branch reads goes through it.
        let export = |token: &CancelToken| {
            crate::export::query_lease(
                index.clone(),
                &q("/movie/"),
                lodestar_search::Sort::Relevance,
                token,
            )
        };
        assert_eq!(export(&CancelToken::new()).unwrap().total().value, 3);
        let spent = CancelToken::new();
        spent.regex_deadline(Duration::ZERO);
        assert_eq!(export(&spent).err().unwrap().code(), "regex_stopped");
        assert_eq!(
            e.body()["error"]["message"],
            "This search took too long to check every /regex/ match. Narrow it and try again."
        );
    }

    /// X-regex-permit: a regex verify that gets no permit stops, and
    /// export refuses the lease as it does one out of time (Torznab's
    /// `q` can't carry a pattern, and shares the refusal).
    #[test]
    fn a_regex_with_no_permit_is_refused_whole() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        drop(w);
        let index = std::sync::Arc::new(index.with_regex_permits(0));
        let e = crate::export::query_lease(
            index.clone(),
            &q("/movie/"),
            lodestar_search::Sort::Relevance,
            &CancelToken::new(),
        )
        .err()
        .unwrap();
        assert_eq!(e.code(), "regex_stopped");
        // Plain words still export.
        let plain = crate::export::query_lease(
            index,
            &q("movie"),
            lodestar_search::Sort::Relevance,
            &CancelToken::new(),
        );
        assert_eq!(plain.unwrap().total().value, 3);
    }

    // The endpoints.

    struct Http {
        app: Router,
        auth: Arc<Auth>,
        hub: Arc<EventHub>,
        _dir: tempfile::TempDir,
    }

    fn http() -> Http {
        http_with(lodestar_search::Generations::current())
    }

    /// [`http`] over an index built to `generations`.
    fn http_with(generations: lodestar_search::Generations) -> Http {
        let dir = tempfile::tempdir().unwrap();
        let mut store = corpus(dir.path());
        let index = SearchIndex::in_memory()
            .unwrap()
            .with_generations(generations)
            .unwrap();
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        drop((w, store));
        let db = dir.path().join("t.db");
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
        let hub = EventHub::start(EventsConfig::default(), EventSources::default());
        let app = router(ApiState {
            auth: auth.clone(),
            index: Some(index.into()),
            reader: Arc::new(Mutex::new(reader)),
            filters: None,
            settings: None,
            ops: None,
            user_data: None,
            hot: None,
            events: None,
            adult: AdultVisibility::default(),
            insights: None,
        })
        .layer(Extension(hub.clone()));
        Http {
            app,
            auth,
            hub,
            _dir: dir,
        }
    }

    fn login(auth: &Auth) -> String {
        let set = match auth.setup_token() {
            Some(token) => auth
                .setup([127, 0, 0, 1].into(), &token, "correct horse battery")
                .unwrap(),
            None => auth
                .login([127, 0, 0, 1].into(), "correct horse battery")
                .unwrap(),
        };
        set.split(';').next().unwrap().to_string()
    }

    async fn call(h: &Http, method: &str, uri: &str, cookie: &str, body: Value) -> (u16, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if !cookie.is_empty() {
            req = req.header(header::COOKIE, cookie);
        }
        let mut req = req.body(Body::from(body.to_string())).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([10, 0, 7, 1], 1))));
        let resp = h.app.clone().oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// X-trigram-switch: with `search.trigram` off (`name_trigram` at
    /// generation 0) every search endpoint refuses a `/…/` term with
    /// `query_syntax`, reason `regex_off` and a message that says what to
    /// do, registers nothing, and answers plain words as with it on.
    #[tokio::test]
    async fn a_pattern_is_refused_while_the_trigram_index_is_off() {
        let off = lodestar_search::Generations::current().with("name_trigram", 0);
        let (h, on) = (http_with(off), http());
        let a = login(&h.auth);
        for (method, uri, body) in [
            ("POST", "/search", json!({"q": "/movie/"})),
            ("GET", "/search?q=%2Fmovie%2F", Value::Null),
            ("POST", "/search", json!({"q": "1080p (/mov+ie/ OR scene)"})),
            ("POST", "/facets", json!({"q": "/movie/"})),
            ("POST", "/search/live", json!({"q": "/movie/"})),
        ] {
            let (status, body) = call(&h, method, uri, &a, body).await;
            let err = &body["error"];
            assert_eq!(status, 400, "{method} {uri}: {body}");
            assert_eq!(err["code"], "query_syntax", "{uri}");
            assert_eq!(err["reason"], "regex_off", "{uri}");
            assert_eq!(err["field"], "q", "{uri}");
            assert_eq!(
                err["message"],
                "Searching with a /…/ pattern is off on this server. An admin can turn on \
                 Trigram index in the Search settings, then restart Lodestar."
            );
        }
        assert_eq!(
            h.hub.live().len(),
            0,
            "a refused live query isn't registered"
        );
        // Plain words: the same answer as an index with trigrams.
        let b = login(&on.auth);
        for q in ["movie", "1080p -scene", "\"other movie\""] {
            let (s_off, off) = call(&h, "POST", "/search", &a, json!({"q": q})).await;
            let (s_on, on_body) = call(&on, "POST", "/search", &b, json!({"q": q})).await;
            assert_eq!((s_off, s_on), (200, 200), "{q}: {off}");
            let ids = |v: &Value| -> Vec<Value> {
                v["hits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["id"].clone())
                    .collect()
            };
            assert_eq!(ids(&off), ids(&on_body), "{q}");
            assert!(
                q != "movie" || !ids(&off).is_empty(),
                "the corpus has movies"
            );
            assert_eq!(off["total"], on_body["total"], "{q}");
        }
        // With it on, the pattern is answered.
        let (status, body) = call(&on, "POST", "/search", &b, json!({"q": "/movie/"})).await;
        assert_eq!(status, 200, "{body}");
    }

    #[tokio::test]
    async fn register_and_release_over_http() {
        let h = http();
        let a = login(&h.auth);
        let b = login(&h.auth);
        let (status, body) = call(&h, "POST", "/search/live", "", json!({"q": "movie"})).await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (401, &json!("login_required"))
        );
        let (status, body) = call(
            &h,
            "POST",
            "/search/live",
            &a,
            json!({"q": "movie", "tz": 60}),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["since"], Value::Null, "Adult hidden: no id");
        let id = body["id"].as_str().unwrap().to_string();
        assert_eq!(h.hub.live().len(), 1);
        let due = h.hub.live().due();
        assert_eq!((due[0].utc_offset, due[0].stems), (3600, false));
        // "movies" finds nothing exact but "Movie" by its stem: the page
        // showed stemmed results, so the registration counts them.
        let (status, _) = call(&h, "POST", "/search/live", &a, json!({"q": "movies"})).await;
        assert_eq!(status, 200);
        assert!(h.hub.live().due().iter().any(|d| d.stems));
        // Validated as `/search` validates.
        for (bad, code) in [
            (json!({"q": "("}), "query_syntax"),
            (json!({"q": "x".repeat(5000)}), "query_syntax"),
            (
                json!({"q": "a", "ast": serde_json::to_value(q("a")).unwrap()}),
                "q_and_ast",
            ),
            (json!({"q": "a", "tz": 9999}), "bad_tz"),
        ] {
            let (status, body) = call(&h, "POST", "/search/live", &a, bad).await;
            assert_eq!(
                (status, body["error"]["code"].as_str()),
                (400, Some(code)),
                "{body}"
            );
        }
        // Another session can't release it.
        let uri = format!("/search/live/{id}");
        let (status, body) = call(&h, "DELETE", &uri, &b, Value::Null).await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (404, &json!("live_query_not_found"))
        );
        let (status, body) = call(&h, "DELETE", &uri, &a, Value::Null).await;
        assert_eq!((status, body), (200, json!({"ok": true})));
        assert_eq!(h.hub.live().len(), 1);
        let (status, _) = call(&h, "DELETE", &uri, &a, Value::Null).await;
        assert_eq!(status, 404);
        h.hub.close();
    }
}
