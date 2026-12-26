//! `/companions` (architecture §18.10, §12; plan
//! `docs/plan/2026-11-06-v06-companions.md` CMP-6, Q5): Settings →
//! Companions' list, detail and actions, admin only.
//!
//! - `GET /companions`, `GET /companions/{id}`: every catalogue companion,
//!   what Lodestar installed, its health, and whether it can be installed
//!   here (or why not, as a stable code).
//! - `GET /companions/{id}/install`: the pinned version, SHA-256, size and
//!   licence an install or update would fetch. `POST` installs or updates
//!   only when the body echoes that version and SHA-256, as
//!   `lodestar companion install --sha256` does; the manager checks again.
//! - `GET /companions/{id}/remove`: exactly what removal deletes. `POST`
//!   deletes it only with `confirm` naming the companion.
//! - `POST /companions/{id}/restart`, `GET /companions/{id}/logs`.
//! - `PUT /companions/{id}/egress`: its route (Q18), checked as a source's
//!   route is and confirmed with the admin password, as a source's route
//!   change is. Saved, then the companion is restarted on it; the answer
//!   says whether that restart began (`restarting`), never more.
//! - `PUT /companions/{id}/login`: whom its web login is asked of. Asking
//!   fewer people needs the admin password again. `POST …/login/lodestar`:
//!   Lodestar's own login in place of yours.
//! - `POST /companions/{id}/template`: CMP-7's compose service or Unraid
//!   template, from checked inputs. Nothing is stored.
//! - `POST /companions/{id}/credentials/{field}/reveal`: one stored
//!   credential, after the admin password is entered again; logged as
//!   `companions.credential_revealed` with names only, never the value
//!   (Q5). `…/regenerate` replaces it.
//!
//! **The binary answers** through [`CompanionsApi`], an `Extension` the
//! server layers beside `/system`. Without one (a fixture, or companions
//! off for this run) every route is `503 companions_unavailable`. Until
//! CMP-5g wires the supervisor, the binary's actions answer
//! `409 not_wired` before anything is downloaded or changed.
//!
//! **Security:** every route is behind a session (API keys, feed tokens
//! and anything else that isn't the signed-in admin are refused), writes
//! are same-origin JSON, and errors carry stable codes: never a path, a
//! URL or a credential. A credential leaves only in the reveal's body,
//! with `Cache-Control: no-store`.

use std::sync::Arc;

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use lodestar_log::{Client, log_event};
use utoipa::OpenApi;

use crate::dto::companions::{
    Companion, CompanionAccepted, CompanionEgressChanged, CompanionEgressRequest,
    CompanionInstallRequest, CompanionList, CompanionLoginChanged, CompanionLoginRequest,
    CompanionLogs, CompanionRestartRequest, CompanionTemplate, InstallOffer, LoginAsk, RemovalPlan,
    RemoveRequest, RevealRequest, RevealedCredential, SandboxLevel, TemplateRequest,
};
use crate::dto::error::ErrorEnvelope;
use crate::dto::ops::EgressSetting;
use crate::error::{ApiError, ApiResult, internal};
use crate::extract::{self, ClientIp, Path, same_origin_json};
use crate::log_events::COMPANIONS_CREDENTIAL_REVEALED;
use crate::ops::BoxFuture;
use crate::{ApiState, auth};

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(
    paths(
        list_companions,
        get_companion,
        install_offer,
        install_companion,
        removal_plan,
        remove_companion,
        restart_companion,
        set_companion_egress,
        set_companion_login,
        use_lodestar_login,
        companion_logs,
        companion_template,
        reveal_credential,
        regenerate_credential
    ),
    tags((name = "companions", description = "Companions: install, update, remove, templates and the credential reveal (§18.10, Q5)."))
)]
pub(crate) struct ApiDoc;

/// A credential the binary opened for the reveal. `id` and `field` are
/// the catalogue's own names, so they can be logged.
pub struct Revealed {
    pub id: &'static str,
    pub field: &'static str,
    pub value: String,
}

impl std::fmt::Debug for Revealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Revealed")
            .field("id", &self.id)
            .field("field", &self.field)
            .finish_non_exhaustive()
    }
}

