//! `GET /openapi.json` (§9): the OpenAPI 3.1 description of `/api/v1`,
//! built from the typed DTOs in [`crate::dto`] and each module's
//! `#[utoipa::path]` handlers. It's open (it holds no data).
//!
//! `lodestar`'s `openapi` binary writes the same document to
//! `web/src/lib/api/openapi.json`, which the web client's types are
//! generated from; CI fails if the committed copy drifts.

use std::sync::OnceLock;

use axum::Router;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use utoipa::openapi::path::Operation;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, SecurityRequirement, SecurityScheme};
use utoipa::openapi::{ContentBuilder, OpenApi as Doc, RefOr, ResponseBuilder, ServerBuilder};
use utoipa::{Modify, OpenApi};

use crate::ApiState;
use crate::auth::COOKIE;
use crate::dto::error::ErrorEnvelope;

/// What the binary nests the router under.
pub const PREFIX: &str = "/api/v1";
/// The session cookie's security scheme.
const SESSION: &str = "session";
/// An API key's security scheme (§12, `docs/decisions/2026-10-23-B12.md`).
const API_KEY: &str = "api_key";
/// The operations an API key with the `search` scope reaches besides a
/// session (APISEC-01): reads only, since a key never writes.
const KEY_SEARCH: [(&str, &str); 5] = [
    ("get", "/parse"),
    ("get", "/search"),
    ("get", "/facets"),
    ("get", "/torrents/{hash}"),
    ("get", "/torrents/{hash}/files"),
];
/// Paths that need no session.
const OPEN: [&str; 7] = [
    "/auth",
    "/setup",
    "/setup/token",
    "/login",
    "/logout",
    "/legal/notice",
    "/openapi.json",
];

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Lodestar API",
        description = "Every node is a new discovery. The JSON API under `/api/v1` (architecture §9): \
            errors are always the `Error` envelope, and every path but the auth ones and this \
            document needs a session (its cookie, and the `X-Lodestar-Page` header with the \
            `page_value` signing in answered with), and the search reads also take an API key \
            (`api_key`).",
    ),
    paths(openapi_json),
    components(schemas(ErrorEnvelope)),
    tags(
        (name = "auth", description = "First-run setup, login, sessions (§12) and the Legal Notice."),
        (name = "search", description = "The query language and search (§8)."),
        (name = "torrents", description = "One torrent's details and files."),
        (name = "filters", description = "Filtering and safety (§20)."),
        (name = "classify", description = "Classification rules and corrections (§20.9)."),
        (name = "discover", description = "Newest, Rising and Recently resolved (§10.7)."),
        (name = "settings", description = "The runtime settings registry (§10.10, §11)."),
        (name = "crawler", description = "Stats, the crawler's controls, sources and the network check (§9, §10.9, §18.8)."),
        (name = "events", description = "The live server-sent event stream (§9)."),
        (name = "library", description = "Your marks, collections and alerts (§7, §10.5, §10.8)."),
        (name = "logs", description = "What gets logged: events, data kinds and outputs (§12.1)."),
        (name = "meta", description = "This document."),
    ),
    modifiers(&Envelope)
)]
struct Base;

/// The whole document: the base plus one line per module, as
/// [`crate::router`] merges their routes.
pub fn document() -> Doc {
    let mut doc = Base::openapi();
    for (_, part) in parts() {
        doc.merge(part);
    }
    finish(&mut doc);
    doc
}

