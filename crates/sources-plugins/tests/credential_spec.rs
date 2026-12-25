//! Each plugin's declared credentials (`Policy::credentials`,
//! X-sources-api-spec) against what it actually reads and what the
//! credential store and `consent::need` accept. A plugin that asks for a
//! credential it doesn't declare, or declares one it never asks for or
//! can't be stored, fails here.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use lodestar_sources::consent::Secret;
use lodestar_sources::consent::{self, CredentialSpec};
use lodestar_sources::egress::CredentialError;
use lodestar_sources::enrich::{AdultEnricher, Query};
use lodestar_sources::testing::{FakeCtx, wait_for};
use lodestar_sources::{
    BoxFuture, Consent, Kit, Manifest, MemoryState, NoEgress, Policy, SourcePlugin, UserLimits,
};
use lodestar_sources_plugins::full_scrape::{StaticPrivateTrackers, SystemClock};
use lodestar_sources_plugins::prowlarr::{Config, Manager};
use lodestar_sources_plugins::{
    Credentials, StaticCredentials, academic, archive_org, arr, catalogue, clients, full_scrape,
    nyaa, prowlarr, stashdb, torrent_cache, tpdb, tvdb,
};
use lodestar_store::SourceId;

/// Remembers every name a plugin asks for, and has none of them.
#[derive(Default)]
struct Recording(Mutex<Vec<(String, String)>>);

impl Recording {
    fn asked(&self) -> BTreeSet<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, n)| n.clone())
            .collect()
    }
    fn plugins(&self) -> BTreeSet<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect()
    }
}

impl Credentials for Recording {
    fn get<'a>(
        &'a self,
        plugin: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<Secret>, CredentialError>> {
        self.0
            .lock()
            .unwrap()
            .push((plugin.to_string(), name.to_string()));
        Box::pin(async { Ok(None) })
    }
}

fn names(spec: &[CredentialSpec]) -> BTreeSet<String> {
    spec.iter().map(|c| c.name.to_string()).collect()
}

/// Runs a source plugin until it ends (it ends at once without its key).
async fn run_until_it_ends<P: SourcePlugin + 'static>(p: Arc<P>) -> String {
    let mut ctx = FakeCtx::new(&*p, SourceId::new(5).unwrap());
    let running = ctx.start(p);
    wait_for("the plugin to end", || running.is_finished()).await;
    running.stop().await.unwrap().result.unwrap_err().0
}

async fn lookup_once<E: AdultEnricher>(e: &E) -> String {
    let kit = Kit::new(
        Arc::new(MemoryState::new()),
        Arc::new(NoEgress),
        e.policy(),
        &UserLimits::default(),
    );
    let q = Query::name("Example.Studio.24.02.29.Synthetic.Scene.One.1080p").unwrap();
    e.lookup(&kit, &q).await.unwrap_err().0
}

/// Checks `spec` the way the API and the credential store will use it,
/// and that `asked`, what the plugin read, is exactly what it declares.
fn check(m: &Manifest, policy: &Policy, rec: &Recording) {
    let spec = policy.credentials;
    assert_eq!(consent::check_spec(m, spec), Ok(()), "{}", m.id);
    assert_eq!(rec.asked(), names(spec), "{}: read vs declared", m.id);
    // Only under its own id: a plugin never reads another's credentials.
    if !spec.is_empty() {
        assert_eq!(
            rec.plugins(),
            BTreeSet::from([m.id.to_string()]),
            "{}",
            m.id
        );
    }
    // Every required credential stored, `need` asks for nothing more.
    let required: Vec<String> = spec
        .iter()
        .filter(|c| c.required)
        .map(|c| c.name.to_string())
        .collect();
    if m.consent == Consent::Account && !required.is_empty() {
        assert_eq!(consent::need(m, None, &required), None, "{}", m.id);
    }
    // A credential is never a setting: at any depth, no settings field
    // shares a declared name and nothing is a secret (write-only).
    let schema: serde_json::Value = serde_json::from_str(policy.config_schema)
        .unwrap_or_else(|e| panic!("{}: the settings schema doesn't parse: {e}", m.id));
    let mut seen = Vec::new();
    no_secret_in(&schema, &names(spec), "", 0, &mut seen);
    assert!(seen.is_empty(), "{}: {seen:?}", m.id);
}

/// How deep [`no_secret_in`] walks; the plugins' schemas are far shallower.
const MAX_DEPTH: usize = 16;

