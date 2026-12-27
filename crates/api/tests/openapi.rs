//! `/openapi.json`: a valid OpenAPI 3.1 document that describes exactly
//! the routes the router serves, with the session scheme and the error
//! envelope, and field nullability as `docs/metrics.md` §7 says.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use lodestar_api::testing::router;
use lodestar_api::{ApiState, Auth, openapi};
use lodestar_store::{Store, StoreConfig};
use serde_json::Value;
use tower::ServiceExt;

/// Every route `api::router` serves. A new route goes here, in its
/// module's `ApiDoc`, and in `routes()`.
const ROUTES: &[(&str, &str)] = &[
    ("GET", "/auth"),
    ("POST", "/setup"),
    ("POST", "/setup/token"),
    ("POST", "/login"),
    ("POST", "/logout"),
    ("POST", "/password"),
    ("GET", "/auth/proxy"),
    ("PUT", "/auth/proxy"),
    ("POST", "/sessions/revoke-others"),
    ("POST", "/download-ticket"),
    ("GET", "/legal/notice"),
    ("POST", "/legal/accept"),
    ("GET", "/keys"),
    ("POST", "/keys"),
    ("DELETE", "/keys/{id}"),
    ("POST", "/keys/{id}/regenerate"),
    ("POST", "/keys/{id}/revoke"),
    ("GET", "/parse"),
    ("GET", "/search"),
    ("POST", "/search"),
    ("GET", "/search/state"),
    ("GET", "/facets"),
    ("POST", "/facets"),
    ("GET", "/suggest"),
    ("GET", "/search/fields"),
    ("GET", "/torrents/{hash}"),
    ("GET", "/torrents/{hash}/files"),
    ("GET", "/torrents/{hash}/siblings"),
    ("POST", "/torrents/upload"),
    ("POST", "/torrents/{hash}/opened"),
    ("POST", "/compare"),
    ("GET", "/discover"),
    ("GET", "/insights/overview"),
    ("GET", "/insights/events"),
    ("GET", "/insights/discover"),
    ("GET", "/insights/fetch"),
    ("GET", "/insights/understand"),
    ("GET", "/insights/index"),
    ("GET", "/insights/serve"),
    ("GET", "/insights/export.csv"),
    ("GET", "/insights/workers/summary"),
    ("GET", "/digest/preview"),
    ("GET", "/filters"),
    ("GET", "/filters/queue"),
    ("GET", "/filters/tombstones"),
    ("GET", "/filters/confirmed"),
    ("GET", "/filters/same-sizes"),
    ("GET", "/filters/fixtures"),
    ("POST", "/filters/test"),
    ("POST", "/filters/strictness"),
    ("GET", "/filters/subscriptions"),
    ("GET", "/classify"),
    ("POST", "/classify/correct"),
    ("POST", "/classify/rules"),
    ("POST", "/classify/rules/remove"),
    ("POST", "/filters/preview"),
    ("POST", "/filters/preview/jobs"),
    ("GET", "/filters/preview/jobs/{id}"),
    ("POST", "/filters/preview/jobs/{id}/cancel"),
    ("POST", "/filters/apply"),
    ("GET", "/settings"),
    ("GET", "/settings/{section}"),
    ("PATCH", "/settings/{section}"),
    ("PATCH", "/settings"),
    ("POST", "/settings/preview"),
    ("POST", "/settings/test"),
    ("POST", "/settings/notifications/webhook-secret"),
    ("POST", "/send"),
    ("GET", "/usage"),
    ("POST", "/usage/clear"),
    ("GET", "/settings/export"),
    ("POST", "/settings/import"),
    ("POST", "/settings/listener/approve"),
    ("GET", "/settings/listeners"),
    ("DELETE", "/settings/listener/{port}"),
    ("GET", "/stats"),
    ("GET", "/crawler"),
    ("PATCH", "/crawler"),
    ("GET", "/crawler/start"),
    ("POST", "/crawler/start"),
    ("POST", "/crawler/pause"),
    ("POST", "/crawler/resume"),
    ("GET", "/sources"),
    ("GET", "/sources/{id}"),
    ("PATCH", "/sources/{id}"),
    ("PATCH", "/sources/{id}/credentials"),
    ("POST", "/sources/{id}/listener"),
    ("POST", "/sources/{id}/purge"),
    ("GET", "/sources/{id}/purge/preview"),
    ("GET", "/network/check"),
    ("POST", "/network/check"),
    ("GET", "/events"),
    ("POST", "/search/hidden"),
    ("POST", "/search/live"),
    ("DELETE", "/search/live/{id}"),
    ("GET", "/user-items"),
    ("GET", "/user-items/labels"),
    ("GET", "/user-items/{hash}"),
    ("PATCH", "/user-items/{hash}"),
    ("DELETE", "/user-items/{hash}"),
    ("GET", "/collections"),
    ("POST", "/collections"),
    ("GET", "/collections/{id}"),
    ("PATCH", "/collections/{id}"),
    ("DELETE", "/collections/{id}"),
    ("POST", "/collections/{id}/items"),
    ("POST", "/collections/{id}/items/remove"),
    ("PUT", "/collections/{id}/order"),
    ("GET", "/saved-searches"),
    ("POST", "/saved-searches"),
    ("GET", "/saved-searches/{id}"),
    ("PATCH", "/saved-searches/{id}"),
    ("DELETE", "/saved-searches/{id}"),
    ("GET", "/export"),
    ("POST", "/export"),
    ("GET", "/jobs"),
    ("GET", "/jobs/{id}"),
    ("POST", "/jobs/{id}/pause"),
    ("POST", "/jobs/{id}/resume"),
    ("POST", "/jobs/{id}/cancel"),
    ("GET", "/system"),
    ("POST", "/system/restart"),
    ("POST", "/system/address/keep"),
    ("POST", "/system/address/revert"),
    ("GET", "/updates"),
    ("POST", "/updates/check"),
    ("POST", "/updates/install"),
    ("POST", "/updates/skip"),
    ("POST", "/updates/pause"),
    ("POST", "/updates/rollback"),
    ("POST", "/updates/history/clear"),
    ("GET", "/saved-searches/{id}/alerts"),
    ("POST", "/alerts/read"),
    ("GET", "/alerts/unread"),
    ("GET", "/feeds/{id}"),
    ("GET", "/logs"),
    ("GET", "/logs/stream"),
    ("GET", "/logs/catalog"),
    ("GET", "/logs/files"),
    ("DELETE", "/logs/files"),
    ("GET", "/logs/files/{name}"),
    ("GET", "/logs/archive.zip"),
    ("POST", "/webhooks/{integration}"),
    ("GET", "/webhooks"),
    ("POST", "/webhooks/{integration}/token"),
    ("DELETE", "/webhooks/{integration}/token"),
    ("GET", "/workers"),
    ("POST", "/workers/tokens"),
    ("PATCH", "/workers/{id}"),
    ("POST", "/workers/{id}/drain"),
    ("POST", "/workers/{id}/resume"),
    ("POST", "/workers/{id}/pause"),
    ("POST", "/workers/{id}/revoke"),
    ("POST", "/workers/{id}/quarantine"),
    ("POST", "/workers/{id}/release"),
    ("POST", "/workers/{id}/purge"),
    ("GET", "/workers/{id}/purge/preview"),
    ("GET", "/companions"),
    ("GET", "/companions/{id}"),
    ("GET", "/companions/{id}/install"),
    ("POST", "/companions/{id}/install"),
    ("GET", "/companions/{id}/remove"),
    ("POST", "/companions/{id}/remove"),
    ("POST", "/companions/{id}/restart"),
    ("PUT", "/companions/{id}/egress"),
    ("POST", "/companions/{id}/login/lodestar"),
    ("GET", "/companions/{id}/logs"),
    ("POST", "/companions/{id}/template"),
    ("POST", "/companions/{id}/credentials/{field}/reveal"),
    ("POST", "/companions/{id}/credentials/{field}/regenerate"),
    ("POST", "/companions/detect"),
    ("POST", "/companions/{id}/target"),
    ("POST", "/companions/{id}/paste"),
    ("POST", "/companions/{id}/plan"),
    ("POST", "/companions/{id}/confirm"),
    ("POST", "/companions/{id}/guided/forget"),
    ("GET", "/openapi.json"),
];
const OPEN: [&str; 7] = [
    "/auth",
    "/setup",
    "/setup/token",
    "/login",
    "/logout",
    "/legal/notice",
    "/openapi.json",
];
const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

