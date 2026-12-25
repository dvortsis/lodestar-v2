//! The egress route a Bitmagnet import takes to a database that isn't on
//! this machine or the local network (§18.7: every external connection
//! goes through the plugin's egress setting).
//!
//! - **The importer's own setting first:** the `bitmagnet` source's saved
//!   egress (`sources.egress.bitmagnet`, the same text every source
//!   saves). A SOCKS5 proxy there is used, with names resolved where the
//!   setting says (on the proxy when it says `auto`). A row that doesn't
//!   read refuses the import.
//! - **Then the crawl interface** (`dht.interface`, or `crawler.interface`
//!   saved in the app), when the importer's setting is direct or unset:
//!   the connection is bound to it (Linux), and refused while it's down
//!   or on a platform that can't bind to it.
//! - **Otherwise direct.**
//!
//! No route falls back to another. A SOCKS5 proxy that asks for a user
//! name and password gets the login saved for the importer (`lodestar
//! import egress set … --login-file`), sealed with the install's key as
//! every source's is: the client offers only that method when a login is
//! saved, and only "no login" when none is, so a proxy can't downgrade
//! one to the other. A saved login that can't be used (half of it
//! missing, or the key file can't open it) refuses the import before
//! anything is sent.
//!
//! **A proxy on this machine gets the login only when the program listening
//! there is trusted** (`lodestar_companions::loopback`): it runs under this
//! command's own account and isn't a companion's, or as the
//! administrator's, or under the account approved for that port in the
//! app. It's asked for every connection, before the login is sent.
//! With no login saved, nothing is asked.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use lodestar_integrations::net::{
    self, NetError, NetPolicy, PeerCheck, Resolve, Route, Socks5Route, SocksAuth, SystemResolver,
    TcpRouteError, socks::SocksError,
};
use lodestar_pipeline::control::{EgressSetting, SavedEgress, Unreadable};
use lodestar_sources::egress::{CredentialError, usable_proxy};
use lodestar_sources_importers::bitmagnet::{self, Dial, DialFuture, Refusal, Routed};

use super::{Failure, Outcome};

/// How long resolving, connecting and the proxy's handshake may take.
const TIMEOUT: Duration = Duration::from_secs(15);

/// What a refused importer setting says.
pub(super) const SETTING_UNREADABLE: &str = "the importer's saved egress setting can't be read, \
     so nothing was sent [route_unavailable]";

/// What a saved proxy login that can't be used says.
pub(super) const LOGIN_UNUSABLE: &str = "the login saved for the Bitmagnet importer's proxy \
     can't be used (half of it is missing, or this install's key file can't open it), so \
     nothing was sent [route_unavailable]";

/// The login saved for the importer's proxy: `Ok(None)` when none is,
/// an error when half of one is or it won't open.
pub(super) type Login = Result<Option<SocksAuth>, CredentialError>;

/// The importer's route, from its saved setting, the login saved for its
/// proxy and the crawl interface (`Ok(None)`: none set). An unreadable
/// setting or interface refuses, and so does a SOCKS5 route whose saved
/// login can't be used.
pub(super) async fn importer_route<E>(
    saved: SavedEgress,
    login: Login,
    crawl_interface: Result<Option<String>, E>,
    resolver: &dyn Resolve,
    check: Arc<dyn PeerCheck>,
) -> Outcome<Dialer> {
    let setting = saved.map_err(|Unreadable| Failure::Refused(SETTING_UNREADABLE.into()))?;
    let route = match setting {
        EgressSetting::Socks5(spec) => {
            // Before any lookup or connection: nothing is sent.
            let auth = login.map_err(|CredentialError| Failure::Refused(LOGIN_UNUSABLE.into()))?;
            match proxy_addr(&spec.host, resolver).await {
                Some(ip) => Some(Route::Socks5(Socks5Route {
                    proxy: SocketAddr::new(ip, spec.port),
                    // Not HTTP, so the user's choice always holds. Unset,
                    // the proxy resolves names, so a lookup stays on the
                    // route.
                    dns: spec.dns.unwrap_or(net::SocksDns::Proxy),
                    auth,
                })),
                // A proxy that can't be found: every connection is refused.
                None => None,
            }
        }
        EgressSetting::Direct => match crawl_interface {
            Ok(None) => Some(Route::Direct),
            Ok(Some(name)) => Some(Route::Interface(name)),
            Err(_) => None,
        },
    };
    Ok(Dialer {
        route,
        resolver: Box::new(SystemResolver),
        check,
    })
}