/// What these routes ask of the companion manager. `id` and `field` are
/// as the request gave them: the binary checks them against the
/// catalogue.
pub trait CompanionsApi: Send + Sync + std::fmt::Debug {
    fn list(&self) -> BoxFuture<'_, Result<Vec<Companion>, CompanionsError>>;
    fn get(&self, id: String) -> BoxFuture<'_, Result<Companion, CompanionsError>>;
    fn offer(&self, id: String) -> BoxFuture<'_, Result<InstallOffer, CompanionsError>>;
    /// Installs or updates to the confirmed pin. The binary passes both
    /// values to the manager, which compares them with the pin again.
    /// `downloads`: where a native qBittorrent saves (CMP-02).
    /// `accept_unsandboxed`: you accept a sandbox level of `none`; the
    /// manager checks it against the level again.
    fn install(
        &self,
        id: String,
        version: String,
        sha256: String,
        downloads: Option<String>,
        accept_unsandboxed: bool,
    ) -> BoxFuture<'_, Result<Companion, CompanionsError>>;
    /// What removing it deletes, without deleting anything.
    fn removal(&self, id: String) -> BoxFuture<'_, Result<RemovalPlan, CompanionsError>>;
    fn remove(&self, id: String) -> BoxFuture<'_, Result<RemovalPlan, CompanionsError>>;
    /// `accept`: the level you were shown and accept for a companion held
    /// at `sandbox_level_dropped`; recorded before it restarts, and refused
    /// `sandbox_level_dropped` when this computer is now below it.
    fn restart(
        &self,
        id: String,
        accept: Option<SandboxLevel>,
    ) -> BoxFuture<'_, Result<(), CompanionsError>>;
    /// Recent output, already redacted by the binary with the companion's
    /// own credentials.
    fn logs(&self, id: String) -> BoxFuture<'_, Result<Vec<String>, CompanionsError>>;
    fn template(
        &self,
        id: String,
        request: TemplateRequest,
    ) -> BoxFuture<'_, Result<CompanionTemplate, CompanionsError>>;
    /// Opens one stored credential. Only called after the fresh-password
    /// check has passed.
    fn reveal(&self, id: String, field: String)
    -> BoxFuture<'_, Result<Revealed, CompanionsError>>;
    /// Replaces one credential with a new random one, written into the
    /// companion's own config and stored sealed. Never reads the old one.
    fn regenerate(&self, id: String, field: String) -> BoxFuture<'_, Result<(), CompanionsError>>;
    /// Saves `egress` as its route, already checked as a source's route
    /// is, then restarts it on it. Refused, with nothing saved, for an
    /// unknown id (`Unknown`), one that takes no route (`takes_no_route`)
    /// or can't follow this one (`cant_follow_route`),
    /// one Lodestar didn't install (`not_installed`) and one another
    /// operation holds (`busy`). Once saved it's `Ok`: `restarting` says
    /// whether the restart began. Off by default: a binary that doesn't
    /// implement it refuses `not_wired`, and nothing is saved.
    fn set_egress(
        &self,
        id: String,
        egress: EgressSetting,
    ) -> BoxFuture<'_, Result<CompanionEgressChanged, CompanionsError>> {
        let _ = (id, egress);
        Box::pin(async { Err(CompanionsError::Refused("not_wired")) })
    }
    /// Saves whom its web login is asked of, and sets it at once in one
    /// that runs. For [`LoginAsk::NotLocal`] only called after the
    /// fresh-password check has passed. Refused, with nothing saved, for
    /// one without a login Lodestar looks after (`takes_no_login`), one it
    /// didn't install (`not_installed`) and one another operation holds
    /// (`busy`).
    fn set_login(
        &self,
        id: String,
        ask: LoginAsk,
    ) -> BoxFuture<'_, Result<CompanionLoginChanged, CompanionsError>> {
        let _ = (id, ask);
        Box::pin(async { Err(CompanionsError::Refused("not_wired")) })
    }
    /// Puts Lodestar's own web login in place of one you made in the
    /// companion.
    fn use_lodestar_login(&self, id: String) -> BoxFuture<'_, Result<(), CompanionsError>> {
        let _ = id;
        Box::pin(async { Err(CompanionsError::Refused("not_wired")) })
    }
}

