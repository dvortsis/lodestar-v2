//! Authentication (architecture §12).
//!
//! - **First run:** with no password set, a one-time setup token is
//!   printed to the logs. Whoever can read the logs (the owner) claims
//!   the instance by entering it with a new password, so nobody else on
//!   the LAN can claim a fresh headless install.
//! - **Passwords** are Argon2id (19 MiB, 2 passes, OWASP's baseline) with
//!   a random salt, stored in `auth.json` in the data directory (0600).
//! - **Sessions** are signed cookies: an expiry and a nonce,
//!   HMAC-SHA256'd with a random 256-bit key from the same file.
//!   Changing the password, or signing out other sessions, rotates the
//!   key, which ends every session. Signing out ends one
//!   ([`Auth::sign_out`]): the file lists it until its last cookie
//!   expires ([`signed_out`]).
//! - **The page's own value** ([`SignedIn`]): every route that sets a
//!   session cookie also answers with a value derived from that session,
//!   which the web page keeps in its own storage and sends as
//!   [`PAGE_HEADER`]. No other route answers with it.
//! - **Download tickets** ([`download`]): a browser's plain link can't
//!   send a header, so the page asks for a link that is good for a
//!   minute, for one address and one session.
//! - **Login attempts** are rate-limited per IP; Argon2 makes each one
//!   slow anyway.
//! - **Fresh-password confirmation** ([`require_fresh_password`], §20.11):
//!   one check every confirming route calls. Asked every time, never
//!   remembered, rate-limited like a login.
//! - **Trusted reverse-proxy header auth** ([`ProxyConfig`]), off by
//!   default; see [`proxy`].
//! - **API keys and feed tokens** are checked by [`key_or_session`] and
//!   [`feed_token`] on the routes that opt in (see [`crate::keys`]).
//! - **The Legal Notice** ([`crate::legal`]): setup records the notice
//!   version it was shown with, in `auth.json` beside the password, and a
//!   signed-in browser whose stored version is missing or older than
//!   [`crate::legal::NOTICE_VERSION`] gets `409 notice_required` from every
//!   session route until it accepts ([`Auth::accept_notice`]).
//! - **The question before the first crawl** ([`FirstCrawl`]): a new
//!   password on a data folder that never crawled leaves it open, and
//!   nothing crawls until it's answered ([`Auth::answer_first_crawl`]).

mod download;
mod guard;
#[cfg(test)]
mod hooks;
mod http;
pub(crate) mod limit;
#[cfg(test)]
mod lock_tests;
pub mod log_events;
pub mod proxy;
mod signed_out;

pub(crate) use download::downloads;
pub use guard::{Access, feed_token, key_or_session};
pub(crate) use http::{ApiDoc, SessionAuth, auth_error};
pub(crate) use http::{logged_in, session_id};
pub use http::{mount, protected, require_session, routes};
pub use proxy::{PROXY_AUTH_ENV, ProxyConfig, ProxyError};

use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use argon2::{Algorithm, Argon2, Params, Version};
use axum::http::{HeaderMap, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::dto::events::CrawlWait;
use crate::error::{ApiError, ApiResult, internal};
use limit::Buckets;
use proxy::Proxy;
use signed_out::SignedOut;

pub const COOKIE: &str = "lodestar_session";
/// The request header a page sends its session's value in.
pub const PAGE_HEADER: &str = "x-lodestar-page";
pub const MIN_PASSWORD_CHARS: usize = 10;
const MAX_PASSWORD_BYTES: usize = 1024;
const SESSION_TTL: Duration = Duration::from_secs(30 * 86_400);
/// Login attempts per IP: a burst of 5, then one every 12 s.
const BURST: f64 = 5.0;
const REFILL_PER_SEC: f64 = 1.0 / 12.0;
const LIMITER_MAX_IPS: usize = 10_000;
/// Failed key checks per IP: a burst of 10, then one every 6 s. A
/// 256-bit secret can't be guessed; this only keeps a misbehaving client
/// from making the server do lookups for nothing.
pub const KEY_FAIL_BURST: f64 = 10.0;
pub const KEY_FAIL_REFILL_PER_SEC: f64 = 1.0 / 6.0;
/// Requests per key: a burst of 300, then 5 a second (18,000 an hour),
/// well above what *arr polling and searches send.
pub const KEY_BURST: f64 = 300.0;
pub const KEY_REFILL_PER_SEC: f64 = 5.0;
/// Password checks and hashes (Argon2) that may run at once, across every
/// caller and address.
pub const HASH_SLOTS: usize = 4;
/// How long a request waits for a free slot before it's answered
/// `RateLimited`.
pub const HASH_SLOT_WAIT: Duration = Duration::from_secs(2);

/// Leave to run one password check or hash. Only [`Auth::hash_slot`] and
/// the `Auth` methods that take one make it, so every Argon2 run holds
/// one of [`HASH_SLOTS`]; the slot is freed when this is dropped.
#[must_use]
#[derive(Debug)]
pub struct HashSlot {
    _permit: tokio::sync::OwnedSemaphorePermit,
    #[cfg(test)]
    gate: Arc<Gate>,
}

/// The shared slots, with a count of runs in progress for tests.
#[derive(Debug)]
struct Gate {
    slots: Arc<tokio::sync::Semaphore>,
    #[cfg(test)]
    running: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    peak: std::sync::atomic::AtomicUsize,
}

impl Gate {
    fn new() -> Gate {
        Gate {
            slots: Arc::new(tokio::sync::Semaphore::new(HASH_SLOTS)),
            #[cfg(test)]
            running: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            peak: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl HashSlot {
    fn new(permit: tokio::sync::OwnedSemaphorePermit, _gate: &Arc<Gate>) -> HashSlot {
        HashSlot {
            _permit: permit,
            #[cfg(test)]
            gate: _gate.clone(),
        }
    }

    /// Runs `work` as one slot's Argon2 run.
    fn run<T>(&self, work: impl FnOnce() -> T) -> T {
        #[cfg(test)]
        {
            let now = self.gate.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.gate.peak.fetch_max(now, Ordering::SeqCst);
        }
        let out = work();
        #[cfg(test)]
        self.gate.running.fetch_sub(1, Ordering::SeqCst);
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    SetupDone,
    BadToken,
    WeakPassword,
    BadPassword,
    RateLimited,
    NotSetUp,
    /// The Legal Notice's current version wasn't accepted: missing, or
    /// stale.
    NoticeRequired,
    Storage(String),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            AuthError::SetupDone => "already set up",
            AuthError::BadToken => "wrong setup token",
            AuthError::WeakPassword => "the password needs at least 10 characters",
            AuthError::BadPassword => "wrong password",
            AuthError::RateLimited => "too many attempts; wait a minute",
            AuthError::NotSetUp => "not set up yet",
            AuthError::NoticeRequired => "the legal notice must be accepted first",
            AuthError::Storage(e) => e,
        })
    }
}

impl std::error::Error for AuthError {}

/// A new session: what a sign-in, the first-run setup, a password change
/// and signing out the others answer with. `Debug` redacts both.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedIn {
    /// The `Set-Cookie` header value.
    pub cookie: String,
    /// The page's own value, for the answer's body only.
    pub page: String,
}

impl std::fmt::Debug for SignedIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SignedIn(…)")
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AuthFile {
    /// `argon2id$v=19$m=…,t=…,p=…$<salt hex>$<hash hex>`.
    password: Option<String>,
    /// Hex, 32 bytes.
    session_key: String,
    /// Absent until first changed, so older files load unchanged.
    #[serde(default, skip_serializing_if = "ProxyConfig::is_default")]
    proxy: ProxyConfig,
    /// The Legal Notice version the admin accepted. Absent on an instance
    /// set up before the notice existed (rc.1 to rc.3), which then shows
    /// it once at sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice_version: Option<u32>,
    /// The sessions that signed out. Absent while there are none.
    #[serde(default, skip_serializing_if = "SignedOut::is_empty")]
    signed_out: SignedOut,
    /// The question before the first crawl. Absent on an instance that was
    /// set up before it existed, or that had crawled before its password
    /// was set again: those crawl without being asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_crawl: Option<FirstCrawl>,
}

/// The question before the first crawl, "Do you use a VPN?" (owner,
/// 2026-12-26), as `auth.json` keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FirstCrawl {
    /// Asked and not answered yet: nothing crawls.
    Waiting,
    /// "No, start now".
    Direct,
    /// "Yes".
    Vpn,
    /// An answer a newer version knows: answered.
    #[serde(other)]
    Answered,
}

/// What `auth.json` holds, in memory. Every change builds the next value,
/// saves it, and only then publishes it ([`Auth::commit`]), so a failed
/// save leaves the credentials in effect as they were, now and after a
/// restart.
///
/// Signing out is the one exception ([`Auth::sign_out`]): it publishes
/// first, and a failed save leaves it in effect until a restart. The next
/// change starts from what's in effect, so it saves the sign-out too.
///
/// **Locks, in the one order every path takes them** (each is optional):
/// 1. `save_lock`: held by every change from its snapshot to its swap,
///    across the disk write, so changes run one at a time and a check
///    made against the snapshot still holds at the swap;
/// 2. `setup_token`: held briefly, never across the disk or Argon2;
/// 3. `state`: read briefly for a snapshot, written only for the swap.
///
/// Nothing takes `save_lock` while holding either of the others, and
/// Argon2 runs with no lock held. Readers (`verify` on every request,
/// `client_ip`, `proxy_signs_in`) take only `state` for reading, so a
/// slow disk (a spun-down array disk on Unraid) never stalls them.
#[derive(Debug, Clone)]
struct State {
    password: Option<String>,
    key: [u8; 32],
    proxy: Proxy,
    /// The accepted Legal Notice version, saved with the password.
    notice: Option<u32>,
    /// Emptied whenever `key` changes, which ends every session anyway.
    signed_out: SignedOut,
    /// The key a sign-out replaced because the list was full. Not saved: it
    /// only tells [`Auth::sign_out`] whose cookie it's asked about.
    replaced: Option<[u8; 32]>,
    first_crawl: Option<FirstCrawl>,
}

impl State {
    /// The session a `Cookie` header carries: signed with the key in
    /// effect, unexpired and not signed out. Every check of a session
    /// goes through here.
    fn session<'c>(&self, cookie_header: &'c str) -> Option<Session<'c>> {
        session(&self.key, cookie_header).filter(|s| !self.signed_out.holds(s.nonce))
    }
}

