//! The politeness audit (M8-POL; architecture §18.1, §18.4, §18.9):
//! every source plugin compiled into this crate, cap by cap, run through
//! its own code path against a mock server. The table in
//! `docs/gates/v1/audits/politeness.md` names one test here for each row.
//!
//! **The mock server** sits where every plugin's traffic leaves it: the
//! [`Fetch`] behind its kit's [`Client`](lodestar_sources::Client), the
//! seam its contract tests replay fixtures on. A plugin under audit has the
//! limiter its policy gives it (`FakeCtx::with_limits`, or
//! `Kit::with_limiter` for a lookup plugin), and the mock answers from the
//! plugin's own recorded fixtures, or with the failure a row scripts. It
//! records when each request arrived, so every row reads the plugin's
//! real pacing. Nothing touches the network.
//!
//! **Time.** Every test runs on tokio's paused clock, so a day of polls
//! takes no real time. Waits are conditions with a real-time deadline of
//! [`DEADLINE`] (standards §2), never a fixed sleep. The clock steps the
//! waits take only decide how often a condition is checked: every
//! assertion reads the times the mock recorded. The mock's answer time
//! and `full_scrape_restart`'s hour between runs move the paused clock
//! too; neither waits on real time.
//!
//! **The rows.** For every plugin that sends HTTP:
//! - `<id>_backoff`: a run of 5xx, 429 and 503 answers without
//!   `Retry-After` spaces the next requests by the exponential back-off,
//!   until the back-off alone keeps the plugin away longer than its poll
//!   interval would;
//! - `<id>_retry_after`: a 429 and a 503 with `Retry-After` longer than the
//!   poll interval keep every request away until it has passed, and then
//!   the plugin comes back;
//! - for a polling plugin, `<id>_poll`: polls of one unit are at least the
//!   poll interval apart, and no more requests are in flight at once than
//!   its agents;
//! - `<id>_rate`: requests to each host fit the declared per-host token
//!   bucket. Only where a plugin sends more than one request to a host
//!   within its poll interval: elsewhere the poll interval is the
//!   stricter cap and the bucket never binds;
//! - for an identify plugin, `identify_intervals` and `identify_pacing`:
//!   the identify runtime sets the plugin's own interval at least, and,
//!   running, asks it no faster.
//!
//! Each rate, back-off and `Retry-After` row, and each poll row but the
//! download clients' and the torrent caches' (which also wait on their
//! own), fails when the limiter's part it audits is taken out. Caps a
//! plugin keeps itself (Internet Archive's pages a poll, Prowlarr's
//! agents, the full scrape's daily quota, restart and night window,
//! AniDB's daily title list) have rows of their own.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_integrations::clients::ClientConfig;
use lodestar_integrations::secret::Secret;
use lodestar_metainfo::InfoHash;
use lodestar_sources::enrich::{self, AdultEnricher};
use lodestar_sources::http::{HostState, MAX_RETRY_AFTER, host_key};
use lodestar_sources::identify::{self, Identifier, MIN_INTERVAL_FLOOR, MediaKind};
use lodestar_sources::testing::{Exchange, FakeCtx, parse_exchange};
use lodestar_sources::{
    Backoff, BoxFuture, Fetch, HostLimiter, HostRate, HttpError, Kit, Limits, MemoryState, Policy,
    Request, Response, Schedule, SourcePlugin, UserLimits, Window,
};
use lodestar_sources_plugins::full_scrape::{self, FullScrape, StaticPrivateTrackers, TokioClock};
use lodestar_sources_plugins::prowlarr::{self, Manager, Prowlarr};
use lodestar_sources_plugins::torrent_cache::{self, Lookup, Queue, Recheck, TorrentCache, Why};
use lodestar_sources_plugins::{
    Credentials, StaticCredentials, academic, anidb, anilist, archive_org, arr, catalogue, clients,
    discogs, igdb, musicbrainz, nyaa, openlibrary, predb, srrdb, stashdb, steam, tmdb, tpdb, tvdb,
    wikidata,
};
use lodestar_store::SourceId;
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// How long any wait here may take in real time before the test fails.
/// Well over standards §2's 10 s, for the slowest CI runner.
const DEADLINE: Duration = Duration::from_secs(30);

/// The mock server's latency: long enough that requests sent together
/// overlap, so the concurrency checks see them.
const LATENCY: Duration = Duration::from_secs(2);

// ---------------------------------------------------------------------
// The declared caps, as the audit table gives them.
// ---------------------------------------------------------------------

/// One plugin's declared politeness (its `Policy`), as the audit's table
/// lists it. `declared_caps_match_the_audit_table` holds every plugin to
/// its row, so the table can't drift from the code.
struct Declared {
    id: &'static str,
    /// `min_poll_interval`, seconds.
    poll: u64,
    /// `per_host`: one request per this many milliseconds, with a burst.
    host_ms: u64,
    burst: u32,
    /// `backoff`: base and ceiling, seconds.
    backoff: (u64, u64),
    /// `max_full_scrapes_per_day`.
    scrapes: u32,
    /// The default schedule windows, minutes past local midnight.
    schedule: &'static [(u16, u16)],
    max_agents: u32,
}

const fn row(
    id: &'static str,
    poll: u64,
    host_ms: u64,
    burst: u32,
    backoff: (u64, u64),
) -> Declared {
    Declared {
        id,
        poll,
        host_ms,
        burst,
        backoff,
        scrapes: 0,
        schedule: &[],
        max_agents: 1,
    }
}

const H6: u64 = 6 * 3600;
/// The strict default poll interval (`Caps::STRICT`), which a lookup
/// plugin keeps: it never polls.
const STRICT_POLL: u64 = 15 * 60;

const TABLE: &[Declared] = &[
    row(academic::ID, 3600, 5_000, 1, (60, H6)),
    row(anidb::ID, STRICT_POLL, 2_000, 1, (600, H6)),
    row(anilist::ID, STRICT_POLL, 2_000, 1, (60, H6)),
    row(archive_org::ID, 3600, 1_000, 1, (60, H6)),
    // Webhooks: it sends nothing, and declares nothing.
    row(arr::ID, STRICT_POLL, 10_000, 1, (30, H6)),
    row(clients::ID, 60, 1_000, 4, (60, 3600)),
    row(discogs::ID, STRICT_POLL, 2_400, 1, (60, H6)),
    Declared {
        scrapes: 1,
        schedule: &[(60, 420)],
        ..row(full_scrape::ID, 86_400, 60_000, 1, (3600, 86_400))
    },
    row(igdb::ID, STRICT_POLL, 1_000, 1, (60, H6)),
    row(musicbrainz::ID, STRICT_POLL, 1_000, 1, (60, H6)),
    row(nyaa::ID, 300, 5_000, 1, (60, H6)),
    row(nyaa::SUKEBEI_ID, 300, 5_000, 1, (60, H6)),
    row(openlibrary::ID, STRICT_POLL, 1_000, 1, (60, H6)),
    row(predb::ID, STRICT_POLL, 2_000, 1, (60, H6)),
    row(prowlarr::ID, 900, 2_000, 2, (60, H6)),
    row(srrdb::ID, STRICT_POLL, 10_000, 1, (60, H6)),
    row(stashdb::ID, STRICT_POLL, 1_000, 1, (60, H6)),
    row(steam::ID, STRICT_POLL, 1_000, 1, (60, H6)),
    // 10 a second, which the global floor (one a second) tightens.
    row(tmdb::ID, STRICT_POLL, 100, 1, (60, H6)),
    row(torrent_cache::ID, 60, 10_000, 1, (60, H6)),
    row(tpdb::ID, STRICT_POLL, 1_000, 1, (60, H6)),
    row(tvdb::ID, STRICT_POLL, 1_000, 1, (60, H6)),
    row(wikidata::ID, STRICT_POLL, 1_000, 1, (60, H6)),
];

fn creds(values: &[(&'static str, &'static str)]) -> Arc<StaticCredentials> {
    Arc::new(StaticCredentials::new(values.iter().copied()))
}

/// Every plugin's policy, from the plugin itself.
fn policies() -> Vec<(&'static str, Policy)> {
    let none = || creds(&[]);
    let (cache, _queue, _verified) =
        TorrentCache::new(torrent_cache::Config::new::<&str>(&[]).unwrap());
    let scrape = FullScrape::unconfigured(
        Arc::new(StaticPrivateTrackers::none()),
        Arc::new(TokioClock::starting_at(0)),
    );
    vec![
        (academic::ID, *academic::Academic::new().policy()),
        (anidb::ID, *Identifier::policy(&anidb::AniDb::new(none()))),
        (anilist::ID, *Identifier::policy(&anilist::AniList::new())),
        (archive_org::ID, *archive_org::ArchiveOrg::new().policy()),
        (arr::ID, *arr::ArrWebhooks::new().policy()),
        (clients::ID, *clients::Clients::unconfigured().policy()),
        (
            discogs::ID,
            *Identifier::policy(&discogs::Discogs::new(none())),
        ),
        (full_scrape::ID, *scrape.policy()),
        (igdb::ID, *Identifier::policy(&igdb::Igdb::new(none()))),
        (
            musicbrainz::ID,
            *Identifier::policy(&musicbrainz::MusicBrainz::new()),
        ),
        (nyaa::ID, *nyaa::Nyaa::new().policy()),
        (nyaa::SUKEBEI_ID, *nyaa::Sukebei::new().policy()),
        (
            openlibrary::ID,
            *Identifier::policy(&openlibrary::OpenLibrary::new()),
        ),
        (predb::ID, *Identifier::policy(&predb::PreDb::new())),
        (prowlarr::ID, *Prowlarr::unconfigured(none()).policy()),
        (srrdb::ID, *Identifier::policy(&srrdb::Srrdb::new())),
        (
            stashdb::ID,
            *AdultEnricher::policy(&stashdb::StashDb::new(none())),
        ),
        (steam::ID, *Identifier::policy(&steam::Steam::new(none()))),
        (tmdb::ID, *Identifier::policy(&tmdb::Tmdb::new(none()))),
        (torrent_cache::ID, *cache.policy()),
        (tpdb::ID, *AdultEnricher::policy(&tpdb::Tpdb::new(none()))),
        (tvdb::ID, *Identifier::policy(&tvdb::Tvdb::new(none()))),
        (
            wikidata::ID,
            *Identifier::policy(&wikidata::Wikidata::new()),
        ),
    ]
}

