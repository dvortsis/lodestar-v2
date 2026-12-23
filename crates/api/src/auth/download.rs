//! Links a browser opens by itself: the four downloads (a log file, the
//! log archive, an Insights CSV and the bitmagnet export). A plain link
//! can't send [`super::PAGE_HEADER`], so the page asks for a ticket first
//! (`POST /download-ticket`) and then opens the address it's answered.
//!
//! - A ticket is a signature over the session's nonce, the exact address
//!   (path and query, as sent) and an expiry [`TTL`] away. It opens that
//!   one address, for the browser that holds the session's cookie, by GET
//!   only. A download that started in time runs to its end.
//! - It's the address's last parameter, and is taken off before the
//!   handler reads the query.
//! - A trusted proxy signs its own requests in, so its users get the
//!   plain address back.
//! - A browser tab that opens a link that no longer works gets a short
//!   page with a way back, not JSON.

use std::time::Duration;

use axum::extract::{OriginalUri, Request, State};
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::{Json as JsonBody, Router};

use super::http::{SessionAuth, check_session, notice_required};
use super::{Auth, PAGE_HEADER, constant_time_eq, labelled, now, session};
use crate::ApiState;
use crate::dto::auth::{DownloadTicket, DownloadTicketRequest};
use crate::error::{ApiError, ApiResult, internal, wrong_method};
use crate::extract::{Json, peer_ip, same_origin_json};

/// How long a ticket opens its address.
pub(super) const TTL: Duration = Duration::from_secs(60);
const PARAM: &str = "ticket=";
/// Longer than any address the page links to.
const MAX_ADDRESS: usize = 2048;
const LOG_FILES: &str = "/api/v1/logs/files/";

/// [`super::protected`] for routes a download ticket may open too.
pub(crate) fn downloads(routes: Router<ApiState>) -> Router<ApiState> {
    routes
        .method_not_allowed_fallback(wrong_method)
        .route_layer(middleware::from_fn(guard))
}

impl Auth {
    /// A ticket for `address` made `at`, for the session the `Cookie`
    /// header carries.
    fn ticket(&self, cookie_header: &str, address: &str, at: u64) -> Option<String> {
        self.with_key(|key| {
            let nonce = session(key, cookie_header)?.nonce;
            let expiry = (at + TTL.as_secs()).to_string();
            let mac = sign(key, nonce, &expiry, address);
            Some(format!("{expiry}.{mac}"))
        })
    }

    /// Whether `ticket` opens `address` at `at`, for the session the
    /// `Cookie` header carries.
    fn ticket_opens(&self, cookie_header: &str, address: &str, ticket: &str, at: u64) -> bool {
        self.with_key(|key| {
            let nonce = session(key, cookie_header)?.nonce;
            let (expiry, mac) = ticket.split_once('.')?;
            if expiry.parse::<u64>().ok()? <= at {
                return None;
            }
            let expected = sign(key, nonce, expiry, address);
            constant_time_eq(expected.as_bytes(), mac.as_bytes()).then_some(())
        })
        .is_some()
    }
}

fn sign(key: &[u8; 32], nonce: &str, expiry: &str, address: &str) -> String {
    labelled(key, "lodestar-download-v1", &[nonce, expiry, address])
}

/// Whether `address` is one of the four downloads, with no ticket yet.
fn downloadable(address: &str) -> bool {
    let (path, query) = address.split_once('?').unwrap_or((address, ""));
    let known = match path {
        "/api/v1/logs/archive.zip" | "/api/v1/insights/export.csv" | "/api/v1/export" => true,
        _ => path
            .strip_prefix(LOG_FILES)
            .is_some_and(|name| !name.is_empty() && !name.contains('/')),
    };
    known
        && address.len() <= MAX_ADDRESS
        && address
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'#' && b != b'\\')
        && !query.split('&').any(|p| p.starts_with(PARAM))
}

/// The address without its ticket, and the ticket, when it ends in one.
fn split(address: &str) -> Option<(&str, &str)> {
    let at = address.rfind(PARAM)?;
    let ticket = &address[at + PARAM.len()..];
    let plain = address[..at].strip_suffix(['?', '&'])?;
    (!ticket.contains('&')).then_some((plain, ticket))
}

