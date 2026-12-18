//! Which way update traffic leaves (§12.2: "through the egress settings",
//! §5): the crawl interface (`dht.interface`, or `crawler.interface` as
//! the configuration loads it) when one is set, else the system's route.
//!
//! - **No interface:** [`Route::Direct`].
//! - **An interface:** it's looked at before every request
//!   ([`iface::check`]). Up, on Linux, the request's client is bound to
//!   it ([`Route::Interface`], `SO_BINDTODEVICE`), and names resolve only
//!   to the address families the interface has an address in
//!   ([`OnLink`]). Down, missing, without an address, or on any other
//!   platform (Windows included, as for the HTTP tracker client), the
//!   request is refused ([`CheckError::RouteDown`]); it never goes
//!   another way.
//! - **An interface the configuration can't read:** every request is
//!   refused.

use std::io;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lodestar_integrations::BoxFuture;
use lodestar_integrations::net::{
    GuardedClient, NetError, NetPolicy, Resolve, Route, RouteError, SystemResolver,
};
use lodestar_network_policy::iface::{self, Down, Interface, Link};

use super::check::CheckError;

type Probe = dyn Fn(&Interface) -> Result<Link, Down> + Send + Sync;

/// The route update checks and downloads take. Cheap to clone.
#[derive(Clone)]
pub struct UpdateRoute(Kind);

#[derive(Clone)]
enum Kind {
    Direct,
    Interface {
        iface: Interface,
        probe: Arc<Probe>,
    },
    /// The configured interface can't be read: nothing goes out.
    Unusable,
    /// A test's own client, used as it is (a loopback server).
    #[cfg(test)]
    Fixed(GuardedClient),
}

impl std::fmt::Debug for UpdateRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Kind::Direct => f.write_str("Direct"),
            Kind::Interface { iface, .. } => f.debug_tuple("Interface").field(iface).finish(),
            Kind::Unusable => f.write_str("Unusable"),
            #[cfg(test)]
            Kind::Fixed(_) => f.write_str("Fixed"),
        }
    }
}

impl UpdateRoute {
    /// The system's route: no interface is set.
    pub fn direct() -> UpdateRoute {
        UpdateRoute(Kind::Direct)
    }

    /// The configured crawl interface ([`crate::config::Dht::crawl_interface`]):
    /// none is [`direct`](Self::direct), and one that can't be read
    /// refuses every request.
    pub fn from_config<E>(interface: Result<Option<Interface>, E>) -> UpdateRoute {
        match interface {
            Ok(None) => UpdateRoute::direct(),
            Ok(Some(iface)) => UpdateRoute::interface(iface, iface::check),
            Err(_) => UpdateRoute(Kind::Unusable),
        }
    }

    /// Bound to `iface`, which `probe` looks at before each request.
    pub fn interface(
        iface: Interface,
        probe: impl Fn(&Interface) -> Result<Link, Down> + Send + Sync + 'static,
    ) -> UpdateRoute {
        UpdateRoute(Kind::Interface {
            iface,
            probe: Arc::new(probe),
        })
    }

    /// A test's own client, whatever it may reach.
    #[cfg(test)]
    pub fn fixed(client: GuardedClient) -> UpdateRoute {
        UpdateRoute(Kind::Fixed(client))
    }

    /// The route for one request, read now (tests).
    #[cfg(test)]
    pub fn now(&self) -> Result<Route, Down> {
        self.pick().map(|(route, _)| route)
    }

    /// Whether requests take the system's route (tests of the wiring).
    #[cfg(test)]
    pub fn is_direct(&self) -> bool {
        matches!(self.0, Kind::Direct)
    }

    /// The route for one request, read now, with the address families
    /// its link has an address in when it's bound to one. `Err` when the
    /// configured route can't be used: the request doesn't go out.
    fn pick(&self) -> Result<(Route, Option<Families>), Down> {
        match &self.0 {
            Kind::Direct => Ok((Route::Direct, None)),
            Kind::Interface { iface, probe } => {
                let link = probe(iface)?;
                Ok((bound(iface, &link)?, Some(Families::of(&link))))
            }
            Kind::Unusable => Err(Down::Missing),
            #[cfg(test)]
            Kind::Fixed(_) => Ok((Route::Direct, None)),
        }
    }

