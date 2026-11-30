//! Which way update traffic leaves (§12.2: "through the egress settings",
//! §5): the crawl interface (`dht.interface`, or `crawler.interface` as
//! the configuration loads it) when one is set, else the system's route.
//!
//! - **No interface:** [`Route::Direct`].
//! - **An interface:** it's looked at before every request
//!   ([`iface::check`]). Up, the request's client is bound to it, as the
//!   other guarded fetchers bind theirs ([`GuardedClient::with_route`]):
//!   [`Route::Interface`] on Linux (`SO_BINDTODEVICE`), and on Windows
//!   [`Route::BindAddress`] to its address, IPv4 first (the strong host
//!   model pins the interface owning it). Down, missing, without an
//!   address, or on a platform that can't bind to one, the request is
//!   refused ([`CheckError::RouteDown`]); it never goes another way.
//! - **An interface the configuration can't read:** every request is
//!   refused.

use std::sync::Arc;
use std::time::Duration;

use lodestar_integrations::net::{GuardedClient, NetPolicy, Route, RouteError, SystemResolver};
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

    /// The route for one request, read now. `Err` when the configured
    /// route can't be used: the request doesn't go out.
    pub fn now(&self) -> Result<Route, Down> {
        match &self.0 {
            Kind::Direct => Ok(Route::Direct),
            Kind::Interface { iface, probe } => bound(iface, &probe(iface)?),
            Kind::Unusable => Err(Down::Missing),
            #[cfg(test)]
            Kind::Fixed(_) => Ok(Route::Direct),
        }
    }

    /// A client for one request, public addresses only, through
    /// [`now`](Self::now)'s route, each request bounded by `timeout`.
    pub fn client(&self, timeout: Duration) -> Result<GuardedClient, CheckError> {
        #[cfg(test)]
        if let Kind::Fixed(client) = &self.0 {
            return Ok(client.clone());
        }
        let route = self.now().map_err(|_| CheckError::RouteDown)?;
        GuardedClient::with_route(
            NetPolicy::notification(false),
            timeout,
            Arc::new(SystemResolver),
            &route,
        )
        .map_err(|e| match e {
            RouteError::Build => CheckError::Network,
            _ => CheckError::RouteDown,
        })
    }
}

/// The client route that binds to `iface`, whose link is `link`.
#[cfg(target_os = "linux")]
fn bound(iface: &Interface, _link: &Link) -> Result<Route, Down> {
    Ok(Route::Interface(iface.name().to_owned()))
}

/// The client route that binds to `iface`, whose link is `link`: its
/// first address, IPv4 first ([`Link::addrs`]' order).
#[cfg(windows)]
fn bound(_iface: &Interface, link: &Link) -> Result<Route, Down> {
    link.addrs
        .first()
        .map(|ip| Route::BindAddress(*ip))
        .ok_or(Down::NoAddress)
}

/// Nowhere else can a client be bound to an interface.
#[cfg(not(any(target_os = "linux", windows)))]
fn bound(_iface: &Interface, _link: &Link) -> Result<Route, Down> {
    Err(Down::Unsupported)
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

    /// With an interface set and up, the route is bound to it, never the
    /// system's; where a client can't be bound to one, nothing goes out.
    #[test]
    fn an_interface_that_is_up_binds_the_route() {
        let route = UpdateRoute::interface(wg0(), |_| up());
        let got = route.now();
        if cfg!(target_os = "linux") {
            assert_eq!(got, Ok(Route::Interface("wg0".into())));
        } else if cfg!(windows) {
            assert_eq!(
                got,
                Ok(Route::BindAddress(IpAddr::V4(Ipv4Addr::new(10, 2, 0, 2))))
            );
        } else {
            assert_eq!(got, Err(Down::Unsupported));
        }
        assert_ne!(got, Ok(Route::Direct));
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
        if cfg!(any(target_os = "linux", windows)) {
            assert!(first.is_ok());
        }
    }
}
