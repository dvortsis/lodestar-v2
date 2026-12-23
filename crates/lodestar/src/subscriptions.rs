//! Blocklist subscriptions (architecture §20.13): a curated catalog of
//! popular lists, scheduled refreshes with conditional requests, size
//! caps and sanity gates, and the step that turns stored lists into
//! filter layers and the shared IP set.
//!
//! Content lists sit in the pack layer, or join the locked floor as CS-1b
//! when you marked one as a vetted child-abuse list. IP lists are merged
//! into one set that the DHT, the fetch pool and the scraper consult
//! before talking to anyone.
//!
//! - **Route:** lists are fetched the way updates are
//!   ([`UpdateRoute`]): through the crawl interface when one is set, and
//!   not at all while it's down.
//! - **Bounds:** at most [`MAX_SUBSCRIPTIONS`] lists, and at most
//!   [`MAX_TOTAL_ENTRIES`] entries of each kind across the enabled lists.
//!   Due lists refresh [`PARALLEL`] at a time, the longest unchecked first.
//! - **Sanity gates:** [`lists::gate`] decides whether a new version
//!   applies or waits for a decision.
//! - **Floor lists** are fetched over https only.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_filter::lists::gate::{self, Version};
use lodestar_filter::lists::{self, Format, IpSet, SharedIps};
use lodestar_filter::{Action, Handle};
use lodestar_integrations::net::NetError;
use lodestar_log::{Count, Error, Url, log_event};
use lodestar_store::{ListCounts, NewSubscription, Refresh, Store, Subscription};
use tokio::sync::{Semaphore, watch};

use crate::update::route::{RouteSendError, UpdateRoute};

use crate::config::{ListAction, ListKind, Subscriptions};
use crate::logging::events;

/// `subscriptions.kind`.
const CONTENT: u8 = 0;
const IP: u8 = 1;

pub use lodestar_filter::lists::{MAX_SUBSCRIPTIONS, MAX_TOTAL_ENTRIES};
pub use lodestar_filter::strictness::{CATALOG, catalog};

/// Lists refreshed at once.
pub const PARALLEL: usize = 2;
/// How often due subscriptions are looked for.
const TICK: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Limits {
    pub max_download: usize,
    pub max_expanded: usize,
    /// One whole fetch, redirects and body included: a slow or dripping
    /// server can hold one of the [`PARALLEL`] refreshes up only this long.
    pub fetch_timeout: Duration,
    /// Tests' fake list server speaks plain http, floor lists included.
    #[cfg(test)]
    pub http_floor: bool,
}

impl Limits {
    pub fn from_config(c: &Subscriptions) -> Limits {
        Limits {
            max_download: (c.max_download_mib.max(1) << 20) as usize,
            max_expanded: (c.max_expanded_mib.max(1) << 20) as usize,
            fetch_timeout: FETCH_TIMEOUT,
            #[cfg(test)]
            http_floor: false,
        }
    }
}

/// Whether `url` is https, as a floor list's must be.
pub fn is_https(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| u.scheme() == "https")
}

/// A list's server as the log names it: scheme, host and port, nothing
/// else of its address. The list's id beside it says which list.
fn server(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) if u.has_host() => u.origin().ascii_serialization(),
        _ => "?".to_owned(),
    }
}