/// Why a companions route refused. Every variant is a stable code; none
/// carries a path, a URL or a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompanionsError {
    /// No catalogue entry has this id.
    Unknown,
    /// That credential isn't stored for it.
    NoCredential,
    /// The confirmation doesn't name what was shown.
    Mismatch,
    /// The manager refused (`not_wired`, `busy`, `native_in_container`,
    /// `awaiting_pin`, `not_installed`, …). Nothing was changed.
    Refused(&'static str),
    /// A template input was refused: which field, when one alone is to
    /// blame, and why.
    BadInput {
        field: Option<&'static str>,
        code: &'static str,
    },
    /// Logged by code, never shown.
    Internal(&'static str),
}

/// The sentence for a refusal code; a code without one gets a general
/// sentence (the code itself is always in the envelope).
fn refusal_message(code: &str) -> &'static str {
    match code {
        "not_wired" => "This version of Lodestar can't run companions yet, so nothing was changed.",
        "listener_untrusted" => {
            "Another account, or another companion, runs the program on this companion's port, so Lodestar won't send it a key or password. Add the companion by its HTTPS address, or run it under Lodestar's account or as a service."
        }
        "listener_unverified" => {
            "Lodestar can't tell which account runs the program on this companion's port, so it won't send it a key or password. Make sure the companion is running, then try again, or add it by its HTTPS address."
        }
        "loopback_name" => {
            "That name points at this computer. Enter it as localhost, with the same port."
        }
        "native_in_container" => {
            "Lodestar runs in a container, where companions aren't installed for you. Use its compose service or Unraid template instead."
        }
        "unsupported_platform" => "Companions can't be installed on this platform.",
        "awaiting_pin" | "no_build" => {
            "This release of Lodestar has no checked build of it for this machine."
        }
        "guided_only" => "On Windows its own installer is offered for you to run.",
        "busy" => "Another change to this companion is under way. Try again when it's done.",
        "already_current" => "That version is already installed.",
        "not_installed" => "Lodestar didn't install it.",
        "login_yours" => {
            "You made this login in the companion itself, so change its password there."
        }
        "login_not_set" => {
            "The companion didn't confirm the new password. Make sure it's running, then make a new one again."
        }
        "login_restart_failed" => {
            "The companion didn't start with that setting, so everyone still has to sign in. Check that it's running, then try again."
        }
        "start_no_answer" => {
            "The companion started but didn't answer, so nothing was changed. Its log may say why. Then try again."
        }
        "start_ended" => {
            "The companion started and stopped by itself, so nothing was changed. Its log may say why. Then try again."
        }
        "start_not_made" => {
            "Lodestar couldn't start the companion, so nothing was changed. Try again. If it happens again, please report it."
        }
        "start_noexec" => {
            "Programs can't run from the folder Lodestar installs companions in, so nothing was downloaded. With the Linux service, install the lodestar.service file from this version's download, run systemctl daemon-reload, then restart Lodestar. Otherwise, mount that disk without noexec. Then try again."
        }
        "start_noexec_unknown" => {
            "Lodestar couldn't check whether programs can run from the folder it installs companions in, so nothing was downloaded. Try again. If it happens again, please report it."
        }
        "start_port_taken" => {
            "Another program uses the companion's port, so nothing was changed. Stop that program, then try again."
        }
        "login_not_saved" => {
            "Lodestar couldn't save the setting, so it stopped the companion. Make sure the disk Lodestar's data is on isn't full, choose again who has to sign in, then restart the companion."
        }
        "credential_present" => "A key or password you added is stored for it. Remove that first.",
        "unsandboxed_unconfirmed" => {
            "This program would run without a sandbox, so it could read Lodestar's data. Confirm that you accept this, then try again."
        }
        "sandbox_level_dropped" => {
            "The sandbox on this computer is now below the level this companion was installed with, so it wasn't started. Check its sandbox level, accept it if you're sure, then try again."
        }
        "folder_in_use" => {
            "Its folder in the data folder holds files Lodestar didn't put there, so it's left alone."
        }
        "no_launch_profile" => "This version of Lodestar can't run it yet.",
        "no_template" => "It doesn't offer that template.",
        "managed_client_in_use" => {
            "The download client Lodestar manages is already set up in Integrations. Remove it there first, then install again."
        }
        "managed_source_in_use" => {
            "The Prowlarr source uses your own Prowlarr, so Lodestar won't install, update or hand over its own. Keep using yours."
        }
        "already_added" => {
            "You added this companion yourself. Forget it on its screen first, then install it here."
        }
        "sink_refused" => {
            "Lodestar couldn't update its settings for this companion in Integrations or Sources. Check them, then try again."
        }
        "cant_follow_route" => {
            "This companion can't follow that route, so it would never start on it. Choose another route."
        }
        "takes_no_login" => "Lodestar looks after no web login for this companion.",
        "takes_no_route" => {
            "This companion takes no route of its own: its traffic is the network for the others."
        }
        "timed_out" => {
            "This took too long, so Lodestar stopped waiting. Check the companion, then try again."
        }
        _ => "The companion manager refused this; nothing was changed.",
    }
}

impl From<CompanionsError> for ApiError {
    fn from(e: CompanionsError) -> ApiError {
        match e {
            CompanionsError::Unknown => ApiError::new(
                StatusCode::NOT_FOUND,
                "unknown_companion",
                "There's no companion with that id.",
            ),
            CompanionsError::NoCredential => ApiError::new(
                StatusCode::NOT_FOUND,
                "no_credential",
                "That credential isn't stored for this companion.",
            ),
            CompanionsError::Mismatch => ApiError::new(
                StatusCode::CONFLICT,
                "confirmation_mismatch",
                "The confirmation doesn't match what was shown. Look again, then confirm.",
            ),
            CompanionsError::Refused(code) => {
                ApiError::new(StatusCode::CONFLICT, code, refusal_message(code))
            }
            CompanionsError::BadInput { field, code } => {
                let message = match field {
                    Some("downloads") => "That downloads folder can't be used.",
                    _ => "That value can't be used in a template.",
                };
                let e = ApiError::bad_request(code, message);
                match field {
                    Some(f) => e.field(f),
                    None => e,
                }
            }
            CompanionsError::Internal(code) => internal(format!("companions: {code}")),
        }
    }
}

