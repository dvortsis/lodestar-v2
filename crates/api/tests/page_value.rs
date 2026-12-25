//! The page's own value and the download tickets, through the router:
//! which answers carry the value, that no other does, and what a ticket
//! opens.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::routing::get;
use lodestar_api::{ApiState, Auth, require_session, router};
use lodestar_store::{Store, StoreConfig};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
const PAGE: &str = "x-lodestar-page";
const CSV: &str = "/api/v1/insights/export.csv?panel=exceptions&range=24h";

struct Fixture {
    app: Router,
    auth: Arc<Auth>,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let db = dir.path().join("t.db");
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let state = ApiState {
        auth: auth.clone(),
        index: None,
        reader: Arc::new(Mutex::new(reader)),
        filters: None,
        settings: None,
        ops: None,
        user_data: Some(Arc::new(Mutex::new(store))),
        adult: Default::default(),
        insights: None,
        hot: None,
        events: None,
    };
    Fixture {
        app: Router::new()
            .route("/api/status", get(async || "{}"))
            .route_layer(from_fn_with_state(state.clone(), require_session))
            .with_state(state.clone())
            .nest("/api/v1", router(state)),
        auth,
        _dir: dir,
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }
    fn code(&self) -> String {
        self.json()["error"]["code"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    }
    fn cookie(&self) -> Option<String> {
        let v = self.headers.get(header::SET_COOKIE)?.to_str().unwrap();
        Some(v.split(';').next().unwrap().to_owned())
    }
}

impl Fixture {
    async fn send(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let mut req = match body {
            Some(v) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let peer = SocketAddr::from(([127, 0, 0, 1], 50_000));
        req.extensions_mut().insert(ConnectInfo(peer));
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let (status, headers) = (resp.status(), resp.headers().clone());
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await;
        Reply {
            status,
            headers,
            text: String::from_utf8(bytes.unwrap().to_vec()).unwrap(),
        }
    }

    async fn post(&self, path: &str, headers: &[(&str, &str)], body: Value) -> Reply {
        let uri = format!("/api/v1{path}");
        self.send(Method::POST, &uri, headers, Some(body)).await
    }

    async fn get(&self, uri: &str, headers: &[(&str, &str)]) -> Reply {
        self.send(Method::GET, uri, headers, None).await
    }

    /// A signed-in page: its cookie and its value.
    async fn set_up(&self) -> (String, String) {
        let r = self
            .post(
                "/setup",
                &[],
                json!({
                    "token": self.auth.setup_token().unwrap(),
                    "password": PASSWORD,
                    "notice_version": lodestar_api::legal::NOTICE_VERSION,
                }),
            )
            .await;
        session(&r)
    }

    async fn ticket(&self, cookie: &str, page: &str, path: &str) -> String {
        let r = self
            .post(
                "/download-ticket",
                &[("cookie", cookie), (PAGE, page)],
                json!({ "path": path }),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.json()["url"].as_str().unwrap().to_owned()
    }
}

/// The cookie and value an answer signs in with.
fn session(r: &Reply) -> (String, String) {
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let body = r.json();
    assert_eq!(body["ok"], true);
    let page = body["page_value"].as_str().unwrap().to_owned();
    assert_eq!(page.len(), 64);
    (r.cookie().unwrap(), page)
}

#[tokio::test]
async fn only_the_answers_that_sign_in_carry_the_value() {
    let f = fixture();
    let (cookie, page) = f.set_up().await;
    assert!(f.auth.session_id(&cookie, &page).is_some());

    // Signing in again keeps the session, value and all.
    let again = session(
        &f.post(
            "/login",
            &[("cookie", &cookie)],
            json!({ "password": PASSWORD }),
        )
        .await,
    );
    assert_eq!(again.1, page);
    // Without one, it's another session.
    let other = session(&f.post("/login", &[], json!({ "password": PASSWORD })).await);
    assert_ne!(other.1, page);

    // No other answer carries it.
    let c = [("cookie", cookie.as_str()), (PAGE, page.as_str())];
    for uri in ["/api/v1/auth", "/api/v1/auth/proxy", "/api/v1/legal/notice"] {
        let r = f.get(uri, &c).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}");
        assert!(!r.text.contains(&page), "{uri}");
        assert!(!r.text.contains("page_value"), "{uri}");
    }

    // A change of password, and signing out the others, start new ones.
    let new = "another long password";
    let changed = session(
        &f.post("/password", &c, json!({ "old": PASSWORD, "new": new }))
            .await,
    );
    assert!(
        f.auth.session_id(&cookie, &page).is_none(),
        "the old one ended"
    );
    let alone = session(
        &f.post(
            "/sessions/revoke-others",
            &[("cookie", &changed.0), (PAGE, &changed.1)],
            json!({ "password": new }),
        )
        .await,
    );
    assert!(f.auth.session_id(&alone.0, &alone.1).is_some());
    assert!(f.auth.session_id(&changed.0, &changed.1).is_none());

    // Nor does signing out answer with one.
    let r = f
        .post(
            "/logout",
            &[("cookie", &alone.0), (PAGE, &alone.1)],
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(!r.text.contains("page_value"), "{}", r.text);
}

/// After signing out, the next sign-in starts a new session.
#[tokio::test]
async fn a_sign_in_after_signing_out_is_a_new_session() {
    let f = fixture();
    let (cookie, page) = f.set_up().await;
    let out = f.post("/logout", &[("cookie", &cookie)], json!({})).await;
    let cleared = out.headers[header::SET_COOKIE].to_str().unwrap();
    assert!(cleared.starts_with("lodestar_session=;"), "{cleared}");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    // What the browser sends next: the cleared cookie, or none.
    for left in ["lodestar_session=", ""] {
        assert!(f.auth.session_id(left, &page).is_none());
        let next = session(
            &f.post(
                "/login",
                &[("cookie", left)],
                json!({ "password": PASSWORD }),
            )
            .await,
        );
        assert_ne!(next.1, page);
        assert!(f.auth.session_id(&next.0, &page).is_none());
    }
}

#[tokio::test]
async fn a_ticket_opens_one_download() {
    let f = fixture();
    let (cookie, page) = f.set_up().await;
    let c = [("cookie", cookie.as_str())];
    // What the route itself answers here, with nothing behind it.
    let plain = f.get(CSV, &[c[0], (PAGE, page.as_str())]).await;
    assert_ne!(plain.status, StatusCode::UNAUTHORIZED);

    let url = f.ticket(&cookie, &page, CSV).await;
    assert!(url.starts_with(&format!("{CSV}&ticket=")), "{url}");
    let r = f.get(&url, &c).await;
    assert_eq!((r.status, &r.text), (plain.status, &plain.text));

    // No cookie, another session's, another address or method: refused.
    let other = session(&f.post("/login", &[], json!({ "password": PASSWORD })).await);
    let elsewhere = url.replace("exceptions", "annotations");
    for (uri, headers) in [
        (&url, vec![]),
        (&url, vec![("cookie", other.0.as_str())]),
        (&elsewhere, c.to_vec()),
        (&format!("{url}0"), c.to_vec()),
    ] {
        let r = f.get(uri, &headers).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}");
        assert_eq!(r.code(), "download_expired", "{uri}");
    }
    let head = f.send(Method::HEAD, &url, &c, None).await;
    assert_eq!(head.status, StatusCode::UNAUTHORIZED);
    // Nor any route that isn't a download.
    let ticket = url.rsplit_once('=').unwrap().1;
    let r = f
        .get(&format!("/api/v1/auth/proxy?ticket={ticket}"), &[])
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_tab_gets_a_page_with_a_way_back() {
    let f = fixture();
    f.set_up().await;
    let tab = [("sec-fetch-mode", "navigate"), ("accept", "text/html,*/*")];
    for (uri, back) in [
        (CSV, "/insights"),
        ("/api/v1/logs/archive.zip?ticket=1.a", "/settings/logging"),
        ("/api/v1/logs/files/a.jsonl", "/settings/logging"),
        ("/api/v1/export?format=bitmagnet", "/settings/outputs"),
    ] {
        let r = f.get(uri, &tab).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}");
        assert!(r.text.contains(&format!("href=\"{back}\"")), "{}", r.text);
        assert!(!r.text.contains("ticket"), "nothing from the address");
        assert!(r.headers.contains_key(header::CONTENT_SECURITY_POLICY));
        // A page's own request still gets JSON.
        let r = f.get(uri, &[("sec-fetch-mode", "cors")]).await;
        assert!(!r.code().is_empty(), "{}", r.text);
    }
}

/// An API address typed into the browser: a page that leads to the UI. A
/// script, and the page's own requests, still get JSON.
#[tokio::test]
async fn an_api_address_opened_in_a_tab_leads_to_the_ui() {
    let f = fixture();
    let (cookie, _) = f.set_up().await;
    let c = ("cookie", cookie.as_str());
    for uri in [
        "/api/v1/stats",
        "/api/v1/search?q=x",
        "/api/v1/settings/network",
    ] {
        // With `Sec-Fetch-Mode`, and without it, as over plain HTTP.
        for tab in [("sec-fetch-mode", "navigate"), ("accept", "text/html,*/*")] {
            let r = f.get(uri, &[c, tab]).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}");
            assert!(
                r.text.contains("<a href=\"/\">Open Lodestar</a>"),
                "{}",
                r.text
            );
            assert!(r.headers.contains_key(header::CONTENT_SECURITY_POLICY));
        }
        for script in [("sec-fetch-mode", "cors"), ("accept", "*/*")] {
            assert_eq!(
                f.get(uri, &[c, script]).await.code(),
                "login_required",
                "{uri}"
            );
        }
    }
    // Apps that read Torznab or a feed get the answer they can parse.
    let accept = [("accept", "text/html,application/xml")];
    let r = f.get("/api/v1/torznab/api?t=caps", &accept).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.text.contains("<error code=\"100\""), "{}", r.text);
    assert_eq!(
        f.get("/api/v1/feeds/1", &accept).await.code(),
        "login_required"
    );
}

