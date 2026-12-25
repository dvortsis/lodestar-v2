//! The PKI end to end, over real rustls handshakes in memory: joining,
//! mutual TLS, and every refusal (expired and reused tokens, a wrong CA, a
//! man in the middle, revoked, expired and unknown certificates, clock
//! skew, TLS 1.2, a missing certificate, rotation and restarts).

use std::sync::Arc;
use std::time::Duration;

use lodestar_integrations::SecretStore;
use lodestar_store::{Store, StoreConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::Acceptor;
use rustls::time_provider::TimeProvider;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, Error, ServerConfig, ServerConnection,
};

use crate::x509::{self, Role, Spec};
use crate::*;

const T0: i64 = 1_800_000_000;

#[derive(Debug)]
struct At(i64);

impl TimeProvider for At {
    fn current_time(&self) -> Option<UnixTime> {
        Some(UnixTime::since_unix_epoch(Duration::from_secs(
            self.0 as u64,
        )))
    }
}

/// A clock tests can move, for one long-lived configuration.
#[derive(Debug)]
struct Clock(std::sync::atomic::AtomicI64);

impl Clock {
    fn set(&self, t: i64) {
        self.0.store(t, std::sync::atomic::Ordering::SeqCst);
    }
}

impl TimeProvider for Clock {
    fn current_time(&self) -> Option<UnixTime> {
        let t = self.0.load(std::sync::atomic::Ordering::SeqCst);
        Some(UnixTime::since_unix_epoch(Duration::from_secs(t as u64)))
    }
}

fn at(t: i64) -> Option<Arc<dyn TimeProvider>> {
    Some(Arc::new(At(t)))
}

struct Cluster {
    store: Store,
    secrets: SecretStore,
    coord: Coordinator,
}

fn cluster(seed: u8) -> Cluster {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let secrets = SecretStore::from_key(&[seed; 32]);
    let coord = Coordinator::open(&mut store, &secrets, T0).unwrap();
    Cluster {
        store,
        secrets,
        coord,
    }
}

impl Cluster {
    fn token(&mut self, name: &str, now: i64) -> JoinToken {
        let token = self
            .coord
            .create_join_token(&mut self.store, name, now)
            .unwrap();
        // As the worker gets it: pasted text.
        JoinToken::parse(&token.expose()).unwrap()
    }

    fn join(&mut self, name: &str, now: i64) -> Credentials {
        let joining = Joining::new(self.token(name, now)).unwrap();
        // The join channel itself: the worker pins the coordinator by the
        // token's fingerprint.
        let outcome = handshake(&self.tls(now), joining.client_config(at(now)).unwrap());
        assert!(matches!(outcome, Outcome::Done(None)), "{outcome:?}");
        let grant = self
            .coord
            .redeem(&mut self.store, joining.token(), &joining.public_key(), now)
            .unwrap();
        joining.finish(grant, now).unwrap()
    }

    fn tls(&self, now: i64) -> CoordinatorTls {
        self.coord
            .tls()
            .with_time_provider(Arc::new(At(now)))
            .unwrap()
    }

    fn connect(&self, creds: &Credentials, now: i64) -> Outcome {
        self.connect_skewed(creds, now, now)
    }

    fn connect_skewed(&self, creds: &Credentials, coord_now: i64, worker_now: i64) -> Outcome {
        handshake(
            &self.tls(coord_now),
            creds.client_config(at(worker_now)).unwrap(),
        )
    }

    fn reopen(self, now: i64) -> Cluster {
        let Cluster {
            mut store, secrets, ..
        } = self;
        let coord = Coordinator::open(&mut store, &secrets, now).unwrap();
        Cluster {
            store,
            secrets,
            coord,
        }
    }
}

#[derive(Debug)]
enum Outcome {
    /// The handshake completed; the coordinator's view of the peer.
    Done(Option<PeerIdentity>),
    /// The coordinator found no configuration for the ClientHello.
    NoConfig,
    Server(Error),
    Client(Error),
}

fn handshake(tls: &CoordinatorTls, client: Arc<ClientConfig>) -> Outcome {
    let mut client = ClientConnection::new(client, coordinator_server_name()).unwrap();
    let mut acceptor = Acceptor::default();
    let accepted = loop {
        let mut buf = Vec::new();
        client.write_tls(&mut buf).unwrap();
        acceptor.read_tls(&mut buf.as_slice()).unwrap();
        match acceptor.accept() {
            Ok(Some(accepted)) => break accepted,
            Ok(None) => continue,
            Err((e, _)) => return Outcome::Server(e),
        }
    };
    let Some(config) = tls.config_for(&accepted.client_hello()) else {
        return Outcome::NoConfig;
    };
    let mut server = match accepted.into_connection(config) {
        Ok(server) => server,
        Err((e, _)) => return Outcome::Server(e),
    };
    for _ in 0..16 {
        if let Err(e) = transfer_to_client(&mut server, &mut client) {
            return Outcome::Client(e);
        }
        if let Err(e) = transfer_to_server(&mut client, &mut server) {
            return Outcome::Server(e);
        }
        if !server.is_handshaking() && !client.is_handshaking() {
            // Deliver anything sent after the handshake (session tickets,
            // if the server offered any), so a reused client config would
            // try to resume next time.
            if let Err(e) = transfer_to_client(&mut server, &mut client) {
                return Outcome::Client(e);
            }
            assert_eq!(server.handshake_kind(), Some(rustls::HandshakeKind::Full));
            return Outcome::Done(tls.identify(&server));
        }
    }
    panic!("handshake didn't finish");
}

fn transfer_to_client(
    server: &mut ServerConnection,
    client: &mut ClientConnection,
) -> Result<(), Error> {
    let mut buf = Vec::new();
    while server.wants_write() {
        server.write_tls(&mut buf).unwrap();
    }
    let mut slice = buf.as_slice();
    while !slice.is_empty() {
        client.read_tls(&mut slice).unwrap();
        client.process_new_packets()?;
    }
    Ok(())
}

fn transfer_to_server(
    client: &mut ClientConnection,
    server: &mut ServerConnection,
) -> Result<(), Error> {
    let mut buf = Vec::new();
    while client.wants_write() {
        client.write_tls(&mut buf).unwrap();
    }
    let mut slice = buf.as_slice();
    while !slice.is_empty() {
        server.read_tls(&mut slice).unwrap();
        server.process_new_packets()?;
    }
    Ok(())
}

/// A plain rustls server, for impostors.
fn handshake_with(server: ServerConfig, client: Arc<ClientConfig>) -> Outcome {
    let mut client = ClientConnection::new(client, coordinator_server_name()).unwrap();
    let mut server = ServerConnection::new(Arc::new(server)).unwrap();
    for _ in 0..16 {
        if let Err(e) = transfer_to_server(&mut client, &mut server) {
            return Outcome::Server(e);
        }
        if let Err(e) = transfer_to_client(&mut server, &mut client) {
            return Outcome::Client(e);
        }
        if !server.is_handshaking() && !client.is_handshaking() {
            return Outcome::Done(None);
        }
    }
    panic!("handshake didn't finish");
}

fn impostor(chain: Vec<CertificateDer<'static>>, key: &KeyPair, alpn: &[u8]) -> ServerConfig {
    let mut config = ServerConfig::builder_with_provider(crate::tls::provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, PrivateKeyDer::Pkcs8(key.pkcs8().to_vec().into()))
        .unwrap();
    config.alpn_protocols = vec![alpn.to_vec()];
    config
}

fn self_signed_ca(now: i64) -> (KeyPair, String, CertificateDer<'static>) {
    let key = KeyPair::generate().unwrap();
    let name = "Impostor CA".to_owned();
    let spec = Spec {
        role: Role::Ca,
        subject: &name,
        issuer: &name,
        public_key: &key.public_key(),
        not_before: now - 60,
        not_after: now + 86_400,
    };
    let cert = x509::certificate(&spec, &x509::random_serial().unwrap(), &key);
    (key, name, cert.into())
}

fn leaf(
    role: Role<'_>,
    issuer: &str,
    issuer_key: &KeyPair,
    now: i64,
) -> (KeyPair, CertificateDer<'static>) {
    let key = KeyPair::generate().unwrap();
    let spec = Spec {
        role,
        subject: "leaf",
        issuer,
        public_key: &key.public_key(),
        not_before: now - 60,
        not_after: now + 86_400,
    };
    let cert = x509::certificate(&spec, &x509::random_serial().unwrap(), issuer_key);
    (key, cert.into())
}

/// The certificate refusal, with rustls' time context dropped.
fn refused_cert(outcome: &Outcome) -> Option<CertificateError> {
    match outcome {
        Outcome::Server(Error::InvalidCertificate(e))
        | Outcome::Client(Error::InvalidCertificate(e)) => Some(match e {
            CertificateError::ExpiredContext { .. } => CertificateError::Expired,
            CertificateError::NotValidYetContext { .. } => CertificateError::NotValidYet,
            other => other.clone(),
        }),
        _ => None,
    }
}

#[test]
fn a_joined_worker_connects_with_mutual_tls() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    assert_eq!(creds.name(), "nas");
    assert_eq!(creds.worker(), WorkerId(1));
    let Outcome::Done(Some(peer)) = c.connect(&creds, T0 + 10) else {
        panic!("refused");
    };
    assert_eq!(
        (peer.worker, peer.name.as_str(), peer.renew_now),
        (WorkerId(1), "nas", false)
    );
    // A second worker gets the next id.
    assert_eq!(c.join("vps", T0).worker(), WorkerId(2));
}

#[test]
fn tokens_are_single_use_and_expire() {
    let mut c = cluster(1);

    // Reused with another key: the replay is refused, and still is after
    // a restart.
    let token = c.token("a", T0);
    let key = KeyPair::generate().unwrap().public_key();
    let other = KeyPair::generate().unwrap().public_key();
    c.coord.redeem(&mut c.store, &token, &key, T0).unwrap();
    assert!(matches!(
        c.coord.redeem(&mut c.store, &token, &other, T0 + 1),
        Err(JoinError::AlreadyUsed)
    ));
    let mut c = c.reopen(T0 + 2);
    assert!(matches!(
        c.coord.redeem(&mut c.store, &token, &other, T0 + 3),
        Err(JoinError::AlreadyUsed)
    ));
    // Once the spent record is forgotten, it's simply unknown.
    c.coord
        .maintain(&mut c.store, &c.secrets, T0 + JOIN_TOKEN_TTL_SECS)
        .unwrap();
    assert!(matches!(
        c.coord
            .redeem(&mut c.store, &token, &key, T0 + JOIN_TOKEN_TTL_SECS),
        Err(JoinError::Unknown)
    ));

    // Expired: valid up to the last second, refused at the TTL.
    let t1 = T0 + 10_000;
    let late = c.token("b", t1);
    assert!(matches!(
        c.coord
            .redeem(&mut c.store, &late, &key, t1 + JOIN_TOKEN_TTL_SECS),
        Err(JoinError::Expired)
    ));
    c.coord
        .redeem(&mut c.store, &late, &key, t1 + JOIN_TOKEN_TTL_SECS - 1)
        .unwrap();
}