/// The audit covers every plugin in the build: a new one fails here until
/// it has a row in the table. Its rows of tests are the reviewer's to
/// ask for.
#[test]
fn the_audit_covers_every_plugin_in_the_catalogue() {
    let mut audited: Vec<&str> = TABLE.iter().map(|d| d.id).collect();
    let mut built: Vec<&str> = catalogue::manifests().map(|m| m.id).collect();
    let mut with_policy: Vec<&str> = policies().into_iter().map(|(id, _)| id).collect();
    audited.sort_unstable();
    built.sort_unstable();
    with_policy.sort_unstable();
    assert_eq!(audited, built);
    assert_eq!(with_policy, built);
}

/// Each plugin declares exactly the caps the audit table lists, and the
/// limits it runs under, with no user setting, are those caps raised to
/// the global floors.
#[test]
fn declared_caps_match_the_audit_table() {
    let policies: HashMap<_, _> = policies().into_iter().collect();
    for d in TABLE {
        let p = &policies[d.id];
        let c = &p.caps;
        let id = d.id;
        assert_eq!(c.min_poll_interval, secs(d.poll), "{id}: poll interval");
        assert_eq!(
            c.per_host,
            HostRate {
                interval: Duration::from_millis(d.host_ms),
                burst: d.burst
            },
            "{id}: per-host rate"
        );
        assert_eq!(
            c.backoff,
            Backoff {
                base: secs(d.backoff.0),
                max: secs(d.backoff.1)
            },
            "{id}: back-off"
        );
        assert_eq!(c.max_full_scrapes_per_day, d.scrapes, "{id}: full scrapes");
        let windows: Vec<(u16, u16)> = p.schedule.0.iter().map(|w| (w.start, w.end)).collect();
        assert_eq!(windows, d.schedule, "{id}: schedule");
        assert_eq!(p.max_agents, d.max_agents, "{id}: agents");
        let l = p.limits(&UserLimits::default());
        assert!(l.within(c), "{id}: its limits loosen a cap");
        assert_eq!(l, l.floored(), "{id}: its limits are under a floor");
    }
}

/// The global floors hold every plugin, whatever it declares: TMDB
/// declares ten requests a second and runs at one.
#[test]
fn the_global_floors_hold_every_plugin() {
    use lodestar_sources::floors;
    assert_eq!(floors::HOST_INTERVAL, secs(1));
    assert_eq!(floors::MAX_BURST, 4);
    assert_eq!(floors::POLL_INTERVAL, secs(60));
    assert_eq!(floors::BACKOFF_BASE, secs(1));
    assert_eq!(floors::FULL_SCRAPES_PER_DAY, 1);
    for (id, p) in policies() {
        let l = limits(&p);
        assert!(l.per_host.interval >= secs(1), "{id}: per-host interval");
        assert!(l.per_host.burst <= 4, "{id}: burst");
        assert!(l.poll_interval >= secs(60), "{id}: poll interval");
        assert!(l.backoff.base >= secs(1), "{id}: back-off base");
        assert!(l.max_full_scrapes_per_day <= 1, "{id}: full scrapes");
    }
    let tmdb = policies()
        .into_iter()
        .find(|(id, _)| *id == tmdb::ID)
        .unwrap()
        .1;
    assert_eq!(tmdb.caps.per_host.interval, Duration::from_millis(100));
    assert_eq!(
        limits(&tmdb).per_host,
        HostRate {
            interval: secs(1),
            burst: 1
        }
    );
}

/// No user setting loosens a cap: the loosest settings there are still
/// give each plugin its declared caps (or the floors, where stricter).
#[test]
fn no_user_setting_loosens_any_plugins_caps() {
    let loosest = UserLimits {
        poll_interval: Some(Duration::ZERO),
        per_host: Some(HostRate {
            interval: Duration::ZERO,
            burst: u32::MAX,
        }),
        max_full_scrapes_per_day: Some(u32::MAX),
        backoff: Some(Backoff {
            base: Duration::ZERO,
            max: Duration::ZERO,
        }),
    };
    for (id, p) in policies() {
        assert_eq!(
            p.limits(&loosest),
            p.limits(&UserLimits::default()),
            "{id}: a setting loosened its caps"
        );
    }
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

/// The limits a plugin runs under with no user setting.
fn limits(p: &Policy) -> Limits {
    p.limits(&UserLimits::default())
}

// ---------------------------------------------------------------------
// The mock server.
// ---------------------------------------------------------------------

/// What the mock answers when the row doesn't script a failure.
type Base = Arc<dyn Fn(&Request) -> Result<Response, HttpError> + Send + Sync>;

/// How a request is grouped into the unit its pacing applies to.
type UnitOf = fn(&Request) -> String;

fn by_url(r: &Request) -> String {
    format!("{} {}", r.method.as_str(), r.url)
}

fn by_host(r: &Request) -> String {
    r.host().expect("a request with a host")
}

/// The failures a row scripts. They apply to the unit of the run's
/// first request (the first poll's unit, or a lookup's first request).
#[derive(Clone)]
enum Script {
    Normal,
    /// Every request to the unit, answered by these in turn.
    FailUnit(Vec<Response>),
    /// The unit's `n`th request (from 0), answered with this.
    Nth(BTreeMap<usize, Response>),
}

#[derive(Debug, Clone)]
struct Seen {
    at: Instant,
    host: String,
    unit: String,
}

struct Mock {
    base: Base,
    unit_of: UnitOf,
    script: Script,
    latency: Duration,
    seen: Mutex<Vec<Seen>>,
    /// The unit the script applies to, once the first request it fits
    /// names it.
    target: Mutex<Option<String>>,
    /// Which units may be the scripted one: all, or those whose name
    /// holds this (a lookup's own request, not its sign-in).
    aim: Option<&'static str>,
    in_flight: AtomicUsize,
    most_in_flight: AtomicUsize,
}

impl Mock {
    fn new(base: Base, unit_of: UnitOf, script: Script, latency: Duration) -> Arc<Mock> {
        Mock::aimed(base, unit_of, script, latency, None)
    }

    fn aimed(
        base: Base,
        unit_of: UnitOf,
        script: Script,
        latency: Duration,
        aim: Option<&'static str>,
    ) -> Arc<Mock> {
        Arc::new(Mock {
            aim,
            base,
            unit_of,
            script,
            latency,
            seen: Mutex::default(),
            target: Mutex::default(),
            in_flight: AtomicUsize::new(0),
            most_in_flight: AtomicUsize::new(0),
        })
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn target(&self) -> Option<String> {
        self.target.lock().unwrap().clone()
    }

    /// When each request to the scripted unit arrived.
    fn unit_times(&self) -> Vec<Instant> {
        let Some(unit) = self.target() else {
            return Vec::new();
        };
        self.seen()
            .into_iter()
            .filter(|s| s.unit == unit)
            .map(|s| s.at)
            .collect()
    }

    /// The scripted unit's host.
    fn target_host(&self) -> String {
        let unit = self.target().expect("a scripted unit");
        self.seen()
            .into_iter()
            .find(|s| s.unit == unit)
            .map(|s| s.host)
            .unwrap()
    }

    /// When each request to `host` arrived, from `from` on.
    fn host_times_from(&self, host: &str, from: Instant) -> Vec<Instant> {
        self.seen()
            .into_iter()
            .filter(|s| s.host == host && s.at >= from)
            .map(|s| s.at)
            .collect()
    }

    /// When each request arrived, by host.
    fn by_host(&self) -> BTreeMap<String, Vec<Instant>> {
        let mut out: BTreeMap<String, Vec<Instant>> = BTreeMap::new();
        for s in self.seen() {
            out.entry(s.host).or_default().push(s.at);
        }
        out
    }

    /// What the server saw, for a failure message: the scripted unit,
    /// and how many requests each unit got.
    fn summary(&self) -> String {
        let mut units: BTreeMap<String, usize> = BTreeMap::new();
        for s in self.seen() {
            *units.entry(s.unit).or_default() += 1;
        }
        format!(
            "{} requests; scripted unit {:?}; by unit {units:?}",
            self.count(),
            self.target()
        )
    }

    fn most_in_flight(&self) -> usize {
        self.most_in_flight.load(Ordering::SeqCst)
    }

    fn answer(&self, req: &Request) -> Result<Response, HttpError> {
        let unit = (self.unit_of)(req);
        let n = {
            let mut seen = self.seen.lock().unwrap();
            let mut target = self.target.lock().unwrap();
            if target.is_none() && self.aim.is_none_or(|a| unit.contains(a)) {
                *target = Some(unit.clone());
            }
            let n = target
                .as_ref()
                .filter(|t| **t == unit)
                .map(|t| seen.iter().filter(|s| &s.unit == t).count());
            seen.push(Seen {
                at: Instant::now(),
                host: req.host().expect("a request with a host"),
                unit: unit.clone(),
            });
            n
        };
        let scripted = n.and_then(|n| match &self.script {
            Script::Normal => None,
            Script::FailUnit(answers) => Some(answers[n % answers.len()].clone()),
            Script::Nth(answers) => answers.get(&n).cloned(),
        });
        scripted.map_or_else(|| (self.base)(req), Ok)
    }
}

/// Counts a request in flight until dropped, so a request the plugin
/// abandons isn't counted for ever.
struct InFlight<'a>(&'a AtomicUsize);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Fetch for Mock {
    fn fetch<'a>(&'a self, req: &'a Request) -> BoxFuture<'a, Result<Response, HttpError>> {
        Box::pin(async move {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            let _guard = InFlight(&self.in_flight);
            self.most_in_flight.fetch_max(now, Ordering::SeqCst);
            let answer = self.answer(req);
            if !self.latency.is_zero() {
                // The server taking its time to answer; the clock is
                // paused, so this costs no real time.
                tokio::time::sleep(self.latency).await;
            }
            answer
        })
    }
}

fn status(code: u16, retry_after: Option<u64>) -> Response {
    Response {
        status: code,
        headers: retry_after
            .map(|s| vec![("Retry-After".to_owned(), s.to_string())])
            .unwrap_or_default(),
        body: Vec::new(),
    }
}

/// Failures with no `Retry-After`: each backs the unit off.
fn failures() -> Script {
    Script::FailUnit(vec![
        status(500, None),
        status(429, None),
        status(503, None),
    ])
}

/// A 429 on the unit's first request and a 503 on its third, each with
/// its own `Retry-After`; its others are answered normally.
fn retry_afters(first: Duration, third: Duration) -> Script {
    Script::Nth(BTreeMap::from([
        (0, status(429, Some(first.as_secs()))),
        (2, status(503, Some(third.as_secs()))),
    ]))
}

fn fixture_dir(plugin: &str, case: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(plugin)
        .join(case)
}

/// A case directory's recorded exchanges.
fn exchanges(dir: &Path) -> Vec<Exchange> {
    let mut heads: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "http"))
        .collect();
    heads.sort();
    heads
        .into_iter()
        .map(|h| {
            let head = std::fs::read_to_string(&h).unwrap();
            let opt = |p: PathBuf| std::fs::read(p).unwrap_or_default();
            parse_exchange(
                &head,
                opt(h.with_extension("body")),
                opt(h.with_extension("req.body")),
            )
            .unwrap()
        })
        .collect()
}