#[tokio::test]
async fn a_ticket_is_only_for_a_page_and_a_download() {
    let f = fixture();
    let (cookie, page) = f.set_up().await;
    let ask = async |headers: &[(&str, &str)], path: &str| {
        f.post("/download-ticket", headers, json!({ "path": path }))
            .await
    };
    let r = ask(&[], CSV).await;
    assert_eq!(r.code(), "login_required");
    let both = [("cookie", cookie.as_str()), (PAGE, page.as_str())];
    // A write like any other: JSON, and from this origin.
    let uri = "/api/v1/download-ticket";
    let r = f.send(Method::POST, uri, &both, None).await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", r.text);
    let away = [both[0], both[1], ("origin", "https://evil.example")];
    assert_eq!(ask(&away, CSV).await.code(), "cross_origin");
    for bad in [
        "/api/v1/search?q=x",
        "https://evil.example/api/v1/export",
        "//evil.example/api/v1/export",
        "/api/v1/export?ticket=1.a",
    ] {
        let r = ask(&both, bad).await;
        assert_eq!(r.code(), "bad_download_path", "{bad}");
        assert_eq!(r.json()["error"]["field"], "path");
    }
    for headers in [vec![both[0]], vec![both[0], (PAGE, "none")]] {
        assert_eq!(ask(&headers, CSV).await.code(), "login_required");
    }
    // A trusted proxy signs its own requests in, so nor does its user.
    let proxied = f
        .send(
            Method::PUT,
            "/api/v1/auth/proxy",
            &both,
            Some(json!({ "enabled": true, "trusted": ["127.0.0.1/32"], "password": PASSWORD })),
        )
        .await;
    assert_eq!(proxied.status, StatusCode::OK, "{}", proxied.text);
    let r = ask(&[("remote-user", "ann")], CSV).await;
    assert_eq!(r.json(), json!({ "url": CSV }));
}

