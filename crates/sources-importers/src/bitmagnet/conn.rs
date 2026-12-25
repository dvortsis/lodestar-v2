//! The connection to a Bitmagnet PostgreSQL (IMP-3): structured settings,
//! a credential that never comes from argv, TLS with certificate
//! verification for anything that isn't loopback, and a session that is
//! read-only and bounded before its first query.
//!
//! Where the connection goes:
//! - **A Unix socket, or an address on this machine or the local network**
//!   (loopback, private, carrier-grade NAT, unique-local or link-local) is
//!   connected to directly. A local name (`localhost`, a single label, or
//!   one under `.local`, `.lan`, `.home.arpa` or `.internal`) is resolved
//!   here and counts as local only when every address it resolves to is.
//! - **Any other host** is opened through the [`Route`] in the settings,
//!   by the host as given: this crate never resolves it. With no route,
//!   nothing is sent.
//! - **Cloud metadata and reserved addresses** are refused.
//!
//! Without TLS (a Unix socket, or a loopback address when asked for), the
//! only sign-in answered is SCRAM: see [`super::signin`].

use std::fmt;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use rustls::ClientConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::config::SslMode;
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect};
use tokio_postgres::{Client, Config, NoTls};
use zeroize::Zeroizing;

use lodestar_integrations::net::{AddrClass, classify, local_name_class};

use super::Refusal;
use super::signin::{SignIn, SignInRefusal};

/// The environment variable the password may come from.
pub const PASSWORD_ENV: &str = "LODESTAR_IMPORT_PG_PASSWORD";
/// The largest password file read.
const MAX_PASSWORD: u64 = 4096;
/// The largest CA file read.
const MAX_CA_FILE: u64 = 1 << 20;
/// The largest message the server may send, its header included. A
/// row the reader asks for is a few KiB at most.
pub(crate) const MAX_FRAME: u64 = 1 << 20;
/// How long opening a direct socket may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A PostgreSQL password. Zeroed on drop; `Debug` never prints it.
#[derive(Clone)]
pub struct Password(pub(super) Zeroizing<Vec<u8>>);

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(..)")
    }
}

impl Password {
    pub fn new(bytes: Vec<u8>) -> Password {
        Password(Zeroizing::new(bytes))
    }

    /// Reads a password file: at most 4 KiB, one trailing newline removed,
    /// never empty. The error is a fixed message, never the file's content.
    pub fn from_file(path: &Path) -> Result<Password, &'static str> {
        let mut bytes = Zeroizing::new(Vec::new());
        // Bounded, so a FIFO or a device can't fill memory.
        std::fs::File::open(path)
            .and_then(|f| {
                io::Read::read_to_end(&mut io::Read::take(f, MAX_PASSWORD + 1), &mut bytes)
            })
            .map_err(|_| "the password file can't be read")?;
        if bytes.len() as u64 > MAX_PASSWORD {
            return Err("the password file is over 4 KiB; is it the right file?");
        }
        if bytes.ends_with(b"\n") {
            bytes.pop();
            if bytes.ends_with(b"\r") {
                bytes.pop();
            }
        }
        if bytes.is_empty() {
            return Err("the password file is empty");
        }
        Ok(Password(bytes))
    }

    /// The password from [`PASSWORD_ENV`], if it's set and not empty.
    pub fn from_env() -> Option<Password> {
        std::env::var_os(PASSWORD_ENV)
            .map(|v| v.into_encoded_bytes())
            .filter(|v| !v.is_empty())
            .map(Password::new)
    }
}

/// A warning when the password file's permissions let others read it.
#[cfg(unix)]
pub fn password_file_warning(path: &Path) -> Option<&'static str> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).ok()?.permissions().mode();
    (mode & 0o077 != 0).then_some("the password file is readable by others; chmod 600 it")
}

#[cfg(not(unix))]
pub fn password_file_warning(_: &Path) -> Option<&'static str> {
    None
}

/// How the connection is protected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tls {
    /// TLS, verifying the server's certificate and name: against the
    /// platform's trust store, or only the CAs in this PEM file.
    Verify { ca_file: Option<PathBuf> },
    /// No TLS. Allowed only to a Unix socket or a loopback address, and
    /// only when asked for explicitly (`--allow-plaintext-loopback`).
    PlaintextLoopback,
}

