//! The process's summary and controls (architecture §9, §10.9, §10.10,
//! §18.8): `GET /stats`, `GET|PATCH /crawler`, `POST /crawler/pause` and
//! `/crawler/resume`, `GET /sources`, `PATCH /sources/{id}`, and
//! `GET|POST /network/check`.
//!
//! - **One source of truth.** The crawler's pause and intensity are the
//!   settings registry's `crawler.paused` and `crawler.intensity`: these
//!   routes change them through the registry exactly as
//!   `PATCH /settings/crawler` does (publishing `settings` on the
//!   `/events` hub when a save changes the section), then have the running
//!   pipeline apply and record them at once (the binary also follows the
//!   registry, so a change made either way takes effect and is recorded
//!   once).
//! - **Everything else** comes from the running pipeline through
//!   [`OpsApi`], which the server binary implements: this crate can't
//!   depend on it.
//! - **Security:** every route is behind a session; writes are
//!   same-origin JSON. Pause and resume need no password: they're an
//!   operational control, not a filter change.
//! - **Consent (§18.7):** the server refuses to enable a source until its
//!   class's condition holds (the binary checks it against the store;
//!   this crate only checks the password). In this build `restricted` and
//!   `overlay` need their consent text accepted exactly and the password,
//!   `account` needs its credentials, a saved address and the password,
//!   and `external` is refused (see `patchSource`).
//! - **What a source declares** (`credential_spec`, `config_schema`) is
//!   read-only and compiled in: it describes fields, never a value.
//! - **Credentials** (`PATCH /sources/{id}/credentials`) are taken in and
//!   never given back: no response, error or log line holds a value. The
//!   body is read by hand, so a malformed one is refused without quoting
//!   it.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Map, Value};
use utoipa::OpenApi;

use lodestar_store::unverified::{PurgeCursor, PurgeStep};

use crate::ApiState;
use crate::auth;
use crate::dto::error::ErrorEnvelope;
use crate::dto::jobs::{BackgroundJob, PurgeJob, PurgePreview, PurgeRequest, PurgeStage};
pub use crate::dto::ops::{
    CompanionNeed, CompanionNeedState, ConsentClass, CrawlAnswer, CrawlStart, CrawlerIntensity,
    CrawlerInterface, CrawlerPatch, CrawlerState, CrawlerStatus, CredentialField, CredentialKind,
    CredentialsPatch, DhtStatus, EgressCounts, EgressLive, EgressRoute, EgressSetting, EgressState,
    ExternalAddress, FetchStatus, FoundInterface, InterfaceState, NetworkCheck, PortMapping,
    ReachReason, RiskLevel, SamplingBlocked, SocksDns, Source, SourceAgents, SourceAttribution,
    SourceEgress, SourceHealth, SourceKind, SourceList, SourceListener, SourceNeed, SourcePatch,
    SourcePriority, SourceSchedule, SourceState, StatsResponse,
};
use crate::error::{ApiError, ApiResult, internal};
use crate::events::EventHub;
use crate::extract::{ClientIp, Json as JsonBody, Path, same_origin_json};
use crate::jobs::{Finisher, Job, Jobs, Stop};
use crate::settings::{SettingsApi, SettingsBatch, SettingsPatch, save_and_announce};
pub use lodestar_integrations::Secret;

/// The `/events` hub, when the server layers one.
type Hub = Option<Extension<Arc<EventHub>>>;

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(paths(
    stats,
    crawler,
    patch_crawler,
    crawl_start,
    answer_crawl_start,
    pause,
    resume,
    sources,
    source,
    source_listener,
    patch_source,
    patch_source_credentials,
    purge_source,
    preview_purge,
    network,
    restart_network
))]
pub(crate) struct ApiDoc;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The crawler's runtime state, beside the registry's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrawlerRuntime {
    pub since: i64,
    pub dht: Option<DhtStatus>,
    pub fetch: FetchStatus,
}

/// What these routes ask of the running process.
pub trait OpsApi: Send + Sync + fmt::Debug {
    fn crawler(&self) -> CrawlerRuntime;
    /// X-vpn-bind: the interface the crawl is limited to and its state;
    /// `None` (the default) for any route.
    fn crawler_interface(&self) -> Option<CrawlerInterface> {
        None
    }
    /// Whether this process runs in a container, and the network
    /// interfaces the crawl could be limited to, for the first crawl's
    /// question. Reads the system, so it's called off the async threads.
    fn network_here(&self) -> (bool, Vec<FoundInterface>) {
        (false, Vec::new())
    }
    /// Torrents in the store, from the count the process keeps (as
    /// `/stats`'s `stored_torrents`): no store read. `None` (the default)
    /// while the start-up count runs, or when nothing keeps one.
    fn stored_torrents(&self) -> Option<u64> {
        None
    }
    /// Applies the registry's `crawler` section as it is *now* (pause,
    /// and the intensity's event), after a save. It reads the section
    /// under the same lock every change takes, so concurrent saves leave
    /// the process as the registry says, whatever order they finish in.
    /// Recording an event is best effort: the change applies regardless.
    fn sync_crawler(&self) -> BoxFuture<'_, ()>;
    fn stats(&self) -> BoxFuture<'_, StatsResponse>;
    fn sources(&self) -> BoxFuture<'_, Result<Vec<Source>, OpsError>>;
    /// The consent class of source `id`, `None` for an unknown id. The
    /// default reads [`OpsApi::sources`]; an implementation that knows
    /// the class without building every source's row answers from that.
    fn source_consent(&self, id: u8) -> BoxFuture<'_, Result<Option<ConsentClass>, OpsError>> {
        Box::pin(async move {
            Ok(self
                .sources()
                .await?
                .into_iter()
                .find(|s| s.id == id)
                .map(|s| s.consent))
        })
    }
    /// Applies `patch` (its not-yet-editable fields already refused, its
    /// egress and schedule already checked, its schedule canonical).
    /// `password_confirmed` says the route checked `patch.password`; the
    /// implementation refuses to enable a Restricted or Overlay source,
    /// or to change any source's egress, without it
    /// ([`OpsError::PasswordRequired`]). The route itself asks for it
    /// before an Account source's `config` changes.
    fn patch_source(
        &self,
        id: u8,
        patch: SourcePatch,
        password_confirmed: bool,
    ) -> BoxFuture<'_, Result<Source, OpsError>>;
    /// Stores (`Some`) or removes (`None`) the source's credentials,
    /// sealed. Never returns, logs or quotes a value. The route checked
    /// the admin password when any value is stored. `shown` is the
    /// `endpoints` the user saw: others now, and nothing is changed
    /// ([`OpsError::AddressesChanged`]).
    fn patch_source_credentials(
        &self,
        id: u8,
        changes: Vec<(String, Option<Secret>)>,
        shown: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<Source, OpsError>>;
    /// Hands the source an address (`config`, its settings) with the
    /// credential for it (its name and value) and `row`, a settings row that
    /// names who did, in one transaction: a companion's hand-over, never a
    /// route's. `false`, with nothing written, when its saved settings
    /// aren't `expected` any more. A process without sources (the default)
    /// knows none.
    fn hand_over_source(
        &self,
        _id: u8,
        _expected: Option<String>,
        _config: String,
        _credential: (&'static str, Secret),
        _row: (&'static str, String),
    ) -> BoxFuture<'_, Result<bool, OpsError>> {
        Box::pin(async { Err(OpsError::UnknownSource) })
    }
    /// Starts purging the source (SRC-14b), or starts an unfinished
    /// purge over: turns it off, records the purge, stops its plugin and
    /// drops its queued keys. Returns its manifest id and the keys
    /// dropped. Refused without `password_confirmed`. A process without
    /// sources (the default) knows none.
    fn begin_purge(
        &self,
        _id: u8,
        _password_confirmed: bool,
    ) -> BoxFuture<'_, Result<(String, u64), OpsError>> {
        Box::pin(async { Err(OpsError::UnknownSource) })
    }
    /// One step of the purge, in one transaction.
    fn purge_step(
        &self,
        _id: u8,
        _from: PurgeCursor,
    ) -> BoxFuture<'_, Result<PurgeStep, OpsError>> {
        Box::pin(async { Err(OpsError::UnknownSource) })
    }
    /// What purging the source would remove now, changing nothing. A
    /// process without sources knows none.
    fn purge_preview(&self, _id: u8) -> BoxFuture<'_, Result<PurgePreview, OpsError>> {
        Box::pin(async { Err(OpsError::UnknownSource) })
    }
    /// Ends it: the source Purged with its credentials, consent and
    /// settings dropped, then the snapshots scrubbed. Returns the
    /// snapshots scrubbed and those left for later.
    fn finish_purge(&self, _id: u8) -> BoxFuture<'_, Result<(u64, u64), OpsError>> {
        Box::pin(async { Err(OpsError::UnknownSource) })
    }
    fn network(&self) -> NetworkCheck;
    fn restart_network_check(&self) -> Result<NetworkCheck, OpsError>;
}

