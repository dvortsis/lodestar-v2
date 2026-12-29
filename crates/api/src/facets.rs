//! `/facets` (§8, §10.4): the facet rail's counts for a search, a
//! request of its own that the UI fires beside `/search`.
//!
//! It takes `/search`'s query parameters and builds the same base query
//! with [`search::base_query`], so it counts exactly the torrents the
//! search returns: Adult visibility (§20.9) included, which it passes to
//! the counting apart from the user's query. With `lease` (a search's `next_cursor`) it reads that
//! search's index snapshot; otherwise it takes one as `/search` does.
//! The work runs on the blocking pool under the request's token, which a
//! client disconnect cancels, and [`BUDGET`].

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use lodestar_search::facets::{MAX_LIMIT, SWARM_BUCKETS};
use lodestar_search::{CancelToken, Error as SearchError, Facet, FacetParams, FacetSpec, Facets};
use utoipa::OpenApi;

use crate::auth::Access;
use crate::dto::facets::{
    FacetValue, FacetsRequest, FacetsResponse, Histogram, HistogramBin, SwarmBuckets, TermFacet,
};
use crate::error::{ApiError, ApiResult, internal};
use crate::extract::{Json, Query, repeated_param, repeated_parameter, same_origin_json};
use crate::search::{
    LeaseClient, Opened, SearchFailure, SearchGate, Visibility, base_query, echo, open_cursor,
    request_ast, scope_of, search_error, shown, sort_param, tz_param, unix_now,
};
use crate::torrents::{Catalogue, Viewer, plugin_names};
use crate::{ApiState, auth};

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(paths(facets_get, facets_post))]
pub(crate) struct ApiDoc;

/// How long facets may take before the request gives up: well past the
/// ~100 ms they take (§3), so only a runaway query meets it.
pub const BUDGET: Duration = Duration::from_secs(5);
/// The store setting that records the crawler's first run.
const FIRST_RUN: &str = "first_run_at";

/// Takes an API key with the `search` scope too (APISEC-01): its
/// counts cover only what the key's search shows ([`Visibility::of`]).
pub fn routes() -> Router<ApiState> {
    auth::key_or_session(
        Router::new().route(
            "/facets",
            get(facets_get)
                .post(facets_post)
                .route_layer(axum::middleware::from_fn(single_valued)),
        ),
        crate::keys::scope::SEARCH,
    )
}

/// Facets for query text. To send an AST, POST it.
#[utoipa::path(
    operation_id = "facetsGet",
    get,
    path = "/facets",
    tag = "search",
    params(
        ("q" = Option<String>, Query, description = "The query text, as `/search` takes it."),
        ("sort" = Option<String>, Query, description = "The search's sort; checked against `lease`."),
        ("hidden" = Option<bool>, Query, description = "Include torrents a filter rule hid (§20.3)."),
        ("tz" = Option<i32>, Query, description = "The user's zone for `time:`, in minutes east of UTC (−840 to 840), as `/search`."),
        ("lease" = Option<String>, Query, description = "A search's `next_cursor`: count its index snapshot. Send the same `q`, `sort` and `hidden`."),
        ("limit.{facet}" = Option<usize>, Query, description = "Values listed for one facet (`limit.ext=20`): 1–100, 8 by default."),
    ),
    responses(
        (status = 200, body = FacetsResponse),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once), `bad_parameter` (`tz`, `hidden` or a `limit.<facet>` that isn't a number), `ast_needs_post` (any `ast`; POST it), `query_syntax`, `unknown_facet`, `bad_limit`, `unknown_sort`, `bad_tz` or `bad_cursor` (`lease`); `key_source` (an API key's `source:` naming no public source). Each names the parameter at fault in `field` where there is one; `query_syntax` also gives `start` and `end`, except with reason `regex_off` (a `/…/` term while the server's trigram index is off)."),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "`search_disabled`, `facets_timeout` (counting ran past its 5 s budget: narrow the search), `search_busy` (too many searches are running; with `Retry-After`) or `search_cancelled`.", headers(("Retry-After" = u32, description = "Seconds to wait, on `search_busy`."))),
    )
)]
pub(crate) async fn facets_get(
    State(s): State<ApiState>,
    access: Option<Extension<Access>>,
    gate: Option<Extension<SearchGate>>,
    client: LeaseClient,
    Query(p): Query<BTreeMap<String, String>>,
) -> Result<axum::Json<FacetsResponse>, SearchFailure> {
    let viewer = Viewer::of(access.as_ref().map(|a| &a.0));
    let gate = gate.map(|Extension(g)| g).unwrap_or_default();
    Ok(run_facets(s, viewer, gate, client, from_params(p)?).await?)
}

