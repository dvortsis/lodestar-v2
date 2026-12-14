use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};

use axum::routing::{get, post};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::*;

/// Every wait in these tests ends by this, or the test fails.
const WAIT: Duration = Duration::from_secs(10);

/// Short head and body waits, so a test that needs one to pass doesn't
/// wait long for it.
fn short() -> Limits {
    Limits {
        head: Duration::from_secs(2),
        body: Duration::from_secs(2),
        write: Duration::from_secs(60),
        total: 64,
        per_address: 64,
    }
}

/// Head waits no test reaches, for the tests about counting.
fn long(total: usize, per_address: usize) -> Limits {
    Limits {
        head: Duration::from_secs(60),
        body: Duration::from_secs(60),
        write: Duration::from_secs(60),
        total,
        per_address,
    }
}

struct Server {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    done: JoinHandle<()>,
    /// What `/stream` sends next.
    chunks: mpsc::Sender<Bytes>,
}

/// A body that sends what arrives on a channel, until it closes.
struct Chunks(mpsc::Receiver<Bytes>);

impl hyper::body::Body for Chunks {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0.poll_recv(cx).map(|b| b.map(|b| Ok(Frame::data(b))))
    }
}

async fn start(limits: Limits, trusted: fn(IpAddr) -> bool) -> Server {
    start_tuned(limits, trusted, |_| {}).await
}

async fn start_tuned(
    limits: Limits,
    trusted: fn(IpAddr) -> bool,
    tune: fn(&mut TcpStream),
) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (chunks, rx) = mpsc::channel(4);
    let rx = Arc::new(Mutex::new(Some(rx)));
    let app = Router::new()
        .route("/", get(|| async { "ok" }))
        .route(
            "/peer",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        )
        .route(
            "/big",
            get(|| async { Body::new(Zeros(BIG / ZEROS.len())) }),
        )
        .route(
            "/echo",
            post(|body: Bytes| async move { body.len().to_string() }),
        )
        .route(
            "/stream",
            get(move || {
                let rx = rx.lock().unwrap().take().expect("one stream per server");
                async move { Body::new(Chunks(rx)) }
            }),
        );
    let (stop, stopped) = oneshot::channel::<()>();
    let done = tokio::spawn(serve(listener, app, limits, trusted, tune, async {
        let _ = stopped.await;
    }));
    Server {
        addr,
        stop: Some(stop),
        done,
        chunks,
    }
}

fn nobody(_: IpAddr) -> bool {
    false
}

fn everybody(_: IpAddr) -> bool {
    true
}

/// Far more than the small socket buffers below hold.
const BIG: usize = 4 << 20;

/// One piece of `/big`.
static ZEROS: [u8; 64 << 10] = [0; 64 << 10];

/// `/big`'s body: this many pieces, each written on its own, since a
/// system may take one large write whole whatever its buffer size.
struct Zeros(usize);

impl hyper::body::Body for Zeros {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.0 == 0 {
            return Poll::Ready(None);
        }
        self.0 -= 1;
        Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(&ZEROS)))))
    }
}

/// A small socket buffer, set at both ends.
const SMALL: usize = 8 << 10;

const GET: &str = "GET / HTTP/1.1\r\nHost: t\r\n\r\n";

/// Reads until `done` says what arrived is enough, or the server closes.
async fn read_until(s: &mut TcpStream, done: impl Fn(&str) -> bool) -> String {
    let read = async {
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match s.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
            if done(&String::from_utf8_lossy(&got)) {
                break;
            }
        }
        String::from_utf8_lossy(&got).into_owned()
    };
    tokio::time::timeout(WAIT, read)
        .await
        .expect("an answer or a close within the wait")
}

/// A whole answer with a body of `Content-Length` bytes.
fn complete(r: &str) -> bool {
    let Some((head, body)) = r.split_once("\r\n\r\n") else {
        return false;
    };
    let length = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    body.len() >= length
}

/// Sends `req` and returns the answer: empty when the server closed.
async fn ask(s: &mut TcpStream, req: &str) -> String {
    if s.write_all(req.as_bytes()).await.is_err() {
        return String::new();
    }
    read_until(s, complete).await
}

/// Waits for the server to close `s`; anything it sends first is ignored.
async fn closes(s: &mut TcpStream) {
    read_until(s, |_| false).await;
}

