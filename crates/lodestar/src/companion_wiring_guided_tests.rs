//! CMP-5g-2's guided endpoints over the real store, secrets file,
//! detection and configuration: a fake qBittorrent on loopback answers
//! through the real `CompanionHttp`, and a recording sink takes the
//! hand-over. The egress refusals for an address you type, Prowlarr's
//! `handover_later`, the installed refusal, the rows each step writes,
//! the plan's rate limit, a mismatch restoring the temporary password,
//! forget, and detection running its probes at once under its cap.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_api::companions::CompanionsError;
use lodestar_api::companions_guided::{CompanionsGuidedApi, GuidedError};
use lodestar_api::dto::companions::CompanionSeen;
use lodestar_api::dto::companions_guided::{CompanionListener, CompanionTarget};
use lodestar_companions::adapter::{
    AdapterError, BoxFuture, GuardedHttp, ProbeRequest, ProbeResponse, Target,
};
use lodestar_companions::configure::{
    ConfigSink, DownloadClientEntry, IndexerManagerEntry, SinkError,
};
use lodestar_companions::credentials::{CredentialKey, Field};
use lodestar_companions::detect::{CompanionHttp, Runtime};
use lodestar_companions::guided::{self, StoredTarget};
use lodestar_companions::loopback::{Account, Approved, Holder, Listener, Listening};
use lodestar_companions::manager::Rows as _;
use lodestar_companions::{CompanionId, Version};
use lodestar_store::Store;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch as channel;

use super::{Guided, Listed, PLAN_EVERY, checked_target, texts};
use crate::companions::StoreRows;

const TEMPORARY: &str = "Tq7tempPassDvX3kR";
/// The two markers detection looks for on qBittorrent's login page.
const LOGIN_PAGE: &str = r#"<form id="loginform"><img src="images/qbittorrent-tray.svg"></form>"#;
const PREFS: &str = r#"{"save_path":"/downloads/","web_ui_address":"*","current_network_interface":"","current_interface_address":"","bypass_local_auth":false}"#;

fn qbt() -> CompanionId {
    CompanionId::parse("qbittorrent").unwrap()
}

fn key() -> CredentialKey {
    CredentialKey::new(qbt(), Field::WebUiPassword)
}

// ─── A fake qBittorrent on loopback ─────────────────────────────────────

#[derive(Debug)]
struct QState {
    password: String,
    sessions: Vec<String>,
    logins: usize,
    /// Sign-ins refused: qBittorrent bans an address after five.
    failed: usize,
    /// Every sign-in is refused, as after a ban.
    banned: bool,
    /// Every settings write is refused.
    refuse_writes: bool,
    /// Its preferences, when not [`PREFS`].
    prefs: Option<String>,
    /// Every settings write it took, as sent.
    writes: Vec<serde_json::Map<String, serde_json::Value>>,
}

type Qbit = Arc<Mutex<QState>>;

/// `application/x-www-form-urlencoded`, decoded.
fn form(body: &[u8]) -> HashMap<String, String> {
    fn decode(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'+' => out.push(b' '),
                b'%' if i + 2 < b.len() => {
                    out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                    i += 2;
                }
                c => out.push(c),
            }
            i += 1;
        }
        String::from_utf8(out).unwrap()
    }
    std::str::from_utf8(body)
        .unwrap()
        .split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect()
}

/// A version the Windows gate takes: the pinned installer's, or the oldest
/// checked one while it has no pin.
fn supported() -> String {
    use lodestar_companions::windows_qbittorrent::{CHECKED_RANGE, Installer};
    let catalogue = lodestar_companions::builtin().unwrap();
    let pinned = Installer::of(catalogue.get("qbittorrent").unwrap());
    pinned.map_or(CHECKED_RANGE.0.into(), |i| i.version().to_string())
}

/// `(status, set-cookie, body)` for a request, signing in as qBittorrent up
/// to 5.1 does.
fn answer(
    s: &mut QState,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: &[u8],
) -> (u16, Option<String>, String) {
    if method == "GET" && path == "/" {
        return (200, None, LOGIN_PAGE.into());
    }
    if method == "POST" && path == "/api/v2/auth/login" {
        s.logins += 1;
        let f = form(body);
        let ok = !s.banned
            && f.get("username").map(String::as_str) == Some("admin")
            && f.get("password") == Some(&s.password);
        if !ok {
            s.failed += 1;
            return (200, None, "Fails.".into());
        }
        let sid = format!("sid{}", s.sessions.len());
        s.sessions.push(sid.clone());
        return (
            200,
            Some(format!("SID={sid}; HttpOnly; path=/")),
            "Ok.".into(),
        );
    }
    let authed = cookie
        .and_then(|c| c.strip_prefix("SID="))
        .is_some_and(|sid| s.sessions.iter().any(|x| x == sid));
    // The version too answers only with a session, as qBittorrent's does
    // when its localhost bypass is off; signed in, it's the release the
    // Windows gate goes by (CMP-11b), so these flows run through the real
    // gate on Windows, whatever is pinned.
    if !authed {
        return (403, None, "Forbidden".into());
    }
    match (method, path) {
        ("GET", "/api/v2/app/version") => (200, None, format!("v{}", supported())),
        ("GET", "/api/v2/app/preferences") => {
            (200, None, s.prefs.clone().unwrap_or_else(|| PREFS.into()))
        }
        ("GET", "/api/v2/torrents/categories") => (200, None, "{}".into()),
        ("POST", "/api/v2/app/setPreferences") if s.refuse_writes => (400, None, String::new()),
        ("POST", "/api/v2/app/setPreferences") => {
            let f = form(body);
            let m: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(&f["json"]).unwrap();
            if let Some(p) = m.get("web_ui_password").and_then(|v| v.as_str()) {
                s.password = p.to_owned();
            }
            s.writes.push(m);
            (200, None, String::new())
        }
        _ => (404, None, "Not Found".into()),
    }
}

async fn serve(mut sock: TcpStream, state: Qbit) {
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match sock.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    let end = head.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let mut body = head.split_off(end);
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, path) = (
        first.next().unwrap_or("").to_owned(),
        first.next().unwrap_or("").to_owned(),
    );
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let header = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    let length: usize = header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while body.len() < length {
        match sock.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => body.extend_from_slice(&buf[..n]),
        }
    }
    let (status, cookie, out) = {
        let mut s = state.lock().unwrap();
        answer(&mut s, &method, &path, header("cookie").as_deref(), &body)
    };
    let mut reply = format!("HTTP/1.1 {status} X\r\n");
    if let Some(c) = cookie {
        reply.push_str(&format!("Set-Cookie: {c}\r\n"));
    }
    reply.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n{out}",
        out.len()
    ));
    let _ = sock.write_all(reply.as_bytes()).await;
    let _ = sock.shutdown().await;
}

async fn qbittorrent(password: &str) -> (SocketAddr, Qbit) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new(QState {
        password: password.into(),
        sessions: Vec::new(),
        logins: 0,
        failed: 0,
        banned: false,
        refuse_writes: false,
        prefs: None,
        writes: Vec::new(),
    }));
    let s = state.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve(sock, s.clone()));
        }
    });
    (addr, state)
}

// ─── The binary's half over a temporary data folder ─────────────────────

/// What the hand-over was given; `reject` refuses it, as a settings
/// save that fails; `park` holds the save in flight until told.
#[derive(Default)]
struct Recorder(
    Mutex<Vec<(String, StoredTarget, String, String)>>,
    std::sync::atomic::AtomicBool,
    Mutex<Option<Arc<(tokio::sync::Notify, tokio::sync::Notify)>>>,
);

impl ConfigSink for Recorder {
    fn download_client<'a>(
        &'a self,
        entry: DownloadClientEntry,
    ) -> BoxFuture<'a, Result<(), SinkError>> {
        if self.1.load(Ordering::SeqCst) {
            return Box::pin(async { Err(SinkError::Rejected) });
        }
        self.0.lock().unwrap().push((
            entry.companion.as_str().to_owned(),
            StoredTarget::of(&entry.target),
            entry.username.as_str().to_owned(),
            entry.password.expose().to_owned(),
        ));
        let park = self.2.lock().unwrap().clone();
        Box::pin(async move {
            if let Some(p) = park {
                p.0.notify_one();
                p.1.notified().await;
            }
            Ok(())
        })
    }
    fn indexer_manager<'a>(
        &'a self,
        _: IndexerManagerEntry,
    ) -> BoxFuture<'a, Result<(), SinkError>> {
        Box::pin(async { Err(SinkError::Rejected) })
    }
}

struct Fixture {
    guided: Arc<Guided>,
    service: Arc<crate::companions::Service>,
    store: Arc<Mutex<Store>>,
    sink: Arc<Recorder>,
    added: channel::Receiver<Listed>,
    dir: tempfile::TempDir,
}

fn fixture_with(http: Arc<dyn GuardedHttp>) -> Fixture {
    fixture_sharing(http, Arc::new(Approved::new()))
}

/// [`fixture_with`], the guided steps recording approvals in `approved`,
/// which `http` reads, as serve shares them.
fn fixture_sharing(http: Arc<dyn GuardedHttp>, approved: Arc<Approved>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(
        Store::open(dir.path().join("db"), Default::default()).unwrap(),
    ));
    let service = crate::companions::test_service(dir.path(), store.clone(), false);
    let sink = Arc::new(Recorder::default());
    let (tx, added) = channel::channel(Listed::default());
    let guided = Arc::new(Guided::new(
        service.clone(),
        store.clone(),
        Runtime::Native,
        http,
        sink.clone(),
        tx,
        approved,
    ));
    Fixture {
        guided,
        service,
        store,
        sink,
        added,
        dir,
    }
}

/// [`fixture`], with a native install that pauses once it holds the lock.
fn fixture_parked(park: Arc<(tokio::sync::Notify, tokio::sync::Notify)>) -> Fixture {
    let mut f = fixture();
    let parked = crate::companions::parked_service(&f.service, park);
    let (tx, added) = channel::channel(Listed::default());
    f.guided = Arc::new(Guided::new(
        parked.clone(),
        f.store.clone(),
        Runtime::Native,
        Arc::new(http()),
        f.sink.clone(),
        tx,
        Arc::new(Approved::new()),
    ));
    f.service = parked;
    f.added = added;
    f
}

/// Who listens on a port, as the system tells it where it can (Linux,
/// Windows). Elsewhere (macOS, where no companion runs natively), every
/// listener taken as this process's own, so the tests' servers, which run
/// in this process, are reached there too.
fn listening_or_own(port: u16) -> Option<Listening> {
    #[cfg(any(target_os = "linux", windows))]
    {
        lodestar_companions::loopback::listening(port)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = port;
        let own = Account::Uid(u32::MAX - 1);
        let holders = ["0.0.0.0", "::"]
            .iter()
            .map(|b| Holder {
                bound: b.parse().unwrap(),
                account: Some(own.clone()),
                program: None,
                kin: lodestar_companions::loopback::Kin::Apart,
            })
            .collect();
        Some(Listening {
            own,
            holders,
            console: None,
        })
    }
}

/// The companions' client, as serve builds it, taking a listener in this
/// process for its own where the system can't tell.
fn http() -> CompanionHttp {
    own_peers(
        CompanionHttp::new()
            .unwrap()
            .with_listening(listening_or_own),
    )
}