/// The address to open for a download: with a ticket good for one minute,
/// for this address and this session only, as its last parameter.
#[utoipa::path(
    operation_id = "createDownloadTicket",
    post,
    path = "/download-ticket",
    tag = "auth",
    request_body = DownloadTicketRequest,
    responses(
        (status = 200, body = DownloadTicket),
        (status = 400, description = "Not a download's address (`bad_download_path`, `field: \"path\"`).", body = crate::dto::error::ErrorEnvelope),
        (status = 401, description = "No session (`login_required`).", body = crate::dto::error::ErrorEnvelope),
    )
)]
pub(crate) async fn create_ticket(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Json(body): Json<DownloadTicketRequest>,
) -> ApiResult<JsonBody<DownloadTicket>> {
    same_origin_json(&headers)?;
    let path = body.path;
    if !downloadable(&path) {
        return Err(
            ApiError::bad_request("bad_download_path", "That isn't a download's address.")
                .field("path"),
        );
    }
    // Only for a page that sent its own value.
    let ticket = cookie(&headers)
        .zip(headers.get(PAGE_HEADER).and_then(|v| v.to_str().ok()))
        .filter(|(c, page)| s.auth.session_id(c, page).is_some())
        .and_then(|(c, _)| s.auth.ticket(c, &path, now()));
    let url = match ticket {
        Some(t) => {
            let sep = if path.contains('?') { '&' } else { '?' };
            format!("{path}{sep}{PARAM}{t}")
        }
        None => path,
    };
    Ok(JsonBody(DownloadTicket { url }))
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::COOKIE)?.to_str().ok()
}

async fn guard(mut req: Request, next: Next) -> Response {
    let Some(SessionAuth { auth, .. }) = req.extensions().get::<SessionAuth>().cloned() else {
        return internal("a protected route was mounted without the session guard's state")
            .into_response();
    };
    // As the browser sent it: the router took `/api/v1` off `req.uri()`.
    let sent = match req.extensions().get::<OriginalUri>() {
        Some(OriginalUri(uri)) => uri.clone(),
        None => req.uri().clone(),
    };
    let address = sent.path_and_query().map_or("", PathAndQuery::as_str);
    let refused = match split(address) {
        None => check_session(&auth, req.headers(), peer_ip(req.extensions())).err(),
        Some((plain, ticket)) => {
            let opens = req.method() == Method::GET
                && cookie(req.headers())
                    .is_some_and(|c| auth.ticket_opens(c, plain, ticket, now()));
            if !opens {
                Some(ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    "download_expired",
                    "This download link no longer works. Start the download again from its page.",
                ))
            } else if auth.notice_pending() {
                Some(notice_required())
            } else {
                match without_ticket(req.uri()) {
                    Some(uri) => {
                        *req.uri_mut() = uri;
                        None
                    }
                    None => Some(internal("a download's address didn't parse")),
                }
            }
        }
    };
    if let Some(e) = refused {
        return if in_tab(&e, req.headers()) {
            way_back(sent.path())
        } else {
            e.into_response()
        };
    }
    req.extensions_mut().insert(super::Access::Session);
    next.run(req).await
}

fn without_ticket(uri: &Uri) -> Option<Uri> {
    let mut parts = uri.clone().into_parts();
    let (plain, _) = split(uri.path_and_query()?.as_str())?;
    parts.path_and_query = Some(plain.parse().ok()?);
    Uri::from_parts(parts).ok()
}

/// A guard's refusal: JSON, or for a person who opened an API address in a
/// tab, which sends no [`PAGE_HEADER`], a short page that leads to the UI.
pub(super) fn refuse(e: ApiError, headers: &HeaderMap) -> Response {
    if !in_tab(&e, headers) {
        return e.into_response();
    }
    page(
        "Open this in Lodestar",
        "This address is for Lodestar's own pages, so it doesn't open by itself.",
        "<a href=\"/\">Open Lodestar</a>.",
    )
}

/// Whether `e` says there's no session, to a tab.
fn in_tab(e: &ApiError, headers: &HeaderMap) -> bool {
    e.status() == StatusCode::UNAUTHORIZED && opens_in_tab(headers)
}

/// Whether a person will look at the answer, in a tab.
fn opens_in_tab(headers: &HeaderMap) -> bool {
    let has = |name: &str, what: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.contains(what))
    };
    has("sec-fetch-mode", "navigate")
        .or_else(|| has("accept", "text/html"))
        .unwrap_or(false)
}

/// The page a tab gets for a link that doesn't work: fixed text, and a
/// link to the page the download starts from.
fn way_back(path: &str) -> Response {
    let back = if path.starts_with("/api/v1/logs/") {
        "/settings/logging"
    } else if path.starts_with("/api/v1/insights/") {
        "/insights"
    } else {
        "/settings/outputs"
    };
    page(
        "This download link no longer works",
        "A download link works for one minute, in the browser it was made for.",
        &format!("<a href=\"{back}\">Go back to Lodestar</a> and start the download again."),
    )
}

