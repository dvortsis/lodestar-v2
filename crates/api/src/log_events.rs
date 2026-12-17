//! The API crate's log events (architecture §12.1).
//!
//! `filters.change_detail` is the owner's opt-in (§2.11): on only while
//! Filter change details is, written only to the file and the live log,
//! and never naming an item a change released (sealed, §20.11). Without it,
//! a change logs only `filters.rule_set_updated` and the new version.
//!
//! [`change_detail`] is built only while the opt-in is on and before its
//! deadline ([`change_details_on`]). What you typed (a rule's query, a
//! keyword, a scope, a list's name) is cut at [`MAX_TEXT`] characters,
//! with its control characters escaped; a list shows as its host alone.

use crate::dto::filters::{Change, MatchInput};

lodestar_log::catalogue! {
    "lodestar-api";
    /// A request failed inside the server; the response says only
    /// "Something went wrong".
    API_INTERNAL_ERROR {
        id: "api.internal_error",
        component: Api,
        level: Error,
        message: "An API request failed inside the server",
        fields: { error: Error },
    }
    /// One API request (`request_log`): the method, the matched route
    /// template (never the raw path or query), the status, the time to the
    /// response's start (`took_ms`; a stream or download goes on after it)
    /// and the client's TCP peer. Never a header. Off by default: it joins
    /// at Detailed.
    API_REQUEST {
        id: "api.request",
        component: Api,
        level: Debug,
        default_on: false,
        message: "API request",
        fields: { method: Label, route: Label, status: Label, took_ms: Size, client: Client },
    }
    /// An admin revealed a companion's stored credential after entering
    /// the password again (Q5): which companion and field, and from where.
    /// Never the value.
    COMPANIONS_CREDENTIAL_REVEALED {
        id: "companions.credential_revealed",
        component: Companions,
        level: Info,
        required: true,
        message: "companions: credential revealed",
        fields: { companion: Label, field: Label, client: Client },
    }
    /// A filter change was applied: the engine's new version only.
    FILTERS_RULE_SET_UPDATED {
        id: "filters.rule_set_updated",
        component: Filters,
        level: Info,
        message: "filters: rule set updated",
        fields: { version: Label },
    }
    /// What the change was (the opt-in).
    FILTERS_CHANGE_DETAIL {
        id: "filters.change_detail",
        component: Filters,
        level: Info,
        opt_in: FilterChange,
        message: "filters: change applied",
        fields: { change: FilterChange, version: Label },
    }
    /// A stored rule didn't load and was skipped.
    FILTERS_RULE_SKIPPED {
        id: "filters.rule_skipped",
        component: Filters,
        level: Warn,
        message: "A filter rule couldn't be loaded and was skipped",
        fields: {},
    }
    /// Rows that failed closed read again, and what their stand-ins held
    /// was judged again by the rules as they are: counts only, never an
    /// item (§20.11). `review` is the adult holds left for the review
    /// queue.
    FILTERS_STAND_INS_REJUDGED {
        id: "filters.stand_ins_rejudged",
        component: Filters,
        level: Info,
        message: "Filter rows that couldn't be read do again; what their stand-ins held was judged again",
        fields: { released: Size, kept: Size, review: Size },
    }
    /// A core rule's hashed example couldn't be read.
    FILTERS_FIXTURE_UNREADABLE {
        id: "filters.fixture_unreadable",
        component: Filters,
        level: Warn,
        message: "An unreadable rule example was skipped",
        fields: { rule: Label },
    }
}

/// The integrations crate's events, for the binary's list (the binary
/// reaches that crate through this one).
pub use lodestar_integrations::log_events::CATALOGUE as INTEGRATIONS;

/// The characters of one typed text a detail line keeps.
pub const MAX_TEXT: usize = 200;

/// Whether Filter change details is on now: the runtime applied it, and
/// its deadline (if it has one) hasn't passed at `now` (Unix seconds).
/// Off when no runtime published its state (tests, tools).
pub fn change_details_on(now: i64) -> bool {
    lodestar_log::status().is_some_and(|s| {
        s.kinds.iter().any(|k| {
            k.kind == lodestar_log::Kind::FilterChange
                && k.outputs.iter().any(|on| *on)
                && (k.until == -1 || k.until > now)
        })
    })
}

