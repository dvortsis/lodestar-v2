//! Blocklist subscriptions in the filters API (architecture §20.13,
//! owner's decision §2.9): the catalog and your lists with their
//! strictness, and what the subscription changes would do.
//!
//! Connecting, pausing, removing and settling a held version are changes
//! like any other: previewed with `POST /filters/preview` and applied with
//! `POST /filters/apply`, behind the same effect warning and password
//! (§20.11). Nothing here subscribes anything.

use sha2::Digest as _;

use axum::Json;
use axum::extract::State;
use lodestar_filter::lists::{Format, IpSet, KIND_IP, MAX_SUBSCRIPTIONS, MAX_TOTAL_ENTRIES, gate};
use lodestar_filter::strictness::{self, Candidate, Category, Facts, ListFigures};
use lodestar_filter::{Action, Engine};
use lodestar_store::{FloorSource, ListCounts, Store, Subscription};

use super::{FiltersApi, action, bad, conflict, filters, not_found};
use crate::ApiState;
use crate::dto::filters::{
    CatalogList, Change, ConnectedList, Preview, Strictness, StrictnessList, SubscriptionEntry,
    Subscriptions,
};
use crate::error::{ApiResult, internal};
use lodestar_integrations::net::{NetError, NetPolicy, parse_url};

/// The longest list URL and name accepted.
const MAX_URL: usize = 2048;
const MAX_NAME: usize = 200;

/// The rule id a list's holds are stored under.
pub(super) fn rule_id(id: i64) -> String {
    format!("L-{id}")
}

/// A content list's hashes in order, each once: as the store keeps a
/// version (`lists::parse_hashes` writes it so), read in place, or
/// sorted into a copy where one isn't.
fn sorted_hashes(data: &[u8]) -> std::borrow::Cow<'_, [[u8; 20]]> {
    let (hashes, _) = data.as_chunks::<20>();
    if hashes.is_sorted_by(|a, b| a < b) {
        std::borrow::Cow::Borrowed(hashes)
    } else {
        let mut v = hashes.to_vec();
        v.sort_unstable();
        v.dedup();
        std::borrow::Cow::Owned(v)
    }
}

/// The hashes of `old` that `new` doesn't list (both in order, each once),
/// in order, each once.
fn missing(old: &[[u8; 20]], new: &[[u8; 20]]) -> Vec<[u8; 20]> {
    let mut out = Vec::new();
    let mut next = new.iter().peekable();
    for h in old {
        while next.next_if(|n| *n < h).is_some() {}
        if next.peek() != Some(&h) {
            out.push(*h);
        }
    }
    out
}

/// The entries of `a` and `b` (both in order, each once), in order and
/// each once.
fn union<'a>(a: &'a [[u8; 20]], b: &'a [[u8; 20]]) -> impl Iterator<Item = &'a [u8; 20]> {
    let (mut a, mut b) = (a.iter().peekable(), b.iter().peekable());
    std::iter::from_fn(move || match (a.peek(), b.peek()) {
        (Some(x), Some(y)) if x < y => a.next(),
        (Some(x), Some(y)) if y < x => b.next(),
        (Some(_), Some(_)) => {
            b.next();
            a.next()
        }
        (Some(_), None) => a.next(),
        (None, _) => b.next(),
    })
}

fn kind_name(ip: bool) -> &'static str {
    if ip { "ip" } else { "content" }
}

/// A `subscribe` change, checked: the same in the preview and in apply.
pub(super) struct NewList<'a> {
    pub ip: bool,
    pub action: Action,
    /// Normalised, as fetched and compared.
    pub url: String,
    pub name: String,
    pub format: Option<&'a str>,
    pub floor: bool,
}