/// The grant got lost (or the worker crashed before saving it): asking
/// again with the same token and key gets the same certificate back, until
/// the token expires or the certificate is revoked. Nothing else does.
#[test]
fn a_lost_grant_can_be_asked_for_again_with_the_same_key() {
    let mut c = cluster(1);
    let joining = Joining::new(c.token("nas", T0)).unwrap();
    let first = c
        .coord
        .redeem(&mut c.store, joining.token(), &joining.public_key(), T0)
        .unwrap();
    // The same answer, across a restart too, and it works.
    let mut c = c.reopen(T0 + 1);
    let again = c
        .coord
        .redeem(&mut c.store, joining.token(), &joining.public_key(), T0 + 2)
        .unwrap();
    assert_eq!((again.worker, &again.cert), (first.worker, &first.cert));
    assert_eq!(c.coord.certificates().len(), 1);
    let token = JoinToken::parse(&joining.token().expose()).unwrap();
    let key = joining.public_key();
    let creds = joining.finish(again, T0 + 2).unwrap();
    assert!(matches!(c.connect(&creds, T0 + 3), Outcome::Done(Some(_))));

    // Not with another key, not after the token's expiry, not once revoked.
    assert!(matches!(
        c.coord.redeem(&mut c.store, &token, &[9; 32], T0 + 3),
        Err(JoinError::AlreadyUsed)
    ));
    assert!(matches!(
        c.coord
            .redeem(&mut c.store, &token, &key, T0 + JOIN_TOKEN_TTL_SECS),
        Err(JoinError::AlreadyUsed)
    ));
    c.coord.revoke(&mut c.store, creds.worker()).unwrap();
    assert!(matches!(
        c.coord.redeem(&mut c.store, &token, &key, T0 + 4),
        Err(JoinError::AlreadyUsed)
    ));
}

#[test]
fn a_guessed_token_reads_as_unknown() {
    let mut c = cluster(1);
    let real = c.token("a", T0);
    let key = [5u8; 32];
    let fp = c.coord.ca_fingerprint();
    // A different id altogether.
    let guess = crate::join::JoinToken::new([0xee; 8], &[1; 32], fp);
    assert!(matches!(
        c.coord.redeem(&mut c.store, &guess, &key, T0),
        Err(JoinError::Unknown)
    ));
    // The right id with the wrong secret.
    let forged = crate::join::JoinToken::new(real.id(), &[1; 32], fp);
    assert!(matches!(
        c.coord.redeem(&mut c.store, &forged, &key, T0),
        Err(JoinError::Unknown)
    ));
    // The forgery didn't burn the real token.
    c.coord.redeem(&mut c.store, &real, &key, T0).unwrap();
}

#[test]
fn tokens_are_bound_to_one_live_name() {
    let mut c = cluster(1);
    assert!(matches!(
        c.coord.create_join_token(&mut c.store, "Bad Name", T0),
        Err(ClusterError::InvalidName)
    ));
    let first = c.token("nas", T0);
    let second = c.token("nas", T0);
    let key = [5u8; 32];
    let grant = c.coord.redeem(&mut c.store, &first, &key, T0).unwrap();
    assert_eq!(grant.name, "nas");
    assert!(matches!(
        c.coord.redeem(&mut c.store, &second, &key, T0),
        Err(JoinError::NameInUse)
    ));
    assert!(matches!(
        c.coord.create_join_token(&mut c.store, "nas", T0),
        Err(ClusterError::NameInUse)
    ));
    // Revoking frees the name; the waiting token works now.
    c.coord.revoke(&mut c.store, grant.worker).unwrap();
    c.coord.redeem(&mut c.store, &second, &key, T0).unwrap();
}

#[test]
fn open_tokens_are_capped() {
    let mut c = cluster(1);
    for i in 0..MAX_OPEN_TOKENS {
        c.coord
            .create_join_token(&mut c.store, &format!("w{i}"), T0)
            .unwrap();
    }
    assert!(matches!(
        c.coord.create_join_token(&mut c.store, "one-more", T0),
        Err(ClusterError::TooManyTokens)
    ));
    // Expired ones stop counting.
    c.coord
        .create_join_token(&mut c.store, "later", T0 + JOIN_TOKEN_TTL_SECS)
        .unwrap();
}

#[test]
fn the_join_channel_refuses_a_man_in_the_middle() {
    let mut c = cluster(1);
    let joining = Joining::new(c.token("nas", T0)).unwrap();
    let config = joining.client_config(at(T0)).unwrap();

    // Another Lodestar (or anyone with their own CA).
    let other = cluster(2);
    assert_eq!(
        refused_cert(&handshake(&other.tls(T0), config.clone())),
        Some(CertificateError::UnknownIssuer)
    );

    // An impostor that sends the real CA certificate (it's public) and a
    // leaf naming the real CA as its issuer, but signed with its own key.
    let real_ca = c.coord.ca_certificates()[0].clone();
    let (ca_key, _, _) = self_signed_ca(T0);
    let (key, cert) = leaf(Role::Coordinator, &c.coord.ca_name_for_test(), &ca_key, T0);
    let outcome = handshake_with(
        impostor(vec![cert, real_ca.clone()], &key, ALPN_JOIN),
        config.clone(),
    );
    assert_eq!(
        refused_cert(&outcome),
        Some(CertificateError::BadSignature),
        "{outcome:?}"
    );

    // A worker's real certificate, from the real CA, can't pose as the
    // coordinator: it's only for client authentication.
    let (wkey, wcert) = c.coord.issue_for_test(Role::Worker("evil"), T0);
    let outcome = handshake_with(impostor(vec![wcert, real_ca], &wkey, ALPN_JOIN), config);
    assert!(
        matches!(
            &outcome,
            Outcome::Client(Error::InvalidCertificate(
                CertificateError::InvalidPurposeContext {
                    required: rustls::ExtendedKeyPurpose::ServerAuth,
                    ..
                }
            ))
        ),
        "{outcome:?}"
    );
}

#[test]
fn a_certificate_from_another_cluster_is_refused_both_ways() {
    let mut a = cluster(1);
    let mut b = cluster(2);
    let from_a = a.join("nas", T0);
    let from_b = b.join("nas", T0);
    // A's worker at B: B doesn't trust A's CA.
    assert_eq!(
        refused_cert(&b.connect(&from_a, T0)),
        Some(CertificateError::UnknownIssuer)
    );
    // And A's worker doesn't trust B's coordinator either.
    assert_eq!(
        refused_cert(&handshake(
            &b.tls(T0),
            from_a.client_config(at(T0)).unwrap()
        )),
        Some(CertificateError::UnknownIssuer)
    );
    assert!(matches!(a.connect(&from_a, T0), Outcome::Done(Some(_))));
    assert!(matches!(b.connect(&from_b, T0), Outcome::Done(Some(_))));
}

#[test]
fn an_unrecorded_certificate_from_the_real_ca_is_refused() {
    // As if the CA key leaked: a valid chain the coordinator never issued.
    let c = cluster(1);
    let (key, cert) = c.coord.issue_for_test(Role::Worker("ghost"), T0);
    let config =
        crate::tls::cluster_client_config(&c.coord.ca_certificates(), cert, &key, at(T0)).unwrap();
    assert_eq!(
        refused_cert(&handshake(&c.tls(T0), config)),
        Some(CertificateError::ApplicationVerificationFailure)
    );
}

#[test]
fn revocation_applies_on_the_next_handshake_and_survives_restarts() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    let other = c.join("vps", T0);
    let Outcome::Done(Some(peer)) = c.connect(&creds, T0) else {
        panic!("refused");
    };
    // As the store has it, without the cluster's keys.
    let there = |s: &Store, at| crate::enrolled(s, at).unwrap().contains(&creds.worker());
    assert!(there(&c.store, creds.not_after() - 1));
    assert!(!there(&c.store, creds.not_after()), "run out");
    assert_eq!(c.coord.revoke(&mut c.store, creds.worker()).unwrap(), 1);
    assert!(!there(&c.store, 0), "revoked");
    assert_eq!(
        refused_cert(&c.connect(&creds, T0 + 1)),
        Some(CertificateError::Revoked)
    );
    assert_eq!(c.coord.revoked_serials(), vec![peer.serial]);
    assert!(matches!(
        c.coord.renew(&mut c.store, &peer, &[1; 32], T0 + 1),
        Err(ClusterError::Revoked)
    ));
    // Others are untouched.
    assert!(matches!(c.connect(&other, T0 + 1), Outcome::Done(Some(_))));

    let c = c.reopen(T0 + 2);
    assert_eq!(
        refused_cert(&c.connect(&creds, T0 + 3)),
        Some(CertificateError::Revoked)
    );
    assert!(matches!(c.connect(&other, T0 + 3), Outcome::Done(Some(_))));
}

#[test]
fn certificates_expire_and_tolerate_five_minutes_of_skew() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    let end = creds.not_after();
    assert_eq!(end, T0 + LEAF_LIFETIME_SECS);

    // The coordinator's clock past the end: refused.
    assert!(matches!(c.connect(&creds, end), Outcome::Done(Some(_))));
    assert_eq!(
        refused_cert(&c.connect(&creds, end + 1)),
        Some(CertificateError::Expired)
    );

    // A worker whose clock is four minutes behind still connects (both
    // certificates are backdated by the skew window)...
    let behind = T0 - CLOCK_SKEW_SECS + 60;
    assert!(matches!(
        c.connect_skewed(&creds, T0, behind),
        Outcome::Done(Some(_))
    ));
    assert!(matches!(
        c.connect_skewed(&creds, behind, T0),
        Outcome::Done(Some(_))
    ));
    // ...but not one past the window: the coordinator's certificate isn't
    // valid yet on the worker's clock, nor the worker's on the coordinator's.
    let far = T0 - CLOCK_SKEW_SECS - 1;
    assert_eq!(
        refused_cert(&c.connect_skewed(&creds, T0, far)),
        Some(CertificateError::NotValidYet)
    );
    assert_eq!(
        refused_cert(&c.connect_skewed(&creds, far, T0)),
        Some(CertificateError::NotValidYet)
    );
}

