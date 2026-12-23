//! The guards for routes that API keys or feed tokens may reach (§12).
//! Every other route stays behind [`super::protected`], session only.
//!
//! - **API keys** come as `Authorization: Bearer <key>`, an `X-Api-Key`
//!   header, or an `apikey` query parameter (Torznab clients send that).
//! - **Feed tokens** come as a `token` query parameter, on feed routes
//!   only ([`feed_token`]).
//! - A session (cookie or trusted-proxy header) always works too, and is
//!   checked first.
//! - **One answer for every bad secret:** malformed, unknown prefix,
//!   wrong secret, revoked, expired, or the wrong kind for how it came
//!   are all `401 bad_api_key`, and each counts against a per-IP bucket
//!   of failed checks (separate from the login bucket). A key that's
//!   valid but lacks the route's scope is `403 key_scope`.
//! - Each key also has a request bucket, answered with `429` and an
//!   accurate `Retry-After`.
//! - **Key requests only read** (GET and HEAD), and never set a cookie:
//!   any `Set-Cookie` a handler adds is dropped.
//! - The handler finds an [`Access`] in the request's extensions.
//! - **Behind an SSO proxy** that forwards its own `Authorization: Bearer`
//!   token, a key route without a session answers that token as a bad
//!   key (and spends a failed check). Routes that must work through such
//!   a proxy rely on its user header for the session instead.
//!
//! Secrets, their hashes and the headers or parameters they came in are
//! never logged or echoed.

use std::net::IpAddr;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use lodestar_store::{KeyCheck, KeyKind};

use super::Auth;
use super::download::refuse;
use super::http::{SessionAuth, logged_in, login_required, notice_required};
use super::limit::retry_after;
use crate::ApiState;
use crate::error::{ApiError, internal, wrong_method};
use crate::extract::peer_ip;
use crate::keys::{self, scope};

/// A presented value longer than this isn't a key.
const MAX_PRESENTED_BYTES: usize = 256;

/// Who a guarded request is, in its extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// A signed-in browser (or the trusted proxy's user).
    Session,
    /// An API key with these scope bits ([`scope`]).
    Key { id: i64, scopes: u32 },
    /// A feed token: one alert's feed, or (`None`) every feed.
    Feed {
        id: i64,
        saved_search_id: Option<i64>,
    },
}

impl Access {
    /// Whether this caller may read alert `id`'s feed. A feed
    /// route answers `false` as 404, so a token for one alert can't
    /// tell which others exist.
    pub fn reaches_feed(&self, id: i64) -> bool {
        match *self {
            Access::Session => true,
            Access::Key { scopes, .. } => scopes & scope::FEEDS != 0,
            Access::Feed {
                saved_search_id, ..
            } => saved_search_id.is_none_or(|s| s == id),
        }
    }
}

/// Lets API keys with `scope` (one of [`scope`]'s bits) reach `routes`,
/// besides sessions. With [`scope::FEEDS`] feed tokens may too: that's
/// [`feed_token`].
pub fn key_or_session(routes: Router<ApiState>, scope: u32) -> Router<ApiState> {
    debug_assert!(
        scope != 0 && scope & !scope::ALL == 0,
        "a route opts in to defined scope bits"
    );
    routes
        .method_not_allowed_fallback(wrong_method)
        .route_layer(middleware::from_fn(move |req: Request, next: Next| {
            guard(scope, req, next)
        }))
}

/// Lets feed tokens (`?token=`) and API keys with the feeds scope reach
/// `routes`, besides sessions. The handler checks
/// [`Access::reaches_feed`] for the feed it serves.
pub fn feed_token(routes: Router<ApiState>) -> Router<ApiState> {
    key_or_session(routes, scope::FEEDS)
}

/// How a secret came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// `Authorization: Bearer`, `X-Api-Key` or `?apikey=`.
    Key,
    /// `?token=`.
    Token,
}

/// What the request presented: nothing, one secret (in one or more
/// forms), or something no key could be.
enum Presented {
    Nothing,
    One(String, Vec<Form>),
    Bad,
}