/// `http` reading a connection's server side as the system tells it where
/// it can (Linux, Windows), and elsewhere taking it as this process's own.
fn own_peers(http: CompanionHttp) -> CompanionHttp {
    #[cfg(not(any(target_os = "linux", windows)))]
    let http = http.with_peer(Arc::new(crate::companions::own_peer));
    http
}

fn fixture() -> Fixture {
    fixture_with(Arc::new(http()))
}

impl Fixture {
    fn row(&self, key: &str) -> Option<String> {
        texts(&self.store)
            .unwrap()
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    fn provenance(&self) -> Option<String> {
        self.row(&guided::provenance_key(&qbt(), Field::WebUiPassword).unwrap())
    }

    /// The stored credential, opened.
    fn credential(&self) -> Option<String> {
        let sealed = StoreRows(self.store.clone())
            .get(&key().row_key())
            .unwrap()?;
        let secrets = self.guided.secrets.clone();
        Some(
            lodestar_companions::credentials::open(&secrets, &key(), &sealed)
                .unwrap()
                .expose()
                .to_owned(),
        )
    }

    /// Lets the next plan through, as a minute passing would.
    fn a_minute_passes(&self) {
        *self.guided.last_plan.lock().unwrap() = None;
    }
}

fn url(addr: SocketAddr) -> CompanionTarget {
    CompanionTarget::Url {
        url: format!("http://{addr}"),
    }
}

fn refused(e: GuidedError) -> &'static str {
    match e {
        GuidedError::Companions(CompanionsError::Refused(code)) => code,
        GuidedError::Companions(CompanionsError::BadInput { code, .. }) => code,
        GuidedError::Companions(CompanionsError::Mismatch) => "confirmation_mismatch",
        GuidedError::Companions(CompanionsError::Unknown) => "unknown_companion",
        other => panic!("{other:?}"),
    }
}

// ─── Tests ──────────────────────────────────────────────────────────────

/// An address you type follows the egress rules: `http`/`https` only, no
/// user name or password, query or fragment, and no link-local or cloud
/// metadata address. Loopback and the private LAN are allowed. Catalogue
/// targets take only the companion's own ports, and a container name only
/// inside a container.
#[test]
fn typed_addresses_follow_the_egress_rules() {
    let cat = lodestar_companions::builtin().unwrap();
    let e = cat.get("qbittorrent").unwrap();
    let check = |t: CompanionTarget| checked_target(e, Runtime::Native, t);
    let typed = |u: &str| check(CompanionTarget::Url { url: u.into() });
    for (u, code) in [
        ("http://169.254.169.254/", "address_refused"),
        ("http://169.254.10.20:8080/", "address_refused"),
        ("http://[fe80::1]:8080/", "address_refused"),
        ("http://[fd00:ec2::254]/", "address_refused"),
        ("http://0.0.0.0:8080/", "address_refused"),
        ("http://user:pw@127.0.0.1:8080/", "bad_template_input"),
        ("http://user@127.0.0.1:8080/", "bad_template_input"),
        ("http://127.0.0.1:8080/#frag", "bad_template_input"),
        ("http://127.0.0.1:8080/?q=1", "bad_template_input"),
        ("ftp://127.0.0.1/", "bad_template_input"),
        ("file:///etc/passwd", "bad_template_input"),
        ("127.0.0.1:8080", "bad_template_input"),
        ("", "bad_template_input"),
    ] {
        let got = typed(u).map_err(|e| refused(e.into()));
        assert_eq!(got, Err(code), "{u}");
    }
    for u in [
        "http://127.0.0.1:8080",
        "https://192.168.1.20:8080/",
        "http://10.0.0.5:8080",
        "http://[::1]:8080",
        "http://qbittorrent.lan:8080",
    ] {
        assert!(matches!(typed(u), Ok(Target::Entered(_))), "{u}");
    }
    assert!(matches!(
        check(CompanionTarget::Loopback { port: 8080 }),
        Ok(Target::Loopback(_))
    ));
    for t in [
        CompanionTarget::Loopback { port: 22 },
        CompanionTarget::Loopback { port: 9696 },
        // Not in a container, so no container name.
        CompanionTarget::Container { port: 8080 },
    ] {
        assert_eq!(
            check(t.clone()).map_err(|e| refused(e.into())),
            Err("bad_template_input"),
            "{t:?}"
        );
    }
}

/// A refused address is refused before anything is sent: no row, nothing
/// contacted.
#[tokio::test]
async fn a_refused_address_writes_nothing() {
    let f = fixture();
    for u in ["http://169.254.169.254/", "http://[fe80::1]/"] {
        let e = f
            .guided
            .set_target("qbittorrent".into(), CompanionTarget::Url { url: u.into() })
            .await
            .unwrap_err();
        assert_eq!(refused(e), "address_refused", "{u}");
    }
    assert_eq!(f.row(&guided::target_key(&qbt())), None);
}

/// Your own Prowlarr is entered under Sources, not handed over by the
/// guided steps (X-crfix-companions CMP-05), and Gluetun has none; an
/// unknown id is unknown.
#[tokio::test]
async fn only_qbittorrent_is_handed_over_in_this_version() {
    let f = fixture();
    for id in ["prowlarr", "gluetun"] {
        let g = &f.guided;
        let t = CompanionTarget::Loopback { port: 9696 };
        assert_eq!(
            refused(g.set_target(id.into(), t).await.unwrap_err()),
            "handover_later"
        );
        assert_eq!(
            refused(g.paste(id.into(), "x".into()).await.unwrap_err()),
            "handover_later"
        );
        assert_eq!(
            refused(g.plan(id.into(), None).await.unwrap_err()),
            "handover_later"
        );
        assert_eq!(
            refused(g.confirm(id.into(), vec![]).await.unwrap_err()),
            "handover_later"
        );
    }
    for id in ["nope", "Q", "../x"] {
        assert_eq!(
            refused(f.guided.plan(id.into(), None).await.unwrap_err()),
            "unknown_companion"
        );
    }
    assert!(texts(&f.store).unwrap().is_empty());
}

/// A companion Lodestar installed is managed on its own: none of the
/// guided steps, nor forget, touch it.
#[tokio::test]
async fn an_installed_companion_is_refused() {
    let f = fixture();
    let home = f.dir.path().join("companions/qbittorrent");
    std::fs::create_dir_all(&home).unwrap();
    lodestar_companions::state::save(
        &home,
        &lodestar_companions::state::Record {
            installed: Some(Version::parse("5.1.2").unwrap()),
            op: None,
        },
    )
    .unwrap();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    let t = CompanionTarget::Loopback { port: 8080 };
    assert_eq!(
        refused(g.set_target(id(), t).await.unwrap_err()),
        "installed"
    );
    assert_eq!(
        refused(g.paste(id(), TEMPORARY.into()).await.unwrap_err()),
        "installed"
    );
    assert_eq!(refused(g.plan(id(), None).await.unwrap_err()), "installed");
    assert_eq!(
        refused(g.confirm(id(), vec![]).await.unwrap_err()),
        "installed"
    );
    assert_eq!(refused(g.forget(id()).await.unwrap_err()), "installed");
    assert!(texts(&f.store).unwrap().is_empty());
}

/// The whole flow against a fake qBittorrent: add it at its address, paste
/// the temporary password (marked pasted), see the plan (at most one a
/// minute), confirm it (generated password stored and marked generated,
/// qBittorrent signed in with it, the client handed over as `admin`, the
/// record sent to the watch), then forget it.
#[tokio::test]
async fn the_guided_flow_hands_qbittorrent_over() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();

    // Each step needs the one before.
    assert_eq!(
        refused(g.paste(id(), TEMPORARY.into()).await.unwrap_err()),
        "no_target"
    );
    assert_eq!(refused(g.plan(id(), None).await.unwrap_err()), "no_target");

    let found = g.set_target(id(), url(addr)).await.unwrap();
    assert_eq!(found.target, url(addr));
    assert_eq!(found.version, None, "403 without a session: no version");
    assert_eq!(
        f.row(&guided::target_key(&qbt())).as_deref(),
        Some(format!(r#"{{"kind":"url","url":"http://{addr}"}}"#).as_str())
    );
    // Not confirmed yet: no record, nothing watched.
    assert_eq!(f.row(&guided::origin_key(&qbt())), None);

    assert_eq!(
        refused(g.plan(id(), None).await.unwrap_err()),
        "no_temporary_password"
    );
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    assert_eq!(f.provenance().as_deref(), Some("pasted"));
    assert_eq!(f.credential().as_deref(), Some(TEMPORARY));

    let plan = g.plan(id(), None).await.unwrap();
    assert_eq!(plan, ["webui.password"]);
    assert_eq!(
        q.lock().unwrap().password,
        TEMPORARY,
        "a plan changes nothing"
    );
    match g.plan(id(), None).await.unwrap_err() {
        GuidedError::RateLimited { retry_after } => {
            assert!((1..=PLAN_EVERY.as_secs()).contains(&retry_after));
        }
        other => panic!("{other:?}"),
    }

    assert_eq!(
        q.lock().unwrap().failed,
        0,
        "a plan signs in with the temporary password only"
    );
    let c = g.confirm(id(), plan).await.unwrap();
    assert_eq!(c.id, "qbittorrent");
    assert!(c.added.unwrap().confirmed);
    let generated = f.credential().unwrap();
    assert_ne!(generated, TEMPORARY);
    assert_eq!(q.lock().unwrap().password, generated, "qBittorrent took it");
    assert_eq!(
        q.lock().unwrap().failed,
        0,
        "the flow costs no refused sign-in with the right password"
    );
    assert_eq!(f.provenance().as_deref(), Some("generated"));
    assert_eq!(
        f.row(&guided::origin_key(&qbt())).as_deref(),
        Some("confirmed")
    );
    let handed = f.sink.0.lock().unwrap().clone();
    assert_eq!(
        handed,
        [(
            "qbittorrent".to_owned(),
            StoredTarget::Url {
                url: format!("http://{addr}")
            },
            "admin".to_owned(),
            generated.clone()
        )]
    );
    let watched = f.added.borrow().confirmed.clone();
    assert_eq!(watched.len(), 1);
    assert_eq!(watched[0].0, qbt());
    assert_eq!(
        StoredTarget::of(&watched[0].1),
        StoredTarget::Url {
            url: format!("http://{addr}")
        }
    );
    // Added: neither its target nor its credential changes in place, so
    // the generated password stays the one you can reveal, and nothing
    // plans or confirms again.
    f.a_minute_passes();
    for e in [
        g.set_target(id(), url(addr)).await.unwrap_err(),
        g.paste(id(), TEMPORARY.into()).await.unwrap_err(),
        g.plan(id(), None).await.unwrap_err(),
        g.confirm(id(), vec![]).await.unwrap_err(),
    ] {
        assert_eq!(refused(e), "already_added");
    }
    assert_eq!(f.credential(), Some(generated.clone()));
    assert_eq!(f.provenance().as_deref(), Some("generated"));
    let gone = g.forget(id()).await.unwrap();
    assert!(
        gone.credential_in_use,
        "the generated password was qBittorrent's"
    );
    for k in [
        "companions.qbittorrent.target",
        "companions.qbittorrent.origin",
        "companions.qbittorrent.provenance.webui_password",
        "companions.qbittorrent.secret.webui_password",
    ] {
        assert!(gone.deleted.iter().any(|g| g == k), "{k} in {gone:?}");
        assert_eq!(f.row(k), None, "{k}");
    }
    assert!(texts(&f.store).unwrap().is_empty());
    assert!(f.added.borrow().confirmed.is_empty());
}

/// X-vpn-companions (runner, 2026-12-04Z): Lodestar never changes the
/// network binding of a companion it doesn't run. A qBittorrent you
/// already bound to a VPN interface and address is confirmed as before,
/// and nothing written to it touches its binding.
#[tokio::test]
async fn confirming_your_bound_qbittorrent_leaves_its_binding() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    q.lock().unwrap().prefs = Some(
        r#"{"save_path":"/downloads/","web_ui_address":"*","current_network_interface":"wg0","current_interface_address":"10.2.0.2","bypass_local_auth":false}"#
            .into(),
    );
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    let plan = g.plan(id(), None).await.unwrap();
    assert_eq!(plan, ["webui.password"]);
    g.confirm(id(), plan).await.unwrap();
    let writes = q.lock().unwrap().writes.clone();
    assert!(!writes.is_empty(), "the password was written");
    for w in &writes {
        for k in ["current_network_interface", "current_interface_address"] {
            assert!(!w.contains_key(k), "{k} written: {w:?}");
        }
    }
}