#[test]
fn renewal_happens_at_half_life_and_keeps_the_worker_connected() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    let half = T0 + LEAF_LIFETIME_SECS / 2;
    assert!(!creds.needs_renewal(half - 1));
    assert!(creds.needs_renewal(half));

    let Outcome::Done(Some(peer)) = c.connect(&creds, half) else {
        panic!("refused");
    };
    let renewal = creds.begin_renewal().unwrap();
    let grant = c
        .coord
        .renew(&mut c.store, &peer, &renewal.public_key(), half)
        .unwrap();
    let renewed = creds.renewed(renewal, grant, half).unwrap();
    assert_eq!(renewed.not_after(), half + LEAF_LIFETIME_SECS);

    // The coordinator renews its own certificate at half-life too.
    let before = c.coord.server_fingerprint();
    c.coord.maintain(&mut c.store, &c.secrets, half).unwrap();
    assert_ne!(c.coord.server_fingerprint(), before);
    let later = T0 + LEAF_LIFETIME_SECS + 60;
    assert!(matches!(c.connect(&renewed, later), Outcome::Done(Some(_))));
    assert_eq!(
        refused_cert(&c.connect(&creds, later)),
        Some(CertificateError::Expired)
    );
}

#[test]
fn a_grant_for_someone_else_is_refused() {
    let mut c = cluster(1);
    let joining = Joining::new(c.token("nas", T0)).unwrap();
    // A grant over a different key (a confused or hostile answer).
    let grant = c
        .coord
        .redeem(&mut c.store, joining.token(), &[9; 32], T0)
        .unwrap();
    assert!(matches!(
        joining.finish(grant, T0),
        Err(ClusterError::BadGrant)
    ));

    // A grant whose CA bundle isn't the one the token pinned.
    let other = cluster(2);
    let joining = Joining::new(c.token("vps", T0)).unwrap();
    let mut grant = c
        .coord
        .redeem(&mut c.store, joining.token(), &joining.public_key(), T0)
        .unwrap();
    grant.cas = other.coord.ca_certificates();
    assert!(matches!(
        joining.finish(grant, T0),
        Err(ClusterError::BadGrant)
    ));

    // A renewal answer for another worker.
    let mine = c.join("mine", T0);
    let theirs = c.join("theirs", T0);
    let later = T0 + RENEW_MIN_INTERVAL_SECS;
    let Outcome::Done(Some(peer)) = c.connect(&theirs, later) else {
        panic!("refused");
    };
    let renewal = mine.begin_renewal().unwrap();
    let grant = c
        .coord
        .renew(&mut c.store, &peer, &renewal.public_key(), later)
        .unwrap();
    assert!(matches!(
        mine.renewed(renewal, grant, later),
        Err(ClusterError::BadGrant)
    ));
}

#[test]
fn only_tls_1_3_with_a_certificate_and_one_known_protocol() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);

    // TLS 1.2.
    let mut tls12 = ClientConfig::builder_with_protocol_versions(&[&rustls::version::TLS12])
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    tls12.alpn_protocols = vec![ALPN_CLUSTER.to_vec()];
    assert!(matches!(
        handshake(&c.tls(T0), Arc::new(tls12)),
        Outcome::Server(Error::PeerIncompatible(_))
    ));

    // The cluster protocol without a certificate.
    let joining = Joining::new(c.token("vps", T0)).unwrap();
    let mut anonymous = (*joining.client_config(at(T0)).unwrap()).clone();
    anonymous.alpn_protocols = vec![ALPN_CLUSTER.to_vec()];
    assert!(matches!(
        handshake(&c.tls(T0), Arc::new(anonymous)),
        Outcome::Server(Error::NoCertificatesPresented)
    ));

    // No ALPN, an unknown one, or both.
    for alpn in [
        vec![],
        vec![b"h2".to_vec()],
        vec![ALPN_CLUSTER.to_vec(), ALPN_JOIN.to_vec()],
    ] {
        let mut config = (*creds.client_config(at(T0)).unwrap()).clone();
        config.alpn_protocols = alpn;
        assert!(matches!(
            handshake(&c.tls(T0), Arc::new(config)),
            Outcome::NoConfig
        ));
    }

    // A join connection identifies no one, even with a certificate.
    let mut join = (*creds.client_config(at(T0)).unwrap()).clone();
    join.alpn_protocols = vec![ALPN_JOIN.to_vec()];
    assert!(matches!(
        handshake(&c.tls(T0), Arc::new(join)),
        Outcome::Done(None)
    ));
}

#[test]
fn rotation_keeps_the_fleet_connected_through_the_overlap() {
    let mut c = cluster(1);
    let old_ca = c.coord.ca_fingerprint();
    let early = c.join("early", T0);
    let idle = c.join("idle", T0);

    c.coord
        .rotate_ca(&mut c.store, &c.secrets, T0 + 100)
        .unwrap();
    assert!(matches!(
        c.coord.rotate_ca(&mut c.store, &c.secrets, T0 + 101),
        Err(ClusterError::RotationInProgress)
    ));
    // The coordinator still presents the old CA's chain, so tokens pin it.
    assert_eq!(c.coord.ca_fingerprint(), old_ca);
    assert_eq!(c.coord.ca_certificates().len(), 2);

    // An old worker connects and is told to renew now.
    let Outcome::Done(Some(peer)) = c.connect(&early, T0 + 200) else {
        panic!("refused");
    };
    assert!(peer.renew_now);
    let renewal = early.begin_renewal().unwrap();
    let grant = c
        .coord
        .renew(&mut c.store, &peer, &renewal.public_key(), T0 + 200)
        .unwrap();
    let early = early.renewed(renewal, grant, T0 + 200).unwrap();
    let Outcome::Done(Some(peer)) = c.connect(&early, T0 + 300) else {
        panic!("refused");
    };
    assert!(!peer.renew_now);

    // A worker joining mid-rotation gets a new-CA certificate.
    let fresh = c.join("fresh", T0 + 300);

    // A restart mid-rotation keeps it, and the whole fleet still connects.
    let mut c = c.reopen(T0 + 400);
    assert_eq!(c.coord.ca_certificates().len(), 2);
    for (creds, renew_now) in [(&early, false), (&fresh, false), (&idle, true)] {
        let Outcome::Done(Some(peer)) = c.connect(creds, T0 + 400) else {
            panic!("refused");
        };
        assert_eq!(peer.renew_now, renew_now, "{}", creds.name());
    }

    // An open token pinned to the old CA holds the switch until it expires.
    let until = T0 + 100 + ROTATION_OVERLAP_SECS;
    let pinned = c.token("late", until - 60);
    assert_eq!(pinned.ca_fingerprint(), old_ca);
    c.coord.maintain(&mut c.store, &c.secrets, until).unwrap();
    assert_eq!(c.coord.ca_fingerprint(), old_ca);
    let end = until - 60 + JOIN_TOKEN_TTL_SECS;
    c.coord.maintain(&mut c.store, &c.secrets, end).unwrap();
    assert_ne!(c.coord.ca_fingerprint(), old_ca);
    assert_eq!(c.coord.ca_certificates().len(), 1);
    // Everything signed by the old CA is forgotten, and a week on, the rest
    // has expired too.
    assert!(c.coord.certificates().is_empty());
}

/// Connects and renews, as the protocol will at half-life.
fn renew(c: &mut Cluster, creds: Credentials, now: i64) -> Credentials {
    let Outcome::Done(Some(peer)) = c.connect(&creds, now) else {
        panic!("refused");
    };
    let r = creds.begin_renewal().unwrap();
    let grant = c
        .coord
        .renew(&mut c.store, &peer, &r.public_key(), now)
        .unwrap();
    creds.renewed(r, grant, now).unwrap()
}

#[test]
fn after_the_overlap_only_the_new_ca_is_trusted() {
    let mut c = cluster(1);
    let old_ca = c.coord.ca_fingerprint();
    let mut early = c.join("early", T0);
    let idle = c.join("idle", T0);
    c.coord
        .rotate_ca(&mut c.store, &c.secrets, T0 + 100)
        .unwrap();
    let mut fresh = c.join("fresh", T0 + 100);
    let until = T0 + 100 + ROTATION_OVERLAP_SECS;

    // Through the week, the online workers renew at half-life.
    let mut t = T0 + 100;
    while t + LEAF_LIFETIME_SECS / 2 < until {
        t += LEAF_LIFETIME_SECS / 2;
        c.coord.maintain(&mut c.store, &c.secrets, t).unwrap();
        early = renew(&mut c, early, t);
        fresh = renew(&mut c, fresh, t);
    }
    c.coord.maintain(&mut c.store, &c.secrets, until).unwrap();
    assert_ne!(c.coord.ca_fingerprint(), old_ca);
    assert_eq!(c.coord.ca_certificates().len(), 1);

    assert!(matches!(
        c.connect(&early, until + 1),
        Outcome::Done(Some(_))
    ));
    assert!(matches!(
        c.connect(&fresh, until + 1),
        Outcome::Done(Some(_))
    ));
    // The worker that never renewed holds only the old CA, so it no
    // longer recognises the coordinator; and its certificate is off the
    // record, so the coordinator wouldn't take it either.
    assert!(matches!(
        c.connect_skewed(&idle, T0 + 500, until + 1),
        Outcome::Client(Error::InvalidCertificate(CertificateError::UnknownIssuer))
    ));
    // And new tokens pin the new CA.
    let token = c.token("next", until + 2);
    assert_eq!(token.ca_fingerprint(), c.coord.ca_fingerprint());
    let _ = c.join("next2", until + 2);
}

#[test]
fn the_pki_survives_a_restart_and_needs_the_secrets_key() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    let fp = c.coord.ca_fingerprint();
    let c = c.reopen(T0 + 10);
    assert_eq!(c.coord.ca_fingerprint(), fp);
    assert!(matches!(c.connect(&creds, T0 + 11), Outcome::Done(Some(_))));

    // The database alone doesn't open: the keys are sealed outside it.
    let Cluster { mut store, .. } = c;
    let wrong = SecretStore::from_key(&[99; 32]);
    assert!(matches!(
        Coordinator::open(&mut store, &wrong, T0 + 12),
        Err(ClusterError::Secret(_))
    ));
    // No stored value holds a private key in the clear.
    for (_, value) in store.settings_with_prefix("cluster.").unwrap() {
        assert!(
            !value.contains("302e020100300506032b657004220420"),
            "{value}"
        );
    }
    // A record from a newer version (or tampered) is refused, not guessed.
    store
        .set_settings_text(&[("cluster.next_worker", "x")])
        .unwrap();
    assert!(matches!(
        Coordinator::open(&mut store, &SecretStore::from_key(&[1; 32]), T0 + 13),
        Err(ClusterError::Corrupt(_))
    ));
    // A deleted CA isn't quietly replaced while other cluster rows remain:
    // that would orphan every worker.
    store
        .update_settings_text(&[("cluster.next_worker", "2")], &["cluster.ca.current"])
        .unwrap();
    assert!(matches!(
        Coordinator::open(&mut store, &SecretStore::from_key(&[1; 32]), T0 + 14),
        Err(ClusterError::Corrupt(_))
    ));
}