#[derive(Debug)]
pub struct Auth {
    path: PathBuf,
    state: RwLock<State>,
    /// Serialises changes; see [`State`] for the lock order.
    save_lock: Mutex<()>,
    setup_token: Mutex<Option<String>>,
    disk: Disk,
    /// Whether [`Auth::sign_out`] put something in effect that isn't saved
    /// yet. Read and written under `save_lock`.
    unsaved: AtomicBool,
    /// Login, setup, password and fresh-password attempts, per IP.
    login: Buckets<IpAddr>,
    /// Failed API key and feed token checks, per IP.
    pub(crate) key_failures: Buckets<IpAddr>,
    /// Log lines for values that aren't keys, per IP: those spend no
    /// attempt, so this bounds what they write.
    pub(crate) malformed_log: Buckets<IpAddr>,
    /// Requests per key id.
    pub(crate) key_requests: Buckets<i64>,
    /// [`PROXY_AUTH_ENV`] is set: proxy auth is off for this run.
    proxy_forced_off: AtomicBool,
    secure_cookies: bool,
    /// The port the server listens on ([`Auth::on_port`]).
    port: u16,
    /// The notice version this build shows: [`crate::legal::NOTICE_VERSION`],
    /// or a test's ([`Auth::with_notice_version`]).
    notice_current: u32,
    /// Held while the first crawl's question is being answered.
    pub(crate) answering: tokio::sync::Mutex<()>,
    /// This data folder has crawled ([`Auth::crawled_before`]): setting a
    /// password again asks nothing.
    crawled_before: bool,
    /// [`Auth::watch_may_crawl`].
    may_crawl: tokio::sync::watch::Sender<bool>,
    /// When [`Auth::old_page`] last wrote its line (Unix seconds).
    old_page_logged: AtomicU64,
    /// The [`HASH_SLOTS`]: one `Auth` per process, so process-wide.
    gate: Arc<Gate>,
}