/// Why an operation was refused. Its `Debug` leaves out a consent
/// version, which holds every address (they can be per-user ones).
#[derive(Clone, PartialEq, Eq)]
pub enum OpsError {
    UnknownSource,
    /// Enabling the source needs an acknowledgement of its class at this
    /// version (none, a wrong one or a stale one was sent).
    ConsentRequired {
        class: ConsentClass,
        version: String,
    },
    /// Enabling this source needs the admin password.
    PasswordRequired,
    /// Enabling the source needs its credentials stored first.
    CredentialsRequired,
    /// The source's addresses aren't the ones the user was shown.
    AddressesChanged,
    /// A credential change was refused; the reason names a rule, never a
    /// value.
    BadCredential(String),
    /// A setting was refused: `code` and `field` name it, `message`
    /// says why (never quoting a secret).
    Invalid {
        code: &'static str,
        field: &'static str,
        message: String,
    },
    /// The interface or bind-address route, which isn't offered.
    RouteUnavailable,
    /// The network check was restarted too recently.
    RateLimited {
        retry_after_secs: u64,
    },
    /// Logged, never shown.
    Internal(String),
}

impl std::fmt::Debug for OpsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpsError::UnknownSource => f.write_str("UnknownSource"),
            OpsError::ConsentRequired { class, .. } => f
                .debug_struct("ConsentRequired")
                .field("class", class)
                .finish_non_exhaustive(),
            OpsError::PasswordRequired => f.write_str("PasswordRequired"),
            OpsError::CredentialsRequired => f.write_str("CredentialsRequired"),
            OpsError::AddressesChanged => f.write_str("AddressesChanged"),
            OpsError::BadCredential(r) => f.debug_tuple("BadCredential").field(r).finish(),
            OpsError::Invalid {
                code,
                field,
                message,
            } => f
                .debug_struct("Invalid")
                .field("code", code)
                .field("field", field)
                .field("message", message)
                .finish(),
            OpsError::RouteUnavailable => f.write_str("RouteUnavailable"),
            OpsError::RateLimited { retry_after_secs } => f
                .debug_struct("RateLimited")
                .field("retry_after_secs", retry_after_secs)
                .finish(),
            OpsError::Internal(e) => f.debug_tuple("Internal").field(e).finish(),
        }
    }
}

fn class_name(c: ConsentClass) -> &'static str {
    match c {
        ConsentClass::None => "none",
        ConsentClass::External => "external",
        ConsentClass::Account => "account",
        ConsentClass::Restricted => "restricted",
        ConsentClass::Overlay => "overlay",
    }
}

impl From<OpsError> for ApiError {
    fn from(e: OpsError) -> ApiError {
        match e {
            OpsError::UnknownSource => unknown_source(),
            // The version isn't quoted: it holds every address the source
            // contacts, which can be a per-user one. `GET /sources` gives it.
            OpsError::ConsentRequired { class, version: _ } => {
                let name = class_name(class);
                ApiError::new(
                    StatusCode::CONFLICT,
                    "consent_required",
                    format!(
                        "Enabling this source needs your consent: its class is \"{name}\". \
                         Show what it contacts (its endpoints) and the consent text, then send \
                         \"consent\": \"{name}\" and the \"consent_version\" GET /sources \
                         gives for it."
                    ),
                )
                .field("consent")
            }
            OpsError::PasswordRequired => auth::confirm_required(),
            OpsError::CredentialsRequired => ApiError::new(
                StatusCode::CONFLICT,
                "credentials_required",
                "This source signs in to an account. Save its credentials first, then enable it.",
            )
            .field("credentials"),
            // The addresses aren't quoted: they can be per-user ones.
            OpsError::AddressesChanged => ApiError::new(
                StatusCode::CONFLICT,
                "addresses_changed",
                "This source's address changed since it was shown. Nothing was changed. Look at \
                 its endpoints again (GET /sources), then confirm.",
            )
            .field("endpoints"),
            OpsError::BadCredential(reason) => ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_credentials",
                format!("The credentials weren't saved: {reason}."),
            )
            .field("credentials"),
            OpsError::Invalid {
                code,
                field,
                message,
            } => ApiError::bad_request(code, message).field(field),
            OpsError::RouteUnavailable => route_unavailable(),
            OpsError::RateLimited { retry_after_secs } => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                format!("The network check was just restarted. Try again in {retry_after_secs} s."),
            ),
            OpsError::Internal(e) => internal(format!("ops: {e}")),
        }
    }
}

fn unknown_source() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "unknown_source",
        "There's no such source.",
    )
}

/// The routes: all behind a session.
pub fn routes() -> Router<ApiState> {
    auth::protected(
        Router::new()
            .route("/stats", get(stats))
            .route("/crawler", get(crawler).patch(patch_crawler))
            .route("/crawler/start", get(crawl_start).post(answer_crawl_start))
            .route("/crawler/pause", post(pause))
            .route("/crawler/resume", post(resume))
            .route("/sources", get(sources))
            .route("/sources/{id}", get(source).patch(patch_source))
            .route("/sources/{id}/listener", post(source_listener))
            .route(
                "/sources/{id}/credentials",
                axum::routing::patch(patch_source_credentials),
            )
            .route("/network/check", get(network).post(restart_network)),
    )
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "ops_unavailable",
        "The crawler isn't running in this process.",
    )
}

fn ops(s: &ApiState) -> ApiResult<Arc<dyn OpsApi>> {
    s.ops.clone().ok_or_else(unavailable)
}

fn registry(s: &ApiState) -> ApiResult<Arc<dyn SettingsApi>> {
    s.settings.clone().ok_or_else(unavailable)
}