fn presented(req: &Request, feeds: bool) -> Presented {
    let mut found: Vec<(String, Form)> = Vec::new();
    let mut bad = false;
    let mut add = |v: Option<&str>, form: Form| match v.map(str::trim) {
        Some(v) if !v.is_empty() && v.len() <= MAX_PRESENTED_BYTES => {
            found.push((v.to_string(), form))
        }
        _ => bad = true,
    };
    for v in req.headers().get_all(header::AUTHORIZATION) {
        let Ok(text) = v.to_str() else {
            continue;
        };
        // Other schemes (Basic for a proxy, say) aren't ours.
        let Some((scheme, rest)) = text.trim().split_once(' ') else {
            continue;
        };
        if scheme.eq_ignore_ascii_case("bearer") {
            add(Some(rest), Form::Key);
        }
    }
    for v in req.headers().get_all("x-api-key") {
        add(v.to_str().ok(), Form::Key);
    }
    if let Some(q) = req.uri().query() {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            match &*k {
                "apikey" => add(Some(&v), Form::Key),
                "token" if feeds => add(Some(&v), Form::Token),
                _ => {}
            }
        }
    }
    if bad {
        return Presented::Bad;
    }
    let Some((first, _)) = found.first() else {
        return Presented::Nothing;
    };
    if found.iter().any(|(v, _)| v != first) {
        // Two different secrets: refuse rather than pick one.
        return Presented::Bad;
    }
    let first = first.clone();
    Presented::One(first, found.into_iter().map(|(_, f)| f).collect())
}

async fn guard(scope: u32, mut req: Request, next: Next) -> Response {
    let Some(SessionAuth { auth, user_data }) = req.extensions().get::<SessionAuth>().cloned()
    else {
        return internal("a key route was mounted without the guard's state").into_response();
    };
    let peer = peer_ip(req.extensions());
    if logged_in(&auth, req.headers(), peer) {
        // A browser meets the notice gate here too. API keys and feed
        // tokens don't: the admin who made them meets it at sign-in, and
        // an upgrade mustn't stop a connected app before they do.
        if auth.notice_pending() {
            return notice_required().into_response();
        }
        req.extensions_mut().insert(Access::Session);
        return next.run(req).await;
    }
    let (secret, forms) = match presented(&req, scope == scope::FEEDS) {
        // An app that reads Torznab or a feed gets the answer it can parse.
        Presented::Nothing if scope == scope::SEARCH => {
            return refuse(login_required(&auth), req.headers());
        }
        Presented::Nothing => return login_required(&auth).into_response(),
        // Not a key, or two different ones in one request.
        Presented::Bad => return malformed(&auth, client(&auth, &req, peer)),
        Presented::One(s, f) => (s, f),
    };
    let ip = client(&auth, &req, peer);
    let parsed = keys::parse(&secret).map(|p| (p.kind, p.prefix.to_string(), p.hash));
    drop(secret);
    let writes = req.method() != Method::GET && req.method() != Method::HEAD;
    // A well-formed key is checked even while its address is limited;
    // anything else from a limited address is answered at once.
    if let Err(wait) = auth.key_failures.check(ip)
        && (writes || parsed.is_none())
    {
        // Already limited: logged when it became so, not again per request.
        return limited_response(wait);
    }
    // After the limiter, so a limited address's writes log nothing either.
    if writes {
        refused(ip, "unknown", "read_only");
        return ApiError::new(
            StatusCode::FORBIDDEN,
            "key_read_only",
            "API keys and feed tokens can only read; sign in to make changes.",
        )
        .into_response();
    }
    let Some((kind, prefix, hash)) = parsed else {
        return malformed(&auth, ip);
    };
    let want = match kind {
        KeyKind::ApiKey => Form::Key,
        KeyKind::FeedToken => Form::Token,
    };
    let kind_label = match kind {
        KeyKind::ApiKey => "api_key",
        KeyKind::FeedToken => "feed_token",
    };
    if forms.iter().any(|f| *f != want) {
        return failed(&auth, ip, kind_label, "wrong_form");
    }
    let Some(store) = user_data else {
        return ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "keys_unavailable",
            "API keys aren't available.",
        )
        .into_response();
    };
    let verify_store = store.clone();
    let checked = tokio::task::spawn_blocking(move || {
        let st = keys::lock(&verify_store)?;
        st.verify_api_key(&prefix, &hash, crate::unix_now())
            .map_err(internal)
    })
    .await;
    let key = match checked {
        Ok(Ok(KeyCheck::Valid(k))) if k.kind == kind => k,
        Ok(Ok(KeyCheck::Valid(_))) => return failed(&auth, ip, kind_label, "wrong_kind"),
        Ok(Ok(KeyCheck::Unknown)) => return failed(&auth, ip, kind_label, "unknown"),
        Ok(Ok(KeyCheck::Revoked)) => return failed(&auth, ip, kind_label, "revoked"),
        Ok(Ok(KeyCheck::Expired)) => return failed(&auth, ip, kind_label, "expired"),
        Ok(Err(e)) => return e.into_response(),
        Err(e) => return internal(e).into_response(),
    };
    let access = match key.kind {
        KeyKind::ApiKey => {
            if key.scopes & scope != scope {
                refused(ip, kind_label, "scope");
                return ApiError::new(
                    StatusCode::FORBIDDEN,
                    "key_scope",
                    "This key isn't allowed here; give it the scope in Settings → Security.",
                )
                .into_response();
            }
            Access::Key {
                id: key.id,
                scopes: key.scopes,
            }
        }
        KeyKind::FeedToken => Access::Feed {
            id: key.id,
            saved_search_id: key.saved_search_id,
        },
    };
    if let Err(wait) = auth.key_requests.take(key.id) {
        return limited(ip, "key_requests", wait);
    }
    // Recorded only once the key is let through.
    let touched = tokio::task::spawn_blocking(move || {
        let mut st = keys::lock(&store)?;
        st.touch_api_key(key.id, crate::unix_now())
            .map_err(internal)
    })
    .await;
    if !matches!(touched, Ok(Ok(_))) {
        // Bookkeeping only: the request goes ahead.
        lodestar_log::log_event!(super::log_events::AUTH_KEY_USE_UNRECORDED);
    }
    req.extensions_mut().insert(access);
    let mut resp = next.run(req).await;
    resp.headers_mut().remove(header::SET_COOKIE);
    resp
}

