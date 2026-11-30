//! Updates (architecture §12.2, §10.10.14): `GET /updates`,
//! `POST /updates/check`, `POST /updates/install`, `POST /updates/skip`,
//! `POST /updates/pause`, `POST /updates/rollback` and
//! `POST /updates/history/clear` **(§2.19, a new route)**.
//!
//! - **The binary answers** through [`UpdatesApi`], an `Extension`
//!   beside `SystemApi`; without it every route is
//!   `503 updates_unavailable`.
//! - **Security:** every route needs a session (API keys never reach
//!   them), and the writes are same-origin JSON. Roll back also needs the
//!   admin password, checked fresh every time
//!   ([`auth::confirm_fresh_password`]), as the other actions that restore
//!   or remove stored data do. It's checked before the engine is asked
//!   anything, so a call without it changes nothing.
//! - **The check** runs at most once a minute (`429 rate_limited` with
//!   `Retry-After`) and one at a time, at any mode, `off` included.
//! - **A write is acknowledged only once it's durable** (DUR-26): a pause,
//!   resume, skip or history clear that couldn't be saved is
//!   `500 updates_not_saved`, never a `200` the next restart forgets. A
//!   failed pause still holds automatic installs in this process
//!   (`policy.held_in_process`).

use std::fmt;
use std::sync::Arc;

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use utoipa::OpenApi;

use crate::ApiState;
use crate::auth;
use crate::dto::error::ErrorEnvelope;
pub use crate::dto::updates::{
    Blocked, Capability, CheckState, CheckStatus, HistoryEntry, InstallRequest, InstallWhen,
    Installing, PauseRequest, PendingInstall, Policy, ReleaseInfo, RollbackInfo, RollbackRequest,
    Running, SkipRequest, UpdatesStatus, UpdatesUnavailable,
};
use crate::error::{ApiError, ApiResult, internal};
use crate::extract::{ClientIp, Json as JsonBody, same_origin_json};
use crate::ops::BoxFuture;

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(paths(status, check, install, skip, pause, rollback, clear_history))]
pub(crate) struct ApiDoc;

/// What these routes ask of the update engine.
pub trait UpdatesApi: Send + Sync + fmt::Debug {
    fn status(&self) -> BoxFuture<'_, UpdatesStatus>;
    /// Runs the signed check now, then reports.
    fn check(&self) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>>;
    /// Installs `version` now (in the background: progress is on the
    /// `updates` topic), or queues it for the next window.
    fn install(
        &self,
        version: String,
        when: InstallWhen,
        confirm_manual: bool,
    ) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>>;
    /// Never installs `version` automatically again (`skipped`, reason
    /// `user`).
    fn skip(&self, version: String) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>>;
    /// Pauses automatic installs for `days` (0 resumes).
    fn pause(&self, days: u32) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>>;
    fn clear_history(&self) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>>;
    /// Rolls the running version back to the previous one, through the
    /// supervisor's rollback journal (as `lodestar rollback` does): the
    /// graceful shutdown follows the answer.
    fn rollback(&self) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>>;
}

