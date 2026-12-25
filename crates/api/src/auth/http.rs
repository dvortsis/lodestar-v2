//! The auth endpoints and the session guard every protected route goes
//! through. `/auth`, `/setup`, `/setup/token`, `/login`, `/logout` and
//! `/legal/notice` are open; `/legal/accept` needs a session only;
//! `/password`, `/auth/proxy`, `/sessions/revoke-others` and
//! `/download-ticket` need a session and the Legal Notice gate.

use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use lodestar_store::Store;
use utoipa::OpenApi;

use super::proxy::Proxy;
use super::{
    Auth, AuthError, MIN_PASSWORD_CHARS, PAGE_HEADER, ProxyConfig, SetProxyError, SignedIn,
    confirm_fresh_password, download,
};
use crate::ApiState;
use crate::dto::auth::{
    AuthStatus, ConfirmRequest, LoginRequest, OkResponse, PasswordRequest, ProxySettings,
    ProxyUpdate, SetupRequest, SetupTokenRequest, SignedInResponse,
};
use crate::error::{ApiError, ApiResult, internal, wrong_method};
use crate::extract::{ClientIp, Json, peer_ip, same_origin_json};

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(paths(
    auth_status,
    setup,
    check_setup_token,
    login,
    logout,
    change_password,
    get_proxy,
    put_proxy,
    revoke_other_sessions,
    download::create_ticket,
    crate::legal::get_notice,
    crate::legal::accept_notice
))]
pub(crate) struct ApiDoc;

pub fn routes() -> Router<ApiState> {
    let open = Router::new()
        .route("/auth", get(auth_status))
        .route("/setup", post(setup))
        .route("/setup/token", post(check_setup_token))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/legal/notice", get(crate::legal::get_notice));
    // The one session route the notice gate lets through: accepting it.
    let ungated = Router::new()
        .route("/legal/accept", post(crate::legal::accept_notice))
        .method_not_allowed_fallback(wrong_method)
        .route_layer(middleware::from_fn(session_only));
    let session = protected(
        Router::new()
            .route("/password", post(change_password))
            .route("/auth/proxy", get(get_proxy).put(put_proxy))
            .route("/sessions/revoke-others", post(revoke_other_sessions))
            .route("/download-ticket", post(download::create_ticket)),
    );
    open.merge(ungated).merge(session)
}

/// What the guards check against; [`crate::router`] puts it in every
/// request's extensions: the [`Auth`], and the user-data store API keys
/// are checked in.
#[derive(Clone, Debug)]
pub(crate) struct SessionAuth {
    pub auth: Arc<Auth>,
    pub user_data: Option<Arc<Mutex<Store>>>,
}

impl SessionAuth {
    pub(crate) fn of(state: &ApiState) -> SessionAuth {
        SessionAuth {
            auth: state.auth.clone(),
            user_data: state.user_data.clone(),
        }
    }
}

/// Serves `routes` outside [`crate::router`] with what the guards check
/// against, as `crate::router` does for its own (tests and tools).
pub fn mount(routes: Router<ApiState>, state: ApiState) -> Router {
    routes
        .layer(axum::Extension(SessionAuth::of(&state)))
        .with_state(state)
}

/// Puts every route in `routes` behind a session: a module's protected
/// half goes through this. Without [`SessionAuth`] in the request (a
/// router not built by [`crate::router`]) it fails closed.
///
/// The wrong method on a protected path is a 405 only with a session:
/// the guard wraps the 405 fallback too, so a caller without one gets a
/// 401 and learns nothing about which methods the route takes.
pub fn protected(routes: Router<ApiState>) -> Router<ApiState> {
    routes
        .method_not_allowed_fallback(wrong_method)
        .route_layer(middleware::from_fn(guard))
}

async fn guard(req: Request, next: Next) -> Response {
    let Some(SessionAuth { auth, .. }) = req.extensions().get::<SessionAuth>().cloned() else {
        return internal("a protected route was mounted without the session guard's state")
            .into_response();
    };
    match check_session(&auth, req.headers(), peer_ip(req.extensions())) {
        Ok(()) => {
            // Who it is, as `key_or_session` says it: a handler that
            // shows a private source's data (§18.7) asks.
            let mut req = req;
            req.extensions_mut().insert(super::Access::Session);
            next.run(req).await
        }
        Err(e) => download::refuse(e, req.headers()),
    }
}

