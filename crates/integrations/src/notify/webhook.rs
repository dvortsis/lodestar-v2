//! The webhook sender (the reference channel).
//!
//! `POST`s a JSON document to the user's URL:
//!
//! ```json
//! {
//!   "schema": "lodestar.notification",
//!   "schema_version": 1,
//!   "id": "9f1c…",              // the same on every retry: deduplicate on it
//!   "kind": "alert",            // alert | update | health | digest | test
//!   "created_at": 1761134400,   // Unix seconds
//!   "title": "4K nature docs: 3 new results",
//!   "body": "…",
//!   "link": "http://lodestar.lan/alerts/7",   // or null
//!   "items": [{"name": "…", "info_hash": "…", "size_bytes": 123}],
//!   "withheld_private": 1       // items from private sources, not sent
//! }
//! ```
//!
//! Headers: `Content-Type: application/json`, `X-Lodestar-Delivery: <id>`
//! and `X-Lodestar-Schema: 1`. A 2xx answer is delivered. Only 307 and 308
//! redirects are followed, each hop checked by the SSRF guard.
//!
//! **Signed** (X-notify-dispatch-b) when the channel has a secret:
//! `X-Lodestar-Timestamp: <Unix seconds>` and `X-Lodestar-Signature:
//! v1=<hex>`, the HMAC-SHA256 of `"<timestamp>.<raw body>"` keyed with the
//! secret's text. Each attempt signs again with its own timestamp, so a
//! retry is never stale. A receiver checks the signature in constant time
//! ([`verify`] is the reference), refuses a timestamp more than
//! [`SIGNATURE_WINDOW_SECS`] from its clock, and drops a repeat
//! `X-Lodestar-Delivery` inside that window. A redirect to another origin
//! drops these headers, so the receiver there refuses it.
//!
//! The URL is treated as a secret (Discord-style URLs carry their token in
//! the path): it's stored sealed, and only its scheme and host are ever
//! shown.

use std::fmt;
use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use reqwest::header::{CONTENT_TYPE, HeaderValue};
use reqwest::{Method, Url};
use serde_json::json;
use sha2::Sha256;

use super::{AttemptError, Channel, DeliveryError, Notification, Notifier, check_status};
use crate::BoxFuture;
use crate::net::{GuardedClient, NetPolicy, parse_url, read_limited, redact};
use crate::secret::Secret;

/// The payload's schema version. Additive changes keep it; anything a
/// receiver could misread bumps it.
pub const SCHEMA_VERSION: u32 = 1;

/// The timeout for one attempt.
pub const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);

/// How far a receiver lets a signed request's timestamp be from its own
/// clock, either way.
pub const SIGNATURE_WINDOW_SECS: u64 = 300;

/// The signing secret's prefix: `lsw_` and 64 lowercase hex digits.
pub const SECRET_PREFIX: &str = "lsw_";

/// A new signing secret: 32 random bytes, as [`SECRET_PREFIX`] and hex.
pub fn generate_secret() -> Result<Secret, DeliveryError> {
    let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(bytes.as_mut())
        .map_err(|_| DeliveryError::Failed("no randomness for the secret"))?;
    let mut text = String::with_capacity(SECRET_PREFIX.len() + 64);
    text.push_str(SECRET_PREFIX);
    for b in bytes.iter() {
        text.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
        text.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
    }
    Ok(Secret::new(text))
}

/// Whether `text` has the shape [`generate_secret`] makes.
pub fn is_secret(text: &str) -> bool {
    text.strip_prefix(SECRET_PREFIX).is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn mac(secret: &str, timestamp: i64, body: &[u8]) -> Hmac<Sha256> {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    mac
}

/// The `X-Lodestar-Signature` value for `body` sent at `timestamp`.
pub fn sign(secret: &Secret, timestamp: i64, body: &[u8]) -> String {
    let tag = mac(secret.expose(), timestamp, body)
        .finalize()
        .into_bytes();
    let mut out = String::with_capacity(3 + 64);
    out.push_str("v1=");
    for b in tag {
        out.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
        out.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
    }
    out
}

/// Why [`verify`] refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyError {
    /// The timestamp isn't a number.
    BadTimestamp,
    /// It's more than [`SIGNATURE_WINDOW_SECS`] from `now`.
    Stale,
    /// The signature isn't `v1=` and 64 hex digits.
    BadSignature,
    /// It doesn't match the body and timestamp.
    Mismatch,
}