async fn served(addr: SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let answer = ask(&mut s, GET).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer:?}");
    s
}

#[tokio::test]
async fn an_incomplete_request_is_closed() {
    let server = start(short(), nobody).await;
    let mut s = TcpStream::connect(server.addr).await.unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: t\r\n").await.unwrap();
    closes(&mut s).await;
}

#[tokio::test]
async fn an_idle_connection_is_closed() {
    let server = start(short(), nobody).await;
    let mut s = served(server.addr).await;
    closes(&mut s).await;
}

#[tokio::test]
async fn a_streaming_answer_outlives_the_head_wait() {
    let server = start(short(), nobody).await;
    let mut s = TcpStream::connect(server.addr).await.unwrap();
    s.write_all(b"GET /stream HTTP/1.1\r\nHost: t\r\n\r\n")
        .await
        .unwrap();
    server
        .chunks
        .send(Bytes::from_static(b"first"))
        .await
        .unwrap();
    let got = read_until(&mut s, |r| r.contains("first")).await;
    assert!(got.starts_with("HTTP/1.1 200"), "{got:?}");
    // Once an idle connection opened after it has been closed, the head
    // wait has passed for this one too.
    let mut idle = TcpStream::connect(server.addr).await.unwrap();
    closes(&mut idle).await;
    server
        .chunks
        .send(Bytes::from_static(b"later"))
        .await
        .unwrap();
    let got = read_until(&mut s, |r| r.contains("later")).await;
    assert!(got.contains("later"), "{got:?}");
}