fn client(auth: &Auth, req: &Request, peer: IpAddr) -> IpAddr {
    auth.client_ip(peer, req.headers())
}

/// A refused key, logged by what it claimed to be and why: never the
/// secret, its prefix or its hash.
fn refused(ip: IpAddr, kind: &'static str, reason: &'static str) {
    lodestar_log::log_event!(
        super::log_events::AUTH_KEY_REFUSED,
        client = lodestar_log::Client(ip),
        kind = kind,
        reason = reason
    );
}

/// Not a key at all: nothing to look up and nothing it could match, so no
/// attempt is spent. An address already out of attempts is answered as
/// limited. Logged at most as often as failed checks are.
fn malformed(auth: &Auth, ip: IpAddr) -> Response {
    if let Err(wait) = auth.key_failures.check(ip) {
        return limited_response(wait);
    }
    if auth.malformed_log.take(ip).is_ok() {
        refused(ip, "unknown", "malformed");
    }
    bad_key()
}

fn bad_key() -> Response {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "bad_api_key",
        "That API key or token isn't valid.",
    )
    .into_response()
}

/// A failed check: one answer, whatever failed, and one attempt spent.
/// An address already out of attempts isn't logged again; the attempt
/// that empties its bucket logs `auth.rate_limited` once.
fn failed(auth: &Auth, ip: IpAddr, kind: &'static str, reason: &'static str) -> Response {
    if let Err(wait) = auth.key_failures.check(ip) {
        return limited_response(wait);
    }
    refused(ip, kind, reason);
    if let Err(wait) = auth.key_failures.take(ip) {
        return limited(ip, "key_checks", wait);
    }
    // This attempt used the address's last one: logged once, now.
    if auth.key_failures.check(ip).is_err() {
        lodestar_log::log_event!(
            super::log_events::AUTH_RATE_LIMITED,
            client = lodestar_log::Client(ip),
            limit = "key_checks"
        );
    }
    bad_key()
}