    /// A client for one request, public addresses only, through the route
    /// read now, each request bounded by `timeout`.
    fn client(&self, timeout: Duration) -> Result<RouteClient, CheckError> {
        #[cfg(test)]
        if let Kind::Fixed(client) = &self.0 {
            return Ok(RouteClient {
                client: client.clone(),
                off_link: None,
            });
        }
        let (route, families) = self.pick().map_err(|_| CheckError::RouteDown)?;
        build(&route, families, Arc::new(SystemResolver), timeout)
    }

    /// One request through the route read now: [`Self::client`], then
    /// [`RouteClient::send`].
    pub async fn send(
        &self,
        timeout: Duration,
        req: reqwest::Request,
    ) -> Result<reqwest::Response, CheckError> {
        self.send_detailed(timeout, req).await.map_err(|e| match e {
            RouteSendError::RouteDown => CheckError::RouteDown,
            RouteSendError::Net(e) => e.into(),
        })
    }

    /// [`Self::send`], keeping the guard's own error (which says what it
    /// refused), for callers that show it: blocklist subscriptions.
    pub async fn send_detailed(
        &self,
        timeout: Duration,
        req: reqwest::Request,
    ) -> Result<reqwest::Response, RouteSendError> {
        let client = match self.client(timeout) {
            Ok(c) => c,
            Err(CheckError::RouteDown) => return Err(RouteSendError::RouteDown),
            // The client couldn't be built.
            Err(_) => return Err(RouteSendError::Net(NetError::Http)),
        };
        client.send_detailed(req).await
    }
}

/// Why a request through the route didn't get an answer.
#[derive(Debug)]
pub enum RouteSendError {
    /// The configured route can't be used now; nothing went out.
    RouteDown,
    Net(NetError),
}

/// The client for `route`, names resolved by `inner` (through [`OnLink`]
/// when the route has a link's `families`).
fn build(
    route: &Route,
    families: Option<Families>,
    inner: Arc<dyn Resolve>,
    timeout: Duration,
) -> Result<RouteClient, CheckError> {
    let (resolver, off_link) = resolver(families, inner);
    let client =
        GuardedClient::with_route(NetPolicy::notification(false), timeout, resolver, route)
            .map_err(|e| match e {
                RouteError::Build => CheckError::Network,
                _ => CheckError::RouteDown,
            })?;
    Ok(RouteClient { client, off_link })
}

/// A client for one request through the update route: its flag isn't
/// cleared, so it's built anew for each request ([`UpdateRoute::send`]).
struct RouteClient {
    client: GuardedClient,
    /// Set when the link's families left a name no address
    /// ([`OnLink`]).
    off_link: Option<Arc<AtomicBool>>,
}

impl RouteClient {
    /// [`Self::send_detailed`], as update traffic reads it (tests).
    #[cfg(test)]
    async fn send(&self, req: reqwest::Request) -> Result<reqwest::Response, CheckError> {
        self.send_detailed(req).await.map_err(|e| match e {
            RouteSendError::RouteDown => CheckError::RouteDown,
            RouteSendError::Net(e) => e.into(),
        })
    }

    /// Sends `req`. A name the route's link can't reach in any of its
    /// families is the route being down ([`RouteSendError::RouteDown`]),
    /// not a lookup failure.
    async fn send_detailed(
        &self,
        req: reqwest::Request,
    ) -> Result<reqwest::Response, RouteSendError> {
        self.client.send(req).await.map_err(|e| match e {
            NetError::Resolve
                if self
                    .off_link
                    .as_ref()
                    .is_some_and(|f| f.load(Ordering::Relaxed)) =>
            {
                RouteSendError::RouteDown
            }
            e => RouteSendError::Net(e),
        })
    }
}

/// The client route that binds to `iface`, whose link is `link`.
#[cfg(target_os = "linux")]
fn bound(iface: &Interface, _link: &Link) -> Result<Route, Down> {
    Ok(Route::Interface(iface.name().to_owned()))
}

/// Off Linux no client is built for an interface route: the request is
/// refused, as the HTTP tracker client's is.
#[cfg(not(target_os = "linux"))]
fn bound(_iface: &Interface, _link: &Link) -> Result<Route, Down> {
    Err(Down::Unsupported)
}

/// The address families a link has an address in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Families {
    v4: bool,
    v6: bool,
}