/// Adds the configured lists to the store (existing ones are kept as they
/// are; removing a list is a weakening change made through the API). The
/// lists stored and configured together are at most [`MAX_SUBSCRIPTIONS`].
pub fn sync_config(store: &mut Store, c: &Subscriptions) -> Result<(), String> {
    let interval = |h: Option<u64>| (h.unwrap_or(c.refresh_hours).max(1) * 3600) as i64;
    // Every entry is checked first, so a bad one stores nothing.
    for l in &c.lists {
        if l.floor && !is_https(&l.url) {
            return Err("subscriptions: a list that joins the floor needs an https URL".into());
        }
    }
    {
        // Only lists the config adds count against the bound: a store that
        // already holds more (from a restore, say) starts as it is.
        let stored = store.subscriptions().map_err(|e| e.to_string())?;
        let known: std::collections::HashSet<&str> =
            stored.iter().map(|s| s.url.as_str()).collect();
        let mut added = std::collections::HashSet::new();
        for key in &c.catalog {
            if let Some(e) = catalog(key)
                && !known.contains(e.url)
            {
                added.insert(e.url);
            }
        }
        added.extend(
            c.lists
                .iter()
                .map(|l| l.url.as_str())
                .filter(|u| !known.contains(u)),
        );
        if !added.is_empty() && stored.len() + added.len() > MAX_SUBSCRIPTIONS {
            return Err(format!("subscriptions: at most {MAX_SUBSCRIPTIONS} lists"));
        }
    }
    // A refused entry is named by its place.
    for (i, key) in c.catalog.iter().enumerate() {
        let e = catalog(key).ok_or_else(|| {
            format!(
                "subscriptions: catalog entry {} isn't a key that `lodestar lists` shows",
                i + 1
            )
        })?;
        store
            .add_subscription(&NewSubscription {
                url: e.url,
                name: e.name,
                kind: IP,
                format: Some(e.format.as_str()),
                action: Action::Drop.code(),
                floor: false,
                interval_secs: interval(None),
            })
            .map_err(|e| e.to_string())?;
    }
    for (i, l) in c.lists.iter().enumerate() {
        if let Some(f) = &l.format {
            let format = Format::from_name(f).ok_or_else(|| {
                format!("subscriptions: list {}'s format isn't a known one", i + 1)
            })?;
            if format.is_ip() != (l.kind == ListKind::Ip) {
                return Err(format!(
                    "subscriptions: {f} doesn't fit a {:?} list",
                    l.kind
                ));
            }
        }
        if l.floor && l.kind != ListKind::Content {
            return Err("subscriptions: only content lists can join the floor".into());
        }
        let action = match l.action {
            ListAction::Drop => Action::Drop,
            ListAction::Quarantine => Action::Quarantine,
        };
        // An existing list is kept as it is, so the config can't mark it
        // as part of the floor: that's done in the app, with the password.
        if l.floor {
            let existing = store.subscriptions().map_err(|e| e.to_string())?;
            if let Some(s) = existing.iter().find(|s| s.url == l.url && !s.floor) {
                log_event!(
                    events::FILTERS_SUBSCRIPTION_FLOOR_IGNORED,
                    list = Count(s.id as u64),
                    url = Url::new(&server(&l.url))
                );
            }
        }
        store
            .add_subscription(&NewSubscription {
                url: &l.url,
                name: l.name.as_deref().unwrap_or(&l.url),
                kind: if l.kind == ListKind::Ip { IP } else { CONTENT },
                format: l.format.as_deref(),
                action: action.code(),
                floor: l.floor,
                interval_secs: interval(l.refresh_hours),
            })
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub use lodestar_filter::lists::apply;

/// Redirects a list download follows, each checked like the first URL.
const MAX_REDIRECTS: usize = 5;
/// A whole list download, at most.
const FETCH_TIMEOUT: Duration = Duration::from_secs(300);

/// A parsed list, encoded for the store, with the form the gate reads.
struct Parsed {
    data: Vec<u8>,
    entries: i64,
    /// For an IP list, the set `data` encodes.
    ips: Option<IpSet>,
    counts: ListCounts,
}

fn parse(sub: &Subscription, text: &str) -> Result<Parsed, String> {
    let format = match &sub.format {
        Some(f) => Format::from_name(f).ok_or("unknown format")?,
        None => lists::detect(text).ok_or("couldn't tell the list's format")?,
    };
    if format.is_ip() != (sub.kind == IP) {
        return Err(format!(
            "a {} list in a subscription of the other kind",
            format.as_str()
        ));
    }
    if format.is_ip() {
        let p = lists::parse_ips(text, format);
        let counts = p.counts();
        let set = IpSet::new(p.entries);
        let entries = set.len() as i64;
        Ok(Parsed {
            data: set.encode(),
            entries,
            ips: Some(set),
            counts,
        })
    } else {
        // In order and each once, as the gate reads it.
        let p = lists::parse_hashes(text);
        let entries = p.entries.len() as i64;
        Ok(Parsed {
            counts: p.counts(),
            data: p.entries.concat(),
            entries,
            ips: None,
        })
    }
}

/// The gate's verdict on `parsed` against what `sub` has applied in
/// `store`. A stored version or window that doesn't decode reads as
/// none: the window then opens at what's applied.
fn judge(
    store: &Store,
    sub: &Subscription,
    parsed: &Parsed,
    now: i64,
) -> Result<gate::Verdict, String> {
    let applied = store
        .subscription_data(sub.id, false)
        .map_err(|e| e.to_string())?;
    let state = sub.gate.as_deref().and_then(gate::State::decode);
    let mut verdict = match &parsed.ips {
        Some(next) => {
            let old = applied.as_deref().and_then(IpSet::decode);
            gate::judge(
                old.as_ref().map(Version::Ip),
                Version::Ip(next),
                state,
                sub.floor,
                now,
            )
        }
        None => {
            let old = applied.as_deref().map(lists::sorted_hashes);
            let (next, _) = parsed.data.as_chunks::<20>();
            gate::judge(
                old.as_deref().map(Version::Content),
                Version::Content(next),
                state,
                sub.floor,
                now,
            )
        }
    };
    if verdict.hold.is_none()
        && let Some(applied) = applied
    {
        let read = store
            .list_counts(sub.id, false)
            .map_err(|e| e.to_string())?;
        // An applied version without counts is taken to have read whole,
        // or as this one did when it's the same.
        let read = match read {
            None if applied == parsed.data => parsed.counts,
            read => read.unwrap_or_default(),
        };
        verdict.hold = gate::judge_reading(Some(read), parsed.counts);
    }
    Ok(verdict)
}

/// Whether applying `entries` for `sub` keeps the enabled lists of its
/// kind within [`MAX_TOTAL_ENTRIES`] together.
fn within_total(store: &Store, sub: &Subscription, entries: i64) -> Result<bool, String> {
    let others: i64 = store
        .subscriptions()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|s| s.id != sub.id && s.enabled && s.kind == sub.kind)
        .map(|s| s.entries.max(0))
        .sum();
    Ok(others.saturating_add(entries.max(0)) <= MAX_TOTAL_ENTRIES as i64)
}

/// What a fetch brought back, before it's recorded.
enum Fetched {
    New {
        parsed: Parsed,
        etag: Option<String>,
        last_modified: Option<String>,
    },
    Unchanged,
    Failed(String),
}

/// A fetch, judged under the store's lock. One per refresh, moved once,
/// so the large variant isn't boxed.
#[allow(clippy::large_enum_variant)]
enum Judged {
    New {
        parsed: Parsed,
        etag: Option<String>,
        last_modified: Option<String>,
        verdict: gate::Verdict,
    },
    Unchanged,
    Failed(String),
}

/// A download: the body and its validators, or "not modified".
enum Download {
    NotModified,
    Body {
        body: Vec<u8>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

/// Downloads one list with a conditional request, capped in size and in
/// time: [`Limits::fetch_timeout`] covers every hop and the whole body.
async fn download(
    route: &UpdateRoute,
    limits: &Limits,
    sub: &Subscription,
) -> Result<Download, String> {
    #[cfg(test)]
    let http_floor = limits.http_floor;
    #[cfg(not(test))]
    let http_floor = false;
    if sub.floor && !http_floor && !is_https(&sub.url) {
        return Err("a floor list is fetched over https only".into());
    }
    tokio::time::timeout(limits.fetch_timeout, download_within(route, limits, sub))
        .await
        .unwrap_or_else(|_| Err("download failed: it took longer than the time limit".into()))
}

async fn download_within(
    route: &UpdateRoute,
    limits: &Limits,
    sub: &Subscription,
) -> Result<Download, String> {
    use reqwest::header::{HeaderValue, IF_MODIFIED_SINCE, IF_NONE_MATCH, LOCATION};
    let mut url =
        reqwest::Url::parse(&sub.url).map_err(|_| "the list's URL doesn't parse".to_owned())?;
    let mut hops = 0;
    // Every hop goes through the guard's `send`, which checks the URL and
    // every address its name resolves to; a GET is safe to repeat.
    let (mut resp, conditional) = loop {
        let mut req = reqwest::Request::new(reqwest::Method::GET, url.clone());
        let validators = [
            (IF_NONE_MATCH, &sub.etag),
            (IF_MODIFIED_SINCE, &sub.last_modified),
        ];
        for (name, value) in validators {
            if let Some(v) = value.as_deref().and_then(|v| HeaderValue::from_str(v).ok()) {
                req.headers_mut().insert(name, v);
            }
        }
        let conditional = !req.headers().is_empty();
        let resp = route
            .send_detailed(limits.fetch_timeout, req)
            .await
            .map_err(|e| match e {
                RouteSendError::RouteDown => {
                    "download failed: the network route is down".to_owned()
                }
                // A hop's URL came from the server's Location header, so
                // the guard's advice on credential fields doesn't apply.
                RouteSendError::Net(NetError::InvalidUrl(_)) if hops > 0 => {
                    "download failed: a redirect without a usable location".to_owned()
                }
                RouteSendError::Net(e) => format!("download failed: {e}"),
            })?;
        if !matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            break (resp, conditional);
        }
        hops += 1;
        if hops > MAX_REDIRECTS {
            return Err("download failed: too many redirects".into());
        }
        let target = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|loc| resp.url().join(loc).ok())
            .ok_or("download failed: a redirect without a usable location")?;
        if resp.url().scheme() == "https" && target.scheme() != "https" {
            return Err("download failed: refused a redirect from https to http".into());
        }
        url = target;
    };
    match resp.status().as_u16() {
        // Only an answer to a request that asked whether anything changed.
        304 if conditional => return Ok(Download::NotModified),
        200 => {}
        code => return Err(format!("the server answered HTTP {code}")),
    }
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let (etag, last_modified) = (header("etag"), header("last-modified"));
    // Sized from the length the server states, never past the limit: the
    // body grows from there only as far as it really is.
    let stated = resp.content_length().unwrap_or(0);
    let mut body = Vec::with_capacity(
        usize::try_from(stated)
            .unwrap_or(usize::MAX)
            .min(limits.max_download),
    );
    while let Some(chunk) = resp
        .chunk()
        .await
        // reqwest's text can quote the URL, which can carry a key.
        .map_err(|_| "download failed: the connection broke while reading the list".to_owned())?
    {
        let len = body.len() + chunk.len();
        if len > limits.max_download {
            return Err("the list is larger than the download limit".into());
        }
        if len > body.capacity() {
            // Doubling, but never past the limit.
            let grown = body
                .capacity()
                .saturating_mul(2)
                .clamp(len, limits.max_download);
            body.reserve_exact(grown - body.len());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Download::Body {
        body,
        etag,
        last_modified,
    })
}

/// Decodes and parses a downloaded list (CPU-bound).
fn parse_download(sub: &Subscription, limits: &Limits, download: Download) -> Fetched {
    let (body, etag, last_modified) = match download {
        Download::NotModified => return Fetched::Unchanged,
        Download::Body {
            body,
            etag,
            last_modified,
        } => (body, etag, last_modified),
    };
    // The body moves into the decode, which keeps it as the text or lets
    // it go once it's expanded.
    let text = match lists::decode(body, limits.max_expanded) {
        Ok(t) => t,
        Err(e) => return Fetched::Failed(e.to_string()),
    };
    match parse(sub, &text) {
        Ok(parsed) => Fetched::New {
            parsed,
            etag,
            last_modified,
        },
        Err(e) => Fetched::Failed(e),
    }
}

/// Records what a fetch brought back. Returns whether the applied
/// version changed.
fn record(store: &mut Store, asked: &Subscription, fetched: Fetched, now: i64) -> bool {
    // Read again under the lock: the list may have changed since the
    // refresh read it (its window, its floor mark, its applied version).
    let sub = match store.subscription(asked.id) {
        Ok(Some(s)) => s,
        Ok(None) => return false,
        Err(e) => {
            log_event!(
                events::FILTERS_SUBSCRIPTION_RECORD_FAILED,
                list = Count(asked.id as u64),
                error = Error::new(&e)
            );
            return false;
        }
    };
    let sub = &sub;
    // Asked for whole, only to count its lines, and the server sent what
    // it last did: that was judged, and perhaps turned down, before.
    if let Fetched::New {
        parsed,
        etag,
        last_modified,
    } = &fetched
        && asked.etag.is_none()
        && asked.last_modified.is_none()
        && same_version(sub, etag.as_deref(), last_modified.as_deref())
        // A list that never applied a version takes any with entries.
        && (sub.updated_at.is_some() || parsed.entries == 0)
    {
        let why = asked.error.as_deref().filter(|_| asked.status == "held");
        if let Err(e) = store.record_reread(sub.id, now, &parsed.data, parsed.counts, why) {
            log_event!(
                events::FILTERS_SUBSCRIPTION_RECORD_FAILED,
                list = Count(sub.id as u64),
                error = Error::new(&e)
            );
        }
        return false;
    }
    // A new version is judged first: the gate, then, for one that would
    // apply, the total.
    let fetched = match fetched {
        Fetched::New {
            parsed,
            etag,
            last_modified,
        } => match judge(store, sub, &parsed, now).and_then(|v| {
            if v.hold.is_some() {
                return Ok((v, true));
            }
            within_total(store, sub, parsed.entries).map(|ok| (v, ok))
        }) {
            Ok((verdict, true)) => Judged::New {
                parsed,
                etag,
                last_modified,
                verdict,
            },
            Ok((_, false)) => Judged::Failed(format!(
                "kept the applied version: your lists together would hold more than \
                 {MAX_TOTAL_ENTRIES} entries"
            )),
            Err(e) => Judged::Failed(e),
        },
        Fetched::Unchanged => Judged::Unchanged,
        Fetched::Failed(why) => Judged::Failed(why),
    };
    let held_why;
    let mut gate_state = Vec::new();
    let (refresh, changed) = match &fetched {
        Judged::Unchanged => (Refresh::Unchanged, false),
        Judged::Failed(why) => {
            // `why` can quote the URL; the list's status in the app has it.
            log_event!(
                events::FILTERS_SUBSCRIPTION_REFRESH_FAILED,
                list = Count(sub.id as u64),
                url = Url::new(&server(&sub.url))
            );
            (Refresh::Failed(why), false)
        }
        Judged::New {
            parsed,
            etag,
            last_modified,
            verdict,
        } => {
            let (etag, last_modified) = (etag.as_deref(), last_modified.as_deref());
            held_why = verdict.hold.as_ref().map(ToString::to_string);
            gate_state = verdict.state.encode();
            match &held_why {
                Some(why) => {
                    log_event!(
                        events::FILTERS_SUBSCRIPTION_HELD,
                        list = Count(sub.id as u64),
                        url = Url::new(&server(&sub.url))
                    );
                    let r = Refresh::Held {
                        data: &parsed.data,
                        entries: parsed.entries,
                        etag,
                        last_modified,
                        why,
                    };
                    (r, false)
                }
                None => {
                    let r = Refresh::Updated {
                        data: &parsed.data,
                        entries: parsed.entries,
                        etag,
                        last_modified,
                    };
                    (r, true)
                }
            }
        }
    };
    let gate = matches!(refresh, Refresh::Updated { .. }).then_some(gate_state.as_slice());
    let counts = match &fetched {
        Judged::New { parsed, .. } => Some(parsed.counts),
        _ => None,
    };
    match store.record_refresh_counted(sub.id, now, &refresh, gate, counts) {
        Ok(0) => {}
        Ok(kept) => {
            // A floor-marked list only adds (§2.7).
            let source = lodestar_store::FloorSource::List(sub.id);
            crate::floor::log_pending(&source, kept);
            crate::floor::KEPT.fetch_add(kept as u64, std::sync::atomic::Ordering::Relaxed);
        }
        Err(e) => {
            log_event!(
                events::FILTERS_SUBSCRIPTION_RECORD_FAILED,
                list = Count(sub.id as u64),
                error = Error::new(&e)
            );
            return false;
        }
    }
    changed
}

/// A list's error from its download until its refresh is recorded.
const UNFINISHED: &str = "it didn't finish";
/// How soon a refresh that didn't finish is tried again, in seconds.
const RETRY_UNFINISHED: i64 = 3600;

fn due(s: &Subscription, now: i64) -> bool {
    let wait = if s.unfinished {
        s.interval_secs.min(RETRY_UNFINISHED)
    } else {
        s.interval_secs
    };
    s.enabled && s.checked_at.is_none_or(|t| now - t >= wait)
}

/// Whether a response's validators are the ones stored with the version
/// the server last sent.
fn same_version(sub: &Subscription, etag: Option<&str>, last_modified: Option<&str>) -> bool {
    fn strong(e: &str) -> &str {
        e.strip_prefix("W/").unwrap_or(e)
    }
    match &sub.etag {
        Some(e) => etag.map(strong) == Some(strong(e)),
        None => sub.last_modified.is_some() && sub.last_modified.as_deref() == last_modified,
    }
}

fn lock(store: &Mutex<Store>) -> std::sync::MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

/// Refreshes every due subscription, then re-applies if anything changed.
/// Returns how many were refreshed. [`PARALLEL`] lists refresh at once,
/// the longest unchecked first, so one slow list holds up only its own
/// slot. Downloads are async; parsing and the store run on the blocking
/// pool.
pub async fn refresh_due(
    store: &Arc<Mutex<Store>>,
    route: &UpdateRoute,
    limits: &Limits,
    filter: &Arc<Handle>,
    ips: &Arc<SharedIps>,
    now: i64,
) -> usize {
    let st = store.clone();
    let subs = match tokio::task::spawn_blocking(move || lock(&st).subscriptions()).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            log_event!(
                events::FILTERS_SUBSCRIPTIONS_READ_FAILED,
                error = Error::new(&e)
            );
            return 0;
        }
        Err(_) => return 0,
    };
    let mut due: Vec<Subscription> = subs.into_iter().filter(|s| due(s, now)).collect();
    let st = store.clone();
    let due = tokio::task::spawn_blocking(move || {
        let s = lock(&st);
        // A version read before its counts were kept is asked for whole.
        for sub in &mut due {
            if !s.list_counted(sub.id).unwrap_or(false) {
                (sub.etag, sub.last_modified) = (None, None);
            }
        }
        due
    })
    .await;
    let Ok(mut due) = due else { return 0 };
    // Never checked first, then the longest unchecked.
    due.sort_by_key(|s| (s.checked_at.is_some(), s.checked_at, s.id));
    let count = due.len();
    let slots = Arc::new(Semaphore::new(PARALLEL));
    // Dropped with this future at shutdown, which aborts what's running.
    let mut running = tokio::task::JoinSet::new();
    for sub in due {
        // Taken here, in order, so lists start longest unchecked first.
        let Ok(slot) = slots.clone().acquire_owned().await else {
            break;
        };
        let (st, route, limits) = (store.clone(), route.clone(), limits.clone());
        running.spawn(async move {
            let _slot = slot;
            let download = download(&route, &limits, &sub).await;
            tokio::task::spawn_blocking(move || {
                if matches!(download, Ok(Download::Body { .. })) {
                    // Best effort: the refresh records it again at its end.
                    let _ = lock(&st).note_list_checked(sub.id, now, UNFINISHED);
                }
                let fetched = match download {
                    Ok(d) => parse_download(&sub, &limits, d),
                    Err(e) => Fetched::Failed(e),
                };
                record(&mut lock(&st), &sub, fetched, now)
            })
            .await
            .unwrap_or(false)
        });
    }
    let mut changed = false;
    while let Some(done) = running.join_next().await {
        changed |= done.unwrap_or(false);
    }
    // Loaded again after a change, and whenever the engine is behind the
    // store's lists (an earlier load failed, or a change elsewhere didn't
    // load them): what waits to be judged is judged only once it's not.
    let (st, filter, ips) = (store.clone(), filter.clone(), ips.clone());
    let applied = tokio::task::spawn_blocking(move || {
        let s = lock(&st);
        let behind = s
            .lists_epoch()
            .is_ok_and(|epoch| epoch > filter.current().lists_epoch);
        if changed || behind {
            apply(&s, &filter, &ips)
        } else {
            Ok(())
        }
    })
    .await;
    if let Ok(Err(e)) = applied {
        log_event!(
            events::FILTERS_SUBSCRIPTIONS_APPLY_FAILED,
            error = Error::new(&e)
        );
    }
    count
}

