//! The peer check: each new plain connection's two ends are asked about
//! ahead of anything being written on it.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_integrations::BoxFuture;
use lodestar_integrations::clients::ClientError;
use lodestar_integrations::net::{
    GuardedClient, ListenerRefusal, NetError, NetPolicy, PeerCheck, Resolve, Route, Socks5Route,
    SocksDns, peer_check_is_set, set_peer_check,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[path = "support/refused.rs"]
mod refused;
use refused::refused_addr;

const TIMEOUT: Duration = Duration::from_secs(15);

/// A check with a fixed answer for every peer, recording each pair of
/// ends it's asked about.
struct Fixed {
    answer: Mutex<Result<(), ListenerRefusal>>,
    asked: Mutex<Vec<(SocketAddr, SocketAddr)>>,
    local: Vec<IpAddr>,
}

impl Fixed {
    fn new(answer: Result<(), ListenerRefusal>) -> Arc<Fixed> {
        Fixed::with_local(answer, Vec::new())
    }

    fn with_local(answer: Result<(), ListenerRefusal>, local: Vec<IpAddr>) -> Arc<Fixed> {
        Arc::new(Fixed {
            answer: Mutex::new(answer),
            asked: Mutex::new(Vec::new()),
            local,
        })
    }

    fn set(&self, answer: Result<(), ListenerRefusal>) {
        *self.answer.lock().unwrap() = answer;
    }

    fn asked(&self) -> Vec<(SocketAddr, SocketAddr)> {
        self.asked.lock().unwrap().clone()
    }
}

impl PeerCheck for Fixed {
    fn check(
        &self,
        local: SocketAddr,
        peer: SocketAddr,
        _: std::time::SystemTime,
    ) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        self.asked.lock().unwrap().push((local, peer));
        let answer = *self.answer.lock().unwrap();
        Box::pin(async move { answer })
    }

    fn is_local(&self, ip: IpAddr) -> bool {
        self.local.contains(&ip)
    }

    fn listener(&self, addr: SocketAddr) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        self.asked.lock().unwrap().push((addr, addr));
        let answer = *self.answer.lock().unwrap();
        Box::pin(async move { answer })
    }

    fn connected(
        &self,
        local: SocketAddr,
        peer: SocketAddr,
        since: std::time::SystemTime,
    ) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        self.check(local, peer, since)
    }
}

/// What a counting server saw: the bytes it was sent, each accepted
/// connection's two ends (its own, then the client's), and how many of
/// those connections it has seen closed.
#[derive(Default)]
struct Seen {
    bytes: AtomicUsize,
    accepted: Mutex<Vec<(SocketAddr, SocketAddr)>>,
    closed: AtomicUsize,
}

impl Seen {
    /// Waits until `n` connections were accepted and every one closed, so
    /// the bytes counted are all that was sent on them.
    async fn settled(&self, n: usize) {
        until("the connections to close", || {
            self.accepted.lock().unwrap().len() == n && self.closed.load(Ordering::SeqCst) == n
        })
        .await;
    }
}