/// A confirmation that doesn't echo the plan is refused before qBittorrent
/// is signed in to, and uses the plan up; one whose re-plan fails puts the
/// temporary password back, marked pasted, so you can look again.
#[tokio::test]
async fn a_mismatch_or_failed_replan_keeps_the_temporary_password() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();

    // No plan yet.
    assert_eq!(
        refused(
            g.confirm(id(), vec!["webui.password".into()])
                .await
                .unwrap_err()
        ),
        "confirmation_mismatch"
    );
    let plan = g.plan(id(), None).await.unwrap();
    let logins = q.lock().unwrap().logins;
    for wrong in [
        vec![],
        vec![
            "webui.password".to_owned(),
            "downloads.save_path".to_owned(),
        ],
        vec!["WEBUI.PASSWORD".to_owned()],
    ] {
        assert_eq!(
            refused(g.confirm(id(), wrong.clone()).await.unwrap_err()),
            "confirmation_mismatch",
            "{wrong:?}"
        );
    }
    // The plan was used up by the first wrong one.
    assert_eq!(
        refused(g.confirm(id(), plan.clone()).await.unwrap_err()),
        "confirmation_mismatch"
    );
    assert_eq!(q.lock().unwrap().logins, logins, "no sign-in spent");
    assert_eq!(f.provenance().as_deref(), Some("pasted"));
    assert_eq!(f.credential().as_deref(), Some(TEMPORARY));

    // A re-plan that can't sign in: nothing applied, the temporary password
    // restored.
    f.a_minute_passes();
    let plan = g.plan(id(), None).await.unwrap();
    q.lock().unwrap().banned = true;
    let e = g.confirm(id(), plan).await.unwrap_err();
    assert_eq!(refused(e), "companion_unauthorized");
    assert_eq!(f.provenance().as_deref(), Some("pasted"));
    assert_eq!(f.credential().as_deref(), Some(TEMPORARY));
    assert_eq!(q.lock().unwrap().password, TEMPORARY);
    assert_eq!(f.row(&guided::origin_key(&qbt())), None);
    assert!(f.sink.0.lock().unwrap().is_empty());
    assert!(f.added.borrow().confirmed.is_empty());

    // The restored password still works there.
    q.lock().unwrap().banned = false;
    f.a_minute_passes();
    g.plan(id(), None).await.unwrap();
}

/// A pasted password is used only at the address it was pasted for: the
/// same address keeps it, and any other needs its own.
#[tokio::test]
async fn a_pasted_password_belongs_to_its_address() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let (second, other) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    let no_password = "no_temporary_password";
    let pasted_for = guided::pasted_for_key(&qbt());
    let row = |a: SocketAddr| Some(format!(r#"{{"kind":"url","url":"http://{a}"}}"#));

    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    assert_eq!(f.row(&pasted_for), row(addr));
    // The same address again keeps it.
    g.set_target(id(), url(addr)).await.unwrap();
    assert_eq!(f.credential().as_deref(), Some(TEMPORARY));
    let plan = g.plan(id(), None).await.unwrap();

    // Another address: nothing of it is left, and no step signs in.
    assert!(g.planned.lock().unwrap().is_some());
    g.set_target(id(), url(second)).await.unwrap();
    assert!(g.planned.lock().unwrap().is_none(), "the plan went too");
    assert_eq!(f.credential(), None);
    assert_eq!(f.provenance(), None);
    assert_eq!(f.row(&pasted_for), None);
    f.a_minute_passes();
    assert_eq!(refused(g.plan(id(), None).await.unwrap_err()), no_password);
    *g.planned.lock().unwrap() = Some(plan.clone());
    assert_eq!(
        refused(g.confirm(id(), plan.clone()).await.unwrap_err()),
        no_password
    );

    // The steps check it themselves: whatever the target and pasted-for
    // rows hold, a password without a matching record isn't used.
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    for stored in [row(addr), None] {
        {
            let mut s = f.store.lock().unwrap();
            match &stored {
                Some(r) => s.set_settings_text(&[(&pasted_for, r)]).unwrap(),
                None => s.update_settings_text(&[], &[&pasted_for]).unwrap(),
            }
        }
        f.a_minute_passes();
        assert_eq!(refused(g.plan(id(), None).await.unwrap_err()), no_password);
        *g.planned.lock().unwrap() = Some(plan.clone());
        assert_eq!(
            refused(g.confirm(id(), plan.clone()).await.unwrap_err()),
            no_password
        );
    }
    assert_eq!(other.lock().unwrap().logins, 0);

    // Pasted again, it works there.
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    f.a_minute_passes();
    let plan = g.plan(id(), None).await.unwrap();
    g.confirm(id(), plan).await.unwrap();
    assert_eq!(f.credential(), Some(other.lock().unwrap().password.clone()));
    assert_eq!(
        q.lock().unwrap().password,
        TEMPORARY,
        "the first is as it was"
    );
}

/// Answers each first probe `403` once all `n` are in flight at once, and
/// the login page at once; counts requests.
struct Gate {
    barrier: tokio::sync::Barrier,
    seen: AtomicUsize,
    /// Never answers.
    silent: bool,
}

impl GuardedHttp for Gate {
    fn send<'a>(
        &'a self,
        req: ProbeRequest<'a>,
    ) -> BoxFuture<'a, Result<ProbeResponse, AdapterError>> {
        Box::pin(async move {
            self.seen.fetch_add(1, Ordering::SeqCst);
            if self.silent {
                std::future::pending::<()>().await;
            }
            if req.path.as_str() == "/" {
                return ProbeResponse::new(200, LOGIN_PAGE.as_bytes().to_vec(), &req.limits);
            }
            self.barrier.wait().await;
            ProbeResponse::new(403, b"Forbidden".to_vec(), &req.limits)
        })
    }
}

fn gate(silent: bool) -> Arc<Gate> {
    let cat = lodestar_companions::builtin().unwrap();
    let n = lodestar_companions::detect::auto_probes(cat, Runtime::Native).len();
    assert!(n > 1);
    Arc::new(Gate {
        barrier: tokio::sync::Barrier::new(n),
        seen: AtomicUsize::new(0),
        silent,
    })
}

/// Every probe is in flight at once: each answers only when all have been
/// sent, so probes run one after another would end at the cap with
/// nothing found. Each companion is listed once, at its first target.
#[tokio::test]
async fn detection_runs_its_probes_at_once() {
    let http = gate(false);
    let f = fixture_with(http.clone());
    let detected = f.guided.detect().await.unwrap();
    assert!(detected.starting.is_empty());
    let found = detected.found;
    let qbt: Vec<_> = found.iter().filter(|d| d.id == "qbittorrent").collect();
    assert_eq!(qbt.len(), 1, "{found:?}");
    assert_eq!(qbt[0].target, CompanionTarget::Loopback { port: 8080 });
    assert!(found.iter().all(|d| d.id != "prowlarr"), "{found:?}");
    // Nothing is written by detection.
    assert!(texts(&f.store).unwrap().is_empty());
}

/// Says every target is a companion Lodestar runs that is still starting.
struct Starting;

impl GuardedHttp for Starting {
    fn send<'a>(
        &'a self,
        _: ProbeRequest<'a>,
    ) -> BoxFuture<'a, Result<ProbeResponse, AdapterError>> {
        Box::pin(async { Err(AdapterError::Starting) })
    }
}

/// X-companion-starting-steps: a companion still starting is listed as
/// starting, once each in probe order, and not as found; anything else
/// that failed is still "not here".
#[tokio::test]
async fn detection_lists_what_is_still_starting() {
    let f = fixture_with(Arc::new(Starting));
    let got = f.guided.detect().await.unwrap();
    assert!(got.found.is_empty(), "{got:?}");
    assert!(got.starting.iter().any(|id| id == "qbittorrent"), "{got:?}");
    let mut once = got.starting.clone();
    once.dedup();
    assert_eq!(once, got.starting);
    // Unreachable everywhere: nothing found, nothing starting.
    let f = fixture_with(Arc::new(Unreachable));
    let got = f.guided.detect().await.unwrap();
    assert!(got.found.is_empty() && got.starting.is_empty(), "{got:?}");
}

/// Finds nothing anywhere.
struct Unreachable;

impl GuardedHttp for Unreachable {
    fn send<'a>(
        &'a self,
        _: ProbeRequest<'a>,
    ) -> BoxFuture<'a, Result<ProbeResponse, AdapterError>> {
        Box::pin(async { Err(AdapterError::Unreachable) })
    }
}