/// Checks for due subscriptions every minute until shutdown, fetching
/// through `route`.
pub async fn run(
    store: Arc<Mutex<Store>>,
    limits: Limits,
    route: UpdateRoute,
    filter: Arc<Handle>,
    ips: Arc<SharedIps>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = refresh_due(&store, &route, &limits, &filter, &ips, crate::unix_now()) => {}
            _ = shutdown.changed() => return,
        }
        tokio::select! {
            _ = tokio::time::sleep(TICK) => {}
            _ = shutdown.changed() => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SubscribedList;
    use lodestar_filter::{CoreRule, Engine, Item, RuleRef};
    use lodestar_integrations::net::{GuardedClient, NetPolicy};
    use lodestar_store::StoreConfig;
    use std::collections::HashSet;
    use std::net::IpAddr;

    /// A route whose client reaches what `policy` allows (the fake list
    /// server is on loopback).
    fn route_with(policy: NetPolicy) -> UpdateRoute {
        UpdateRoute::fixed(GuardedClient::new(policy, FETCH_TIMEOUT).unwrap())
    }

    fn loopback() -> UpdateRoute {
        route_with(NetPolicy::download_client())
    }

    #[test]
    fn catalog_is_well_formed() {
        let mut keys = HashSet::new();
        for e in CATALOG {
            assert!(keys.insert(e.key), "duplicate {}", e.key);
            assert!(e.url.starts_with("https://"), "{}", e.key);
            assert!(e.format.is_ip());
        }
    }

    /// A tiny HTTP server for one test: serves `body` with an ETag, and
    /// 304 when asked with it.
    fn serve(responses: Vec<(u16, Vec<u8>)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/list", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, body) in responses {
                let (mut sock, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                seen.push(head);
                // A 302's body is where it redirects to.
                if status == 302 {
                    let to = String::from_utf8(body).unwrap();
                    write!(
                        sock,
                        "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                    continue;
                }
                let reason = if status == 304 { "Not Modified" } else { "OK" };
                write!(
                    sock,
                    "HTTP/1.1 {status} {reason}\r\nETag: \"v{}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    seen.len(),
                    body.len()
                )
                .unwrap();
                sock.write_all(&body).unwrap();
            }
            seen
        });
        (url, handle)
    }

    #[allow(clippy::type_complexity)]
    fn setup(
        lists: Vec<SubscribedList>,
    ) -> (Arc<Mutex<Store>>, Arc<Handle>, Arc<SharedIps>, Limits) {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        // The fake list server speaks http, which the config refuses for
        // a floor list: those are added as the app adds them.
        let (floor, lists): (Vec<_>, Vec<_>) = lists.into_iter().partition(|l| l.floor);
        let config = Subscriptions {
            lists,
            ..Subscriptions::default()
        };
        sync_config(&mut store, &config).unwrap();
        for l in &floor {
            store
                .add_subscription(&NewSubscription {
                    url: &l.url,
                    name: &l.url,
                    kind: CONTENT,
                    format: None,
                    action: Action::Drop.code(),
                    floor: true,
                    interval_secs: 86_400,
                })
                .unwrap();
        }
        let limits = Limits {
            http_floor: true,
            ..Limits::from_config(&config)
        };
        (
            Arc::new(Mutex::new(store)),
            Arc::new(lodestar_pipeline::default_filter()),
            Arc::new(SharedIps::default()),
            limits,
        )
    }

    fn list(url: &str, kind: ListKind, floor: bool) -> SubscribedList {
        SubscribedList {
            url: url.to_owned(),
            name: None,
            kind,
            format: None,
            action: ListAction::Drop,
            floor,
            refresh_hours: None,
        }
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[tokio::test]
    async fn ip_lists_refresh_conditionally_and_hold_suspicious_versions() {
        let v1 = b"# test\n8.0.0.0/8\n172.32.0.0/12\n193.168.0.0/16\n".to_vec();
        let shrunk = b"193.168.0.0/16\n".to_vec();
        let (url, server) = serve(vec![(200, v1), (304, Vec::new()), (200, shrunk)]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        let agent = loopback();
        assert_eq!(
            refresh_due(&store, &agent, &limits, &filter, &ips, 1_000).await,
            1
        );
        assert!(ips.contains(ip("8.1.2.3")) && ips.contains(ip("193.168.4.5")));
        assert!(!ips.contains(ip("11.0.0.1")));
        // Not due again until the interval passes.
        assert_eq!(
            refresh_due(&store, &agent, &limits, &filter, &ips, 2_000).await,
            0
        );
        let later = 1_000 + 86_400;
        assert_eq!(
            refresh_due(&store, &agent, &limits, &filter, &ips, later).await,
            1
        );
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert_eq!(sub.status, "unchanged");
        // Almost every address the list blocked is gone: held, and the
        // applied version stays.
        refresh_due(&store, &agent, &limits, &filter, &ips, later + 86_400).await;
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert_eq!(sub.status, "held");
        assert!(
            sub.error
                .unwrap()
                .contains("stops blocking 99% of the addresses")
        );
        assert!(ips.contains(ip("8.1.2.3")));
        let requests = server.join().unwrap();
        assert!(
            requests[1]
                .to_ascii_lowercase()
                .contains("if-none-match: \"v1\"")
        );
    }

    /// A version with far more unreadable lines than the applied one
    /// waits; each version's counts are kept. A version kept without
    /// counts is fetched whole, never asked about.
    #[tokio::test]
    async fn versions_keep_their_counts_and_a_worse_one_waits() {
        let good: String = (1..=9).map(|i| format!("8.{i}.0.0/16\n")).collect();
        let worse = format!("{good}nonsense\nmore nonsense\n");
        let (url, server) = serve(vec![
            (200, good.clone().into_bytes()),
            (200, worse.into_bytes()),
        ]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        {
            // As a build from before the counts left it.
            let set = IpSet::new(lists::parse_ips(&good, Format::Cidr).entries);
            let v = Refresh::Updated {
                data: &set.encode(),
                entries: set.len() as i64,
                etag: Some("\"v1\""),
                last_modified: None,
            };
            store.lock().unwrap().record_refresh(sub.id, 0, &v).unwrap();
        }
        let day = 86_400;
        refresh_due(&store, &loopback(), &limits, &filter, &ips, day).await;
        let counts = |pending| {
            let s = store.lock().unwrap();
            let c = s.list_counts(sub.id, pending).unwrap();
            c.map(|c| (c.lines, c.invalid, c.truncated))
        };
        assert_eq!(counts(false), Some((9, 0, 0)));
        refresh_due(&store, &loopback(), &limits, &filter, &ips, 2 * day).await;
        let now = store.lock().unwrap().subscription(sub.id).unwrap().unwrap();
        assert_eq!(now.status, "held");
        assert_eq!(
            now.error.as_deref(),
            Some("18% of its lines couldn't be read, up from 0%")
        );
        assert_eq!(
            (counts(false), counts(true)),
            (Some((9, 0, 0)), Some((11, 2, 0)))
        );
        let requests = server.join().unwrap();
        let conditional = |r: &String| r.to_ascii_lowercase().contains("if-none-match");
        assert!(!conditional(&requests[0]) && conditional(&requests[1]));
    }

    /// A version turned down before its list had counts stays turned down:
    /// fetched whole, it's neither held again nor applied, and then the
    /// list is asked about as usual.
    #[tokio::test]
    async fn a_declined_version_stays_declined_when_fetched_whole() {
        let v1: String = (1..=9).map(|i| format!("8.{i}.0.0/16\n")).collect();
        let v2 = "8.1.0.0/16\n";
        let (url, server) = serve(vec![(200, v2.as_bytes().to_vec()), (304, vec![])]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        let encoded = |t: &str| IpSet::new(lists::parse_ips(t, Format::Cidr).entries).encode();
        {
            let mut s = store.lock().unwrap();
            let updated = Refresh::Updated {
                data: &encoded(&v1),
                entries: 9,
                etag: Some("\"v0\""),
                last_modified: None,
            };
            s.record_refresh(sub.id, 0, &updated).unwrap();
            let held = Refresh::Held {
                data: &encoded(v2),
                entries: 1,
                etag: Some("\"v1\""),
                last_modified: None,
                why: "held",
            };
            s.record_refresh(sub.id, 0, &held).unwrap();
            assert!(s.resolve_held_gated(sub.id, false, 0, None).unwrap());
        }
        for day in [40, 41] {
            refresh_due(&store, &loopback(), &limits, &filter, &ips, day * 86_400).await;
            let s = store.lock().unwrap();
            assert_eq!(
                s.subscription_data(sub.id, false).unwrap(),
                Some(encoded(&v1))
            );
            assert_eq!(s.subscription_data(sub.id, true).unwrap(), None);
            let now = s.subscription(sub.id).unwrap().unwrap();
            assert_eq!((now.status.as_str(), now.error), ("unchanged", None));
        }
        let requests = server.join().unwrap();
        let conditional = |r: &String| r.to_ascii_lowercase().contains("if-none-match");
        assert!(!conditional(&requests[0]) && conditional(&requests[1]));
    }

    /// The validators a version came with, sent again.
    #[test]
    fn validators_name_a_version() {
        let (store, ..) = setup(vec![list("https://a.example/l", ListKind::Ip, false)]);
        let mut sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        for (etag, modified, got_etag, got_modified, want) in [
            (Some("\"a\""), None, Some("\"a\""), None, true),
            (Some("\"a\""), None, Some("W/\"a\""), None, true),
            (Some("W/\"a\""), None, Some("\"a\""), None, true),
            (Some("\"a\""), Some("x"), Some("\"b\""), Some("x"), false),
            (Some("\"a\""), Some("x"), None, Some("x"), false),
            (None, Some("x"), None, Some("x"), true),
            (None, Some("x"), None, Some("y"), false),
            (None, Some("x"), None, None, false),
            (None, None, None, None, false),
        ] {
            sub.etag = etag.map(str::to_owned);
            sub.last_modified = modified.map(str::to_owned);
            let got = same_version(&sub, got_etag, got_modified);
            assert_eq!(
                got, want,
                "{etag:?} {modified:?} {got_etag:?} {got_modified:?}"
            );
        }
    }

    /// A list whose versions have no counts, asked for whole: what waits
    /// keeps waiting for its reason, and a version that's new is judged.
    #[test]
    fn a_whole_fetch_judges_only_what_is_new() {
        let (store, ..) = setup(vec![list("https://a.example/l", ListKind::Ip, false)]);
        let mut s = store.lock().unwrap();
        let id = s.subscriptions().unwrap()[0].id;
        let read = |sub: &Subscription, text: &str, etag: &str| Fetched::New {
            parsed: parse(sub, text).unwrap(),
            etag: Some(etag.to_owned()),
            last_modified: None,
        };
        let sub = s.subscription(id).unwrap().unwrap();
        let v1 = parse(&sub, "8.1.0.0/16\n8.2.0.0/16\n").unwrap().data;
        let v2 = parse(&sub, "8.1.0.0/16\n").unwrap().data;
        let updated = Refresh::Updated {
            data: &v1,
            entries: 2,
            etag: Some("1"),
            last_modified: None,
        };
        s.record_refresh(id, 1, &updated).unwrap();
        let held = Refresh::Held {
            data: &v2,
            entries: 1,
            etag: Some("2"),
            last_modified: None,
            why: "its reason",
        };
        s.record_refresh(id, 2, &held).unwrap();
        let mut asked = s.subscription(id).unwrap().unwrap();
        (asked.etag, asked.last_modified) = (None, None);
        assert!(!record(
            &mut s,
            &asked,
            read(&asked, "8.1.0.0/16\n", "2"),
            3
        ));
        let now = s.subscription(id).unwrap().unwrap();
        assert_eq!(
            (now.status.as_str(), now.error.as_deref()),
            ("held", Some("its reason"))
        );
        // New, with a line that doesn't read: judged, and it waits.
        let text = "8.1.0.0/16\n8.2.0.0/16\n8.3.0.0/16\nnonsense\n";
        assert!(!record(&mut s, &asked, read(&asked, text, "3"), 4));
        let now = s.subscription(id).unwrap().unwrap();
        assert_eq!(
            now.error.as_deref(),
            Some("25% of its lines couldn't be read")
        );
        // New, and it all reads: it applies.
        let text = "8.1.0.0/16\n8.2.0.0/16\n8.3.0.0/16\n";
        assert!(record(&mut s, &asked, read(&asked, text, "4"), 5));
    }

    /// The first version applies even when it's cut short; a later one
    /// that is waits when the applied one wasn't.
    #[test]
    fn a_cut_version_waits_after_a_whole_one() {
        let (store, ..) = setup(vec![list("https://a.example/l", ListKind::Ip, false)]);
        let mut s = store.lock().unwrap();
        let sub = s.subscriptions().unwrap().remove(0);
        let read = |truncated: i64| {
            let text = format!("8.1.0.0/16\n8.2.0.{truncated}/32\n");
            let mut p = parse(&sub, &text).unwrap();
            p.counts.truncated = truncated;
            Fetched::New {
                parsed: p,
                etag: None,
                last_modified: None,
            }
        };
        let cut = |s: &Store, pending| s.list_counts(sub.id, pending).unwrap().unwrap().truncated;
        assert!(record(&mut s, &sub, read(7), 1));
        assert_eq!(cut(&s, false), 7);
        assert!(record(&mut s, &sub, read(0), 2));
        assert!(!record(&mut s, &sub, read(5), 3));
        assert_eq!((cut(&s, false), cut(&s, true)), (0, 5));
        assert_eq!(s.subscription(sub.id).unwrap().unwrap().status, "held");
    }

    /// A list is marked before what was downloaded is read.
    #[tokio::test]
    async fn a_download_is_noted_before_it_is_read() {
        let (url, server) = serve(vec![(200, b"8.1.0.0/16\n".to_vec())]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        store
            .lock()
            .unwrap()
            .connection()
            .execute_batch(
                "CREATE TEMP TABLE seen (n INTEGER PRIMARY KEY, status TEXT, at INTEGER);
                 CREATE TEMP TRIGGER see AFTER UPDATE OF checked_at ON main.subscriptions
                 BEGIN INSERT INTO seen (status, at) VALUES (NEW.status, NEW.checked_at); END;",
            )
            .unwrap();
        refresh_due(&store, &loopback(), &limits, &filter, &ips, 9).await;
        let s = store.lock().unwrap();
        let mut stmt = s
            .connection()
            .prepare("SELECT status, at FROM seen ORDER BY n")
            .unwrap();
        let seen: Vec<(String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(seen, [("error".into(), 9), ("ok".into(), 9)]);
        server.join().unwrap();
    }

    /// "Not changed" only answers a request that asked.
    #[tokio::test]
    async fn a_first_fetch_needs_the_list() {
        let (url, server) = serve(vec![(304, vec![])]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        refresh_due(&store, &loopback(), &limits, &filter, &ips, 1).await;
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert_eq!(sub.error.as_deref(), Some("the server answered HTTP 304"));
        server.join().unwrap();
    }

    /// A refresh that never got recorded says so, and is tried again
    /// sooner than the next one is due.
    #[test]
    fn an_unfinished_refresh_is_tried_again_soon() {
        let (store, ..) = setup(vec![list("https://a.example/l", ListKind::Ip, false)]);
        let mut s = store.lock().unwrap();
        let id = s.subscriptions().unwrap()[0].id;
        let at = |s: &Store, now| due(&s.subscription(id).unwrap().unwrap(), now);
        s.note_list_checked(id, 1000, UNFINISHED).unwrap();
        assert!(!at(&s, 1000 + RETRY_UNFINISHED - 1));
        assert!(at(&s, 1000 + RETRY_UNFINISHED));
        s.record_refresh(id, 1000, &Refresh::Unchanged).unwrap();
        assert!(!at(&s, 1000 + RETRY_UNFINISHED));
        // So is one of a list with a version that waits, for its reason.
        let held = Refresh::Held {
            data: b"v",
            entries: 1,
            etag: None,
            last_modified: None,
            why: "its reason",
        };
        s.record_refresh(id, 2000, &held).unwrap();
        assert!(!at(&s, 2000 + RETRY_UNFINISHED));
        s.note_list_checked(id, 2000, UNFINISHED).unwrap();
        assert!(at(&s, 2000 + RETRY_UNFINISHED));
        let sub = s.subscription(id).unwrap().unwrap();
        assert_eq!(
            (sub.status.as_str(), sub.error.as_deref()),
            ("held", Some("its reason"))
        );
        s.record_reread(id, 2000, b"v", ListCounts::default(), Some("its reason"))
            .unwrap();
        assert!(!at(&s, 2000 + RETRY_UNFINISHED));
    }

    /// The applied version, kept without counts, that comes back as it was
    /// applies whatever its lines: it isn't held against itself.
    #[test]
    fn an_unchanged_version_without_counts_applies() {
        let (store, ..) = setup(vec![list("https://a.example/l", ListKind::Ip, false)]);
        let mut s = store.lock().unwrap();
        let sub = s.subscriptions().unwrap().remove(0);
        let text = "8.1.0.0/16\n8.2.0.0/16\nnonsense\n";
        let parsed = parse(&sub, text).unwrap();
        let v = Refresh::Updated {
            data: &parsed.data,
            entries: 2,
            etag: None,
            last_modified: None,
        };
        s.record_refresh(sub.id, 1, &v).unwrap();
        assert_eq!(s.list_counts(sub.id, false).unwrap(), None);
        let counts = parsed.counts;
        let fetched = Fetched::New {
            parsed,
            etag: None,
            last_modified: None,
        };
        assert!(record(&mut s, &sub, fetched, 2));
        assert_eq!(s.subscription(sub.id).unwrap().unwrap().status, "ok");
        assert_eq!(s.list_counts(sub.id, false).unwrap(), Some(counts));
    }

    /// A list whose first version was empty and turned down takes the next
    /// one with entries, though the server sends the same validators.
    #[test]
    fn a_list_without_a_version_takes_one_under_the_same_validators() {
        let (store, ..) = setup(vec![list("https://a.example/l", ListKind::Ip, false)]);
        let mut s = store.lock().unwrap();
        let id = s.subscriptions().unwrap()[0].id;
        let held = Refresh::Held {
            data: &IpSet::default().encode(),
            entries: 0,
            etag: Some("1"),
            last_modified: None,
            why: "the list is empty",
        };
        s.record_refresh(id, 1, &held).unwrap();
        s.resolve_held_gated(id, false, 1, None).unwrap();
        let mut asked = s.subscription(id).unwrap().unwrap();
        asked.etag = None;
        let read = |s: &mut Store, entries: i64, now| {
            let mut parsed = parse(&asked, "8.1.0.0/16\n").unwrap();
            if entries == 0 {
                (parsed.data, parsed.entries) = (IpSet::default().encode(), 0);
                parsed.ips = Some(IpSet::default());
            }
            let fetched = Fetched::New {
                parsed,
                etag: Some("1".to_owned()),
                last_modified: None,
            };
            record(s, &asked, fetched, now)
        };
        // Still empty: it stays turned down.
        assert!(!read(&mut s, 0, 2));
        assert_eq!(s.subscription_data(id, true).unwrap(), None);
        assert_eq!(s.subscription(id).unwrap().unwrap().status, "unchanged");
        assert!(read(&mut s, 1, 3));
        assert!(s.subscription_data(id, true).unwrap().is_none());
        assert_eq!(s.subscription(id).unwrap().unwrap().entries, 1);
    }

    #[tokio::test]
    async fn content_lists_drop_or_join_the_floor() {
        let a = [0xaa; 20];
        let b = [0xbb; 20];
        let body = |h: [u8; 20]| {
            let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
            format!("{hex}\n").into_bytes()
        };
        let (url_a, sa) = serve(vec![(200, body(a))]);
        let (url_b, sb) = serve(vec![(200, body(b))]);
        let (store, filter, ips, limits) = setup(vec![
            list(&url_a, ListKind::Content, false),
            list(&url_b, ListKind::Content, true),
        ]);
        let agent = loopback();
        assert_eq!(
            refresh_due(&store, &agent, &limits, &filter, &ips, 5).await,
            2
        );
        sa.join().unwrap();
        sb.join().unwrap();
        let e: Arc<Engine> = filter.current();
        let item = |h: &'static [[u8; 20]]| Item {
            hashes: h,
            name: "x",
            files: &[],
            content_type: lodestar_classify::ContentType::Other,
        };
        let da = e.judge(&item(&[[0xaa; 20]]), None, 0).decision.unwrap();
        assert!(matches!(da.rule, RuleRef::List(_)));
        assert_eq!(da.action, Action::Drop);
        let db = e.blocked_hash(&[[0xbb; 20]]).unwrap();
        assert_eq!(db.rule, RuleRef::Core(CoreRule::Cs1b));
        // Disabled lists stop applying.
        {
            let mut s = store.lock().unwrap();
            for sub in s.subscriptions().unwrap() {
                s.set_subscription_enabled(sub.id, false).unwrap();
            }
            apply(&s, &filter, &ips).unwrap();
        }
        let e = filter.current();
        assert!(e.judge(&item(&[[0xaa; 20]]), None, 0).decision.is_none());
        assert!(e.blocked_hash(&[[0xbb; 20]]).is_none());
    }

    /// Owner's decision §2.7: a floor-marked list's upstream removals wait
    /// for a decision in the app, still blocked.
    #[tokio::test]
    async fn floor_lists_keep_upstream_removals() {
        let hashes = |hs: &[[u8; 20]]| -> Vec<u8> {
            hs.iter()
                .map(|h| h.iter().map(|b| format!("{b:02x}")).collect::<String>() + "\n")
                .collect::<String>()
                .into_bytes()
        };
        let (a, b, c) = ([0xa1; 20], [0xb2; 20], [0xc3; 20]);
        let (url, server) = serve(vec![(200, hashes(&[a, b, c])), (200, hashes(&[a, b]))]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Content, true)]);
        let agent = loopback();
        refresh_due(&store, &agent, &limits, &filter, &ips, 5).await;
        let before = crate::floor::KEPT.load(std::sync::atomic::Ordering::Relaxed);
        refresh_due(&store, &agent, &limits, &filter, &ips, 5 + 86_400).await;
        server.join().unwrap();
        assert!(crate::floor::KEPT.load(std::sync::atomic::Ordering::Relaxed) > before);
        let e = filter.current();
        for h in [a, c] {
            let d = e.blocked_hash(&[h]).unwrap();
            assert_eq!(d.rule, RuleRef::Core(CoreRule::Cs1b));
        }
        let mut s = store.lock().unwrap();
        let id = s.subscriptions().unwrap()[0].id;
        let source = lodestar_store::FloorSource::List(id);
        assert_eq!(s.pending_floor_of(&source).unwrap(), [c]);
        // Reported again at the next start.
        let lines = crate::floor::report(&s).unwrap();
        assert!(
            lines[0].starts_with("1 floor entry was removed upstream from"),
            "{lines:?}"
        );
        // Removed in the app: unblocked.
        s.resolve_pending_floor(&source, None, true, 10).unwrap();
        apply(&s, &filter, &ips).unwrap();
        let e = filter.current();
        assert!(e.blocked_hash(&[c]).is_none());
        assert!(e.blocked_hash(&[a]).is_some());
    }

    #[tokio::test]
    async fn failures_are_recorded_not_applied() {
        let (url, server) = serve(vec![(404, Vec::new()), (200, b"\0\0binary".to_vec())]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        let agent = loopback();
        refresh_due(&store, &agent, &limits, &filter, &ips, 10).await;
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert_eq!(sub.status, "error");
        assert!(sub.error.unwrap().contains("404"));
        refresh_due(&store, &agent, &limits, &filter, &ips, 10 + 86_400).await;
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert!(sub.error.unwrap().contains("isn't text"));
        server.join().unwrap();
        assert!(ips.current().is_empty());
    }

    /// With every kind of value shown, a list's events name its server and
    /// its id, and nothing else of its address. The log's outputs are the
    /// process's, so this runs again in one of its own.
    #[test]
    fn the_log_names_a_lists_server_alone() {
        const OWN: &str = "LODESTAR_TEST_LIST_EVENTS";
        if std::env::var_os(OWN).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("subscriptions::tests::the_log_names_a_lists_server_alone")
                .env(OWN, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && said.contains("1 passed"),
                "{said}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        struct Shown;
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        impl lodestar_log::Sink for Shown {
            fn record(&self, r: &lodestar_log::Record<'_>) {
                let line = r.text(lodestar_log::Mask(u32::MAX), None);
                LINES.lock().unwrap().push(format!("{} {line}", r.event.id));
            }
        }
        lodestar_log::set_sink(&Shown).unwrap();
        let v1 = b"8.0.0.0/8\n172.32.0.0/12\n193.168.0.0/16\n".to_vec();
        let (base, server) = serve(vec![
            (200, v1),
            (200, b"193.168.0.0/16\n".to_vec()),
            (404, Vec::new()),
        ]);
        // A random word in every part after the server.
        let mut raw = [0u8; 12];
        getrandom::fill(&mut raw).unwrap();
        let word: String = raw.iter().map(|b| char::from(b'g' + b % 16)).collect();
        let rest = format!("/{word}?{word}={word}#{word}");
        let url = format!("{base}{rest}");
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            for day in 0..3 {
                let now = 10 + day * 86_400;
                refresh_due(&store, &loopback(), &limits, &filter, &ips, now).await;
            }
        });
        server.join().unwrap();
        let https = format!("https://lists.example:8443{rest}");
        for floor in [false, true] {
            let config = Subscriptions {
                lists: vec![list(&https, ListKind::Content, floor)],
                ..Subscriptions::default()
            };
            sync_config(&mut store.lock().unwrap(), &config).unwrap();
        }
        let lines = LINES.lock().unwrap();
        let host = base.strip_suffix("/list").unwrap();
        for (event, id, at) in [
            ("held", 1, host),
            ("refresh_failed", 1, host),
            ("floor_ignored", 2, "https://lists.example:8443"),
        ] {
            let line = lines
                .iter()
                .find(|l| l.starts_with(&format!("filters.subscription_{event} ")))
                .unwrap_or_else(|| panic!("no {event} in {lines:?}"));
            assert!(line.ends_with(&format!(" list={id} url={at}")), "{line}");
        }
        assert!(lines.iter().all(|l| !l.contains(&word)), "{lines:?}");
    }

    /// The §16 SSRF guard holds for list fetches: a literal private or
    /// loopback address, a name that resolves to one, and a redirect to
    /// the metadata service are all refused before any connection, and
    /// recorded as the list's error.
    #[tokio::test]
    async fn list_fetches_reach_only_what_the_guard_allows() {
        struct Private;
        impl lodestar_integrations::Resolve for Private {
            fn resolve<'a>(
                &'a self,
                _host: &'a str,
            ) -> lodestar_integrations::BoxFuture<'a, std::io::Result<Vec<IpAddr>>> {
                Box::pin(async { Ok(vec!["10.1.2.3".parse().unwrap()]) })
            }
        }
        let error = |store: &Arc<Mutex<Store>>| {
            let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
            assert_eq!(sub.status, "error");
            sub.error.unwrap()
        };
        let public = NetPolicy::notification(false);
        for (url, class) in [
            ("http://127.0.0.1:9/list", "loopback"),
            ("http://192.168.1.1/list", "private-network"),
            ("http://169.254.169.254/latest/meta-data", "cloud metadata"),
        ] {
            let (store, filter, ips, limits) = setup(vec![list(url, ListKind::Ip, false)]);
            let agent = route_with(public);
            refresh_due(&store, &agent, &limits, &filter, &ips, 10).await;
            assert!(error(&store).contains(class), "{url}");
        }
        // A name that resolves to a private address.
        let (store, filter, ips, limits) =
            setup(vec![list("http://lists.example/l", ListKind::Ip, false)]);
        let agent = UpdateRoute::fixed(
            GuardedClient::with_resolver(public, Duration::from_secs(10), Arc::new(Private))
                .unwrap(),
        );
        refresh_due(&store, &agent, &limits, &filter, &ips, 10).await;
        assert!(error(&store).contains("private-network"));
        // A redirect to the metadata service, from a server the policy
        // allows (loopback, in tests).
        let meta = b"http://169.254.169.254/latest/meta-data".to_vec();
        let (url, server) = serve(vec![(302, meta)]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        let agent = loopback();
        refresh_due(&store, &agent, &limits, &filter, &ips, 10).await;
        server.join().unwrap();
        assert!(error(&store).contains("cloud metadata"));
        assert!(ips.current().is_empty());
    }

    /// The time limit covers the whole fetch: a server that sends its
    /// headers and then drips (or stalls) its body is cut off at the
    /// limit, though no single read times out.
    #[tokio::test]
    async fn a_stalled_download_is_cut_off_at_the_time_limit() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // Held until the poke below, so the port can't pass to another
        // test's server in between.
        let hold = listener.try_clone().unwrap();
        let url = format!("http://{addr}/list");
        // The server never fails and never waits forever: on a loaded
        // runner the limit can fire before the client connects or sends,
        // and the test must not hang on which happened. It reports whether
        // it sent the headers, so a run that never reached the stalled
        // body says so.
        let server = std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return false;
            };
            let _ = sock.set_read_timeout(Some(Duration::from_secs(20)));
            let mut buf = [0u8; 4096];
            if !sock.read(&mut buf).is_ok_and(|n| n > 0) {
                return false;
            }
            let sent = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\n10.0.0.0/8\n")
                .is_ok();
            // Hold the body open until the client hangs up, or for the
            // read timeout at most.
            while sock.read(&mut buf).is_ok_and(|n| n > 0) {}
            sent
        });
        let (store, filter, ips, mut limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        limits.fetch_timeout = Duration::from_secs(1);
        let agent = loopback();
        refresh_due(&store, &agent, &limits, &filter, &ips, 10).await;
        drop(agent);
        // If the client gave up before connecting, the server is still in
        // `accept`: this connection releases it (and is otherwise unused).
        drop(std::net::TcpStream::connect(addr));
        drop(hold);
        // Wait without blocking the runtime, so the client's connection
        // task can still run and close its socket. The server ends within
        // its two 20 s reads; on a miss the thread is left detached, so
        // the deadline really bounds the test.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while !server.is_finished() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the test server ends once both connections close"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if !server.join().unwrap() {
            eprintln!("note: the time limit fired before the headers were sent");
        }
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert!(sub.error.unwrap().contains("time limit"));
        assert!(ips.current().is_empty());
    }

    /// Owner's decision §2.9: subscriptions are off by default, so a
    /// default config connects no list.
    #[test]
    fn no_list_is_connected_by_default() {
        let c = crate::config::Config::default().subscriptions;
        assert!(c.catalog.is_empty() && c.lists.is_empty());
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        sync_config(&mut store, &c).unwrap();
        assert!(store.subscriptions().unwrap().is_empty());
    }

    #[test]
    fn config_validation() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let bad_key = Subscriptions {
            catalog: vec!["nope".into()],
            ..Subscriptions::default()
        };
        assert!(sync_config(&mut store, &bad_key).is_err());
        let mut l = list("https://x/y", ListKind::Ip, true);
        let floor_ip = Subscriptions {
            lists: vec![l.clone()],
            ..Subscriptions::default()
        };
        assert!(sync_config(&mut store, &floor_ip).is_err());
        l.floor = false;
        l.format = Some("hashes".into());
        let mismatched = Subscriptions {
            lists: vec![l],
            ..Subscriptions::default()
        };
        assert!(sync_config(&mut store, &mismatched).is_err());
        let catalog = Subscriptions {
            catalog: vec!["firehol-level1".into()],
            ..Subscriptions::default()
        };
        sync_config(&mut store, &catalog).unwrap();
        assert_eq!(store.subscriptions().unwrap().len(), 1);
    }

    /// A refused entry is named by its place, not by what was typed.
    #[test]
    fn a_refused_entry_is_named_by_its_place() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let typed = "no-such-word";
        let catalog = Subscriptions {
            catalog: vec!["firehol-level1".into(), typed.into()],
            ..Subscriptions::default()
        };
        let e = sync_config(&mut store, &catalog).unwrap_err();
        assert!(e.contains("catalog entry 2") && !e.contains(typed), "{e}");
        let mut l = list("https://x.example/y", ListKind::Ip, false);
        l.format = Some(typed.into());
        let format = Subscriptions {
            lists: vec![l],
            ..Subscriptions::default()
        };
        let e = sync_config(&mut store, &format).unwrap_err();
        assert!(e.contains("list 1's format") && !e.contains(typed), "{e}");
    }

    #[test]
    fn subscription_count_is_capped() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let many = |n: usize| Subscriptions {
            lists: (0..n)
                .map(|i| list(&format!("https://lists.example/{i}"), ListKind::Ip, false))
                .collect(),
            ..Subscriptions::default()
        };
        let err = sync_config(&mut store, &many(MAX_SUBSCRIPTIONS + 1)).unwrap_err();
        assert_eq!(
            err,
            format!("subscriptions: at most {MAX_SUBSCRIPTIONS} lists")
        );
        assert!(store.subscriptions().unwrap().is_empty());
        sync_config(&mut store, &many(MAX_SUBSCRIPTIONS)).unwrap();
        assert_eq!(store.subscriptions().unwrap().len(), MAX_SUBSCRIPTIONS);
        // Stored lists count too, and listing a stored one again adds none.
        sync_config(&mut store, &many(MAX_SUBSCRIPTIONS)).unwrap();
        let one_more = Subscriptions {
            lists: vec![list("https://other.example/l", ListKind::Ip, false)],
            ..Subscriptions::default()
        };
        assert!(sync_config(&mut store, &one_more).is_err());
        // A store that already holds more than the bound starts as it is.
        store
            .add_subscription(&NewSubscription {
                url: "https://restored.example/l",
                name: "Restored",
                kind: IP,
                format: None,
                action: Action::Drop.code(),
                floor: false,
                interval_secs: 86_400,
            })
            .unwrap();
        sync_config(&mut store, &Subscriptions::default()).unwrap();
        sync_config(&mut store, &many(MAX_SUBSCRIPTIONS)).unwrap();
        assert_eq!(store.subscriptions().unwrap().len(), MAX_SUBSCRIPTIONS + 1);
    }

    #[tokio::test]
    async fn floor_list_needs_https() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let http = Subscriptions {
            lists: vec![list("http://lists.example/csam", ListKind::Content, true)],
            ..Subscriptions::default()
        };
        assert_eq!(
            sync_config(&mut store, &http).unwrap_err(),
            "subscriptions: a list that joins the floor needs an https URL"
        );
        let https = Subscriptions {
            lists: vec![list("https://lists.example/csam", ListKind::Content, true)],
            ..Subscriptions::default()
        };
        sync_config(&mut store, &https).unwrap();
        // A floor list stored with an http URL isn't fetched: no request
        // reaches its server.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/list", listener.local_addr().unwrap());
        let (store, filter, ips, mut limits) = setup(vec![list(&url, ListKind::Content, true)]);
        limits.http_floor = false;
        refresh_due(&store, &loopback(), &limits, &filter, &ips, 10).await;
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert_eq!(sub.status, "error");
        assert_eq!(
            sub.error.as_deref(),
            Some("a floor list is fetched over https only")
        );
        assert!(listener.accept().is_err(), "nothing connected");
    }

    #[tokio::test]
    async fn total_entries_cap_keeps_the_applied_version() {
        let (url, server) = serve(vec![(200, b"10.0.0.0/8\n".to_vec())]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        // Another enabled IP list already holds the whole allowance.
        {
            let mut s = store.lock().unwrap();
            let other = s
                .add_subscription(&NewSubscription {
                    url: "https://full.example/l",
                    name: "Full",
                    kind: IP,
                    format: Some("cidr"),
                    action: Action::Drop.code(),
                    floor: false,
                    interval_secs: 86_400,
                })
                .unwrap();
            s.record_refresh(
                other,
                1,
                &Refresh::Updated {
                    data: &IpSet::new([lists::IpRange::V4(1, 1)]).encode(),
                    entries: MAX_TOTAL_ENTRIES as i64,
                    etag: None,
                    last_modified: None,
                },
            )
            .unwrap();
            // Checked recently, so only the new list is due.
            s.record_refresh(other, 10, &Refresh::Unchanged).unwrap();
        }
        assert_eq!(
            refresh_due(&store, &loopback(), &limits, &filter, &ips, 10).await,
            1
        );
        server.join().unwrap();
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert_eq!(sub.status, "error");
        assert_eq!(
            sub.error.as_deref(),
            Some(
                "kept the applied version: your lists together would hold more than 4000000 entries"
            )
        );
        assert!(!ips.contains(ip("10.1.2.3")));
    }

    /// Lists refresh side by side: one whose server never answers holds
    /// up only its own slot.
    #[tokio::test]
    async fn slow_list_does_not_delay_others() {
        use std::io::Read;
        let stall = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let slow = format!("http://{}/list", stall.local_addr().unwrap());
        let staller = std::thread::spawn(move || {
            // Reads the request and never answers, until the client hangs
            // up or 60 s pass.
            if let Ok((mut sock, _)) = stall.accept() {
                let _ = sock.set_read_timeout(Some(Duration::from_secs(60)));
                let mut buf = [0u8; 4096];
                while sock.read(&mut buf).is_ok_and(|n| n > 0) {}
            }
        });
        let (fast, server) = serve(vec![(200, b"10.0.0.0/8\n".to_vec())]);
        // The slow list is older, so it starts first.
        let (store, filter, ips, mut limits) = setup(vec![
            list(&slow, ListKind::Ip, false),
            list(&fast, ListKind::Ip, false),
        ]);
        limits.fetch_timeout = Duration::from_secs(300);
        let task = {
            let (store, filter, ips, limits) =
                (store.clone(), filter.clone(), ips.clone(), limits.clone());
            tokio::spawn(async move {
                refresh_due(&store, &loopback(), &limits, &filter, &ips, 10).await
            })
        };
        let status = |url: &str| {
            store
                .lock()
                .unwrap()
                .subscriptions()
                .unwrap()
                .into_iter()
                .find(|s| s.url == url)
                .unwrap()
                .status
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while status(&fast) != "ok" {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the fast list refreshed while the slow one waits; it's {}",
                status(&fast)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(status(&slow), "new");
        task.abort();
        let _ = task.await;
        server.join().unwrap();
        // The aborted fetch's connection closes, which ends the staller.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(70);
        while !staller.is_finished() {
            assert!(tokio::time::Instant::now() < deadline, "the staller ends");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Lists take the crawl route: with it down, nothing goes out and the
    /// list records why.
    #[tokio::test]
    async fn list_fetch_refused_when_route_down() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/list", listener.local_addr().unwrap());
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Ip, false)]);
        let iface = lodestar_network_policy::iface::Interface::parse("wg0").unwrap();
        let route =
            UpdateRoute::interface(iface, |_| Err(lodestar_network_policy::iface::Down::Down));
        refresh_due(&store, &route, &limits, &filter, &ips, 10).await;
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert_eq!(sub.status, "error");
        assert_eq!(
            sub.error.as_deref(),
            Some("download failed: the network route is down")
        );
        assert!(listener.accept().is_err(), "nothing connected");
        assert!(ips.current().is_empty());
    }

    /// The gate's window is kept with an applied version, and a version
    /// is judged by the entries it holds.
    #[tokio::test]
    async fn gate_window_is_kept_and_content_is_judged() {
        let body = |hs: &[[u8; 20]]| -> Vec<u8> {
            hs.iter()
                .map(|h| h.iter().map(|b| format!("{b:02x}")).collect::<String>() + "\n")
                .collect::<String>()
                .into_bytes()
        };
        let (a, b, c, d) = ([0x11; 20], [0x22; 20], [0x33; 20], [0x44; 20]);
        let (url, server) = serve(vec![(200, body(&[a, b, c, d])), (200, body(&[d]))]);
        let (store, filter, ips, limits) = setup(vec![list(&url, ListKind::Content, false)]);
        refresh_due(&store, &loopback(), &limits, &filter, &ips, 5).await;
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert_eq!(sub.status, "ok");
        assert!(sub.gate.as_deref().and_then(gate::State::decode).is_some());
        refresh_due(&store, &loopback(), &limits, &filter, &ips, 5 + 86_400).await;
        server.join().unwrap();
        let sub = store.lock().unwrap().subscriptions().unwrap().remove(0);
        assert_eq!(sub.status, "held");
        assert_eq!(
            sub.error.as_deref(),
            Some("it drops 75% of its entries (3 of 4)")
        );
        let e = filter.current();
        let item = Item {
            hashes: &[[0x11; 20]],
            name: "x",
            files: &[],
            content_type: lodestar_classify::ContentType::Other,
        };
        assert!(
            e.judge(&item, None, 0).decision.is_some(),
            "the applied version stays"
        );
    }
}