fn limited(ip: IpAddr, limit: &'static str, wait: std::time::Duration) -> Response {
    lodestar_log::log_event!(
        super::log_events::AUTH_RATE_LIMITED,
        client = lodestar_log::Client(ip),
        limit = limit
    );
    limited_response(wait)
}

fn limited_response(wait: std::time::Duration) -> Response {
    let mut resp = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        "Too many requests; wait and try again.",
    )
    .into_response();
    if let Ok(v) = HeaderValue::from_str(&retry_after(wait)) {
        resp.headers_mut().insert(header::RETRY_AFTER, v);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feed_token_reaches_its_own_feed_only() {
        let one = Access::Feed {
            id: 1,
            saved_search_id: Some(7),
        };
        assert!(one.reaches_feed(7) && !one.reaches_feed(8));
        let all = Access::Feed {
            id: 1,
            saved_search_id: None,
        };
        assert!(all.reaches_feed(8));
        assert!(Access::Session.reaches_feed(8));
        assert!(
            Access::Key {
                id: 2,
                scopes: scope::FEEDS
            }
            .reaches_feed(8)
        );
        assert!(
            !Access::Key {
                id: 2,
                scopes: scope::TORZNAB
            }
            .reaches_feed(8)
        );
    }

    fn req(uri: &str, headers: &[(&str, &str)]) -> Request {
        let mut b = Request::get(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(axum::body::Body::empty()).unwrap()
    }

    fn one(p: Presented) -> Option<(String, Vec<Form>)> {
        match p {
            Presented::One(s, f) => Some((s, f)),
            _ => None,
        }
    }

    #[test]
    fn every_presentation_form() {
        let k = "lsk_x";
        assert_eq!(
            one(presented(
                &req("/", &[("authorization", "Bearer lsk_x")]),
                false
            )),
            Some((k.into(), vec![Form::Key]))
        );
        assert_eq!(
            one(presented(
                &req("/", &[("authorization", "bearer  lsk_x ")]),
                false
            )),
            Some((k.into(), vec![Form::Key]))
        );
        assert_eq!(
            one(presented(&req("/", &[("x-api-key", "lsk_x")]), false)),
            Some((k.into(), vec![Form::Key]))
        );
        assert_eq!(
            one(presented(&req("/?t=search&apikey=lsk_x", &[]), false)),
            Some((k.into(), vec![Form::Key]))
        );
        assert_eq!(
            one(presented(&req("/?token=lsk_x", &[]), true)),
            Some((k.into(), vec![Form::Token]))
        );
        // `token` counts on feed routes only.
        assert!(matches!(
            presented(&req("/?token=lsk_x", &[]), false),
            Presented::Nothing
        ));
        // Another scheme isn't ours.
        assert!(matches!(
            presented(&req("/", &[("authorization", "Basic YTpi")]), false),
            Presented::Nothing
        ));
        // The same secret twice is fine; two different ones aren't.
        assert!(
            one(presented(
                &req("/?apikey=lsk_x", &[("x-api-key", "lsk_x")]),
                false
            ))
            .is_some()
        );
        assert!(matches!(
            presented(&req("/?apikey=lsk_y", &[("x-api-key", "lsk_x")]), false),
            Presented::Bad
        ));
        assert!(matches!(
            presented(&req("/?apikey=", &[]), false),
            Presented::Bad
        ));
        let long = format!("/?apikey={}", "a".repeat(300));
        assert!(matches!(presented(&req(&long, &[]), false), Presented::Bad));
    }

    /// A key route on a temp store, with keys minted into it. Each test
    /// uses its own client address, which is how it finds its lines.
    struct Bench {
        _dir: tempfile::TempDir,
        app: Router,
        store: std::sync::Arc<std::sync::Mutex<lodestar_store::Store>>,
    }

    impl Bench {
        fn new() -> Bench {
            use std::sync::{Arc, Mutex};

            use axum::Extension;
            use axum::routing::get;
            use lodestar_store::{Store, StoreConfig};

            super::super::log_events::capture::install();
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("t.db");
            let store = Arc::new(Mutex::new(
                Store::open(&db, StoreConfig::default()).unwrap(),
            ));
            let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
            let state = ApiState {
                auth: auth.clone(),
                index: None,
                reader: Arc::new(Mutex::new(
                    Store::open_reader(&db, StoreConfig::default()).unwrap(),
                )),
                filters: None,
                settings: None,
                ops: None,
                user_data: Some(store.clone()),
                adult: Default::default(),
                insights: None,
                hot: None,
                events: None,
            };
            let ok = || async { "ok" };
            let app = key_or_session(
                Router::new().route("/search", get(ok).post(ok)),
                scope::SEARCH,
            )
            .merge(feed_token(Router::new().route("/feed", get(ok))))
            .layer(Extension(SessionAuth {
                auth,
                user_data: Some(store.clone()),
            }))
            .with_state(state);
            Bench {
                _dir: dir,
                app,
                store,
            }
        }

        /// A key of `kind` with `scopes`, expiring at `expires_at`.
        fn key(&self, kind: KeyKind, scopes: u32, expires_at: Option<i64>) -> (String, i64) {
            let m = keys::mint(kind).unwrap();
            let k = self
                .store
                .lock()
                .unwrap()
                .create_api_key(
                    &lodestar_store::NewApiKey {
                        kind,
                        name: "test",
                        prefix: &m.prefix,
                        hash: m.hash,
                        scopes,
                        saved_search_id: None,
                        expires_at,
                    },
                    crate::unix_now() - 100,
                )
                .unwrap();
            (m.secret.expose().to_string(), k.id)
        }

        async fn send(
            &self,
            method: Method,
            uri: &str,
            headers: &[(&str, &str)],
            ip: &str,
        ) -> StatusCode {
            use tower::ServiceExt;
            let mut r = req(uri, headers);
            *r.method_mut() = method;
            let peer: std::net::SocketAddr = format!("{ip}:1000").parse().unwrap();
            r.extensions_mut().insert(axum::extract::ConnectInfo(peer));
            self.app.clone().oneshot(r).await.unwrap().status()
        }
    }

    /// The `auth.key_refused` reasons this test's client logged, in order.
    fn reasons(ip: &str) -> Vec<String> {
        super::super::log_events::capture::lines(&format!("client={ip} "))
            .into_iter()
            .filter(|l| l.starts_with("auth.key_refused"))
            .map(|l| {
                l.split_once("client=")
                    .unwrap()
                    .1
                    .split_once(' ')
                    .unwrap()
                    .1
                    .to_string()
            })
            .collect()
    }

    #[tokio::test]
    async fn every_refusal_logs_its_kind_and_reason_and_never_the_secret() {
        let b = Bench::new();
        let (search, _) = b.key(KeyKind::ApiKey, scope::SEARCH, None);
        let (torznab, _) = b.key(KeyKind::ApiKey, scope::TORZNAB, None);
        let (revoked, id) = b.key(KeyKind::ApiKey, scope::SEARCH, None);
        b.store
            .lock()
            .unwrap()
            .revoke_api_key(id, crate::unix_now())
            .unwrap();
        let (expired, _) = b.key(KeyKind::ApiKey, scope::SEARCH, Some(crate::unix_now() - 10));
        let (feed, _) = b.key(KeyKind::FeedToken, scope::FEEDS, None);
        let unknown = format!("{}x", &search[..search.len() - 1]);
        let ip = "198.51.100.61";
        let bearer = |k: &str| format!("Bearer {k}");
        let get = Method::GET;
        for (method, uri, headers, status) in [
            (
                get.clone(),
                "/search?apikey=nope",
                vec![],
                StatusCode::UNAUTHORIZED,
            ),
            (
                get.clone(),
                "/search",
                vec![("authorization", bearer(&unknown))],
                StatusCode::UNAUTHORIZED,
            ),
            (
                get.clone(),
                "/search",
                vec![("x-api-key", revoked.clone())],
                StatusCode::UNAUTHORIZED,
            ),
            (
                get.clone(),
                &format!("/search?apikey={expired}"),
                vec![],
                StatusCode::UNAUTHORIZED,
            ),
            (
                get.clone(),
                "/search",
                vec![("x-api-key", torznab.clone())],
                StatusCode::FORBIDDEN,
            ),
            (
                Method::POST,
                "/search",
                vec![("x-api-key", search.clone())],
                StatusCode::FORBIDDEN,
            ),
            (
                get.clone(),
                &format!("/feed?token={search}"),
                vec![],
                StatusCode::UNAUTHORIZED,
            ),
            (
                get.clone(),
                &format!("/feed?token={feed}x"),
                vec![],
                StatusCode::UNAUTHORIZED,
            ),
            (
                get.clone(),
                "/search",
                vec![("x-api-key", search.clone())],
                StatusCode::OK,
            ),
        ] {
            let headers: Vec<(&str, &str)> =
                headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
            assert_eq!(b.send(method, uri, &headers, ip).await, status, "{uri}");
        }
        assert_eq!(
            reasons(ip),
            [
                "kind=unknown reason=malformed",
                "kind=api_key reason=unknown",
                "kind=api_key reason=revoked",
                "kind=api_key reason=expired",
                "kind=api_key reason=scope",
                "kind=unknown reason=read_only",
                "kind=api_key reason=wrong_form",
                "kind=unknown reason=malformed",
            ]
        );
        let all = super::super::log_events::capture::lines(ip).join("\n");
        for secret in [&search, &torznab, &revoked, &expired, &feed, &unknown] {
            assert!(
                !all.contains(&secret[..12]) && !all.contains(&secret[13..]),
                "{all}"
            );
        }
    }

    #[tokio::test]
    async fn an_address_out_of_attempts_is_logged_once() {
        let b = Bench::new();
        let ip = "198.51.100.62";
        let unknown = keys::mint(KeyKind::ApiKey).unwrap();
        let unknown = format!("/search?apikey={}", unknown.secret.expose());
        // Ten failed checks empty the bucket; the tenth logs the limit,
        // and nothing after it logs again.
        for _ in 0..15 {
            b.send(Method::GET, &unknown, &[], ip).await;
        }
        let lines = super::super::log_events::capture::lines(&format!("client={ip} "));
        let limited: Vec<_> = lines
            .iter()
            .filter(|l| l.starts_with("auth.rate_limited"))
            .collect();
        assert_eq!(limited.len(), 1, "{lines:#?}");
        assert!(limited[0].ends_with("limit=key_checks"), "{lines:#?}");
        assert_eq!(reasons(ip).len(), 10, "{lines:#?}");
        // Junk-key writes from the limited address log nothing more either.
        for _ in 0..5 {
            let status = b
                .send(Method::POST, "/search", &[("x-api-key", "junk")], ip)
                .await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        }
        assert_eq!(
            super::super::log_events::capture::lines(&format!("client={ip} ")).len(),
            lines.len(),
            "nothing more logged while limited"
        );
    }

    #[tokio::test]
    async fn a_valid_key_passes_after_others_fail_from_its_address() {
        let b = Bench::new();
        let (search, _) = b.key(KeyKind::ApiKey, scope::SEARCH, None);
        let unknown = keys::mint(KeyKind::ApiKey).unwrap();
        let unknown = format!("/search?apikey={}", unknown.secret.expose());
        let ip = "198.51.100.63";
        // Anything that isn't a key spends nothing, and logs a bounded
        // number of lines.
        for _ in 0..30 {
            let status = b.send(Method::GET, "/search?apikey=nope", &[], ip).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        assert!(reasons(ip).len() <= 15, "{:?}", reasons(ip));
        let valid = [("x-api-key", search.as_str())];
        assert_eq!(
            b.send(Method::GET, "/search", &valid, ip).await,
            StatusCode::OK
        );
        // Well-formed misses empty the bucket...
        for _ in 0..10 {
            b.send(Method::GET, &unknown, &[], ip).await;
        }
        assert_eq!(
            b.send(Method::GET, &unknown, &[], ip).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            b.send(Method::GET, "/search?apikey=nope", &[], ip).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            b.send(Method::POST, "/search", &valid, ip).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        // ...and a valid key from the same address still gets through.
        assert_eq!(
            b.send(Method::GET, "/search", &valid, ip).await,
            StatusCode::OK
        );
    }
}