impl Auth {
    /// Loads (or creates) `path`. Without a password, a setup token is
    /// generated: see [`Auth::setup_token`].
    pub fn load(path: &Path, secure_cookies: bool) -> io::Result<Auth> {
        let disk = Disk::default();
        let file = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str::<AuthFile>(&text).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {e}", path.display()),
                )
            })?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let f = AuthFile {
                    password: None,
                    session_key: hex(&random::<32>()),
                    proxy: ProxyConfig::default(),
                    notice_version: None,
                    signed_out: SignedOut::default(),
                    first_crawl: None,
                };
                write_private(path, &f, &disk)?;
                f
            }
            Err(e) => return Err(e),
        };
        let key = unhex32(&file.session_key).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "auth.json: bad session key")
        })?;
        let token = file.password.is_none().then(|| {
            // Grouped for reading out of a log: XXXX-XXXX-XXXX-XXXX.
            let raw = hex(&random::<8>()).to_uppercase();
            raw.as_bytes()
                .chunks(4)
                .map(|c| std::str::from_utf8(c).expect("hex"))
                .collect::<Vec<_>>()
                .join("-")
        });
        // A hand-edited section that doesn't check out loads as off: the
        // safe side, and the server still starts.
        let proxy = Proxy::compile(file.proxy).unwrap_or_else(|e| {
            lodestar_log::log_event!(log_events::AUTH_PROXY_SETTINGS_INVALID, field = e.field);
            Proxy::default()
        });
        if proxy.trusts_gateway() {
            lodestar_log::log_event!(log_events::AUTH_PROXY_TRUSTS_GATEWAY);
        }
        let may_crawl = tokio::sync::watch::Sender::new(
            file.password.is_some() && file.first_crawl != Some(FirstCrawl::Waiting),
        );
        Ok(Auth {
            path: path.to_path_buf(),
            state: RwLock::new(State {
                password: file.password,
                key,
                proxy,
                notice: file.notice_version,
                signed_out: file.signed_out,
                first_crawl: file.first_crawl,
                replaced: None,
            }),
            save_lock: Mutex::new(()),
            setup_token: Mutex::new(token),
            disk,
            unsaved: AtomicBool::new(false),
            login: Buckets::new(BURST, REFILL_PER_SEC, LIMITER_MAX_IPS),
            key_failures: Buckets::new(KEY_FAIL_BURST, KEY_FAIL_REFILL_PER_SEC, LIMITER_MAX_IPS),
            malformed_log: Buckets::new(KEY_FAIL_BURST, KEY_FAIL_REFILL_PER_SEC, LIMITER_MAX_IPS),
            key_requests: Buckets::new(KEY_BURST, KEY_REFILL_PER_SEC, crate::keys::MAX_KEYS),
            proxy_forced_off: AtomicBool::new(false),
            secure_cookies,
            port: 0,
            notice_current: crate::legal::NOTICE_VERSION,
            answering: tokio::sync::Mutex::new(()),
            crawled_before: false,
            may_crawl,
            old_page_logged: AtomicU64::new(0),
            gate: Arc::new(Gate::new()),
        })
    }

    /// Says which port the server listens on, before it serves: a page's own
    /// value is for that port, so a changed one asks for the password again.
    pub fn on_port(mut self, port: u16) -> Auth {
        self.port = port;
        self
    }

    /// Says that this data folder has crawled before, so a password set
    /// again (`auth.json` removed) doesn't ask the first crawl's question
    /// or stop the crawl.
    pub fn crawled_before(mut self, crawled: bool) -> Auth {
        self.crawled_before = crawled;
        self
    }

    /// Stops every limiter refilling, so tests that empty a bucket don't
    /// depend on how fast the machine runs them. Tests only.
    #[doc(hidden)]
    pub fn without_refill(mut self) -> Auth {
        self.login.refill = 0.0;
        self.key_failures.refill = 0.0;
        self.malformed_log.refill = 0.0;
        self.key_requests.refill = 0.0;
        self
    }

    /// Pretends this build shows notice `version`, so a test can raise it
    /// across a restart. Tests only.
    #[doc(hidden)]
    pub fn with_notice_version(mut self, version: u32) -> Auth {
        self.notice_current = version;
        self
    }

    /// The Legal Notice version this build shows.
    pub fn notice_version(&self) -> u32 {
        self.notice_current
    }

    /// Whether the instance is set up but the admin hasn't accepted the
    /// current notice: none recorded (set up before the notice existed) or
    /// an older version. Session routes answer `409 notice_required` while
    /// it holds. An editorial change that leaves the version alone never
    /// makes it true again.
    pub fn notice_pending(&self) -> bool {
        let state = self.state.read().expect("auth lock");
        state.password.is_some() && state.notice.is_none_or(|v| v < self.notice_current)
    }

    /// Records that the signed-in admin accepted notice `version`, which
    /// must be the current one: an older one is `NoticeRequired` (the
    /// browser showed a stale copy). Accepting again is a no-op. The route
    /// checks the session; this asks for no password.
    pub fn accept_notice(&self, version: u32) -> Result<(), AuthError> {
        if version != self.notice_current {
            return Err(AuthError::NoticeRequired);
        }
        let writer = self.writer();
        let state = self.snapshot();
        if state.password.is_none() {
            return Err(AuthError::NotSetUp);
        }
        if state.notice.is_some_and(|v| v >= version) {
            return Ok(());
        }
        let next = State {
            notice: Some(version),
            ..state
        };
        self.commit(&writer, next)
    }

    /// Applies [`PROXY_AUTH_ENV`]'s value: `off` (any case) turns proxy
    /// auth off for this run without touching the saved settings. Called
    /// where [`Auth::load`] runs. Returns whether it applied.
    pub fn apply_proxy_override(&self, value: Option<&str>) -> bool {
        let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return false;
        };
        let off = v.eq_ignore_ascii_case("off");
        if off {
            self.proxy_forced_off.store(true, Ordering::Relaxed);
        } else {
            // Someone locked out typed `false` or `0`: say why nothing
            // changed rather than leave them guessing.
            lodestar_log::log_event!(log_events::AUTH_PROXY_OVERRIDE_IGNORED);
        }
        off
    }

    /// Whether [`PROXY_AUTH_ENV`] turned proxy auth off for this run.
    pub fn proxy_forced_off(&self) -> bool {
        self.proxy_forced_off.load(Ordering::Relaxed)
    }

    /// The saved trusted-proxy settings (what the screen shows; see
    /// [`Auth::proxy_forced_off`] for whether they apply).
    pub fn proxy(&self) -> ProxyConfig {
        self.state.read().expect("auth lock").proxy.config.clone()
    }

    /// Whether a trusted range holds a gateway (see [`proxy::gateways`]).
    pub fn proxy_trusts_gateway(&self) -> bool {
        self.state.read().expect("auth lock").proxy.trusts_gateway()
    }

    /// Whether `ip` is in the trusted-proxy list, whether or not proxy
    /// auth is on.
    pub fn trusts_proxy(&self, ip: IpAddr) -> bool {
        self.state.read().expect("auth lock").proxy.trusts(ip)
    }

    /// Checks, saves and applies new trusted-proxy settings, returning
    /// them in canonical form. It asks for no password: the route does
    /// ([`require_fresh_password`]), and a keep-or-revert timer restoring
    /// the previous value calls this directly.
    pub fn set_proxy(&self, config: ProxyConfig) -> Result<ProxyConfig, SetProxyError> {
        let proxy = Proxy::compile(config).map_err(SetProxyError::Invalid)?;
        let wide = proxy.config.enabled && proxy.has_wide_range();
        let gateway = proxy.trusts_gateway();
        let saved = proxy.config.clone();
        let writer = self.writer();
        let next = State {
            proxy,
            ..self.snapshot()
        };
        self.commit(&writer, next).map_err(SetProxyError::Storage)?;
        drop(writer);
        // Once it applies, and outside the lock.
        if wide {
            lodestar_log::log_event!(log_events::AUTH_PROXY_WIDE_RANGE);
        }
        if gateway {
            lodestar_log::log_event!(log_events::AUTH_PROXY_TRUSTS_GATEWAY);
        }
        Ok(saved)
    }

    /// Whether the trusted-proxy user header signs this request in (see
    /// [`proxy`]): `peer` is the TCP peer, not [`crate::ClientIp`].
    pub fn proxy_signs_in(&self, peer: IpAddr, headers: &HeaderMap) -> bool {
        self.proxy_user(peer, headers).is_some()
    }

    /// The user the trusted-proxy header signs in, when
    /// [`Auth::proxy_signs_in`] holds; `None` otherwise.
    pub fn proxy_user<'h>(&self, peer: IpAddr, headers: &'h HeaderMap) -> Option<&'h str> {
        if self.proxy_forced_off() {
            return None;
        }
        let state = self.state.read().expect("auth lock");
        state.password.as_ref()?;
        state.proxy.user(peer, headers)
    }

    /// The client's address for per-client limits: the TCP peer, or
    /// behind a trusted proxy the forwarded client (see [`proxy`]).
    pub fn client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        if self.proxy_forced_off() {
            return proxy::canonical(peer);
        }
        self.state
            .read()
            .expect("auth lock")
            .proxy
            .client_ip(peer, headers)
    }

    /// The one-time token to print at startup, while setup is pending.
    pub fn setup_token(&self) -> Option<String> {
        self.setup_token.lock().expect("token lock").clone()
    }

    pub fn needs_setup(&self) -> bool {
        self.state.read().expect("auth lock").password.is_none()
    }

    /// Reads `true` once the crawler may start: a password is saved, and
    /// the first crawl's question is answered or was never asked. The
    /// crawler's setup hold follows it (LEGAL-2). Nothing turns it back.
    pub fn watch_may_crawl(&self) -> tokio::sync::watch::Receiver<bool> {
        self.may_crawl.subscribe()
    }

    /// Whether the first crawl's question is asked and not answered.
    pub fn crawl_question_open(&self) -> bool {
        self.state.read().expect("auth lock").first_crawl == Some(FirstCrawl::Waiting)
    }

    /// Whether the answer is saved but this process still holds the crawl:
    /// it starts at the next start ([`Auth::answer_first_crawl`]).
    pub fn crawl_waits_for_restart(&self) -> bool {
        !*self.may_crawl.borrow() && !self.needs_setup() && !self.crawl_question_open()
    }

    /// What a first crawl that hasn't started waits for, as the event
    /// stream says it.
    pub fn crawl_wait(&self) -> Option<CrawlWait> {
        if self.crawl_question_open() {
            Some(CrawlWait::Answer)
        } else if self.crawl_waits_for_restart() {
            Some(CrawlWait::Restart)
        } else {
            None
        }
    }

    /// Saves the answer to the first crawl's question, then lets the
    /// crawler start: now, or with `now` false at the next start, for an
    /// interface that only a start applies. Returns whether it changed
    /// anything: an answer that isn't asked for doesn't.
    pub fn answer_first_crawl(&self, vpn: bool, now: bool) -> Result<bool, AuthError> {
        let writer = self.writer();
        let state = self.snapshot();
        if state.password.is_none() {
            return Err(AuthError::NotSetUp);
        }
        if state.first_crawl != Some(FirstCrawl::Waiting) {
            return Ok(false);
        }
        let next = State {
            first_crawl: Some(if vpn {
                FirstCrawl::Vpn
            } else {
                FirstCrawl::Direct
            }),
            ..state
        };
        self.commit(&writer, next)?;
        // Saved first: a crash can't start a crawl nobody agreed to.
        if now {
            self.may_crawl.send_replace(true);
        }
        Ok(true)
    }

    /// Claims the instance, accepting the current Legal Notice; returns a
    /// session cookie header value, and lets the crawler start. For tools
    /// and tests: `POST /setup` calls [`Auth::setup_with_notice`] with the
    /// version the browser showed, and the crawl waits for its question.
    pub fn setup(&self, ip: IpAddr, token: &str, password: &str) -> Result<String, AuthError> {
        let slot = self.hash_slot_now()?;
        let signed_in =
            self.setup_with_notice(&slot, ip, token, password, Some(self.notice_current))?;
        self.answer_first_crawl(false, true)?;
        Ok(signed_in.cookie)
    }

    /// Claims the instance with the Legal Notice version the admin
    /// accepted, which must be the current one (`NoticeRequired`
    /// otherwise, after the token check, spending an attempt like any
    /// other refusal). The version is saved in the same write as the
    /// password.
    pub fn setup_with_notice(
        &self,
        slot: &HashSlot,
        ip: IpAddr,
        token: &str,
        password: &str,
        notice: Option<u32>,
    ) -> Result<SignedIn, AuthError> {
        let result = (|| -> Result<SignedIn, AuthError> {
            let expected = self.match_setup_token(ip, token)?;
            if notice != Some(self.notice_current) {
                return Err(AuthError::NoticeRequired);
            }
            check_strength(password)?;
            // Argon2 before any lock.
            let encoded = hash_password(slot, password);
            let writer = self.writer();
            // Another setup may have claimed the instance while this one
            // hashed. Only setup spends the token, and it holds the save
            // lock, so the token can't change again before the swap.
            if self.setup_token().as_deref() != Some(expected.as_str()) {
                return Err(AuthError::SetupDone);
            }
            let state = self.snapshot();
            // A pending token implies no password; checked anyway, so a
            // future path that sets one can't let the token overwrite it.
            if state.password.is_some() {
                return Err(AuthError::SetupDone);
            }
            let next = State {
                password: Some(encoded),
                key: random::<32>(),
                signed_out: SignedOut::default(),
                notice: Some(self.notice_current),
                // In the same save as the password, so nothing crawls
                // between the two.
                first_crawl: (!self.crawled_before).then_some(FirstCrawl::Waiting),
                ..state
            };
            let key = next.key;
            self.save(&next)?;
            // Spent only once the password is saved: after a failed save
            // the instance is still unclaimed, and the token still works.
            // Spent and published together: `needs_setup` turns false
            // only once `setup_token` already reads `None`.
            let mut pending = self.setup_token.lock().expect("token lock");
            // Under the token guard: the one place `setup_token` and
            // `state` are held together, in the documented order.
            self.publish(next);
            *pending = None;
            drop(pending);
            drop(writer);
            // Saved and published. The crawler waits for its question; it
            // may start only where nothing is asked.
            if self.crawled_before {
                self.may_crawl.send_replace(true);
            }
            Ok(self.sign_in(&key, None))
        })();
        log_events::checked(ip, log_events::Check::Setup, &result);
        result
    }

    /// Checks the setup token alone, so the first-run form can say a
    /// token is wrong before it asks for a password (X-setup-token-boot).
    /// It is the same check [`Auth::setup_with_notice`] starts with: the
    /// same attempt limit (each check spends a login attempt, so it adds
    /// no guesses), the same constant-time compare, and the same answers
    /// (`BadToken`, `SetupDone`, `RateLimited`). Nothing is spent or
    /// saved, and a token that passes still has to be sent with the
    /// password. A failure is logged under its own action, `setup_token`,
    /// not as a failed setup (X-setup-token-nits); a pass is not logged,
    /// since nothing changed.
    pub fn check_setup_token(&self, ip: IpAddr, token: &str) -> Result<(), AuthError> {
        let result = self.match_setup_token(ip, token).map(drop);
        log_events::checked(ip, log_events::Check::TokenOnly, &result);
        result
    }

    /// The token check setup and [`Auth::check_setup_token`] share: once
    /// set up, answers `SetupDone` and takes nothing; before, takes an
    /// attempt from `ip`, then compares `token` (trimmed, upper-cased)
    /// with the pending one in constant time. Returns the pending token.
    fn match_setup_token(&self, ip: IpAddr, token: &str) -> Result<String, AuthError> {
        // Once set up, there's no pending token: nothing is spent.
        if self.setup_token().is_none() {
            return Err(AuthError::SetupDone);
        }
        self.allow(ip)?;
        let Some(expected) = self.setup_token() else {
            return Err(AuthError::SetupDone);
        };
        let normalized = token.trim().to_uppercase();
        if !constant_time_eq(normalized.as_bytes(), expected.as_bytes()) {
            return Err(AuthError::BadToken);
        }
        Ok(expected)
    }

    /// Checks the password; returns a session cookie header value. Takes
    /// a slot without waiting (`RateLimited` when none is free); the
    /// route waits for one with [`Auth::hash_slot`] and calls
    /// [`Auth::login_with`].
    pub fn login(&self, ip: IpAddr, password: &str) -> Result<String, AuthError> {
        let slot = self.hash_slot_now()?;
        self.login_with(&slot, ip, password, None).map(|s| s.cookie)
    }

    /// [`Auth::login`] in a slot the caller holds. `had` is the browser's
    /// `Cookie` header: signing in again keeps the session it holds while
    /// its nonce is younger than [`SESSION_TTL`], with a new expiry; then a
    /// new one starts. So does it after signing out.
    pub fn login_with(
        &self,
        slot: &HashSlot,
        ip: IpAddr,
        password: &str,
        had: Option<&str>,
    ) -> Result<SignedIn, AuthError> {
        let result = (|| -> Result<SignedIn, AuthError> {
            self.allow(ip)?;
            let (stored, key) = self.credentials();
            let Some(stored) = stored else {
                return Err(AuthError::NotSetUp);
            };
            if password.len() > MAX_PASSWORD_BYTES || !verify_password(slot, &stored, password) {
                return Err(AuthError::BadPassword);
            }
            // Signed with the key the password was checked with: if a
            // change rotated it meanwhile, this cookie is already void.
            let keep = had
                .and_then(|c| session(&key, c))
                .filter(|s| nonce_is_recent(s.nonce, now()))
                // As the list is now, not as it was before Argon2.
                .filter(|s| {
                    !self
                        .state
                        .read()
                        .expect("auth lock")
                        .signed_out
                        .holds(s.nonce)
                })
                .map(|s| s.nonce);
            Ok(self.sign_in(&key, keep))
        })();
        log_events::checked(ip, log_events::Check::SignIn, &result);
        result
    }

    /// Checks the password again for one confirmed change (§20.11): asked
    /// every time, never remembered, rate-limited like a login. Routes
    /// call [`require_fresh_password`], which also answers a missing one.
    pub fn confirm(&self, ip: IpAddr, password: &str) -> Result<(), AuthError> {
        let slot = self.hash_slot_now()?;
        self.confirm_with(&slot, ip, password)
    }

    /// [`Auth::confirm`] in a slot the caller holds.
    pub fn confirm_with(
        &self,
        slot: &HashSlot,
        ip: IpAddr,
        password: &str,
    ) -> Result<(), AuthError> {
        let result = (|| -> Result<(), AuthError> {
            self.allow(ip)?;
            let (stored, _) = self.credentials();
            let Some(stored) = stored else {
                return Err(AuthError::NotSetUp);
            };
            if password.len() > MAX_PASSWORD_BYTES || !verify_password(slot, &stored, password) {
                return Err(AuthError::BadPassword);
            }
            Ok(())
        })();
        log_events::checked(ip, log_events::Check::Confirm, &result);
        result
    }

    /// Sets a new password and ends every other session.
    pub fn change_password(&self, ip: IpAddr, old: &str, new: &str) -> Result<String, AuthError> {
        let slot = self.hash_slot_now()?;
        self.change_password_with(&slot, ip, old, new)
            .map(|s| s.cookie)
    }

    /// [`Auth::change_password`] in a slot the caller holds: one slot
    /// covers both Argon2 runs, which run one after the other.
    pub fn change_password_with(
        &self,
        slot: &HashSlot,
        ip: IpAddr,
        old: &str,
        new: &str,
    ) -> Result<SignedIn, AuthError> {
        let result = (|| -> Result<SignedIn, AuthError> {
            self.allow(ip)?;
            // Both Argon2 runs (checking the old password, hashing the
            // new one) happen before any lock.
            let (checked, _) = self.credentials();
            let ok = checked
                .as_deref()
                .is_some_and(|p| old.len() <= MAX_PASSWORD_BYTES && verify_password(slot, p, old));
            if !ok {
                return Err(AuthError::BadPassword);
            }
            check_strength(new)?;
            let encoded = hash_password(slot, new);
            let writer = self.writer();
            let state = self.snapshot();
            // `old` was checked against `checked`. If another change
            // landed since, `old` is no longer the password: of two
            // changes racing from the same password, exactly one wins.
            // Every writer holds the save lock, so a match here still
            // holds at the swap.
            if state.password != checked {
                return Err(AuthError::BadPassword);
            }
            let next = State {
                password: Some(encoded),
                key: random::<32>(),
                signed_out: SignedOut::default(),
                ..state
            };
            let key = next.key;
            self.commit(&writer, next)?;
            Ok(self.sign_in(&key, None))
        })();
        log_events::checked(ip, log_events::Check::PasswordChange, &result);
        result
    }

    /// Ends every session but the caller's: rotates the session key and
    /// returns a new session for this browser. Confirm the password first
    /// ([`require_fresh_password`]).
    pub fn rotate_sessions(&self) -> Result<SignedIn, AuthError> {
        let writer = self.writer();
        let state = self.snapshot();
        if state.password.is_none() {
            return Err(AuthError::NotSetUp);
        }
        let next = State {
            key: random::<32>(),
            signed_out: SignedOut::default(),
            ..state
        };
        let key = next.key;
        self.commit(&writer, next)?;
        Ok(self.sign_in(&key, None))
    }

    /// Ends the session a `Cookie` header carries, for every cookie signed
    /// for it: none is accepted again, also after a restart. Other
    /// sessions go on. A header without a live session is a no-op. The
    /// cookie is enough: the page's own value isn't asked for.
    ///
    /// It's in effect before it's saved. An `Err` says the save failed:
    /// the session has ended, but a restart before the next save brings it
    /// back.
    ///
    /// When the list is full ([`signed_out::MAX`]), every session ends
    /// instead: the key rotates and the list starts again.
    pub fn sign_out(&self, cookie_header: &str) -> Result<(), AuthError> {
        // Only a cookie this server signed takes the lock.
        let ours = self.with_state(|s| {
            let signed = |key| session(key, cookie_header).map(|_| ());
            signed(&s.key).or_else(|| s.replaced.as_ref().and_then(signed))
        });
        if ours.is_none() {
            return Ok(());
        }
        let writer = self.writer();
        let mut next = self.snapshot();
        let mut full = false;
        // `None`: signed out meanwhile, or the key was replaced.
        if let Some(session) = next.session(cookie_header) {
            full = !next
                .signed_out
                .add(session.nonce, session.last_ends(), now());
            if full {
                next.replaced = Some(next.key);
                next.key = random::<32>();
                next.signed_out = SignedOut::default();
            }
            self.publish(next.clone());
            self.unsaved.store(true, Relaxed);
        }
        // Signed out before, but perhaps not saved: another tab's answer
        // must not say more than is true either.
        let saved = if self.unsaved.load(Relaxed) {
            self.save(&next)
        } else {
            Ok(())
        };
        drop(writer);
        if full {
            lodestar_log::log_event!(log_events::AUTH_SIGN_OUT_LIST_FULL);
        }
        saved
    }

    /// Whether a `Cookie` header carries a valid, unexpired session
    /// cookie. Not a session yet: that needs the page's own value too
    /// ([`Auth::session_id`]).
    pub fn verify(&self, cookie_header: &str) -> bool {
        self.with_state(|s| s.session(cookie_header).map(|_| ()))
            .is_some()
    }

    /// The session's nonce, which names one sign-in for its lifetime,
    /// when the `Cookie` header carries a valid, unexpired session cookie
    /// and `page` is the page's own value for it; `None` otherwise.
    pub fn session_id<'c>(&self, cookie_header: &'c str, page: &str) -> Option<&'c str> {
        self.with_state(|s| {
            let nonce = s.session(cookie_header)?.nonce;
            let value = page_value(&s.key, self.port, nonce);
            constant_time_eq(value.as_bytes(), page.as_bytes()).then_some(nonce)
        })
    }

    /// The page's own value for the session a `Cookie` header carries, for
    /// tests that hold a cookie: [`crate::testing`].
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn page_for_tests(&self, cookie_header: &str) -> Option<String> {
        self.with_state(|s| {
            let nonce = s.session(cookie_header)?.nonce;
            Some(page_value(&s.key, self.port, nonce))
        })
    }

    /// A browser page that doesn't send [`PAGE_HEADER`] tried to sign in
    /// from `ip` at `now`: logs it, at most once a minute.
    pub(crate) fn old_page(&self, ip: IpAddr, now: u64) {
        let last = self.old_page_logged.load(Relaxed);
        // One of several at once writes it.
        if now.saturating_sub(last) >= 60
            && (self.old_page_logged)
                .compare_exchange(last, now, Relaxed, Relaxed)
                .is_ok()
        {
            lodestar_log::log_event!(
                log_events::AUTH_SIGN_IN_OLD_PAGE,
                client = lodestar_log::Client(ip)
            );
        }
    }

    /// Runs `f` with the state in effect; `None` while there's no
    /// password.
    fn with_state<T>(&self, f: impl FnOnce(&State) -> Option<T>) -> Option<T> {
        let state = self.state.read().expect("auth lock");
        state.password.as_ref()?;
        f(&state)
    }

    /// A `Set-Cookie` value that clears the session.
    pub fn logout_cookie(&self) -> String {
        format!(
            "{COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{}",
            self.secure()
        )
    }

    /// A session under `key`, with a new expiry: under the nonce `keep`,
    /// or a new one.
    fn sign_in(&self, key: &[u8; 32], keep: Option<&str>) -> SignedIn {
        let expiry = (now() + SESSION_TTL.as_secs()).to_string();
        let nonce = keep.map_or_else(|| new_nonce(now()), str::to_owned);
        let mac = sign(key, &expiry, &nonce);
        SignedIn {
            cookie: format!(
                "{COOKIE}={expiry}.{nonce}.{mac}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
                SESSION_TTL.as_secs(),
                self.secure()
            ),
            page: page_value(key, self.port, &nonce),
        }
    }

    fn secure(&self) -> &'static str {
        if self.secure_cookies { "; Secure" } else { "" }
    }

    /// Waits up to [`HASH_SLOT_WAIT`] for a password slot, in async code
    /// so no blocking thread waits; `RateLimited` if none frees up.
    pub async fn hash_slot(&self) -> Result<HashSlot, AuthError> {
        let wait = self.gate.slots.clone().acquire_owned();
        match tokio::time::timeout(HASH_SLOT_WAIT, wait).await {
            Ok(Ok(permit)) => Ok(HashSlot::new(permit, &self.gate)),
            _ => Err(AuthError::RateLimited),
        }
    }

    /// A password slot if one is free now; `RateLimited` otherwise.
    fn hash_slot_now(&self) -> Result<HashSlot, AuthError> {
        let permit = self.gate.slots.clone().try_acquire_owned();
        permit
            .map(|p| HashSlot::new(p, &self.gate))
            .map_err(|_| AuthError::RateLimited)
    }

    fn allow(&self, ip: IpAddr) -> Result<(), AuthError> {
        self.login.take(ip).map_err(|_| AuthError::RateLimited)
    }

    /// Takes the save lock, first in the lock order (see [`State`]).
    /// Every change holds it from its snapshot to its swap. It guards no
    /// data, so a panic in another change leaves nothing to distrust.
    fn writer(&self) -> MutexGuard<'_, ()> {
        #[cfg(test)]
        self.disk.hooks.at(hooks::Point::Locking);
        self.save_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The state in effect, copied out under a brief read lock.
    fn snapshot(&self) -> State {
        self.state.read().expect("auth lock").clone()
    }

    /// The stored hash and session key, copied out so Argon2 runs with no
    /// lock held.
    fn credentials(&self) -> (Option<String>, [u8; 32]) {
        let state = self.state.read().expect("auth lock");
        (state.password.clone(), state.key)
    }

    /// Saves `next`, then publishes it. The save lock (`_writer`) is held
    /// throughout; the write lock only for the swap, so readers never wait
    /// on the disk. On a storage error nothing changes: not the file, not
    /// what's in effect.
    fn commit(&self, _writer: &MutexGuard<'_, ()>, next: State) -> Result<(), AuthError> {
        self.save(&next)?;
        self.publish(next);
        Ok(())
    }

    /// Swaps in a saved state, under the write lock for just the swap.
    fn publish(&self, next: State) {
        *self.state.write().expect("auth lock") = next;
    }

    fn save(&self, state: &State) -> Result<(), AuthError> {
        #[cfg(test)]
        self.disk.hooks.at(hooks::Point::Saving);
        let file = AuthFile {
            password: state.password.clone(),
            session_key: hex(&state.key),
            proxy: state.proxy.config.clone(),
            notice_version: state.notice,
            signed_out: state.signed_out.clone(),
            first_crawl: state.first_crawl,
        };
        write_private(&self.path, &file, &self.disk)
            .map_err(|e| AuthError::Storage(format!("saving auth: {e}")))?;
        // Every save starts from what's in effect, sign-outs included.
        self.unsaved.store(false, Relaxed);
        Ok(())
    }
}