#[test]
fn credentials_round_trip_through_their_file() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    let dir = std::env::temp_dir().join(format!("lodestar-cluster-{}-{}", std::process::id(), T0));
    let _ = std::fs::remove_dir_all(&dir);
    let secrets = SecretStore::from_key(&[42; 32]);
    assert!(Credentials::load(&dir, &secrets).unwrap().is_none());
    // A leftover temporary file from a crash, readable by everyone.
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("credentials.tmp"), "junk").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            dir.join("credentials.tmp"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
    }
    creds.save(&dir, &secrets).unwrap();
    assert!(!dir.join("credentials.tmp").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("credentials"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let loaded = Credentials::load(&dir, &secrets).unwrap().unwrap();
    assert_eq!(
        (loaded.worker(), loaded.name(), loaded.not_after()),
        (creds.worker(), "nas", creds.not_after())
    );
    assert!(matches!(c.connect(&loaded, T0 + 1), Outcome::Done(Some(_))));

    // Another machine's secrets key can't open it.
    assert!(Credentials::load(&dir, &SecretStore::from_key(&[1; 32])).is_err());
    // Nor does a tampered file load.
    let path = dir.join("credentials");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("name nas", "name evil")).unwrap();
    assert!(
        Credentials::load(&dir, &secrets).is_ok(),
        "the name isn't sealed, the key is"
    );
    std::fs::write(&path, text.replacen("cert 30", "cert 31", 1)).unwrap();
    assert!(Credentials::load(&dir, &secrets).is_err());
    std::fs::write(&path, format!("{text}extra\n")).unwrap();
    assert!(Credentials::load(&dir, &secrets).is_err());
    std::fs::write(&path, text.replace("LWC1", "LWC2")).unwrap();
    assert!(Credentials::load(&dir, &secrets).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn nothing_secret_prints() {
    let mut c = cluster(1);
    let token = c.coord.create_join_token(&mut c.store, "nas", T0).unwrap();
    let text = token.expose().to_string();
    let joining = Joining::new(JoinToken::parse(&text).unwrap()).unwrap();
    for debug in [
        format!("{token:?}"),
        format!("{joining:?}"),
        format!("{:?}", c.coord),
    ] {
        assert!(!debug.contains(&text[4..20]), "{debug}");
        assert!(debug.len() < 200);
    }
    let creds = c.join("vps", T0);
    let debug = format!("{creds:?}");
    assert!(debug.contains("vps") && !debug.contains("key"), "{debug}");
}

/// One long-lived coordinator configuration and one reused worker
/// configuration, as in production: a reconnect must never resume a
/// session (which would skip the certificate checks).
#[test]
fn reconnects_are_full_handshakes_so_revocation_and_expiry_apply() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    let other = c.join("vps", T0);
    let coord_clock = Arc::new(Clock(T0.into()));
    let worker_clock = Arc::new(Clock(T0.into()));
    let tls = c
        .coord
        .tls()
        .with_time_provider(coord_clock.clone())
        .unwrap();
    let config = creds.client_config(Some(worker_clock.clone())).unwrap();
    let other_config = other.client_config(Some(worker_clock.clone())).unwrap();

    for _ in 0..3 {
        // `handshake` asserts each one is a full handshake.
        assert!(matches!(
            handshake(&tls, config.clone()),
            Outcome::Done(Some(_))
        ));
    }
    c.coord.revoke(&mut c.store, creds.worker()).unwrap();
    assert_eq!(
        refused_cert(&handshake(&tls, config)),
        Some(CertificateError::Revoked)
    );

    // Expiry, on the same long-lived configurations: just before, fine;
    // just after, refused, and the coordinator renews nothing.
    let end = other.not_after();
    coord_clock.set(end);
    worker_clock.set(end);
    let Outcome::Done(Some(peer)) = handshake(&tls, other_config.clone()) else {
        panic!("refused");
    };
    coord_clock.set(end + 1);
    assert_eq!(
        refused_cert(&handshake(&tls, other_config)),
        Some(CertificateError::Expired)
    );
    assert!(matches!(
        c.coord.renew(&mut c.store, &peer, &[1; 32], end + 1),
        Err(ClusterError::Expired)
    ));
}

#[test]
fn renewal_uses_the_record_not_the_callers_identity() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    let Outcome::Done(Some(mut peer)) = c.connect(&creds, T0) else {
        panic!("refused");
    };
    peer.name = "admin".into();
    let later = T0 + RENEW_MIN_INTERVAL_SECS;
    let grant = c.coord.renew(&mut c.store, &peer, &[1; 32], later).unwrap();
    assert_eq!(grant.name, "nas");
}

#[test]
fn renewal_is_rate_limited_except_onto_a_new_ca() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    let Outcome::Done(Some(peer)) = c.connect(&creds, T0) else {
        panic!("refused");
    };
    let soon = T0 + RENEW_MIN_INTERVAL_SECS - 1;
    assert!(matches!(
        c.coord.renew(&mut c.store, &peer, &[1; 32], soon),
        Err(ClusterError::TooSoon)
    ));
    let rows = |c: &Cluster| c.store.settings_with_prefix("cluster.cert.").unwrap().len();
    assert_eq!(rows(&c), 1, "a refused renewal adds no record");
    let at = T0 + RENEW_MIN_INTERVAL_SECS;
    c.coord.renew(&mut c.store, &peer, &[1; 32], at).unwrap();
    assert!(matches!(
        c.coord.renew(&mut c.store, &peer, &[2; 32], at + 60),
        Err(ClusterError::TooSoon)
    ));
    assert_eq!(rows(&c), 2);

    // During a rotation, a worker on the old CA renews at once, once.
    let mut c = cluster(2);
    let creds = c.join("nas", T0);
    c.coord
        .rotate_ca(&mut c.store, &c.secrets, T0 + 10)
        .unwrap();
    let Outcome::Done(Some(peer)) = c.connect(&creds, T0 + 20) else {
        panic!("refused");
    };
    assert!(peer.renew_now);
    c.coord
        .renew(&mut c.store, &peer, &[1; 32], T0 + 20)
        .unwrap();
    assert!(matches!(
        c.coord.renew(&mut c.store, &peer, &[1; 32], T0 + 30),
        Err(ClusterError::TooSoon)
    ));
}

#[test]
fn reload_picks_up_another_process_and_keeps_the_tls_handles() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let secrets = SecretStore::from_key(&[1; 32]);
    let mut store_a = Store::open(&path, StoreConfig::default()).unwrap();
    let mut a = Coordinator::open(&mut store_a, &secrets, T0).unwrap();
    let mut store_b = Store::open(&path, StoreConfig::default()).unwrap();
    let mut b = Coordinator::open(&mut store_b, &secrets, T0).unwrap();
    let tls = a.tls().with_time_provider(Arc::new(At(T0))).unwrap();

    // A token from b redeems at a once a has reloaded.
    let token = b.create_join_token(&mut store_b, "nas", T0).unwrap();
    let joining = Joining::new(token).unwrap();
    assert!(matches!(
        a.redeem(&mut store_a, joining.token(), &joining.public_key(), T0),
        Err(JoinError::Unknown)
    ));
    assert!(a.reload(&store_a, &secrets).unwrap());
    assert!(!a.reload(&store_a, &secrets).unwrap(), "nothing changed");
    let grant = a
        .redeem(&mut store_a, joining.token(), &joining.public_key(), T0)
        .unwrap();
    let creds = joining.finish(grant, T0).unwrap();
    let Outcome::Done(Some(peer)) = handshake(&tls, creds.client_config(at(T0)).unwrap()) else {
        panic!("refused");
    };
    assert!(tls.still_valid(&peer));

    // b revokes it; a's existing handle sees it after a reload.
    b.reload(&store_b, &secrets).unwrap();
    assert_eq!(b.revoke(&mut store_b, creds.worker()).unwrap(), 1);
    assert!(tls.still_valid(&peer), "not before the reload");
    assert!(a.reload(&store_a, &secrets).unwrap());
    assert!(!tls.still_valid(&peer));
    assert!(refused_cert(&handshake(&tls, creds.client_config(at(T0)).unwrap())).is_some());

    // b rotates the CA; a follows, and still opens.
    b.rotate_ca(&mut store_b, &secrets, T0 + 5).unwrap();
    assert!(a.reload(&store_a, &secrets).unwrap());
    assert_eq!(a.ca_certificates(), b.ca_certificates());

    // A corrupt row: the reload fails and a keeps what it had.
    store_b
        .set_settings_text(&[("cluster.bogus", "v9")])
        .unwrap();
    assert!(a.reload(&store_a, &secrets).is_err());
    assert_eq!(a.ca_certificates().len(), 2);
}

#[test]
fn expired_identities_no_longer_stand() {
    let mut c = cluster(1);
    let creds = c.join("nas", T0);
    let Outcome::Done(Some(peer)) = c.connect(&creds, T0) else {
        panic!("refused");
    };
    assert!(c.tls(T0 + LEAF_LIFETIME_SECS).still_valid(&peer));
    assert!(!c.tls(T0 + LEAF_LIFETIME_SECS + 1).still_valid(&peer));
    let mut forged = peer.clone();
    forged.serial[0] ^= 1;
    assert!(!c.tls(T0).still_valid(&forged));
}

#[test]
fn cluster_keys_are_resealed_when_the_secrets_key_rotates() {
    let dir = tempfile::tempdir().unwrap();
    let mut secrets = SecretStore::open_or_create(dir.path()).unwrap();
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let mut coord = Coordinator::open(&mut store, &secrets, T0).unwrap();
    coord.rotate_ca(&mut store, &secrets, T0).unwrap();
    let creds_dir = dir.path().join("cluster");
    let worker = c_join(&mut coord, &mut store, T0);
    worker.save(&creds_dir, &secrets).unwrap();

    secrets.rotate().unwrap();
    coord.reseal(&mut store, &secrets).unwrap();
    assert!(Credentials::reseal(&creds_dir, &secrets).unwrap());
    secrets.retire_old_keys().unwrap();

    let secrets = SecretStore::open_or_create(dir.path()).unwrap();
    assert_eq!(secrets.key_count(), 1);
    Coordinator::open(&mut store, &secrets, T0).unwrap();
    assert!(Credentials::load(&creds_dir, &secrets).unwrap().is_some());
    assert!(!Credentials::reseal(&dir.path().join("none"), &secrets).unwrap());
}

