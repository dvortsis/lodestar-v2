//! A request that carries something goes to a loopback listener only when
//! every listener there is trusted (`lodestar_companions::loopback`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use lodestar_companions::adapter::{
    AdapterError, EnteredUrl, GuardedHttp, HeaderName, HeaderValue, Limits, ProbeRequest,
    RequestPath, Target,
};
use lodestar_companions::detect::{CompanionHttp, LISTENER_UNTRUSTED, LISTENER_UNVERIFIED};
use lodestar_companions::inputs::PortNumber;
use lodestar_companions::loopback::{
    Account, Approved, Holder, Kin, Listener, Listening, Program, Verdict,
};
use lodestar_integrations::secret::Secret;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A program of its own that listens, when it's started as one: it says its
/// port, then holds each connection it takes.
#[cfg(target_os = "linux")]
#[test]
fn listening_program() {
    if std::env::var_os("LISTENS").is_none() {
        return;
    }
    let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    println!("port {}", l.local_addr().unwrap().port());
    let mut held = Vec::new();
    for c in l.incoming() {
        held.push(c.unwrap());
        println!("took one");
    }
}

/// Whether Linux keeps from this process which program is the first one's:
/// as root in a container that hides it. It can't tell there whose child a
/// listener is, so the listener reads `Unverified`, as it should. Says so for
/// a test that needs the answer, which then ends early; never in CI.
#[cfg(target_os = "linux")]
fn hidden_first_program() -> bool {
    let root = rustix::process::geteuid().is_root();
    let hidden = root && std::fs::read_link("/proc/1/exe").is_err();
    if hidden {
        assert!(std::env::var_os("CI").is_none(), "this must run in CI");
        println!(
            "skipped: as root, and the first process hides its program. Run it with \
             `unshare --pid --fork --mount-proc setsid -w cargo test ...`"
        );
    }
    hidden
}

/// Beside the server, a companion's program isn't the user's own, neither as
/// the listener nor as the other end of a connection; the user's own program
/// is.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn beside_the_server_a_real_companions_program_isnt_your_own() {
    if hidden_first_program() {
        return;
    }
    use lodestar_companions::loopback::PeerGuard;
    use std::io::{BufRead, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let companions = dir.path().join("companions");
    for (folder, want) in [
        (companions.join("x"), Verdict::Untrusted(None)),
        (dir.path().join("mine"), Verdict::Trusted),
    ] {
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("program");
        std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let mut child = start(
            std::process::Command::new(&program)
                .args(["--exact", "listening_program", "--nocapture"])
                .env("LISTENS", "1")
                .stdout(std::process::Stdio::piped()),
        );
        let mut said = BufReader::new(child.0.stdout.take().unwrap()).lines();
        let mut line = |start: &str| loop {
            let l = said.next().expect("it ended").unwrap();
            if let Some((_, rest)) = l.split_once(start) {
                break rest.trim().to_owned();
            }
        };
        let port: u16 = line("port ").parse().unwrap();
        let guard = PeerGuard::beside(Arc::new(Approved::new()), &companions);
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        assert_eq!(guard.listener_verdict(at).await, Some(want.clone()));
        let since = std::time::SystemTime::now();
        let c = std::net::TcpStream::connect(at).unwrap();
        line("took one");
        let local = c.local_addr().unwrap();
        assert_eq!(guard.verdict(local, at, since).await, Some(want));
    }
}

/// Killed and reaped when dropped.
#[cfg(target_os = "linux")]
struct Child(std::process::Child);

#[cfg(target_os = "linux")]
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts a program that was just written. A fork in another test can hold
/// it open for writing for a moment, so "text file busy" is tried again.
#[cfg(target_os = "linux")]
fn start(cmd: &mut std::process::Command) -> Child {
    let until = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        match cmd.spawn() {
            Ok(c) => return Child(c),
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < until =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("{e}"),
        }
    }
}

/// A server on `127.0.0.1` that answers every request with `200 ok` and
/// counts the connections it accepted.
struct Counting {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    /// The bytes it was sent, over every connection.
    bytes: Arc<AtomicUsize>,
    /// Connections it has finished with, every byte on them counted.
    closed: Arc<AtomicUsize>,
}