/// Answers each request with the first recorded exchange that matches it
/// (method, URL and body, or failing that method and URL), as often as
/// it's asked; anything else gets a 404, which no pacing counts.
fn recorded(plugin: &str, case: &str) -> Base {
    let ex = exchanges(&fixture_dir(plugin, case));
    Arc::new(move |req: &Request| {
        let same = |e: &&Exchange| e.request.method == req.method && e.request.url == req.url;
        let hit = ex
            .iter()
            .filter(same)
            .find(|e| e.request.body == req.body)
            .or_else(|| ex.iter().find(same));
        match hit {
            Some(e) => e.response.clone().map_err(HttpError::Transport),
            None => Ok(status(404, None)),
        }
    })
}

fn not_found() -> Base {
    Arc::new(|_: &Request| Ok(status(404, None)))
}

// ---------------------------------------------------------------------
// Pacing checks.
// ---------------------------------------------------------------------

/// The requests in `times` (one host's, in order) fit a token bucket of
/// `rate.burst` tokens refilled one per `rate.interval`: the generic cell
/// rate algorithm the limiter implements, replayed over what the server
/// saw.
fn assert_rate(what: &str, times: &[Instant], rate: HostRate) {
    let tolerance = rate.interval * (rate.burst.max(1) - 1);
    let mut tat: Option<Instant> = None;
    for (i, t) in times.iter().enumerate() {
        let due = tat.map_or(*t, |x| x.max(*t));
        assert!(
            due <= *t + tolerance,
            "{what}: request {i} came {:?} before the per-host rate allowed it",
            due - (*t + tolerance)
        );
        tat = Some(due + rate.interval);
    }
}

/// The least delay after the `k`th failure in a row (from 1):
/// `min(max, base × 2^(k−1))`.
fn backoff_floor(b: Backoff, k: u32) -> Duration {
    let max = b.max.max(b.base);
    b.base
        .checked_mul(1u32.checked_shl(k - 1).unwrap_or(u32::MAX))
        .map_or(max, |d| d.min(max))
}

/// The failures in a row it takes before the back-off alone keeps a
/// plugin away longer than `poll`. `None` if the ceiling never does.
fn failures_past(b: Backoff, poll: Duration) -> Option<u32> {
    (1..=24).find(|&k| backoff_floor(b, k) > poll)
}

/// Each gap after the `k`th failure in a row (`times[k] − times[k−1]`) is
/// at least the back-off's floor for `k`.
fn assert_backoff(what: &str, times: &[Instant], b: Backoff) {
    for (k, pair) in (1u32..).zip(times.windows(2)) {
        let gap = pair[1] - pair[0];
        let floor = backoff_floor(b, k);
        assert!(
            gap >= floor,
            "{what}: {gap:?} after failure {k}, under the back-off's {floor:?}"
        );
    }
}

fn assert_spaced(what: &str, times: &[Instant], at_least: Duration) {
    for (i, pair) in times.windows(2).enumerate() {
        let gap = pair[1] - pair[0];
        assert!(
            gap >= at_least,
            "{what}: requests {i} and {} only {gap:?} apart (at least {at_least:?})",
            i + 1
        );
    }
}

/// Retry-After values a row uses: longer than the poll interval, so only
/// the header can explain the wait.
fn retry_after_values(poll: Duration) -> (Duration, Duration) {
    let first = (poll + secs(3600)).min(MAX_RETRY_AFTER);
    let third = (poll + secs(2 * 3600)).min(MAX_RETRY_AFTER);
    assert!(first > poll && third > poll, "a decisive Retry-After");
    (first, third)
}

fn assert_retry_after(what: &str, times: &[Instant], first: Duration, third: Duration) {
    assert!(times.len() >= 4, "{what}: only {} requests", times.len());
    let waited = times[1] - times[0];
    assert!(
        waited >= first,
        "{what}: back {waited:?} after a 429 asking for {first:?}"
    );
    let waited = times[3] - times[2];
    assert!(
        waited >= third,
        "{what}: back {waited:?} after a 503 asking for {third:?}"
    );
}

// ---------------------------------------------------------------------
// Polling plugins.
// ---------------------------------------------------------------------

/// A polling plugin ready to run, with what its mock answers.
struct Poller {
    id: &'static str,
    plugin: Arc<dyn SourcePlugin>,
    base: Base,
    unit_of: UnitOf,
    /// How many requests in flight at once its agents allow.
    agents: usize,
    /// Kept alive while it runs (the torrent cache's outbox).
    keep: Vec<Box<dyn std::any::Any + Send>>,
    /// Called at each check while it runs: the torrent cache's feed.
    tick: Option<Box<dyn FnMut() + Send>>,
    /// The plugin state to run on, for a restart; else a fresh one.
    state: Option<Arc<MemoryState>>,
    /// How long the mock server takes to answer.
    latency: Duration,
    /// Which request the failure rows script, where it isn't the first.
    aim: Option<&'static str>,
    /// The units each poll is gated on, where there is more than the
    /// first request's: Prowlarr polls each indexer as a unit of its own.
    polled: &'static [&'static str],
}

impl Poller {
    fn new(id: &'static str, plugin: Arc<dyn SourcePlugin>, base: Base) -> Poller {
        Poller {
            id,
            plugin,
            base,
            unit_of: by_url,
            agents: 1,
            keep: Vec::new(),
            tick: None,
            state: None,
            latency: LATENCY,
            aim: None,
            polled: &[],
        }
    }

    fn policy(&self) -> Policy {
        *self.plugin.policy()
    }

    fn start(self, script: Script) -> Live {
        let mock = Mock::aimed(self.base, self.unit_of, script, self.latency, self.aim);
        let policy = *self.plugin.policy();
        let mut fake = FakeCtx::with_limits(
            &policy,
            &UserLimits::default(),
            SourceId::new(7).unwrap(),
            mock.clone(),
        );
        let mut ctx = fake.take();
        if let Some(state) = self.state {
            ctx.kit = Kit::with_limiter(state, mock.clone(), fake.limiter.clone());
        }
        let plugin = self.plugin.clone();
        let task = tokio::spawn(async move { plugin.run(ctx).await.map_err(|e| e.0) });
        Live {
            id: self.id,
            mock,
            fake,
            task,
            tick: self.tick,
            _keep: self.keep,
        }
    }
}

struct Live {
    id: &'static str,
    mock: Arc<Mock>,
    fake: FakeCtx,
    task: JoinHandle<Result<(), String>>,
    tick: Option<Box<dyn FnMut() + Send>>,
    _keep: Vec<Box<dyn std::any::Any + Send>>,
}

