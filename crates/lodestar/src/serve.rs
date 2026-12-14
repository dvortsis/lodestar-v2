//! Serves the HTTP surface on the API listener, with bounds on what one
//! client, and all clients together, may hold open.
//!
//! - **Request head:** a client has [`Limits::head`] to send a request's
//!   head, timed from when the connection waits for one. That includes an
//!   idle kept-alive connection between requests, so the same bound closes
//!   idle connections. A response being sent (an event stream, a log
//!   stream, an export) isn't timed by it.
//! - **Request body:** once a handler starts reading a body, the whole of
//!   it has [`Limits::body`] to arrive. A body nobody reads yet (an upload
//!   waiting for its turn) isn't timed.
//! - **Sending:** a write that makes no progress for [`Limits::write`]
//!   ends the connection: a client that stops reading can't keep its place
//!   for ever. A healthy event stream writes a heartbeat well within it.
//! - **Connections:** at most [`Limits::total`] open at once. Past that, no
//!   new connection is taken until one closes. At most
//!   [`Limits::per_address`] from one address (an IPv6 address counts with
//!   the rest of its /64); one more is closed at once. Connections from a
//!   trusted proxy count toward the total only.
//! - **Shutdown:** when `signal` resolves, nothing new is taken, idle
//!   connections close, and those mid-request close after their answer.
//!   The caller bounds how long that may take.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use hyper::body::{Bytes, Frame, Incoming, SizeHint};
use hyper::service::Service as _;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};

/// What the server allows clients (see the module docs).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub head: Duration,
    pub body: Duration,
    pub write: Duration,
    pub total: usize,
    pub per_address: usize,
}

/// The API listener's limits (runner, 2026-12-13).
pub const LIMITS: Limits = Limits {
    head: Duration::from_secs(30),
    body: Duration::from_secs(90),
    write: Duration::from_secs(120),
    total: 256,
    per_address: 32,
};

/// Serves `app` on `listener` until `signal` resolves and every connection
/// has closed. `trusted` says whether a peer is a trusted proxy; `tune` is
/// applied to each accepted socket.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    limits: Limits,
    trusted: impl Fn(IpAddr) -> bool,
    tune: impl Fn(&mut TcpStream),
    signal: impl Future<Output = ()>,
) {
    let slots = Arc::new(Semaphore::new(limits.total));
    let addresses = Addresses::default();
    let (closing_tx, closing) = watch::channel(false);
    // Each connection holds a sender; `recv` ends once all are dropped.
    let (open_tx, mut open) = mpsc::channel::<()>(1);
    tokio::pin!(signal);
    loop {
        let slot = tokio::select! {
            slot = slots.clone().acquire_owned() => slot.expect("never closed"),
            () = &mut signal => break,
        };
        let (mut tcp, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                Err(e) => {
                    if !is_connection_error(&e) {
                        // The listener's own error: wait a moment before accepting again.
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_secs(1)) => {}
                            () = &mut signal => break,
                        }
                    }
                    continue;
                }
            },
            () = &mut signal => break,
        };
        let ip = peer.ip().to_canonical();
        let counted = if trusted(ip) {
            None
        } else {
            match addresses.admit(ip, limits.per_address) {
                Some(held) => Some(held),
                // Closed at once; the slot goes back.
                None => continue,
            }
        };
        tune(&mut tcp);
        let conn = Conn {
            app: app.clone(),
            peer,
            limits,
            _slot: slot,
            _counted: counted,
            _open: open_tx.clone(),
        };
        tokio::spawn(conn.run(tcp, closing.clone()));
    }
    drop(listener);
    let _ = closing_tx.send(true);
    drop(open_tx);
    let _ = open.recv().await;
}

/// The accept errors that are one client's, not the listener's.
fn is_connection_error(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionAborted, ConnectionRefused, ConnectionReset};
    matches!(
        e.kind(),
        ConnectionRefused | ConnectionAborted | ConnectionReset
    )
}

/// One accepted connection and what it holds until it closes.
struct Conn {
    app: Router,
    peer: SocketAddr,
    limits: Limits,
    _slot: OwnedSemaphorePermit,
    _counted: Option<Held>,
    _open: mpsc::Sender<()>,
}