pub fn routes() -> Router<ApiState> {
    auth::protected(
        Router::new()
            .route("/companions", get(list_companions))
            .route("/companions/{id}", get(get_companion))
            .route(
                "/companions/{id}/install",
                get(install_offer).post(install_companion),
            )
            .route(
                "/companions/{id}/remove",
                get(removal_plan).post(remove_companion),
            )
            .route("/companions/{id}/restart", post(restart_companion))
            .route("/companions/{id}/egress", put(set_companion_egress))
            .route("/companions/{id}/login", put(set_companion_login))
            .route("/companions/{id}/login/lodestar", post(use_lodestar_login))
            .route("/companions/{id}/logs", get(companion_logs))
            .route("/companions/{id}/template", post(companion_template))
            .route(
                "/companions/{id}/credentials/{field}/reveal",
                post(reveal_credential),
            )
            .route(
                "/companions/{id}/credentials/{field}/regenerate",
                post(regenerate_credential),
            ),
    )
}

type Handle = Option<Extension<Arc<dyn CompanionsApi>>>;

fn api(handle: Handle) -> ApiResult<Arc<dyn CompanionsApi>> {
    handle.map(|Extension(c)| c).ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "companions_unavailable",
            "Companions aren't available in this process.",
        )
    })
}

/// A catalogue id's shape (`[a-z0-9-]`, 1–32): anything else is unknown
/// before the binary is asked.
fn check_id(id: &str) -> Result<(), CompanionsError> {
    let ok = (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(CompanionsError::Unknown)
    }
}

/// A credential field's shape; the binary knows which exist.
fn check_field(field: &str) -> Result<(), CompanionsError> {
    let ok = (1..=32).contains(&field.len())
        && field
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(CompanionsError::NoCredential)
    }
}