pub(super) fn check_subscribe(change: &Change) -> ApiResult<Option<NewList<'_>>> {
    let Change::Subscribe {
        url,
        name,
        kind,
        format,
        action: act,
        floor,
        ..
    } = change
    else {
        return Ok(None);
    };
    let ip = match kind.as_str() {
        "ip" => true,
        "content" => false,
        _ => {
            return Err(bad("unknown_list_kind", "A list's kind is content or ip.").field("kind"));
        }
    };
    let printable = |s: &str| !s.chars().any(char::is_control);
    // The name goes into effect warnings: no bidi or other invisible
    // format characters (Unicode Cf) that could reorder what they say.
    let plain = |s: &str| printable(s) && !s.chars().any(lodestar_metainfo::format_char);
    let bad_url = || {
        bad(
            "bad_list_url",
            "The list's URL must be http or https, with a host and no user name or password.",
        )
        .field("url")
    };
    if url.len() > MAX_URL || !printable(url) || url.contains(' ') {
        return Err(bad_url());
    }
    // The SSRF guard's DNS-free checks (§16): scheme, host, no
    // credentials, and a literal address only if it's public. The fetch
    // checks every resolved address and redirect again.
    let parsed = match parse_url(url, NetPolicy::notification(false)) {
        Ok(u) => u,
        Err(NetError::Blocked(_)) => {
            return Err(bad(
                "list_url_refused",
                "Lists are fetched from public addresses only, never a private, loopback or metadata address.",
            )
            .field("url"));
        }
        Err(_) => return Err(bad_url()),
    };
    if let Some(n) = name
        && (n.trim().is_empty() || n.chars().count() > MAX_NAME || !plain(n))
    {
        return Err(bad("bad_list_name", "A list's name is 1–200 characters.").field("name"));
    }
    // Without a name, the host names it.
    let name = match name {
        Some(n) => n.clone(),
        None => parsed
            .host_str()
            .unwrap_or_default()
            .chars()
            .take(MAX_NAME)
            .collect(),
    };
    let act = act
        .as_deref()
        .map(action)
        .transpose()?
        .unwrap_or(Action::Drop);
    if !act.protective() {
        return Err(
            bad("bad_list_action", "A list's action is drop or quarantine.").field("action"),
        );
    }
    if let Some(f) = format {
        let fm = Format::from_name(f).ok_or_else(|| {
            bad(
                "unknown_list_format",
                "The format must be hashes, p2p, dat or cidr.",
            )
            .field("format")
        })?;
        if fm.is_ip() != ip {
            return Err(bad(
                "list_format_mismatch",
                "That format doesn't fit this kind of list.",
            )
            .field("format"));
        }
    }
    if *floor && ip {
        return Err(bad(
            "floor_needs_content_list",
            "Only content lists can join the floor.",
        )
        .field("floor"));
    }
    // What joins the locked floor comes over https only: a redirect from
    // https never leaves it, so every hop is https too.
    if *floor && parsed.scheme() != "https" {
        return Err(bad(
            "floor_needs_https",
            "A list that joins the locked floor must use an https URL.",
        )
        .field("url"));
    }
    Ok(Some(NewList {
        ip,
        action: act,
        url: parsed.as_str().to_owned(),
        name,
        format: format.as_deref(),
        floor: *floor,
    }))
}

pub(super) fn subscription(store: &Store, id: i64) -> ApiResult<Subscription> {
    store
        .subscription(id)
        .map_err(internal)?
        .ok_or_else(|| not_found("subscription_not_found", "There's no such subscription."))
}

/// What accepting a list's held version would unblock.
pub(super) struct HeldEffect {
    /// The held version's fingerprint: SHA-256 of its data, in hex.
    pub version: String,
    /// It unblocks something the applied version blocks.
    pub loosens: bool,
    /// How many entries stop being blocked: hashes for a content list,
    /// applied ranges not wholly covered for an IP list.
    pub unblocked: usize,
    /// For a content list: the hashes the applied version lists and the
    /// held one doesn't, in order, each once.
    pub dropped: Vec<[u8; 20]>,
    /// A floor-marked list's held version adds to the floor past the
    /// sanity gate's bound ([`gate::MAX_FLOOR_GROWTH`], within the list's
    /// window as the refresh judges it): accepting it locks every new
    /// entry in the floor, so it takes the effect warning and the
    /// password.
    pub floor_growth: bool,
    /// The held version's entries, as the list counts them.
    pub entries: i64,
}