/// A byte stream a [`Dial`] opens.
pub trait Routed: AsyncRead + AsyncWrite + Unpin + Send + 'static {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Routed for T {}

/// What [`Dial::dial`] returns.
pub type DialFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Box<dyn Routed>, Refusal>> + Send + 'a>>;

/// Opens a TCP connection through the egress setting.
pub trait Dial: Send + Sync {
    /// A stream to `host` (a name or an IP literal without brackets, not
    /// resolved here) and `port`. A failure is a fixed [`Refusal`], such
    /// as [`Refusal::RouteUnavailable`].
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> DialFuture<'a>;
}

/// The route to hosts that aren't on this machine or the local network.
#[derive(Clone)]
pub struct Route(pub Arc<dyn Dial>);

impl fmt::Debug for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Route(..)")
    }
}

/// Where and how to connect. Structured, so no free-form URL, `options`,
/// `search_path` or SQL ever reaches the connection.
#[derive(Debug, Clone)]
pub struct Settings {
    /// A host name, an IP address, or (on Unix) a socket directory.
    pub host: String,
    pub port: u16,
    pub dbname: String,
    pub user: String,
    pub password: Option<Password>,
    pub tls: Tls,
    /// The longest one statement may run; the session's
    /// `statement_timeout`.
    pub statement_timeout: Duration,
    /// How a host that isn't local is reached. `None`: such a host is
    /// refused with [`Refusal::RouteUnavailable`].
    pub route: Option<Route>,
}

impl Settings {
    /// Settings with the defaults: port 5432, TLS against the platform's
    /// trust store, a 30 s statement timeout, and no route.
    pub fn new(host: &str, dbname: &str, user: &str) -> Settings {
        Settings {
            host: host.into(),
            port: 5432,
            dbname: dbname.into(),
            user: user.into(),
            password: None,
            tls: Tls::Verify { ca_file: None },
            statement_timeout: Duration::from_secs(30),
            route: None,
        }
    }
}

/// Where the settings point, once checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    Socket(PathBuf),
    /// Loopback addresses, resolved once so the name can't change under
    /// us, each tried in turn.
    Loopback(Vec<IpAddr>),
    /// Addresses on this machine or the local network, resolved once and
    /// connected to directly: TLS only.
    Local(Vec<IpAddr>),
    /// Anything else, reached through the route by the host as given: TLS
    /// only.
    Remote,
}

/// A name PostgreSQL takes as a startup parameter: 1–63 bytes, no NUL.
fn identifier(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && !s.contains('\0')
}

/// A host name or an IP literal: no spaces, commas or anything that could
/// be read as another setting.
fn host_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

/// Where one address is, for the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Loopback,
    /// On the local network: RFC 1918, carrier-grade NAT, unique-local or
    /// link-local.
    Lan,
    /// Off the local network: through the route.
    Off,
    /// A cloud metadata or reserved address.
    Refused,
}

/// Where `ip` is. An IPv4-mapped address is judged as its IPv4 address.
/// Any other IPv6 address that embeds an IPv4 one (IPv4-compatible,
/// NAT64, 6to4) is judged as connected: an IPv6 address that leaves by
/// the IPv6 route, so off the local network unless it's refused. The
/// deprecated site-local range is off the local network too.
fn place_of(ip: IpAddr) -> Place {
    let class = classify(ip);
    if matches!(class, AddrClass::Metadata | AddrClass::Reserved) {
        return Place::Refused;
    }
    if let IpAddr::V6(v6) = ip
        && v6.to_ipv4_mapped().is_none()
    {
        let s = v6.segments();
        let embeds = s[0] == 0x2002
            || (s[0] == 0x64 && s[1] == 0xff9b)
            || (s[..6] == [0; 6] && !v6.is_loopback());
        if embeds || s[0] & 0xffc0 == 0xfec0 {
            return Place::Off;
        }
    }
    match class {
        AddrClass::Loopback => Place::Loopback,
        AddrClass::Private | AddrClass::LinkLocal => Place::Lan,
        _ => Place::Off,
    }
}

