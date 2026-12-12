//! Warm-restart state: `data/dht/state.bin` (architecture §4, §5).
//!
//! Holds our node ids, the last external IP seen in BEP 42 `ip` fields and
//! the good nodes from the routing tables, so a restart rejoins the DHT
//! through known-good nodes instead of only the public routers.
//!
//! The format is a canonical bencode dictionary, versioned:
//!
//! ```text
//! { "ids": <20-byte ids, concatenated>, "iface": <32 bytes, v2 only>,
//!   "ip": <4 or 16 bytes>, "nodes": <compact IPv4 nodes>,
//!   "nodes6": <compact IPv6 nodes>, "v": 1 or 2 }
//! ```
//!
//! X-vpn-node-id-reset: version 2 is a state saved by a crawl pinned to a
//! network interface, and `iface` names that interface by a digest
//! ([`Binding`]). A state saved with no interface is still written as
//! version 1, without `iface`, exactly as before, and every version 1 file
//! reads as saved with no interface. An older binary refuses version 2
//! (`UnsupportedVersion`) and starts cold, so it never reuses ids saved
//! behind an interface on another route. A state is only used by a run
//! whose binding is the same ([`State::fits`]).
//!
//! Writes go to a temporary file that is synced and renamed over the old
//! one, so a crash never leaves a torn file. A missing or unreadable file
//! just means a cold start.

use std::fmt;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

use lodestar_bencode::{self as bencode, DecodeOptions, Encoder, Value};
use lodestar_network_policy::iface::Interface;
use sha2::{Digest, Sha256};

use crate::compact::{self, CompactNodes, NodeId, NodeInfo};

/// A state saved with no crawl interface.
pub const VERSION: i64 = 1;
/// A state saved by a crawl pinned to an interface: [`VERSION`] plus
/// `iface`.
pub const VERSION_PINNED: i64 = 2;
/// More than enough to rejoin; bounds file size and load work.
pub const MAX_NODES: usize = 4096;
pub const MAX_IDS: usize = 64;
const MAX_FILE: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct State {
    pub ids: Vec<NodeId>,
    pub external_ip: Option<IpAddr>,
    pub nodes: Vec<NodeInfo>,
    /// The crawl interface the state was saved under; `None` for a run
    /// that could use any route, and for every file an older version wrote.
    pub iface: Option<Binding>,
}

/// Which crawl interface a state was saved under, as a digest of its name
/// so the file doesn't name it. Names are compared byte for byte, so a
/// name that only differs in case (the same adapter on Windows) is another
/// binding: that costs a fresh id, never a reused one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Binding([u8; 32]);

impl Binding {
    pub fn of(iface: &Interface) -> Binding {
        let mut h = Sha256::new();
        h.update(b"lodestar dht-state iface\0");
        h.update(iface.name().as_bytes());
        Binding(h.finalize().into())
    }
}

impl fmt::Debug for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Binding(..)")
    }
}

#[derive(Debug)]
#[non_exhaustive]
pub enum StateError {
    Io(io::Error),
    Corrupt(&'static str),
    UnsupportedVersion(i64),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StateError::Io(e) => write!(f, "dht state: {e}"),
            StateError::Corrupt(what) => write!(f, "dht state: corrupt ({what})"),
            StateError::UnsupportedVersion(v) => write!(f, "dht state: unsupported version {v}"),
        }
    }
}

impl std::error::Error for StateError {}

impl From<io::Error> for StateError {
    fn from(e: io::Error) -> Self {
        StateError::Io(e)
    }
}