#[test]
fn without_a_reseal_retiring_the_old_key_strands_the_ca() {
    let dir = tempfile::tempdir().unwrap();
    let mut secrets = SecretStore::open_or_create(dir.path()).unwrap();
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    Coordinator::open(&mut store, &secrets, T0).unwrap();
    secrets.rotate().unwrap();
    secrets.retire_old_keys().unwrap();
    assert!(Coordinator::open(&mut store, &secrets, T0).is_err());
}

fn c_join(coord: &mut Coordinator, store: &mut Store, now: i64) -> Credentials {
    let token = coord.create_join_token(store, "nas", now).unwrap();
    let joining = Joining::new(token).unwrap();
    let grant = coord
        .redeem(store, joining.token(), &joining.public_key(), now)
        .unwrap();
    joining.finish(grant, now).unwrap()
}

#[test]
fn join_tokens_are_read_from_stdin_or_a_file() {
    let mut c = cluster(1);
    let token = c.coord.create_join_token(&mut c.store, "nas", T0).unwrap();
    let text = token.expose();
    let input = format!("\n   {}  \r\n", text.as_str());
    let read = read_join_token(input.as_bytes()).unwrap();
    assert_eq!(read.expose().as_str(), text.as_str());

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    std::fs::write(&path, format!("{}\n", text.as_str())).unwrap();
    assert_eq!(
        read_join_token_file(&path).unwrap().expose().as_str(),
        text.as_str()
    );

    assert_eq!(
        read_join_token(&b"\n \n"[..]).unwrap_err(),
        TokenInputError::Empty
    );
    assert_eq!(
        read_join_token(&vec![b'a'; 2000][..]).unwrap_err(),
        TokenInputError::TooLong
    );
    let typo = format!("{}x", &text[..text.len() - 1]);
    assert!(matches!(
        read_join_token(typo.as_bytes()),
        Err(TokenInputError::Format(_))
    ));
    assert!(matches!(
        read_join_token_file(&dir.path().join("missing")),
        Err(TokenInputError::Io(std::io::ErrorKind::NotFound))
    ));
}

