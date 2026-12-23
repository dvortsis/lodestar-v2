//! `/auth`, `/setup`, `/login`, `/logout`, `/password`, `/auth/proxy`,
//! `/sessions/revoke-others` (§12) and `/legal/*` (the Legal Notice).

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::REDACTED;

/// `GET /auth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AuthStatus {
    pub logged_in: bool,
    /// Signed in, but the current Legal Notice isn't accepted yet: show it
    /// and `POST /legal/accept`. Every other session route answers `409
    /// notice_required` meanwhile. Always `false` when not signed in.
    pub notice_required: bool,
    /// No password yet: claim the instance with the setup token from the
    /// logs.
    pub setup_required: bool,
}

/// The body of a write that has nothing else to say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OkResponse {
    /// Always `true`.
    pub ok: bool,
}

impl OkResponse {
    pub const OK: OkResponse = OkResponse { ok: true };
}

/// A new session: `/login`, `/setup`, `/password` and
/// `/sessions/revoke-others`. `Debug` redacts the value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SignedInResponse {
    /// Always `true`.
    pub ok: bool,
    /// This session's own value for the page: keep it, and send it as
    /// `X-Lodestar-Page` with every request that sends the cookie.
    pub page_value: String,
}

impl fmt::Debug for SignedInResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignedInResponse")
            .field("ok", &self.ok)
            .field("page_value", &REDACTED)
            .finish()
    }
}

/// `POST /download-ticket`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DownloadTicketRequest {
    /// The download's address on this server: its path and query, exactly
    /// as it will be opened. A log file, the log archive, an Insights CSV
    /// or `GET /export`.
    #[schema(example = "/api/v1/logs/archive.zip?format=text")]
    pub path: String,
}

/// `Debug` redacts the address: it may hold a ticket.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DownloadTicket {
    /// The address to open within a minute, by GET, in the same browser.
    pub url: String,
}

impl fmt::Debug for DownloadTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadTicket")
            .field("url", &REDACTED)
            .finish()
    }
}

/// `POST /setup`: claims the instance.
/// `Debug` redacts the secrets.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct SetupRequest {
    /// The one-time token printed to the logs (`XXXX-XXXX-XXXX-XXXX`, any
    /// case).
    pub token: String,
    /// At least 10 characters.
    pub password: String,
    /// The Legal Notice version shown and accepted (`GET /legal/notice`).
    /// Missing or not the current one: `409 notice_required`.
    #[serde(default)]
    #[schema(nullable = false)]
    pub notice_version: Option<u32>,
}

/// `POST /setup/token`: checks the setup token before the password is
/// asked for. `Debug` redacts the token.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct SetupTokenRequest {
    /// The one-time token printed to the logs (`XXXX-XXXX-XXXX-XXXX`, any
    /// case).
    pub token: String,
}

/// `GET /legal/notice`: the Legal Notice this build shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "summary": "- **An example point.** What the notice says, in short.",
    "text": "# Lodestar Legal Notice and Network Risks\n\n**Version 6 · 2026-11-27**\n\nLodestar shows this notice before first use.\n\n## 1. Who publishes Lodestar\n- The **AGPL** lets you run, study, change and share it.\n- Open an issue at https://github.com/dvortsis/lodestar-v2.",
    "version": 6
}))]
pub struct LegalNotice {
    /// Raised only when the notice changes in substance; send it back to
    /// accept.
    pub version: u32,
    /// A short summary of the notice, as a Markdown list, in English only.
    /// The notice is what's confirmed; this is shown before it.
    pub summary: String,
    /// The notice as Markdown (headings, paragraphs, lists, bold, italics,
    /// code and links), in English only.
    pub text: String,
}

/// `POST /legal/accept`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AcceptNoticeRequest {
    /// The version shown. Not the current one: `409 notice_required`.
    pub version: u32,
}

/// `POST /login`.
/// `Debug` redacts the secrets.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct LoginRequest {
    pub password: String,
}

/// `POST /password`: ends every other session.
/// `Debug` redacts the secrets.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct PasswordRequest {
    pub old: String,
    /// At least 10 characters.
    pub new: String,
}

/// `POST /sessions/revoke-others`, and any other change that only needs
/// the password (§20.11). `Debug` redacts it.
#[derive(Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ConfirmRequest {
    /// The admin password, every time. Without it the answer is 428
    /// `confirm_required`.
    #[serde(default)]
    #[schema(nullable = false)]
    pub password: Option<String>,
}