/// Where a set of addresses puts a host: all loopback, all on this
/// machine or the local network, or refused (a metadata or reserved
/// address among them). `None` when any is off the local network.
/// Addresses are kept in their canonical form, so an IPv4-mapped one is
/// connected to as IPv4.
fn place(addrs: &[IpAddr]) -> Option<Result<Target, Refusal>> {
    let places: Vec<Place> = addrs.iter().map(|ip| place_of(*ip)).collect();
    if places.contains(&Place::Off) {
        return None;
    }
    if places.contains(&Place::Refused) {
        return Some(Err(Refusal::AddressRefused));
    }
    let canonical: Vec<IpAddr> = addrs.iter().map(IpAddr::to_canonical).collect();
    Some(match canonical.first() {
        None => Err(Refusal::Unavailable("connect_failed")),
        Some(_) if places.iter().all(|p| *p == Place::Loopback) => Ok(Target::Loopback(canonical)),
        Some(_) => Ok(Target::Local(canonical)),
    })
}

/// Whether the settings name a local name, which is resolved on this
/// machine (`localhost`, a single label, `.local`, `.lan`, `.home.arpa`,
/// `.internal`).
fn local_name(s: &Settings) -> bool {
    !s.host.starts_with('/')
        && host_name(&s.host)
        && s.host.trim_matches(['[', ']']).parse::<IpAddr>().is_err()
        && matches!(local_name_class(&s.host), Some(c) if c != AddrClass::Metadata)
}

/// Checks the settings and classifies the host. A local name is looked
/// up here, within [`CONNECT_TIMEOUT`], off the async workers; no other
/// name is.
pub(crate) async fn target(s: &Settings) -> Result<Target, Refusal> {
    // The settings' own checks first, so a refused setting sends nothing.
    check_settings(s)?;
    let addrs = if local_name(s) {
        let lookup = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio::net::lookup_host((s.host.as_str(), s.port)),
        )
        .await;
        Some(match lookup {
            Ok(Ok(found)) => Ok(found.map(|a| a.ip()).collect()),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(io::Error::from(io::ErrorKind::TimedOut)),
        })
    } else {
        None
    };
    target_with(s, move |_, _| {
        addrs.unwrap_or_else(|| Err(io::Error::from(io::ErrorKind::InvalidInput)))
    })
}

/// The database, user, port and statement timeout, with no I/O.
fn check_settings(s: &Settings) -> Result<(), Refusal> {
    if !identifier(&s.dbname) || !identifier(&s.user) || s.port == 0 {
        return Err(Refusal::BadSettings);
    }
    if s.statement_timeout.is_zero() || s.statement_timeout > Duration::from_secs(3600) {
        return Err(Refusal::BadSettings);
    }
    Ok(())
}

/// [`target`], resolving a local name with `resolve`.
pub(crate) fn target_with(
    s: &Settings,
    resolve: impl FnOnce(&str, u16) -> io::Result<Vec<IpAddr>>,
) -> Result<Target, Refusal> {
    check_settings(s)?;
    let t = if s.host.starts_with('/') {
        if s.host.contains('\0') {
            return Err(Refusal::BadSettings);
        }
        Target::Socket(PathBuf::from(&s.host))
    } else if !host_name(&s.host) {
        return Err(Refusal::BadSettings);
    } else if let Ok(ip) = s.host.trim_matches(['[', ']']).parse::<IpAddr>() {
        place(&[ip]).unwrap_or(Ok(Target::Remote))?
    } else {
        match local_name_class(&s.host) {
            Some(AddrClass::Metadata) => return Err(Refusal::AddressRefused),
            // Resolved here; the route never sees it unless an answer is
            // public, and then it gets the name, not these addresses.
            Some(_) => {
                let addrs =
                    resolve(&s.host, s.port).map_err(|_| Refusal::Unavailable("connect_failed"))?;
                place(&addrs).unwrap_or(Ok(Target::Remote))?
            }
            None => Target::Remote,
        }
    };
    match (&s.tls, &t) {
        (Tls::PlaintextLoopback, Target::Remote | Target::Local(_)) => Err(Refusal::TlsRequired),
        // PostgreSQL has no TLS on a Unix socket.
        (Tls::Verify { .. }, Target::Socket(_)) => Err(Refusal::BadSettings),
        _ => Ok(t),
    }
}

