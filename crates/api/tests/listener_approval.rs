//! Approving a listener on this computer for an integration's port: a
//! test refused as `listener_untrusted` names the listener, and the
//! approval takes the password, a port a test named and that same
//! listener. Its own test binary: it sets the process's peer check.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use lodestar_api::dto::companions_guided::CompanionListener;
use lodestar_api::settings::{
    Imported, ListenerRefusal, Saved, SectionValues, SettingsApi, SettingsBatch, SettingsFailure,
    SettingsImport, SettingsIndex, SettingsPreview,
};
use lodestar_api::testing::router;
use lodestar_api::{ApiState, Auth};
use lodestar_integrations::BoxFuture;
use lodestar_integrations::net::{ListenerRefusal as Refused, PeerCheck, set_peer_check};
use lodestar_store::{Store, StoreConfig};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";

/// What the registry would answer: the listener each port's test names,
/// the one there at the approval, whether it can be told, and what's
/// approved.
#[derive(Debug, Default)]
struct Fake {
    /// The listener a test of a URL on each port names.
    names: Mutex<HashMap<u16, CompanionListener>>,
    /// The URLs tests asked about.
    asked: Mutex<Vec<String>>,
    /// Ports a test named.
    named: Mutex<HashSet<u16>>,
    /// The id of the listener on each port at the approval; absent: can't
    /// be told.
    there: Mutex<HashMap<u16, String>>,
    approved: Mutex<HashMap<u16, CompanionListener>>,
}

fn listener(port: u16, id: &str) -> CompanionListener {
    CompanionListener {
        port,
        kind: "account".into(),
        id: id.into(),
        name: Some("media".into()),
        pid: None,
        started: None,
        session: None,
    }
}

impl SettingsApi for Fake {
    fn index(&self) -> SettingsIndex {
        unimplemented!()
    }
    fn section(&self, _: &str) -> Option<SectionValues> {
        unimplemented!()
    }
    fn save(&self, _: SettingsBatch) -> Result<Saved, SettingsFailure> {
        unimplemented!()
    }
    fn preview(&self, _: SettingsBatch) -> Result<SettingsPreview, SettingsFailure> {
        unimplemented!()
    }
    fn export(&self, _: bool) -> String {
        unimplemented!()
    }
    fn import(&self, _: SettingsImport, _: bool) -> Result<Imported, SettingsFailure> {
        unimplemented!()
    }
    fn listener_named(&self, url: &str) -> Option<CompanionListener> {
        self.asked.lock().unwrap().push(url.to_owned());
        let authority = url.split("://").nth(1)?.split('/').next()?;
        let port = authority.rsplit(':').next()?.parse().ok()?;
        let l = self.names.lock().unwrap().get(&port).cloned()?;
        self.named.lock().unwrap().insert(port);
        Some(l)
    }
    fn approve_listener(
        &self,
        port: u16,
        listener_id: &str,
    ) -> Result<CompanionListener, ListenerRefusal> {
        if !self.named.lock().unwrap().contains(&port) {
            return Err(ListenerRefusal::NotNamed);
        }
        let there = self.there.lock().unwrap().get(&port).cloned();
        match there {
            None => Err(ListenerRefusal::Unverified),
            Some(id) if id != listener_id => Err(ListenerRefusal::Changed),
            Some(id) => {
                let l = listener(port, &id);
                self.approved.lock().unwrap().insert(port, l.clone());
                Ok(l)
            }
        }
    }
    fn listener_approvals(&self) -> Vec<CompanionListener> {
        let mut v: Vec<_> = self.approved.lock().unwrap().values().cloned().collect();
        v.sort_by_key(|l| l.port);
        v
    }
    fn remove_listener_approval(&self, port: u16) -> bool {
        self.approved.lock().unwrap().remove(&port).is_some()
    }
}

/// Refuses every peer as another account's.
struct Untrusted;

impl PeerCheck for Untrusted {
    fn check(
        &self,
        _: SocketAddr,
        _: SocketAddr,
        _: std::time::SystemTime,
    ) -> BoxFuture<'_, Result<(), Refused>> {
        Box::pin(async { Err(Refused::Untrusted) })
    }
    fn is_local(&self, _: IpAddr) -> bool {
        true
    }
    fn listener(&self, _: SocketAddr) -> BoxFuture<'_, Result<(), Refused>> {
        Box::pin(async { Ok(()) })
    }
    fn connected(
        &self,
        local: SocketAddr,
        peer: SocketAddr,
        since: std::time::SystemTime,
    ) -> BoxFuture<'_, Result<(), Refused>> {
        self.check(local, peer, since)
    }
}

struct Fixture {
    app: Router,
    cookie: String,
    fake: Arc<Fake>,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    drop(Store::open(&db, StoreConfig::default()).unwrap());
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    let auth = Arc::new(Auth::load(&dir.path().join("auth.json"), false).unwrap());
    let token = auth.setup_token().unwrap();
    let set = auth.setup([127, 0, 0, 1].into(), &token, PASSWORD).unwrap();
    let fake = Arc::new(Fake::default());
    let app = Router::new().nest(
        "/api/v1",
        router(ApiState {
            auth,
            index: None,
            reader: Arc::new(Mutex::new(reader)),
            filters: None,
            settings: Some(fake.clone()),
            ops: None,
            user_data: None,
            adult: Default::default(),
            insights: None,
            hot: None,
            events: None,
        }),
    );
    Fixture {
        app,
        cookie: set.split(';').next().unwrap().to_string(),
        fake,
        _dir: dir,
    }
}

