//! `/parse` and `/search` (§8, §9): the query language over the index,
//! with display rows read from SQLite.

use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{Extension, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use hmac::{Hmac, KeyInit, Mac};
use lodestar_classify::{Category, Composition, Record};
use lodestar_release_parser::Resolution;
use lodestar_search::natural::{NaturalError, natural};
use lodestar_search::query::TagKey;
use lodestar_search::recovery::{self, RECOVERY_BUDGET};
use lodestar_search::{
    CancelToken, Cursor, EXPLAIN_MAX, Error as SearchError, Explanation, FirstRead, KeyCursor,
    Lease, Mark, Node, ParseError, RebuildProgress, SearchSpec, Sort, Start, StepId, Unavailable,
    Units, WEIGHTS, collapse, parse, parse_with,
};
use lodestar_store::{Enriched, RollupBy, Store};
use rand::RngExt;
use sha2::{Digest, Sha256};
use utoipa::OpenApi;

use crate::auth::Access;
use crate::dto::events::RebuildPhase;
use crate::dto::search::{
    ClauseRemoval, CollapseMode, CollapseUnavailable, CompositionShare, ExplainHit, ExplainPhase2,
    ExplainPriors, ExplainWeights, IndexCatchUp, IndexRebuild, NaturalChip, NaturalProposal,
    ParseQuery, ParseResponse, SearchCoreGate, SearchExplain, SearchHiddenCount, SearchHit,
    SearchIndexState, SearchNotice, SearchRecovery, SearchRequest, SearchResponse,
    UnpopulatedField,
};
use crate::dto::suggest::CharRange;
use crate::error::{ApiError, ApiResult, internal};
use crate::extract::{Json, Query, peer_ip, same_origin_json};
use crate::insights::codes::metric;
use crate::torrents::{Catalogue, PluginNames, Viewer};
use crate::{ApiState, INTEREST_TOP, auth, swarm, torrents};

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(paths(parse_query, search_route, search_post, hidden_count, index_state))]
pub(crate) struct ApiDoc;

/// The widest real UTC offsets, in minutes.
const TZ_RANGE: std::ops::RangeInclusive<i32> = -14 * 60..=14 * 60;

/// Results per page, at most.
pub const MAX_LIMIT: usize = 200;
/// How deep offset paging may go; deeper pages follow `next_cursor`,
/// which reads the same snapshot through a searcher lease (§8).
pub const MAX_WINDOW: usize = 10_000;
/// Matched files listed per hit for a query with `file:(…)`.
pub const MATCHED_FILES: usize = 20;
/// The most time one search request runs once it has a slot, first page
/// or cursor page, `/search` and Torznab alike (SEARCH-05; the runner's
/// call, records r40). Far past every §3 target (the slowest, a regex
/// search, is 500 ms at p95), so only a runaway query meets it; it
/// answers `503 search_timeout`.
pub const SEARCH_BUDGET: Duration = Duration::from_secs(10);
/// Searches that run at once (SEARCH-05, records r40): twice the threads
/// one search's segments run on, so they stay busy while other requests
/// read the store and serialize.
pub const SEARCH_SLOTS: usize = 2 * lodestar_search::SEARCH_THREADS;
/// How long a search waits for a slot before it answers
/// `503 search_busy`, with `Retry-After`.
pub const SEARCH_SLOT_WAIT: Duration = Duration::from_secs(2);
/// The `Retry-After` of `search_busy`, in seconds.
const BUSY_RETRY: &str = "2";

/// The search requests' slots and budget ([`SEARCH_SLOTS`],
/// [`SEARCH_SLOT_WAIT`], [`SEARCH_BUDGET`]), shared by every request:
/// `Extension(SearchGate::new(..))` replaces the default, so a test can
/// make them small.
#[derive(Clone, Debug)]
pub struct SearchGate {
    budget: Duration,
    wait: Duration,
    slots: Arc<tokio::sync::Semaphore>,
}

impl SearchGate {
    pub fn new(budget: Duration, wait: Duration, slots: usize) -> SearchGate {
        SearchGate {
            budget,
            wait,
            slots: Arc::new(tokio::sync::Semaphore::new(slots)),
        }
    }

    /// The same slots, waited for at most `wait` (never longer than this
    /// gate's own wait): a request the user is typing gives up sooner.
    pub fn waiting_at_most(&self, wait: Duration) -> SearchGate {
        SearchGate {
            wait: self.wait.min(wait),
            ..self.clone()
        }
    }

    /// The slots free now.
    pub fn free(&self) -> usize {
        self.slots.available_permits()
    }

    /// A slot, as a test holds one.
    pub async fn hold(&self) -> tokio::sync::OwnedSemaphorePermit {
        Arc::clone(&self.slots)
            .acquire_owned()
            .await
            .expect("the gate is never closed")
    }
}

impl Default for SearchGate {
    /// The process's one gate: every request shares its slots.
    fn default() -> Self {
        static GATE: OnceLock<SearchGate> = OnceLock::new();
        GATE.get_or_init(|| SearchGate::new(SEARCH_BUDGET, SEARCH_SLOT_WAIT, SEARCH_SLOTS))
            .clone()
    }
}

/// Why [`guarded`] didn't give `f`'s answer.
#[derive(Debug)]
pub(crate) enum Unguarded {
    /// No slot came free within the gate's wait.
    Busy,
    /// `f` panicked (already reported by the runtime).
    Panicked(tokio::task::JoinError),
}

/// Runs `f` on the blocking pool once the gate has a slot for it,
/// waiting at most the gate's wait, with `cancel` given the gate's
/// budget from then. The slot moves into the blocking task, so it is
/// held until `f` returns: a client that goes away cancels `f`, but its
/// slot frees only once `f` has stopped.
pub(crate) async fn guarded<T: Send + 'static>(
    gate: &SearchGate,
    cancel: &CancelToken,
    f: impl FnOnce(CancelToken) -> T + Send + 'static,
) -> Result<T, Unguarded> {
    let slot = tokio::time::timeout(gate.wait, Arc::clone(&gate.slots).acquire_owned())
        .await
        .map_err(|_| Unguarded::Busy)?
        .map_err(|_| Unguarded::Busy)?;
    let cancel = cancel.with_budget(gate.budget);
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        f(cancel)
    })
    .await
    .map_err(Unguarded::Panicked)
}

impl From<Unguarded> for ApiError {
    fn from(e: Unguarded) -> ApiError {
        match e {
            Unguarded::Busy => search_busy(),
            Unguarded::Panicked(e) => internal(e),
        }
    }
}

/// `503 search_timeout`: the search ran out of [`SEARCH_BUDGET`].
pub(crate) fn search_timeout() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "search_timeout",
        "The search took too long. Narrow it, then try again.",
    )
    .field("q")
}

/// `503 search_busy`: no slot came free within [`SEARCH_SLOT_WAIT`].
pub(crate) fn search_busy() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "search_busy",
        "Lodestar is running too many searches. Try again in a moment.",
    )
}

/// A search route's error: `search_busy` carries its `Retry-After`.
#[derive(Debug)]
pub(crate) struct SearchFailure(pub ApiError);

impl From<ApiError> for SearchFailure {
    fn from(e: ApiError) -> Self {
        SearchFailure(e)
    }
}

impl axum::response::IntoResponse for SearchFailure {
    fn into_response(self) -> axum::response::Response {
        let busy = self.0.code() == "search_busy";
        let mut res = self.0.into_response();
        if busy {
            res.headers_mut().insert(
                header::RETRY_AFTER,
                header::HeaderValue::from_static(BUSY_RETRY),
            );
        }
        res
    }
}

/// Whether "Show adult content" is on (§20.9), read live: the server
/// hands in a reader over the settings registry's `content` channel, so
/// a change applies to the next request with no restart. The default,
/// for tests and tools, keeps Adult hidden.
#[derive(Clone, Default)]
pub struct AdultVisibility(Option<Arc<dyn Fn() -> bool + Send + Sync>>);

impl AdultVisibility {
    /// Follows `shown`, called once per request.
    pub fn follow(shown: impl Fn() -> bool + Send + Sync + 'static) -> AdultVisibility {
        AdultVisibility(Some(Arc::new(shown)))
    }

    /// Whether Adult is shown now.
    pub fn shown(&self) -> bool {
        self.0.as_ref().is_some_and(|f| f())
    }
}

impl std::fmt::Debug for AdultVisibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("AdultVisibility")
            .field(&self.shown())
            .finish()
    }
}

/// What a search may show of the index, besides what the query asks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Visibility {
    /// Torrents a filter rule hid are included (`hidden=true`, §20.3).
    pub hidden: bool,
    /// Adult torrents are included ("Show adult content", §20.9).
    pub adult: bool,
    /// The key view (APISEC-01): set for an API key's Search API request
    /// ([`Visibility::of`], which also turns Adult off) and for every
    /// Torznab request (Adult as `torznab_adult` says): the view both
    /// serve a key, whatever the query or `hidden` asks. See
    /// [`base_query`].
    pub public: bool,
    /// Only torrents with an id of at most this ([`core_gate`]): what the
    /// store serves while its core gate is set.
    pub id_at_most: Option<u64>,
}

/// As derived, with `id_at_most` only when set: a search with no core
/// gate keeps the fingerprint it has without the field ([`fingerprint`]).
impl std::fmt::Debug for Visibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("Visibility");
        d.field("hidden", &self.hidden)
            .field("adult", &self.adult)
            .field("public", &self.public);
        if let Some(max) = self.id_at_most {
            d.field("id_at_most", &max);
        }
        d.finish()
    }
}