/// Facets for query text or a query AST.
#[utoipa::path(
    operation_id = "facetsPost",
    post,
    path = "/facets",
    tag = "search",
    request_body = FacetsRequest,
    responses(
        (status = 200, body = FacetsResponse),
        (status = 400, body = crate::dto::error::ErrorEnvelope, description = "`bad_json` (not JSON), `bad_body` (the body couldn't be read), `query_syntax`, `q_and_ast`, `invalid_ast`, `unknown_facet`, `bad_limit`, `unknown_sort`, `bad_tz` or `bad_cursor` (`lease`). Each names the parameter at fault in `field` where there is one; `query_syntax` also gives `start` and `end`, except with reason `regex_off` (a `/…/` term while the server's trigram index is off)."),
        (status = 503, body = crate::dto::error::ErrorEnvelope, description = "`search_disabled`, `facets_timeout` (counting ran past its 5 s budget: narrow the search), `search_busy` (too many searches are running; with `Retry-After`) or `search_cancelled`.", headers(("Retry-After" = u32, description = "Seconds to wait, on `search_busy`."))),
    )
)]
pub(crate) async fn facets_post(
    State(s): State<ApiState>,
    access: Option<Extension<Access>>,
    gate: Option<Extension<SearchGate>>,
    client: LeaseClient,
    headers: HeaderMap,
    Json(p): Json<FacetsRequest>,
) -> Result<axum::Json<FacetsResponse>, SearchFailure> {
    same_origin_json(&headers)?;
    let viewer = Viewer::of(access.as_ref().map(|a| &a.0));
    let gate = gate.map(|Extension(g)| g).unwrap_or_default();
    Ok(run_facets(s, viewer, gate, client, p).await?)
}

/// `field` is the parameter's name as sent, so it's shown capped and
/// escaped (`limit.<anything>`).
fn bad_parameter(field: &str) -> ApiError {
    ApiError::bad_request(
        "bad_parameter",
        "A query parameter has the wrong type or value.",
    )
    .field(shown(field))
}

/// The parameters `GET /facets` reads, each at most once: `/search`'s
/// that it takes, `lease`, and one `limit.<facet>` per facet. Not `ast`:
/// any `ast` on GET gets the more useful `ast_needs_post`.
fn facets_param(key: &str) -> bool {
    matches!(key, "q" | "sort" | "lease" | "tz" | "hidden") || key.starts_with("limit.")
}

/// Refuses a `/facets` query that repeats a parameter, naming it, as every
/// route does ([`repeated_parameter`]). The map extractor reads no field
/// names, so this layer supplies `/facets`' own, prefix families included;
/// without it the map would keep the last value silently.
async fn single_valued(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    // POST reads its body, never the URL's query; GET and HEAD read it.
    let reads_query = req.method() != axum::http::Method::POST;
    let repeated = req
        .uri()
        .query()
        .filter(|_| reads_query)
        .and_then(|q| repeated_param(q, facets_param));
    if let Some(name) = repeated {
        return repeated_parameter(&name).into_response();
    }
    next.run(req).await
}

