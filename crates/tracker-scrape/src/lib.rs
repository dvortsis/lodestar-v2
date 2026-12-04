//! Tracker scrapes (architecture §3, §7, §15): seeders, leechers and
//! completed counts for batches of info hashes, over UDP (BEP 15) or HTTP
//! (BEP 48).
//!
//! This crate is the protocol only. Choosing which hashes to scrape, rate
//! limits, backoff and ban handling belong to the scrape scheduler. One
//! call is one request to one tracker: [`Tracker::scrape`] returns the
//! counts in request order, `None` for a hash the tracker left out.
//!
//! Every reply is untrusted. The parsers ([`udp::parse_response`],
//! [`http::parse_scrape`]) are pure, bounded and fuzzed, and a reply that
//! doesn't match its request (wrong transaction, more entries than asked
//! for, an oversized body) is rejected rather than half-used.
//!
//! A scrape announces nothing: our address never enters a swarm's peer
//! list. The tracker does learn which hashes we asked about, so private
//! torrents must never be scraped on public trackers (the scheduler's
//! rule, §18.7).

mod address;
pub mod full;
pub mod http;
pub mod udp;

#[cfg(feature = "testing")]
pub mod testing;

use std::fmt;
use std::io;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use lodestar_metainfo::InfoHash;

pub use crate::address::{Scheme, TrackerUrl, UrlError};
pub use crate::http::{HttpConfig, HttpTracker};
pub use crate::udp::{UdpConfig, UdpTracker};

static LOOKUPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn looked_up() {
    LOOKUPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Names this process's scrapers sent to the system resolver, for tests
/// that show a scraper limited to an interface sends none (X-vpn-bind).
pub fn lookups() -> u64 {
    LOOKUPS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Addresses a scrape must never reach: the subscribed IP blocklists
/// (§20.13), the same check the DHT and the fetch pool make.
#[derive(Clone)]
pub struct Deny(pub Arc<dyn Fn(IpAddr) -> bool + Send + Sync>);

impl Deny {
    pub fn denies(&self, ip: IpAddr) -> bool {
        (self.0)(ip)
    }
}

impl fmt::Debug for Deny {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Deny(..)")
    }
}

pub(crate) fn denied(deny: Option<&Deny>, ip: IpAddr) -> bool {
    deny.is_some_and(|d| d.denies(ip))
}

/// Suffixes public DNS never answers for: names under them are on the
/// user's own network.
const LAN_SUFFIXES: [&str; 5] = [".lan", ".local", ".home.arpa", ".internal", ".localdomain"];

/// Whether `host` names a machine on the user's own network: a single
/// label, or a name under a suffix public DNS doesn't serve. An address is
/// never a name.
pub(crate) fn lan_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return false;
    }
    !host.contains('.') || LAN_SUFFIXES.iter().any(|s| host.ends_with(s))
}

/// Whether `ip` is a public address (any special range refused).
pub(crate) fn public(ip: IpAddr) -> bool {
    lodestar_network_policy::allows(std::net::SocketAddr::new(ip, 1), false)
}