/// Why an updates route refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatesError {
    /// A check ran less than a minute ago, or one is running.
    RateLimited { retry_after: u64 },
    /// The version isn't one a check found.
    UnknownVersion,
    /// Updates aren't available in this process.
    Unavailable(UpdatesUnavailable),
    /// `<data>/bin` can't be opened, so nothing can be written there.
    BinUnavailable,
    /// The change couldn't be written durably (write, flush, rename or
    /// remove failed), so it isn't acknowledged. The cause is logged; the
    /// response never carries a path or an OS error.
    NotSaved,
    /// The release has manual steps and `confirm_manual` wasn't set.
    ManualConfirmationRequired,
    /// The version is skipped (by you, or because it failed here).
    VersionSkipped,
    /// It can't be installed now; the reason is a stable code
    /// (`not_supervised`, `not_current`, `upgrade_path`, `busy`, …).
    InstallUnavailable(&'static str),
    /// Roll back isn't possible now; the reason is a stable code
    /// (`no_previous_version`, `snapshot_missing`, `busy`, …).
    RollbackUnavailable(&'static str),
    /// A value the route doesn't take; the message says which.
    Invalid {
        field: &'static str,
        message: String,
    },
    /// Logged, never shown.
    Internal(String),
}

impl From<UpdatesError> for ApiError {
    fn from(e: UpdatesError) -> ApiError {
        match e {
            UpdatesError::RateLimited { .. } => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "A check ran moments ago. Try again in a minute.",
            ),
            UpdatesError::UnknownVersion => ApiError::new(
                StatusCode::NOT_FOUND,
                "unknown_version",
                "That version isn't one the last check found.",
            ),
            UpdatesError::Unavailable(why) => ApiError::new(
                StatusCode::CONFLICT,
                "updates_unavailable",
                format!("Updates aren't available here ({}).", why.code()),
            ),
            UpdatesError::BinUnavailable => ApiError::new(
                StatusCode::CONFLICT,
                "bin_unavailable",
                "Lodestar can't write its update files (the bin folder in its data folder).",
            ),
            UpdatesError::NotSaved => ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "updates_not_saved",
                "Lodestar couldn't save this change, so it may not survive a restart. \
                 Check that its data folder has free space and can be written, then try again.",
            ),
            UpdatesError::ManualConfirmationRequired => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "manual_confirmation_required",
                "This release has manual steps. Read its notes, then confirm them.",
            )
            .field("confirm_manual"),
            UpdatesError::VersionSkipped => ApiError::new(
                StatusCode::CONFLICT,
                "version_skipped",
                "That version is skipped and won't be installed.",
            ),
            UpdatesError::InstallUnavailable(reason) => ApiError::new(
                StatusCode::CONFLICT,
                "install_unavailable",
                format!("That version can't be installed now ({reason})."),
            )
            .reason(reason),
            UpdatesError::RollbackUnavailable(reason) => ApiError::new(
                StatusCode::CONFLICT,
                "rollback_unavailable",
                format!("Lodestar can't roll back now ({reason})."),
            )
            .reason(reason),
            UpdatesError::Invalid { field, message } => {
                ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_value", message)
                    .field(field)
            }
            UpdatesError::Internal(e) => internal(format!("updates: {e}")),
        }
    }
}

/// `e` as a response, with `Retry-After` on a `429`.
fn refusal(e: UpdatesError) -> Response {
    let retry = match &e {
        UpdatesError::RateLimited { retry_after } => Some(*retry_after),
        _ => None,
    };
    let mut response = ApiError::from(e).into_response();
    if let Some(secs) = retry {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(secs.max(1)));
    }
    response
}

/// The routes: all behind a session.
pub fn routes() -> Router<ApiState> {
    auth::protected(
        Router::new()
            .route("/updates", get(status))
            .route("/updates/check", post(check))
            .route("/updates/install", post(install))
            .route("/updates/skip", post(skip))
            .route("/updates/pause", post(pause))
            .route("/updates/rollback", post(rollback))
            .route("/updates/history/clear", post(clear_history)),
    )
}

type Handle = Option<Extension<Arc<dyn UpdatesApi>>>;

fn api(handle: Handle) -> ApiResult<Arc<dyn UpdatesApi>> {
    handle.map(|Extension(s)| s).ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "updates_unavailable",
            "Updates aren't available in this process.",
        )
    })
}

fn answer(r: Result<UpdatesStatus, UpdatesError>) -> Response {
    match r {
        Ok(s) => Json(s).into_response(),
        Err(e) => refusal(e),
    }
}