/// [`guard`] without the notice gate, for `/legal/accept` alone.
async fn session_only(req: Request, next: Next) -> Response {
    let Some(SessionAuth { auth, .. }) = req.extensions().get::<SessionAuth>().cloned() else {
        return internal("a protected route was mounted without the session guard's state")
            .into_response();
    };
    if logged_in(&auth, req.headers(), peer_ip(req.extensions())) {
        next.run(req).await
    } else {
        login_required(&auth).into_response()
    }
}

/// Middleware for routes outside [`crate::router`]: a valid session, or
/// 401.
pub async fn require_session(State(s): State<ApiState>, req: Request, next: Next) -> Response {
    match check_session(&s.auth, req.headers(), peer_ip(req.extensions())) {
        Ok(()) => next.run(req).await,
        Err(e) => download::refuse(e, req.headers()),
    }
}

/// A session, and the current Legal Notice accepted: `401
/// login_required` without the first, `409 notice_required` without the
/// second.
pub(super) fn check_session(auth: &Auth, headers: &HeaderMap, peer: IpAddr) -> ApiResult<()> {
    if !logged_in(auth, headers, peer) {
        Err(login_required(auth))
    } else if auth.notice_pending() {
        Err(notice_required())
    } else {
        Ok(())
    }
}

/// The 409 every session route answers until the admin accepts the
/// current Legal Notice, and `/setup` and `/legal/accept` answer for a
/// missing or stale version.
pub(crate) fn notice_required() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "notice_required",
        "Read and accept the current Legal Notice first.",
    )
}

pub(super) fn login_required(auth: &Auth) -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, "login_required", "Log in first.")
        .setup_required(auth.needs_setup())
}

/// A session, or the trusted proxy's user header (`peer` is the TCP
/// peer). Every guard, `GET /auth` and the streams' heartbeats ask here.
pub(crate) fn logged_in(auth: &Auth, headers: &HeaderMap, peer: IpAddr) -> bool {
    session_id(auth, headers).is_some() || auth.proxy_signs_in(peer, headers)
}

/// The id of the session a request carries. A session needs the cookie
/// and the page's own value for it ([`PAGE_HEADER`]).
pub(crate) fn session_id<'h>(auth: &Auth, headers: &'h HeaderMap) -> Option<&'h str> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    let page = headers.get(PAGE_HEADER)?.to_str().ok()?;
    auth.session_id(cookie, page)
}

/// `password` names the request field a password error is about.
pub(crate) fn auth_error(e: AuthError, password: &'static str) -> ApiError {
    match e {
        AuthError::SetupDone => ApiError::new(
            StatusCode::CONFLICT,
            "setup_done",
            "This instance is already set up.",
        ),
        AuthError::BadToken => ApiError::new(
            StatusCode::UNAUTHORIZED,
            "bad_token",
            "That setup token is wrong.",
        )
        .field("token"),
        AuthError::WeakPassword => ApiError::bad_request(
            "weak_password",
            format!("The password needs at least {MIN_PASSWORD_CHARS} characters."),
        )
        .field(password),
        AuthError::BadPassword => ApiError::new(
            StatusCode::UNAUTHORIZED,
            "bad_password",
            "That password is wrong.",
        )
        .field(password),
        // No `Retry-After`: the login bucket doesn't pass its wait on, and
        // the forms wait their default 12 s, the bucket's refill
        // (`DEFAULT_RETRY_SECONDS`, web/src/lib/features/auth/machine.ts).
        // Where this server does send `Retry-After`, it's whole seconds
        // (`limit::retry_after`), the one form the setup token check's
        // client reads; never the HTTP-date form (X-setup-token-nits).
        AuthError::RateLimited => ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many attempts; wait a minute and try again.",
        ),
        AuthError::NotSetUp => ApiError::new(
            StatusCode::CONFLICT,
            "not_set_up",
            "This instance isn't set up yet.",
        ),
        AuthError::NoticeRequired => notice_required(),
        AuthError::Storage(_) => internal(e),
    }
}