/// The destinations the importer may reach through the route: a database
/// server is a LAN or internet service, never link-local or a metadata
/// address.
fn policy() -> NetPolicy {
    NetPolicy::download_client()
}

/// The proxy's address: an IP literal, or the first usable answer for its
/// name.
async fn proxy_addr(host: &str, resolver: &dyn Resolve) -> Option<IpAddr> {
    match host.parse::<IpAddr>() {
        Ok(ip) => Some(ip).filter(|ip| usable_proxy(*ip)),
        Err(_) => tokio::time::timeout(TIMEOUT, resolver.resolve(host))
            .await
            .ok()?
            .ok()?
            .into_iter()
            .find(|ip| usable_proxy(*ip)),
    }
}

/// Opens connections over one route. `None`: the route can't be used, so
/// every connection is refused.
pub(super) struct Dialer {
    route: Option<Route>,
    resolver: Box<dyn Resolve>,
    /// Judges who listens at a proxy its login would go to.
    check: Arc<dyn PeerCheck>,
}

impl Dialer {
    /// The route connections take (`None`: every one is refused).
    #[cfg(test)]
    pub(super) fn route(&self) -> Option<&Route> {
        self.route.as_ref()
    }

    /// The same, trusting whatever listens at the proxy.
    #[cfg(all(test, not(any(target_os = "linux", windows))))]
    pub(super) fn trusting(mut self) -> Dialer {
        self.check = tests::own();
        self
    }

    /// As the connection's route.
    pub(super) fn into_route(self) -> bitmagnet::Route {
        bitmagnet::Route(std::sync::Arc::new(self))
    }
}

impl Dial for Dialer {
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> DialFuture<'a> {
        Box::pin(async move {
            let route = self
                .route
                .as_ref()
                .ok_or(Refusal::RouteUnavailable("route_down"))?;
            let resolver = self.resolver.as_ref();
            let stream = if logs_in(route) {
                let check = Arc::clone(&self.check);
                net::connect_tcp_routed_checked(
                    resolver,
                    host,
                    port,
                    policy(),
                    route,
                    None,
                    TIMEOUT,
                    check,
                )
                .await
            } else {
                net::connect_tcp_routed(resolver, host, port, policy(), route, None, TIMEOUT).await
            }
            .map_err(|e| refusal(route, &e))?;
            stream.set_nodelay(true).ok();
            Ok(Box::new(stream) as Box<dyn Routed>)
        })
    }
}

/// Whether the route signs in to a proxy.
fn logs_in(route: &Route) -> bool {
    matches!(route, Route::Socks5(Socks5Route { auth: Some(_), .. }))
}