/// Every documented route outside the open ones, and `/api/status`'s
/// guard: a session needs the cookie and the page's own value for it.
/// The document is the router's own (`tests/openapi.rs`).
#[tokio::test]
async fn every_session_route_needs_the_cookie_and_the_page_value() {
    let f = fixture();
    let (cookie, page) = f.set_up().await;
    let other = session(&f.post("/login", &[], json!({ "password": PASSWORD })).await);
    let c = ("cookie", cookie.as_str());
    let refused = [
        vec![c],
        vec![(PAGE, page.as_str())],
        vec![c, (PAGE, "none")],
        vec![c, (PAGE, "")],
        vec![c, (PAGE, &other.1)],
        vec![c, (PAGE, &page[..63])],
        vec![("cookie", &other.0), (PAGE, page.as_str())],
    ];
    let doc = f.get("/api/v1/openapi.json", &[]).await.json();
    let mut walked = 0;
    for (path, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            let secured = op["security"]
                .as_array()
                .or(doc["security"].as_array())
                .is_some_and(|s| s.iter().any(|r| r.get("session").is_some()));
            // A webhook's own token opens it, never a session.
            if !secured || path == "/webhooks/{integration}" {
                continue;
            }
            walked += 1;
            let uri = format!("/api/v1{}", path.replace(['{', '}'], ""));
            let m: Method = method.to_uppercase().parse().unwrap();
            let body = (m != Method::GET).then(|| json!({}));
            for headers in &refused {
                let r = f.send(m.clone(), &uri, headers, body.clone()).await;
                assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {uri} {headers:?}");
                assert_eq!(r.code(), "login_required", "{m} {uri}");
            }
        }
    }
    assert!(walked > 100, "walked only {walked} routes");
    for headers in &refused {
        let r = f.get("/api/status", headers).await;
        assert_eq!(r.code(), "login_required", "/api/status {headers:?}");
    }
    // Both together open it.
    let both = [c, (PAGE, page.as_str())];
    assert_eq!(f.get("/api/status", &both).await.status, StatusCode::OK);
    assert_eq!(
        f.get("/api/v1/auth/proxy", &both).await.status,
        StatusCode::OK
    );

    // GET /auth says the same.
    for headers in &refused {
        let r = f.get("/api/v1/auth", headers).await;
        assert_eq!(r.json()["logged_in"], false, "{headers:?}");
    }
    assert_eq!(f.get("/api/v1/auth", &both).await.json()["logged_in"], true);

    // A password change ends what was open.
    f.post(
        "/password",
        &both,
        json!({ "old": PASSWORD, "new": "another long password" }),
    )
    .await;
    let r = f.get("/api/v1/auth/proxy", &both).await;
    assert_eq!(r.code(), "login_required");
}