/// The session settings every connection runs with. Only these constants
/// and the configured timeout go in; nothing from the source or the user.
pub(crate) fn session_sql(statement_timeout: Duration) -> String {
    let ms = statement_timeout.as_millis();
    // search_path is pg_catalog alone: the source is untrusted, and a
    // function it put in `public` would otherwise win overload resolution
    // (IMP-0). Every table is named `public.<table>`. row_security=off: a
    // policy would otherwise hide rows silently; with it off, such a read
    // is an error. constraint_exclusion=off: no check constraint is
    // planned. Seqscan and sort are
    // discouraged so a keyset read uses its index even when the planner's
    // statistics are stale.
    format!(
        "SET default_transaction_read_only = on; \
         SET statement_timeout = {ms}; \
         SET lock_timeout = 10000; \
         SET idle_in_transaction_session_timeout = {}; \
         SET search_path = pg_catalog; \
         SET row_security = off; \
         SET constraint_exclusion = off; \
         SET enable_seqscan = off; \
         SET enable_sort = off",
        ms + 60_000
    )
}

/// Connects and sets the session up. Any failure is a fixed refusal: the
/// server's own text never leaves this function. Everything the server
/// sends passes through a [`Guard`] reporting to the returned [`Meter`].
pub(crate) async fn connect(s: &Settings) -> Result<(Client, Meter), Refusal> {
    let meter = Meter::new();
    match connect_metered(s, &meter).await {
        Err(e) => Err(meter.refusal(e)),
        Ok(client) => Ok((client, meter)),
    }
}

async fn connect_metered(s: &Settings, meter: &Meter) -> Result<Client, Refusal> {
    let target = target(s).await?;
    let mut cfg = Config::new();
    cfg.user(&s.user)
        .dbname(&s.dbname)
        .port(s.port)
        .application_name("lodestar-import-bitmagnet")
        // Before the first statement too, in case a role default differs.
        .options(format!(
            "-c default_transaction_read_only=on -c statement_timeout={}",
            s.statement_timeout.as_millis()
        ));
    if let Some(p) = &s.password {
        cfg.password(&p.0[..]);
    }
    let deadline = Duration::from_secs(20);
    let client = match (&target, &s.tls) {
        #[cfg(unix)]
        (Target::Socket(dir), _) => {
            cfg.ssl_mode(SslMode::Disable);
            let path = dir.join(format!(".s.PGSQL.{}", s.port));
            let socket =
                tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::UnixStream::connect(path))
                    .await
                    .map_err(|_| Refusal::Unavailable("connect_failed"))?
                    .map_err(|_| Refusal::Unavailable("connect_failed"))?;
            plain(&cfg, socket, meter, deadline)
                .await
                .map_err(|(refusal, _)| refusal)?
        }
        #[cfg(not(unix))]
        (Target::Socket(_), _) => return Err(Refusal::BadSettings),
        (Target::Loopback(addrs), Tls::PlaintextLoopback) => {
            cfg.ssl_mode(SslMode::Disable);
            let socket = direct(addrs, s.port).await?;
            plain(&cfg, socket, meter, deadline)
                .await
                .map_err(|(refusal, _)| refusal)?
        }
        (Target::Loopback(addrs), Tls::Verify { ca_file }) => {
            let socket = direct(addrs, s.port).await?;
            tls(&mut cfg, socket, s, ca_file.as_deref(), meter, deadline).await?
        }
        (Target::Local(addrs), Tls::Verify { ca_file }) => {
            let socket = direct(addrs, s.port).await?;
            tls(&mut cfg, socket, s, ca_file.as_deref(), meter, deadline).await?
        }
        (Target::Remote, Tls::Verify { ca_file }) => {
            let route = s
                .route
                .as_ref()
                .ok_or(Refusal::RouteUnavailable("no_route"))?;
            let host = s.host.trim_matches(['[', ']']);
            let socket = tokio::time::timeout(deadline, route.0.dial(host, s.port))
                .await
                .map_err(|_| Refusal::RouteUnavailable("timed_out"))??;
            tls(&mut cfg, socket, s, ca_file.as_deref(), meter, deadline).await?
        }
        (Target::Local(_) | Target::Remote, Tls::PlaintextLoopback) => {
            return Err(Refusal::TlsRequired);
        }
    };
    tokio::time::timeout(
        s.statement_timeout,
        client.batch_execute(&session_sql(s.statement_timeout)),
    )
    .await
    .map_err(|_| Refusal::StatementTimeout)?
    .map_err(|_| Refusal::Unavailable("session_setup"))?;
    Ok(client)
}

