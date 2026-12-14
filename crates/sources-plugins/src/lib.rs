//! Source plugins that poll outside services (architecture §18.1, §18.2).
//!
//! Each plugin is glue over the plugin kit in `lodestar_sources`: a
//! manifest and policy, a config parser, the mapping from a parser's
//! items (`lodestar_sources_feeds`) to keys and claims, and a `run` loop
//! that sends HTTP only through `ctx.kit.http`. `README.md` is the
//! pattern every plugin here follows, with its recorded-fixture contract
//! tests.
//!
//! Plugins never build an HTTP client, never read credentials from their
//! config, and never put a credential in an error, a log line or a
//! `Debug` string.

use std::fmt;
use std::sync::Arc;

use lodestar_integrations::secret::Secret;
use lodestar_sources::BoxFuture;
use lodestar_sources::consent::SourceCredentials;
use lodestar_sources::egress::CredentialError;

pub mod academic;
pub mod anidb;
pub mod anilist;
pub mod archive_org;
pub mod arr;
pub mod catalogue;
pub mod clients;
pub mod discogs;
pub mod full_scrape;
pub mod igdb;
pub mod musicbrainz;
pub mod nyaa;
pub mod openlibrary;
pub mod predb;
pub mod prowlarr;
pub mod srrdb;
pub mod stashdb;
pub mod steam;
pub mod tmdb;
pub mod torrent_cache;
pub mod tpdb;
pub mod tvdb;
pub mod wikidata;

/// Where a plugin reads its stored credentials (SRC-4's per-source
/// store). Asked when the plugin starts, never per request.
pub trait Credentials: Send + Sync {
    /// `plugin`'s credential `name`, or `None` when none is stored.
    fn get<'a>(
        &'a self,
        plugin: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<Secret>, CredentialError>>;
}

impl Credentials for SourceCredentials {
    /// Reads on the blocking pool: the store is SQLite behind a mutex.
    fn get<'a>(
        &'a self,
        plugin: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<Secret>, CredentialError>> {
        let this = self.clone();
        let (plugin, name) = (plugin.to_owned(), name.to_owned());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || this.get(&plugin, &name))
                .await
                .map_err(|_| CredentialError)?
        })
    }
}

/// Fixed credentials, by name, for every plugin. For tests and fixtures
/// only: never wire it into the running app.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct StaticCredentials(Arc<Vec<(String, Secret)>>);

impl StaticCredentials {
    pub fn new(values: impl IntoIterator<Item = (&'static str, &'static str)>) -> Self {
        StaticCredentials(Arc::new(
            values
                .into_iter()
                .map(|(n, v)| (n.to_owned(), Secret::new(v)))
                .collect(),
        ))
    }
}

impl fmt::Debug for StaticCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StaticCredentials(***)")
    }
}

impl Credentials for StaticCredentials {
    fn get<'a>(
        &'a self,
        _: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<Secret>, CredentialError>> {
        let found = self
            .0
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| Secret::new(v.expose()));
        Box::pin(async move { Ok(found) })
    }
}

/// Reports a parsed page to the source's health (SRC-06): its counts and
/// why it ended early, as a fixed code. Nothing from the page itself.
///
/// `xml_body` is an RSS or Torznab page's body. When the parse kept and
/// skipped nothing and the page has no `<channel>` element, it isn't a
/// feed at all (an HTML maintenance, challenge or login page that parses
/// cleanly as XML), and is reported as [`Failure::NotAFeed`]
/// (`lodestar_sources::health::Failure`). A whole, empty feed has one.
pub(crate) fn report_parse(
    report: &lodestar_sources::Report,
    summary: &lodestar_sources_feeds::archive_org::Summary,
    xml_body: Option<&[u8]>,
) {
    use lodestar_sources_feeds::archive_org::Stop;
    let stop = summary.stop.map(|s| match s {
        Stop::Bytes => "bytes",
        Stop::NotUtf8 => "not_utf8",
        Stop::Doctype => "doctype",
        Stop::Depth => "depth",
        Stop::Elements => "elements",
        Stop::Items => "items",
        Stop::Malformed => "malformed",
        Stop::Namespaces => "namespaces",
    });
    let skipped = summary.skipped.total();
    report.parsed(summary.kept, skipped, stop);
    let channel = |b: &[u8]| b.windows(8).any(|w| w.eq_ignore_ascii_case(b"<channel"));
    if summary.kept == 0 && skipped == 0 && xml_body.is_some_and(|b| !channel(b)) {
        report.failed(lodestar_sources::health::Failure::NotAFeed);
    }
}