/// Each module's part of the document, in merge order. A merge keeps the
/// first schema of a name and silently drops a later one, so the tests
/// check that no two parts disagree on one.
fn parts() -> Vec<(&'static str, Doc)> {
    // Add a module, add one line.
    vec![
        ("auth", crate::auth::ApiDoc::openapi()),
        ("search", crate::search::ApiDoc::openapi()),
        ("facets", crate::facets::ApiDoc::openapi()),
        ("suggest", crate::suggest::ApiDoc::openapi()),
        ("torrents", crate::torrents::ApiDoc::openapi()),
        ("upload", crate::upload::ApiDoc::openapi()),
        ("filters", crate::filters::ApiDoc::openapi()),
        ("settings", crate::settings::ApiDoc::openapi()),
        ("ops", crate::ops::ApiDoc::openapi()),
        ("compare", crate::compare::ApiDoc::openapi()),
        ("discover", crate::discover::ApiDoc::openapi()),
        ("insights", crate::insights::ApiDoc::openapi()),
        (
            "insights_workers",
            crate::insights_workers::ApiDoc::openapi(),
        ),
        ("digest", crate::digest::ApiDoc::openapi()),
        ("events", crate::events::ApiDoc::openapi()),
        ("keys", crate::keys::ApiDoc::openapi()),
        ("user_items", crate::user_items::ApiDoc::openapi()),
        ("collections", crate::collections::ApiDoc::openapi()),
        ("saved", crate::saved::ApiDoc::openapi()),
        ("export", crate::export::ApiDoc::openapi()),
        ("jobs", crate::jobs::ApiDoc::openapi()),
        ("system", crate::system::ApiDoc::openapi()),
        ("updates", crate::updates::ApiDoc::openapi()),
        ("alerts", crate::alerts::ApiDoc::openapi()),
        ("logs", crate::logs::ApiDoc::openapi()),
        ("webhooks", crate::webhooks::ApiDoc::openapi()),
        ("workers", crate::workers::ApiDoc::openapi()),
        ("companions", crate::companions::ApiDoc::openapi()),
        (
            "companions_guided",
            crate::companions_guided::ApiDoc::openapi(),
        ),
    ]
}

/// The document as served and committed: pretty-printed, keys in a
/// stable order, a trailing newline.
pub fn json() -> String {
    let mut text = serde_json::to_string_pretty(&document()).expect("the document serializes");
    text.push('\n');
    text
}

/// The security scheme and the error response every operation shares.
struct Envelope;

impl Modify for Envelope {
    fn modify(&self, doc: &mut Doc) {
        let components = doc.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            SESSION,
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                COOKIE,
                "The session cookie `/setup`, `/login` and `/password` set. HttpOnly, SameSite=Strict. \
                 Send it with `X-Lodestar-Page`: the `page_value` the same answer carried.",
            ))),
        );
        components.add_security_scheme(
            API_KEY,
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::with_description(
                "X-Api-Key",
                "An API key from Settings → Security (`lsk_…`), on the operations that list \
                 this scheme: as `X-Api-Key`, `Authorization: Bearer`, or the `apikey` query \
                 parameter. A key reads only (GET), needs the scope the operation's requirement \
                 lists (`403 key_scope` otherwise), and never sees a private, \
                 hidden, unverified, imported or Adult torrent.",
            ))),
        );
        components.responses.insert(
            "Error".to_string(),
            RefOr::T(
                ResponseBuilder::new()
                    .description(
                        "Any failure: the error envelope. `error.code` is stable; branch on it.",
                    )
                    .content(
                        "application/json",
                        ContentBuilder::new()
                            .schema(Some(RefOr::Ref(utoipa::openapi::Ref::from_schema_name(
                                "ErrorEnvelope",
                            ))))
                            .build(),
                    )
                    .build(),
            ),
        );
        doc.servers = Some(vec![ServerBuilder::new().url(PREFIX).build()]);
        // utoipa fills the license from Cargo's, which the workspace
        // doesn't set; an empty name isn't a license.
        doc.info.license = None;
    }
}

/// Once every module is merged: each operation's `default` response is
/// the error envelope, and every one outside [`OPEN`] needs a session,
/// or, on [`KEY_SEARCH`], an API key with the `search` scope instead.
fn finish(doc: &mut Doc) {
    for (path, item) in doc.paths.paths.iter_mut() {
        let open = OPEN.contains(&path.as_str());
        for (method, op) in operations(item) {
            op.responses.responses.insert(
                "default".to_string(),
                RefOr::Ref(utoipa::openapi::Ref::from_response_name("Error")),
            );
            let mut security = Vec::new();
            if !open {
                security.push(SecurityRequirement::new::<_, _, &str>(SESSION, []));
            }
            if KEY_SEARCH.contains(&(method, path.as_str())) {
                security.push(SecurityRequirement::new(API_KEY, ["search"]));
            }
            op.security = Some(security);
        }
    }
}

