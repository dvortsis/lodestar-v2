//! The Legal Notice (owner decision §2.38): its version and text, built
//! into the binary, and the two routes the setup screen and the sign-in
//! gate use. Where acceptance is stored and enforced is [`crate::auth`].
//!
//! - **`NOTICE_VERSION`** is raised only when the notice changes in
//!   substance. Raising it shows the notice again to every admin at their
//!   next request; an editorial change that leaves it alone never does.
//!   It matches the "Version N" line at the top of the text (a test checks).
//!   One sanctioned exception: it also rises, without a text change, to stay
//!   above every number a release branch's copy has shown, so an upgrade
//!   from a release never skips a notice (X-notice-v4).
//! - **The text** is `docs/legal/legal-notice.md` on this branch, copied
//!   here so the crate builds without the docs folder (the Docker build
//!   copies only `crates/`). A test keeps the two the same.
//! - **The summary** (`legal/summary.md`, VA-037) is what the two steps show
//!   first, with the full text one click away. Its wording is the owner's.
//!   What's accepted and stored is still the notice's version. The tests tie
//!   the summary to the exact notice it was written for, by version and by
//!   fingerprint, so a changed notice can't keep an old summary.

use axum::extract::State;
use axum::http::HeaderMap;

use crate::ApiState;
use crate::auth::auth_error;
use crate::dto::auth::{AcceptNoticeRequest, LegalNotice, OkResponse};
use crate::error::{ApiResult, internal};
use crate::extract::{ClientIp, Json, same_origin_json};

/// The Legal Notice's version. See the module docs before changing it.
pub const NOTICE_VERSION: u32 = 6;

/// The Legal Notice, as Markdown.
pub const NOTICE: &str = include_str!("legal/notice.md");

/// The summary of [`NOTICE`], as a Markdown list. The sections each point
/// comes from are in the tests, not on the screen.
pub const SUMMARY: &str = include_str!("legal/summary.md");

/// The Legal Notice this build shows, for the setup screen, the sign-in
/// gate and Settings → About. Open: it's shown before there's a session.
#[utoipa::path(
    operation_id = "getLegalNotice",
    get,
    path = "/legal/notice",
    tag = "auth",
    responses((status = 200, body = LegalNotice))
)]
pub(crate) async fn get_notice(State(s): State<ApiState>) -> axum::Json<LegalNotice> {
    axum::Json(LegalNotice {
        version: s.auth.notice_version(),
        summary: SUMMARY.to_string(),
        text: NOTICE.to_string(),
    })
}

/// Records that the signed-in admin accepted the Legal Notice `version`
/// (the current one; 409 `notice_required` for any other). The one
/// session route the notice gate lets through. Accepting again is a
/// no-op.
#[utoipa::path(
    operation_id = "acceptLegalNotice",
    post,
    path = "/legal/accept",
    tag = "auth",
    request_body = AcceptNoticeRequest,
    responses((status = 200, body = OkResponse))
)]
pub(crate) async fn accept_notice(
    State(s): State<ApiState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<AcceptNoticeRequest>,
) -> ApiResult<axum::Json<OkResponse>> {
    same_origin_json(&headers)?;
    // Saving writes auth.json under the auth lock: off the async workers.
    let auth = s.auth.clone();
    let version = body.version;
    tokio::task::spawn_blocking(move || auth.accept_notice(version))
        .await
        .map_err(internal)?
        .map_err(|e| auth_error(e, "version"))?;
    // The audit line: who (the client address) and which version; the
    // record carries the time. Never the session or the cookie.
    crate::auth::log_events::notice_accepted(ip, version);
    Ok(axum::Json(OkResponse::OK))
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    /// What the owner approved together (2026-12-22): the notice's version,
    /// then the SHA-256 of the notice and of [`SUMMARY`], with LF endings.
    const APPROVED: (u32, &str, &str) = (
        6,
        "811e0d6dba5a80332aacb70f20c07cca5675628c29a9940177a970ef60447af6",
        "adf58ab7594a108c93731708bfb488103e5d6926befddbb9186a89781766ee6a",
    );

    /// The notice's sections each point of [`SUMMARY`] comes from, in order.
    const SECTIONS: [(&str, &[u32]); 6] = [
        ("What it does.", &[2]),
        ("Your address is visible.", &[2, 4]),
        ("Results are unchecked.", &[3]),
        ("You are responsible.", &[4, 6]),
        ("Your data.", &[5]),
        ("No warranty.", &[7, 8]),
    ];

    fn fingerprint(text: &str) -> String {
        Sha256::digest(text.replace("\r\n", "\n"))
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// A changed notice can't keep an old summary, and the summary's words
    /// don't change without the owner. The fingerprints also catch an edit
    /// that leaves the version alone.
    #[test]
    fn the_summary_was_approved_for_this_notice() {
        assert_eq!(
            (
                NOTICE_VERSION,
                fingerprint(NOTICE).as_str(),
                fingerprint(SUMMARY).as_str()
            ),
            APPROVED,
            "the Legal Notice or its summary changed since the owner approved the summary. Don't \
             just update APPROVED: read crates/api/src/legal/summary.md against the notice, point \
             by point, and get the owner's approval of the summary (reworded or as it is). Only \
             then set APPROVED to the new values."
        );
    }

    /// Each point is listed in [`SECTIONS`], which names only sections the
    /// notice has.
    #[test]
    fn the_summary_comes_from_sections_the_notice_has() {
        let leads: Vec<&str> = SUMMARY
            .lines()
            .map(|l| {
                l.strip_prefix("- **")
                    .and_then(|l| l.split_once("** "))
                    .unwrap_or_else(|| panic!("not a point: {l}"))
                    .0
            })
            .collect();
        assert_eq!(leads, SECTIONS.map(|(lead, _)| lead));
        for (lead, sections) in SECTIONS {
            for n in sections {
                assert!(
                    NOTICE.lines().any(|l| l.starts_with(&format!("## {n}. "))),
                    "the notice has no section {n}: {lead}"
                );
            }
        }
    }

    /// The heading's "Version N" is the constant: the screen and the API
    /// never disagree about which notice was accepted.
    #[test]
    fn the_text_states_this_version() {
        let line = NOTICE
            .lines()
            .find(|l| l.starts_with("**Version "))
            .expect("a version line");
        assert!(
            line.starts_with(&format!("**Version {NOTICE_VERSION} ·")),
            "{line}"
        );
    }

    /// The built-in copy is the published one.
    #[test]
    fn the_text_is_the_published_copy() {
        let docs = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/legal/legal-notice.md"
        );
        // The crate built outside the repository (Docker copies `crates/`
        // only) has no docs to compare; the repository's CI does.
        if let Ok(published) = std::fs::read_to_string(docs) {
            assert_eq!(
                NOTICE.replace("\r\n", "\n"),
                published.replace("\r\n", "\n"),
                "copy docs/legal/legal-notice.md to crates/api/src/legal/notice.md"
            );
        }
    }

    /// Only what the in-app renderer handles: no raw HTML, images, tables
    /// or numbered lists, which it would show as text.
    #[test]
    fn the_text_uses_only_what_the_screen_renders() {
        for line in NOTICE.lines().chain(SUMMARY.lines()) {
            let t = line.trim_start();
            assert!(!t.starts_with('<'), "raw HTML: {line}");
            assert!(!t.starts_with('|'), "a table: {line}");
            assert!(!t.contains("!["), "an image: {line}");
            assert!(
                !t.split_once(". ")
                    .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
                "a numbered list: {line}"
            );
        }
    }
}