/// Refuses a new subscription past [`MAX_SUBSCRIPTIONS`]. A URL that's
/// already stored adds none, so it passes.
pub(super) fn check_count(store: &Store, url: &str) -> ApiResult<()> {
    let subs = store.subscriptions().map_err(internal)?;
    if subs.len() >= MAX_SUBSCRIPTIONS && !subs.iter().any(|s| s.url == url) {
        return Err(conflict(
            "too_many_subscriptions",
            format!(
                "You're subscribed to {MAX_SUBSCRIPTIONS} lists, the most Lodestar keeps. \
                 Remove one to add another."
            ),
        ));
    }
    Ok(())
}

/// Refuses applying `entries` for `sub` when the enabled lists of its kind
/// would hold more than [`MAX_TOTAL_ENTRIES`] together.
pub(super) fn check_total(store: &Store, sub: &Subscription, entries: i64) -> ApiResult<()> {
    let others: i64 = store
        .subscriptions()
        .map_err(internal)?
        .iter()
        .filter(|s| s.id != sub.id && s.enabled && s.kind == sub.kind)
        .map(|s| s.entries.max(0))
        .sum();
    if others.saturating_add(entries.max(0)) > MAX_TOTAL_ENTRIES as i64 {
        return Err(conflict(
            "too_many_list_entries",
            format!(
                "Your lists together would hold more than {MAX_TOTAL_ENTRIES} entries. \
                 Remove or pause one first."
            ),
        ));
    }
    Ok(())
}

/// `None` when no version is held. Read under the store lock in apply, so
/// a refresh since the preview can't widen what the password confirmed
/// without a 409: the fingerprint binds the applied version as well as
/// the held one, because what accepting unblocks is their difference.
pub(super) fn held_effect(store: &Store, sub: &Subscription) -> ApiResult<Option<HeldEffect>> {
    let Some(held) = store.subscription_data(sub.id, true).map_err(internal)? else {
        return Ok(None);
    };
    let applied = store.subscription_data(sub.id, false).map_err(internal)?;
    let base = sha2::Sha256::digest(applied.as_deref().unwrap_or_default());
    let digest = sha2::Sha256::new()
        .chain_update(base)
        .chain_update(&held)
        .finalize();
    let mut effect = HeldEffect {
        version: digest.iter().map(|b| format!("{b:02x}")).collect(),
        loosens: false,
        unblocked: 0,
        dropped: Vec::new(),
        floor_growth: false,
        entries: 0,
    };
    effect.entries = if sub.kind == KIND_IP {
        IpSet::decode(&held).map_or(0, |s| s.len() as i64)
    } else {
        (held.len() / 20) as i64
    };
    let Some(applied) = applied else {
        return Ok(Some(effect));
    };
    if sub.kind == KIND_IP {
        // What doesn't decode blocks nothing, in the engine as here.
        let new = IpSet::decode(&held).unwrap_or_default();
        if let Some(old) = IpSet::decode(&applied) {
            effect.unblocked = new.uncovered(&old);
        }
        effect.loosens = effect.unblocked > 0;
    } else {
        // Compared in order, so the two versions are read where they're
        // held, with no set built from either.
        let new = sorted_hashes(&held);
        let old = sorted_hashes(&applied);
        // The refresh's own gate, read in each way a refresh can have read
        // the list's kept window: inside it, in the window that follows
        // it, and as a refresh reads it at this time. Any of them finding
        // floor growth takes the password.
        let state = sub.gate.as_deref().and_then(gate::State::decode);
        let grows = |at: i64| {
            gate::judge(
                Some(gate::Version::Content(&old)),
                gate::Version::Content(&new),
                state.clone(),
                true,
                at,
            )
            .floor_growth
        };
        let now = crate::unix_now();
        let since = state.as_ref().map(|s| s.since);
        effect.floor_growth = sub.floor
            && (grows(now)
                || since.is_some_and(|t| grows(t) || grows(t.saturating_add(gate::WINDOW))));
        effect.dropped = missing(&old, &new);
        effect.unblocked = effect.dropped.len();
        effect.loosens = effect.unblocked > 0;
    }
    Ok(Some(effect))
}