/// `v` under the store's core gate: only the torrents the store serves
/// (`lodestar_store::CORE_GATE_KEY`), so a search's hits, totals and
/// facets agree with what it serves. Every path that searches the index
/// for results or counts calls it once per request.
pub(crate) async fn core_gate(s: &ApiState, v: Visibility) -> ApiResult<Visibility> {
    let reader = s.reader.clone();
    let gate = tokio::task::spawn_blocking(move || {
        reader
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .core_gate_progress()
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(Visibility {
        id_at_most: gate.map(|g| u64::try_from(g.after).unwrap_or(0)),
        ..v
    })
}

impl Visibility {
    /// A session's view: `hidden` as asked, Adult as "Show adult
    /// content" says.
    pub fn session(hidden: bool, adult: bool) -> Visibility {
        Visibility {
            hidden,
            adult,
            public: false,
            id_at_most: None,
        }
    }

    /// `viewer`'s view. An API key ([`Viewer::Public`]) never sees
    /// hidden or Adult torrents, whatever was asked: no output setting
    /// covers the JSON API, so Adult fails closed.
    pub(crate) fn of(viewer: Viewer, hidden: bool, adult: bool) -> Visibility {
        match viewer {
            Viewer::Admin => Visibility::session(hidden, adult),
            Viewer::Public => Visibility {
                hidden: false,
                adult: false,
                public: true,
                id_at_most: None,
            },
        }
    }
}

/// A query as it runs against the index, with what it left out.
///
/// The user's part and the visibility clauses are kept apart because a
/// visibility clause has the same shape as a user's own (`-type:adult`):
/// a pass that edits the user's query, like a facet dropping its own
/// clauses, must never see them. Run [`BaseQuery::query`], or
/// [`BaseQuery::restrict`] on whatever the pass made of `node`.
#[derive(Debug, Clone, PartialEq)]
pub struct BaseQuery {
    /// The user's query, without the torrents a filter rule hid unless
    /// asked. Never run it on its own.
    pub node: Node,
    /// Clauses ANDed onto every query the index runs, after any edit of
    /// `node` (today: `-type:adult` while Adult is hidden).
    pub visibility: Vec<Node>,
    /// What the response tells the user about it.
    pub notices: Vec<SearchNotice>,
}

impl BaseQuery {
    /// `node` as the index runs it.
    pub fn query(&self) -> Node {
        self.restrict(self.node.clone())
    }

    /// `node` (the user's query, or a pass's edit of it) with the
    /// visibility clauses ANDed on.
    pub fn restrict(&self, node: Node) -> Node {
        // The same function `/facets` holds its lease to.
        lodestar_search::with_filters(node, &self.visibility)
    }
}

/// Whether a stored torrent's metadata was never hashed here (from
/// another indexer's database, or a remote worker's find not yet
/// re-verified), read as the index reads it
/// ([`lodestar_search::stored_verified`]): its import record, for an
/// imported row only.
pub(crate) fn is_import(
    store: &lodestar_store::Store,
    row: &lodestar_store::TorrentRow,
) -> lodestar_store::Result<bool> {
    Ok(stored_verified(store, row)? == lodestar_search::query::Verified::Imported)
}

/// A stored torrent's `verified:` value, read as the index reads it.
fn stored_verified(
    store: &lodestar_store::Store,
    row: &lodestar_store::TorrentRow,
) -> lodestar_store::Result<lodestar_search::query::Verified> {
    let record = if row.flags & lodestar_store::flags::IMPORTED != 0 {
        store.import_quality(row.id)?.map(|q| q.verification)
    } else {
        None
    };
    Ok(lodestar_search::stored_verified(
        row.flags,
        row.info_size,
        record,
    ))
}

/// Refuses a query an API key may not send (APISEC-01), with one fixed
/// answer, so the refusal tells nothing. (`sig:` by info hash is fine:
/// the index resolves the reference within the key's view,
/// X-search-key-view.)
/// - `source:` naming anything but a source whose results may be public
///   (`key_source`, §18.7), as the index writes its id
///   ([`lodestar_search::query::source_value`]). The index holds every
///   finder's id, private ones included, so `source:<private id>` would
///   list what that source found and show it's configured. An unknown id
///   gets the same answer.
///   `names` empty (the plugins couldn't be listed) refuses every one.
pub(crate) fn key_query(ast: &Node, v: Visibility, names: &PluginNames) -> ApiResult<()> {
    fn private_source(n: &Node, public: &[String]) -> bool {
        match n {
            Node::Source { any } => any.iter().any(|v| !public.contains(v)),
            Node::And { of } | Node::Or { of } => of.iter().any(|n| private_source(n, public)),
            Node::Not { of } | Node::File { of } => private_source(of, public),
            _ => false,
        }
    }
    if !v.public {
        return Ok(());
    }
    if private_source(ast, &public_sources(names)) {
        return Err(ApiError::bad_request(
            "key_source",
            "An API key can search source: by public sources only.",
        )
        .field("q"));
    }
    Ok(())
}

/// The sources whose results may be public (§18.7), as the index writes
/// their ids ([`lodestar_search::query::source_value`]): what an API key
/// may name in `source:` and count in the `source` facet. Empty when the
/// plugins couldn't be listed.
pub(crate) fn public_sources(names: &PluginNames) -> Vec<String> {
    names
        .iter()
        .filter(|(_, n)| n.public)
        .filter_map(|(id, _)| lodestar_search::query::source_value(id))
        .collect()
}

/// Whether the stored row keeps a torrent from an API key (APISEC-01),
/// whatever the index says (it may lag): private in any way
/// ([`lodestar_store::flags::PRIVACY`], §18.7), hidden by a filter rule,
/// Adult by its stored class, or unverified. A remote worker's find the
/// coordinator never hashed is private in that sense
/// (`REMOTE_UNVERIFIED` is one of the privacy bits); an import is shown.
/// Torznab's rule, which [`base_query`] applies in the index for
/// `public`.
pub(crate) fn withheld_from_key(
    store: &lodestar_store::Store,
    row: &lodestar_store::TorrentRow,
    e: Option<&Enriched>,
) -> lodestar_store::Result<bool> {
    if row.flags & lodestar_store::flags::PRIVACY != 0
        || crate::discover::withheld(row, e, false, false)
    {
        return Ok(true);
    }
    Ok(!lodestar_search::query::Verified::SHOWN.contains(&stored_verified(store, row)?))
}

/// The query every count of the index runs (search, totals, exact
/// counts, cursors and facets): `ast` without the torrents a filter rule
/// hid unless `v.hidden` (or it asks about them itself), without
/// unverified items unless it names `verified:` (§18.6: the default is
/// `verified:yes,imported`, so imports stay shown; `verified:yes,imported,no`
/// shows all three), and without Adult unless `v.adult`.
///
/// The unverified default goes on the user's part, as the hidden one
/// does: the Verified facet (SRC-17) strips it with the user's own
/// `verified:` clauses and counts both values.
///
/// Adult is left out whatever the query asks: `type:adult` or `adult:…`
/// while it's hidden matches nothing and carries the `adult_hidden`
/// notice. Adult follows the stored, effective class (`type:adult` in
/// the index), so your Is adult / Not adult corrections apply once the
/// live indexer picks them up.
///
/// Facets (B6) strip their own clauses from `node`, then run
/// `restrict(stripped)` for every pass, so `type` never counts Adult
/// while it's hidden.
///
/// **The key view** (`v.public`, APISEC-01: an API key's Search API
/// request and every Torznab request) is visibility clauses the query
/// can't widen and no facet strips: never a torrent a filter hid, an
/// unverified one, a remote worker's find the coordinator never hashed,
/// or a private or private-source one (§18.7). Imports are shown. Adult
/// follows `v.adult`, which [`Visibility::of`] turns off for a key. The
/// view is exact once the index is fully populated; each served row is
/// checked again on the stored row ([`withheld_from_key`]).
pub fn base_query(ast: &Node, v: Visibility) -> BaseQuery {
    let (hidden, adult) = (v.hidden && !v.public, v.adult);
    let node = if hidden {
        ast.clone()
    } else {
        ast.clone().without_hidden()
    }
    .without_unverified();
    let mut visibility = Vec::new();
    let mut notices = Vec::new();
    if v.public {
        for flag in ["hidden", "private", "private_source"] {
            visibility.push(Node::Flag {
                name: flag.into(),
                value: false,
            });
        }
        // Imports are shown, as Torznab shows a key, but never a remote
        // worker's find the coordinator never hashed: its own index term,
        // which fails closed (every import left out) until the index's
        // `verified` field is complete in the snapshot searched.
        visibility.push(Node::Flag {
            name: lodestar_search::REMOTE_UNVERIFIED_TERM.into(),
            value: false,
        });
        visibility.push(Node::Verified {
            any: lodestar_search::query::Verified::SHOWN.to_vec(),
        });
    }
    if !adult {
        if asks_for_adult(ast, true) {
            notices.push(SearchNotice::AdultHidden);
        }
        visibility.push(Node::Not {
            of: Box::new(Node::Tag {
                key: TagKey::Type,
                any: vec![ADULT.to_string()],
            }),
        });
    }
    if let Some(max) = v.id_at_most {
        visibility.push(Node::IdAtMost { max });
    }
    BaseQuery {
        node,
        visibility,
        notices,
    }
}

/// `type:adult`, as the index stores it.
const ADULT: &str = "adult";

/// Whether a clause that isn't negated asks for Adult (`type:adult`,
/// `adult:…`). `-type:adult` doesn't.
fn asks_for_adult(node: &Node, positive: bool) -> bool {
    match node {
        Node::Tag {
            key: TagKey::Type,
            any,
        } => positive && any.iter().any(|t| t == ADULT),
        Node::Tag {
            key: TagKey::Adult, ..
        } => positive,
        Node::And { of } | Node::Or { of } => of.iter().any(|n| asks_for_adult(n, positive)),
        Node::Not { of } => asks_for_adult(of, !positive),
        _ => false,
    }
}

/// `/parse` and `/search` take an API key with the `search` scope too
/// (APISEC-01): a key reads only, and sees what Torznab shows one
/// ([`Visibility::of`]). The index's state and the hidden count stay
/// the session's.
pub fn routes() -> Router<ApiState> {
    auth::key_or_session(
        Router::new().route("/parse", get(parse_query)).route(
            "/search",
            get(search_route)
                .post(search_post)
                .route_layer(axum::middleware::from_fn(ast_needs_post)),
        ),
        crate::keys::scope::SEARCH,
    )
    .merge(auth::protected(
        Router::new()
            .route("/search/state", get(index_state))
            .route("/search/hidden", post(hidden_count)),
    ))
}

/// What to tell the user when a natural search is refused for its size.
/// The cap counts tokens, not words (brackets and a lone `-` count as one
/// each), so this says so instead of repeating the engine's own wording.
fn natural_too_long(e: NaturalError) -> String {
    match e {
        NaturalError::TooLong => "A natural search can be at most 512 bytes long. \
             Shorten the search, or switch to the query language."
            .to_owned(),
        NaturalError::TooManyWords => "A natural search can hold at most 32 words and symbols; \
             brackets and a lone minus sign count as one each. Shorten the search, or switch \
             to the query language."
            .to_owned(),
        // `/parse` has already parsed `q` strictly, so this can't be it.
        NaturalError::Syntax => unreachable!("handled by the caller"),
    }
}

/// A query syntax error, with the span the UI highlights.
/// A refused `/…/` pattern, or a query over the regex clause cap, also
/// gives its stable reason (`regex_syntax`, `regex_too_many`, …).
fn parse_error(e: ParseError) -> ApiError {
    let err = ApiError::bad_request("query_syntax", e.message)
        .field("q")
        .span(e.start, e.end);
    match e.reason {
        Some(reason) => err.reason(reason),
        None => err,
    }
}

/// Parses a query: the AST and its canonical text, or a `query_syntax`
/// error whose `start`/`end` span the UI highlights. With
/// `natural=true`, also the query `q` means as natural phrasing
/// (`natural_too_long` past 512 bytes or 32 tokens: words and symbols,
/// where each bracket and each lone minus sign counts as one).
#[utoipa::path(
    operation_id = "parseQuery",
    get,
    path = "/parse",
    tag = "search",
    params(ParseQuery),
    responses(
        (status = 200, body = ParseResponse),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once), `bad_parameter` (`natural` isn't a boolean), `query_syntax` or `natural_too_long` (`q` is over 512 bytes or 32 tokens for `natural`). Each names the parameter at fault in `field`; `query_syntax` also gives `start` and `end`."),
    )
)]
pub(crate) async fn parse_query(
    Query(p): Query<ParseQuery>,
) -> ApiResult<axum::Json<ParseResponse>> {
    // The query bar's text: typed now (§10.12, U12), so `10GB` is 10 × 1000³
    // bytes, and `canonical` echoes it for the bar and the URL.
    let ast = parse_with(&p.q, Units::Typed).map_err(parse_error)?;
    let canonical = ast.to_query_typed();
    let natural = p
        .natural
        .then(|| natural(&p.q))
        .transpose()
        .or_else(|e| match e {
            // `q` parsed above, so it can't be this; nothing to propose.
            NaturalError::Syntax => Ok(None),
            e => Err(ApiError::bad_request("natural_too_long", natural_too_long(e)).field("q")),
        })?
        .map(|n| NaturalProposal {
            ast: n.ast,
            canonical: n.canonical,
            chips: n
                .chips
                .into_iter()
                .map(|c| NaturalChip {
                    from: CharRange {
                        end: c.from.1,
                        start: c.from.0,
                    },
                    text: c.text,
                })
                .collect(),
            text: n.text,
        });
    Ok(axum::Json(ParseResponse {
        ast,
        canonical,
        natural,
    }))
}

/// O1 (runner, 2026-11-21): any `ast` on GET or HEAD is `ast_needs_post`,
/// sent once or more, as on `/facets`. It runs before the query extractor,
/// whose repeat check would otherwise answer a repeated one first.
async fn ast_needs_post(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if post_only_param(&req, &["ast"]).is_some() {
        return ast_on_get().into_response();
    }
    next.run(req).await
}

/// The first of `names` among a non-POST request's query parameters, in
/// `names`' order, read as the query extractor reads them. POST reads its
/// body, never the URL's query; GET and HEAD (which `get()` also serves)
/// read the query. For a layer that refuses, before the extractor, what
/// only a POST body may carry (`/search`'s and `/export`'s `ast`,
/// `/export`'s `hashes`).
pub(crate) fn post_only_param(
    req: &axum::extract::Request,
    names: &[&'static str],
) -> Option<&'static str> {
    if req.method() == axum::http::Method::POST {
        return None;
    }
    let query = req.uri().query()?;
    names.iter().copied().find(|name| has_param(query, name))
}

/// `name` among `query`'s parameters, read as the extractor reads them.
fn has_param(query: &str, name: &str) -> bool {
    form_urlencoded::parse(query.as_bytes()).any(|(key, _)| key == name)
}

pub(crate) fn ast_on_get() -> ApiError {
    ApiError::bad_request("ast_needs_post", "Send an AST with POST.").field("ast")
}

/// The longest a value is echoed back in an error, in characters.
const ECHO_MAX: usize = 64;

/// A request value as an error shows it, unquoted: at most [`ECHO_MAX`]
/// characters (cut on a character boundary and marked with "…"), with
/// control and other unprintable characters escaped (`str`'s `Debug`), so
/// an error can neither grow with the request nor carry them. For a
/// `field`, which isn't quoted; a message uses [`echo`].
pub(crate) fn shown(value: &str) -> String {
    let quoted = echo(value);
    quoted[1..quoted.len() - 1].to_owned()
}

/// [`shown`], quoted, for an error message.
pub(crate) fn echo(value: &str) -> String {
    let mut cut: String = value.chars().take(ECHO_MAX).collect();
    if value.chars().nth(ECHO_MAX).is_some() {
        cut.push('…');
    }
    format!("{cut:?}")
}

/// `collapse`: `group` or `none` (the default), parsed through
/// [`CollapseMode`] so the values, this error and the schema agree.
fn collapse_param(s: Option<&str>) -> ApiResult<bool> {
    let Some(s) = s else {
        return Ok(false);
    };
    match s.parse::<CollapseMode>() {
        Ok(mode) => Ok(mode == CollapseMode::Group),
        Err(_) => {
            let values: Vec<&str> = CollapseMode::ALL.iter().map(|m| m.as_str()).collect();
            Err(ApiError::bad_request(
                "unknown_collapse",
                format!("Unknown collapse {}: use {}.", echo(s), values.join(" or ")),
            )
            .field("collapse"))
        }
    }
}

pub(crate) fn sort_param(s: Option<&str>) -> ApiResult<Sort> {
    Ok(match s.unwrap_or("relevance") {
        "relevance" => Sort::Relevance,
        "discovered" | "-discovered" => Sort::Discovered { desc: true },
        "+discovered" => Sort::Discovered { desc: false },
        "size" | "-size" => Sort::Size { desc: true },
        "+size" => Sort::Size { desc: false },
        "files" | "-files" => Sort::Files { desc: true },
        "+files" => Sort::Files { desc: false },
        "seeders" | "-seeders" => Sort::Seeders { desc: true },
        "+seeders" => Sort::Seeders { desc: false },
        "leechers" | "-leechers" => Sort::Leechers { desc: true },
        "+leechers" => Sort::Leechers { desc: false },
        "trackers" | "-trackers" => Sort::Trackers { desc: true },
        "+trackers" => Sort::Trackers { desc: false },
        "seen" | "-seen" => Sort::Seen { desc: true },
        "+seen" => Sort::Seen { desc: false },
        other => {
            return Err(ApiError::bad_request(
                "unknown_sort",
                format!(
                    "Unknown sort {}: use relevance, discovered, size, files, seeders, leechers, trackers or seen, with + or - for the order.",
                    echo(other)
                ),
            )
            .field("sort"));
        }
    })
}

/// Searches with query text. To search with an AST, POST it.
#[utoipa::path(
    operation_id = "searchGet",
    get,
    path = "/search",
    tag = "search",
    params(
        ("q" = Option<String>, Query, description = "The query text; empty browses everything."),
        ("sort" = Option<String>, Query, description = "`relevance` (the default), or `discovered`, `size`, `files`, `seeders`, `leechers`, `trackers` or `seen` with an optional `+` (ascending) or `-` (descending, the default). Never-scraped torrents sort last either way."),
        ("limit" = Option<usize>, Query, description = "Results per page: 1–200, 50 by default."),
        ("offset" = Option<usize>, Query, description = "`offset + limit` may not pass 10,000. Not with `cursor`. With `collapse=group` it counts groups, and a page that stops at its scan bound answers with a smaller `offset` (the groups actually before it): page collapsed results with `next_cursor`."),
        ("hidden" = Option<bool>, Query, description = "Include torrents a filter rule hid (§20.3)."),
        ("tz" = Option<i32>, Query, description = "The user's zone for `time:`, in minutes east of UTC (−840 to 840); 0 by default."),
        ("cursor" = Option<String>, Query, description = "The previous page's `next_cursor`; send the same `q`, `sort` and `hidden` with it. An expired one is a 410 `cursor_expired`, a tampered one a 400 `bad_cursor`."),
        ("collapse" = inline(Option<CollapseMode>), Query, description = "`group`: one row per group of versions, the best under `sort`, with `others` on each hit and `groups` counted; `none` (the default). While group data isn't ready the results come ungrouped and `collapse_unavailable` says why. Send the same value with a `cursor`."),
        ("exact" = Option<bool>, Query, description = "`1` or `true`: with `collapse=group`, count the groups exactly, up to about a million of them and within a time budget. `total` is exact without it."),
        ("explain" = Option<bool>, Query, description = "`1` or `true`: explain each hit's score (`explain` in the response). First page only, at most 100 hits."),
    ),
    responses(
        (status = 200, body = SearchResponse),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once), `bad_parameter` (a value of the wrong type), `ast_needs_post` (any `ast`; POST it), `query_syntax`, `unknown_sort`, `bad_tz`, `unknown_collapse`, `explain_collapse`, `explain_first_page`, `cursor_and_offset`, `window_too_deep` or `bad_cursor`; `key_explain` (an API key's `explain`) or `key_source` (an API key's `source:` naming no public source). Each names the parameter at fault in `field` where there is one; `query_syntax` also gives `start` and `end`, except with reason `regex_off` (a `/…/` term while the server's trigram index is off)."),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "`search_timeout` (the search ran past its 10 s budget: narrow it), `search_busy` (too many searches are running; with `Retry-After`), `search_cancelled` or `search_disabled`.", headers(("Retry-After" = u32, description = "Seconds to wait, on `search_busy`."))),
    )
)]
pub(crate) async fn search_route(
    State(s): State<ApiState>,
    access: Option<Extension<Access>>,
    gate: Option<Extension<SearchGate>>,
    client: LeaseClient,
    Query(p): Query<SearchRequest>,
) -> Result<axum::Json<SearchResponse>, SearchFailure> {
    let viewer = Viewer::of(access.as_ref().map(|a| &a.0));
    let gate = gate.map(|Extension(g)| g).unwrap_or_default();
    Ok(get_search(s, Some(viewer), gate, client, p).await?)
}

/// `GET /search` for another handler's page (Discover's Newest), whose
/// hits are the plain summary every other list embeds: no `source` or
/// `verified`.
pub(crate) async fn search_get(
    s: ApiState,
    gate: SearchGate,
    client: LeaseClient,
    p: SearchRequest,
) -> ApiResult<axum::Json<SearchResponse>> {
    get_search(s, None, gate, client, p).await
}

async fn get_search(
    s: ApiState,
    viewer: Option<Viewer>,
    gate: SearchGate,
    client: LeaseClient,
    p: SearchRequest,
) -> ApiResult<axum::Json<SearchResponse>> {
    if p.ast.is_some() {
        return Err(ast_on_get());
    }
    run_search(s, viewer, gate, client, p).await
}