/// Writes `filters.change_detail` for `change` at `version`, built only
/// while [`change_details_on`] at `now`. Returns whether it was built.
pub fn log_change(change: &Change, version: u64, now: i64) -> bool {
    if !change_details_on(now) {
        return false;
    }
    lodestar_log::log_event!(
        FILTERS_CHANGE_DETAIL,
        change = lodestar_log::Detail(&change_detail(change)),
        version = lodestar_log::Count(version)
    );
    true
}

/// Typed text, quoted with its control characters escaped, cut at
/// [`MAX_TEXT`] characters with a marker.
fn text(s: &str) -> String {
    match s.char_indices().nth(MAX_TEXT) {
        Some((at, _)) => format!("{:?}…[cut]", &s[..at]),
        None => format!("{s:?}"),
    }
}

/// A list's URL as its host alone: never its path, query or user info.
fn host(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    // The port goes too; an IPv6 literal keeps its brackets.
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split_once(']').map_or(host, |(a, _)| a),
        None => host.split(':').next().unwrap_or_default(),
    };
    if host.is_empty() {
        "[no host]".to_owned()
    } else {
        text(&host.to_ascii_lowercase())
    }
}

fn what(m: &MatchInput) -> String {
    match m {
        MatchInput {
            hashes: Some(h), ..
        } => format!("{} hashes", h.len()),
        MatchInput {
            keyword: Some(k), ..
        } => format!("keyword={}", text(k)),
        MatchInput { query: Some(q), .. } => format!("query={}", text(q)),
        MatchInput {
            payload: Some(_), ..
        } => "a payload signature".to_string(),
        _ => "nothing".to_string(),
    }
}

fn opt<T: std::fmt::Debug>(name: &str, v: &Option<T>) -> String {
    match v {
        Some(v) => format!(" {name}={v:?}"),
        None => String::new(),
    }
}

/// [`opt`] for typed text ([`text`]).
fn opt_text(name: &str, v: &Option<String>) -> String {
    match v {
        Some(v) => format!(" {name}={}", text(v)),
        None => String::new(),
    }
}