/// The crawler's status: the registry's pause and intensity, and the
/// pipeline's runtime state.
async fn status(s: &ApiState) -> ApiResult<CrawlerStatus> {
    let (ops, settings) = (ops(s)?, registry(s)?);
    let values = tokio::task::spawn_blocking(move || settings.section("crawler"))
        .await
        .map_err(internal)?
        .ok_or_else(|| internal("settings: no crawler section"))?;
    let field = |name: &str| {
        values
            .fields
            .get(name)
            .ok_or_else(|| internal(format!("settings: no crawler.{name}")))
    };
    let paused = field("paused")?
        .value
        .as_bool()
        .ok_or_else(|| internal("settings: crawler.paused isn't a bool"))?;
    let intensity = field("intensity")?;
    let intensity_env = intensity.env.clone();
    let intensity: CrawlerIntensity =
        serde_json::from_value(intensity.value.clone()).map_err(internal)?;
    let rt = ops.crawler();
    let interface = ops.crawler_interface();
    let vpn_down = interface
        .as_ref()
        .is_some_and(|i| i.state == InterfaceState::Down);
    let waiting = s.auth.crawl_wait();
    Ok(CrawlerStatus {
        dht: rt.dht,
        fetch: rt.fetch,
        interface,
        intensity,
        intensity_env,
        paused,
        since: rt.since,
        waiting,
        state: if waiting.is_some() {
            CrawlerState::Waiting
        } else if vpn_down {
            CrawlerState::VpnDown
        } else if paused {
            CrawlerState::Paused
        } else {
            CrawlerState::Running
        },
    })
}

/// Saves one `crawler` field through the registry, as
/// `PATCH /settings/crawler` would, and publishes `settings` on the
/// `/events` hub when it changed something (a no-op pause changes
/// nothing, so it publishes nothing).
async fn save(s: &ApiState, hub: Hub, field: &str, value: Value) -> ApiResult<()> {
    let settings = registry(s)?;
    let mut patch = Map::new();
    patch.insert(field.to_string(), value);
    let batch = SettingsBatch(BTreeMap::from([(
        "crawler".to_string(),
        SettingsPatch(patch),
    )]));
    let hub = hub.map(|Extension(h)| h);
    tokio::task::spawn_blocking(move || {
        save_and_announce(settings.as_ref(), hub.as_deref(), batch)
    })
    .await
    .map_err(internal)?
    .map_err(|f| ApiError::from(f.error))?;
    Ok(())
}

/// The global bar's summary: searchable and stored torrents, harvest
/// and fetch rates, queue depth, index lag, disk, uptime. Unmeasurable
/// values are null, never 0.
#[utoipa::path(
    operation_id = "getStats",
    get,
    path = "/stats",
    tag = "crawler",
    responses((status = 200, body = StatsResponse))
)]
pub(crate) async fn stats(State(s): State<ApiState>) -> ApiResult<Json<StatsResponse>> {
    Ok(Json(ops(&s)?.stats().await))
}

/// The crawler: running or paused (and since when), its intensity, the
/// DHT node and the fetch pool.
#[utoipa::path(
    operation_id = "getCrawler",
    get,
    path = "/crawler",
    tag = "crawler",
    responses((status = 200, body = CrawlerStatus))
)]
pub(crate) async fn crawler(State(s): State<ApiState>) -> ApiResult<Json<CrawlerStatus>> {
    status(&s).await.map(Json)
}

/// Sets the crawler's intensity at once: the same setting as
/// `crawler.intensity` in `/settings/crawler`, refused the same way when
/// an environment variable sets it. With `dht.preset_slots` on, new
/// lookups start only within the new preset's count at once, and lookups
/// already running finish, so the running count settles there; the query
/// rate and outstanding cap follow at once; the slot count, sized from the
/// intensity the node starts with, follows only after a restart.
#[utoipa::path(
    operation_id = "patchCrawler",
    patch,
    path = "/crawler",
    tag = "crawler",
    request_body = CrawlerPatch,
    responses((status = 200, body = CrawlerStatus))
)]
pub(crate) async fn patch_crawler(
    State(s): State<ApiState>,
    hub: Hub,
    headers: HeaderMap,
    JsonBody(body): JsonBody<CrawlerPatch>,
) -> ApiResult<Json<CrawlerStatus>> {
    same_origin_json(&headers)?;
    let ops = ops(&s)?;
    let value = serde_json::to_value(body.intensity).map_err(internal)?;
    save(&s, hub, "intensity", value).await?;
    ops.sync_crawler().await;
    status(&s).await.map(Json)
}

/// The question before the first crawl: whether it waits for an answer,
/// and what the page that asks it shows. A new instance contacts no DHT
/// node, peer or tracker until it's answered.
#[utoipa::path(
    operation_id = "getCrawlStart",
    get,
    path = "/crawler/start",
    tag = "crawler",
    responses((status = 200, body = CrawlStart))
)]
pub(crate) async fn crawl_start(State(s): State<ApiState>) -> ApiResult<Json<CrawlStart>> {
    // An answer being given ends first: a page whose reply got lost asks
    // here what holds.
    let _turn = s.auth.answering.lock().await;
    start_view(&s).await.map(Json)
}

async fn start_view(s: &ApiState) -> ApiResult<CrawlStart> {
    let ops = ops(s)?;
    let waiting = s.auth.crawl_question_open();
    let (container, mut interfaces) = tokio::task::spawn_blocking(move || ops.network_here())
        .await
        .map_err(internal)?;
    if !waiting {
        interfaces.clear();
    }
    interfaces.sort_by(|a, b| (!a.vpn, &a.name).cmp(&(!b.vpn, &b.name)));
    Ok(CrawlStart {
        waiting,
        restart_required: s.auth.crawl_waits_for_restart(),
        container,
        interfaces,
    })
}

/// Answers the question and starts the first crawl. One call is enough for
/// a setup without a browser: `{"vpn": false}` after `POST /setup`. With
/// `interface` the crawl is limited to it, which takes a restart:
/// `restart_required` is then true, and nothing crawls before. Answered
/// already, or never asked: it changes nothing, and `409
/// already_answered` says so for an `interface` the crawl isn't limited to.
/// Stopping the crawl later is `POST /crawler/pause`.
#[utoipa::path(
    operation_id = "answerCrawlStart",
    post,
    path = "/crawler/start",
    tag = "crawler",
    request_body = CrawlAnswer,
    responses((status = 200, body = CrawlStart))
)]
pub(crate) async fn answer_crawl_start(
    State(s): State<ApiState>,
    hub: Hub,
    headers: HeaderMap,
    JsonBody(body): JsonBody<CrawlAnswer>,
) -> ApiResult<Json<CrawlStart>> {
    same_origin_json(&headers)?;
    let ops = ops(&s)?;
    let chosen = body.interface.filter(|i| !i.is_empty());
    if chosen.is_some() && !body.vpn {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "interface_without_vpn",
            "An interface goes with \"vpn\": true. Leave it out to crawl over any connection.",
        ));
    }
    // In a task of its own, so a client that goes away can't leave an
    // answer half given: it runs to its end and keeps its turn until then.
    tokio::spawn(answer(s, hub, ops, body.vpn, chosen))
        .await
        .map_err(internal)?
        .map(Json)
}