impl Live {
    /// Waits until `cond` holds of the mock, draining what the plugin
    /// finds so it never blocks on a full channel. Fails if the plugin
    /// ends first, or after [`DEADLINE`] of real time.
    async fn until(&mut self, what: &str, cond: impl Fn(&Mock) -> bool) {
        let start = std::time::Instant::now();
        let mut step = Duration::from_millis(50);
        loop {
            self.fake.drain();
            if let Some(tick) = &mut self.tick {
                tick();
            }
            if cond(&self.mock) {
                return;
            }
            if self.task.is_finished() {
                let ended = (&mut self.task).await;
                panic!("{}: the plugin ended before {what}: {ended:?}", self.id);
            }
            assert!(
                start.elapsed() < DEADLINE,
                "{}: still waiting for {what} after {DEADLINE:?}; {}",
                self.id,
                self.mock.summary()
            );
            tokio::time::sleep(step).await;
            step = (step * 2).min(secs(60));
        }
    }

    async fn until_unit(&mut self, n: usize) -> Vec<Instant> {
        self.until("the unit's requests", |m| m.unit_times().len() >= n)
            .await;
        self.mock.unit_times()
    }

    fn stop(self) {
        self.fake.shutdown();
        self.task.abort();
    }
}

/// `<id>_poll`: polls of each polled unit are at least the poll interval
/// apart (the first request of a poll, and for Prowlarr each indexer),
/// and, with a server slow to answer, no more requests are in flight at
/// once than the plugin's agents (one, but for Prowlarr's).
async fn poll_row(p: Poller) {
    let (id, agents, polled) = (p.id, p.agents, p.polled);
    let poll = limits(&p.policy()).poll_interval;
    let mut live = p.start(Script::Normal);
    let times = live.until_unit(4).await;
    assert_spaced(&format!("{id}: polls"), &times, poll);
    for unit in polled {
        let times: Vec<Instant> = live
            .mock
            .seen()
            .into_iter()
            .filter(|s| s.unit.contains(unit))
            .map(|s| s.at)
            .collect();
        assert!(
            times.len() >= 2,
            "{id}: {unit} polled {} times",
            times.len()
        );
        assert_spaced(&format!("{id}: {unit}"), &times, poll);
    }
    let most = live.mock.most_in_flight();
    assert!(
        most <= agents,
        "{id}: {most} requests in flight, {agents} agents"
    );
    live.stop();
}

/// `<id>_rate`: each host's requests fit the per-host token bucket. The
/// server answers at once, so the plugin sends as fast as it's let;
/// `at_least` requests in all are waited for. Only plugins that send
/// several requests to one host in a poll have this row: for the rest,
/// the poll interval is the stricter cap and the per-host rate never
/// binds.
async fn rate_row(p: Poller, at_least: usize) {
    let id = p.id;
    let rate = limits(&p.policy()).per_host;
    let mut live = Poller {
        latency: Duration::ZERO,
        ..p
    }
    .start(Script::Normal);
    live.until("the requests", |m| m.count() >= at_least).await;
    for (host, times) in live.mock.by_host() {
        assert_rate(&format!("{id}: {host}"), &times, rate);
    }
    live.stop();
}

/// `<id>_backoff`: failures without `Retry-After` space the unit's next
/// requests by the back-off, until it alone outlasts the poll interval.
async fn backoff_row(p: Poller) {
    let id = p.id;
    let l = limits(&p.policy());
    let k = failures_past(l.backoff, l.poll_interval)
        .unwrap_or_else(|| panic!("{id}: the back-off never outlasts the poll interval"));
    let first_request = p.aim.is_none();
    let mut live = p.start(failures());
    let times = live.until_unit(k as usize + 1).await;
    assert_backoff(&format!("{id}: unit"), &times, l.backoff);
    if first_request {
        // Nothing else went to the failing host meanwhile.
        let host = live.mock.target_host();
        let to_host = live.mock.host_times_from(&host, times[0]);
        assert_eq!(to_host, times, "{id}: other requests to a failing host");
    }
    live.stop();
}

/// `<id>_retry_after`: a 429 and a 503 with `Retry-After` keep the unit's
/// requests away until it has passed.
async fn retry_after_row(p: Poller) {
    let id = p.id;
    let (first, third) = retry_after_values(limits(&p.policy()).poll_interval);
    let mut live = p.start(retry_afters(first, third));
    let times = live.until_unit(4).await;
    assert_retry_after(id, &times, first, third);
    live.stop();
}

fn academic() -> Poller {
    Poller::new(
        academic::ID,
        Arc::new(academic::Academic::new()),
        recorded("academic", "academic_rss"),
    )
}

/// The fixture's clock (`tests/support/plugins.rs`).
fn archive_clock() -> i64 {
    1_793_707_200
}

/// The Internet Archive's poll unit is a poll's first page; its other
/// pages are sent without the poll gate, at the per-host rate. A page's
/// address changes with the cursor, so pages are told apart by number.
fn archive_unit(r: &Request) -> String {
    match archive_page_of(r) {
        Some(1) => "search".to_owned(),
        Some(n) => format!("page {n}"),
        None => by_url(r),
    }
}

/// The page number a search request asks for.
fn archive_page_of(r: &Request) -> Option<u32> {
    let url = url::Url::parse(&r.url).ok()?;
    let page = url.query_pairs().find(|(k, _)| k == "page")?.1;
    page.parse().ok()
}

fn archive_org() -> Poller {
    Poller {
        unit_of: archive_unit,
        ..Poller::new(
            archive_org::ID,
            Arc::new(archive_org::ArchiveOrg::with_clock(archive_clock)),
            recorded("archive_org", "archive_normal"),
        )
    }
}

fn nyaa() -> Poller {
    Poller::new(
        nyaa::ID,
        Arc::new(nyaa::Nyaa::new()),
        recorded("nyaa", "nyaa_rss"),
    )
}

fn sukebei() -> Poller {
    Poller::new(
        nyaa::SUKEBEI_ID,
        Arc::new(nyaa::Sukebei::new()),
        recorded("sukebei", "sukebei_rss"),
    )
}

fn prowlarr_with(agents: u8) -> Poller {
    let key: Arc<dyn Credentials> = creds(&[("api_key", "REDACTED")]);
    let config = prowlarr::Config::new(
        "http://prowlarr.example:9696",
        Manager::Prowlarr,
        Some(agents),
    )
    .unwrap();
    Poller {
        agents: usize::from(agents),
        polled: &["/1/api?", "/2/api?"],
        ..Poller::new(
            prowlarr::ID,
            Arc::new(Prowlarr::new(config, key)),
            recorded("prowlarr", "prowlarr_rss"),
        )
    }
}

fn prowlarr() -> Poller {
    prowlarr_with(2)
}

fn qbittorrent() -> Poller {
    Poller::new(
        clients::ID,
        Arc::new(clients::Clients::new(ClientConfig::QBittorrent {
            url: "http://qbittorrent.example:8080/".into(),
            username: "REDACTED".into(),
            password: Secret::new("REDACTED"),
        })),
        recorded("clients", "qbittorrent_poll"),
    )
}

/// The host's check, allowing every lookup (as the host's own does for
/// an eligible key).
struct AllowAll;

impl Recheck for AllowAll {
    fn allows(&self, _: Lookup) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
}

/// The torrent cache with one cache, and `keys` unverified lookups
/// queued, each a miss (404). Its poll unit is the cache's host.
fn torrent_cache_with(keys: usize) -> Poller {
    let config = torrent_cache::Config::new(&["https://cache.example/t/{hash}.torrent"]).unwrap();
    let (plugin, queue, verified): (TorrentCache, Queue, _) = TorrentCache::new(config);
    assert!(plugin.set_recheck(Arc::new(AllowAll)));
    let lookup = |i: usize| {
        let key: InfoHash = format!("{:040x}", i + 1).parse().unwrap();
        Lookup::new(key, Why::Unverified, false).unwrap()
    };
    for i in 0..keys {
        assert!(queue.push(lookup(i)));
    }
    // A cache that is backing off or blocked is passed over, and the
    // lookup with it, so the queue is kept fed: one new key at each check.
    let mut next = keys;
    let feed = move || {
        if queue.push(lookup(next)) {
            next += 1;
        }
    };
    Poller {
        unit_of: by_host,
        keep: vec![Box::new(verified)],
        tick: Some(Box::new(feed)),
        ..Poller::new(torrent_cache::ID, Arc::new(plugin), not_found())
    }
}

fn torrent_cache() -> Poller {
    torrent_cache_with(32)
}

/// Generates the audit's tests for one polling plugin: its poll,
/// back-off and Retry-After rows.
macro_rules! poller_rows {
    ($make:ident, $poll:ident, $backoff:ident, $retry:ident) => {
        #[tokio::test(start_paused = true)]
        async fn $poll() {
            poll_row($make()).await;
        }

        #[tokio::test(start_paused = true)]
        async fn $backoff() {
            backoff_row($make()).await;
        }

        #[tokio::test(start_paused = true)]
        async fn $retry() {
            retry_after_row($make()).await;
        }
    };
}

poller_rows!(
    academic,
    academic_poll,
    academic_backoff,
    academic_retry_after
);
poller_rows!(
    archive_org,
    archive_org_poll,
    archive_org_backoff,
    archive_org_retry_after
);
poller_rows!(nyaa, nyaa_poll, nyaa_backoff, nyaa_retry_after);
poller_rows!(sukebei, sukebei_poll, sukebei_backoff, sukebei_retry_after);
poller_rows!(
    prowlarr,
    prowlarr_poll,
    prowlarr_backoff,
    prowlarr_retry_after
);
poller_rows!(
    qbittorrent,
    clients_poll,
    clients_backoff,
    clients_retry_after
);
poller_rows!(
    torrent_cache,
    torrent_cache_poll,
    torrent_cache_backoff,
    torrent_cache_retry_after
);

