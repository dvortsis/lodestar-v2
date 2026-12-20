//! `/suggest` (§8, §9, §10.4): typeahead for the query bar, from the
//! term dictionaries and the title FST (`lodestar_search::suggest`).
//!
//! Every count and existence check runs [`search::base_query`], the
//! query `/search` runs, so nothing is offered that the search would
//! hide: filter-hidden torrents unless `hidden`, Adult unless "Show adult
//! content" is on (§20.3, §20.9). The work runs on the blocking pool
//! under the request's cancel token, which a client disconnect (the UI
//! aborting a stale request) cancels.
//!
//! `/search/fields` lists the fields the query language accepts, from
//! the parser's own table (`lodestar_search::catalogue`), for the Builder.

use std::sync::OnceLock;
use std::time::Duration;

use axum::Router;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::routing::get;
use lodestar_search::query::MAX_QUERY_BYTES;
use lodestar_search::suggest::{self, DEFAULT_LIMIT, MAX_LIMIT, Request, Shown};
use lodestar_search::{CancelToken, Error as SearchError, Node};
use utoipa::OpenApi;

use crate::dto::suggest::{
    CharRange, SearchField, SearchFieldsResponse, SuggestItem, SuggestQuery, SuggestResponse,
};
use crate::error::{ApiError, ApiResult};
use crate::extract::Query;
use crate::search::{SearchFailure, SearchGate, Visibility, base_query, search_error, unix_now};
use crate::{ApiState, auth};

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(paths(suggest_get, fields_get))]
pub(crate) struct ApiDoc;

/// How long a suggestion may take before the request gives up: far past
/// the 15 ms it takes (§3), so only a runaway query meets it.
pub const BUDGET: Duration = Duration::from_secs(2);
/// How long a suggestion waits for a search slot before it answers
/// `503 search_busy`: shorter than a search's wait, since the next
/// keystroke asks again.
pub const SLOT_WAIT: Duration = Duration::from_millis(250);

pub fn routes() -> Router<ApiState> {
    auth::protected(
        Router::new()
            .route("/suggest", get(suggest_get))
            .route("/search/fields", get(fields_get)),
    )
}

/// Suggestions for the token at the caret: field names, values with
/// counts, titles, smart chips and "did you mean". `replace` ranges are
/// in characters, so the client never tokenises the query again.
#[utoipa::path(
    operation_id = "suggest",
    get,
    path = "/suggest",
    tag = "search",
    params(SuggestQuery),
    responses(
        (status = 200, body = SuggestResponse),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once), `bad_parameter` (a value of the wrong type: `pos`, `limit` or `hidden`), `query_too_long` (`q`) or `bad_pos` (`pos` is past the end of `q`). Each names the parameter at fault in `field` where there is one."),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "`search_disabled`, `suggest_timeout`, `search_busy` (too many searches are running; with `Retry-After`) or `search_cancelled`.", headers(("Retry-After" = u32, description = "Seconds to wait, on `search_busy`."))),
    )
)]
pub(crate) async fn suggest_get(
    State(s): State<ApiState>,
    gate: Option<Extension<SearchGate>>,
    Query(p): Query<SuggestQuery>,
) -> Result<axum::Json<SuggestResponse>, SearchFailure> {
    let gate = gate.map(|Extension(g)| g).unwrap_or_default();
    Ok(run_suggest(s, gate.waiting_at_most(SLOT_WAIT), p).await?)
}

async fn run_suggest(
    s: ApiState,
    gate: SearchGate,
    p: SuggestQuery,
) -> ApiResult<axum::Json<SuggestResponse>> {
    let Some(search) = s.index.clone() else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "search_disabled",
            "Search is turned off.",
        ));
    };
    if p.q.len() > MAX_QUERY_BYTES {
        return Err(ApiError::bad_request(
            "query_too_long",
            format!("A query is at most {MAX_QUERY_BYTES} bytes."),
        )
        .field("q"));
    }
    if p.pos.is_some_and(|pos| pos > p.q.chars().count()) {
        return Err(
            ApiError::bad_request("bad_pos", "The caret is past the end of the query.")
                .field("pos"),
        );
    }
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let visibility = Visibility::session(p.hidden.unwrap_or(false), s.adult.shown());
    let visibility = crate::search::core_gate(&s, visibility).await?;
    // Axum drops this future when the client disconnects; the guard then
    // cancels the work on the blocking pool.
    let cancel = CancelToken::new();
    let _guard = cancel.cancel_on_drop();
    // The search gate gives it a slot, shared with every search.
    crate::search::guarded(&gate, &cancel, move |cancel| {
        let work = cancel.with_budget(BUDGET);
        let restrict = move |n: Node| base_query(&n, visibility).query();
        let req = Request {
            q: &p.q,
            pos: p.pos,
            limit,
            shown: Shown {
                adult: visibility.adult,
                hidden: visibility.hidden,
            },
            restrict: &restrict,
            now: unix_now(),
        };
        let items = suggest::suggest(&search.index(), &req, &work).map_err(|e| match e {
            SearchError::OutOfTime => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "suggest_timeout",
                "Suggestions took too long.",
            ),
            e => search_error(e),
        })?;
        Ok(axum::Json(SuggestResponse {
            items: items
                .into_iter()
                .map(|i| SuggestItem {
                    count: i.count,
                    count_approx: i.count_approx,
                    insert: i.insert,
                    kind: i.kind.into(),
                    replace: CharRange {
                        end: i.replace.1,
                        start: i.replace.0,
                    },
                    text: i.text,
                })
                .collect(),
        }))
    })
    .await?
}

/// The fields the query language accepts: name, aliases, value type,
/// operators, fixed values and whether `/facets` counts it. With "Show
/// adult content" off, `adult:` and `type:adult` aren't listed (§20.9).
/// It doesn't need the index, so it answers while search is off.
#[utoipa::path(
    operation_id = "search_fields",
    get,
    path = "/search/fields",
    tag = "search",
    responses((status = 200, body = SearchFieldsResponse))
)]
pub(crate) async fn fields_get(State(s): State<ApiState>) -> axum::Json<SearchFieldsResponse> {
    axum::Json(fields(s.adult.shown()).clone())
}

/// The response for each visibility, built once.
fn fields(adult: bool) -> &'static SearchFieldsResponse {
    static SHOWN: OnceLock<SearchFieldsResponse> = OnceLock::new();
    static HIDDEN: OnceLock<SearchFieldsResponse> = OnceLock::new();
    let cell = if adult { &SHOWN } else { &HIDDEN };
    cell.get_or_init(|| SearchFieldsResponse {
        fields: lodestar_search::catalogue::catalogue(adult)
            .iter()
            .map(SearchField::from)
            .collect(),
    })
}