async fn answer(
    s: ApiState,
    hub: Hub,
    ops: Arc<dyn OpsApi>,
    vpn: bool,
    chosen: Option<String>,
) -> ApiResult<CrawlStart> {
    // One answer at a time: another's interface mustn't be saved between
    // this one's look at it and its release of the crawl.
    let _turn = s.auth.answering.lock().await;
    let running = ops.crawler_interface().map(|i| i.interface);
    let mut mine = false;
    if s.auth.crawl_question_open() {
        // The interface first: an answer without it could crawl over the
        // usual route.
        if let Some(name) = &chosen {
            save(&s, hub, "interface", Value::String(name.clone())).await?;
        }
        // One saved now, or in Settings before the answer, applies at the
        // next start: until then this process would crawl without it.
        let now = saved_interface(&s).await? == running;
        let auth = s.auth.clone();
        mine = tokio::task::spawn_blocking(move || auth.answer_first_crawl(vpn, now))
            .await
            .map_err(internal)?
            .map_err(|e| auth::auth_error(e, "vpn"))?;
        ops.sync_crawler().await;
    }
    if !mine && chosen.is_some() {
        // Answered before. Never a success for an interface the crawl isn't
        // limited to, now or from the restart it waits for.
        let limited = if s.auth.crawl_waits_for_restart() {
            saved_interface(&s).await?
        } else {
            running
        };
        if limited != chosen {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "already_answered",
                "This was answered before, and the crawl isn't limited to that interface. Choose \
                 it in Settings, under Crawler, then restart Lodestar.",
            ));
        }
    }
    start_view(&s).await
}

/// The registry's `crawler.interface`; `None` for any route.
async fn saved_interface(s: &ApiState) -> ApiResult<Option<String>> {
    let settings = registry(s)?;
    let values = tokio::task::spawn_blocking(move || settings.section("crawler"))
        .await
        .map_err(internal)?
        .ok_or_else(|| internal("settings: no crawler section"))?;
    let value = values
        .fields
        .get("interface")
        .and_then(|f| f.value.as_str().map(str::to_owned));
    Ok(value.filter(|i| !i.is_empty()))
}

async fn set_paused(
    s: ApiState,
    hub: Hub,
    headers: HeaderMap,
    paused: bool,
) -> ApiResult<Json<CrawlerStatus>> {
    same_origin_json(&headers)?;
    let ops = ops(&s)?;
    save(&s, hub, "paused", Value::Bool(paused)).await?;
    ops.sync_crawler().await;
    status(&s).await.map(Json)
}

/// Pauses harvesting and metadata fetching. The DHT node keeps answering
/// other nodes, fetches in flight finish, and indexing goes on. The
/// pause survives a restart. Pausing a paused crawler changes nothing.
#[utoipa::path(
    operation_id = "pauseCrawler",
    post,
    path = "/crawler/pause",
    tag = "crawler",
    responses((status = 200, body = CrawlerStatus))
)]
pub(crate) async fn pause(
    State(s): State<ApiState>,
    hub: Hub,
    headers: HeaderMap,
) -> ApiResult<Json<CrawlerStatus>> {
    set_paused(s, hub, headers, true).await
}

/// Resumes harvesting and fetching where they stopped.
#[utoipa::path(
    operation_id = "resumeCrawler",
    post,
    path = "/crawler/resume",
    tag = "crawler",
    responses((status = 200, body = CrawlerStatus))
)]
pub(crate) async fn resume(
    State(s): State<ApiState>,
    hub: Hub,
    headers: HeaderMap,
) -> ApiResult<Json<CrawlerStatus>> {
    set_paused(s, hub, headers, false).await
}

/// Every source plugin of this build: kind, consent class, stored state,
/// priority and health.
#[utoipa::path(
    operation_id = "listSources",
    get,
    path = "/sources",
    tag = "crawler",
    responses((status = 200, body = SourceList))
)]
pub(crate) async fn sources(State(s): State<ApiState>) -> ApiResult<Json<SourceList>> {
    let sources = ops(&s)?.sources().await?;
    Ok(Json(SourceList { sources }))
}

/// One source, as `GET /sources` lists it.
#[utoipa::path(
    operation_id = "getSource",
    get,
    path = "/sources/{id}",
    tag = "crawler",
    params(("id" = u8, Path, description = "The source's id, as `GET /sources` lists it.")),
    responses((status = 200, body = Source))
)]
pub(crate) async fn source(
    State(s): State<ApiState>,
    Path(id): Path<u8>,
) -> ApiResult<Json<Source>> {
    ops(&s)?
        .sources()
        .await?
        .into_iter()
        .find(|s| s.id == id)
        .map(Json)
        .ok_or_else(unknown_source)
}

/// Names the one listener on this computer that a source was refused at,
/// so `POST /settings/listener/approve` can approve it for its port, as
/// after a connection test. Nothing is sent to it, and nothing is taken
/// from the request: the address is the source's saved one. `listener` is
/// left out while the source's last check wasn't refused as
/// `listener_untrusted`, while its settings wait for a restart, and when
/// there isn't one listener there to name.
#[utoipa::path(
    operation_id = "nameSourceListener",
    post,
    path = "/sources/{id}/listener",
    tag = "crawler",
    params(("id" = u8, Path, description = "The source's id, as `GET /sources` lists it.")),
    responses(
        (status = 200, body = SourceListener),
        (status = 403, body = ErrorEnvelope, description = "`cross_origin`."),
        (status = 404, body = ErrorEnvelope, description = "`unknown_source`."),
        (status = 415, body = ErrorEnvelope, description = "`unsupported_media_type`: not `application/json`."),
        (status = 429, body = ErrorEnvelope, description = "`tests_busy`: four connection tests are running already; try again shortly."),
    )
)]
pub(crate) async fn source_listener(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<u8>,
) -> ApiResult<Json<SourceListener>> {
    same_origin_json(&headers)?;
    let _permit = crate::settings::test_permit()?;
    let source = ops(&s)?
        .sources()
        .await?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(unknown_source)?;
    let untrusted = lodestar_integrations::net::ListenerRefusal::Untrusted.code();
    let refused = source.health.running
        && !source.restart_required
        && source.health.last_failure.as_deref() == Some(untrusted);
    // One saved address: with several, which one was refused isn't known.
    let listener = match (refused, source.endpoints.as_slice()) {
        (true, [url]) => {
            let (api, url) = (registry(&s)?, url.clone());
            tokio::task::spawn_blocking(move || api.listener_named(&url))
                .await
                .map_err(internal)?
        }
        _ => None,
    };
    Ok(Json(SourceListener { listener }))
}

/// Most windows a source's schedule holds.
pub const MAX_WINDOWS: usize = 8;

/// The largest `config` `PATCH /sources/{id}` takes, in bytes, as JSON.
pub const MAX_CONFIG_BYTES: usize = 16 * 1024;

/// A schedule window, `HH:MM-HH:MM`, as minutes since local midnight
/// (`start`, `end`); `24:00` isn't a time, so `00:00` ends a day.
pub fn parse_window(text: &str) -> Option<(u16, u16)> {
    fn minute(t: &str) -> Option<u16> {
        let (h, m) = t.split_once(':')?;
        if h.len() != 2 || m.len() != 2 || !(h.bytes().chain(m.bytes())).all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
        (h < 24 && m < 60).then_some(h * 60 + m)
    }
    let (a, b) = text.split_once('-')?;
    Some((minute(a)?, minute(b)?))
}

/// The text of a window [`parse_window`] reads.
pub fn window_text(start: u16, end: u16) -> String {
    format!(
        "{:02}:{:02}-{:02}:{:02}",
        start / 60,
        start % 60,
        end / 60,
        end % 60
    )
}