/// The holds a list keeps on `dropped`: how many are quarantined and
/// tombstoned, and the hashes, for releasing exactly what was counted.
pub(super) fn dropped_holds(
    store: &Store,
    id: i64,
    dropped: &[[u8; 20]],
) -> ApiResult<(usize, usize, Vec<[u8; 20]>)> {
    let (q, t) = store.held_by_rule(&rule_id(id)).map_err(internal)?;
    // `dropped` is in order ([`missing`]), so each look-up is a search.
    let listed = |h: &[u8; 20]| dropped.binary_search(h).is_ok();
    let q: Vec<_> = q.into_iter().filter(listed).collect();
    let t: Vec<_> = t.into_iter().filter(listed).collect();
    let (nq, nt) = (q.len(), t.len());
    let mut all: Vec<_> = q.into_iter().chain(t).collect();
    all.sort_unstable();
    all.dedup();
    Ok((nq, nt, all))
}

/// How many entries leave the locked floor when a floor-marked list stops
/// applying: its version and its pending removals (§2.7), less what the
/// floor holds anyway (CS-1 entries, other floor-marked lists).
pub(super) fn floor_leaving(
    store: &Store,
    engine: &Engine,
    sub: &Subscription,
) -> ApiResult<usize> {
    if !sub.floor || !sub.enabled {
        return Ok(0);
    }
    let data = store
        .subscription_data(sub.id, false)
        .map_err(internal)?
        .unwrap_or_default();
    let mut pending = store
        .pending_floor_of(&FloorSource::List(sub.id))
        .map_err(internal)?;
    pending.sort_unstable();
    pending.dedup();
    // Both in order, each once: walked together, each entry counted once
    // with no set built from either.
    let cs = &engine.core.cs;
    let leaves = |h: &[u8; 20]| !cs.held_without_list(h, sub.id as u32);
    Ok(union(&sorted_hashes(&data), &pending)
        .filter(|h| leaves(h))
        .count())
}

/// The effect warning for accepting a floor-marked list's version that
/// grew past the sanity gate.
pub(super) fn floor_growth_warning(sub: &Subscription) -> String {
    format!(
        "{} is part of the locked floor, and this version adds more than a quarter to what it \
         held, so Lodestar held it back. Accepting it locks every new entry in the floor: those torrents \
         are deleted from your index at once, and you can't release them while they're on the \
         list. A sudden jump like this can mean the publisher made a mistake or was \
         compromised. Safer: keep the previous version until you know why it grew.",
        sub.name
    )
}

/// The effect warning for a subscription change that weakens filtering.
/// `unblocked`: for `resolve_held`, the entries that stop being blocked.
pub(super) fn warning(
    change: &Change,
    sub: &Subscription,
    p: &Preview,
    unblocked: usize,
    n: &str,
) -> String {
    let what = if sub.kind == KIND_IP {
        "The crawler will contact the peers and nodes it blocks again."
    } else {
        "Torrents it blocks can be fetched and indexed again."
    };
    let floor = if p.removed_from_floor > 0 {
        format!(
            " It's part of the locked floor: {} entries leave the floor and are blocked only \
             if another list or rule still catches them. Only do this if you know the list \
             is wrong.",
            p.removed_from_floor
        )
    } else {
        String::new()
    };
    match change {
        Change::ResolveHeld { .. } => format!(
            "This applies the version of {} the sanity gates held back. {unblocked} {} it \
             no longer has {} blocked. {what} {} Safer: keep the previous version until the \
             publisher's next update.",
            sub.name,
            match (sub.kind == KIND_IP, unblocked == 1) {
                (true, true) => "address range",
                (true, false) => "address ranges",
                (false, true) => "entry",
                (false, false) => "entries",
            },
            if unblocked == 1 {
                "stops being"
            } else {
                "stop being"
            },
            holds_line(p)
        ),
        Change::PauseSubscription { .. } => format!(
            "Pausing {} stops applying it until you resume it. {what}{floor} {n}",
            sub.name
        ),
        _ => format!(
            "Removing {} stops applying it and forgets its data. {what}{floor} {n} \
             Safer: pause it, or add an exception for what it got wrong.",
            sub.name
        ),
    }
}