/// A direct TCP connection to the first of `addrs` that answers.
pub(crate) async fn direct(addrs: &[IpAddr], port: u16) -> Result<tokio::net::TcpStream, Refusal> {
    for ip in addrs {
        let addr = std::net::SocketAddr::new(*ip, port);
        if let Ok(Ok(socket)) =
            tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr)).await
        {
            socket.set_nodelay(true).ok();
            return Ok(socket);
        }
    }
    Err(Refusal::Unavailable("connect_failed"))
}

/// A TLS connection over `socket`, verifying the certificate against the
/// host as given. The [`Guard`] reads the decrypted stream.
async fn tls<S>(
    cfg: &mut Config,
    socket: S,
    s: &Settings,
    ca_file: Option<&Path>,
    meter: &Meter,
    deadline: Duration,
) -> Result<Client, Refusal>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    cfg.ssl_mode(SslMode::Require);
    let mut make = MakeRustls(Arc::new(client_config(ca_file)?), meter.clone());
    let connect = MakeTlsConnect::<S>::make_tls_connect(&mut make, s.host.trim_matches(['[', ']']))
        .map_err(|_| Refusal::BadSettings)?;
    let (client, connection) = tokio::time::timeout(deadline, cfg.connect_raw(socket, connect))
        .await
        .map_err(|_| Refusal::Unavailable("connect_failed"))?
        .map_err(|e| connect_error(&e))?;
    tokio::spawn(connection);
    Ok(client)
}

/// A connection with no TLS over `socket`, which the [`Guard`] reads. It
/// signs in with SCRAM or, when no password is set, not at all. `Err`
/// carries the client's own error too, if there is one.
async fn plain<S>(
    cfg: &Config,
    socket: S,
    meter: &Meter,
    deadline: Duration,
) -> Result<Client, (Refusal, Option<tokio_postgres::Error>)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut socket = Guard::new(socket, meter.clone());
    socket.sign_in = Some(SignIn::new(cfg.get_password().is_some()));
    match tokio::time::timeout(deadline, cfg.connect_raw(socket, NoTls)).await {
        Err(_) => Err((Refusal::Unavailable("connect_failed"), None)),
        Ok(Ok((client, connection))) => {
            tokio::spawn(connection);
            Ok(client)
        }
        Ok(Err(e)) => {
            // tokio-postgres's fixed wording for a SCRAM exchange that
            // doesn't add up, such as a wrong proof from the server.
            let refusal = if e.to_string().starts_with("authentication error") {
                Refusal::SignIn(SignInRefusal::Unproved)
            } else {
                connect_error(&e)
            };
            Err((meter.refusal(refusal), Some(e)))
        }
    }
}

/// Connects over `socket` with no TLS for the restore checker, under the
/// importer's sign-in rule (see [`super::signin`]).
pub async fn connect_plain<S>(
    cfg: &Config,
    socket: S,
    deadline: Duration,
) -> Result<Client, (Refusal, Option<tokio_postgres::Error>)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let meter = Meter::new();
    // The checker reads as much as it asks for.
    meter.allow(u64::MAX);
    plain(cfg, socket, &meter, deadline).await
}

fn connect_error(e: &tokio_postgres::Error) -> Refusal {
    if let Some(db) = e.as_db_error() {
        return match db.code().code() {
            "28P01" | "28000" => Refusal::Unavailable("auth_failed"),
            "3D000" => Refusal::Unavailable("no_database"),
            "42501" => Refusal::Unavailable("permission_denied"),
            _ => Refusal::Unavailable("connect_failed"),
        };
    }
    // tokio-postgres reports TLS problems (no TLS on the server, a
    // certificate that doesn't verify) in its own fixed wording.
    let text = e.to_string();
    if text.contains("TLS") || text.contains("SSL") {
        Refusal::Unavailable("tls_failed")
    } else {
        Refusal::Unavailable("connect_failed")
    }
}

