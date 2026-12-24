//! The HTTP API (architecture §9, §12): `/api/v1`, JSON, behind a
//! session. M2 serves auth, query parsing, search and torrent
//! detail; facets, suggest, SSE and the rest arrive with their features.
//!
//! **Layout:** one module per domain, each with a `routes()` that
//! returns its `Router<ApiState>`, its session-protected half wrapped in
//! [`auth::protected`]. To add a domain, add a module, add one line to
//! [`router`].
//!
//! **Contract:** handlers take and return the typed DTOs in [`dto`],
//! and each module lists its handlers in an `ApiDoc` that [`openapi`]
//! merges into `/openapi.json` (see `README.md` for the pattern new
//! endpoints follow).
//!
//! **Errors:** every failure is an [`ApiError`], which renders the one
//! envelope `{ "error": { "code", "message", "field"?, "start"?, "end"? } }`
//! (see [`error`]). Use the extractors in [`extract`] rather than axum's
//! so bad requests get it too.
//!
//! **CSRF:** the session cookie is `SameSite=Strict`, every request that
//! changes state must be `application/json` (which a cross-site form
//! can't send without a CORS preflight we never grant), and a present
//! `Origin` must match `Host`.

pub mod alerts;
pub mod auth;
mod collections;
pub mod companions;
pub mod companions_guided;
mod compare;
mod digest;
mod discover;
pub mod dto;
pub mod error;
pub mod events;
pub mod export;
pub mod extract;
mod facets;
pub mod filters;
pub mod insights;
pub mod insights_workers;
pub mod jobs;
pub mod keys;
pub mod legal;
pub mod log_events;
pub mod logs;
pub mod openapi;
pub mod ops;
mod request_log;
mod saved;
mod search;
pub mod search_live;
pub mod settings;
mod suggest;
mod swarm;
pub mod system;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod torrents;
pub mod torznab;
pub mod updates;
pub mod upload;
mod user_items;
pub mod webhooks;
pub mod workers;

pub use digest::{Digest, DigestPeriod, digest};

use std::sync::{Arc, Mutex};

use axum::{Extension, Router};
use lodestar_search::SearchHandle;
use lodestar_store::{HotColumns, Store};

pub use auth::{Auth, require_session};
pub use error::{ApiError, ApiResult};
pub use extract::ClientIp;
pub(crate) use search::unix_now;
pub use search::{
    AdultVisibility, HiddenCountBudget, MATCHED_FILES, MAX_LIMIT, MAX_WINDOW, SEARCH_BUDGET,
    SEARCH_SLOT_WAIT, SEARCH_SLOTS, SearchGate,
};
pub use swarm::{ApiEvents, INTEREST_TOP};
pub use torrents::DrawerInterest;

#[derive(Clone, Debug)]
pub struct ApiState {
    pub auth: Arc<Auth>,
    /// `None` when search is turned off. Searches take its index once per
    /// request, so they follow an index swap (§8).
    pub index: Option<SearchHandle>,
    /// A read-only connection for detail and enrichment.
    pub reader: Arc<Mutex<Store>>,
    /// `None` when the filters API isn't served (tests, tools).
    pub filters: Option<Arc<filters::FiltersApi>>,
    /// Swarm stats for hits (§7); `None` without a scraper.
    pub hot: Option<Arc<HotColumns>>,
    /// Interest hints and Serve rollups; `None` in tests and tools.
    pub events: Option<Arc<dyn ApiEvents>>,
    /// `None` when the settings registry isn't served (tests, tools).
    pub settings: Option<Arc<dyn settings::SettingsApi>>,
    /// `None` when no pipeline runs (tests, tools).
    pub ops: Option<Arc<dyn ops::OpsApi>>,
    /// A read-write connection for user data: alerts, user
    /// items, collections and API keys (§7, §12). `None` when not
    /// served (tests, tools).
    pub user_data: Option<Arc<Mutex<Store>>>,
    /// "Show adult content" (§20.9), followed live; hidden by default.
    pub adult: AdultVisibility,
    /// `None` when Insights isn't served (tests, tools).
    pub insights: Option<Arc<dyn insights::InsightsSource>>,
}

/// The `/api/v1` routes. The server must give each request its peer's
/// `ConnectInfo<SocketAddr>`.
pub fn router(state: ApiState) -> Router {
    Router::new()
        // Add a module, add one line.
        .merge(auth::routes())
        .merge(search::routes())
        .merge(facets::routes())
        .merge(suggest::routes())
        .merge(torrents::routes())
        .merge(upload::routes())
        .merge(filters::routes())
        .merge(settings::routes())
        .merge(ops::routes())
        .merge(compare::routes())
        .merge(discover::routes())
        .merge(insights::routes())
        .merge(insights_workers::routes())
        .merge(digest::routes())
        .merge(events::routes())
        .merge(keys::routes())
        .merge(user_items::routes())
        .merge(collections::routes())
        .merge(saved::routes())
        .merge(jobs::routes())
        .merge(system::routes())
        .merge(updates::routes())
        .merge(alerts::routes())
        .merge(logs::routes())
        .merge(webhooks::routes())
        .merge(workers::routes())
        .merge(companions::routes())
        .merge(companions_guided::routes())
        .merge(torznab::routes())
        .merge(openapi::routes())
        // What `auth::protected` checks sessions against.
        .layer(Extension(auth::SessionAuth::of(&state)))
        // For open routes; `auth::protected` sets its own behind the
        // session guard, and this doesn't replace it.
        .method_not_allowed_fallback(error::wrong_method)
        .fallback(error::no_route)
        .layer(axum::middleware::from_fn(request_log::log))
        // Outermost, so error and refusal answers get it too.
        .layer(axum::middleware::map_response(not_stored))
        .with_state(state)
}

/// API answers aren't kept by the browser or a cache between it and the
/// server: `Cache-Control: no-store`, unless the handler chose its own
/// (the alerts feed, which feed readers poll).
pub async fn not_stored(mut resp: axum::response::Response) -> axum::response::Response {
    resp.headers_mut()
        .entry(axum::http::header::CACHE_CONTROL)
        .or_insert(axum::http::HeaderValue::from_static("no-store"));
    resp
}