/// A routed connection's failure as a fixed refusal.
fn refusal(route: &Route, e: &TcpRouteError) -> Refusal {
    match e {
        TcpRouteError::Net(NetError::Blocked(
            net::AddrClass::Metadata | net::AddrClass::Reserved,
        )) => Refusal::AddressRefused,
        TcpRouteError::Net(NetError::Listener(why)) => Refusal::ProxyListener(*why),
        TcpRouteError::Net(NetError::Blocked(_)) => Refusal::RouteUnavailable("blocked"),
        TcpRouteError::Net(_) if *route == Route::Direct => Refusal::Unavailable("connect_failed"),
        TcpRouteError::Net(NetError::Timeout) => Refusal::RouteUnavailable("timed_out"),
        TcpRouteError::Net(_) => Refusal::RouteUnavailable("connect_failed"),
        TcpRouteError::Route(_) => Refusal::RouteUnavailable("route_unsupported"),
        // A saved login was offered, alone: the proxy took neither it nor
        // the method.
        TcpRouteError::Socks(SocksError::NoAcceptableMethod | SocksError::AuthRejected)
            if logs_in(route) =>
        {
            Refusal::RouteUnavailable("proxy_login_refused")
        }
        TcpRouteError::Socks(SocksError::NoAcceptableMethod | SocksError::AuthRejected) => {
            Refusal::RouteUnavailable("proxy_needs_login")
        }
        TcpRouteError::Socks(SocksError::Refused(_)) => Refusal::RouteUnavailable("proxy_refused"),
        TcpRouteError::Socks(_) => Refusal::RouteUnavailable("proxy_failed"),
        TcpRouteError::KillSwitch => Refusal::RouteUnavailable("route_down"),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A resolver whose every name answers `ips`.
    pub(crate) struct Fixed(pub Vec<IpAddr>);

    impl Resolve for Fixed {
        fn resolve<'a>(
            &'a self,
            _: &'a str,
        ) -> lodestar_integrations::BoxFuture<'a, std::io::Result<Vec<IpAddr>>> {
            let ips = self.0.clone();
            Box::pin(async move { Ok(ips) })
        }
    }

    /// Answers `answer` for every proxy.
    struct Says(Result<(), net::ListenerRefusal>);

    type Judged<'a> = lodestar_integrations::BoxFuture<'a, Result<(), net::ListenerRefusal>>;

    impl PeerCheck for Says {
        fn check(&self, _: SocketAddr, _: SocketAddr, _: std::time::SystemTime) -> Judged<'_> {
            Box::pin(async { self.0 })
        }

        fn is_local(&self, _: IpAddr) -> bool {
            true
        }

        fn listener(&self, _: SocketAddr) -> Judged<'_> {
            Box::pin(async { self.0 })
        }

        fn connected(&self, _: SocketAddr, _: SocketAddr, _: std::time::SystemTime) -> Judged<'_> {
            Box::pin(async { self.0 })
        }
    }

    /// A check that trusts the proxy.
    pub(super) fn own() -> Arc<dyn PeerCheck> {
        Arc::new(Says(Ok(())))
    }

    fn route_of(d: &Dialer) -> Option<Route> {
        d.route.clone()
    }

    fn proxy(text: &str) -> SavedEgress {
        Ok(EgressSetting::decode(text).expect("decodes"))
    }

    #[tokio::test]
    async fn importer_route_follows_saved_socks_egress() {
        let iface: Result<Option<String>, ()> = Ok(Some("wg0".into()));
        let r = importer_route(
            proxy("socks5 10.8.0.1 1080 proxy"),
            Ok(None),
            iface,
            &Fixed(vec![]),
            own(),
        )
        .await
        .unwrap();
        assert_eq!(
            route_of(&r),
            Some(Route::Socks5(Socks5Route {
                proxy: "10.8.0.1:1080".parse().unwrap(),
                dns: net::SocksDns::Proxy,
                auth: None,
            }))
        );
        // A proxy named by host name is looked up once.
        let r = importer_route(
            proxy("socks5 vpn.example 1080 auto"),
            Ok(None),
            Ok::<_, ()>(None),
            &Fixed(vec!["10.8.0.2".parse().unwrap()]),
            own(),
        )
        .await
        .unwrap();
        assert!(matches!(
            route_of(&r),
            Some(Route::Socks5(s))
                if s.proxy == "10.8.0.2:1080".parse().unwrap() && s.dns == net::SocksDns::Proxy
        ));
        // A lookup on this machine only when the setting asks for one.
        let r = importer_route(
            proxy("socks5 10.8.0.1 1080 local"),
            Ok(None),
            Ok::<_, ()>(None),
            &Fixed(vec![]),
            own(),
        )
        .await
        .unwrap();
        assert!(matches!(route_of(&r), Some(Route::Socks5(s)) if s.dns == net::SocksDns::Local));
        // One that doesn't resolve to a usable address: nothing goes out.
        let r = importer_route(
            proxy("socks5 vpn.example 1080 auto"),
            Ok(None),
            Ok::<_, ()>(None),
            &Fixed(vec![]),
            own(),
        )
        .await
        .unwrap();
        assert_eq!(route_of(&r), None);
        assert_eq!(
            r.dial("db.example", 5432)
                .await
                .err()
                .map(|e| e.to_string()),
            Some(Refusal::RouteUnavailable("route_down").to_string())
        );
    }

    #[tokio::test]
    async fn importer_route_follows_crawl_interface() {
        let r = importer_route(
            Ok(EgressSetting::Direct),
            Ok(None),
            Ok::<_, ()>(Some("wg0".into())),
            &Fixed(vec![]),
            own(),
        )
        .await
        .unwrap();
        assert_eq!(route_of(&r), Some(Route::Interface("wg0".into())));
        let r = importer_route(
            Ok(EgressSetting::Direct),
            Ok(None),
            Ok::<_, ()>(None),
            &Fixed(vec![]),
            own(),
        )
        .await
        .unwrap();
        assert_eq!(route_of(&r), Some(Route::Direct));
        // An interface that can't be read: nothing goes out.
        let r = importer_route(
            Ok(EgressSetting::Direct),
            Ok(None),
            Err(()),
            &Fixed(vec![]),
            own(),
        )
        .await
        .unwrap();
        assert_eq!(route_of(&r), None);
    }

    #[tokio::test]
    async fn unreadable_egress_refuses_with_nothing_sent() {
        let r = importer_route(
            Err(Unreadable),
            Ok(None),
            Ok::<_, ()>(None),
            &Fixed(vec![]),
            own(),
        )
        .await;
        assert!(
            matches!(&r, Err(Failure::Refused(m)) if m == SETTING_UNREADABLE),
            "{:?}",
            r.err()
        );
    }

    #[test]
    fn route_failures_are_fixed_refusals() {
        let socks = Route::Socks5(Socks5Route {
            proxy: "10.8.0.1:1080".parse().unwrap(),
            dns: net::SocksDns::Proxy,
            auth: None,
        });
        for (e, want) in [
            (
                TcpRouteError::Socks(SocksError::NoAcceptableMethod),
                Refusal::RouteUnavailable("proxy_needs_login"),
            ),
            (
                TcpRouteError::Net(NetError::Blocked(net::AddrClass::Metadata)),
                Refusal::AddressRefused,
            ),
            (
                TcpRouteError::Net(NetError::Connect),
                Refusal::RouteUnavailable("connect_failed"),
            ),
            (
                TcpRouteError::KillSwitch,
                Refusal::RouteUnavailable("route_down"),
            ),
        ] {
            assert_eq!(refusal(&socks, &e), want, "{e:?}");
        }
        assert_eq!(
            refusal(&Route::Direct, &TcpRouteError::Net(NetError::Connect)),
            Refusal::Unavailable("connect_failed")
        );
    }

    #[test]
    fn only_metadata_and_reserved_read_as_a_refused_address() {
        for (class, want) in [
            (net::AddrClass::Metadata, Refusal::AddressRefused),
            (net::AddrClass::Reserved, Refusal::AddressRefused),
            (
                net::AddrClass::LinkLocal,
                Refusal::RouteUnavailable("blocked"),
            ),
            (
                net::AddrClass::Loopback,
                Refusal::RouteUnavailable("blocked"),
            ),
            (
                net::AddrClass::Private,
                Refusal::RouteUnavailable("blocked"),
            ),
        ] {
            let e = TcpRouteError::Net(NetError::Blocked(class));
            assert_eq!(refusal(&Route::Direct, &e), want, "{class:?}");
        }
    }

    /// A SOCKS5 proxy on loopback that takes no login (or, with `login`,
    /// wants one), records each CONNECT target as it was sent, and echoes
    /// what follows.
    async fn fake_socks(
        login: bool,
    ) -> (
        u16,
        std::sync::Arc<std::sync::Mutex<Vec<(u8, Vec<u8>, u16)>>>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let mut head = [0u8; 2];
                    tcp.read_exact(&mut head).await?;
                    let mut methods = vec![0u8; head[1] as usize];
                    tcp.read_exact(&mut methods).await?;
                    if login {
                        return tcp.write_all(&[5, 0xff]).await;
                    }
                    tcp.write_all(&[5, 0]).await?;
                    let mut req = [0u8; 4];
                    tcp.read_exact(&mut req).await?;
                    let addr = match req[3] {
                        1 => {
                            let mut a = vec![0u8; 4];
                            tcp.read_exact(&mut a).await?;
                            a
                        }
                        3 => {
                            let n = tcp.read_u8().await?;
                            let mut a = vec![0u8; n as usize];
                            tcp.read_exact(&mut a).await?;
                            a
                        }
                        _ => {
                            let mut a = vec![0u8; 16];
                            tcp.read_exact(&mut a).await?;
                            a
                        }
                    };
                    let port = tcp.read_u16().await?;
                    log.lock().unwrap().push((req[3], addr, port));
                    tcp.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                    let (mut r, mut w) = tcp.split();
                    tokio::io::copy(&mut r, &mut w).await.map(drop)
                });
            }
        });
        (port, seen)
    }

    fn via_proxy(port: u16) -> Dialer {
        Dialer {
            route: Some(Route::Socks5(Socks5Route {
                proxy: SocketAddr::from(([127, 0, 0, 1], port)),
                dns: net::SocksDns::Proxy,
                auth: None,
            })),
            resolver: Box::new(Fixed(vec![])),
            check: own(),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_name_goes_to_the_proxy_unresolved() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (port, seen) = fake_socks(false).await;
        // The resolver answers nothing: a lookup here would fail the dial.
        let mut stream = via_proxy(port).dial("db.example", 5432).await.ok().unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut back = [0u8; 4];
        stream.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"ping");
        assert_eq!(*seen.lock().unwrap(), [(3, b"db.example".to_vec(), 5432)]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_proxy_that_wants_a_login_is_refused() {
        let (port, seen) = fake_socks(true).await;
        assert_eq!(
            via_proxy(port).dial("db.example", 5432).await.err(),
            Some(Refusal::RouteUnavailable("proxy_needs_login"))
        );
        assert!(seen.lock().unwrap().is_empty());
    }

    /// What a login-checking SOCKS5 fake saw: the methods each greeting
    /// offered, and the targets it connected.
    #[derive(Default)]
    pub(in crate::cli::import) struct Seen {
        pub(in crate::cli::import) offered: Vec<Vec<u8>>,
        pub(in crate::cli::import) connected: Vec<Vec<u8>>,
    }

    /// A SOCKS5 proxy that wants `login` (user name, password), or no
    /// login at all when `None`. It answers only a method it accepts.
    pub(in crate::cli::import) async fn login_socks(
        login: Option<(&'static str, &'static str)>,
    ) -> (u16, std::sync::Arc<std::sync::Mutex<Seen>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Seen::default()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let mut head = [0u8; 2];
                    tcp.read_exact(&mut head).await?;
                    let mut methods = vec![0u8; head[1] as usize];
                    tcp.read_exact(&mut methods).await?;
                    log.lock().unwrap().offered.push(methods.clone());
                    let want = if login.is_some() { 2 } else { 0 };
                    if !methods.contains(&want) {
                        return tcp.write_all(&[5, 0xff]).await;
                    }
                    tcp.write_all(&[5, want]).await?;
                    if let Some((user, pass)) = login {
                        let field = async |tcp: &mut tokio::net::TcpStream| {
                            let n = tcp.read_u8().await?;
                            let mut v = vec![0u8; n as usize];
                            tcp.read_exact(&mut v).await?;
                            std::io::Result::Ok(v)
                        };
                        let _version = tcp.read_u8().await?;
                        let (u, p) = (field(&mut tcp).await?, field(&mut tcp).await?);
                        if u != user.as_bytes() || p != pass.as_bytes() {
                            return tcp.write_all(&[1, 1]).await;
                        }
                        tcp.write_all(&[1, 0]).await?;
                    }
                    let mut req = [0u8; 4];
                    tcp.read_exact(&mut req).await?;
                    let n = tcp.read_u8().await?;
                    let mut name = vec![0u8; n as usize];
                    tcp.read_exact(&mut name).await?;
                    let _port = tcp.read_u16().await?;
                    log.lock().unwrap().connected.push(name);
                    tcp.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                    let (mut r, mut w) = tcp.split();
                    tokio::io::copy(&mut r, &mut w).await.map(drop)
                });
            }
        });
        (port, seen)
    }

    pub(in crate::cli::import) const USER: &str = "canary-proxy-user-7f3a";
    pub(in crate::cli::import) const PASS: &str = "canary-proxy-pass-9b1c";

    fn auth(user: &str, pass: &str) -> SocksAuth {
        SocksAuth {
            username: lodestar_integrations::secret::Secret::new(user),
            password: lodestar_integrations::secret::Secret::new(pass),
        }
    }

    fn signing_in(port: u16, login: Option<SocksAuth>) -> Dialer {
        Dialer {
            route: Some(Route::Socks5(Socks5Route {
                proxy: SocketAddr::from(([127, 0, 0, 1], port)),
                dns: net::SocksDns::Proxy,
                auth: login,
            })),
            resolver: Box::new(Fixed(vec![])),
            check: own(),
        }
    }

    #[tokio::test]
    async fn a_saved_login_signs_in_and_only_the_login_method_is_offered() {
        let (port, seen) = login_socks(Some((USER, PASS))).await;
        let d = signing_in(port, Some(auth(USER, PASS)));
        d.dial("db.example", 5432).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.offered, [vec![2u8]], "user/password only");
        assert_eq!(seen.connected, [b"db.example".to_vec()]);
    }

    #[tokio::test]
    async fn with_no_login_only_no_login_is_offered() {
        let (port, seen) = login_socks(None).await;
        signing_in(port, None)
            .dial("db.example", 5432)
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap().offered, [vec![0u8]]);
    }

    #[tokio::test]
    async fn a_proxy_that_rejects_the_login_is_refused_before_connecting() {
        let (port, seen) = login_socks(Some((USER, "the-right-one"))).await;
        let refused = signing_in(port, Some(auth(USER, PASS)))
            .dial("db.example", 5432)
            .await
            .err();
        assert_eq!(
            refused,
            Some(Refusal::RouteUnavailable("proxy_login_refused"))
        );
        assert!(seen.lock().unwrap().connected.is_empty());
    }

    #[tokio::test]
    async fn a_proxy_without_logins_gets_no_downgrade_from_a_saved_one() {
        let (port, seen) = login_socks(None).await;
        let refused = signing_in(port, Some(auth(USER, PASS)))
            .dial("db.example", 5432)
            .await
            .err();
        assert_eq!(
            refused,
            Some(Refusal::RouteUnavailable("proxy_login_refused"))
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.offered, [vec![2u8]]);
        assert!(seen.connected.is_empty());
    }

    #[tokio::test]
    async fn an_unusable_login_refuses_before_anything_is_sent() {
        let (port, seen) = login_socks(Some((USER, PASS))).await;
        let refused = importer_route(
            proxy(&format!("socks5 127.0.0.1 {port} proxy")),
            Err(CredentialError),
            Ok::<_, ()>(None),
            &Fixed(vec![]),
            own(),
        )
        .await
        .err();
        assert!(matches!(refused, Some(Failure::Refused(m)) if m == LOGIN_UNUSABLE));
        {
            let seen = seen.lock().unwrap();
            assert!(seen.offered.is_empty() && seen.connected.is_empty());
        }
        // A direct route reads no login, so one that can't be used
        // doesn't matter there.
        assert!(
            importer_route(
                Ok(EgressSetting::Direct),
                Err(CredentialError),
                Ok::<_, ()>(None),
                &Fixed(vec![]),
                own()
            )
            .await
            .is_ok()
        );
    }

    #[tokio::test]
    async fn the_login_is_in_no_debug_or_refusal_text() {
        let r = importer_route(
            proxy("socks5 10.8.0.1 1080 proxy"),
            Ok(Some(auth(USER, PASS))),
            Ok::<_, ()>(None),
            &Fixed(vec![]),
            own(),
        )
        .await
        .unwrap();
        let shown = format!("{:?}", route_of(&r));
        assert!(shown.contains("auth: Some(\"…\")"), "{shown}");
        let (port, _) = login_socks(Some((USER, "the-right-one"))).await;
        let refused = signing_in(port, Some(auth(USER, PASS)))
            .dial("db.example", 5432)
            .await
            .err()
            .unwrap();
        for text in [
            shown,
            format!("{refused:?}"),
            refused.to_string(),
            LOGIN_UNUSABLE.to_string(),
        ] {
            assert!(!text.contains(USER) && !text.contains(PASS), "{text}");
        }
    }

    #[tokio::test]
    async fn a_login_goes_only_to_a_proxy_whose_listener_is_trusted() {
        for why in [
            net::ListenerRefusal::Untrusted,
            net::ListenerRefusal::Unverified,
        ] {
            let (port, seen) = login_socks(Some((USER, PASS))).await;
            let mut d = signing_in(port, Some(auth(USER, PASS)));
            d.check = Arc::new(Says(Err(why)));
            let refused = d.dial("db.example", 5432).await.err().unwrap();
            assert_eq!(refused, Refusal::ProxyListener(why));
            assert_eq!(refused.label(), why.code());
            let text = refused.to_string();
            assert!(text.contains("login wasn't sent"), "{text}");
            assert!(seen.lock().unwrap().offered.is_empty());
            // With no login there's nothing to ask.
            let (port, seen) = login_socks(None).await;
            let mut d = signing_in(port, None);
            d.check = Arc::new(Says(Err(why)));
            d.dial("db.example", 5432).await.unwrap();
            assert_eq!(seen.lock().unwrap().offered, [vec![0u8]]);
        }
    }
}