/// `{ "ok": true }` with a `Set-Cookie`.
fn with_cookie(cookie: String) -> Response {
    ([(header::SET_COOKIE, cookie)], axum::Json(OkResponse::OK)).into_response()
}

/// A new session: its cookie, and the page's own value in the body. No
/// other answer carries the value.
fn signed_in(s: SignedIn) -> Response {
    (
        [(header::SET_COOKIE, s.cookie)],
        axum::Json(SignedInResponse {
            ok: true,
            page_value: s.page,
        }),
    )
        .into_response()
}

/// Whether the instance is set up and the caller logged in.
#[utoipa::path(
    operation_id = "getAuthStatus",
    get,
    path = "/auth",
    tag = "auth",
    responses((status = 200, body = AuthStatus))
)]
pub(crate) async fn auth_status(
    State(s): State<ApiState>,
    headers: HeaderMap,
    req: axum::http::Extensions,
) -> impl IntoResponse {
    let logged_in = logged_in(&s.auth, &headers, peer_ip(&req));
    // No cache may keep it: the web UI decides from a fresh answer whether
    // the session is live, and a stale `logged_in: true` would lift its
    // unsaved-draft block after a Sign out (X-session-draft-keep).
    (
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(AuthStatus {
            logged_in,
            // Only to the signed-in admin: nobody else learns whether it was
            // accepted.
            notice_required: logged_in && s.auth.notice_pending(),
            setup_required: s.auth.needs_setup(),
        }),
    )
}

/// Claims a fresh instance with the setup token from the logs, a new
/// password and the Legal Notice version the admin accepted (409
/// `notice_required` when it's missing or not the current one); logs in.
#[utoipa::path(
    operation_id = "setup",
    post,
    path = "/setup",
    tag = "auth",
    request_body = SetupRequest,
    responses((
        status = 200,
        body = SignedInResponse,
        description = "Set up; the session cookie is set.",
        headers(("Set-Cookie" = String, description = "The session cookie."))
    ))
)]
pub(crate) async fn setup(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<SetupRequest>,
) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    let slot = s
        .auth
        .hash_slot()
        .await
        .map_err(|e| auth_error(e, "password"))?;
    let auth = s.auth.clone();
    // Argon2 is deliberately slow; keep it off the async workers.
    let session = tokio::task::spawn_blocking(move || {
        auth.setup_with_notice(&slot, ip, &body.token, &body.password, body.notice_version)
    })
    .await
    .map_err(internal)?
    .map_err(|e| auth_error(e, "password"))?;
    Ok(signed_in(session))
}

/// Checks the setup token alone, so the first-run form can say it's
/// wrong before asking for a password. It takes an attempt from the same
/// per-address limit as `/setup` and `/login`, and answers as `/setup`
/// does for the token: 401 `bad_token`, 409 `setup_done`, 429
/// `rate_limited`. Nothing is claimed or spent; `/setup` checks the token
/// again.
#[utoipa::path(
    operation_id = "checkSetupToken",
    post,
    path = "/setup/token",
    tag = "auth",
    request_body = SetupTokenRequest,
    responses((
        status = 200,
        body = OkResponse,
        description = "The token is right.",
        example = json!({ "ok": true })
    ))
)]
pub(crate) async fn check_setup_token(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<SetupTokenRequest>,
) -> ApiResult<axum::Json<OkResponse>> {
    same_origin_json(&headers)?;
    s.auth
        .check_setup_token(ip, &body.token)
        .map_err(|e| auth_error(e, "password"))?;
    Ok(axum::Json(OkResponse::OK))
}