fn operations(
    item: &mut utoipa::openapi::PathItem,
) -> impl Iterator<Item = (&'static str, &mut Operation)> {
    [
        ("get", item.get.as_mut()),
        ("put", item.put.as_mut()),
        ("post", item.post.as_mut()),
        ("delete", item.delete.as_mut()),
        ("options", item.options.as_mut()),
        ("head", item.head.as_mut()),
        ("patch", item.patch.as_mut()),
        ("trace", item.trace.as_mut()),
    ]
    .into_iter()
    .filter_map(|(m, op)| Some((m, op?)))
}

pub fn routes() -> Router<ApiState> {
    Router::new().route("/openapi.json", get(openapi_json))
}

/// This document.
#[utoipa::path(
    operation_id = "getOpenApi",
    get,
    path = "/openapi.json",
    tag = "meta",
    responses((status = 200, description = "The OpenAPI 3.1 document.", content_type = "application/json", body = Object))
)]
pub(crate) async fn openapi_json() -> impl IntoResponse {
    static JSON: OnceLock<String> = OnceLock::new();
    (
        [(header::CONTENT_TYPE, "application/json")],
        JSON.get_or_init(json).as_str(),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use utoipa::ToSchema;

    use super::*;

    /// "Alert" is the one noun for a search Lodestar keeps running
    /// (`docs/ui-glossary.md` §1 and §4): the API docs never say "saved
    /// search". The `/saved-searches` paths are contract and stay, so
    /// they are the only place the words may appear; identifiers such as
    /// `saved_search` and `SavedSearchView` don't match either way.
    #[test]
    fn the_api_docs_never_say_a_retired_noun() {
        let text = json().to_lowercase().replace("/saved-searches", "");
        for retired in ["saved search", "saved-search"] {
            let hits: Vec<&str> = text.lines().filter(|l| l.contains(retired)).collect();
            assert!(hits.is_empty(), "{retired:?} in the API docs: {hits:#?}");
        }
    }

    /// Component names that two parts define differently, with the parts.
    fn collisions(parts: &[(&'static str, Doc)]) -> Vec<String> {
        let mut seen: BTreeMap<&str, (&str, serde_json::Value)> = BTreeMap::new();
        let mut found = Vec::new();
        for (module, part) in parts {
            let Some(components) = &part.components else {
                continue;
            };
            for (name, schema) in &components.schemas {
                let schema = serde_json::to_value(schema).expect("a schema serializes");
                match seen.get(name.as_str()) {
                    Some((first, earlier)) if *earlier != schema => {
                        found.push(format!("{name}: {first} and {module}"));
                    }
                    Some(_) => {}
                    None => {
                        seen.insert(name, (module, schema));
                    }
                }
            }
        }
        found
    }

    /// #255: `DiscoverResponse` and `HistogramBin` were each defined twice,
    /// and `openapi.json` kept only the first. A type shared by several
    /// modules is fine; two shapes under one name aren't.
    #[test]
    fn no_two_modules_register_one_component_name_differently() {
        let mut all = vec![("base", Base::openapi())];
        all.extend(parts());
        assert_eq!(collisions(&all), Vec::<String>::new());
    }

    #[test]
    fn the_guard_catches_a_collision() {
        #[derive(ToSchema)]
        #[allow(dead_code)]
        struct Bin {
            lo: u32,
        }
        mod other {
            #[derive(utoipa::ToSchema)]
            #[allow(dead_code)]
            pub struct Bin {
                pub lo: f64,
            }
        }
        #[derive(OpenApi)]
        #[openapi(components(schemas(Bin)))]
        struct A;
        #[derive(OpenApi)]
        #[openapi(components(schemas(other::Bin)))]
        struct B;
        assert_eq!(
            collisions(&[
                ("a", A::openapi()),
                ("b", B::openapi()),
                ("c", A::openapi())
            ]),
            ["Bin: a and b"]
        );
        assert!(collisions(&[("a", A::openapi()), ("c", A::openapi())]).is_empty());
    }
}