/// `archive_org_rate`: a poll's pages after the first go out at the
/// per-host rate (one a second) when every page is full.
#[tokio::test(start_paused = true)]
async fn archive_org_rate() {
    rate_row(archive_org_full(), 2 * archive_org::MAX_PAGES as usize).await;
}

/// `prowlarr_rate`: the indexer list and the indexers' searches, on one
/// host, fit its bucket (one every 2 s, two at once).
#[tokio::test(start_paused = true)]
async fn prowlarr_rate() {
    rate_row(prowlarr(), 9).await;
}

/// `clients_rate`: a poll's sign-in, list, exports and sign-out fit the
/// client's bucket (one a second, four at once).
#[tokio::test(start_paused = true)]
async fn clients_rate() {
    rate_row(qbittorrent(), 15).await;
}

/// `prowlarr_agents`: indexers are polled at most `agents` at a time,
/// and with more than one agent they really are polled together, so the
/// check above can tell.
#[tokio::test(start_paused = true)]
async fn prowlarr_agents() {
    for agents in [1u8, 2] {
        let mut live = prowlarr_with(agents).start(Script::Normal);
        // The list, then both indexers, twice.
        live.until("two polls", |m| m.count() >= 6).await;
        assert_eq!(
            live.mock.most_in_flight(),
            usize::from(agents),
            "prowlarr: agents {agents}"
        );
        live.stop();
    }
}

/// A full Internet Archive results page: `rows` rows, none with a hash
/// (so none is a find), each a minute apart from `from`.
fn archive_page(rows: u32) -> Vec<u8> {
    let docs: Vec<String> = (0..rows)
        .map(|i| {
            format!(
                r#"{{"identifier":"item-{i}","publicdate":"2026-11-02T{:02}:{:02}:00Z"}}"#,
                12 + i / 60 % 12,
                i % 60
            )
        })
        .collect();
    format!(
        r#"{{"response":{{"numFound":1000000,"start":0,"docs":[{}]}}}}"#,
        docs.join(",")
    )
    .into_bytes()
}

/// `archive_org_pages`: with every page full, a poll reads at most
/// `MAX_PAGES` pages, then waits for the next poll.
#[tokio::test(start_paused = true)]
async fn archive_org_pages() {
    let p = archive_org_full();
    let poll = limits(&p.policy()).poll_interval;
    let max = archive_org::MAX_PAGES;
    let mut live = p.start(Script::Normal);
    live.until("three polls", |m| m.unit_times().len() >= 3)
        .await;
    let seen = live.mock.seen();
    let pages: Vec<u32> = seen
        .iter()
        .map(|s| match s.unit.as_str() {
            "search" => 1,
            unit => unit.strip_prefix("page ").unwrap().parse().unwrap(),
        })
        .collect();
    // Each poll reads pages 1, 2, … in turn, and stops at the cap: every
    // page was full, so only the cap stops it.
    let mut want = 1;
    for (i, page) in pages.iter().enumerate() {
        if *page == 1 && i > 0 {
            assert_eq!(want, max + 1, "archive_org: a poll ended before the cap");
            want = 1;
        }
        assert_eq!(*page, want, "archive_org: request {i}");
        assert!(*page <= max, "archive_org: page {page}, over {max}");
        want += 1;
    }
    let polls = live.mock.unit_times();
    assert_spaced("archive_org: polls", &polls, poll);
    live.stop();
}

/// The Internet Archive answering every search with a full page.
fn archive_org_full() -> Poller {
    let page = archive_page(archive_org::ROWS);
    let base: Base = Arc::new(move |req: &Request| {
        Ok(if req.url.contains("advancedsearch.php") {
            Response {
                status: 200,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: page.clone(),
            }
        } else {
            status(404, None)
        })
    });
    Poller {
        unit_of: archive_unit,
        ..Poller::new(
            archive_org::ID,
            Arc::new(archive_org::ArchiveOrg::with_clock(archive_clock)),
            base,
        )
    }
}

// ---------------------------------------------------------------------
// The full scrape: its daily quota and its night window.
// ---------------------------------------------------------------------

/// A full scrape's reply listing one torrent.
fn scrape_body() -> Vec<u8> {
    let mut body = b"d5:filesd20:".to_vec();
    body.extend_from_slice(&[0x51; 20]);
    body.extend_from_slice(b"d8:completei5e10:downloadedi50e10:incompletei1eeee");
    body
}

/// The full scrape of `announces`, with its wall clock starting at
/// `minute` past midnight UTC (the clock's offset is 0).
fn full_scrape_at(announces: &[&str], minute: i64) -> (Poller, i64) {
    let midnight = 1_800_000_000 - 1_800_000_000 % 86_400;
    let start = midnight + minute * 60;
    let p = FullScrape::new(
        full_scrape::Config::new(announces).unwrap(),
        Arc::new(StaticPrivateTrackers::none()),
        Arc::new(TokioClock::starting_at(start)),
    );
    let body = scrape_body();
    let base: Base = Arc::new(move |_: &Request| {
        Ok(Response {
            status: 200,
            headers: vec![("Content-Type".into(), "text/plain".into())],
            body: body.clone(),
        })
    });
    (Poller::new(full_scrape::ID, Arc::new(p), base), start)
}

/// Minutes past midnight UTC at clock time `t`, for a clock that read
/// `start` (Unix seconds) at `t0`.
fn minute_of_day(start: i64, t0: Instant, t: Instant) -> u16 {
    let unix = start + (t - t0).as_secs() as i64;
    (unix.rem_euclid(86_400) / 60) as u16
}

const TRACKER: &str = "http://tracker.example/announce";

/// `full_scrape_daily_quota`: a scrape takes the tracker host's daily
/// full-scrape quota from the kit's limiter before it goes out, and over
/// three days the scrapes of a tracker are a day apart at least.
#[tokio::test(start_paused = true)]
async fn full_scrape_daily_quota() {
    let (p, _) = full_scrape_at(&[TRACKER], 60);
    let quota = limits(&p.policy()).max_full_scrapes_per_day;
    assert_eq!(quota, 1);
    let mut live = p.start(Script::Normal);
    live.until("a scrape", |m| m.count() >= 1).await;
    let host = host_key(TRACKER).unwrap();
    assert!(
        live.fake
            .limiter
            .try_full_scrape(&host, Instant::now())
            .is_err(),
        "full_scrape: the scrape left the day's quota unused"
    );
    live.until("three days of scrapes", |m| m.count() >= 3)
        .await;
    assert_spaced("full_scrape", &live.mock.unit_times(), secs(86_400));
    live.stop();
}

/// `full_scrape_restart`: the last scrape is kept in the plugin's state,
/// so a restart, with a fresh limiter and so a fresh quota and poll
/// gate, still waits a day from it.
#[tokio::test(start_paused = true)]
async fn full_scrape_restart() {
    let t0 = Instant::now();
    let (p, start) = full_scrape_at(&[TRACKER], 60);
    let mut live = p.start(Script::Normal);
    live.until("a scrape", |m| m.count() >= 1).await;
    let first = live.mock.seen()[0].at;
    let state = live.fake.state.clone();
    live.stop();
    // The paused clock is moved on an hour, still in the window; the
    // new clock reads on from where the first run's did.
    tokio::time::advance((first + secs(3600)) - Instant::now()).await;
    let now = start + (Instant::now() - t0).as_secs() as i64;
    let restarted = FullScrape::new(
        full_scrape::Config::new(&[TRACKER]).unwrap(),
        Arc::new(StaticPrivateTrackers::none()),
        Arc::new(TokioClock::starting_at(now)),
    );
    let (again, _) = full_scrape_at(&[TRACKER], 60);
    let mut live = Poller {
        state: Some(state),
        ..Poller::new(full_scrape::ID, Arc::new(restarted), again.base)
    }
    .start(Script::Normal);
    live.until("a scrape after the restart", |m| m.count() >= 1)
        .await;
    let next = live.mock.seen()[0].at;
    assert!(
        next - first >= secs(86_400),
        "full_scrape: scraped {:?} after the last scrape, across a restart",
        next - first
    );
    live.stop();
}

/// `full_scrape_window`: started at 08:00, outside its 01:00–07:00
/// window, it scrapes only inside the window, on each of three days.
#[tokio::test(start_paused = true)]
async fn full_scrape_window() {
    let t0 = Instant::now();
    let (p, start) = full_scrape_at(&["http://tracker.example/announce"], 8 * 60);
    let schedule: Schedule = p.policy().schedule;
    assert_eq!(schedule.0, &[Window::new(60, 420)]);
    let mut live = p.start(Script::Normal);
    live.until("three scrapes", |m| m.count() >= 3).await;
    for s in live.mock.seen() {
        let minute = minute_of_day(start, t0, s.at);
        assert!(
            schedule.is_open(minute),
            "full_scrape: a scrape at minute {minute}, outside its window"
        );
    }
    live.stop();
}

/// Waits until the kit's limiter holds the scrape's unit (its announce
/// address) as `want` says, and returns what it holds.
async fn full_scrape_unit(live: &mut Live, want: fn(&HostState) -> bool) -> HostState {
    let limiter = live.fake.limiter.clone();
    live.until("the limiter to hold the tracker", |_| {
        want(&limiter.unit_state(TRACKER, Instant::now()))
    })
    .await;
    live.fake.limiter.unit_state(TRACKER, Instant::now())
}