/// Detection ends at its cap with what it has, and a second one while it
/// runs is `busy`.
#[tokio::test]
async fn detection_is_capped_and_one_at_a_time() {
    let http = gate(true);
    let mut f = fixture_with(http.clone());
    Arc::get_mut(&mut f.guided).unwrap().detect_cap = Duration::from_millis(200);
    let started = std::time::Instant::now();
    let none = f.guided.detect().await.unwrap();
    assert!(
        none.found.is_empty() && none.starting.is_empty(),
        "{none:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));

    Arc::get_mut(&mut f.guided).unwrap().detect_cap = Duration::from_secs(600);
    let g = f.guided.clone();
    let first = tokio::spawn(async move { g.detect().await });
    let before = http.seen.load(Ordering::SeqCst);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while http.seen.load(Ordering::SeqCst) == before {
        assert!(
            std::time::Instant::now() < deadline,
            "the first detection started"
        );
        tokio::task::yield_now().await;
    }
    assert_eq!(refused(f.guided.detect().await.unwrap_err()), "busy");
    first.abort();
}

/// One guided change at a time: while one runs, every other is `busy`
/// and touches nothing.
#[tokio::test]
async fn guided_changes_run_one_at_a_time() {
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    let _held = g.changing.try_lock().unwrap();
    let t = CompanionTarget::Loopback { port: 8080 };
    for e in [
        g.set_target(id(), t).await.unwrap_err(),
        g.paste(id(), TEMPORARY.into()).await.unwrap_err(),
        g.plan(id(), None).await.unwrap_err(),
        g.confirm(id(), vec!["webui.password".into()])
            .await
            .unwrap_err(),
        g.forget(id()).await.unwrap_err(),
    ] {
        assert_eq!(refused(e), "busy");
    }
    assert!(texts(&f.store).unwrap().is_empty());
}

/// #679's review, Important 1: a native install and the guided steps take
/// one lock. While a guided step runs, an install is `busy` before it
/// checks or downloads anything; while an install runs (its checks,
/// hand-over and undo), every guided step is `busy` and writes nothing.
/// So neither writes the managed entry while the other is deciding.
#[tokio::test]
async fn a_native_install_and_the_guided_steps_exclude_each_other() {
    use lodestar_api::companions::CompanionsApi;
    let f = fixture();
    let g = &f.guided;
    let install = || {
        f.service.install(
            "qbittorrent".into(),
            "5.1.2".into(),
            "ab".repeat(32),
            None,
            true,
        )
    };
    let guided_step = g.changing.clone().try_lock_owned().unwrap();
    assert_eq!(install().await, Err(CompanionsError::Refused("busy")));
    // Prowlarr's hands over too (CMP-05), so it waits as well; one that
    // hands nothing over isn't held up by a guided step (#679 follow-up's
    // self-review I1).
    let other = |id: &str| {
        f.service
            .install(id.into(), "1.0.0".into(), "ab".repeat(32), None, true)
    };
    assert_eq!(
        other("prowlarr").await,
        Err(CompanionsError::Refused("busy"))
    );
    assert_eq!(
        other("flaresolverr").await,
        Err(CompanionsError::Refused("awaiting_pin"))
    );
    drop(guided_step);
    // Free again: it goes on to the manager, which offers another version.
    assert_eq!(other("prowlarr").await, Err(CompanionsError::Mismatch));
    let installing = f.service.changes().try_lock_owned().unwrap();
    let id = || "qbittorrent".to_owned();
    let t = CompanionTarget::Loopback { port: 8080 };
    for e in [
        g.set_target(id(), t).await.unwrap_err(),
        g.paste(id(), TEMPORARY.into()).await.unwrap_err(),
        g.plan(id(), None).await.unwrap_err(),
        g.confirm(id(), vec!["webui.password".into()])
            .await
            .unwrap_err(),
        g.forget(id()).await.unwrap_err(),
    ] {
        assert_eq!(refused(e), "busy");
    }
    assert!(texts(&f.store).unwrap().is_empty());
    assert!(f.sink.0.lock().unwrap().is_empty());
    drop(installing);
}

/// #679 follow-up's self-review B1: the lock is held by the install's own
/// task, so a request dropped mid-install (a closed tab) doesn't let a
/// guided step in while the install, its hand-over or its undo still runs.
/// The install is parked, once it holds the lock, until the test lets it
/// go: a condition, not a sleep.
#[tokio::test]
async fn a_dropped_install_request_keeps_the_guided_steps_out() {
    use lodestar_api::companions::CompanionsApi;
    let park = Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
    let f = fixture_parked(park.clone());
    let g = &f.guided;
    let service = f.service.clone();
    // Prowlarr's hands over too, and takes no downloads folder: only a
    // Linux path is one, and this runs on Windows too.
    let request = tokio::spawn(async move {
        service
            .install(
                "prowlarr".into(),
                "1.0.0".into(),
                "ab".repeat(32),
                None,
                true,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), park.0.notified())
        .await
        .expect("the install never took the lock");
    // The request goes; the install it started doesn't.
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    let t = CompanionTarget::Loopback { port: 8080 };
    let e = g.set_target("qbittorrent".into(), t).await.unwrap_err();
    assert_eq!(refused(e), "busy");
    // Once it ends, the lock is free again.
    park.1.notify_one();
    let free = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(held) = g.changing.clone().try_lock_owned() {
                return held;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(free.is_ok(), "the install never let the lock go");
}

/// #679 follow-up's self-review B2: a guided confirmation clears what a
/// crashed native install left pending, so the next start's release never
/// takes out the entry you added since.
#[tokio::test]
async fn a_guided_confirmation_clears_a_pending_release() {
    let (addr, _q) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    let marker = f.dir.path().join("companions/.handed-over-qbittorrent");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, b"").unwrap();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    let plan = g.plan(id(), None).await.unwrap();
    g.confirm(id(), plan).await.unwrap();
    assert!(!marker.exists(), "the marker would release your entry");
}

/// #692's review, Important 1: a confirmation whose request is dropped
/// while its hand-over is still saving keeps the lock until that save and
/// its record land, so a native install can't pass its check in between.
#[tokio::test]
async fn a_dropped_confirmation_keeps_the_lock_until_its_save_lands() {
    use lodestar_api::companions::CompanionsApi;
    let (addr, _q) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let g = f.guided.clone();
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    let plan = g.plan(id(), None).await.unwrap();
    let park = Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
    *f.sink.2.lock().unwrap() = Some(park.clone());
    let request = tokio::spawn(async move { g.confirm(id(), plan).await });
    tokio::time::timeout(Duration::from_secs(10), park.0.notified())
        .await
        .expect("the hand-over never began");
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    let install = || {
        f.service.install(
            "qbittorrent".into(),
            "5.1.2".into(),
            "ab".repeat(32),
            None,
            true,
        )
    };
    assert_eq!(install().await, Err(CompanionsError::Refused("busy")));
    park.1.notify_one();
    let origin = guided::origin_key(&qbt());
    let landed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(held) = f.service.changes().try_lock_owned() {
                return held;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(landed.is_ok(), "the confirmation never let the lock go");
    assert_eq!(f.row(&origin).as_deref(), Some("confirmed"));
    // And the watch says so, though nobody waited for the answer.
    assert_eq!(f.added.borrow().confirmed.len(), 1);
    drop(landed);
    // Its entry is there now, so a native install is refused.
    assert_eq!(
        install().await,
        Err(CompanionsError::Refused("already_added"))
    );
}

/// A paste, a new address and a forget keep the lock until their writes
/// are done, even when the request is dropped part way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_step_keeps_the_lock_until_its_writes_land() {
    let (addr, _q) = qbittorrent(TEMPORARY).await;
    let (second, _other) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let id = || "qbittorrent".to_owned();
    f.guided.set_target(id(), url(addr)).await.unwrap();
    for step in ["paste", "address", "forget"] {
        let (here, reached) = std::sync::mpsc::channel();
        let (go_on, told) = std::sync::mpsc::channel();
        *f.guided.parked.lock().unwrap() = Some((here, told));
        let g = f.guided.clone();
        let request = tokio::spawn(async move {
            match step {
                "paste" => g.paste(id(), TEMPORARY.into()).await,
                "address" => g.set_target(id(), url(second)).await.map(drop),
                _ => g.forget(id()).await.map(drop),
            }
        });
        tokio::task::spawn_blocking(move || reached.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
            .expect("the write never began");
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        let other = f.guided.paste(id(), "another-password".into()).await;
        assert_eq!(refused(other.unwrap_err()), "busy", "{step}");
        go_on.send(()).unwrap();
        let free = tokio::time::timeout(Duration::from_secs(10), f.guided.changing.lock());
        drop(free.await.expect("the lock was never let go"));
        // The rows are the whole step's.
        let pasted = step == "paste";
        assert_eq!(f.credential().is_some(), pasted, "{step}");
        assert_eq!(f.provenance().is_some(), pasted, "{step}");
        assert_eq!(
            f.row(&guided::pasted_for_key(&qbt())).is_some(),
            pasted,
            "{step}"
        );
        let target = f.row(&guided::target_key(&qbt()));
        assert_eq!(target.is_some(), step != "forget", "{step}");
        // The watch has the row's address, though nobody waited for the step.
        let list = f.added.borrow().unconfirmed.clone();
        let watched: Vec<_> = list
            .iter()
            .map(|(_, t)| StoredTarget::of(t).to_row())
            .collect();
        let row: Vec<_> = target.into_iter().collect();
        assert_eq!(watched, row, "{step}");
    }
}

/// A confirmation keeps the lock until each of its writes is done, even
/// when the request is dropped part way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_confirmation_keeps_the_lock_until_its_writes_land() {
    let id = || "qbittorrent".to_owned();
    for restoring in [false, true] {
        let (addr, q) = qbittorrent(TEMPORARY).await;
        let f = fixture();
        f.guided.set_target(id(), url(addr)).await.unwrap();
        f.guided.paste(id(), TEMPORARY.into()).await.unwrap();
        let plan = f.guided.plan(id(), None).await.unwrap();
        let hold = || {
            let (here, reached) = std::sync::mpsc::channel();
            let (go_on, told) = std::sync::mpsc::channel();
            *f.guided.parked.lock().unwrap() = Some((here, told));
            (reached, go_on)
        };
        let began = |reached: std::sync::mpsc::Receiver<()>| async move {
            tokio::task::spawn_blocking(move || reached.recv_timeout(Duration::from_secs(10)))
                .await
                .unwrap()
                .expect("the write never began");
        };
        q.lock().unwrap().banned = restoring;
        let (reached, mut go_on) = hold();
        let g = f.guided.clone();
        let request = tokio::spawn(async move { g.confirm(id(), plan).await.map(drop) });
        began(reached).await;
        if restoring {
            let (reached, next) = hold();
            go_on.send(()).unwrap();
            began(reached).await;
            go_on = next;
        }
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        let other = f.guided.paste(id(), "another-password".into()).await;
        assert_eq!(refused(other.unwrap_err()), "busy", "{restoring}");
        go_on.send(()).unwrap();
        let free = tokio::time::timeout(Duration::from_secs(10), f.guided.changing.lock());
        drop(free.await.expect("the lock was never let go"));
        let want = if restoring { "pasted" } else { "generated" };
        assert_eq!(f.provenance().as_deref(), Some(want));
        assert_eq!(f.credential().as_deref() == Some(TEMPORARY), restoring);
    }
}

/// A paste clears the address the last one was for before it changes the
/// password: one that stops part way leaves a password that isn't used.
#[tokio::test]
async fn a_paste_that_stops_part_way_leaves_no_address() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let id = || "qbittorrent".to_owned();
    f.guided.set_target(id(), url(addr)).await.unwrap();
    f.guided.paste(id(), TEMPORARY.into()).await.unwrap();
    let sql = |sql: &str| {
        let s = f.store.lock().unwrap();
        s.connection().execute_batch(sql).unwrap();
    };
    sql(&format!(
        "CREATE TEMP TRIGGER refuse BEFORE INSERT ON main.settings
         WHEN NEW.key = '{}' BEGIN SELECT RAISE(ABORT, 'refused'); END",
        key().row_key()
    ));
    assert!(f.guided.paste(id(), "another".into()).await.is_err());
    sql("DROP TRIGGER refuse");
    assert_eq!(f.credential().as_deref(), Some(TEMPORARY));
    assert_eq!(f.row(&guided::pasted_for_key(&qbt())), None);
    f.a_minute_passes();
    let plan = f.guided.plan(id(), None).await;
    assert_eq!(refused(plan.unwrap_err()), "no_temporary_password");
    assert_eq!(q.lock().unwrap().logins, 0);
}

/// Once the apply has started the generated password stays, marked
/// generated, whatever fails after; nothing is recorded or handed over
/// (#653's review, B1). A paste is refused then, so the password that may
/// already be qBittorrent's is never dropped, and a retry signs in with
/// it and finishes. If qBittorrent never took it, the retry is refused,
/// and forget says the credential was a generated one.
#[tokio::test]
async fn a_failed_hand_over_is_retried_with_the_generated_password() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();

    // The hand-over fails after qBittorrent took the new password.
    let plan = g.plan(id(), None).await.unwrap();
    f.sink.1.store(true, Ordering::SeqCst);
    assert!(g.confirm(id(), plan).await.is_err());
    let generated = f.credential().unwrap();
    assert_ne!(generated, TEMPORARY);
    assert_eq!(
        q.lock().unwrap().password,
        generated,
        "applied before the hand-over"
    );
    assert_eq!(f.provenance().as_deref(), Some("generated"));
    assert_eq!(f.row(&guided::origin_key(&qbt())), None);
    assert!(f.added.borrow().confirmed.is_empty());

    // Pasting the temporary password again would drop the only copy of the
    // live one: refused.
    assert_eq!(
        refused(g.paste(id(), TEMPORARY.into()).await.unwrap_err()),
        "generated_pending"
    );
    assert_eq!(f.credential(), Some(generated.clone()));
    // Nor may its address move: the retry signs in with the live password
    // (#653's review, B2).
    let (elsewhere, other) = qbittorrent(TEMPORARY).await;
    assert_eq!(
        refused(g.set_target(id(), url(elsewhere)).await.unwrap_err()),
        "generated_pending"
    );
    assert_eq!(
        f.row(&guided::applied_key(&qbt())),
        Some(format!(r#"{{"kind":"url","url":"http://{addr}"}}"#))
    );
    // Even a target row changed behind the endpoints is refused before any
    // sign-in there.
    let key = guided::target_key(&qbt());
    let moved = StoredTarget::Url {
        url: format!("http://{elsewhere}"),
    }
    .to_row();
    let saved = f.row(&key).unwrap();
    f.store
        .lock()
        .unwrap()
        .set_settings_text(&[(&key, &moved)])
        .unwrap();
    f.a_minute_passes();
    assert_eq!(
        refused(g.plan(id(), None).await.unwrap_err()),
        "target_changed"
    );
    *f.guided.planned.lock().unwrap() = Some(vec![]);
    assert_eq!(
        refused(g.confirm(id(), vec![]).await.unwrap_err()),
        "target_changed"
    );
    assert_eq!(
        other.lock().unwrap().logins,
        0,
        "the other address got nothing"
    );
    f.store
        .lock()
        .unwrap()
        .set_settings_text(&[(&key, &saved)])
        .unwrap();

    // The retry signs in with the generated password and finishes.
    f.sink.1.store(false, Ordering::SeqCst);
    f.a_minute_passes();
    let failed = q.lock().unwrap().failed;
    let plan = g.plan(id(), None).await.unwrap();
    g.confirm(id(), plan).await.unwrap();
    assert_eq!(q.lock().unwrap().failed, failed, "no refused sign-in");
    assert_eq!(q.lock().unwrap().password, generated);
    assert_eq!(f.credential(), Some(generated.clone()));
    assert_eq!(
        f.row(&guided::origin_key(&qbt())).as_deref(),
        Some("confirmed")
    );
    let handed = f.sink.0.lock().unwrap().clone();
    assert_eq!(handed.len(), 1);
    assert_eq!(
        (handed[0].2.as_str(), handed[0].3.as_str()),
        ("admin", generated.as_str())
    );
    assert_eq!(f.added.borrow().confirmed.len(), 1);
}

/// An apply qBittorrent refuses before it takes the new password: the
/// retry's sign-in is refused, paste stays refused, and forget answers
/// that the deleted credential was a generated one; adding it again then
/// works.
#[tokio::test]
async fn a_refused_apply_can_be_forgotten_and_added_again() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    q.lock().unwrap().refuse_writes = true;
    let plan = g.plan(id(), None).await.unwrap();
    assert!(g.confirm(id(), plan).await.is_err());
    assert_eq!(
        q.lock().unwrap().password,
        TEMPORARY,
        "qBittorrent refused it"
    );
    assert_eq!(f.provenance().as_deref(), Some("generated"));
    assert_eq!(
        refused(g.paste(id(), TEMPORARY.into()).await.unwrap_err()),
        "generated_pending"
    );
    f.a_minute_passes();
    assert_eq!(
        refused(g.plan(id(), None).await.unwrap_err()),
        "companion_unauthorized"
    );

    let gone = g.forget(id()).await.unwrap();
    assert!(gone.credential_in_use);
    assert!(texts(&f.store).unwrap().is_empty());
    q.lock().unwrap().refuse_writes = false;
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    f.a_minute_passes();
    let plan = g.plan(id(), None).await.unwrap();
    g.confirm(id(), plan).await.unwrap();
    assert_eq!(q.lock().unwrap().password, f.credential().unwrap());
}

/// A wrong temporary password costs one refused sign-in per plan, and
/// after three in a row plans stop asking qBittorrent, before its ban at
/// five; forget resets the count (#653's review, L2).
#[tokio::test]
async fn wrong_passwords_stop_before_qbittorrents_ban() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    for n in 1..=super::SIGN_IN_CAP {
        g.paste(id(), "not the password".into()).await.unwrap();
        f.a_minute_passes();
        assert_eq!(
            refused(g.plan(id(), None).await.unwrap_err()),
            "companion_unauthorized"
        );
        assert_eq!(
            q.lock().unwrap().failed as u32,
            n,
            "one refused sign-in a plan"
        );
    }
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    f.a_minute_passes();
    let logins = q.lock().unwrap().logins;
    assert_eq!(
        refused(g.plan(id(), None).await.unwrap_err()),
        "sign_in_refused"
    );
    assert_eq!(q.lock().unwrap().logins, logins, "qBittorrent wasn't asked");

    g.forget(id()).await.unwrap();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    f.a_minute_passes();
    assert_eq!(g.plan(id(), None).await.unwrap(), ["webui.password"]);
}