/// Whether `ip` is on a private network: RFC 1918, or IPv6 unique-local
/// (`fc00::/7`). Loopback, link-local, unspecified and every other special
/// range are not.
pub(crate) fn private_network(ip: IpAddr) -> bool {
    match lodestar_network_policy::normalize(std::net::SocketAddr::new(ip, 1)).ip() {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// The answers a tracker's name may be reached at, over UDP or HTTP: its
/// public addresses, and for a name on the user's own network
/// ([`lan_name`]) its private-network ones too, less blocklisted ones.
/// Loopback, link-local and every other special range never are. None
/// left from a non-empty answer is an error naming why.
pub(crate) fn reachable(
    host: &str,
    all: Vec<std::net::SocketAddr>,
    deny: Option<&Deny>,
) -> Result<Vec<std::net::SocketAddr>> {
    let lan = lan_name(host);
    let open: Vec<std::net::SocketAddr> = all
        .iter()
        .copied()
        .filter(|a| public(a.ip()) || lan && private_network(a.ip()))
        .collect();
    if open.is_empty() && !all.is_empty() {
        return Err(Error::NotPublic);
    }
    let allowed: Vec<std::net::SocketAddr> = open
        .iter()
        .copied()
        .filter(|a| !denied(deny, a.ip()))
        .collect();
    if allowed.is_empty() && !open.is_empty() {
        return Err(Error::Denied);
    }
    Ok(allowed)
}

/// One hash's counts as a tracker reported them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    pub seeders: u32,
    /// Completed downloads (`downloaded` in BEP 48).
    pub completed: u32,
    pub leechers: u32,
}

impl Counts {
    /// Whether the tracker knows the swarm. Trackers such as opentracker
    /// answer zeros for hashes they've never seen, so only a non-zero
    /// answer counts as "reporting" (§15).
    pub fn is_reporting(&self) -> bool {
        self.seeders > 0 || self.completed > 0 || self.leechers > 0
    }
}

/// A tracker's answer to one scrape request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reply {
    /// In request order; `None` where the tracker gave no entry.
    pub counts: Vec<Option<Counts>>,
    /// The tracker asked us to wait this long before scraping it again
    /// (BEP 48 `min_request_interval`).
    pub retry_after: Option<Duration>,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// No answer within the deadline, after retries.
    Timeout,
    /// The host name didn't resolve.
    Resolve,
    /// Every address of the tracker is on a blocklist.
    Denied,
    /// Every address a tracker's name resolved to is a private, loopback
    /// or other non-public one ([`http::client`]).
    NotPublic,
    Io(io::Error),
    /// The tracker refused with a message (UDP error action, HTTP
    /// `failure reason`). Rate limits and bans usually arrive this way.
    Refused(String),
    /// A non-200 HTTP status.
    Status(u16),
    /// A reply that breaks the protocol or doesn't match the request.
    Protocol(&'static str),
    /// The reply body passed the size cap.
    TooLarge,
    /// The request had no hashes, or more than one request may carry.
    BadRequest(&'static str),
    Http(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Timeout => f.write_str("tracker timed out"),
            Error::Resolve => f.write_str("tracker host did not resolve"),
            Error::Denied => f.write_str("tracker address is blocklisted"),
            Error::NotPublic => f.write_str("tracker name resolved to no public address"),
            Error::Io(e) => write!(f, "tracker i/o: {e}"),
            Error::Refused(m) => write!(f, "tracker refused: {m}"),
            Error::Status(s) => write!(f, "tracker returned HTTP {s}"),
            Error::Protocol(what) => write!(f, "tracker protocol error: {what}"),
            Error::TooLarge => f.write_str("tracker reply too large"),
            Error::BadRequest(what) => write!(f, "bad scrape request: {what}"),
            Error::Http(e) => write!(f, "tracker http: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Longest tracker message kept, in characters: enough to read a rate
/// limit notice, not enough to fill logs with whatever a tracker sends.
pub(crate) const MAX_MESSAGE: usize = 200;

pub(crate) fn message(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_MESSAGE)
        .collect()
}

/// A tracker of either kind.
#[derive(Debug)]
pub enum Tracker {
    Udp(UdpTracker),
    Http(HttpTracker),
}

impl Tracker {
    /// A client for `url`. HTTP trackers share `client` (see
    /// [`http::client`]); `None` when the URL has no scrape convention.
    pub fn new(
        url: &TrackerUrl,
        udp: UdpConfig,
        http: HttpConfig,
        client: &reqwest::Client,
    ) -> Option<Tracker> {
        Some(match url.scheme() {
            Scheme::Udp => Tracker::Udp(UdpTracker::new(url.host(), url.port(), udp)),
            Scheme::Http | Scheme::Https => {
                Tracker::Http(HttpTracker::new(url.scrape_url()?, http, client.clone()))
            }
        })
    }

    /// Most hashes one request may carry.
    pub fn max_hashes(&self) -> usize {
        match self {
            Tracker::Udp(_) => udp::MAX_HASHES,
            Tracker::Http(t) => t.max_hashes(),
        }
    }

    pub async fn scrape(&mut self, hashes: &[InfoHash]) -> Result<Reply> {
        match self {
            Tracker::Udp(t) => t.scrape(hashes).await,
            Tracker::Http(t) => t.scrape(hashes).await,
        }
    }
}

pub(crate) fn check_batch(hashes: &[InfoHash], max: usize) -> Result<()> {
    if hashes.is_empty() {
        return Err(Error::BadRequest("no hashes"));
    }
    if hashes.len() > max {
        return Err(Error::BadRequest("too many hashes for one request"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reporting_needs_a_non_zero_count() {
        assert!(!Counts::default().is_reporting());
        for c in [
            Counts {
                seeders: 1,
                ..Counts::default()
            },
            Counts {
                completed: 1,
                ..Counts::default()
            },
            Counts {
                leechers: 1,
                ..Counts::default()
            },
        ] {
            assert!(c.is_reporting());
        }
    }

    #[test]
    fn messages_are_bounded_and_printable() {
        let m = message(b"rate \x1b[31mlimited\n");
        assert_eq!(m, "rate [31mlimited");
        assert_eq!(message(&[b'x'; 1000]).len(), MAX_MESSAGE);
        assert_eq!(message(&[0xff, b'a']), "\u{fffd}a");
    }
}