/// Searches with query text or a query AST. The body also takes
/// `"explain": true` (as `GET`'s `explain`).
#[utoipa::path(
    operation_id = "searchPost",
    post,
    path = "/search",
    tag = "search",
    request_body = SearchRequest,
    responses(
        (status = 200, body = SearchResponse),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`bad_json` (not JSON), `bad_body` (the body couldn't be read), `query_syntax`, `q_and_ast`, `invalid_ast`, `unknown_sort`, `bad_tz`, `unknown_collapse`, `explain_collapse`, `explain_first_page`, `cursor_and_offset`, `window_too_deep` or `bad_cursor`. Each names the parameter at fault in `field` where there is one; `query_syntax` also gives `start` and `end`, except with reason `regex_off` (a `/…/` term while the server's trigram index is off)."),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "`search_timeout` (the search ran past its 10 s budget: narrow it), `search_busy` (too many searches are running; with `Retry-After`), `search_cancelled` or `search_disabled`.", headers(("Retry-After" = u32, description = "Seconds to wait, on `search_busy`."))),
    )
)]
pub(crate) async fn search_post(
    State(s): State<ApiState>,
    access: Option<Extension<Access>>,
    gate: Option<Extension<SearchGate>>,
    client: LeaseClient,
    headers: HeaderMap,
    Json(p): Json<SearchRequest>,
) -> Result<axum::Json<SearchResponse>, SearchFailure> {
    same_origin_json(&headers)?;
    Ok(run_search(
        s,
        Some(Viewer::of(access.as_ref().map(|a| &a.0))),
        gate.map(|Extension(g)| g).unwrap_or_default(),
        client,
        p,
    )
    .await?)
}

/// `viewer` is who the hits' provenance (`source`, `verified`) is for;
/// `None` leaves it out.
async fn run_search(
    s: ApiState,
    viewer: Option<Viewer>,
    gate: SearchGate,
    LeaseClient(client): LeaseClient,
    p: SearchRequest,
) -> ApiResult<axum::Json<SearchResponse>> {
    let Some(search) = s.index.clone() else {
        return Err(search_disabled());
    };
    let ast = request_ast(p.ast, p.q)?;
    let sort = sort_param(p.sort.as_deref())?;
    let tz = tz_param(p.tz)?;
    let explain = p.explain.unwrap_or(false);
    let collapse = collapse_param(p.collapse.as_deref())?;
    let mut limit = p.limit.unwrap_or(50).clamp(1, MAX_LIMIT);
    // An API key's view also bounds scores: one fixed answer, before any
    // other check on `explain`.
    if explain && viewer == Some(Viewer::Public) {
        return Err(
            ApiError::bad_request("key_explain", "An API key can't ask for explain.")
                .field("explain"),
        );
    }
    if explain && collapse {
        return Err(ApiError::bad_request(
            "explain_collapse",
            "Explain covers ungrouped results: send it without collapse.",
        )
        .field("explain"));
    }
    if explain {
        if p.cursor.is_some() || p.offset.is_some_and(|o| o > 0) {
            return Err(ApiError::bad_request(
                "explain_first_page",
                "Explain covers the first page only: send it without offset or cursor.",
            )
            .field("explain"));
        }
        limit = limit.min(EXPLAIN_MAX);
    }
    if p.cursor.is_some() && p.offset.is_some() {
        return Err(
            ApiError::bad_request("cursor_and_offset", "Send cursor or offset, not both.")
                .field("offset"),
        );
    }
    let offset = p.offset.unwrap_or(0);
    // `offset` is the client's: saturate rather than overflow.
    if offset.saturating_add(limit) > MAX_WINDOW {
        return Err(ApiError::bad_request(
            "window_too_deep",
            format!("Offsets past {MAX_WINDOW} aren't paged; page with next_cursor."),
        )
        .field("offset"));
    }
    let (hot, events) = (s.hot.clone(), s.events.clone());
    // Discover's Newest (no viewer) is the session's own page.
    let visibility = Visibility::of(
        viewer.unwrap_or(Viewer::Admin),
        p.hidden.unwrap_or(false),
        s.adult.shown(),
    );
    let visibility = core_gate(&s, visibility).await?;
    // Provenance only for a caller it's for: Discover Newest (no viewer)
    // neither lists the plugins nor reads the source catalogue.
    let viewer = match viewer {
        Some(v) => Some((v, torrents::plugin_names(&s).await)),
        None => None,
    };
    if let Some((_, names)) = &viewer {
        key_query(&ast, visibility, names)?;
    }
    let base = base_query(&ast, visibility);
    let shown = base.query();
    let mut notices = base.notices;
    let fingerprint = cursor_fingerprint(&ast, visibility, sort);
    let opened = p
        .cursor
        .as_deref()
        .map(|c| open_cursor(c, &fingerprint, visibility.public))
        .transpose()?;
    // A collapsed cursor continues only a collapsed request. (An
    // ungrouped one may continue `collapse=group` when group data wasn't
    // ready in its lease: checked against the lease below, which is
    // where a key's cursor says which it is.)
    if let Some(Opened::Full(c)) = opened
        && c.collapse
        && !collapse
    {
        return Err(cursor_kind(true));
    }
    let exact = p.exact.unwrap_or(false);
    let reader = s.reader.clone();
    // Axum drops this future when the client disconnects; the guard then
    // cancels the search running on the blocking pool. The gate gives it
    // a slot and its budget (SEARCH-05).
    let cancel = CancelToken::new();
    let _guard = cancel.cancel_on_drop();
    guarded(&gate, &cancel, move |cancel| {
        let started = Instant::now();
        // A search that fails while running counts in the Serve rollups as
        // failed. A bad or expired cursor isn't a failed search.
        let failed = |e: lodestar_search::Error| {
            if let Some(ev) = &events {
                ev.searched(started.elapsed(), None);
            }
            search_error(e)
        };
        // A first page comes from the result cache (§8) unless it's
        // explained, which bypasses it.
        let mut cached = None;
        // The cursor in full: a key's is read from its lease.
        let cursor = match opened {
            Some(Opened::Full(c)) => {
                let lease = search
                    .leases()
                    .get(&c.lease, client)
                    .map_err(search_error)?;
                Some((lease, c))
            }
            Some(Opened::Key(k)) => {
                let (lease, mark) = search
                    .leases()
                    .recall(&k.lease, &k.step, client)
                    .map_err(search_error)?;
                Some((lease.clone(), k.with(mark, lease.sort())))
            }
            None => None,
        };
        let (lease, start, mut served, id) = match &cursor {
            Some((lease, c)) => {
                if !lease.fits(&c.position) {
                    return Err(bad_cursor());
                }
                (
                    lease.clone(),
                    Start::After(c.position),
                    c.served,
                    Some(c.lease),
                )
            }
            // The result cache keeps ungrouped first pages only.
            None if offset == 0 && !explain && !collapse => {
                // The index serving now, once for this request; the
                // cached lease reads the snapshot the page came from.
                let spec = SearchSpec {
                    node: &shown,
                    scope: &scope_of(visibility),
                    sort,
                    limit,
                    now: unix_now(),
                    utc_offset: tz * 60,
                };
                let (got, _) = search
                    .cache()
                    .search(&search.index(), &spec, &cancel)
                    .map_err(failed)?;
                let lease = got.lease.clone();
                cached = Some(got);
                (lease, Start::Offset(0), 0, None)
            }
            None => {
                // The index serving now, once for this request; the lease
                // keeps it for the pages after.
                let lease = Lease::new_at(
                    search.index(),
                    &shown,
                    unix_now(),
                    tz * 60,
                    sort,
                    if collapse {
                        collapse::first_read(offset, limit)
                    } else {
                        FirstRead::Page { offset, limit }
                    },
                    &cancel,
                )
                .map_err(failed)?;
                (Arc::new(lease), Start::Offset(offset), offset as u64, None)
            }
        };
        // Collapse-by-group (GS-3) when asked for and the lease's
        // snapshot has group data; otherwise ungrouped, saying why.
        let unavailable = if collapse {
            collapse::available(&lease).err()
        } else {
            None
        };
        let collapsed = collapse && unavailable.is_none();
        // A collapsed cursor reads its own lease, which had group data
        // when the cursor was made, so it is always asked for and found
        // again here: only an ungrouped cursor sent with collapse=group
        // can differ. (Either way, the message names the cursor's kind.)
        if let Some((_, c)) = cursor.as_ref().filter(|(_, c)| c.collapse != collapsed) {
            return Err(cursor_kind(c.collapse));
        }
        // A collapsed search counts torrents and groups together, under
        // one budget when exact (`collapse::counts`).
        let (total, groups) = if collapsed {
            let (t, g) = collapse::counts(&lease, exact, &cancel).map_err(failed)?;
            (t, Some(g))
        } else if exact {
            (lease.exact_total(&cancel).map_err(failed)?, None)
        } else {
            (lease.total(), None)
        };
        // Each row's other versions, when collapsed.
        let mut others: Vec<u64> = Vec::new();
        let paged = match &cached {
            Some(c) => Ok((c.page.clone(), None)),
            None if explain => {
                lodestar_search::explain(&lease, limit, &cancel).map(|e| (e.page.clone(), Some(e)))
            }
            None if collapsed => collapse::page(&lease, start, limit, &cancel).map(|c| {
                others = c.rows.iter().map(|r| r.others).collect();
                // An offset page that ended at a bound passed fewer groups
                // than asked: offsets count the groups actually before.
                if let Start::Offset(_) = start {
                    served = c.skipped as u64;
                }
                let page = lodestar_search::Page {
                    hits: c.rows.into_iter().map(|r| r.hit).collect(),
                    next: c.next,
                    explain: Vec::new(),
                };
                (page, None)
            }),
            None => lease.page(start, limit, &cancel).map(|p| (p, None)),
        };
        let (page, explained) = paged.map_err(failed)?;
        // An empty first page: what removing each clause would give.
        // The search itself has succeeded: only a client that's gone
        // fails it now. Any other failure of the counts leaves them out.
        // A cached page keeps its counts beside it, for as long as it's
        // the page the cache serves.
        let recovery = if served == 0 && total.value == 0 {
            let key = recovery_key(&ast, visibility, sort, limit, tz);
            // The result cache doesn't keep a `file:(…)` page, so neither
            // do its counts.
            let kept = cached.as_ref().filter(|_| !shown.has_file_clause());
            let counted =
                recoveries().get_or(&key, kept, || recover(&lease, &ast, visibility, &cancel));
            match counted {
                Ok(r) => r,
                Err(e @ SearchError::Cancelled) => return Err(failed(e)),
                Err(_) => None,
            }
        } else {
            None
        };
        if let Some(ev) = &events {
            ev.searched(started.elapsed(), Some(total.value));
        }
        // The first screenful is what people look at: scrape it soon. A
        // key's search isn't interest, as Torznab's isn't. Nor is one for a
        // single hit: the app asks that way for a count, for a query's own
        // text and for a torrent it already knows (X-open-means-open).
        let looked_at = served == 0 && limit > 1 && !visibility.public;
        if let (Some(ev), true) = (&events, looked_at) {
            for h in page.hits.iter().take(INTEREST_TOP) {
                ev.interest(h.id as i64);
            }
        }
        // A lease is kept only when there's a next page to read from it.
        // A key's cursor holds only what its view allows: where the page
        // starts stays in the lease, under a step its cursor names.
        let next_cursor = page
            .next
            .map(|position| {
                let mark = Mark {
                    served: served + page.hits.len() as u64,
                    position,
                    collapse: collapsed,
                };
                if visibility.public {
                    // A lease evicted since this page was read (its
                    // client's cap) fails the page with `cursor_expired`,
                    // where a session's would get a cursor that expires
                    // on use: rare, and the key starts again either way.
                    let leases = search.leases();
                    let fresh = StepId(rand::rng().random());
                    let (lease_id, step) = match id {
                        Some(lease_id) => {
                            (lease_id, leases.remember(&lease_id, client, mark, fresh)?)
                        }
                        None => (
                            leases.insert_remembering(lease.clone(), client, mark, fresh),
                            fresh,
                        ),
                    };
                    return Ok(seal(
                        &KeyCursor {
                            lease: lease_id,
                            fingerprint,
                            step,
                        }
                        .to_bytes(),
                    ));
                }
                let lease_id = id.unwrap_or_else(|| search.leases().insert(lease.clone(), client));
                Ok(seal(
                    &Cursor {
                        lease: lease_id,
                        fingerprint,
                        sort: lease.sort(),
                        served: mark.served,
                        position,
                        collapse: collapsed,
                    }
                    .to_bytes(),
                ))
            })
            .transpose()
            .map_err(search_error)?;
        // Each hit's matched files (§8), for the whole page at once from
        // the lease's index, within the search's budget (SEARCH-05), before
        // the store is locked.
        let mut matched = if ast.has_file_clause() {
            let ids: Vec<u64> = page.hits.iter().map(|h| h.id).collect();
            lease
                .index()
                .matched_files_page(&ast, &ids, MATCHED_FILES, &cancel)
                .map_err(failed)?
        } else {
            Default::default()
        };
        let store = reader.lock().expect("reader lock");
        let provenance = viewer
            .map(|(v, names)| Catalogue::read(&store, &names).map(|c| (v, c)))
            .transpose()
            .map_err(internal)?;
        let mut hits: Vec<SearchHit> = Vec::with_capacity(page.hits.len());
        for (i, h) in page.hits.iter().enumerate() {
            // A torrent deleted since indexing just drops out of the page.
            if let Some(row) = store.torrent(h.id as i64).map_err(internal)? {
                let enrichment = store.enrichment(row.id).map_err(internal)?;
                // A correction to Is adult reaches the index at the next
                // commit; until then the stored class still keeps it out.
                if !visibility.adult && enrichment.as_ref().is_some_and(is_adult) {
                    continue;
                }
                if visibility.public
                    && withheld_from_key(&store, &row, enrichment.as_ref()).map_err(internal)?
                {
                    continue;
                }
                // Positions in the torrent's file list.
                let matched_files = ast
                    .has_file_clause()
                    .then(|| matched.remove(&h.id).unwrap_or_default());
                let swarm = swarm::summary(&store, hot.as_deref(), &row).map_err(internal)?;
                let mut hit = torrents::hit(&row, h.score, matched_files, swarm);
                hit.others = others.get(i).copied();
                enrich(&mut hit, enrichment);
                // An API key's view also bounds ids and scores.
                if visibility.public {
                    hit.id = None;
                    hit.score = None;
                }
                if let Some((viewer, catalogue)) = &provenance {
                    // `torrents` holds verified metadata, imports and
                    // remote workers' unverified finds, read as the index
                    // reads them (`stored_verified`, X-import-verified-no,
                    // X-remote-verified).
                    let imported = is_import(&store, &row).map_err(internal)?;
                    hit.verified = Some(!imported);
                    hit.imported = imported.then_some(true);
                    hit.source = catalogue.hit_source(&row, *viewer);
                }
                hits.push(hit);
            }
        }
        // Only the hits served: nothing the page left out is explained.
        let explain = explained.map(|e| explanation(&e, &hits));
        // A search total is the index's, corrected by the rows this page
        // had to leave out: an estimate when more matches lie past it. A
        // stopped pattern says so itself (`stopped`, never with
        // `total_approx`).
        let (stopped, stopped_after_secs) = stop_fields(&lease);
        let dropped = page.hits.len() - hits.len();
        let more = next_cursor.is_some() || (served as usize + page.hits.len()) < total.value;
        let total_value = total.value.saturating_sub(dropped);
        let total_approx = total.approx || (dropped > 0 && more && !stopped);
        let incomplete_fields =
            incomplete_fields(&ast, |f| lease.index().availability_in(f, &lease));
        if !incomplete_fields.is_empty() {
            notices.push(SearchNotice::FieldsIncomplete);
        }
        Ok(axum::Json(SearchResponse {
            // Into the bar and the URL, which read it as typed (§10.12).
            canonical: ast.to_query_typed(),
            explain,
            hits,
            limit,
            incomplete_fields,
            next_cursor,
            notices,
            offset: served as usize,
            recovery,
            stemmed: lease.stemmed(),
            took_ms: started.elapsed().as_secs_f64() * 1000.0,
            total: total_value,
            total_approx,
            stopped,
            stopped_after_secs,
            collapsed,
            collapse_unavailable: unavailable.map(|u| match u {
                Unavailable::GroupKeyNotReady => CollapseUnavailable::GroupKeyNotReady,
            }),
            groups: groups.map(|g| g.value),
            groups_approx: groups.map(|g| g.approx),
        }))
    })
    .await
    .map_err(ApiError::from)?
}