/// An HTTP server on 127.0.0.1 counting what it's sent. It answers each
/// request with `200 ok`, keeping the connection open, or closing it after
/// the answer while `close` is set.
async fn counting(close: Arc<AtomicBool>) -> (u16, Arc<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Seen::default());
    let s = seen.clone();
    tokio::spawn(async move {
        while let Ok((tcp, from)) = listener.accept().await {
            s.accepted
                .lock()
                .unwrap()
                .push((tcp.local_addr().unwrap(), from));
            let s = s.clone();
            let close = close.clone();
            tokio::spawn(async move {
                serve_one(tcp, &s, &close).await;
                s.closed.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    (port, seen)
}

/// Answers one connection's requests until either end closes it.
async fn serve_one(mut tcp: tokio::net::TcpStream, s: &Seen, close: &AtomicBool) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let Ok(n) = tcp.read(&mut chunk).await else {
            return;
        };
        if n == 0 {
            return;
        }
        s.bytes.fetch_add(n, Ordering::SeqCst);
        buf.extend_from_slice(&chunk[..n]);
        // One answer for each complete request head.
        while let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            buf.drain(..end + 4);
            let closing = close.load(Ordering::SeqCst);
            let head = if closing {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"
            };
            if tcp.write_all(head.as_bytes()).await.is_err() || closing {
                let _ = tcp.shutdown().await;
                return;
            }
        }
    }
}

fn client() -> GuardedClient {
    GuardedClient::new(NetPolicy::download_client(), TIMEOUT).unwrap()
}

async fn get(client: &GuardedClient, url: &str) -> Result<u16, NetError> {
    let req = reqwest::Request::new(reqwest::Method::GET, url.parse().unwrap());
    client.send(req).await.map(|r| r.status().as_u16())
}

/// Waits for `cond`, failing with what it last saw after 10 s.
async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_connection_the_peer_check_refuses_sends_nothing() {
    let (port, seen) = counting(Arc::default()).await;
    for why in [ListenerRefusal::Untrusted, ListenerRefusal::Unverified] {
        let check = Fixed::new(Err(why));
        let c = client().with_peer_check(check.clone()).unwrap();
        let got = get(&c, &format!("http://127.0.0.1:{port}/api?key=k")).await;
        assert_eq!(got, Err(NetError::Listener(why)));
        assert_eq!(check.asked().len(), 1);
    }
    // The server accepted the connections and was sent nothing on them
    // until they closed.
    seen.settled(2).await;
    assert_eq!(seen.bytes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_peer_check_sees_both_ends_of_the_connection() {
    let (port, seen) = counting(Arc::default()).await;
    let check = Fixed::new(Ok(()));
    let c = client().with_peer_check(check.clone()).unwrap();
    assert_eq!(get(&c, &format!("http://127.0.0.1:{port}/")).await, Ok(200));
    let accepted = seen.accepted.lock().unwrap().clone();
    assert_eq!(accepted.len(), 1);
    let (server, from) = accepted[0];
    // The check is asked with the client's end first, then the server's.
    assert_eq!(check.asked(), vec![(from, server)]);
}

#[tokio::test]
async fn pooled_connections_are_checked_once() {
    let (port, seen) = counting(Arc::default()).await;
    let check = Fixed::new(Ok(()));
    let c = client().with_peer_check(check.clone()).unwrap();
    for _ in 0..3 {
        assert_eq!(get(&c, &format!("http://127.0.0.1:{port}/")).await, Ok(200));
    }
    assert_eq!(seen.accepted.lock().unwrap().len(), 1);
    assert_eq!(check.asked().len(), 1);
}

#[tokio::test]
async fn a_new_connection_is_checked_again_once_the_last_one_closes() {
    let close = Arc::new(AtomicBool::new(true));
    let (port, seen) = counting(close.clone()).await;
    let check = Fixed::new(Ok(()));
    let c = client().with_peer_check(check.clone()).unwrap();
    let url = format!("http://127.0.0.1:{port}/api?key=k");
    // The server closes the connection after its answer, as an idle pooled
    // connection is closed; whoever holds the port next is asked about
    // again.
    assert_eq!(get(&c, &url).await, Ok(200));
    let first = seen.bytes.load(Ordering::SeqCst);
    assert!(first > 0);
    check.set(Err(ListenerRefusal::Untrusted));
    assert_eq!(
        get(&c, &url).await,
        Err(NetError::Listener(ListenerRefusal::Untrusted))
    );
    seen.settled(2).await;
    assert_eq!(seen.bytes.load(Ordering::SeqCst), first);
    assert_eq!(check.asked().len(), 2);
}

/// Fixed answers per name.
struct Names(HashMap<&'static str, IpAddr>);

impl Resolve for Names {
    fn resolve<'a>(&'a self, host: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        let got = self.0.get(host).copied();
        Box::pin(async move {
            got.map(|a| vec![a])
                .ok_or_else(|| io::Error::other("no such name"))
        })
    }
}

#[tokio::test]
async fn a_destination_on_this_machine_behind_a_proxy_is_refused() {
    let home: IpAddr = "192.168.1.5".parse().unwrap();
    let check = Fixed::with_local(Ok(()), vec![home]);
    let names: Arc<dyn Resolve> = Arc::new(Names(HashMap::from([
        ("app.test", IpAddr::V4(Ipv4Addr::LOCALHOST)),
        ("home.test", home),
    ])));
    // Nothing listens on the proxy's port: every refusal comes first.
    let (_held, proxy_addr) = refused_addr();
    let routed = |dns| {
        let route = Route::Socks5(Socks5Route {
            proxy: proxy_addr,
            auth: None,
            dns,
        });
        GuardedClient::with_route(NetPolicy::download_client(), TIMEOUT, names.clone(), &route)
            .unwrap()
            .with_peer_check(check.clone())
            .unwrap()
    };
    let refused = Err(NetError::Listener(ListenerRefusal::Unverified));
    let local = routed(SocksDns::Local);
    for url in [
        "http://127.0.0.1:8080/",
        "http://[::1]:8080/",
        "http://192.168.1.5:8080/",
        "http://app.test:8080/",
        "http://home.test:8080/",
        "http://localhost:8080/",
    ] {
        assert_eq!(get(&local, url).await, refused, "{url}");
    }
    // The proxy resolves names: only `localhost` is known to be here.
    let remote = routed(SocksDns::Proxy);
    assert_eq!(get(&remote, "https://localhost:8443/").await, refused);
    assert_eq!(get(&remote, "https://127.0.0.1:8443/").await, refused);
    // That proxy is on this machine: plain `http` through it goes no
    // further, wherever it's addressed.
    assert_eq!(get(&remote, "http://192.168.1.9:8080/").await, refused);
    assert_eq!(get(&remote, "http://192.168.1.9:8080/x?k=v").await, refused);
    // A destination elsewhere goes on to the proxy, which isn't there.
    assert_eq!(
        get(&local, "http://192.168.1.9:8080/").await,
        Err(NetError::Connect)
    );
    // With no check, nothing is refused for being on this machine.
    let unchecked = GuardedClient::with_route(
        NetPolicy::download_client(),
        TIMEOUT,
        names.clone(),
        &Route::Socks5(Socks5Route {
            proxy: proxy_addr,
            auth: None,
            dns: SocksDns::Local,
        }),
    )
    .unwrap()
    .without_peer_check()
    .unwrap();
    assert_eq!(
        get(&unchecked, "http://127.0.0.1:8080/").await,
        Err(NetError::Connect)
    );
}

#[test]
fn listener_refusals_map_to_client_errors() {
    for why in [ListenerRefusal::Untrusted, ListenerRefusal::Unverified] {
        let e = ClientError::from(NetError::Listener(why));
        assert_eq!(e, ClientError::Listener(why));
        assert_eq!(e.to_string(), why.message());
        assert_eq!(NetError::Listener(why).to_string(), why.message());
    }
}

/// The process's check: unset, nothing is asked; set, every client that
/// doesn't carry its own takes it. In one test, since it's set once.
#[tokio::test]
async fn the_process_check_applies_once_set() {
    let (port, seen) = counting(Arc::default()).await;
    let url = format!("http://127.0.0.1:{port}/");
    assert!(!peer_check_is_set());
    assert_eq!(get(&client(), &url).await, Ok(200));
    let check = Fixed::new(Err(ListenerRefusal::Untrusted));
    set_peer_check(check.clone()).unwrap();
    assert!(peer_check_is_set());
    assert!(set_peer_check(Fixed::new(Ok(()))).is_err());
    let before = seen.bytes.load(Ordering::SeqCst);
    let fresh = client();
    assert_eq!(
        get(&fresh, &url).await,
        Err(NetError::Listener(ListenerRefusal::Untrusted))
    );
    // A local-only client made from it keeps the check.
    assert_eq!(
        get(&fresh.local_only().unwrap(), &url).await,
        Err(NetError::Listener(ListenerRefusal::Untrusted))
    );
    assert_eq!(seen.bytes.load(Ordering::SeqCst), before);
    // A client's own check, or none, stands in its place.
    let own = client().with_peer_check(Fixed::new(Ok(()))).unwrap();
    assert_eq!(get(&own, &url).await, Ok(200));
    let off = client().without_peer_check().unwrap();
    assert_eq!(get(&off, &url).await, Ok(200));
}

/// `without_peer_check` is for the companions' own bare probes alone: no
/// other source file in the workspace names it.
#[test]
fn only_the_companions_bare_probes_go_without_the_check() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut callers = Vec::new();
    let mut stack = vec![
        root.join("crates"),
        root.join("fuzz"),
        root.join("tools"),
        root.join("bench"),
    ];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path
                    .file_name()
                    .is_some_and(|n| n == "target" || n == "node_modules")
                {
                    continue;
                }
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                if text.contains("without_peer_check") {
                    let rel = path
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    callers.push(rel);
                }
            }
        }
    }
    callers.sort();
    assert_eq!(
        callers,
        [
            "crates/companions/src/detect/mod.rs",
            "crates/integrations/src/net.rs",
            "crates/integrations/tests/peer_check.rs"
        ],
        "a new caller of without_peer_check needs the runner's agreement"
    );
}

