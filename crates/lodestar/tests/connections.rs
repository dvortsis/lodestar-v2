//! About's list "No telemetry, ever" says it's everything Lodestar connects
//! to. This keeps it so: each source file that opens a connection, or looks
//! a name up for one, is named here with the row it belongs to. A new one
//! fails until it's named, and a new row fails until `system.rs` sends it.

use std::collections::BTreeMap;
use std::path::Path;

use lodestar_api::dto::system::ConnectionKind as K;

/// Where a file's connections belong.
enum To {
    Rows(&'static [K]),
    /// Never a row: why.
    None(&'static str),
}
use To::{None as Not, Rows};

const FILES: &[(&str, To)] = &[
    ("api/src/settings/checks.rs", Rows(&[K::Integrations])),
    ("cluster/src/client.rs", Rows(&[K::Workers])),
    ("companions/src/detect/mod.rs", Rows(&[K::Companions])),
    ("companions/src/fetch.rs", Rows(&[K::Companions])),
    ("dht/src/node/actor.rs", Rows(&[K::Dht])),
    ("dht/src/node/mod.rs", Rows(&[K::Dht])),
    (
        "integrations/src/clients/aria2.rs",
        Rows(&[K::Integrations]),
    ),
    (
        "integrations/src/clients/deluge.rs",
        Rows(&[K::Integrations]),
    ),
    ("integrations/src/clients/mod.rs", Rows(&[K::Integrations])),
    (
        "integrations/src/clients/nzbget.rs",
        Rows(&[K::Integrations]),
    ),
    (
        "integrations/src/clients/qbittorrent.rs",
        Rows(&[K::Integrations]),
    ),
    (
        "integrations/src/clients/rtorrent.rs",
        Rows(&[K::Integrations]),
    ),
    (
        "integrations/src/clients/sabnzbd.rs",
        Rows(&[K::Integrations]),
    ),
    (
        "integrations/src/clients/transmission.rs",
        Rows(&[K::Integrations]),
    ),
    (
        "integrations/src/net.rs",
        Not("the guarded client: whoever makes one is listed"),
    ),
    (
        "integrations/src/notify/discord.rs",
        Rows(&[K::Integrations]),
    ),
    ("integrations/src/notify/email.rs", Rows(&[K::Integrations])),
    ("integrations/src/notify/ntfy.rs", Rows(&[K::Integrations])),
    (
        "integrations/src/notify/webhook.rs",
        Rows(&[K::Integrations]),
    ),
    (
        "lodestar/src/cli/import/route.rs",
        Not("`lodestar import`: a command you run, to the database you name"),
    ),
    (
        "lodestar/src/main.rs",
        Not("the health check: this computer only"),
    ),
    (
        "lodestar/src/settings/listeners.rs",
        Not("resolves the address Lodestar itself listens on"),
    ),
    (
        "lodestar/src/update/route.rs",
        Rows(&[K::Updates, K::BlocklistSubscriptions]),
    ),
    (
        "network-policy/src/iface.rs",
        Not("binds others' sockets to an interface"),
    ),
    ("peer-wire/src/fetch.rs", Rows(&[K::Dht])),
    (
        "peer-wire/src/route.rs",
        Not("reads the route: no packet is sent"),
    ),
    (
        "sources-importers/src/bitmagnet/conn.rs",
        Not("`lodestar import`, as above"),
    ),
    ("sources-irc/src/client.rs", Rows(&[K::Sources])),
    ("sources/src/egress.rs", Rows(&[K::Sources])),
    ("tracker-scrape/src/http.rs", Rows(&[K::Trackers])),
    ("tracker-scrape/src/udp.rs", Rows(&[K::Trackers])),
    ("utp/src/socket.rs", Rows(&[K::Dht])),
];

/// What opens a connection, or names where one goes.
const OPENS: &[&str] = &[
    "TcpStream::connect",
    "TcpSocket::",
    "UdpSocket::bind",
    "Socket::new(Domain",
    "Client::builder()",
    "GuardedClient::new(",
    "GuardedClient::with_",
    "connect_tcp",
    "lookup_host(",
    ".to_socket_addrs()",
    "bind_device(",
];

/// Whether the file's own code opens one: its comments, imports and test
/// modules left out.
fn opens(text: &str) -> bool {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let l = line.trim_start();
        if l.starts_with("#[cfg(") && l.contains("test") {
            // A test module goes whole, to the brace at its own indent.
            let indent = &line[..line.len() - l.len()];
            let item = lines.find(|n| !n.trim_start().starts_with("#["));
            if item.is_some_and(|n| n.contains("mod ") && n.ends_with('{')) {
                lines.find(|n| n.strip_prefix(indent) == Some("}"));
            }
            continue;
        }
        if !(l.starts_with("//") || l.starts_with("use ") || l.starts_with("pub use "))
            && OPENS.iter().any(|o| l.contains(o))
        {
            return true;
        }
    }
    false
}

fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
        let (path, name) = (e.path(), e.file_name().into_string().unwrap());
        if path.is_dir() {
            walk(&path, out);
        } else if name.ends_with(".rs")
            && !name.ends_with("tests.rs")
            && !name.ends_with("testing.rs")
        {
            out.push(path);
        }
    }
}

#[test]
fn every_file_that_connects_has_its_row() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = Vec::new();
    for c in std::fs::read_dir(crates).unwrap().map(Result::unwrap) {
        // The simulator is a test tool, and never part of a release.
        if c.file_name() != "crawler-sim" && c.path().join("src").is_dir() {
            walk(&c.path().join("src"), &mut found);
        }
    }
    let mut found: Vec<String> = found
        .iter()
        // A program of its own, for tests.
        .filter(|p| !p.ends_with("bin/bitmagnet_check.rs"))
        .filter(|p| opens(&std::fs::read_to_string(p).unwrap()))
        .map(|p| {
            let p = p.strip_prefix(crates).unwrap().to_str().unwrap();
            p.replace('\\', "/")
        })
        .collect();
    found.sort();
    let named: Vec<&str> = FILES.iter().map(|(f, _)| *f).collect();
    assert_eq!(
        found, named,
        "a file that opens connections isn't named here, or one named no longer does: name its \
         row, and add one to About's list if none fits"
    );
}

#[test]
fn every_row_has_what_connects_and_is_sent() {
    let system =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/system.rs"))
            .unwrap();
    let mut rows: BTreeMap<String, usize> = BTreeMap::new();
    for (file, to) in FILES {
        match to {
            Rows(kinds) => {
                for k in *kinds {
                    *rows.entry(format!("{k:?}")).or_default() += 1;
                }
            }
            Not(why) => assert!(!why.is_empty(), "{file}"),
        }
    }
    for k in [
        K::Dht,
        K::Trackers,
        K::Sources,
        K::BlocklistSubscriptions,
        K::Integrations,
        K::Updates,
        K::Companions,
        K::Workers,
    ] {
        // Exhaustive: a new kind belongs in the list above too.
        match k {
            K::Dht
            | K::Trackers
            | K::Sources
            | K::BlocklistSubscriptions
            | K::Integrations
            | K::Updates
            | K::Companions
            | K::Workers => {}
        }
        assert!(rows.contains_key(&format!("{k:?}")), "{k:?} has no file");
        assert!(system.contains(&format!("ConnectionKind::{k:?}")), "{k:?}");
    }
}