/// rustls on ring, TLS 1.2 or 1.3, verifying the server's certificate and
/// name. With a CA file, only its certificates are trusted.
fn client_config(ca_file: Option<&Path>) -> Result<ClientConfig, Refusal> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|_| Refusal::Unavailable("tls_failed"))?;
    let config = match ca_file {
        Some(path) => {
            let mut pem = Vec::new();
            std::fs::File::open(path)
                .and_then(|f| io::Read::read_to_end(&mut io::Read::take(f, MAX_CA_FILE), &mut pem))
                .map_err(|_| Refusal::Unavailable("ca_file_unreadable"))?;
            let mut roots = rustls::RootCertStore::empty();
            for cert in CertificateDer::pem_slice_iter(&pem) {
                let cert = cert.map_err(|_| Refusal::Unavailable("ca_file_invalid"))?;
                roots
                    .add(cert)
                    .map_err(|_| Refusal::Unavailable("ca_file_invalid"))?;
            }
            if roots.is_empty() {
                return Err(Refusal::Unavailable("ca_file_invalid"));
            }
            builder.with_root_certificates(roots).with_no_client_auth()
        }
        None => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(
                rustls_platform_verifier::Verifier::new(provider)
                    .map_err(|_| Refusal::Unavailable("tls_failed"))?,
            ))
            .with_no_client_auth(),
    };
    Ok(config)
}

/// tokio-postgres's TLS hooks over tokio-rustls. No channel binding: the
/// certificate check is what authenticates the server.
#[derive(Clone)]
struct MakeRustls(Arc<ClientConfig>, Meter);

struct RustlsConnect {
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
    meter: Meter,
}

/// The TLS stream, read through a [`Guard`] once the handshake is done.
struct RustlsStream<S>(Guard<tokio_rustls::client::TlsStream<S>>);

impl<S> MakeTlsConnect<S> for MakeRustls
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type TlsConnect = RustlsConnect;
    type Error = io::Error;

    fn make_tls_connect(&mut self, domain: &str) -> io::Result<RustlsConnect> {
        let name = ServerName::try_from(domain.to_owned())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "TLS: bad server name"))?;
        Ok(RustlsConnect {
            config: self.0.clone(),
            name,
            meter: self.1.clone(),
        })
    }
}

impl<S> TlsConnect<S> for RustlsConnect
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<RustlsStream<S>>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move {
            tokio_rustls::TlsConnector::from(self.config)
                .connect(self.name, stream)
                .await
                .map(|tls| RustlsStream(Guard::new(tls, self.meter)))
        })
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> tokio_postgres::tls::TlsStream for RustlsStream<S> {
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for RustlsStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for RustlsStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// What a connection's [`Guard`] has seen: the bytes received, the bytes
/// it may still receive, and whether the guard stopped the connection.
#[derive(Clone, Debug)]
pub(crate) struct Meter(Arc<MeterState>);

#[derive(Debug)]
struct MeterState {
    received: AtomicU64,
    /// Bytes the connection may still receive. Each read takes its bytes
    /// off in one atomic step, and [`Meter::allow`] sets it in one, so a
    /// read counts against the budget in force when it arrives.
    left: AtomicU64,
    tripped: AtomicBool,
    /// Why the sign-in was refused, when that's what stopped it.
    sign_in: OnceLock<SignInRefusal>,
}

impl Meter {
    /// A meter allowing [`super::MAX_CHECK_BYTES`]: the startup's budget.
    pub(crate) fn new() -> Meter {
        Meter(Arc::new(MeterState {
            received: AtomicU64::new(0),
            left: AtomicU64::new(super::MAX_CHECK_BYTES),
            tripped: AtomicBool::new(false),
            sign_in: OnceLock::new(),
        }))
    }

    /// Lets the connection receive `n` more bytes from this point, in
    /// place of what it had left.
    pub(crate) fn allow(&self, n: u64) {
        self.0.left.store(n, Ordering::Release);
    }

    /// Takes `n` received bytes off the budget; `false` when they don't
    /// fit, which leaves the budget at zero.
    fn take(&self, n: u64) -> bool {
        self.0.received.fetch_add(n, Ordering::AcqRel);
        let left = &self.0.left;
        let mut current = left.load(Ordering::Acquire);
        loop {
            let Some(rest) = current.checked_sub(n) else {
                left.store(0, Ordering::Release);
                return false;
            };
            match left.compare_exchange_weak(current, rest, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(seen) => current = seen,
            }
        }
    }

    /// Whether the guard stopped the connection: a message over
    /// [`MAX_FRAME`], a malformed header, or more bytes than allowed.
    pub(crate) fn tripped(&self) -> bool {
        self.0.tripped.load(Ordering::Acquire)
    }

    /// Why connecting failed: the guard's own reason if it stopped the
    /// connection, else `seen`.
    pub(crate) fn refusal(&self, seen: Refusal) -> Refusal {
        match self.0.sign_in.get() {
            Some(why) => Refusal::SignIn(*why),
            None if self.tripped() => Refusal::UnexpectedReply,
            None => seen,
        }
    }

    #[cfg(test)]
    pub(crate) fn received(&self) -> u64 {
        self.0.received.load(Ordering::Acquire)
    }
}

/// Where the guard is in the server's message stream.
#[derive(Debug, Clone, Copy)]
enum Frame {
    /// Collecting a header: the tag and the 4-byte length.
    Header { have: usize, tag: u8, len: [u8; 4] },
    /// Inside the body of a message with this tag, with `left` bytes left.
    Body { tag: u8, left: u64 },
}

/// Why the guard stops a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Frame,
    SignIn(SignInRefusal),
}