/// A SOCKS5 proxy's `host:port`: a DNS name, an IPv4 literal or a
/// bracketed IPv6 literal, and a port from 1. The host comes back without
/// brackets.
pub fn parse_proxy(text: &str) -> Option<(String, u16)> {
    let (host, port) = text.rsplit_once(':')?;
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok().filter(|p| *p != 0)?;
    // Not the unspecified address (this machine), multicast or broadcast.
    // An IPv4-mapped address is judged as the IPv4 address it carries
    // (`[::ffff:0.0.0.0]` connects to this machine too), as
    // `lodestar_sources::egress::usable_proxy` judges it.
    let usable = |ip: std::net::IpAddr| {
        let ip = match ip {
            std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, std::net::IpAddr::V4),
            std::net::IpAddr::V4(_) => ip,
        };
        !ip.is_unspecified()
            && !ip.is_multicast()
            && ip != std::net::IpAddr::V4(std::net::Ipv4Addr::BROADCAST)
    };
    if let Some(v6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return v6
            .parse::<std::net::Ipv6Addr>()
            .ok()
            .filter(|a| usable((*a).into()))
            .map(|a| (a.to_string(), port));
    }
    if let Ok(v4) = host.parse::<std::net::Ipv4Addr>() {
        return usable(v4.into()).then(|| (host.to_string(), port));
    }
    // A DNS name: labels of 1–63 letters, digits and hyphens (not at
    // either end), 253 bytes in all, not all digits.
    let name = host.strip_suffix('.').unwrap_or(host);
    let ok = !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        // Not a number in disguise: an all-digit or `0x` last label is
        // an address to `getaddrinfo` (`127.1`, `0x7f000001`).
        && !name.split('.').next_back().is_some_and(|l| {
            l.bytes().all(|b| b.is_ascii_digit()) || l.to_ascii_lowercase().starts_with("0x")
        });
    ok.then(|| (name.to_ascii_lowercase(), port))
}

/// `409 route_unavailable`: the interface and bind-address routes.
fn route_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "route_unavailable",
        "Choosing a network interface or a local address isn't offered yet: DNS lookups \
         would still leave outside it. Run Lodestar's whole container through your VPN, or \
         use the VPN's SOCKS5 proxy.",
    )
    .field("egress.route")
}

fn invalid(code: &'static str, field: &'static str, message: &'static str) -> ApiError {
    ApiError::bad_request(code, message).field(field)
}

/// Checks a route as a source's settings do, for `/sources/{id}` and
/// `/companions/{id}/egress` alike: the interface and bind-address routes
/// are refused (`409 route_unavailable`); a direct route takes no proxy or
/// DNS choice; a SOCKS5 route needs a usable `host:port`. Errors name the
/// field, never the value.
pub(crate) fn check_egress(e: &EgressSetting) -> ApiResult<()> {
    match e.route {
        EgressRoute::Interface | EgressRoute::BindAddress => Err(route_unavailable()),
        EgressRoute::Direct if e.proxy.is_some() || e.dns.is_some() => Err(invalid(
            "invalid_egress",
            if e.proxy.is_some() {
                "egress.proxy"
            } else {
                "egress.dns"
            },
            "A direct route takes no proxy or DNS choice.",
        )),
        EgressRoute::Direct => Ok(()),
        EgressRoute::Socks5 if e.proxy.as_deref().and_then(parse_proxy).is_none() => Err(invalid(
            "invalid_egress",
            "egress.proxy",
            "Give the SOCKS5 proxy as host:port, such as 10.8.0.1:1080 or gluetun:1080.",
        )),
        EgressRoute::Socks5 => Ok(()),
    }
}

/// Checks the settings part of `body` and puts its schedule in canonical
/// form, so the implementation stores what it was given only once it's
/// valid.
fn check_settings(body: &mut SourcePatch) -> ApiResult<()> {
    if let Some(e) = &body.egress {
        check_egress(e)?;
    }
    if let Some(windows) = &mut body.schedule {
        if windows.len() > MAX_WINDOWS {
            return Err(invalid(
                "invalid_schedule",
                "schedule",
                "A schedule holds at most 8 windows.",
            ));
        }
        for w in windows.iter_mut() {
            let Some((start, end)) = parse_window(w.trim()) else {
                return Err(invalid(
                    "invalid_schedule",
                    "schedule",
                    "Give each window as HH:MM-HH:MM, such as 01:00-07:00.",
                ));
            };
            *w = window_text(start, end);
        }
    }
    if let Some(config) = &body.config {
        if !config.is_object() {
            return Err(invalid(
                "invalid_config",
                "config",
                "Send the settings as a JSON object, as the source's settings form describes.",
            ));
        }
        if config.to_string().len() > MAX_CONFIG_BYTES {
            return Err(invalid(
                "invalid_config",
                "config",
                "The settings are over 16 KiB.",
            ));
        }
    }
    if body.agents == Some(0) {
        return Err(invalid(
            "invalid_agents",
            "agents",
            "A source needs at least one agent; disable it to stop it.",
        ));
    }
    Ok(())
}

/// Enables or disables a source, or sets its priority. A priority
/// applies at once; enabling or disabling at the next start.
///
/// A `none` source is a toggle. A `restricted` or `overlay` source is
/// turned on only when the request sends `"consent"` naming its class and
/// the `"consent_version"` `GET /sources` gives for it, exactly, unless an
/// acceptance of that version is already stored, and the admin
/// `"password"` every time: otherwise `409 consent_required` or `428
/// confirm_required`, and nothing is saved. A new consent text or address
/// list changes the version, and the source asks again. An `account`
/// source is turned on only with its credentials stored (`409
/// credentials_required`), an address in its `endpoints` (`400
/// invalid_setting` on `enabled` without one) and the admin `"password"`
/// every time, and the `"endpoints"` you showed (`400 invalid_setting` on
/// `endpoints` without them): if they've changed since, nothing is saved
/// (`409 addresses_changed`). Enabling an `external`
/// source is refused with `400 invalid_setting` on `enabled`, before its
/// consent or acknowledgement is looked at, whatever the request sends:
/// this version can't turn it on yet. A `"password"` sent with the enable is checked first (`401` when it's
/// wrong). `needs` and `credential_spec` say what the source needs, and
/// credentials can be stored and removed meanwhile (`PATCH
/// /sources/{id}/credentials`). Disabling works for every class.
///
/// Agents, egress and the schedule apply at the next start; changing
/// egress needs the admin `"password"` (`428 confirm_required`), and the
/// `interface` and `bind_address` routes are refused (`409
/// route_unavailable`). `config` sets the source's settings, for a source
/// whose `editable` lists it: a JSON object of at most 16 KiB, shaped by
/// its `config_schema`, that the source's own rules check (`400
/// invalid_config` names the rule, never a value). Changing an `account`
/// source's `config` needs the admin `"password"` (`428
/// confirm_required`, `401` when it's wrong). It applies at the next
/// start; a torrent cache whose new list holds an address its
/// acknowledgement doesn't is switched off there.
///
/// A saved credential is only ever sent where it was saved for. A route
/// to another proxy, or to none, removes the proxy's login; an indexer
/// manager's `config` with another address removes its API key. A route
/// through another proxy, or a proxy switched on or off, also removes the
/// credentials of a source with an address that isn't `https`, because the
/// proxy could read them. An `account` source that loses what it needs is
/// turned off. `credentials_removed` names what went: enter it
/// again with `PATCH /sources/{id}/credentials`. A purge isn't a field:
/// it's `POST /sources/{id}/purge` (`409 not_editable` here).
#[utoipa::path(
    operation_id = "patchSource",
    patch,
    path = "/sources/{id}",
    tag = "crawler",
    params(("id" = u8, Path, description = "The source's id, as `GET /sources` lists it.")),
    request_body = SourcePatch,
    responses((status = 200, body = Source))
)]
pub(crate) async fn patch_source(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<u8>,
    JsonBody(mut body): JsonBody<SourcePatch>,
) -> ApiResult<Json<Source>> {
    same_origin_json(&headers)?;
    let ops = ops(&s)?;
    if let Some(field) = body.not_yet_editable() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_editable",
            "Purge a source with POST /sources/{id}/purge, which runs as a job.",
        )
        .field(field));
    }
    check_settings(&mut body)?;
    // The password is checked before anything is written. A route
    // change always needs it: the route is what keeps a source's traffic
    // on the VPN. So does a settings change on an `account` source. With
    // an enable, whether the source needs it
    // (Account, Restricted and Overlay, every time) is the implementation's to
    // decide.
    let password = body.password.take();
    let account_config = body.config.is_some() && is_account(ops.as_ref(), id).await?;
    let needs_check = body.egress.is_some()
        || account_config
        || (body.enabled == Some(true) && password.as_deref().is_some_and(|p| !p.is_empty()));
    if needs_check {
        auth::confirm_fresh_password(&s.auth, ip, password).await?;
    }
    let confirmed = needs_check;
    Ok(Json(ops.patch_source(id, body, confirmed).await?))
}

