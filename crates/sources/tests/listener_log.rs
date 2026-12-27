//! X-source-says-listener: a refused listener is logged when the refusal
//! starts, not at each try, with the source and the reason and no address.
//! Its own test binary: it sets the process's peer check and its log.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

use lodestar_integrations::net::{ListenerRefusal, NetPolicy, PeerCheck, set_peer_check};
use lodestar_sources::egress::NoCredentials;
use lodestar_sources::{BoxFuture, Egress, EgressFactory, Endpoints, Fetch, HttpError, Request};

/// Refuses every listener for the reason set, or none.
struct Says(Arc<Mutex<Option<ListenerRefusal>>>);

impl Says {
    fn now(&self) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        let why = *self.0.lock().unwrap();
        Box::pin(async move { why.map_or(Ok(()), Err) })
    }
}

impl PeerCheck for Says {
    fn check(
        &self,
        _: SocketAddr,
        _: SocketAddr,
        _: std::time::SystemTime,
    ) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        self.now()
    }
    fn is_local(&self, _: IpAddr) -> bool {
        true
    }
    fn listener(&self, _: SocketAddr) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        self.now()
    }
    fn connected(
        &self,
        _: SocketAddr,
        _: SocketAddr,
        _: std::time::SystemTime,
    ) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        self.now()
    }
}

/// Everything logged in this test binary, from a global subscriber.
fn capture_logs() -> Arc<Mutex<Vec<u8>>> {
    struct W(Arc<Mutex<Vec<u8>>>);
    impl io::Write for W {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let buf = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&buf);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || W(Arc::clone(&sink)))
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    for e in lodestar_integrations::log_events::CATALOGUE.events {
        e.set_on(true);
    }
    buf
}

/// Answers every request on 127.0.0.1 with a 200; its port. Ends with the
/// test process.
fn server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { continue };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && matches!(sock.read(&mut byte), Ok(1)) {
                head.push(byte[0]);
            }
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    port
}

#[tokio::test]
async fn a_refusal_is_logged_when_it_starts_and_not_at_each_try() {
    let logs = capture_logs();
    let says = Arc::new(Mutex::new(None));
    set_peer_check(Arc::new(Says(says.clone()))).unwrap();
    let url = format!("http://127.0.0.1:{}/", server());
    let egress = EgressFactory::new(Arc::new(NoCredentials))
        .build(
            "prowlarr",
            &Egress::Direct,
            Endpoints::user_entered(NetPolicy::download_client()),
        )
        .await;
    let lines = || {
        let all = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        all.lines()
            .filter(|l| l.contains("integrations.source_listener_refused"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mut expected = 0;
    // Each start, each other reason, and each start after an answer.
    for step in [
        None,
        Some(ListenerRefusal::Untrusted),
        Some(ListenerRefusal::Unverified),
        None,
        Some(ListenerRefusal::Unverified),
    ] {
        *says.lock().unwrap() = step;
        for _ in 0..3 {
            let got = egress.fetch(&Request::get(url.as_str())).await;
            match step {
                None => assert_eq!(got.unwrap().status, 200),
                Some(why) => assert_eq!(got.unwrap_err(), HttpError::Listener(why)),
            }
        }
        expected += usize::from(step.is_some());
        let seen = lines();
        assert_eq!(seen.len(), expected, "{step:?}: {seen:#?}");
        if let (Some(why), Some(last)) = (step, seen.last()) {
            assert!(
                last.contains("prowlarr") && last.contains(why.code()),
                "{last}"
            );
            assert!(!last.contains("127.0.0.1"), "{last}");
        }
    }
}