/// Why [`Auth::set_proxy`] refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetProxyError {
    Invalid(ProxyError),
    Storage(AuthError),
}

/// The fresh-password check (§20.11) every confirming route calls:
/// changes that weaken filtering, and the Security screen's password,
/// auth-mode, proxy, key and sign-out-others changes (§10.10.7).
///
/// - no password (`None` or empty): `428 confirm_required`, `field:
///   "password"`, and no attempt is spent;
/// - a wrong one: `401 bad_password`, `field: "password"`;
/// - too many attempts from `ip`: `429 rate_limited` (the login bucket);
/// - not set up: `409 not_set_up`.
///
/// Nothing is remembered between calls, and the password is never
/// logged. It runs Argon2: call it on the blocking pool, or use
/// [`confirm_fresh_password`] from async code. It takes a password slot
/// only if one is free now (`429 rate_limited` otherwise) and never waits
/// for one: routes use [`confirm_fresh_password`], which does. Proxy-header
/// auth doesn't skip it.
pub fn require_fresh_password(auth: &Auth, ip: IpAddr, password: Option<&str>) -> ApiResult<()> {
    match password {
        None | Some("") => Err(confirm_required()),
        Some(p) => auth.confirm(ip, p).map_err(|e| auth_error(e, "password")),
    }
}

/// [`require_fresh_password`] on the blocking pool.
pub async fn confirm_fresh_password(
    auth: &Arc<Auth>,
    ip: IpAddr,
    password: Option<String>,
) -> ApiResult<()> {
    // Answer a missing password without a trip to the pool.
    if password.as_deref().is_none_or(str::is_empty) {
        return Err(confirm_required());
    }
    let slot = auth
        .hash_slot()
        .await
        .map_err(|e| auth_error(e, "password"))?;
    let auth = auth.clone();
    tokio::task::spawn_blocking(move || {
        let password = password.as_deref().unwrap_or_default();
        auth.confirm_with(&slot, ip, password)
            .map_err(|e| auth_error(e, "password"))
    })
    .await
    .map_err(internal)?
}

/// The 428 a confirming route answers until the password comes along.
pub fn confirm_required() -> ApiError {
    ApiError::new(
        StatusCode::PRECONDITION_REQUIRED,
        "confirm_required",
        "Confirm this change with your password.",
    )
    .field("password")
}

fn check_strength(password: &str) -> Result<(), AuthError> {
    if password.chars().count() < MIN_PASSWORD_CHARS || password.len() > MAX_PASSWORD_BYTES {
        return Err(AuthError::WeakPassword);
    }
    Ok(())
}

fn argon2(m: u32, t: u32, p: u32) -> Option<Argon2<'static>> {
    Some(Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(m, t, p, Some(32)).ok()?,
    ))
}

fn hash_password(slot: &HashSlot, password: &str) -> String {
    let (m, t, p) = (
        Params::DEFAULT_M_COST,
        Params::DEFAULT_T_COST,
        Params::DEFAULT_P_COST,
    );
    let salt = random::<16>();
    let mut out = [0u8; 32];
    slot.run(|| {
        argon2(m, t, p)
            .expect("default parameters are valid")
            .hash_password_into(password.as_bytes(), &salt, &mut out)
            .expect("valid lengths");
    });
    format!(
        "argon2id$v=19$m={m},t={t},p={p}${}${}",
        hex(&salt),
        hex(&out)
    )
}