impl Counting {
    async fn start() -> Counting {
        Counting::on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap())
    }

    fn on(listener: TcpListener) -> Counting {
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let bytes = Arc::new(AtomicUsize::new(0));
        let closed = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&accepted);
        let sent = Arc::clone(&bytes);
        let done = Arc::clone(&closed);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let sent = Arc::clone(&sent);
                let done = Arc::clone(&done);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut got = Vec::new();
                    let mut whole = true;
                    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => {
                                whole = false;
                                break;
                            }
                            Ok(n) => {
                                sent.fetch_add(n, Ordering::SeqCst);
                                got.extend_from_slice(&buf[..n]);
                            }
                        }
                    }
                    if whole {
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                            )
                            .await;
                    }
                    done.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        Counting {
            addr,
            accepted,
            bytes,
            closed,
        }
    }

    fn port(&self) -> u16 {
        self.addr.port()
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    fn bytes(&self) -> usize {
        self.bytes.load(Ordering::SeqCst)
    }

    /// Waits until it has accepted `n` connections and finished with every
    /// one, so the bytes counted are all that was sent on them; it fails
    /// after 10 s.
    async fn settled(&self, n: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while self.accepted() != n || self.closed.load(Ordering::SeqCst) != n {
            assert!(
                std::time::Instant::now() < deadline,
                "accepted {} and finished {} of {n}",
                self.accepted(),
                self.closed.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// A connection's server side, as the client is told: held by `account`.
fn held_by(account: Option<Account>) -> lodestar_companions::loopback::PeerRead {
    Arc::new(move |_, remote: SocketAddr, _| {
        Some(Listening {
            own: OWN,
            holders: vec![Holder {
                bound: remote.ip(),
                account: account.clone(),
                program: None,
                kin: Kin::Apart,
            }],
            console: Some(CONSOLE),
        })
    })
}

const OWN: Account = Account::Uid(1000);
/// The active console session the tests' Windows listeners are told of.
const CONSOLE: u32 = 1;
const OTHER: Account = Account::Uid(1001);

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

/// Who listens, as the client is told: `holders` on every port.
fn told(holders: Vec<Holder>) -> impl Fn(u16) -> Option<Listening> + Send + Sync + 'static {
    move |_| {
        Some(Listening {
            own: OWN,
            holders: holders.clone(),
            console: Some(CONSOLE),
        })
    }
}

fn holder(bound: &str, account: Option<Account>, program: Option<&str>) -> Holder {
    Holder {
        bound: ip(bound),
        account,
        program: program.map(|path| Program {
            path: path.to_owned(),
            pid: 40,
            created: 7,
            session: CONSOLE,
        }),
        kin: Kin::Apart,
    }
}

fn limits() -> Limits {
    Limits::new(Duration::from_secs(15), 1024).unwrap()
}

fn path() -> RequestPath {
    RequestPath::parse("/api/v2/app/version").unwrap()
}

/// Requests that carry something: a key, a cookie, a body, a query.
fn carrying(target: &Target) -> Vec<ProbeRequest<'_>> {
    vec![
        ProbeRequest::new(target, path(), limits()).header(
            HeaderName::new("X-Api-Key").unwrap(),
            HeaderValue::secret(Secret::new("k")).unwrap(),
        ),
        ProbeRequest::new(target, path(), limits()).header(
            HeaderName::new("Cookie").unwrap(),
            HeaderValue::plain("SID=abc").unwrap(),
        ),
        ProbeRequest::new(target, path(), limits()).post(b"password=x".to_vec()),
        ProbeRequest::new(
            target,
            RequestPath::parse("/api/v2/app/version?x=1").unwrap(),
            limits(),
        ),
    ]
}

fn loopback(port: u16) -> Target {
    Target::Loopback(PortNumber::new(port).unwrap())
}

#[tokio::test]
async fn a_request_that_carries_something_goes_only_to_a_trusted_listener() {
    let server = Counting::start().await;
    let target = loopback(server.port());
    let refused = [
        (
            vec![holder("127.0.0.1", Some(OTHER), None)],
            LISTENER_UNTRUSTED,
        ),
        // One other listener beside Lodestar's own account is enough.
        (
            vec![
                holder("127.0.0.1", Some(OWN), None),
                holder("::", Some(OTHER), None),
            ],
            LISTENER_UNTRUSTED,
        ),
        (vec![holder("0.0.0.0", None, None)], LISTENER_UNVERIFIED),
        (
            vec![holder("0.0.0.0", None, Some(r"C:\Program Files\x\x.exe"))],
            LISTENER_UNTRUSTED,
        ),
    ];
    for (holders, code) in refused {
        let client = CompanionHttp::new()
            .unwrap()
            .with_peer(std::sync::Arc::new(
                lodestar_companions::loopback::peer_or_own,
            ))
            .with_listening(told(holders));
        for req in carrying(&target) {
            match client.send(req).await {
                Err(AdapterError::Refused(c)) => assert_eq!(c, code),
                other => panic!("{:?}", other.map(|r| r.status())),
            }
        }
    }
    // Listeners that can't be read at all.
    let client = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_listening(|_| None);
    for req in carrying(&target) {
        assert!(matches!(
            client.send(req).await,
            Err(AdapterError::Refused(LISTENER_UNVERIFIED))
        ));
    }
    assert_eq!(server.accepted(), 0, "nothing was sent");
    // Lodestar's own account and root's are trusted.
    for account in [OWN, Account::Uid(0)] {
        let client = CompanionHttp::new()
            .unwrap()
            .with_peer(std::sync::Arc::new(
                lodestar_companions::loopback::peer_or_own,
            ))
            .with_listening(told(vec![holder("127.0.0.1", Some(account), None)]));
        for req in carrying(&target) {
            assert_eq!(client.send(req).await.unwrap().status(), 200);
        }
    }
    assert_eq!(server.accepted(), 8);
}

#[tokio::test]
async fn an_approved_listener_is_trusted_and_only_that_one() {
    let server = Counting::start().await;
    let port = server.port();
    let target = loopback(port);
    let approved = Arc::new(Approved::new());
    let client = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_approved(Arc::clone(&approved))
        .with_listening(told(vec![holder("127.0.0.1", Some(OTHER), None)]));
    let send = || async {
        client
            .send(ProbeRequest::new(&target, path(), limits()).post(b"x".to_vec()))
            .await
            .map(|r| r.status())
    };
    assert_eq!(send().await, Err(AdapterError::Refused(LISTENER_UNTRUSTED)));
    // Another port's approval, or another account's, doesn't carry over.
    approved.set(port.wrapping_add(1), Listener::Account(OTHER));
    approved.set(port, Listener::Account(Account::Uid(1002)));
    assert_eq!(send().await, Err(AdapterError::Refused(LISTENER_UNTRUSTED)));
    assert_eq!(server.accepted(), 0);
    approved.set(port, Listener::Account(OTHER));
    assert_eq!(send().await, Ok(200));
    approved.clear(port);
    assert_eq!(send().await, Err(AdapterError::Refused(LISTENER_UNTRUSTED)));
    assert_eq!(server.accepted(), 1);
}

#[tokio::test]
async fn bare_probes_reach_any_listener() {
    let server = Counting::start().await;
    let target = loopback(server.port());
    let client = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_listening(told(vec![holder("127.0.0.1", Some(OTHER), None)]));
    let got = client
        .send(ProbeRequest::new(&target, path(), limits()))
        .await
        .unwrap();
    assert_eq!(got.status(), 200);
    assert_eq!(server.accepted(), 1);
}

#[tokio::test]
async fn an_entered_loopback_url_is_checked_the_same_way() {
    let server = Counting::start().await;
    let port = server.port();
    let other = || told(vec![holder("0.0.0.0", Some(OTHER), None)]);
    for url in [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://LocalHost.:{port}"),
    ] {
        let target = Target::Entered(EnteredUrl::parse(&url).unwrap());
        let client = CompanionHttp::new()
            .unwrap()
            .with_peer(std::sync::Arc::new(
                lodestar_companions::loopback::peer_or_own,
            ))
            .with_listening(other());
        for req in carrying(&target) {
            assert!(
                matches!(
                    client.send(req).await,
                    Err(AdapterError::Refused(LISTENER_UNTRUSTED))
                ),
                "{url}"
            );
        }
    }
    assert_eq!(server.accepted(), 0);
    let target = Target::Entered(EnteredUrl::parse(&format!("http://localhost:{port}")).unwrap());
    let client = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_listening(told(vec![holder("0.0.0.0", Some(OWN), None)]));
    for req in carrying(&target) {
        assert_eq!(client.send(req).await.unwrap().status(), 200);
    }
    assert_eq!(server.accepted(), 4);
}

/// Nothing listening at the address: no connection is made, and the
/// answer is the same as a closed port's.
#[tokio::test]
async fn nobody_listening_is_unreachable_without_connecting() {
    let server = Counting::start().await;
    let target = loopback(server.port());
    let client = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_listening(told(vec![holder("::1", Some(OWN), None)]));
    let got = client
        .send(ProbeRequest::new(&target, path(), limits()).post(b"x".to_vec()))
        .await;
    assert!(matches!(got, Err(AdapterError::Unreachable)));
    assert_eq!(server.accepted(), 0);
}

/// The real lookup, where the system can tell: a listener in this process
/// runs under this process's own account, so it's reached.
#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn a_listener_of_this_process_is_reached() {
    let server = Counting::start().await;
    let target = loopback(server.port());
    let client = CompanionHttp::new().unwrap().with_peer(std::sync::Arc::new(
        lodestar_companions::loopback::peer_or_own,
    ));
    for req in carrying(&target) {
        assert_eq!(client.send(req).await.unwrap().status(), 200);
    }
    assert_eq!(server.accepted(), 4);
}

/// A companion a bare probe found on `::1` gets what carries something
/// there only once its listener there passes: another account's is
/// refused, with only the probe sent.
#[tokio::test]
async fn a_port_found_on_ipv6_loopback_is_checked_there() {
    let Ok(v6) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await else {
        assert!(
            std::env::var_os("CI").is_none(),
            "::1 can't be bound here, so the IPv6 check is untested"
        );
        eprintln!("::1 unavailable here: the IPv6 check wasn't exercised");
        return;
    };
    let server = Counting::on(v6);
    let port = server.port();
    // Nothing of this test's on 127.0.0.1 at that port: if something else
    // is, the probe can't reach ::1, and there's nothing to check.
    if std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() {
        eprintln!("127.0.0.1:{port} is taken here: the IPv6 check wasn't exercised");
        return;
    }
    let target = loopback(port);
    let client = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_listening(told(vec![holder("::1", Some(OTHER), None)]));
    let got = client
        .send(ProbeRequest::new(&target, path(), limits()))
        .await
        .unwrap();
    assert_eq!(got.status(), 200);
    assert_eq!(
        client.listener_verdict(&target).await,
        Some((port, Verdict::Untrusted(Some(Listener::Account(OTHER)))))
    );
    for req in carrying(&target) {
        assert!(matches!(
            client.send(req).await,
            Err(AdapterError::Refused(LISTENER_UNTRUSTED))
        ));
    }
    assert_eq!(server.accepted(), 1, "only the probe reached it");
}

/// Entered loopback addresses in any form are checked; over TLS, the
/// certificate tells who answers, so nothing is read.
#[tokio::test]
async fn entered_loopback_addresses_in_any_form_are_checked() {
    let server = Counting::start().await;
    let port = server.port();
    let client = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_listening(told(vec![
            holder("0.0.0.0", Some(OTHER), None),
            holder("::", Some(OTHER), None),
        ]));
    for url in [
        format!("http://[::1]:{port}"),
        format!("http://[::ffff:127.0.0.1]:{port}"),
        format!("http://127.0.0.1:{port}/"),
    ] {
        let Ok(base) = EnteredUrl::parse(&url) else {
            continue;
        };
        let target = Target::Entered(base);
        let got = client
            .send(ProbeRequest::new(&target, path(), limits()).post(b"x".to_vec()))
            .await;
        assert!(
            matches!(got, Err(AdapterError::Refused(LISTENER_UNTRUSTED))),
            "{url}"
        );
    }
    assert_eq!(server.accepted(), 0);
    let tls = Target::Entered(EnteredUrl::parse(&format!("https://127.0.0.1:{port}")).unwrap());
    assert_eq!(client.listener_verdict(&tls).await, None);
    let got = client
        .send(ProbeRequest::new(&tls, path(), limits()).post(b"x".to_vec()))
        .await;
    assert!(
        !matches!(got, Err(AdapterError::Refused(_))),
        "{:?}",
        got.map(|r| r.status())
    );
}

/// What the guided path reads ahead of sending: the port and its verdict,
/// and nothing where no check applies.
#[tokio::test]
async fn the_verdict_names_the_listener_to_approve() {
    let target = loopback(8080);
    let other = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_listening(told(vec![holder("127.0.0.1", Some(OTHER), None)]));
    assert_eq!(
        other.listener_verdict(&target).await,
        Some((8080, Verdict::Untrusted(Some(Listener::Account(OTHER)))))
    );
    let ours = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_listening(told(vec![holder("127.0.0.1", Some(OWN), None)]));
    assert_eq!(
        ours.listener_verdict(&target).await,
        Some((8080, Verdict::Trusted))
    );
    let unread = CompanionHttp::new()
        .unwrap()
        .with_peer(std::sync::Arc::new(
            lodestar_companions::loopback::peer_or_own,
        ))
        .with_listening(|_| None);
    assert_eq!(
        unread.listener_verdict(&target).await,
        Some((8080, Verdict::Unverified))
    );
    let name = Target::Entered(EnteredUrl::parse("http://qbittorrent.lan:8080").unwrap());
    assert_eq!(other.listener_verdict(&name).await, None);
}

/// Where the account can't be read, an approval by program holds for that
/// run of it in the active console session: the same process is reached,
/// and a new one at the same path (another process id, creation time or
/// session) is refused with nothing sent. One outside the console session
/// can't be told.
#[tokio::test]
async fn a_program_approval_holds_for_that_run_alone() {
    let server = Counting::start().await;
    let port = server.port();
    let target = loopback(port);
    let exe = r"C:\Program Files\qBittorrent\qbittorrent.exe";
    let run = move |pid, created, session| Program {
        path: exe.to_owned(),
        pid,
        created,
        session,
    };
    let approved = Arc::new(Approved::new());
    let send = |pid, created, session, console: u32| {
        let client = CompanionHttp::new()
            .unwrap()
            .with_peer(std::sync::Arc::new(
                lodestar_companions::loopback::peer_or_own,
            ))
            .with_approved(Arc::clone(&approved))
            .with_listening(move |_| {
                Some(Listening {
                    own: OWN,
                    holders: vec![Holder {
                        bound: "0.0.0.0".parse().unwrap(),
                        account: None,
                        program: Some(run(pid, created, session)),
                        kin: Kin::Apart,
                    }],
                    console: Some(console),
                })
            });
        let target = target.clone();
        async move {
            client
                .send(ProbeRequest::new(&target, path(), limits()).post(b"x".to_vec()))
                .await
                .map(|r| r.status())
        }
    };
    approved.set(port, Listener::Program(run(40, 7, CONSOLE)));
    assert_eq!(send(40, 7, CONSOLE, CONSOLE).await, Ok(200));
    assert_eq!(server.accepted(), 1);
    for (pid, created) in [(41, 7), (40, 8)] {
        assert_eq!(
            send(pid, created, CONSOLE, CONSOLE).await,
            Err(AdapterError::Refused(LISTENER_UNTRUSTED))
        );
    }
    // Another session, approved as it is or not, can't be told.
    approved.set(port, Listener::Program(run(40, 7, 2)));
    assert_eq!(
        send(40, 7, 2, CONSOLE).await,
        Err(AdapterError::Refused(LISTENER_UNVERIFIED))
    );
    assert_eq!(server.accepted(), 1);
}

#[tokio::test]
async fn a_listener_under_another_account_gets_no_sign_in() {
    let server = Counting::start().await;
    let target = loopback(server.port());
    // The port's listener reads as Lodestar's own; each connection's
    // server side is judged once connected.
    for (account, code) in [
        (Some(OTHER), LISTENER_UNTRUSTED),
        (None, LISTENER_UNVERIFIED),
    ] {
        let client = CompanionHttp::new()
            .unwrap()
            .with_listening(told(vec![holder("127.0.0.1", Some(OWN), None)]))
            .with_peer(held_by(account));
        for req in carrying(&target) {
            assert!(
                matches!(client.send(req).await, Err(AdapterError::Refused(c)) if c == code),
                "{code}"
            );
        }
    }
    server.settled(8).await;
    assert_eq!(server.bytes(), 0);
}

#[tokio::test]
async fn each_new_connections_server_side_is_judged() {
    let server = Counting::start().await;
    let target = loopback(server.port());
    let changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&changed);
    let read: lodestar_companions::loopback::PeerRead =
        Arc::new(move |_, remote: SocketAddr, _| {
            let account = if flag.load(Ordering::SeqCst) {
                OTHER
            } else {
                OWN
            };
            held_by(Some(account))(remote, remote, std::time::SystemTime::now())
        });
    let client = CompanionHttp::new()
        .unwrap()
        .with_listening(told(vec![holder("127.0.0.1", Some(OWN), None)]))
        .with_peer(read);
    let key = || {
        ProbeRequest::new(&target, path(), limits()).header(
            HeaderName::new("X-Api-Key").unwrap(),
            HeaderValue::secret(Secret::new("k")).unwrap(),
        )
    };
    assert_eq!(client.send(key()).await.unwrap().status(), 200);
    server.settled(1).await;
    let before = server.bytes();
    assert!(before > 0);
    // The server closed that connection; the next one's server side reads
    // as another account's.
    changed.store(true, Ordering::SeqCst);
    assert!(matches!(
        client.send(key()).await,
        Err(AdapterError::Refused(c)) if c == LISTENER_UNTRUSTED
    ));
    server.settled(2).await;
    assert_eq!(server.bytes(), before);
}