/// What accepting a held version releases now, exactly: the list's holds
/// on the entries it drops. (The 30-day figures count the whole list, so
/// they'd overstate it.)
fn holds_line(p: &Preview) -> String {
    if p.quarantine + p.tombstones == 0 {
        "Nothing it holds now is released.".to_owned()
    } else {
        format!(
            "{} items in quarantine would be released and {} dropped items could be fetched again.",
            p.quarantine, p.tombstones
        )
    }
}

fn categories(sub: &Subscription) -> Vec<Category> {
    let ip = sub.kind == KIND_IP;
    match strictness::CATALOG.iter().find(|e| e.url == sub.url) {
        Some(e) => e.categories.to_vec(),
        None if ip => vec![Category::Peers],
        None if sub.floor => vec![Category::ChildAbuse],
        None => vec![Category::Content],
    }
}

/// One of your lists as a strictness candidate, measured from its applied
/// version (`pending`: its held one, when there is one).
pub(super) fn candidate(store: &Store, sub: &Subscription, pending: bool) -> ApiResult<Candidate> {
    let ip = sub.kind == KIND_IP;
    let listed = strictness::CATALOG.iter().find(|e| e.url == sub.url);
    let mut data = None;
    if pending {
        data = store.subscription_data(sub.id, true).map_err(internal)?;
    }
    if data.is_none() {
        data = store.subscription_data(sub.id, false).map_err(internal)?;
    }
    let facts = match (data, ip) {
        (Some(d), true) => IpSet::decode(&d).map_or(Facts::Unknown, Facts::Ips),
        (Some(d), false) => {
            let mut n = (d.len() / 20) as u64;
            if sub.floor {
                n += store
                    .pending_floor_of(&FloorSource::List(sub.id))
                    .map_err(internal)?
                    .len() as u64;
            }
            Facts::Hashes(n)
        }
        (None, _) => listed.map_or(Facts::Unknown, |e| Facts::Measured(e.measured)),
    };
    Ok(Candidate {
        name: sub.name.clone(),
        ip,
        floor: sub.floor && !ip,
        categories: categories(sub),
        facts,
    })
}

/// A list not subscribed yet: the catalog's measurement when it's a
/// catalog list, else unknown until it's fetched.
fn new_candidate(new: &NewList<'_>) -> Candidate {
    match strictness::CATALOG.iter().find(|e| e.url == new.url) {
        Some(e) => Candidate {
            floor: new.floor,
            ..Candidate::from_catalog(e)
        },
        None => Candidate {
            name: new.name.clone(),
            ip: new.ip,
            floor: new.floor,
            categories: vec![match (new.ip, new.floor) {
                (true, _) => Category::Peers,
                (false, true) => Category::ChildAbuse,
                (false, false) => Category::Content,
            }],
            facts: Facts::Unknown,
        },
    }
}

fn cats(c: &[Category]) -> Vec<String> {
    c.iter().map(|c| c.as_str().to_string()).collect()
}