async fn call(f: &Fixture, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, &f.cookie);
    // Writes are same-origin JSON, a DELETE included.
    if method != "GET" {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    let mut req = b
        .body(body.map_or(Body::empty(), |v| Body::from(v.to_string())))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
    let resp = f.app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn a_listener_refusal_in_a_test_names_the_listener() {
    // Every connection's peer reads as another account's.
    let _ = set_peer_check(Arc::new(Untrusted));
    let f = fixture();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let named = listener(port, "1001");
    f.fake.names.lock().unwrap().insert(port, named.clone());
    let url = format!("http://127.0.0.1:{port}");
    for body in [
        json!({ "kind": "download_client", "client": "qbittorrent", "url": url, "username": "u", "password": "p" }),
        json!({ "kind": "torznab", "url": format!("{url}/1/api"), "api_key": "k" }),
    ] {
        let (status, v) = call(&f, "POST", "/api/v1/settings/test", Some(body)).await;
        assert_eq!(status, 200, "{v}");
        assert_eq!(code(&v), "listener_untrusted", "{v}");
        assert_eq!(v["listener"], serde_json::to_value(&named).unwrap(), "{v}");
    }
    assert_eq!(f.fake.asked.lock().unwrap().len(), 2);
    // Another failure names nothing, and asks nothing.
    drop(server);
    let (_, v) = call(
        &f,
        "POST",
        "/api/v1/settings/test",
        Some(json!({ "kind": "download_client", "client": "qbittorrent", "url": url })),
    )
    .await;
    assert_ne!(code(&v), "listener_untrusted", "{v}");
    assert!(v.get("listener").is_none(), "{v}");
    assert_eq!(f.fake.asked.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn an_approval_needs_the_password_and_the_same_listener() {
    let f = fixture();
    f.fake.named.lock().unwrap().insert(8080);
    f.fake.there.lock().unwrap().insert(8080, "1001".into());
    let approve = |port: u16, id: &str, password: Option<&str>| {
        let mut body = json!({ "port": port, "listener_id": id });
        if let Some(p) = password {
            body["password"] = json!(p);
        }
        body
    };
    let uri = "/api/v1/settings/listener/approve";
    for (body, status, want) in [
        (approve(8080, "1001", None), 428, "confirm_required"),
        (approve(8080, "1001", Some("")), 428, "confirm_required"),
        (
            approve(8080, "1001", Some("wrong horse")),
            401,
            "bad_password",
        ),
        (approve(9090, "1001", Some(PASSWORD)), 422, "bad_body"),
        (
            approve(8080, "1002", Some(PASSWORD)),
            409,
            "listener_changed",
        ),
    ] {
        let (s, v) = call(&f, "POST", uri, Some(body.clone())).await;
        assert_eq!((s, code(&v)), (status, want), "{body}: {v}");
        assert!(f.fake.approved.lock().unwrap().is_empty());
    }
    // A body that isn't this one.
    let (s, v) = call(
        &f,
        "POST",
        uri,
        Some(json!({ "port": 8080, "listener_id": "1001", "password": PASSWORD, "extra": 1 })),
    )
    .await;
    assert_eq!((s, code(&v)), (422, "bad_body"), "{v}");
    let (s, v) = call(&f, "POST", uri, Some(approve(8080, "1001", Some(PASSWORD)))).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v, serde_json::to_value(listener(8080, "1001")).unwrap());
}

#[tokio::test]
async fn an_unverified_listener_is_never_approved() {
    let f = fixture();
    f.fake.named.lock().unwrap().insert(8080);
    let (s, v) = call(
        &f,
        "POST",
        "/api/v1/settings/listener/approve",
        Some(json!({ "port": 8080, "listener_id": "1001", "password": PASSWORD })),
    )
    .await;
    assert_eq!((s, code(&v)), (409, "listener_unverified"), "{v}");
    assert!(f.fake.approved.lock().unwrap().is_empty());
}

#[tokio::test]
async fn approvals_are_listed_and_removed() {
    let f = fixture();
    let (s, v) = call(&f, "GET", "/api/v1/settings/listeners", None).await;
    assert_eq!((s, v), (200, json!({ "approvals": [] })));
    f.fake
        .approved
        .lock()
        .unwrap()
        .insert(9696, listener(9696, "1001"));
    let (s, v) = call(&f, "GET", "/api/v1/settings/listeners", None).await;
    assert_eq!(s, 200);
    assert_eq!(v["approvals"][0]["port"], json!(9696));
    let (s, _) = call(&f, "DELETE", "/api/v1/settings/listener/9696", None).await;
    assert_eq!(s, 204);
    let (s, v) = call(&f, "DELETE", "/api/v1/settings/listener/9696", None).await;
    assert_eq!((s, code(&v)), (404, "no_approval"), "{v}");
    // Signed out, none of it.
    let mut req = Request::get("/api/v1/settings/listeners")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
    let resp = f.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status().as_u16(), 401);
}