impl Families {
    fn of(link: &Link) -> Families {
        Families {
            v4: link.addrs.iter().any(IpAddr::is_ipv4),
            v6: link.addrs.iter().any(IpAddr::is_ipv6),
        }
    }

    fn has(self, ip: IpAddr) -> bool {
        if ip.is_ipv4() { self.v4 } else { self.v6 }
    }
}

/// The resolver for a route: `inner`, through [`OnLink`] when the route is
/// bound to a link, with the flag [`OnLink`] sets.
fn resolver(
    families: Option<Families>,
    inner: Arc<dyn Resolve>,
) -> (Arc<dyn Resolve>, Option<Arc<AtomicBool>>) {
    match families {
        Some(families) => {
            let off_link = Arc::new(AtomicBool::new(false));
            let on_link = OnLink {
                inner,
                families,
                off_link: off_link.clone(),
            };
            (Arc::new(on_link), Some(off_link))
        }
        None => (inner, None),
    }
}

/// Answers only in the address families the bound link has an address
/// in, so every connection leaves from one of the link's own addresses.
/// A name with answers but none left doesn't resolve and sets `off_link`,
/// so the request shows the route as down. The address policy then
/// checks what's left (`resolve_checked`): only those answers can be
/// dialled.
struct OnLink {
    inner: Arc<dyn Resolve>,
    families: Families,
    off_link: Arc<AtomicBool>,
}

impl Resolve for OnLink {
    fn resolve<'a>(&'a self, host: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            let all = self.inner.resolve(host).await?;
            let some = !all.is_empty();
            let left: Vec<IpAddr> = all
                .into_iter()
                .filter(|ip| self.families.has(*ip))
                .collect();
            if some && left.is_empty() {
                self.off_link.store(true, Ordering::Relaxed);
            }
            Ok(left)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn wg0() -> Interface {
        Interface::parse("wg0").unwrap()
    }