/// The receiver's check, as the README describes it: the timestamp within
/// [`SIGNATURE_WINDOW_SECS`] of `now`, then the signature compared in
/// constant time.
pub fn verify(
    secret: &Secret,
    timestamp: &str,
    signature: &str,
    body: &[u8],
    now: i64,
) -> Result<(), VerifyError> {
    // Only the digits the signer wrote (no sign, no leading zero): the MAC
    // covers the header's text as sent.
    let ts: i64 = timestamp
        .parse()
        .ok()
        .filter(|ts: &i64| ts.to_string() == timestamp)
        .ok_or(VerifyError::BadTimestamp)?;
    if ts.abs_diff(now) > SIGNATURE_WINDOW_SECS {
        return Err(VerifyError::Stale);
    }
    let hex = signature
        .strip_prefix("v1=")
        .filter(|h| h.len() == 64)
        .ok_or(VerifyError::BadSignature)?;
    let mut tag = [0u8; 32];
    for (i, pair) in hex.as_bytes().chunks(2).enumerate() {
        let digit = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        let (Some(hi), Some(lo)) = (digit(pair[0]), digit(pair[1])) else {
            return Err(VerifyError::BadSignature);
        };
        tag[i] = (hi << 4) | lo;
    }
    mac(secret.expose(), ts, body)
        .verify_slice(&tag)
        .map_err(|_| VerifyError::Mismatch)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// A webhook channel's settings.
#[derive(Debug, Clone)]
pub struct WebhookConfig {
    pub url: Secret,
    /// Let this channel reach private-network addresses (a LAN service such
    /// as Home Assistant). Off by default; loopback, link-local and
    /// metadata addresses stay refused either way.
    pub allow_private: bool,
    /// The signing secret; without one, requests go unsigned (only Send
    /// test sends then: notifications aren't routed to an unsigned
    /// webhook).
    pub secret: Option<Secret>,
}

pub struct Webhook {
    url: Url,
    http: GuardedClient,
    secret: Option<Secret>,
}

impl fmt::Debug for Webhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Webhook")
            .field("url", &redact(&self.url))
            .field("signed", &self.secret.is_some())
            .finish_non_exhaustive()
    }
}

impl Webhook {
    /// Checks the URL against the notification policy and builds the
    /// sender. A refused address fails here, when the channel is saved.
    pub fn new(config: &WebhookConfig) -> Result<Webhook, DeliveryError> {
        let http = GuardedClient::new(
            NetPolicy::notification(config.allow_private),
            WEBHOOK_TIMEOUT,
        )
        .map_err(|e| AttemptError::from(e).error)?;
        Webhook::with_client(config, http)
    }

    /// The same, over a given client (tests inject a resolver this way).
    pub fn with_client(
        config: &WebhookConfig,
        http: GuardedClient,
    ) -> Result<Webhook, DeliveryError> {
        let url = parse_url(config.url.expose(), http.policy())
            .map_err(|e| AttemptError::from(e).error)?;
        Ok(Webhook {
            url,
            http,
            secret: config.secret.clone().filter(|s| !s.is_empty()),
        })
    }

    /// The JSON document for `n`, private items left out.
    pub fn payload(n: &Notification) -> serde_json::Value {
        let items: Vec<_> = n
            .shareable_items()
            .map(|i| {
                json!({
                    "name": i.name,
                    "info_hash": i.info_hash,
                    "size_bytes": i.size_bytes,
                })
            })
            .collect();
        json!({
            "schema": "lodestar.notification",
            "schema_version": SCHEMA_VERSION,
            "id": n.id(),
            "kind": n.kind.as_str(),
            "created_at": n.created_at,
            "title": n.title,
            "body": n.body,
            "link": n.link,
            "items": items,
            "withheld_private": n.withheld(),
        })
    }
}

impl Notifier for Webhook {
    fn channel(&self) -> Channel {
        Channel::Webhook
    }

