//! The peer check: who holds the other end of a connection on this
//! machine, asked once a connection is made and ahead of anything being sent
//! on it.
//!
//! A [`PeerCheck`] is handed both ends of every new plain connection a
//! [`super::GuardedClient`] makes. The check decides which peers concern it
//! (Lodestar's sets one that looks only at this machine's own addresses:
//! loopback and the host's interface addresses) and refuses a peer it
//! doesn't trust with a [`ListenerRefusal`]. A refused connection is
//! closed with nothing written to it.
//!
//! - **Set once per process** ([`set_peer_check`]), like the loopback gate,
//!   for every client that doesn't carry its own. With none set, nothing is
//!   checked.
//! - **Per connection:** a pooled connection is checked when it's made and
//!   not again for each request it carries.
//! - **TLS connections aren't checked:** the certificate identifies the
//!   server.
//! - **A SOCKS5 route:** its proxy's handshake carries the proxy's
//!   credentials and the destination, and completes inside the connector,
//!   so a proxy on this machine is judged by its listener ahead of each
//!   request ([`PeerCheck::listener`]), and its connection once made. The
//!   destination behind it is judged by its address ahead of connecting
//!   ([`super::GuardedClient`]).
//! - A connection whose two ends can't be read is refused as
//!   [`ListenerRefusal::Unverified`] whenever a check applies.

use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::SystemTime;

use hyper_util::client::legacy::connect::{Connection, HttpInfo};

use crate::BoxFuture;

/// Why a peer isn't sent anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListenerRefusal {
    /// Another account on this computer holds the other end, or a
    /// companion Lodestar runs does.
    Untrusted,
    /// Who holds the other end can't be told.
    Unverified,
}

impl ListenerRefusal {
    /// The stable code for this refusal, as the companion manager's own
    /// refusals name it.
    pub fn code(self) -> &'static str {
        match self {
            ListenerRefusal::Untrusted => "listener_untrusted",
            ListenerRefusal::Unverified => "listener_unverified",
        }
    }

    /// What it tells you, in every error that carries it.
    pub fn message(self) -> &'static str {
        match self {
            ListenerRefusal::Untrusted => LISTENER_UNTRUSTED,
            ListenerRefusal::Unverified => LISTENER_UNVERIFIED,
        }
    }
}

/// What a connection to a listener under another account tells you.
pub const LISTENER_UNTRUSTED: &str = "Another account on this computer, or a companion Lodestar runs, is listening on this address, so Lodestar won't send credentials there. Make sure the app is running and is the only one on this port. Run it under Lodestar's account or as a service, or add it by its HTTPS address.";

/// What a connection to a listener that can't be told tells you.
pub const LISTENER_UNVERIFIED: &str = "Lodestar can't tell which program is listening on this address, so it won't send credentials there. If the app runs in a container, enter the container's own address on its network, or use the app's HTTPS address. If a companion runs under the same account as the app, run Lodestar under an account of its own.";

/// Decides whether a connection's peer may be sent anything.
pub trait PeerCheck: Send + Sync {
    /// Whether the connection from `local` to `peer`, begun at `since`,
    /// may carry a request. A peer the check doesn't concern itself with is
    /// `Ok`.
    fn check(
        &self,
        local: SocketAddr,
        peer: SocketAddr,
        since: SystemTime,
    ) -> BoxFuture<'_, Result<(), ListenerRefusal>>;

    /// Whether `ip` is one of this machine's own addresses: what a
    /// destination behind a SOCKS5 proxy is refused for, since the proxy,
    /// when it runs here, would connect to it out of the check's sight.
    fn is_local(&self, ip: IpAddr) -> bool;

    /// Whether the listener at `addr` may be handed anything ahead of a
    /// connection to it: a SOCKS5 proxy's, whose handshake carries its
    /// credentials and the destination. An address the check doesn't
    /// concern itself with, or one nothing listens on, is `Ok`.
    fn listener(&self, addr: SocketAddr) -> BoxFuture<'_, Result<(), ListenerRefusal>>;