fn verify_password(slot: &HashSlot, encoded: &str, password: &str) -> bool {
    let parts: Vec<&str> = encoded.split('$').collect();
    let [alg, "v=19", params, salt, hash] = parts.as_slice() else {
        return false;
    };
    if *alg != "argon2id" {
        return false;
    }
    let mut m = None;
    let mut t = None;
    let mut p = None;
    for kv in params.split(',') {
        match kv.split_once('=') {
            Some(("m", v)) => m = v.parse().ok(),
            Some(("t", v)) => t = v.parse().ok(),
            Some(("p", v)) => p = v.parse().ok(),
            _ => return false,
        }
    }
    let (Some(m), Some(t), Some(p), Some(salt), Some(hash)) = (m, t, p, unhex(salt), unhex(hash))
    else {
        return false;
    };
    let Some(a) = argon2(m, t, p) else {
        return false;
    };
    let mut out = vec![0u8; hash.len().clamp(16, 64)];
    if hash.len() != out.len()
        || slot
            .run(|| a.hash_password_into(password.as_bytes(), &salt, &mut out))
            .is_err()
    {
        return false;
    }
    constant_time_eq(&out, &hash)
}

fn sign(key: &[u8; 32], expiry: &str, nonce: &str) -> String {
    labelled(key, "lodestar-session-v1", &[expiry, nonce])
}

/// The page's own value for the session `nonce` names, on the server's
/// `port`. Its label is its own, so it's never a cookie's signature or a
/// ticket's.
fn page_value(key: &[u8; 32], port: u16, nonce: &str) -> String {
    labelled(key, "lodestar-page-v3", &[&port.to_string(), nonce])
}

/// HMAC-SHA256 of `label` and `parts`, joined by `|`, in hex. No part but
/// the last may hold a `|`.
fn labelled(key: &[u8; 32], label: &str, parts: &[&str]) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    mac.update(label.as_bytes());
    for part in parts {
        mac.update(b"|");
        mac.update(part.as_bytes());
    }
    hex(&mac.finalize().into_bytes())
}

/// A session nonce: when it was made (Unix seconds, hex) and 128 random
/// bits. It has no dot, so a session keeps working after a rollback.
fn new_nonce(now: u64) -> String {
    format!("{now:x}-{}", hex(&random::<16>()))
}

/// When a nonce says it was made (Unix seconds). One from an older version
/// says nothing.
fn made(nonce: &str) -> Option<u64> {
    let (made, _) = nonce.split_once('-')?;
    u64::from_str_radix(made, 16).ok()
}

/// Whether a nonce says it was made less than [`SESSION_TTL`] ago. One
/// from the future isn't believed.
fn nonce_is_recent(nonce: &str, now: u64) -> bool {
    made(nonce)
        .and_then(|made| now.checked_sub(made))
        .is_some_and(|age| age < SESSION_TTL.as_secs())
}

/// What a signed, unexpired cookie says.
struct Session<'c> {
    nonce: &'c str,
    expiry: u64,
}

impl Session<'_> {
    /// When the last cookie under this nonce expires (Unix seconds): it can
    /// be renewed for [`SESSION_TTL`], and the last one lasts that long
    /// again. A nonce that doesn't say when it was made is never renewed.
    fn last_ends(&self) -> u64 {
        made(self.nonce).map_or(self.expiry, |made| {
            made.saturating_add(2 * SESSION_TTL.as_secs())
                .max(self.expiry)
        })
    }
}

/// The cookie `Cookie` carries, if `key` signed it and it's unexpired. It
/// may have signed out: [`State::session`] asks that too.
fn session<'c>(key: &[u8; 32], cookie_header: &'c str) -> Option<Session<'c>> {
    let mut it = cookie_value(cookie_header, COOKIE)?.split('.');
    let (Some(expiry), Some(nonce), Some(mac), None) = (it.next(), it.next(), it.next(), it.next())
    else {
        return None;
    };
    let ends = expiry.parse::<u64>().ok()?;
    if ends <= now() {
        return None;
    }
    constant_time_eq(sign(key, expiry, nonce).as_bytes(), mac.as_bytes()).then_some(Session {
        nonce,
        expiry: ends,
    })
}