/// Whether source `id` is of the `account` class. An unknown id is
/// `false`: the patch itself answers `404` for it.
async fn is_account(ops: &dyn OpsApi, id: u8) -> ApiResult<bool> {
    Ok(ops.source_consent(id).await? == Some(ConsentClass::Account))
}

/// The `reason` on a refusal to turn a source on that came after
/// `PATCH /sources/{id}/credentials` stored its values: they stay stored.
pub const CREDENTIALS_SAVED: &str = "credentials_saved";

/// Stores or removes a source's credentials: each name maps to a value
/// (stored, sealed with the install's key) or `null` (removed). A value
/// is stored only under a name the source's `credential_spec` lists, or
/// one of the two SOCKS5 names; any name can be removed. Values are never
/// returned: the response lists the names stored. Storing a value needs
/// the admin `"password"` (`428 confirm_required`, `401` when it's
/// wrong); removing one doesn't. Removing what an enabled `account`
/// source needs disables it. `400 invalid_credentials`
/// names the rule a change broke, never a name or a value.
///
/// `"enabled": true` then turns the source on, as `PATCH /sources/{id}`
/// with `"enabled": true` and the password would, so one password check
/// covers both: it always needs the password, checked before anything is
/// written. An `account` source needs the `"endpoints"` you showed with
/// it: without them (`400 invalid_setting`), or if they've changed since
/// (`409 addresses_changed`), nothing is stored. A refusal to turn it
/// on leaves the values stored and says so with `"reason": "credentials_saved"` when a value was stored; any
/// other refusal changed nothing. It sends no consent: a `restricted` or
/// `overlay` source's acknowledgement is given with `PATCH
/// /sources/{id}` (its `consent`, `consent_version` and the password),
/// so a `409 consent_required` here means turning it on there.
#[utoipa::path(
    operation_id = "patchSourceCredentials",
    patch,
    path = "/sources/{id}/credentials",
    tag = "crawler",
    params(("id" = u8, Path, description = "The source's id, as `GET /sources` lists it.")),
    request_body = CredentialsPatch,
    responses((status = 200, body = Source))
)]
pub(crate) async fn patch_source_credentials(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<u8>,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult<Json<Source>> {
    same_origin_json(&headers)?;
    let ops = ops(&s)?;
    let CredentialBody {
        changes,
        password,
        enable,
        shown,
    } = credential_changes(body)?;
    // Storing a value or turning the source on needs the admin password;
    // removing one doesn't. A password sent with a removal is checked
    // all the same. Checked once, before anything is read or written.
    let stores = changes.iter().any(|(_, v)| v.is_some());
    let confirmed = stores || enable || password.as_deref().is_some_and(|p| !p.is_empty());
    if confirmed {
        auth::confirm_fresh_password(&s.auth, ip, password).await?;
    }
    // Refused here too, before the values are stored: `patch_source`
    // refuses the enable, which comes after.
    if enable && shown.is_none() && is_account(ops.as_ref(), id).await? {
        return Err(ApiError::bad_request(
            "invalid_setting",
            "Turning this source on needs the addresses you were shown. Send its \"endpoints\" \
             from GET /sources with it. Nothing was stored.",
        )
        .field("endpoints"));
    }
    let stored = ops
        .patch_source_credentials(id, changes, shown.clone())
        .await?;
    if !enable {
        return Ok(Json(stored));
    }
    // The check above is this enable's confirmation: `enable` implies it.
    let on = SourcePatch {
        enabled: Some(true),
        endpoints: shown,
        ..SourcePatch::default()
    };
    match ops.patch_source(id, on, confirmed).await {
        Ok(source) => Ok(Json(source)),
        // Only a refusal after a value was stored says so.
        Err(e) if stores => Err(ApiError::from(e).reason(CREDENTIALS_SAVED)),
        Err(e) => Err(e.into()),
    }
}

/// What a `CredentialsPatch` body asks for.
struct CredentialBody {
    changes: Vec<CredentialChange>,
    password: Option<String>,
    /// `"enabled": true`: turn the source on after storing.
    enable: bool,
    /// The `endpoints` the user was shown.
    shown: Option<Vec<String>>,
}

/// Names only: never a value or the password.
impl fmt::Debug for CredentialBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialBody")
            .field(
                "names",
                &self.changes.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            )
            .field("enable", &self.enable)
            .finish_non_exhaustive()
    }
}

/// A credential change: a name and its new value, or `None` to remove it.
type CredentialChange = (String, Option<Secret>);

/// The changes, the `password` and the enable in a `CredentialsPatch`
/// body, read by hand so a refusal never quotes a value (serde's
/// messages can).
fn credential_changes(body: Value) -> ApiResult<CredentialBody> {
    let shape = || {
        ApiError::bad_request(
            "invalid_credentials",
            "Send {\"credentials\": {\"<name>\": \"<value>\" or null}}.",
        )
        .field("credentials")
    };
    let Value::Object(mut top) = body else {
        return Err(shape());
    };
    let Some(Value::Object(map)) = top.remove("credentials") else {
        return Err(shape());
    };
    let password = match top.remove("password") {
        None | Some(Value::Null) => None,
        Some(Value::String(p)) => Some(p),
        Some(_) => return Err(shape()),
    };
    // Only `true` turns it on (`null` is the same as leaving it out); a
    // source is turned off with `PATCH /sources/{id}`.
    let enable = match top.remove("enabled") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return Err(shape()),
    };
    let shown = match top.remove("endpoints") {
        None | Some(Value::Null) => None,
        Some(v) => Some(serde_json::from_value(v).map_err(|_| shape())?),
    };
    if !top.is_empty() {
        return Err(shape());
    }
    let changes = map
        .into_iter()
        .map(|(name, v)| match v {
            Value::String(v) => Ok((name, Some(Secret::new(v)))),
            Value::Null => Ok((name, None)),
            _ => Err(shape()),
        })
        .collect::<ApiResult<_>>()?;
    Ok(CredentialBody {
        changes,
        password,
        enable,
        shown,
    })
}

/// `POST /sources/{id}/purge`, beside `/jobs`, whose registry it shares.
pub(crate) fn purge_routes() -> Router<ApiState> {
    Router::new()
        .route("/sources/{id}/purge", post(purge_source))
        .route("/sources/{id}/purge/preview", get(preview_purge))
}

/// How long a paused purge waits to be resumed before it fails.
const PURGE_PAUSE_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);