/// `full_scrape_backoff`: a failed scrape (5xx, or 429 or 503 without
/// `Retry-After`) backs the tracker off in the kit's limiter by the
/// back-off. Its next try comes a day later in any case (the daily cap
/// is longer than the back-off's ceiling), so the row reads the
/// limiter's own state: it holds the tracker at least the back-off's
/// base from the failure.
#[tokio::test(start_paused = true)]
async fn full_scrape_backoff() {
    let (p, _) = full_scrape_at(&[TRACKER], 60);
    let l = limits(&p.policy());
    let mut live = p.start(failures());
    let held = full_scrape_unit(&mut live, |s| matches!(s, HostState::BackingOff { .. })).await;
    let failed = live.mock.seen()[0].at;
    let HostState::BackingOff { until, failures } = held else {
        unreachable!()
    };
    assert_eq!(failures, 1);
    assert!(
        until >= failed + l.backoff.base,
        "full_scrape: held {:?}, under the back-off's {:?}",
        until - failed,
        l.backoff.base
    );
    let times = live.until_unit(3).await;
    assert_spaced("full_scrape", &times, secs(86_400));
    live.stop();
}

/// `full_scrape_retry_after`: a 429 or 503 with `Retry-After` blocks the
/// tracker in the kit's limiter until then. As with the back-off, the
/// daily cap already keeps it away for a day, so the row reads the
/// limiter's state.
#[tokio::test(start_paused = true)]
async fn full_scrape_retry_after() {
    let (p, _) = full_scrape_at(&[TRACKER], 60);
    let wait = secs(20 * 3600);
    let mut live = p.start(retry_afters(wait, wait));
    let held = full_scrape_unit(&mut live, |s| matches!(s, HostState::Blocked { .. })).await;
    let refused = live.mock.seen()[0].at;
    let HostState::Blocked { until } = held else {
        unreachable!()
    };
    assert!(
        until >= refused + wait,
        "full_scrape: blocked {:?} after a 429 asking for {wait:?}",
        until - refused
    );
    // And it comes back: the next day's scrape is answered.
    live.until_unit(2).await;
    live.stop();
}

// ---------------------------------------------------------------------
// Webhooks: nothing goes out.
// ---------------------------------------------------------------------

/// `arr_sends_nothing`: the Sonarr and Radarr webhooks plugin takes what
/// is pushed to it and never sends a request of its own.
#[tokio::test(start_paused = true)]
async fn arr_sends_nothing() {
    let p = Arc::new(arr::ArrWebhooks::new());
    let inbox = p.inbox();
    let grab = std::fs::read(fixture_dir("arr", "").join("sonarr_grab.json")).unwrap();
    let mut live = Poller::new(arr::ID, p, not_found()).start(Script::Normal);
    live.until("the plugin to start", |_| inbox.is_running())
        .await;
    for _ in 0..3 {
        assert_eq!(inbox.deliver(arr::App::Sonarr, &grab), arr::Delivery::Found);
    }
    // A day on the clock with deliveries in it: still nothing sent.
    let day = Instant::now() + secs(86_400);
    live.until("a day on the clock", |_| Instant::now() >= day)
        .await;
    assert_eq!(inbox.deliver(arr::App::Sonarr, &grab), arr::Delivery::Found);
    assert_eq!(live.mock.count(), 0, "arr: requests sent");
    live.stop();
}

// ---------------------------------------------------------------------
// Lookup plugins: the identify runtime's and the adult enrichers.
// ---------------------------------------------------------------------

type Call = Arc<dyn Fn(Kit) -> BoxFuture<'static, ()> + Send + Sync>;

/// A lookup plugin ready to be asked, with the fixture its mock answers
/// from and one query that fixture answers.
struct Looker {
    id: &'static str,
    policy: Policy,
    base: Base,
    call: Call,
    /// The request the failure rows script, where it isn't the first
    /// one (a sign-in, or a list fetched once and kept).
    aim: Option<&'static str>,
}

/// A lookup plugin as `make` gives it for each lookup: a new one each
/// time (so nothing it keeps in memory spares a request, and only the
/// kit's limiter, shared by all, paces it), or the same one.
fn identifier<P: Identifier + 'static>(
    make: impl Fn() -> Arc<P> + Send + Sync + 'static,
    case: (&str, &str),
    query: identify::Query,
) -> Looker {
    let p = make();
    let (id, policy) = (p.manifest().id, *Identifier::policy(&*p));
    Looker {
        id,
        policy,
        base: recorded(case.0, case.1),
        aim: None,
        call: Arc::new(move |kit| {
            let (p, q) = (make(), query.clone());
            Box::pin(async move {
                let _ = p.lookup(&kit, &q).await;
            })
        }),
    }
}

fn adult<P: AdultEnricher + 'static>(
    make: impl Fn() -> Arc<P> + Send + Sync + 'static,
    case: (&str, &str),
    query: enrich::Query,
) -> Looker {
    let p = make();
    let (id, policy) = (p.manifest().id, *AdultEnricher::policy(&*p));
    Looker {
        id,
        policy,
        base: recorded(case.0, case.1),
        aim: None,
        call: Arc::new(move |kit| {
            let (p, q) = (make(), query.clone());
            Box::pin(async move {
                let _ = p.lookup(&kit, &q).await;
            })
        }),
    }
}

fn q(title: &str, year: Option<u16>, kind: MediaKind) -> identify::Query {
    identify::Query::new(title, year, kind).unwrap()
}

fn anidb() -> Looker {
    let c = creds(&[
        (anidb::CLIENT, "lodestartest"),
        (anidb::CLIENT_VERSION, "1"),
    ]);
    Looker {
        // Not the title list it fetches first and keeps.
        aim: Some("httpapi"),
        ..identifier(
            move || Arc::new(anidb::AniDb::new(c.clone())),
            ("anidb", "anidb_match"),
            q("Star Fragments", Some(2004), MediaKind::Tv),
        )
    }
}

fn anilist() -> Looker {
    identifier(
        move || Arc::new(anilist::AniList::new()),
        ("anilist", "anilist_match"),
        q("Perfect Blue", Some(1997), MediaKind::Movie),
    )
}

fn discogs() -> Looker {
    identifier(
        move || {
            Arc::new(discogs::Discogs::new(creds(&[(
                discogs::TOKEN,
                "fakeDiscogsToken0000",
            )])))
        },
        ("discogs", "discogs_match"),
        q(
            "Synthetic Orchestra - Paper Lanterns",
            Some(1998),
            MediaKind::Music,
        ),
    )
}

fn igdb() -> Looker {
    Looker {
        // Not the token it signs in for first and keeps.
        aim: Some("/v4/games"),
        ..identifier(
            move || {
                Arc::new(igdb::Igdb::new(creds(&[
                    (igdb::CLIENT_ID, "testclientid0"),
                    (igdb::CLIENT_SECRET, "testclientsecret0"),
                ])))
            },
            ("igdb", "igdb_match"),
            q("Synthetic Quest", Some(2015), MediaKind::Game),
        )
    }
}

fn musicbrainz() -> Looker {
    identifier(
        move || Arc::new(musicbrainz::MusicBrainz::new()),
        ("musicbrainz", "musicbrainz_match"),
        q(
            "The Quiet Engines - Harbour Lights",
            Some(2004),
            MediaKind::Music,
        ),
    )
}

fn openlibrary() -> Looker {
    identifier(
        move || Arc::new(openlibrary::OpenLibrary::new()),
        ("openlibrary", "openlibrary_match"),
        q("Frankenstein", Some(1818), MediaKind::Ebook),
    )
}

fn predb() -> Looker {
    identifier(
        move || Arc::new(predb::PreDb::new()),
        ("predb", "predb_match"),
        q("Quiet Harbor", Some(2021), MediaKind::Movie),
    )
}

fn srrdb() -> Looker {
    identifier(
        move || Arc::new(srrdb::Srrdb::new()),
        ("srrdb", "srrdb_match"),
        q("Harbour Lights", Some(2004), MediaKind::Movie),
    )
}

fn steam() -> Looker {
    identifier(
        move || {
            Arc::new(steam::Steam::new(creds(&[(
                steam::API_KEY,
                "0123456789abcdef0123456789abcdef",
            )])))
        },
        ("steam", "steam_list"),
        q("Example Quest", None, MediaKind::Game),
    )
}

fn tmdb() -> Looker {
    identifier(
        move || {
            Arc::new(tmdb::Tmdb::new(creds(&[(
                tmdb::TOKEN,
                "fake-tmdb-token.0000",
            )])))
        },
        ("tmdb", "tmdb_match"),
        q("The Shawshank Redemption", Some(1994), MediaKind::Movie),
    )
}

fn tvdb() -> Looker {
    // One plugin for every lookup, as the runtime has: it keeps its
    // sign-in for weeks. A new plugin would sign in before each search,
    // on the same host, and each sign-in's success would start the
    // host's back-off over, which the real plugin never does.
    let plugin = Arc::new(tvdb::Tvdb::new(creds(&[(
        "api_key",
        "00000000-fake-0000-0000-00000000fake",
    )])));
    Looker {
        // Not the sign-in it makes first and keeps.
        aim: Some("/v4/search"),
        ..identifier(
            move || plugin.clone(),
            ("tvdb", "tvdb_match"),
            q("Breaking Bad", Some(2008), MediaKind::Tv),
        )
    }
}