/// Logs in; rate-limited per address.
#[utoipa::path(
    operation_id = "login",
    post,
    path = "/login",
    tag = "auth",
    request_body = LoginRequest,
    responses(
        (
            status = 200,
            body = SignedInResponse,
            description = "Logged in; the session cookie is set.",
            headers(("Set-Cookie" = String, description = "The session cookie."))
        ),
        (status = 409, body = crate::dto::error::ErrorEnvelope, description = "The request has an `Origin` and no `X-Lodestar-Page` (`reload_page`): a page from before an update. Send the header, `none` without a value."),
    )
)]
pub(crate) async fn login(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    // A page that doesn't send its value can't use the session it would
    // get. Not a failed sign-in: the password isn't looked at.
    if headers.contains_key(header::ORIGIN) && !headers.contains_key(PAGE_HEADER) {
        s.auth.old_page(ip, super::now());
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "reload_page",
            "This page was open before Lodestar was updated. Reload it, then sign in.",
        ));
    }
    let slot = s
        .auth
        .hash_slot()
        .await
        .map_err(|e| auth_error(e, "password"))?;
    let auth = s.auth.clone();
    let had = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let session = tokio::task::spawn_blocking(move || {
        auth.login_with(&slot, ip, &body.password, had.as_deref())
    })
    .await
    .map_err(internal)?
    .map_err(|e| auth_error(e, "password"))?;
    Ok(signed_in(session))
}

/// Ends the session the cookie names and clears the cookie. Other sessions
/// go on. The body is ignored but must be JSON.
#[utoipa::path(
    operation_id = "logout",
    post,
    path = "/logout",
    tag = "auth",
    request_body(content = Object, description = "Any JSON, such as `{}`."),
    responses((
        status = 200,
        body = OkResponse,
        headers(("Set-Cookie" = String, description = "Clears the session cookie."))
    ),
    (
        status = 500,
        body = crate::dto::error::ErrorEnvelope,
        description = "The session has ended and the cookie is cleared, but that couldn't be saved (`sign_out_not_saved`). Free up disk space, then sign out other sessions.",
        headers(("Set-Cookie" = String, description = "Clears the session cookie."))
    ))
)]
pub(crate) async fn logout(State(s): State<ApiState>, headers: HeaderMap) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    let cleared = s.auth.logout_cookie();
    let cookie = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    if let Some(cookie) = cookie.map(str::to_owned) {
        // It writes a file: not on the async threads.
        let auth = s.auth.clone();
        let ended = tokio::task::spawn_blocking(move || auth.sign_out(&cookie))
            .await
            .map_err(internal)?;
        if let Err(e) = ended {
            return Ok(([(header::SET_COOKIE, cleared)], not_saved(e)).into_response());
        }
    }
    Ok(with_cookie(cleared))
}

/// Signed out, but only until a restart: said as it is, never as done.
fn not_saved(e: AuthError) -> ApiError {
    let _logged = internal(e);
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "sign_out_not_saved",
        "You're signed out in this browser. Lodestar couldn't save that, so free up disk space and sign out other sessions once you're back in.",
    )
}

/// Changes the password and ends every other session.
#[utoipa::path(
    operation_id = "changePassword",
    post,
    path = "/password",
    tag = "auth",
    request_body = PasswordRequest,
    responses((
        status = 200,
        body = SignedInResponse,
        description = "Changed; a new session cookie is set.",
        headers(("Set-Cookie" = String, description = "The new session cookie."))
    ))
)]
pub(crate) async fn change_password(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<PasswordRequest>,
) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    let slot = s.auth.hash_slot().await.map_err(|e| auth_error(e, "old"))?;
    let auth = s.auth.clone();
    let session = tokio::task::spawn_blocking(move || {
        auth.change_password_with(&slot, ip, &body.old, &body.new)
    })
    .await
    .map_err(internal)?
    .map_err(|e| match e {
        // The old password is the one that's wrong; the new one
        // is the one that's weak.
        AuthError::BadPassword => auth_error(e, "old"),
        e => auth_error(e, "new"),
    })?;
    Ok(signed_in(session))
}

fn proxy_settings(auth: &Auth) -> ProxySettings {
    let c = auth.proxy();
    ProxySettings {
        allowed_users: c.allowed_users,
        enabled: c.enabled,
        forced_off: auth.proxy_forced_off(),
        header: c.header,
        trusted: c.trusted,
        trusts_gateway: auth.proxy_trusts_gateway(),
    }
}