#[test]
fn two_coordinators_on_one_database_spend_a_token_once() {
    let path =
        std::env::temp_dir().join(format!("lodestar-cluster-db-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let secrets = SecretStore::from_key(&[1; 32]);
    let mut store_a = Store::open(&path, StoreConfig::default()).unwrap();
    let mut a = Coordinator::open(&mut store_a, &secrets, T0).unwrap();
    let token = a.create_join_token(&mut store_a, "nas", T0).unwrap();
    let second = a.create_join_token(&mut store_a, "vps", T0).unwrap();
    let mut store_b = Store::open(&path, StoreConfig::default()).unwrap();
    let mut b = Coordinator::open(&mut store_b, &secrets, T0).unwrap();

    let key = [5u8; 32];
    let grant = a.redeem(&mut store_a, &token, &key, T0).unwrap();
    assert!(matches!(
        b.redeem(&mut store_b, &token, &key, T0),
        Err(JoinError::AlreadyUsed)
    ));
    // And worker ids stay unique across both.
    let other = b.redeem(&mut store_b, &second, &key, T0).unwrap();
    assert_ne!(grant.worker, other.worker);
    drop((a, b, store_a, store_b));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// The byte caps on the queues between a coordinator, its sessions and a
/// worker's caller (WK-0, plan Q5): a reader that stops reading never makes
/// the other side hold more than the cap.
mod queues {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::proto::*;
    use crate::{
        Clock, ClusterServer, LeaseAuthority, ManualClock, NoEvents, Pki, SendError, ServerConfig,
        ServerHooks, WorkerConfig, WorkerEvent, WorkerId, WorkerSession, local_pair,
    };

    const WAIT: Duration = Duration::from_secs(15);
    const CAP: usize = 256 * 1024;
    const PAYLOAD: usize = 100_000;

    fn assign() -> ToWorker {
        ToWorker::Assign(Assign {
            revision: 1,
            payload: vec![7; PAYLOAD],
        })
    }

    /// Waits for a condition with a deadline (no fixed sleeps).
    async fn until(what: &str, f: impl Fn() -> bool) {
        tokio::time::timeout(WAIT, async {
            while !f() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never reached: {what}"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_caller_holds_at_most_the_event_byte_cap() {
        let (mut coord, worker) = local_pair(16);
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(1_000_000));
        let config = WorkerConfig {
            auto_heartbeat: false,
            event_queue_bytes: CAP,
            ..WorkerConfig::default()
        };
        let (session, ()) = tokio::join!(
            WorkerSession::start(
                worker,
                Hello::new(0, Capabilities::default()),
                clock,
                config
            ),
            async {
                assert!(matches!(
                    coord.recv().await,
                    Ok(Some(ToCoordinator::Hello(_)))
                ));
                coord
                    .send(ToWorker::Welcome(Welcome {
                        major: PROTOCOL_MAJOR,
                        minor: PROTOCOL_MINOR,
                        worker: 0,
                        heartbeat_ms: 5_000,
                        lease_ttl_secs: 600,
                        renew_now: false,
                    }))
                    .await
                    .unwrap();
            }
        );
        let mut session = session.unwrap();
        let sent = Arc::new(AtomicUsize::new(0));
        let total = 40;
        let sender = {
            let sent = sent.clone();
            tokio::spawn(async move {
                for _ in 0..total {
                    coord.send(assign()).await.unwrap();
                    sent.fetch_add(1, Ordering::SeqCst);
                }
                coord
            })
        };
        // Two events fit under the cap, one waits for room, and the link
        // holds 16 more: then the sender is stuck.
        // The sender's count moves when the session takes a message off the
        // link, a moment before that message's bytes are counted: wait for
        // both.
        until("the link and the event queue fill", || {
            sent.load(Ordering::SeqCst) >= 18 && session.queued_bytes() > PAYLOAD
        })
        .await;
        assert!(session.queued_bytes() <= CAP, "{}", session.queued_bytes());
        assert!(sent.load(Ordering::SeqCst) < total, "the stall pushed back");
        for _ in 0..total {
            let event = tokio::time::timeout(WAIT, session.next_event())
                .await
                .unwrap();
            assert!(matches!(event, Some(WorkerEvent::Assign(_))));
            assert!(session.queued_bytes() <= CAP);
        }
        let _coord = sender.await.unwrap();
        assert_eq!(session.queued_bytes(), 0);
    }

    // One thread: the session task runs only when the test yields, so
    // "the reader is stuck" is a fact when the test checks it, never a race.
    #[tokio::test(flavor = "current_thread")]
    async fn a_stalled_session_queues_at_most_its_byte_cap() {
        let c = super::cluster(1);
        let clock = Arc::new(ManualClock::new(super::T0 * 1000));
        let pki = Pki {
            coordinator: c.coord,
            store: c.store,
            secrets: c.secrets,
        };
        let config = ServerConfig {
            auto_tick: false,
            session_queue: 4,
            session_queue_bytes: CAP,
            ..ServerConfig::default()
        };
        let hooks = ServerHooks {
            authority: Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents))),
            stored: None,
            sink: None,
            admission: None,
        };
        let server = ClusterServer::with_hooks(pki, clock, config, hooks).unwrap();
        assert_eq!(
            server.send(WorkerId::LOCAL, assign()),
            Err(SendError::NotConnected)
        );
        let mut link = server.connect_local();
        link.send(ToCoordinator::Hello(Hello::new(0, Capabilities::default())))
            .await
            .unwrap();
        assert!(matches!(link.recv().await, Ok(Some(ToWorker::Welcome(_)))));
        assert!(matches!(link.recv().await, Ok(Some(ToWorker::Assign(_)))));
        until("the session is registered", || {
            server.queued_bytes(WorkerId::LOCAL).is_some()
        })
        .await;
        assert_eq!(
            server.send(
                WorkerId::LOCAL,
                ToWorker::Grants(GrantBatch {
                    batch: 1,
                    items: vec![]
                })
            ),
            Err(SendError::Invalid),
            "grants are the server's own"
        );
        assert_eq!(
            server.send(
                WorkerId::LOCAL,
                ToWorker::HaveSnapshot(vec![0; MAX_OPAQUE + 1])
            ),
            Err(SendError::Invalid)
        );

        // The worker stops reading. However the session task interleaves,
        // what's queued stays under the cap, and the link (4 messages) and
        // the one message being sent hold the rest.
        let (mut ok, mut full) = (0usize, 0usize);
        for _ in 0..200 {
            match server.send(WorkerId::LOCAL, assign()) {
                Ok(()) => ok += 1,
                Err(SendError::Full) => full += 1,
                Err(e) => panic!("{e:?}"),
            }
            assert!(server.queued_bytes(WorkerId::LOCAL).unwrap() <= CAP);
            tokio::task::yield_now().await;
        }
        let per = assign().approx_size();
        assert!(ok <= CAP / per + 4 + 1, "{ok} queued");
        assert!(full > 0);
        assert_eq!(server.broadcast(&assign()), Ok(vec![WorkerId::LOCAL]));

        // Reading again drains it all.
        for _ in 0..ok {
            let msg = tokio::time::timeout(WAIT, link.recv()).await.unwrap();
            assert!(matches!(msg, Ok(Some(ToWorker::Assign(_)))));
        }
        until("the queue drains", || {
            server.queued_bytes(WorkerId::LOCAL) == Some(0)
        })
        .await;
        server.shutdown();
    }

    /// Answers every key handed back with `intake`, and records them. Keys
    /// in `refuse` are ones the built-in worker refuses. With
    /// `LocalIntake::Refused` it ends the lease as blocked, as the intake
    /// does for a refusal that changed in between.
    struct HandSink {
        intake: crate::LocalIntake,
        refuse: Vec<[u8; 20]>,
        authority: Arc<LeaseAuthority>,
        got: std::sync::Mutex<Vec<([u8; 20], crate::Token)>>,
    }

    impl HandSink {
        fn new(
            authority: &Arc<LeaseAuthority>,
            intake: crate::LocalIntake,
            refuse: Vec<[u8; 20]>,
        ) -> Arc<HandSink> {
            Arc::new(HandSink {
                intake,
                refuse,
                authority: authority.clone(),
                got: std::sync::Mutex::new(Vec::new()),
            })
        }
    }

    impl crate::server::InboundSink for HandSink {
        fn handed_back(
            &self,
            key: lodestar_metainfo::InfoHash,
            token: crate::Token,
            _lease: crate::Lease,
        ) -> crate::LocalIntake {
            self.got.lock().unwrap().push((key.0, token));
            if self.intake == crate::LocalIntake::Refused {
                assert!(
                    self.authority
                        .lost(&key, token, crate::leases::LOSS_BLOCKED)
                        .is_some()
                );
            }
            self.intake
        }

        fn refuses_local(&self, key: &lodestar_metainfo::InfoHash) -> bool {
            self.refuse.contains(&key.0)
        }

        fn refuses_worker(&self, _worker: crate::WorkerId) -> bool {
            false
        }
    }

    /// A server over `authority` handing back to `sink`.
    fn hand_server(authority: &Arc<LeaseAuthority>, sink: &Arc<HandSink>) -> Arc<ClusterServer> {
        let c = super::cluster(2);
        let pki = Pki {
            coordinator: c.coord,
            store: c.store,
            secrets: c.secrets,
        };
        let clock = Arc::new(ManualClock::new(super::T0 * 1000));
        let hooks = ServerHooks {
            authority: authority.clone(),
            stored: None,
            sink: Some(sink.clone()),
            admission: None,
        };
        let config = ServerConfig {
            auto_tick: false,
            ..ServerConfig::default()
        };
        ClusterServer::with_hooks(pki, clock, config, hooks).unwrap()
    }

    /// Key `n`: its first four bytes, the rest zero.
    fn nth_key(n: u32) -> [u8; 20] {
        let mut k = [0xEE; 20];
        k[..4].copy_from_slice(&n.to_be_bytes());
        k
    }

    /// `key`, claimed by `worker` at `at`: its token.
    fn claim_key(
        authority: &LeaseAuthority,
        worker: WorkerId,
        key: [u8; 20],
        at: i64,
    ) -> crate::Token {
        let claim = crate::Claim {
            key: lodestar_metainfo::InfoHash(key),
            source: lodestar_store::SourceId::new(1).unwrap(),
            strategy: 0,
            at,
        };
        match authority.claim(worker, claim, at) {
            crate::Claimed::Granted(token) => token,
            other => panic!("granted: {other:?}"),
        }
    }

    /// `[key; 20]`, claimed by `worker` at `at`: its token.
    fn claim_as(authority: &LeaseAuthority, worker: WorkerId, key: u8, at: i64) -> crate::Token {
        claim_key(authority, worker, [key; 20], at)
    }

    /// `worker`'s report that `key`, under `token`, is too large for it.
    fn oversize_key(server: &ClusterServer, worker: WorkerId, key: [u8; 20], token: crate::Token) {
        server.outcome_as(
            worker,
            &[OutcomeItem {
                key,
                token: token.0,
                outcome: Outcome::Lost {
                    reason: crate::leases::LOSS_OVERSIZE,
                },
            }],
        );
    }

    fn oversize(server: &ClusterServer, worker: WorkerId, key: u8, token: crate::Token) {
        oversize_key(server, worker, [key; 20], token);
    }

    /// A remote worker's report that a key is too large for it hands the
    /// key to the built-in worker through the sink, not as a loss. If the
    /// sink has no room for it now, it's an oversize loss, as before
    /// hand-backs: not parked, and not counted as handed back.
    #[tokio::test]
    async fn an_oversize_report_hands_the_key_to_the_built_in_worker() {
        use crate::LocalIntake::{Fetching, Full};
        for intake in [Fetching, Full] {
            let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
            let sink = HandSink::new(&authority, intake, Vec::new());
            let server = hand_server(&authority, &sink);
            let remote = WorkerId(2);
            let token = claim_as(&authority, remote, 1, super::T0);
            oversize(&server, remote, 1, token);
            let snap = server.snapshot();
            let got = sink.got.lock().unwrap().clone();
            assert_eq!(got.len(), 1);
            let key = lodestar_metainfo::InfoHash([1; 20]);
            if intake == Fetching {
                assert_eq!((snap.handed_back, snap.outcomes), (1, 0));
                let lease = authority.current(&key, got[0].1).expect("leased to it");
                assert_eq!(lease.holder, WorkerId::LOCAL);
            } else {
                assert_eq!((snap.handed_back, snap.outcomes), (0, 1));
                assert!(!authority.in_flight(&key), "lost, not parked");
                assert_eq!(authority.pending(), 0);
            }
            // The remote worker's token is spent: a repeat is stale.
            oversize(&server, remote, 1, token);
            let snap = server.snapshot();
            assert_eq!(snap.stale_reports, 1, "{intake:?}");
            server.shutdown();
        }
    }

    /// Every key a worker leaves to the built-in one counts against the same
    /// allowance, whether its dict, reading or judging it, or its result was
    /// too large there: the report doesn't say which. Past the allowance it's
    /// a loss, and the worker goes on being granted keys.
    #[tokio::test]
    async fn keys_left_past_the_allowance_are_losses() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let sink = HandSink::new(&authority, crate::LocalIntake::Fetching, Vec::new());
        let server = hand_server(&authority, &sink);
        let remote = WorkerId(2);
        let allowance = crate::HAND_BACK_ALLOWANCE as u32;
        for n in 0..allowance + 3 {
            let key = nth_key(n);
            let token = claim_key(&authority, remote, key, super::T0);
            oversize_key(&server, remote, key, token);
        }
        let snap = server.snapshot();
        assert_eq!(snap.handed_back, u64::from(allowance));
        assert_eq!(snap.outcomes, 3);
        assert_eq!(authority.pending(), 0);
        assert!(!authority.resting(remote, super::T0));
        claim_key(&authority, remote, nth_key(allowance + 3), super::T0);
        server.shutdown();
    }

    /// Hand-backs the sink has no room for never park keys: one worker
    /// claiming and reporting keys as too large, past
    /// `MAX_PENDING_PER_WORKER` of them (its hand-back allowance lifted),
    /// leaves nothing waiting in the shared queue, and every one is a loss.
    #[tokio::test]
    async fn hand_backs_with_no_room_never_fill_the_shared_queue() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        authority.set_hand_back_allowance(usize::MAX);
        let sink = HandSink::new(&authority, crate::LocalIntake::Full, Vec::new());
        let server = hand_server(&authority, &sink);
        let n = crate::MAX_PENDING_PER_WORKER as u32 + 64;
        for i in 0..n {
            let token = claim_key(&authority, WorkerId(2), nth_key(i), super::T0);
            oversize_key(&server, WorkerId(2), nth_key(i), token);
            assert!(authority.pending() <= crate::MAX_PENDING_PER_WORKER);
        }
        assert_eq!(authority.pending(), 0);
        let snap = server.snapshot();
        assert_eq!((snap.handed_back, snap.outcomes), (0, u64::from(n)));
        server.shutdown();
    }

    /// A key handed back once, then claimed and reported too large again
    /// (by any worker), counts as a loss: it never goes round twice.
    #[tokio::test]
    async fn a_second_hand_back_of_a_key_is_a_loss() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let sink = HandSink::new(&authority, crate::LocalIntake::Fetching, Vec::new());
        let server = hand_server(&authority, &sink);
        let key = lodestar_metainfo::InfoHash([1; 20]);
        let first = claim_as(&authority, WorkerId(2), 1, super::T0);
        oversize(&server, WorkerId(2), 1, first);
        // The built-in worker's fetch ends without a commit.
        let local = sink.got.lock().unwrap()[0].1;
        assert!(
            authority
                .report(WorkerId::LOCAL, &key, local, None)
                .is_some()
        );
        let second = claim_as(&authority, WorkerId(3), 1, super::T0 + 1);
        oversize(&server, WorkerId(3), 1, second);
        let snap = server.snapshot();
        assert_eq!((snap.handed_back, snap.outcomes), (1, 1));
        assert_eq!(sink.got.lock().unwrap().len(), 1, "handed once");
        assert!(!authority.in_flight(&key), "its lease ended");
        assert_eq!(authority.pending(), 0);
        server.shutdown();
    }

    /// A worker can claim a key is too large whatever its size: the report
    /// carries no size, so it can't lend the built-in worker a bound. What
    /// it can do is aim the claim at a key the built-in worker refuses
    /// (held, or blocked by the filter). That key is checked before any
    /// grant: it ends as blocked (remembered as such, as any blocked loss;
    /// `LeaseAuthority::report`), and is never granted to the built-in
    /// worker or handed to its pool. A refusal that changed in between
    /// (the sink answering `Refused`) ends the same way. Neither counts as
    /// handed back.
    #[tokio::test]
    async fn an_oversize_claim_for_a_refused_key_never_reaches_the_built_in_worker() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let sink = HandSink::new(&authority, crate::LocalIntake::Fetching, vec![[9; 20]]);
        let server = hand_server(&authority, &sink);
        let key = lodestar_metainfo::InfoHash([9; 20]);
        let token = claim_as(&authority, WorkerId(2), 9, super::T0);
        oversize(&server, WorkerId(2), 9, token);
        let snap = server.snapshot();
        assert_eq!((snap.handed_back, snap.outcomes), (0, 1));
        assert!(sink.got.lock().unwrap().is_empty(), "never handed back");
        assert!(
            !authority.in_flight(&key),
            "never granted to the built-in worker"
        );
        assert_eq!(authority.pending(), 0);
        server.shutdown();

        // Refused only once handed over: the race window.
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let sink = HandSink::new(&authority, crate::LocalIntake::Refused, Vec::new());
        let server = hand_server(&authority, &sink);
        let token = claim_as(&authority, WorkerId(2), 9, super::T0);
        oversize(&server, WorkerId(2), 9, token);
        let snap = server.snapshot();
        assert_eq!(
            (snap.handed_back, snap.outcomes, snap.stale_reports),
            (0, 1, 0)
        );
        assert!(!authority.in_flight(&key), "ended as blocked");
        assert_eq!(authority.pending(), 0);
        server.shutdown();
    }

    fn server(config: ServerConfig, authority: Arc<LeaseAuthority>) -> Arc<ClusterServer> {
        let c = super::cluster(2);
        let pki = Pki {
            coordinator: c.coord,
            store: c.store,
            secrets: c.secrets,
        };
        let clock = Arc::new(ManualClock::new(super::T0 * 1000));
        let hooks = ServerHooks {
            authority,
            stored: None,
            sink: None,
            admission: None,
        };
        ClusterServer::with_hooks(pki, clock, config, hooks).unwrap()
    }

    async fn event(session: &mut WorkerSession) -> WorkerEvent {
        loop {
            match tokio::time::timeout(WAIT, session.next_event())
                .await
                .unwrap()
            {
                Some(WorkerEvent::Assign(_)) => {}
                Some(e) => return e,
                None => panic!("events ended"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetched_keeps_the_lease_and_results_need_a_sink() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let config = ServerConfig {
            auto_tick: false,
            // The authority's TTL wins: workers are told what's enforced.
            lease_ttl_secs: 5,
            ..ServerConfig::default()
        };
        let server = server(config, authority.clone());
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(super::T0 * 1000));
        let worker_config = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        let mut s = WorkerSession::start(
            server.connect_local(),
            Hello::new(0, Capabilities::default()),
            clock.clone(),
            worker_config,
        )
        .await
        .unwrap();
        assert_eq!(s.welcome().lease_ttl_secs, 600);
        let item = |n: u8| ClaimItem {
            key: [n; 20],
            source: 1,
            strategy: 0,
            discovered_ms: clock.now_ms(),
            hints: vec![],
        };
        let grants = s.claim(vec![item(1), item(2)]).await.unwrap();
        let token = |g: &GrantItem| match g {
            GrantItem::Granted {
                token, ttl_secs, ..
            } => {
                assert_eq!(*ttl_secs, 600);
                *token
            }
            other => panic!("{other:?}"),
        };
        let (t1, t2) = (token(&grants[0]), token(&grants[1]));
        let report = |key: u8, token: u64, outcome| OutcomeItem {
            key: [key; 20],
            token,
            outcome,
        };
        s.report(vec![
            report(1, t1, Outcome::Fetched),
            report(2, t2, Outcome::Lost { reason: 1 }),
            report(1, t1 + 99, Outcome::Fetched),
        ])
        .await
        .unwrap();
        s.heartbeat().await.unwrap();
        let snap = server.snapshot();
        assert_eq!(
            (snap.fetched, snap.outcomes, snap.stale_reports, snap.leases),
            (1, 1, 1, 1)
        );
        // The worker still counts the fetched lease, as the coordinator does.
        assert_eq!(s.leases(), 1);
        // The writer stalls 500 s, past the worker's 180 s grace: the
        // lease isn't expired, and its holder's own claim is answered as
        // stored, never with the lease, which stays for the commit
        // (X-wk-fetched-lease). The worker drops a denied key, so whatever
        // its out set has forgotten, nothing ends the lease as lost.
        assert_eq!(authority.expire(super::T0 + 500), 0);
        assert_eq!(
            s.claim(vec![item(1)]).await.unwrap(),
            [GrantItem::Denied {
                key: [1; 20],
                reason: DenyReason::Stored,
            }]
        );
        let key1 = lodestar_metainfo::InfoHash([1; 20]);
        assert_eq!(authority.get(&key1).map(|l| l.token.0), Some(t1));
        // The commit ends a fetched lease, under its holder and token.
        let key = lodestar_metainfo::InfoHash([1; 20]);
        assert!(
            authority
                .commit(WorkerId(9), &key, crate::Token(t1))
                .is_none()
        );
        assert!(
            authority
                .commit(WorkerId::LOCAL, &key, crate::Token(t1))
                .is_some()
        );
        s.committed(vec![([1; 20], t1 + 1), ([1; 20], t1)])
            .await
            .unwrap();
        assert_eq!(s.leases(), 0);
        // A `Fetched` arriving after the commit (the usual order) isn't a
        // stale report: the key was committed lately.
        s.report(vec![report(1, t1, Outcome::Fetched)])
            .await
            .unwrap();
        s.heartbeat().await.unwrap();
        assert_eq!(server.snapshot().stale_reports, 1, "unchanged");

        // No sink: a batch is refused, never acknowledged and dropped.
        s.send(ToCoordinator::Results(Payload {
            batch: 7,
            bytes: vec![1, 2, 3],
        }))
        .await
        .unwrap();
        assert_eq!(
            event(&mut s).await,
            WorkerEvent::Accepted {
                batch: 7,
                accepted: false
            }
        );
        assert_eq!(server.snapshot().inbound_refused, 1);
        assert!(
            s.send(ToCoordinator::Drained).await.is_err(),
            "only the payload messages go through send"
        );
        server.shutdown();
    }

    // One thread, as above: the queue is full when the test asserts it.
    #[tokio::test(flavor = "current_thread")]
    async fn a_drain_is_never_crowded_out_by_a_full_queue() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let config = ServerConfig {
            auto_tick: false,
            session_queue: 2,
            ..ServerConfig::default()
        };
        let server = server(config, authority);
        let mut link = server.connect_local();
        link.send(ToCoordinator::Hello(Hello::new(0, Capabilities::default())))
            .await
            .unwrap();
        assert!(matches!(link.recv().await, Ok(Some(ToWorker::Welcome(_)))));
        assert!(matches!(link.recv().await, Ok(Some(ToWorker::Assign(_)))));
        until("registered", || {
            server.queued_bytes(WorkerId::LOCAL).is_some()
        })
        .await;
        // Fill the session's queue and the link behind it.
        let mut queued = 0;
        for _ in 0..50 {
            if server.send(WorkerId::LOCAL, assign()).is_ok() {
                queued += 1;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(server.send(WorkerId::LOCAL, assign()), Err(SendError::Full));
        assert!(server.drain(WorkerId::LOCAL));
        // Reading again: the drain arrives (not a stop), with every Assign.
        let mut drains = 0;
        for _ in 0..queued + 1 {
            match tokio::time::timeout(WAIT, link.recv()).await.unwrap() {
                Ok(Some(ToWorker::Drain)) => drains += 1,
                Ok(Some(ToWorker::Assign(_))) => {}
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(drains, 1);
        assert!(server.snapshot().workers[0].draining);
        server.shutdown();
    }

    /// A raw session as a worker of `minor`: `Hello`, then `Welcome` and
    /// `Assign` read.
    async fn raw(server: &Arc<ClusterServer>, minor: u16) -> crate::WorkerLink {
        let mut link = server.connect_local();
        let hello = Hello {
            minor,
            ..Hello::new(0, Capabilities::default())
        };
        link.send(ToCoordinator::Hello(hello)).await.unwrap();
        match tokio::time::timeout(WAIT, link.recv()).await.unwrap() {
            Ok(Some(ToWorker::Welcome(w))) => assert_eq!(w.minor, PROTOCOL_MINOR),
            other => panic!("{other:?}"),
        }
        let assign = tokio::time::timeout(WAIT, link.recv()).await.unwrap();
        assert!(
            matches!(assign, Ok(Some(ToWorker::Assign(_)))),
            "{assign:?}"
        );
        link
    }

    fn about(v: &str) -> ToCoordinator {
        ToCoordinator::About {
            version: v.to_string(),
        }
    }

    /// The next stop the coordinator sends, skipping anything else.
    async fn stopped(link: &mut crate::WorkerLink) -> StopReason {
        loop {
            match tokio::time::timeout(WAIT, link.recv()).await.unwrap() {
                Ok(Some(ToWorker::Stop(r))) => return r,
                Ok(Some(_)) => {}
                other => panic!("{other:?}"),
            }
        }
    }

    fn version(server: &ClusterServer) -> Option<String> {
        server
            .snapshot()
            .workers
            .first()
            .and_then(|w| w.version.clone())
    }

    /// A worker of minor 1 (no `About`) and one of minor 2 both join a
    /// minor-2 coordinator; only the newer one shows a version, and a
    /// session that reports none clears the last one's.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workers_of_minor_1_and_2_both_join_and_only_the_newer_reports_a_version() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let config = ServerConfig {
            auto_tick: false,
            ..ServerConfig::default()
        };
        let server = server(config, authority);
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(super::T0 * 1000));
        let newer = WorkerConfig {
            auto_heartbeat: false,
            version: Some("0.5.0-nightly.1".into()),
            ..WorkerConfig::default()
        };
        let s = WorkerSession::start(
            server.connect_local(),
            Hello::new(0, Capabilities::default()),
            clock.clone(),
            newer,
        )
        .await
        .unwrap();
        until("the version is in", || {
            version(&server).as_deref() == Some("0.5.0-nightly.1")
        })
        .await;
        let status = server.snapshot().workers[0].clone();
        assert!(status.connected);
        assert_eq!(status.connected_since_ms, Some(super::T0 * 1000));
        s.heartbeat().await.unwrap();

        // An older worker replaces it, says nothing more and keeps working.
        let mut old = raw(&server, 1).await;
        until("the older session took over", || {
            server.snapshot().workers[0].session.is_some() && version(&server).is_none()
        })
        .await;
        old.send(ToCoordinator::Heartbeat(Heartbeat::default()))
            .await
            .unwrap();
        match tokio::time::timeout(WAIT, old.recv()).await.unwrap() {
            Ok(Some(ToWorker::HeartbeatAck(_))) => {}
            other => panic!("{other:?}"),
        }
        assert!(server.snapshot().workers[0].connected);
        server.shutdown();
    }

    /// A worker of minor 2 sends no `About` to a coordinator of minor 1,
    /// which would stop the session over a message it doesn't know.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_older_coordinator_gets_no_about() {
        let (mut coordinator, worker) = local_pair(8);
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(super::T0 * 1000));
        let config = WorkerConfig {
            auto_heartbeat: false,
            version: Some("0.5.0".into()),
            ..WorkerConfig::default()
        };
        let (session, ()) = tokio::join!(
            WorkerSession::start(
                worker,
                Hello::new(0, Capabilities::default()),
                clock,
                config
            ),
            async {
                assert!(matches!(
                    coordinator.recv().await,
                    Ok(Some(ToCoordinator::Hello(_)))
                ));
                coordinator
                    .send(ToWorker::Welcome(Welcome {
                        major: PROTOCOL_MAJOR,
                        minor: 1,
                        worker: 0,
                        heartbeat_ms: 5000,
                        lease_ttl_secs: 600,
                        renew_now: false,
                    }))
                    .await
                    .unwrap();
            }
        );
        let session = session.unwrap();
        let beat = tokio::spawn(async move { session.heartbeat().await.map(|_| session) });
        // The first message after `Hello` is the heartbeat, not an `About`.
        match tokio::time::timeout(WAIT, coordinator.recv())
            .await
            .unwrap()
        {
            Ok(Some(ToCoordinator::Heartbeat(_))) => {}
            other => panic!("{other:?}"),
        }
        drop(coordinator);
        let _ = beat.await;
    }

    /// `About` from a worker that said minor 1, a second `About`, and one
    /// that fails validation each stop the session as a protocol error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_about_out_of_turn_or_invalid_is_refused() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let config = ServerConfig {
            auto_tick: false,
            ..ServerConfig::default()
        };
        let server = server(config, authority);
        let errors = || server.snapshot().protocol_errors;

        let mut link = raw(&server, 1).await;
        let before = errors();
        link.send(about("0.5.0")).await.unwrap();
        assert_eq!(stopped(&mut link).await, StopReason::Protocol);
        assert_eq!(errors(), before + 1);
        assert_eq!(version(&server), None);

        let mut link = raw(&server, 2).await;
        link.send(about("0.5.0")).await.unwrap();
        until("the first is taken", || {
            version(&server).as_deref() == Some("0.5.0")
        })
        .await;
        link.send(about("0.6.0")).await.unwrap();
        assert_eq!(stopped(&mut link).await, StopReason::Protocol);
        assert_eq!(version(&server).as_deref(), Some("0.5.0"), "not replaced");

        let mut link = raw(&server, 2).await;
        link.send(about("0.5.0\nINFO forged")).await.unwrap();
        assert_eq!(stopped(&mut link).await, StopReason::Protocol);
        assert_eq!(version(&server), None);
        server.shutdown();
    }

    fn vpn_down(server: &ClusterServer) -> bool {
        server
            .snapshot()
            .workers
            .first()
            .is_some_and(|w| w.vpn_down)
    }

    /// X-vpn-worker-status: a worker of minor 3 says its crawl interface
    /// went down and came back; the coordinator shows it while that
    /// session lasts, and a new session, or none, starts as up.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_worker_s_crawl_interface_shows_while_its_session_lasts() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let config = ServerConfig {
            auto_tick: false,
            ..ServerConfig::default()
        };
        let server = server(config, authority);
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(super::T0 * 1000));
        let worker = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        let s = WorkerSession::start(
            server.connect_local(),
            Hello::new(0, Capabilities::default()),
            clock.clone(),
            worker.clone(),
        )
        .await
        .unwrap();
        let h = s.handle();
        s.heartbeat().await.unwrap();
        assert!(server.snapshot().workers[0].connected);
        assert!(!vpn_down(&server), "a session starts as up");

        assert!(h.crawl_interface(true).await.unwrap());
        // Every message sent before a heartbeat is handled once it's acked.
        s.heartbeat().await.unwrap();
        assert!(vpn_down(&server));
        assert!(h.crawl_interface(false).await.unwrap());
        s.heartbeat().await.unwrap();
        assert!(!vpn_down(&server));
        assert!(h.crawl_interface(true).await.unwrap());
        s.heartbeat().await.unwrap();
        assert!(vpn_down(&server));

        // The session ends: the word goes with it.
        drop(h);
        drop(s);
        until("disconnected and up", || {
            let w = &server.snapshot().workers[0];
            !w.connected && !w.vpn_down
        })
        .await;

        // Down again, then replaced by a new session that says nothing.
        let s = WorkerSession::start(
            server.connect_local(),
            Hello::new(0, Capabilities::default()),
            clock.clone(),
            worker,
        )
        .await
        .unwrap();
        assert!(s.handle().crawl_interface(true).await.unwrap());
        s.heartbeat().await.unwrap();
        assert!(vpn_down(&server));
        let first = server.snapshot().workers[0].session;
        let _newer = raw(&server, PROTOCOL_MINOR).await;
        until("the new session took over, up", || {
            let w = &server.snapshot().workers[0];
            w.session.is_some() && w.session != first && !w.vpn_down
        })
        .await;
        drop(s);
        server.shutdown();
    }

    /// A worker of minor 3 sends no `CrawlInterface` to a coordinator of
    /// minor 2, which would stop the session over a message it doesn't
    /// know.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_older_coordinator_gets_no_crawl_interface() {
        let (mut coordinator, worker) = local_pair(8);
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(super::T0 * 1000));
        let config = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        let (session, ()) = tokio::join!(
            WorkerSession::start(
                worker,
                Hello::new(0, Capabilities::default()),
                clock,
                config
            ),
            async {
                assert!(matches!(
                    coordinator.recv().await,
                    Ok(Some(ToCoordinator::Hello(_)))
                ));
                coordinator
                    .send(ToWorker::Welcome(Welcome {
                        major: PROTOCOL_MAJOR,
                        minor: MINOR_CRAWL_INTERFACE - 1,
                        worker: 0,
                        heartbeat_ms: 5000,
                        lease_ttl_secs: 600,
                        renew_now: false,
                    }))
                    .await
                    .unwrap();
            }
        );
        let session = session.unwrap();
        assert!(
            !session.handle().crawl_interface(true).await.unwrap(),
            "nothing sent"
        );
        let beat = tokio::spawn(async move { session.heartbeat().await.map(|_| session) });
        // The first message after `Hello` is the heartbeat.
        match tokio::time::timeout(WAIT, coordinator.recv())
            .await
            .unwrap()
        {
            Ok(Some(ToCoordinator::Heartbeat(_))) => {}
            other => panic!("{other:?}"),
        }
        drop(coordinator);
        let _ = beat.await;
    }

    /// `CrawlInterface` from a worker that said minor 2 in `Hello` stops
    /// the session as a protocol error, and shows nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_crawl_interface_from_an_older_worker_is_refused() {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        let config = ServerConfig {
            auto_tick: false,
            ..ServerConfig::default()
        };
        let server = server(config, authority);
        let mut link = raw(&server, MINOR_CRAWL_INTERFACE - 1).await;
        let before = server.snapshot().protocol_errors;
        link.send(ToCoordinator::CrawlInterface { down: true })
            .await
            .unwrap();
        assert_eq!(stopped(&mut link).await, StopReason::Protocol);
        assert_eq!(server.snapshot().protocol_errors, before + 1);
        assert!(!vpn_down(&server));
        server.shutdown();
    }
}