/// `GET`'s parameters as a request; other parameters are ignored, as
/// `/search` ignores them.
fn from_params(p: BTreeMap<String, String>) -> ApiResult<FacetsRequest> {
    let mut r = FacetsRequest::default();
    for (k, v) in p {
        match k.as_str() {
            "ast" => {
                return Err(
                    ApiError::bad_request("ast_needs_post", "Send an AST with POST.").field("ast"),
                );
            }
            "q" => r.q = Some(v),
            "sort" => r.sort = Some(v),
            "lease" => r.lease = Some(v),
            "tz" => r.tz = Some(v.parse().map_err(|_| bad_parameter(&k))?),
            "hidden" => {
                r.hidden = Some(match v.as_str() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return Err(bad_parameter(&k)),
                })
            }
            _ => {
                if let Some(name) = k.strip_prefix("limit.") {
                    let n = v.parse().map_err(|_| bad_parameter(&k))?;
                    r.limits.insert(name.to_owned(), n);
                }
            }
        }
    }
    Ok(r)
}

/// The per-facet limits, checked.
fn limits(given: &BTreeMap<String, usize>) -> ApiResult<BTreeMap<Facet, usize>> {
    given
        .iter()
        .map(|(name, n)| {
            // Capped as a whole, as every other error naming this parameter.
            let field = shown(&format!("limit.{name}"));
            let Some(f) = Facet::from_name(name) else {
                return Err(ApiError::bad_request(
                    "unknown_facet",
                    format!(
                        "There's no facet {}: use one of {}.",
                        echo(name),
                        Facet::ALL.map(Facet::name).join(", ")
                    ),
                )
                .field(field));
            };
            if !(1..=MAX_LIMIT).contains(n) {
                return Err(ApiError::bad_request(
                    "bad_limit",
                    format!("A facet lists 1 to {MAX_LIMIT} values."),
                )
                .field(field));
            }
            Ok((f, *n))
        })
        .collect()
}

async fn run_facets(
    s: ApiState,
    viewer: Viewer,
    gate: SearchGate,
    LeaseClient(client): LeaseClient,
    p: FacetsRequest,
) -> ApiResult<axum::Json<FacetsResponse>> {
    let Some(search) = s.index.clone() else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "search_disabled",
            "Search is turned off.",
        ));
    };
    let ast = request_ast(p.ast, p.q)?;
    let sort = sort_param(p.sort.as_deref())?;
    let limits = limits(&p.limits)?;
    let tz = tz_param(p.tz)?;
    let visibility = Visibility::of(viewer, p.hidden.unwrap_or(false), s.adult.shown());
    let visibility = crate::search::core_gate(&s, visibility).await?;
    let names = plugin_names(&s).await;
    crate::search::key_query(&ast, visibility, &names)?;
    let base = base_query(&ast, visibility);
    let shown = base.query();
    let cursor = p
        .lease
        .as_deref()
        .map(|c| {
            let fingerprint = crate::search::cursor_fingerprint(&ast, visibility, sort);
            open_cursor(c, &fingerprint, visibility.public)
        })
        .transpose()
        .map_err(|e| match e.code() {
            // The parameter is `lease` here.
            "bad_cursor" => ApiError::bad_request(
                "bad_cursor",
                "That lease isn't a cursor this server gave out for this search.",
            )
            .field("lease"),
            _ => e,
        })?;
    let reader = s.reader.clone();
    // Axum drops this future when the client disconnects; the guard then
    // cancels the work on the blocking pool.
    let cancel = CancelToken::new();
    let _guard = cancel.cancel_on_drop();
    // The search gate gives it a slot, shared with every search.
    crate::search::guarded(&gate, &cancel, move |cancel| {
        let started = Instant::now();
        // The budget covers taking the lease (its count) too.
        let budget = cancel.with_budget(BUDGET);
        let timeout = |e: SearchError| match e {
            SearchError::OutOfTime => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "facets_timeout",
                "Counting the facets took too long; narrow the search.",
            ),
            e => search_error(e),
        };
        // A key's cursor reads its lease only while the lease keeps its
        // step, as `/search` does.
        let lease = match cursor {
            Some(Opened::Full(c)) => Some(search.leases().get(&c.lease, client)),
            Some(Opened::Key(k)) => Some(
                search
                    .leases()
                    .recall(&k.lease, &k.step, client)
                    .map(|(lease, _)| lease),
            ),
            None => None,
        }
        .transpose()
        .map_err(|e| search_error(e).field("lease"))?;
        let (first_run, catalogue) = {
            let store = reader.lock().expect("reader lock");
            (
                store.setting_i64(FIRST_RUN).map_err(internal)?,
                Catalogue::read(&store, &names).map_err(internal)?,
            )
        };
        let mut params = FacetParams::new(limits, first_run, !visibility.adult);
        // An API key's view also bounds the `source` facet's counts: its
        // public sources only, in `other` and `distinct` too.
        if visibility.public {
            params.sources = Some(crate::search::public_sources(&names));
        }
        // Disjunction edits the user's part only; the visibility clauses
        // hold in every pass. From the result cache (§8) when the
        // snapshot has them.
        let spec = FacetSpec {
            query: &shown,
            node: &base.node,
            filters: &base.visibility,
            params: &params,
            scope: &scope_of(visibility),
            sort,
            now: unix_now(),
            utc_offset: tz * 60,
        };
        let (cache, serving) = (search.cache(), search.index());
        let (got, _) = match &lease {
            Some(lease) => cache.facets_on(&serving, lease, &spec, &budget),
            None => cache.facets(&serving, &spec, &budget),
        }
        .map_err(timeout)?;
        let total = got.total;
        Ok(axum::Json(response(
            &got.facets,
            (&catalogue, viewer),
            ast.to_query(),
            first_run,
            total.value,
            total.approx,
            started.elapsed().as_secs_f64() * 1000.0,
        )))
    })
    .await?
}