/// While Lodestar installs qBittorrent itself, no guided step races it
/// (#653's review, L1).
#[tokio::test]
async fn a_guided_step_waits_for_an_install_under_way() {
    let f = fixture();
    let home = f.dir.path().join("companions/qbittorrent");
    std::fs::create_dir_all(&home).unwrap();
    lodestar_companions::state::save(
        &home,
        &lodestar_companions::state::Record {
            installed: None,
            op: Some(lodestar_companions::state::Op {
                kind: lodestar_companions::state::OpKind::Install,
                version: Some(Version::parse("5.1.2").unwrap()),
                step: lodestar_companions::state::Step::Begun,
            }),
        },
    )
    .unwrap();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    let t = CompanionTarget::Loopback { port: 8080 };
    for e in [
        g.set_target(id(), t).await.unwrap_err(),
        g.paste(id(), TEMPORARY.into()).await.unwrap_err(),
        g.plan(id(), None).await.unwrap_err(),
        g.confirm(id(), vec![]).await.unwrap_err(),
        g.forget(id()).await.unwrap_err(),
    ] {
        assert_eq!(refused(e), "busy");
    }
    assert!(texts(&f.store).unwrap().is_empty());
}

/// Each confirmation path checks its re-plan against what you confirmed,
/// not only against the last plan shown: a qBittorrent that changed
/// between the two is refused, and nothing is applied (#653's review,
/// L5). The last plan is set by hand here, as a qBittorrent that changed
/// in between would leave it.
#[tokio::test]
async fn a_replan_that_differs_from_the_confirmation_is_refused() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let f = fixture();
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();

    // The first confirmation: its re-plan is `webui.password`.
    let other = vec!["downloads.save_path".to_owned()];
    *g.planned.lock().unwrap() = Some(other.clone());
    assert_eq!(
        refused(g.confirm(id(), other.clone()).await.unwrap_err()),
        "confirmation_mismatch"
    );
    assert_eq!(f.provenance().as_deref(), Some("pasted"), "restored");
    assert_eq!(f.credential().as_deref(), Some(TEMPORARY));
    assert_eq!(f.row(&guided::applied_key(&qbt())), None);
    assert_eq!(q.lock().unwrap().password, TEMPORARY);

    // A retry: its re-plan is empty.
    let plan = g.plan(id(), None).await.unwrap();
    f.sink.1.store(true, Ordering::SeqCst);
    assert!(g.confirm(id(), plan).await.is_err());
    f.sink.1.store(false, Ordering::SeqCst);
    let pw = vec!["webui.password".to_owned()];
    *g.planned.lock().unwrap() = Some(pw.clone());
    assert_eq!(
        refused(g.confirm(id(), pw).await.unwrap_err()),
        "confirmation_mismatch"
    );
    assert_eq!(f.row(&guided::origin_key(&qbt())), None);
    assert!(f.sink.0.lock().unwrap().is_empty());
}

// ─── Who listens on the companion's port ───────────────────────────────

/// Lodestar's own account, as the listener tests tell it.
const OWN: u32 = 1000;

/// A fixture whose client is told every listener runs under the uid in
/// `uid` (`None`: can't be read), with approvals shared as serve does.
fn fixture_told(uid: Arc<Mutex<Option<u32>>>) -> Fixture {
    fixture_listening(move || Holder {
        bound: "0.0.0.0".parse().unwrap(),
        account: uid.lock().unwrap().map(Account::Uid),
        program: None,
        kin: lodestar_companions::loopback::Kin::Apart,
    })
}

/// A fixture whose client is told one listener, as `holder` gives it.
fn fixture_listening(holder: impl Fn() -> Holder + Send + Sync + 'static) -> Fixture {
    let approved = Arc::new(Approved::new());
    let http = CompanionHttp::new()
        .unwrap()
        .with_approved(approved.clone())
        .with_listening(move |_| {
            Some(Listening {
                own: Account::Uid(OWN),
                holders: vec![holder()],
                console: Some(1),
            })
        });
    fixture_sharing(Arc::new(own_peers(http)), approved)
}

/// A program path counts only where qBittorrent is installed under Program
/// Files on this machine. Where it isn't (here), the listener can't be
/// told, and nothing is offered to approve.
#[tokio::test]
async fn a_program_not_installed_under_program_files_cant_be_approved() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let path = r"C:\Program Files\qBittorrent\qbittorrent.exe";
    let f = fixture_listening(move || Holder {
        bound: "0.0.0.0".parse().unwrap(),
        account: None,
        program: Some(lodestar_companions::loopback::Program {
            path: path.to_owned(),
            pid: 40,
            created: 7,
            session: 1,
        }),
        kin: lodestar_companions::loopback::Kin::Apart,
    });
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    let unverified = GuidedError::Listener {
        code: "listener_unverified",
        listener: None,
    };
    assert_eq!(g.plan(id(), None).await.unwrap_err(), unverified);
    assert_eq!(
        g.plan(id(), Some(format!("40:7:1:{path}")))
            .await
            .unwrap_err(),
        unverified
    );
    assert_eq!(q.lock().unwrap().logins, 0);
    assert_eq!(f.row(&guided::listener_key(&qbt())), None);
}