mod join_tokens {
    use std::sync::Arc;
    use std::time::Duration;

    use lodestar_integrations::SecretStore;
    use lodestar_store::{Store, StoreConfig};

    use crate::{
        ClientError, Clock, ClusterServer, Coordinator, JoinToken, Joining, LeaseAuthority,
        ManualClock, NoEvents, Pki, ServerConfig, ServerHooks, join,
    };

    const WAIT: Duration = Duration::from_secs(15);

    /// Join tokens reload the PKI only for a live record in the store:
    /// unknown ids, a wrong secret, redeemed and expired tokens never do; a
    /// token another process made reloads once (which puts it in memory)
    /// and redeems; a token in memory needs none.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn join_tokens_reload_the_pki_only_for_a_stored_id() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let secrets = SecretStore::from_key(&[1; 32]);
        let mut coordinator = Coordinator::open(&mut store, &secrets, super::T0).unwrap();
        let real = coordinator
            .create_join_token(&mut store, "w1", super::T0)
            .unwrap();
        let ca = real.ca_fingerprint();
        let clock = Arc::new(ManualClock::new(super::T0 * 1000));
        let pki = Pki {
            coordinator,
            store,
            secrets,
        };
        let config = ServerConfig {
            auto_tick: false,
            ..ServerConfig::default()
        };
        let hooks = ServerHooks {
            authority: Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents))),
            stored: None,
            sink: None,
            admission: None,
        };
        let server = ClusterServer::with_hooks(pki, clock.clone(), config, hooks).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(server.clone().serve(listener));
        let dyn_clock: Arc<dyn Clock> = clock;

        for n in 0..40u8 {
            let token = JoinToken::new([n, 0xa5, 1, 2, 3, 4, 5, 6], &[n; 32], ca);
            let joining = Joining::new(token).unwrap();
            assert!(matches!(
                join(&addr, joining, dyn_clock.clone(), WAIT).await,
                Err(ClientError::Refused)
            ));
        }
        assert_eq!(server.token_reloads(), 0);

        // A token in memory redeems without a reload.
        let joining = Joining::new(JoinToken::parse(&real.expose()).unwrap()).unwrap();
        join(&addr, joining, dyn_clock.clone(), WAIT).await.unwrap();
        assert_eq!(server.token_reloads(), 0);

        // Another process on the same database.
        let other = |f: &mut dyn FnMut(&mut Coordinator, &mut Store) -> JoinToken| {
            let mut store = Store::open(&db, StoreConfig::default()).unwrap();
            let secrets = SecretStore::from_key(&[1; 32]);
            let mut coordinator = Coordinator::open(&mut store, &secrets, super::T0).unwrap();
            f(&mut coordinator, &mut store)
        };
        let refused = |token: &JoinToken| {
            let joining = Joining::new(JoinToken::parse(&token.expose()).unwrap()).unwrap();
            let clock = dyn_clock.clone();
            let addr = addr.clone();
            async move {
                assert!(matches!(
                    join(&addr, joining, clock, WAIT).await,
                    Err(ClientError::Refused)
                ));
            }
        };

        // Tokens another process made, one right after the other, each
        // reload once and redeem.
        for name in ["pi", "nas"] {
            let token = other(&mut |c, store| c.create_join_token(store, name, super::T0).unwrap());
            let joining = Joining::new(token).unwrap();
            join(&addr, joining, dyn_clock.clone(), WAIT).await.unwrap();
        }
        assert_eq!(server.token_reloads(), 2);

        // A token another process made and redeemed, and one that expired:
        // refused without a reload, however often they come.
        let redeemed = other(&mut |c, store| {
            let token = c.create_join_token(store, "nuc", super::T0).unwrap();
            let again = JoinToken::parse(&token.expose()).unwrap();
            c.redeem(store, &again, &[9; 32], super::T0).unwrap();
            token
        });
        let expired = other(&mut |c, store| {
            c.create_join_token(store, "old", super::T0 - 30 * 86_400)
                .unwrap()
        });
        for _ in 0..20 {
            refused(&redeemed).await;
            refused(&expired).await;
        }
        assert_eq!(server.token_reloads(), 2);

        // A live token's id with another secret: refused without a reload.
        let live = other(&mut |c, store| c.create_join_token(store, "box", super::T0).unwrap());
        let wrong = JoinToken::new(live.id(), &[0x77; 32], live.ca_fingerprint());
        for _ in 0..20 {
            refused(&wrong).await;
        }
        assert_eq!(server.token_reloads(), 2);

        // A live token whose redeem fails after its reload (another token
        // for the same name was redeemed first) reloads once, however
        // often it comes.
        let taken = other(&mut |c, store| {
            let first = c.create_join_token(store, "lab", super::T0).unwrap();
            let second = c.create_join_token(store, "lab", super::T0).unwrap();
            let first = JoinToken::parse(&first.expose()).unwrap();
            c.redeem(store, &first, &[8; 32], super::T0).unwrap();
            second
        });
        for _ in 0..3 {
            refused(&taken).await;
        }
        assert_eq!(server.token_reloads(), 3);
        server.shutdown();
    }
}