fn figures(l: &ListFigures) -> StrictnessList {
    StrictnessList {
        categories: cats(&l.categories),
        floor: l.floor,
        hashes: l.hashes,
        ipv4_public_share: l.v4_public_share,
        ipv4_share: l.v4_share,
        ipv6_ranges: l.v6_ranges,
        kind: kind_name(l.ip).to_string(),
        measured: l.measured,
        name: l.name.clone(),
    }
}

fn one(c: Candidate) -> StrictnessList {
    let a = strictness::assess(&[c]);
    figures(&a.lists[0])
}

pub(super) fn to_dto(a: &strictness::Strictness) -> Strictness {
    Strictness {
        categories: cats(&a.categories),
        estimate: a.estimate,
        floor_hashes: a.floor_hashes,
        hashes: a.hashes,
        ipv4_public_share: a.v4_public_share,
        ipv4_share: a.v4_share,
        ipv6_ranges: a.v6_ranges,
        ipv6_share: a.v6_share,
        level: a.level.as_str().to_string(),
        lists: a.lists.iter().map(figures).collect(),
        text: a.text.clone(),
        unknown: a.unknown.clone(),
    }
}

pub(super) fn entry(s: &Subscription, read: Option<ListCounts>) -> SubscriptionEntry {
    SubscriptionEntry {
        action: Action::from_code(s.action).map(|a| a.as_str().to_string()),
        checked_at: s.checked_at,
        cut_entries: read.map(|c| c.truncated),
        enabled: s.enabled,
        entries: s.entries,
        error: s.error.clone(),
        floor: s.floor,
        format: s.format.clone(),
        id: s.id,
        kind: kind_name(s.kind == KIND_IP).to_string(),
        name: s.name.clone(),
        skipped_lines: read.map(|c| c.invalid),
        status: s.status.clone(),
        updated_at: s.updated_at,
        url: s.url.clone(),
    }
}

/// How strict the enabled lists would be after a subscription change;
/// `None` for any other change.
pub(super) fn strictness_after(store: &Store, change: &Change) -> ApiResult<Option<Strictness>> {
    if !matches!(
        change,
        Change::Subscribe { .. }
            | Change::Unsubscribe { .. }
            | Change::PauseSubscription { .. }
            | Change::ResolveHeld { .. }
    ) {
        return Ok(None);
    }
    let subs = store.subscriptions().map_err(internal)?;
    let mut extra = None;
    let (mut skip, mut resume, mut pending) = (None, None, None);
    match change {
        Change::Subscribe { .. } => {
            if let Some(new) = check_subscribe(change)?
                && !subs.iter().any(|s| s.url == new.url)
            {
                extra = Some(new_candidate(&new));
            }
        }
        Change::Unsubscribe { id }
        | Change::PauseSubscription {
            id, enabled: false, ..
        } => skip = Some(*id),
        Change::PauseSubscription { id, .. } => resume = Some(*id),
        Change::ResolveHeld { id, accept, .. } => pending = accept.then_some(*id),
        _ => return Ok(None),
    }
    let mut candidates = Vec::new();
    for s in &subs {
        if (s.enabled || resume == Some(s.id)) && skip != Some(s.id) {
            candidates.push(candidate(store, s, pending == Some(s.id))?);
        }
    }
    candidates.extend(extra);
    Ok(Some(to_dto(&strictness::assess(&candidates))))
}