/// A browser page (it sends `Origin`) that doesn't send the header is told
/// to reload before its password is looked at, and no attempt is spent.
#[tokio::test]
async fn a_page_from_before_the_header_is_told_to_reload() {
    let f = fixture();
    f.set_up().await;
    let page = [("host", "lodestar.lan"), ("origin", "http://lodestar.lan")];
    for password in [PASSWORD, "wrong"].iter().cycle().take(20) {
        let r = f
            .post("/login", &page, json!({ "password": password }))
            .await;
        assert_eq!(
            (r.status, r.code().as_str()),
            (StatusCode::CONFLICT, "reload_page")
        );
        assert!(r.cookie().is_none());
    }
    // A page that says it has none, and a client that isn't a page, sign in.
    let new_page = [page[0], page[1], (PAGE, "none")];
    session(
        &f.post("/login", &new_page, json!({ "password": PASSWORD }))
            .await,
    );
    session(&f.post("/login", &[], json!({ "password": PASSWORD })).await);
}

/// Signing out in one browser leaves the others signed in, now and after a
/// restart.
#[tokio::test]
async fn signing_out_leaves_the_other_sessions() {
    let f = fixture();
    let (cookie, page) = f.set_up().await;
    let other = session(&f.post("/login", &[], json!({ "password": PASSWORD })).await);
    let r = f
        .post("/logout", &[("cookie", &cookie), (PAGE, &page)], json!({}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let c = [("cookie", other.0.as_str()), (PAGE, other.1.as_str())];
    assert_eq!(f.get("/api/v1/auth/proxy", &c).await.status, StatusCode::OK);
    let restarted = Auth::load(&f._dir.path().join("auth.json"), false).unwrap();
    assert!(restarted.session_id(&other.0, &other.1).is_some());
}

/// A sign-out that can't be saved answers with its own error, and still
/// clears the browser's cookie.
#[tokio::test]
async fn a_sign_out_that_cant_be_saved_says_so() {
    let f = fixture();
    let (cookie, page) = f.set_up().await;
    std::fs::create_dir(f._dir.path().join("auth.json.tmp")).unwrap();
    let c = [("cookie", cookie.as_str()), (PAGE, page.as_str())];
    let r = f.post("/logout", &c, json!({})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(r.code(), "sign_out_not_saved");
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("signed out in this browser")
    );
    assert_eq!(r.cookie().as_deref(), Some("lodestar_session="));
    // Without a session there's nothing to save.
    let r = f.post("/logout", &[], json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}