fn wikidata() -> Looker {
    identifier(
        move || Arc::new(wikidata::Wikidata::new()),
        ("wikidata", "wikidata_match"),
        q("The Shawshank Redemption", Some(1994), MediaKind::Movie),
    )
}

fn tpdb() -> Looker {
    adult(
        move || Arc::new(tpdb::Tpdb::new(creds(&[("api_key", "REDACTED")]))),
        ("tpdb", "tpdb_match"),
        enrich::Query::name("Example.Studio.24.02.29.Synthetic.Scene.One.1080p").unwrap(),
    )
}

fn stashdb() -> Looker {
    adult(
        move || Arc::new(stashdb::StashDb::new(creds(&[("api_key", "REDACTED")]))),
        ("stashdb", "stashdb_match"),
        enrich::Query::name("Example.Studio.24.03.15.Synthetic.Scene.Alpha.1080p").unwrap(),
    )
}

impl Looker {
    /// Asks the plugin the same thing again and again, each time the
    /// plugin its maker gives and a fresh state (so a cached answer
    /// never spares a request), with one limiter for all, until `cond`
    /// holds of the mock. A lookup that sends nothing (its host is
    /// blocked) is followed by a minute on the clock, as the runtime
    /// would come back later.
    async fn ask_until(&self, mock: &Arc<Mock>, what: &str, cond: impl Fn(&Mock) -> bool) {
        let limiter = HostLimiter::with_seed(limits(&self.policy), 0x5eed);
        let start = std::time::Instant::now();
        while !cond(mock) {
            assert!(
                start.elapsed() < DEADLINE,
                "{}: still waiting for {what} after {DEADLINE:?}; {}",
                self.id,
                mock.summary()
            );
            let before = mock.count();
            let kit =
                Kit::with_limiter(Arc::new(MemoryState::new()), mock.clone(), limiter.clone());
            (self.call)(kit).await;
            if mock.count() == before {
                // A step of the paused clock, as `Live::until` takes.
                tokio::time::sleep(secs(60)).await;
            }
        }
    }

    fn mock(&self, script: Script) -> Arc<Mock> {
        Mock::aimed(self.base.clone(), by_url, script, Duration::ZERO, self.aim)
    }
}

/// `<id>_rate`: lookups asked back to back reach each host no faster
/// than the declared per-host rate.
async fn lookup_rate_row(l: Looker) {
    let rate = limits(&l.policy).per_host;
    let mock = l.mock(Script::Normal);
    l.ask_until(&mock, "the requests", |m| m.count() >= 8).await;
    for (host, times) in mock.by_host() {
        assert_rate(&format!("{}: {host}", l.id), &times, rate);
    }
    // Enough requests went to one host, back to back, for its bucket to
    // be what spaced them.
    let busiest = mock.by_host().into_values().max_by_key(Vec::len).unwrap();
    assert!(busiest.len() >= 3, "{}: too few requests to one host", l.id);
}

/// `<id>_backoff`: failures without `Retry-After` space the next lookups'
/// requests by the back-off.
async fn lookup_backoff_row(l: Looker) {
    let b = limits(&l.policy).backoff;
    let mock = l.mock(failures());
    l.ask_until(&mock, "four failures", |m| m.unit_times().len() >= 5)
        .await;
    let times = mock.unit_times();
    assert_backoff(l.id, &times, b);
    // From the first failure on, nothing else went to the failing host.
    let to_host = mock.host_times_from(&mock.target_host(), times[0]);
    assert_eq!(to_host, times, "{}: other requests to a failing host", l.id);
}

/// `<id>_retry_after`: a 429 and a 503 with `Retry-After` keep every
/// request away from the host until it has passed.
async fn lookup_retry_after_row(l: Looker) {
    let (first, third) = (secs(3600), secs(2 * 3600));
    let mock = l.mock(retry_afters(first, third));
    l.ask_until(&mock, "four requests to the unit", |m| {
        m.unit_times().len() >= 4
    })
    .await;
    let times = mock.unit_times();
    assert_retry_after(l.id, &times, first, third);
    // No other request reached the host while it was blocked.
    let host = mock.target_host();
    for s in mock.seen().iter().filter(|s| s.host == host) {
        let blocked = (s.at > times[0] && s.at < times[0] + first)
            || (s.at > times[2] && s.at < times[2] + third);
        assert!(!blocked, "{}: a request while blocked", l.id);
    }
}

/// A kill switch that is never tripped.
struct NoSwitch;

impl lodestar_pipeline::identify::Switches for NoSwitch {
    fn kill_switch_tripped(&self) -> bool {
        false
    }
}

/// One plugin's row of `identify_intervals`: the identify runtime built
/// for it, asked for no interval at all, keeps the plugin's documented
/// interval between lookups (or the runtime's floor, where longer).
fn lookup_interval_row(p: Arc<dyn Identifier>, documented: Duration) {
    use lodestar_pipeline::identify::{Config, IdentifySource};
    let id = p.manifest().id;
    assert_eq!(p.min_interval(), documented, "{id}: its interval");
    let store =
        lodestar_store::Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
    let filter = Arc::new(lodestar_filter::Handle::new(lodestar_filter::Engine::new(
        lodestar_filter::Core::new(
            lodestar_filter::Lists {
                sexual: lodestar_filter::TermSet::of(&["sextoken"]),
                child_roles: lodestar_filter::TermSet::of(&["roletoken"]),
                codes: lodestar_filter::TermSet::of(&["codex"]),
            },
            lodestar_filter::CsList::default(),
            lodestar_filter::Switches::default(),
        ),
    )));
    let (src, _) = IdentifySource::new(
        p,
        Arc::new(Mutex::new(store)),
        filter,
        lodestar_pipeline::source_adult::AdultSources::default(),
        Arc::new(NoSwitch),
        Config {
            interval: Duration::ZERO,
            ..Config::default()
        },
    )
    .unwrap();
    assert_eq!(
        src.config().interval,
        documented.max(MIN_INTERVAL_FLOOR),
        "{id}: the runtime's interval"
    );
}

/// Generates the rate, back-off and Retry-After rows for a lookup plugin.
macro_rules! lookup_rows {
    ($make:ident, $rate:ident, $backoff:ident, $retry:ident) => {
        #[tokio::test(start_paused = true)]
        async fn $rate() {
            lookup_rate_row($make()).await;
        }

        #[tokio::test(start_paused = true)]
        async fn $backoff() {
            lookup_backoff_row($make()).await;
        }

        #[tokio::test(start_paused = true)]
        async fn $retry() {
            lookup_retry_after_row($make()).await;
        }
    };
}

lookup_rows!(anidb, anidb_rate, anidb_backoff, anidb_retry_after);
lookup_rows!(anilist, anilist_rate, anilist_backoff, anilist_retry_after);
lookup_rows!(discogs, discogs_rate, discogs_backoff, discogs_retry_after);
lookup_rows!(igdb, igdb_rate, igdb_backoff, igdb_retry_after);
lookup_rows!(
    musicbrainz,
    musicbrainz_rate,
    musicbrainz_backoff,
    musicbrainz_retry_after
);
lookup_rows!(
    openlibrary,
    openlibrary_rate,
    openlibrary_backoff,
    openlibrary_retry_after
);
lookup_rows!(predb, predb_rate, predb_backoff, predb_retry_after);
lookup_rows!(srrdb, srrdb_rate, srrdb_backoff, srrdb_retry_after);
lookup_rows!(steam, steam_rate, steam_backoff, steam_retry_after);
lookup_rows!(tmdb, tmdb_rate, tmdb_backoff, tmdb_retry_after);
lookup_rows!(tvdb, tvdb_rate, tvdb_backoff, tvdb_retry_after);
lookup_rows!(
    wikidata,
    wikidata_rate,
    wikidata_backoff,
    wikidata_retry_after
);
lookup_rows!(tpdb, tpdb_rate, tpdb_backoff, tpdb_retry_after);
lookup_rows!(stashdb, stashdb_rate, stashdb_backoff, stashdb_retry_after);

/// `identify_intervals`: each identify plugin's documented interval
/// between lookups, as the runtime configures it.
#[test]
fn identify_intervals() {
    for (p, documented) in identify_plugins() {
        lookup_interval_row(p, documented);
    }
}

/// An identify plugin as the runtime sees it, but whose lookups only
/// note when they were asked and answer no match: the plugin's own
/// manifest, terms, policy and interval, so the runtime paces it as it
/// would the real one. Its kinds are all kinds, so one stored film is an
/// item every plugin may be asked about; kinds never change the pacing.
struct Timed {
    inner: Arc<dyn Identifier>,
    asked: Mutex<Vec<Instant>>,
}

impl Identifier for Timed {
    fn manifest(&self) -> &lodestar_sources::Manifest {
        self.inner.manifest()
    }

    fn policy(&self) -> &Policy {
        self.inner.policy()
    }

    fn kinds(&self) -> &[MediaKind] {
        &MediaKind::ALL
    }

    fn min_interval(&self) -> Duration {
        self.inner.min_interval()
    }

    fn terms(&self) -> &identify::Terms {
        self.inner.terms()
    }

    fn lookup<'a>(
        &'a self,
        _: &'a Kit,
        _: &'a identify::Query,
    ) -> BoxFuture<'a, Result<identify::Lookup, lodestar_sources::PluginError>> {
        self.asked.lock().unwrap().push(Instant::now());
        Box::pin(async { Ok(identify::Lookup::NoMatch) })
    }
}