#[tokio::test]
async fn a_proxy_on_this_machine_is_judged_ahead_of_its_handshake() {
    use lodestar_integrations::net::SocksAuth;
    use lodestar_integrations::secret::Secret;
    // A listener on loopback stands for the proxy; it counts what reaches it.
    let (port, seen) = counting(Arc::default()).await;
    let proxy = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let check = Fixed::new(Err(ListenerRefusal::Untrusted));
    let route = Route::Socks5(Socks5Route {
        proxy,
        auth: Some(SocksAuth {
            username: Secret::new("u"),
            password: Secret::new("p"),
        }),
        dns: SocksDns::Local,
    });
    let names: Arc<dyn Resolve> = Arc::new(Names(HashMap::new()));
    // A short timeout: the stand-in never answers the handshake, so the
    // second request ends when the client gives up.
    let short = Duration::from_secs(2);
    let c = GuardedClient::with_route(NetPolicy::download_client(), short, names, &route)
        .unwrap()
        .with_peer_check(check.clone())
        .unwrap();
    assert_eq!(
        get(&c, "http://192.168.1.9:8080/").await,
        Err(NetError::Listener(ListenerRefusal::Untrusted))
    );
    // The proxy's listener was asked about, and no connection was made.
    assert_eq!(check.asked(), vec![(proxy, proxy)]);
    assert!(seen.accepted.lock().unwrap().is_empty());
    // Judged trusted, the handshake goes to it (it isn't a proxy, so the
    // request fails there).
    check.set(Ok(()));
    assert!(get(&c, "http://192.168.1.9:8080/").await.is_err());
    seen.settled(1).await;
    assert!(seen.bytes.load(Ordering::SeqCst) > 0);
}