#[tokio::test]
async fn an_approved_listener_is_reached_after_connecting() {
    let server = Counting::start().await;
    let target = loopback(server.port());
    let approved = Arc::new(Approved::new());
    approved.set(server.port(), Listener::Account(OTHER));
    let client = CompanionHttp::new()
        .unwrap()
        .with_approved(Arc::clone(&approved))
        .with_listening(told(vec![holder("127.0.0.1", Some(OTHER), None)]))
        .with_peer(held_by(Some(OTHER)));
    for req in carrying(&target) {
        assert_eq!(client.send(req).await.unwrap().status(), 200);
    }
    // Approved for another port, it isn't for this one.
    approved.clear(server.port());
    approved.set(server.port().wrapping_add(1), Listener::Account(OTHER));
    let client = CompanionHttp::new()
        .unwrap()
        .with_approved(approved)
        .with_listening(told(vec![holder("127.0.0.1", Some(OWN), None)]))
        .with_peer(held_by(Some(OTHER)));
    for req in carrying(&target) {
        assert!(matches!(
            client.send(req).await,
            Err(AdapterError::Refused(c)) if c == LISTENER_UNTRUSTED
        ));
    }
}

#[tokio::test]
async fn bare_probes_reach_a_listener_the_connection_check_refuses() {
    let server = Counting::start().await;
    let target = loopback(server.port());
    let client = CompanionHttp::new()
        .unwrap()
        .with_listening(told(vec![holder("127.0.0.1", Some(OWN), None)]))
        .with_peer(held_by(Some(OTHER)));
    for _ in 0..2 {
        let probe = ProbeRequest::new(&target, path(), limits());
        assert_eq!(client.send(probe).await.unwrap().status(), 200);
    }
    // What carries something after them gets a connection of its own, and
    // nothing is sent on it.
    server.settled(2).await;
    let before = server.bytes();
    let req = ProbeRequest::new(&target, path(), limits()).post(b"password=x".to_vec());
    assert!(matches!(
        client.send(req).await,
        Err(AdapterError::Refused(c)) if c == LISTENER_UNTRUSTED
    ));
    server.settled(3).await;
    assert_eq!(server.bytes(), before);
}