/// Walks every object and list below `v`, whatever the keyword (so
/// `properties`, `items`, `additionalProperties`, `allOf`/`anyOf`/`oneOf`,
/// `$defs` and the rest are all covered), and records in `seen` each
/// `"writeOnly": true` and each property named as a declared credential,
/// by its path. Deeper than [`MAX_DEPTH`] is recorded too.
fn no_secret_in(
    v: &serde_json::Value,
    names: &BTreeSet<String>,
    path: &str,
    depth: usize,
    seen: &mut Vec<String>,
) {
    use serde_json::Value;
    if depth > MAX_DEPTH {
        seen.push(format!("{path}: deeper than {MAX_DEPTH}"));
        return;
    }
    match v {
        Value::Object(o) => {
            if o.get("writeOnly") == Some(&Value::Bool(true)) {
                seen.push(format!("{path}: write-only"));
            }
            if let Some(Value::Object(props)) = o.get("properties") {
                for k in props.keys().filter(|k| names.contains(*k)) {
                    seen.push(format!("{path}/properties/{k}: a credential"));
                }
            }
            for (k, c) in o {
                no_secret_in(c, names, &format!("{path}/{k}"), depth + 1, seen);
            }
        }
        Value::Array(a) => {
            for (i, c) in a.iter().enumerate() {
                no_secret_in(c, names, &format!("{path}/{i}"), depth + 1, seen);
            }
        }
        _ => {}
    }
}