    fn attempt<'a>(&'a self, n: &'a Notification) -> BoxFuture<'a, Result<(), AttemptError>> {
        Box::pin(async move {
            let body = serde_json::to_vec(&Webhook::payload(n)).map_err(|_| {
                AttemptError::fatal(DeliveryError::Failed("couldn't build the payload"))
            })?;
            let mut req = self
                .http
                .request(Method::POST, self.url.clone())
                .header(CONTENT_TYPE, "application/json")
                .header("X-Lodestar-Delivery", n.id())
                .header("X-Lodestar-Schema", SCHEMA_VERSION.to_string());
            if let Some(secret) = &self.secret {
                // Signed now, for this attempt: a retry gets its own
                // timestamp.
                let ts = unix_now();
                let mut signature =
                    HeaderValue::from_str(&sign(secret, ts, &body)).map_err(|_| {
                        AttemptError::fatal(DeliveryError::Failed("couldn't sign the request"))
                    })?;
                signature.set_sensitive(true);
                req = req
                    .header("X-Lodestar-Timestamp", ts.to_string())
                    .header("X-Lodestar-Signature", signature);
            }
            let req = req.body(body).build().map_err(|_| {
                AttemptError::fatal(DeliveryError::Failed("couldn't build the request"))
            })?;
            let resp = self.http.send_following(req).await?;
            let status = resp.status();
            let checked = check_status(status, resp.headers());
            // Drain a little of the answer so the connection can be reused;
            // its content is never used or logged.
            let _ = read_limited(resp, 64 * 1024).await;
            lodestar_log::log_event!(
                crate::log_events::NOTIFY_ATTEMPT,
                channel = "webhook",
                status = lodestar_log::Count(status.as_u16().into()),
                url = lodestar_log::Url::new(&redact(&self.url))
            );
            checked
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::tests::ScriptedResolver;
    use crate::notify::{NotificationItem, NotificationKind, RetryPolicy, deliver};
    use crate::{AddrClass, NetError};
    use std::sync::{Arc, Mutex};

    type Headers = Vec<(String, String)>;

    #[derive(Default)]
    struct Seen {
        /// Path, headers and body of each request.
        requests: Vec<(String, Headers, Vec<u8>)>,
    }

    /// A receiver that answers with the scripted statuses in turn, then 200.
    async fn receiver(statuses: Vec<(u16, Option<&'static str>)>) -> (u16, Arc<Mutex<Seen>>) {
        use axum::body::{Body, to_bytes};
        use axum::extract::Request;
        let seen = Arc::new(Mutex::new(Seen::default()));
        let log = Arc::clone(&seen);
        let script = Arc::new(Mutex::new(statuses));
        let app = axum::Router::new().fallback(move |req: Request| {
            let log = Arc::clone(&log);
            let script = Arc::clone(&script);
            async move {
                let path = req.uri().to_string();
                let headers = req
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
                    .collect();
                let body = to_bytes(req.into_body(), 1 << 20).await.unwrap().to_vec();
                log.lock().unwrap().requests.push((path, headers, body));
                let (status, location) = {
                    let mut s = script.lock().unwrap();
                    if s.is_empty() {
                        (200, None)
                    } else {
                        s.remove(0)
                    }
                };
                let mut resp = axum::response::Response::builder().status(status);
                if let Some(location) = location {
                    resp = resp.header("location", location);
                }
                if status == 429 {
                    resp = resp.header("retry-after", "0");
                }
                resp.body(Body::from("ignored")).unwrap()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (port, seen)
    }

    fn hook(url: &str) -> Webhook {
        let r = ScriptedResolver::new(&[
            ("hooks.test", &[&["127.0.0.1"]]),
            ("metadata.test", &[&["169.254.169.254"]]),
        ]);
        let http =
            GuardedClient::with_resolver(NetPolicy::loopback_for_tests(), WEBHOOK_TIMEOUT, r)
                .unwrap();
        Webhook::with_client(
            &WebhookConfig {
                url: Secret::new(url),
                allow_private: false,
                secret: None,
            },
            http,
        )
        .unwrap()
    }

    fn alert() -> Notification {
        let mut n = Notification::new(
            NotificationKind::Alert,
            "4K nature docs: 2 new",
            "Two new results.",
        );
        n.link = Some("http://lodestar.lan/alerts/7".into());
        n.items = vec![
            NotificationItem {
                name: "Planet.Earth.III.2160p".into(),
                info_hash: "a".repeat(40),
                size_bytes: Some(42),
                private_source: false,
            },
            NotificationItem {
                name: "Private.Tracker.Exclusive".into(),
                info_hash: "b".repeat(40),
                size_bytes: Some(7),
                private_source: true,
            },
        ];
        n
    }

    const FAST: RetryPolicy = RetryPolicy {
        max_attempts: 4,
        base_delay: Duration::from_millis(2),
        max_delay: Duration::from_millis(20),
    };

    #[tokio::test]
    async fn delivers_the_versioned_payload_without_private_items() {
        let (port, seen) = receiver(vec![]).await;
        let hook = hook(&format!("http://hooks.test:{port}/in/SECRET-TOKEN"));
        let n = alert();
        let out = deliver(&hook, &n, &FAST).await;
        assert_eq!(out.result, Ok(()));
        assert_eq!(out.attempts, 1);
        let seen = seen.lock().unwrap();
        let (path, headers, body) = &seen.requests[0];
        assert_eq!(path, "/in/SECRET-TOKEN");
        let header = |k: &str| {
            headers
                .iter()
                .find(|(h, _)| h == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(header("content-type"), Some("application/json"));
        assert_eq!(header("x-lodestar-delivery"), Some(n.id()));
        assert_eq!(header("x-lodestar-schema"), Some("1"));
        assert_eq!(header("user-agent"), Some(crate::USER_AGENT));
        let v: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(v["schema"], "lodestar.notification");
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["kind"], "alert");
        assert_eq!(v["id"], n.id());
        assert_eq!(v["link"], "http://lodestar.lan/alerts/7");
        assert_eq!(v["items"].as_array().unwrap().len(), 1);
        assert_eq!(v["items"][0]["name"], "Planet.Earth.III.2160p");
        assert_eq!(v["withheld_private"], 1);
        assert!(!String::from_utf8_lossy(body).contains("Private.Tracker"));
    }

    #[tokio::test]
    async fn retries_server_errors_with_the_same_id() {
        let (port, seen) = receiver(vec![(503, None), (429, None), (500, None)]).await;
        let hook = hook(&format!("http://hooks.test:{port}/in"));
        let n = alert();
        let out = deliver(&hook, &n, &FAST).await;
        assert_eq!(out.result, Ok(()));
        assert_eq!(out.attempts, 4);
        let seen = seen.lock().unwrap();
        let ids: Vec<_> = seen
            .requests
            .iter()
            .map(|(_, h, _)| {
                h.iter()
                    .find(|(k, _)| k == "x-lodestar-delivery")
                    .unwrap()
                    .1
                    .clone()
            })
            .collect();
        assert_eq!(ids, vec![n.id().to_owned(); 4]);
    }

    fn signed_hook(url: &str, secret: &Secret) -> Webhook {
        let r = ScriptedResolver::new(&[("hooks.test", &[&["127.0.0.1"]])]);
        let http =
            GuardedClient::with_resolver(NetPolicy::loopback_for_tests(), WEBHOOK_TIMEOUT, r)
                .unwrap();
        Webhook::with_client(
            &WebhookConfig {
                url: Secret::new(url),
                allow_private: false,
                secret: Some(secret.clone()),
            },
            http,
        )
        .unwrap()
    }

    fn header<'a>(headers: &'a Headers, k: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(h, _)| h == k)
            .map(|(_, v)| v.as_str())
    }

    /// X-notify-dispatch-b: a signed request verifies with the shared
    /// secret, and fails with a changed body, a stale timestamp or another
    /// secret.
    #[tokio::test]
    async fn a_signed_request_verifies_and_nothing_else_does() {
        let secret = generate_secret().unwrap();
        let (port, seen) = receiver(vec![]).await;
        let hook = signed_hook(&format!("http://hooks.test:{port}/in"), &secret);
        assert_eq!(deliver(&hook, &alert(), &FAST).await.result, Ok(()));
        let seen = seen.lock().unwrap();
        let (_, headers, body) = &seen.requests[0];
        let ts = header(headers, "x-lodestar-timestamp").unwrap();
        let sig = header(headers, "x-lodestar-signature").unwrap();
        let now: i64 = ts.parse().unwrap();
        assert!(sig.starts_with("v1=") && sig.len() == 67, "{sig}");
        assert_eq!(verify(&secret, ts, sig, body, now), Ok(()));
        assert_eq!(
            verify(&secret, ts, sig, body, now + 300),
            Ok(()),
            "inside the window"
        );
        let mut changed = body.clone();
        changed.push(b' ');
        assert_eq!(
            verify(&secret, ts, sig, &changed, now),
            Err(VerifyError::Mismatch)
        );
        assert_eq!(
            verify(&secret, ts, sig, body, now + 301),
            Err(VerifyError::Stale)
        );
        assert_eq!(
            verify(&secret, ts, sig, body, now - 301),
            Err(VerifyError::Stale)
        );
        // Off by its last digit only: still a mismatch.
        let last = sig.chars().last().unwrap();
        let near = format!(
            "{}{}",
            &sig[..sig.len() - 1],
            if last == '0' { '1' } else { '0' }
        );
        assert_eq!(
            verify(&secret, ts, &near, body, now),
            Err(VerifyError::Mismatch)
        );
        let other = generate_secret().unwrap();
        assert_eq!(
            verify(&other, ts, sig, body, now),
            Err(VerifyError::Mismatch)
        );
        // Another timestamp in the same window doesn't carry the signature.
        let moved = (now + 1).to_string();
        assert_eq!(
            verify(&secret, &moved, sig, body, now),
            Err(VerifyError::Mismatch)
        );
        for odd in ["soon", &format!("+{ts}"), &format!("0{ts}")] {
            assert_eq!(
                verify(&secret, odd, sig, body, now),
                Err(VerifyError::BadTimestamp),
                "{odd}"
            );
        }
        assert_eq!(
            verify(&secret, ts, "v1=zz", body, now),
            Err(VerifyError::BadSignature)
        );
    }

    /// Each retry is signed again with its own timestamp, and verifies with
    /// it.
    #[tokio::test]
    async fn each_retry_is_signed_with_its_own_timestamp() {
        let secret = generate_secret().unwrap();
        let (port, seen) = receiver(vec![(503, None), (500, None)]).await;
        let hook = signed_hook(&format!("http://hooks.test:{port}/in"), &secret);
        assert_eq!(deliver(&hook, &alert(), &FAST).await.result, Ok(()));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.requests.len(), 3);
        for (_, headers, body) in &seen.requests {
            let ts = header(headers, "x-lodestar-timestamp").unwrap();
            let sig = header(headers, "x-lodestar-signature").unwrap();
            assert_eq!(verify(&secret, ts, sig, body, ts.parse().unwrap()), Ok(()));
        }
    }

    #[tokio::test]
    async fn without_a_secret_nothing_is_signed() {
        let (port, seen) = receiver(vec![]).await;
        let hook = hook(&format!("http://hooks.test:{port}/in"));
        assert_eq!(deliver(&hook, &alert(), &FAST).await.result, Ok(()));
        let seen = seen.lock().unwrap();
        let (_, headers, _) = &seen.requests[0];
        assert_eq!(header(headers, "x-lodestar-signature"), None);
        assert_eq!(header(headers, "x-lodestar-timestamp"), None);
    }

    /// The README's Python and openssl examples give this same value.
    #[test]
    fn the_signature_matches_the_readme_examples() {
        let secret = Secret::new(format!("lsw_{}", "ab".repeat(32)));
        assert_eq!(
            sign(&secret, 1_766_102_400, br#"{"a":1}"#),
            "v1=0ac331f5b49b00388134cfb66d7b58a7fd853836f097bdd562082396b212206e"
        );
    }

    #[test]
    fn a_secret_is_random_well_formed_and_never_printed() {
        let a = generate_secret().unwrap();
        let b = generate_secret().unwrap();
        assert!(is_secret(a.expose()), "{}", a.expose().len());
        assert_ne!(a.expose(), b.expose());
        assert!(!is_secret("lsw_ABC"));
        assert!(!is_secret(&a.expose().to_uppercase()));
        let hook = Webhook::with_client(
            &WebhookConfig {
                url: Secret::new("http://hooks.test/in"),
                allow_private: false,
                secret: Some(a.clone()),
            },
            GuardedClient::with_resolver(
                NetPolicy::loopback_for_tests(),
                WEBHOOK_TIMEOUT,
                ScriptedResolver::new(&[]),
            )
            .unwrap(),
        )
        .unwrap();
        let printed = format!(
            "{hook:?} {:?}",
            WebhookConfig {
                url: Secret::new("http://hooks.test/in"),
                allow_private: false,
                secret: Some(a.clone()),
            }
        );
        assert!(!printed.contains(&a.expose()[4..]), "{printed}");
    }

    #[tokio::test]
    async fn client_errors_are_final() {
        let (port, seen) = receiver(vec![(404, None)]).await;
        let hook = hook(&format!("http://hooks.test:{port}/in"));
        let out = deliver(&hook, &alert(), &FAST).await;
        assert_eq!(out.result, Err(DeliveryError::Rejected { status: 404 }));
        assert_eq!(out.attempts, 1);
        assert_eq!(seen.lock().unwrap().requests.len(), 1);
    }

    #[tokio::test]
    async fn redirects_to_refused_addresses_are_not_followed() {
        let (port, seen) = receiver(vec![
            (307, Some("http://metadata.test/latest/meta-data/")),
            (308, Some("http://192.168.1.1/admin")),
        ])
        .await;
        let hook = hook(&format!("http://hooks.test:{port}/in"));
        let out = deliver(&hook, &alert(), &FAST).await;
        assert_eq!(out.result, Err(DeliveryError::Blocked(AddrClass::Metadata)));
        assert_eq!(out.attempts, 1, "a refused address isn't retried");
        let out = deliver(&hook, &alert(), &FAST).await;
        assert_eq!(out.result, Err(DeliveryError::Blocked(AddrClass::Private)));
        assert_eq!(seen.lock().unwrap().requests.len(), 2);
    }

    #[tokio::test]
    async fn a_followed_redirect_resends_the_payload() {
        let (port, seen) = receiver(vec![(308, Some("/moved"))]).await;
        let hook = hook(&format!("http://hooks.test:{port}/in"));
        let out = deliver(&hook, &alert(), &FAST).await;
        assert_eq!(out.result, Ok(()));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.requests[1].0, "/moved");
        assert_eq!(seen.requests[0].2, seen.requests[1].2);
    }

    #[test]
    fn refused_endpoints_fail_when_saved() {
        for (url, private, want) in [
            (
                "http://127.0.0.1:9/x",
                true,
                DeliveryError::Blocked(AddrClass::Loopback),
            ),
            (
                "http://[::1]/x",
                true,
                DeliveryError::Blocked(AddrClass::Loopback),
            ),
            (
                "http://169.254.169.254/",
                true,
                DeliveryError::Blocked(AddrClass::Metadata),
            ),
            (
                "http://192.168.1.5/hook",
                false,
                DeliveryError::Blocked(AddrClass::Private),
            ),
        ] {
            let got = Webhook::new(&WebhookConfig {
                url: Secret::new(url),
                allow_private: private,
                secret: None,
            })
            .unwrap_err();
            assert_eq!(got, want, "{url}");
        }
        assert!(
            Webhook::new(&WebhookConfig {
                url: Secret::new("http://192.168.1.5/hook"),
                allow_private: true,
                secret: None,
            })
            .is_ok()
        );
        assert!(matches!(
            Webhook::new(&WebhookConfig {
                url: Secret::new("file:///etc/passwd"),
                allow_private: true,
                secret: None,
            }),
            Err(DeliveryError::InvalidEndpoint(_))
        ));
    }

    #[tokio::test]
    async fn a_name_resolving_to_loopback_is_refused_on_the_real_policy() {
        let r = ScriptedResolver::new(&[("hooks.test", &[&["127.0.0.1"]])]);
        let http = GuardedClient::with_resolver(NetPolicy::notification(true), WEBHOOK_TIMEOUT, r)
            .unwrap();
        let (port, seen) = receiver(vec![]).await;
        let hook = Webhook::with_client(
            &WebhookConfig {
                url: Secret::new(format!("http://hooks.test:{port}/in")),
                allow_private: true,
                secret: None,
            },
            http,
        )
        .unwrap();
        let out = deliver(&hook, &alert(), &FAST).await;
        assert_eq!(out.result, Err(DeliveryError::Blocked(AddrClass::Loopback)));
        assert_eq!(out.attempts, 1);
        assert!(seen.lock().unwrap().requests.is_empty());
    }

    #[tokio::test]
    async fn the_url_never_appears_in_debug_errors_or_logs() {
        let logs = crate::test_support::capture_logs();
        let r = ScriptedResolver::new(&[]);
        let http = GuardedClient::with_resolver(NetPolicy::notification(false), WEBHOOK_TIMEOUT, r)
            .unwrap();
        let config = WebhookConfig {
            url: Secret::new("https://hooks.example/api/webhooks/1/TOPSECRETTOKEN"),
            allow_private: false,
            secret: None,
        };
        let hook = Webhook::with_client(&config, http).unwrap();
        let out = deliver(&hook, &alert(), &FAST).await;
        assert_eq!(out.result, Err(DeliveryError::Unreachable));
        let text = format!(
            "{hook:?} {config:?} {out:?} {}",
            out.result.as_ref().unwrap_err()
        );
        assert!(!text.contains("TOPSECRETTOKEN"), "{text}");
        assert!(text.contains("https://hooks.example/…"), "{text}");
        let logged = logs.contents();
        assert!(
            logged.contains("notification"),
            "the capture works: {logged}"
        );
        assert!(!logged.contains("TOPSECRETTOKEN"), "{logged}");
        let _ = NetError::Resolve;
    }
}
