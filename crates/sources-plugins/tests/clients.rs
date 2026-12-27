//! Contract tests for the download-clients plugin (§18.9), on hand-written
//! fixtures in `fixtures/clients/` (`make_fixtures.py` writes them), with
//! no network and no fixed sleeps. They follow SRC-7's pattern
//! (`README.md`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_integrations::clients::{BasicAuth, ClientConfig, Listed};
use lodestar_integrations::secret::Secret;
use lodestar_metainfo::InfoHash;
use lodestar_sources::testing::{FakeCtx, Replayer, wait_for};
use lodestar_sources::{
    BoxFuture, Consent, Discovery, Distribution, Fetch, HttpError, Request, Response, SourcePlugin,
    UserLimits, floors,
};
use lodestar_sources_plugins::clients::{
    self, ClientKind, Clients, MAX_EXPORT_TRIES, MAX_LIST_BYTES, MAX_LISTED, MAX_LISTED_NAME,
    MAX_SIZE, STRATEGY_EXPORT, STRATEGY_LIST, TorrentState, parse_list, to_found,
};
use lodestar_store::SourceId;
use proptest::prelude::*;

const POLL: Duration = Duration::from_secs(60);
/// The key of the fixtures' real `.torrent` (Big Buck Bunny).
const BUNNY: &str = "fb9ff1ef824d61bd83b24fb91811804db71c0c53";
const SINTEL: &str = "6cd8bae816112560c859c22a04238d8f22c552df";
const DREAM: &str = "abcdefabcdefabcdefabcdefabcdefabcdef0123";
const TEARS: &str = "0123456789abcdef0123456789abcdef01234567";

fn fixture(case: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/clients")
        .join(case)
}

fn hash(hex: &str) -> InfoHash {
    hex.parse().unwrap()
}

fn qbittorrent() -> Arc<Clients> {
    Arc::new(Clients::new(ClientConfig::QBittorrent {
        url: "http://qbittorrent.example:8080/".into(),
        username: "REDACTED".into(),
        password: Secret::new("REDACTED"),
    }))
}

/// Runs `p` on `case` until the replayer has seen `requests` requests and
/// the plugin has sent `finds` discoveries; returns them and the replayer.
async fn replay(
    p: &Arc<Clients>,
    case: &str,
    requests: usize,
    finds: usize,
) -> (Vec<Discovery>, Arc<Replayer>) {
    let replayer = Arc::new(Replayer::load(&fixture(case)).unwrap());
    let mut ctx = FakeCtx::with_fetch(&**p, SourceId::new(7).unwrap(), replayer.clone());
    let running = ctx.start(p.clone());
    wait_for("the recorded requests", || {
        replayer.requests().len() >= requests
    })
    .await;
    let mut got = Vec::new();
    wait_for("the discoveries", || {
        got.extend(ctx.drain());
        got.len() >= finds
    })
    .await;
    assert!(!running.is_finished(), "the plugin ended on its own");
    running.stop_within().await.unwrap();
    got.extend(ctx.drain());
    assert_eq!(got.len(), finds, "{got:#?}");
    assert_eq!(replayer.requests().len(), requests);
    replayer.finish().unwrap();
    (got, replayer)
}

/// Each list request is at least the poll interval after the last.
fn assert_spacing(replayer: &Replayer, is_list: impl Fn(&lodestar_sources::Request) -> bool) {
    let lists: Vec<_> = replayer
        .requests()
        .into_iter()
        .filter(|(_, r)| is_list(r))
        .map(|(at, _)| at)
        .collect();
    assert!(lists.len() >= 2, "two polls");
    for pair in lists.windows(2) {
        assert!(
            pair[1] - pair[0] >= POLL,
            "polled after {:?}",
            pair[1] - pair[0]
        );
    }
}

/// §18.7: every find is private, with nothing a public lookup or an
/// export could use. The pool refuses private keys to peer finders
/// (`crates/sources/tests/pool.rs`, `private_keys_never_reach_peer_finders`).
fn assert_private(got: &[Discovery]) {
    for d in got {
        let f = &d.found;
        assert!(f.private_source, "{f:?}");
        assert!(f.peers.is_empty() && !f.interest);
        let p = f.provenance.as_deref().unwrap();
        assert!(p.external_ref.is_none() && p.published_at.is_none());
        if let Some(c) = f.claims.as_deref() {
            assert!(c.trackers.is_empty() && c.publisher.is_none() && c.ids.is_empty());
        }
    }
}