    /// [`listener`](Self::listener) again, ahead of the first byte on the
    /// connection from `local` to `peer`, begun at `since`. Where nothing
    /// listens at `peer` any more, whoever holds the connection's other end
    /// is judged instead, as [`check`](Self::check) does: it's `Ok` only
    /// when nothing on this machine has it (a container's published port).
    fn connected(
        &self,
        local: SocketAddr,
        peer: SocketAddr,
        since: SystemTime,
    ) -> BoxFuture<'_, Result<(), ListenerRefusal>>;
}

static PROCESS: OnceLock<Arc<dyn PeerCheck>> = OnceLock::new();

/// The process's peer check was set already: it's set once and never
/// swapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCheckAlreadySet;

impl fmt::Display for PeerCheckAlreadySet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the peer check is already set")
    }
}

impl std::error::Error for PeerCheckAlreadySet {}

/// Sets the process's peer check, for every client that doesn't carry its
/// own. Once only: a second call is refused and leaves the first in place.
pub fn set_peer_check(check: Arc<dyn PeerCheck>) -> Result<(), PeerCheckAlreadySet> {
    PROCESS.set(check).map_err(|_| PeerCheckAlreadySet)
}

/// Whether the process's peer check is set.
pub fn peer_check_is_set() -> bool {
    PROCESS.get().is_some()
}

/// Which check a client's connections take.
#[derive(Clone, Default)]
pub(crate) enum PeerSlot {
    /// The process's, when one is set.
    #[default]
    Process,
    /// The client's own.
    Own(Arc<dyn PeerCheck>),
    /// None.
    Off,
}

impl fmt::Debug for PeerSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PeerSlot::Process => "Process",
            PeerSlot::Own(_) => "Own",
            PeerSlot::Off => "Off",
        })
    }
}

impl PeerSlot {
    /// The check that applies at this moment, if any.
    pub(crate) fn get(&self) -> Option<Arc<dyn PeerCheck>> {
        match self {
            PeerSlot::Process => PROCESS.get().cloned(),
            PeerSlot::Own(c) => Some(Arc::clone(c)),
            PeerSlot::Off => None,
        }
    }
}

/// The connector layer that asks the check of each new connection.
#[derive(Clone, Debug)]
pub(super) struct PeerLayer {
    pub(super) slot: PeerSlot,
}

impl<S> tower_layer::Layer<S> for PeerLayer {
    type Service = PeerService<S>;

    fn layer(&self, inner: S) -> PeerService<S> {
        PeerService {
            inner,
            slot: self.slot.clone(),
        }
    }
}

/// [`PeerLayer`]'s service.
#[derive(Clone, Debug)]
pub(super) struct PeerService<S> {
    inner: S,
    slot: PeerSlot,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl<S, R> tower_service::Service<R> for PeerService<S>
where
    S: tower_service::Service<R, Error = BoxError>,
    S::Response: Connection + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: R) -> Self::Future {
        // When the connection began, so the check can tell a process that
        // came after it.
        let since = SystemTime::now();
        let connecting = self.inner.call(req);
        let check = self.slot.get();
        Box::pin(async move {
            let conn = connecting.await?;
            let Some(check) = check else {
                return Ok(conn);
            };
            let mut extras = http::Extensions::new();
            conn.connected().get_extras(&mut extras);
            if extras.get::<reqwest::tls::TlsInfo>().is_some() {
                return Ok(conn);
            }
            let verdict = match extras.get::<HttpInfo>() {
                Some(info) => {
                    check
                        .check(info.local_addr(), info.remote_addr(), since)
                        .await
                }
                None => Err(ListenerRefusal::Unverified),
            };
            match verdict {
                Ok(()) => Ok(conn),
                // Dropping the connection closes it unwritten.
                Err(why) => Err(Box::new(super::NetError::Listener(why)) as BoxError),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_have_their_codes_and_words() {
        assert_eq!(ListenerRefusal::Untrusted.code(), "listener_untrusted");
        assert_eq!(ListenerRefusal::Unverified.code(), "listener_unverified");
        assert!(ListenerRefusal::Untrusted.message().contains("credentials"));
        assert!(
            ListenerRefusal::Unverified
                .message()
                .contains("HTTPS address")
        );
        assert!(PeerSlot::Off.get().is_none());
        assert_eq!(format!("{:?}", PeerSlot::default()), "Process");
    }
}