fn doc() -> Value {
    serde_json::from_str(&openapi::json()).unwrap()
}

fn operations(doc: &Value) -> Vec<(String, String, &Value)> {
    let mut out = Vec::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for m in METHODS {
            if let Some(op) = item.get(m) {
                out.push((m.to_uppercase(), path.clone(), op));
            }
        }
    }
    out
}

/// Resolves a local `$ref` (`#/components/schemas/X`).
fn resolve<'a>(doc: &'a Value, r: &str) -> Option<&'a Value> {
    let mut v = doc;
    for part in r.strip_prefix("#/")?.split('/') {
        v = v.get(part)?;
    }
    Some(v)
}

fn refs<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::Object(m) => {
            if let Some(Value::String(r)) = m.get("$ref") {
                out.push(r);
            }
            m.values().for_each(|v| refs(v, out));
        }
        Value::Array(a) => a.iter().for_each(|v| refs(v, out)),
        _ => {}
    }
}

#[test]
fn the_document_is_well_formed() {
    let doc = doc();
    assert_eq!(doc["openapi"], "3.1.0");
    assert_eq!(doc["info"]["title"], "Lodestar API");
    assert!(doc["info"]["version"].is_string());
    assert_eq!(doc["servers"][0]["url"], openapi::PREFIX);

    // Every reference resolves.
    let mut all = Vec::new();
    refs(&doc, &mut all);
    assert!(!all.is_empty());
    for r in all {
        assert!(resolve(&doc, r).is_some(), "dangling $ref {r}");
    }

    // Operation ids are unique; path parameters are declared; every
    // operation has a success response and the error envelope.
    let mut ids = BTreeSet::new();
    for (method, path, op) in operations(&doc) {
        let id = op["operationId"].as_str().unwrap();
        assert!(ids.insert(id.to_string()), "duplicate operationId {id}");
        assert!(op["summary"].is_string(), "{method} {path} has no summary");
        let declared: BTreeSet<&str> = op["parameters"]
            .as_array()
            .map(|ps| {
                ps.iter()
                    .filter(|p| p["in"] == "path")
                    .map(|p| {
                        assert_eq!(p["required"], true, "{method} {path}");
                        p["name"].as_str().unwrap()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let in_path: BTreeSet<&str> = path
            .split('/')
            .filter_map(|s| s.strip_prefix('{')?.strip_suffix('}'))
            .collect();
        assert_eq!(declared, in_path, "{method} {path} path parameters");
        let responses = op["responses"].as_object().unwrap();
        assert!(
            responses.keys().any(|k| k.starts_with('2')),
            "{method} {path} has no success response"
        );
        assert_eq!(
            responses["default"]["$ref"], "#/components/responses/Error",
            "{method} {path}"
        );
        // The session, except on the open paths; the search reads take
        // a key with the `search` scope instead (APISEC-01).
        let security = op["security"].as_array().unwrap();
        if OPEN.contains(&path.as_str()) {
            assert!(security.is_empty(), "{method} {path} should be open");
        } else if KEY_SEARCH.contains(&(method.as_str(), path.as_str())) {
            assert_eq!(
                security,
                &vec![
                    serde_json::json!({ "session": [] }),
                    serde_json::json!({ "api_key": ["search"] }),
                ],
                "{method} {path}"
            );
        } else {
            assert_eq!(
                security,
                &vec![serde_json::json!({ "session": [] })],
                "{method} {path}"
            );
        }
    }

    let scheme = &doc["components"]["securitySchemes"]["session"];
    assert_eq!(scheme["type"], "apiKey");
    assert_eq!(scheme["in"], "cookie");
    assert_eq!(scheme["name"], lodestar_api::auth::COOKIE);
    let scheme = &doc["components"]["securitySchemes"]["api_key"];
    assert_eq!(scheme["type"], "apiKey");
    assert_eq!(scheme["in"], "header");
    assert_eq!(scheme["name"], "X-Api-Key");
    let error = &doc["components"]["responses"]["Error"]["content"]["application/json"]["schema"];
    assert_eq!(error["$ref"], "#/components/schemas/ErrorEnvelope");
}

#[test]
fn it_lists_exactly_the_served_routes() {
    let doc = doc();
    let documented: BTreeSet<(String, String)> = operations(&doc)
        .into_iter()
        .map(|(m, p, _)| (m, p))
        .collect();
    let served: BTreeSet<(String, String)> = ROUTES
        .iter()
        .map(|(m, p)| (m.to_string(), p.to_string()))
        .collect();
    assert_eq!(documented, served);
}

/// The routes a source file adds, as (method, path): each `.route(` with a
/// literal path, and the method routers in it. Its test module is left out.
fn routes_in(text: &str) -> Vec<(String, String)> {
    // A Windows checkout can have `\r\n`.
    let text = text.replace('\r', "");
    let text = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
    let mut out = Vec::new();
    for call in text.split(".route(").skip(1) {
        // The call's own arguments: up to its closing bracket.
        let mut depth = 1;
        let end = call.find(|c| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            depth == 0
        });
        let args = call[..end.unwrap()].trim_start();
        let path = args
            .strip_prefix('"')
            .and_then(|a| a.split_once('"'))
            .unwrap_or_else(|| panic!("a route's path must be a literal: {args}"));
        let mut methods = 0;
        for (at, _) in path.1.match_indices('(') {
            let before = &path.1[..at];
            let word = before
                .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap();
            assert!(!["any", "on"].contains(&word), "{args}: name its methods");
            if METHODS.contains(&word) {
                out.push((word.to_uppercase(), path.0.to_owned()));
                methods += 1;
            }
        }
        assert!(methods > 0, "no method found: {args}");
    }
    out
}

fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if path.is_dir() {
            sources(&path, out);
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            out.push(path);
        }
    }
}

/// [`ROUTES`] is written by hand, and so is the document. A route in the
/// source that neither names is one no other test asks about.
#[test]
fn every_route_in_the_source_is_listed() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let added: BTreeSet<(String, String)> = files
        .iter()
        .flat_map(|f| routes_in(&std::fs::read_to_string(f).unwrap()))
        .collect();
    // Torznab has its own document, its own guard and its own tests.
    let listed: BTreeSet<(String, String)> = ROUTES
        .iter()
        .chain(&[("GET", "/torznab/api")])
        .map(|(m, p)| (m.to_string(), p.to_string()))
        .collect();
    assert_eq!(added, listed);

    // What the server adds beside the API: `/api/status` needs a session
    // (`tests/page_value.rs`), the others are open.
    let server = src.join("../../lodestar/src/http.rs");
    let mut beside = routes_in(&std::fs::read_to_string(server).unwrap());
    beside.sort();
    let open = ["/api/status", "/healthz", "/metrics", "/status"];
    assert_eq!(beside, open.map(|p| ("GET".to_owned(), p.to_owned())));
}