impl FiltersApi {
    /// The catalog, your lists and the enabled lists' strictness.
    pub fn subscriptions(&self) -> ApiResult<Subscriptions> {
        let store = self.store();
        let subs = store.subscriptions().map_err(internal)?;
        let mut enabled = Vec::new();
        let mut connected = Vec::new();
        for s in &subs {
            let c = candidate(&store, s, false)?;
            if s.enabled {
                enabled.push(c.clone());
            }
            let waiting = store.list_counts(s.id, true).map_err(internal)?;
            connected.push(ConnectedList {
                figures: one(c),
                // Not the status: a failed fetch after a held one keeps
                // the held version waiting.
                held: store
                    .subscription_data(s.id, true)
                    .map_err(internal)?
                    .is_some(),
                held_cut_entries: waiting.map(|c| c.truncated),
                held_skipped_lines: waiting.map(|c| c.invalid),
                subscription: entry(s, store.list_counts(s.id, false).map_err(internal)?),
            });
        }
        let mut catalog = Vec::new();
        for e in strictness::CATALOG {
            let sub = subs.iter().find(|s| s.url == e.url);
            let c = match sub {
                Some(s) => candidate(&store, s, false)?,
                None => Candidate::from_catalog(e),
            };
            catalog.push(CatalogList {
                about: e.about.to_owned(),
                figures: one(c),
                format: e.format.as_str().to_owned(),
                key: e.key.to_owned(),
                kind: kind_name(e.format.is_ip()).to_owned(),
                name: e.name.to_owned(),
                subscription: sub.map(|s| s.id),
                url: e.url.to_owned(),
            });
        }
        Ok(Subscriptions {
            catalog,
            connected,
            strictness: to_dto(&strictness::assess(&enabled)),
        })
    }
}

/// The one-click catalog and your lists, each with what it blocks, and
/// how strict the enabled lists are together (§2.9, §20.13). Connect,
/// pause, remove or settle a held version with `/filters/preview` and
/// `/filters/apply`.
#[utoipa::path(
    operation_id = "getFilterSubscriptions",
    get,
    path = "/filters/subscriptions",
    tag = "filters",
    responses((status = 200, body = Subscriptions))
)]
pub(crate) async fn list(State(s): State<ApiState>) -> ApiResult<Json<Subscriptions>> {
    let f = filters(&s)?;
    tokio::task::spawn_blocking(move || f.subscriptions().map(Json))
        .await
        .map_err(internal)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashSet;

    fn bytes(hashes: &[[u8; 20]]) -> Vec<u8> {
        hashes.concat()
    }

    proptest! {
        /// The in-order comparison finds what sets of both would: the
        /// same dropped hashes and counts, sorted or not, with repeats.
        #[test]
        fn missing_matches_sets(
            old in proptest::collection::vec(0u8..12, 0..40),
            new in proptest::collection::vec(0u8..12, 0..40),
        ) {
            let h = |v: &[u8]| v.iter().map(|&b| [b; 20]).collect::<Vec<_>>();
            let (old, new) = (h(&old), h(&new));
            let (ob, nb) = (bytes(&old), bytes(&new));
            let (os, ns) = (sorted_hashes(&ob), sorted_hashes(&nb));
            let old_set: HashSet<_> = old.iter().copied().collect();
            let new_set: HashSet<_> = new.iter().copied().collect();
            prop_assert_eq!(os.len(), old_set.len());
            prop_assert_eq!(ns.len(), new_set.len());
            let want: HashSet<_> = old_set.difference(&new_set).copied().collect();
            let got = missing(&os, &ns);
            prop_assert!(got.is_sorted_by(|a, b| a < b));
            prop_assert_eq!(got.into_iter().collect::<HashSet<_>>(), want);
            let both: HashSet<_> = old_set.union(&new_set).copied().collect();
            let u: Vec<_> = union(&os, &ns).copied().collect();
            prop_assert!(u.is_sorted_by(|a, b| a < b));
            prop_assert_eq!(u.into_iter().collect::<HashSet<_>>(), both);
        }
    }

    #[test]
    fn stored_version_read_in_place() {
        let v = bytes(&[[1; 20], [2; 20], [3; 20]]);
        assert!(matches!(sorted_hashes(&v), std::borrow::Cow::Borrowed(_)));
        let unsorted = bytes(&[[2; 20], [1; 20]]);
        assert!(matches!(
            sorted_hashes(&unsorted),
            std::borrow::Cow::Owned(_)
        ));
        // A trailing partial hash is ignored, as before.
        assert_eq!(sorted_hashes(&[0u8; 30]).len(), 1);
    }
}
