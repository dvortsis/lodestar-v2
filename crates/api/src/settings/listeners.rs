//! Approving a listener on this computer for an integration's port
//! (X-sec-S6-18b).
//!
//! A download client's or Torznab endpoint's test refused as
//! `listener_untrusted` names the one listener at the address tested that
//! isn't trusted ([`SettingsTestResult::listener`]). These routes approve
//! it, list approvals and take one back:
//!
//! - `POST /settings/listener/approve`: confirmed with the password every
//!   time (§20.11). Only a port a test named lately is taken, and only
//!   while that same listener is the one there; a listener that can't be
//!   told is never approved.
//! - `GET /settings/listeners`: the approvals kept.
//! - `DELETE /settings/listener/{port}`: takes one back.
//!
//! [`SettingsTestResult::listener`]: crate::dto::settings::SettingsTestResult::listener

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use super::{ListenerRefusal, blocking, settings};
use crate::ApiState;
use crate::auth;
use crate::dto::companions_guided::CompanionListener;
use crate::dto::error::ErrorEnvelope;
use crate::dto::settings::{ListenerApprovals, ListenerApproveRequest};
use crate::error::{ApiError, ApiResult};
use crate::extract::{ClientIp, Json as JsonBody, Path, same_origin_json};

/// The refusal for a listener that isn't the one a test named.
pub(crate) const LISTENER_CHANGED: &str = "listener_changed";

fn refusal(r: ListenerRefusal) -> ApiError {
    match r {
        ListenerRefusal::NotNamed => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_body",
            "No test named a listener on that port lately. Test the connection again.",
        )
        .field("port"),
        ListenerRefusal::BadId => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_body",
            "That isn't a listener id a test gives.",
        )
        .field("listener_id"),
        ListenerRefusal::Changed => ApiError::new(
            StatusCode::CONFLICT,
            LISTENER_CHANGED,
            "The app listening on this port has changed. Test again to see which account runs it.",
        ),
        ListenerRefusal::Unverified => ApiError::new(
            StatusCode::CONFLICT,
            "listener_unverified",
            "Lodestar can't tell which account is listening on this address, so it won't approve it.",
        ),
        ListenerRefusal::Unavailable => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "listeners_unavailable",
            "Approving a listener isn't available here.",
        ),
    }
}

/// Approves the listener a test named, for its port.
#[utoipa::path(
    operation_id = "approveListener",
    post,
    path = "/settings/listener/approve",
    tag = "settings",
    request_body = ListenerApproveRequest,
    responses(
        (status = 200, body = CompanionListener, description = "Approved: the listener, as kept."),
        (status = 401, body = ErrorEnvelope, description = "`bad_password`."),
        (status = 403, body = ErrorEnvelope, description = "`cross_origin`."),
        (status = 409, body = ErrorEnvelope, description = "`listener_changed`: the listener there isn't the one named, or there are several; test again. `listener_unverified`: who listens there can't be told, so it isn't approved."),
        (status = 415, body = ErrorEnvelope, description = "`unsupported_media_type`: not JSON."),
        (status = 422, body = ErrorEnvelope, description = "`bad_body`: not this body, a `listener_id` that isn't one, or no test named a listener on that port lately."),
        (status = 428, body = ErrorEnvelope, description = "`confirm_required`: no password."),
        (status = 429, body = ErrorEnvelope, description = "`rate_limited`: too many password attempts."),
        (status = 503, body = ErrorEnvelope, description = "`settings_unavailable` or `listeners_unavailable`."),
    )
)]
pub(crate) async fn approve(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    JsonBody(body): JsonBody<ListenerApproveRequest>,
) -> ApiResult<Json<CompanionListener>> {
    same_origin_json(&headers)?;
    let api = settings(&s)?;
    // An approval lets credentials go to another account's listener:
    // confirmed with the password every time (§20.11).
    auth::confirm_fresh_password(&s.auth, ip, body.password).await?;
    let (port, id) = (body.port, body.listener_id);
    let approved = blocking(move || api.approve_listener(port, &id)).await?;
    approved.map(Json).map_err(refusal)
}

/// The listeners approved for an integration's port.
#[utoipa::path(
    operation_id = "listListenerApprovals",
    get,
    path = "/settings/listeners",
    tag = "settings",
    responses(
        (status = 200, body = ListenerApprovals),
        (status = 503, body = ErrorEnvelope, description = "`settings_unavailable`."),
    )
)]
pub(crate) async fn list(State(s): State<ApiState>) -> ApiResult<Json<ListenerApprovals>> {
    let api = settings(&s)?;
    let approvals = blocking(move || api.listener_approvals()).await?;
    Ok(Json(ListenerApprovals { approvals }))
}

/// Takes back the approval for a port.
#[utoipa::path(
    operation_id = "removeListenerApproval",
    delete,
    path = "/settings/listener/{port}",
    tag = "settings",
    params(("port" = u16, Path, description = "The approved port.")),
    responses(
        (status = 204, description = "Taken back."),
        (status = 403, body = ErrorEnvelope, description = "`cross_origin`."),
        (status = 404, body = ErrorEnvelope, description = "`no_approval`: none for that port."),
        (status = 503, body = ErrorEnvelope, description = "`settings_unavailable`."),
    )
)]
pub(crate) async fn remove(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Path(port): Path<u16>,
) -> ApiResult<StatusCode> {
    same_origin_json(&headers)?;
    let api = settings(&s)?;
    if blocking(move || api.remove_listener_approval(port)).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no_approval",
            "No listener is approved for that port.",
        ))
    }
}