/// The fields `ast`'s clauses name that `index` can't fully answer for
/// (the population contract, `docs/decisions/2026-11-04-SB-6.md`): only
/// the user's clauses, since the visibility defaults are complete by
/// construction ([`lodestar_search::Node::population_fields`]). The
/// search asks the lease's snapshot ([`SearchIndex::availability_in`]),
/// so a later page of a lease from mid-backfill stays reported.
///
/// [`SearchIndex::availability_in`]: lodestar_search::SearchIndex::availability_in
fn incomplete_fields(
    ast: &Node,
    availability: impl Fn(&str) -> lodestar_search::Availability,
) -> Vec<UnpopulatedField> {
    ast.population_fields()
        .into_iter()
        .filter_map(|field| {
            UnpopulatedField::of(&lodestar_search::FieldAvailability {
                field: field.to_owned(),
                availability: availability(field),
            })
        })
        .collect()
}

fn search_disabled() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "search_disabled",
        "Search is turned off.",
    )
}

/// How long the hidden count may run. Past it the count is left out
/// (`null`): "N hidden · Show" is a hint beside the results, and a query
/// that is slow to count again (swarm clauses) mustn't cost the server
/// more per search than this.
pub const HIDDEN_COUNT_BUDGET: Duration = RECOVERY_BUDGET;

/// The hidden-count route's budget knob: a router layer of
/// `Extension(HiddenCountBudget(..))` replaces the default,
/// [`HIDDEN_COUNT_BUDGET`]. Production never sets it, so the route keeps
/// 20 ms: the count is a hint beside the results and mustn't cost a
/// search more than recovery's counts do. A test fixture sets a generous
/// one, so its exact counts don't depend on a loaded machine's speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HiddenCountBudget(pub Duration);

impl Default for HiddenCountBudget {
    fn default() -> Self {
        Self(HIDDEN_COUNT_BUDGET)
    }
}

/// What "N hidden · Show" says beside the results: the matches of the
/// query a filter rule hid, which `hidden=true` would add. The UI asks
/// once the first page is on screen, so the first page never waits for
/// it. Takes the search's own body (`q` or `ast`, `hidden`, `tz`; the
/// rest is ignored).
#[utoipa::path(
    operation_id = "searchHiddenCount",
    post,
    path = "/search/hidden",
    tag = "search",
    request_body = SearchRequest,
    responses(
        (status = 200, body = SearchHiddenCount),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`bad_json` (not JSON), `bad_body` (the body couldn't be read), `query_syntax`, `q_and_ast`, `invalid_ast` or `bad_tz`. Each names the parameter at fault in `field`; `query_syntax` also gives `start` and `end`, except with reason `regex_off` (a `/…/` term while the server's trigram index is off)."),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "`search_disabled`, `search_busy` (too many searches are running; with `Retry-After`) or `search_cancelled`.", headers(("Retry-After" = u32, description = "Seconds to wait, on `search_busy`."))),
    )
)]
pub(crate) async fn hidden_count(
    State(s): State<ApiState>,
    budget: Option<Extension<HiddenCountBudget>>,
    gate: Option<Extension<SearchGate>>,
    headers: HeaderMap,
    Json(p): Json<SearchRequest>,
) -> Result<axum::Json<SearchHiddenCount>, SearchFailure> {
    Ok(count_hidden_route(s, budget, gate, &headers, p).await?)
}

async fn count_hidden_route(
    s: ApiState,
    budget: Option<Extension<HiddenCountBudget>>,
    gate: Option<Extension<SearchGate>>,
    headers: &HeaderMap,
    p: SearchRequest,
) -> ApiResult<axum::Json<SearchHiddenCount>> {
    let HiddenCountBudget(budget) = budget.map(|Extension(b)| b).unwrap_or_default();
    let gate = gate.map(|Extension(g)| g).unwrap_or_default();
    same_origin_json(headers)?;
    let Some(search) = s.index.clone() else {
        return Err(search_disabled());
    };
    let ast = request_ast(p.ast, p.q)?;
    let tz = tz_param(p.tz)?;
    let visibility = Visibility::session(p.hidden.unwrap_or(false), s.adult.shown());
    let visibility = core_gate(&s, visibility).await?;
    let cancel = CancelToken::new();
    let _guard = cancel.cancel_on_drop();
    guarded(&gate, &cancel, move |cancel| {
        let hidden_total = count_hidden(
            search.index(),
            &ast,
            visibility,
            (unix_now(), tz * 60),
            budget,
            &cancel,
        )
        .map_err(search_error)?;
        Ok(axum::Json(SearchHiddenCount { hidden_total }))
    })
    .await?
}

/// The matches of `ast` a filter rule hid, as `hidden=true` would add
/// them: under `v`'s Adult visibility and the verified default, so never
/// Adult while it's hidden, nor unverified items "Show" wouldn't bring
/// back. Quarantined and dropped torrents are never in the index.
///
/// Each count reads the index serving at the time; a commit between two
/// of them can move the answer by what it added, as a search a moment
/// later would.
///
/// 0 without running the query when the index holds no hidden torrent
/// at all; `None` when there's nothing to offer (`v.hidden`, or the query
/// names `hidden` itself), past `budget` (the route's is
/// [`HiddenCountBudget`], [`HIDDEN_COUNT_BUDGET`] by default), or when
/// the count would be an estimate. `at` is the request's time and offset
/// (seconds east of UTC). A client that went away is `Cancelled`.
fn count_hidden(
    index: Arc<lodestar_search::SearchIndex>,
    ast: &Node,
    v: Visibility,
    (now, utc_offset): (i64, i32),
    budget: Duration,
    cancel: &CancelToken,
) -> Result<Option<usize>, SearchError> {
    if v.hidden || ast.mentions_flag("hidden") {
        return Ok(None);
    }
    let flag = Node::Flag {
        name: "hidden".into(),
        value: true,
    };
    let deadline = cancel.with_budget(budget);
    // A lease for `node`, as a search takes one (its stem fallback
    // included); `None` past the budget.
    let lease = |node: &Node| -> Result<Option<Lease>, SearchError> {
        match Lease::new_at(
            index.clone(),
            node,
            now,
            utc_offset,
            Sort::Relevance,
            FirstRead::Count,
            &deadline,
        ) {
            Ok(lease) => Ok(Some(lease)),
            Err(SearchError::OutOfTime) => Ok(None),
            Err(e) => Err(e),
        }
    };
    // A count stands only when it's exact and every `/…/` clause verified
    // the whole snapshot (as recovery's counts, `recovery.rs`).
    let exact = |l: &Lease| {
        Some(l.total())
            .filter(|t| !t.approx && !l.regex_stopped())
            .map(|t| t.value)
    };
    // Nothing "Show" could reveal anywhere: no need to run the query. The
    // probe is what `hidden=true` adds to a browse, under the request's
    // Adult visibility and verified default, so a fast answer tells
    // nothing about torrents the viewer may not see (filter-hidden Adult
    // while Adult is hidden).
    let probe = base_query(&flag, Visibility { hidden: true, ..v }).query();
    let Some(any) = lease(&probe)? else {
        return Ok(None);
    };
    if exact(&any) == Some(0) {
        return Ok(Some(0));
    }
    // What "Show" adds, by definition: the `hidden=true` search's total
    // less the search's own. Each lease takes its own stem fallback (§8),
    // as each search would, so a few matches that only stems find are
    // counted only where the search shown would find them.
    let shown = base_query(ast, v);
    let with_hidden = base_query(ast, Visibility { hidden: true, ..v });
    let Some(visible) = lease(&shown.query())? else {
        return Ok(None);
    };
    let Some(all) = lease(&with_hidden.query())? else {
        return Ok(None);
    };
    if let (Some(a), Some(b)) = (exact(&all), exact(&visible)) {
        return Ok(a.checked_sub(b));
    }
    // Past the exact range (100,000) neither search falls back to stems,
    // so the hidden ones alone are counted, unless that count would.
    let only_hidden = Node::And {
        of: vec![with_hidden.node.clone(), flag],
    };
    Ok(lease(&with_hidden.restrict(only_hidden))?
        .filter(|l| !l.stemmed())
        .and_then(|l| exact(&l)))
}

/// Zero-result recovery for `ast` on `lease`'s snapshot: each removable
/// top-level clause with the total of the query without it, or `None`
/// when the query has fewer than two clauses.
///
/// Each count runs [`base_query`] of the reduced query under the
/// request's own visibility, so it's exactly what `/search` would show
/// for it: Adult stays out while hidden whatever is removed (the
/// visibility clause isn't the user's to remove), and filter-hidden
/// torrents stay out unless `hidden=true` or the reduced query still asks
/// about them itself, which the full query then did too. Quarantined and
/// dropped torrents aren't in the index at all (§20.3).
fn recover(
    lease: &Lease,
    ast: &Node,
    v: Visibility,
    cancel: &CancelToken,
) -> Result<Option<SearchRecovery>, SearchError> {
    let removals = recovery::removals(ast);
    if removals.is_empty() {
        return Ok(None);
    }
    let queries: Vec<Node> = removals
        .iter()
        .map(|(_, without)| base_query(without, v).query())
        .collect();
    let totals = recovery::totals_on(lease, &queries, cancel, RECOVERY_BUDGET)?;
    let top = recovery::top_level(ast);
    let skipped = top.len() - removals.len();
    let mut clauses: Vec<ClauseRemoval> = removals
        .into_iter()
        .zip(totals)
        .map(|((index, without), total)| ClauseRemoval {
            index,
            clause: top[index].to_query_typed(),
            canonical: without.to_query_typed(),
            without,
            total: total.map(|t| t.value),
            total_approx: total.is_some_and(|t| t.approx),
        })
        .collect();
    // Counted filters first; shown in query order.
    clauses.sort_by_key(|c| c.index);
    Ok(Some(SearchRecovery { clauses, skipped }))
}

/// Recoveries kept, at most: past it, those of retired pages are dropped,
/// then all.
const RECOVERY_ENTRIES: usize = 1024;

/// Zero-result recoveries of cached first pages, so a repeated empty
/// search doesn't count its clauses again (up to [`RECOVERY_BUDGET`]).
///
/// Keyed by the cursor [`fingerprint`] of the user's query and visibility,
/// and kept only while the result cache serves the very same page entry
/// (`T`, a [`CachedSearch`]): its key holds everything the counts depend
/// on (the snapshot's generation, visibility scope, `now` and time zone),
/// and the counts ran on its lease. So it's invalidated as that entry is:
/// any commit, a ttl or an eviction gives a new entry, and the stale
/// counts are never read. The weak reference keeps the old entry's
/// allocation, so a new one can't take its address.
///
/// A recovery a deadline cut short (a clause without `total`) isn't
/// kept: a repeat tries again, as without the cache. Neither is one for
/// a search the result cache doesn't keep (`file:(…)`) or bypasses
/// (`explain`): no page is passed for those.
///
/// [`CachedSearch`]: lodestar_search::CachedSearch
struct RecoveryCache<T> {
    entries: std::sync::Mutex<std::collections::HashMap<[u8; 8], Recovered<T>>>,
}

struct Recovered<T> {
    page: std::sync::Weak<T>,
    recovery: SearchRecovery,
}

impl<T> RecoveryCache<T> {
    fn new() -> RecoveryCache<T> {
        RecoveryCache {
            entries: std::sync::Mutex::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<[u8; 8], Recovered<T>>> {
        // Every operation is one map update: a panic leaves it consistent.
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The recovery kept for `key` on `page`, else `count`'s, kept when
    /// complete. The lock isn't held while counting.
    fn get_or<E>(
        &self,
        key: &[u8; 8],
        page: Option<&Arc<T>>,
        count: impl FnOnce() -> Result<Option<SearchRecovery>, E>,
    ) -> Result<Option<SearchRecovery>, E> {
        let Some(page) = page else {
            return count();
        };
        let kept = self
            .lock()
            .get(key)
            .filter(|r| std::ptr::eq(r.page.as_ptr(), Arc::as_ptr(page)))
            .map(|r| r.recovery.clone());
        if let Some(r) = kept {
            return Ok(Some(r));
        }
        let counted = count()?;
        if let Some(r) = &counted
            && r.clauses.iter().all(|c| c.total.is_some())
        {
            let mut entries = self.lock();
            if entries.len() >= RECOVERY_ENTRIES && !entries.contains_key(key) {
                entries.retain(|_, r| r.page.strong_count() > 0);
                if entries.len() >= RECOVERY_ENTRIES {
                    entries.clear();
                }
            }
            entries.insert(
                *key,
                Recovered {
                    page: Arc::downgrade(page),
                    recovery: r.clone(),
                },
            );
        }
        Ok(counted)
    }
}

fn recoveries() -> &'static RecoveryCache<lodestar_search::CachedSearch> {
    static CACHE: OnceLock<RecoveryCache<lodestar_search::CachedSearch>> = OnceLock::new();
    CACHE.get_or_init(RecoveryCache::new)
}

/// Below this many searchable torrents the search page shows its
/// full-page cold start (§10.19, `searching_crawling`).
pub const COLD_START_BELOW: u64 = 1_000;
/// Below this many, the "still growing" banner (decision S-search-2a).
pub const GROWING_BELOW: u64 = 1_000_000;
/// Whole UTC hours `growth_per_hour` looks back over.
const GROWTH_HOURS: i64 = 24;

/// The index's size, growth and rebuild: what the search page's "Cold
/// start" and "Index rebuilding" states show (§10.4). The thresholds are
/// the server's, so the UI only reads the flags.
#[utoipa::path(
    operation_id = "searchIndexState",
    get,
    path = "/search/state",
    tag = "search",
    responses((status = 200, body = SearchIndexState))
)]
pub(crate) async fn index_state(
    State(s): State<ApiState>,
) -> ApiResult<axum::Json<SearchIndexState>> {
    let Some(search) = s.index.clone() else {
        return Err(search_disabled());
    };
    let reader = s.reader.clone();
    let stored = s.ops.as_ref().and_then(|o| o.stored_torrents());
    tokio::task::spawn_blocking(move || {
        let now = unix_now();
        let index = search.index();
        let searchable = index.num_docs();
        let (growth, max_id, gate) = {
            let store = reader.lock().expect("reader lock");
            // `max_id` is one seek of the rowid b-tree, never a count, and
            // the gate is one more and a few settings by key.
            (
                growth(&store, now).map_err(internal)?,
                store.max_id().map_err(internal)?,
                store.core_gate_progress().map_err(internal)?,
            )
        };
        let progress = search.progress();
        // Only this build's index with its own live indexer catches up: a
        // fixed index has none, and an older one serving while a rebuild
        // runs (or after one failed) may have none either, its counters
        // standing still. The rebuild's own state covers those.
        let watermark = search
            .stats()
            .filter(|_| progress.is_none())
            .map(|st| st.watermark.load(std::sync::atomic::Ordering::Relaxed));
        let catching_up = catch_up_of(searchable, max_id, watermark, stored);
        Ok(axum::Json(SearchIndexState {
            core_gate: gate.map(|g| {
                let g = crate::insights::core_gate_progress(&g);
                SearchCoreGate {
                    phase: g.phase,
                    progress: g.progress,
                }
            }),
            ..state_of(
                searchable,
                growth,
                progress,
                catching_up,
                index.missing_fields(),
                &index.unpopulated(),
                now,
            )
        }))
    })
    .await
    .map_err(internal)?
}