    fn up() -> Result<Link, Down> {
        Ok(Link {
            index: Some(7),
            addrs: vec![
                IpAddr::V4(Ipv4Addr::new(10, 2, 0, 2)),
                IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 2)),
            ],
        })
    }

    /// With no interface set, requests take the system's route.
    #[test]
    fn no_interface_is_the_system_route() {
        let none: Result<Option<Interface>, ()> = Ok(None);
        assert_eq!(UpdateRoute::from_config(none).now(), Ok(Route::Direct));
        assert!(UpdateRoute::direct().client(Duration::from_secs(5)).is_ok());
    }

    /// With an interface set and up on Linux, the route is bound to it,
    /// never the system's.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_interface_that_is_up_binds_the_route() {
        let route = UpdateRoute::interface(wg0(), |_| up());
        assert_eq!(route.now(), Ok(Route::Interface("wg0".into())));
        assert!(route.client(Duration::from_secs(5)).is_ok());
    }

    /// Anywhere else (Windows included), an interface that's up still
    /// refuses: no client is built, so nothing goes out another way.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn an_interface_that_is_up_refuses_where_a_client_cant_be_pinned() {
        let route = UpdateRoute::interface(wg0(), |_| up());
        assert_eq!(route.now(), Err(Down::Unsupported));
        assert_eq!(
            route.client(Duration::from_secs(5)).err(),
            Some(CheckError::RouteDown)
        );
    }

    /// A name answers only in the families the bound link has an address
    /// in: an IPv4-only link drops IPv6 answers, and a name with only IPv6
    /// answers resolves to nothing. With no link, every answer stays.
    #[tokio::test]
    async fn names_resolve_only_to_the_links_families() {
        struct Table;
        impl Resolve for Table {
            fn resolve<'a>(&'a self, host: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
                let v4 = IpAddr::V4(Ipv4Addr::new(140, 82, 112, 3));
                let v6 = IpAddr::V6(Ipv6Addr::new(0x2606, 0x50c0, 0, 0, 0, 0, 0, 0x154));
                let answer = match host {
                    "both.example" => vec![v6, v4],
                    _ => vec![v6],
                };
                Box::pin(async move { Ok(answer) })
            }
        }
        let v4_only = Families::of(&Link {
            index: Some(7),
            addrs: vec![IpAddr::V4(Ipv4Addr::new(10, 2, 0, 2))],
        });
        assert_eq!(
            v4_only,
            Families {
                v4: true,
                v6: false
            }
        );
        let (on_link, off_link) = resolver(Some(v4_only), Arc::new(Table));
        let off_link = off_link.expect("a bound route's flag");
        assert_eq!(
            on_link.resolve("both.example").await.unwrap(),
            vec![IpAddr::V4(Ipv4Addr::new(140, 82, 112, 3))]
        );
        assert!(!off_link.load(Ordering::Relaxed));
        assert!(on_link.resolve("v6.example").await.unwrap().is_empty());
        assert!(off_link.load(Ordering::Relaxed));
        let (unbound, none) = resolver(None, Arc::new(Table));
        assert!(none.is_none());
        assert_eq!(unbound.resolve("both.example").await.unwrap().len(), 2);
        let dual = Families::of(&up().unwrap());
        assert_eq!(dual, Families { v4: true, v6: true });
    }

    /// A request to a name the link has no family for is refused as the
    /// route being down; a name that doesn't resolve at all stays a
    /// network failure.
    #[tokio::test]
    async fn a_name_off_the_links_families_is_the_route_down() {
        struct Table;
        impl Resolve for Table {
            fn resolve<'a>(&'a self, host: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
                let answer = match host {
                    "v6.example" => {
                        vec![IpAddr::V6(Ipv6Addr::new(
                            0x2606, 0x50c0, 0, 0, 0, 0, 0, 0x154,
                        ))]
                    }
                    _ => Vec::new(),
                };
                Box::pin(async move { Ok(answer) })
            }
        }
        let v4_only = Families {
            v4: true,
            v6: false,
        };
        let get = |url: &str| {
            reqwest::Request::new(reqwest::Method::GET, reqwest::Url::parse(url).unwrap())
        };
        let client = build(
            &Route::Direct,
            Some(v4_only),
            Arc::new(Table),
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(
            client.send(get("https://v6.example/")).await.err(),
            Some(CheckError::RouteDown)
        );
        let client = build(
            &Route::Direct,
            Some(v4_only),
            Arc::new(Table),
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(
            client.send(get("https://none.example/")).await.err(),
            Some(CheckError::Network)
        );
    }

    /// The route bound to a link carries the link's families to the
    /// resolver; the system's route carries none.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_bound_route_carries_its_links_families() {
        let route = UpdateRoute::interface(wg0(), |_| {
            Ok(Link {
                index: Some(7),
                addrs: vec![IpAddr::V4(Ipv4Addr::new(10, 2, 0, 2))],
            })
        });
        assert_eq!(
            route.pick(),
            Ok((
                Route::Interface("wg0".into()),
                Some(Families {
                    v4: true,
                    v6: false
                })
            ))
        );
        assert_eq!(UpdateRoute::direct().pick(), Ok((Route::Direct, None)));
    }

    /// An interface that's down, missing or without an address refuses
    /// the request: no client is built, so nothing can go out another way.
    #[test]
    fn an_interface_that_is_not_usable_refuses() {
        for down in [Down::Down, Down::Missing, Down::NoAddress] {
            let route = UpdateRoute::interface(wg0(), move |_| Err(down));
            assert_eq!(route.now(), Err(down));
            assert_eq!(
                route.client(Duration::from_secs(5)).err(),
                Some(CheckError::RouteDown)
            );
        }
    }

    /// An interface the configuration can't read refuses every request.
    #[test]
    fn an_unreadable_interface_refuses() {
        let route = UpdateRoute::from_config::<&str>(Err("unreadable"));
        assert!(route.now().is_err());
        assert_eq!(
            route.client(Duration::from_secs(5)).err(),
            Some(CheckError::RouteDown)
        );
    }

    /// The interface is looked at for each request, so a change in its
    /// state applies to the next one.
    #[test]
    fn the_interface_is_read_for_each_request() {
        let looks = Arc::new(AtomicUsize::new(0));
        let seen = looks.clone();
        let route = UpdateRoute::interface(wg0(), move |_| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                up()
            } else {
                Err(Down::Down)
            }
        });
        let first = route.now();
        assert_eq!(route.now(), Err(Down::Down));
        assert_eq!(looks.load(Ordering::SeqCst), 2);
        if cfg!(target_os = "linux") {
            assert!(first.is_ok());
        }
    }
}