/// `GET` and `PUT /auth/proxy`: trusted reverse-proxy header auth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "allowed_users": [],
    "enabled": true,
    "forced_off": false,
    "header": "Remote-User",
    "trusted": ["172.20.0.5/32"],
    "trusts_gateway": false
}))]
pub struct ProxySettings {
    /// Empty: any user the proxy names.
    pub allowed_users: Vec<String>,
    pub enabled: bool,
    /// `LODESTAR_PROXY_AUTH=off` turned proxy auth off for this run; the
    /// saved settings shown here don't apply until it's removed.
    pub forced_off: bool,
    /// The header the proxy names the signed-in user in.
    pub header: String,
    /// The proxies whose header is believed, as canonical CIDRs. Behind
    /// one, the forwarded client address is what sign-in and key limits
    /// count, even with header sign-in off.
    pub trusted: Vec<String>,
    /// A trusted range holds a gateway (Docker's default bridge gateway,
    /// or this machine's default route): clients that don't come through
    /// the proxy can arrive from it too. Allowed, but worth a warning.
    pub trusts_gateway: bool,
}

/// `PUT /auth/proxy`. `Debug` redacts the password.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct ProxyUpdate {
    /// At most 64 user names; empty allows any.
    #[serde(default)]
    pub allowed_users: Vec<String>,
    pub enabled: bool,
    /// Defaults to `Remote-User`.
    #[serde(default = "default_header")]
    pub header: String,
    /// The admin password (428 `confirm_required` without it).
    #[serde(default)]
    #[schema(nullable = false)]
    pub password: Option<String>,
    /// IP addresses or CIDR ranges, at most 64. Required to turn it on.
    #[serde(default)]
    pub trusted: Vec<String>,
}

fn default_header() -> String {
    crate::auth::proxy::DEFAULT_USER_HEADER.to_string()
}

impl fmt::Debug for ConfirmRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfirmRequest")
            .field("password", &REDACTED)
            .finish()
    }
}

impl fmt::Debug for ProxyUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyUpdate")
            .field("allowed_users", &self.allowed_users.len())
            .field("enabled", &self.enabled)
            .field("header", &self.header)
            .field("password", &REDACTED)
            .field("trusted", &self.trusted)
            .finish()
    }
}

impl fmt::Debug for SetupRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupRequest")
            .field("token", &REDACTED)
            .field("password", &REDACTED)
            .field("notice_version", &self.notice_version)
            .finish()
    }
}

impl fmt::Debug for SetupTokenRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupTokenRequest")
            .field("token", &REDACTED)
            .finish()
    }
}

impl fmt::Debug for LoginRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginRequest")
            .field("password", &REDACTED)
            .finish()
    }
}

impl fmt::Debug for PasswordRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordRequest")
            .field("old", &REDACTED)
            .field("new", &REDACTED)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `LegalNotice` example (and so `openapi.json` and the e2e mock,
    /// `web/e2e/support/notice.ts`) shows this build's notice version, in
    /// the field and in the text's version line, so a raise can't leave the
    /// web specs behind.
    #[test]
    fn the_notice_example_is_this_version() {
        let schema = serde_json::to_value(<LegalNotice as utoipa::PartialSchema>::schema())
            .expect("the schema serialises");
        let example = &schema["example"];
        let v = crate::legal::NOTICE_VERSION;
        assert_eq!(example["version"], v, "dto/auth.rs LegalNotice example");
        let text = example["text"].as_str().expect("an example text");
        assert!(
            text.contains(&format!("**Version {v} ·")),
            "the example's version line: {text}"
        );
    }

    #[test]
    fn debug_never_shows_the_secrets() {
        let secret = "hunter2-correct-horse";
        let shown = [
            format!(
                "{:?}",
                SetupRequest {
                    token: secret.into(),
                    password: secret.into(),
                    notice_version: Some(2),
                }
            ),
            format!(
                "{:?}",
                SetupTokenRequest {
                    token: secret.into(),
                }
            ),
            format!(
                "{:?}",
                LoginRequest {
                    password: secret.into(),
                }
            ),
            format!(
                "{:?}",
                PasswordRequest {
                    old: secret.into(),
                    new: secret.into(),
                }
            ),
            format!(
                "{:?}",
                ConfirmRequest {
                    password: Some(secret.into()),
                }
            ),
            format!(
                "{:?}",
                ProxyUpdate {
                    allowed_users: vec![secret.into()],
                    enabled: true,
                    header: "Remote-User".into(),
                    password: Some(secret.into()),
                    trusted: vec![],
                }
            ),
        ];
        for s in shown {
            assert!(!s.contains(secret), "{s}");
            assert!(s.contains(REDACTED), "{s}");
        }
    }
}