/// Reads the server's messages (a tag byte, then a big-endian length that
/// counts itself) and stops the connection with an error once one
/// declares a length under 4 or over [`MAX_FRAME`], or once more bytes
/// arrive than the [`Meter`] allows. Without TLS it also stops at the
/// first authentication message [`SignIn`] refuses, before the client has
/// read all of it and could answer. Writes pass through.
pub(crate) struct Guard<S> {
    inner: S,
    meter: Meter,
    frame: Frame,
    pub(super) sign_in: Option<SignIn>,
}

impl<S> Guard<S> {
    pub(crate) fn new(inner: S, meter: Meter) -> Guard<S> {
        Guard {
            inner,
            meter,
            frame: Frame::START,
            sign_in: None,
        }
    }

    fn trip(&self) -> io::Error {
        self.meter.0.tripped.store(true, Ordering::Release);
        io::Error::new(io::ErrorKind::InvalidData, "unexpected reply")
    }
}

impl Frame {
    const START: Frame = Frame::Header {
        have: 0,
        tag: 0,
        len: [0; 4],
    };

    /// Steps the framing over `bytes`, handing authentication messages to
    /// `sign_in`; the reason once something is refused.
    fn scan(&mut self, mut bytes: &[u8], sign_in: &mut Option<SignIn>) -> Result<(), Stop> {
        while !bytes.is_empty() {
            let ended = match self {
                Frame::Body { tag, left } => {
                    let n = (*left).min(bytes.len() as u64);
                    let (part, rest) = bytes.split_at(n as usize);
                    if *tag == SignIn::TAG
                        && let Some(s) = sign_in
                    {
                        s.part(part).map_err(Stop::SignIn)?;
                    }
                    *left -= n;
                    bytes = rest;
                    (*left == 0).then_some(*tag)
                }
                Frame::Header { have, tag, len } => {
                    // Byte 0 is the tag; bytes 1-4 the length.
                    match have.checked_sub(1) {
                        None => *tag = bytes[0],
                        Some(at) => len[at] = bytes[0],
                    }
                    *have += 1;
                    bytes = &bytes[1..];
                    if *have < 5 {
                        continue;
                    }
                    let n = u64::from(u32::from_be_bytes(*len));
                    // The length counts itself but not the tag.
                    if n < 4 || n + 1 > MAX_FRAME {
                        return Err(Stop::Frame);
                    }
                    let tag = *tag;
                    *self = Frame::Body { tag, left: n - 4 };
                    (n == 4).then_some(tag)
                }
            };
            if let Some(tag) = ended {
                *self = Frame::START;
                if tag == SignIn::TAG
                    && let Some(s) = sign_in
                {
                    s.end().map_err(Stop::SignIn)?;
                }
            }
        }
        Ok(())
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Guard<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.meter.tripped() {
            return Poll::Ready(Err(self.trip()));
        }
        let start = buf.filled().len();
        std::task::ready!(Pin::new(&mut self.inner).poll_read(cx, buf))?;
        let fresh = &buf.filled()[start..];
        let n = fresh.len() as u64;
        let over = !self.meter.take(n);
        let this = &mut *self;
        let scanned = this.frame.scan(fresh, &mut this.sign_in);
        if let Err(Stop::SignIn(why)) = scanned {
            this.meter.0.sign_in.get_or_init(|| why);
        }
        if over || scanned.is_err() {
            // Nothing of a refused read is handed on.
            buf.set_filled(start);
            return Poll::Ready(Err(self.trip()));
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Guard<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