/// Whether the index trails the store by more than one live commit
/// (`LiveConfig`'s `commit_docs`, so no new threshold): right after a
/// reindex or on a new install (the index starts empty and fills live),
/// or while a backlog stored with the server stopped is indexed. A live
/// indexer in step with the crawl is never that far behind for long.
///
/// How far behind is the store's highest id (`max_id`) less the live
/// indexer's watermark; `None` without a live indexer of this build's
/// index. Ids are shared with unverified items, so that can overstate the
/// backlog; the store's kept count (`stored`), when known, has to agree.
/// Before that count lands, `searchable + behind` stands in as the total:
/// an upper bound (deleted ids count too), sent as approximate.
fn catch_up_of(
    searchable: u64,
    max_id: i64,
    watermark: Option<i64>,
    stored: Option<u64>,
) -> Option<IndexCatchUp> {
    let slack = lodestar_search::LiveConfig::default().commit_docs as u64;
    let behind = u64::try_from(max_id.saturating_sub(watermark?)).unwrap_or(0);
    if behind <= slack {
        return None;
    }
    let total = stored
        .unwrap_or_else(|| searchable.saturating_add(behind))
        .max(searchable);
    (total - searchable > slack).then_some(IndexCatchUp {
        searchable,
        total,
        total_approx: stored.is_none(),
    })
}

/// The response, from what was read. While the index is catching up, the
/// loading banner stands in for the cold-start page and the growing
/// banner: they'd say the crawl is still young when the index is just
/// filling from the store.
fn state_of(
    searchable: u64,
    (growth_per_hour, growth_hours): (Option<f64>, f64),
    progress: Option<RebuildProgress>,
    catching_up: Option<IndexCatchUp>,
    missing: &[String],
    unpopulated: &[lodestar_search::FieldAvailability],
    now: i64,
) -> SearchIndexState {
    let rebuild = progress.map(|p| {
        use lodestar_search::RebuildPhase as P;
        IndexRebuild {
            done: p.done,
            error: p.error,
            from: p.from.to_string(),
            phase: match p.phase {
                P::Building => RebuildPhase::Building,
                P::Finishing => RebuildPhase::Finishing,
                P::Swapping => RebuildPhase::Swapping,
                P::Failed => RebuildPhase::Failed,
            },
            started_at: p.started_at,
            to: p.to.to_string(),
            total: p.total,
            unavailable: p.unavailable,
        }
    });
    let filling = catching_up.is_some();
    SearchIndexState {
        catching_up,
        cold_start: searchable < COLD_START_BELOW && !filling,
        core_gate: None,
        growing: searchable < GROWING_BELOW && !filling,
        growth_hours,
        growth_per_hour,
        rebuild,
        searchable_torrents: searchable,
        unavailable: missing.to_vec(),
        unpopulated: unpopulated
            .iter()
            .filter_map(UnpopulatedField::of)
            .collect(),
        updated_at: now,
    }
}

/// Torrents the crawl made searchable per hour over the last
/// [`GROWTH_HOURS`] whole UTC hours, as Insights' Index trend counts them:
/// `NEWLY_SEARCHABLE` rows with key 0 (imports, key 1, are left out, so
/// a bitmagnet import isn't growth) in hours the index was measured
/// (`COVERAGE` seconds on its index dim), over that measured time; and
/// the time in hours. Nothing measured is `None`, not 0.
fn growth(store: &Store, now: i64) -> lodestar_store::Result<(Option<f64>, f64)> {
    let to = now.div_euclid(3600);
    let from = to - GROWTH_HOURS;
    store.read_snapshot(|st| {
        let mut measured = std::collections::BTreeMap::new();
        for c in st.rollup_sums(metric::COVERAGE, from, to, RollupBy::HourDim)? {
            if c.dim == metric::COVERAGE_INDEX && c.value > 0 {
                *measured.entry(c.hour).or_insert(0) += c.value;
            }
        }
        let newly: i64 = st
            .rollup_sums(metric::NEWLY_SEARCHABLE, from, to, RollupBy::HourKey)?
            .iter()
            .filter(|c| c.key == 0 && measured.contains_key(&c.hour))
            .map(|c| c.value)
            .sum();
        let seconds: i64 = measured.values().map(|v: &i64| (*v).min(3600)).sum();
        let hours = seconds as f64 / 3600.0;
        Ok(((seconds > 0).then(|| newly as f64 / hours), hours))
    })
}

/// A request's `tz`, minutes east of UTC (0 when absent). `/facets`
/// takes it too, so `time:` counts the hours `/search` returns.
pub(crate) fn tz_param(tz: Option<i32>) -> ApiResult<i32> {
    let tz = tz.unwrap_or(0);
    if !TZ_RANGE.contains(&tz) {
        return Err(ApiError::bad_request(
            "bad_tz",
            "tz is minutes east of UTC, from -840 to 840.",
        )
        .field("tz"));
    }
    Ok(tz)
}

/// What a search may see besides its query, for the result cache's key:
/// requests that may see different torrents never share an entry.
pub(crate) fn scope_of(v: Visibility) -> String {
    format!("hidden={},adult={},public={}", v.hidden, v.adult, v.public)
}

/// The `explain` block for the hits served, in their order.
fn explanation(e: &Explanation, served: &[SearchHit]) -> SearchExplain {
    let by_id: std::collections::HashMap<u64, &lodestar_search::Explained> =
        e.hits.iter().map(|h| (h.id, h)).collect();
    let hits = served
        .iter()
        .filter_map(|h| by_id.get(&(h.id? as u64)))
        .map(|x| ExplainHit {
            id: x.id as i64,
            phase1: x.parts.map(|p| f64::from(p.phase1)),
            phase2: x.parts.map(|p| ExplainPhase2 {
                exact_name: None,
                file_cap: None,
                name: f64::from(p.name),
                phrase: None,
                title: f64::from(p.title),
            }),
            priors: ExplainPriors {
                freshness: x.priors.map(|p| f64::from(p.freshness)),
                junk: x.priors.map(|p| f64::from(p.junk)),
                seeders: x.priors.map(|p| f64::from(p.seeders)),
                swarm_consistency: x.priors.map(|p| f64::from(p.swarm_consistency)),
                trackers: x.priors.map(|p| f64::from(p.trackers)),
            },
            score: f64::from(x.score),
        })
        .collect();
    let ranked_by = match e.sort {
        Sort::Relevance => "relevance",
        Sort::Discovered { .. } => "discovered",
        Sort::Size { .. } => "size",
        Sort::Files { .. } => "files",
        Sort::Seeders { .. } => "seeders",
        Sort::Leechers { .. } => "leechers",
        Sort::Trackers { .. } => "trackers",
        Sort::Seen { .. } => "seen",
    };
    SearchExplain {
        hits,
        ranked_by: ranked_by.into(),
        two_phase: e.two_phase,
        weights: ExplainWeights {
            name: f64::from(WEIGHTS.name),
            path: f64::from(WEIGHTS.path),
            rerank_window: WEIGHTS.rerank_window,
            stem_score: f64::from(WEIGHTS.stem_score),
            title: f64::from(WEIGHTS.title),
        },
    }
}

/// A request's query: from `q`, or an `ast` the parser could have
/// produced. `/facets` reads its query with this and runs it through
/// [`base_query`] too, so it counts exactly what `/search` returns.
///
/// `q` is text the user types now, read with [`Units::Typed`] (§10.12,
/// U12): the query bar, a typed facet value, `/search?q=`. `/facets`,
/// `/export`, live search and alerts read through here, so they
/// all read the same set as `/search`. Stored text never comes through
/// here: filter rules read with [`parse`] ([`Units::Stored`]).
pub(crate) fn request_ast(ast: Option<Node>, q: Option<String>) -> ApiResult<Node> {
    let ast = match (ast, q) {
        (Some(ast), None) => {
            // An AST from a client must be one the parser could produce.
            let text = ast.to_query();
            match parse(&text) {
                Ok(again) if again == ast => ast,
                // Over the regex clause cap: the same error as typed.
                Err(e) if e.reason == Some(lodestar_search::REGEX_TOO_MANY) => {
                    return Err(parse_error(e).field("ast"));
                }
                _ => {
                    return Err(ApiError::bad_request(
                        "invalid_ast",
                        "That query AST isn't one the parser can produce.",
                    )
                    .field("ast"));
                }
            }
        }
        (None, q) => parse_with(q.as_deref().unwrap_or(""), Units::Typed).map_err(parse_error)?,
        (Some(_), Some(_)) => {
            return Err(ApiError::bad_request(
                "q_and_ast",
                "Send q or ast, not both.",
            ));
        }
    };
    Ok(ast)
}

/// The reason a `/…/` term is refused while the trigram index is off.
const REGEX_OFF: &str = "regex_off";
const REGEX_OFF_MESSAGE: &str = "Searching with a /…/ pattern is off on this server. An admin \
     can turn on Trigram index in the Search settings, then restart Lodestar.";

pub(crate) fn search_error(e: SearchError) -> ApiError {
    match e {
        SearchError::LeaseExpired => ApiError::new(
            StatusCode::GONE,
            "cursor_expired",
            "These results changed or expired; reload the search.",
        )
        .field("cursor"),
        // Past the search's budget (SEARCH-05).
        SearchError::OutOfTime => search_timeout(),
        // Only a client that's gone sees it.
        SearchError::Cancelled => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "search_cancelled",
            "The search was cancelled.",
        ),
        // `search.trigram` off (X-trigram-switch): a refused `/…/` term,
        // with its stable reason as the parser's refusals give theirs.
        SearchError::RegexOff => ApiError::bad_request("query_syntax", REGEX_OFF_MESSAGE)
            .field("q")
            .reason(REGEX_OFF),
        e => internal(e),
    }
}

/// A cursor sent with the other kind of request: a collapsed one
/// without `collapse=group`, or an ungrouped one with it. Still
/// `bad_cursor`, which the UI answers by starting again.
fn cursor_kind(collapsed: bool) -> ApiError {
    let message = if collapsed {
        "That cursor belongs to a collapsed search: send collapse=group with it, or start the \
         search again."
    } else {
        "That cursor belongs to an ungrouped search: send it without collapse=group, or start \
         the search again."
    };
    ApiError::bad_request("bad_cursor", message).field("cursor")
}

fn bad_cursor() -> ApiError {
    ApiError::bad_request(
        "bad_cursor",
        "That cursor isn't one this server gave out; start the search again.",
    )
    .field("cursor")
}

/// The search a cursor continues: the query as run, what it may show
/// (hidden torrents, Adult) and the sort. A cursor from before "Show
/// adult content" changed is refused rather than reading its old
/// snapshot.
/// A cursor's [`fingerprint`] for the user's `ast` under `v`, without
/// the core gate's bound ([`core_gate`]): a cursor stays good as the
/// bound moves, and each page's torrents are served through
/// `Store::serves`.
pub(crate) fn cursor_fingerprint(ast: &Node, v: Visibility, sort: Sort) -> [u8; 8] {
    let v = Visibility {
        id_at_most: None,
        ..v
    };
    fingerprint(&base_query(ast, v).query(), v, sort)
}

pub(crate) fn fingerprint(shown: &Node, v: Visibility, sort: Sort) -> [u8; 8] {
    let mut h = Sha256::new();
    h.update(b"lodestar-search-v2|");
    h.update(format!("{shown:?}|{v:?}|{sort:?}").as_bytes());
    let d = h.finalize();
    let mut out = [0; 8];
    out.copy_from_slice(&d[..8]);
    out
}

/// A kept recovery's key: the query's [`fingerprint`], plus what else
/// picks the result-cache entry it's kept beside: the page size, and the
/// zone when the query has a `time:` clause. Without them, two live pages
/// that differ only there would take turns overwriting one slot, and
/// every alternate request would count again (correct, but wasted).
fn recovery_key(ast: &Node, v: Visibility, sort: Sort, limit: usize, tz: i32) -> [u8; 8] {
    let mut h = Sha256::new();
    h.update(b"lodestar-recovery-v1|");
    h.update(fingerprint(ast, v, sort));
    h.update((limit as u64).to_le_bytes());
    if ast.has_time_of_day() {
        h.update(tz.to_le_bytes());
    }
    let d = h.finalize();
    let mut out = [0; 8];
    out.copy_from_slice(&d[..8]);
    out
}

/// Who holds a lease (leases are capped per client, regex work is shared
/// out per client, and another client's cursor reads as expired). Only a
/// verified identity names a client: a signed-in session, an API key or
/// feed token, or the trusted proxy's user; anyone else is their address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LeaseClient(pub u64);

impl FromRequestParts<ApiState> for LeaseClient {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, s: &ApiState) -> Result<Self, Self::Rejection> {
        let peer = peer_ip(&parts.extensions);
        let access = parts.extensions.get::<Access>();
        Ok(lease_client(&s.auth, peer, access, &parts.headers))
    }
}

/// [`LeaseClient`] for a request from TCP peer `peer`, in order: the
/// session it carries, the API key or feed token the guard
/// let through, the user a trusted proxy signs in, and the client's
/// address. Each kind hashes under its own tag, so they never collide.
pub(crate) fn lease_client(
    auth: &auth::Auth,
    peer: IpAddr,
    access: Option<&Access>,
    headers: &HeaderMap,
) -> LeaseClient {
    let key = |tag: &[u8], id: &[u8]| {
        let mut h = Sha256::new();
        h.update(b"lodestar-lease-client-v1|");
        h.update(tag);
        h.update(b"|");
        h.update(id);
        let d = h.finalize();
        LeaseClient(u64::from_le_bytes(d[..8].try_into().expect("8 bytes")))
    };
    if let Some(id) = auth::session_id(auth, headers) {
        return key(b"session", id.as_bytes());
    }
    match access {
        Some(Access::Key { id, .. }) => return key(b"key", &id.to_le_bytes()),
        Some(Access::Feed { id, .. }) => return key(b"feed", &id.to_le_bytes()),
        Some(Access::Session) | None => {}
    }
    if let Some(user) = auth.proxy_user(peer, headers) {
        return key(b"proxy", user.as_bytes());
    }
    let ip = match auth.client_ip(peer, headers) {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    };
    key(b"ip", &ip)
}

/// This process's cursor keys. Leases live in memory, so a cursor from
/// another process (a restart) names none: its epoch says so, and it
/// reads as expired rather than forged.
struct CursorKeys {
    epoch: [u8; 4],
    mac: [u8; 32],
}

fn cursor_keys() -> &'static CursorKeys {
    static KEYS: OnceLock<CursorKeys> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut rng = rand::rng();
        CursorKeys {
            epoch: rng.random(),
            mac: rng.random(),
        }
    })
}

/// Bytes of HMAC-SHA-256 kept in a cursor.
const TAG: usize = 16;
/// Cursors are at most this long (§9 contract: ≤ 256).
const MAX_CURSOR: usize = 256;