#[tokio::test]
async fn a_routed_connections_proxy_is_judged_ahead_of_its_handshake() {
    use lodestar_integrations::net::{TcpRouteError, connect_tcp_routed_checked};
    let (port, seen) = counting(Arc::default()).await;
    let proxy = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let route = Route::Socks5(Socks5Route {
        proxy,
        auth: None,
        dns: SocksDns::Proxy,
    });
    let names = Names(HashMap::new());
    let ask = async |check: Arc<Fixed>, wait| {
        let policy = NetPolicy::download_client();
        connect_tcp_routed_checked(
            &names,
            "db.example",
            5432,
            policy,
            &route,
            None,
            wait,
            check,
        )
        .await
        .map(drop)
    };
    for why in [ListenerRefusal::Untrusted, ListenerRefusal::Unverified] {
        let check = Fixed::new(Err(why));
        assert_eq!(
            ask(check.clone(), TIMEOUT).await,
            Err(TcpRouteError::Net(NetError::Listener(why)))
        );
        assert_eq!(check.asked(), vec![(proxy, proxy)]);
    }
    assert!(seen.accepted.lock().unwrap().is_empty());
    // Trusted: asked again on the connection, then the handshake goes.
    let check = Fixed::new(Ok(()));
    let short = Duration::from_secs(2);
    assert!(ask(check.clone(), short).await.is_err());
    seen.settled(1).await;
    assert!(seen.bytes.load(Ordering::SeqCst) > 0);
    let asked = check.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!((asked[0], asked[1].1), ((proxy, proxy), proxy));
    assert_ne!(asked[1].0, proxy);
}