/// The update engine's state: the last check, the running version, what
/// this installation can do, the policy in effect, the releases found
/// (with why each does or doesn't install automatically), any version in
/// probation, Roll back, the notices and the history.
#[utoipa::path(
    operation_id = "getUpdates",
    get,
    path = "/updates",
    tag = "settings",
    responses(
        (status = 200, body = UpdatesStatus),
        (status = 503, description = "`updates_unavailable`: this process serves no update engine.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn status(handle: Handle) -> ApiResult<Json<UpdatesStatus>> {
    Ok(Json(api(handle)?.status().await))
}

/// Checks for updates now: the one signed request, at any mode. At most
/// once a minute.
#[utoipa::path(
    operation_id = "checkUpdates",
    post,
    path = "/updates/check",
    tag = "settings",
    responses(
        (status = 200, body = UpdatesStatus),
        (status = 429, description = "`rate_limited`, with `Retry-After`.", body = ErrorEnvelope),
        (status = 409, description = "`updates_unavailable`: a fixture, or an update client that couldn't be built (see `GET /updates`).", body = ErrorEnvelope),
        (status = 503, description = "`updates_unavailable`: this process serves no update engine.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn check(handle: Handle, headers: HeaderMap) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    Ok(answer(api(handle)?.check().await))
}

/// Installs a release: at once (`now`, skipping the window and the wait),
/// or at the next install window (`window`). Answers at once: the
/// download, the checks and the restart follow on the `updates` topic.
#[utoipa::path(
    operation_id = "installUpdate",
    post,
    path = "/updates/install",
    tag = "settings",
    request_body = InstallRequest,
    responses(
        (status = 202, description = "Started, or queued for the window.", body = UpdatesStatus),
        (status = 404, description = "`unknown_version`.", body = ErrorEnvelope),
        (status = 409, description = "`version_skipped`; `install_unavailable` with the reason; or `updates_unavailable` (a fixture, or an update client that couldn't be built).", body = ErrorEnvelope),
        (status = 422, description = "`manual_confirmation_required`: the release has manual steps.", body = ErrorEnvelope),
        (status = 500, description = "`updates_not_saved`: `when: window` couldn't be saved, so nothing is queued.", body = ErrorEnvelope),
        (status = 503, description = "`updates_unavailable`: this process serves no update engine.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn install(
    handle: Handle,
    headers: HeaderMap,
    JsonBody(req): JsonBody<InstallRequest>,
) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    let api = api(handle)?;
    Ok(
        match api.install(req.version, req.when, req.confirm_manual).await {
            Ok(s) => (StatusCode::ACCEPTED, Json(s)).into_response(),
            Err(e) => refusal(e),
        },
    )
}

/// Skips a release: it's never installed automatically, and Install now
/// refuses it (`version_skipped`).
#[utoipa::path(
    operation_id = "skipUpdate",
    post,
    path = "/updates/skip",
    tag = "settings",
    request_body = SkipRequest,
    responses(
        (status = 200, body = UpdatesStatus),
        (status = 404, description = "`unknown_version`.", body = ErrorEnvelope),
        (status = 409, description = "`updates_unavailable` (a fixture, or an update client that couldn't be built; see `GET /updates`), or `bin_unavailable` (the update files can't be written).", body = ErrorEnvelope),
        (status = 500, description = "`updates_not_saved`: the skip isn't acknowledged. It may not survive a restart (if only the final folder sync failed, it may already be in effect).", body = ErrorEnvelope),
        (status = 503, description = "`updates_unavailable`: this process serves no update engine.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn skip(
    handle: Handle,
    headers: HeaderMap,
    JsonBody(req): JsonBody<SkipRequest>,
) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    Ok(answer(api(handle)?.skip(req.version).await))
}

/// Pauses automatic installs for 1, 7 or 30 days; 0 resumes. Checks and
/// Install now carry on. A pause that couldn't be saved is refused, yet
/// holds automatic installs in this process (`policy.held_in_process`)
/// until a pause or resume is saved; a resume that couldn't be saved
/// keeps the pause and any hold.
#[utoipa::path(
    operation_id = "pauseUpdates",
    post,
    path = "/updates/pause",
    tag = "settings",
    request_body = PauseRequest,
    responses(
        (status = 200, body = UpdatesStatus),
        (status = 422, description = "`invalid_value` for any other number of days.", body = ErrorEnvelope),
        (status = 409, description = "`updates_unavailable` (a fixture, or an update client that couldn't be built; see `GET /updates`), or `bin_unavailable` (the update files can't be written).", body = ErrorEnvelope),
        (status = 500, description = "`updates_not_saved`: the change couldn't be saved and isn't acknowledged.", body = ErrorEnvelope),
        (status = 503, description = "`updates_unavailable`: this process serves no update engine.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn pause(
    handle: Handle,
    headers: HeaderMap,
    JsonBody(req): JsonBody<PauseRequest>,
) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    if ![0, 1, 7, 30].contains(&req.days) {
        return Ok(refusal(UpdatesError::Invalid {
            field: "days",
            message: "Pause for 1, 7 or 30 days, or 0 to resume.".into(),
        }));
    }
    Ok(answer(api(handle)?.pause(req.days).await))
}

/// Rolls back to the previous version while it and the snapshot it needs
/// are kept (`rollback.available` in `GET /updates`). It runs the same
/// journal as `lodestar rollback`: Lodestar shuts down gracefully, the
/// supervisor rolls back (restoring the store when the update migrated
/// it) and starts the previous version, which never installs the
/// rolled-back one automatically again. Revocations are kept.
///
/// It needs `confirm: true` (`428 confirmation_required` without it) and
/// the admin `password`, every time (`428 confirm_required` without the
/// password, `401 bad_password` for a wrong one). Nothing is asked of the
/// update engine until both are given.
#[utoipa::path(
    operation_id = "rollbackUpdate",
    post,
    path = "/updates/rollback",
    tag = "settings",
    request_body = RollbackRequest,
    responses(
        (status = 202, description = "Started: the restart follows; `rolled_back` is announced on the `updates` topic once the previous version runs.", body = UpdatesStatus),
        (status = 401, description = "`bad_password`: the password is wrong. Nothing was started.", body = ErrorEnvelope),
        (status = 409, description = "`rollback_unavailable`, with `error.reason` (`not_supervised`, `image_mode`, `busy`, `no_previous_version`, `snapshot_missing`, `not_built_yet` on Windows); or `updates_unavailable` (a fixture, or an update client that couldn't be built).", body = ErrorEnvelope),
        (status = 428, description = "`confirmation_required`: `confirm` wasn't true; or `confirm_required` (with `error.field` `password`): no password. Nothing was started.", body = ErrorEnvelope),
        (status = 429, description = "`rate_limited`: too many password attempts. Nothing was started.", body = ErrorEnvelope),
        (status = 503, description = "`updates_unavailable`: this process serves no update engine.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn rollback(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    handle: Handle,
    headers: HeaderMap,
    JsonBody(req): JsonBody<RollbackRequest>,
) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    let api = api(handle)?;
    let RollbackRequest { confirm, password } = req;
    if !confirm {
        return Err(ApiError::new(
            StatusCode::PRECONDITION_REQUIRED,
            "confirmation_required",
            "Confirm the rollback: torrents stored since the update may be lost.",
        ));
    }
    // The password before the engine: a refused call asks it nothing.
    auth::confirm_fresh_password(&s.auth, ip, password).await?;
    Ok(match api.rollback().await {
        Ok(status) => (StatusCode::ACCEPTED, Json(status)).into_response(),
        Err(e) => refusal(e),
    })
}

/// Clears the update history (`history.json`).
#[utoipa::path(
    operation_id = "clearUpdateHistory",
    post,
    path = "/updates/history/clear",
    tag = "settings",
    responses(
        (status = 200, body = UpdatesStatus),
        (status = 409, description = "`updates_unavailable`: a fixture, or an update client that couldn't be built (see `GET /updates`).", body = ErrorEnvelope),
        (status = 500, description = "`updates_not_saved`: the clear isn't acknowledged. It may not survive a restart (if only the final folder sync failed, the history may already be gone).", body = ErrorEnvelope),
        (status = 503, description = "`updates_unavailable`: this process serves no update engine.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn clear_history(handle: Handle, headers: HeaderMap) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    Ok(answer(api(handle)?.clear_history().await))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_map_to_the_envelope() {
        let r = refusal(UpdatesError::RateLimited { retry_after: 42 });
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(r.headers()[header::RETRY_AFTER], "42");
        let e = ApiError::from(UpdatesError::UnknownVersion);
        assert_eq!(
            (e.status(), e.code()),
            (StatusCode::NOT_FOUND, "unknown_version")
        );
        let e = ApiError::from(UpdatesError::Internal("/secret".into()));
        assert!(!e.body().to_string().contains("secret"));
    }

    /// The cause is a field of its own; the message is unchanged.
    #[test]
    fn unavailable_refusals_carry_their_reason() {
        let e = ApiError::from(UpdatesError::InstallUnavailable("busy"));
        assert_eq!(e.code(), "install_unavailable");
        assert_eq!(e.body()["error"]["reason"], "busy");
        assert_eq!(
            e.body()["error"]["message"],
            "That version can't be installed now (busy)."
        );
        let e = ApiError::from(UpdatesError::RollbackUnavailable("snapshot_missing"));
        assert_eq!(
            (e.status(), e.code()),
            (StatusCode::CONFLICT, "rollback_unavailable")
        );
        assert_eq!(e.body()["error"]["reason"], "snapshot_missing");
        let e = ApiError::from(UpdatesError::UnknownVersion);
        assert!(e.body()["error"].get("reason").is_none());
    }

    /// DUR-26: the fixed code and sentence, a 500, nothing variable.
    #[test]
    fn not_saved_is_a_fixed_500() {
        let e = ApiError::from(UpdatesError::NotSaved);
        assert_eq!(
            (e.status(), e.code()),
            (StatusCode::INTERNAL_SERVER_ERROR, "updates_not_saved")
        );
        let body = e.body().to_string();
        assert!(body.contains("may not survive a restart"), "{body}");
        assert!(!body.contains('/'), "{body}");
    }

    /// The password never reaches a log line through `Debug`.
    #[test]
    fn rollback_request_debug_hides_the_password() {
        let req = RollbackRequest {
            confirm: true,
            password: Some("correct horse battery".into()),
        };
        let shown = format!("{req:?}");
        assert!(!shown.contains("correct horse battery"), "{shown}");
        assert!(shown.contains("confirm: true"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
    }
}