fn other(id: &str) -> GuidedError {
    GuidedError::Listener {
        code: "listener_untrusted",
        listener: Some(Box::new(CompanionListener {
            port: 0,
            kind: "account".into(),
            id: id.into(),
            name: None,
            pid: None,
            started: None,
            session: None,
        })),
    }
}

/// The refusal with its port and name set aside, which depend on the test
/// server's port and the host's accounts.
fn listener_refusal(e: GuidedError) -> GuidedError {
    match e {
        GuidedError::Listener {
            code,
            listener: Some(l),
        } => GuidedError::Listener {
            code,
            listener: Some(Box::new(CompanionListener {
                port: 0,
                name: None,
                ..*l
            })),
        },
        other => other,
    }
}

/// A listener under another account is named and nothing is sent to it;
/// its id sent back approves it, for that port, stored, and the flow
/// goes on. An echo that doesn't match approves nothing. A listener that
/// changes account after its approval is refused at the confirmation,
/// with nothing sent; forget takes the approval back.
#[tokio::test]
async fn a_listener_under_another_account_needs_its_approval() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let uid = Arc::new(Mutex::new(Some(1001)));
    let f = fixture_told(uid.clone());
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    // Detection's bare probes go to any listener.
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();

    let e = g.plan(id(), None).await.unwrap_err();
    match &e {
        GuidedError::Listener {
            listener: Some(l), ..
        } => assert_eq!(l.port, addr.port()),
        other => panic!("{other:?}"),
    }
    assert_eq!(listener_refusal(e), other("1001"));
    // Another id approves nothing.
    assert_eq!(
        listener_refusal(g.plan(id(), Some("1002".into())).await.unwrap_err()),
        other("1001")
    );
    assert_eq!(q.lock().unwrap().logins, 0, "nothing reached it");
    assert_eq!(f.row(&guided::listener_key(&qbt())), None);
    assert_eq!(f.guided.approved.get(addr.port()), None);

    // Its own id approves it, and the plan is made.
    let plan = g.plan(id(), Some("1001".into())).await.unwrap();
    assert_eq!(plan, ["webui.password"]);
    assert_eq!(
        f.row(&guided::listener_key(&qbt())).as_deref(),
        Some(format!(r#"{{"port":{},"kind":"account","id":"1001"}}"#, addr.port()).as_str())
    );
    assert_eq!(
        f.guided.approved.get(addr.port()),
        Some(Listener::Account(Account::Uid(1001)))
    );
    let logins = q.lock().unwrap().logins;
    assert!(logins > 0);

    // The listener's account changes: the confirmation is refused, and
    // nothing reaches it.
    *uid.lock().unwrap() = Some(1002);
    assert_eq!(
        listener_refusal(g.confirm(id(), plan.clone()).await.unwrap_err()),
        other("1002")
    );
    assert_eq!(q.lock().unwrap().logins, logins);
    assert_eq!(q.lock().unwrap().password, TEMPORARY);

    g.forget(id()).await.unwrap();
    assert_eq!(f.row(&guided::listener_key(&qbt())), None);
    assert_eq!(f.guided.approved.get(addr.port()), None);
}

/// Lodestar's own account needs no approval, and nothing is stored.
#[tokio::test]
async fn a_listener_under_lodestars_account_needs_no_approval() {
    let (addr, _q) = qbittorrent(TEMPORARY).await;
    let f = fixture_told(Arc::new(Mutex::new(Some(OWN))));
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    let plan = g.plan(id(), None).await.unwrap();
    g.confirm(id(), plan).await.unwrap();
    assert_eq!(f.row(&guided::listener_key(&qbt())), None);
}

/// A listener whose account can't be read is refused with nothing to
/// approve, whatever id is sent, and nothing reaches it.
#[tokio::test]
async fn a_listener_that_cant_be_told_is_refused() {
    let (addr, q) = qbittorrent(TEMPORARY).await;
    let f = fixture_told(Arc::new(Mutex::new(None)));
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    let unverified = GuidedError::Listener {
        code: "listener_unverified",
        listener: None,
    };
    assert_eq!(g.plan(id(), None).await.unwrap_err(), unverified);
    assert_eq!(
        g.plan(id(), Some("1001".into())).await.unwrap_err(),
        unverified
    );
    assert_eq!(q.lock().unwrap().logins, 0);
    assert_eq!(f.row(&guided::listener_key(&qbt())), None);
}

/// A new address takes back the approval given at the old one.
#[tokio::test]
async fn a_new_address_takes_back_the_approval() {
    let (addr, _q) = qbittorrent(TEMPORARY).await;
    let f = fixture_told(Arc::new(Mutex::new(Some(1001))));
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    g.plan(id(), Some("1001".into())).await.unwrap();
    assert!(f.guided.approved.get(addr.port()).is_some());
    g.set_target(id(), url(addr)).await.unwrap();
    assert_eq!(f.row(&guided::listener_key(&qbt())), None);
    assert_eq!(f.guided.approved.get(addr.port()), None);
}

/// At serve, an account approval stored for a companion reads back into
/// the shared approvals only for the loopback port of that companion's
/// stored target. A row that doesn't read as one, a port that isn't the
/// target's, a companion with no target, and an approval by program (which
/// holds for one run) set nothing.
#[test]
fn stored_approvals_are_read_back_at_start() {
    let f = fixture();
    let set = |rows: &[(&str, &str)]| {
        f.store.lock().unwrap().set_settings_text(rows).unwrap();
    };
    let load = || {
        let approved = Approved::new();
        super::load_approved(&f.store, f.service.catalogue(), Runtime::Native, &approved);
        approved
    };
    let q = guided::listener_key(&qbt());
    let t = guided::target_key(&qbt());
    let p = guided::listener_key(&CompanionId::parse("prowlarr").unwrap());
    let account = r#"{"port":8080,"kind":"account","id":"1001"}"#;
    set(&[
        (q.as_str(), account),
        (p.as_str(), r#"{"port":9696,"kind":"account","id":"1001"}"#),
    ]);
    // No target stored for either.
    let none = load();
    assert_eq!((none.get(8080), none.get(9696)), (None, None));
    set(&[(
        t.as_str(),
        r#"{"kind":"url","url":"http://localhost:8080"}"#,
    )]);
    assert_eq!(
        load().get(8080),
        Some(Listener::Account(Account::Uid(1001)))
    );
    assert_eq!(load().get(9696), None);
    // The target on another port: the approval isn't for it.
    set(&[(
        t.as_str(),
        r#"{"kind":"url","url":"http://localhost:8081"}"#,
    )]);
    let moved = load();
    assert_eq!((moved.get(8080), moved.get(8081)), (None, None));
    // A program's run, or a row that doesn't read.
    set(&[(
        t.as_str(),
        r#"{"kind":"url","url":"http://localhost:8080"}"#,
    )]);
    for row in [
        r#"{"port":8080,"kind":"program","id":"40:7:1:C:\\Program Files\\qBittorrent\\qbittorrent.exe"}"#,
        r#"{"port":8080,"kind":"pid","id":"40"}"#,
    ] {
        set(&[(q.as_str(), row)]);
        assert_eq!(load().get(8080), None, "{row}");
    }
}

/// An integrations approval row, as the settings screen keeps it.
fn kept_row(f: &Fixture, port: u16) -> Option<String> {
    f.store
        .lock()
        .unwrap()
        .setting_text(&crate::settings::listeners::row_key(port))
        .unwrap()
}

/// A registry over `f`'s store, with a download client saved at `port`.
fn registry_saving(f: &Fixture, port: u16) -> Arc<crate::settings::Registry> {
    use lodestar_api::settings::SettingsApi;
    let config = crate::config::Config::load(None, |_| None).unwrap();
    let r = crate::settings::Registry::load(&config, f.store.clone()).unwrap();
    let serde_json::Value::Object(saved) = serde_json::json!({
        "clients": [{ "id": "home", "name": "Home", "kind": "qbittorrent", "url": format!("http://127.0.0.1:{port}/") }],
        "default_client": "home",
    }) else {
        unreachable!()
    };
    r.patch(
        "integrations",
        lodestar_api::dto::settings::SettingsPatch(saved),
    )
    .unwrap();
    Arc::new(r)
}

/// Keeps an integrations approval by `uid` for `port`.
fn keep(f: &Fixture, port: u16, uid: u32) {
    let row = guided::StoredListener::of(port, &Listener::Account(Account::Uid(uid))).to_row();
    f.store
        .lock()
        .unwrap()
        .set_settings_text(&[(
            crate::settings::listeners::row_key(port).as_str(),
            row.as_str(),
        )])
        .unwrap();
}

/// At serve, the approvals come back in order: the guided path's first,
/// then the ones kept for integrations' ports. A port both name keeps the
/// guided path's approval, and the integrations row for it is removed.
#[tokio::test]
async fn at_serve_the_guided_approval_for_a_port_comes_back_first() {
    use lodestar_api::settings::SettingsApi;
    let f = fixture();
    let r = registry_saving(&f, 8080);
    keep(&f, 8080, 1001);
    f.store
        .lock()
        .unwrap()
        .set_settings_text(&[
            (
                guided::target_key(&qbt()).as_str(),
                r#"{"kind":"url","url":"http://localhost:8080"}"#,
            ),
            (
                guided::listener_key(&qbt()).as_str(),
                r#"{"port":8080,"kind":"account","id":"1002"}"#,
            ),
        ])
        .unwrap();
    let approved = Arc::new(Approved::new());
    super::read_back(
        f.store.clone(),
        f.service.catalogue(),
        Runtime::Native,
        approved.clone(),
        &r,
    )
    .await;
    assert_eq!(
        approved.get(8080),
        Some(Listener::Account(Account::Uid(1002)))
    );
    assert!(r.listener_approvals().is_empty());
    assert_eq!(kept_row(&f, 8080), None);
    assert!(f.row(&guided::listener_key(&qbt())).is_some());
}

/// The guided path approving a port, and then taking its approval back,
/// removes what's kept for an integration on that port in its own write
/// each time, and nothing comes back at the next start.
#[tokio::test]
async fn a_guided_approval_and_its_take_back_leave_no_other_for_the_port() {
    let (addr, _q) = qbittorrent(TEMPORARY).await;
    let port = addr.port();
    let mut f = fixture_told(Arc::new(Mutex::new(Some(1001))));
    // What's put in force is recorded, and set, with no row touched.
    let told = Arc::new(Mutex::new(Vec::new()));
    let (seen, approved) = (told.clone(), f.guided.approved.clone());
    f.guided = Arc::new(Arc::try_unwrap(f.guided).unwrap().in_force(Arc::new(
        move |p, next: Option<Listener>| {
            seen.lock().unwrap().push((p, next.clone()));
            match next {
                Some(l) => approved.set(p, l),
                None => approved.clear(p),
            }
        },
    )));
    keep(&f, port, 1003);
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    g.plan(id(), Some("1001".into())).await.unwrap();
    assert_eq!(kept_row(&f, port), None);
    let approval = Listener::Account(Account::Uid(1001));
    assert_eq!(*told.lock().unwrap(), [(port, Some(approval.clone()))]);

    // An approval for an integration on the port, made after it.
    keep(&f, port, 1003);
    g.approved.set(port, Listener::Account(Account::Uid(1003)));
    g.forget(id()).await.unwrap();
    assert_eq!(kept_row(&f, port), None);
    assert_eq!(f.row(&guided::listener_key(&qbt())), None);
    assert_eq!(g.approved.get(port), None);
    assert_eq!(
        *told.lock().unwrap(),
        [(port, Some(approval)), (port, None)]
    );

    // The next start.
    let fresh = Arc::new(Approved::new());
    super::load_approved(&f.store, f.service.catalogue(), Runtime::Native, &fresh);
    crate::settings::listeners::Listeners::new(fresh.clone(), f.store.clone()).restore(&[port]);
    assert_eq!(fresh.get(port), None);
}

/// As serve builds the guided endpoints, a guided approval for a port an
/// integration's approval holds takes its place: the listing has nothing
/// for the port, there's nothing to remove, and the next start brings back
/// the guided one alone.
#[tokio::test]
async fn as_served_a_guided_approval_takes_the_place_of_an_integrations_one() {
    use lodestar_api::settings::SettingsApi;
    let (addr, _q) = qbittorrent(TEMPORARY).await;
    let port = addr.port();
    let mut f = fixture_told(Arc::new(Mutex::new(Some(1002))));
    let r = registry_saving(&f, port);
    keep(&f, port, 1001);
    let approved = f.guided.approved.clone();
    r.attach_listeners(approved.clone());
    assert_eq!(r.listener_approvals().len(), 1);
    let (tx, _added) = channel::channel(Listed::default());
    let http = f.guided.http.clone();
    f.guided = Arc::new(super::guided_for(
        f.service.clone(),
        f.store.clone(),
        Runtime::Native,
        http,
        f.sink.clone(),
        tx,
        approved.clone(),
        r.clone(),
    ));
    let g = &f.guided;
    let id = || "qbittorrent".to_owned();
    g.set_target(id(), url(addr)).await.unwrap();
    g.paste(id(), TEMPORARY.into()).await.unwrap();
    g.plan(id(), Some("1002".into())).await.unwrap();
    let guided = Listener::Account(Account::Uid(1002));
    assert_eq!(approved.get(port), Some(guided.clone()));
    assert!(r.listener_approvals().is_empty());
    assert!(!r.remove_listener_approval(port));
    assert_eq!(approved.get(port), Some(guided.clone()));
    assert_eq!(kept_row(&f, port), None);

    // The next start.
    let again = registry_saving(&f, port);
    let fresh = Arc::new(Approved::new());
    super::read_back(
        f.store.clone(),
        f.service.catalogue(),
        Runtime::Native,
        fresh.clone(),
        &again,
    )
    .await;
    assert_eq!(fresh.get(port), Some(guided));
    assert!(again.listener_approvals().is_empty());
}

// ─── An address added and not confirmed is watched (X-cmp-add-watch) ────

/// What a recording server answers with.
#[derive(Debug, Clone)]
enum Answers {
    /// As qBittorrent does without a session.
    Qbittorrent,
    /// A redirect of every request to this address.
    To(SocketAddr),
}

/// Every request's whole text, as it came.
type Heard = Arc<Mutex<Vec<String>>>;

/// A server that keeps every request it's sent, whole.
async fn recording(answers: Answers) -> (SocketAddr, Heard, Arc<Mutex<Answers>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let heard = Heard::default();
    let how = Arc::new(Mutex::new(answers));
    let (h, a) = (heard.clone(), how.clone());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (h, a) = (h.clone(), a.clone());
            tokio::spawn(async move {
                let mut text = Vec::new();
                let mut buf = [0u8; 4096];
                while !text.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => text.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&text).into_owned();
                let version = text.starts_with("GET /api/v2/app/version ");
                h.lock().unwrap().push(text);
                let (status, more, body) = match a.lock().unwrap().clone() {
                    Answers::Qbittorrent if version => (403, String::new(), "Forbidden"),
                    Answers::Qbittorrent => (200, String::new(), LOGIN_PAGE),
                    Answers::To(other) => (
                        302,
                        format!("Location: http://{other}/api/v2/app/version\r\n"),
                        "",
                    ),
                };
                // A cookie the client must never send back.
                let _ = sock
                    .write_all(
                        format!(
                            "HTTP/1.1 {status} X\r\nSet-Cookie: SID=planted\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (addr, heard, how)
}

/// The guided steps and the watch, wired as serve wires them, checking
/// every 20 ms over the companions' real client and health adapters.
struct Watching {
    f: Fixture,
    wired: super::Wired,
    gate: channel::Receiver<lodestar_pipeline::requires::Snapshot>,
    installed: channel::Sender<super::Snapshot>,
    integrations: channel::Sender<super::Integrations>,
}

async fn watching() -> Watching {
    watching_over(&[]).await
}

/// [`watching`], started over a store that has `rows` already.
async fn watching_over(rows: &[(&str, &str)]) -> Watching {
    let http: Arc<dyn GuardedHttp> = Arc::new(http());
    let mut f = fixture_with(http.clone());
    f.store.lock().unwrap().set_settings_text(rows).unwrap();
    let (installed, inst) = channel::channel(super::Snapshot::default());
    let (integrations, ints) = channel::channel(super::Integrations::default());
    let (gate_tx, gate) = channel::channel(lodestar_pipeline::requires::Snapshot::Unknown);
    let probes = http.clone();
    let wired = super::start_stored(&f.service, &f.store, |stored| {
        super::start_with(
            stored,
            inst,
            ints,
            Arc::new(|| Box::pin(async { Ok(None) })),
            gate_tx,
            probes,
            Arc::new(|id: &CompanionId| lodestar_companions::detect::health(id)),
            Duration::from_millis(20),
        )
    })
    .await
    .unwrap();
    f.guided = Arc::new(Guided::new(
        f.service.clone(),
        f.store.clone(),
        Runtime::Native,
        http,
        f.sink.clone(),
        wired.added.clone(),
        Arc::new(Approved::new()),
    ));
    Watching {
        f,
        wired,
        gate,
        installed,
        integrations,
    }
}

const DEADLINE: Duration = Duration::from_secs(20);

impl Watching {
    /// The row's `added`, as the API gives it.
    async fn added(&self) -> Option<lodestar_api::dto::companions::CompanionAdded> {
        lodestar_api::companions::CompanionsApi::get(self.f.service.as_ref(), "qbittorrent".into())
            .await
            .unwrap()
            .added
    }

    /// Waits until the row says `seen`.
    async fn sees(&self, seen: CompanionSeen) {
        tokio::time::timeout(DEADLINE, async {
            while self.added().await.and_then(|a| a.seen) != Some(seen) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the row never said {seen:?}"));
    }
}

/// Waits for `n` more requests than `heard` has now.
async fn more(heard: &Heard, n: usize) {
    let want = heard.lock().unwrap().len() + n;
    tokio::time::timeout(DEADLINE, async {
        while heard.lock().unwrap().len() < want {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the watch stopped asking");
}

/// Nothing in any request but the question: `GET`, one of the two paths
/// detection and the health check read, no query, and only the headers
/// every request has.
fn assert_only_asks(heard: &Heard) {
    for r in heard.lock().unwrap().iter() {
        let (head, body) = r.split_once("\r\n\r\n").unwrap();
        let mut lines = head.lines();
        let first = lines.next().unwrap();
        assert!(
            ["GET /api/v2/app/version HTTP/1.1", "GET / HTTP/1.1"].contains(&first),
            "{first}"
        );
        assert_eq!(body, "", "{first}");
        for l in lines {
            let name = l.split(':').next().unwrap().to_ascii_lowercase();
            assert!(
                [
                    "host",
                    "user-agent",
                    "accept",
                    "accept-encoding",
                    "connection"
                ]
                .contains(&name.as_str()),
                "{first} sent {name}"
            );
        }
    }
}

/// Adding an address starts its checks, the row says what they see, and
/// no check carries a saved password, pasted or generated, or a cookie the
/// address set. Removing it ends them.
#[tokio::test(flavor = "multi_thread")]
async fn an_added_address_is_watched_and_is_sent_no_credential() {
    let w = watching().await;
    let g = w.f.guided.clone();
    let (addr, heard, _) = recording(Answers::Qbittorrent).await;
    assert_eq!(w.added().await, None);
    g.set_target("qbittorrent".into(), url(addr)).await.unwrap();
    w.sees(CompanionSeen::Answers).await;
    let row =
        lodestar_api::companions::CompanionsApi::get(w.f.service.as_ref(), "qbittorrent".into())
            .await
            .unwrap();
    let added = row.added.unwrap();
    assert_eq!(added.address, format!("http://{addr}"));
    assert!(!added.confirmed);
    assert_eq!((row.health, row.installed), (None, None));

    // A pasted password, then one marked as a confirmation that stopped
    // part-way leaves it: the checks go on without either.
    g.paste("qbittorrent".into(), TEMPORARY.into())
        .await
        .unwrap();
    assert_eq!(w.f.credential().as_deref(), Some(TEMPORARY));
    more(&heard, 5).await;
    let provenance = guided::provenance_key(&qbt(), Field::WebUiPassword).unwrap();
    w.f.store
        .lock()
        .unwrap()
        .set_settings_text(&[(&provenance, "generated")])
        .unwrap();
    more(&heard, 5).await;
    // However often it answers, it's never confirmed by that.
    assert!(!w.added().await.unwrap().confirmed);
    assert_eq!(w.f.row(&guided::origin_key(&qbt())), None);
    assert!(w.wired.added.borrow().confirmed.is_empty());
    assert_only_asks(&heard);
    assert!(!heard.lock().unwrap().iter().any(|r| r.contains(TEMPORARY)));

    g.forget("qbittorrent".into()).await.unwrap();
    assert_eq!(w.added().await, None);
    let mut watched = w.wired.watched.clone();
    tokio::time::timeout(DEADLINE, watched.wait_for(|w| w.is_empty()))
        .await
        .expect("a removed address was still watched")
        .unwrap();
}

/// Removing a companion ends its checks, and the gate stops counting it,
/// also when the companions' rows can't be read back after the removal.
/// Another one's place in the list stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_companion_leaves_the_list_when_its_rows_cant_be_read_back() {
    use lodestar_pipeline::requires::Snapshot::Known;
    for confirmed in [true, false] {
        let (addr, _, _) = recording(Answers::Qbittorrent).await;
        let target = guided::target_key(&qbt());
        let row = format!(r#"{{"kind":"url","url":"http://{addr}"}}"#);
        let origin = guided::origin_key(&qbt());
        let mut rows = vec![(target.as_str(), row.as_str())];
        if confirmed {
            rows.push((origin.as_str(), "confirmed"));
        }
        let mut w = watching_over(&rows).await;
        w.sees(CompanionSeen::Answers).await;
        let counted = |g: &lodestar_pipeline::requires::Snapshot| matches!(g, Known(p) if p.companions.contains_key("qbittorrent"));
        if confirmed {
            tokio::time::timeout(DEADLINE, w.gate.wait_for(counted))
                .await
                .expect("a confirmed companion wasn't counted")
                .unwrap();
        }
        let other = (
            CompanionId::parse("prowlarr").unwrap(),
            Target::Loopback(lodestar_companions::inputs::PortNumber::new(9696).unwrap()),
        );
        w.wired
            .added
            .send_modify(|l| l.confirmed.push(other.clone()));
        // The removal leaves a row whose key isn't text, so reading the
        // companions' rows back fails.
        lodestar_store::rusqlite::Connection::open(w.f.dir.path().join("db"))
            .unwrap()
            .execute_batch(&format!(
                "CREATE TRIGGER unreadable AFTER DELETE ON settings WHEN old.key = '{target}'
                 BEGIN INSERT INTO settings (key, value)
                 VALUES ('companions.' || CAST(X'FF' AS TEXT), ''); END;"
            ))
            .unwrap();
        w.f.guided.forget("qbittorrent".into()).await.unwrap();
        assert!(texts(&w.f.store).is_err(), "the rows were read back");
        let left = w.wired.added.borrow().clone();
        assert_eq!((left.confirmed, left.unconfirmed), (vec![other], vec![]));
        let mut watched = w.wired.watched.clone();
        tokio::time::timeout(
            DEADLINE,
            watched.wait_for(|w| w.iter().all(|(id, _)| *id != qbt())),
        )
        .await
        .expect("a removed companion was still watched")
        .unwrap();
        tokio::time::timeout(DEADLINE, w.gate.wait_for(|g| !counted(g)))
            .await
            .expect("the gate still counted a removed companion")
            .unwrap();
    }
}

/// The gate for sources, the managed download client and "Already added"
/// know only confirmed companions: one that answers at an address you added
/// changes none of them.
#[tokio::test(flavor = "multi_thread")]
async fn an_added_address_counts_as_no_companion() {
    let mut w = watching().await;
    let g = w.f.guided.clone();
    let (addr, _, _) = recording(Answers::Qbittorrent).await;
    g.set_target("qbittorrent".into(), url(addr)).await.unwrap();
    w.sees(CompanionSeen::Answers).await;
    w.integrations.send_modify(|i| {
        i.clients.push(
            serde_json::from_value(serde_json::json!({
                "id": super::MANAGED_CLIENT, "name": "qBittorrent", "kind": "qbittorrent",
                "url": "http://127.0.0.1:8080/"
            }))
            .unwrap(),
        );
    });
    // The managed entry isn't taken for the added one's: it counts as a
    // client of yours, as with nothing added.
    let known = tokio::time::timeout(
        DEADLINE,
        w.gate.wait_for(|g| match g {
            lodestar_pipeline::requires::Snapshot::Known(p) => p.external_client,
            lodestar_pipeline::requires::Snapshot::Unknown => false,
        }),
    )
    .await
    .expect("the gate took the added one for Lodestar's")
    .unwrap()
    .clone();
    let lodestar_pipeline::requires::Snapshot::Known(p) = known else {
        unreachable!()
    };
    assert!(p.companions.is_empty(), "{p:?}");
    let list = w.wired.added.borrow().clone();
    assert!(list.confirmed.is_empty());
    assert_eq!(list.unconfirmed.len(), 1);
    // Not "already added": another address takes its place, and nothing
    // seen at the first one shows for it.
    let (other, _, how) = recording(Answers::Qbittorrent).await;
    g.set_target("qbittorrent".into(), url(other))
        .await
        .unwrap();
    let now = w.added().await.unwrap();
    assert_eq!(now.address, format!("http://{other}"));
    w.sees(CompanionSeen::Answers).await;
    // It's at the new address that it's watched.
    *how.lock().unwrap() = Answers::To(addr);
    w.sees(CompanionSeen::AnswersOtherwise).await;
}

/// The row shows only what was seen at its own address: a result for
/// another one, which the watch may still hold right after a change,
/// reads as not checked.
#[tokio::test]
async fn a_result_for_another_address_isnt_shown() {
    let f = fixture();
    let at =
        |url: &str| Target::Entered(lodestar_companions::adapter::EnteredUrl::parse(url).unwrap());
    let row = StoredTarget::of(&at("http://192.168.1.6:8080")).to_row();
    f.store
        .lock()
        .unwrap()
        .set_settings_text(&[(&guided::target_key(&qbt()), &row)])
        .unwrap();
    use lodestar_companions::watch::Seen;
    let seen = |url: &str, what| super::Watched::from([(qbt(), (at(url), what))]);
    let (tx, rx) = channel::channel(seen("http://192.168.1.5:8080", Seen::Healthy));
    f.service.wire_watch(rx);
    let shown = async || {
        let api = f.service.as_ref();
        lodestar_api::companions::CompanionsApi::get(api, "qbittorrent".into())
            .await
            .unwrap()
            .added
            .unwrap()
            .seen
    };
    assert_eq!(shown().await, None);
    for (what, says) in [
        (Seen::Healthy, CompanionSeen::Answers),
        (Seen::Unhealthy, CompanionSeen::AnswersOtherwise),
        (Seen::Missing, CompanionSeen::NoAnswer),
    ] {
        tx.send_replace(seen("http://192.168.1.6:8080", what));
        assert_eq!(shown().await, Some(says), "{what:?}");
    }
}

/// Where it runs: an address alone doesn't change where an install Lodestar
/// offers here would run; where it offers none, it's one you run.
#[tokio::test]
async fn an_added_address_says_you_run_it_only_with_no_install_to_offer() {
    use lodestar_api::companions::CompanionsApi;
    use lodestar_api::dto::companions::CompanionRuns;
    let f = fixture();
    // Its own folder (one process manages a folder's companions), the same rows.
    let dir = tempfile::tempdir().unwrap();
    let docker = crate::companions::test_service(dir.path(), f.store.clone(), true);
    let runs = async |s: &Arc<crate::companions::Service>| {
        let row = CompanionsApi::get(s.as_ref(), "qbittorrent".into())
            .await
            .unwrap();
        (row.runs, row.available.is_some(), row.added.is_some())
    };
    assert_eq!(
        runs(&f.service).await,
        (CompanionRuns::Lodestar, true, false)
    );
    assert_eq!(
        runs(&docker).await,
        (CompanionRuns::OwnContainer, false, false)
    );
    let row = r#"{"kind":"url","url":"http://192.168.1.5:8080"}"#;
    f.store
        .lock()
        .unwrap()
        .set_settings_text(&[(&guided::target_key(&qbt()), row)])
        .unwrap();
    assert_eq!(
        runs(&f.service).await,
        (CompanionRuns::Lodestar, true, true)
    );
    assert_eq!(runs(&docker).await, (CompanionRuns::Yours, false, true));
}

/// An address added before this start is watched from the start on, until
/// Lodestar has installed the same companion, and again once that's gone.
#[tokio::test(flavor = "multi_thread")]
async fn at_start_a_stored_address_is_watched_unless_lodestar_runs_its_own() {
    let (addr, _, _) = recording(Answers::Qbittorrent).await;
    let row = StoredTarget::Url {
        url: format!("http://{addr}"),
    }
    .to_row();
    let w = watching_over(&[(&guided::target_key(&qbt()), &row)]).await;
    w.sees(CompanionSeen::Answers).await;
    let mut watched = w.wired.watched.clone();
    for own in [true, false] {
        w.installed.send_replace(super::Snapshot {
            companions: own
                .then(|| lodestar_companions::manager::Present {
                    id: qbt(),
                    version: Some(Version::parse("5.1.2").unwrap()),
                    health: lodestar_companions::manager::Health::Healthy,
                })
                .into_iter()
                .collect(),
            download_clients: false,
        });
        tokio::time::timeout(DEADLINE, watched.wait_for(|w| w.is_empty() == own))
            .await
            .unwrap_or_else(|_| panic!("Lodestar's own installed: {own}"))
            .unwrap();
    }
}

/// The row of a companion Lodestar installed shows no address added before.
#[tokio::test]
async fn an_installed_companion_shows_no_added_address() {
    use lodestar_api::companions::CompanionsApi;
    let f = fixture();
    let row = r#"{"kind":"url","url":"http://192.168.1.5:8080"}"#;
    f.store
        .lock()
        .unwrap()
        .set_settings_text(&[(&guided::target_key(&qbt()), row)])
        .unwrap();
    let added = async || {
        let row = CompanionsApi::get(f.service.as_ref(), "qbittorrent".into()).await;
        row.unwrap().added
    };
    assert!(added().await.is_some());
    let home = f.dir.path().join("companions/qbittorrent");
    std::fs::create_dir_all(&home).unwrap();
    let record = lodestar_companions::state::Record {
        installed: Some(Version::parse("5.1.2").unwrap()),
        op: None,
    };
    lodestar_companions::state::save(&home, &record).unwrap();
    assert_eq!(added().await, None);
}

/// A redirect is never followed, however often it's checked: nothing
/// arrives where it points.
#[tokio::test(flavor = "multi_thread")]
async fn a_watched_address_cant_send_the_checks_elsewhere() {
    let w = watching().await;
    let (other, elsewhere, _) = recording(Answers::Qbittorrent).await;
    let (addr, heard, how) = recording(Answers::Qbittorrent).await;
    w.f.guided
        .set_target("qbittorrent".into(), url(addr))
        .await
        .unwrap();
    w.sees(CompanionSeen::Answers).await;
    *how.lock().unwrap() = Answers::To(other);
    more(&heard, 6).await;
    w.sees(CompanionSeen::AnswersOtherwise).await;
    assert_only_asks(&heard);
    assert_eq!(elsewhere.lock().unwrap().len(), 0);
}

/// An address added before this start is watched again, and one of a
/// companion Lodestar has installed since isn't.
#[tokio::test(flavor = "multi_thread")]
async fn at_start_an_added_address_is_read_back() {
    let catalogue = lodestar_companions::builtin().unwrap();
    let f = fixture();
    let row = r#"{"kind":"url","url":"http://192.168.1.5:8080"}"#;
    let save = |key: String, v: &str| {
        f.store
            .lock()
            .unwrap()
            .set_settings_text(&[(&key, v)])
            .unwrap();
    };
    save(guided::target_key(&qbt()), row);
    let list = super::listed(&f.store, catalogue, Runtime::Native).unwrap();
    assert!(list.confirmed.is_empty());
    assert_eq!(list.unconfirmed.len(), 1);
    assert_eq!(list.unconfirmed[0].0, qbt());
    let nothing = super::Snapshot::default();
    assert_eq!(list.watched(&nothing), list.unconfirmed);
    let ours = super::Snapshot {
        companions: vec![lodestar_companions::manager::Present {
            id: qbt(),
            version: Some(Version::parse("5.1.2").unwrap()),
            health: lodestar_companions::manager::Health::Healthy,
        }],
        download_clients: false,
    };
    assert_eq!(list.watched(&ours), []);
    // Confirmed: the other list. An origin that doesn't read: neither.
    save(guided::origin_key(&qbt()), "confirmed");
    let list = super::listed(&f.store, catalogue, Runtime::Native).unwrap();
    assert_eq!((list.confirmed.len(), list.unconfirmed.len()), (1, 0));
    assert_eq!(list.watched(&nothing), list.confirmed);
    save(guided::origin_key(&qbt()), "other");
    let list = super::listed(&f.store, catalogue, Runtime::Native).unwrap();
    assert_eq!(list, Listed::default());
}