fn cursor_mac(body: &[u8]) -> Hmac<Sha256> {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(&cursor_keys().mac).expect("any key length");
    mac.update(b"lodestar-cursor-v1|");
    mac.update(body);
    mac
}

/// `epoch ‖ cursor ‖ tag`, in lowercase hex: URL-safe, at most 162
/// characters.
fn seal(cursor: &[u8]) -> String {
    let mut body = cursor_keys().epoch.to_vec();
    body.extend_from_slice(cursor);
    let tag = cursor_mac(&body).finalize().into_bytes();
    body.extend_from_slice(&tag[..TAG]);
    body.iter().map(|b| format!("{b:02x}")).collect()
}

/// An opened cursor: a session's in full, or a key's, whose position
/// its lease keeps.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Opened {
    Full(Cursor),
    Key(KeyCursor),
}

/// Checks a cursor's form, epoch, tag, its kind for the view (`public`:
/// an API key's, which reads only a [`KeyCursor`]; anyone else's only a
/// full [`Cursor`]) and its search, in that order.
pub(crate) fn open_cursor(text: &str, fingerprint: &[u8; 8], public: bool) -> ApiResult<Opened> {
    if text.len() > MAX_CURSOR || !text.len().is_multiple_of(2) {
        return Err(bad_cursor());
    }
    let bytes: Option<Vec<u8>> = (0..text.len())
        .step_by(2)
        .map(|i| {
            let pair = text.get(i..i + 2)?;
            // Lowercase only, as `seal` writes it.
            if !pair
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return None;
            }
            u8::from_str_radix(pair, 16).ok()
        })
        .collect();
    let Some(bytes) = bytes.filter(|b| b.len() > 4 + TAG) else {
        return Err(bad_cursor());
    };
    let (body, tag) = bytes.split_at(bytes.len() - TAG);
    if body[..4] != cursor_keys().epoch {
        return Err(search_error(SearchError::LeaseExpired));
    }
    cursor_mac(body)
        .verify_truncated_left(tag)
        .map_err(|_| bad_cursor())?;
    let body = &body[4..];
    let (cursor, made_for) = if public {
        let k = KeyCursor::from_bytes(body).ok_or_else(bad_cursor)?;
        (Opened::Key(k), k.fingerprint)
    } else {
        let c = Cursor::from_bytes(body).ok_or_else(bad_cursor)?;
        (Opened::Full(c), c.fingerprint)
    };
    if made_for != *fingerprint {
        return Err(ApiError::bad_request(
            "bad_cursor",
            "That cursor belongs to another search: send the same q, sort and hidden with it. \
             If Show adult content changed since, start the search again.",
        )
        .field("cursor"));
    }
    Ok(cursor)
}

/// The §10.18 colour groups in the composition bar's order, and the
/// categories each holds.
const GROUPS: [(&str, &[Category]); 7] = [
    ("video", &[Category::Video]),
    ("audio", &[Category::Audio]),
    ("images", &[Category::Image]),
    (
        "documents",
        &[Category::Document, Category::Ebook, Category::Subtitle],
    ),
    ("archives", &[Category::Archive, Category::Disc]),
    ("software", &[Category::Software]),
    ("other", &[Category::Other]),
];

/// `Composition::pct_bytes`'s rounding: any non-zero share is at least
/// 1, and only a complete one is 100.
fn percent(part: u64, total: u64) -> u8 {
    if part == 0 || total == 0 {
        return 0;
    }
    if part >= total {
        return 100;
    }
    ((u128::from(part) * 100 / u128::from(total)) as u8).clamp(1, 99)
}

fn shares(c: &Composition) -> Vec<CompositionShare> {
    let (all_bytes, all_files) = (c.total_bytes(), u64::from(c.total_count()));
    GROUPS
        .iter()
        .filter_map(|(group, cats)| {
            let (files, bytes) = cats.iter().fold((0u32, 0u64), |(f, b), cat| {
                let s = c.get(*cat);
                (f.saturating_add(s.count), b.saturating_add(s.bytes))
            });
            (files > 0).then(|| CompositionShare {
                bytes,
                files,
                group: (*group).to_string(),
                pct_bytes: percent(bytes, all_bytes),
                pct_files: percent(u64::from(files), all_files),
            })
        })
        .collect()
}

/// Whether a stored classification is Adult (its effective class, your
/// correction included).
pub(crate) fn is_adult(e: &Enriched) -> bool {
    e.content_type == lodestar_classify::ContentType::Adult.code()
}