fn app() -> (tempfile::TempDir, Router) {
    let (dir, app, _, _) = app_with_keys();
    (dir, app)
}

/// The app, its auth and its user-data store (where keys live).
fn app_with_keys() -> (tempfile::TempDir, Router, Arc<Auth>, Arc<Mutex<Store>>) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let store = Arc::new(Mutex::new(
        Store::open(&db, StoreConfig::default()).unwrap(),
    ));
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let app = Router::new().nest(
        "/api/v1",
        router(ApiState {
            auth: auth.clone(),
            index: None,
            reader: Arc::new(Mutex::new(reader)),
            filters: None,
            hot: None,
            events: None,
            settings: None,
            ops: None,
            user_data: Some(store.clone()),
            adult: Default::default(),
            insights: None,
        }),
    );
    (dir, app, auth, store)
}

/// The routes an API key may reach besides a session, by its scope: the
/// search reads (APISEC-01), as the OpenAPI document lists them.
const KEY_SEARCH: [(&str, &str); 5] = [
    ("GET", "/parse"),
    ("GET", "/search"),
    ("GET", "/facets"),
    ("GET", "/torrents/{hash}"),
    ("GET", "/torrents/{hash}/files"),
];

/// Every other route stays session-only (§12): a valid API key with
/// every scope, or a feed token, presented every way, gets the same 401
/// as no credentials at all. The exceptions:
/// - the search reads ([`KEY_SEARCH`], APISEC-01), which a key with
///   `search` reaches as a key (to whatever the route answers with no
///   search index); a write on their paths is `403 key_read_only`, and a
///   feed token, which is a token only on feed routes, is a bad key;
/// - the feed route (B9), which a key with `feeds` reaches as a key and
///   a feed token as `?token=` only: there they're let through (to a
///   404, as no search exists), and the other way round is a bad key.
#[tokio::test]
async fn keys_reach_only_the_routes_their_scope_opens() {
    use lodestar_api::keys::{mint, scope};
    use lodestar_store::{KeyKind, NewApiKey};

    let (_dir, app, auth, store) = app_with_keys();
    let token = auth.setup_token().unwrap();
    auth.setup(
        "127.0.0.1".parse().unwrap(),
        &token,
        "correct horse battery",
    )
    .unwrap();
    let mut secrets = Vec::new();
    for kind in [KeyKind::ApiKey, KeyKind::FeedToken] {
        let m = mint(kind).unwrap();
        store
            .lock()
            .unwrap()
            .create_api_key(
                &NewApiKey {
                    kind,
                    name: "everything",
                    prefix: &m.prefix,
                    hash: m.hash,
                    scopes: scope::ALL,
                    saved_search_id: None,
                    expires_at: None,
                },
                0,
            )
            .unwrap();
        secrets.push(m.secret.expose().to_string());
    }
    let mut sent = 0u32;
    for (method, template) in ROUTES {
        if OPEN.contains(template) {
            continue;
        }
        let template = *template;
        let path = template
            .replace("{hash}", &"ab".repeat(20))
            .replace("{id}", "1")
            .replace("{section}", "crawler")
            .replace("{name}", "lodestar.jsonl");
        for secret in &secrets {
            let bearer = format!("Bearer {secret}");
            let forms: [(String, Option<(&str, &str)>); 4] = [
                (format!("/api/v1{path}"), Some(("authorization", &bearer))),
                (format!("/api/v1{path}"), Some(("x-api-key", secret))),
                (format!("/api/v1{path}?apikey={secret}"), None),
                (format!("/api/v1{path}?token={secret}"), None),
            ];
            for (uri, h) in forms {
                let mut b = Request::builder()
                    .method(Method::from_bytes(method.as_bytes()).unwrap())
                    .uri(&uri)
                    .header(header::CONTENT_TYPE, "application/json");
                if let Some((k, v)) = h {
                    b = b.header(k, v);
                }
                let resp = app
                    .clone()
                    .oneshot({
                        let mut req = b.body(Body::from("{}")).unwrap();
                        // Its own address each, so the bad keys this
                        // expects don't empty one failure bucket.
                        sent += 1;
                        let ip = std::net::SocketAddr::from((
                            [10, 72, (sent >> 8) as u8, sent as u8],
                            1,
                        ));
                        req.extensions_mut().insert(axum::extract::ConnectInfo(ip));
                        req
                    })
                    .await
                    .unwrap();
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let token = secret.starts_with("lsf_");
                let as_token = uri.contains("?token=");
                let key_path = KEY_SEARCH.iter().any(|(_, p)| *p == template);
                let want = if key_path && !as_token && *method != "GET" {
                    (StatusCode::FORBIDDEN, Some("key_read_only"))
                } else if KEY_SEARCH.contains(&(*method, template)) && !as_token {
                    if token {
                        (StatusCode::UNAUTHORIZED, Some("bad_api_key"))
                    } else {
                        // Let through: no index, no torrent, or parsed.
                        match template {
                            "/parse" => (StatusCode::OK, None),
                            "/search" | "/facets" => {
                                (StatusCode::SERVICE_UNAVAILABLE, Some("search_disabled"))
                            }
                            _ => (StatusCode::NOT_FOUND, Some("torrent_not_found")),
                        }
                    }
                } else if path.starts_with("/feeds/") {
                    if token == as_token {
                        (StatusCode::NOT_FOUND, Some("feed_not_found"))
                    } else {
                        (StatusCode::UNAUTHORIZED, Some("bad_api_key"))
                    }
                } else {
                    (StatusCode::UNAUTHORIZED, Some("login_required"))
                };
                assert_eq!(
                    (status, body["error"]["code"].as_str()),
                    want,
                    "{method} {uri}"
                );
            }
        }
    }
    // A use is recorded only once a key is let through: on the feed
    // route, which each of them reached.
    assert!(
        store
            .lock()
            .unwrap()
            .api_keys()
            .unwrap()
            .iter()
            .all(|k| k.last_used_at.is_some())
    );
}