/// The walk itself finds a nested secret, wherever it sits.
#[test]
fn the_schema_walk_finds_nested_secrets() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "caches": { "type": "array", "items": { "type": "object", "properties": {
                "token": { "type": "string", "writeOnly": true } } } },
            "either": { "anyOf": [{ "type": "string" }, { "writeOnly": true }] },
            "extra": { "additionalProperties": { "writeOnly": true } }
        },
        "allOf": [{ "properties": { "api_key": { "type": "string" } } }]
    });
    let mut seen = Vec::new();
    no_secret_in(
        &schema,
        &BTreeSet::from(["api_key".to_string()]),
        "",
        0,
        &mut seen,
    );
    seen.sort();
    assert_eq!(
        seen,
        [
            "/allOf/0/properties/api_key: a credential",
            "/properties/caches/items/properties/token: write-only",
            "/properties/either/anyOf/1: write-only",
            "/properties/extra/additionalProperties: write-only",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn prowlarr_reads_exactly_what_it_declares() {
    let rec = Arc::new(Recording::default());
    let config = Config::new("http://prowlarr.example:9696", Manager::Prowlarr, None).unwrap();
    let p = Arc::new(prowlarr::Prowlarr::new(config, rec.clone()));
    let e = run_until_it_ends(p.clone()).await;
    assert!(e.contains("no API key"), "{e}");
    check(p.manifest(), p.policy(), &rec);
    assert_eq!(
        names(p.policy().credentials),
        BTreeSet::from(["api_key".into()])
    );
}

#[tokio::test(start_paused = true)]
async fn the_enrichers_read_exactly_what_they_declare() {
    let rec = Arc::new(Recording::default());
    let t = tpdb::Tpdb::new(rec.clone());
    lookup_once(&t).await;
    check(AdultEnricher::manifest(&t), AdultEnricher::policy(&t), &rec);

    let rec = Arc::new(Recording::default());
    let s = stashdb::StashDb::new(rec.clone());
    lookup_once(&s).await;
    check(AdultEnricher::manifest(&s), AdultEnricher::policy(&s), &rec);

    // Discogs (ENR-discogs), an identifier with an Account credential.
    let rec = Arc::new(Recording::default());
    let d = lodestar_sources_plugins::discogs::Discogs::new(rec.clone());
    discogs_once(&d).await;
    use lodestar_sources::identify::Identifier;
    check(Identifier::manifest(&d), Identifier::policy(&d), &rec);
    // AniDB (ENR-anidb), an identifier with a client name and version.
    let rec = Arc::new(Recording::default());
    let a = lodestar_sources_plugins::anidb::AniDb::new(rec.clone());
    let kit = Kit::new(
        Arc::new(MemoryState::new()),
        Arc::new(NoEgress),
        lodestar_sources::identify::Identifier::policy(&a),
        &UserLimits::default(),
    );
    let q = lodestar_sources::identify::Query::new(
        "Synthetic Title",
        None,
        lodestar_sources::identify::MediaKind::Tv,
    )
    .unwrap();
    let _ = lodestar_sources::identify::Identifier::lookup(&a, &kit, &q).await;
    check(
        lodestar_sources::identify::Identifier::manifest(&a),
        lodestar_sources::identify::Identifier::policy(&a),
        &rec,
    );

    // IGDB (ENR-igdb), an identifier with two Account credentials.
    let rec = Arc::new(Recording::default());
    let g = lodestar_sources_plugins::igdb::Igdb::new(rec.clone());
    igdb_once(&g).await;
    check(Identifier::manifest(&g), Identifier::policy(&g), &rec);

    // TMDB (ENR-tmdb), an identifier with an Account credential.
    let rec = Arc::new(Recording::default());
    let t = lodestar_sources_plugins::tmdb::Tmdb::new(rec.clone());
    identify_once(&t).await;
    check(Identifier::manifest(&t), Identifier::policy(&t), &rec);
}

async fn igdb_once(i: &lodestar_sources_plugins::igdb::Igdb) -> String {
    use lodestar_sources::identify::{Identifier, MediaKind, Query};
    let kit = Kit::new(
        Arc::new(MemoryState::new()),
        Arc::new(NoEgress),
        i.policy(),
        &UserLimits::default(),
    );
    let q = Query::new("Synthetic Title", Some(2001), MediaKind::Game).unwrap();
    i.lookup(&kit, &q).await.unwrap_err().0
}

async fn discogs_once(d: &lodestar_sources_plugins::discogs::Discogs) -> String {
    use lodestar_sources::identify::{Identifier, MediaKind, Query};
    let kit = Kit::new(
        Arc::new(MemoryState::new()),
        Arc::new(NoEgress),
        d.policy(),
        &UserLimits::default(),
    );
    let q = Query::new(
        "Synthetic Artist - Synthetic Album",
        Some(2001),
        MediaKind::Music,
    )
    .unwrap();
    d.lookup(&kit, &q).await.unwrap_err().0
}

async fn identify_once<I: lodestar_sources::identify::Identifier>(i: &I) -> String {
    let kit = Kit::new(
        Arc::new(MemoryState::new()),
        Arc::new(NoEgress),
        i.policy(),
        &UserLimits::default(),
    );
    let q = lodestar_sources::identify::Query::new(
        "Synthetic Title",
        Some(2001),
        lodestar_sources::identify::MediaKind::Movie,
    )
    .unwrap();
    i.lookup(&kit, &q).await.unwrap_err().0
}

/// Steam (ENR-steam) reads its one declared key on a refresh.
#[tokio::test(start_paused = true)]
async fn steam_reads_exactly_what_it_declares() {
    use lodestar_sources::identify::{Identifier, MediaKind};
    let rec = Arc::new(Recording::default());
    let s = lodestar_sources_plugins::steam::Steam::new(rec.clone());
    let kit = Kit::new(
        Arc::new(MemoryState::new()),
        Arc::new(NoEgress),
        Identifier::policy(&s),
        &UserLimits::default(),
    );
    let q = lodestar_sources::identify::Query::new("Example Quest", None, MediaKind::Game).unwrap();
    assert!(s.lookup(&kit, &q).await.is_err());
    check(Identifier::manifest(&s), Identifier::policy(&s), &rec);
}

/// The rest are built without a credential store, so they can't read
/// one: each declares none. The download clients' credentials are
/// Settings → Integrations' and reach the plugin in its `ClientConfig`.
#[test]
fn plugins_without_a_credential_store_declare_none() {
    let (cache, _queue, _verified) =
        torrent_cache::TorrentCache::new(torrent_cache::Config::new::<&str>(&[]).unwrap());
    let scrape = full_scrape::FullScrape::unconfigured(
        Arc::new(StaticPrivateTrackers::none()),
        Arc::new(SystemClock::default()),
    );
    let own = |p: &dyn SourcePlugin| (p.manifest().clone(), *p.policy());
    let plugins: Vec<(Manifest, Policy)> = vec![
        own(&academic::Academic::new()),
        own(&archive_org::ArchiveOrg::new()),
        own(&arr::ArrWebhooks::new()),
        own(&clients::Clients::unconfigured()),
        own(&scrape),
        own(&nyaa::Nyaa::new()),
        own(&nyaa::Sukebei::new()),
        own(&cache),
    ];
    let mut plugins = plugins;
    // Wikidata (ENR-14) is an identifier with no credential store.
    let w = lodestar_sources_plugins::wikidata::Wikidata::new();
    plugins.push((
        lodestar_sources::identify::Identifier::manifest(&w).clone(),
        *lodestar_sources::identify::Identifier::policy(&w),
    ));
    let mb = lodestar_sources_plugins::musicbrainz::MusicBrainz::new();
    plugins.push((
        lodestar_sources::identify::Identifier::manifest(&mb).clone(),
        *lodestar_sources::identify::Identifier::policy(&mb),
    ));
    let srr = lodestar_sources_plugins::srrdb::Srrdb::new();
    plugins.push((
        lodestar_sources::identify::Identifier::manifest(&srr).clone(),
        *lodestar_sources::identify::Identifier::policy(&srr),
    ));
    // AniList (ENR-anilist) too.
    let al = lodestar_sources_plugins::anilist::AniList::new();
    plugins.push((
        lodestar_sources::identify::Identifier::manifest(&al).clone(),
        *lodestar_sources::identify::Identifier::policy(&al),
    ));
    // Open Library (ENR-ol) too.
    let ol = lodestar_sources_plugins::openlibrary::OpenLibrary::new();
    plugins.push((
        lodestar_sources::identify::Identifier::manifest(&ol).clone(),
        *lodestar_sources::identify::Identifier::policy(&ol),
    ));
    // PreDB (ENR-predb) too.
    let p = lodestar_sources_plugins::predb::PreDb::new();
    plugins.push((
        lodestar_sources::identify::Identifier::manifest(&p).clone(),
        *lodestar_sources::identify::Identifier::policy(&p),
    ));
    for (m, policy) in plugins {
        assert!(policy.credentials.is_empty(), "{}", m.id);
        check(&m, &policy, &Recording::default());
    }
}

/// A source whose settings can be written and that declares credentials
/// says which addresses those settings name
/// (`SourcePlugin::saved_addresses`), so its credentials outlive a change
/// of anything else. The catalogue's other plugins are enrichers, whose
/// settings can't be written: a new source has to be added here.
#[test]
fn a_source_with_settings_and_credentials_says_its_addresses() {
    let creds = || Arc::new(StaticCredentials::default());
    let (cache, _queue, _verified) =
        torrent_cache::TorrentCache::new(torrent_cache::Config::new::<&str>(&[]).unwrap());
    let scrape = full_scrape::FullScrape::unconfigured(
        Arc::new(StaticPrivateTrackers::none()),
        Arc::new(SystemClock::default()),
    );
    let sources: [&dyn SourcePlugin; 9] = [
        &academic::Academic::new(),
        &archive_org::ArchiveOrg::new(),
        &arr::ArrWebhooks::new(),
        &clients::Clients::unconfigured(),
        &scrape,
        &nyaa::Nyaa::new(),
        &nyaa::Sukebei::new(),
        &prowlarr::Prowlarr::unconfigured(creds()),
        &cache,
    ];
    for m in catalogue::manifests() {
        let listed = sources.iter().any(|p| p.manifest().id == m.id);
        assert!(
            listed || m.is(lodestar_sources::Kind::Enrichment),
            "{}",
            m.id
        );
    }
    let mut both = Vec::new();
    for p in sources {
        if p.config_editable() && !p.policy().credentials.is_empty() {
            assert!(p.saved_addresses(None).is_some(), "{}", p.manifest().id);
            both.push(p.manifest().id);
        }
    }
    assert_eq!(both, [prowlarr::ID]);
}

/// Every plugin in the catalogue is named here, so a new one has to be
/// added here.
#[test]
fn every_catalogued_plugin_is_checked() {
    let checked = [
        prowlarr::ID,
        tpdb::ID,
        stashdb::ID,
        academic::ID,
        archive_org::ID,
        arr::ID,
        clients::ID,
        full_scrape::ID,
        nyaa::ID,
        nyaa::SUKEBEI_ID,
        torrent_cache::ID,
        lodestar_sources_plugins::wikidata::ID,
        lodestar_sources_plugins::tmdb::ID,
        lodestar_sources_plugins::anidb::ID,
        lodestar_sources_plugins::discogs::ID,
        lodestar_sources_plugins::musicbrainz::ID,
        lodestar_sources_plugins::srrdb::ID,
        tvdb::ID,
        lodestar_sources_plugins::anilist::ID,
        lodestar_sources_plugins::openlibrary::ID,
        lodestar_sources_plugins::predb::ID,
        lodestar_sources_plugins::igdb::ID,
        lodestar_sources_plugins::steam::ID,
    ];
    let listed: BTreeSet<&str> = catalogue::manifests().map(|m| m.id).collect();
    assert_eq!(listed, BTreeSet::from(checked));
}

/// With its declared credential stored, an enricher gets past it: the
/// lookup goes on to its request, which `NoEgress` refuses, and fails
/// otherwise than it does with no key stored.
#[tokio::test(start_paused = true)]
async fn the_declared_names_are_the_ones_it_uses() {
    let stored = || Arc::new(StaticCredentials::new([("api_key", "abcdef0123456789")]));
    let none = || Arc::new(StaticCredentials::default());
    let with = lookup_once(&tpdb::Tpdb::new(stored())).await;
    let without = lookup_once(&tpdb::Tpdb::new(none())).await;
    assert_ne!(with, without, "tpdb: {with}");
    let with = lookup_once(&stashdb::StashDb::new(stored())).await;
    let without = lookup_once(&stashdb::StashDb::new(none())).await;
    assert_ne!(with, without, "stashdb: {with}");
    let token = || {
        Arc::new(StaticCredentials::new([(
            lodestar_sources_plugins::discogs::TOKEN,
            "fakeDiscogsToken0000",
        )]))
    };
    let d = lodestar_sources_plugins::discogs::Discogs::new;
    let with = discogs_once(&d(token())).await;
    let without = discogs_once(&d(none())).await;
    assert_ne!(with, without, "discogs: {with}");
    assert!(!with.contains("fakeDiscogsToken"), "{with}");
    use lodestar_sources_plugins::igdb::{CLIENT_ID, CLIENT_SECRET, Igdb};
    let both = || {
        Arc::new(StaticCredentials::new([
            (CLIENT_ID, "testclientid0"),
            (CLIENT_SECRET, "testclientsecret0"),
        ]))
    };
    let with = igdb_once(&Igdb::new(both())).await;
    let without = igdb_once(&Igdb::new(none())).await;
    assert_ne!(with, without, "igdb: {with}");
    assert!(!with.contains("testclient"), "{with}");
    let tmdb_token = || {
        Arc::new(StaticCredentials::new([(
            lodestar_sources_plugins::tmdb::TOKEN,
            "fake-tmdb-token.0000",
        )]))
    };
    let with = identify_once(&lodestar_sources_plugins::tmdb::Tmdb::new(tmdb_token())).await;
    let without = identify_once(&lodestar_sources_plugins::tmdb::Tmdb::new(none())).await;
    assert_ne!(with, without, "tmdb: {with}");
    assert!(!with.contains("fake-tmdb-token"), "{with}");
}

/// TheTVDB (ENR-tvdb), an Account identifier: it reads its API key and
/// its optional PIN, under its own id, and nothing else; with the key
/// stored it gets past it to its request, which `NoEgress` refuses.
#[tokio::test(start_paused = true)]
async fn tvdb_reads_exactly_what_it_declares() {
    use lodestar_sources::identify::{Identifier, MediaKind, Query};
    async fn once(t: &tvdb::Tvdb) -> String {
        let kit = Kit::new(
            Arc::new(MemoryState::new()),
            Arc::new(NoEgress),
            t.policy(),
            &UserLimits::default(),
        );
        let q = Query::new("Synthetic Series", Some(2008), MediaKind::Tv).unwrap();
        t.lookup(&kit, &q).await.unwrap_err().0
    }
    let rec = Arc::new(Recording::default());
    let t = tvdb::Tvdb::new(rec.clone());
    assert_eq!(once(&t).await, tvdb::NO_KEY);
    check(t.manifest(), t.policy(), &rec);
    assert_eq!(
        names(t.policy().credentials),
        BTreeSet::from(["api_key".into(), "pin".into()])
    );
    let stored = Arc::new(StaticCredentials::new([(
        "api_key",
        "00000000-fake-0000-0000-00000000fake",
    )]));
    let with = once(&tvdb::Tvdb::new(stored)).await;
    assert_eq!(with, tvdb::FAILED, "past the key, to the refused request");
}