fn by_key<'a>(got: &'a [Discovery], h: &str) -> Vec<&'a Discovery> {
    let key = hash(h);
    got.iter().filter(|d| d.found.key == key).collect()
}

#[tokio::test(start_paused = true)]
async fn qbittorrent_lists_exports_and_keeps_every_find_private() {
    let p = qbittorrent();
    // Poll 1: login, list (two good entries, two malformed), export both
    // new ones (one has no metadata yet). Poll 2: login, list; the new
    // torrent's `.torrent` is another torrent's, and the retried export
    // now has the metadata. Each poll ends with a logout.
    let (got, replayer) = replay(&p, "qbittorrent_poll", 10, 4).await;
    // The login is each poll's gated request.
    assert_spacing(&replayer, |r| r.url.ends_with("/auth/login"));
    assert_private(&got);
    assert_eq!(p.skipped(), 1, "the last poll's malformed entry");

    let bunny = by_key(&got, BUNNY);
    assert_eq!(bunny.len(), 1, "found once, though listed twice");
    let f = &bunny[0].found;
    assert_eq!(f.strategy, STRATEGY_EXPORT);
    let c = f.claims.as_deref().unwrap();
    assert_eq!(c.name.as_deref(), Some("Big Buck Bunny (2008)"));
    assert_eq!(c.size, Some(525_312));
    let files: Vec<_> = c.files.iter().map(|f| (f.path.as_str(), f.size)).collect();
    assert_eq!(
        files,
        [
            ("Big Buck Bunny.mkv", Some(524_288)),
            ("Subs/en.srt", Some(1024))
        ]
    );

    // No metadata at first: the list's own claims (size -1 isn't
    // believed); once the export works, found again with its claims.
    let sintel = by_key(&got, SINTEL);
    assert_eq!(sintel.len(), 2);
    let first = &sintel[0].found;
    assert_eq!(first.strategy, STRATEGY_LIST);
    let c = first.claims.as_deref().unwrap();
    assert_eq!((c.name.as_deref(), c.size), (Some("Sintel (2010)"), None));
    let second = &sintel[1].found;
    assert_eq!(second.strategy, STRATEGY_EXPORT);
    assert_eq!(second.claims.as_deref().unwrap().size, Some(4096));

    // The exported `.torrent` hashes to another key: its info dict is
    // unused, and the list's claims stand.
    let dream = by_key(&got, DREAM);
    assert_eq!(dream.len(), 1);
    let f = &dream[0].found;
    assert_eq!(f.strategy, STRATEGY_LIST);
    let c = f.claims.as_deref().unwrap();
    assert_eq!(c.name.as_deref(), Some("Elephants Dream (2006) 720p"));
    assert_eq!(c.size, Some(815_000_000));
    assert!(c.files.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_failed_login_is_tried_again_a_poll_later_not_at_once() {
    let p = qbittorrent();
    let (got, replayer) = replay(&p, "qbittorrent_login_page", 2, 0).await;
    assert!(got.is_empty());
    let at: Vec<_> = replayer.requests().into_iter().map(|(t, _)| t).collect();
    assert!(at[1] - at[0] >= POLL, "{:?}", at[1] - at[0]);
}

#[tokio::test(start_paused = true)]
async fn a_refused_list_is_waited_out_not_retried() {
    let p = qbittorrent();
    // The 403 blocks the host in the limiter; the plugin's next request is
    // the next poll's login once the block ends, with nothing in between.
    let (got, replayer) = replay(&p, "qbittorrent_list_403", 6, 1).await;
    assert_private(&got);
    let at: Vec<_> = replayer.requests().into_iter().map(|(t, _)| t).collect();
    assert!(
        at[2] - at[1] >= Duration::from_secs(3600),
        "{:?}",
        at[2] - at[1]
    );
}

#[tokio::test(start_paused = true)]
async fn a_refused_login_stops_the_plugin_with_no_secret() {
    let p = qbittorrent();
    let replayer = Arc::new(Replayer::load(&fixture("qbittorrent_refused")).unwrap());
    let mut ctx = FakeCtx::with_fetch(&*p, SourceId::new(7).unwrap(), replayer.clone());
    let running = ctx.start(p.clone());
    wait_for("the plugin to stop", || running.is_finished()).await;
    let err = running
        .stop()
        .await
        .unwrap()
        .result
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "the download client: the client refused the user name or password"
    );
    assert!(!err.contains("REDACTED") && !err.contains("example"));
    assert!(ctx.drain().is_empty());
    replayer.finish().unwrap();
}

#[tokio::test(start_paused = true)]
async fn transmission_lists_after_its_session_id_and_exports_nothing() {
    let p = Arc::new(Clients::new(ClientConfig::Transmission {
        url: "http://transmission.example:9091/".into(),
        auth: Some(BasicAuth {
            username: "REDACTED".into(),
            password: Secret::new("REDACTED"),
        }),
    }));
    let (got, replayer) = replay(&p, "transmission_poll", 3, 3).await;
    assert_private(&got);
    assert_eq!(p.skipped(), 1, "the last poll's malformed entry");
    // The 409 and its retry are one poll; the next list is a poll later.
    let at: Vec<_> = replayer.requests().into_iter().map(|(t, _)| t).collect();
    assert!(at[2] - at[1] >= POLL, "{:?}", at[2] - at[1]);
    for d in &got {
        assert_eq!(d.found.strategy, STRATEGY_LIST);
    }
    let c = by_key(&got, TEARS)[0].found.claims.as_deref().unwrap();
    assert_eq!(
        (c.name.as_deref(), c.size),
        (Some("Tears of Steel (2012)"), Some(6_000_000_000))
    );
    assert_eq!(by_key(&got, BUNNY).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn deluge_lists_and_logs_in_again_when_the_session_expires() {
    let p = Arc::new(Clients::new(ClientConfig::Deluge {
        url: "http://deluge.example:8112/".into(),
        password: Secret::new("REDACTED"),
    }));
    let (got, replayer) = replay(&p, "deluge_poll", 7, 3).await;
    assert_private(&got);
    // "short" isn't a hash, in either poll.
    assert_eq!(p.skipped(), 1);
    let at: Vec<_> = replayer.requests().into_iter().map(|(t, _)| t).collect();
    assert!(at[3] - at[2] >= POLL, "{:?}", at[3] - at[2]);
    assert_eq!(by_key(&got, TEARS).len(), 1);
    assert_eq!(by_key(&got, SINTEL).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn setup_failures_end_the_run_before_any_request() {
    let cases: Vec<(Clients, &str)> = vec![
        (
            Clients::unconfigured(),
            "needs setup: no download client is set up in Settings → Integrations",
        ),
        (
            Clients::new(ClientConfig::RTorrent {
                url: "http://rtorrent.example/RPC2".into(),
                auth: None,
            }),
            "listing torrents works with qBittorrent, Transmission and Deluge only",
        ),
        (
            Clients::new(ClientConfig::Deluge {
                url: "http://169.254.169.254/".into(),
                password: Secret::new("REDACTED"),
            }),
            "needs setup: the download client's address isn't usable",
        ),
    ];
    for (p, want) in cases {
        let p = Arc::new(p);
        // NoEgress: any request would fail the run with another error.
        let mut ctx = FakeCtx::new(&*p, SourceId::new(7).unwrap());
        let running = ctx.start(p.clone());
        wait_for("the plugin to stop", || running.is_finished()).await;
        let err = running.stop().await.unwrap().result.unwrap_err();
        assert_eq!(err.to_string(), want);
    }
}

#[test]
fn caps_consent_and_endpoints() {
    let p = qbittorrent();
    let m = p.manifest();
    assert_eq!(m.id, clients::ID);
    assert_eq!(m.consent, Consent::Account);
    assert!(m.endpoints.is_empty() && !m.enabled_by_default);
    assert!(m.finds_private, "never named to a public viewer (§18.7)");
    let policy = p.policy();
    assert!(policy.caps.min_poll_interval >= POLL);
    let limits = policy.limits(&UserLimits::default());
    assert!(limits.poll_interval >= floors::POLL_INTERVAL);
    assert!(limits.per_host.interval >= floors::HOST_INTERVAL);
    assert!(limits.per_host.burst <= floors::MAX_BURST);
    // A user setting can't poll faster than once a minute.
    let fast = UserLimits {
        poll_interval: Some(Duration::from_secs(5)),
        ..UserLimits::default()
    };
    assert!(policy.limits(&fast).poll_interval >= POLL);
    assert_eq!(policy.distribution, Distribution::Coordinator);
    assert!(!policy.config_schema.contains("password"));
    let e = p.endpoints().unwrap();
    assert!(e.permits("http://qbittorrent.example:8080/api/v2/torrents/info"));
    assert!(!e.permits("http://qbittorrent.example:8081/api/v2/torrents/info"));
    assert!(!e.permits("http://qbittorrent.example/api/v2/torrents/info"));
    assert!(Clients::unconfigured().endpoints().is_none());
    let debug = format!("{p:?}");
    assert!(!debug.contains("REDACTED") && debug.contains("qbittorrent.example"));
}

fn listed(hash: &str) -> Listed {
    Listed {
        hash: hash.into(),
        name: Some("From the list".into()),
        size: Some(10),
        state: TorrentState::Seeding,
    }
}

fn parses() -> lodestar_sources::parse::Parses {
    lodestar_sources::parse::Parses::main(16 << 20)
}

/// An export is read within the node's parse pool: with no room for it,
/// the list's own claims stand, as for an export that doesn't hash, and
/// the room comes back.
#[test]
fn an_export_is_read_within_the_parse_pool() {
    let bunny = std::fs::read(fixture("qbittorrent_poll").join("003.body")).unwrap();
    let tiny = lodestar_sources::parse::Parses::within(16 << 20, 64 << 10);
    let f = to_found(&listed(BUNNY), Some(&bunny), &tiny).unwrap();
    assert_eq!(f.strategy, STRATEGY_LIST);
    let room = parses();
    let f = to_found(&listed(BUNNY), Some(&bunny), &room).unwrap();
    assert_eq!(f.strategy, STRATEGY_EXPORT);
    assert_eq!(tiny.pool().used() + room.pool().used(), 0);
}

/// An export waiting for room in the parse pool waits off the runtime: on
/// one thread, the test still runs while it waits, and the plugin stops
/// promptly when asked.
#[tokio::test(flavor = "current_thread")]
async fn an_export_waiting_for_room_leaves_the_runtime_running() {
    let p = qbittorrent();
    let replayer = Arc::new(Replayer::load(&fixture("qbittorrent_poll")).unwrap());
    let mut ctx = FakeCtx::with_fetch(&*p, SourceId::new(7).unwrap(), replayer);
    let full = parses();
    let whole = full
        .pool()
        .take(full.pool().capacity(), std::time::Instant::now())
        .unwrap();
    let mut sctx = ctx.take();
    sctx.kit = sctx.kit.with_parses(full.clone());
    let plugin = p.clone();
    let running = tokio::spawn(async move { plugin.run(sctx).await });
    wait_for("the export to wait for room", || full.pool().waiting() == 1).await;
    ctx.shutdown();
    tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .expect("the plugin stops promptly")
        .unwrap()
        .unwrap();
    drop(whole);
}

#[test]
fn exports_are_used_only_when_they_hash_to_the_listed_key() {
    let bunny = std::fs::read(fixture("qbittorrent_poll").join("003.body")).unwrap();
    let f = to_found(&listed(BUNNY), Some(&bunny), &parses()).unwrap();
    assert_eq!(f.strategy, STRATEGY_EXPORT);
    assert!(f.private_source);
    // Never the announce URL: a private tracker's holds the passkey.
    assert!(f.claims.as_deref().unwrap().trackers.is_empty());
    // The same bytes listed under another key, garbage, and nothing.
    for (key, bytes) in [
        (SINTEL, Some(&bunny[..])),
        (BUNNY, Some(&b"d4:infoi1ee"[..])),
        (BUNNY, Some(&b""[..])),
        (BUNNY, None),
    ] {
        let f = to_found(&listed(key), bytes, &parses()).unwrap();
        assert_eq!(f.strategy, STRATEGY_LIST);
        assert!(f.private_source);
        let c = f.claims.as_deref().unwrap();
        assert_eq!(
            (c.name.as_deref(), c.size),
            (Some("From the list"), Some(10))
        );
    }
    assert!(to_found(&listed("nope"), None, &parses()).is_none());
    let huge = Listed {
        size: Some(MAX_SIZE + 1),
        name: None,
        ..listed(BUNNY)
    };
    let f = to_found(&huge, None, &parses()).unwrap();
    assert!(f.claims.is_none() && f.private_source);
}

#[test]
fn list_parsers_are_bounded() {
    let too_big = vec![b' '; MAX_LIST_BYTES + 1];
    for kind in [
        ClientKind::QBittorrent,
        ClientKind::Transmission,
        ClientKind::Deluge,
    ] {
        assert!(parse_list(kind, &too_big).is_err());
        assert!(parse_list(kind, b"[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]").is_err());
    }
    let long = format!(
        r#"[{{"hash":"{BUNNY}","name":"{}"}}]"#,
        "x".repeat(MAX_LISTED_NAME + 1)
    );
    let l = parse_list(ClientKind::QBittorrent, long.as_bytes()).unwrap();
    assert_eq!((l.torrents.len(), l.malformed), (0, 1));
    const { assert!(MAX_LISTED >= 10_000) };
}

proptest! {
    #[test]
    fn list_parsing_never_panics_and_keeps_its_bounds(
        body in prop::collection::vec(any::<u8>(), 0..2048),
        kind in 0usize..3,
    ) {
        let kind = [ClientKind::QBittorrent, ClientKind::Transmission, ClientKind::Deluge][kind];
        if let Ok(l) = parse_list(kind, &body) {
            prop_assert!(l.torrents.len() <= MAX_LISTED);
            for t in &l.torrents {
                prop_assert!(t.hash.len() == 40 && t.hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
                prop_assert!(t.name.as_ref().is_none_or(|n| n.len() <= MAX_LISTED_NAME && !n.chars().any(char::is_control)));
                prop_assert!(to_found(t, Some(&body), &parses()).is_some_and(|f| f.private_source));
            }
        }
    }

    #[test]
    fn json_shaped_lists_never_panic(
        entries in prop::collection::vec(
            (prop::option::of("[0-9a-fA-F]{38,42}"), prop::option::of(".{0,8}"), any::<i64>()),
            0..20,
        ),
    ) {
        let rows: Vec<String> = entries
            .iter()
            .map(|(h, n, s)| {
                let mut m: HashMap<&str, serde_json::Value> = HashMap::new();
                if let Some(h) = h { m.insert("hash", h.clone().into()); }
                if let Some(n) = n { m.insert("name", n.clone().into()); }
                m.insert("total_size", (*s).into());
                serde_json::to_string(&m).unwrap()
            })
            .collect();
        let body = format!("[{}]", rows.join(","));
        let l = parse_list(ClientKind::QBittorrent, body.as_bytes()).unwrap();
        prop_assert_eq!(l.torrents.len() + l.malformed + l.over_cap, entries.len());
        for t in &l.torrents {
            prop_assert!(t.size.is_none_or(|s| s > 0));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn torrents_over_the_export_budget_are_found_at_once() {
    let p = qbittorrent();
    // Poll 1: 21 new torrents, 20 exports (each another torrent's bytes).
    // The 21st is found at once with the list's claims; poll 2 exports it.
    let (got, _) = replay(&p, "qbittorrent_over_budget", 27, 22).await;
    assert_private(&got);
    let bunny = by_key(&got, BUNNY);
    assert_eq!(bunny.len(), 2);
    assert_eq!(bunny[0].found.strategy, STRATEGY_LIST);
    let c = bunny[0].found.claims.as_deref().unwrap();
    assert_eq!(c.name.as_deref(), Some("Big Buck Bunny (2008)"));
    assert_eq!(bunny[1].found.strategy, STRATEGY_EXPORT);
    // All 21 were found in the first poll.
    assert!(got[..21].iter().all(|d| d.found.strategy == STRATEGY_LIST));
}

/// The `client_list` fuzz target's export seed reaches its export branch:
/// split the way the target splits it, its list's torrent maps to a find
/// with the `.torrent`'s claims.
#[test]
fn the_fuzz_export_seed_reaches_the_export_branch() {
    let seed = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/seeds/client_list/qbittorrent_export"),
    )
    .unwrap();
    let [0, a, b, rest @ ..] = &seed[..] else {
        panic!("not a qBittorrent seed")
    };
    let (list, export) = rest.split_at(usize::from(u16::from_le_bytes([*a, *b])));
    let l = parse_list(ClientKind::QBittorrent, list).unwrap();
    let f = to_found(&l.torrents[0], Some(export), &parses()).unwrap();
    assert_eq!(f.strategy, STRATEGY_EXPORT);
}

/// A qBittorrent that logs in and lists two torrents, with every export
/// refused before it's sent, as `refusal`. It records the path of each
/// request (and an export's hash).
struct ExportsNotReady {
    refusal: HttpError,
    seen: Mutex<Vec<String>>,
}

impl ExportsNotReady {
    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn lists(&self) -> usize {
        self.seen().iter().filter(|r| r.as_str() == "list").count()
    }
}

impl Fetch for ExportsNotReady {
    fn fetch<'a>(&'a self, req: &'a Request) -> BoxFuture<'a, Result<Response, HttpError>> {
        let ok = |headers: Vec<(String, String)>, body: &str| {
            Ok(Response {
                status: 200,
                headers,
                body: body.as_bytes().to_vec(),
            })
        };
        let url = req.url.as_str();
        let (seen, answer) = if url.ends_with("/api/v2/auth/login") {
            let cookie = ("Set-Cookie".into(), "SID=REDACTED; HttpOnly; path=/".into());
            ("login".to_owned(), ok(vec![cookie], "Ok."))
        } else if url.contains("/api/v2/torrents/info") {
            let list = format!(
                r#"[{{"hash":"{BUNNY}","name":"Big Buck Bunny (2008)","size":525312,"state":"uploading","total_size":525312}},{{"hash":"{SINTEL}","name":"Sintel (2010)","size":4096,"state":"uploading","total_size":4096}}]"#
            );
            let json = ("Content-Type".into(), "application/json".into());
            ("list".to_owned(), ok(vec![json], &list))
        } else if let Some((_, hash)) = url.split_once("/api/v2/torrents/export?hash=") {
            (format!("export {hash}"), Err(self.refusal.clone()))
        } else if url.ends_with("/api/v2/auth/logout") {
            ("logout".to_owned(), ok(Vec::new(), ""))
        } else {
            (format!("unexpected {url}"), ok(Vec::new(), ""))
        };
        self.seen.lock().unwrap().push(seen);
        Box::pin(async move { answer })
    }
}

/// X-cmp09-starting-status: an export the loopback gate refuses as not
/// ready isn't a try (nothing was sent), and no other export is asked for
/// in that poll: each poll asks for one, every torrent is found at once
/// with the list's claims, and past `MAX_EXPORT_TRIES` polls the first
/// torrent's export is still asked for.
#[tokio::test(start_paused = true)]
async fn an_export_refused_as_not_ready_is_not_a_try() {
    a_refused_export_is_not_a_try(HttpError::NotReady("not ready".into())).await;
}

/// X-source-says-listener: the same for one refused at its listener.
#[tokio::test(start_paused = true)]
async fn an_export_refused_at_its_listener_is_not_a_try() {
    let why = lodestar_integrations::net::ListenerRefusal::Untrusted;
    a_refused_export_is_not_a_try(HttpError::Listener(why)).await;
}

async fn a_refused_export_is_not_a_try(refusal: HttpError) {
    let p = qbittorrent();
    let fetch = Arc::new(ExportsNotReady {
        refusal,
        seen: Mutex::default(),
    });
    let mut ctx = FakeCtx::with_fetch(&*p, SourceId::new(7).unwrap(), fetch.clone());
    let running = ctx.start(p.clone());
    let polls = MAX_EXPORT_TRIES as usize + 2;
    wait_for("the polls", || fetch.lists() > polls).await;
    running.stop_within().await.unwrap();

    let seen = fetch.seen();
    assert!(
        !seen.iter().any(|r| r.starts_with("unexpected")),
        "{seen:?}"
    );
    // Each complete poll (from one list to the next) asks for exactly one
    // export, the first torrent's: it isn't given up on, and the second
    // torrent's isn't asked for once the first was refused.
    let starts: Vec<usize> = (0..seen.len()).filter(|&i| seen[i] == "list").collect();
    for w in starts.windows(2) {
        let exports: Vec<&String> = seen[w[0]..w[1]]
            .iter()
            .filter(|r| r.starts_with("export"))
            .collect();
        assert_eq!(
            exports,
            [&format!("export {BUNNY}")],
            "{:?}",
            &seen[w[0]..w[1]]
        );
    }
    assert!(starts.len() > polls);

    // Both found at once, with the list's claims.
    let got = ctx.drain();
    assert_private(&got);
    for h in [BUNNY, SINTEL] {
        let found = by_key(&got, h);
        assert_eq!(found.len(), 1, "{h}");
        assert_eq!(found[0].found.strategy, STRATEGY_LIST);
    }
}

/// A `.torrent` of three files, the second a padding file to the piece
/// boundary, the third flagged as padding too.
fn padded_export() -> Vec<u8> {
    let s = |x: &str| format!("{}:{x}", x.len());
    let file = |path: &[&str], len: u64, attr: bool| {
        let path: String = path.iter().map(|p| s(p)).collect();
        let attr = if attr { "4:attr1:p" } else { "" };
        format!("d{attr}6:lengthi{len}e4:pathl{path}ee")
    };
    let piece = 1u64 << 16;
    let info = format!(
        "d5:filesl{}{}{}e4:name{}12:piece lengthi{piece}e6:pieces{}e",
        file(&["f0"], 1000, false),
        file(&[".pad", "64536"], piece - 1000, true),
        file(&["f1"], 5000, true),
        s("Folder"),
        s(&"\0".repeat(40)),
    );
    format!("d4:info{info}e").into_bytes()
}

/// An export's claims leave out the files that count as padding, and
/// keep the others.
#[test]
fn export_claims_padding_view() {
    let bytes = padded_export();
    let key = lodestar_metainfo::TorrentFile::parse(&bytes)
        .unwrap()
        .info
        .primary_hash()
        .to_string();
    let f = to_found(&listed(&key), Some(&bytes), &parses()).unwrap();
    assert_eq!(f.strategy, STRATEGY_EXPORT);
    let names: Vec<&str> = f
        .claims
        .as_deref()
        .unwrap()
        .files
        .iter()
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        names[0].ends_with("f0") && names[1].ends_with("f1"),
        "{names:?}"
    );
}

/// A download client on this computer under another account, until `open`.
#[derive(Default)]
struct OwnAccount {
    open: std::sync::atomic::AtomicBool,
    asked: Mutex<Vec<tokio::time::Instant>>,
}

impl Fetch for OwnAccount {
    fn fetch<'a>(&'a self, _: &'a Request) -> BoxFuture<'a, Result<Response, HttpError>> {
        self.asked.lock().unwrap().push(tokio::time::Instant::now());
        let open = self.open.load(std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            if open {
                Ok(Response {
                    status: 500,
                    headers: Vec::new(),
                    body: Vec::new(),
                })
            } else {
                Err(HttpError::Listener(
                    lodestar_integrations::net::ListenerRefusal::Unverified,
                ))
            }
        })
    }
}

/// X-source-says-listener: the source says why its client's listener is
/// refused, asks once a poll, and stops saying so once it's answered.
#[tokio::test(start_paused = true)]
async fn a_refused_listener_shows_until_the_client_answers() {
    use lodestar_sources::health::Failure;
    let p = qbittorrent();
    let fetch = Arc::new(OwnAccount::default());
    let mut ctx = FakeCtx::with_fetch(&*p, SourceId::new(7).unwrap(), fetch.clone());
    let probe = ctx.probe();
    let running = ctx.start(p.clone());
    wait_for("the refusal shown", || {
        probe.health().last_failure == Some(Failure::ListenerUnverified)
    })
    .await;
    wait_for("later polls", || fetch.asked.lock().unwrap().len() >= 4).await;
    fetch.open.store(true, std::sync::atomic::Ordering::SeqCst);
    wait_for("an answer", || probe.health().last_failure.is_none()).await;
    assert!(!running.is_finished(), "the plugin ended on its own");
    running.stop_within().await.unwrap();
    let asked = fetch.asked.lock().unwrap().clone();
    for w in asked[..4].windows(2) {
        assert!(w[1] - w[0] >= Duration::from_secs(60), "{w:?}");
    }
}