impl Conn {
    async fn run(self, tcp: TcpStream, mut closing: watch::Receiver<bool>) {
        let Conn {
            app, peer, limits, ..
        } = &self;
        let (router, peer, body) = (TowerToHyperService::new(app.clone()), *peer, limits.body);
        let service = hyper::service::service_fn(move |req: Request<Incoming>| {
            let mut req = req.map(|b| Body::new(Timed::new(b, body)));
            req.extensions_mut().insert(ConnectInfo(peer));
            router.call(req)
        });
        let mut builder = hyper::server::conn::http1::Builder::new();
        builder
            .timer(TokioTimer::new())
            .header_read_timeout(limits.head)
            .keep_alive(true);
        let conn = builder.serve_connection(TokioIo::new(Stalls::new(tcp, limits.write)), service);
        tokio::pin!(conn);
        let mut asked = false;
        loop {
            tokio::select! {
                _ = conn.as_mut() => break,
                _ = closing.wait_for(|c| *c), if !asked => {
                    asked = true;
                    conn.as_mut().graceful_shutdown();
                }
            }
        }
    }
}

/// Open connections per address group, for [`Limits::per_address`].
#[derive(Clone, Default)]
struct Addresses(Arc<Mutex<HashMap<IpAddr, usize>>>);

/// One counted connection; uncounted when dropped.
struct Held {
    addresses: Addresses,
    group: IpAddr,
}

impl Addresses {
    fn admit(&self, ip: IpAddr, most: usize) -> Option<Held> {
        let group = group(ip);
        let mut open = self.0.lock().expect("address counts lock");
        let n = open.entry(group).or_insert(0);
        if *n >= most {
            if *n == 0 {
                open.remove(&group);
            }
            return None;
        }
        *n += 1;
        Some(Held {
            addresses: self.clone(),
            group,
        })
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.0.lock().expect("address counts lock").len()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut open = self.addresses.0.lock().expect("address counts lock");
        if let Some(n) = open.get_mut(&self.group) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.group);
            }
        }
    }
}

/// The key an address is counted under: an IPv4 address (IPv4-mapped
/// ones as IPv4), or an IPv6 address's /64.
fn group(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let bits = u128::from(v6) & !((1u128 << 64) - 1);
            IpAddr::V6(Ipv6Addr::from(bits))
        }
        v4 => v4,
    }
}

/// A request body that fails once it has taken longer than `limit` since
/// it was first read.
struct Timed {
    inner: Incoming,
    limit: Duration,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Timed {
    fn new(inner: Incoming, limit: Duration) -> Timed {
        Timed {
            inner,
            limit,
            deadline: None,
        }
    }
}

/// A body that didn't arrive in time.
#[derive(Debug)]
struct BodyTimeout;

impl std::fmt::Display for BodyTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the request body took too long to arrive")
    }
}

impl std::error::Error for BodyTimeout {}

impl hyper::body::Body for Timed {
    type Data = Bytes;
    type Error = axum::BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::BoxError>>> {
        if self.inner.is_end_stream() {
            return Poll::Ready(None);
        }
        let limit = self.limit;
        let deadline = self
            .deadline
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        let late = deadline.as_mut().poll(cx).is_ready();
        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Ready(frame) => Poll::Ready(frame.map(|f| f.map_err(Into::into))),
            Poll::Pending if late => Poll::Ready(Some(Err(BodyTimeout.into()))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// A connection whose writes fail once one has waited `limit` without
/// progress.
struct Stalls {
    io: TcpStream,
    limit: Duration,
    waiting: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Stalls {
    fn new(io: TcpStream, limit: Duration) -> Stalls {
        Stalls {
            io,
            limit,
            waiting: None,
        }
    }

    /// `polled` as it came, with the wait for progress started, kept or
    /// cleared; an error once the wait has passed.
    fn timed<T>(
        &mut self,
        cx: &mut Context<'_>,
        polled: Poll<std::io::Result<T>>,
    ) -> Poll<std::io::Result<T>> {
        if polled.is_ready() {
            self.waiting = None;
            return polled;
        }
        let limit = self.limit;
        let waiting = self
            .waiting
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        match waiting.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(std::io::ErrorKind::TimedOut.into())),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncRead for Stalls {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stalls {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let polled = Pin::new(&mut self.io).poll_write(cx, buf);
        self.timed(cx, polled)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        let polled = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
        self.timed(cx, polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let polled = Pin::new(&mut self.io).poll_flush(cx);
        self.timed(cx, polled)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod tests;