/// A short page of fixed text, as a 401. `next` is HTML.
fn page(title: &str, text: &str, next: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Html(format!(
            "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <title>Lodestar</title><h1>{title}</h1><p>{text}</p><p>{next}</p></html>"
        )),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_four_downloads_get_a_ticket() {
        for ok in [
            "/api/v1/logs/archive.zip",
            "/api/v1/logs/archive.zip?format=text&redact=true",
            "/api/v1/logs/files/lodestar.jsonl?format=text",
            "/api/v1/logs/files/lodestar-2026%2B1.jsonl.gz",
            "/api/v1/insights/export.csv?panel=exceptions&range=24h",
            "/api/v1/export?format=bitmagnet",
        ] {
            assert!(downloadable(ok), "{ok}");
        }
        for bad in [
            "",
            "/",
            "/api/v1/logs",
            "/api/v1/logs/files",
            "/api/v1/logs/files/",
            "/api/v1/logs/files/a/b",
            "/api/v1/logs/stream",
            "/api/v1/settings/export",
            "/api/v1/search?q=x",
            "/api/v1/export/",
            "//evil.example/api/v1/export",
            "https://evil.example/api/v1/export",
            "/api/v1/export#x",
            "/api/v1/export?a=\\b",
            "/api/v1/export?a=b c",
            "/api/v1/export?a=\n",
            "/api/v1/export?ticket=1.a",
            "/api/v1/export?ticket=1.a&format=csv",
        ] {
            assert!(!downloadable(bad), "{bad:?}");
        }
        let long = format!("/api/v1/export?q={}", "a".repeat(MAX_ADDRESS));
        assert!(!downloadable(&long));
    }

    #[test]
    fn a_ticket_opens_its_own_address_for_a_minute() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::load(&dir.path().join("auth.json"), false).unwrap();
        let ip = std::net::Ipv4Addr::LOCALHOST.into();
        let password = "correct horse battery";
        auth.setup(ip, &auth.setup_token().unwrap(), password)
            .unwrap();
        let mine = auth.login(ip, password).unwrap();
        let other = auth.login(ip, password).unwrap();
        let address = "/api/v1/export?format=bitmagnet";
        let t = auth.ticket(&mine, address, 1_000).unwrap();
        for at in [1_000, 1_059] {
            assert!(auth.ticket_opens(&mine, address, &t, at), "{at}");
        }
        assert!(!auth.ticket_opens(&mine, address, &t, 1_060), "too old");
        assert!(!auth.ticket_opens(&other, address, &t, 1_000), "another");
        for wrong in ["/api/v1/export", "/api/v1/export?format=csv"] {
            assert!(!auth.ticket_opens(&mine, wrong, &t, 1_000), "{wrong}");
        }
        // A later expiry isn't what was signed.
        let (_, mac) = t.split_once('.').unwrap();
        for forged in [
            format!("9999.{mac}"),
            format!("1060.{}", "0".repeat(64)),
            String::new(),
        ] {
            assert!(
                !auth.ticket_opens(&mine, address, &forged, 1_000),
                "{forged}"
            );
        }
        auth.rotate_sessions().unwrap();
        assert!(!auth.ticket_opens(&mine, address, &t, 1_000), "ended");
        assert_eq!(auth.ticket(&mine, address, 1_000), None);
    }

    /// The handler reads the address the page asked for, without the
    /// ticket: only a GET with a good one gets there.
    #[tokio::test]
    async fn the_handler_never_sees_the_ticket() {
        use std::sync::{Arc, Mutex};

        use axum::body::Body;
        use axum::routing::get;
        use lodestar_store::{Store, StoreConfig};
        use tower::ServiceExt;

        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::load(&dir.path().join("auth.json"), false).unwrap();
        let ip = std::net::Ipv4Addr::LOCALHOST.into();
        let set_up = auth.setup(ip, &auth.setup_token().unwrap(), "correct horse battery");
        let cookie = set_up.unwrap();
        let address = "/api/v1/export?format=bitmagnet";
        let ticket = auth.ticket(&cookie, address, now()).unwrap();
        let db = dir.path().join("t.db");
        drop(Store::open(&db, StoreConfig::default()).unwrap());
        let app = |auth: Auth| {
            let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
            let state = ApiState {
                auth: Arc::new(auth),
                index: None,
                reader: Arc::new(Mutex::new(reader)),
                filters: None,
                settings: None,
                ops: None,
                user_data: None,
                adult: Default::default(),
                insights: None,
                hot: None,
                events: None,
            };
            let echo = get(|uri: Uri| async move { uri.to_string() });
            let echo = downloads(Router::new().route("/export", echo));
            Router::new().nest("/api/v1", super::super::mount(echo, state))
        };
        let req = || {
            Request::get(format!("{address}&ticket={ticket}"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap()
        };
        let resp = app(auth).oneshot(req()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(body, "/export?format=bitmagnet");

        // The Legal Notice comes first, for a good ticket too.
        let auth = Auth::load(&dir.path().join("auth.json"), false).unwrap();
        let newer = auth.with_notice_version(crate::legal::NOTICE_VERSION + 1);
        let resp = app(newer).oneshot(req()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn a_ticket_is_the_last_parameter() {
        assert_eq!(split("/x?a=1&ticket=9.f"), Some(("/x?a=1", "9.f")));
        assert_eq!(split("/x?ticket=9.f"), Some(("/x", "9.f")));
        for none in [
            "/x",
            "/x?a=1",
            "/x?ticket=9.f&a=1",
            "/x?myticket=9.f",
            "/ticket=9.f",
        ] {
            assert_eq!(split(none), None, "{none}");
        }
    }
}