/// Fills a hit's classification fields (`docs/metrics.md` §7.1) from the
/// stored enrichment. Without one, or with a record this build can't
/// read, they stay null or empty.
pub(crate) fn enrich(hit: &mut SearchHit, e: Option<Enriched>) {
    let Some(e) = e else {
        return;
    };
    if let Ok(r) = Record::decode(&e.data) {
        hit.title = r.release("title").map(str::to_string);
        // The stored form is the one the `res:` tag indexes. Only a value
        // the schema lists is sent: a record written by another parser
        // version (a rollback, a newer build's snapshot) may hold one this
        // build doesn't know, and that reads as none.
        hit.resolution = r
            .release("res")
            .and_then(|v| Resolution::ALL.iter().find(|x| x.as_str() == v))
            .map(|x| x.as_str().to_string());
        hit.resolved_via = r.resolved.map(|v| v.as_str().to_string());
        hit.content_type = Some(r.content_type.as_str().to_string());
        hit.adult_kind = r.adult_kind.map(|k| k.as_str().to_string());
        hit.junk_score = Some(r.junk.score);
        hit.junk_reasons = r
            .junk
            .reasons
            .iter()
            .map(|k| k.as_str().to_string())
            .collect();
    }
    if let Ok(c) = Composition::decode(&e.comp) {
        hit.composition = shares(&c);
    }
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `SearchResponse::stopped` and `stopped_after_secs`: whether a `/…/`
/// term of the lease ran out of its time budget, and that budget in
/// seconds when it did. A lease stays stopped on every page (RX-1), so
/// the flag holds for the whole search.
fn stop_fields(lease: &Lease) -> (bool, Option<u64>) {
    let stopped = lease.regex_stopped();
    let secs = lodestar_search::regex_verify::VERIFY_BUDGET.as_secs();
    (stopped, stopped.then_some(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each view opens only its own form of cursor, even under a valid
    /// seal and the right fingerprint: a key only a [`KeyCursor`], anyone
    /// else only a full [`Cursor`].
    #[test]
    fn each_view_opens_only_its_own_form_of_cursor() {
        let fingerprint = [4; 8];
        let full = Cursor {
            lease: lodestar_search::LeaseId([1; 16]),
            fingerprint,
            sort: Sort::Relevance,
            served: 1,
            position: lodestar_search::Position::Window {
                start: None,
                last: None,
            },
            collapse: false,
        };
        let key = KeyCursor {
            lease: lodestar_search::LeaseId([1; 16]),
            fingerprint,
            step: StepId([2; 16]),
        };
        let (full, key) = (seal(&full.to_bytes()), seal(&key.to_bytes()));
        assert!(matches!(
            open_cursor(&full, &fingerprint, false),
            Ok(Opened::Full(_))
        ));
        assert!(matches!(
            open_cursor(&key, &fingerprint, true),
            Ok(Opened::Key(_))
        ));
        for (text, public) in [(&full, true), (&key, false)] {
            let e = open_cursor(text, &fingerprint, public).unwrap_err();
            assert_eq!(e.code(), "bad_cursor", "public: {public}");
        }
        // And another search's is refused in either form.
        for (text, public) in [(&full, false), (&key, true)] {
            let e = open_cursor(text, &[5; 8], public).unwrap_err();
            assert_eq!(e.code(), "bad_cursor", "public: {public}");
        }
    }

    /// The slot is the blocking search's: a request that goes away
    /// cancels it, but the slot frees only once the search returns.
    #[tokio::test]
    async fn a_slot_is_held_until_its_search_returns() {
        let gate = SearchGate::new(Duration::from_secs(10), Duration::from_millis(10), 1);
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        let (started, running) = tokio::sync::oneshot::channel::<()>();
        let (g, cancel) = (gate.clone(), CancelToken::new());
        let request = tokio::spawn(async move {
            guarded(&g, &cancel, move |_| {
                started.send(()).unwrap();
                // Parked until the test lets it go (a deadline, never a sleep).
                let _ = finished.recv_timeout(Duration::from_secs(10));
            })
            .await
        });
        tokio::time::timeout(Duration::from_secs(10), running)
            .await
            .expect("the search started")
            .unwrap();
        // The client goes away: its future is dropped.
        request.abort();
        let _ = request.await;
        assert_eq!(gate.free(), 0, "the search still running holds its slot");
        let next = guarded(&gate, &CancelToken::new(), |_| ()).await;
        assert!(matches!(next, Err(Unguarded::Busy)), "{next:?}");
        finish.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while gate.free() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the slot frees once the search returns");
        assert!(guarded(&gate, &CancelToken::new(), |_| ()).await.is_ok());
    }
    use crate::extract::{field_names, repeated_param};

    /// A fifth `/…/` clause is a `query_syntax` error at its span, with
    /// the stable reason and a message that says what to do (RX-1).
    #[test]
    fn too_many_regexes_give_their_reason() {
        let q = "/a/ /b/ /c/ /d/ /e/";
        let e = request_ast(None, Some(q.to_owned())).unwrap_err();
        let body = e.body();
        let err = &body["error"];
        assert_eq!(err["code"], "query_syntax");
        assert_eq!(err["reason"], "regex_too_many");
        assert_eq!(
            (err["start"].as_u64(), err["end"].as_u64()),
            (Some(16), Some(19))
        );
        assert_eq!(err["message"], "Use at most 4 /regex/ terms in one search.");
        // A refused pattern gives its own.
        let e = request_ast(None, Some("/a(b/".to_owned())).unwrap_err();
        assert_eq!(e.body()["error"]["reason"], "regex_syntax");
        // So does an AST over the cap.
        let ast = Node::And {
            of: (0..5)
                .map(|i| Node::Regex {
                    pattern: format!("a{i}"),
                })
                .collect(),
        };
        let e = request_ast(Some(ast), None).unwrap_err();
        let body = e.body();
        assert_eq!(body["error"]["reason"], "regex_too_many");
        assert_eq!(body["error"]["field"], "ast");
    }

    #[test]
    fn search_params_are_the_request_fields() {
        // The names the query extractor checks for repeats are serde's own
        // list for the struct: the same as the fields it serializes, `ast`
        // included (the ast_needs_post layer answers `ast` on GET first).
        let fields = serde_json::to_value(SearchRequest::default()).unwrap();
        let mut fields: Vec<&str> = fields
            .as_object()
            .unwrap()
            .keys()
            .map(|k| k.as_str())
            .collect();
        fields.sort_unstable();
        let mut params = field_names::<SearchRequest>().to_vec();
        params.sort_unstable();
        assert_eq!(fields, params);
        assert!(params.contains(&"ast"));
    }

    #[test]
    fn repeated_names_the_first_parameter_sent_twice() {
        let known = field_names::<SearchRequest>();
        let r = |q: &str| repeated_param(q, |key| known.contains(&key));
        assert_eq!(r("q=a&sort=size"), None);
        assert_eq!(r("q=a&sort=size&sort=-size").as_deref(), Some("sort"));
        assert_eq!(r("tz=1&q=a&tz=2&q=b").as_deref(), Some("tz"));
        // Percent-encoded names count; unknown names are left alone.
        assert_eq!(
            r("c%6Fllapse=group&collapse=none").as_deref(),
            Some("collapse")
        );
        assert_eq!(r("x=1&x=2"), None);
        // No `=`, or an empty value, is still the parameter, sent twice.
        assert_eq!(r("sort&sort").as_deref(), Some("sort"));
        assert_eq!(r("sort=&sort=x").as_deref(), Some("sort"));
        // `+` is a space, as the extractor reads it: `so rt` is no
        // parameter, and `sort+` isn't `sort`.
        assert_eq!(r("so+rt=a&so+rt=b"), None);
        assert_eq!(r("sort+=a&sort=b"), None);
    }

    #[test]
    fn echo_cuts_at_exactly_64_characters() {
        let x = |n: usize| "x".repeat(n);
        // 64 characters echo whole; 65 are cut to 64 and marked.
        assert_eq!(echo(&x(64)), format!("\"{}\"", x(64)));
        assert_eq!(echo(&x(65)), format!("\"{}…\"", x(64)));
        assert_eq!(echo(&x(66)), format!("\"{}…\"", x(64)));
        // A multi-byte character as the 64th is kept whole; as the 65th it
        // is the one cut, never split.
        assert_eq!(echo(&format!("{}é", x(63))), format!("\"{}é\"", x(63)));
        assert_eq!(echo(&format!("{}é", x(64))), format!("\"{}…\"", x(64)));
        assert_eq!(echo(&format!("{}éé", x(63))), format!("\"{}é…\"", x(63)));
        // `shown` is the same without the quotes, for a `field`.
        assert_eq!(shown(&x(65)), format!("{}…", x(64)));
        assert_eq!(shown("a\nb"), "a\\nb");
    }

    #[test]
    fn echo_is_bounded_quoted_and_printable() {
        assert_eq!(echo("bogus"), "\"bogus\"");
        // A long value: 64 characters, then "…", cut on a character
        // boundary even inside multi-byte text.
        let long = "é".repeat(10_000);
        let shown = echo(&long);
        assert_eq!(shown, format!("{:?}", format!("{}…", "é".repeat(ECHO_MAX))));
        assert!(shown.len() < 200, "{}", shown.len());
        assert_eq!(
            echo(&"x".repeat(ECHO_MAX)),
            format!("\"{}\"", "x".repeat(ECHO_MAX))
        );
        // Control and unprintable characters come out escaped, never raw.
        for raw in [
            "a\nb",
            "a\rb",
            "a\u{1b}[31mb",
            "a\u{0}b",
            "a\u{7f}b",
            "a\u{202e}b",
            "a\u{2028}b",
        ] {
            let shown = echo(raw);
            assert!(
                !shown
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{202e}' | '\u{2028}')),
                "{raw:?} -> {shown}"
            );
        }
    }

    fn tag(key: TagKey, v: &str) -> Node {
        Node::Tag {
            key,
            any: vec![v.into()],
        }
    }

    fn word(w: &str) -> Node {
        Node::Word {
            field: lodestar_search::query::TextField::Any,
            word: w.into(),
        }
    }

    fn not(n: Node) -> Node {
        Node::Not { of: Box::new(n) }
    }

    /// What B6's `type` facet does to a query: drop its own top-level
    /// conjuncts, negations included.
    fn without_type(node: &Node) -> Node {
        let owns = |n: &Node| match n {
            Node::Tag { key, .. } => *key == TagKey::Type,
            Node::Not { of } => matches!(
                **of,
                Node::Tag {
                    key: TagKey::Type,
                    ..
                }
            ),
            _ => false,
        };
        match node {
            Node::And { of } => Node::And {
                of: of.iter().filter(|n| !owns(n)).cloned().collect(),
            },
            n if owns(n) => Node::All,
            n => n.clone(),
        }
    }

    /// With no core gate, a search's view, query and fingerprint are what
    /// they are without the bound: no clause, and the same text.
    #[test]
    fn no_core_gate_leaves_a_search_as_it_is() {
        let v = Visibility::session(false, false);
        assert_eq!(
            format!("{v:?}"),
            "Visibility { hidden: false, adult: false, public: false }"
        );
        let ast = parse("bunny").unwrap();
        let shown = base_query(&ast, v).query();
        assert!(!format!("{shown:?}").contains("IdAtMost"));
        let gated = Visibility {
            id_at_most: Some(7),
            ..v
        };
        let bounded = base_query(&ast, gated).query();
        assert!(format!("{bounded:?}").contains("IdAtMost { max: 7 }"));
        assert_ne!(
            fingerprint(&shown, v, Sort::Relevance),
            fingerprint(&bounded, gated, Sort::Relevance)
        );
    }

    /// The core gate's bound can't come from outside: its text parses
    /// neither as a search nor as a filter rule, and it neither
    /// serializes nor deserializes, so no saved search or rule holds it.
    #[test]
    fn the_core_gate_bound_is_never_parsed_or_saved() {
        let bound = Node::IdAtMost { max: 7 };
        let text = bound.to_query();
        assert!(parse(&text).is_err(), "{text:?}");
        assert!(parse(&format!("bunny {text}")).is_err());
        assert!(lodestar_filter::load::rule_query(&text).is_none());
        assert!(serde_json::to_string(&bound).is_err());
        let and = Node::And {
            of: vec![parse("bunny").unwrap(), bound],
        };
        assert!(serde_json::to_string(&and).is_err());
        let typed = r#"{"op":"id_at_most","max":7}"#;
        assert!(serde_json::from_str::<Node>(typed).is_err());
    }

    const HIDDEN: Visibility = Visibility {
        hidden: true,
        adult: false,
        public: false,
        id_at_most: None,
    };

    fn recovery(totals: &[Option<usize>]) -> SearchRecovery {
        SearchRecovery {
            clauses: totals
                .iter()
                .enumerate()
                .map(|(index, &total)| ClauseRemoval {
                    index,
                    clause: format!("w{index}"),
                    canonical: String::new(),
                    without: Node::All,
                    total,
                    total_approx: false,
                })
                .collect(),
            skipped: 0,
        }
    }

    /// A cached empty page's repeat reads its counts; a new page entry
    /// (what a commit gives: the result cache retires every entry) counts
    /// again, as does one the deadline cut short.
    #[test]
    fn recoveries_are_kept_beside_their_cached_page() {
        let cache = RecoveryCache::<u32>::new();
        let counted = std::cell::Cell::new(0);
        let count = |r: SearchRecovery| {
            counted.set(counted.get() + 1);
            Ok::<_, ()>(Some(r))
        };
        let (key, other) = ([1; 8], [2; 8]);
        let page = Arc::new(0);
        let first = cache.get_or(&key, Some(&page), || count(recovery(&[Some(3), Some(0)])));
        assert_eq!(first, Ok(Some(recovery(&[Some(3), Some(0)]))));
        let again = cache.get_or(&key, Some(&page), || count(recovery(&[Some(9), Some(9)])));
        assert_eq!(again, first, "the repeat reads the kept counts");
        assert_eq!(counted.get(), 1);
        // Another query on the same page is its own.
        cache
            .get_or(&other, Some(&page), || count(recovery(&[Some(1), Some(1)])))
            .unwrap();
        assert_eq!(counted.get(), 2);
        // A commit: the cache serves a new entry, so the counts are new.
        let committed = Arc::new(0);
        let after = cache.get_or(&key, Some(&committed), || {
            count(recovery(&[Some(4), Some(0)]))
        });
        assert_eq!(after, Ok(Some(recovery(&[Some(4), Some(0)]))));
        assert_eq!(counted.get(), 3);
        // ...and the old entry's counts are gone with it.
        cache
            .get_or(&key, Some(&page), || count(recovery(&[Some(3), Some(0)])))
            .unwrap();
        assert_eq!(counted.get(), 4);
        // Cut short by the deadline: counted again on each repeat.
        let cut = Arc::new(0);
        for n in 5..=6 {
            cache
                .get_or(&[3; 8], Some(&cut), || count(recovery(&[Some(1), None])))
                .unwrap();
            assert_eq!(counted.get(), n);
        }
        // A page the result cache didn't keep, and a failed count.
        for n in 7..=8 {
            cache
                .get_or(&key, None, || count(recovery(&[Some(1), Some(1)])))
                .unwrap();
            assert_eq!(counted.get(), n);
        }
        let fresh = Arc::new(0);
        assert_eq!(cache.get_or(&[4; 8], Some(&fresh), || Err(())), Err(()));
        assert!(!cache.lock().contains_key(&[4; 8]));
    }

    /// Pages that differ only by `limit` (or, with `time:`, by zone) keep
    /// their own counts, so alternating between them counts once each.
    #[test]
    fn recovery_keys_hold_limit_and_the_zone_for_time() {
        let v = Visibility::session(false, false);
        let plain = parse("dune").unwrap();
        let timed = parse("dune time:20:00..23:00").unwrap();
        let key = |n: &Node, limit, tz| recovery_key(n, v, Sort::Relevance, limit, tz);
        assert_ne!(key(&plain, 50, 0), key(&plain, 20, 0));
        assert_eq!(key(&plain, 50, 0), key(&plain, 50, 120));
        assert_ne!(key(&timed, 50, 0), key(&timed, 50, 120));
        let cache = RecoveryCache::<u32>::new();
        let counted = std::cell::Cell::new(0);
        let (fifty, twenty) = (Arc::new(50), Arc::new(20));
        for _ in 0..3 {
            for (limit, page) in [(50, &fifty), (20, &twenty)] {
                cache
                    .get_or(&key(&plain, limit, 0), Some(page), || {
                        counted.set(counted.get() + 1);
                        Ok::<_, ()>(Some(recovery(&[Some(1)])))
                    })
                    .unwrap();
            }
        }
        assert_eq!(counted.get(), 2, "each page counts once");
    }

    /// Bounded: when full, retired pages' counts go first, then all.
    #[test]
    fn recoveries_are_bounded() {
        let cache = RecoveryCache::<u32>::new();
        let live = Arc::new(0);
        let fill = |from: usize, page: &Arc<u32>| {
            for i in from..from + RECOVERY_ENTRIES / 2 {
                let key = (i as u64).to_le_bytes();
                cache
                    .get_or(&key, Some(page), || Ok::<_, ()>(Some(recovery(&[Some(1)]))))
                    .unwrap();
            }
        };
        {
            let retired = Arc::new(0);
            fill(0, &retired);
        }
        fill(RECOVERY_ENTRIES / 2, &live);
        assert_eq!(cache.lock().len(), RECOVERY_ENTRIES);
        fill(RECOVERY_ENTRIES, &live);
        assert_eq!(
            cache.lock().len(),
            RECOVERY_ENTRIES,
            "the retired half went"
        );
        fill(2 * RECOVERY_ENTRIES, &live);
        assert_eq!(
            cache.lock().len(),
            RECOVERY_ENTRIES / 2,
            "all live: cleared"
        );
    }

    #[test]
    fn a_facet_pass_cannot_strip_adult_visibility() {
        let no_adult = not(tag(TagKey::Type, ADULT));
        for ast in [
            Node::All,
            tag(TagKey::Type, "movie"),
            not(tag(TagKey::Type, ADULT)),
            Node::And {
                of: vec![word("dark"), tag(TagKey::Type, ADULT)],
            },
        ] {
            let base = base_query(&ast, HIDDEN);
            assert_eq!(base.visibility, vec![no_adult.clone()], "{ast:?}");
            let pass = base.restrict(without_type(&base.node));
            let kept = match &pass {
                Node::And { of } => of.contains(&no_adult),
                n => *n == no_adult,
            };
            assert!(kept, "{ast:?} ran as {pass:?}");
        }
    }

    #[test]
    fn the_query_is_the_users_with_visibility_anded_on() {
        let ast = word("dark");
        let verified = || Node::Verified {
            any: lodestar_search::query::Verified::SHOWN.to_vec(),
        };
        // Unverified items are hidden on the user's part (§18.6).
        let users = Node::And {
            of: vec![ast.clone(), verified()],
        };
        let base = base_query(&ast, HIDDEN);
        assert_eq!(base.node, users);
        assert_eq!(
            base.query(),
            Node::And {
                of: vec![ast.clone(), verified(), not(tag(TagKey::Type, ADULT))],
            }
        );
        let shown = base_query(&ast, Visibility::session(true, true));
        assert!(shown.visibility.is_empty());
        assert_eq!(shown.query(), users);
        assert_eq!(
            base_query(&Node::All, HIDDEN).query(),
            Node::And {
                of: vec![verified(), not(tag(TagKey::Type, ADULT))],
            }
        );
        // Asked for: left as the user wrote it.
        let asked = lodestar_search::parse("dark verified:yes,no").unwrap();
        assert_eq!(base_query(&asked, HIDDEN).node, asked);
        let asked = lodestar_search::parse("dark -verified:yes").unwrap();
        assert_eq!(base_query(&asked, HIDDEN).node, asked);
    }

    /// `/search` and `/facets` take their leases for `query()`; facets
    /// count `with_filters(node, visibility)` and require the two to be
    /// the same node.
    #[test]
    fn the_query_is_what_facets_hold_a_lease_to() {
        for v in [false, true].map(|adult| Visibility::session(false, adult)) {
            for ast in [
                Node::All,
                word("dark"),
                tag(TagKey::Type, "movie"),
                Node::And {
                    of: vec![word("dark"), not(tag(TagKey::Type, ADULT))],
                },
                Node::Or {
                    of: vec![word("dark"), word("light")],
                },
            ] {
                let base = base_query(&ast, v);
                assert_eq!(
                    base.query(),
                    lodestar_search::with_filters(base.node.clone(), &base.visibility),
                    "{ast:?} {v:?}"
                );
            }
        }
    }

    #[test]
    fn the_hidden_count_keeps_its_20_ms_without_a_layer() {
        assert_eq!(HiddenCountBudget::default().0, HIDDEN_COUNT_BUDGET);
        assert_eq!(HIDDEN_COUNT_BUDGET, Duration::from_millis(20));
    }

    #[test]
    fn the_hidden_count_is_left_out_past_its_budget_and_with_nothing_to_offer() {
        let index = Arc::new(lodestar_search::SearchIndex::in_memory().unwrap());
        let q = lodestar_search::parse("movie").unwrap();
        let v = Visibility::session(false, false);
        let cancel = CancelToken::new();
        let run = |ast: &Node, v, budget| {
            count_hidden(index.clone(), ast, v, (0, 0), budget, &cancel).unwrap()
        };
        // In time (generous, so a loaded machine doesn't miss it).
        let roomy = Duration::from_secs(10);
        assert_eq!(run(&q, v, roomy), Some(0));
        // Out of time: no count, never a wrong one.
        assert_eq!(run(&q, v, Duration::ZERO), None);
        // Already shown, or asked about itself: nothing to offer.
        let shown = Visibility { hidden: true, ..v };
        assert_eq!(run(&q, shown, roomy), None);
        let own = lodestar_search::parse("movie hidden:yes").unwrap();
        assert_eq!(run(&own, v, roomy), None);
    }

    #[test]
    fn a_clause_on_a_partial_field_is_reported() {
        use crate::dto::search::FieldState;
        let parse = |q: &str| lodestar_search::parse(q).unwrap();
        let ready = lodestar_search::SearchIndex::in_memory().unwrap();
        assert!(incomplete_fields(&parse("source:nyaa"), |f| ready.availability(f)).is_empty());
        let none = lodestar_search::SearchIndex::in_memory()
            .unwrap()
            .with_generations(lodestar_search::Generations::current().with("source", 0))
            .unwrap();
        let got = incomplete_fields(&parse("x (source:nyaa | -source:dht)"), |f| {
            none.availability(f)
        });
        assert_eq!(
            got,
            [UnpopulatedField {
                field: "source".into(),
                state: FieldState::NoProducer,
                done: None,
                upto: None,
            }]
        );
        // Clauses complete by construction, and the default, aren't.
        assert!(
            incomplete_fields(&parse("x verified:no network:bt"), |f| none.availability(f))
                .is_empty()
        );
    }

    #[test]
    fn index_state_flags_and_rebuild() {
        use lodestar_search::{IndexVersion, RebuildPhase as P};
        let at = |n| state_of(n, (None, 0.0), None, None, &[], &[], 7);
        assert!(at(999).cold_start && at(999).growing);
        assert!(!at(1_000).cold_start && at(1_000).growing);
        assert!(!at(1_000_000).growing);
        assert_eq!(at(5).rebuild, None);
        let from = IndexVersion {
            schema: 3,
            tokenizer: 1,
        };
        let progress = RebuildProgress {
            phase: P::Building,
            done: 40,
            total: 100,
            replayed: 2,
            errors: 0,
            started_at: 1_792_681_000,
            from,
            to: IndexVersion::CURRENT,
            unavailable: vec!["year".into()],
            error: None,
        };
        let missing = ["year".to_string()];
        let unpopulated = [
            lodestar_search::FieldAvailability {
                field: "year".into(),
                availability: lodestar_search::Availability::Missing,
            },
            lodestar_search::FieldAvailability {
                field: "source".into(),
                availability: lodestar_search::Availability::Backfilling {
                    done: 10,
                    upto: 84_000,
                },
            },
            lodestar_search::FieldAvailability {
                field: "payload_sig".into(),
                availability: lodestar_search::Availability::NoProducer,
            },
        ];
        let got = state_of(
            84_210,
            (Some(2_104.5), 24.0),
            Some(progress),
            None,
            &missing,
            &unpopulated,
            9,
        );
        let field = |field: &str, state, done, upto| UnpopulatedField {
            field: field.into(),
            state,
            done,
            upto,
        };
        use crate::dto::search::FieldState as S;
        assert_eq!(
            got.unpopulated,
            [
                field("year", S::Missing, None, None),
                field("source", S::Backfilling, Some(10), Some(84_000)),
                field("payload_sig", S::NoProducer, None, None),
            ]
        );
        assert_eq!(
            got.rebuild,
            Some(IndexRebuild {
                done: 40,
                error: None,
                from: from.to_string(),
                phase: RebuildPhase::Building,
                started_at: 1_792_681_000,
                to: IndexVersion::CURRENT.to_string(),
                total: 100,
                unavailable: vec!["year".into()],
            })
        );
        assert_eq!(got.unavailable, missing);
        assert_eq!(
            (got.growth_per_hour, got.growth_hours),
            (Some(2_104.5), 24.0)
        );
        assert!(!got.cold_start && got.growing);
    }

    /// X-index-ready-partial: the loading state shows only while the index
    /// trails the store by more than one live commit, by the ids and by
    /// the store's count, and it stands in for cold start and growing.
    #[test]
    fn catching_up_needs_more_than_a_commit_behind() {
        let slack = lodestar_search::LiveConfig::default().commit_docs as u64;
        let s = slack as i64;
        let up = |searchable, total, total_approx| {
            Some(IndexCatchUp {
                searchable,
                total,
                total_approx,
            })
        };
        // In step with the crawl, or a commit's worth behind: nothing.
        assert_eq!(catch_up_of(10, 100, Some(100), Some(10)), None);
        assert_eq!(catch_up_of(10, 100 + s, Some(100), Some(10 + slack)), None);
        // Further behind, by both measures: the store's count is the total.
        assert_eq!(
            catch_up_of(10, 100 + s + 1, Some(100), Some(10 + slack + 1)),
            up(10, 10 + slack + 1, false)
        );
        // The highest id less the watermark, not the other way round.
        assert_eq!(
            catch_up_of(10, 100, Some(100 + 2 * s), Some(10 + 2 * slack)),
            None
        );
        // Ids far ahead (unverified items share them) but the count says
        // the index has nearly everything: not loading.
        assert_eq!(
            catch_up_of(10_000, 10 * s, Some(0), Some(10_000 + slack)),
            None
        );
        // Before the count lands, the ids give an upper bound, sent as
        // approximate.
        assert_eq!(catch_up_of(0, 200_000, Some(0), None), up(0, 200_000, true));
        // A watermark past the highest id (a delete): not behind.
        assert_eq!(catch_up_of(10, 7, Some(10), Some(10)), None);
        // No live indexer of this build's index (a fixed index, or an
        // older one serving while a rebuild runs or after it failed).
        assert_eq!(catch_up_of(0, 200_000, None, Some(200_000)), None);

        let filling = state_of(
            0,
            (None, 0.0),
            None,
            catch_up_of(0, 200_000, Some(0), Some(200_000)),
            &[],
            &[],
            7,
        );
        assert_eq!(
            filling.catching_up,
            Some(IndexCatchUp {
                searchable: 0,
                total: 200_000,
                total_approx: false
            })
        );
        assert!(!filling.cold_start && !filling.growing);
        let json = serde_json::to_value(&filling).unwrap();
        assert_eq!(json["catching_up"]["total"], 200_000);
        let done = state_of(0, (None, 0.0), None, None, &[], &[], 7);
        assert!(done.cold_start && done.growing);
        assert_eq!(
            serde_json::to_value(&done).unwrap()["catching_up"],
            serde_json::Value::Null
        );
    }

    /// A hit's `verified` and `imported` follow the row and its import
    /// record (X-import-verified-no): an import without an info dict
    /// isn't verified, one with a hashed info dict is, and so is a crawled
    /// row.
    #[test]
    fn an_import_from_another_indexers_database_is_not_verified() {
        use lodestar_bencode::{OwnedValue, to_vec};
        use lodestar_store::{PreparedTorrent, WriteBatch, flags};
        let mut store =
            lodestar_store::Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let source = store.register_source("dht", "1", 1).unwrap();
        let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
        let mut ids = Vec::new();
        for (name, extra, info_size) in [
            ("crawled", 0, None),
            ("torrent-file", flags::IMPORTED, None),
            ("database", flags::IMPORTED | flags::FILES_PARTIAL, Some(0)),
        ] {
            let info = to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(5)),
                    (b"name".to_vec(), b(name.as_bytes())),
                    (b"piece length".to_vec(), OwnedValue::Int(16_384)),
                    (b"pieces".to_vec(), b(&[0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = lodestar_metainfo::Info::parse(&info).unwrap();
            let mut p = store.preparer().prepare(&info, None).unwrap();
            if let Some(n) = info_size {
                p.info_size = n;
            }
            let rows = [PreparedTorrent {
                torrent: &p,
                discovered_at: 1,
                metadata_at: 2,
                extra_flags: extra,
                source,
                verified: true,
            }];
            store
                .write(&WriteBatch {
                    prepared: &rows,
                    ..WriteBatch::default()
                })
                .unwrap();
            ids.push(store.find(&info.primary_hash()).unwrap().unwrap());
        }
        let got: Vec<bool> = ids
            .iter()
            .map(|id| is_import(&store, &store.torrent(*id).unwrap().unwrap()).unwrap())
            .collect();
        assert_eq!(got, [false, false, true]);
    }

    fn bare_hit(name: &str) -> SearchHit {
        let row = lodestar_store::TorrentRow {
            id: 1,
            info_hash: lodestar_metainfo::InfoHash([0xab; 20]),
            info_hash_v2: None,
            name: name.to_string(),
            name_raw: None,
            size: 1 << 30,
            piece_len: 1 << 20,
            piece_count: 1 << 10,
            file_count: 1,
            info_size: 100,
            flags: 0,
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_000,
            last_seen_at: 1_700_000_000,
            sources: 0,
            first_source: None,
        };
        torrents::hit(&row, 0.0, None, swarm::Summary::default())
    }

    fn classified(name: &str) -> (Record, Enriched) {
        let c = lodestar_classify::classify(name, &[]);
        let record = Record::new(&c);
        let e = Enriched {
            version: lodestar_classify::ENRICHMENT_VERSION,
            content_type: c.content_type.code(),
            junk_score: c.junk.score,
            comp: c.composition.encode(),
            data: record.encode(),
        };
        (record, e)
    }

    #[test]
    fn a_hits_resolution_is_the_value_res_filters_on() {
        for (name, alias, want) in [
            ("Some.Movie.2020.2160p.WEB-DL.x265-GRP", "2160p", "2160p"),
            ("Some.Movie.2020.4K.WEB-DL.x265-GRP", "4k", "2160p"),
            ("Some.Show.S01E02.1080p.WEB.h264-GRP", "1080", "1080p"),
            ("Some.Show.S01E02.1080i.HDTV-GRP", "1080i", "1080i"),
            ("Some.Show.S01E02.720p.HDTV.x264-GRP", "720P", "720p"),
        ] {
            let (record, e) = classified(name);
            let mut hit = bare_hit(name);
            enrich(&mut hit, Some(e));
            let got = hit.resolution.as_deref();
            assert_eq!(got, Some(want), "{name}");
            // The index holds it as this `res:` tag...
            let doc = lodestar_search::DocEnrichment::new(&record, None);
            assert!(doc.tags.contains(&format!("res:{want}")), "{name}");
            // ...and `res:<value>` reads exactly as the alias a user types.
            assert_eq!(
                lodestar_search::parse(&format!("res:{want}")).unwrap(),
                lodestar_search::parse(&format!("res:{alias}")).unwrap(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_hit_without_a_resolution_has_null() {
        // A name without one, no stored enrichment, and a record this
        // build can't read all leave it null, and it's always sent.
        let (_, e) = classified("Some.Album.2019.FLAC-GRP");
        let mut hit = bare_hit("Some.Album.2019.FLAC-GRP");
        enrich(&mut hit, Some(e.clone()));
        assert_eq!(hit.resolution, None);
        let json = serde_json::to_value(&hit).unwrap();
        assert_eq!(json.get("resolution"), Some(&serde_json::Value::Null));

        let mut hit = bare_hit("x");
        enrich(&mut hit, None);
        assert_eq!(hit.resolution, None);

        let mut hit = bare_hit("x");
        enrich(
            &mut hit,
            Some(Enriched {
                data: b"not a record".to_vec(),
                ..e
            }),
        );
        assert_eq!(hit.resolution, None);
    }

    #[test]
    fn a_stored_resolution_outside_the_schema_reads_as_null() {
        // Another build's parser may have stored a value this one doesn't
        // list: the hit still matches `openapi.json`'s enum.
        let name = "Some.Movie.2020.1080p.WEB-DL.x264-GRP";
        let (mut record, e) = classified(name);
        let res = record.release.iter_mut().find(|(k, _)| k == "res").unwrap();
        res.1 = "240p".to_string();
        let data = record.encode();
        assert!(Record::decode(&data).unwrap().release("res") == Some("240p"));
        let mut hit = bare_hit(name);
        enrich(&mut hit, Some(Enriched { data, ..e }));
        assert_eq!(hit.resolution, None);
    }

    mod lease_clients {
        use std::net::Ipv4Addr;

        use axum::http::HeaderValue;
        use proptest::prelude::*;

        use super::*;
        use crate::auth::{Auth, ProxyConfig};

        const PROXY: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        const BROWSER: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));
        const OTHER: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 8));

        /// A set-up instance and one signed-in session's `Cookie` header.
        fn signed_in() -> (tempfile::TempDir, Auth, String) {
            let dir = tempfile::tempdir().unwrap();
            let auth = Auth::load(&dir.path().join("auth.json"), false).unwrap();
            let token = auth.setup_token().unwrap();
            let set = auth
                .setup(BROWSER, &token, "correct horse battery")
                .unwrap();
            let cookie = set.split(';').next().unwrap().to_string();
            (dir, auth, cookie)
        }

        fn behind_proxy(auth: &Auth) {
            auth.set_proxy(ProxyConfig {
                enabled: true,
                trusted: vec!["10.0.0.1/32".into()],
                ..ProxyConfig::default()
            })
            .unwrap();
        }

        fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
            let mut h = HeaderMap::new();
            for (k, v) in pairs {
                h.append(*k, HeaderValue::from_str(v).unwrap());
            }
            h
        }

        fn client(auth: &Auth, peer: IpAddr, pairs: &[(&'static str, &str)]) -> LeaseClient {
            let mut h = headers(pairs);
            crate::testing::add_page_value(auth, &mut h);
            lease_client(auth, peer, None, &h)
        }

        /// Session values that don't verify: free text, and the signed
        /// shape with any expiry, nonce and tag.
        fn unverified() -> impl Strategy<Value = String> {
            prop_oneof![
                "[A-Za-z0-9._=-]{0,80}",
                (any::<u64>(), "[0-9a-f]{0,40}", "[0-9a-f]{0,80}")
                    .prop_map(|(e, n, m)| format!("{e}.{n}.{m}")),
            ]
        }

        /// A session value that doesn't verify is read as no session:
        /// the client is the same one as with no cookie at all, for a
        /// direct browser and for a trusted proxy's user alike.
        #[test]
        fn an_unverified_session_names_no_client() {
            let (_dir, auth, _) = signed_in();
            behind_proxy(&auth);
            let user = ("remote-user", "alice");
            let (direct, proxied) = (client(&auth, BROWSER, &[]), client(&auth, PROXY, &[user]));
            proptest::test_runner::TestRunner::default()
                .run(&unverified(), |value| {
                    let cookie = format!("{}={value}", auth::COOKIE);
                    prop_assert_eq!(client(&auth, BROWSER, &[("cookie", &cookie)]), direct);
                    prop_assert_eq!(client(&auth, PROXY, &[user, ("cookie", &cookie)]), proxied);
                    Ok(())
                })
                .unwrap();
        }

        /// A verified session is one client for its whole sign-in, and
        /// another sign-in is another client.
        #[test]
        fn a_verified_session_is_its_own_client() {
            let (_dir, auth, cookie) = signed_in();
            let mine = client(&auth, BROWSER, &[("cookie", &cookie)]);
            assert_eq!(mine, client(&auth, OTHER, &[("cookie", &cookie)]));
            assert_ne!(mine, client(&auth, BROWSER, &[]));
            let again = auth.login(BROWSER, "correct horse battery").unwrap();
            let again = again.split(';').next().unwrap();
            assert_ne!(mine, client(&auth, BROWSER, &[("cookie", again)]));
            // The cookie without the page's own value names no session.
            let alone = lease_client(&auth, BROWSER, None, &headers(&[("cookie", &cookie)]));
            assert_eq!(alone, client(&auth, BROWSER, &[]));
        }

        /// Each user a trusted proxy signs in is its own client; the
        /// header from anywhere else names nobody.
        #[test]
        fn proxy_users_are_their_own_clients() {
            let (_dir, auth, _) = signed_in();
            behind_proxy(&auth);
            let alice = client(&auth, PROXY, &[("remote-user", "alice")]);
            let bob = client(&auth, PROXY, &[("remote-user", "bob")]);
            assert_ne!(alice, bob);
            assert_eq!(alice, client(&auth, PROXY, &[("remote-user", "alice")]));
            assert_ne!(alice, client(&auth, PROXY, &[]));
            // Not from a trusted peer: the header is ignored.
            assert_eq!(
                client(&auth, BROWSER, &[("remote-user", "alice")]),
                client(&auth, BROWSER, &[])
            );
            // Users outside the allow list name nobody either.
            auth.set_proxy(ProxyConfig {
                enabled: true,
                trusted: vec!["10.0.0.1/32".into()],
                allowed_users: vec!["alice".into()],
                ..ProxyConfig::default()
            })
            .unwrap();
            assert_eq!(alice, client(&auth, PROXY, &[("remote-user", "alice")]));
            assert_eq!(
                client(&auth, PROXY, &[("remote-user", "bob")]),
                client(&auth, PROXY, &[])
            );
        }

        /// Without a verified identity the client is its address, the
        /// forwarded one behind a trusted proxy.
        #[test]
        fn anyone_else_is_their_address() {
            let (_dir, auth, _) = signed_in();
            assert_ne!(client(&auth, BROWSER, &[]), client(&auth, OTHER, &[]));
            behind_proxy(&auth);
            let fwd = |ip: &str| client(&auth, PROXY, &[("x-forwarded-for", ip)]);
            assert_eq!(fwd("192.0.2.7"), client(&auth, BROWSER, &[]));
            assert_ne!(fwd("192.0.2.7"), fwd("192.0.2.8"));
            // A dual-stack listener's mapped peer is the same address.
            let mapped = IpAddr::V6(Ipv4Addr::new(192, 0, 2, 8).to_ipv6_mapped());
            assert_eq!(client(&auth, mapped, &[]), client(&auth, OTHER, &[]));
        }

        /// One request with several identities is the first of: its
        /// verified session, its key or feed token, its proxy user.
        #[test]
        fn the_first_verified_identity_names_the_client() {
            let (_dir, auth, cookie) = signed_in();
            behind_proxy(&auth);
            let key = Access::Key { id: 1, scopes: 1 };
            let user = ("remote-user", "alice");
            let session = client(&auth, BROWSER, &[("cookie", &cookie)]);
            let with = |access: Option<&Access>, pairs: &[(&'static str, &str)]| {
                let mut h = headers(pairs);
                crate::testing::add_page_value(&auth, &mut h);
                lease_client(&auth, PROXY, access, &h)
            };
            assert_eq!(with(None, &[user, ("cookie", &cookie)]), session);
            assert_eq!(with(Some(&key), &[("cookie", &cookie)]), session);
            assert_eq!(
                with(Some(&key), &[user]),
                lease_client(&auth, BROWSER, Some(&key), &HeaderMap::new())
            );
        }

        /// Each API key and feed token is its own client, apart from
        /// every other kind of client.
        #[test]
        fn keys_and_feed_tokens_are_their_own_clients() {
            let (_dir, auth, _) = signed_in();
            let h = HeaderMap::new();
            let of = |a: Access| lease_client(&auth, BROWSER, Some(&a), &h);
            let key = |id| Access::Key { id, scopes: 1 };
            let feed = |id| Access::Feed {
                id,
                saved_search_id: None,
            };
            let all = [
                of(key(1)),
                of(key(2)),
                of(feed(1)),
                of(feed(2)),
                lease_client(&auth, BROWSER, None, &h),
            ];
            for (i, a) in all.iter().enumerate() {
                for b in &all[i + 1..] {
                    assert_ne!(a, b);
                }
            }
            assert_eq!(of(key(1)), lease_client(&auth, OTHER, Some(&key(1)), &h));
        }
    }
    /// RX-2: a search whose `/…/` term ran out of time says so, with the
    /// budget's seconds; one that finished says nothing.
    #[test]
    fn a_stopped_regex_is_reported_with_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::search_live::tests::corpus(dir.path());
        let index = Arc::new(lodestar_search::SearchIndex::in_memory().unwrap());
        let mut w = index.writer(15 << 20).unwrap();
        w.catch_up(&mut store, 100).unwrap();
        w.commit().unwrap();
        let q = lodestar_search::parse("/movie/").unwrap();
        let lease = |budget| {
            lodestar_search::regex_verify::set_budget_on_this_thread(budget);
            let l = Lease::new(index.clone(), &q, 0, Sort::Relevance, &CancelToken::new());
            lodestar_search::regex_verify::set_budget_on_this_thread(None);
            l.unwrap()
        };
        let whole = lease(Some(Duration::from_secs(10)));
        assert!(whole.total().value > 0, "the corpus has movies");
        assert_eq!(stop_fields(&whole), (false, None));
        let stopped = lease(Some(Duration::ZERO));
        assert_eq!(stop_fields(&stopped), (true, Some(2)));
        assert_eq!(
            lodestar_search::regex_verify::VERIFY_BUDGET,
            Duration::from_secs(2)
        );
    }
}