/// The trusted reverse-proxy header settings (§12). `forced_off` says
/// `LODESTAR_PROXY_AUTH=off` turned them off for this run.
#[utoipa::path(
    operation_id = "getProxyAuth",
    get,
    path = "/auth/proxy",
    tag = "auth",
    responses((status = 200, body = ProxySettings))
)]
pub(crate) async fn get_proxy(State(s): State<ApiState>) -> axum::Json<ProxySettings> {
    axum::Json(proxy_settings(&s.auth))
}

/// Changes the trusted reverse-proxy header settings. Needs the password
/// (428 `confirm_required` without it).
#[utoipa::path(
    operation_id = "putProxyAuth",
    put,
    path = "/auth/proxy",
    tag = "auth",
    request_body = ProxyUpdate,
    responses((status = 200, body = ProxySettings))
)]
pub(crate) async fn put_proxy(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<ProxyUpdate>,
) -> ApiResult<axum::Json<ProxySettings>> {
    same_origin_json(&headers)?;
    let ProxyUpdate {
        allowed_users,
        enabled,
        header,
        password,
        trusted,
    } = body;
    let config = ProxyConfig {
        enabled,
        trusted,
        header,
        allowed_users,
    };
    // A bad value is reported before the password is asked for.
    Proxy::compile(config.clone()).map_err(bad_proxy)?;
    confirm_fresh_password(&s.auth, ip, password).await?;
    // Saving writes auth.json under the auth lock: off the async workers.
    let auth = s.auth.clone();
    let saved = tokio::task::spawn_blocking(move || auth.set_proxy(config))
        .await
        .map_err(internal)?
        .map_err(|e| match e {
            SetProxyError::Invalid(e) => bad_proxy(e),
            SetProxyError::Storage(e) => internal(e),
        })?;
    // How many ranges are trusted, never who may sign in.
    lodestar_log::log_event!(
        super::log_events::AUTH_PROXY_CHANGED,
        client = lodestar_log::Client(ip),
        enabled = saved.enabled,
        trusted = super::log_events::count(saved.trusted.len())
    );
    Ok(axum::Json(proxy_settings(&s.auth)))
}

fn bad_proxy(e: super::ProxyError) -> ApiError {
    ApiError::bad_request("bad_proxy_settings", e.message).field(e.field)
}

/// Signs out every other browser: rotates the session key and sets a new
/// cookie for this one. Needs the password (428 `confirm_required`
/// without it).
#[utoipa::path(
    operation_id = "revokeOtherSessions",
    post,
    path = "/sessions/revoke-others",
    tag = "auth",
    request_body = ConfirmRequest,
    responses((
        status = 200,
        body = SignedInResponse,
        description = "Every other session ended; a new session cookie is set.",
        headers(("Set-Cookie" = String, description = "The new session cookie."))
    ))
)]
pub(crate) async fn revoke_other_sessions(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<ConfirmRequest>,
) -> ApiResult<Response> {
    same_origin_json(&headers)?;
    confirm_fresh_password(&s.auth, ip, body.password).await?;
    let auth = s.auth.clone();
    let session = tokio::task::spawn_blocking(move || auth.rotate_sessions())
        .await
        .map_err(internal)?
        .map_err(|e| auth_error(e, "password"))?;
    lodestar_log::log_event!(
        super::log_events::AUTH_SESSIONS_REVOKED,
        client = lodestar_log::Client(ip)
    );
    Ok(signed_in(session))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An auth 429 (`/setup/token`, `/setup`, `/login` and the
    /// fresh-password check) names no wait, so the forms wait their default
    /// 12 s. A `Retry-After` this server writes is whole seconds, the one
    /// form the setup token check reads (X-setup-token-nits).
    #[test]
    fn an_auth_rate_limit_names_no_wait() {
        let resp = auth_error(AuthError::RateLimited, "password").into_response();
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(resp.headers().get(header::RETRY_AFTER).is_none());
        assert_eq!(
            super::super::limit::retry_after(std::time::Duration::from_secs(12)),
            "12"
        );
    }
}
