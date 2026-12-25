//! A loopback address nobody answers at, for the tests of more than one
//! binary and crate: each includes this file with `#[path]`.

use std::net::{SocketAddr, TcpListener, TcpStream};

/// Holds a [`refused_addr`] port: the two ends of a connection to it.
#[allow(dead_code)]
pub struct Held(TcpStream, TcpStream);

/// A loopback address where connecting is refused, for as long as the
/// returned [`Held`] lives.
///
/// The port's listener is closed, so a new connection is refused at
/// once on every OS. A connection accepted on it stays open, so the OS
/// counts the port as in use and never gives it to another socket bound
/// to port 0, which is how the tests' servers bind. (Dropping the
/// listener alone freed the port: a server another test started could be
/// given it, answer, and see a connection its own test didn't make. A
/// socket that is bound but doesn't listen holds the port too, but macOS
/// leaves a connection to it unanswered until the client times out.)
pub fn refused_addr() -> (Held, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let client = TcpStream::connect(addr).unwrap();
    let (server, _) = listener.accept().unwrap();
    (Held(client, server), addr)
}