impl State {
    /// Serializes, keeping at most [`MAX_IDS`] ids and [`MAX_NODES`] nodes.
    pub fn encode(&self) -> Vec<u8> {
        let nodes = &self.nodes[..self.nodes.len().min(MAX_NODES)];
        let ids: Vec<u8> = self.ids.iter().take(MAX_IDS).flat_map(|id| id.0).collect();
        let mut out = Vec::new();
        Encoder::new(&mut out).dict(|d| {
            d.entry(b"ids").bytes(&ids);
            if let Some(Binding(digest)) = &self.iface {
                d.entry(b"iface").bytes(digest);
            }
            match self.external_ip {
                Some(IpAddr::V4(ip)) => d.entry(b"ip").bytes(&ip.octets()),
                Some(IpAddr::V6(ip)) => d.entry(b"ip").bytes(&ip.octets()),
                None => {}
            }
            d.entry(b"nodes")
                .bytes(&compact::encode_nodes(nodes, false));
            d.entry(b"nodes6")
                .bytes(&compact::encode_nodes(nodes, true));
            d.entry(b"v").int(match self.iface {
                None => VERSION,
                Some(_) => VERSION_PINNED,
            });
        });
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<State, StateError> {
        if bytes.len() > MAX_FILE {
            return Err(StateError::Corrupt("too large"));
        }
        let limits = bencode::Limits {
            max_depth: 2,
            max_items: 16,
        };
        let value = bencode::decode_with(bytes, &DecodeOptions::strict().with_limits(limits))
            .map_err(|_| StateError::Corrupt("not canonical bencode"))?;
        let d = value
            .as_dict()
            .ok_or(StateError::Corrupt("not a dictionary"))?;
        let pinned = match d.get(b"v").and_then(Value::as_int) {
            Some(VERSION) => false,
            Some(VERSION_PINNED) => true,
            Some(v) => return Err(StateError::UnsupportedVersion(v)),
            None => return Err(StateError::Corrupt("missing version")),
        };
        let field = |key: &[u8]| d.get(key).and_then(Value::as_bytes).unwrap_or_default();

        // Version 2 always names its interface and version 1 never does, so
        // a file decodes to one binding only and re-encodes to itself.
        let iface = match (pinned, d.get(b"iface")) {
            (false, None) => None,
            (true, Some(v)) => match v.as_bytes().map(<[u8; 32]>::try_from) {
                Some(Ok(digest)) => Some(Binding(digest)),
                _ => return Err(StateError::Corrupt("iface")),
            },
            _ => return Err(StateError::Corrupt("iface")),
        };

        let ids_raw = field(b"ids");
        if ids_raw.len() % 20 != 0 || ids_raw.len() / 20 > MAX_IDS {
            return Err(StateError::Corrupt("ids"));
        }
        let ids = ids_raw
            .chunks_exact(20)
            .map(|c| NodeId(c.try_into().expect("20 bytes")))
            .collect();

        let external_ip = match field(b"ip") {
            [] => None,
            ip if ip.len() == 4 => Some(IpAddr::V4(Ipv4Addr::from(
                <[u8; 4]>::try_from(ip).expect("4 bytes"),
            ))),
            ip if ip.len() == 16 => Some(IpAddr::V6(Ipv6Addr::from(
                <[u8; 16]>::try_from(ip).expect("16 bytes"),
            ))),
            _ => return Err(StateError::Corrupt("ip")),
        };

        let v4 = CompactNodes::v4(field(b"nodes")).ok_or(StateError::Corrupt("nodes"))?;
        let v6 = CompactNodes::v6(field(b"nodes6")).ok_or(StateError::Corrupt("nodes6"))?;
        if v4.len() + v6.len() > MAX_NODES {
            return Err(StateError::Corrupt("too many nodes"));
        }
        let nodes = v4.iter().chain(v6.iter()).collect();
        Ok(State {
            ids,
            external_ip,
            nodes,
            iface,
        })
    }

    /// Whether a run on `iface` (`None`: any route) may use this state.
    /// Ids, the external address and the nodes were all learned on the
    /// binding the state was saved under; on another route they would tie
    /// that route's address to this one (BEP 42 ids are derived from the
    /// address they were made for), so a run on another binding starts
    /// cold instead.
    pub fn fits(&self, iface: Option<&Interface>) -> bool {
        self.iface == iface.map(Binding::of)
    }

    /// Loads state; `Ok(None)` when there is no file yet.
    pub fn load(path: &Path) -> Result<Option<State>, StateError> {
        match std::fs::read(path) {
            Ok(bytes) => State::decode(&bytes).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes atomically: temp file, fsync, rename.
    pub fn save(&self, path: &Path) -> Result<(), StateError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&self.encode())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> State {
        State {
            ids: vec![NodeId([1; 20]), NodeId([2; 20])],
            external_ip: Some("203.0.113.7".parse().unwrap()),
            nodes: vec![
                NodeInfo {
                    id: NodeId([3; 20]),
                    addr: "198.51.100.1:6881".parse().unwrap(),
                },
                NodeInfo {
                    id: NodeId([4; 20]),
                    addr: "[2001:db8::4]:6881".parse().unwrap(),
                },
            ],
            iface: None,
        }
    }

    #[test]
    fn roundtrip_through_a_file() {
        let dir = std::env::temp_dir().join(format!("lodestar-dht-state-{}", std::process::id()));
        let path = dir.join("dht/state.bin");
        assert!(
            State::load(&path).unwrap().is_none(),
            "missing file means cold start"
        );
        let s = sample();
        s.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap().unwrap(), s);
        // Overwrite in place.
        let empty = State::default();
        empty.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap().unwrap(), empty);
        assert!(!path.with_extension("tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn caps_are_applied_on_encode() {
        let s = State {
            ids: (0..100).map(|i| NodeId([i as u8; 20])).collect(),
            external_ip: None,
            nodes: (0..5000u32)
                .map(|i| NodeInfo {
                    id: NodeId([7; 20]),
                    addr: std::net::SocketAddr::from((
                        [10, (i >> 16) as u8, (i >> 8) as u8, i as u8],
                        1,
                    )),
                })
                .collect(),
            iface: None,
        };
        let back = State::decode(&s.encode()).unwrap();
        assert_eq!(back.ids.len(), MAX_IDS);
        assert_eq!(back.nodes.len(), MAX_NODES);
    }

    #[test]
    fn corrupt_files_are_rejected() {
        let good = sample().encode();
        assert!(State::decode(&good[..good.len() - 1]).is_err());
        assert!(State::decode(b"de").is_err());
        assert!(matches!(
            State::decode(b"d1:vi3ee"),
            Err(StateError::UnsupportedVersion(3))
        ));
        assert!(matches!(
            State::decode(b"d3:ids3:abc1:vi1ee"),
            Err(StateError::Corrupt("ids"))
        ));
        assert!(matches!(
            State::decode(b"d2:ip3:abc1:vi1ee"),
            Err(StateError::Corrupt("ip"))
        ));
        assert!(matches!(
            State::decode(b"d5:nodes3:abc1:vi1ee"),
            Err(StateError::Corrupt("nodes"))
        ));
        // Version 2 names its interface in 32 bytes; version 1 never does.
        assert!(matches!(
            State::decode(b"d1:vi2ee"),
            Err(StateError::Corrupt("iface"))
        ));
        assert!(matches!(
            State::decode(b"d5:iface3:abc1:vi2ee"),
            Err(StateError::Corrupt("iface"))
        ));
        assert!(matches!(
            State::decode(b"d5:ifacei1e1:vi2ee"),
            Err(StateError::Corrupt("iface"))
        ));
        let mut v1_with_iface = b"d5:iface32:".to_vec();
        v1_with_iface.extend([0; 32]);
        v1_with_iface.extend(b"1:vi1ee");
        assert!(matches!(
            State::decode(&v1_with_iface),
            Err(StateError::Corrupt("iface"))
        ));
    }

    fn iface(name: &str) -> Interface {
        Interface::parse(name).unwrap()
    }

    /// A state saved with no interface is written exactly as before this
    /// change (version 1, no `iface`), so it reads the same either way.
    #[test]
    fn an_unpinned_state_is_still_version_1() {
        let bytes = sample().encode();
        let v1 = b"1:vi1ee";
        assert!(bytes.ends_with(v1), "{bytes:?}");
        assert!(!bytes.windows(5).any(|w| w == b"iface"));
        // An empty one, byte for byte as an older version wrote it.
        assert_eq!(
            State::default().encode(),
            b"d3:ids0:5:nodes0:6:nodes60:1:vi1ee".to_vec()
        );
    }

    /// A pinned state is version 2 with the interface's digest, never its
    /// name, and round-trips through a file.
    #[test]
    fn a_pinned_state_is_version_2_with_a_digest() {
        let dir =
            std::env::temp_dir().join(format!("lodestar-dht-state-pin-{}", std::process::id()));
        let path = dir.join("dht/state.bin");
        let s = State {
            iface: Some(Binding::of(&iface("wg0"))),
            ..sample()
        };
        let bytes = s.encode();
        assert!(bytes.ends_with(b"1:vi2ee"), "{bytes:?}");
        assert!(
            !bytes.windows(3).any(|w| w == b"wg0"),
            "the name isn't saved"
        );
        assert_eq!(State::decode(&bytes).unwrap(), s);
        s.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap().unwrap(), s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A state is used only by a run on the binding it was saved under:
    /// no interface, or the same name byte for byte.
    #[test]
    fn a_state_fits_only_its_own_binding() {
        let (wg0, wg1) = (iface("wg0"), iface("wg1"));
        let unpinned = sample();
        let on_wg0 = State {
            iface: Some(Binding::of(&wg0)),
            ..sample()
        };
        assert!(unpinned.fits(None));
        assert!(!unpinned.fits(Some(&wg0)));
        assert!(on_wg0.fits(Some(&wg0)));
        assert!(!on_wg0.fits(Some(&wg1)));
        assert!(!on_wg0.fits(None));
        // A name differing only in case is another binding.
        let upper = iface("WG0");
        assert!(!on_wg0.fits(Some(&upper)));
        // A file an older version wrote has no binding.
        let old = State::decode(&sample().encode()).unwrap();
        assert!(old.fits(None) && !old.fits(Some(&wg0)));
    }

    proptest::proptest! {
        /// Any state round-trips, and its version says whether it's pinned.
        #[test]
        fn states_round_trip(
            ids in proptest::collection::vec(proptest::array::uniform20(0u8..), 0..8),
            ip in proptest::option::of(proptest::array::uniform4(0u8..)),
            name in proptest::option::of("[a-z][a-z0-9]{0,14}"),
        ) {
            let s = State {
                ids: ids.into_iter().map(NodeId).collect(),
                external_ip: ip.map(|b| IpAddr::V4(Ipv4Addr::from(b))),
                nodes: sample().nodes,
                iface: name.as_deref().map(|n| Binding::of(&iface(n))),
            };
            let bytes = s.encode();
            proptest::prop_assert_eq!(State::decode(&bytes).unwrap(), s.clone());
            let v: &[u8] = if s.iface.is_some() { b"1:vi2ee" } else { b"1:vi1ee" };
            proptest::prop_assert!(bytes.ends_with(v));
        }

        /// Decoding arbitrary bytes never panics.
        #[test]
        fn decode_never_panics(bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..256)) {
            let _ = State::decode(&bytes);
        }
    }
}