/// `who` is the store's sources and the caller, for the `source` facet.
fn response(
    got: &Facets,
    who: (&Catalogue, Viewer),
    canonical: String,
    first_run: Option<i64>,
    total: usize,
    total_approx: bool,
    took_ms: f64,
) -> FacetsResponse {
    let (catalogue, viewer) = who;
    let term = |f: Facet, t: &lodestar_search::TermCounts| {
        // §18.7: a private source's name only to the admin session. A
        // withheld value counts as one not listed, wherever it ranked: in
        // `other` and `distinct`, a number without a name.
        let shown = |v: &&lodestar_search::ValueCount| {
            f != Facet::Source || catalogue.shows_plugin(&v.value, viewer)
        };
        let values: Vec<FacetValue> = t
            .values
            .iter()
            .filter(shown)
            .map(|v| FacetValue {
                count: v.count,
                excluded: v.excluded,
                label: v.label.clone(),
                selected: v.selected,
                value: v.value.clone(),
            })
            .collect();
        // A key's source facet counts public sources only
        // (`FacetParams::sources`).
        let withheld: u64 = if viewer == Viewer::Public {
            0
        } else {
            t.values.iter().filter(|v| !shown(v)).map(|v| v.count).sum()
        };
        TermFacet {
            approx: t.approx,
            distinct: t.distinct,
            other: t.other + withheld,
            partial: t.partial,
            stopped: t.stopped,
            values,
        }
    };
    let facets: BTreeMap<String, TermFacet> = got
        .terms
        .iter()
        .map(|(f, t)| (f.name().to_owned(), term(*f, t)))
        .collect();
    let source_names = facets
        .get(Facet::Source.name())
        .into_iter()
        .flat_map(|t| &t.values)
        .map(|v| {
            let name = catalogue
                .by_plugin(&v.value)
                .map_or_else(|| v.value.clone(), |e| e.name.clone());
            (v.value.clone(), name)
        })
        .collect();
    // Null, never zeros, until the swarm fields are indexed (M4).
    const { assert!(!SWARM_BUCKETS) };
    let buckets = SwarmBuckets {
        seeders: None,
        trackers: None,
    };
    FacetsResponse {
        backfill_before: first_run,
        buckets,
        canonical,
        facets,
        histograms: got
            .histograms
            .iter()
            .map(|(h, g)| {
                (
                    h.name().to_owned(),
                    Histogram {
                        approx: g.approx,
                        bins: g
                            .bins
                            .iter()
                            .map(|b| HistogramBin {
                                backfill: b.backfill,
                                count: b.count,
                                hi: b.hi,
                                lo: b.lo,
                            })
                            .collect(),
                        missing: g.missing,
                        unit: g.unit.as_str().to_owned(),
                    },
                )
            })
            .collect(),
        sample_rate: got.sample_rate,
        sampled: got.sampled(),
        source_names,
        stopped: got.stopped,
        took_ms,
        total,
        total_approx,
        unavailable: got.unavailable.clone(),
    }
}