/// Every catalogue companion.
#[utoipa::path(
    operation_id = "listCompanions",
    get,
    path = "/companions",
    tag = "companions",
    responses(
        (status = 200, body = CompanionList),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn list_companions(handle: Handle) -> ApiResult<Json<CompanionList>> {
    let companions = api(handle)?.list().await?;
    Ok(Json(CompanionList { companions }))
}

/// One companion.
#[utoipa::path(
    operation_id = "getCompanion",
    get,
    path = "/companions/{id}",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id, e.g. `qbittorrent`.")),
    responses(
        (status = 200, body = Companion),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn get_companion(
    handle: Handle,
    Path(id): Path<String>,
) -> ApiResult<Json<Companion>> {
    check_id(&id)?;
    Ok(Json(api(handle)?.get(id).await?))
}

/// What installing or updating it would fetch: show this, then confirm
/// by echoing `version` and `sha256`.
#[utoipa::path(
    operation_id = "getCompanionInstallOffer",
    get,
    path = "/companions/{id}/install",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    responses(
        (status = 200, body = InstallOffer),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 409, description = "Why it can't be installed here: `native_in_container`, `unsupported_platform`, `awaiting_pin`, `no_build`, `guided_only`, `already_current`, ….", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn install_offer(
    handle: Handle,
    Path(id): Path<String>,
) -> ApiResult<Json<InstallOffer>> {
    check_id(&id)?;
    Ok(Json(api(handle)?.offer(id).await?))
}

/// Installs or updates it to the pinned version you confirmed. The body
/// echoes the offer's `version` and `sha256`; anything else is refused
/// before anything is fetched. Where the offer's sandbox level is `none`,
/// the body also sets `accept_unsandboxed`.
#[utoipa::path(
    operation_id = "installCompanion",
    post,
    path = "/companions/{id}/install",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    request_body = CompanionInstallRequest,
    responses(
        (status = 200, body = Companion),
        (status = 422, description = "`bad_body`.", body = ErrorEnvelope),
        (status = 403, description = "`cross_origin`.", body = ErrorEnvelope),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 400, description = "The downloads folder (`field: downloads`, X-crfix-companions CMP-02): `downloads_required`, `bad_downloads`, `downloads_not_found`, `downloads_overlap_data`, `downloads_inside_companion`, `downloads_not_writable` or `takes_no_downloads`.", body = ErrorEnvelope),
        (status = 409, description = "`confirmation_mismatch`, `unsandboxed_unconfirmed` (sandbox level `none` without `accept_unsandboxed`), `not_wired`, `busy`, why it can't be installed here (`start_noexec`: programs can't run from the companions folder; `start_noexec_unknown`: that couldn't be read), or how far a start that was undone got: `start_not_made`, `start_port_taken`, `start_ended`, `start_no_answer`.", body = ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type`: not JSON.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn install_companion(
    handle: Handle,
    headers: HeaderMap,
    Path(id): Path<String>,
    extract::Json(body): extract::Json<CompanionInstallRequest>,
) -> ApiResult<Json<Companion>> {
    same_origin_json(&headers)?;
    check_id(&id)?;
    let api = api(handle)?;
    // Refused here first, so a stale or typed-wrong confirmation never
    // reaches the manager; the manager compares with the pin again.
    let offer = api.offer(id.clone()).await?;
    let sha256 = body.sha256.trim().to_ascii_lowercase();
    if body.version != offer.version || sha256 != offer.sha256 {
        return Err(CompanionsError::Mismatch.into());
    }
    if offer.sandbox.level == SandboxLevel::None && !body.accept_unsandboxed {
        return Err(CompanionsError::Refused("unsandboxed_unconfirmed").into());
    }
    Ok(Json(
        api.install(
            id,
            body.version,
            sha256,
            body.downloads,
            body.accept_unsandboxed,
        )
        .await?,
    ))
}

/// Exactly what removing it deletes. Nothing is deleted.
#[utoipa::path(
    operation_id = "getCompanionRemoval",
    get,
    path = "/companions/{id}/remove",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    responses(
        (status = 200, body = RemovalPlan),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 409, description = "`not_installed`, `native_in_container`.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn removal_plan(
    handle: Handle,
    Path(id): Path<String>,
) -> ApiResult<Json<RemovalPlan>> {
    check_id(&id)?;
    Ok(Json(api(handle)?.removal(id).await?))
}

/// Removes it: stops it, deletes its credentials, then its folder. `confirm`
/// must be the companion's id.
#[utoipa::path(
    operation_id = "removeCompanion",
    post,
    path = "/companions/{id}/remove",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    request_body = RemoveRequest,
    responses(
        (status = 200, body = RemovalPlan),
        (status = 422, description = "`bad_body`.", body = ErrorEnvelope),
        (status = 403, description = "`cross_origin`.", body = ErrorEnvelope),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 409, description = "`confirmation_mismatch`, `not_installed`, `busy`.", body = ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type`: not JSON.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn remove_companion(
    handle: Handle,
    headers: HeaderMap,
    Path(id): Path<String>,
    extract::Json(body): extract::Json<RemoveRequest>,
) -> ApiResult<Json<RemovalPlan>> {
    same_origin_json(&headers)?;
    check_id(&id)?;
    let api = api(handle)?;
    if body.confirm != id {
        return Err(CompanionsError::Mismatch.into());
    }
    Ok(Json(api.remove(id).await?))
}

/// Restarts it. `202`: the companion's row shows when it's back. The body
/// may be left out. A companion held at `sandbox_level_dropped` restarts
/// only with `accept_unsandboxed` and the `level` you were shown, which
/// is recorded as confirmed first.
#[utoipa::path(
    operation_id = "restartCompanion",
    post,
    path = "/companions/{id}/restart",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    request_body(content = Option<CompanionRestartRequest>, description = "Optional."),
    responses(
        (status = 202, body = CompanionAccepted),
        (status = 403, description = "`cross_origin`.", body = ErrorEnvelope),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 409, description = "`not_installed`, `not_wired`, `busy`, `sandbox_level_dropped` (the sandbox here is below the level its install was confirmed at, or the `level` you accepted isn't the one it gives now).", body = ErrorEnvelope),
        (status = 422, description = "`bad_body`: not a restart request, or `accept_unsandboxed` and `level` not given together.", body = ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type`: not JSON.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn restart_companion(
    handle: Handle,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> ApiResult<(StatusCode, Json<CompanionAccepted>)> {
    same_origin_json(&headers)?;
    check_id(&id)?;
    let bad = || {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_body",
            "The request body isn't valid JSON for this endpoint.",
        )
    };
    // Left out, `null` or an object: as a guided plan's body is read.
    let request = match body.iter().find(|b| !b.is_ascii_whitespace()) {
        None => CompanionRestartRequest::default(),
        Some(b'n') => match serde_json::from_slice::<Option<CompanionRestartRequest>>(&body) {
            Ok(None) => CompanionRestartRequest::default(),
            _ => return Err(bad()),
        },
        Some(b'{') => {
            serde_json::from_slice::<CompanionRestartRequest>(&body).map_err(|_| bad())?
        }
        Some(_) => return Err(bad()),
    };
    let accept = match (request.accept_unsandboxed, request.level) {
        (true, Some(level)) => Some(level),
        (false, None) => None,
        _ => return Err(bad()),
    };
    api(handle)?.restart(id.clone(), accept).await?;
    Ok((StatusCode::ACCEPTED, Json(CompanionAccepted { id })))
}

/// Sets its route, then restarts it on the new route. The route is checked
/// as a source's is (`direct`, or `socks5` with a usable `host:port`; the
/// `interface` and `bind_address` routes, whose lookups would leave outside
/// them, are `409 route_unavailable`), and a SOCKS5 route's kill switch is
/// always on. Like a source's route change it needs the admin `password`
/// (`428 confirm_required`). `200` once saved: `restarting` says whether
/// its restart on the new route began (its row's `health` shows when it's
/// back); when it didn't, `not_restarted` says why, and the route is used
/// at its next start.
#[utoipa::path(
    operation_id = "setCompanionEgress",
    put,
    path = "/companions/{id}/egress",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    request_body = CompanionEgressRequest,
    responses(
        (status = 200, body = CompanionEgressChanged),
        (status = 400, description = "`invalid_egress`, with `field`.", body = ErrorEnvelope),
        (status = 401, description = "`bad_password`.", body = ErrorEnvelope),
        (status = 403, description = "`cross_origin`.", body = ErrorEnvelope),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 409, description = "`route_unavailable`, `takes_no_route`, `cant_follow_route` (it can't follow that route kind: qBittorrent takes no SOCKS5 proxy), `not_installed`, `busy`, `not_wired`. Nothing was saved.", body = ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type`: not JSON.", body = ErrorEnvelope),
        (status = 422, description = "`bad_body`.", body = ErrorEnvelope),
        (status = 428, description = "`confirm_required`: no password.", body = ErrorEnvelope),
        (status = 429, description = "`rate_limited`: too many password attempts.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn set_companion_egress(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    handle: Handle,
    headers: HeaderMap,
    Path(id): Path<String>,
    extract::Json(body): extract::Json<CompanionEgressRequest>,
) -> ApiResult<Json<CompanionEgressChanged>> {
    same_origin_json(&headers)?;
    let api = api(handle)?;
    let CompanionEgressRequest { egress, password } = body;
    // The password first, as for a source's route and the reveal, so the
    // shape of a guess learns nothing.
    auth::confirm_fresh_password(&s.auth, ip, password).await?;
    check_id(&id)?;
    crate::ops::check_egress(&egress)?;
    Ok(Json(api.set_egress(id, egress).await?))
}

/// Sets whom its web login is asked of. Lodestar restarts the companion when
/// the setting needs it, and answers once it runs again. Asking fewer people
/// (`not_local`) needs the admin `password` (`428 confirm_required`); going
/// back to `always` doesn't.
/// `200` once saved: `applied` says whether the companion does so now; when
/// it doesn't, it does from its next start.
#[utoipa::path(
    operation_id = "setCompanionLogin",
    put,
    path = "/companions/{id}/login",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    request_body = CompanionLoginRequest,
    responses(
        (status = 200, body = CompanionLoginChanged),
        (status = 401, description = "`bad_password`.", body = ErrorEnvelope),
        (status = 403, description = "`cross_origin`.", body = ErrorEnvelope),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 409, description = "`takes_no_login`, `not_installed`, `busy`, `not_wired`, `sandbox_level_dropped`: nothing was saved. `login_restart_failed`: it didn't start with `not_local`, so `always` was saved. `login_not_saved`: `always` couldn't be saved, so it's stopped.", body = ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type`: not JSON.", body = ErrorEnvelope),
        (status = 422, description = "`bad_body`.", body = ErrorEnvelope),
        (status = 428, description = "`confirm_required`: no password.", body = ErrorEnvelope),
        (status = 429, description = "`rate_limited`: too many password attempts.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn set_companion_login(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    handle: Handle,
    headers: HeaderMap,
    Path(id): Path<String>,
    extract::Json(body): extract::Json<CompanionLoginRequest>,
) -> ApiResult<Json<CompanionLoginChanged>> {
    same_origin_json(&headers)?;
    let api = api(handle)?;
    let CompanionLoginRequest { ask, password } = body;
    // Whatever is set now: only `always` can't let anyone in.
    match ask {
        LoginAsk::Always => {}
        LoginAsk::NotLocal => auth::confirm_fresh_password(&s.auth, ip, password).await?,
    }
    check_id(&id)?;
    Ok(Json(api.set_login(id, ask).await?))
}

/// Puts Lodestar's own web login, with a new random password, in place of
/// one you made in the companion, whose password you've lost, say. That
/// one stops working. The password is the credential `webui_password`,
/// shown by its reveal.
#[utoipa::path(
    operation_id = "useLodestarLogin",
    post,
    path = "/companions/{id}/login/lodestar",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    responses(
        (status = 202, body = CompanionAccepted),
        (status = 403, description = "`cross_origin`.", body = ErrorEnvelope),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 409, description = "`takes_no_login`, `not_installed`, `busy`, `login_not_set` (the companion didn't confirm it), `sandbox_level_dropped`, `not_wired`.", body = ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type`: not JSON.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn use_lodestar_login(
    handle: Handle,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<CompanionAccepted>)> {
    same_origin_json(&headers)?;
    check_id(&id)?;
    api(handle)?.use_lodestar_login(id.clone()).await?;
    Ok((StatusCode::ACCEPTED, Json(CompanionAccepted { id })))
}

/// Its recent output, with its credentials redacted.
#[utoipa::path(
    operation_id = "getCompanionLogs",
    get,
    path = "/companions/{id}/logs",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    responses(
        (status = 200, body = CompanionLogs),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 409, description = "`not_installed`, `not_wired`.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn companion_logs(
    handle: Handle,
    Path(id): Path<String>,
) -> ApiResult<([(header::HeaderName, &'static str); 1], Json<CompanionLogs>)> {
    check_id(&id)?;
    let lines = api(handle)?.logs(id.clone()).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(CompanionLogs { id, lines }),
    ))
}

/// Its compose service or Unraid template, for running it as its own
/// container. Each value is checked as `lodestar companion compose`
/// checks it; nothing is stored.
#[utoipa::path(
    operation_id = "getCompanionTemplate",
    post,
    path = "/companions/{id}/template",
    tag = "companions",
    params(("id" = String, Path, description = "The catalogue id.")),
    request_body = TemplateRequest,
    responses(
        (status = 200, body = CompanionTemplate),
        (status = 400, description = "`bad_template_input` and the rule's own code, with `field`.", body = ErrorEnvelope),
        (status = 422, description = "`bad_body`.", body = ErrorEnvelope),
        (status = 403, description = "`cross_origin`.", body = ErrorEnvelope),
        (status = 404, description = "`unknown_companion`.", body = ErrorEnvelope),
        (status = 409, description = "`no_template`, `awaiting_pin`, ….", body = ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type`: not JSON.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn companion_template(
    handle: Handle,
    headers: HeaderMap,
    Path(id): Path<String>,
    extract::Json(body): extract::Json<TemplateRequest>,
) -> ApiResult<Json<CompanionTemplate>> {
    same_origin_json(&headers)?;
    check_id(&id)?;
    Ok(Json(api(handle)?.template(id, body).await?))
}

/// Shows one stored credential, after the admin password is entered
/// again (Q5), so you can sign in to the companion's own web page. Logged
/// as `companions.credential_revealed`, without the value.
#[utoipa::path(
    operation_id = "revealCompanionCredential",
    post,
    path = "/companions/{id}/credentials/{field}/reveal",
    tag = "companions",
    params(
        ("id" = String, Path, description = "The catalogue id."),
        ("field" = String, Path, description = "`webui_password` or `api_key`."),
    ),
    request_body = RevealRequest,
    responses(
        (status = 200, body = RevealedCredential),
        (status = 401, description = "`bad_password`.", body = ErrorEnvelope),
        (status = 403, description = "`cross_origin`.", body = ErrorEnvelope),
        (status = 404, description = "`unknown_companion`, `no_credential`.", body = ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type`: not JSON.", body = ErrorEnvelope),
        (status = 422, description = "`bad_body`.", body = ErrorEnvelope),
        (status = 428, description = "`confirm_required`: no password.", body = ErrorEnvelope),
        (status = 429, description = "`rate_limited`: too many password attempts.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn reveal_credential(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    handle: Handle,
    headers: HeaderMap,
    Path((id, field)): Path<(String, String)>,
    extract::Json(body): extract::Json<RevealRequest>,
) -> ApiResult<(
    [(header::HeaderName, &'static str); 1],
    Json<RevealedCredential>,
)> {
    same_origin_json(&headers)?;
    let api = api(handle)?;
    // The password first, so the shape of a guess learns nothing.
    auth::confirm_fresh_password(&s.auth, ip, body.password).await?;
    check_id(&id)?;
    check_field(&field)?;
    let r = api.reveal(id, field).await?;
    log_event!(
        COMPANIONS_CREDENTIAL_REVEALED,
        companion = r.id,
        field = r.field,
        client = Client(ip)
    );
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(RevealedCredential {
            field: r.field.to_owned(),
            id: r.id.to_owned(),
            value: r.value,
        }),
    ))
}

/// Replaces one credential with a new random one, offered beside the
/// reveal (Q5). The old one stops working; it's never read or returned.
#[utoipa::path(
    operation_id = "regenerateCompanionCredential",
    post,
    path = "/companions/{id}/credentials/{field}/regenerate",
    tag = "companions",
    params(
        ("id" = String, Path, description = "The catalogue id."),
        ("field" = String, Path, description = "`webui_password` or `api_key`."),
    ),
    responses(
        (status = 202, body = CompanionAccepted),
        (status = 403, description = "`cross_origin`.", body = ErrorEnvelope),
        (status = 404, description = "`unknown_companion`, `no_credential`.", body = ErrorEnvelope),
        (status = 409, description = "`not_installed`, `not_wired`, `busy`, `login_yours` (the web login is one you made in the companion: change it there), `login_not_set` (the companion didn't confirm the new password), `sandbox_level_dropped` (held below the sandbox level its install was confirmed at: accept it through `POST /companions/{id}/restart` first).", body = ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type`: not JSON.", body = ErrorEnvelope),
        (status = 503, description = "`companions_unavailable`: companions are off in this process.", body = ErrorEnvelope),
    )
)]
pub(crate) async fn regenerate_credential(
    handle: Handle,
    headers: HeaderMap,
    Path((id, field)): Path<(String, String)>,
) -> ApiResult<(StatusCode, Json<CompanionAccepted>)> {
    same_origin_json(&headers)?;
    check_id(&id)?;
    check_field(&field)?;
    api(handle)?.regenerate(id.clone(), field).await?;
    Ok((StatusCode::ACCEPTED, Json(CompanionAccepted { id })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_map_to_stable_codes() {
        let cases = [
            (CompanionsError::Unknown, 404, "unknown_companion"),
            (CompanionsError::NoCredential, 404, "no_credential"),
            (CompanionsError::Mismatch, 409, "confirmation_mismatch"),
            (CompanionsError::Refused("not_wired"), 409, "not_wired"),
            (CompanionsError::Refused("busy"), 409, "busy"),
            (
                CompanionsError::Refused("takes_no_route"),
                409,
                "takes_no_route",
            ),
            (
                CompanionsError::Refused("cant_follow_route"),
                409,
                "cant_follow_route",
            ),
            (
                CompanionsError::Refused("managed_client_in_use"),
                409,
                "managed_client_in_use",
            ),
        ];
        for (e, status, code) in cases {
            let e = ApiError::from(e);
            assert_eq!((e.status().as_u16(), e.code()), (status, code));
        }
        let e = ApiError::from(CompanionsError::BadInput {
            field: Some("config_dir"),
            code: "bad_template_input",
        });
        assert_eq!((e.status().as_u16(), e.code()), (400, "bad_template_input"));
        assert_eq!(e.body()["error"]["field"], "config_dir");
        let e = ApiError::from(CompanionsError::BadInput {
            field: None,
            code: "interpolation",
        });
        assert!(e.body()["error"].get("field").is_none());
        let e = ApiError::from(CompanionsError::Internal("store"));
        assert_eq!(e.status().as_u16(), 500);
        assert!(!e.body().to_string().contains("store"));
    }

    /// #679's review, Important 2: the hand-over's refusals each say what
    /// to do, never the general sentence; the entry already there is
    /// removed in Integrations.
    #[test]
    fn the_hand_over_refusals_have_their_own_sentences() {
        let general = refusal_message("no_such_code");
        for code in [
            "managed_client_in_use",
            "managed_source_in_use",
            "already_added",
            "sink_refused",
            "timed_out",
        ] {
            assert_ne!(refusal_message(code), general, "{code}");
        }
        assert!(refusal_message("managed_client_in_use").contains("Integrations"));
        assert!(refusal_message("managed_source_in_use").contains("your own Prowlarr"));
    }

    /// A companion's listener that isn't trusted, or a name for loopback:
    /// each refusal says what to do.
    #[test]
    fn listener_refusals_say_what_to_do() {
        assert!(refusal_message("listener_untrusted").contains("HTTPS address"));
        assert!(refusal_message("listener_untrusted").contains("Lodestar's account"));
        assert!(refusal_message("listener_unverified").contains("HTTPS address"));
        assert!(refusal_message("loopback_name").contains("localhost"));
    }

    #[test]
    fn ids_and_fields_are_shape_checked() {
        assert!(check_id("qbittorrent").is_ok());
        for bad in ["", "Q", "../x", "a/b", "a.b", &"a".repeat(33)] {
            assert_eq!(check_id(bad), Err(CompanionsError::Unknown), "{bad:?}");
        }
        assert!(check_field("webui_password").is_ok());
        for bad in ["", "API", "a-b", "a/b"] {
            assert_eq!(check_field(bad), Err(CompanionsError::NoCredential));
        }
    }
}