#[tokio::test]
async fn every_documented_route_is_served() {
    let (_dir, app) = app();
    for (method, path) in ROUTES {
        let uri = format!(
            "/api/v1{}",
            path.replace("{hash}", &"ab".repeat(20))
                .replace("{id}", "1")
                .replace("{section}", "crawler")
                .replace("{name}", "lodestar.jsonl")
        );
        let req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).unwrap())
            .uri(&uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let code = body["error"]["code"].as_str().unwrap_or("");
        assert!(
            code != "no_route" && code != "method_not_allowed",
            "{method} {path}: {status} {body}"
        );
        // Without a session, only the open paths answer.
        let open = OPEN.contains(path);
        assert_eq!(
            status == StatusCode::UNAUTHORIZED && code == "login_required",
            !open,
            "{method} {path}: {status} {body}"
        );
    }
}

#[tokio::test]
async fn it_is_served_open_as_generated() {
    let (_dir, app) = app();
    let resp = app
        .oneshot(
            Request::get("/api/v1/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "application/json");
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22)
        .await
        .unwrap();
    assert_eq!(std::str::from_utf8(&bytes).unwrap(), openapi::json());
}

/// Operations that take query parameters but can't answer a 400, each
/// with its reason. A route that reads its query with `Query<T>` never
/// belongs here: that extractor answers `repeated_parameter` for any known
/// parameter sent twice.
const QUERY_WITHOUT_400: &[(&str, &str, &str)] = &[(
    "GET",
    "/feeds/{id}",
    "`token` is read by the key guard, not `Query<T>`: a malformed or conflicting token is a 401 and an id that isn't a saved search's a 404. It can answer no query 400; its only 400 is the undocumented `bad_path`, for a path segment that isn't valid UTF-8",
)];

/// Every operation that reads its query documents its 400: a parameter
/// sent twice is `repeated_parameter` and a bad value is `bad_parameter`
/// on every one of them (X-api-openapi-400s).
#[test]
fn every_query_route_declares_a_400() {
    let doc = doc();
    let ops = operations(&doc);
    let takes_query = |op: &Value| {
        op["parameters"]
            .as_array()
            .is_some_and(|ps| ps.iter().any(|p| p["in"] == "query"))
    };
    // Each entry names one operation that still takes a query, and is
    // listed once; anything else is stale.
    let mut seen = BTreeSet::new();
    let mut stale = Vec::new();
    for (m, p, _) in QUERY_WITHOUT_400 {
        let used = ops
            .iter()
            .any(|(om, op, o)| om == m && op == p && takes_query(o));
        if !used {
            stale.push(format!("{m} {p}: no operation that takes a query"));
        } else if !seen.insert((m, p)) {
            stale.push(format!("{m} {p}: listed more than once"));
        }
    }
    assert!(
        stale.is_empty(),
        "stale QUERY_WITHOUT_400 entries: {stale:#?}"
    );
    let mut missing = Vec::new();
    let mut checked = 0;
    for (method, path, op) in ops {
        if !takes_query(op) {
            continue;
        }
        checked += 1;
        let excused = QUERY_WITHOUT_400
            .iter()
            .any(|(m, p, _)| *m == method && *p == path);
        let has_400 = op["responses"].get("400").is_some();
        assert!(
            !(excused && has_400),
            "{method} {path} declares a 400: take it off QUERY_WITHOUT_400"
        );
        if !excused && !has_400 {
            missing.push(format!("{method} {path}"));
        }
    }
    assert!(checked > 20, "only {checked} query operations found");
    assert!(missing.is_empty(), "no 400 declared: {missing:#?}");
}

#[test]
fn generation_is_stable() {
    assert_eq!(openapi::json(), openapi::json());
    assert!(openapi::json().ends_with("}\n"));
}

/// `docs/metrics.md` §7: nullable fields are present and may be null;
/// `matched_files` may be absent; the rest are never null.
#[test]
fn nullability_follows_the_field_contract() {
    let doc = doc();
    let schema = |name: &str| doc["components"]["schemas"][name].clone();
    let required = |s: &Value| -> BTreeSet<String> {
        s["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    let nullable = |s: &Value, f: &str| {
        let t = &s["properties"][f]["type"];
        t.as_array()
            .is_some_and(|a| a.contains(&Value::from("null")))
            || s["properties"][f]["oneOf"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v["type"] == "null"))
    };
    let swarm = [
        "seeders",
        "leechers",
        "completed",
        "trackers_reporting",
        "trackers_checked",
        "last_scrape_at",
    ];
    for name in ["SearchHit", "TorrentDetail"] {
        let s = schema(name);
        let req = required(&s);
        for f in swarm.iter().chain(&["hash_v2"]) {
            assert!(req.contains(*f), "{name}.{f} is always present");
            assert!(nullable(&s, f), "{name}.{f} is nullable");
        }
        for f in ["hash", "name", "size", "files", "piece_len", "flags"] {
            assert!(req.contains(f), "{name}.{f}");
            assert!(!nullable(&s, f), "{name}.{f} is never null");
        }
        // Left out for an API key, whose view also bounds ids.
        assert!(!req.contains("id"), "{name}.id may be absent");
        assert!(!nullable(&s, "id"), "{name}.id is never null");
    }
    let hit = schema("SearchHit");
    // Left out for an API key, as `id` is.
    assert!(
        !required(&hit).contains("score"),
        "SearchHit.score may be absent"
    );
    assert!(!nullable(&hit, "score"), "SearchHit.score is never null");
    // The release resolution: always sent, null when the name has none.
    assert!(required(&hit).contains("resolution"));
    assert!(nullable(&hit, "resolution"));
    for f in ["matched_files", "matched_file_count"] {
        assert!(!required(&hit).contains(f), "SearchHit.{f} may be absent");
        assert!(!nullable(&hit, f), "SearchHit.{f} is never null");
    }
    let detail = schema("TorrentDetail");
    for f in ["dht_seeds", "dht_peers", "swarm_trend", "swarm_history"] {
        assert!(required(&detail).contains(f), "TorrentDetail.{f}");
        assert!(nullable(&detail, f), "TorrentDetail.{f}");
    }
    let sample = schema("SwarmSample");
    assert!(nullable(&sample, "seeders") && nullable(&sample, "leechers"));
    assert!(!nullable(&sample, "at"));
    // The envelope's optional keys are absent, never null.
    let body = schema("ErrorBody");
    assert_eq!(
        required(&body),
        ["code", "message"].map(String::from).into()
    );
    for f in ["field", "start", "end"] {
        assert!(!nullable(&body, f), "ErrorBody.{f}");
    }
}

/// Every value a hit's `resolution` may hold is listed: the parser's
/// canonical forms plus null, so the web client's type is that union. The
/// committed `openapi.json` is held to this document by CI's drift check.
/// Every example hit's resolution is one of them.
#[test]
fn a_hits_resolution_lists_the_canonical_values() {
    use lodestar_release_parser::Resolution;
    let doc = doc();
    let field = &doc["components"]["schemas"]["SearchHit"]["properties"]["resolution"];
    let allowed: Vec<Value> = Resolution::ALL
        .iter()
        .map(|r| Value::from(r.as_str()))
        .chain([Value::Null])
        .collect();
    assert_eq!(field["enum"].as_array(), Some(&allowed));
    // The description is hand-written: it must name every value.
    let description = field["description"].as_str().unwrap();
    for r in Resolution::ALL {
        let v = format!("`{}`", r.as_str());
        assert!(description.contains(&v), "description lacks {v}");
    }
    assert!(allowed.contains(&field["example"]));
    // Hits in the document's examples: any object there carrying the
    // hit's own keys. Only `example`/`examples` values are searched, so a
    // schema's `properties` never counts.
    fn hits<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
        match v {
            Value::Object(m) => {
                if m.contains_key("piece_len") && m.contains_key("resolved_via") {
                    out.push(v);
                }
                m.values().for_each(|c| hits(c, out));
            }
            Value::Array(a) => a.iter().for_each(|c| hits(c, out)),
            _ => {}
        }
    }
    fn examples<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
        match v {
            Value::Object(m) => {
                for (k, c) in m {
                    if k == "example" || k == "examples" {
                        hits(c, out);
                    } else {
                        examples(c, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|c| examples(c, out)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    examples(&doc, &mut found);
    assert!(!found.is_empty(), "no example hits found");
    for hit in found {
        let r = &hit["resolution"];
        assert!(
            r.is_string() && allowed.contains(r),
            "example hit resolution {r}"
        );
    }
}