#[cfg(test)]
mod tests {
    use lodestar_search::{TermCounts, ValueCount};

    use super::*;
    use crate::torrents::tests::catalogue;

    fn value(v: &str, count: u64) -> ValueCount {
        ValueCount {
            value: v.into(),
            count,
            selected: false,
            excluded: false,
            label: None,
        }
    }

    fn got() -> Facets {
        let source = TermCounts {
            values: ["dht", "prowlarr", "nyaa", "gone"]
                .into_iter()
                .zip([9, 5, 3, 1])
                .map(|(v, c)| value(v, c))
                .collect(),
            other: 2,
            distinct: 6,
            approx: false,
            partial: true,
            stopped: false,
        };
        let verified = TermCounts {
            values: vec![value("yes", 9), value("no", 1)],
            other: 0,
            distinct: 2,
            approx: false,
            partial: false,
            stopped: true,
        };
        Facets {
            terms: vec![(Facet::Source, source), (Facet::Verified, verified)],
            histograms: Vec::new(),
            sample_rate: None,
            unavailable: Vec::new(),
            matches: 10,
            matches_approx: false,
            stopped: false,
        }
    }

    fn listed(r: &FacetsResponse, f: &str) -> Vec<String> {
        r.facets[f].values.iter().map(|v| v.value.clone()).collect()
    }

    #[test]
    fn the_admin_sees_every_source_with_its_name() {
        let r = response(
            &got(),
            (&catalogue(), Viewer::Admin),
            String::new(),
            None,
            10,
            false,
            0.0,
        );
        assert_eq!(listed(&r, "source"), ["dht", "prowlarr", "nyaa", "gone"]);
        assert_eq!(r.facets["source"].distinct, 6);
        assert!(r.facets["source"].partial && !r.facets["verified"].partial);
        // A regex stop is its own flag, never `partial` (RX-1).
        assert!(r.facets["verified"].stopped && !r.facets["source"].stopped);
        assert_eq!(r.source_names["dht"], "Mainline DHT");
        assert_eq!(r.source_names["prowlarr"], "Prowlarr");
        // A plugin this build doesn't run shows by its id.
        assert_eq!(r.source_names["gone"], "gone");
        assert_eq!(listed(&r, "verified"), ["yes", "no"]);
    }

    #[test]
    fn a_public_caller_never_sees_a_private_source_name() {
        let r = response(
            &got(),
            (&catalogue(), Viewer::Public),
            String::new(),
            None,
            10,
            false,
            0.0,
        );
        assert_eq!(listed(&r, "source"), ["dht", "nyaa"]);
        // A key's source facet counts public sources only
        // (`FacetParams::sources`).
        assert_eq!(r.facets["source"].distinct, 6);
        assert_eq!(r.facets["source"].other, 2);
        let text = serde_json::to_string(&r).unwrap();
        for hidden in ["prowlarr", "Prowlarr", "gone"] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
        // Other facets are untouched.
        assert_eq!(listed(&r, "verified"), ["yes", "no"]);
    }
}