/// What a change did, for `filters.change_detail`: the rule, term,
/// exception, pack or list and how it changed. Items (info hashes, payload
/// signatures, the torrents a change releases) are only counted, never
/// named; a list shows as its host; typed text is bounded ([`text`]).
pub fn change_detail(change: &Change) -> String {
    match change {
        Change::CoreSwitch { rule, on } => format!("core_switch rule={} on={on}", text(rule)),
        Change::PackSwitch { id, on } => format!("pack_switch id={} on={on}", text(id)),
        Change::AddRule {
            query,
            action,
            unless,
            shadow_days,
        } => format!(
            "add_rule query={} action={}{}{}",
            text(query),
            text(action),
            opt_text("unless", unless),
            opt("shadow_days", shadow_days)
        ),
        Change::UpdateRule {
            id,
            query,
            action,
            enabled,
            unless,
            shadow_days,
        } => format!(
            "update_rule id={id}{}{}{}{}{}",
            opt_text("query", query),
            opt_text("action", action),
            opt("enabled", enabled),
            opt_text("unless", unless),
            opt("shadow_days", shadow_days)
        ),
        Change::RemoveRule { id } => format!("remove_rule id={id}"),
        Change::SetPackOverride {
            rule,
            action,
            unless,
            ..
        } => format!(
            "set_pack_override rule={} action={}{}",
            text(rule),
            text(action),
            opt_text("unless", unless)
        ),
        Change::RemovePackOverride { rule } => {
            format!("remove_pack_override rule={}", text(rule))
        }
        Change::ConfirmPackOverride { rule, .. } => {
            format!("confirm_pack_override rule={}", text(rule))
        }
        Change::AcceptPackVersions { rules, .. } => {
            format!("accept_pack_versions rules={}", text(&rules.join(",")))
        }
        Change::AddOverride {
            what: m,
            neutralize,
            scope,
            expires_days,
            shadow_days,
        } => format!(
            "add_override {} neutralize={neutralize}{}{}{}",
            what(m),
            opt_text("scope", scope),
            opt("expires_days", expires_days),
            opt("shadow_days", shadow_days)
        ),
        Change::RemoveOverride { id } => format!("remove_override id={id}"),
        Change::AddException { rule, what: m } => {
            format!("add_exception rule={} {}", text(rule), what(m))
        }
        Change::RemoveException { id } => format!("remove_exception id={id}"),
        Change::AddAllow { query } => format!("add_allow query={}", text(query)),
        Change::RemoveAllow { id } => format!("remove_allow id={id}"),
        Change::ReportAbuse { hashes } => format!("report_abuse {} hashes", hashes.len()),
        Change::RemoveCs1 { hashes } => format!("remove_cs1 {} hashes", hashes.len()),
        Change::FalsePositive { .. } => "false_positive 1 item".to_string(),
        Change::Release { .. } => "release 1 item".to_string(),
        Change::Confirm { .. } => "confirm 1 item".to_string(),
        Change::RevealName { .. } => "reveal_name 1 item".to_string(),
        Change::Subscribe {
            url,
            name,
            kind,
            format,
            action,
            floor,
            refresh_hours,
        } => format!(
            "subscribe host={}{} kind={}{}{} floor={floor}{}",
            host(url),
            opt_text("name", name),
            text(kind),
            opt_text("format", format),
            opt_text("action", action),
            opt("refresh_hours", refresh_hours)
        ),
        Change::Unsubscribe { id } => format!("unsubscribe id={id}"),
        Change::PauseSubscription { id, enabled } => {
            format!("pause_subscription id={id} enabled={enabled}")
        }
        Change::ResolveHeld { id, accept, .. } => format!("resolve_held id={id} accept={accept}"),
        Change::ResolveFloorRemoval {
            source,
            hashes,
            remove,
        } => format!(
            "resolve_floor_removal source={}{} remove={remove}",
            text(source),
            match hashes {
                Some(h) => format!(" {} hashes", h.len()),
                None => " all".to_string(),
            }
        ),
        Change::Undo => "undo".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_never_name_items() {
        let hash = "c9e15763f722f23e98a29decdfae341b98d53056".to_string();
        let changes = [
            Change::ReportAbuse {
                hashes: vec![hash.clone()],
            },
            Change::RemoveCs1 {
                hashes: vec![hash.clone()],
            },
            Change::FalsePositive { hash: hash.clone() },
            Change::Release { hash: hash.clone() },
            Change::Confirm { hash: hash.clone() },
            Change::RevealName { hash: hash.clone() },
            Change::AddOverride {
                what: MatchInput {
                    hashes: Some(vec![hash.clone()]),
                    ..Default::default()
                },
                neutralize: false,
                scope: None,
                expires_days: None,
                shadow_days: None,
            },
            Change::AddException {
                rule: "CS-2".into(),
                what: MatchInput {
                    payload: Some("0123456789abcdef".into()),
                    ..Default::default()
                },
            },
            Change::ResolveFloorRemoval {
                source: "list:3".into(),
                hashes: Some(vec![hash.clone()]),
                remove: true,
            },
        ];
        for c in &changes {
            let d = change_detail(c);
            assert!(
                !d.contains(&hash[..12]) && !d.contains("0123456789abcdef"),
                "{d}"
            );
        }
        let d = change_detail(&Change::Subscribe {
            url: "https://user:pw@lists.example/path/x.txt?apikey=SECRET".into(),
            name: Some("Example".into()),
            kind: "content".into(),
            format: None,
            action: None,
            floor: false,
            refresh_hours: None,
        });
        assert!(d.contains("host=\"lists.example\""), "{d}");
        for gone in ["SECRET", "path", "x.txt", "user", "pw"] {
            assert!(!d.contains(gone), "{gone}: {d}");
        }
        assert_eq!(
            host("https://Lists.Example:8443/a?b#c"),
            "\"lists.example\""
        );
        assert_eq!(host("http://[2001:db8::1]:80/x"), "\"2001:db8::1\"");
        assert_eq!(host("https:///x"), "[no host]");
    }

    /// Typed text is kept under the opt-in, bounded and with its control
    /// characters escaped.
    #[test]
    fn change_detail_text_is_bounded_and_escaped() {
        let d = change_detail(&Change::AddAllow {
            query: "some term".into(),
        });
        assert_eq!(d, "add_allow query=\"some term\"");
        let long = "x".repeat(MAX_TEXT + 50);
        let d = change_detail(&Change::AddRule {
            query: long,
            action: "drop".into(),
            unless: Some("a\nb\u{1b}[31m".into()),
            shadow_days: None,
        });
        assert!(
            d.contains(&format!("query=\"{}\"…[cut]", "x".repeat(MAX_TEXT))),
            "{d}"
        );
        assert!(!d.contains(&"x".repeat(MAX_TEXT + 1)), "{d}");
        assert!(d.contains("unless=\"a\\nb\\u{1b}[31m\""), "{d}");
        assert!(!d.contains('\n') && !d.contains('\u{1b}'), "{d}");
    }
}