/// Purges a source: removes what only it found, its claims and plugin
/// state, its credentials, consent record and settings, and their copies
/// in the store's snapshots (§18.1, §18.7). It runs as a job (`/jobs`),
/// with progress, pause and cancel. It needs the admin `"password"`
/// every time (`428 confirm_required`, `401`): it can't be undone.
///
/// The source is turned off first. A purge that stops partway (cancelled,
/// failed, or cut short by a restart) keeps what it did and the source
/// off (`purge_pending` in `GET /sources`); purging again finishes it.
/// `409 purge_running` while one runs for this source.
#[utoipa::path(
    operation_id = "purgeSource",
    post,
    path = "/sources/{id}/purge",
    tag = "crawler",
    params(("id" = u8, Path, description = "The source's id, as `GET /sources` lists it.")),
    request_body = PurgeRequest,
    responses((status = 202, body = BackgroundJob))
)]
pub(crate) async fn purge_source(
    State(s): State<ApiState>,
    Extension(jobs): Extension<Arc<Jobs>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<u8>,
    JsonBody(body): JsonBody<PurgeRequest>,
) -> ApiResult<(StatusCode, Json<BackgroundJob>)> {
    same_origin_json(&headers)?;
    let ops = ops(&s)?;
    auth::confirm_fresh_password(&s.auth, ip, body.password).await?;
    let plugin = ops
        .sources()
        .await?
        .into_iter()
        .find(|src| src.id == id)
        .ok_or_else(unknown_source)?
        .plugin;
    let job = jobs.start_purge(PurgeJob {
        kept: 0,
        keys_dropped: 0,
        plugin,
        snapshots_left: 0,
        snapshots_scrubbed: 0,
        source_id: id,
        stage: PurgeStage::Stopping,
        torrents_deleted: 0,
        unverified_deleted: 0,
    })?;
    let status = job.status();
    tokio::spawn(run_purge(ops, job, id));
    Ok((StatusCode::ACCEPTED, Json(status)))
}

/// What purging a source would remove if it ran now, counted with the
/// purge's own rules, for the dialog to show before you commit
/// (§10.10.7). It changes nothing: the source keeps its state, data,
/// credentials and settings, and no job starts. It needs a session, like
/// every Sources route, and no password: the password is asked once, by
/// `POST /sources/{id}/purge`. The counts are exact while the source is
/// off (`settled`); see `PurgePreview`.
#[utoipa::path(
    operation_id = "previewPurge",
    get,
    path = "/sources/{id}/purge/preview",
    tag = "crawler",
    params(("id" = u8, Path, description = "The source's id, as `GET /sources` lists it.")),
    responses((status = 200, body = PurgePreview))
)]
pub(crate) async fn preview_purge(
    State(s): State<ApiState>,
    Path(id): Path<u8>,
) -> ApiResult<Json<PurgePreview>> {
    Ok(Json(ops(&s)?.purge_preview(id).await?))
}

/// The purge job's worker. Every count it reports was committed.
async fn run_purge(ops: Arc<dyn OpsApi>, job: Arc<Job>, id: u8) {
    let _finisher = Finisher(job.clone());
    let stage = |job: &Job, stage| job.update_purge(|p| p.iter_mut().for_each(|p| p.stage = stage));
    let result = async {
        let (_, keys) = ops.begin_purge(id, true).await?;
        job.update_purge(|p| p.iter_mut().for_each(|p| p.keys_dropped = keys));
        stage(&job, PurgeStage::Removing);
        let mut cursor = Some(PurgeCursor::START);
        while let Some(from) = cursor {
            match job.checkpoint(PURGE_PAUSE_LIMIT).await {
                Ok(()) => {}
                Err(Stop::Cancelled) => return Ok(false),
                Err(Stop::PauseExpired) => {
                    return Err(OpsError::Internal("the purge was paused too long".into()));
                }
            }
            let step = ops.purge_step(id, from).await?;
            cursor = step.next;
            let rows = step.unverified_deleted
                + step.unverified_kept
                + step.claims_deleted
                + step.torrents_deleted.len()
                + step.torrents_kept
                + step.state_deleted
                + step.queue_deleted;
            job.add(rows as u64, 0);
            job.update_purge(|p| {
                if let Some(p) = p {
                    p.torrents_deleted += step.torrents_deleted.len() as u64;
                    p.kept += step.torrents_kept as u64;
                    p.unverified_deleted += step.unverified_deleted as u64;
                }
            });
        }
        stage(&job, PurgeStage::Finishing);
        let (scrubbed, left) = ops.finish_purge(id).await?;
        job.update_purge(|p| {
            if let Some(p) = p {
                p.snapshots_scrubbed = scrubbed;
                p.snapshots_left = left;
                p.stage = PurgeStage::Purged;
            }
        });
        Ok::<_, OpsError>(true)
    }
    .await;
    match result {
        Ok(true) => job.finish_done(),
        Ok(false) => job.finish_cancelled(),
        Err(e) => job.finish_failed(e.into()),
    }
}

/// The network check: our address as other DHT nodes see it, and
/// whether unsolicited inbound queries reach the DHT port.
#[utoipa::path(
    operation_id = "getNetworkCheck",
    get,
    path = "/network/check",
    tag = "crawler",
    responses((status = 200, body = NetworkCheck))
)]
pub(crate) async fn network(State(s): State<ApiState>) -> ApiResult<Json<NetworkCheck>> {
    Ok(Json(ops(&s)?.network()))
}