#[tokio::test]
async fn a_body_that_arrives_too_slowly_is_refused() {
    let server = start(short(), nobody).await;
    let mut s = TcpStream::connect(server.addr).await.unwrap();
    s.write_all(b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 10\r\n\r\nx")
        .await
        .unwrap();
    let got = read_until(&mut s, complete).await;
    assert!(!got.starts_with("HTTP/1.1 2"), "{got:?}");
    closes(&mut s).await;
}

#[tokio::test]
async fn a_body_in_time_is_read() {
    let server = start(long(64, 64), nobody).await;
    let mut s = TcpStream::connect(server.addr).await.unwrap();
    let got = ask(
        &mut s,
        "POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 5\r\n\r\nhello",
    )
    .await;
    assert!(got.starts_with("HTTP/1.1 200"), "{got:?}");
    assert!(got.ends_with("\r\n\r\n5"), "{got:?}");
}

#[tokio::test]
async fn handlers_see_the_peer_address() {
    let server = start(long(64, 64), nobody).await;
    let mut s = TcpStream::connect(server.addr).await.unwrap();
    let got = ask(&mut s, "GET /peer HTTP/1.1\r\nHost: t\r\n\r\n").await;
    assert!(got.ends_with("\r\n\r\n127.0.0.1"), "{got:?}");
}

#[tokio::test]
async fn one_address_holds_a_limited_number_of_connections() {
    let server = start(long(64, 2), nobody).await;
    let first = served(server.addr).await;
    let _second = served(server.addr).await;
    let mut third = TcpStream::connect(server.addr).await.unwrap();
    assert_eq!(ask(&mut third, GET).await, "", "closed unanswered");
    // When one closes, its place is free again.
    drop(first);
    let again = async {
        loop {
            let mut s = TcpStream::connect(server.addr).await.unwrap();
            if !ask(&mut s, GET).await.is_empty() {
                break;
            }
        }
    };
    tokio::time::timeout(WAIT, again)
        .await
        .expect("a place frees within the wait");
}

#[tokio::test]
async fn a_trusted_proxy_counts_toward_the_total_only() {
    let server = start(long(64, 1), everybody).await;
    let _first = served(server.addr).await;
    let _second = served(server.addr).await;
}

#[tokio::test]
async fn a_trusted_proxy_still_holds_a_place_in_the_total() {
    let server = start(long(2, 1), everybody).await;
    let mut first = served(server.addr).await;
    // A trusted connection takes the last place.
    let trusted = served(server.addr).await;
    let mut third = TcpStream::connect(server.addr).await.unwrap();
    third.write_all(GET.as_bytes()).await.unwrap();
    // The server still answers the connections it holds, and the third
    // has had no answer by then.
    assert!(ask(&mut first, GET).await.starts_with("HTTP/1.1 200"));
    let mut buf = [0u8; 64];
    assert_eq!(
        third.try_read(&mut buf).map_err(|e| e.kind()),
        Err(std::io::ErrorKind::WouldBlock),
        "not answered yet"
    );
    drop(trusted);
    let got = read_until(&mut third, complete).await;
    assert!(got.starts_with("HTTP/1.1 200"), "{got:?}");
}

#[tokio::test]
async fn a_client_that_stops_reading_gives_up_its_place() {
    let limits = Limits {
        write: Duration::from_secs(1),
        ..long(1, 64)
    };
    // Small buffers at both ends, so the server's writes stop making
    // progress on every platform once the client stops reading.
    let small = |tcp: &mut TcpStream| {
        let _ = socket2::SockRef::from(&*tcp).set_send_buffer_size(SMALL);
    };
    let server = start_tuned(limits, nobody, small).await;
    // Asks for more than the socket buffers hold, and reads none of it.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(SMALL as u32).unwrap();
    let mut stuck = socket.connect(server.addr).await.unwrap();
    stuck
        .write_all(b"GET /big HTTP/1.1\r\nHost: t\r\n\r\n")
        .await
        .unwrap();
    let mut next = TcpStream::connect(server.addr).await.unwrap();
    next.write_all(GET.as_bytes()).await.unwrap();
    let got = read_until(&mut next, complete).await;
    assert!(got.starts_with("HTTP/1.1 200"), "{got:?}");
    drop(stuck);
}

#[tokio::test]
async fn past_the_total_a_connection_waits_for_a_free_place() {
    let server = start(long(2, 64), nobody).await;
    let mut first = served(server.addr).await;
    let _second = served(server.addr).await;
    let mut third = TcpStream::connect(server.addr).await.unwrap();
    third.write_all(GET.as_bytes()).await.unwrap();
    // The server still answers the connections it holds, and the third
    // has had no answer by then.
    assert!(ask(&mut first, GET).await.starts_with("HTTP/1.1 200"));
    let mut buf = [0u8; 64];
    assert_eq!(
        third.try_read(&mut buf).map_err(|e| e.kind()),
        Err(std::io::ErrorKind::WouldBlock),
        "not answered yet"
    );
    drop(first);
    let got = read_until(&mut third, complete).await;
    assert!(got.starts_with("HTTP/1.1 200"), "{got:?}");
}

#[tokio::test]
async fn stopping_closes_idle_connections_and_returns() {
    let mut server = start(long(64, 64), nobody).await;
    let mut s = served(server.addr).await;
    server.stop.take().unwrap().send(()).unwrap();
    closes(&mut s).await;
    tokio::time::timeout(WAIT, server.done)
        .await
        .expect("returns within the wait")
        .unwrap();
}

#[test]
fn addresses_are_counted_per_ipv4_address_and_ipv6_64() {
    let a = Addresses::default();
    let v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20));
    let mapped = IpAddr::V6(Ipv4Addr::new(192, 168, 1, 20).to_ipv6_mapped());
    let one = a.admit(v4, 2).unwrap();
    let two = a.admit(mapped, 2).unwrap();
    assert!(
        a.admit(v4, 2).is_none(),
        "the mapped form is the same address"
    );
    assert!(
        a.admit(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 21)), 2)
            .is_some(),
        "a neighbour is counted apart"
    );
    let six = |s: &str| s.parse::<IpAddr>().unwrap();
    let _x = a.admit(six("2001:db8:1:2::1"), 1).unwrap();
    assert!(
        a.admit(six("2001:db8:1:2:ffff::9"), 1).is_none(),
        "same /64"
    );
    let _y = a.admit(six("2001:db8:1:3::1"), 1).unwrap();
    drop((one, two));
    assert!(a.admit(v4, 2).is_some(), "freed when dropped");
}

#[test]
fn closed_connections_leave_no_count_behind() {
    let a = Addresses::default();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let held: Vec<_> = (0..3).map(|_| a.admit(ip, 3).unwrap()).collect();
    assert!(a.admit(ip, 3).is_none());
    assert_eq!(a.tracked(), 1);
    drop(held);
    assert_eq!(a.tracked(), 0);
}