/// A verified torrent named `name`, holding one 900 MB video file, stored
/// as the DHT found it and classified: a film every gate passes.
fn put_film(store: &mut lodestar_store::Store, name: &str, dht: SourceId) -> i64 {
    let file = format!("{}.mkv", name.replace(' ', "."));
    let (len, piece) = (900u64 << 20, 1u64 << 18);
    let pieces = usize::try_from(len.div_ceil(piece)).unwrap();
    let mut raw = format!(
        "d5:filesld6:lengthi{len}e4:pathl{}:{file}eee4:name{}:{name}12:piece lengthi{piece}e6:pieces{}:",
        file.len(),
        name.len(),
        20 * pieces
    )
    .into_bytes();
    raw.extend(std::iter::repeat_n(0u8, 20 * pieces));
    raw.push(b'e');
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    let id = store
        .insert(&[lodestar_store::NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_000,
            extra_flags: 0,
            source: dht,
        }])
        .unwrap()[0]
        .id();
    let files = lodestar_pipeline::enrich::file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(&info),
    );
    let e = lodestar_pipeline::enrich::enrich_with_rule(name, &files, None);
    store.set_enrichments(&[(id, e)]).unwrap();
    id
}

/// One plugin's row of `identify_pacing`: the identify runtime, running
/// as a source on the paused clock with its interval set to nothing,
/// asks the plugin about [`PACED`] opened items no closer together than
/// the plugin's documented interval (or the runtime's floor, where
/// longer).
async fn lookup_pacing_row(p: Arc<dyn Identifier>, documented: Duration) {
    use lodestar_pipeline::identify::{Config, IdentifySource};
    const PACED: usize = 4;
    let id = p.manifest().id;
    let mut store =
        lodestar_store::Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
    let dht = store.register_source("dht", "1", 0).unwrap();
    let source = store.register_source(id, "1", 0).unwrap();
    // Enabled and consented to, with every credential it declares stored.
    let names: Vec<&str> = p.policy().credentials.iter().map(|c| c.name).collect();
    let names = if names.is_empty() {
        vec!["api_key"]
    } else {
        names
    };
    let secrets: Vec<(&str, &[u8])> = names.iter().map(|n| (*n, &b"sealed"[..])).collect();
    store
        .update_source_secrets(source, &secrets, &[], None)
        .unwrap();
    let ack = lodestar_sources::consent::Ack::of(p.manifest()).encode();
    store.enable_source(source, Some(&ack)).unwrap();
    let items: Vec<i64> = (0..PACED)
        .map(|i| {
            put_film(
                &mut store,
                &format!("Item{i} Harbour Film 2010 1080p BluRay x264"),
                dht,
            )
        })
        .collect();
    let timed = Arc::new(Timed {
        inner: p.clone(),
        asked: Mutex::default(),
    });
    let (src, interest) = IdentifySource::new(
        timed.clone(),
        Arc::new(Mutex::new(store)),
        Arc::new(lodestar_filter::Handle::new(lodestar_filter::Engine::new(
            lodestar_filter::Core::new(
                lodestar_filter::Lists {
                    sexual: lodestar_filter::TermSet::of(&["sextoken"]),
                    child_roles: lodestar_filter::TermSet::of(&["roletoken"]),
                    codes: lodestar_filter::TermSet::of(&["codex"]),
                },
                lodestar_filter::CsList::default(),
                lodestar_filter::Switches::default(),
            ),
        ))),
        lodestar_pipeline::source_adult::AdultSources::default(),
        Arc::new(NoSwitch),
        Config {
            interval: Duration::ZERO,
            background: false,
            idle: Duration::from_millis(10),
            // Noon on a fixed day: the day's count never rolls over.
            clock: || 20_000 * 86_400 + 43_200,
            ..Config::default()
        },
    )
    .unwrap();
    for &item in &items {
        assert!(interest.opened(item), "{id}: item {item} not queued");
    }
    let (tx, _found) = tokio::sync::mpsc::channel(16);
    let (stop, shutdown) = lodestar_sources::Shutdown::new();
    let mock = Mock::new(not_found(), by_url, Script::Normal, Duration::ZERO);
    let kit = Kit::with_limiter(
        Arc::new(MemoryState::new()),
        mock.clone(),
        HostLimiter::new(limits(p.policy())),
    );
    let ctx = lodestar_sources::SourceCtx {
        source,
        emitter: lodestar_sources::Emitter::new(source, tx),
        peer_requests: None,
        peer_replies: None,
        shutdown,
        kit,
    };
    let task = tokio::spawn(async move { src.run(ctx).await });
    let start = std::time::Instant::now();
    while timed.asked.lock().unwrap().len() < PACED {
        assert!(
            start.elapsed() < DEADLINE,
            "{id}: {} of {PACED} lookups after {DEADLINE:?}",
            timed.asked.lock().unwrap().len()
        );
        // A step of the paused clock, short beside every interval.
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let _ = stop.send(true);
    let _ = task.await;
    let asked = timed.asked.lock().unwrap().clone();
    assert_spaced(
        &format!("{id}: lookups"),
        &asked,
        documented.max(MIN_INTERVAL_FLOOR),
    );
    assert_eq!(mock.count(), 0, "{id}: the stand-in sent a request");
}

/// The identify plugins and their documented intervals between lookups.
fn identify_plugins() -> Vec<(Arc<dyn Identifier>, Duration)> {
    let none = || creds(&[]);
    let rows: Vec<(Arc<dyn Identifier>, u64)> = vec![
        (Arc::new(anidb::AniDb::new(none())), 2_000),
        (Arc::new(anilist::AniList::new()), 2_000),
        (Arc::new(discogs::Discogs::new(none())), 2_400),
        (Arc::new(igdb::Igdb::new(none())), 1_000),
        (Arc::new(musicbrainz::MusicBrainz::new()), 1_000),
        (Arc::new(openlibrary::OpenLibrary::new()), 1_000),
        (Arc::new(predb::PreDb::new()), 2_000),
        (Arc::new(srrdb::Srrdb::new()), 10_000),
        (Arc::new(steam::Steam::new(none())), 10),
        (Arc::new(tmdb::Tmdb::new(none())), 100),
        (Arc::new(tvdb::Tvdb::new(none())), 1_000),
        (Arc::new(wikidata::Wikidata::new()), 2_000),
    ];
    rows.into_iter()
        .map(|(p, ms)| (p, Duration::from_millis(ms)))
        .collect()
}

/// `identify_pacing`: each identify plugin, run by the identify runtime,
/// is asked no faster than its documented interval between lookups.
#[tokio::test(start_paused = true)]
async fn identify_pacing() {
    for (p, documented) in identify_plugins() {
        lookup_pacing_row(p, documented).await;
    }
}

/// `anidb_dump_once_a_day`: AniDB bans clients that fetch its title list
/// more often than once a day. The time of the last fetch is kept in the
/// plugin's state, so even a new plugin (a restart) on the same state
/// doesn't fetch it again within [`anidb::DUMP_EVERY`].
#[tokio::test(start_paused = true)]
async fn anidb_dump_once_a_day() {
    let c = creds(&[
        (anidb::CLIENT, "lodestartest"),
        (anidb::CLIENT_VERSION, "1"),
    ]);
    let query = q("Star Fragments", Some(2004), MediaKind::Tv);
    let policy = *Identifier::policy(&anidb::AniDb::new(c.clone()));
    let mock = Mock::new(
        recorded("anidb", "anidb_match"),
        by_url,
        Script::Normal,
        Duration::ZERO,
    );
    let limiter = HostLimiter::with_seed(limits(&policy), 0x5eed);
    let state = Arc::new(MemoryState::new());
    for _ in 0..3 {
        let plugin = anidb::AniDb::new(c.clone());
        let kit = Kit::with_limiter(state.clone(), mock.clone(), limiter.clone());
        let _ = plugin.lookup(&kit, &query).await;
    }
    let dumps = mock
        .seen()
        .into_iter()
        .filter(|s| s.unit.ends_with("/anime-titles.xml.gz"))
        .count();
    assert_eq!(dumps, 1, "anidb: title list fetches");
}

/// `prowlarr_indexer_backoff`: an indexer failing on its own backs off
/// by itself, while the list and the other indexers go on.
#[tokio::test(start_paused = true)]
async fn prowlarr_indexer_backoff() {
    backoff_row(Poller {
        aim: Some("/1/api"),
        ..prowlarr()
    })
    .await;
}

/// `prowlarr_indexer_retry_after`: an indexer's own 429 or 503 with
/// `Retry-After` keeps that indexer away until then.
#[tokio::test(start_paused = true)]
async fn prowlarr_indexer_retry_after() {
    retry_after_row(Poller {
        aim: Some("/1/api"),
        ..prowlarr()
    })
    .await;
}

/// `clients_list_retry_after`: a `Retry-After` on the client's list,
/// after its sign-in in the same poll succeeded, still holds.
#[tokio::test(start_paused = true)]
async fn clients_list_retry_after() {
    retry_after_row(Poller {
        aim: Some("torrents/info"),
        ..qbittorrent()
    })
    .await;
}

/// `archive_org_page_retry_after`: a `Retry-After` on a poll's second
/// page, after its first page succeeded, still holds.
#[tokio::test(start_paused = true)]
async fn archive_org_page_retry_after() {
    retry_after_row(Poller {
        aim: Some("page 2"),
        ..archive_org_full()
    })
    .await;
}