/// Starts the reachability measurement again (after changing a port
/// forward, say). At most once every 30 s (`429 rate_limited`).
#[utoipa::path(
    operation_id = "restartNetworkCheck",
    post,
    path = "/network/check",
    tag = "crawler",
    responses((status = 200, body = NetworkCheck))
)]
pub(crate) async fn restart_network(
    State(s): State<ApiState>,
    headers: HeaderMap,
) -> ApiResult<Json<NetworkCheck>> {
    same_origin_json(&headers)?;
    Ok(Json(ops(&s)?.restart_network_check()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refusals_map_to_the_envelope() {
        let e = ApiError::from(OpsError::ConsentRequired {
            class: ConsentClass::Restricted,
            version: "t1 25:https://a.example/~me/x".into(),
        });
        assert_eq!(
            (e.status(), e.code()),
            (StatusCode::CONFLICT, "consent_required")
        );
        assert_eq!(e.body()["error"]["field"], json!("consent"));
        assert!(
            e.body()["error"]["message"]
                .as_str()
                .unwrap()
                .contains("\"restricted\"")
        );
        // The version holds every address, which can be a per-user one:
        // it isn't quoted (`GET /sources` gives it).
        assert!(!e.body().to_string().contains("~me"));
        let e = ApiError::from(OpsError::PasswordRequired);
        assert_eq!(
            (e.status(), e.code()),
            (StatusCode::PRECONDITION_REQUIRED, "confirm_required")
        );
        let e = ApiError::from(OpsError::CredentialsRequired);
        assert_eq!(
            (e.status(), e.code()),
            (StatusCode::CONFLICT, "credentials_required")
        );
        let e = ApiError::from(OpsError::UnknownSource);
        assert_eq!(
            (e.status(), e.code()),
            (StatusCode::NOT_FOUND, "unknown_source")
        );
        let e = ApiError::from(OpsError::RateLimited {
            retry_after_secs: 12,
        });
        assert_eq!(e.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            e.body()["error"]["message"]
                .as_str()
                .unwrap()
                .contains("12 s")
        );
        let e = ApiError::from(OpsError::Internal("disk /secret".into()));
        assert_eq!(e.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!e.body().to_string().contains("secret"));
    }

    #[test]
    fn a_malformed_credentials_body_is_refused_without_quoting_it() {
        for body in [
            json!("hunter2-secret"),
            json!({ "credentials": "hunter2-secret" }),
            json!({ "credentials": { "api_key": 424242 } }),
            json!({ "credentials": { "api_key": ["hunter2-secret"] } }),
            json!({ "credentials": {}, "extra": "hunter2-secret" }),
            json!({ "credentials": {}, "password": 424242 }),
            // Only `true` turns a source on here; off is `PATCH /sources/{id}`.
            json!({ "credentials": {}, "enabled": false }),
            json!({ "credentials": {}, "enabled": "true" }),
        ] {
            let e = credential_changes(body).unwrap_err();
            assert_eq!(e.code(), "invalid_credentials");
            let text = e.body().to_string();
            assert!(
                !text.contains("hunter2") && !text.contains("424242"),
                "{text}"
            );
        }
        let CredentialBody {
            changes,
            password,
            enable,
            shown,
        } = credential_changes(json!({ "credentials": { "a": "x", "b": null } })).unwrap();
        assert!(password.is_none() && !enable);
        assert_eq!(shown, None);
        let sent = |v: Value| {
            credential_changes(json!({ "credentials": {}, "endpoints": v })).map(|b| b.shown)
        };
        let one = "http://a.lan";
        assert_eq!(sent(json!([one])).unwrap(), Some(vec![one.to_owned()]));
        assert!(sent(json!(one)).is_err() && sent(json!([1])).is_err());
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].1.as_ref().map(Secret::expose), Some("x"));
        assert!(changes[1].1.is_none());
        let on = credential_changes(
            json!({ "credentials": { "a": "x" }, "password": "pw", "enabled": true }),
        )
        .unwrap();
        assert!(on.enable);
        assert_eq!(on.password.as_deref(), Some("pw"));
        let off = credential_changes(json!({ "credentials": {}, "enabled": null })).unwrap();
        assert!(!off.enable);
        // Debug never prints a password or a value.
        let p: SourcePatch = serde_json::from_value(json!({ "password": "hunter2" })).unwrap();
        assert!(!format!("{p:?}").contains("hunter2"));
        let c: CredentialsPatch = serde_json::from_value(
            json!({ "credentials": { "k": "hunter2" }, "password": "hunter2" }),
        )
        .unwrap();
        assert!(!format!("{c:?}").contains("hunter2"));
    }

    #[test]
    fn not_yet_editable_fields_are_named() {
        let p: SourcePatch = serde_json::from_value(json!({ "enabled": true })).unwrap();
        assert_eq!(p.not_yet_editable(), None);
        let p: SourcePatch =
            serde_json::from_value(json!({ "priority": "low", "purge": true })).unwrap();
        assert_eq!(p.not_yet_editable(), Some("purge"));
        assert!(serde_json::from_value::<SourcePatch>(json!({ "weight": 3 })).is_err());
        // Nothing turns verification on (it waits for a per-source cap).
        assert!(
            serde_json::from_value::<SourcePatch>(json!({ "verify_unverified": true })).is_err()
        );
        // A schedule is a list of windows, not one string.
        assert!(
            serde_json::from_value::<SourcePatch>(json!({ "schedule": "01:00-07:00" })).is_err()
        );
    }

    #[test]
    fn windows_parse_and_print() {
        assert_eq!(parse_window("01:00-07:00"), Some((60, 420)));
        assert_eq!(parse_window("22:30-00:00"), Some((1350, 0)));
        assert_eq!(parse_window("23:59-00:01"), Some((1439, 1)));
        for bad in [
            "",
            "1:00-07:00",
            "24:00-01:00",
            "01:60-02:00",
            "01:00",
            "01:00-",
            "+1:00-02:00",
            "01:00-02:00-03:00",
            "０1:00-02:00",
            "01:00 - 02:00",
        ] {
            assert_eq!(parse_window(bad), None, "{bad}");
        }
        assert_eq!(window_text(1350, 0), "22:30-00:00");
        for m in [0u16, 59, 60, 1439] {
            assert_eq!(parse_window(&window_text(m, m)), Some((m, m)));
        }
    }

    #[test]
    fn proxies_parse() {
        assert_eq!(
            parse_proxy("10.8.0.1:1080"),
            Some(("10.8.0.1".into(), 1080))
        );
        assert_eq!(
            parse_proxy("[fd00::1]:1080"),
            Some(("fd00::1".into(), 1080))
        );
        assert_eq!(parse_proxy("Gluetun:1080"), Some(("gluetun".into(), 1080)));
        // Mapped forms of usable addresses stay usable.
        for ok in ["[::ffff:127.0.0.1]:1080", "[::ffff:192.168.1.10]:1080"] {
            assert!(parse_proxy(ok).is_some(), "{ok}");
        }
        assert_eq!(
            parse_proxy("proxy.example.net.:443"),
            Some(("proxy.example.net".into(), 443))
        );
        for bad in [
            "",
            "10.8.0.1",
            "10.8.0.1:0",
            "10.8.0.1:65536",
            "10.8.0.1:+80",
            "fd00::1:1080",
            "[fd00::1]",
            "[10.0.0.1]:80",
            "-a:80",
            "a_b:80",
            "a b:80",
            "user@host:80",
            "host/x:80",
            "1.2.3:80",
            "127.1:80",
            "0x7f000001:80",
            "0.0.0.0:1080",
            "[::]:1080",
            "224.0.0.1:1080",
            "[ff02::1]:1080",
            "255.255.255.255:1080",
            "[::ffff:0.0.0.0]:1080",
            "[::ffff:224.0.0.1]:1080",
            "[::ffff:255.255.255.255]:1080",
            "999.1.1.1:80",
            ":80",
        ] {
            assert_eq!(parse_proxy(bad), None, "{bad}");
        }
    }

    #[test]
    fn settings_are_checked_and_canonical() {
        let patch = |v: Value| serde_json::from_value::<SourcePatch>(v).unwrap();
        let code = |v: Value| check_settings(&mut patch(v)).unwrap_err().code();
        assert_eq!(
            code(json!({ "egress": { "route": "interface" } })),
            "route_unavailable"
        );
        assert_eq!(
            code(json!({ "egress": { "route": "bind_address" } })),
            "route_unavailable"
        );
        assert_eq!(
            code(json!({ "egress": { "route": "socks5" } })),
            "invalid_egress"
        );
        assert_eq!(
            code(json!({ "egress": { "route": "direct", "dns": "local" } })),
            "invalid_egress"
        );
        assert_eq!(code(json!({ "schedule": ["1-2"] })), "invalid_schedule");
        assert_eq!(
            code(json!({ "schedule": vec!["01:00-02:00"; 9] })),
            "invalid_schedule"
        );
        assert_eq!(code(json!({ "agents": 0 })), "invalid_agents");
        // An unknown key inside egress is refused, not ignored.
        assert!(
            serde_json::from_value::<SourcePatch>(
                json!({ "egress": { "route": "direct", "via": "x" } })
            )
            .is_err()
        );
        let mut p = patch(json!({
            "schedule": [" 01:00-07:00 "],
            "egress": { "route": "socks5", "proxy": "gluetun:1080" }
        }));
        check_settings(&mut p).unwrap();
        assert_eq!(p.schedule.unwrap(), ["01:00-07:00"]);
    }
}