/// The value of cookie `name` in a `Cookie` header.
pub fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then_some(v)
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn random<const N: usize>() -> [u8; N] {
    rand::rng().random()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.len() > 256 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn unhex32(s: &str) -> Option<[u8; 32]> {
    unhex(s)?.try_into().ok()
}

/// Writes `file` readable by the owner only, atomically: `path` is
/// either left as it was or replaced whole. A failed write doesn't leave
/// the half-written secrets behind in the temporary file.
fn write_private(path: &Path, file: &AuthFile, disk: &Disk) -> io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    let result = write_and_rename(&tmp, path, file, disk);
    if result.is_err() {
        // Best effort: the error that matters is the one returned.
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn write_and_rename(tmp: &Path, path: &Path, file: &AuthFile, disk: &Disk) -> io::Result<()> {
    let text = serde_json::to_string_pretty(file).map_err(io::Error::other)?;
    {
        // A leftover temporary file would keep its own permissions, and a
        // symlink there would be followed: start from nothing.
        match std::fs::remove_file(tmp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        let mut f = opts.open(tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(tmp, path)?;
    // Make the rename itself durable, so a power cut can't bring back the
    // old file. Best effort: the new file is already in place, and an
    // error here mustn't make the caller keep the old state in memory.
    if let Some(dir) = path.parent() {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        disk.sync_dir(dir);
    }
    Ok(())
}

/// What a save needs besides the path: whether the directory-fsync
/// warning was logged and, in unit tests, the seams that hold a save or
/// fail its directory fsync ([`hooks`]).
#[derive(Debug, Default)]
struct Disk {
    dir_sync_warned: AtomicBool,
    #[cfg(test)]
    hooks: hooks::Hooks,
}

impl Disk {
    /// Flushes `dir`, best effort. A failure is logged once per instance
    /// (one per run in production): it
    /// would repeat on every save, and the save itself succeeded.
    fn sync_dir(&self, dir: &Path) {
        if self.dir_sync(dir).is_err() && !self.dir_sync_warned.swap(true, Ordering::Relaxed) {
            lodestar_log::log_event!(log_events::AUTH_DIR_SYNC_FAILED);
            #[cfg(test)]
            self.hooks.dir_sync_warnings.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    fn dir_sync(&self, dir: &Path) -> io::Result<()> {
        if self.hooks.fail_dir_sync.load(Ordering::Relaxed) {
            return Err(io::Error::other("failed by the test"));
        }
        sync_dir(dir)
    }

    #[cfg(not(test))]
    fn dir_sync(&self, dir: &Path) -> io::Result<()> {
        sync_dir(dir)
    }
}

/// Makes a rename in `dir` durable (Unix). Windows has no directory
/// fsync through the standard library.
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir).and_then(|d| d.sync_all())
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    fn fresh() -> (tempfile::TempDir, Auth) {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::load(&dir.path().join("auth.json"), false).unwrap();
        (dir, auth)
    }

    fn header(set_cookie: &str) -> String {
        set_cookie.split(';').next().unwrap().to_string()
    }

    #[test]
    fn a_finished_setup_leaves_sign_in_attempts() {
        let (_dir, auth) = fresh();
        let auth = auth.without_refill();
        let token = auth.setup_token().unwrap();
        auth.setup(IP, &token, "correct horse battery").unwrap();
        for _ in 0..20 {
            assert_eq!(
                auth.check_setup_token(IP, "0000-0000-0000-0000"),
                Err(AuthError::SetupDone)
            );
            assert_eq!(
                auth.setup(IP, &token, "another password"),
                Err(AuthError::SetupDone)
            );
        }
        // Only setup itself took one of the five: three misses, then the
        // password.
        for _ in 0..3 {
            assert_eq!(
                auth.login(IP, "nope nope nope"),
                Err(AuthError::BadPassword)
            );
        }
        assert!(auth.login(IP, "correct horse battery").is_ok());
    }

    #[test]
    fn setup_then_login_and_sessions() {
        let (dir, auth) = fresh();
        assert!(auth.needs_setup());
        let token = auth.setup_token().unwrap();
        assert_eq!(token.len(), 19);
        assert_eq!(
            auth.setup(IP, "WRONG", "long enough pw"),
            Err(AuthError::BadToken)
        );
        assert_eq!(
            auth.setup(IP, &token, "short"),
            Err(AuthError::WeakPassword)
        );
        let cookie = auth
            .setup(IP, &token.to_lowercase(), "correct horse battery")
            .unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        assert!(auth.verify(&header(&cookie)));
        assert!(!auth.needs_setup() && auth.setup_token().is_none());
        assert_eq!(
            auth.setup(IP, &token, "another password"),
            Err(AuthError::SetupDone)
        );

        // Survives a restart; the session key does too.
        let auth = Auth::load(&dir.path().join("auth.json"), true).unwrap();
        assert!(auth.setup_token().is_none());
        assert!(auth.verify(&header(&cookie)));
        assert_eq!(
            auth.login(IP, "nope nope nope"),
            Err(AuthError::BadPassword)
        );
        let again = auth.login(IP, "correct horse battery").unwrap();
        assert!(again.ends_with("; Secure"));
        assert!(auth.verify(&format!("other=1; {}", header(&again))));
    }

    /// The Legal Notice at setup: a missing or stale version is refused
    /// after the token check (and spends an attempt, like any refusal);
    /// the current one is saved with the password and survives a restart.
    #[test]
    fn setup_needs_the_current_notice_and_saves_it() {
        let (dir, auth) = fresh();
        let path = dir.path().join("auth.json");
        let token = auth.setup_token().unwrap();
        let v = crate::legal::NOTICE_VERSION;
        for notice in [None, Some(v - 1), Some(v + 1)] {
            assert_eq!(
                auth.setup_with_notice(
                    &auth.hash_slot_now().unwrap(),
                    IP,
                    &token,
                    "correct horse battery",
                    notice
                ),
                Err(AuthError::NoticeRequired),
                "{notice:?}"
            );
        }
        assert_eq!(
            auth.setup_with_notice(
                &auth.hash_slot_now().unwrap(),
                IP,
                "WRONG",
                "correct horse battery",
                None
            ),
            Err(AuthError::BadToken),
            "the token is checked first"
        );
        assert!(auth.needs_setup(), "a refusal claims nothing");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("notice"));
        auth.setup_with_notice(
            &auth.hash_slot_now().unwrap(),
            IP,
            &token,
            "correct horse battery",
            Some(v),
        )
        .unwrap();
        assert!(!auth.notice_pending());
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file["notice_version"], v);
        let auth = Auth::load(&path, false).unwrap();
        assert!(!auth.notice_pending(), "accepted for good");
    }

    #[test]
    fn the_crawl_waits_for_the_password_then_for_the_answer() {
        // LEGAL-2's hold follows this signal.
        let (dir, auth) = fresh();
        let path = dir.path().join("auth.json");
        let may_crawl = auth.watch_may_crawl();
        assert!(!*may_crawl.borrow(), "no password: not set up");
        let token = auth.setup_token().unwrap();
        let v = crate::legal::NOTICE_VERSION;
        for refused in [
            auth.setup_with_notice(
                &auth.hash_slot_now().unwrap(),
                IP,
                "WRONG",
                "correct horse battery",
                Some(v),
            ),
            auth.setup_with_notice(
                &auth.hash_slot_now().unwrap(),
                IP,
                &token,
                "correct horse battery",
                Some(v - 1),
            ),
            auth.setup_with_notice(&auth.hash_slot_now().unwrap(), IP, &token, "short", Some(v)),
        ] {
            assert!(refused.is_err());
            assert!(!*may_crawl.borrow(), "a refused setup releases nothing");
        }
        assert!(!may_crawl.has_changed().unwrap());
        auth.setup_with_notice(
            &auth.hash_slot_now().unwrap(),
            IP,
            &token,
            "correct horse battery",
            Some(v),
        )
        .unwrap();
        // Set up, and the question is open: across a restart too.
        assert!(!*may_crawl.borrow() && auth.crawl_question_open());
        assert!(!may_crawl.has_changed().unwrap());
        let auth = Auth::load(&path, false).unwrap();
        let may_crawl = auth.watch_may_crawl();
        assert!(!*may_crawl.borrow() && auth.crawl_question_open());
        assert!(!auth.crawl_waits_for_restart());
        assert_eq!(auth.crawl_wait(), Some(CrawlWait::Answer));

        assert!(auth.answer_first_crawl(false, true).unwrap());
        assert!(*may_crawl.borrow() && !auth.crawl_question_open());
        assert_eq!(auth.crawl_wait(), None);
        assert!(may_crawl.has_changed().unwrap(), "watchers are woken");
        // Asked once: another answer changes nothing.
        assert!(!auth.answer_first_crawl(true, true).unwrap());
        assert_eq!(on_disk(&path)["first_crawl"], "direct");
        assert!(*Auth::load(&path, false).unwrap().watch_may_crawl().borrow());

        // An install from before the question (0.6.1), and an answer only a
        // newer version knows: neither is asked, both crawl.
        for value in [None, Some("later")] {
            let mut file = on_disk(&path);
            match value {
                None => {
                    file.as_object_mut().unwrap().remove("first_crawl");
                }
                Some(v) => file["first_crawl"] = v.into(),
            }
            std::fs::write(&path, file.to_string()).unwrap();
            let auth = Auth::load(&path, false).unwrap();
            assert!(!auth.crawl_question_open(), "{value:?}");
            assert!(*auth.watch_may_crawl().borrow(), "{value:?}");
        }
    }

    fn on_disk(path: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// An answer that needs a start holds this process, and the next one
    /// crawls.
    #[test]
    fn an_answer_for_the_next_start_holds_this_one() {
        let (dir, auth) = fresh();
        let path = dir.path().join("auth.json");
        assert_eq!(
            auth.answer_first_crawl(true, true),
            Err(AuthError::NotSetUp)
        );
        let token = auth.setup_token().unwrap();
        let slot = auth.hash_slot_now().unwrap();
        let v = Some(crate::legal::NOTICE_VERSION);
        auth.setup_with_notice(&slot, IP, &token, "correct horse battery", v)
            .unwrap();
        assert!(auth.answer_first_crawl(true, false).unwrap());
        assert!(!*auth.watch_may_crawl().borrow());
        assert!(!auth.crawl_question_open() && auth.crawl_waits_for_restart());
        assert_eq!(auth.crawl_wait(), Some(CrawlWait::Restart));
        assert_eq!(on_disk(&path)["first_crawl"], "vpn");
        let auth = Auth::load(&path, false).unwrap();
        assert!(*auth.watch_may_crawl().borrow() && !auth.crawl_waits_for_restart());
    }

    /// The password reset (`auth.json` removed) on an install that has
    /// crawled: the crawl waits for the new password, not for an answer.
    #[test]
    fn a_password_set_again_on_a_crawled_folder_asks_nothing() {
        let (_dir, auth) = fresh();
        let auth = auth.crawled_before(true);
        let may_crawl = auth.watch_may_crawl();
        assert!(!*may_crawl.borrow());
        let token = auth.setup_token().unwrap();
        let slot = auth.hash_slot_now().unwrap();
        let v = Some(crate::legal::NOTICE_VERSION);
        auth.setup_with_notice(&slot, IP, &token, "correct horse battery", v)
            .unwrap();
        assert!(*may_crawl.borrow() && !auth.crawl_question_open());
    }

    /// An instance set up before the notice existed (rc.1 to rc.3: no
    /// `notice_version`) shows it once, and accepting records it; another
    /// change to `auth.json` keeps it.
    #[test]
    fn an_older_install_accepts_the_notice_once() {
        let (dir, auth) = fresh();
        let path = dir.path().join("auth.json");
        let token = auth.setup_token().unwrap();
        auth.setup(IP, &token, "correct horse battery").unwrap();
        let mut file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        file.as_object_mut().unwrap().remove("notice_version");
        std::fs::write(&path, file.to_string()).unwrap();

        let auth = Auth::load(&path, false).unwrap();
        assert!(auth.notice_pending());
        let v = crate::legal::NOTICE_VERSION;
        assert_eq!(auth.accept_notice(v - 1), Err(AuthError::NoticeRequired));
        assert!(auth.notice_pending(), "a stale copy accepts nothing");
        auth.accept_notice(v).unwrap();
        assert!(!auth.notice_pending());
        auth.accept_notice(v).unwrap();
        auth.change_password(IP, "correct horse battery", "a different password")
            .unwrap();
        let auth = Auth::load(&path, false).unwrap();
        assert!(!auth.notice_pending(), "kept across a change and a restart");
    }

    /// A v0.5.1 install accepted notice 3 (R-rc5-notice), a v0.5.2 one
    /// notice 4 and a later development build notice 5 (owner §2.55), each
    /// stored as `notice_version`; v0.6.0 and v0.6.1 stored 6. This build's
    /// notice is 7: it shows once at sign-in, accepting it records 7 in the
    /// same field, and it stays accepted across a restart.
    #[test]
    fn an_earlier_install_sees_version_7_once() {
        assert_eq!(crate::legal::NOTICE_VERSION, 7);
        for earlier in [3, 4, 5, 6] {
            let (dir, auth) = fresh();
            let path = dir.path().join("auth.json");
            let token = auth.setup_token().unwrap();
            auth.setup(IP, &token, "correct horse battery").unwrap();
            let mut file: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            file["notice_version"] = serde_json::json!(earlier);
            std::fs::write(&path, file.to_string()).unwrap();

            let auth = Auth::load(&path, false).unwrap();
            assert!(auth.notice_pending(), "version {earlier} accepted, 7 shown");
            assert_eq!(auth.accept_notice(earlier), Err(AuthError::NoticeRequired));
            auth.accept_notice(7).unwrap();
            assert!(!auth.notice_pending());
            let file: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(file["notice_version"], 7, "the same field, raised");
            let auth = Auth::load(&path, false).unwrap();
            assert!(!auth.notice_pending(), "shown once, not again");
        }
    }

    /// Raising the version shows the notice again; restarting on the same
    /// version (an editorial change to the text) doesn't.
    #[test]
    fn a_version_bump_shows_the_notice_again_and_an_edit_doesnt() {
        let (dir, auth) = fresh();
        let path = dir.path().join("auth.json");
        let token = auth.setup_token().unwrap();
        auth.setup(IP, &token, "correct horse battery").unwrap();
        let v = crate::legal::NOTICE_VERSION;

        let same = Auth::load(&path, false).unwrap().with_notice_version(v);
        assert!(!same.notice_pending(), "same version: not shown again");

        let raised = Auth::load(&path, false).unwrap().with_notice_version(v + 1);
        assert!(raised.notice_pending());
        assert_eq!(raised.accept_notice(v), Err(AuthError::NoticeRequired));
        raised.accept_notice(v + 1).unwrap();
        assert!(!raised.notice_pending());
        let again = Auth::load(&path, false).unwrap().with_notice_version(v + 1);
        assert!(!again.notice_pending());
    }

    /// Nothing to accept before setup, and nothing pending either.
    #[test]
    fn the_notice_waits_for_setup() {
        let (_dir, auth) = fresh();
        assert!(!auth.notice_pending());
        assert_eq!(
            auth.accept_notice(crate::legal::NOTICE_VERSION),
            Err(AuthError::NotSetUp)
        );
    }

    #[test]
    fn forged_expired_and_rotated_sessions_fail() {
        let (_dir, auth) = fresh();
        let token = auth.setup_token().unwrap();
        let cookie = header(&auth.setup(IP, &token, "correct horse battery").unwrap());
        let value = cookie_value(&cookie, COOKIE).unwrap();
        let (expiry, rest) = value.split_once('.').unwrap();
        let later = format!("{COOKIE}={}.{rest}", expiry.parse::<u64>().unwrap() + 1);
        assert!(!auth.verify(&later), "changed expiry breaks the MAC");
        let past = format!("{COOKIE}=1.{}", rest);
        assert!(!auth.verify(&past));
        assert!(!auth.verify("lodestar_session=garbage"));
        assert!(!auth.verify(""));
        // The session id is the nonce, and only a verified cookie has one.
        let nonce = rest.split('.').next().unwrap();
        let page = auth.page_for_tests(&cookie).unwrap();
        assert_eq!(auth.session_id(&cookie, &page), Some(nonce));
        for bad in [
            later.as_str(),
            past.as_str(),
            "lodestar_session=garbage",
            "",
        ] {
            assert_eq!(auth.session_id(bad, &page), None, "{bad}");
        }
        let new = auth
            .change_password(IP, "correct horse battery", "a different password")
            .unwrap();
        assert!(!auth.verify(&cookie), "rotated key ends old sessions");
        assert_eq!(auth.session_id(&cookie, &page), None);
        assert!(auth.verify(&header(&new)));
    }

    #[test]
    fn login_attempts_are_rate_limited() {
        let (_dir, mut auth) = fresh();
        auth.login.refill = 0.0;
        let token = auth.setup_token().unwrap();
        auth.setup(IP, &token, "correct horse battery").unwrap();
        // Setup used one attempt; four more fail on the password...
        for _ in 0..4 {
            assert_eq!(
                auth.login(IP, "bad bad bad bad"),
                Err(AuthError::BadPassword)
            );
        }
        // ...then the bucket is empty, even for the right password.
        assert_eq!(
            auth.login(IP, "correct horse battery"),
            Err(AuthError::RateLimited)
        );
        let other: IpAddr = "10.0.0.9".parse().unwrap();
        assert!(auth.login(other, "correct horse battery").is_ok());
    }

    /// The Continue check answers as setup's own token check does and
    /// shares its attempts: checks and setups draw on one bucket, so the
    /// check adds no guesses. It spends nothing and saves nothing.
    #[test]
    fn the_token_check_shares_setups_attempts_and_answers() {
        let (dir, mut auth) = fresh();
        auth.login.refill = 0.0;
        let file = dir.path().join("auth.json");
        let before = std::fs::read(&file).ok();
        let token = auth.setup_token().unwrap();
        assert_eq!(
            auth.check_setup_token(IP, "0000-0000-0000-0000"),
            Err(AuthError::BadToken)
        );
        // Trimmed and any case, as setup takes it.
        let pasted = format!("  {}\n", token.to_lowercase());
        assert_eq!(auth.check_setup_token(IP, &pasted), Ok(()));
        // A pass claims nothing: the token is still pending, nothing saved.
        assert!(auth.needs_setup());
        assert_eq!(auth.setup_token().as_deref(), Some(token.as_str()));
        assert_eq!(std::fs::read(&file).ok(), before);
        // Two checks and two setups spend the burst of five...
        let wrong = "0000-0000-0000-0000";
        assert_eq!(
            auth.setup(IP, wrong, "correct horse battery"),
            Err(AuthError::BadToken)
        );
        assert_eq!(auth.check_setup_token(IP, &token), Ok(()));
        assert_eq!(
            auth.setup(IP, wrong, "correct horse battery"),
            Err(AuthError::BadToken)
        );
        // ...so neither the check nor setup gets another, even with the
        // right token.
        assert_eq!(
            auth.check_setup_token(IP, &token),
            Err(AuthError::RateLimited)
        );
        assert_eq!(
            auth.setup(IP, &token, "correct horse battery"),
            Err(AuthError::RateLimited)
        );
        // And the other way round: setups spend what the check would use.
        let other: IpAddr = "10.0.0.9".parse().unwrap();
        for _ in 0..5 {
            assert_eq!(
                auth.setup(other, wrong, "correct horse battery"),
                Err(AuthError::BadToken)
            );
        }
        assert_eq!(
            auth.check_setup_token(other, &token),
            Err(AuthError::RateLimited)
        );
        // Once claimed, the check says so, as setup does.
        let third: IpAddr = "10.0.0.10".parse().unwrap();
        auth.setup(third, &token, "correct horse battery").unwrap();
        assert_eq!(
            auth.check_setup_token(third, &token),
            Err(AuthError::SetupDone)
        );
    }

    /// The Continue check logs under its own action, `setup_token`, never
    /// as a failed setup, and never with the token; a pass logs nothing
    /// (X-setup-token-nits).
    #[test]
    fn the_token_check_logs_its_own_action() {
        log_events::capture::install();
        let (_dir, mut auth) = fresh();
        auth.login.refill = 0.0;
        let token = auth.setup_token().unwrap();
        let ip: IpAddr = "198.51.100.77".parse().unwrap();
        let wrong = "0000-0000-0000-0000";
        assert_eq!(auth.check_setup_token(ip, wrong), Err(AuthError::BadToken));
        assert_eq!(auth.check_setup_token(ip, &token), Ok(()));
        for _ in 0..3 {
            let _ = auth.check_setup_token(ip, wrong);
        }
        assert_eq!(
            auth.check_setup_token(ip, &token),
            Err(AuthError::RateLimited)
        );
        let lines = log_events::capture::lines("client=198.51.100.77 ");
        let failed = "auth.sign_in_failed A password check failed client=198.51.100.77 action=setup_token reason=bad_token";
        let limited = "auth.rate_limited Too many attempts from one address; it has to wait client=198.51.100.77 limit=password";
        assert_eq!(lines, [failed, failed, failed, failed, limited]);
        for line in &lines {
            assert!(!line.contains(&token) && !line.contains(wrong), "{line}");
            assert!(!line.contains("action=setup "), "{line}");
        }
    }

    /// A claimed instance, shared, with the password `correct horse battery`.
    fn claimed() -> (tempfile::TempDir, Arc<Auth>) {
        let (dir, auth) = fresh();
        let token = auth.setup_token().unwrap();
        auth.setup(IP, &token, "correct horse battery").unwrap();
        (dir, Arc::new(auth))
    }

    /// The `n`th of many distinct client addresses.
    fn client(n: u8) -> IpAddr {
        IpAddr::from([198, 51, 100, n])
    }

    /// Many sign-ins at once, each from its own address: no more than
    /// [`HASH_SLOTS`] password checks ever run together, and each one
    /// either signs in or is told to wait.
    #[tokio::test]
    async fn concurrent_sign_ins_stay_within_the_slots() {
        let (_dir, auth) = claimed();
        let tasks: Vec<_> = (1..=24)
            .map(|n| {
                let auth = auth.clone();
                tokio::spawn(async move {
                    let slot = auth.hash_slot().await?;
                    tokio::task::spawn_blocking(move || {
                        auth.login_with(&slot, client(n), "correct horse battery", None)
                    })
                    .await
                    .expect("joined")
                })
            })
            .collect();
        let mut signed_in = 0;
        for task in tasks {
            match task.await.unwrap() {
                Ok(_) => signed_in += 1,
                Err(e) => assert_eq!(e, AuthError::RateLimited),
            }
        }
        let peak = auth.gate.peak.load(Ordering::SeqCst);
        assert!(signed_in >= 1, "nobody signed in");
        assert!((1..=HASH_SLOTS).contains(&peak), "{peak} ran at once");
        assert_eq!(auth.gate.running.load(Ordering::SeqCst), 0);
    }

    /// With every slot taken, a sign-in, a confirmation and a password
    /// change are each refused within the wait and spend no attempt; once
    /// a slot frees up, they go through.
    #[tokio::test(start_paused = true)]
    async fn password_work_waits_briefly_for_a_free_slot() {
        let (_dir, auth) = claimed();
        let who = client(200);
        let mut held = Vec::new();
        for _ in 0..HASH_SLOTS {
            held.push(auth.hash_slot().await.unwrap());
        }
        let started = tokio::time::Instant::now();
        assert_eq!(auth.hash_slot().await.unwrap_err(), AuthError::RateLimited);
        assert!(started.elapsed() <= HASH_SLOT_WAIT + Duration::from_millis(100));
        let refused = confirm_fresh_password(&auth, who, Some("correct horse battery".into()))
            .await
            .unwrap_err();
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            auth.login(who, "correct horse battery"),
            Err(AuthError::RateLimited)
        );
        assert_eq!(
            auth.change_password(who, "correct horse battery", "another long password"),
            Err(AuthError::RateLimited)
        );
        assert_eq!(
            auth.confirm(who, "correct horse battery"),
            Err(AuthError::RateLimited)
        );

        held.pop();
        // A burst's worth of attempts remains: none were spent.
        for _ in 0..BURST as usize {
            assert!(auth.confirm(who, "correct horse battery").is_ok());
        }
        drop(held);
        let waiting = {
            let auth = auth.clone();
            tokio::spawn(async move { auth.hash_slot().await.map(drop) })
        };
        assert_eq!(waiting.await.unwrap(), Ok(()));
    }

    #[test]
    fn stored_hashes_verify_and_tampering_fails() {
        let (_dir, auth) = fresh();
        let slot = auth.hash_slot_now().unwrap();
        let h = hash_password(&slot, "correct horse battery");
        assert!(verify_password(&slot, &h, "correct horse battery"));
        assert!(!verify_password(&slot, &h, "correct horse batterY"));
        assert!(!verify_password(
            &slot,
            &h.replace("argon2id", "argon2i"),
            "correct horse battery"
        ));
        assert!(!verify_password(&slot, "garbage", "x"));
        assert!(!verify_password(
            &slot,
            "argon2id$v=19$m=8,t=1,p=1$00$00",
            "x"
        ));
    }

    #[test]
    fn older_files_load_and_a_bad_proxy_section_loads_as_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let key = "ab".repeat(32);
        std::fs::write(
            &path,
            format!(r#"{{"password":null,"session_key":"{key}"}}"#),
        )
        .unwrap();
        let auth = Auth::load(&path, false).unwrap();
        assert_eq!(auth.proxy(), ProxyConfig::default());
        // Saving without a proxy change keeps the file as it was shaped.
        let token = auth.setup_token().unwrap();
        auth.setup(IP, &token, "correct horse battery").unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("proxy"));

        let text = std::fs::read_to_string(&path).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
        v["proxy"] = serde_json::json!({ "enabled": true, "trusted": ["0.0.0.0/0"] });
        std::fs::write(&path, v.to_string()).unwrap();
        let auth = Auth::load(&path, false).unwrap();
        assert!(!auth.proxy().enabled, "refused on load: off");
        assert!(auth.login(IP, "correct horse battery").is_ok());
    }

    /// The proxy settings' warnings: a section that loads as off, an
    /// override that isn't `off`, a wide range once it's saved, and a
    /// gateway once it's saved or loaded. Each
    /// event fires only here, so its counter says it was logged.
    #[test]
    fn proxy_warnings_are_logged() {
        use log_events::{
            AUTH_PROXY_OVERRIDE_IGNORED, AUTH_PROXY_SETTINGS_INVALID, AUTH_PROXY_TRUSTS_GATEWAY,
            AUTH_PROXY_WIDE_RANGE,
        };
        let count = |e: &lodestar_log::Event| e.count();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let key = "ab".repeat(32);
        std::fs::write(
            &path,
            format!(
                r#"{{"password":null,"session_key":"{key}","proxy":{{"enabled":true,"trusted":["0.0.0.0/0"]}}}}"#
            ),
        )
        .unwrap();
        let before = count(&AUTH_PROXY_SETTINGS_INVALID::EVENT);
        let auth = Auth::load(&path, false).unwrap();
        assert!(count(&AUTH_PROXY_SETTINGS_INVALID::EVENT) > before);

        let before = count(&AUTH_PROXY_OVERRIDE_IGNORED::EVENT);
        assert!(!auth.apply_proxy_override(Some("false")));
        assert!(count(&AUTH_PROXY_OVERRIDE_IGNORED::EVENT) > before);
        let before = count(&AUTH_PROXY_OVERRIDE_IGNORED::EVENT);
        assert!(auth.apply_proxy_override(Some("OFF")));
        assert_eq!(count(&AUTH_PROXY_OVERRIDE_IGNORED::EVENT), before);

        let before = count(&AUTH_PROXY_WIDE_RANGE::EVENT);
        auth.set_proxy(ProxyConfig {
            enabled: true,
            trusted: vec!["10.0.0.0/8".into()],
            ..ProxyConfig::default()
        })
        .unwrap();
        assert!(count(&AUTH_PROXY_WIDE_RANGE::EVENT) > before);

        let before = count(&AUTH_PROXY_TRUSTS_GATEWAY::EVENT);
        auth.set_proxy(ProxyConfig {
            trusted: vec!["172.17.0.1".into()],
            ..ProxyConfig::default()
        })
        .unwrap();
        assert!(count(&AUTH_PROXY_TRUSTS_GATEWAY::EVENT) > before);
        let before = count(&AUTH_PROXY_TRUSTS_GATEWAY::EVENT);
        drop(auth);
        let _auth = Auth::load(&path, false).unwrap();
        assert!(
            count(&AUTH_PROXY_TRUSTS_GATEWAY::EVENT) > before,
            "and at load"
        );
    }

    #[test]
    fn set_proxy_saves_and_refuses_bad_values() {
        let (dir, auth) = fresh();
        let bad = ProxyConfig {
            enabled: true,
            ..ProxyConfig::default()
        };
        assert!(matches!(
            auth.set_proxy(bad),
            Err(SetProxyError::Invalid(_))
        ));
        let saved = auth
            .set_proxy(ProxyConfig {
                enabled: true,
                trusted: vec!["10.0.0.7/8".into()],
                ..ProxyConfig::default()
            })
            .unwrap();
        assert_eq!(saved.trusted, ["10.0.0.0/8"]);
        let again = Auth::load(&dir.path().join("auth.json"), false).unwrap();
        assert_eq!(again.proxy(), saved);
    }

    #[test]
    fn the_fresh_password_check() {
        let (_dir, mut auth) = fresh();
        auth.login.refill = 0.0;
        let token = auth.setup_token().unwrap();
        auth.setup(IP, &token, "correct horse battery").unwrap();
        for missing in [None, Some("")] {
            let e = require_fresh_password(&auth, IP, missing).unwrap_err();
            assert_eq!(
                (e.status(), e.code()),
                (StatusCode::PRECONDITION_REQUIRED, "confirm_required")
            );
            assert_eq!(e.error_body().field.as_deref(), Some("password"));
        }
        assert!(require_fresh_password(&auth, IP, Some("correct horse battery")).is_ok());
        let e = require_fresh_password(&auth, IP, Some("wrong wrong wrong")).unwrap_err();
        assert_eq!(
            (e.status(), e.code()),
            (StatusCode::UNAUTHORIZED, "bad_password")
        );
        // Setup, one right and one wrong: two attempts left. Missing ones
        // spent nothing.
        for _ in 0..2 {
            require_fresh_password(&auth, IP, Some("wrong wrong wrong")).unwrap_err();
        }
        let e = require_fresh_password(&auth, IP, Some("correct horse battery")).unwrap_err();
        assert_eq!(
            (e.status(), e.code()),
            (StatusCode::TOO_MANY_REQUESTS, "rate_limited")
        );
    }

    #[test]
    fn rotating_sessions_ends_the_old_ones() {
        let (_dir, auth) = fresh();
        assert_eq!(auth.rotate_sessions(), Err(AuthError::NotSetUp));
        let token = auth.setup_token().unwrap();
        let old = header(&auth.setup(IP, &token, "correct horse battery").unwrap());
        let new = header(&auth.rotate_sessions().unwrap().cookie);
        assert!(!auth.verify(&old) && auth.verify(&new));
    }

    const PASSWORD: &str = "correct horse battery";

    fn sign_in(auth: &Auth, had: Option<&str>) -> SignedIn {
        let slot = auth.hash_slot_now().unwrap();
        // Its own address each time: the login limit isn't what's tested.
        let ip = IpAddr::V6(u128::from_le_bytes(random()).into());
        auth.login_with(&slot, ip, PASSWORD, had).unwrap()
    }

    fn set_up(auth: &Auth) {
        auth.setup(IP, &auth.setup_token().unwrap(), PASSWORD)
            .unwrap();
    }

    /// A cookie signed with the live key under a nonce of the test's own.
    fn cookie_with(auth: &Auth, nonce: &str) -> String {
        let expiry = (now() + 60).to_string();
        let mac = (auth.with_state(|s| Some(sign(&s.key, &expiry, nonce)))).unwrap();
        format!("{COOKIE}={expiry}.{nonce}.{mac}")
    }

    fn nonce_of(auth: &Auth, cookie: &str) -> String {
        let h = header(cookie);
        auth.with_state(|s| Some(s.session(&h)?.nonce.to_owned()))
            .unwrap()
    }

    #[test]
    fn the_page_value_belongs_to_one_session() {
        let (_dir, auth) = fresh();
        set_up(&auth);
        let (a, b) = (sign_in(&auth, None), sign_in(&auth, None));
        assert!(auth.session_id(&header(&a.cookie), &a.page).is_some());
        assert!(auth.session_id(&header(&a.cookie), &b.page).is_none());
        assert!(auth.session_id("", &a.page).is_none());
        for bad in ["", "none", &a.page[1..]] {
            assert!(auth.session_id(&header(&a.cookie), bad).is_none(), "{bad}");
        }
        // Nor is a value made under another label.
        let nonce = nonce_of(&auth, &a.cookie);
        let v1 = auth.with_state(|s| Some(labelled(&s.key, "lodestar-page-v1", &[&nonce])));
        assert!(auth.session_id(&header(&a.cookie), &v1.unwrap()).is_none());
        // It's neither the cookie's signature nor a ticket's.
        assert!(!a.cookie.contains(&a.page));
        assert_eq!(format!("{a:?}"), "SignedIn(…)");
        let answer = crate::dto::auth::SignedInResponse {
            ok: true,
            page_value: a.page.clone(),
        };
        let shown = format!("{answer:?}");
        assert!(
            shown.contains("ok: true") && !shown.contains(&a.page),
            "{shown}"
        );
        // A password change ends both.
        let new = auth.change_password(IP, PASSWORD, "another long password");
        assert!(auth.session_id(&header(&a.cookie), &a.page).is_none());
        assert!(auth.session_id(&header(&new.unwrap()), &a.page).is_none());
    }

    /// A page's value is for the port the server listens on. After a change
    /// the cookie still names the session, and signing in gives its value
    /// for the new port.
    #[test]
    fn a_page_value_is_for_the_servers_port() {
        let (dir, auth) = fresh();
        set_up(&auth);
        let load = |port| {
            let auth = Auth::load(&dir.path().join("auth.json"), false).unwrap();
            auth.on_port(port)
        };
        let before = load(8090);
        let s = sign_in(&before, None);
        let cookie = header(&s.cookie);
        assert!(load(8090).session_id(&cookie, &s.page).is_some());

        let after = load(9000);
        assert!(after.verify(&cookie));
        assert!(after.session_id(&cookie, &s.page).is_none());
        let again = sign_in(&after, Some(&cookie));
        assert_eq!(
            nonce_of(&after, &again.cookie),
            nonce_of(&before, &s.cookie)
        );
        assert!(
            after
                .session_id(&header(&again.cookie), &again.page)
                .is_some()
        );
        assert!(after.session_id(&header(&again.cookie), &s.page).is_none());
    }

    #[test]
    fn signing_in_again_keeps_the_session_for_thirty_days() {
        let (_dir, auth) = fresh();
        set_up(&auth);
        let first = sign_in(&auth, None);
        let again = sign_in(&auth, Some(&header(&first.cookie)));
        assert!(
            auth.session_id(&header(&again.cookie), &first.page)
                .is_some()
        );
        assert_eq!(first.page, again.page);

        let days = |n: u64| format!("{:x}-{}", now() - n * 86_400, hex(&random::<16>()));
        let recent = days(29);
        let kept = sign_in(&auth, Some(&cookie_with(&auth, &recent)));
        assert_eq!(nonce_of(&auth, &kept.cookie), recent);
        let ahead = format!("{:x}-{}", now() + 3_600, hex(&random::<16>()));
        // Too old, from an older version, or from the future: a new one.
        for planted in [days(30), days(400), hex(&random::<16>()), ahead, "-".into()] {
            let cookie = cookie_with(&auth, &planted);
            assert!(auth.verify(&cookie), "{planted}: a live session until now");
            let s = sign_in(&auth, Some(&cookie));
            let nonce = nonce_of(&auth, &s.cookie);
            assert_ne!(nonce, planted);
            assert!(nonce_is_recent(&nonce, now()));
        }
        // A cookie that isn't a session isn't kept either.
        let forged = format!("{COOKIE}={}.{recent}.{}", now() + 60, "0".repeat(64));
        let s = sign_in(&auth, Some(&forged));
        assert_ne!(nonce_of(&auth, &s.cookie), recent);
    }

    /// A password change, and signing out the others, end a page's value at
    /// once, however long ago its session began.
    #[test]
    fn a_page_value_of_any_age_ends_with_the_key() {
        for change in ["password", "others"] {
            let (_dir, auth) = fresh();
            set_up(&auth);
            let pages: Vec<(String, String)> = [0, 1, 29, 59]
                .map(|days| {
                    let made = now() - days * 86_400;
                    let nonce = format!("{made:x}-{}", hex(&random::<16>()));
                    let value = auth.with_state(|s| Some(page_value(&s.key, auth.port, &nonce)));
                    (cookie_with(&auth, &nonce), value.unwrap())
                })
                .into();
            for (cookie, value) in &pages {
                assert!(auth.session_id(cookie, value).is_some());
            }
            if change == "password" {
                auth.change_password(IP, PASSWORD, "another long password")
                    .unwrap();
            } else {
                auth.rotate_sessions().unwrap();
            }
            for (cookie, value) in &pages {
                assert!(auth.session_id(cookie, value).is_none(), "{change}");
            }
        }
    }

    /// A leftover `auth.json.tmp` with wider permissions, or a symlink
    /// there, doesn't carry over into the saved file.
    #[cfg(unix)]
    #[test]
    fn a_leftover_temporary_file_is_not_reused() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, auth) = fresh();
        let path = dir.path().join("auth.json");
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, "stale").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        let token = auth.setup_token().unwrap();
        auth.setup(IP, &token, "correct horse battery").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let elsewhere = dir.path().join("elsewhere");
        std::fs::write(&elsewhere, "untouched").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &tmp).unwrap();
        auth.rotate_sessions().unwrap();
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "untouched");
        assert!(!std::fs::symlink_metadata(&path).unwrap().is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, _auth) = fresh();
        let mode = std::fs::metadata(dir.path().join("auth.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// `auth` with a list that has no room left.
    fn fill(auth: &Auth) {
        let mut state = auth.state.write().unwrap();
        for i in 0..signed_out::MAX {
            assert!(state.signed_out.add(&i.to_string(), now() + 1_000, now()));
        }
    }

    /// With no room to list one more, signing out ends every session.
    #[test]
    fn a_sign_out_with_a_full_list_ends_every_session() {
        for saves in [true, false] {
            let (dir, auth) = fresh();
            let path = dir.path().join("auth.json");
            set_up(&auth);
            let (a, b) = (sign_in(&auth, None), sign_in(&auth, None));
            let (a, b) = (header(&a.cookie), header(&b.cookie));
            fill(&auth);
            if !saves {
                std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
            }
            let logged = log_events::AUTH_SIGN_OUT_LIST_FULL::EVENT.count();
            assert_eq!(auth.sign_out(&a).is_ok(), saves);
            assert!(log_events::AUTH_SIGN_OUT_LIST_FULL::EVENT.count() > logged);
            assert!(!auth.verify(&a) && !auth.verify(&b));
            // The other one signs out too: the answer is as true.
            assert_eq!(auth.sign_out(&b).is_ok(), saves);
            assert_eq!(auth.sign_out("lodestar_session=1.2.3"), Ok(()));
            assert!(auth.state.read().unwrap().signed_out.is_empty());
            // Signing in works at once.
            assert!(auth.verify(&header(&sign_in(&auth, None).cookie)));
            let restarted = Auth::load(&path, false).unwrap();
            assert_eq!(!restarted.verify(&b), saves);
        }
    }

    /// An `auth.json` without the list loads, and an empty list isn't
    /// written.
    #[test]
    fn a_file_without_the_list_loads_and_stays_as_it_is() {
        let (dir, auth) = fresh();
        let path = dir.path().join("auth.json");
        set_up(&auth);
        // A nonce made before the list says nothing about when it was made.
        let old = cookie_with(&auth, &"ab".repeat(16));
        let before = std::fs::read_to_string(&path).unwrap();
        assert!(!before.contains("signed_out"), "{before}");
        let auth = Auth::load(&path, false).unwrap();
        assert!(auth.verify(&old));
        auth.set_proxy(ProxyConfig::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        // Listed until that one cookie expires; a dated one until the last
        // that could be made under it does.
        auth.sign_out(&old).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let file: AuthFile = serde_json::from_str(&text).unwrap();
        assert!(file.signed_out.holds(&"ab".repeat(16)), "{text}");
        let ends = |nonce: &str, expiry| Session { nonce, expiry }.last_ends();
        assert_eq!(ends("ab", 1_234), 1_234);
        assert_eq!(ends("64-ab", 200), 100 + 60 * 86_400);
    }
}