#[tokio::test]
async fn an_entered_host_address_is_checked_like_loopback() {
    // This machine's one other address, as the client is told; nothing
    // listens there, so every answer below comes from the check ahead.
    let host = "10.255.255.1";
    let target = Target::Entered(EnteredUrl::parse(&format!("http://{host}:8080")).unwrap());
    let at = |holders| {
        CompanionHttp::new()
            .unwrap()
            .with_host(move || vec![ip(host)])
            .with_listening(told(holders))
    };
    let other = at(vec![holder("0.0.0.0", Some(OTHER), None)]);
    for req in carrying(&target) {
        assert!(matches!(
            other.send(req).await,
            Err(AdapterError::Refused(c)) if c == LISTENER_UNTRUSTED
        ));
    }
    assert_eq!(
        other.listener_verdict(&target).await,
        Some((8080, Verdict::Untrusted(Some(Listener::Account(OTHER)))))
    );
    let unread = CompanionHttp::new()
        .unwrap()
        .with_host(move || vec![ip(host)])
        .with_listening(|_| None);
    assert_eq!(
        unread.listener_verdict(&target).await,
        Some((8080, Verdict::Unverified))
    );
    // Not one of this machine's addresses: no listener check applies.
    let elsewhere = CompanionHttp::new()
        .unwrap()
        .with_host(Vec::new)
        .with_listening(|_| None);
    assert_eq!(elsewhere.listener_verdict(&target).await, None);
}
