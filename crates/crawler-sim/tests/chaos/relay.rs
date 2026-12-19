//! A worker's way to the coordinator: a TCP relay on loopback that the
//! worker dials instead of the coordinator. It follows the coordinator to
//! its new port after a restart, and injects the network's faults:
//! - a partition ([`Relay::cut`]) holds bytes in one or both directions,
//!   end of stream included, as TCP does while a link is down; healing
//!   lets them through in order;
//! - [`Relay::sever`] closes every connection, both ends.
//!
//! It only moves bytes: the TLS session runs end to end through it.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::plan::Cut;

/// Whether each direction passes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Gate {
    up_held: bool,
    down_held: bool,
}

pub struct Relay {
    pub addr: SocketAddr,
    target: Arc<Mutex<SocketAddr>>,
    gate: watch::Sender<Gate>,
    pumps: Arc<Mutex<Vec<JoinHandle<()>>>>,
    accept: JoinHandle<()>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Relay {
    pub async fn start(target: SocketAddr) -> Relay {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a relay port");
        let addr = listener.local_addr().expect("its address");
        let target = Arc::new(Mutex::new(target));
        let (gate, _) = watch::channel(Gate::default());
        let pumps: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let accept = {
            let (target, gate, pumps) = (target.clone(), gate.clone(), pumps.clone());
            tokio::spawn(async move {
                while let Ok((inbound, _)) = listener.accept().await {
                    let to = *lock(&target);
                    let Ok(outbound) = TcpStream::connect(to).await else {
                        continue;
                    };
                    let _ = inbound.set_nodelay(true);
                    let _ = outbound.set_nodelay(true);
                    let (ir, iw) = inbound.into_split();
                    let (or, ow) = outbound.into_split();
                    let up = tokio::spawn(pump(ir, ow, gate.subscribe(), |g| g.up_held));
                    let down = tokio::spawn(pump(or, iw, gate.subscribe(), |g| g.down_held));
                    let mut p = lock(&pumps);
                    p.retain(|h| !h.is_finished());
                    p.push(up);
                    p.push(down);
                }
            })
        };
        Relay {
            addr,
            target,
            gate,
            pumps,
            accept,
        }
    }

    /// New connections go to `to` (the coordinator's new port).
    pub fn retarget(&self, to: SocketAddr) {
        *lock(&self.target) = to;
    }

    pub fn cut(&self, cut: Cut) {
        self.gate.send_replace(Gate {
            up_held: matches!(cut, Cut::Up | Cut::Both),
            down_held: matches!(cut, Cut::Down | Cut::Both),
        });
    }

    pub fn heal(&self) {
        self.gate.send_replace(Gate::default());
    }

    pub fn is_cut(&self) -> bool {
        *self.gate.borrow() != Gate::default()
    }

    /// Closes every connection through the relay (both ends see it drop).
    /// Held bytes are dropped with them.
    pub fn sever(&self) {
        for h in lock(&self.pumps).drain(..) {
            h.abort();
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.accept.abort();
        self.sever();
    }
}

/// Copies one direction. While `held` says so, what it reads waits in
/// order (end of stream too) until the gate opens.
async fn pump(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    mut gate: watch::Receiver<Gate>,
    held: fn(&Gate) -> bool,
) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        // An error ends the stream like an orderly close.
        let n: usize = from.read(&mut buf).await.unwrap_or_default();
        // Held: wait for the gate, whatever was read (or the end).
        while held(&gate.borrow_and_update()) {
            if gate.changed().await.is_err() {
                return;
            }
        }
        if n == 0 {
            let _ = to.shutdown().await;
            return;
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}
